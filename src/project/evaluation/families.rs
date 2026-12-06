use super::*;
use crate::check::config::{FamilyFacts, selection::Selection};

#[derive(Clone)]
pub(super) struct FamilyInstance {
    origin: Node,
    name: String,
    pub(super) decl: FamilyFacts,
    members: Vec<Node>,
    optional_members: BTreeMap<BTreeSet<String>, BTreeSet<Node>>,
    children: Vec<Self>,
    entries: BTreeMap<Node, Projection>,
    scopes: BTreeSet<String>,
    row_groups: Vec<Vec<BTreeSet<Node>>>,
    row_params: BTreeMap<Node, Types>,
}

#[derive(Clone, Default)]
struct Projection {
    modules: BTreeSet<Node>,
    slots: BTreeMap<String, BTreeSet<Node>>,
}

impl FamilyInstance {
    fn descendant_contributions(&self, family: &str, groups: &mut BTreeSet<BTreeSet<Node>>) {
        for entry in self.entries.values() {
            if let Some(nodes) = entry.slots.get(family) {
                groups.insert(nodes.clone());
            }
        }
        for child in &self.children {
            child.descendant_contributions(family, groups);
        }
    }
}

struct Variant {
    label: String,
    entry: Option<Node>,
    projected: BTreeSet<Node>,
    lifted: BTreeSet<Node>,
}

