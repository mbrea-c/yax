use super::*;
use crate::{
    check::quote,
    prepare::{Scratch, snapshot},
    project::HEADER,
};
use std::{fs::File, io, os::unix::fs::symlink};
const OWNED: &str = ".generated-by-yax";
fn ioerr(e: io::Error) -> String {
    e.to_string()
}
pub(super) fn encoded(id: &str) -> String {
    if id.is_empty() {
        return "root".into();
    }
    format!(
        "p{}",
        id.bytes().map(|b| format!("{b:02x}")).collect::<String>()
    )
}
pub(super) fn fname(id: &str) -> String {
    if !id.contains('/') && !id.starts_with("yax-") {
        id.into()
    } else {
        format!("yax-{}", encoded(id))
    }
}
fn json(data: &impl Serialize) -> Result<String> {
    serde_json::to_string_pretty(data)
        .map(|s| s + "\n")
        .map_err(|e| e.to_string())
}
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(from)?.file_type();
    if kind.is_symlink() {
        symlink(fs::read_link(from)?, to)
    } else if kind.is_dir() {
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy(&entry.path(), &to.join(entry.file_name()))?
        }
        Ok(())
    } else {
        fs::copy(from, to).map(|_| ())
    }
}

struct Stage {
    scratch: Scratch,
    tree: PathBuf,
    graph: Graph,
    sources: BTreeMap<String, Vec<PathBuf>>,
    origins: BTreeMap<String, PathBuf>,
}

struct Prepared {
    _scratch: Scratch,
    tree: PathBuf,
    lock: Lock,
    publish: bool,
    outputs: Type,
}
fn nix_target(graph: &Graph, id: &str) -> Option<String> {
    let (owner, suffix) = graph.external_target(id)?;
    Some(format!("{}{suffix}", fname(owner)))
}

fn followed_path(graph: &Graph, owner: &str, target: &str) -> Result<String> {
    // Preserve a declared external alias, and translate only the package-owned
    // prefix when the rest of the path belongs to Nix.
    let mut prefix = target;
    loop {
        if let Some(id) = graph.aliases.get(prefix)
            && let Some(canonical) = nix_target(graph, id)
        {
            let (parent, name) = prefix.rsplit_once('/').unwrap_or(("", prefix));
            let declared = graph
                .nodes
                .get(parent)
                .is_some_and(|n| n.edges.contains_key(name));
            let path = if declared { fname(prefix) } else { canonical };
            return Ok(format!("{path}{}", &target[prefix.len()..]));
        }
        let Some((parent, _)) = prefix.rsplit_once('/') else {
            break;
        };
        prefix = parent;
    }
    Err(format!("{owner}: unknown external flake input {target}"))
}

