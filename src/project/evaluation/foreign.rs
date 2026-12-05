use super::*;
use crate::check::quote;
use serde_json::Value;

// A schema is an evaluator plus its actual imported modules, followed by zero or
// more keyed submodule boundaries. No inventory key participates in its identity.
#[derive(Clone)]
pub(super) struct Schema {
    origin: PathBuf,
    evaluator: String,
    parents: Vec<(Vec<String>, OptionPath)>,
    modules: Vec<String>,
}
impl Schema {
    pub(super) fn new(origin: &Path, evaluator: String) -> Self {
        Self {
            origin: origin.into(),
            evaluator,
            parents: Vec::new(),
            modules: Vec::new(),
        }
    }
    pub(super) fn child(&self, path: &OptionPath) -> Self {
        let mut child = self.clone();
        child
            .parents
            .push((std::mem::take(&mut child.modules), path.clone()));
        child
    }
    fn options(&self) -> String {
        let mut levels = self
            .parents
            .iter()
            .map(|(m, p)| (m, Some(p)))
            .chain(std::iter::once((&self.modules, None)));
        let (modules, mut next) = levels.next().unwrap();
        let mut options = format!(
            "(({}) {{ modules = [ {} ]; }}).options",
            self.evaluator,
            modules.join(" ")
        );
        for (modules, path) in levels {
            let key = next
                .unwrap()
                .iter()
                .map(|s| quote(s))
                .collect::<Vec<_>>()
                .join(".");
            options = format!(
                "(let container = ({options}).{key}.type; t = container.nestedTypes.elemType or container; in (t.substSubModules (t.getSubModules ++ [ {} ])).getSubOptions [])",
                modules.join(" ")
            );
            next = path;
        }
        options
    }
}

