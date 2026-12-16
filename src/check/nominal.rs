use super::*;

pub(super) fn slot(contract: Option<&str>, name: &str) -> String {
    let name = name.replace('%', "%25").replace(':', "%3A");
    contract.map_or_else(|| name.clone(), |c| format!("{c}::{name}"))
}

pub(super) fn requirements(contract: &Type) -> Types {
    match shape(contract).as_ref() {
        Type::Record(fields) => match fields.get("__methods") {
            Some(Type::Record(methods)) => methods.clone(),
            _ => Types::new(),
        },
        _ => Types::new(),
    }
}

pub(crate) struct ExternalImpl {
    pub target: String,
    pub methods: Vec<(String, Type, Span)>,
}

pub(crate) fn external_impls(
    file: &File,
    path: &Path,
    ctx: &crate::modules::Context,
    imports: Types,
) -> Result<Vec<ExternalImpl>> {
    let mut aliases = declared_types(file, path, ctx, imports)?;
    let mut out = Vec::new();
    for block in file
        .implementations
        .iter()
        .filter(|b| !file.aliases.contains_key(&b.target.name))
    {
        let id = match aliases.get(&block.target.name) {
            Some(Type::Named(n)) if n.owner == ctx.instance => n.id.clone(),
            Some(Type::Enum(e)) if e.id.starts_with(&format!("{}:", ctx.instance)) => e.id.clone(),
            _ => {
                return Err(Error::at(
                    block.target.span.clone(),
                    "impl requires a named struct or enum owned by this package",
                ));
            }
        };
        let method_scope = Types::from([
            (block.target.name.clone(), Type::Receiver),
            ("Self".into(), Type::Receiver),
        ]);
        let interface = block
            .contract_annotation()
            .map(|a| {
                resolve_scoped(
                    &a,
                    &Aliases::new(),
                    &mut aliases,
                    &mut BTreeSet::new(),
                    &method_scope,
                    None,
                )
            })
            .transpose()?;
        let contract = interface.as_ref().and_then(Type::contract_info).cloned();
        if interface.is_some() && contract.is_none() {
            return Err(Error::at(
                block.target.span.clone(),
                "impl requires an interface",
            ));
        }
        let mut methods = Vec::new();
        let sigs = interface.as_ref().map(requirements).unwrap_or_default();
        if let Some(contract) = &contract {
            for name in &contract.defaults {
                if !block.methods.iter().any(|m| &m.key.name == name)
                    && let Some(ty) = sigs.get(name)
                {
                    methods.push((
                        slot(Some(&contract.id), name),
                        ty.clone(),
                        block.target.span.clone(),
                    ));
                }
            }
        }
        let qualifier = contract.as_ref().map(|c| c.id.as_str());
        for method in &block.methods {
            let signature = match sigs.get(&method.key.name) {
                Some(signature) => signature.clone(),
                None => resolve_scoped(
                    &interfaces::method_annotation(method),
                    &Aliases::new(),
                    &mut aliases,
                    &mut BTreeSet::new(),
                    &method_scope,
                    None,
                )?,
            };
            methods.push((
                slot(qualifier, &method.key.name),
                signature,
                method.key.span.clone(),
            ));
        }
        out.push(ExternalImpl {
            target: id,
            methods,
        });
    }
    Ok(out)
}

impl Type {
    pub(crate) fn contract_info(&self) -> Option<&ContractInfo> {
        match self {
            Self::Contract(info, _) => Some(info),
            Self::Constraints(_, body)
            | Self::Template(_, _, body)
            | Self::View(_, body)
            | Self::Applied(body, _) => body.contract_info(),
            _ => None,
        }
    }
    pub(crate) fn contract_id(&self) -> Option<&str> {
        self.contract_info().map(|c| c.id.as_str())
    }
    pub(crate) fn enum_data(&self) -> Option<&EnumType> {
        match self {
            Type::Enum(e) => Some(e),
            Type::Named(n) => n.data.enum_data(),
            _ => None,
        }
    }
}

impl EnumType {
    pub(super) fn common_fields(&self) -> Types {
        let mut variants = self.variants.values();
        let Some(first) = variants.next() else {
            return Types::new();
        };
        let mut common = first.clone();
        for fields in variants {
            common.retain(|name, current| {
                let Some(other) = fields.get(name) else {
                    return false;
                };
                if satisfies(current, other) {
                    true
                } else if satisfies(other, current) {
                    *current = other.clone();
                    true
                } else {
                    false
                }
            });
        }
        common
    }
}

