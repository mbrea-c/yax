use super::*;
use crate::check::config::{FamilyFacts, selection::Selection};

#[derive(Clone)]
pub(super) struct FamilyInstance {
    origin: Node,
    name: String,
    pub(super) decl: FamilyFacts,
    members: Vec<Node>,
    children: Vec<Self>,
    entries: BTreeMap<Node, Projection>,
    scopes: BTreeSet<String>,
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
    fn resolve_entrypoints(
        &self,
        family: &mut FamilyInstance,
        env: &BTreeMap<String, Selection>,
        outer: &BTreeMap<String, Types>,
    ) -> Result<(), Diagnostic> {
        family.scopes = outer.keys().cloned().collect();
        family.scopes.insert(family.name.clone());
        let mut local = env.clone();
        local.insert(
            family.decl.parameter.clone(),
            family.decl.source.bind(env, &self.selections).items(),
        );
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
            self.resolve_entrypoints(child, &local, &scopes)?;
        }
        Ok(())
    }

    fn entrypoint_variants(&self, family: &FamilyInstance) -> Vec<Variant> {
        let mut groups = BTreeSet::new();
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
                            children: Vec::new(),
                            entries: Default::default(),
                            scopes: Default::default(),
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
        if declarations.values().any(|f| f.decl.entrypoint.is_some()) {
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
                self.resolve_entrypoints(family, &env, &BTreeMap::new())?;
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
                variant
                    .modules
                    .extend(lifted.into_iter().map(|n| (n, Some(args.clone()))));
                instance.templates.insert((path.clone(), label), variant);
            }
        }
        Ok(())
    }
}
