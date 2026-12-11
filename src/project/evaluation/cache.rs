//! Persistent results are produced by pure Nix. Mutable native imports are
//! captured by content, including their static imports. Live/impure evaluators
//! continue through the ordinary checker and are never published as pure results.
use super::*;
use rnix::SyntaxKind::{
    NODE_APPLY, NODE_ATTRPATH, NODE_IDENT, NODE_PATH, NODE_SELECT, NODE_STRING,
};
use serde_json::Value;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

pub(super) struct Cache {
    dir: PathBuf,
    pub importer: String,
}

#[derive(Default)]
struct Imports {
    files: BTreeMap<PathBuf, usize>,
    visiting: BTreeSet<PathBuf>,
    bindings: Vec<String>,
}

impl Imports {
    fn file(&mut self, path: &Path) -> Option<usize> {
        let path = if path.is_dir() {
            path.join("default.nix")
        } else {
            path.to_owned()
        };
        if path.extension()? != "nix" || self.visiting.len() >= 64 {
            return None;
        }
        if let Some(id) = self.files.get(&path) {
            return Some(*id);
        }
        if !self.visiting.insert(path.clone()) {
            return None;
        }
        let source = fs::read_to_string(&path).ok()?;
        let parsed = rnix::Root::parse(&source);
        // The importer is a closed Nix expression. Reserve its only lexical
        // bindings so inlining cannot capture names from the native module.
        if !parsed.errors().is_empty() || source.contains("__yaxSchemaSource") {
            return None;
        }
        let mut expression = String::new();
        let mut end = 0;
        for node in parsed.syntax().descendants() {
            if node.kind() == NODE_IDENT {
                let name = node.text().to_string();
                // A dynamic lookup (including an alias for the whole builtin
                // set) can hide an environment read behind an arbitrary name.
                if name == "builtins" {
                    let select = node.parent()?;
                    if select.kind() != NODE_SELECT
                        || select.children().next()? != node
                        || !select
                            .children()
                            .find(|n| n.kind() == NODE_ATTRPATH)?
                            .children()
                            .next()
                            .is_some_and(|k| k.kind() == NODE_IDENT)
                    {
                        return None;
                    }
                }
                let name = name.trim_start_matches("__");
                // These operations can observe the checkout, source locations,
                // environment, or clock. Keep their existing live semantics.
                if matches!(
                    name,
                    "getEnv"
                        | "currentTime"
                        | "currentSystem"
                        | "curPos"
                        | "readFile"
                        | "readDir"
                        | "readFileType"
                        | "pathExists"
                        | "path"
                        | "findFile"
                        | "toPath"
                        | "storePath"
                        | "unsafeGetAttrPos"
                        | "scopedImport"
                        | "nixPath"
                        | "getFlake"
                        | "fetchTree"
                ) {
                    return None;
                }
                if name == "import" {
                    let parent = node.parent()?;
                    if parent.kind() != NODE_APPLY || parent.children().nth(1)?.kind() != NODE_PATH
                    {
                        return None;
                    }
                }
            }
            if node.kind() != NODE_PATH {
                continue;
            }
            let literal = node.text().to_string();
            let apply = node.parent()?;
            if apply.kind() != NODE_APPLY
                || apply.children().next()?.text() != "import"
                || literal.contains("${")
                || !(literal.starts_with("./") || literal.starts_with("../"))
            {
                return None;
            }
            let child = self.file(&path.parent()?.join(literal).canonicalize().ok()?)?;
            let range = apply.text_range();
            expression.push_str(&source[end..usize::from(range.start())]);
            expression.push_str(&format!("(__yaxSchemaSource{child})"));
            end = usize::from(range.end());
        }
        expression.push_str(&source[end..]);
        let id = self.bindings.len();
        self.bindings
            .push(format!("__yaxSchemaSource{id} = (\n{expression}\n);"));
        self.visiting.remove(&path);
        self.files.insert(path, id);
        Some(id)
    }
}

pub(super) struct Capture {
    pub cache: Cache,
    pub options: String,
    pub adapters: String,
    pub values: Vec<String>,
    pub sources: Vec<PathBuf>,
}

