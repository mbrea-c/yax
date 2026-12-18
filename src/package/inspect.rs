//! Inspection uses the same aliases, provider selections and Nix lock paths as
//! resolution. Only output inspection enumerates dynamically generated names.
use super::{summary::Input, *};
use serde_json::json;

pub fn inputs(root: &Path) -> Result<Value> {
    let root = absolute(root);
    let saved = Lock::read(&root)?;
    let graph = Graph::from_lock(root.clone(), &Buffers::new(), None, &saved)?;
    let package = &graph.nodes[""].package.as_ref().unwrap().package;
    let mut report = json!({
        "name": package.name,
        "version": package.version,
        "path": root,
        "inputs": {},
    });
    let mut typed: BTreeMap<_, _> = graph
        .lock
        .scopes
        .values()
        .flat_map(kinds::ScopeLock::selections)
        .collect();

    // The sorted input paths put parents before children. Keep follows as
    // references, including when several names share one package.
    let pins = graph.lock.input_pins();
    for (id, pin) in &pins {
        if id.starts_with('/') {
            continue; // Private contract checks for overridden inputs.
        }
        let (parent, name) = id.rsplit_once('/').unwrap_or(("", id));
        let mut owner = &mut report;
        if !parent.is_empty() {
            for part in parent.split('/') {
                owner = &mut owner["inputs"][part];
            }
        }
        let node = graph.nodes.get(id);
        let mut data = if let Some(target) = graph
            .lock
            .bindings
            .get(parent)
            .and_then(|edges| edges.get(name))
            .filter(|target| *target != id)
        {
            json!({"follows": target})
        } else if let Input::Follows(target) = pin {
            json!({"follows":target})
        } else if let Some(mut selection) = typed.remove(id) {
            selection["kind"] = json!(graph.requests[id].1.constructor);
            selection["outputType"] = json!(graph.custom[id].output.to_string());
            selection
        } else if let Some(git) = graph.lock.pins.get(id) {
            json!({"kind": if graph.git_source(id) { "Git" } else { "Yax" },
                "source": git.origin, "locked": git})
        } else if let Input::Local(local) = pin {
            json!({"kind": "Yax", "source": local.path, "locked": saved.locals.get(id)})
        } else if let Input::Flake(locked) = pin {
            let mut data = json!({"kind": "Flake", "locked": locked});
            if let Some(dep) = node.and_then(|node| node.flake.as_ref()) {
                data["source"] = json!(dep.url.as_ref().or(dep.path.as_ref()));
            }
            data
        } else {
            return Err(format!("missing pin for {id}. Run yax lock"));
        };
        if let Some(manifest) = node.and_then(|n| n.package.as_ref()) {
            data["name"] = json!(manifest.package.name);
            data["version"] = json!(manifest.package.version);
        }
        owner["inputs"][name] = data;
    }
    // Flake declarations have no entry in the Nix lock until the first lock.
    for (id, node) in &graph.nodes {
        if !id.starts_with('/') && node.flake.is_some() && !pins.contains_key(id) {
            return Err(format!("missing pin for {id}. Run yax lock"));
        }
    }
    Ok(report)
}

pub fn lookup<'a>(root: &'a Value, path: &str) -> Result<(String, &'a Value)> {
    let mut target = path.to_owned();
    let mut seen = BTreeSet::new();
    'follow: loop {
        let mut node = root;
        let mut parts = target.split('/');
        while let Some(name) = parts.next() {
            node = node["inputs"].get(name).ok_or_else(|| {
                let names = node["inputs"]
                    .as_object()
                    .map(|items| items.keys().cloned().collect::<Vec<_>>().join(", "))
                    .unwrap_or_default();
                format!("unknown input {path:?} at {name:?}. Available inputs: {names}")
            })?;
            if let Some(to) = node["follows"].as_str() {
                if !seen.insert(to) {
                    return Err(format!("cyclic follows at {path}"));
                }
                target = parts.fold(to.to_owned(), |prefix, part| edge(&prefix, part));
                continue 'follow;
            }
        }
        return Ok((target, node));
    }
}

pub fn outputs(root: &Path) -> Result<Value> {
    export::inspect_outputs(root)
}

// A singleton array describes an Attrs<T> whose keys are only known to
// Nix. Concrete records and leaf types need no evaluation at all.
fn shape(ty: &Type, dynamic: &mut bool) -> Value {
    match ty {
        Type::Record(fields) | Type::OpenRecord(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, field)| (name.clone(), shape(field, dynamic)))
                .collect(),
        ),
        Type::Attrs(item) => {
            *dynamic = true;
            json!([shape(item, dynamic)])
        }
        _ => json!(ty.to_string()),
    }
}

pub(super) fn output_types(ty: &Type, tree: &Path) -> Result<Value> {
    let mut dynamic = false;
    let plan = match check::shape(ty).as_ref() {
        Type::Dyn => shape(&Type::Attrs(Box::new(Type::Dyn)), &mut dynamic),
        root => shape(root, &mut dynamic),
    };
    if !dynamic {
        return Ok(plan);
    }

    // Pin the temporary tree so getFlake works in pure evaluation. Walk
    // only the sets described by the type, never inspect a derivation.
    let hash = cmd(nix().args(["hash", "path"]).arg(tree))?;
    let mut url = url::Url::from_file_path(tree).map_err(|_| "invalid snapshot path")?;
    url.query_pairs_mut().append_pair("narHash", &hash);
    let reference = format!("path:{}", &url[url::Position::BeforePath..]);
    let expr = format!(
        r#"
        let
          inspect = schema: value:
            if builtins.isList schema then
              builtins.mapAttrs (_: inspect (builtins.head schema)) value
            else if builtins.isAttrs schema then
              builtins.mapAttrs (name: field: inspect field (builtins.getAttr name value)) schema
            else schema;
          outputs = (builtins.getFlake {}).outputs;
        in inspect (builtins.fromJSON {}) (builtins.removeAttrs outputs [ "yaxTypeSignatures" ])
    "#,
        check::quote(&reference),
        check::quote(&plan.to_string())
    );
    let raw = cmd(nix().args([
        "eval",
        "--json",
        "--no-write-lock-file",
        "--option",
        "allow-import-from-derivation",
        "false",
        "--expr",
        &expr,
    ]))?;
    serde_json::from_str(&raw).map_err(|e| format!("invalid output tree: {e}"))
}
