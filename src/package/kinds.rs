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

fn read_native(root: &Path, path: &str) -> Result<String> {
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
        if !self.metadata.is_empty() {
            let id = self.requests.keys().next().ok_or("empty input scope")?;
            let root = &graph.nodes[source_id(graph, id)].root;
            for (kind, pin) in &self.metadata {
                if inspect(root, kind, &pin.path)?.0 != *pin {
                    return Err(format!(
                        "{id}: {kind} targets changed while preparing the snapshot"
                    ));
                }
            }
        }
        for (id, files) in &self.lock_files {
            let owner = source_id(graph, id);
            for file in files.values() {
                let data = read_native(&graph.nodes[owner].root, &file.path)?;
                if blake3::hash(data.as_bytes()).to_hex().as_str() != file.blake3 {
                    return Err(format!(
                        "{id}: {} changed while preparing the snapshot",
                        file.path
                    ));
                }
            }
        }
        Ok(())
    }
}

// Only built-in readers may inspect a workspace. An input cannot choose
// a program, command line or working directory to execute.
fn inspect(root: &Path, kind: &str, path: &str) -> Result<(NativeFile, Value)> {
    let data = match kind {
        "cargo" => cargo::metadata(root, path)?,
        _ => return Err(format!("unknown metadata reader {kind:?}")),
    };
    let digest = blake3::hash(&serde_json::to_vec(&data).unwrap());
    Ok((
        NativeFile {
            path: path.into(),
            blake3: digest.to_hex().to_string(),
        },
        data,
    ))
}

struct NativeInputs {
    lock_files: BTreeMap<String, NativeFiles>,
    contents: BTreeMap<String, BTreeMap<String, String>>,
    metadata: NativeFiles,
    facts: Values,
}

impl NativeInputs {
    fn read(graph: &Graph, requests: &Values) -> Result<Self> {
        let mut lock_files = BTreeMap::new();
        let mut contents = BTreeMap::new();
        for id in requests.keys() {
            let owner = source_id(graph, id);
            let request = &graph.requests[id].1;
            let mut files = NativeFiles::new();
            let mut texts = BTreeMap::new();
            for (name, path) in &request.lock_files {
                let text = read_native(&graph.nodes[owner].root, path)
                    .map_err(|e| format!("{id}: {e}"))?;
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
        let first = requests.keys().next().ok_or("empty input scope")?;
        let mut metadata = NativeFiles::new();
        let mut facts = Values::new();
        let plan = &graph.requests[first].1.metadata;
        if requests
            .keys()
            .any(|id| graph.requests[id].1.metadata != *plan)
        {
            return Err("inconsistent metadata requests in a shared scope".into());
        }
        let root = &graph.nodes[source_id(graph, first)].root;
        for (kind, path) in plan {
            let (pin, data) = inspect(root, kind, path).map_err(|e| format!("{first}: {e}"))?;
            metadata.insert(kind.clone(), pin);
            facts.insert(kind.clone(), data);
        }
        Ok(Self {
            lock_files,
            contents,
            metadata,
            facts,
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
}

fn slot(method: &str) -> String {
    format!("{INPUT_KIND}::{method}")
}

fn from_json(value: &impl Serialize) -> String {
    format!(
        "(builtins.fromJSON {})",
        quote(&serde_json::to_string(value).unwrap())
    )
}

// Use the compiled Yax code and a data-only boundary. No helper subprocesses
// or access to ambient user configuration from the evaluator.
fn evaluate<T: serde::de::DeserializeOwned>(expr: &str) -> Result<T> {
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

struct Provider {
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
        let file = quote(&format!("/{}", file.display()));
        let ty = quote(&n.name);
        Ok(Self {
            name: n.id.clone(),
            code: format!("({helper}).{ty}"),
            exported: format!("(yaxOwnedImport (./yax-packages/{dir} + {file})).{ty}"),
            spec: n.data.clone(),
            locked,
            output,
            requests: Values::new(),
        })
    }

    fn solve(mut self, graph: &mut Graph, old: &Lock, refresh: Option<&[String]>) -> Result<()> {
        let fingerprint = blake3::hash(self.code.as_bytes()).to_hex().to_string();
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
            scope: String,
            files: BTreeMap<String, String>,
            metadata: BTreeMap<String, String>,
        }
        let grouped: BTreeMap<String, Plan> = evaluate(&format!(
            "let p = {}; in builtins.mapAttrs (_: spec: {{ scope = p.{} spec null; files = p.{} spec null; metadata = p.{} spec null; }}) {}",
            self.code,
            quote(&slot("scope")),
            quote(&slot("lockFiles")),
            quote(&slot("metadata")),
            from_json(&self.requests)
        ))?;
        let mut scopes = BTreeMap::<(Option<String>, String), Values>::new();
        for (
            id,
            Plan {
                scope,
                files,
                metadata,
            },
        ) in grouped
        {
            let mut source_key = None;
            for path in metadata.values() {
                if !files.values().any(|file| file == path) {
                    return Err(format!(
                        "{id}: metadata file {path:?} must be declared by lockFiles"
                    ));
                }
            }
            if !files.is_empty() {
                // Identically named workspaces in unrelated checkouts must
                // never share a selection. Aliases of one source can.
                let source = source_id(graph, &id);
                if graph.nodes[&id].edges.contains_key("src") && !graph.raw_source(source) {
                    return Err(format!(
                        "{id}: inputs.src must follow a Git or CratesIo input"
                    ));
                }
                source_key = Some(if source.is_empty() {
                    ".".to_owned()
                } else {
                    source.to_owned()
                });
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
                .entry((source_key, scope))
                .or_default()
                .insert(id.clone(), self.requests[&id].clone());
        }
        for (group, requests) in scopes {
            self.solve_scope(graph, old, refresh, &fingerprint, group, requests)?;
        }
        Ok(())
    }

    fn solve_scope(
        &self,
        graph: &mut Graph,
        old: &Lock,
        refresh: Option<&[String]>,
        fingerprint: &str,
        (source, scope): (Option<String>, String),
        requests: Values,
    ) -> Result<()> {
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
        let NativeInputs {
            lock_files,
            contents,
            facts,
            metadata,
        } = NativeInputs::read(graph, &requests).map_err(|e| {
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
            let ctx = json!({"requests": requests, "previous": entries, "updates": updates, "lockFiles": contents, "metadata": facts});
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
            let expression = self.materialize(graph, id, value);
            graph.custom.insert(
                id.clone(),
                Binding {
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
                metadata,
                selection,
            },
        );
        Ok(())
    }

    fn materialize(&self, graph: &Graph, id: &str, value: &Value) -> String {
        let (owner, request) = &graph.requests[id];
        let source = if graph.raw_source(source_id(graph, id)) {
            "deps.src.outPath".to_owned()
        } else {
            format!("./yax-packages/{}", export::encoded(owner))
        };
        let mut files = String::new();
        for (name, path) in &request.lock_files {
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
    for (name, provider) in providers {
        provider
            .solve(graph, old, refresh)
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