fn overrides(
    code: &mut String,
    graph: &Graph,
    owner: &str,
    prefix: &str,
    inputs: &BTreeMap<String, Dependency>,
) -> Result<()> {
    for (name, dep) in inputs {
        let key = format!("{prefix}.inputs.{}", quote(name));
        if let Some(target) = &dep.follows {
            let path = followed_path(graph, owner, target)?;
            code.push_str(&format!("{key}.follows = {};\n", quote(&path)));
        } else if let Some(url) = &dep.url {
            code.push_str(&format!("{key}.url = {};\n", quote(url)));
        }
        if let Some(is_flake) = dep.is_flake {
            code.push_str(&format!("{key}.flake = {is_flake};\n"));
        }
        overrides(code, graph, owner, &key, &dep.inputs)?;
    }
    Ok(())
}
fn snapshot_package(root: &Path, update: Option<&[String]>) -> Result<Stage> {
    crate::status::line("Preparing", root.display());
    let buffers = Buffers::new();
    let mut graph = Graph::load(root, &buffers, update)?;
    let refresh = update.unwrap_or_default();
    let existing_nix = graph.lock.nix.clone();
    let scratch = Scratch::new(&std::env::temp_dir()).map_err(ioerr)?;
    let tree = scratch.0.join("release");
    let vendor = tree.join("yax-packages");
    fs::create_dir_all(&vendor).map_err(ioerr)?;
    fs::write(vendor.join(OWNED), "1\n").map_err(ioerr)?;
    let mut wrapper = format!("{HEADER}{{\n");
    let mut values = format!("  yaxFlakeInput = {};\n", include_str!("flake-input.nix"));
    let mut input_scopes = String::new();
    let mut reachable = BTreeSet::new();
    let mut todo = vec![String::new()];
    while let Some(id) = todo.pop() {
        if reachable.insert(id.clone()) {
            todo.extend(graph.nodes[&id].edges.values().map(|child| {
                graph
                    .external_target(child)
                    .map_or(child.as_str(), |(owner, _)| owner)
                    .to_owned()
            }));
        }
    }
    let mut snapshots = BTreeMap::new();
    let contracts = scratch.0.join("contracts");
    fs::create_dir(&contracts).map_err(ioerr)?;
    let mut roots = BTreeMap::new();
    for id in &graph.order {
        let n = &graph.nodes[id];
        let dir = encoded(id);
        let dest = if reachable.contains(id) {
            vendor.join(&dir)
        } else {
            contracts.join(&dir)
        };
        roots.insert(id.clone(), dest.clone());
        let sources = snapshot(&n.root, &dest, &scratch.0, true).map_err(ioerr)?;
        if graph
            .lock
            .locals
            .keys()
            .any(|edge| graph.aliases[edge] == *id)
        {
            let hash = cmd(nix().args(["hash", "path"]).arg(&dest))?;
            for (edge, local) in &mut graph.lock.locals {
                if graph.aliases[edge] == *id {
                    local.nar_hash = hash.clone();
                }
            }
        }
        snapshots.insert(id.clone(), sources);
        if !reachable.contains(id) {
            continue;
        }
        let mut args = String::new();
        for (name, child) in &n.edges {
            let provider = if graph.requests.contains_key(child) {
                format!("yaxTyped.{}", quote(child))
            } else if let Some(path) = nix_target(&graph, child) {
                let name = fname(&edge(id, name));
                if name != path {
                    wrapper.push_str(&format!(
                        "inputs.{}.follows = {};\n",
                        quote(&name),
                        quote(&path)
                    ));
                }
                format!("external.{}", quote(&name))
            } else {
                encoded(child)
            };
            args.push_str(&format!("{} = {provider}; ", quote(name)));
        }
        let owner = quote(id);
        let inputs = format!("{dir}Inputs");
        let outputs = format!(
            "(yaxOwnedImport ./yax-packages/{dir}/package.nix).outputs yaxPackageInputs.{owner}"
        );
        values.push_str(&format!("  {inputs} = {{ {args} }};\n"));
        let me = if id.is_empty() {
            values.push_str(&format!("  root = {outputs};\n"));
            format!("external.self // {{ inputs = {inputs}; }}")
        } else {
            let rev = graph
                .lock
                .pins
                .get(id)
                .map_or_else(|| "null".into(), |pin| quote(&pin.rev));
            values.push_str(&format!(
                "  {dir} = yaxFlakeInput ./yax-packages/{dir} {inputs} {rev} ({outputs});\n"
            ));
            dir
        };
        input_scopes.push_str(&format!("{owner} = {inputs} // {{ self = {me}; }}; "));
    }
    let mut flake_roots = BTreeMap::new();
    for (id, n) in graph.nodes.iter().filter(|(id, _)| reachable.contains(*id)) {
        let Some(dep) = &n.flake else { continue };
        let key = format!("inputs.{}", quote(&fname(id)));
        let url = dep
            .url
            .as_deref()
            .or(dep.path.as_deref())
            .ok_or("flake URL missing")?;
        let local = dep.path.is_some()
            || url.starts_with("path:")
            || url.starts_with('.')
            || url.starts_with('/');
        let url = if local {
            let from = absolute(&n.root.join(url.strip_prefix("path:").unwrap_or(url)));
            let inside = graph
                .order
                .iter()
                .filter(|id| reachable.contains(*id))
                .filter_map(|id| {
                    from.strip_prefix(&graph.nodes[id].root)
                        .ok()
                        .map(|p| (id, p))
                })
                .min_by_key(|(_, p)| p.components().count());
            if let Some((owner, relative)) = inside
                && (dep.is_flake == Some(false)
                    || vendor
                        .join(encoded(owner))
                        .join(relative)
                        .join("flake.nix")
                        .is_file())
            {
                flake_roots.insert(id.clone(), vendor.join(encoded(owner)).join(relative));
                format!(
                    "path:./yax-packages/{}/{}",
                    encoded(owner),
                    relative.display()
                )
            } else {
                let dir = encoded(id);
                flake_roots.insert(id.clone(), vendor.join(&dir));
                snapshot(&from, &vendor.join(&dir), &scratch.0, false).map_err(ioerr)?;
                format!("path:./yax-packages/{dir}")
            }
        } else {
            url.to_owned()
        };
        wrapper.push_str(&format!("{key}.url = {};\n", quote(&url)));
        if let Some(is_flake) = dep.is_flake {
            wrapper.push_str(&format!("{key}.flake = {is_flake};\n"));
        }
        overrides(&mut wrapper, &graph, id, &key, &dep.inputs)?;
    }
    let emit = |typed: &str| {
        format!(
            "{wrapper}outputs = external: let\n  yaxTyped = {{ {typed} }};\n  yaxPackageInputs = {{ {input_scopes} }};\n  yaxOwnedImport = builtins.scopedImport {{ inherit yaxPackageInputs yaxOwnedImport; }};\n{values}in root // {{ yaxTypeSignatures = builtins.fromJSON (builtins.readFile ./yax-interface.json); }};\n}}\n"
        )
    };
    fs::write(tree.join("flake.nix"), emit("")).map_err(ioerr)?;
    let lockfile = tree.join("flake.lock");
    if !graph.lock.nix.is_null() {
        fs::write(&lockfile, json(&graph.lock.nix)?).map_err(ioerr)?;
    }
    let flake = format!("path:{}", tree.display());
    let changed: BTreeSet<_> = graph
        .aliases
        .iter()
        .filter_map(|(alias, id)| {
            let (owner, suffix) = graph.external_target(id)?;
            // Updating an entire package refreshes its flake inputs using
            // their upstream locks. Unlock a descendant only by explicit name.
            let requested = refresh.iter().any(|name| {
                name == alias
                    || (suffix.is_empty()
                        && (name == "*" || alias.starts_with(&format!("{name}/"))))
            });
            (reachable.contains(owner) && requested).then(|| format!("{}{suffix}", fname(owner)))
        })
        .collect();
    if !changed.is_empty() && lockfile.exists() {
        cmd(nix()
            .args(["flake", "update", "--flake", &flake])
            .args(&changed))?;
    } else {
        cmd(nix().args(["flake", "lock", &flake]))?;
    }
    graph.lock.nix = if lockfile.exists() {
        serde_json::from_slice(&fs::read(lockfile).map_err(ioerr)?).map_err(|e| e.to_string())?
    } else {
        Value::Null
    };
    if update.is_none() && root.join("yax.lock").exists() && existing_nix != graph.lock.nix {
        return Err("Nix flake inputs changed. Run yax lock to record their pins".into());
    }
    if update.is_some() {
        kinds::prepare(&mut graph, &buffers, &Lock::read(root)?, update)?;
    }
    if !graph.custom.is_empty() {
        let mut typed = String::new();
        for (id, binding) in &graph.custom {
            typed.push_str(&format!("  {} = {};\n", quote(id), binding.expression));
        }
        fs::write(tree.join("flake.nix"), emit(&typed)).map_err(ioerr)?;
    }
    // The provider inspected the prefetched tree. Nix must build from that
    // exact tree, including when an existing flake lock is reused.
    for id in reachable.iter().filter(|id| graph.raw_source(id)) {
        let node = graph
            .lock
            .nix_input(id)
            .ok_or_else(|| format!("{id}: missing source input in the Nix lock"))?;
        let pin = &graph.lock.pins[id];
        if node["flake"] != false
            || node["locked"]["rev"] != pin.rev
            || node["locked"]["narHash"] != pin.nar_hash
        {
            return Err(format!("{id}: Git source and Nix lock disagree"));
        }
    }
    // Resolve contracts and compile against exactly the sources being released.
    // Overridden native providers are checked too, but only their interfaces
    // are needed. Their sources live outside the exported tree.
    let mut origins = BTreeMap::new();
    for (id, dest) in roots {
        let node = graph.nodes.get_mut(&id).unwrap();
        let original = std::mem::replace(&mut node.root, dest);
        if let Some(adapter) = &mut node.package.as_mut().unwrap().package.option_types
            && let Ok(relative) = Path::new(adapter).strip_prefix(&original)
        {
            *adapter = relative.to_string_lossy().into_owned();
        }
        origins.insert(id, original);
    }
    for node in graph.nodes.values_mut() {
        if let Some(trusted) = node.flake.as_mut().and_then(|dep| dep.trusted.as_mut())
            && let Ok(relative) = Path::new(trusted).strip_prefix(&node.root)
        {
            *trusted = relative.to_string_lossy().into_owned();
        }
    }
    for (id, dest) in flake_roots {
        let node = graph.nodes.get_mut(&id).unwrap();
        node.root = dest;
        node.flake.as_mut().unwrap().path = Some(".".into());
    }
    for scope in graph.lock.scopes.values() {
        scope.verify_snapshot(&graph)?;
    }
    Ok(Stage {
        scratch,
        tree,
        graph,
        sources: snapshots,
        origins,
    })
}