impl Imports {
    // Rewrite only generated lookup operands. String literals in user code
    // can contain the same spelling and must retain their value.
    fn capture(&mut self, expr: &str) -> Option<String> {
        if !expr.contains("yaxLocalImport") && !expr.contains("yaxLocalPath") {
            return Some(expr.into());
        }
        let parsed = rnix::Root::parse(expr);
        if !parsed.errors().is_empty() {
            return None;
        }
        let mut result = String::new();
        let mut end = 0;
        for node in parsed
            .syntax()
            .descendants()
            .filter(|n| n.kind() == NODE_APPLY)
        {
            let mut children = node.children();
            let fun = children.next()?;
            if fun.kind() != NODE_IDENT {
                continue;
            }
            let name = fun.text().to_string();
            if !matches!(name.as_str(), "yaxLocalImport" | "yaxLocalPath") {
                continue;
            }
            let arg = children.next()?;
            if arg.kind() != NODE_STRING {
                return None;
            }
            let range = arg.text_range();
            result.push_str(&expr[end..usize::from(range.start())]);
            if name == "yaxLocalImport" {
                let path: String =
                    serde_json::from_str(&arg.text().to_string().replace("\\${", "${")).ok()?;
                result.push_str(&self.file(Path::new(&path))?.to_string());
            } else {
                // The pure evaluator aborts on *any* forced local path.
                result.push_str("null");
            }
            end = usize::from(range.end());
        }
        result.push_str(&expr[end..]);
        Some(result)
    }
}

impl Capture {
    pub fn new(lock: &Value, options: &str, adapters: &str, values: &[String]) -> Option<Self> {
        // A local flake input may have changed since it was locked. The live
        // fetcher must still check its narHash before we reuse its answers.
        if lock["nodes"].as_object().is_some_and(|nodes| {
            nodes.values().any(|n| {
                n.get("locked")
                    .is_some_and(|l| l["narHash"].as_str().is_none() || l["type"] == "path")
            })
        }) {
            return None;
        }
        let dir = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?
            .join("yax/option-contracts/v1");
        let mut imports = Imports::default();
        let options = imports.capture(options)?;
        let adapters = imports.capture(adapters)?;
        let values = values
            .iter()
            .map(|v| imports.capture(v))
            .collect::<Option<_>>()?;
        let ids = (0..imports.bindings.len())
            .map(|id| format!("__yaxSchemaSource{id}"))
            .collect::<Vec<_>>()
            .join(" ");
        let importer = format!(
            "(let {} in builtins.elemAt [ {ids} ])",
            imports.bindings.join(" ")
        );
        Some(Self {
            sources: imports.files.into_keys().collect(),
            cache: Cache { dir, importer },
            options,
            adapters,
            values,
        })
    }
}

// Each request points back to the batch that proved it. Lookups still validate
// that batch's observed configuration reads and its immutable store artifact.
pub(super) struct Declarations {
    namespace: String,
    paths: Vec<Option<Value>>,
    pub missing: Vec<Value>,
    metadata: Option<Value>,
}

impl Declarations {
    pub fn lookup(
        cache: &Cache,
        shape: &str,
        args: &Value,
        variant: &str,
        values: &[String],
    ) -> Option<Self> {
        let mut common = args.clone();
        let requests = common.as_object_mut()?.remove("requests")?;
        let namespace = cache.key(shape, &common);
        let mut plan = Self {
            namespace,
            paths: Vec::new(),
            missing: Vec::new(),
            metadata: None,
        };
        let mut batches = BTreeMap::new();
        for request in requests.as_array()? {
            let found = cache
                .read(&plan.index_key(request))
                .map(|index| (index, false))
                .or_else(|| {
                    cache
                        .read(&plan.index_key(&request["path"]))
                        .map(|index| (index, true))
                })
                .and_then(|(index, any_demand)| {
                    let (key, position): (String, usize) = serde_json::from_value(index).ok()?;
                    blake3::Hash::from_hex(&key).ok()?;
                    let batch = batches
                        .entry(key.clone())
                        .or_insert_with(|| cache.lookup_contract(&key, variant, values))
                        .as_ref()?;
                    let row = batch["paths"].get(position)?;
                    if !row.is_null()
                        && (row["path"] != request["path"]
                            || (any_demand && row["namespace"] != true))
                    {
                        return None;
                    }
                    plan.metadata.get_or_insert_with(|| {
                        serde_json::json!({
                            "args": batch["args"],
                            "packages": batch["packages"],
                            "paths": [],
                        })
                    });
                    Some(row.clone())
                });
            if found.is_none() {
                plan.missing.push(request.clone());
            }
            plan.paths.push(found);
        }
        Some(plan)
    }

    fn index_key(&self, request: &Value) -> String {
        format!(
            "path-{}-{}",
            self.namespace,
            blake3::hash(request.to_string().as_bytes()).to_hex()
        )
    }

    pub fn record(&self, cache: &Cache, key: &str, batch: &Value) {
        for (i, request) in self.missing.iter().enumerate() {
            let Some(row) = batch["paths"].get(i) else {
                continue;
            };
            // schema.nix tests absence and namespaces before consulting demand.
            let lookup = if row.is_null() || row["namespace"] == true {
                &request["path"]
            } else {
                request
            };
            cache.write(&self.index_key(lookup), &serde_json::json!([key, i]));
        }
    }

