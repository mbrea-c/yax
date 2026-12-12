use super::*;

// An include can provide a requirement. Collect the local names now and
// resolve the full dependency graph when we have the composition.
fn dependencies(requirements: &[Parameter], rows: &[RowParam], names: &mut BTreeSet<String>) {
    for p in requirements {
        if names.insert(p.key.name.clone())
            && let Some(row) = rows.iter().find(|r| r.key.name == p.key.name)
        {
            dependencies(&row.requires, rows, names);
        }
    }
}

fn row_lambda(scope: &Types, body: &str) -> String {
    let bindings = scope
        .keys()
        .map(|n| format!("yax_{n} = row.{}; ", quote(n)))
        .collect::<String>();
    if bindings.is_empty() {
        format!("(row: {body})")
    } else {
        format!("(row: let {bindings}in {body})")
    }
}

fn strings<'a>(xs: impl IntoIterator<Item = &'a str>) -> String {
    format!(
        "[ {} ]",
        xs.into_iter().map(quote).collect::<Vec<_>>().join(" ")
    )
}

impl Checker<'_> {
    pub(super) fn compile_rows(
        &mut self,
        m: &ConfigModule,
        env: &Types,
        facts: &mut Facts,
        whole: &str,
        options: &mut Vec<String>,
        configs: &mut Vec<String>,
    ) -> Result<()> {
        let mut types = Types::new();
        for row in &m.rows {
            if types
                .insert(row.key.name.clone(), self.annotation(&row.ty)?)
                .is_some()
            {
                return Err(Error::at(row.key.span.clone(), "duplicate row parameter"));
            }
        }
        if let Some(spec) = self
            .specialization
            .and_then(|s| s.get(self.module_stack.last().unwrap()))
        {
            types.extend(spec.row_types.clone());
        }
        for p in m
            .rows
            .iter()
            .flat_map(|r| &r.requires)
            .chain(m.routes.iter().flat_map(|r| &r.requires))
        {
            if let Some(a) = &p.annotation
                && let Some(ty) = types.get(&p.key.name)
                && self.annotation(a)? != *ty
            {
                return Err(Error::at(
                    a.span.clone(),
                    format!(
                        "requirement type differs from the declaration of {}",
                        p.key.name
                    ),
                ));
            }
        }
        let mut parameter_defs = String::new();
        let mut selectors = Vec::new();
        let scope = |names: &BTreeSet<String>| {
            names
                .iter()
                .map(|n| (n.clone(), types.get(n).cloned().unwrap_or(Type::Dyn)))
                .collect::<Types>()
        };
        let local = |params: &Types| {
            let mut local = env.clone();
            local.extend(params.clone());
            local
        };
        let symbols = |params: &Types| {
            params
                .keys()
                .map(|n| (n.clone(), Selection::Variable(n.clone())))
                .chain(
                    facts
                        .requested
                        .contains("config")
                        .then(|| ("config".into(), Selection::Variable("config".into()))),
                )
                .collect()
        };
        for r in &m.rows {
            let mut deps = BTreeSet::new();
            dependencies(&r.requires, &m.rows, &mut deps);
            if deps.contains(&r.key.name) {
                return Err(Error::at(
                    r.key.span.clone(),
                    format!("cyclic parameter dependency on {}", r.key.name),
                ));
            }
            let params = scope(&deps);
            let expected = Type::List(Box::new(types[&r.key.name].clone()));
            let mut free = BTreeSet::new();
            free_variables(&r.source, &mut free);
            if let Some((name, _)) = free.into_iter().find(|(name, _)| {
                types.contains_key(*name) && !deps.contains(*name) && !env.contains_key(*name)
            }) {
                return Err(Error::at(
                    r.source.span.clone(),
                    format!(
                        "unknown row parameter {name} in the requirements of {}",
                        r.key.name
                    ),
                ));
            }
            let source = self.expr_expected(&r.source, &local(&params), Some(&expected))?;
            let empty = matches!(&r.source.form,Form::List(xs) if xs.is_empty());
            if !empty && source.ty != Type::Dyn && !satisfies(&expected, &source.ty)
                || (source.ty == Type::Dyn
                    && self
                        .specialization
                        .is_some_and(|s| s.contains_key(self.module_stack.last().unwrap())))
            {
                return Err(Error::at(
                    r.source.span.clone(),
                    format!(
                        "parameter {} expects {expected}, found {}",
                        r.key.name, source.ty
                    ),
                ));
            }
            parameter_defs.push_str(&format!(
                "{} = {{ source = {}; parents = {}; }}; ",
                quote(&r.key.name),
                row_lambda(&params, &source.nix),
                strings(r.requires.iter().map(|p| p.key.name.as_str()))
            ));
            facts.rows.insert(
                r.key.name.clone(),
                RowFacts {
                    ty: types[&r.key.name].clone(),
                    span: r.key.span.clone(),
                    requires: r.requires.iter().map(|p| p.key.clone()).collect(),
                    source: self.selection(&r.source).in_scope(&symbols(&params)),
                },
            );
        }
        let mut make_selector = |this: &mut Self,
                                 expr: &Expr,
                                 deps: &BTreeSet<String>,
                                 family: Option<&str>,
                                 condition: &str|
         -> Result<()> {
            let params = scope(deps);
            let value = this.expr(expr, &local(&params))?;
            if !accepts(&Type::Module, &value.ty) {
                return Err(Error::at(
                    expr.span.clone(),
                    format!("entrypoint expects Module, found {}", value.ty),
                ));
            }
            let selector = this.selection(expr).in_scope(&symbols(&params));
            let nix = format!(
                "{{ id = {}; family = {}; requires = {}; when = {condition}; entry = {}; }}",
                quote(&format!(":entry:{}", expr.span.start)),
                family.map(quote).unwrap_or_else(|| "null".into()),
                strings(deps.iter().map(String::as_str)),
                row_lambda(&params, &value.nix)
            );
            selectors.push(nix);
            facts.selectors.push(RowSelector {
                family: family.map(str::to_owned),
                bindings: Vec::new(),
                params,
                selector,
                span: expr.span.clone(),
                local: false,
                many: false,
                neutral: family.is_none(),
                optional: false,
            });
            Ok(())
        };
        for r in &m.rows {
            if let Some(entry) = &r.entrypoint {
                let mut deps = BTreeSet::new();
                dependencies(&r.requires, &m.rows, &mut deps);
                deps.insert(r.key.name.clone());
                make_selector(self, entry, &deps, None, "(_: true)")?;
            }
        }
        let mut families = String::new();
        for f in &m.routes {
            if facts.families.contains_key(&f.name.name) {
                return Err(Error::at(
                    f.name.span.clone(),
                    "duplicate family declaration",
                ));
            }
            let mut deps = BTreeSet::new();
            let chain = m.route_chain(f)?;
            for enclosing in &chain {
                dependencies(&enclosing.requires, &m.rows, &mut deps);
            }
            // Names inherited from a parent in another module are not in
            // this file's lexical environment. Bind them from the row here,
            // then require proof of their membership in the composed scope.
            if chain[0].parent.is_some()
                || deps
                    .iter()
                    .any(|n| !m.rows.iter().any(|r| &r.key.name == n))
            {
                let mut free = BTreeSet::new();
                for expr in f
                    .condition
                    .iter()
                    .chain([&f.key])
                    .chain(&f.evaluator)
                    .chain(&f.entrypoint)
                {
                    free_variables(expr, &mut free);
                }
                deps.extend(
                    free.into_iter()
                        .filter(|(name, _)| !env.contains_key(*name))
                        .map(|(name, _)| name.to_owned()),
                );
            }
            let params = scope(&deps);
            let local = local(&params);
            let when = if let Some(expr) = &f.condition {
                let v = self.expr(expr, &local)?;
                expect(&Type::Bool, &v, &expr.span)?;
                row_lambda(&params, &v.nix)
            } else {
                "(_: true)".into()
            };
            if let Some(expr) = &f.entrypoint {
                make_selector(self, expr, &deps, Some(&f.name.name), &when)?;
            }
            let key = self.expr(&f.key, &local)?;
            expect(&Type::String, &key, &f.key.span)?;
            let (evaluate, schema) = if let Some(expr) = &f.evaluator {
                let v = self.expr(expr, &local)?;
                let domain = Type::Record(Types::from([(
                    "modules".into(),
                    Type::List(Box::new(Type::Dyn)),
                )]));
                call_result(&v.ty, &domain, &expr.span, &expr.span)?;
                let schema = families::SchemaExpr::new(
                    expr,
                    self.path,
                    &deps,
                    families::SchemaInputs::new(self.context, &local),
                )
                .ok_or_else(|| {
                    Error::at(
                        expr.span.clone(),
                        "family evaluator needs a statically identifiable binding",
                    )
                })?;
                (row_lambda(&params, &v.nix), Some(schema))
            } else {
                ("(_: args: builtins.head args.modules)".into(), None)
            };
            let path = f
                .destination
                .iter()
                .map(|k| k.name.clone())
                .collect::<Vec<_>>();
            let parent = f.parent.as_ref().map(|p| p.name.clone());
            let decl = FamilyFacts {
                inventory: None,
                requires: f.requires.iter().map(|p| p.key.clone()).collect(),
                row_types: BTreeMap::new(),
                bindings: Vec::new(),
                guarded: f.condition.is_some(),
                entrypoint: None,
                row_selectors: Vec::new(),
                parent: f.parent.clone(),
                path: path.clone(),
                params: params.clone(),
                span: f.name.span.clone(),
                evaluator: schema,
            };
            let attr = format!(
                "path = {}; parent = {}; requires = {}; key = {}; when = {when}; evaluate = {evaluate};",
                strings(path.iter().map(String::as_str)),
                parent
                    .as_deref()
                    .map(quote)
                    .unwrap_or_else(|| "null".into()),
                strings(f.requires.iter().map(|r| r.key.name.as_str())),
                row_lambda(&params, &key.nix)
            );
            let name = quote(&f.name.name);
            families.push_str(&format!("{name} = {{ {attr} }}; "));
            options.push(format!("{{ __yaxFamilies.{name} = {whole}.lib.mkOption {{ type = {whole}.lib.types.listOf {whole}.lib.types.raw; default = []; internal = true; }}; }}"));
            facts.families.insert(f.name.name.clone(), decl);
        }
        options.push(format!("{{ __yaxRoutes = {whole}.lib.mkOption {{ type = {whole}.lib.types.listOf {whole}.lib.types.raw; internal = true; }}; }}"));
        configs.push(format!("({}) {{ lib = {whole}.lib; ownerArgs = {whole}; registry = {whole}.config.__yaxFamilies; parameters = {{ {parameter_defs} }}; families = {{ {families} }}; selectors = [ {} ]; }}",
            include_str!("rows.nix"), selectors.join(" ")));
        Ok(())
    }
}