impl Stage {
    fn compile(self) -> Result<(Prepared, bool)> {
        let Self {
            scratch,
            tree,
            graph,
            sources,
            origins,
        } = self;
        let buffers = Buffers::new();
        let mut reusable = true;
        let (_, mut apis) = graph
            .checked_contexts(&buffers, true, |id, context| {
                let root = &graph.nodes[id].root;
                let mut project = Project::in_snapshot(&buffers, root);
                let api = check_package(context, &buffers, &mut project, &mut BTreeSet::new())?;
                if root.starts_with(&tree) {
                    for path in &sources[id] {
                        if modules::package_root(path) == Some(root.as_path()) {
                            project
                                .load(path, &path.with_extension("nix"))
                                .map_err(|d| d.render())?;
                        }
                    }
                    crate::write_artifacts(&project, false)?;
                }
                reusable &= project.cacheable_preparation.get();
                Ok(api)
            })
            .map_err(|mut error| {
                for (id, original) in &origins {
                    error = error.replace(
                        graph.nodes[id].root.to_string_lossy().as_ref(),
                        &original.to_string_lossy(),
                    );
                }
                error
            })?;
        fs::write(tree.join("yax-interface.json"), json(&apis[""])?).map_err(ioerr)?;
        let publish = graph.nodes[""].package.as_ref().unwrap().export.flake;
        Ok((
            Prepared {
                _scratch: scratch,
                tree,
                lock: graph.lock,
                publish,
                outputs: apis.remove("").unwrap().outputs,
            },
            reusable,
        ))
    }

