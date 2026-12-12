use super::*;
use crate::check::quote;
use serde_json::Value;

// Collect package instances once even when a dependency is reached through a diamond.
fn option_adapters(root: &crate::modules::Context) -> String {
    let mut packages = Vec::new();
    let mut pending = vec![root];
    let mut seen = BTreeSet::new();
    let mut any = false;
    while let Some(ctx) = pending.pop() {
        if !seen.insert(&ctx.instance) {
            continue;
        }
        let local = if let Some(path) = &ctx.option_types {
            any = true;
            let path = ctx.root.as_ref().unwrap().join(path);
            let lib = scope_inputs("inputs.nixpkgs.lib", ctx);
            format!(
                "((yaxLocalImport {}) {{ lib = {lib}; }})",
                quote(&path.to_string_lossy())
            )
        } else {
            "{}".into()
        };
        let inputs = ctx
            .providers
            .keys()
            .map(|id| quote(id))
            .collect::<Vec<_>>()
            .join(" ");
        packages.push(format!(
            "{} = {{ inputs = [ {inputs} ]; local = {local}; }};",
            quote(&ctx.instance)
        ));
        pending.extend(ctx.providers.values().map(|p| p.as_ref()));
    }
    if !any {
        return "{}".into();
    }
    format!(
        "(({}) {} {{ {} }})",
        include_str!("option-adapters.nix"),
        quote(&root.instance),
        packages.join(" ")
    )
}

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum SchemaWork {
    Contracts,
    WriteTypes,
    Literals,
}
impl SchemaWork {
    fn description(self) -> &'static str {
        match self {
            Self::Contracts => "Inspecting option contracts",
            Self::WriteTypes => "Refining option write types",
            Self::Literals => "Checking Nix literal predicates",
        }
    }
}

struct SchemaQuery<'a> {
    shape: &'a str,
    expression: &'a str,
    values: &'a [String],
    args: &'a Value,
}

// With a logger that suppresses traces we can still use the exact config key.
// Ignore unrelated Nix messages. Extra dependency markers only narrow reuse.
fn observed_config(stderr: &[u8], len: usize) -> Option<Vec<usize>> {
    let log = std::str::from_utf8(stderr).ok()?;
    if !log
        .lines()
        .any(|line| line == "trace: yax-option-recording")
    {
        return None;
    }
    let mut slots = BTreeSet::new();
    for arg in log
        .lines()
        .filter_map(|line| line.strip_prefix("trace: yax-option-config "))
    {
        let i = arg.parse::<usize>().ok().filter(|&i| i < len)?;
        slots.insert(i);
    }
    Some(slots.into_iter().collect())
}