impl NamedType {
    pub(crate) fn bind_self(&self, ty: &Type) -> Type {
        generics::substitute(
            ty,
            &Types::from([("Self".into(), Type::Named(Box::new(self.clone())))]),
        )
    }

    pub(super) fn has_method(&self, name: &str) -> bool {
        let encoded = slot(None, name);
        self.methods
            .keys()
            .any(|op| op.rsplit("::").next() == Some(&encoded))
    }
    pub(crate) fn choose(
        &self,
        contract: Option<&str>,
        name: &str,
    ) -> std::result::Result<(&String, &Type), String> {
        if contract.is_some()
            && let Some(pair) = self.methods.get_key_value(&slot(contract, name))
        {
            return Ok(pair);
        }
        let encoded = slot(None, name);
        let mut candidates = self
            .methods
            .iter()
            .filter(|(k, _)| k.rsplit("::").next() == Some(&encoded));
        let first = candidates
            .next()
            .ok_or_else(|| format!("{} has no method {name}", self.name))?;
        if candidates.next().is_some() {
            return Err(format!(
                "ambiguous method {name} on {}; qualify the call with its interface",
                self.name
            ));
        }
        Ok(first)
    }

    pub(super) fn fields(&self) -> Types {
        self.contract_fields("")
    }

    pub(super) fn contract_fields(&self, contract: &str) -> Types {
        let mut fields = match &self.data {
            Type::Record(fs) => fs.clone(),
            Type::Enum(e) => e.common_fields(),
            _ => Types::new(),
        };
        let methods: Types = self
            .methods
            .keys()
            .filter_map(|slot| {
                let name = slot
                    .rsplit("::")
                    .next()?
                    .replace("%3A", ":")
                    .replace("%25", "%");
                let (_, ty) = self.choose(Some(contract), &name).ok()?;
                Some((name.to_owned(), ty.clone()))
            })
            .collect();
        if !methods.is_empty() {
            fields.insert("__methods".into(), Type::Record(methods));
        }
        fields
    }
}

