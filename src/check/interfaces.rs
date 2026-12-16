use super::*;

type Candidates = BTreeMap<String, BTreeSet<usize>>;
pub(crate) type Defaults = BTreeMap<String, Candidates>;

fn annotation(span: &Span, form: TypeForm) -> Annotation {
    Annotation {
        span: span.clone(),
        form,
    }
}

fn dynamic(span: &Span) -> Annotation {
    annotation(span, TypeForm::Name("Dyn".into()))
}

fn arrow(arg: Annotation, result: Annotation) -> Annotation {
    let span = arg.span.clone();
    annotation(&span, TypeForm::Function(Box::new(arg), Box::new(result)))
}

// The receiver slot of an interface signature is self-relative. The selector
// supplies the structural receiver type after the enclosing record is known.
pub(super) fn method_annotation(method: &Method) -> Annotation {
    let span = &method.key.span;
    let mut sig = method.result.clone().unwrap_or_else(|| dynamic(span));
    if method.params.is_empty() {
        sig = arrow(annotation(span, TypeForm::Unit), sig);
    }
    for p in method.params.iter().rev() {
        sig = arrow(
            p.annotation.clone().unwrap_or_else(|| dynamic(&p.key.span)),
            sig,
        );
    }
    if !method.generics.is_empty() {
        sig = annotation(span, TypeForm::Poly(method.generics.clone(), Box::new(sig)));
    }
    let receiver = match &method.receiver {
        Some(span) => annotation(span, TypeForm::Receiver),
        None => annotation(span, TypeForm::Unit),
    };
    arrow(receiver, sig)
}

pub(super) fn interface_annotation(interface: &Interface, mut id: ContractInfo) -> Annotation {
    id.associated.clone_from(&interface.associated);
    let span = &interface.key.span;
    let mut fields: BTreeMap<_, _> = interface
        .fields
        .iter()
        .map(|(k, t)| (k.name.clone(), t.clone()))
        .collect();
    let mut table = BTreeMap::new();
    for method in &interface.methods {
        table.insert(method.key.name.clone(), method_annotation(method));
    }
    if !table.is_empty() {
        fields.insert(
            "__methods".into(),
            annotation(span, TypeForm::Record(table)),
        );
    }
    let mut parts: Vec<_> = interface
        .parents
        .iter()
        .map(|(p, args)| {
            annotation(
                &p.span,
                if args.is_empty() {
                    TypeForm::Name(p.name.clone())
                } else {
                    TypeForm::Apply(p.clone(), args.clone())
                },
            )
        })
        .collect();
    parts.push(annotation(span, TypeForm::Record(fields)));
    let body = annotation(span, TypeForm::Merge(parts));
    let body = annotation(span, TypeForm::Contract(Box::new(id), Box::new(body)));
    if interface.generics.is_empty() {
        body
    } else {
        annotation(
            span,
            TypeForm::Template(
                interface.key.clone(),
                interface.generics.clone(),
                Box::new(body),
            ),
        )
    }
}

pub(super) fn merge_shapes(fields: &mut Types, next: Types, span: &Span) -> Result<()> {
    for (name, value) in next {
        if let Some(previous) = fields.get_mut(&name) {
            if let ("__methods", Type::Record(methods), Type::Record(new)) =
                (name.as_str(), &mut *previous, &value)
            {
                for (key, ty) in new {
                    if methods
                        .insert(key.clone(), ty.clone())
                        .is_some_and(|old| !generics::equivalent(&old, ty))
                    {
                        return Err(Error::at(
                            span.clone(),
                            format!("incompatible signatures for method {key}"),
                        ));
                    }
                }
            } else if !generics::equivalent(previous, &value) {
                return Err(Error::at(
                    span.clone(),
                    format!("incompatible requirements for field {name}"),
                ));
            }
        } else {
            fields.insert(name, value);
        }
    }
    Ok(())
}