impl Project<'_> {
    pub(super) fn collect_foreign_schema(
        &self,
        instance: &mut Instance,
        prefix: &[String],
    ) -> Result<(), Diagnostic> {
        let Some(schema) = instance.schema.as_mut() else {
            if instance.family && instance.open {
                let (node, _) = &instance.modules[0];
                return Err(self.diagnostic(
                    node,
                    &(node.1..node.1),
                    "a closed family needs a schema for its foreign imports".into(),
                ));
            }
            return Ok(());
        };
        let origin = (schema.origin.clone(), 0);
        let mut requests = BTreeSet::new();
        let mut arguments = BTreeSet::new();
        for (node, args) in &instance.modules {
            let f = &self.facts[node];
            for (span, expr) in &f.foreign {
                let Some(expr) = expr else {
                    return Err(self.diagnostic(
                        node,
                        span,
                        "cannot resolve this foreign module during schema checking".into(),
                    ));
                };
                let ctx = &self.module_contexts[&node.0];
                schema.modules.push(scope_inputs(expr, ctx));
            }
            if let Some(args) = args {
                arguments.extend(
                    f.requested
                        .iter()
                        .filter(|n| !args.contains_key(*n))
                        .cloned(),
                );
            }
            requests.extend(f.reads.iter().cloned());
            requests.extend(f.options.keys().cloned());
        }
        for (node, _) in &instance.modules {
            let mut definitions = String::new();
            for (path, value) in &self.facts[node].static_config {
                if (1..=path.len()).any(|n| instance.policies.contains_key(&path[..n])) {
                    continue;
                }
                let keys = path.iter().map(|k| quote(k)).collect::<Vec<_>>().join(".");
                let value = scope_inputs(value, &self.module_contexts[&node.0]);
                definitions.push_str(&format!("{keys} = {value}; "));
            }
            if !definitions.is_empty() {
                schema.modules.push(format!(
                    "({{lib, ...}}: {{ config = {{ _module.check = lib.mkForce false; {definitions} }}; }})"
                ));
            }
        }
        requests.extend(instance.writes.iter().map(|(_, w)| w.path.clone()));
        requests.extend(instance.families.iter().map(|f| f.decl.path.clone()));
        let requests: BTreeSet<_> = requests
            .iter()
            .flat_map(|p| (1..=p.len()).map(|i| p[..i].to_vec()))
            .collect();
        instance.open = false;
        if requests.is_empty() && arguments.is_empty() {
            return Ok(());
        }
        let ctx = &self.module_contexts[&schema.origin];
        let options = schema.options();
        let query = format!(
            "let inputs = rootInputs; lib = inputs.nixpkgs.lib; options = {options}; in {{ paths = ({}) {{ inherit options; requests = builtins.fromJSON {}; }}; args = builtins.filter (n: builtins.hasAttr n (options._module.args.value or {{}})) (builtins.fromJSON {}); }}",
            include_str!("schema.nix"),
            quote(&serde_json::to_string(&requests).unwrap()),
            quote(&serde_json::to_string(&arguments).unwrap())
        );
        let json = self.query_schema(ctx, &query).map_err(|err| {
            self.diagnostic(
                &origin,
                &(0..0),
                format!(
                    "cannot inspect option declarations for {}: {err}",
                    prefix.join(".")
                ),
            )
        })?;
        let supplied: Vec<String> = serde_json::from_value(json["args"].clone())
            .map_err(|e| self.diagnostic(&origin, &(0..0), e.to_string()))?;
        for (_, scope) in &mut instance.modules {
            if let Some(scope) = scope {
                for n in &supplied {
                    scope.entry(n.clone()).or_insert(Type::Dyn);
                }
            }
        }
        for entry in json["paths"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| !v.is_null())
        {
            let path: OptionPath = serde_json::from_value(entry["path"].clone()).unwrap();
            match entry["type"].as_str() {
                Some("keyedModule") => {
                    instance.foreign_destinations.insert(path.clone());
                    instance
                        .policies
                        .insert(path, Some(Policy::AttrsOfSubmodules));
                }
                Some("submodule") => {
                    instance.foreign_destinations.insert(path.clone());
                    instance.policies.insert(path, Some(Policy::Submodule));
                }
                _ => {
                    let known: Vec<Type> = entry["writes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|t| serde_json::from_value(t.clone()).ok())
                        .collect();
                    let ty: Type = serde_json::from_value(entry["type"].clone()).or_else(|_| {
                        if !known.is_empty() {
                            instance.alternatives.insert(path.clone(), known);
                            return Ok(Type::Dyn);
                        }
                        Err(self.diagnostic(
                            &origin,
                            &(0..0),
                            format!(
                                "cannot certify foreign option {} with type {}",
                                dotted(prefix, &path),
                                entry["type"]
                            ),
                        ))
                    })?;
                    if let Some(local) = instance.typed_options.get(&path)
                        && !accepts(local, &ty)
                    {
                        return Err(self.diagnostic(
                            &origin,
                            &(0..0),
                            format!("incompatible declarations for {}", dotted(prefix, &path)),
                        ));
                    }
                    if !instance.policies.contains_key(&path) {
                        instance.foreign_types.insert(path.clone());
                        instance.typed_options.insert(path.clone(), ty);
                        instance.policies.insert(path.clone(), None);
                        if entry["apply"] == true {
                            instance.applied.insert(path);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn query_schema(&self, ctx: &crate::modules::Context, query: &str) -> Result<Value, String> {
        let key = format!("{}:{}:{query}", ctx.instance, ctx.nix_lock);
        if let Some(v) = self.schema_cache.borrow().get(&key) {
            return Ok(v.clone());
        }
        let inputs = scope_inputs("inputs", ctx);
        let expr = format!(
            "let allInputs = ({}) (builtins.fromJSON {}) (builtins.fromJSON {}); rootInputs = {inputs}; in {query}",
            include_str!("locked-inputs.nix"),
            quote(&ctx.nix_lock.to_string()),
            quote(&serde_json::to_string(ctx.nix_local_sources.as_ref()).unwrap())
        );
        use std::io::Write;
        use std::process::Stdio;
        let mut child = std::process::Command::new("nix")
            .args([
                "--extra-experimental-features",
                "nix-command flakes",
                "eval",
                "--offline",
                "--impure",
                "--json",
                "--option",
                "allow-import-from-derivation",
                "false",
                "--file",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let sent = child.stdin.take().unwrap().write_all(expr.as_bytes());
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if out.status.success() {
            sent.map_err(|e| e.to_string())?;
        }
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
        }
        let value: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
        self.schema_cache.borrow_mut().insert(key, value.clone());
        Ok(value)
    }
}

// Nixpkgs path options also admit absolute strings. Nix checks the path
// predicate when the option value is forced.
pub(super) fn accepts_path_string(expected: &Type, actual: &Type) -> bool {
    match (expected, actual) {
        (Type::Path, Type::String) => true,
        (Type::List(e), Type::List(a)) | (Type::Attrs(e), Type::Attrs(a)) => {
            accepts_path_string(e, a)
        }
        (Type::Attrs(e), Type::Record(fields)) => fields
            .values()
            .all(|a| accepts(e, a) || accepts_path_string(e, a)),
        _ => false,
    }
}

fn scope_inputs(expr: &str, ctx: &crate::modules::Context) -> String {
    let bindings = ctx
        .nix_inputs
        .iter()
        .map(|(name, root)| format!("{} = allInputs.{};", quote(name), quote(root)))
        .collect::<Vec<_>>()
        .join(" ");
    format!("(let inputs = {{ {bindings} }}; in {expr})")
}
