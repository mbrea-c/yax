use super::*;
use crate::check::quote;
use serde_json::Value;

#[derive(Clone, Default, PartialEq, serde::Serialize)]
pub(super) struct Demand {
    data: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    attrs: Option<Box<Self>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    list: Option<Box<Self>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    fields: BTreeMap<String, Self>,
}

impl Demand {
    fn observe(&mut self, path: &[String], ty: &Type) {
        if let Some((key, tail)) = path.split_first() {
            self.fields
                .entry(key.clone())
                .or_default()
                .observe(tail, ty);
            self.attrs
                .get_or_insert_with(Default::default)
                .observe(tail, ty);
            return;
        }
        match ty {
            Type::Observed(base, fields) => {
                self.observe(&[], base);
                for field in fields.values() {
                    self.attrs
                        .get_or_insert_with(Default::default)
                        .observe(&[], field);
                }
            }
            Type::Record(fields) | Type::OpenRecord(fields) => {
                let item = self.attrs.get_or_insert_with(Default::default);
                for (name, field) in fields {
                    self.fields
                        .entry(name.clone())
                        .or_default()
                        .observe(&[], field);
                    item.observe(&[], field);
                }
            }
            Type::Attrs(t) => self
                .attrs
                .get_or_insert_with(Default::default)
                .observe(&[], t),
            Type::List(t) => self
                .list
                .get_or_insert_with(Default::default)
                .observe(&[], t),
            Type::Union(parts) => {
                for t in parts {
                    self.observe(&[], t);
                }
            }
            Type::Named(n) => self.observe(&[], &n.data),
            Type::Contract(_, t) | Type::Object(_, t) | Type::View(_, t) => self.observe(&[], t),
            _ => {}
        }
    }
}

// A frontier in the projection is a gradual read. Before checking writes we
// expand it if specialization revealed additional list or dictionary layers.
fn decoded(v: &Value, open: bool, deferred: &mut bool) -> Option<Type> {
    if let Some(fields) = v.get("moduleFields").and_then(Value::as_object) {
        *deferred = true;
        let fields = fields
            .iter()
            .map(|(key, value)| Some((key.clone(), decoded(value, open, deferred)?)))
            .collect::<Option<Types>>()?;
        return Some(Type::Pattern {
            optional: fields.keys().cloned().collect(),
            fields,
            open: false,
        });
    }
    if v == "Uninspected" {
        *deferred = true;
        return Some(Type::Dyn);
    }
    // An opaque alternative of a freeform value is checked by the Nix module
    // system. Preserve that boundary at the point where it occurs.
    if open && v.get("opaque").is_some() {
        return Some(Type::Dyn);
    }
    if let Some(xs) = v["Union"].as_array() {
        let parts: Vec<_> = xs.iter().map(|x| decoded(x, open, deferred)).collect();
        if !open && parts.iter().any(Option::is_none) {
            return None;
        }
        let known: Vec<_> = parts.into_iter().flatten().collect();
        return (!known.is_empty()).then(|| Type::union(known));
    }
    for (key, wrap) in [
        ("Attrs", Type::Attrs as fn(Box<Type>) -> Type),
        ("List", Type::List),
    ] {
        if let Some(inner) = v.get(key) {
            let ty = decoded(inner, open, deferred).or_else(|| open.then_some(Type::Dyn))?;
            return Some(wrap(Box::new(ty)));
        }
    }
    serde_json::from_value(v.clone()).ok()
}

fn contract(entry: &Value) -> Option<(Type, Vec<Type>, bool)> {
    let mut deferred = false;
    let read = decoded(&entry["type"], false, &mut deferred);
    if decoded(&entry["writeType"], false, &mut deferred).is_some()
        && let Some(ty) = read.clone()
    {
        return Some((ty, vec![], deferred));
    }
    let open = entry["freeform"] == true;
    let choices: Vec<_> = entry["writes"]
        .as_array()?
        .iter()
        .filter_map(|v| decoded(v, open, &mut deferred))
        .collect();
    (open || !choices.is_empty()).then_some((read.unwrap_or(Type::Dyn), choices, deferred))
}