pub(super) fn inherit_defaults(
    name: &str,
    interfaces: &BTreeMap<String, Interface>,
    cache: &mut Defaults,
    active: &mut BTreeSet<String>,
    supersedes: &mut BTreeMap<usize, BTreeSet<usize>>,
) -> Result<()> {
    if cache.contains_key(name) {
        return Ok(());
    }
    let interface = &interfaces[name];
    if !active.insert(name.to_owned()) {
        return Err(Error::at(
            interface.key.span.clone(),
            format!("cyclic interface inheritance at {name}"),
        ));
    }
    let mut methods = Candidates::new();
    for (parent, _) in &interface.parents {
        if !interfaces.contains_key(&parent.name) && !cache.contains_key(&parent.name) {
            return Err(Error::at(
                parent.span.clone(),
                format!("unknown parent interface {}", parent.name),
            ));
        }
        inherit_defaults(&parent.name, interfaces, cache, active, supersedes)?;
        for (key, origins) in &cache[&parent.name] {
            methods.entry(key.clone()).or_default().extend(origins);
        }
    }
    // A more specific override also wins when the ancestor comes through
    // another side of a diamond. Unrelated implementations remain ambiguous.
    for candidates in methods.values_mut() {
        let shadowed: BTreeSet<_> = candidates
            .iter()
            .flat_map(|id| &supersedes[id])
            .copied()
            .collect();
        candidates.retain(|id| !shadowed.contains(id));
    }
    for method in &interface.methods {
        let inherited = methods.entry(method.key.name.clone()).or_default();
        if method.body.is_some() {
            let mut replaced = inherited.clone();
            for ancestor in inherited.iter() {
                replaced.extend(&supersedes[ancestor]);
            }
            supersedes.insert(method.key.span.start, replaced);
            *inherited = BTreeSet::from([method.key.span.start]);
        } else {
            inherited.clear();
        }
    }
    active.remove(name);
    cache.insert(name.to_owned(), methods);
    Ok(())
}

pub(super) fn function(arg: Type, result: Type) -> Type {
    Type::Function(Box::new(arg), Box::new(result))
}

pub(super) struct Signature {
    constraints: Types,
    generics: Vec<String>,
    params: Vec<Type>,
    result: Type,
}
impl Signature {
    pub(super) fn bound(&self) -> Type {
        generics::poly(
            &self.generics,
            generics::constrained(self.constraints.clone(), self.body_type()),
        )
    }
    fn body_type(&self) -> Type {
        if self.params.is_empty() {
            return function(Type::Unit, self.result.clone());
        }
        self.params
            .iter()
            .rev()
            .fold(self.result.clone(), |result, arg| {
                function(arg.clone(), result)
            })
    }
}

// Infer the fields needed while checking the method body. Extraction separately
// requires the concrete identity of the object that supplied the method.
fn inferred_receiver(method: &Method, fields: &Types) -> Type {
    let mut uses = BTreeSet::new();
    free_variables(method.body.as_ref().unwrap(), &mut uses);
    let mut required = Types::new();
    let mut methods = Types::new();
    for (_, access) in uses.into_iter().filter(|(name, _)| *name == "self") {
        match access {
            Access::Value => return Type::OpenRecord(fields.clone()),
            Access::Field(path, ..) => {
                let name = path[0];
                if let Some(ty) = fields.get(name) {
                    required.insert(name.to_owned(), ty.clone());
                }
            }
            Access::Method(name) => {
                if let Some(Type::Record(table)) = fields.get("__methods")
                    && let Some(sig) = table.get(name)
                {
                    methods.insert(name.to_owned(), sig.clone());
                }
            }
        }
    }
    if !methods.is_empty() {
        required
            .entry("__methods".into())
            .or_insert(Type::Record(methods));
    }
    Type::OpenRecord(required)
}

