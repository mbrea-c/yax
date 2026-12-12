use super::*;

// An expression can be replayed for inspection when every inventory field
// it actually reads is known. Never serialize an entire row (it can contain
// module values, closures or unrelated runtime-only fields).
#[derive(Clone)]
pub(crate) struct SchemaExpr {
    nix: String,
    pub fields: BTreeSet<OptionPath>,
}

impl SchemaExpr {
    pub(super) fn new(
        expr: &Expr,
        file: &Path,
        params: &BTreeSet<String>,
        inputs: SchemaInputs,
    ) -> Option<Self> {
        let nix = schema_expr_in(expr, file, params, inputs)?;
        let mut fields = BTreeSet::new();
        if !params.is_empty() {
            let mut free = BTreeSet::new();
            free_variables(expr, &mut free);
            for (name, access) in free {
                if params.contains(name) {
                    let mut path = vec![name.to_owned()];
                    if let Access::Field(keys, ..) = access {
                        path.extend(keys.into_iter().map(str::to_owned));
                    }
                    fields.insert(path);
                }
            }
        }
        Some(Self { nix, fields })
    }

    pub(crate) fn bind(&self, values: &BTreeMap<OptionPath, String>) -> Option<String> {
        if self.fields.is_empty() {
            return Some(self.nix.clone());
        }
        let mut bindings = String::new();
        for path in &self.fields {
            let value = values.get(path)?;
            let mut key = format!("schema_{}", path[0]);
            for field in &path[1..] {
                key.push('.');
                key.push_str(&quote(field));
            }
            bindings.push_str(&format!("{key} = {value}; "));
        }
        Some(format!("(let {bindings}in {})", self.nix))
    }
}