// A schema is an evaluator plus its actual imported modules, followed by zero or
// more keyed submodule boundaries. No inventory key participates in its identity.
#[derive(Clone)]
pub(super) struct Schema {
    origin: PathBuf,
    evaluator: String,
    dynamic_pkgs: Option<(Node, Span, OptionPath)>,
    parents: Vec<(Vec<String>, OptionPath)>,
    modules: Vec<String>,
}
impl Schema {
    pub(super) fn new(origin: &Path, evaluator: String) -> Self {
        Self {
            origin: origin.into(),
            evaluator,
            dynamic_pkgs: None,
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
            let path_keys = next
                .unwrap()
                .iter()
                .map(|s| quote(s))
                .collect::<Vec<_>>()
                .join(" ");
            options = format!(
                "(let path = [ {path_keys} ]; root = optionRoot ({options}) [] (builtins.head path); container = (builtins.foldl' (o: k: o.${{k}}) root (builtins.tail path)).type; t = container.nestedTypes.elemType or container; in (t.substSubModules (t.getSubModules ++ [ {} ])).getSubOptions [])",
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
        let mut requests = instance.reads.clone();
        let mut arguments = BTreeSet::new();
        for (node, args) in &instance.modules {
            let f = &self.facts[node];
            for value in f.schema_options.values() {
                schema
                    .modules
                    .push(scope_inputs(value, &self.module_contexts[&node.0]));
            }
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
            requests.extend(f.options.keys().cloned());
        }
        for (node, _) in &instance.modules {
            let facts = &self.facts[node];
            // Omitting an inventory-dependent package override would query a
            // different package set. Carry this limitation into child schemas.
            for w in &facts.writes {
                let affects_pkgs = matches!(w.path.first().map(String::as_str), Some("nixpkgs"))
                    || w.path
                        .starts_with(&["_module".into(), "args".into(), "pkgs".into()]);
                if affects_pkgs
                    && !facts
                        .static_config
                        .iter()
                        .any(|(p, _)| w.path.starts_with(p))
                {
                    schema.dynamic_pkgs = Some((node.clone(), w.span.clone(), w.path.clone()));
                }
            }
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
        let mut demands = BTreeMap::<OptionPath, Demand>::new();
        for path in &requests {
            for n in 1..=path.len() {
                demands
                    .entry(path[..n].to_vec())
                    .or_default()
                    .observe(&path[n..], &Type::Dyn);
            }
        }
        for (_, write) in &instance.writes {
            for n in 1..=write.path.len() {
                demands
                    .get_mut(&write.path[..n])
                    .unwrap()
                    .observe(&write.path[n..], &write.ty);
            }
        }
        // A computed dictionary of data still has a statically known row type.
        // Families and module-valued entries need the module evaluation context.
        for (_, write) in &instance.writes {
            if matches!(write.ty, Type::Attrs(ref t) if matches!(t.as_ref(), Type::Record(_) | Type::Named(_)))
                && !instance.families.iter().any(|f| f.decl.path == write.path)
                && !instance
                    .writes
                    .iter()
                    .any(|(_, other)| other.module.is_some() && other.path.starts_with(&write.path))
                && let Some(d) = demands.get_mut(&write.path)
            {
                d.data = true;
            }
        }
        let declared: BTreeSet<_> = instance.policies.keys().filter_map(|p| p.first()).collect();
        instance.open = false;
        if requests.is_empty() && arguments.is_empty() {
            return Ok(());
        }
        let package_paths: BTreeSet<_> = instance
            .modules
            .iter()
            .flat_map(|(n, args)| {
                let facts = &self.facts[n];
                facts.package_paths.keys().filter(move |_| {
                    args.as_ref()
                        .and_then(|a| a.get("pkgs"))
                        .is_none_or(|t| *t == Type::Dyn)
                })
            })
            .collect();
        if !package_paths.is_empty() {
            if let Some((node, span, path)) = &schema.dynamic_pkgs {
                return Err(self.diagnostic(
                    node,
                    span,
                    format!(
                        "cannot certify pkgs with a runtime-dependent definition of {}",
                        path.join(".")
                    ),
                ));
            }
            // Capture the evaluator's real argument, including specialArgs and
            // overlays. Reading its default avoids merging or coercing pkgs.
            schema.modules.push("({ lib, pkgs, ... }: { options.__yaxPackageScope = lib.mkOption { type = lib.types.raw; default = { inherit pkgs; isPackage = lib.types.package.check; }; internal = true; }; })".into());
        }
        let samples: Vec<_> = instance
            .writes
            .iter()
            .flat_map(|(node, w)| w.literals.iter().map(move |literal| (node, w, literal)))
            .collect();
        let literals: Vec<_> = samples
            .iter()
            .map(|(_, w, literal)| serde_json::json!({"path": w.path, "literal": literal}))
            .collect();
        let query = serde_json::json!({"declared": declared, "literals": literals, "packagePaths": package_paths, "arguments": arguments});
        let json = self
            .inspect_schema(schema, &demands, query)
            .map_err(|err| {
                self.diagnostic(
                    &origin,
                    &(0..0),
                    format!(
                        "cannot inspect option declarations for {}: {err}",
                        prefix.join(".")
                    ),
                )
            })?;
        if let Some(index) = json["invalid"]
            .as_array()
            .and_then(|xs| xs.first())
            .and_then(Value::as_u64)
        {
            let (node, w, literal) = samples[index as usize];
            return Err(self.diagnostic(
                node,
                &literal.span,
                format!(
                    "option {} rejects literal {:?} under its Nix type predicate",
                    dotted(prefix, &w.path),
                    literal.value
                ),
            ));
        }
        for entry in json["packages"].as_array().into_iter().flatten() {
            let path: OptionPath = serde_json::from_value(entry["path"].clone()).unwrap();
            let ty: Type = serde_json::from_value(entry["type"].clone()).map_err(|_| {
                let (node, span) = instance
                    .modules
                    .iter()
                    .find_map(|(n, _)| self.facts[n].package_paths.get(&path).map(|span| (n, span)))
                    .unwrap();
                self.diagnostic(
                    node,
                    span,
                    format!("unknown package attribute pkgs.{}", path.join(".")),
                )
            })?;
            let mut tree = instance
                .pkgs
                .get_or_insert_with(|| Type::Attrs(Box::new(Type::Dyn)));
            for key in path {
                if !matches!(tree, Type::Observed(..)) {
                    let base = std::mem::replace(tree, Type::Dyn);
                    *tree = Type::Observed(Box::new(base), Types::new());
                }
                let Type::Observed(_, fields) = tree else {
                    unreachable!()
                };
                tree = fields
                    .entry(key)
                    .or_insert_with(|| Type::Attrs(Box::new(Type::Dyn)));
            }
            // A string/path looked up here already failed the actual package
            // predicate. Preserve that fact for foreign package assignments.
            *tree = if matches!(ty, Type::String | Type::Path) {
                Type::Observed(Box::new(ty), Types::new())
            } else {
                ty
            };
        }
        let supplied: Vec<String> = serde_json::from_value(json["args"].clone())
            .map_err(|e| self.diagnostic(&origin, &(0..0), e.to_string()))?;
        for (_, scope) in &mut instance.modules {
            if let Some(scope) = scope {
                if !package_paths.is_empty() {
                    scope.entry("pkgs".into()).or_insert(Type::Dyn);
                }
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
            if entry["namespace"] == true {
                instance.namespaces.insert(path);
                continue;
            }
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
                    let (ty, choices, deferred) = contract(entry).ok_or_else(|| {
                        self.diagnostic(
                            &origin,
                            &(0..0),
                            format!(
                                "cannot certify foreign option {} with type {}",
                                dotted(prefix, &path),
                                entry["type"]
                            ),
                        )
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
                    if !instance.policies.contains_key(&path)
                        || instance
                            .modules
                            .iter()
                            .any(|(n, _)| self.facts[n].schema_options.contains_key(&path))
                    {
                        if let Some(pattern) = entry["pattern"].as_str() {
                            instance.patterns.insert(path.clone(), pattern.to_owned());
                        }
                        if deferred {
                            instance
                                .deferred_types
                                .insert(path.clone(), demands[&path].clone());
                        }
                        if let Some(input) = decoded(&entry["writeType"], false, &mut false)
                            && input != ty
                        {
                            instance.write_types.insert(path.clone(), input);
                        }
                        if !choices.is_empty() {
                            instance.alternatives.insert(path.clone(), choices);
                        }
                        if entry["freeform"] == true {
                            instance.freeform_paths.insert(path.clone());
                        }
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

    pub(super) fn refine_foreign_writes(
        &self,
        instance: &mut Instance,
        checked: &Checked,
    ) -> Result<(), Diagnostic> {
        if instance.deferred_types.is_empty() {
            return Ok(());
        }
        let mut requests = instance.deferred_types.clone();
        for (node, w) in &instance.writes {
            for n in 1..=w.path.len() {
                if let Some(demand) = requests.get_mut(&w.path[..n]) {
                    for actual in checked
                        .facts
                        .get(node)
                        .into_iter()
                        .flatten()
                        .flat_map(|f| &f.writes)
                        .filter(|a| a.span == w.span && a.origin == w.origin)
                    {
                        demand.observe(&w.path[n..], &actual.ty);
                    }
                }
            }
        }
        requests.retain(|p, d| instance.deferred_types.get(p) != Some(d));
        if requests.is_empty() {
            return Ok(());
        }
        let schema = instance.schema.as_ref().unwrap();
        let origin = (schema.origin.clone(), 0);
        let json = self
            .inspect_schema(schema, &requests, serde_json::json!({}))
            .map_err(|e| self.diagnostic(&origin, &(0..0), e))?;
        for entry in json["paths"].as_array().unwrap() {
            let path: OptionPath = serde_json::from_value(entry["path"].clone()).unwrap();
            let (ty, choices, _) = contract(entry).ok_or_else(|| {
                self.diagnostic(
                    &origin,
                    &(0..0),
                    format!("cannot certify foreign option {}", path.join(".")),
                )
            })?;
            if let Some(input) = decoded(&entry["writeType"], false, &mut false)
                && input != ty
            {
                instance.write_types.insert(path.clone(), input);
            } else {
                instance.write_types.remove(&path);
            }
            instance.typed_options.insert(path.clone(), ty);
            if choices.is_empty() {
                instance.alternatives.remove(&path);
            } else {
                instance.alternatives.insert(path, choices);
            }
        }
        Ok(())
    }

    fn inspect_schema(
        &self,
        schema: &Schema,
        requests: &BTreeMap<OptionPath, Demand>,
        mut args: Value,
    ) -> Result<Value, String> {
        args["requests"] = requests
            .iter()
            .map(|(path, demand)| serde_json::json!({"path":path,"demand":demand}))
            .collect();
        let ctx = &self.module_contexts[&schema.origin];
        let adapters = ctx.option_types.as_ref().map_or_else(
            || "{}".to_owned(),
            |p| {
                format!(
                    "(import (builtins.toPath {}) {{ inherit lib; }})",
                    quote(&ctx.root.as_ref().unwrap().join(p).to_string_lossy())
                )
            },
        );
        let query = format!(
            "let inputs = rootInputs; lib = inputs.nixpkgs.lib; options = {}; in ({}) ((builtins.fromJSON {}) // {{ inherit options optionRoot; adapters = {adapters}; }})",
            schema.options(),
            include_str!("schema.nix"),
            quote(&args.to_string())
        );
        let inputs = scope_inputs("inputs", ctx);
        let expr = format!(
            "let optionRoot = ({}); allInputs = ({}) (builtins.fromJSON {}) (builtins.fromJSON {}); rootInputs = {inputs}; in {query}",
            include_str!("option-root.nix"),
            include_str!("locked-inputs.nix"),
            quote(&ctx.nix_lock.to_string()),
            quote(&serde_json::to_string(ctx.nix_local_sources.as_ref()).unwrap())
        );
        if let Some(v) = self.schema_cache.borrow_mut().get(&expr) {
            return Ok(v);
        }
        if self.cancelled.as_ref().is_some_and(|f| f()) {
            return Err("check superseded".into());
        }
        if let Some(report) = &self.schema_reporter {
            report(&schema.origin);
        }
        use std::process::Stdio;
        let child = std::process::Command::new("nix")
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
        let out = schema_output(child, expr.as_bytes(), self.cancelled.as_deref())
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
        }
        let value: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
        self.schema_cache
            .borrow_mut()
            .current
            .insert(expr, value.clone());
        Ok(value)
    }
}

// Drain both pipes during evaluation. Edits may supersede a query while Nix
// is still reading its expression or producing a schema larger than a pipe.
fn schema_output(
    mut child: std::process::Child,
    input: &[u8],
    cancelled: Option<&dyn Fn() -> bool>,
) -> std::io::Result<std::process::Output> {
    use std::io::{self, Read, Write};
    let mut stdin = child.stdin.take().unwrap();
    let Some(cancelled) = cancelled else {
        let sent = stdin.write_all(input);
        drop(stdin);
        let output = child.wait_with_output()?;
        if output.status.success() {
            sent?;
        }
        return Ok(output);
    };
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    std::thread::scope(|s| {
        let writer = s.spawn(move || stdin.write_all(input));
        let reader = s.spawn(move || {
            let mut bytes = Vec::new();
            stderr.read_to_end(&mut bytes)?;
            Ok::<_, io::Error>(bytes)
        });
        let result = s.spawn(move || {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes)?;
            Ok::<_, io::Error>(bytes)
        });
        let status = loop {
            if cancelled() {
                let _ = child.kill();
                child.wait()?;
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "check superseded",
                ));
            }
            if let Some(status) = child.try_wait()? {
                break status;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let sent = writer.join().unwrap();
        if status.success() {
            sent?;
        }
        Ok(std::process::Output {
            status,
            stdout: result.join().unwrap()?,
            stderr: reader.join().unwrap()?,
        })
    })
}

// Nixpkgs path options also admit absolute strings. Nix checks the path
// predicate when the option value is forced.
pub(super) fn accepts_path_string(expected: &Type, actual: &Type) -> bool {
    match (expected, actual) {
        (_, Type::Union(parts)) => parts
            .iter()
            .all(|p| accepts(expected, p) || accepts_path_string(expected, p)),
        (Type::Union(parts), _) => parts
            .iter()
            .any(|p| accepts(p, actual) || accepts_path_string(p, actual)),
        (Type::Package, Type::Observed(_, _)) => false,
        (_, Type::Observed(base, _)) => accepts_path_string(expected, base),
        (Type::Path, Type::String) | (Type::Package, Type::String | Type::Path) => true,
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