impl Checker<'_> {
    pub(super) fn method_signature(
        &mut self,
        method: &Method,
        required: Option<&Type>,
    ) -> Result<Signature> {
        if let Some(Type::Function(receiver, _)) = required
            && method.receiver.is_none() != (**receiver == Type::Unit)
        {
            return Err(Error::at(
                method.key.span.clone(),
                format!("receiver mismatch for {}", method.key.name),
            ));
        }
        let expected = required.and_then(|sig| match sig {
            Type::Function(_, bound) => Some(bound.as_ref()),
            _ => None,
        });
        let inherited_bounds = expected
            .and_then(|t| match t {
                Type::Poly(_, body) => Some(generics::constraints(body)),
                _ => None,
            })
            .unwrap_or_default();
        let (inherited, body) = expected.map(generics::parts).unwrap_or((&[], &Type::Dyn));
        let ids = if method.generics.is_empty() {
            inherited.to_vec()
        } else {
            generics::parameter_ids(&method.generics)
        };
        if expected.is_some() {
            generics::arity(inherited.len(), ids.len(), &method.key.span)?;
        }
        let vars = inherited
            .iter()
            .cloned()
            .zip(ids.iter().cloned().map(Type::Param))
            .collect();
        let body = generics::substitute(body, &vars);
        let mut expected = expected.map(|_| &body);
        let outer = self.type_scope.clone();
        let (local, mut constraints) = bound_scope(
            &method.generics,
            &self.definitions,
            &mut self.aliases,
            &mut BTreeSet::new(),
            &outer,
        )?;
        self.type_scope = local;
        if method.generics.is_empty() {
            constraints = inherited_bounds;
            generics::bind(&mut self.type_scope, &ids);
            for (id, b) in &constraints {
                self.type_scope.insert(
                    parameter_name(id).into(),
                    Type::Bound(id.clone(), Box::new(b.clone())),
                );
            }
        }
        let mut params = Vec::new();
        for p in &method.params {
            let inherited = match expected {
                Some(Type::Function(arg, result)) => {
                    expected = Some(result);
                    Some(arg.as_ref())
                }
                _ => None,
            };
            let ty = match &p.annotation {
                Some(a) => self.annotation(a)?,
                None => inherited.cloned().unwrap_or(Type::Dyn),
            };
            params.push(ty);
        }
        if method.params.is_empty()
            && let Some(Type::Function(unit, result)) = expected
            && **unit == Type::Unit
        {
            expected = Some(result);
        }
        let result = match &method.result {
            Some(a) => self.annotation(a)?,
            None => expected.cloned().unwrap_or(Type::Dyn),
        };
        self.type_scope = outer;
        let sig = Signature {
            constraints,
            generics: ids,
            params,
            result,
        };
        if let Some(Type::Function(_, bound)) = required
            && !generics::equivalent(bound, &sig.bound())
        {
            return Err(Error::at(
                method.key.span.clone(),
                format!("incompatible signature for method {}", method.key.name),
            ));
        }
        Ok(sig)
    }

    pub(super) fn implementation(
        &mut self,
        method: &Method,
        receiver: &Type,
        sig: &Signature,
        env: &Types,
    ) -> Result<Value> {
        let mut local = env.clone();
        if let Some(span) = &method.receiver {
            local.insert("self".into(), receiver.clone());
            (self.report_type)(span, receiver);
        }
        for (p, ty) in method.params.iter().zip(&sig.params) {
            local.insert(p.key.name.clone(), ty.clone());
            (self.report_type)(&p.key.span, ty);
        }
        let body = method.body.as_ref().unwrap();
        let outer = self.type_scope.clone();
        generics::bind(&mut self.type_scope, &sig.generics);
        for (id, b) in &sig.constraints {
            self.type_scope.insert(
                parameter_name(id).into(),
                Type::Bound(id.clone(), Box::new(b.clone())),
            );
        }
        let value = self.expr_expected(body, &local, Some(&sig.result))?;
        self.type_scope = outer;
        expect(&sig.result, &value, &body.span)?;
        let label = self.label(&method.key.span, &method.key.name);
        let mut code = guard(&value.nix, &sig.result, &label);
        let inferred = Signature {
            constraints: sig.constraints.clone(),
            generics: sig.generics.clone(),
            params: sig.params.clone(),
            result: if sig.result == Type::Dyn && method.result.is_none() {
                value.ty
            } else {
                sig.result.clone()
            },
        };
        if inferred.params.is_empty() {
            code = format!("(_unit: {code})");
        }
        for (p, ty) in method.params.iter().zip(&sig.params).rev() {
            let checked = guard("raw", ty, &self.label(&p.key.span, &p.key.name));
            code = format!("(raw: let yax_{} = {checked}; in {code})", p.key.name);
        }
        if method.receiver.is_none() {
            let ty = function(Type::Unit, inferred.bound());
            (self.report_type)(&method.key.span, &ty);
            return Ok(Value::new(ty, format!("(_: {code})")));
        }
        let checked = guard("rawSelf", receiver, &format!("{label}.self"));
        let ty = function(receiver.clone(), inferred.bound());
        (self.report_type)(&method.key.span, &ty);
        Ok(Value::new(
            ty,
            format!("(rawSelf: let yax_self = {checked}; in {code})"),
        ))
    }

    fn declared_receiver(&self, name: &str) -> Type {
        match &self.aliases[name] {
            s @ Type::Template(_, params, _) => Type::Applied(
                Box::new(s.clone()),
                params
                    .iter()
                    .map(|id| match s {
                        Type::Template(_, _, body)
                            if let Some(bound) = generics::constraints(body).get(id) =>
                        {
                            Type::Bound(id.clone(), Box::new(bound.clone()))
                        }
                        _ => Type::Param(id.clone()),
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    // Follow the same inheritance edge that contributed this default, carrying
    // the child's actual arguments into each successive parent.
    fn default_receiver(&mut self, name: &str, instance: &Type, origin: usize) -> Result<Type> {
        let interface = &self.file.interfaces[name];
        if interface.methods.iter().any(|m| m.key.span.start == origin) {
            return Ok(instance.clone());
        }
        for (parent, args) in &interface.parents {
            if !self.defaults[&parent.name]
                .values()
                .any(|origins| origins.contains(&origin))
            {
                continue;
            }
            let outer = self.type_scope.clone();
            if let Type::Applied(_, actual) = instance {
                self.type_scope.extend(
                    interface
                        .generics
                        .iter()
                        .zip(actual)
                        .map(|(p, a)| (p.name.clone(), a.clone())),
                );
            }
            let schema = self.aliases[&parent.name].clone();
            let ty = if args.is_empty() {
                schema
            } else {
                let args = args
                    .iter()
                    .map(|a| self.annotation(a))
                    .collect::<Result<_>>()?;
                generics::apply(&schema, args, &parent.span)?
            };
            self.type_scope = outer;
            return self.default_receiver(&parent.name, &ty, origin);
        }
        unreachable!("inheritance graph records the declaring interface")
    }

    pub(super) fn check_defaults(&mut self) -> Result<()> {
        for (name, iface) in &self.file.interfaces {
            let receiver = self.declared_receiver(name);
            let outer = self.type_scope.clone();
            (self.type_scope, _) = bound_scope(
                &iface.generics,
                &self.definitions,
                &mut self.aliases,
                &mut BTreeSet::new(),
                &outer,
            )?;
            self.type_scope.insert("Self".into(), Type::Receiver);
            (self.report_type)(&iface.key.span, &receiver);
            let shape = generics::shape(&receiver);
            let Type::Record(shape) = shape.as_ref() else {
                unreachable!()
            };
            for (key, _) in &iface.fields {
                (self.report_type)(&key.span, &shape[&key.name]);
            }
            for (parent, _) in &iface.parents {
                (self.report_type)(&parent.span, &self.aliases[&parent.name]);
            }
            for method in &iface.methods {
                let sig = self.method_signature(method, None)?;
                if let Some(span) = &method.receiver {
                    (self.report_type)(span, &receiver);
                }
                for (p, ty) in method.params.iter().zip(&sig.params) {
                    (self.report_type)(&p.key.span, ty);
                }
                let ty = if method.receiver.is_some() {
                    function(receiver.clone(), sig.bound())
                } else {
                    sig.bound()
                };
                (self.report_type)(&method.key.span, &ty);
                if method.body.is_some() {
                    let value = self.implementation(method, &receiver, &sig, &Types::new())?;
                    self.compiled_defaults.insert(
                        method.key.span.start,
                        (value.nix, std::mem::take(&mut self.referenced_defaults)),
                    );
                }
            }
            self.type_scope = outer;
        }
        Ok(())
    }

    pub(super) fn with_defaults(&self, code: String, roots: &BTreeSet<usize>) -> String {
        if roots.is_empty() {
            return code;
        }
        let mut pending: Vec<_> = roots.iter().copied().collect();
        let mut emitted = BTreeSet::new();
        let mut bindings = String::new();
        while let Some(origin) = pending.pop() {
            if emitted.insert(origin) {
                let (body, dependencies) = &self.compiled_defaults[&origin];
                bindings.push_str(&format!("yaxDefault{origin} = {body}; "));
                pending.extend(dependencies);
            }
        }
        format!("(let {bindings}in {code})")
    }

    pub(super) fn record(
        &mut self,
        record: &Record,
        env: &Types,
        span: &Span,
        expected: Option<&Type>,
    ) -> Result<(Type, String)> {
        let declared = record
            .constructor
            .as_ref()
            .and_then(|k| self.aliases.get(&k.name))
            .cloned();
        let context = match declared.as_ref() {
            Some(Type::Template(..)) => None,
            Some(ty) => Some(ty),
            None => expected,
        };
        let (mut fields, mut entries_nix) = self.record_fields(&record.fields, env, context)?;
        if let Some(Type::Named(target)) = &declared
            && target.id == crate::stdlib::OPT
        {
            if !record.methods.is_empty()
                || !record.arguments.is_empty()
                || !fields.contains_key("policy")
                || fields
                    .keys()
                    .any(|k| !matches!(k.as_str(), "policy" | "default" | "description"))
            {
                return Err(Error::at(
                    span.clone(),
                    "Opt requires policy and accepts optional default and description",
                ));
            }
            let (_, write, _) = config::policy_signature(&fields["policy"]).ok_or_else(|| {
                Error::at(
                    span.clone(),
                    "Opt.policy must implement OptionPolicy<Write, Read>",
                )
            })?;
            for (name, expected) in [("default", write), ("description", Type::String)] {
                if let Some(actual) = fields.get(name)
                    && !accepts(&expected, actual)
                {
                    let location = record
                        .fields
                        .iter()
                        .find(|(p, _)| p[0].name == name)
                        .map_or(span, |(_, e)| &e.span);
                    return Err(Error::at(
                        location.clone(),
                        format!("option {name} expects {expected}, found {actual}"),
                    ));
                }
            }
            let mut ty = target.clone();
            ty.data = Type::Record(fields);
            return Ok((Type::Named(ty), format!("{{ {entries_nix}}}")));
        }
        if let Some(key) = &record.constructor
            && let Some(Type::Named(target)) = self.aliases.get(&key.name)
        {
            let Type::Record(required) = &target.data else {
                return Err(Error::at(
                    key.span.clone(),
                    "use an enum variant constructor",
                ));
            };
            generics::arity(0, record.arguments.len(), &key.span)?;
            if !record.methods.is_empty() || required.keys().ne(fields.keys()) {
                return Err(Error::at(
                    span.clone(),
                    format!(
                        "{} requires exactly the declared fields: {}",
                        target.name,
                        required.keys().cloned().collect::<Vec<_>>().join(", ")
                    ),
                ));
            }
            let ty = Type::Named(target.clone());
            let value = Value::new(Type::Record(fields), format!("{{ {entries_nix}}}"));
            expect(&target.data, &value, span)?;
            (self.report_type)(&key.span, &ty);
            return Ok((
                ty,
                guard(&value.nix, &target.data, &self.label(span, &key.name)),
            ));
        }
        if record.constructor.is_none() && record.methods.is_empty() {
            return Ok((Type::Record(fields), format!("{{ {entries_nix}}}")));
        }
        if fields.contains_key("__methods") {
            return Err(Error::at(
                span.clone(),
                "explicit __methods conflicts with method declarations or interface construction",
            ));
        }
        let mut contract = None;
        let mut defaults = Candidates::new();
        let mut table = Types::new();
        if let Some(key) = &record.constructor {
            defaults = self.defaults.get(&key.name).cloned().ok_or_else(|| {
                Error::at(
                    key.span.clone(),
                    format!("unknown interface constructor {}", key.name),
                )
            })?;
            let schema = self.aliases[&key.name].clone();
            let shape = if let Type::Template(_, ps, body) = &schema {
                let args = if record.arguments.is_empty() {
                    let expanded = shape(body);
                    let Type::Record(required) = expanded.as_ref() else {
                        unreachable!()
                    };
                    let mut vars = Types::new();
                    for (keys, expr) in &record.fields {
                        let name = &keys[0].name;
                        if let Some(want) = required.get(name) {
                            generics::infer(want, &fields[name], ps, &mut vars, &expr.span)?;
                        }
                    }
                    ps.iter()
                        .map(|p| {
                            vars.get(p).cloned().ok_or_else(|| {
                                Error::at(
                                    key.span.clone(),
                                    format!(
                                        "cannot infer {}; supply type arguments to {}",
                                        parameter_name(p),
                                        key.name
                                    ),
                                )
                            })
                        })
                        .collect::<Result<Vec<_>>>()?
                } else {
                    record
                        .arguments
                        .iter()
                        .map(|a| self.annotation(a))
                        .collect::<Result<Vec<_>>>()?
                };
                generics::apply(&schema, args, &key.span)?
            } else {
                generics::arity(0, record.arguments.len(), &key.span)?;
                schema
            };
            (self.report_type)(&key.span, &shape);
            let expanded = generics::shape(&shape);
            let Type::Record(attrs) = expanded.as_ref() else {
                unreachable!()
            };
            if let Some(Type::Record(required)) = attrs.get("__methods") {
                table = required.clone();
                for key in required.keys() {
                    defaults.entry(key.clone()).or_default();
                }
            }
            contract = Some(shape);
        }
        let mut signatures = Vec::new();
        for method in &record.methods {
            let key = &method.key.name;
            let required = table.get(key);
            let sig = self.method_signature(method, required)?;
            defaults.remove(key);
            table.insert(key.clone(), function(Type::Receiver, sig.bound()));
            signatures.push(sig);
        }
        if !table.is_empty() {
            fields.insert("__methods".into(), Type::Record(table.clone()));
        }
        let mut entries = Vec::new();
        let mut used_defaults = BTreeSet::new();
        let mut inherited_receiver = false;
        for (key, origins) in defaults {
            let origin = match origins.len() {
                1 => origins.first().unwrap(),
                0 if let Some(info) = contract.as_ref().and_then(Type::contract_info)
                    && info.defaults.contains(&key) =>
                {
                    let path = self.provider_path(&info.owner, &info.source, span)?;
                    entries.push(format!(
                        "{}={path}.{}.{};",
                        quote(&key),
                        quote(&info.name),
                        quote(&key)
                    ));
                    continue;
                }
                0 => {
                    return Err(Error::at(
                        span.clone(),
                        format!("missing required method {key}"),
                    ));
                }
                _ => {
                    return Err(Error::at(
                        span.clone(),
                        format!("conflicting defaults for {key}; provide a method override"),
                    ));
                }
            };
            used_defaults.insert(*origin);
            let mut default = format!("yaxDefault{origin}");
            // Extracted defaults accept the receiver of their declaring interface,
            // independently of extra fields on this particular constructed value.
            if let Type::Function(_, bound) = &table[&key] {
                let instance = contract.as_ref().unwrap();
                let receiver = self.default_receiver(
                    &record.constructor.as_ref().unwrap().name,
                    instance,
                    *origin,
                )?;
                if let Type::Applied(schema, args) = &receiver
                    && let Type::Template(_, params, body) = schema.as_ref()
                    && !generics::constraints(body).is_empty()
                {
                    let vars = params.iter().cloned().zip(args.iter().cloned()).collect();
                    if let Some(Type::Function(_, result)) = nominal::requirements(body).get(&key) {
                        let signature = function(*body.clone(), *result.clone());
                        default = self.specialized_code(&default, &signature, &vars, span)?;
                    }
                }
                inherited_receiver |= receiver != *instance;
                table.insert(key.clone(), function(receiver, *bound.clone()));
            }
            entries.push(format!("{} = {default};", quote(&key)));
        }
        for (method, sig) in record.methods.iter().zip(signatures) {
            let receiver = inferred_receiver(method, &fields);
            let value = self.implementation(method, &receiver, &sig, env)?;
            entries.push(format!("{} = {};", quote(&method.key.name), value.nix));
            table.insert(method.key.name.clone(), value.ty);
        }
        if !entries.is_empty() {
            fields.insert("__methods".into(), Type::Record(table));
            entries_nix.push_str(&format!("__methods = {{ {} }}; ", entries.join(" ")));
        }
        let mut value = Value::new(Type::Record(fields), format!("{{ {entries_nix}}}"));
        if let Some(shape) = contract {
            expect(&shape, &value, span)?;
            value.nix = guard(
                &value.nix,
                &shape,
                &self.label(span, "interface construction"),
            );
            // Construction establishes the declared types of dynamic fields.
            let expanded = generics::shape(&shape);
            if let (Type::Record(actual), Type::Record(required)) =
                (&mut value.ty, expanded.as_ref())
            {
                for (key, ty) in required {
                    if actual.get(key) == Some(&Type::Dyn) {
                        actual.insert(key.clone(), ty.clone());
                    }
                }
            }
            if let (Type::Applied(..), Type::Record(actual), Type::Record(required)) =
                (&shape, &value.ty, expanded.as_ref())
            {
                // Keep structural refinements and the narrower receiver of an
                // inherited default. Otherwise show the applied interface at hover.
                let new_methods = record.methods.iter().any(|method| {
                    !matches!(required.get("__methods"), Some(Type::Record(table))
                        if table.contains_key(&method.key.name))
                });
                if !inherited_receiver && !new_methods && actual.keys().eq(required.keys()) {
                    value.ty = shape;
                }
            }
        }
        if self.local_defaults {
            value.nix = self.with_defaults(value.nix, &used_defaults);
        } else {
            self.referenced_defaults.extend(used_defaults);
        }
        if !entries.is_empty() {
            value.ty = Type::Object(
                self.context.enum_id(self.path, &format!("@{}", span.start)),
                Box::new(value.ty),
            );
        }
        Ok((value.ty, value.nix))
    }

    pub(super) fn select_method(
        &mut self,
        base: &Expr,
        key: &AttributeKey,
        access: MethodAccess,
        env: &Types,
    ) -> Result<(Type, String)> {
        let unbound = access == MethodAccess::Unbound;
        let value = self.expr(base, env)?;
        if let Type::Named(target) = &value.ty
            && target.has_method(&key.name)
        {
            return self.named_method(target, &value, None, key, access);
        }
        if unbound && !value.ty.allows_unbound() {
            return Err(Error::at(
                key.span.clone(),
                "unbound extraction requires a known concrete receiver",
            ));
        }
        let mut receiver_guard = None;
        let expanded = generics::shape(&value.ty);
        if let Some(result) = collections::select(
            expanded.as_ref(),
            matches!(value.ty, Type::Record(_)),
            &value.nix,
            key,
            access,
        )? {
            (self.report_type)(&key.span, &result.0);
            return Ok(result);
        }
        let ty = match expanded.as_ref() {
            Type::Dyn => Type::Dyn,
            Type::Record(attrs) => {
                let signature = match attrs.get("__methods") {
                    Some(Type::Record(table)) => table.get(&key.name),
                    Some(Type::Dyn) => Some(&Type::Dyn),
                    _ => None,
                }
                .ok_or_else(|| {
                    Error::at(key.span.clone(), format!("unknown method {}", key.name))
                })?;
                match signature {
                    Type::Dyn => Type::Dyn,
                    Type::Function(receiver, result) => {
                        if **receiver == Type::Unit {
                            return Err(Error::at(
                                key.span.clone(),
                                "call an associated method on its implementing type",
                            ));
                        }
                        if unbound {
                            if **receiver == Type::Receiver {
                                receiver_guard = Some(guard(
                                    "rawSelf",
                                    &value.ty,
                                    &self.label(&key.span, "unbound self"),
                                ));
                            }
                            let concrete = if **receiver == Type::Receiver
                                || matches!(value.ty, Type::Object(..))
                            {
                                value.ty.clone()
                            } else {
                                *receiver.clone()
                            };
                            generics::unbound(concrete, result)
                        } else {
                            expect(receiver, &value, &base.span)?;
                            *result.clone()
                        }
                    }
                    _ => {
                        return Err(Error::at(
                            key.span.clone(),
                            format!("{} is not a method function", key.name),
                        ));
                    }
                }
            }
            _ => {
                return Err(Error::at(
                    base.span.clone(),
                    format!("cannot select a method on {}", value.ty),
                ));
            }
        };
        (self.report_type)(&key.span, &ty);
        let name = quote(&key.name);
        let code = if unbound {
            let method = format!("({}).__methods.{name}", value.nix);
            if let Some(checked) = receiver_guard {
                format!("(let method = {method}; in rawSelf: method {checked})")
            } else {
                method
            }
        } else {
            format!(
                "(let receiver = {}; in receiver.__methods.{name} receiver)",
                value.nix
            )
        };
        Ok((ty, code))
    }
}