impl Checker<'_> {
    pub(super) fn bound(&mut self, a: &Annotation) -> Result<Type> {
        match &a.form {
            TypeForm::Intersection(_) => self.annotation(a),
            _ => self.annotation(&Annotation {
                span: a.span.clone(),
                form: TypeForm::View(Box::new(a.clone())),
            }),
        }
    }

    pub(super) fn compile_impls(&mut self) -> Result<Option<String>> {
        let mut targets = BTreeMap::<String, Vec<String>>::new();
        for (name, table) in &self.defaults {
            if !self.file.interfaces.contains_key(name)
                || (self.context.root.is_none() && !self.file.public.contains(name))
            {
                continue;
            }
            for (key, origins) in table {
                if origins.len() == 1 {
                    let code = self
                        .with_defaults(format!("yaxDefault{}", origins.first().unwrap()), origins);
                    targets
                        .entry(name.clone())
                        .or_default()
                        .push(format!("{} = {code};", quote(key)));
                }
            }
        }
        let mut implemented = BTreeSet::new();
        for block in &self.file.implementations {
            let key = &block.target;
            if self.context.toolchain
                && self.path.ends_with("collections.yax")
                && block.contract.is_none()
            {
                let outer = self.type_scope.clone();
                let receiver = if block.generics.is_empty() {
                    self.annotation(&Annotation {
                        span: key.span.clone(),
                        form: TypeForm::Name(key.name.clone()),
                    })?
                } else {
                    let [binder] = block.generics.as_slice() else {
                        return Err(Error::at(key.span.clone(), "expected one type parameter"));
                    };
                    let [argument] = block.arguments.as_slice() else {
                        return Err(Error::at(key.span.clone(), "expected one type argument"));
                    };
                    let argument = match &argument.form {
                        TypeForm::Value(inner) => inner,
                        _ => argument,
                    };
                    if !matches!(&argument.form, TypeForm::Name(n) if n == &binder.name) {
                        return Err(Error::at(
                            argument.span.clone(),
                            "expected the receiver type parameter",
                        ));
                    }
                    let id = generics::parameter_ids(&block.generics);
                    generics::bind(&mut self.type_scope, &id);
                    let item = Box::new(Type::Param(id[0].clone()));
                    if key.name == "List" {
                        Type::List(item)
                    } else {
                        Type::Attrs(item)
                    }
                };
                for method in &block.methods {
                    let sig = self.method_signature(method, None)?;
                    let value = self.implementation(method, &receiver, &sig, &Types::new())?;
                    if self
                        .std_methods
                        .insert(method.key.name.clone(), (value.ty, value.nix))
                        .is_some()
                    {
                        return Err(Error::at(
                            method.key.span.clone(),
                            "duplicate standard library method",
                        ));
                    }
                }
                self.type_scope = outer;
                continue;
            }
            if !block.generics.is_empty()
                || (block.contract.is_none() && !block.arguments.is_empty())
            {
                return Err(Error::at(
                    key.span.clone(),
                    "only the toolchain standard library may implement built-in generic types",
                ));
            }
            let Some(Type::Named(n)) = self.aliases.get(&key.name).cloned() else {
                return Err(Error::at(
                    key.span.clone(),
                    "impl requires a named struct or enum owned by this package",
                ));
            };
            if n.owner != self.context.instance {
                return Err(Error::at(
                    key.span.clone(),
                    "impl requires a named struct or enum owned by this package",
                ));
            }
            let receiver = Type::Named(n.clone());
            (self.report_type)(&key.span, &receiver);
            let qualifier = block
                .contract
                .as_ref()
                .and_then(|k| self.aliases.get(&k.name))
                .and_then(Type::contract_id)
                .map(str::to_owned);
            if let Some(id) = &qualifier
                && !implemented.insert((n.id.clone(), id.clone()))
            {
                return Err(Error::at(
                    key.span.clone(),
                    format!("duplicate interface implementation for {}", n.name),
                ));
            }
            let outer = self.type_scope.clone();
            // Keep the declaration self-relative for default method dispatch.
            // Substitute the concrete type when checking the body.
            self.type_scope.insert("Self".into(), Type::Receiver);
            self.type_scope.insert(n.name.clone(), Type::Receiver);
            let interface = block
                .contract_annotation()
                .map(|a| self.annotation(&a))
                .transpose()?;
            self.type_scope = outer.clone();
            self.type_scope.insert("Self".into(), receiver.clone());
            let mut required = Types::new();
            if block.contract.is_some() && qualifier.is_none() {
                return Err(Error::at(key.span.clone(), "impl requires an interface"));
            }
            if let (Some(c), Some(contract)) = (&block.contract, &interface) {
                let info = contract.contract_info().unwrap();
                if info.associated.iter().ne(block.associated.keys()) {
                    return Err(Error::at(
                        c.span.clone(),
                        format!(
                            "{} expects associated types [{}], found [{}]",
                            c.name,
                            info.associated.join(", "),
                            block
                                .associated
                                .keys()
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    ));
                }
                if let Type::Applied(_, args) = contract {
                    for (name, ty) in info.associated.iter().zip(&args[block.arguments.len()..]) {
                        self.type_scope.insert(name.clone(), n.bind_self(ty));
                    }
                }
                (self.report_type)(&c.span, contract);
                let data = shape(contract);
                let Type::Record(fields) = data.as_ref() else {
                    return Err(Error::at(c.span.clone(), "expected an interface"));
                };
                let label = format!("impl {} for {}", c.name, n.name);
                let verify = |variant: &str, actual: &Types| -> Result<()> {
                    for (field, want) in fields.iter().filter(|(k, _)| *k != "__methods") {
                        match actual.get(field) {
                            Some(got) if satisfies(want, got) => (),
                            Some(got) => {
                                return Err(Error::at(
                                    key.span.clone(),
                                    format!(
                                        "{label}: {variant}.{field} has type {got}, expected {want}"
                                    ),
                                ));
                            }
                            None => {
                                return Err(Error::at(
                                    key.span.clone(),
                                    format!(
                                        "{label}: {variant} is missing field `{field}` required by {}",
                                        c.name
                                    ),
                                ));
                            }
                        }
                    }
                    Ok(())
                };
                match &n.data {
                    Type::Enum(e) => {
                        for (v, fs) in &e.variants {
                            verify(&format!("{}::{v}", n.name), fs)?;
                        }
                    }
                    Type::Record(fs) => verify(&n.name, fs)?,
                    _ => unreachable!(),
                }
                required = requirements(contract);
            }
            let entries = targets.entry(n.name.clone()).or_default();
            for m in &block.methods {
                let expected = required.remove(&m.key.name);
                if block.contract.is_some() && expected.is_none() {
                    return Err(Error::at(
                        m.key.span.clone(),
                        format!("{} is not declared by the interface", m.key.name),
                    ));
                }
                let expected = expected.map(|ty| n.bind_self(&ty));
                let sig = self.method_signature(m, expected.as_ref())?;
                let v = self.implementation(m, &receiver, &sig, &Types::new())?;
                let roots = std::mem::take(&mut self.referenced_defaults);
                let code = self.with_defaults(v.nix, &roots);
                let slot = slot(qualifier.as_deref(), &m.key.name);
                if self.context.toolchain {
                    self.std_methods
                        .insert(format!("{}::{slot}", n.name), (v.ty, code.clone()));
                }
                entries.push(format!("{} = {code};", quote(&slot)));
            }
            for (name, want) in required {
                let contract = interface.as_ref().unwrap();
                let info = contract.contract_info().unwrap();
                if info.defaults.contains(&name) && !n.methods.contains_key(&slot(None, &name)) {
                    let source = if let Some(origin) = block
                        .contract
                        .as_ref()
                        .and_then(|k| self.defaults.get(&k.name))
                        .and_then(|t| t.get(&name))
                        .and_then(|s| s.first())
                    {
                        self.with_defaults(
                            format!("yaxDefault{origin}"),
                            &BTreeSet::from([*origin]),
                        )
                    } else {
                        let path = self.provider_path(&info.owner, &info.source, &key.span)?;
                        format!("{path}.{}.{}", quote(&info.name), quote(&name))
                    };
                    if matches!(&want, Type::Function(r, _) if **r == Type::Unit) {
                        entries.push(format!(
                            "{} = {source};",
                            quote(&slot(qualifier.as_deref(), &name))
                        ));
                        continue;
                    }
                    let view = Type::View(info.name.clone(), Box::new(contract.clone()));
                    let boxed = self.adapt(
                        Value::new(receiver.clone(), "r".into()),
                        Some(&view),
                        &key.span,
                    )?;
                    entries.push(format!(
                        "{} = r: {source} {}; ",
                        quote(&slot(qualifier.as_deref(), &name)),
                        boxed.nix
                    ));
                    continue;
                }
                let (_, sig) = n.choose(qualifier.as_deref(), &name).map_err(|_| {
                    Error::at(
                        key.span.clone(),
                        format!("{} is missing required method {name}", n.name),
                    )
                })?;
                if !generics::equivalent(&want, sig) {
                    return Err(Error::at(
                        key.span.clone(),
                        format!("incompatible signature for method {name}"),
                    ));
                }
            }
            self.type_scope = outer;
        }
        Ok((!targets.is_empty()).then(|| {
            format!(
                "{{ {} }}",
                targets
                    .into_iter()
                    .map(|(k, vs)| format!("{} = {{ {} }};", quote(&k), vs.join(" ")))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        }))
    }

    fn method_path(&mut self, n: &NamedType, slot: &str, span: &Span) -> Result<String> {
        self.provider_path(&n.owner, n.providers.get(slot).unwrap_or(&n.source), span)
    }
    pub(super) fn provider_path(
        &mut self,
        owner: &str,
        provider: &Path,
        span: &Span,
    ) -> Result<String> {
        if owner == crate::stdlib::OWNER {
            return Ok(format!("({})", crate::stdlib::methods(provider)?));
        }
        let source = if self.context.root.is_none() && owner.is_empty() {
            provider.to_path_buf()
        } else {
            let root = self
                .context
                .package_roots
                .get(owner)
                .or_else(|| {
                    (owner == self.context.instance)
                        .then_some(self.context.root.as_ref())
                        .flatten()
                })
                .ok_or_else(|| {
                    Error::at(
                        span.clone(),
                        "no native Yax implementation for this package",
                    )
                })?;
            if provider
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
            {
                return Err(Error::at(
                    span.clone(),
                    "invalid implementation module path",
                ));
            }
            root.join(provider)
        };
        if owner == self.context.instance && source != self.path {
            self.method_sources.insert(source.clone());
        }
        let output = if source == self.path {
            self.output
        } else {
            &source
        };
        Ok(self.context.import_yax(&nix_path(
            self.out_dir,
            &output.with_extension("yax-methods.nix"),
        )))
    }

    fn method_code(&mut self, n: &NamedType, slot: &str, span: &Span) -> Result<String> {
        if n.owner == crate::stdlib::OWNER {
            return crate::stdlib::option_method(&n.name, slot, span);
        }
        Ok(format!(
            "{}.{}.{}",
            self.method_path(n, slot, span)?,
            quote(&n.name),
            quote(slot)
        ))
    }

    fn concrete_result(ty: &Type, receiver: &Type) -> Type {
        match ty {
            Type::Receiver => receiver.clone(),
            Type::Function(arg, result) => function(
                Self::concrete_result(arg, receiver),
                Self::concrete_result(result, receiver),
            ),
            Type::List(item) => Type::List(Box::new(Self::concrete_result(item, receiver))),
            Type::Attrs(item) => Type::Attrs(Box::new(Self::concrete_result(item, receiver))),
            Type::Poly(params, body) => {
                generics::poly(params, Self::concrete_result(body, receiver))
            }
            _ => ty.clone(),
        }
    }
    pub(super) fn associated_method(
        &mut self,
        n: &NamedType,
        key: &AttributeKey,
    ) -> Result<(Type, String)> {
        let (slot, sig) = n
            .choose(None, &key.name)
            .map_err(|m| Error::at(key.span.clone(), m))?;
        let Type::Function(receiver, bound) = sig else {
            return Err(Error::at(
                key.span.clone(),
                "invalid associated method signature",
            ));
        };
        if **receiver != Type::Unit {
            return Err(Error::at(
                key.span.clone(),
                format!("{} needs a self receiver", key.name),
            ));
        }
        let ty = n.bind_self(bound);
        let code = self.method_code(n, slot, &key.span)?;
        (self.report_type)(&key.span, &ty);
        Ok((ty, format!("({code} null)")))
    }

    pub(super) fn named_method(
        &mut self,
        n: &NamedType,
        value: &Value,
        contract: Option<&str>,
        key: &AttributeKey,
        access: MethodAccess,
    ) -> Result<(Type, String)> {
        let (slot, signature) = n
            .choose(contract, &key.name)
            .map_err(|m| Error::at(key.span.clone(), m))?;
        let Type::Function(receiver, bound) = signature else {
            return Err(Error::at(key.span.clone(), "invalid method signature"));
        };
        if **receiver == Type::Unit {
            return Err(Error::at(
                key.span.clone(),
                format!("use {}::{} for an associated method", n.name, key.name),
            ));
        }
        let code = self.method_code(n, slot, &key.span)?;
        let bound = Self::concrete_result(bound, &value.ty);
        let (ty, code) = if access == MethodAccess::Bound {
            (bound.clone(), format!("({code} {})", value.nix))
        } else {
            (generics::unbound(value.ty.clone(), &bound), code)
        };
        (self.report_type)(&key.span, &ty);
        Ok((ty, code))
    }

    pub(super) fn qualified(
        &mut self,
        target: Option<&AttributeKey>,
        contract: &AttributeKey,
        key: &AttributeKey,
        receiver: &Expr,
        env: &Types,
    ) -> Result<(Type, String)> {
        let view = self.bound(&Annotation {
            span: contract.span.clone(),
            form: TypeForm::Name(contract.name.clone()),
        })?;
        let value = self.expr(receiver, env)?;
        if let Some(key) = target
            && !self
                .aliases
                .get(&key.name)
                .is_some_and(|t| matches!(t, Type::Named(_)) && *t == value.ty)
        {
            return Err(Error::at(
                key.span.clone(),
                format!("expected concrete {}, found {}", key.name, value.ty),
            ));
        }
        expect(&view, &value, &receiver.span)?;
        let methods = requirements(&view);
        let Some(Type::Function(_, bound)) = methods.get(&key.name) else {
            return Err(Error::at(
                key.span.clone(),
                format!("{} has no method {}", contract.name, key.name),
            ));
        };
        let (ty, code) = if let Type::Named(n) = &value.ty {
            self.named_method(n, &value, view.contract_id(), key, MethodAccess::Bound)?
        } else {
            let boxed = self.adapt(value, Some(&view), &receiver.span)?;
            (
                *bound.clone(),
                format!(
                    "(let receiver = {}; in receiver.__methods.{} receiver)",
                    boxed.nix,
                    quote(&key.name)
                ),
            )
        };
        if let Type::Function(arg, result) = &ty
            && **arg == Type::Unit
        {
            return Ok((*result.clone(), format!("({code} null)")));
        }
        Ok((ty, code))
    }

    /// Instantiate a polymorphic Nix function at the boundary where the caller
    /// knows the receiver. The public function keeps its ordinary Nix arity.
    pub(super) fn specialized_code(
        &mut self,
        code: &str,
        ty: &Type,
        vars: &Types,
        span: &Span,
    ) -> Result<String> {
        self.convert_bounds(code, ty, vars, span, false)
    }

    fn convert_bounds(
        &mut self,
        code: &str,
        ty: &Type,
        vars: &Types,
        span: &Span,
        incoming: bool,
    ) -> Result<String> {
        match ty {
            Type::Contract(_, body) | Type::Constraints(_, body) => {
                self.convert_bounds(code, body, vars, span, incoming)
            }
            Type::Bound(id, bound) if let Some(actual) = vars.get(id) => {
                if !accepts(bound, actual) {
                    return Err(Error::at(
                        span.clone(),
                        format!("{actual} does not satisfy {bound}"),
                    ));
                }
                if incoming {
                    let v =
                        self.adapt(Value::new(actual.clone(), code.into()), Some(bound), span)?;
                    Ok(v.nix)
                } else if let Type::Named(_) = actual {
                    Ok(format!("(builtins.removeAttrs ({code}) [ \"__methods\" ])"))
                } else {
                    Ok(code.into())
                }
            }
            Type::Function(arg, result) => {
                let converted = self.convert_bounds("argument", arg, vars, span, !incoming)?;
                let call = format!("(f {converted})");
                let body = self.convert_bounds(&call, result, vars, span, incoming)?;
                if converted == "argument" && body == call {
                    Ok(code.into())
                } else {
                    Ok(format!("((f: argument: {body}) ({code}))"))
                }
            }
            Type::Attrs(item) | Type::List(item) => {
                let val = self.convert_bounds("item", item, vars, span, incoming)?;
                if val == "item" {
                    Ok(code.into())
                } else {
                    let map = if matches!(ty, Type::Attrs(_)) {
                        "builtins.mapAttrs (_: item:"
                    } else {
                        "builtins.map (item:"
                    };
                    Ok(format!("({map} {val}) ({code}))"))
                }
            }
            Type::Record(fields) | Type::OpenRecord(fields) | Type::Pattern { fields, .. } => {
                let mut entries = String::new();
                for (key, field) in fields {
                    let access = format!("r.{}", quote(key));
                    let val = self.convert_bounds(&access, field, vars, span, incoming)?;
                    if val != access {
                        entries.push_str(&format!(
                            " // (if r ? {} then {{ {}={val}; }} else {{}})",
                            quote(key),
                            quote(key)
                        ));
                    }
                }
                if entries.is_empty() {
                    Ok(code.into())
                } else {
                    Ok(format!("((r: r{entries}) ({code}))"))
                }
            }
            _ => Ok(code.into()),
        }
    }

    pub(super) fn adapt(
        &mut self,
        mut value: Value,
        expected: Option<&Type>,
        span: &Span,
    ) -> Result<Value> {
        let Some(expected) = expected else {
            return Ok(value);
        };
        if &value.ty == expected {
            return Ok(value);
        }
        if let (Type::Record(fields), Type::Attrs(want)) = (&value.ty, expected) {
            let wanted = fields.keys().map(|k| (k.clone(), *want.clone())).collect();
            return self.adapt(value, Some(&Type::Record(wanted)), span);
        }
        let items = match (&value.ty, expected) {
            (Type::List(actual), Type::List(want)) => Some((actual, want, false)),
            (Type::Attrs(actual), Type::Attrs(want)) => Some((actual, want, true)),
            _ => None,
        };
        if let Some((actual, want, attrs)) = items {
            let item = self.adapt(Value::new(*actual.clone(), "item".into()), Some(want), span)?;
            if item.nix != "item" || item.ty != **actual {
                if attrs {
                    value.nix =
                        format!("(builtins.mapAttrs (_: item: {}) {})", item.nix, value.nix);
                    value.ty = Type::Attrs(Box::new(item.ty));
                } else {
                    value.nix = format!("(builtins.map (item: {}) {})", item.nix, value.nix);
                    value.ty = Type::List(Box::new(item.ty));
                }
            }
            return Ok(value);
        }
        if let Type::Intersection(parts, _) = expected {
            let mut tables = Vec::new();
            for part in parts {
                let view = if let Type::Contract(info, _) = part {
                    Type::View(info.name.clone(), Box::new(part.clone()))
                } else {
                    part.clone()
                };
                let adapted = self.adapt(
                    Value::new(value.ty.clone(), "receiver".into()),
                    Some(&view),
                    span,
                )?;
                if !requirements(&view).is_empty() {
                    tables.push(format!("({}).__methods", adapted.nix));
                }
            }
            expect(expected, &value, span)?;
            if !tables.is_empty() {
                value.nix = format!(
                    "((receiver: receiver // {{__methods= {};}}) ({}))",
                    tables.join(" // "),
                    value.nix
                );
            }
            value.ty = expected.clone();
            return Ok(value);
        }
        if let Type::Record(required)
        | Type::OpenRecord(required)
        | Type::Pattern {
            fields: required, ..
        } = expected
            && let Type::Record(actual) = &value.ty
        {
            let mut fields = actual.clone();
            let mut updates = String::new();
            for (key, want) in required {
                let Some(got) = actual.get(key) else { continue };
                let access = format!("r.{}", quote(key));
                let member =
                    self.adapt(Value::new(got.clone(), access.clone()), Some(want), span)?;
                if member.nix != access {
                    updates.push_str(&format!("{}={}; ", quote(key), member.nix));
                }
                fields.insert(key.clone(), member.ty);
            }
            if !updates.is_empty() {
                value.nix = format!("((r: r // {{ {updates} }}) ({}))", value.nix);
            }
            value.ty = Type::Record(fields);
            return Ok(value);
        }
        let contract = match expected {
            Type::View(..) => expected,
            Type::Bound(_, contract) => {
                if !accepts(contract, &value.ty) {
                    return Err(Error::at(
                        span.clone(),
                        format!("expected {contract}, found {}", value.ty),
                    ));
                }
                return Ok(value);
            }
            _ => return Ok(value),
        };
        if !accepts(contract, &value.ty) {
            return Err(Error::at(
                span.clone(),
                format!("expected {contract}, found {}", value.ty),
            ));
        }
        let needs_guard = !satisfies(contract, &value.ty);
        if matches!(value.ty, Type::Record(_)) {
            value = self.adapt(value, Some(shape(contract).as_ref()), span)?;
        }
        if let Type::Named(n) = &value.ty {
            let qualifier = contract.contract_id();
            let mut table = String::new();
            for key in n.methods.keys().filter(|s| s.contains("::")) {
                table.push_str(&format!(
                    "{} = {}; ",
                    quote(key),
                    self.method_code(n, key, span)?
                ));
            }
            for name in requirements(contract).keys() {
                let (slot, _) = n
                    .choose(qualifier, name)
                    .map_err(|m| Error::at(span.clone(), m))?;
                table.push_str(&format!(
                    "{} = {}; ",
                    quote(name),
                    self.method_code(n, slot, span)?
                ));
            }
            if !table.is_empty() {
                value.nix = format!("({} // {{ __methods = {{ {table} }}; }})", value.nix);
            }
        }
        if matches!(value.ty, Type::View(..) | Type::Intersection(..))
            && value.ty != *expected
            && let Some(id) = contract.contract_id()
        {
            let mut entries = String::new();
            for name in requirements(contract).keys() {
                entries.push_str(&format!(
                    "{} = r.__methods.{} or r.__methods.{}; ",
                    quote(name),
                    quote(&slot(Some(id), name)),
                    quote(name)
                ));
            }
            if !entries.is_empty() {
                value.nix = format!(
                    "((r: r // {{__methods=r.__methods // {{ {entries} }};}}) ({}))",
                    value.nix
                );
            }
        }
        if needs_guard {
            value.nix = guard(
                &value.nix,
                contract,
                &self.label(span, "interface argument"),
            );
        }
        value.ty = expected.clone();
        Ok(value)
    }
}
