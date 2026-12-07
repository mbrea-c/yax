use super::*;

// A requirement closes over its dependencies. Its ordered closure is both the
// static lexical environment and the order in which Nix enumerates instances.
fn dependencies<'a>(
    requirements: &[Parameter],
    rows: &'a [RowParam],
    visiting: &mut BTreeSet<String>,
    order: &mut Vec<&'a RowParam>,
) -> Result<()> {
    for p in requirements {
        let row = rows
            .iter()
            .find(|r| r.key.name == p.key.name)
            .ok_or_else(|| {
                Error::at(
                    p.key.span.clone(),
                    format!("unknown row parameter {}", p.key.name),
                )
            })?;
        if order.iter().any(|r| r.key.name == row.key.name) {
            continue;
        }
        if !visiting.insert(row.key.name.clone()) {
            return Err(Error::at(
                p.key.span.clone(),
                format!("cyclic parameter dependency on {}", row.key.name),
            ));
        }
        dependencies(&row.requires, rows, visiting, order)?;
        visiting.remove(&row.key.name);
        order.push(row);
    }
    Ok(())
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

struct Selector {
    family: Option<String>,
    requirements: Vec<String>,
    facts: RowSelector,
    nix: String,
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
        for p in m
            .rows
            .iter()
            .flat_map(|r| &r.requires)
            .chain(m.routes.iter().flat_map(|r| &r.requires))
        {
            if let Some(a) = &p.annotation
                && Some(&self.annotation(a)?) != types.get(&p.key.name)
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
        let mut sources = BTreeMap::new();
        let mut row_types = BTreeMap::new();
        let mut parameter_defs = String::new();
        let mut selectors = Vec::new();
        let scope = |names: &[&RowParam]| {
            names
                .iter()
                .map(|r| (r.key.name.clone(), types[&r.key.name].clone()))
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
            let mut deps = Vec::new();
            dependencies(
                &r.requires,
                &m.rows,
                &mut BTreeSet::from([r.key.name.clone()]),
                &mut deps,
            )?;
            let params = scope(&deps);
            let expected = Type::List(Box::new(types[&r.key.name].clone()));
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
                strings(deps.iter().map(|p| p.key.name.as_str()))
            ));
            let mut available = params.clone();
            available.insert(r.key.name.clone(), types[&r.key.name].clone());
            row_types.insert(r.key.name.clone(), available);
            sources.insert(
                r.key.name.clone(),
                self.selection(&r.source).in_scope(&symbols(&params)),
            );
        }
        let make_selector = |this: &mut Self,
                             expr: &Expr,
                             deps: &[&RowParam],
                             family: Option<&str>,
                             condition: &str|
         -> Result<Selector> {
            let params = scope(deps);
            let value = this.expr(expr, &local(&params))?;
            if !accepts(&Type::Module, &value.ty) {
                return Err(Error::at(
                    expr.span.clone(),
                    format!("entrypoint expects Module, found {}", value.ty),
                ));
            }
            let requirements = deps.iter().map(|r| r.key.name.clone()).collect::<Vec<_>>();
            let bindings = requirements
                .iter()
                .map(|n| (n.clone(), sources[n].clone()))
                .collect();
            let selector = this.selection(expr).in_scope(&symbols(&params));
            let nix = format!(
                "{{ id = {}; family = {}; requires = {}; when = {condition}; entry = {}; }}",
                quote(&format!(":entry:{}", expr.span.start)),
                family.map(quote).unwrap_or_else(|| "null".into()),
                strings(requirements.iter().map(String::as_str)),
                row_lambda(&params, &value.nix)
            );
            Ok(Selector {
                family: family.map(str::to_owned),
                requirements,
                facts: RowSelector {
                    bindings,
                    params,
                    selector,
                    span: expr.span.clone(),
                    local: false,
                    many: false,
                    neutral: family.is_none(),
                    optional: false,
                },
                nix,
            })
        };
        for r in &m.rows {
            if let Some(entry) = &r.entrypoint {
                let mut deps = Vec::new();
                dependencies(&r.requires, &m.rows, &mut BTreeSet::new(), &mut deps)?;
                deps.push(r);
                selectors.push(make_selector(self, entry, &deps, None, "(_: true)")?);
            }
        }
        let mut descriptors = BTreeMap::new();
        for f in &m.routes {
            if descriptors.contains_key(&f.name.name) || facts.families.contains_key(&f.name.name) {
                return Err(Error::at(
                    f.name.span.clone(),
                    "duplicate family declaration",
                ));
            }
            let mut deps = Vec::new();
            for enclosing in m.route_chain(f)? {
                dependencies(
                    &enclosing.requires,
                    &m.rows,
                    &mut BTreeSet::new(),
                    &mut deps,
                )?;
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
                selectors.push(make_selector(self, expr, &deps, Some(&f.name.name), &when)?);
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
                let schema = self.schema_expression(expr, &local).ok_or_else(|| {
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
                row_types: row_types.clone(),
                bindings: deps
                    .iter()
                    .map(|r| (r.key.name.clone(), sources[&r.key.name].clone()))
                    .collect(),
                guarded: f.condition.is_some(),
                entrypoint: None,
                row_selectors: Vec::new(),
                parent: parent.clone(),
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
                strings(deps.iter().map(|r| r.key.name.as_str())),
                row_lambda(&params, &key.nix)
            );
            descriptors.insert(f.name.name.clone(), (decl, attr));
        }
        let mut families = String::new();
        for f in &m.routes {
            let (mut decl, attr) = descriptors[&f.name.name].clone();
            let name = quote(&f.name.name);
            let mut indexes = Vec::new();
            for (i, s) in selectors.iter().enumerate() {
                let subset = s.requirements.iter().all(|n| decl.params.contains_key(n));
                let mut selector = s.facts.clone();
                selector.local = s.family.as_ref() == Some(&f.name.name);
                selector.many = !subset;
                selector.optional =
                    !selector.local && s.family.as_ref().is_some_and(|n| descriptors[n].0.guarded);
                decl.row_selectors.push(selector);
                indexes.push(format!("(builtins.elemAt selectors {i})"));
            }
            let children = strings(
                m.routes
                    .iter()
                    .filter(|c| c.parent.as_ref().is_some_and(|p| p.name == f.name.name))
                    .map(|c| c.name.name.as_str()),
            );
            families.push_str(&format!(
                "{name} = {{ {attr} children = {children}; selectors = [ {} ]; }}; ",
                indexes.join(" ")
            ));
            options.push(format!("{{ __yaxFamilies.{name} = {whole}.lib.mkOption {{ type = {whole}.lib.types.listOf {whole}.lib.types.raw; default = []; internal = true; }}; }}"));
            facts.families.insert(f.name.name.clone(), decl);
        }
        configs.push(format!("(let selectors = [ {} ]; in ({}) {{ lib = {whole}.lib; ownerArgs = {whole}; registry = {whole}.config.__yaxFamilies; parameters = {{ {parameter_defs} }}; families = {{ {families} }}; }})",
            selectors.into_iter().map(|s|s.nix).collect::<Vec<_>>().join(" "),include_str!("rows.nix")));
        Ok(())
    }
}
