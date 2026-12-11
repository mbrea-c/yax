use super::*;
use rnix::SyntaxKind::{NODE_ATTRPATH, NODE_IDENT, NODE_PAREN, NODE_SELECT, NODE_STRING};
use serde_json::{Map, Value, json};

/// A bare set, a dynamic selection or an unfamiliar expression can observe any
/// member (including the set of names). Only narrow ordinary literal selections.
fn selections(expr: &str, set: &str) -> Option<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    if !expr.contains(set) {
        return Some(names);
    }
    let ast = rnix::Root::parse(expr);
    if !ast.errors().is_empty() {
        return None;
    }
    for node in ast
        .syntax()
        .descendants()
        .filter(|n| n.kind() == NODE_IDENT && n.text() == set)
    {
        let mut base = node;
        while base.parent().is_some_and(|p| p.kind() == NODE_PAREN) {
            base = base.parent()?;
        }
        let select = base.parent()?;
        if select.kind() != NODE_SELECT || select.children().next()? != base {
            return None;
        }
        let attr = select
            .children()
            .find(|n| n.kind() == NODE_ATTRPATH)?
            .children()
            .next()?;
        let name = match attr.kind() {
            NODE_IDENT => attr.text().to_string(),
            NODE_STRING if attr.children().next().is_none() => {
                serde_json::from_str(&attr.text().to_string()).ok()?
            }
            _ => return None,
        };
        names.insert(name);
    }
    Some(names)
}

pub(super) fn scope_inputs(expr: &str, ctx: &crate::modules::Context) -> String {
    let names = selections(expr, "inputs");
    if names.as_ref().is_some_and(BTreeSet::is_empty) {
        return format!("({expr})");
    }
    let bindings = ctx
        .nix_inputs
        .iter()
        .filter(|(name, _)| names.as_ref().is_none_or(|names| names.contains(*name)))
        .map(|(name, root)| {
            format!(
                "{} = allInputs.{};",
                crate::check::quote(name),
                crate::check::quote(root)
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "(let inputs = {{ self = throw \"the package outputs are unavailable during option discovery\"; {bindings} }}; in {expr})"
    )
}

// Resolve follows against the original root before dropping unrelated edges.
// On malformed or exceptionally deep paths leave resolution to Nix.
fn resolve<'a>(lock: &'a Value, edge: &'a Value, depth: usize) -> Option<&'a str> {
    if depth > 64 {
        return None;
    }
    if let Some(id) = edge.as_str() {
        return Some(id);
    }
    let mut id = lock["root"].as_str()?;
    for name in edge.as_array()? {
        id = resolve(
            lock,
            lock["nodes"][id]["inputs"].get(name.as_str()?)?,
            depth + 1,
        )?;
    }
    Some(id)
}

// Node IDs such as nixpkgs_2 are assigned by the root flake. Give reachable
// nodes stable names in edge order so an equivalent package sees the same key.
fn intern<'a>(
    id: &'a str,
    names: &mut BTreeMap<&'a str, String>,
    pending: &mut Vec<&'a str>,
) -> String {
    let next = names.len();
    names
        .entry(id)
        .or_insert_with(|| {
            pending.push(id);
            next.to_string()
        })
        .clone()
}

pub(super) fn projected_lock<'a>(
    lock: &Value,
    expressions: impl Iterator<Item = &'a str>,
) -> Option<Value> {
    if lock.is_null() {
        return Some(Value::Null);
    }
    let root = lock["root"].as_str()?;
    let nodes = lock["nodes"].as_object()?;
    let mut names = BTreeSet::new();
    for expr in expressions {
        names.extend(selections(expr, "allInputs")?);
    }
    let mut pins = Map::new();
    let mut roots = Map::new();
    let mut pending = Vec::new();
    let mut ids = BTreeMap::new();
    for name in names {
        if let Some(edge) = nodes.get(root)?["inputs"].get(&name) {
            let target = resolve(lock, edge, 0)?;
            roots.insert(name, json!(intern(target, &mut ids, &mut pending)));
        }
    }
    while let Some(id) = pending.pop() {
        // An input pointing back to the root exposes the entire root set.
        if id == root {
            return None;
        }
        let mut node = nodes.get(id)?.clone();
        // Only the resolved fetch parameters affect the value returned by Nix.
        node.as_object_mut()?.remove("original");
        if let Some(edges) = nodes[id]["inputs"].as_object() {
            for (name, edge) in edges {
                let target = resolve(lock, edge, 0)?;
                node["inputs"][name] = json!(intern(target, &mut ids, &mut pending));
            }
        }
        pins.insert(ids[id].clone(), node);
    }
    pins.insert("root".into(), json!({"inputs":roots}));
    Some(json!({"root":"root", "nodes":pins}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_resolve_before_unrelated_branches_are_removed() {
        let lock = json!({"root":"root","nodes":{
            "root":{"inputs":{"hm":"hm","unused":"p","tools":"t","shared":["tools","lib"]}},
            "hm":{"inputs":{"pkgs":["shared"]}},
            "t":{"inputs":{"lib":"n"}},
            "n":{"locked":{"rev":"a"}},
            "p":{"locked":{"rev":"ignored"}}
        }});
        let project =
            |lock: &Value| projected_lock(lock, [r#"allInputs."hm""#].into_iter()).unwrap();
        let expected = project(&lock);
        assert_eq!(expected["nodes"].as_object().unwrap().len(), 3);
        assert_eq!(expected["nodes"]["0"]["inputs"]["pkgs"], "1");
        let mut renamed = lock.clone();
        renamed["nodes"]["pkgs_42"] = renamed["nodes"]
            .as_object_mut()
            .unwrap()
            .remove("n")
            .unwrap();
        renamed["nodes"]["t"]["inputs"]["lib"] = json!("pkgs_42");
        assert_eq!(project(&renamed), expected);
        let mut changed = lock.clone();
        changed["nodes"]["p"]["locked"]["rev"] = json!("new-plugin");
        assert_eq!(project(&changed), expected);
        changed["nodes"]["n"]["locked"]["rev"] = json!("b");
        assert_ne!(project(&changed), expected);
        changed["nodes"]["t"]["inputs"]["lib"] = json!("p");
        assert_eq!(
            project(&changed)["nodes"]["1"]["locked"]["rev"],
            "new-plugin"
        );
        for expr in ["builtins.attrNames allInputs", "allInputs.${key}"] {
            assert!(projected_lock(&lock, [expr].into_iter()).is_none());
        }
    }
}