// A schema is an evaluator plus its actual imported modules, followed by zero or
// more keyed submodule boundaries. No inventory key participates in its identity.
#[derive(Clone)]
pub(super) struct Schema {
    origin: PathBuf,
    evaluator: String,
    label: String,
    module_names: Vec<String>,
    config_values: Vec<String>,
    dynamic_pkgs: Option<(Node, Span, OptionPath)>,
    parents: Vec<(Vec<String>, OptionPath)>,
    modules: Vec<String>,
}
impl Schema {
    pub(super) fn new(origin: &Path, evaluator: String, label: String) -> Self {
        Self {
            origin: origin.into(),
            evaluator,
            label,
            module_names: Vec::new(),
            config_values: Vec::new(),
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
    pub(super) fn family_child(&self, path: &OptionPath, label: String) -> Self {
        let mut schema = self.child(path);
        schema.label = label;
        schema.module_names.clear();
        schema
    }
    fn progress(
        &self,
        action: SchemaWork,
        ctx: &crate::modules::Context,
        prefix: &[String],
        requests: &BTreeMap<OptionPath, Demand>,
        args: &Value,
    ) -> crate::project::SchemaProgress {
        let preview = |names: &[String]| {
            let mut text = names.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            if names.len() > 3 {
                text.push_str(&format!(" (+{} more)", names.len() - 3));
            }
            text
        };
        let dotted_json = |path: &Value| {
            path.as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(".")
        };
        let literals = args["literals"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut work = Vec::new();
        if action == SchemaWork::Literals {
            let names: BTreeSet<_> = literals.iter().map(|l| dotted_json(&l["path"])).collect();
            work.push(preview(&names.into_iter().collect::<Vec<_>>()));
        } else {
            let mut paths = requests.keys().peekable();
            let mut leaves = Vec::new();
            while let Some(path) = paths.next() {
                if !paths.peek().is_some_and(|next| next.starts_with(path)) {
                    leaves.push(path.join("."));
                }
            }
            if !leaves.is_empty() {
                work.push(preview(&leaves));
            }
            if let Some(packages) = args["packagePaths"].as_array().filter(|xs| !xs.is_empty()) {
                let names: Vec<_> = packages
                    .iter()
                    .map(|p| format!("pkgs.{}", dotted_json(p)))
                    .collect();
                work.push(preview(&names));
            }
            if let Some(args) = args["arguments"].as_array().filter(|xs| !xs.is_empty()) {
                let names = args
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                work.push(format!("module arguments {names}"));
            }
        }
        if !literals.is_empty() {
            let plural = if literals.len() == 1 { "" } else { "s" };
            work.push(format!("{} literal check{plural}", literals.len()));
        }
        if let Some(members) = args["members"].as_array() {
            work.push(format!("{} sibling module contexts", members.len()));
        }
        let origin = self
            .origin
            .strip_prefix(
                ctx.root
                    .as_deref()
                    .unwrap_or(self.origin.parent().unwrap_or(Path::new(""))),
            )
            .unwrap_or(&self.origin);
        let location = if prefix.is_empty() {
            format!("({})", origin.display())
        } else {
            format!("at {} ({})", prefix.join("."), origin.display())
        };
        let context = if self.module_names.is_empty() {
            self.label.clone()
        } else {
            format!("{} ({})", self.module_names.join(", "), self.label)
        };
        let subject = self
            .module_names
            .first()
            .and_then(|name| name.rsplit("::").next())
            .unwrap_or(&self.label)
            .to_owned();
        crate::project::SchemaProgress {
            action: action.description(),
            context,
            subject,
            location,
            work,
        }
    }
    fn option_projection(&self) -> (String, String) {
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
        let mut child = "yaxParentOptions".to_owned();
        for (modules, path) in levels {
            if child != "yaxParentOptions" {
                options = format!("(let yaxParentOptions = {options}; in {child})");
            }
            let path_keys = next
                .unwrap()
                .iter()
                .map(|s| quote(s))
                .collect::<Vec<_>>()
                .join(" ");
            child = format!(
                "(let path = [ {path_keys} ]; root = optionRoot yaxParentOptions [] (builtins.head path); container = (builtins.foldl' (o: k: o.${{k}}) root (builtins.tail path)).type; t = container.nestedTypes.elemType or container; in (t.substSubModules (t.getSubModules ++ [ {} ])).getSubOptions [])",
                modules.join(" ")
            );
            next = path;
        }
        (options, child)
    }

    fn options(&self) -> String {
        let (parent, child) = self.option_projection();
        format!("(let yaxParentOptions = {parent}; in {child})")
    }
}

struct Inspection {
    demands: BTreeMap<OptionPath, Demand>,
    declared: BTreeSet<String>,
    arguments: BTreeSet<String>,
    package_paths: BTreeSet<OptionPath>,
    literals: Vec<Value>,
}
impl Inspection {
    fn arguments(&self) -> Value {
        serde_json::json!({"declared": self.declared, "arguments": self.arguments, "packagePaths": self.package_paths})
    }
}
fn request_paths(demands: &BTreeMap<OptionPath, Demand>) -> impl Iterator<Item = Value> {
    demands
        .iter()
        .map(|(path, demand)| serde_json::json!({"path":path,"demand":demand}))
}

impl Project<'_> {
    pub(super) fn inspect_siblings(
        &self,
        siblings: &mut [(OptionPath, &mut Instance)],
    ) -> Result<(), Diagnostic> {
        // Siblings share the enclosing evaluation. Destination modules, type
        // demands and literal predicates still belong to the individual member.
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for (i, (prefix, instance)) in siblings.iter_mut().enumerate() {
            if let Some(request) = self.prepare_inspection(instance, prefix)? {
                let schema = instance.schema.as_ref().unwrap();
                let (parent, projection) = schema.option_projection();
                let key = (schema.origin.clone(), parent, schema.config_values.clone());
                groups
                    .entry(key)
                    .or_default()
                    .push((i, projection, request));
            }
        }
        for ((_, parent, _), group) in groups {
            let mut ranges = Vec::new();
            let mut literals = Vec::new();
            let batch = if group.len() > 1 {
                let mut projections: Vec<&str> = Vec::new();
                let mut members = Vec::new();
                for (member, (_, projection, request)) in group.iter().enumerate() {
                    let mut args = request.arguments();
                    args["projection"] = projections
                        .iter()
                        .position(|s| s == projection)
                        .unwrap_or_else(|| {
                            projections.push(projection);
                            projections.len() - 1
                        })
                        .into();
                    args["requests"] = request_paths(&request.demands).collect();
                    let start = literals.len();
                    for mut item in request.literals.iter().cloned() {
                        item["member"] = member.into();
                        literals.push(item);
                    }
                    ranges.push(start..literals.len());
                    members.push(args);
                }
                let options = format!(
                    "(let yaxParentOptions = {parent}; in [ {} ])",
                    projections
                        .iter()
                        .map(|s| format!("({s})"))
                        .collect::<Vec<_>>()
                        .join(" ")
                );
                let (i, _, first) = &group[0];
                let (prefix, instance) = &siblings[*i];
                let args = serde_json::json!({"members":members,"literals":literals});
                // On a Nix error retry members separately for the exact source
                // location. Successful batches keep the per-member diagnostics.
                self.inspect_options(
                    instance.schema.as_ref().unwrap(),
                    prefix,
                    &first.demands,
                    args,
                    &options,
                )
                .ok()
            } else {
                None
            };

            for (member, (i, _, request)) in group.into_iter().enumerate() {
                let (prefix, instance) = &mut siblings[i];
                let schema = instance.schema.as_ref().unwrap();
                let result = if let Some(batch) = &batch {
                    let span = &ranges[member];
                    let invalid: Vec<_> = batch["invalid"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(|v| {
                            let n = v.as_u64()? as usize;
                            span.contains(&n).then(|| n - span.start)
                        })
                        .collect();
                    serde_json::json!({"paths":batch["paths"][member],"packages":batch["packages"][member],"args":batch["args"][member],"invalid":invalid})
                } else {
                    let mut args = request.arguments();
                    args["literals"] = serde_json::json!(request.literals);
                    self.inspect_schema(schema, prefix, &request.demands, args)
                        .map_err(|e| {
                            self.diagnostic(
                                &(schema.origin.clone(), 0),
                                &(0..0),
                                format!(
                                    "cannot inspect option declarations for {}: {e}",
                                    prefix.join(".")
                                ),
                            )
                        })?
                };
                self.apply_inspection(instance, prefix, &request, &result)?;
            }
        }
        Ok(())
    }

    fn prepare_inspection(
        &self,
        instance: &mut Instance,
        prefix: &[String],
    ) -> Result<Option<Inspection>, Diagnostic> {
        let Some(schema) = instance.schema.as_mut() else {
            if instance.family && instance.open {
                let (node, _) = &instance.modules[0];
                return Err(self.diagnostic(
                    node,
                    &(node.1..node.1),
                    "a closed family needs a schema for its foreign imports".into(),
                ));
            }
            return Ok(None);
        };
        if prefix.is_empty() {
            schema.module_names = instance
                .modules
                .iter()
                .filter_map(|(node, _)| {
                    self.facts[node]
                        .identity
                        .as_ref()
                        .map(|(_, name)| name.clone())
                })
                .take(3)
                .collect();
        }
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
            let settings: Vec<_> = facts
                .static_config
                .iter()
                .filter_map(|(path, expr)| Some((path, expr.bind(&instance.row)?)))
                .collect();
            // Never certify a different package set when a runtime-only
            // override could affect this schema or one of its children.
            for w in &facts.writes {
                let affects_pkgs = matches!(w.path.first().map(String::as_str), Some("nixpkgs"))
                    || w.path
                        .starts_with(&["_module".into(), "args".into(), "pkgs".into()]);
                if affects_pkgs && !settings.iter().any(|(p, _)| w.path.starts_with(p)) {
                    schema.dynamic_pkgs = Some((node.clone(), w.span.clone(), w.path.clone()));
                }
            }
            let mut definitions = String::new();
            for (path, value) in settings {
                if (1..=path.len()).any(|n| instance.policies.contains_key(&path[..n])) {
                    continue;
                }
                let keys = path.iter().map(|k| quote(k)).collect::<Vec<_>>().join(".");
                let value = scope_inputs(&value, &self.module_contexts[&node.0]);
                let index = schema.config_values.len();
                schema.config_values.push(value);
                definitions.push_str(&format!("{keys} = yaxConfigValue {index}; "));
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
        let declared: BTreeSet<_> = instance
            .policies
            .keys()
            .filter_map(|p| p.first())
            .cloned()
            .collect();
        instance.open = false;
        if requests.is_empty() && arguments.is_empty() {
            return Ok(None);
        }
        let package_paths: BTreeSet<_> = instance
            .modules
            .iter()
            .flat_map(|(n, args)| {
                let facts = &self.facts[n];
                facts
                    .package_paths
                    .keys()
                    .filter(move |_| {
                        args.as_ref()
                            .and_then(|a| a.get("pkgs"))
                            .is_none_or(|t| *t == Type::Dyn)
                    })
                    .cloned()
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
        let literals = instance
            .writes
            .iter()
            .flat_map(|(_, w)| {
                w.literals
                    .iter()
                    .map(|literal| serde_json::json!({"path": w.path, "literal": literal}))
            })
            .collect();
        Ok(Some(Inspection {
            demands,
            declared,
            arguments,
            package_paths,
            literals,
        }))
    }

    fn apply_inspection(
        &self,
        instance: &mut Instance,
        prefix: &[String],
        inspection: &Inspection,
        json: &Value,
    ) -> Result<(), Diagnostic> {
        let origin = (instance.schema.as_ref().unwrap().origin.clone(), 0);
        let demands = &inspection.demands;
        if let Some(index) = json["invalid"]
            .as_array()
            .and_then(|xs| xs.first())
            .and_then(Value::as_u64)
        {
            let (node, w, literal) = instance
                .writes
                .iter()
                .flat_map(|(node, w)| w.literals.iter().map(move |l| (node, w, l)))
                .nth(index as usize)
                .unwrap();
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
                if !inspection.package_paths.is_empty() {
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
        prefix: &[String],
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
            .inspect_schema(schema, prefix, &requests, serde_json::json!({}))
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
        prefix: &[String],
        requests: &BTreeMap<OptionPath, Demand>,
        mut args: Value,
    ) -> Result<Value, String> {
        args["requests"] = request_paths(requests).collect();
        self.inspect_options(schema, prefix, requests, args, &schema.options())
    }

    fn inspect_options(
        &self,
        schema: &Schema,
        prefix: &[String],
        requests: &BTreeMap<OptionPath, Demand>,
        args: Value,
        options: &str,
    ) -> Result<Value, String> {
        let ctx = &self.module_contexts[&schema.origin];
        let adapters = option_adapters(ctx);
        let lib = scope_inputs("inputs.nixpkgs.lib", ctx);
        let batched = args.get("members").is_some();
        let driver = if batched {
            include_str!("batch-options.nix")
        } else {
            "inspect: options: args: inspect (args // { inherit options; })"
        };
        let body = |options: &str,
                    adapters: &str,
                    definitions: &str,
                    lock: &Value,
                    local_sources: &str| {
            format!(
                "let optionRoot = ({}); allInputs = ({}) (builtins.fromJSON {}) (builtins.fromJSON {}); lib = {lib}; yaxConfigValue = {definitions}; inspect = args: ({}) (args // {{ inherit optionRoot; adapters = {adapters}; }}); in ({driver}) inspect ({options})",
                include_str!("option-root.nix"),
                include_str!("locked-inputs.nix"),
                quote(&lock.to_string()),
                quote(local_sources),
                include_str!("schema.nix"),
            )
        };
        let values = format!(
            "i: builtins.elemAt [ {} ] i",
            schema.config_values.join(" ")
        );
        let full = body(
            options,
            &adapters,
            &values,
            &ctx.nix_lock,
            &serde_json::to_string(ctx.nix_local_sources.as_ref()).unwrap(),
        );
        let live = format!(
            "let yaxLocalPath = builtins.toPath; yaxLocalImport = p: import (yaxLocalPath p); in ({full}) (builtins.fromJSON {})",
            quote(&args.to_string())
        );
        if let Some(v) = self.schema_cache.borrow_mut().get(&live) {
            return Ok(v);
        }
        let action = if batched || args.get("declared").is_some() {
            SchemaWork::Contracts
        } else {
            SchemaWork::WriteTypes
        };
        let progress = |action| {
            if let Some(report) = &self.schema_reporter {
                report(schema.progress(action, ctx, prefix, requests, &args));
            }
        };
        let lock = super::inputs::projected_lock(
            &ctx.nix_lock,
            [options, &adapters, &lib]
                .into_iter()
                .chain(schema.config_values.iter().map(String::as_str)),
        );
        let lock = lock.as_ref().unwrap_or(&ctx.nix_lock);
        let cached = if let Some(pure) =
            super::cache::Capture::new(lock, options, &adapters, &schema.config_values)
        {
            if let Some(root) = self.source_root
                && pure.sources.iter().any(|p| {
                    !p.starts_with(root)
                        && !ctx
                            .package_roots
                            .values()
                            .any(|package| p.starts_with(package))
                })
            {
                // The option entry itself includes these imports by content,
                // but the whole-package fingerprint only covers its snapshots.
                self.cacheable_preparation.set(false);
            }
            // Keep the declarations and structure in the shared key. A cold
            // query observes the specific configuration RHSs that Nix forces.
            let pure_body =
                |definitions: &str| body(&pure.options, &pure.adapters, definitions, lock, "{}");
            let shape = pure_body("yaxConfiguration");
            let values = format!("i: builtins.elemAt [ {} ] i", pure.values.join(" "));
            let definitions =
                format!("i: builtins.trace (\"yax-option-config \" + toString i) (({values}) i)");
            let query = SchemaQuery {
                shape: &shape,
                expression: &pure_body(&definitions),
                values: &pure.values,
                args: &args,
            };
            self.cached_schema(&pure.cache, &query, action, &progress)?
        } else {
            None
        };
        let value = match cached {
            Some(value) => value,
            None => {
                progress(action);
                self.cacheable_preparation.set(false);
                self.eval_schema(&live, false)?.0
            }
        };
        self.schema_cache
            .borrow_mut()
            .current
            .insert(live, value.clone());
        Ok(value)
    }

    fn cached_schema(
        &self,
        cache: &super::cache::Cache,
        query: &SchemaQuery<'_>,
        action: SchemaWork,
        progress: &impl Fn(SchemaWork),
    ) -> Result<Option<Value>, String> {
        let mut contract_args = query.args.clone();
        let literals = contract_args
            .as_object_mut()
            .unwrap()
            .remove("literals")
            .unwrap_or_else(|| serde_json::json!([]));
        let key = cache.key(query.shape, &contract_args);
        let validation_key = cache.key(&key, &literals);
        let all_values = blake3::hash(query.expression.as_bytes()).to_hex();
        let exact = |base: &str| format!("{base}-{all_values}");
        let mut contract = cache.lookup_contract(&key, all_values.as_str(), query.values);
        let declarations = if contract.is_none() {
            super::cache::Declarations::lookup(
                cache,
                query.shape,
                &contract_args,
                all_values.as_str(),
                query.values,
            )
        } else {
            None
        };
        let mut eval_args = std::borrow::Cow::Borrowed(query.args);
        let mut evaluated_key = key.clone();
        if let Some(plan) = &declarations {
            contract = plan.complete();
            if contract.is_none()
                && contract_args["requests"].as_array().unwrap().len() != plan.missing.len()
            {
                contract_args["requests"] = Value::Array(plan.missing.clone());
                eval_args.to_mut()["requests"] = contract_args["requests"].clone();
                evaluated_key = cache.key(query.shape, &contract_args);
            }
        }
        let mut invalid = if literals.as_array().is_none_or(Vec::is_empty) {
            Some(serde_json::json!([]))
        } else {
            cache
                .lookup(&validation_key, &exact(&validation_key), query.values)
                .filter(|v| {
                    v.as_array().is_some_and(|xs| {
                        xs.iter().all(|i| {
                            i.as_u64()
                                .is_some_and(|n| (n as usize) < literals.as_array().unwrap().len())
                        })
                    })
                })
        };
        if contract.is_none() || invalid.is_none() {
            progress(if contract.is_some() {
                SchemaWork::Literals
            } else {
                action
            });
            let reflect = if contract.is_none() {
                "contract = builtins.toFile \"yax-option-contract.json\" (builtins.toJSON (removeAttrs result [\"invalid\"]));"
            } else {
                ""
            };
            let validate = if invalid.is_none() {
                "inherit (result) invalid;"
            } else {
                ""
            };
            let expr = format!(
                "(yaxLocalImport: let yaxLocalPath = _: builtins.abort \"Yax needs a live local path\"; result=({}) (builtins.fromJSON {}); in builtins.trace \"yax-option-recording\" {{ {reflect} {validate} }}) {}",
                query.expression,
                quote(&eval_args.to_string()),
                cache.importer
            );
            let (result, log) = match self.eval_schema(&expr, true) {
                Ok(value) => value,
                Err(e) if self.cancelled.as_ref().is_some_and(|f| f()) => return Err(e),
                Err(_) => return Ok(None),
            };
            let slots = observed_config(&log, query.values.len());
            let save = |key, value| {
                cache.remember(key, &exact(key), query.values, slots.as_deref(), value)
            };
            if contract.is_none() {
                let Some(v) = super::cache::Cache::contract(&result["contract"]) else {
                    return Ok(None);
                };
                save(&evaluated_key, &result["contract"]);
                if let Some(plan) = &declarations {
                    plan.record(cache, &evaluated_key, &v);
                    contract = plan.merge(v);
                    if contract.is_none() {
                        return Ok(None);
                    }
                } else {
                    contract = Some(v);
                }
            }
            if invalid.is_none() {
                invalid = Some(result["invalid"].clone());
                save(&validation_key, &result["invalid"]);
            }
        }
        let mut result = contract.unwrap();
        result["invalid"] = invalid.unwrap();
        Ok(Some(result))
    }

    fn eval_schema(&self, expr: &str, pure: bool) -> Result<(Value, Vec<u8>), String> {
        if self.cancelled.as_ref().is_some_and(|f| f()) {
            return Err("check superseded".into());
        }
        use std::process::Stdio;
        let mut cmd = if pure {
            let mut c = std::process::Command::new("nix-instantiate");
            c.args([
                "--eval",
                "--strict",
                "--json",
                "--pure-eval",
                "--log-format",
                "raw",
                "--read-write-mode",
                "--option",
                "substituters",
                "",
                "--option",
                "tarball-ttl",
                "4294967295",
                "-",
            ]);
            c
        } else {
            let mut c = std::process::Command::new("nix");
            c.args(["eval", "--offline", "--impure", "--json", "--file", "-"]);
            c
        };
        let child = cmd
            .args([
                "--extra-experimental-features",
                "nix-command flakes",
                "--option",
                "allow-import-from-derivation",
                "false",
                "--option",
                "use-registries",
                "false",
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
        let result = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
        Ok((result, out.stderr))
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
