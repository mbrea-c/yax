//! Project Cargo's native target discovery into portable, lockable data.
use super::*;
use serde_json::json;

impl manifest::Release {
    pub(super) fn url(&self) -> Result<String> {
        let Self { name, version } = self;
        if name.is_empty()
            || name.len() > 64
            || !name.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err(format!("invalid crates.io package name {name:?}"));
        }
        semver::Version::parse(version)
            .map_err(|_| format!("expected an exact crates.io version, found {version:?}"))?;
        Ok(format!(
            "https://static.crates.io/crates/{name}/{name}-{version}.crate"
        ))
    }
}

pub(super) struct ReleasePin {
    pub release: manifest::Release,
    pub url: String,
    pub hash: String,
}

// Use the original NAR hash even on update. A different release requires
// a different version in the declaration.
pub(super) fn fetch_release(url: &str, pin: Option<&Value>) -> Result<(PathBuf, String)> {
    let mut reference = format!("tarball+{url}");
    let Some(node) = pin else {
        return prefetch(&reference);
    };
    let expected = node["locked"]["narHash"]
        .as_str()
        .ok_or("missing crates.io release hash")?;
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("narHash", expected)
        .finish();
    reference.push('?');
    reference.push_str(&query);
    let (root, hash) = prefetch(&reference)?;
    if hash != expected {
        return Err("crates.io release hash changed".into());
    }
    Ok((root, hash))
}

#[derive(Deserialize)]
struct Metadata {
    workspace_root: PathBuf,
    workspace_members: BTreeSet<String>,
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    name: String,
    version: String,
    manifest_path: PathBuf,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    name: String,
    kind: Vec<String>,
    src_path: PathBuf,
    #[serde(default, rename = "required-features")]
    features: Vec<String>,
}

pub(super) fn metadata(root: &Path, path: &str) -> Result<Value> {
    // The plan has already confined this path and read the manifest. Do
    // not run in the checkout, where .cargo/config.toml can select tools.
    let manifest = fs::canonicalize(root.join(path)).map_err(|e| e.to_string())?;
    if manifest.file_name().is_none_or(|n| n != "Cargo.toml") || !manifest.starts_with(root) {
        return Err(format!("invalid Cargo manifest {path:?}"));
    }
    let dir = manifest.parent().unwrap();
    let scratch = crate::prepare::Scratch::new(&std::env::temp_dir()).map_err(|e| e.to_string())?;
    let raw = cmd(Command::new("cargo")
        .current_dir(&scratch.0)
        .args([
            "metadata",
            "--offline",
            "--locked",
            "--no-deps",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(&manifest))?;
    let data: Metadata = serde_json::from_str(&raw).map_err(|e| format!("cargo metadata: {e}"))?;
    if data.workspace_root != dir {
        return Err(format!(
            "{path}: use the workspace root Cargo.toml and select the member with package"
        ));
    }
    let mut packages = BTreeMap::new();
    let mut default = String::new();
    for member in data.packages {
        if !data.workspace_members.contains(&member.id) {
            continue;
        }
        if !absolute(&member.manifest_path).starts_with(dir) {
            return Err(format!(
                "{}: member outside the Cargo workspace",
                member.name
            ));
        }
        if member.manifest_path == manifest {
            default.clone_from(&member.name);
        }
        let mut bins = BTreeMap::new();
        for target in member.targets {
            if target.kind.iter().any(|k| k == "bin") {
                if !target.src_path.is_file() || !absolute(&target.src_path).starts_with(dir) {
                    return Err(format!(
                        "{}: binary source missing or outside the Cargo workspace",
                        target.name
                    ));
                }
                bins.insert(target.name, target.features);
            }
        }
        packages.insert(
            member.name,
            json!({"version": member.version, "bins": bins}),
        );
    }
    if default.is_empty() && packages.len() == 1 {
        default.clone_from(packages.keys().next().unwrap());
    }
    Ok(json!({"default": default, "packages": packages}))
}