    fn cache_key(&self) -> Result<String> {
        let mut h = blake3::Hasher::new();
        crate::project::nix_environment(&mut h);
        for hash in [
            cmd(nix().args(["hash", "path"]).arg(&self.tree))?,
            cmd(nix()
                .args(["hash", "path"])
                .arg(self.scratch.0.join("contracts")))?,
            cmd(nix()
                .args(["hash", "file"])
                .arg(std::env::current_exe().map_err(ioerr)?))?,
        ] {
            h.update(hash.as_bytes());
        }
        // Manifest expressions can compute metadata, including trusted input
        // declarations. Include the resolved values even on a source-tree hit.
        for id in &self.graph.order {
            let node = &self.graph.nodes[id];
            h.update(json(&(id, &node.package, &node.edges, &node.originals))?.as_bytes());
        }
        Ok(h.finalize().to_hex().to_string())
    }
}

// Keep the checked type and any dynamic output names tied to the same
// snapshot. The temporary flake is discarded after inspection.
pub(super) fn inspect_outputs(root: &Path) -> Result<Value> {
    let (prepared, _) = snapshot_package(&absolute(root), None)?.compile()?;
    super::inspect::output_types(&prepared.outputs, &prepared.tree)
}

pub fn update(root: &Path, refresh: &[String]) -> Result<()> {
    let root = absolute(root);
    let directory = File::open(&root).map_err(ioerr)?;
    directory.lock().map_err(ioerr)?;
    // Compare under the same directory lock as the write. An empty refresh is yax lock.
    let previous = if refresh.is_empty() {
        None
    } else {
        Some(Lock::read(&root)?)
    };
    let (prepared, _) = snapshot_package(&root, Some(refresh))?.compile()?;
    crate::replace(&root.join("yax.lock"), &json(&prepared.lock)?).map_err(ioerr)?;
    if let Some(previous) = previous {
        prepared.lock.report_updates(&previous);
    }
    Ok(())
}
pub fn reference(root: &Path) -> Result<String> {
    let stage = snapshot_package(&absolute(root), None)?;
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cache")))
        .ok_or("missing cache directory")?
        .join("yax/packages");
    fs::create_dir_all(&cache).map_err(ioerr)?;
    let key = stage.cache_key()?;
    let entry = cache.join(&key);
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.join(format!("{key}.lock")))
        .map_err(ioerr)?;
    lock.lock().map_err(ioerr)?;
    if let Ok(target) = fs::read_link(&entry)
        && cmd(nix().arg("path-info").arg(&target)).is_ok()
    {
        crate::status::line("Fresh", root.display());
        return Ok(format!("path:{}", target.display()));
    }
    let (prepared, reusable) = stage.compile()?;
    let path = cmd(nix()
        .args(["store", "add-path", "--name", "source"])
        .arg(&prepared.tree))?;
    let link = if reusable {
        entry
    } else {
        cache.join(Path::new(&path).file_name().ok_or("invalid store path")?)
    };
    cmd(Command::new("nix-store")
        .arg("--add-root")
        .arg(link)
        .arg("--realise")
        .arg(&path))?;
    Ok(format!("path:{path}"))
}
pub fn publish(root: &Path, dest: &Path, verify: bool, explicit: bool) -> Result<()> {
    let root = absolute(root);
    let dest = absolute(dest);
    let (prepared, _) = snapshot_package(&root, None)?.compile()?;
    if !verify {
        fs::create_dir_all(&dest).map_err(ioerr)?;
    }
    let dir = File::open(&dest).map_err(ioerr)?;
    dir.lock().map_err(ioerr)?;
    if !explicit && !prepared.publish {
        return Err("set export.flake: true to publish with compile, or use yax export".into());
    }
    let parts = [
        "yax-packages",
        "yax-interface.json",
        "flake.nix",
        "flake.lock",
    ];
    let mut changed = Vec::new();
    for part in parts {
        let src = prepared.tree.join(part);
        let to = dest.join(part);
        if !src.exists() && !to.exists() {
            continue;
        }
        let equal = if src.exists() && to.exists() {
            if part == "yax-packages" {
                cmd(nix().args(["hash", "path"]).arg(&src))?
                    == cmd(nix().args(["hash", "path"]).arg(&to))?
            } else {
                fs::read(&src).map_err(ioerr)? == fs::read(&to).map_err(ioerr)?
            }
        } else {
            false
        };
        if equal {
            continue;
        }
        if verify {
            return Err(format!("stale or missing {}", to.display()));
        }
        if to.exists() {
            let owned = match part {
                "yax-packages" => to.join(OWNED).is_file(),
                "flake.nix" => fs::read_to_string(&to).map_err(ioerr)?.starts_with(HEADER),
                _ => {
                    fs::read_to_string(dest.join("flake.nix")).is_ok_and(|s| s.starts_with(HEADER))
                }
            };
            if !owned {
                return Err(format!("{} is hand-written", to.display()));
            }
        }
        changed.push(part);
    }
    if changed.is_empty() {
        return Ok(());
    }
    let scratch = Scratch::new(&dest).map_err(ioerr)?;
    for part in &changed {
        let src = prepared.tree.join(part);
        if src.exists() {
            copy(&src, &scratch.0.join(part)).map_err(ioerr)?;
        }
    }
    let mut installed = Vec::new();
    for part in changed {
        let to = dest.join(part);
        let backup = scratch.0.join(format!("old-{part}"));
        let staging = scratch.0.join(part);
        let install = (|| -> io::Result<()> {
            if to.exists() {
                fs::rename(&to, &backup)?;
            }
            if staging.exists() {
                fs::rename(staging, &to)?;
            }
            Ok(())
        })();
        if let Err(e) = install {
            if backup.exists() {
                fs::rename(backup, &to).map_err(ioerr)?;
            }
            for previous in installed.into_iter().rev() {
                let path = dest.join(previous);
                if path.exists() {
                    fs::rename(&path, scratch.0.join(previous)).map_err(ioerr)?;
                }
                let old = scratch.0.join(format!("old-{previous}"));
                if old.exists() {
                    fs::rename(old, path).map_err(ioerr)?;
                }
            }
            return Err(e.to_string());
        }
        installed.push(part);
    }
    Ok(())
}