    pub fn complete(&self) -> Option<Value> {
        if !self.missing.is_empty() {
            return None;
        }
        self.merge(self.metadata.clone()?)
    }

    pub fn merge(&self, mut batch: Value) -> Option<Value> {
        let mut fresh = batch["paths"].as_array()?.iter();
        let paths = self
            .paths
            .iter()
            .map(|hit| hit.as_ref().or_else(|| fresh.next()).cloned())
            .collect::<Option<Vec<_>>>()?;
        if fresh.next().is_some() {
            return None;
        }
        batch["paths"] = Value::Array(paths);
        Some(batch)
    }
}

impl Cache {
    pub fn key(&self, context: &str, args: &Value) -> String {
        let mut h = blake3::Hasher::new();
        crate::project::nix_environment(&mut h);
        for part in [&self.importer, context, &args.to_string()] {
            h.update(&(part.len() as u64).to_le_bytes());
            h.update(part.as_bytes());
        }
        h.finalize().to_hex().to_string()
    }

    /// The last observed subset lets a change to an unrelated RHS reuse this
    /// result. Keep an exact key too, since different family variants can
    /// exercise different branches of the same Nix module.
    pub fn lookup(&self, key: &str, exact: &str, values: &[String]) -> Option<Value> {
        if let Some(value) = self.read(exact) {
            return Some(value);
        }
        let entry = self.read(key)?;
        let slots: Vec<usize> = serde_json::from_value(entry["slots"].clone()).ok()?;
        let observed = Self::observed_key(values, &slots)?;
        if entry["observed"] != observed {
            return None;
        }
        // Remember this variant even if a later query replaces the shared entry.
        let value = entry.get("value")?;
        self.write(exact, value);
        Some(value.clone())
    }

    pub fn remember(
        &self,
        key: &str,
        exact: &str,
        values: &[String],
        slots: Option<&[usize]>,
        value: &Value,
    ) {
        self.write(exact, value);
        if let Some(slots) = slots
            && let Some(observed) = Self::observed_key(values, slots)
        {
            self.write(
                key,
                &serde_json::json!({ "slots": slots, "observed": observed, "value": value }),
            );
        }
    }

    fn observed_key(values: &[String], slots: &[usize]) -> Option<String> {
        let mut h = blake3::Hasher::new();
        for &index in slots {
            let value = values.get(index)?;
            h.update(&(value.len() as u64).to_le_bytes());
            h.update(value.as_bytes());
        }
        Some(h.finalize().to_hex().to_string())
    }

    pub fn lookup_contract(&self, key: &str, variant: &str, values: &[String]) -> Option<Value> {
        self.lookup(key, &format!("{key}-{variant}"), values)
            .as_ref()
            .and_then(Self::contract)
    }

    pub fn contract(path: &Value) -> Option<Value> {
        let store = std::env::var_os("NIX_STORE_DIR")
            .map_or_else(|| PathBuf::from("/nix/store"), PathBuf::from);
        let path = Path::new(path.as_str()?);
        if path.parent()? != store
            || !path
                .file_name()?
                .to_str()?
                .ends_with("-yax-option-contract.json")
        {
            return None;
        }
        // A relocated local store exposes logical store paths in Nix values.
        let remote = std::env::var("NIX_REMOTE").unwrap_or_default();
        let root = remote.strip_prefix("local?").and_then(|params| {
            url::form_urlencoded::parse(params.as_bytes())
                .find(|(key, _)| key == "root")
                .map(|(_, root)| PathBuf::from(root.into_owned()))
        });
        let physical = root.map_or_else(
            || path.to_owned(),
            |r| r.join(path.strip_prefix("/").unwrap()),
        );
        let value: Value = serde_json::from_slice(&fs::read(physical).ok()?).ok()?;
        (value["paths"].is_array() && value["args"].is_array() && value["packages"].is_array())
            .then_some(value)
    }

    pub fn read(&self, key: &str) -> Option<Value> {
        serde_json::from_slice(&fs::read(self.dir.join(key)).ok()?).ok()
    }
    pub fn write(&self, key: &str, value: &Value) {
        let write = || -> std::io::Result<()> {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.dir)?;
            let tmp = crate::prepare::Scratch::new(&self.dir)?;
            let path = tmp.0.join("result");
            fs::write(&path, serde_json::to_vec(value)?)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            fs::rename(path, self.dir.join(key))
        };
        let _ = write();
    }
}
