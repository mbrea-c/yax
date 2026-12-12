use super::*;
use crate::check::config::{RowFacts, RowSelector};
use crate::syntax::AttributeKey;

type Rows<'a> = BTreeMap<String, (&'a Node, &'a RowFacts)>;

// Check requirements against the whole include graph. The same order is
// used to bind sources and to enumerate dependent rows in rows.nix.
struct Dependencies<'a> {
    rows: Rows<'a>,
    order: Vec<String>,
    visiting: BTreeSet<String>,
    partial: bool,
}

impl Dependencies<'_> {
    fn visit(
        &mut self,
        owner: &Node,
        key: &AttributeKey,
        project: &Project<'_>,
    ) -> Result<(), Diagnostic> {
        let name = &key.name;
        if self.order.contains(name) {
            return Ok(());
        }
        let Some(&(node, row)) = self.rows.get(name) else {
            if self.partial {
                return Ok(());
            }
            return Err(project.diagnostic(
                owner,
                &key.span,
                format!("unknown row parameter {name}"),
            ));
        };
        if !self.visiting.insert(name.clone()) {
            return Err(project.diagnostic(
                owner,
                &key.span,
                format!("cyclic parameter dependency on {name}"),
            ));
        }
        for p in &row.requires {
            self.visit(node, p, project)?;
        }
        self.visiting.remove(name);
        self.order.push(name.clone());
        Ok(())
    }

    fn expand(&self, names: impl IntoIterator<Item = String>) -> (Types, Vec<(String, Selection)>) {
        let mut required: BTreeSet<_> = names.into_iter().collect();
        for n in self.order.iter().rev() {
            if required.contains(n) {
                required.extend(self.rows[n].1.requires.iter().map(|k| k.name.clone()));
            }
        }
        let mut params = Types::new();
        let mut bindings = Vec::new();
        for name in &self.order {
            if required.contains(name) {
                let row = self.rows[name].1;
                params.insert(name.clone(), row.ty.clone());
                bindings.push((name.clone(), row.source.clone()));
            }
        }
        (params, bindings)
    }
}

impl Project<'_> {
    pub(super) fn compose_rows(
        &self,
        instance: &Instance,
        families: &mut BTreeMap<String, FamilyInstance>,
        report: &mut ReportFamily,
    ) -> Result<(), Diagnostic> {
        let mut deps = Dependencies {
            rows: BTreeMap::new(),
            order: Vec::new(),
            visiting: BTreeSet::new(),
            partial: instance.partial,
        };
        let mut selectors = Vec::<RowSelector>::new();
        for node in instance
            .modules
            .iter()
            .map(|(n, _)| n)
            .collect::<BTreeSet<_>>()
        {
            let facts = &self.facts[node];
            selectors.extend(facts.selectors.iter().cloned());
            for (name, row) in &facts.rows {
                if deps.rows.insert(name.clone(), (node, row)).is_some() {
                    return Err(self.diagnostic(
                        node,
                        &row.span,
                        format!("duplicate row parameter {name}"),
                    ));
                }
            }
        }
        for (owner, row) in deps.rows.values() {
            for key in &row.requires {
                if let Some((node, target)) = deps.rows.get(&key.name) {
                    report(owner, key, &(node.0.clone(), target.span.start));
                }
            }
        }
        for (name, (node, row)) in deps.rows.clone() {
            deps.visit(
                node,
                &AttributeKey {
                    name,
                    span: row.span.clone(),
                },
                self,
            )?;
        }
        let row_types = deps
            .order
            .iter()
            .map(|n| (n.clone(), deps.expand([n.clone()]).0))
            .collect::<BTreeMap<_, _>>();
        let mut scopes = BTreeMap::new();
        for (name, family) in families.iter().filter(|(_, f)| f.decl.inventory.is_none()) {
            let mut current = family;
            let mut seen = BTreeSet::new();
            let mut required = Vec::new();
            loop {
                if !seen.insert(&current.name) {
                    return Err(self.diagnostic(
                        &family.origin,
                        &family.decl.span,
                        "cyclic family nesting".into(),
                    ));
                }
                for key in &current.decl.requires {
                    deps.visit(&current.origin, key, self)?;
                    if let Some((node, target)) = deps.rows.get(&key.name) {
                        report(&current.origin, key, &(node.0.clone(), target.span.start));
                    }
                    required.push(key.name.clone());
                }
                let Some(parent) = &current.decl.parent else {
                    break;
                };
                let Some(enclosing) = families
                    .get(&parent.name)
                    .filter(|f| f.decl.inventory.is_none())
                else {
                    if instance.partial {
                        break;
                    }
                    return Err(self.diagnostic(
                        &current.origin,
                        &parent.span,
                        format!("unknown enclosing parameterized family {}", parent.name),
                    ));
                };
                report(
                    &current.origin,
                    parent,
                    &(enclosing.origin.0.clone(), enclosing.decl.span.start),
                );
                current = enclosing;
            }
            scopes.insert(name.clone(), deps.expand(required));
        }
        for s in &mut selectors {
            (s.params, s.bindings) = match &s.family {
                Some(n) => scopes[n].clone(),
                None => deps.expand(s.params.keys().cloned()),
            };
        }
        let guarded: BTreeSet<_> = families
            .values()
            .filter(|f| f.decl.guarded)
            .map(|f| f.name.clone())
            .collect();
        for (name, (params, bindings)) in scopes {
            let f = families.get_mut(&name).unwrap();
            let d = &mut f.decl;
            if !instance.partial
                && let Some(missing) = d.params.keys().find(|k| !params.contains_key(*k))
            {
                return Err(self.diagnostic(
                    &f.origin,
                    &d.span,
                    format!("unknown row parameter {missing} in family {name}"),
                ));
            }
            d.bindings = bindings;
            d.params = params;
            d.row_types = row_types.clone();
            for mut s in selectors.iter().cloned() {
                s.local = s.family.as_ref() == Some(&name);
                s.many = s.params.keys().any(|k| !d.params.contains_key(k));
                s.optional = !s.local && s.family.as_ref().is_some_and(|n| guarded.contains(n));
                d.row_selectors.push(s);
            }
        }
        Ok(())
    }
}
