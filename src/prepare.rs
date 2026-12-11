use crate::project::{Buffers, Project, absolute};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

fn output(cmd: &mut Command) -> io::Result<Vec<u8>> {
    let result = cmd
        .output()
        .map_err(|e| io::Error::other(format!("{}: {e}", cmd.get_program().to_string_lossy())))?;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "{}: {}",
            cmd.get_program().to_string_lossy(),
            String::from_utf8_lossy(&result.stderr).trim()
        )));
    }
    Ok(result.stdout)
}

fn line(cmd: &mut Command) -> io::Result<String> {
    String::from_utf8(output(cmd)?)
        .map(|s| s.trim_end().to_owned())
        .map_err(io::Error::other)
}

fn nix() -> Command {
    let mut cmd = Command::new("nix");
    cmd.args(["--extra-experimental-features", "nix-command flakes"]);
    cmd
}

pub(crate) struct Scratch(pub PathBuf);
impl Scratch {
    pub(crate) fn new(cache: &Path) -> io::Result<Self> {
        let cache = cache.canonicalize()?;
        for n in 0u64.. {
            let path = cache.join(format!(".prepare-{}-{n}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        unreachable!()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn source_files(root: &Path, scratch: &Path) -> io::Result<BTreeSet<PathBuf>> {
    let mut git = Command::new("git");
    git.current_dir(root);
    let in_worktree = git.args(["rev-parse", "--is-inside-work-tree"]).output()?;
    let mut git = Command::new("git");
    git.current_dir(root);
    if !in_worktree.status.success() || in_worktree.stdout != b"true\n" {
        // Use the same ignore rules for an unpacked directory without initializing it.
        let db = scratch.join("git");
        output(
            Command::new("git")
                .args(["init", "--bare", "--quiet"])
                .arg(&db),
        )?;
        git.arg("--git-dir").arg(db).arg("--work-tree").arg(root);
    }
    let names = output(git.args([
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
        "--",
        ".",
    ]))?;
    Ok(names
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|p| PathBuf::from(OsStr::from_bytes(p)))
        .collect())
}

// An export can live anywhere below the checkout. Exclude only files owned
// by that export so repeated publication does not vendor its previous release.
fn generated_release_file(root: &Path, relative: &Path) -> bool {
    let owned = |dir: &Path| {
        root.join(dir)
            .join("yax-packages/.generated-by-yax")
            .is_file()
    };
    if relative
        .ancestors()
        .any(|p| p.file_name() == Some(OsStr::new("yax-packages")) && p.parent().is_some_and(owned))
    {
        return true;
    }
    matches!(
        relative.file_name().and_then(OsStr::to_str),
        Some("flake.nix" | "flake.lock" | "yax-interface.json")
    ) && relative.parent().is_some_and(owned)
}

pub(crate) fn snapshot(
    root: &Path,
    tree: &Path,
    scratch: &Path,
    package: bool,
) -> io::Result<Vec<PathBuf>> {
    fs::create_dir(tree)?;
    let mut sources = Vec::new();
    let mut links = Vec::new();
    for relative in source_files(root, scratch)? {
        if package && generated_release_file(root, &relative) {
            continue;
        }

        if !relative
            .components()
            .all(|c| matches!(c, Component::Normal(n) if n != ".git"))
        {
            return Err(io::Error::other(format!(
                "invalid project path {}",
                relative.display()
            )));
        }
        let from = root.join(&relative);
        let to = tree.join(&relative);
        let meta = match fs::symlink_metadata(&from) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue, // tracked deletion
            Err(e) => return Err(e),
        };
        // Git may still list files beneath a directory replaced by a symlink.
        if from.parent().unwrap().canonicalize()? != from.parent().unwrap() {
            continue;
        }
        fs::create_dir_all(to.parent().unwrap())?;
        if meta.is_symlink() {
            let target = fs::read_link(&from)?;
            if target.is_absolute() || !from.canonicalize()?.starts_with(root) {
                return Err(io::Error::other(format!(
                    "symlink {} must point inside the flake",
                    relative.display()
                )));
            }
            symlink(target, &to)?;
            links.push(to.clone());
        } else if meta.is_dir() && from.join(".git").exists() {
            sources.extend(snapshot(&from, &to, scratch, package)?);
        } else if meta.is_file() {
            fs::copy(&from, &to)
                .map_err(|e| io::Error::other(format!("copy {}: {e}", relative.display())))?;
        } else {
            return Err(io::Error::other(format!(
                "cannot snapshot {} as a project file",
                relative.display()
            )));
        }
        if relative.extension() == Some(OsStr::new("yax")) {
            sources.push(to);
        }
    }
    for link in links {
        if !link
            .canonicalize()
            .is_ok_and(|target| target.starts_with(tree))
        {
            return Err(io::Error::other(format!(
                "symlink {} has no target in the snapshot",
                link.strip_prefix(tree).unwrap().display()
            )));
        }
    }
    Ok(sources)
}

struct Preparation {
    root: PathBuf,
    cache: PathBuf,
}

impl Preparation {
    fn new(root: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        if !root.join("flake.yax").is_file() {
            return Err(io::Error::other(format!(
                "missing {}/flake.yax",
                root.display()
            )));
        }
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .filter(|p| Path::new(p).is_absolute())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cache")))
            .ok_or_else(|| {
                io::Error::other("set XDG_CACHE_HOME or HOME to locate the Yax flake cache")
            })?
            .join("yax")
            .join("flakes");
        if absolute(&cache).starts_with(&root) {
            return Err(io::Error::other(
                "the Yax flake cache must be outside the source directory",
            ));
        }
        fs::create_dir_all(&cache)?;
        Ok(Self {
            root,
            cache: cache.canonicalize()?,
        })
    }

    fn reference(&self) -> io::Result<String> {
        crate::status::line("Preparing", self.root.display());
        let scratch = Scratch::new(&self.cache)?;
        let tree = scratch.0.join("source");
        let sources = snapshot(&self.root, &tree, &scratch.0, false)?;
        if !tree.join("flake.yax").is_file() {
            return Err(io::Error::other(
                "flake.yax is excluded from the source snapshot",
            ));
        }
        let source = line(nix().args(["hash", "path", "--base16"]).arg(&tree))?;
        let compiler = line(
            nix()
                .args(["hash", "file", "--base16"])
                .arg(std::env::current_exe()?),
        )?;
        let cache_entry = self.cache.join(format!("{source}-{compiler}"));
        if let Ok(store_path) = fs::read_link(&cache_entry)
            && nix()
                .arg("path-info")
                .arg(&store_path)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?
                .success()
        {
            crate::status::line("Fresh", self.root.display());
            return Ok(format!("path:{}", store_path.display()));
        }
        let buffers = Buffers::new();
        crate::status::line("Checking", self.root.join("flake.yax").display());
        let mut project = Project::in_snapshot(&buffers, &tree);
        for file in sources {
            project
                .load(&file, &file.with_extension("nix"))
                .map_err(|d| {
                    io::Error::other(d.render().replace(
                        &tree.display().to_string(),
                        &self.root.display().to_string(),
                    ))
                })?;
        }
        crate::write_artifacts(&project, false).map_err(io::Error::other)?;
        // Publish only complete trees. The cache entry is a GC root; Nix can
        // safely share the immutable result across readers and preparations.
        let store_path = line(
            nix()
                .args(["store", "add-path", "--name", "source"])
                .arg(&tree),
        )?;
        output(
            Command::new("nix-store")
                .arg("--add-root")
                .arg(cache_entry)
                .arg("--realise")
                .arg(&store_path),
        )?;
        Ok(format!("path:{store_path}"))
    }
}

pub fn flake_ref(root: &Path) -> io::Result<String> {
    Preparation::new(root)?.reference()
}

pub fn update(root: &Path, inputs: &[String]) -> io::Result<()> {
    let prep = Preparation::new(root)?;
    // Take the snapshot after acquiring the lock so concurrent named input
    // updates see the previous update's lockfile.
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(prep.cache.join("update.lock"))?;
    lock.lock()?;
    let lockfile = prep.root.join("flake.lock");
    let previous = crate::package::Lock::from_flake_file(&lockfile)?;
    let reference = prep.reference()?;
    output(
        nix()
            .args([
                "flake",
                "update",
                "--flake",
                &reference,
                "--output-lock-file",
            ])
            .arg(&lockfile)
            .args(inputs),
    )?;
    crate::package::Lock::from_flake_file(&lockfile)?.report_updates(&previous);
    Ok(())
}
