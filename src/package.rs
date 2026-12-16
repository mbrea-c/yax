mod cargo;
mod contracts;
mod export;
mod git;
mod inspect;
mod kinds;
mod summary;
use crate::{
    check,
    manifest::{self, Dependency, Manifest},
    modules::{self, Api, Context},
    parser,
    project::{Buffers, Project, absolute},
    syntax::Type,
};
use git::{Pin, Versions};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

pub use export::{publish, reference, update};
pub use inspect::{info, show};
pub type Result<T, E = String> = std::result::Result<T, E>;
fn cmd(cmd: &mut Command) -> Result<String> {
    let out = cmd
        .output()
        .map_err(|e| format!("{}: {e}", cmd.get_program().to_string_lossy()))?;
    if !out.status.success() {
        return Err(format!(
            "{}: {}",
            cmd.get_program().to_string_lossy(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().into())
}
fn prefetch(url: &str) -> Result<(PathBuf, String)> {
    let value: Value = serde_json::from_str(&cmd(nix().args([
        "flake",
        "prefetch",
        "--no-use-registries",
        "--json",
        url,
    ]))?)
    .map_err(|e| e.to_string())?;
    let path = value["storePath"].as_str().ok_or("missing storePath")?;
    let hash = value["hash"]
        .as_str()
        .or_else(|| value["locked"]["narHash"].as_str())
        .ok_or("missing source hash")?;
    let mut physical = PathBuf::from(path);
    // A local store can have a diverted root while reporting logical store paths.
    if !physical.is_dir() {
        let info: Value = serde_json::from_str(&cmd(nix().args(["store", "info", "--json"]))?)
            .map_err(|e| e.to_string())?;
        let store =
            url::Url::parse(info["url"].as_str().unwrap_or("")).map_err(|e| e.to_string())?;
        if store.scheme() == "local"
            && let Some((_, root)) = store.query_pairs().find(|(k, _)| k == "root")
        {
            physical = Path::new(root.as_ref())
                .join(physical.strip_prefix("/").map_err(|e| e.to_string())?);
        }
    }
    if !physical.is_dir() {
        return Err(format!(
            "fetched source {path} is unavailable in the local filesystem"
        ));
    }
    Ok((physical, hash.into()))
}
fn nix() -> Command {
    let mut n = Command::new("nix");
    n.args(["--extra-experimental-features", "nix-command flakes"]);
    n
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Local {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    dir: Option<String>,
    nar_hash: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Lock {
    version: u32,
    #[serde(default)]
    pins: BTreeMap<String, Pin>,
    bindings: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    locals: BTreeMap<String, Local>,
    #[serde(default)]
    nix: Value,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    scopes: BTreeMap<String, kinds::ScopeLock>,
}
impl Lock {
    fn nix_input(&self, id: &str) -> Option<&Value> {
        let nodes = &self.nix["nodes"];
        let root = self.nix["root"].as_str().unwrap_or("root");
        let name = nodes[root]["inputs"][export::fname(id)].as_str()?;
        nodes.get(name)
    }

    fn read(root: &Path) -> Result<Self> {
        let path = root.join("yax.lock");
        let data = match fs::read(&path) {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.to_string()),
        };
        let l: Self =
            serde_json::from_slice(&data).map_err(|e| format!("{}: {e}", path.display()))?;
        if !matches!(l.version, 1 | 2) || (l.version == 1 && !l.scopes.is_empty()) {
            return Err(format!("unsupported yax.lock version {}", l.version));
        }
        Ok(l)
    }
}
#[derive(Clone)]
struct Node {
    root: PathBuf,
    package: Option<Manifest>,
    flake: Option<Dependency>,
    edges: BTreeMap<String, String>,
    originals: BTreeMap<String, String>,
}
pub struct Graph {
    nodes: BTreeMap<String, Node>,
    aliases: BTreeMap<String, String>,
    order: Vec<String>,
    pub lock: Lock,
    requests: BTreeMap<String, (String, manifest::TypedInput)>,
    custom: BTreeMap<String, kinds::Binding>,
    releases: BTreeMap<String, cargo::ReleasePin>,
}
fn edge(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.into()
    } else {
        format!("{parent}/{name}")
    }
}
fn qualify_follows(dep: &mut Dependency, owner: &str) -> Result<()> {
    if let Some(path) = &mut dep.follows {
        if path.split('/').any(|s| matches!(s, "" | "." | "..")) {
            return Err(format!("invalid follows path {path}"));
        }
        *path = edge(owner, path);
    }
    for child in dep.inputs.values_mut() {
        qualify_follows(child, owner)?;
    }
    Ok(())
}
fn encoded_name(name: &str) -> String {
    name.bytes().map(|b| format!("{b:02x}")).collect()
}
fn safe_dir(name: &str) -> bool {
    Path::new(name)
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}
fn read_manifest(root: &Path, buf: &Buffers) -> Result<Manifest> {
    let path = root.join("package.yax");
    manifest::read(&path, buf).map_err(|e| format!("{}: {}", path.display(), e.message))
}

struct Resolver<'a> {
    buffers: &'a Buffers,
    old: &'a Lock,
    replay: bool,
    update: &'a [String],
    versions: &'a mut Versions,
    specs: BTreeMap<String, (PathBuf, Dependency)>,
    resolved: BTreeMap<String, String>,
    active: BTreeSet<String>,
    sources: BTreeSet<PathBuf>,
    graph: Graph,
}
impl Resolver<'_> {
    fn package(&mut self, key: &str, root: PathBuf, overrides: &Dependency) -> Result<String> {
        if !self.sources.insert(root.clone()) {
            return Err(format!(
                "cyclic package dependency at {key} ({})",
                root.display()
            ));
        }
        let manifest = read_manifest(&root, self.buffers)?;
        if let Some(selected) = self
            .graph
            .lock
            .pins
            .get(key)
            .and_then(|p| p.version.as_ref())
            && let Some(version) = &manifest.package.version
            && selected != version
        {
            return Err(format!(
                "{key}: tag selects {selected}, package declares {version}"
            ));
        }
        if let Some(name) = &manifest.package.name
            && name.trim().is_empty()
        {
            return Err(format!("{key}: empty package name"));
        }
        if let Some(v) = &manifest.package.version {
            semver::Version::parse(v)
                .map_err(|e| format!("{key}: invalid package version {v}: {e}"))?;
        }
        for extra in overrides.inputs.keys() {
            if !manifest.inputs.contains_key(extra) {
                return Err(format!("{key}: override of unknown input {extra}"));
            }
        }
        let mut edges = BTreeMap::new();
        let mut originals = BTreeMap::new();
        for (name, dep) in &manifest.inputs {
            if name.is_empty()
                || matches!(name.as_str(), "self" | "std" | crate::stdlib::OWNER)
                || name.contains('/')
            {
                return Err(format!("{key}: invalid input name {name}"));
            }
            let mut spec = dep.clone();
            qualify_follows(&mut spec, key)?;
            if let Some(over) = overrides.inputs.get(name) {
                if over.follows.is_some()
                    && dep.follows.is_none()
                    && !matches!(dep.kind.as_deref(), Some("flake" | "git"))
                    && dep.release.is_none()
                    && dep.typed.is_none()
                {
                    let original = format!("/required/{}/{}", encoded_name(key), name);
                    self.specs
                        .insert(original.clone(), (root.clone(), spec.clone()));
                    originals.insert(name.clone(), original);
                }
                if over.follows.is_some()
                    || over.typed.is_some()
                    || over.release.is_some()
                    || over.git.is_some()
                    || over.path.is_some()
                    || over.url.is_some()
                {
                    spec = over.clone();
                } else {
                    spec.inputs.extend(over.inputs.clone());
                    spec.shared |= over.shared;
                }
            }
            self.specs.insert(edge(key, name), (root.clone(), spec));
        }
        for original in originals.values_mut() {
            *original = self.resolve(original)?;
        }
        for name in manifest.inputs.keys() {
            edges.insert(name.clone(), self.resolve(&edge(key, name))?);
        }
        self.sources.remove(&root);
        // One instance may serve multiple paths if both source and bindings agree.
        if !key.is_empty()
            && let Some((id, _)) = self.graph.nodes.iter().find(|(_, n)| {
                n.package.is_some()
                    && n.root == root
                    && n.edges == edges
                    && n.originals == originals
            })
        {
            return Ok(id.clone());
        }
        self.graph.lock.bindings.insert(key.into(), edges.clone());
        self.graph.nodes.insert(
            key.into(),
            Node {
                root,
                package: Some(manifest),
                flake: None,
                edges,
                originals,
            },
        );
        self.graph.order.push(key.into());
        Ok(key.into())
    }
    fn source(&mut self, key: &str, root: PathBuf, kind: &str, url: String) {
        self.graph.nodes.insert(
            key.into(),
            Node {
                root,
                package: None,
                flake: Some(Dependency {
                    kind: Some(kind.into()),
                    url: Some(url),
                    is_flake: Some(false),
                    ..Default::default()
                }),
                edges: BTreeMap::new(),
                originals: BTreeMap::new(),
            },
        );
    }

    fn resolve(&mut self, key: &str) -> Result<String> {
        if let Some(id) = self.resolved.get(key) {
            return Ok(id.clone());
        }
        if !self.specs.contains_key(key)
            && let Some((p, name)) = key.rsplit_once('/')
        {
            let parent = self.resolve(p)?;
            if let Some(id) = self.resolved.get(key) {
                return Ok(id.clone());
            }
            // Nix owns the rest of the path once we enter an external
            // flake. Its lock operation validates the descendant inputs.
            if self.graph.raw_source(&parent) {
                return Err(format!("{key}: a source tree has no child inputs"));
            }
            if self.graph.external_target(&parent).is_some() {
                let target = edge(&parent, name);
                self.resolved.insert(key.into(), target.clone());
                return Ok(target);
            }
        }
        if !self.active.insert(key.into()) {
            return Err(format!("cyclic input or follows at {key}"));
        }
        let (parent, mut spec) = self
            .specs
            .get(key)
            .cloned()
            .ok_or_else(|| format!("unknown followed input {key}"))?;
        if let Some(release) = spec.release.take() {
            let url = release.url().map_err(|e| format!("{key}: {e}"))?;
            let pin = self.old.nix_input(key).filter(|node| {
                node["flake"] == false
                    && node["locked"]["type"] == "tarball"
                    && node["locked"]["url"] == url
            });
            if self.replay && pin.is_none() {
                return Err(format!(
                    "{key}: missing or stale crates.io release. Run yax lock"
                ));
            }
            let (source, hash) =
                cargo::fetch_release(&url, pin).map_err(|e| format!("{key}: {e}"))?;
            self.graph.releases.insert(
                key.into(),
                cargo::ReleasePin {
                    release,
                    url: url.clone(),
                    hash,
                },
            );
            self.source(key, source, "crates-io", format!("tarball+{url}"));
            self.active.remove(key);
            self.resolved.insert(key.into(), key.into());
            return Ok(key.into());
        }
        if let Some(request) = spec.typed.clone() {
            if spec.follows.is_some()
                || spec.git.is_some()
                || spec.url.is_some()
                || spec.path.is_some()
                || spec.kind.is_some()
            {
                return Err(format!("{key}: a typed input cannot also specify a source"));
            }
            let owner = key.rsplit_once('/').map_or("", |(id, _)| id);
            let mut edges = BTreeMap::new();
            for (name, dep) in &spec.inputs {
                let Some(target) = &dep.follows else {
                    return Err(format!("{key}: dependency {name} requires follows"));
                };
                if name.is_empty()
                    || name.contains('/')
                    || !dep.inputs.is_empty()
                    || dep.git.is_some()
                    || dep.path.is_some()
                    || dep.url.is_some()
                {
                    return Err(format!("{key}: invalid dependency {name}"));
                }
                let resolved = self.resolve(target)?;
                if self
                    .graph
                    .external_target(&resolved)
                    .is_some_and(|(_, sub)| !sub.is_empty())
                {
                    return Err(format!(
                        "{key}: dependency {name} must follow a package input"
                    ));
                }
                edges.insert(name.clone(), resolved);
            }
            if !edges.is_empty() {
                self.graph.lock.bindings.insert(key.into(), edges.clone());
            }
            self.graph
                .requests
                .insert(key.into(), (owner.into(), request));
            self.graph.nodes.insert(
                key.into(),
                Node {
                    root: parent,
                    package: None,
                    flake: None,
                    edges,
                    originals: BTreeMap::new(),
                },
            );
            self.active.remove(key);
            self.resolved.insert(key.into(), key.into());
            return Ok(key.into());
        }
        let locators = [
            spec.follows.is_some(),
            spec.path.is_some(),
            spec.git.is_some(),
            spec.url.is_some(),
        ];
        if locators.into_iter().filter(|present| *present).count() != 1 {
            return Err(format!(
                "{key}: specify exactly one of path, git, url or follows"
            ));
        }
        let raw_git = spec.kind.as_deref() == Some("git");
        if raw_git {
            if spec.url.as_deref().is_none_or(str::is_empty) {
                return Err(format!("{key}: Git requires url"));
            }
            if spec.dir.is_some()
                || !spec.inputs.is_empty()
                || spec.trusted.is_some()
                || spec.is_flake.is_some()
            {
                return Err(format!(
                    "{key}: Git provides a source tree. Use Yax or Flake for package options"
                ));
            }
            spec.git = spec.url.take();
        }
        if spec.git.is_none()
            && (spec.rev.is_some() || spec.version.is_some() || spec.branch.is_some())
        {
            return Err(format!(
                "{key}: rev, branch and version require a Git source"
            ));
        }
        let id = if let Some(target) = &spec.follows {
            self.resolve(target)?
        } else if spec.kind.as_deref() == Some("flake") {
            if spec.url.is_none() && spec.path.is_none() {
                return Err(format!("{key}: flake input requires url or path"));
            }
            self.graph.nodes.insert(
                key.into(),
                Node {
                    root: parent,
                    package: None,
                    flake: Some(spec),
                    edges: BTreeMap::new(),
                    originals: Default::default(),
                },
            );
            key.into()
        } else {
            if !raw_git && spec.kind.as_deref().is_some_and(|k| k != "yax") {
                return Err(format!("{key}: unknown input kind"));
            }
            let mut source = if let Some(path) = &spec.path {
                let selected = absolute(&parent.join(path));
                let portable = crate::check::relative(&parent, &selected);
                self.graph.lock.locals.insert(
                    key.into(),
                    Local {
                        path: portable,
                        dir: spec.dir.clone(),
                        nar_hash: String::new(),
                    },
                );
                selected
            } else {
                let refresh = self
                    .update
                    .iter()
                    .any(|name| name == "*" || key == name || key.starts_with(&format!("{name}/")));
                let pin = if refresh {
                    None
                } else {
                    self.old.pins.get(key)
                };
                let (path, pin) = self.versions.select(&parent, &spec, key, pin)?;
                self.graph.lock.pins.insert(key.into(), pin);
                path
            };
            if let Some(dir) = &spec.dir {
                if !safe_dir(dir) {
                    return Err(format!("{key}: invalid package subdirectory {dir}"));
                }
                let selected = absolute(&source.join(dir));
                if !selected.starts_with(&source) {
                    return Err(format!("{key}: subdirectory escapes its source"));
                }
                source = selected;
            }
            if raw_git {
                // The source must be available before providers resolve. Nix
                // consumes the same pinned revision without evaluating the repo.
                let pin = &self.graph.lock.pins[key];
                let url = git::pinned_url(&parent, &pin.origin, &pin.rev)?;
                self.source(key, source, "git", url);
                key.into()
            } else {
                self.package(key, source, &spec)?
            }
        };
        self.active.remove(key);
        self.resolved.insert(key.into(), id.clone());
        Ok(id)
    }
}
impl Graph {
    fn raw_source(&self, id: &str) -> bool {
        self.releases.contains_key(id) || self.git_source(id)
    }
    fn git_source(&self, id: &str) -> bool {
        self.nodes
            .get(id)
            .and_then(|node| node.flake.as_ref())
            .is_some_and(|dep| dep.kind.as_deref() == Some("git"))
    }

    // Only the external flake itself has a Yax graph node. Keep its
    // descendant path intact for Nix, even if the owner is renamed on export.
    fn external_target<'a>(&self, id: &'a str) -> Option<(&'a str, &'a str)> {
        let mut prefix = id;
        loop {
            if let Some(node) = self.nodes.get(prefix) {
                return node.flake.as_ref().map(|_| (prefix, &id[prefix.len()..]));
            }
            prefix = prefix.rsplit_once('/')?.0;
        }
    }
    pub fn load(root: &Path, buffers: &Buffers, refresh: Option<&[String]>) -> Result<Self> {
        let root = absolute(root);
        let old = Lock::read(&root)?;
        Self::from_lock(root, buffers, refresh, &old)
    }
    fn from_lock(
        root: PathBuf,
        buffers: &Buffers,
        refresh: Option<&[String]>,
        old: &Lock,
    ) -> Result<Self> {
        let update = refresh.unwrap_or_default();
        let mut versions = Versions::default();
        let mut states = BTreeSet::new();
        loop {
            versions.requests.clear();
            let graph = Graph {
                requests: Default::default(),
                custom: Default::default(),
                releases: Default::default(),
                aliases: Default::default(),
                nodes: BTreeMap::new(),
                order: vec![],
                lock: Lock {
                    version: 1,
                    nix: old.nix.clone(),
                    ..Default::default()
                },
            };
            let mut r = Resolver {
                buffers,
                old,
                replay: refresh.is_none(),
                update,
                versions: &mut versions,
                specs: BTreeMap::new(),
                resolved: BTreeMap::new(),
                active: BTreeSet::new(),
                sources: BTreeSet::new(),
                graph,
            };
            r.package("", root.clone(), &Dependency::default())?;
            for name in update {
                if name != "*" && !r.specs.contains_key(name) && !r.resolved.contains_key(name) {
                    return Err(format!("unknown input {name}"));
                }
            }
            let mut graph = r.graph;
            graph.aliases = r.resolved;
            if !versions.unify(&graph.lock.pins)? {
                if old.version != 0 && refresh.is_none() {
                    let local_paths = |lock: &Lock| {
                        lock.locals
                            .iter()
                            .map(|(id, v)| (id.clone(), (v.path.clone(), v.dir.clone())))
                            .collect::<BTreeMap<_, _>>()
                    };
                    if graph.lock.pins != old.pins
                        || graph.lock.bindings != old.bindings
                        || local_paths(&graph.lock) != local_paths(old)
                    {
                        return Err(
                            "package inputs changed. Run yax lock to record the new graph".into(),
                        );
                    }
                }
                kinds::prepare(&mut graph, buffers, old, refresh)?;
                return Ok(graph);
            }
            if !states.insert(versions.choices.clone()) {
                return Err("dependency version constraints did not converge".into());
            }
        }
    }
    fn contexts(
        &self,
        buffers: &Buffers,
        include_root: bool,
        unchecked: &mut BTreeSet<String>,
    ) -> Result<(BTreeMap<String, Context>, BTreeMap<String, Api>)> {
        self.checked_contexts(buffers, include_root, |_, context| {
            check_package(context, buffers, &mut Project::new(buffers), unchecked)
        })
    }

    fn checked_contexts(
        &self,
        buffers: &Buffers,
        include_root: bool,
        mut check: impl FnMut(&str, &mut Context) -> Result<Api>,
    ) -> Result<(BTreeMap<String, Context>, BTreeMap<String, Api>)> {
        let mut contexts: BTreeMap<String, Context> = BTreeMap::new();
        let mut apis: BTreeMap<String, Api> = BTreeMap::new();
        let nix_lock = std::sync::Arc::new(self.lock.nix.clone());
        let lock_nodes = &nix_lock["nodes"];
        let root_inputs = &lock_nodes[nix_lock["root"].as_str().unwrap_or("root")]["inputs"];
        let nix_local_sources = std::sync::Arc::new(
            self.nodes
                .iter()
                .filter_map(|(id, n)| {
                    let dep = n.flake.as_ref()?;
                    let url = dep.path.as_deref().or(dep.url.as_deref())?;
                    if dep.path.is_none()
                        && !url.starts_with("path:")
                        && !url.starts_with('.')
                        && !url.starts_with('/')
                    {
                        return None;
                    }
                    let key = root_inputs[export::fname(id)].as_str()?;
                    Some((
                        key.to_owned(),
                        absolute(&n.root.join(url.trim_start_matches("path:"))),
                    ))
                })
                .collect::<BTreeMap<_, _>>(),
        );
        for id in &self.order {
            let node = &self.nodes[id];
            let mut context = Context {
                nix_lock: nix_lock.clone(),
                nix_local_sources: nix_local_sources.clone(),
                nix_inputs: node
                    .edges
                    .iter()
                    .filter(|(_, target)| self.external_target(target).is_some())
                    .map(|(name, _)| (name.clone(), export::fname(&edge(id, name))))
                    .collect(),
                root: Some(node.root.clone()),
                package_name: node.package.as_ref().and_then(|m| m.package.name.clone()),
                instance: id.clone(),
                package_roots: self
                    .nodes
                    .iter()
                    .filter(|(_, n)| n.package.is_some())
                    .map(|(id, n)| (id.clone(), n.root.clone()))
                    .collect(),
                option_types: node
                    .package
                    .as_ref()
                    .unwrap()
                    .package
                    .option_types
                    .as_ref()
                    .map(|p| {
                        let path = absolute(&node.root.join(p));
                        if !path.starts_with(&node.root) || !path.is_file() {
                            return Err(format!(
                                "optionTypes must name a file inside the package: {}",
                                path.display()
                            ));
                        }
                        Ok(path.strip_prefix(&node.root).unwrap().to_owned())
                    })
                    .transpose()?,
                ..Default::default()
            };
            for (name, original) in &node.originals {
                context
                    .originals
                    .insert(name.clone(), apis[original].clone());
            }
            for (name, child) in &node.edges {
                if let Some(root) = context.package_roots.get(child) {
                    context.input_roots.insert(name.clone(), root.clone());
                    if let Some(provider) = contexts.get(child) {
                        context
                            .providers
                            .insert(child.clone(), std::sync::Arc::new(provider.clone()));
                        context.namespaces.extend(
                            provider
                                .namespaces
                                .iter()
                                .filter(|n| n[0] == "pkg")
                                .map(|n| {
                                    ["input".into(), name.clone()]
                                        .into_iter()
                                        .chain(n[1..].iter().cloned())
                                        .collect()
                                }),
                        );
                        for (qualified, site) in &provider.config_exports {
                            if qualified[0] == "pkg" {
                                let key = ["input".into(), name.clone()]
                                    .into_iter()
                                    .chain(qualified[1..].iter().cloned())
                                    .collect();
                                context.config_exports.insert(key, site.clone());
                            }
                        }
                    }
                }
                let api = if let Some(public) = apis.get(child) {
                    public.clone()
                } else {
                    let mut api = Api {
                        version: 1,
                        modules: BTreeMap::new(),
                        outputs: self
                            .custom
                            .get(child)
                            .map_or(Type::Dyn, |b| b.output.clone()),
                        requires: Default::default(),
                    };
                    if self.raw_source(child) {
                        let mut fields = vec!["outPath", "narHash"];
                        if self.git_source(child) {
                            fields.extend(["rev", "shortRev"]);
                        }
                        api.outputs = Type::Record(
                            fields
                                .into_iter()
                                .map(|name| (name.to_owned(), Type::String))
                                .collect(),
                        );
                    }
                    if let Some(decl) = self
                        .nodes
                        .get(child)
                        .and_then(|n| n.flake.as_ref())
                        .and_then(|s| s.trusted.as_ref())
                    {
                        let path = modules::source_path(
                            &node.root.join("package.yax"),
                            decl,
                            Some(&node.root),
                            &(0..0),
                        )
                        .map_err(|e| e.message)?;
                        if path.extension().is_some_and(|s| s == "yax") {
                            let f = parser::parse(
                                &modules::source(buffers, &path).map_err(|e| e.message)?,
                            )
                            .map_err(|e| e.message)?;
                            let types =
                                check::declared_types(&f, &path, &context, Default::default())
                                    .map_err(|e| e.message)?;
                            api.outputs = types
                                .get("Outputs")
                                .cloned()
                                .ok_or("trusted declaration requires an Outputs type")?;
                            api.modules.insert(
                                String::new(),
                                types
                                    .into_iter()
                                    .filter(|(n, _)| f.public.contains(n))
                                    .collect(),
                            );
                        } else {
                            let defs =
                                fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                            api = serde_json::from_slice(&defs)
                                .map_err(|e| format!("invalid trusted interface: {e}"))?;
                            if api.version != 1 {
                                return Err("unsupported trusted interface version".into());
                            }
                            api.scope_serialized_enums(child);
                        }
                    }
                    api
                };
                context.inputs.insert(name.clone(), api);
            }
            context.index(buffers).map_err(|e| e.message)?;
            if !id.is_empty() || include_root {
                let metadata = &node.package.as_ref().unwrap().package;
                let name = metadata.name.as_deref().unwrap_or(if id.is_empty() {
                    "package.yax"
                } else {
                    id.as_str()
                });
                crate::status::line("Checking", name);
                let mut api = check(id, &mut context).map_err(|e| {
                    if id.is_empty() {
                        e
                    } else {
                        format!("input {id}: {e}")
                    }
                })?;
                if !id.is_empty()
                    && let Type::Record(fields) = &mut api.outputs
                {
                    let outputs = Type::Record(fields.clone());
                    let mut inputs = context.input_types();
                    inputs.remove("self");
                    let mut source = BTreeMap::from([("outPath".into(), Type::Path)]);
                    if self.lock.pins.contains_key(id) {
                        for name in ["rev", "shortRev"] {
                            source.insert(name.into(), Type::String);
                            fields.entry(name.into()).or_insert(Type::String);
                        }
                    }
                    fields.insert("outPath".into(), Type::Path);
                    fields.insert("sourceInfo".into(), Type::Record(source));
                    fields.insert("_type".into(), Type::String);
                    fields.insert("inputs".into(), Type::Record(inputs));
                    fields.insert("outputs".into(), outputs);
                }
                apis.insert(id.clone(), api);
            }
            contexts.insert(id.clone(), context);
        }
        Ok((contexts, apis))
    }
    pub fn context(&self, buffers: &Buffers, owner: &Path) -> Result<Context> {
        let contexts = self.contexts(buffers, false, &mut BTreeSet::new())?.0;
        let mut selected = contexts
            .values()
            .filter(|ctx| ctx.root.as_deref() == Some(owner));
        let first = selected
            .next()
            .ok_or_else(|| format!("{} is outside the dependency graph", owner.display()))?;
        if selected.any(|ctx| ctx.inputs != first.inputs) {
            return Err(format!(
                "multiple input bindings for {} in this workspace",
                owner.display()
            ));
        }
        Ok(first.clone())
    }
}
fn check_package(
    ctx: &Context,
    buffers: &Buffers,
    project: &mut Project<'_>,
    unchecked: &mut BTreeSet<String>,
) -> Result<Api> {
    project.context = ctx.clone();
    let mut modules = ctx
        .public_modules
        .iter()
        .map(|name| (name.clone(), check::Types::new()))
        .collect::<BTreeMap<_, _>>();
    let mut cached = BTreeMap::new();
    let entry = ctx.root.as_ref().unwrap().join("package.yax");
    // Check reachable modules with their evaluator before standalone exports.
    for path in std::iter::once(&entry).chain(ctx.files.iter().filter(|p| **p != entry)) {
        project
            .load(path, &path.with_extension("nix"))
            .map_err(|d| d.render())?;
    }
    unchecked.extend(project.unchecked.iter().cloned());
    for (qualified, site) in &ctx.exports {
        let path = &site.path;
        if !cached.contains_key(path) {
            let src = modules::source(buffers, path).map_err(|e| e.message)?;
            let f = parser::parse_at(&src, path).map_err(|e| e.message)?;
            let imports = ctx
                .imported(&f, path, buffers, &mut BTreeSet::new())
                .map_err(|e| e.message)?;
            let types = check::declared_types(&f, path, ctx, imports).map_err(|e| e.message)?;
            cached.insert(path, types);
        }
        let (name, namespace) = qualified.split_last().unwrap();
        modules
            .entry(namespace.join("::"))
            .or_default()
            .insert(name.clone(), cached[path][name].clone());
    }
    let ty = &project.files[&ctx.root.as_ref().unwrap().join("package.yax")].ty;
    if let Type::Record(r) = ty
        && let Some(Type::Function(domain, result)) = r.get("outputs")
    {
        let supplied = Type::Record(ctx.input_types());
        if !check::accepts(domain, &supplied) {
            return Err(format!(
                "outputs expects {domain}, but the package supplies {supplied}"
            ));
        }
        match check::shape(result).as_ref() {
            Type::Record(fields) if fields.contains_key("yaxTypeSignatures") => {
                return Err("yaxTypeSignatures is reserved for the generated interface".into());
            }
            Type::Record(_) | Type::Dyn => {}
            ty => {
                return Err(format!(
                    "package outputs must return an attribute set, found {ty}"
                ));
            }
        }
        let mut requires = BTreeMap::new();
        let path = ctx.root.as_ref().unwrap().join("package.yax");
        let entry = parser::parse(&modules::source(buffers, &path).map_err(|e| e.message)?)
            .map_err(|e| e.message)?;
        for (name, api) in &ctx.inputs {
            let original = ctx.originals.get(name).unwrap_or(api);
            requires.extend(contracts::required(&entry, name, original, api)?);
        }
        for path in project.files.keys() {
            let file = parser::parse_at(
                &modules::source(buffers, path).map_err(|e| e.message)?,
                path,
            )
            .map_err(|e| e.message)?;
            for (name, api) in &ctx.inputs {
                let original = ctx.originals.get(name).unwrap_or(api);
                requires.extend(contracts::lexical_required(&file, name, original, api)?);
            }
            for item in file
                .imports
                .iter()
                .filter(|i| i.path[0] == "input" && i.path[1] != "std")
            {
                let name = &item.path[1];
                let api = &ctx.inputs[name];
                let original = ctx.originals.get(name).unwrap_or(api);
                let module = item.path[2..].join("::");
                for key in &item.names {
                    let qualified = format!("{}::{}", item.path.join("::"), key.name);
                    let want = original
                        .modules
                        .get(&module)
                        .and_then(|ts| ts.get(&key.name))
                        .ok_or_else(|| format!("original input lacks {qualified}"))?;
                    let got = &api.modules[&module][&key.name];
                    if !check::satisfies(want, got) || !check::satisfies(got, want) {
                        return Err(format!(
                            "incompatible replacement for type {qualified}: requires {want}, found {got}"
                        ));
                    }
                    requires.insert(qualified, want.clone());
                }
            }
        }
        Ok(Api {
            version: 1,
            modules,
            outputs: *result.clone(),
            requires,
        })
    } else {
        Err("package.yax requires an outputs function".into())
    }
}

pub fn check(root: &Path, buffers: &Buffers, unchecked: &mut BTreeSet<String>) -> Result<Type> {
    let g = Graph::load(root, buffers, None)?;
    Ok(g.contexts(buffers, true, unchecked)?
        .1
        .remove("")
        .unwrap()
        .outputs)
}