#[derive(Clone, Copy)]
pub(super) struct SchemaInputs<'a> {
    aliases: &'a BTreeMap<String, String>,
    shadowed: &'a Types,
}
impl<'a> SchemaInputs<'a> {
    pub(super) fn new(ctx: &'a crate::modules::Context, env: &'a Types) -> Self {
        Self {
            aliases: &ctx.nix_inputs,
            shadowed: env,
        }
    }
}
impl Checker<'_> {
    pub(super) fn schema_expression(&self, expr: &Expr, env: &Types) -> Option<String> {
        schema_expr_in(
            expr,
            self.path,
            &BTreeSet::new(),
            SchemaInputs::new(self.context, env),
        )
    }
}
pub(super) fn schema_expr_in(
    expr: &Expr,
    file: &Path,
    scope: &BTreeSet<String>,
    inputs: SchemaInputs<'_>,
) -> Option<String> {
    fn render(
        expr: &Expr,
        file: &Path,
        locals: &BTreeSet<String>,
        inputs: SchemaInputs<'_>,
    ) -> Option<String> {
        let sub = |e| render(e, file, locals, inputs);
        match &expr.form {
            Form::String(s) => Some(quote(s)),
            Form::Template { indented, parts } => render_template(*indented, parts, |x| {
                render(x, file, locals, inputs).ok_or(())
            })
            .ok(),
            Form::Bool(b) => Some(b.to_string()),
            Form::Int(n) => Some(n.to_string()),
            Form::Var(n) if locals.contains(n) => Some(format!("schema_{n}")),
            Form::ModuleRef(path)
                if path.len() == 2
                    && path[0] == "input"
                    && (inputs.aliases.contains_key(&path[1]) || path[1] == "self") =>
            {
                Some(format!("inputs.{}", quote(&path[1])))
            }
            Form::Var(n) if inputs.aliases.contains_key(n) && !inputs.shadowed.contains_key(n) => {
                Some(format!("inputs.{}", quote(n)))
            }
            Form::Var(n) if n == "inputs" || n == "lib" => Some(n.clone()),
            Form::Select(base, key) => Some(format!("({}).{}", sub(base)?, quote(&key.name))),
            Form::Call(f, x) => Some(format!("(({}) ({}))", sub(f)?, sub(x)?)),
            Form::Lambda(LambdaParam::Name(p), body) => {
                let mut scope = locals.clone();
                scope.insert(p.key.name.clone());
                Some(format!(
                    "(schema_{}: {})",
                    p.key.name,
                    render(body, file, &scope, inputs)?
                ))
            }
            Form::Lambda(LambdaParam::Pattern(p), body)
                if p.alias.is_none() && p.fields.iter().all(|(_, default)| default.is_none()) =>
            {
                let mut scope = locals.clone();
                let mut args = Vec::new();
                let mut bindings = Vec::new();
                for (param, _) in &p.fields {
                    let key = &param.key.name;
                    scope.insert(key.clone());
                    args.push(key.to_owned());
                    bindings.push(format!("schema_{key} = {key};"));
                }
                if p.open {
                    args.push("...".into());
                }
                let body = render(body, file, &scope, inputs)?;
                let body = if bindings.is_empty() {
                    body
                } else {
                    format!("let {} in {body}", bindings.join(" "))
                };
                Some(format!("({{ {} }}: {body})", args.join(", ")))
            }
            Form::ComputedSelect(obj, key) => Some(format!("({}).${{{}}}", sub(obj)?, sub(key)?)),
            Form::If(c, a, b) => Some(format!(
                "(if {} then {} else {})",
                sub(c)?,
                sub(a)?,
                sub(b)?
            )),
            Form::Binary(op, a, b) => Some(format!("({} {} {})", sub(a)?, op.symbol(), sub(b)?)),
            Form::Let(defs, body) => {
                let mut scope = locals.clone();
                scope.extend(defs.iter().map(|(k, _)| k.name.clone()));
                let defs = defs
                    .iter()
                    .map(|(k, v)| {
                        Some(format!(
                            "schema_{} = {};",
                            k.name,
                            render(v, file, &scope, inputs)?
                        ))
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(format!(
                    "(let {} in {})",
                    defs.join(" "),
                    render(body, file, &scope, inputs)?
                ))
            }
            Form::Var(n) if n == "null" => Some("null".into()),
            Form::Record(r) if r.constructor.is_none() && r.methods.is_empty() => {
                let fields = r
                    .fields
                    .iter()
                    .map(|(p, v)| {
                        Some(format!(
                            "{} = {};",
                            p.iter()
                                .map(|k| quote(&k.name))
                                .collect::<Vec<_>>()
                                .join("."),
                            sub(v)?
                        ))
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(format!("{{ {} }}", fields.join(" ")))
            }
            Form::List(xs) => Some(format!(
                "[ {} ]",
                xs.iter()
                    .map(|x| Some(format!("({})", sub(x)?)))
                    .collect::<Option<Vec<_>>>()?
                    .join(" ")
            )),
            Form::Path(p) | Form::Import(p) => {
                let path = crate::project::absolute(&file.parent()?.join(p));
                let helper = if matches!(expr.form, Form::Import(_)) {
                    "yaxLocalImport"
                } else {
                    "yaxLocalPath"
                };
                Some(format!("({helper} {})", quote(path.to_str()?)))
            }
            _ => None,
        }
    }
    render(expr, file, scope, inputs)
}

// Keep closed settings such as nixpkgs.hostPlatform available to the foreign
// schema evaluator. Only descend through literal records: stripping mkIf or
// priority wrappers here would change the declarations observed by Nix.
pub(super) fn schema_config(
    expr: &Expr,
    file: &Path,
    path: &mut OptionPath,
    out: &mut Vec<(OptionPath, SchemaExpr)>,
    params: &BTreeSet<String>,
    inputs: SchemaInputs,
) {
    fn visit<'a>(
        expr: &'a Expr,
        path: &mut OptionPath,
        scopes: &mut Vec<&'a [(AttributeKey, Expr)]>,
        emit: &mut impl FnMut(&OptionPath, &Expr),
    ) {
        if let Form::Let(defs, body) = &expr.form {
            scopes.push(defs);
            visit(body, path, scopes, emit);
            scopes.pop();
        } else if let Form::Record(r) = &expr.form
            && r.constructor.is_none()
            && r.methods.is_empty()
            && !r.fields.is_empty()
        {
            for (keys, value) in &r.fields {
                let len = path.len();
                path.extend(keys.iter().map(|k| k.name.clone()));
                visit(value, path, scopes, emit);
                path.truncate(len);
            }
        } else if !path.is_empty() {
            emit(path, &option_expression(expr, scopes));
        }
    }
    visit(expr, path, &mut Vec::new(), &mut |path, expr| {
        if let Some(value) = SchemaExpr::new(expr, file, params, inputs) {
            out.push((path.clone(), value));
        }
    });
}

impl Checker<'_> {
    pub(in crate::check) fn evaluator_call(
        &mut self,
        fun: &Expr,
        arg: &Expr,
        env: &Types,
        span: &Span,
    ) -> Result<(Type, String)> {
        // Multi-argument calls are curried in the AST. The explicit form lets
        // libraries supply any evaluator with the standard modules/options API.
        let explicit = if let Form::Call(head, evaluator) = &fun.form
            && matches!(&head.form, Form::Var(n) if n == "evalModulesWith" && !env.contains_key(n))
        {
            Some(evaluator.as_ref())
        } else {
            None
        };
        let target = explicit.unwrap_or(fun);
        let fallback = |checker: &mut Self, message: &str| {
            if explicit.is_some() {
                Err(Error::at(span.clone(), message))
            } else {
                checker.call(fun, arg, env, span)
            }
        };
        if explicit.is_none()
            && !matches!(&target.form, Form::Select(_, k) if matches!(k.name.as_str(), "nixosSystem" | "evalModules"))
        {
            return self.call(fun, arg, env, span);
        }
        let Some(eval) = self.schema_expression(target, env) else {
            return fallback(
                self,
                "the checked evaluator must be resolvable from locked inputs or a local import",
            );
        };
        let Form::Record(record) = &arg.form else {
            return fallback(
                self,
                "a checked evaluator needs an argument record with a modules list",
            );
        };
        let Some((_, list)) = record
            .fields
            .iter()
            .find(|(p, _)| p.len() == 1 && p[0].name == "modules")
        else {
            return fallback(self, "a checked evaluator needs a modules field");
        };
        let Form::List(items) = &list.form else {
            return fallback(
                self,
                "a checked evaluator needs a statically known modules list",
            );
        };
        self.config_reads.push(Default::default());
        let value = self.call(target, arg, env, span)?;
        self.config_reads.pop();
        let mut facts = Facts::default();
        for item in items {
            let ty = self
                .module_types
                .get(&(item.span.start, item.span.end))
                .cloned()
                .unwrap_or(Type::Dyn);
            let node = self.module_node(&ty);
            if node.is_none() {
                if explicit.is_some() && matches!(item.form, Form::Record(_) | Form::Lambda(..)) {
                    return Err(Error::at(
                        item.span.clone(),
                        "use a native module { ... } to check an inline module body",
                    ));
                }
                facts
                    .foreign
                    .push((item.span.clone(), self.schema_expression(item, env)));
            }
            facts.imports.push((node, item.span.clone()));
        }
        if explicit.is_some() || facts.imports.iter().any(|(n, _)| n.is_some()) {
            let mut fields = String::new();
            for (path, value) in &record.fields {
                if path[0].name == "modules" {
                    continue;
                }
                let expr=self.schema_expression(value,env).ok_or_else(||Error::at(value.span.clone(),
                    "cannot certify evaluator arguments that depend on runtime values; use a family for parameterized modules"))?;
                let key = path
                    .iter()
                    .map(|k| quote(&k.name))
                    .collect::<Vec<_>>()
                    .join(".");
                fields.push_str(&format!("{key} = {expr}; "));
            }
            facts.evaluator_label = match &target.form {
                Form::Import(path) => format!("import {path}"),
                Form::Select(_, key) => key.name.clone(),
                Form::Var(name) => name.clone(),
                _ => "evalModulesWith".into(),
            };
            facts.evaluator = Some(format!("(args: ({eval}) (args // {{ {fields} }}))"));
            facts.composes = true;
            self.facts.insert(span.start, facts);
            self.module_roots.insert((self.path.to_owned(), span.start));
        }
        Ok(value)
    }

    pub(super) fn value_option(
        &mut self,
        expr: &Expr,
        lib: &str,
    ) -> Result<Option<(Type, String)>> {
        let Form::Call(fun, arg) = &expr.form else {
            return Ok(None);
        };
        let Form::Method(base, method, MethodAccess::Unbound) = &fun.form else {
            return Ok(None);
        };
        let Form::Record(record) = &arg.form else {
            return Ok(None);
        };
        if !matches!(&base.form, Form::Var(n) if n == "Opt")
            || method.name != "new"
            || !record
                .constructor
                .as_ref()
                .is_some_and(|n| n.name == "Value")
        {
            return Ok(None);
        }
        let [arg] = record.arguments.as_slice() else {
            return Err(Error::at(
                expr.span.clone(),
                "Value requires one option type",
            ));
        };
        if !record.fields.is_empty() || !record.methods.is_empty() {
            return Err(Error::at(
                expr.span.clone(),
                "unexpected fields in Value option",
            ));
        }
        let ty = self.annotation(if let TypeForm::Value(a) = &arg.form {
            a
        } else {
            arg
        })?;
        let nix_type = option_type(&ty, lib).ok_or_else(|| {
            Error::at(
                arg.span.clone(),
                format!("unsupported Nix option type {ty}"),
            )
        })?;
        Ok(Some((
            ty,
            format!("({lib}.mkOption {{ type = {nix_type}; }})"),
        )))
    }

    pub(super) fn compile_families(
        &mut self,
        module: &ConfigModule,
        env: &Types,
        facts: &mut Facts,
        whole: &str,
        options: String,
        config: String,
    ) -> Result<(String, String, String)> {
        let mut defs = BTreeMap::new();
        for f in &module.families {
            if defs.insert(f.name.name.clone(), f).is_some() {
                return Err(Error::at(
                    f.name.span.clone(),
                    "duplicate family declaration",
                ));
            }
        }
        let mut options = vec![options];
        let mut configs = vec![config];
        let mut contributions: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (name, body) in &module.contributions {
            let value = self.expr(body, env)?;
            let node = self
                .module_node(&value.ty)
                .expect("contribution is a module expression");
            let mut free = BTreeSet::new();
            free_variables(body, &mut free);
            facts.contribution_captures.insert(
                node.clone(),
                free.into_iter()
                    .map(|(name, _)| name)
                    .filter(|name| {
                        facts.requested.contains(*name)
                            || facts.params.contains(*name)
                            || module
                                .pattern
                                .alias
                                .as_ref()
                                .is_some_and(|a| a.name == *name)
                    })
                    .map(str::to_owned)
                    .collect(),
            );
            let captures = facts.contribution_captures[&node]
                .intersection(&facts.params)
                .map(|n| quote(n))
                .collect::<Vec<_>>()
                .join(" ");
            facts.contributions.push((name.clone(), node));
            let index = name.span.start;
            contributions.entry(name.name.clone()).or_default().push(format!(
                "{{ value = ({}); id = {}; origin = (definition.key or \"anonymous\") + {}; captures = [ {captures} ]; __functor = slot: params: let member = yaxProject [] params params null true slot.value; in if definition ? key then {{ key = definition.key + slot.id; imports = [ member ]; }} else member; }}",
                value.nix, quote(&format!(":contribution:{index}")),quote(&format!(":contribution:{index}"))
            ));
        }
        let mut slots = String::new();
        for (name, values) in contributions {
            slots.push_str(&format!("{} = [ {} ]; ", quote(&name), values.join(" ")));
            configs.push(format!(
                "(if builtins.elem {name} ({whole}.\"yax/families\" or []) then {{}} else {{ __yaxFamilies.{name} = yaxSlots.{name}; }})",
                name = quote(&name)
            ));
        }
        // Only descend into inventories that can contribute to an ancestor.
        let mut selecting = BTreeSet::new();
        for f in defs.values().filter(|f| f.entrypoint.is_some()) {
            let mut current = Some(*f);
            while let Some(f) = current {
                if !selecting.insert(&f.name.name) {
                    break;
                }
                current = f.parent.as_ref().and_then(|p| defs.get(&p.name).copied());
            }
        }
        let mut functions = String::new();
        let mut upwards = String::new();
        for f in defs.values() {
            let mut chain = vec![*f];
            while let Some(parent) = &chain.last().unwrap().parent {
                let p = defs
                    .get(&parent.name)
                    .ok_or_else(|| Error::at(parent.span.clone(), "unknown enclosing family"))?;
                if chain.iter().any(|f| f.name.name == p.name.name) {
                    return Err(Error::at(parent.span.clone(), "cyclic family nesting"));
                }
                chain.push(p);
            }
            let mut local = env.clone();
            let mut params = Types::new();
            let mut binds = String::new();
            for item in chain.iter().rev() {
                let n = &item.parameter;
                let ty = self.annotation(&item.ty)?;
                if params.insert(n.name.clone(), ty.clone()).is_some() {
                    return Err(Error::at(
                        n.span.clone(),
                        "family parameter shadows an inherited parameter",
                    ));
                }
                if item.name.name != f.name.name {
                    local.insert(n.name.clone(), ty);
                    binds.push_str(&format!("yax_{} = inherited.{}; ", n.name, quote(&n.name)));
                }
            }
            let source = self.expr(&f.source, &local)?;
            let item_ty = &params[&f.parameter.name];
            let expected = Type::Attrs(Box::new(item_ty.clone()));
            if source.ty != Type::Dyn && !satisfies(&expected, &source.ty) {
                return Err(Error::at(
                    f.source.span.clone(),
                    format!(
                        "family {} inventory expects {expected}, found {}",
                        f.name.name, source.ty
                    ),
                ));
            }
            if source.ty == Type::Dyn
                && self
                    .specialization
                    .is_some_and(|s| s.contains_key(self.module_stack.last().unwrap()))
            {
                return Err(Error::at(
                    f.source.span.clone(),
                    format!(
                        "family {} inventory needs a typed attribute set",
                        f.name.name
                    ),
                ));
            }
            let path: Vec<_> = f.destination.iter().map(|k| k.name.clone()).collect();
            let dest = path.iter().map(|k| quote(k)).collect::<Vec<_>>().join(".");
            let name = quote(&f.name.name);
            let evaluator = f
                .evaluator
                .as_ref()
                .map(|e| {
                    SchemaExpr::new(
                        e,
                        self.path,
                        &BTreeSet::new(),
                        SchemaInputs::new(self.context, &local),
                    )
                    .ok_or_else(|| {
                        Error::at(
                            e.span.clone(),
                            "family evaluator needs a statically identifiable binding",
                        )
                    })
                })
                .transpose()?;
            let eval = f
                .evaluator
                .as_ref()
                .map(|e| self.expr(e, &local))
                .transpose()?;
            let mut symbols: BTreeMap<_, _> = params
                .keys()
                .filter(|n| *n != &f.parameter.name)
                .map(|n| (n.clone(), Selection::Variable(n.clone())))
                .collect();
            if facts.requested.contains("config") {
                symbols.insert("config".into(), Selection::Variable("config".into()));
            }
            let source_selection = self.selection(&f.source).in_scope(&symbols);
            let mut selected = String::new();
            let mut ancestors = String::new();
            let mut entrypoint = None;
            if let Some(expr) = &f.entrypoint {
                local.insert(f.parameter.name.clone(), item_ty.clone());
                let v = self.expr(expr, &local)?;
                if !accepts(&Type::Module, &v.ty) {
                    return Err(Error::at(
                        expr.span.clone(),
                        format!("family entrypoint expects Module, found {}", v.ty),
                    ));
                }
                symbols.insert(
                    f.parameter.name.clone(),
                    Selection::Variable(f.parameter.name.clone()),
                );
                entrypoint = Some((self.selection(expr).in_scope(&symbols), expr.span.clone()));
                let scope = chain
                    .iter()
                    .map(|f| quote(&f.name.name))
                    .collect::<Vec<_>>()
                    .join(" ");
                selected = format!(
                    "[ (yaxProject [ {scope} ] params params {name} true ({})) ]",
                    v.nix
                );
                ancestors = format!(
                    "[ (yaxProject [ {scope} ] params targetParams target false ({})) ]",
                    v.nix
                );
            }
            let child_names = defs
                .values()
                .filter(|child| child.parent.as_ref().is_some_and(|p| p.name == f.name.name))
                .filter(|child| selecting.contains(&child.name.name))
                .map(|child| quote(&child.name.name))
                .collect::<Vec<_>>();
            let from_children = |target: &str, target_params: &str| {
                child_names
                    .iter()
                    .map(|c| format!(" ++ (up.{c} params {target} {target_params})"))
                    .collect::<String>()
            };
            let extra_imports = if selecting.contains(&f.name.name) {
                format!(
                    " ++ {}{}",
                    if selected.is_empty() { "[]" } else { &selected },
                    from_children(&name, "params")
                )
            } else {
                String::new()
            };
            let nested = defs
                .values()
                .filter(|child| child.parent.as_ref().is_some_and(|p| p.name == f.name.name))
                .map(|c| format!("(routes.{} params)", quote(&c.name.name)))
                .collect::<Vec<_>>()
                .join(" ");
            let body = format!(
                "({{ ... }}: {{ imports = (builtins.map (slot: slot params) registry.{name}){extra_imports}; config = {whole}.lib.mkMerge [ {nested} ]; }})"
            );
            let value = if let Some(eval) = eval {
                let domain = Type::Record(Types::from([(
                    "modules".into(),
                    Type::List(Box::new(Type::Dyn)),
                )]));
                call_result(&eval.ty, &domain, &f.name.span, &f.name.span)?;
                format!("(({}) {{ modules = [ {body} ]; }})", eval.nix)
            } else {
                body
            };
            let param = &f.parameter.name;
            let bind = format!(
                "let yax_{param} = v; params = inherited // {{ {} = v; }}; in",
                quote(param)
            );
            let map = format!(
                "(builtins.mapAttrs (_: v: {bind} {value}) ({}))",
                source.nix
            );
            if selecting.contains(&f.name.name) {
                let outer = if binds.is_empty() {
                    String::new()
                } else {
                    format!("let {binds}in ")
                };
                let lifted = if ancestors.is_empty() {
                    "[]"
                } else {
                    &ancestors
                };
                upwards.push_str(&format!("{name} = inherited: target: targetParams: {outer}(builtins.concatMap (v: {bind} {lifted}{}) (builtins.attrValues ({}))); ", from_children("target", "targetParams"), source.nix));
            }
            let route = format!("{{ {dest} = {map}; }}");
            let route = if binds.is_empty() {
                route
            } else {
                format!("let {binds}in {route}")
            };
            functions.push_str(&format!("{name} = inherited: {route}; "));
            options.push(format!("{{ __yaxFamilies.{name} = {whole}.lib.mkOption {{ type = {whole}.lib.types.listOf {whole}.lib.types.raw; default = []; internal = true; }}; }}"));
            if f.parent.is_none() {
                configs.push(format!("(routes.{name} {{}})"));
            }
            facts.families.insert(
                f.name.name.clone(),
                FamilyFacts {
                    requires: Vec::new(),
                    row_selectors: Vec::new(),
                    inventory: Some((f.parameter.name.clone(), source_selection)),
                    row_types: BTreeMap::new(),
                    bindings: Vec::new(),
                    guarded: false,
                    entrypoint,
                    parent: f.parent.clone(),
                    path,
                    params,
                    span: f.name.span.clone(),
                    evaluator,
                },
            );
        }
        if !module.rows.is_empty() || !module.routes.is_empty() {
            self.compile_rows(module, env, facts, whole, &mut options, &mut configs)?;
        }
        facts.composes |= !defs.is_empty() || !module.routes.is_empty();
        let opts = options.into_iter().fold("{}".to_string(), |a, b| {
            format!("({whole}.lib.recursiveUpdate {a} ({b}))")
        });
        let projection = if !selecting.is_empty() {
            format!("up = {{ {upwards} }}; ")
        } else {
            String::new()
        };
        Ok((
            opts,
            format!(
                "(let registry = {whole}.config.__yaxFamilies; {projection}routes = {{ {functions} }}; in {whole}.lib.mkMerge [ {} ])",
                configs
                    .iter()
                    .map(|c| format!("({c})"))
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
            slots,
        ))
    }
}

/// Reconstruct the lexical expression the schema evaluator will inspect. Only
/// carry bindings used by this option, including their transitive dependencies:
/// sibling policies may contain Yax-only expressions the Nix inspector cannot render.
pub(super) fn option_expression<'a>(
    leaf: &'a Expr,
    scopes: &[&[(AttributeKey, Expr)]],
) -> std::borrow::Cow<'a, Expr> {
    let mut expr = std::borrow::Cow::Borrowed(leaf);
    for bindings in scopes.iter().rev() {
        let mut free = BTreeSet::new();
        free_variables(&expr, &mut free);
        let mut pending: Vec<_> = free.into_iter().map(|(name, _)| name).collect();
        let mut used = BTreeSet::new();
        while let Some(name) = pending.pop() {
            if let Some((key, value)) = bindings.iter().find(|(k, _)| k.name == name)
                && used.insert(key.name.as_str())
            {
                let mut deps = BTreeSet::new();
                free_variables(value, &mut deps);
                pending.extend(deps.into_iter().map(|(name, _)| name));
            }
        }
        if !used.is_empty() {
            let defs = bindings
                .iter()
                .filter(|(k, _)| used.contains(k.name.as_str()))
                .cloned()
                .collect();
            expr = std::borrow::Cow::Owned(Expr {
                span: leaf.span.clone(),
                form: Form::Let(defs, Box::new(expr.into_owned())),
            });
        }
    }
    expr
}

pub(super) fn declared_type(expr: &Expr, args: &BTreeSet<String>) -> Option<Type> {
    let Form::Call(f, arg) = &expr.form else {
        return None;
    };
    let Form::Select(base, name) = &f.form else {
        return None;
    };
    if !matches!(&base.form,Form::Var(n) if n=="lib") {
        return None;
    }
    if name.name == "mkEnableOption" {
        return Some(Type::Bool);
    }
    let Form::Record(r) = &arg.form else {
        return None;
    };
    if name.name != "mkOption" || r.fields.iter().any(|(p, _)| p[0].name == "apply") {
        return None;
    }
    let (_, ty) = r
        .fields
        .iter()
        .find(|(p, _)| p.len() == 1 && p[0].name == "type")?;
    nix_option_type(ty, args, false)
}

pub(super) fn nix_option_type(
    e: &Expr,
    module_args: &BTreeSet<String>,
    freeform: bool,
) -> Option<Type> {
    if module_args.contains("pkgs")
        && let Form::Select(format, key) = &e.form
        && key.name == "type"
        && let Form::Call(make, args) = &format.form
        && matches!(&args.form, Form::Record(r) if r.fields.is_empty() && r.methods.is_empty() && r.constructor.is_none())
        && let Form::Select(formats, name) = &make.form
        && name.name == "json"
        && matches!(&formats.form, Form::Select(base, key) if key.name == "formats" && matches!(&base.form, Form::Var(v) if v == "pkgs"))
    {
        return Some(Type::Json);
    }
    let (name, item) = match &e.form {
        Form::Call(f, x) => (f.as_ref(), Some(x.as_ref())),
        _ => (e, None),
    };
    let Form::Select(base, n) = &name.form else {
        return None;
    };
    if !module_args.contains("lib")
        || !matches!(&base.form,Form::Select(lib,types) if types.name=="types" && matches!(&lib.form,Form::Var(n) if n=="lib"))
    {
        return None;
    }
    let element =
        || nix_option_type(item?, module_args, freeform).or_else(|| freeform.then_some(Type::Dyn));
    Some(match n.name.as_str() {
        "str" | "lines" => Type::String,
        "bool" => Type::Bool,
        "int" => Type::Int,
        "float" => Type::Float,
        "package" => Type::Package,
        "path" => Type::Path,
        "anything" | "raw" => Type::Dyn,
        "json" => Type::Json,
        "attrs" => Type::Attrs(Box::new(Type::Dyn)),
        "attrsOf" | "lazyAttrsOf" => Type::Attrs(Box::new(element()?)),
        "listOf" => Type::List(Box::new(element()?)),
        _ => return None,
    })
}

pub(super) fn option_type(ty: &Type, lib: &str) -> Option<String> {
    let prefix = format!("{lib}.types");
    Some(match ty {
        Type::Attrs(v) => format!("({prefix}.attrsOf {})", option_type(v, lib)?),
        Type::List(v) => format!("({prefix}.listOf {})", option_type(v, lib)?),
        Type::Record(fields) => {
            let opts = fields
                .iter()
                .map(|(k, v)| {
                    Some(format!(
                        "{} = {lib}.mkOption {{ type = {}; }};",
                        quote(k),
                        option_type(v, lib)?
                    ))
                })
                .collect::<Option<Vec<_>>>()?
                .join(" ");
            format!("({prefix}.submodule {{ options = {{ {opts} }}; }})")
        }
        Type::Contract(_, body) | Type::View(_, body) => return option_type(body, lib),
        Type::Named(n) => return option_type(&Type::Record(n.fields()), lib),
        Type::Dyn | Type::Module => format!("{prefix}.raw"),
        Type::String => format!("{prefix}.str"),
        Type::Int => format!("{prefix}.int"),
        Type::Bool => format!("{prefix}.bool"),
        Type::Float => format!("{prefix}.float"),
        Type::Package => format!("{prefix}.package"),
        Type::Json => format!("{prefix}.json"),
        Type::Union(parts) => {
            let mut parts = parts.iter().rev().map(|p| option_type(p, lib));
            let mut result = parts.next()??;
            for part in parts {
                result = format!("({prefix}.either {} {result})", part?);
            }
            result
        }
        Type::Path => format!("{prefix}.path"),
        _ => return None,
    })
}
