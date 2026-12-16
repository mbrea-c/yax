//! Inspection uses the same aliases, provider selections and Nix lock paths as
//! resolution. Only "show" needs to enumerate dynamically generated outputs.
use super::{summary::Input, *};
use serde_json::json;
use std::fmt::Write;

pub fn info(root: &Path, input: Option<&str>, as_json: bool) -> Result<String> {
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
            if let Some(pin) = graph.releases.get(id) {
                data["kind"] = json!("CratesIo");
                data["source"] = json!(pin.url);
                data["name"] = json!(pin.release.name);
                data["version"] = json!(pin.release.version);
            } else if let Some(dep) = node.and_then(|node| node.flake.as_ref()) {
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
    if let Some(path) = input {
        let (target, selected) = lookup(&report, path)?;
        let mut data = selected.clone();
        data["input"] = json!(path);
        if target != path {
            data["follows"] = json!(target);
        }
        report = data;
    }
    if as_json {
        return serde_json::to_string_pretty(&report).map_err(|e| e.to_string());
    }
    Ok(describe(&report))
}

fn lookup<'a>(root: &'a Value, path: &str) -> Result<(String, &'a Value)> {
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

fn brief(node: &Value) -> String {
    if let Some(to) = node["follows"].as_str() {
        return format!("follows {to}");
    }
    let locked = &node["locked"];
    let mut text = node["kind"].as_str().unwrap_or("input").to_string();
    if let Some(name) = node["entry"].as_str().or(node["name"].as_str()) {
        write!(text, " {name}").unwrap();
    }
    if let Some(version) = node["version"].as_str().or(locked["version"].as_str()) {
        write!(text, " {version}").unwrap();
    }
    if let Some(source) = node["source"].as_str() {
        if let Some(manifest) = locked["manifest"].as_str() {
            write!(text, "  {source}/{manifest}").unwrap();
        } else {
            write!(text, "  {source}").unwrap();
        }
    } else if let (Some(owner), Some(repo)) = (locked["owner"].as_str(), locked["repo"].as_str()) {
        write!(text, "  {owner}/{repo}").unwrap();
    } else if let Some(url) = locked["url"].as_str().or(locked["path"].as_str()) {
        write!(text, "  {url}").unwrap();
    }
    if let Some(rev) = locked["rev"].as_str()
        && !node["source"].as_str().is_some_and(|s| s.ends_with(rev))
    {
        write!(text, "  {}", rev.chars().take(12).collect::<String>()).unwrap();
    }
    if let Some(bins) = locked["bins"].as_object() {
        for name in bins.keys() {
            write!(text, "  bin.{name}").unwrap();
        }
    }
    text
}

fn describe(report: &Value) -> String {
    let mut out = String::new();
    for (key, label) in [
        ("input", "Input"),
        ("follows", "Follows"),
        ("kind", "Kind"),
        ("name", "Name"),
        ("version", "Version"),
        ("path", "Path"),
        ("provider", "Provider"),
        ("source", "Source"),
        ("scope", "Scope"),
        ("entry", "Entry"),
        ("outputType", "Output type"),
    ] {
        if let Some(value) = report[key].as_str() {
            writeln!(out, "{label:<13}{value}").unwrap();
        }
    }
    if let Some(fields) = report["request"].as_object() {
        for (key, value) in fields {
            if value != "" && value != &report["locked"][key] && value != &report["scope"] {
                writeln!(out, "{:<13}{key} = {value}", "Requested").unwrap();
            }
        }
    }
    if let Some(value) = report.get("locked") {
        if let Some(fields) = value.as_object() {
            for (key, val) in fields {
                if val.is_null()
                    || val == &report[key]
                    || (matches!(key.as_str(), "url" | "path" | "origin")
                        && val == &report["source"])
                    || (key == "package" && val == &report["entry"])
                    || (key == "manifest" && val == &report["scope"])
                {
                    continue;
                }
                if key == "bins"
                    && let Some(bins) = val.as_object()
                {
                    for (name, features) in bins {
                        write!(out, "{:<13}bin.{name}", "Target").unwrap();
                        if features.as_array().is_some_and(|xs| !xs.is_empty()) {
                            write!(out, "  features {features}").unwrap();
                        }
                        out.push('\n');
                    }
                    continue;
                }
                let label = match key.as_str() {
                    "rev" => "Revision",
                    "version" => "Version",
                    "narHash" | "nar_hash" => "NAR hash",
                    "lastModified" => "Modified (s)",
                    "owner" => "Owner",
                    "repo" => "Repository",
                    "type" => "Source type",
                    "dir" => "Directory",
                    "branch" => "Branch",
                    "range" => "Range",
                    "requested_rev" => "Requested",
                    _ => key,
                };
                write!(out, "{label:<12} ").unwrap();
                if let Some(s) = val.as_str() {
                    writeln!(out, "{s}").unwrap();
                } else {
                    writeln!(out, "{val}").unwrap();
                }
            }
        } else if value.is_null() && report["kind"] == "Yax" {
            writeln!(out, "{:<13}unlocked local path", "Status").unwrap();
        } else {
            writeln!(out, "{:<13}{value}", "Locked").unwrap();
        }
    }
    if let Some(files) = report["lockFiles"].as_object() {
        for file in files.values() {
            if let Some(path) = file["path"].as_str()
                && report["scope"] != path
            {
                writeln!(out, "{:<13}{path}", "File").unwrap();
            }
        }
    }
    if let Some(inputs) = report["inputs"].as_object() {
        if inputs.is_empty() {
            out.push_str("Inputs       (none)");
        } else {
            out.push_str("Inputs\n");
            tree(&mut out, inputs, "", true);
        }
    }
    out.trim_end().to_string()
}

fn tree(out: &mut String, fields: &serde_json::Map<String, Value>, prefix: &str, inputs: bool) {
    for (i, (name, value)) in fields.iter().enumerate() {
        let last = i + 1 == fields.len();
        let branch = if last { "└──" } else { "├──" };
        write!(out, "{prefix}{branch} {name}").unwrap();
        let children = if inputs {
            write!(out, "  {}", brief(value)).unwrap();
            value["inputs"].as_object()
        } else {
            if let Some(ty) = value.as_str() {
                write!(out, "  {ty}").unwrap();
            }
            value.as_object()
        };
        out.push('\n');
        if let Some(children) = children {
            let next = format!("{prefix}{}", if last { "    " } else { "│   " });
            tree(out, children, &next, inputs);
        }
    }
}

pub fn show(root: &Path, as_json: bool) -> Result<String> {
    let outputs = export::inspect_outputs(root)?;
    if as_json {
        return serde_json::to_string_pretty(&outputs).map_err(|e| e.to_string());
    }
    let fields = outputs
        .as_object()
        .ok_or("expected a set of package outputs")?;
    if fields.is_empty() {
        return Ok("Outputs      (none)".into());
    }
    let mut out = String::from("Outputs\n");
    tree(&mut out, fields, "", false);
    Ok(out.trim_end().into())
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

pub(super) fn outputs(ty: &Type, tree: &Path) -> Result<Value> {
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
