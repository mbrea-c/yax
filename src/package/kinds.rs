//! Typed package inputs. Discovery records constructor data before any type imports.
//! Once native dependencies are loaded, use their checked method tables to solve
//! one batch per (nominal type, scope). Native lockfiles stay in their packages.
use super::*;
use crate::{check::quote, stdlib::INPUT_KIND, syntax::NamedType};
use serde_json::json;
use std::io::Write;
use std::process::Stdio;

type Values = BTreeMap<String, Value>;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ScopeLock {
    provider: String,
    fingerprint: String,
    scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    requests: Values,
    #[serde(
        default,
        rename = "lockFiles",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    lock_files: BTreeMap<String, NativeFiles>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    metadata: NativeFiles,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<sources::Source>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    generated: metadata::Generated,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    dependencies: BTreeMap<String, String>,
    selection: Selection,
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Selection {
    entries: Values,
    bindings: BTreeMap<String, String>,
}

type NativeFiles = BTreeMap<String, NativeFile>;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct NativeFile {
    path: String,
    blake3: String,
}

// Providers can read declared files from the requesting package or an
// explicitly followed, pinned source tree. Never infer paths from build outputs.
fn source_id<'a>(graph: &'a Graph, id: &str) -> &'a str {
    graph.nodes[id]
        .edges
        .get("src")
        .filter(|src| graph.raw_source(src))
        .unwrap_or(&graph.requests[id].0)
}

pub(super) fn read_native(root: &Path, path: &str) -> Result<String> {
    let file = root.join(path);
    if !safe_dir(path)
        || !absolute(&file).starts_with(root)
        || Path::new(path)
            .components()
            .any(|c| c.as_os_str() == ".git")
    {
        return Err(format!(
            "lockFiles: expected a file inside the requesting package, found {path:?}"
        ));
    }
    if !file.is_file() {
        return Err(format!(
            "missing required file {path:?} in the input source"
        ));
    }
    fs::read_to_string(&file).map_err(|e| format!("{path}: {e}"))
}

impl ScopeLock {
    // Report just this request and its selected entry, even when the solver
    // batched several requests together.
    pub(super) fn selections(&self) -> impl Iterator<Item = (&String, Value)> {
        self.selection.bindings.iter().map(|(id, entry)| {
            let mut data = json!({
                "provider": self.provider,
                "scope": self.scope,
                "request": self.requests[id],
                "entry": entry,
                "locked": self.selection.entries[entry],
            });
            if let Some(source) = &self.source {
                data["source"] = json!(source);
            }
            if let Some(pin) = &self.origin {
                data["origin"] = json!(pin);
            }
            if !self.generated.is_empty() {
                data["generated"] = json!(self.generated.keys().collect::<Vec<_>>());
            }
            if let Some(files) = self.lock_files.get(id) {
                data["lockFiles"] = json!(files);
            }
            if !self.metadata.is_empty() {
                data["metadata"] = json!(self.metadata);
            }
            (id, data)
        })
    }

    // Compare individual aliases, so updating one entry does not mark every
    // other request in the scope as changed. Keep provider data out of logs.
    pub(super) fn pins(&self) -> impl Iterator<Item = (&String, String)> {
        self.selection.bindings.iter().map(|(id, entry)| {
            let pin = (
                &self.provider,
                &self.fingerprint,
                &self.scope,
                &self.source,
                &self.origin,
                self.dependencies.get(id),
                entry,
                self.selection.entries.get(entry),
                self.lock_files.get(id),
                &self.metadata,
            );
            (
                id,
                blake3::hash(&serde_json::to_vec(&pin).unwrap())
                    .to_hex()
                    .to_string(),
            )
        })
    }

