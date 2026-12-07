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
fn encoded(id: &str) -> String {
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

struct Prepared {
    _scratch: Scratch,
    tree: PathBuf,
    lock: Lock,
    publish: bool,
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
fn stage(root: &Path, update: Option<&[String]>) -> Result<Prepared> {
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
    let mut values = String::new();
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
    for id in graph.order.iter().filter(|id| reachable.contains(*id)) {
        let n = &graph.nodes[id];
        let dir = encoded(id);
        let dest = vendor.join(&dir);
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
        let me = if id.is_empty() {
            "external.self".into()
        } else {
            format!("({dir} // {{outPath=./yax-packages/{dir};}})")
        };
        let mut args = format!("self = {me}; ");
        for (name, child) in &n.edges {
            let provider = if let Some(path) = nix_target(&graph, child) {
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
                let v = encoded(child);
                format!("({v} // {{outPath=./yax-packages/{v};}})")
            };
            args.push_str(&format!("{} = {provider}; ", quote(name)));
        }
        let owner = quote(id);
        input_scopes.push_str(&format!("{owner} = {{ {args} }}; "));
        values.push_str(&format!(
            "  {dir} = (yaxOwnedImport ./yax-packages/{dir}/package.nix).outputs yaxPackageInputs.{owner};\n"
        ));
    }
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
                format!(
                    "path:./yax-packages/{}/{}",
                    encoded(owner),
                    relative.display()
                )
            } else {
                let dir = encoded(id);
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
    wrapper.push_str(&format!("outputs = external: let\n  yaxPackageInputs = {{ {input_scopes} }};\n  yaxOwnedImport = builtins.scopedImport {{ inherit yaxPackageInputs yaxOwnedImport; }};\n{values}in root // {{ yaxTypeSignatures = builtins.fromJSON (builtins.readFile ./yax-interface.json); }};\n}}\n"));
    fs::write(tree.join("flake.nix"), wrapper).map_err(ioerr)?;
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
    // Evaluate option schemas against the revisions that will actually be exported.
    // Lock discovery only needs the flake input declarations and the source trees.
    let (contexts, apis) = graph.contexts(&buffers, true, &mut BTreeSet::new())?;
    fs::write(tree.join("yax-interface.json"), json(&apis[""])?).map_err(ioerr)?;
    let mut staged: std::collections::BTreeMap<String, std::sync::Arc<Context>> =
        std::collections::BTreeMap::new();
    for id in graph.order.iter().filter(|id| reachable.contains(*id)) {
        let dest = vendor.join(encoded(id));
        let n = &graph.nodes[id];
        let sources = snapshots.remove(id).unwrap();
        let mut project = Project::in_snapshot(&buffers, &dest);
        project.context = contexts[id].clone();
        project.context.root = Some(dest.clone());
        for (owner, path) in &mut project.context.package_roots {
            *path = vendor.join(encoded(owner));
        }
        for (child, provider) in &mut project.context.providers {
            *provider = staged[child].clone();
        }
        for (name, child) in &n.edges {
            if let Some(root) = project.context.package_roots.get(child) {
                project
                    .context
                    .input_roots
                    .insert(name.clone(), root.clone());
            }
        }
        project.context.index(&buffers).map_err(|e| e.message)?;
        staged.insert(id.clone(), std::sync::Arc::new(project.context.clone()));
        let staged_api = check_package(&staged[id], &buffers, &mut project, &mut BTreeSet::new())?;
        if staged_api != apis[id] {
            return Err(format!(
                "public interface of {} changed during preparation",
                n.root.display()
            ));
        }
        for source in sources {
            if modules::package_root(&source) == Some(dest.as_path()) {
                project
                    .load(&source, &source.with_extension("nix"))
                    .map_err(|d| {
                        d.render()
                            .replace(&*dest.to_string_lossy(), &n.root.to_string_lossy())
                    })?;
            }
        }
        crate::write_artifacts(&project, false)?;
    }
    for (alias, local) in &mut graph.lock.locals {
        if local.nar_hash.is_empty() {
            let temp = scratch.0.join(format!("contract-{}", encoded(alias)));
            snapshot(
                &graph.nodes[&graph.aliases[alias]].root,
                &temp,
                &scratch.0,
                true,
            )
            .map_err(ioerr)?;
            local.nar_hash = cmd(nix().args(["hash", "path"]).arg(temp))?;
        }
    }
    let publish = graph.nodes[""].package.as_ref().unwrap().export.flake;
    Ok(Prepared {
        _scratch: scratch,
        tree,
        lock: graph.lock,
        publish,
    })
}

pub fn update(root: &Path, refresh: &[String]) -> Result<()> {
    let root = absolute(root);
    let directory = File::open(&root).map_err(ioerr)?;
    directory.lock().map_err(ioerr)?;
    let prepared = stage(&root, Some(refresh))?;
    crate::replace(&root.join("yax.lock"), &json(&prepared.lock)?).map_err(ioerr)
}
pub fn reference(root: &Path) -> Result<String> {
    let prepared = stage(&absolute(root), None)?;
    let path = cmd(nix()
        .args(["store", "add-path", "--name", "source"])
        .arg(&prepared.tree))?;
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cache")))
        .ok_or("missing cache directory")?
        .join("yax/packages");
    fs::create_dir_all(&cache).map_err(ioerr)?;
    let link = cache.join(Path::new(&path).file_name().ok_or("invalid store path")?);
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
    let prepared = stage(&root, None)?;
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