impl Project<'_> {
    fn resolve_row_selectors(
        &self,
        family: &mut FamilyInstance,
        env: &BTreeMap<String, Selection>,
        destinations: &BTreeMap<String, bool>,
    ) -> Result<(), Diagnostic> {
        if family.decl.row_selectors.is_empty() {
            return Ok(());
        }
        let mut rows = vec![env.clone()];
        for (name, source) in &family.decl.bindings {
            rows = rows
                .into_iter()
                .flat_map(|row| {
                    let mut values = source.bind(&row, &self.selections).list_rows();
                    if values.is_empty() {
                        values.push(Selection::Choices(Vec::new()));
                    }
                    values.into_iter().map(move |value| {
                        let mut r = row.clone();
                        r.insert(name.clone(), value);
                        r
                    })
                })
                .collect();
        }
        let mut variants = BTreeSet::new();
        for row in rows {
            let mut combined = BTreeSet::from([BTreeSet::new()]);
            for s in &family.decl.row_selectors {
                let mut bindings = row.clone();
                for (name, source) in &s.bindings {
                    if !family.decl.params.contains_key(name) {
                        bindings.insert(
                            name.clone(),
                            source.bind(&bindings, &self.selections).items(),
                        );
                    }
                }
                let mut entries = BTreeSet::new();
                if !s
                    .selector
                    .bind(&bindings, &self.selections)
                    .targets(&mut entries)
                {
                    return Err(self.diagnostic(
                        &family.origin,
                        &s.span,
                        format!(
                            "cannot determine every module selected by the {} entrypoint",
                            family.name
                        ),
                    ));
                }
                let mut choices = BTreeSet::new();
                for entry in entries {
                    // Branch only on guards crossed while projecting into a different
                    // destination. All visits to one guard use the same decision.
                    let mut guards = vec![BTreeMap::<String, bool>::new()];
                    while let Some(decisions) = guards.pop() {
                        let mut branch = None;
                        let mut nodes = BTreeSet::new();
                        let mut pending = vec![(entry.clone(), s.local, s.neutral)];
                        let mut seen = BTreeSet::new();
                        while let Some((n, active, neutral)) = pending.pop() {
                            if !seen.insert((n.clone(), active, neutral)) {
                                continue;
                            }
                            let f = &self.facts[&n];
                            if neutral
                                && (!f.writes.is_empty()
                                    || !f.options.is_empty()
                                    || !f.foreign.is_empty()
                                    || f.freeform.is_some())
                            {
                                return Err(self.diagnostic(&n,&f.span,"put parameter entrypoint settings and foreign imports inside a family contribution".into()));
                            }
                            let mut available = family.decl.params.clone();
                            available.extend(s.params.clone());
                            if let Some(missing) =
                                f.params.iter().find(|p| !available.contains_key(*p))
                            {
                                return Err(self.diagnostic(
                                &n,
                                &f.span,
                                format!(
                                    "family parameter {missing} is unavailable at this destination"
                                ),
                            ));
                            }
                            if active {
                                nodes.insert(n.clone());
                                family.row_params.insert(n.clone(), available);
                            }
                            pending.extend(
                                f.imports
                                    .iter()
                                    .filter_map(|(n, _)| n.clone())
                                    .map(|n| (n, active, neutral)),
                            );
                            for (name, body) in &f.contributions {
                                if !destinations.contains_key(&name.name) {
                                    return Err(self.diagnostic(
                                        &n,
                                        &name.span,
                                        format!("unknown family {}", name.name),
                                    ));
                                }
                                if !active
                                    && name.name == family.name
                                    && let Some(capture) = f.contribution_captures[body]
                                        .iter()
                                        .find(|k| !f.params.contains(*k) && k.as_str() != "lib")
                                {
                                    return Err(self.diagnostic(&n,&name.span,format!("contribution to {} captures {capture} from a different module context",name.name)));
                                }
                                if name.name != family.name && destinations[&name.name] {
                                    match decisions.get(&name.name) {
                                        Some(false) => continue,
                                        None => {
                                            branch = Some(name.name.clone());
                                            break;
                                        }
                                        Some(true) => (),
                                    }
                                }
                                pending.push((body.clone(), name.name == family.name, false));
                            }
                            if branch.is_some() {
                                break;
                            }
                        }
                        if let Some(name) = branch {
                            let mut yes = decisions.clone();
                            yes.insert(name.clone(), true);
                            let mut no = decisions;
                            no.insert(name, false);
                            guards.extend([yes, no]);
                        } else {
                            choices.insert(nodes);
                        }
                    }
                }
                if s.optional {
                    choices.insert(BTreeSet::new());
                }
                if s.many {
                    let mut sets = BTreeSet::from([BTreeSet::new()]);
                    for c in choices {
                        let extra = sets
                            .iter()
                            .map(|p| p.union(&c).cloned().collect())
                            .collect::<Vec<_>>();
                        sets.extend(extra);
                    }
                    choices = sets;
                }
                if !choices.is_empty() {
                    combined = combined
                        .iter()
                        .flat_map(|a| choices.iter().map(move |b| a.union(b).cloned().collect()))
                        .collect();
                }
            }
            variants.extend(combined);
        }
        family.row_groups.push(variants.into_iter().collect());
        family.scopes.extend(destinations.keys().cloned());
        Ok(())
    }

    fn resolve_entrypoints(
        &self,
        family: &mut FamilyInstance,
        env: &BTreeMap<String, Selection>,
        outer: &BTreeMap<String, Types>,
        destinations: &BTreeMap<String, bool>,
    ) -> Result<(), Diagnostic> {
        family.scopes = outer.keys().cloned().collect();
        family.scopes.insert(family.name.clone());
        let mut local = env.clone();
        if let Some((parameter, source)) = &family.decl.inventory {
            local.insert(
                parameter.clone(),
                source.bind(env, &self.selections).items(),
            );
        }
        self.resolve_row_selectors(family, env, destinations)?;
        if let Some((selector, span)) = &family.decl.entrypoint {
            let mut nodes = BTreeSet::new();
            if !selector.bind(&local, &self.selections).targets(&mut nodes) {
                return Err(self.diagnostic(
                    &family.origin,
                    span,
                    format!(
                        "cannot determine every module selected by the {} entrypoint",
                        family.name
                    ),
                ));
            }
            for node in nodes {
                let mut projection = Projection::default();
                let mut queue = vec![node.clone()];
                while let Some(member) = queue.pop() {
                    if !projection.modules.insert(member.clone()) {
                        continue;
                    }
                    let facts = self.facts.get(&member).ok_or_else(|| {
                        self.diagnostic(
                            &family.origin,
                            span,
                            "missing entrypoint module signature".into(),
                        )
                    })?;
                    queue.extend(facts.imports.iter().filter_map(|(n, _)| n.clone()));
                    for (name, body) in &facts.contributions {
                        if let Some(params) = outer.get(&name.name)
                            && let Some(capture) =
                                facts.contribution_captures[body].iter().find(|k| {
                                    if facts.params.contains(*k) {
                                        !params.contains_key(*k)
                                    } else {
                                        k.as_str() != "lib"
                                    }
                                })
                        {
                            return Err(self.diagnostic(&member, &name.span, format!("contribution to {} captures {capture} from the selected module; bind the values available at the destination in the contribution's own header", name.name)));
                        }
                        projection
                            .slots
                            .entry(name.name.clone())
                            .or_default()
                            .insert(body.clone());
                    }
                }
                family.entries.insert(node, projection);
            }
        }
        let mut scopes = outer.clone();
        scopes.insert(family.name.clone(), family.decl.params.clone());
        for child in &mut family.children {
            self.resolve_entrypoints(child, &local, &scopes, destinations)?;
        }
        Ok(())
    }

    fn entrypoint_variants(&self, family: &FamilyInstance) -> Vec<Variant> {
        let mut groups = BTreeSet::new();
        groups.extend(family.optional_members.values().cloned());
        for child in &family.children {
            child.descendant_contributions(&family.name, &mut groups);
        }
        // Several inventory rows can request the same ancestor contribution.
        // A host can also have no children. Check distinct module combinations.
        let mut combinations = BTreeSet::from([BTreeSet::new()]);
        for group in groups {
            let extra: Vec<_> = combinations
                .iter()
                .map(|set| set.union(&group).cloned().collect())
                .collect();
            combinations.extend(extra);
        }
        for group in &family.row_groups {
            combinations = combinations
                .iter()
                .flat_map(|a| group.iter().map(move |b| a.union(b).cloned().collect()))
                .collect();
        }
        let mut entries: Vec<_> = family
            .entries
            .iter()
            .map(|(n, p)| (Some(n), Some(p)))
            .collect();
        if entries.is_empty() {
            entries.push((None, None));
        }
        let mut variants = Vec::new();
        for (node, projection) in entries {
            let name = node
                .and_then(|node| self.facts[node].identity.as_ref())
                .map(|(_, id)| id.rsplit("::").next().unwrap_or(id));
            let label =
                name.map_or_else(|| family.name.clone(), |n| format!("{}:{n}", family.name));
            for combined in &combinations {
                let mut lifted = combined.clone();
                if let Some(bodies) = projection.and_then(|p| p.slots.get(&family.name)) {
                    lifted.extend(bodies.iter().cloned());
                }
                let label = if node.is_some() || combinations.len() > 1 {
                    format!("{label}#{}", variants.len() + 1)
                } else {
                    label.clone()
                };
                variants.push(Variant {
                    label,
                    entry: node.cloned(),
                    projected: projection.map(|p| p.modules.clone()).unwrap_or_default(),
                    lifted,
                });
            }
        }
        variants
    }

    pub(super) fn collect_families(
        &self,
        instance: &mut Instance,
        prefix: &[String],
    ) -> Result<(), Diagnostic> {
        let mut declarations = BTreeMap::new();
        let mut contributions = Vec::new();
        let mut seen = BTreeSet::new();
        for (node, _) in &instance.modules {
            if !seen.insert(node) {
                continue;
            }
            let facts = &self.facts[node];
            for (name, d) in &facts.families {
                if declarations
                    .insert(
                        name.clone(),
                        FamilyInstance {
                            origin: node.clone(),
                            name: name.clone(),
                            decl: d.clone(),
                            members: Vec::new(),
                            optional_members: BTreeMap::new(),
                            children: Vec::new(),
                            entries: Default::default(),
                            scopes: Default::default(),
                            row_groups: Vec::new(),
                            row_params: BTreeMap::new(),
                        },
                    )
                    .is_some()
                {
                    return Err(self.diagnostic(node, &d.span, format!("duplicate family {name}")));
                }
            }
            for (name, body) in &facts.contributions {
                if !instance
                    .projected
                    .get(node)
                    .is_some_and(|scopes| scopes.contains(&name.name))
                {
                    contributions.push((node, name, body));
                }
            }
        }
        for (node, name, body) in contributions {
            if let Some(family) = declarations.get_mut(&name.name) {
                if family.decl.inventory.is_none() {
                    let mut params = family.decl.params.clone();
                    for name in &self.facts[body].params {
                        let ty = family.decl.row_types.get(name).ok_or_else(|| {
                            self.diagnostic(
                                body,
                                &self.facts[body].span,
                                format!("unknown row parameter {name}"),
                            )
                        })?;
                        params.extend(ty.clone());
                    }
                    let mut pending = vec![body.clone()];
                    let mut seen = BTreeSet::new();
                    while let Some(n) = pending.pop() {
                        if !seen.insert(n.clone()) {
                            continue;
                        }
                        family.row_params.insert(n.clone(), params.clone());
                        pending
                            .extend(self.facts[&n].imports.iter().filter_map(|(n, _)| n.clone()));
                    }
                    let additional: BTreeSet<_> = params
                        .keys()
                        .filter(|n| !family.decl.params.contains_key(*n))
                        .cloned()
                        .collect();
                    if !additional.is_empty() {
                        family
                            .optional_members
                            .entry(additional)
                            .or_default()
                            .insert(body.clone());
                        continue;
                    }
                }
                family.members.push(body.clone());
            } else if !instance.partial {
                return Err(self.diagnostic(
                    node,
                    &name.span,
                    format!("unknown family {}", name.name),
                ));
            }
        }
        fn children(
            parent: Option<&str>,
            all: &BTreeMap<String, FamilyInstance>,
        ) -> Vec<FamilyInstance> {
            all.values()
                .filter(|f| f.decl.parent.as_deref() == parent)
                .map(|f| {
                    let mut f = f.clone();
                    f.children = children(Some(&f.name), all);
                    f
                })
                .collect()
        }
        let mut roots = children(None, &declarations);
        if declarations
            .values()
            .any(|f| f.decl.entrypoint.is_some() || !f.decl.row_selectors.is_empty())
        {
            let writes = instance
                .writes
                .iter()
                .map(|(_, w)| Selection::at(&w.path, w.selection.clone()));
            let defaults = instance
                .modules
                .iter()
                .flat_map(|(n, _)| &self.facts[n].defaults)
                .map(|(path, v)| Selection::at(path, v.clone()));
            let config = Selection::choices(writes.chain(defaults));
            let env = BTreeMap::from([(
                "config".into(),
                if instance.open {
                    Selection::Unknown
                } else {
                    config.bind(&BTreeMap::new(), &self.selections)
                },
            )]);
            for family in &mut roots {
                self.resolve_entrypoints(
                    family,
                    &env,
                    &BTreeMap::new(),
                    &declarations
                        .iter()
                        .map(|(n, f)| (n.clone(), f.decl.guarded))
                        .collect(),
                )?;
            }
        }
        instance.families.extend(roots);
        self.collect_foreign_schema(instance, prefix)?;
        let mut destinations = BTreeSet::new();
        for f in std::mem::take(&mut instance.families) {
            let d = &f.decl;
            let path = &d.path;
            if !destinations.insert(path.clone()) {
                return Err(self.diagnostic(
                    &f.origin,
                    &d.span,
                    format!("multiple families target {}", dotted(prefix, path)),
                ));
            }
            let native = instance.policies.get(path) == Some(&Some(Policy::AttrsOfSubmodules));
            let value = instance.typed_options.get(path);
            let valid = if d.evaluator.is_some() {
                matches!(value,Some(Type::Attrs(ty)) if **ty==Type::Dyn)
            } else {
                native
            };
            if !valid {
                return Err(self.diagnostic(
                    &f.origin,
                    &d.span,
                    format!(
                        "family {} needs a declared keyed {} at {}",
                        f.name,
                        if d.evaluator.is_some() {
                            "output"
                        } else {
                            "submodule option"
                        },
                        dotted(prefix, path)
                    ),
                ));
            }
            let base = instance.destinations.get(path).cloned().unwrap_or_default();
            let mut args = base.args.unwrap_or_default();
            for n in [
                "lib",
                "config",
                "options",
                "specialArgs",
                "_class",
                "_prefix",
            ] {
                args.entry(n.into()).or_insert(Type::Dyn);
            }
            let schema = if let Some(expr) = &d.evaluator {
                Some(foreign::Schema::new(&f.origin.0, expr.clone()))
            } else {
                instance
                    .schema
                    .as_ref()
                    .filter(|_| instance.foreign_destinations.contains(path))
                    .map(|s| s.child(path))
            };
            if d.evaluator.is_none() {
                args.insert("name".into(), Type::String);
            }
            let variants = self.entrypoint_variants(&f);
            let mut child = Instance {
                family: true,
                member_params: f.row_params.clone(),
                params: Some(d.params.clone()),
                evaluated_output: d.evaluator.is_some(),
                schema,
                families: f.children,
                ..Instance::default()
            };
            for base in base.bases {
                if let Some(n) = base {
                    child.modules.push((n, Some(args.clone())));
                } else {
                    return Err(self.diagnostic(
                        &f.origin,
                        &d.span,
                        "cannot certify an opaque base module for a family".into(),
                    ));
                }
            }
            child
                .modules
                .extend(f.members.into_iter().map(|n| (n, Some(args.clone()))));
            for Variant {
                label,
                entry,
                projected,
                lifted,
            } in variants
            {
                let mut variant = child.clone();
                if let Some(node) = entry {
                    variant.modules.push((node, Some(args.clone())));
                }
                for source in projected {
                    variant.projected.insert(source, f.scopes.clone());
                }
                for n in &lifted {
                    if let Some(params) = f.row_params.get(n) {
                        variant.member_params.insert(n.clone(), params.clone());
                        variant.projected.insert(n.clone(), f.scopes.clone());
                    }
                }
                variant
                    .modules
                    .extend(lifted.into_iter().map(|n| (n, Some(args.clone()))));
                instance.templates.insert((path.clone(), label), variant);
            }
        }
        Ok(())
    }
}