    // A file might have changed during staging or been excluded by the
    // source filter. Check the actual snapshot used by builtins.readFile.
    pub(super) fn verify_snapshot(&self, graph: &Graph) -> Result<()> {
        let Some(id) = self.requests.keys().next() else {
            return Err("empty scope".into());
        };
        let binding = &graph.custom[id];
        let root = binding
            .external
            .as_deref()
            .unwrap_or(&graph.nodes[source_id(graph, id)].root);
        let inputs = NativeInputs::read(
            graph,
            &self.requests,
            &binding.owner,
            root,
            &self.generated,
            false,
        )?;
        if inputs.lock_files != self.lock_files
            || inputs.metadata != self.metadata
            || inputs.generated != self.generated
        {
            return Err(format!("{id}: inputs changed while preparing the snapshot"));
        }
        Ok(())
    }
}

pub(super) fn helper(root: &Path, name: &str) -> Result<String> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("invalid provider helper name".into());
    }
    read_native(root, &format!("{name}.nix"))
}

fn digest(v: &impl Serialize) -> String {
    blake3::hash(&serde_json::to_vec(v).unwrap())
        .to_hex()
        .to_string()
}

struct NativeInputs {
    lock_files: BTreeMap<String, NativeFiles>,
    contents: BTreeMap<String, BTreeMap<String, String>>,
    metadata: NativeFiles,
    facts: Values,
    generated: metadata::Generated,
}

impl NativeInputs {
    fn read(
        graph: &Graph,
        requests: &Values,
        provider: &str,
        root: &Path,
        previous: &metadata::Generated,
        allow_generate: bool,
    ) -> Result<Self> {
        let first = requests.keys().next().ok_or("empty input scope")?;
        let plan = &graph.requests[first].1.metadata;
        let mut metadata = NativeFiles::new();
        let mut generated = BTreeMap::new();
        let mut facts = Values::new();
        if requests.keys().any(|id| {
            graph.requests[id].1.metadata != *plan
                || (!plan.is_empty() && graph.nodes[id].edges != graph.nodes[first].edges)
        }) {
            return Err("inconsistent metadata or followed inputs in a shared scope".into());
        }
        for (name, path) in plan {
            if !path.is_empty() {
                read_native(root, path)?;
            }
            let reader = metadata::Reader {
                graph,
                owner: provider,
                id: first,
                root,
                spec: &requests[first],
                generated: previous,
                allow_generate,
            };
            let report = reader
                .run(name, path)
                .map_err(|e| format!("{first}: {e}"))?;
            for (file, text) in report.generated {
                if !safe_dir(&file)
                    || root.join(&file).symlink_metadata().is_ok()
                    || !graph.requests[first]
                        .1
                        .lock_files
                        .values()
                        .any(|s| s == &file)
                    || generated.insert(file.clone(), text).is_some()
                {
                    return Err(format!("invalid generated file {file:?}"));
                }
            }
            metadata.insert(
                name.clone(),
                NativeFile {
                    path: path.clone(),
                    blake3: digest(&report.facts),
                },
            );
            facts.insert(name.clone(), report.facts);
        }
        let mut lock_files = BTreeMap::new();
        let mut contents = BTreeMap::new();
        for id in requests.keys() {
            let mut files = NativeFiles::new();
            let mut texts = BTreeMap::new();
            for (name, path) in &graph.requests[id].1.lock_files {
                let text = match generated.get(path) {
                    Some(file) => file.text.clone(),
                    None => read_native(root, path).map_err(|e| format!("{id}: {e}"))?,
                };
                files.insert(
                    name.clone(),
                    NativeFile {
                        path: path.clone(),
                        blake3: blake3::hash(text.as_bytes()).to_hex().to_string(),
                    },
                );
                texts.insert(name.clone(), text);
            }
            if !files.is_empty() {
                lock_files.insert(id.clone(), files);
            }
            contents.insert(id.clone(), texts);
        }
        Ok(Self {
            lock_files,
            contents,
            metadata,
            facts,
            generated,
        })
    }
}

impl Selection {
    fn validate(&self, scope: &str, requests: &Values) -> Result<()> {
        if self.bindings.keys().ne(requests.keys()) {
            return Err(format!(
                "scope {scope:?}: resolve must bind exactly the requested inputs"
            ));
        }
        let selected: BTreeSet<_> = self.bindings.values().collect();
        if selected.iter().copied().ne(self.entries.keys()) {
            return Err(format!("scope {scope:?}: dangling binding or unused entry"));
        }
        Ok(())
    }
}

pub(super) struct Binding {
    pub output: Type,
    pub expression: String,
    pub owner: String,
    pub helper: (PathBuf, String),
    pub locked: Value,
    pub fingerprint: String,
    external: Option<PathBuf>,
}

fn slot(method: &str) -> String {
    format!("{INPUT_KIND}::{method}")
}

pub(super) fn from_json(value: &impl Serialize) -> String {
    format!(
        "(builtins.fromJSON {})",
        quote(&serde_json::to_string(value).unwrap())
    )
}

// Use the compiled Yax code and a data-only boundary. No helper subprocesses
// or access to ambient user configuration from the evaluator.
pub(super) fn evaluate<T: serde::de::DeserializeOwned>(expr: &str) -> Result<T> {
    let mut child = Command::new("nix-instantiate")
        .args(["--eval", "--strict", "--json", "--pure-eval", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let sent = child.stdin.take().unwrap().write_all(expr.as_bytes());
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    sent.map_err(|e| e.to_string())?;
    serde_json::from_slice(&out.stdout).map_err(|e| format!("invalid provider result: {e}"))
}

fn validate(ty: &Type, value: &Value, path: &str) -> Result<()> {
    use Type::*;
    match (ty, value) {
        (String, Value::String(_)) | (Bool, Value::Bool(_)) | (Unit, Value::Null) | (Json, _) => {
            Ok(())
        }
        (Int, v) if v.is_i64() => Ok(()),
        (Float, v) if v.is_f64() => Ok(()),
        (List(t), Value::Array(xs)) => {
            for (i, x) in xs.iter().enumerate() {
                validate(t, x, &format!("{path}[{i}]"))?;
            }
            Ok(())
        }
        (Attrs(t), Value::Object(xs)) => {
            for (k, x) in xs {
                validate(t, x, &format!("{path}.{k}"))?;
            }
            Ok(())
        }
        (Named(n), _) => validate(&n.data, value, path),
        (View(..) | Applied(..) | Contract(..), _) => validate(&check::shape(ty), value, path),
        (Record(fs) | OpenRecord(fs), Value::Object(xs)) => {
            for (k, t) in fs {
                let x = xs
                    .get(k)
                    .ok_or_else(|| format!("{path}: missing field {k}"))?;
                validate(t, x, &format!("{path}.{k}"))?;
            }
            if let Some(extra) = xs.keys().find(|k| !fs.contains_key(*k)) {
                return Err(format!("{path}: unknown field {extra}"));
            }
            Ok(())
        }
        (Union(options), _) if options.iter().any(|t| validate(t, value, path).is_ok()) => Ok(()),
        _ => Err(format!("{path}: expected serialisable {ty}, found {value}")),
    }
}

struct Batch {
    source: Option<String>,
    scope: String,
    descriptor: sources::Descriptor,
    requests: Values,
}

struct Provider {
    owner: String,
    helper: (PathBuf, String),
    name: String,
    code: String,
    exported: String,
    spec: Type,
    locked: Type,
    output: Type,
    requests: Values,
}

impl Provider {
    fn signature(n: &NamedType) -> Result<(Type, Type)> {
        let Some(Type::Function(_, args)) = n.methods.get(&slot("materialize")) else {
            return Err(format!(
                "{} must implement input::std::inputs::InputKind",
                n.name
            ));
        };
        let Type::Function(locked, result) = args.as_ref() else {
            return Err("invalid materialize signature".into());
        };
        let Type::Function(_, output) = result.as_ref() else {
            return Err("invalid materialize context".into());
        };
        Ok((n.bind_self(locked), n.bind_self(output)))
    }

    fn new(n: &NamedType, methods: &BTreeMap<(String, PathBuf), String>) -> Result<Self> {
        let (locked, output) = Self::signature(n)?;
        let source = n.providers.get(&slot("materialize")).unwrap_or(&n.source);
        let file = source.with_extension("yax-methods.nix");
        let helper = methods
            .get(&(n.owner.clone(), file.clone()))
            .ok_or_else(|| format!("no compiled provider for {}", n.id))?;
        let dir = export::encoded(&n.owner);
        let compiled = (file.clone(), helper.clone());
        let file = quote(&format!("/{}", file.display()));
        let ty = quote(&n.name);
        Ok(Self {
            owner: n.owner.clone(),
            helper: compiled,
            name: n.id.clone(),
            code: format!("({helper}).{ty}"),
            exported: format!("(yaxOwnedImport (./yax-packages/{dir} + {file})).{ty}"),
            spec: n.data.clone(),
            locked,
            output,
            requests: Values::new(),
        })
    }

    fn plan(&mut self, graph: &mut Graph) -> Result<Vec<Batch>> {
        let defaults: Values = evaluate(&format!(
            "{}.{} null null",
            self.code,
            quote(&slot("defaults"))
        ))?;
        for (id, spec) in &mut self.requests {
            if let Value::Object(fields) = spec {
                for (name, value) in &defaults {
                    fields.entry(name.clone()).or_insert_with(|| value.clone());
                }
            }
            validate(&self.spec, spec, id)?;
        }
        #[derive(Deserialize)]
        struct Plan {
            descriptor: sources::Descriptor,
            scope: String,
            files: BTreeMap<String, String>,
            metadata: BTreeMap<String, String>,
        }
        let grouped: BTreeMap<String, Plan> = evaluate(&format!(
            "let p = {}; in builtins.mapAttrs (_: spec: {{ scope = p.{} spec null; files = p.{} spec null; metadata = p.{} spec null; descriptor = p.{} spec null; }}) {}",
            self.code,
            quote(&slot("scope")),
            quote(&slot("lockFiles")),
            quote(&slot("metadata")),
            quote(&slot("source")),
            from_json(&self.requests)
        ))?;
        let mut scopes = BTreeMap::<(Option<String>, String, sources::Descriptor), Values>::new();
        for (
            id,
            Plan {
                scope,
                descriptor,
                files,
                metadata,
            },
        ) in grouped
        {
            let mut source_key = None;
            for path in metadata.values() {
                if !path.is_empty() && !files.values().any(|file| file == path) {
                    return Err(format!(
                        "{id}: metadata file {path:?} must be declared by lockFiles"
                    ));
                }
            }
            if !files.is_empty()
                || !metadata.is_empty()
                || !descriptor.is_empty()
                || !graph.requests[&id].1.lock_files.is_empty()
            {
                // Identically named workspaces in unrelated checkouts must
                // never share a selection. Aliases of one source can.
                let source = source_id(graph, &id);
                if graph.nodes[&id].edges.contains_key("src") && !graph.raw_source(source) {
                    return Err(format!("{id}: inputs.src must follow a Git input"));
                }
                source_key = Some(if source.is_empty() {
                    ".".to_owned()
                } else {
                    source.to_owned()
                });
                if !descriptor.is_empty() {
                    if graph.nodes[&id].edges.contains_key("src") {
                        return Err(format!(
                            "{id}: choose one source, either inputs.src or inline"
                        ));
                    }
                    source_key = Some(format!("inline:{}", digest(&descriptor)));
                }
                let request = &mut graph.requests.get_mut(&id).unwrap().1;
                request.metadata = metadata;
                for (name, path) in files {
                    if let Some(explicit) = request.lock_files.get(&name)
                        && explicit != &path
                    {
                        return Err(format!("{id}: lockFiles.{name} must point to {path}"));
                    }
                    request.lock_files.insert(name, path);
                }
            }
            scopes
                .entry((source_key, scope, descriptor))
                .or_default()
                .insert(id.clone(), self.requests[&id].clone());
        }
        Ok(scopes
            .into_iter()
            .map(|((source, scope, descriptor), requests)| Batch {
                source,
                scope,
                descriptor,
                requests,
            })
            .collect())
    }

    fn solve_scope(
        &self,
        graph: &mut Graph,
        old: &Lock,
        refresh: Option<&[String]>,
        Batch {
            source,
            scope,
            descriptor,
            requests,
        }: Batch,
    ) -> Result<()> {
        let first = requests.keys().next().ok_or("empty scope")?;
        let mut deps = BTreeMap::new();
        let mut dependencies = BTreeMap::new();
        for id in requests.keys() {
            let mut values = Values::new();
            let mut pins = BTreeMap::new();
            for (name, target) in &graph.nodes[id].edges {
                if let Some(binding) = graph.custom.get(target) {
                    values.insert(name.clone(), binding.locked.clone());
                    pins.insert(name.clone(), binding.fingerprint.clone());
                } else if let Some(pin) = graph.lock.pins.get(target) {
                    pins.insert(name.clone(), digest(pin));
                } else if let Some(node) = graph.lock.nix_input(target) {
                    pins.insert(name.clone(), digest(&node["locked"]));
                }
            }
            if !graph.requests[id].1.metadata.is_empty()
                && let Some(pkgs) = metadata::packages(graph, id)
            {
                pins.insert("nixpkgs".into(), digest(pkgs));
            }
            if !pins.is_empty() {
                dependencies.insert(id.clone(), digest(&pins));
            }
            deps.insert(id.clone(), values);
        }
        let fingerprint = digest(&self.code);
        let mut key = format!("{}/{}", self.name, encoded_name(&scope));
        if let Some(id) = &source {
            key.push('/');
            key.push_str(&encoded_name(id));
        }
        let previous = old.scopes.get(&key).filter(|p| {
            p.provider == self.name
                && p.scope == scope
                && p.source == source
                && p.fingerprint == fingerprint
        });
        let updates: Vec<_> = requests
            .keys()
            .filter(|id| {
                refresh.unwrap_or_default().iter().any(|x| {
                    x == "*"
                        || x == *id
                        || id.starts_with(&format!("{x}/"))
                        || graph.aliases.get(x) == Some(*id)
                })
            })
            .collect();
        if refresh.is_none() && previous.is_none() {
            return Err(format!(
                "{first}: missing or stale input lock. Run yax lock"
            ));
        }
        let mut external = None;
        let mut origin = None;
        if !descriptor.is_empty() {
            let old_pin = old
                .scopes
                .get(&key)
                .filter(|_| updates.is_empty())
                .and_then(|p| p.origin.as_ref());
            let (pin, path) = sources::resolve(
                &graph.nodes[&self.owner].root,
                &descriptor,
                &requests[first],
                old_pin,
                refresh.is_none(),
            )?;
            origin = Some(pin);
            external = Some(path);
        }
        let root = external
            .as_deref()
            .unwrap_or(&graph.nodes[source_id(graph, first)].root);
        let old_files = old
            .scopes
            .get(&key)
            .filter(|p| updates.is_empty() && p.origin == origin);
        let empty = BTreeMap::new();
        let generated = old_files.map_or(&empty, |p| &p.generated);
        let NativeInputs {
            lock_files,
            contents,
            facts,
            metadata,
            generated,
        } = NativeInputs::read(
            graph,
            &requests,
            &self.owner,
            root,
            generated,
            refresh.is_some(),
        )
        .map_err(|e| {
            if refresh.is_none() {
                format!("{e}. Check the input source and run yax lock")
            } else {
                e
            }
        })?;
        let selection = if let Some(pin) = previous.filter(|p| {
            p.requests == requests
                && p.lock_files == lock_files
                && p.metadata == metadata
                && p.origin == origin
                && p.dependencies == dependencies
                && p.generated == generated
                && updates.is_empty()
        }) {
            pin.selection.clone()
        } else {
            if refresh.is_none() {
                return Err(format!(
                    "missing or stale input lock for {} in scope {scope:?}. Run yax lock",
                    requests.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
            let entries = previous
                .map(|p| p.selection.entries.clone())
                .unwrap_or_default();
            for (name, value) in &entries {
                validate(&self.locked, value, &format!("previous.{name}"))?;
            }
            let ctx = json!({"deps":deps,"requests": requests, "previous": entries, "updates": updates, "lockFiles": contents, "metadata": facts});
            evaluate(&format!(
                "{}.{} null {}",
                self.code,
                quote(&slot("resolve")),
                from_json(&ctx)
            ))?
        };
        selection.validate(&scope, &requests)?;
        for (id, entry) in &selection.bindings {
            let value = &selection.entries[entry];
            validate(&self.locked, value, &format!("{id}.locked"))?;
            let expression = self.materialize(graph, id, value, origin.as_ref(), &generated);
            graph.custom.insert(
                id.clone(),
                Binding {
                    owner: self.owner.clone(),
                    external: external.clone(),
                    locked: value.clone(),
                    helper: self.helper.clone(),
                    fingerprint: digest(&(
                        &fingerprint,
                        &origin,
                        &dependencies,
                        &metadata,
                        &lock_files,
                        value,
                    )),
                    output: self.output.clone(),
                    expression,
                },
            );
        }
        graph.lock.scopes.insert(
            key,
            ScopeLock {
                provider: self.name.clone(),
                fingerprint: fingerprint.to_owned(),
                scope,
                source,
                requests,
                lock_files,
                origin,
                dependencies,
                generated,
                metadata,
                selection,
            },
        );
        Ok(())
    }

    fn materialize(
        &self,
        graph: &Graph,
        id: &str,
        value: &Value,
        origin: Option<&sources::Source>,
        generated: &metadata::Generated,
    ) -> String {
        let (owner, request) = &graph.requests[id];
        let source = if let Some(pin) = origin {
            pin.expression()
        } else if graph.raw_source(source_id(graph, id)) {
            "deps.src.outPath".to_owned()
        } else {
            format!("./yax-packages/{}", export::encoded(owner))
        };
        let mut files = String::new();
        for (name, path) in &request.lock_files {
            if let Some(text) = generated.get(path) {
                files.push_str(&format!("{} = {}; ", quote(name), quote(&text.text)));
                continue;
            }
            files.push_str(&format!(
                "{} = builtins.readFile (source + {}); ",
                quote(name),
                quote(&format!("/{path}"))
            ));
        }
        let mut deps = String::new();
        for (name, target) in &graph.nodes[id].edges {
            let (parent, input) = target.rsplit_once('/').unwrap_or(("", target));
            deps.push_str(&format!(
                "{} = yaxPackageInputs.{}.{}; ",
                quote(name),
                quote(parent),
                quote(input)
            ));
        }
        format!(
            r#"(let
  provider = {};
  locked = {};
  hooks = provider.{} null locked;
  deps = {{ {deps} }};
  source = {source};
  nixpkgs = deps.nixpkgs or yaxPackageInputs."".nixpkgs or
    (throw "Yax: this provider needs a nixpkgs input to look up packages by system");
in provider.{} null locked {{
  inherit hooks deps source;
  pkgsBySystem = nixpkgs.legacyPackages;
  lockFiles = {{ {files} }};
}})"#,
            self.exported,
            from_json(value),
            quote(&slot("buildHooks")),
            quote(&slot("materialize"))
        )
    }
}

pub(super) fn prepare(
    graph: &mut Graph,
    buffers: &Buffers,
    old: &Lock,
    refresh: Option<&[String]>,
) -> Result<()> {
    if graph.requests.is_empty() && old.scopes.is_empty() {
        return Ok(());
    }
    let mut methods = BTreeMap::new();
    let mut declarations = BTreeMap::new();
    graph.checked_contexts(buffers, true, |owner, ctx| {
        let root = ctx.root.as_ref().unwrap();
        let requests = graph.requests.iter().filter(|(_, (id, _))| id == owner);
        // Resolve the constructor before checking its consumer. Numeric,
        // nominal and method uses must see Output even during bootstrapping.
        if graph.nodes[owner]
            .edges
            .values()
            .any(|id| graph.requests.contains_key(id))
        {
            let path = root.join("package.yax");
            let source = modules::source(buffers, &path).map_err(|e| e.message)?;
            let file = parser::parse_at(&source, &path).map_err(|e| e.message)?;
            let imported = ctx
                .imported(&file, &path, buffers, &mut BTreeSet::new())
                .map_err(|e| e.message)?;
            let types =
                check::declared_types(&file, &path, ctx, imported).map_err(|e| e.message)?;
            for (id, (_, req)) in requests {
                let Some(Type::Named(n)) = types.get(&req.constructor) else {
                    return Err(format!(
                        "{id}: unknown input constructor {}. Declare or import an InputKind struct",
                        req.constructor
                    ));
                };
                declarations.insert(id.clone(), n.clone());
            }
            for (name, target) in &graph.nodes[owner].edges {
                if let Some(n) = declarations.get(target) {
                    ctx.inputs.get_mut(name).unwrap().outputs = Provider::signature(n)?.1;
                }
            }
        }
        let mut project = Project::new(buffers);
        let api = check_package(ctx, buffers, &mut project, &mut BTreeSet::new())?;
        for helper in project.helpers {
            if let Ok(path) = helper.output.strip_prefix(root) {
                methods.insert((owner.to_owned(), path.to_owned()), helper.code);
            }
        }
        Ok(api)
    })?;
    let mut providers = BTreeMap::<String, Provider>::new();
    for (id, (_, req)) in &graph.requests {
        let n = declarations
            .get(id)
            .ok_or_else(|| format!("{id}: missing input declaration"))?;
        if !providers.contains_key(&n.id) {
            providers.insert(n.id.clone(), Provider::new(n, &methods)?);
        }
        providers
            .get_mut(&n.id)
            .unwrap()
            .requests
            .insert(id.clone(), req.spec.clone());
    }
    // Schedule batches, not provider types. Two scopes of the same kind
    // may depend on each other through another kind without forming a cycle.
    let mut pending = Vec::new();
    for (name, provider) in &mut providers {
        for batch in provider
            .plan(graph)
            .map_err(|e| format!("input kind {name}: {e}"))?
        {
            pending.push((name.clone(), batch));
        }
    }
    while !pending.is_empty() {
        let Some(i) = pending.iter().position(|(_, b)| {
            b.requests.keys().all(|id| {
                graph.nodes[id].edges.values().all(|target| {
                    !graph.requests.contains_key(target) || graph.custom.contains_key(target)
                })
            })
        }) else {
            let names = pending
                .iter()
                .flat_map(|(_, b)| b.requests.keys().cloned())
                .collect::<Vec<_>>();
            return Err(format!(
                "cyclic dependency between resolution scopes: {}",
                names.join(", ")
            ));
        };
        let (name, batch) = pending.remove(i);
        providers[&name]
            .solve_scope(graph, old, refresh, batch)
            .map_err(|e| format!("input kind {name}: {e}"))?;
    }
    if refresh.is_none() && old.scopes != graph.lock.scopes {
        return Err("typed input scopes changed. Run yax lock".into());
    }
    if !graph.lock.scopes.is_empty() {
        graph.lock.version = 2;
    }
    Ok(())
}
