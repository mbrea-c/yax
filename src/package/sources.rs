//! Provider sources are data. Index layout, release rules and download URL
//! construction belong to the provider, never to the package graph.
use super::*;
use crate::check::quote;
use semver::{Version, VersionReq};
use serde_json::json;

pub(super) type Descriptor = BTreeMap<String, String>;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(super) enum Source {
    Git {
        pin: Pin,
    },
    Archive {
        version: String,
        url: String,
        sha256: String,
        #[serde(rename = "narHash")]
        nar_hash: String,
    },
}
impl Source {
    pub fn tree(&self) -> Value {
        match self {
            Self::Git { pin } => {
                json!({"type":"git","url":pin.origin,"rev":pin.rev,"allRefs":true,"narHash":pin.nar_hash})
            }
            Self::Archive { url, nar_hash, .. } => {
                json!({"type":"tarball","url":url,"narHash":nar_hash})
            }
        }
    }
    pub fn expression(&self) -> String {
        format!(
            "(builtins.fetchTree (builtins.fromJSON {})).outPath",
            quote(&self.tree().to_string())
        )
    }
}

fn public_url(s: &str) -> Result<url::Url> {
    let u = url::Url::parse(s).map_err(|e| e.to_string())?;
    if !matches!(u.scheme(), "https" | "http" | "file" | "ssh" | "git")
        || u.password().is_some()
        || (!u.username().is_empty() && u.scheme() != "ssh")
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return Err(
            "use a public source URL without embedded credentials, queries or fragments".into(),
        );
    }
    Ok(u)
}

fn get(url: &str, hash: Option<&str>) -> Result<PathBuf> {
    let u = public_url(url)?;
    if !matches!(u.scheme(), "https" | "http" | "file") {
        return Err("unsupported archive protocol".into());
    }
    let mut n = nix();
    n.args(["store", "prefetch-file", "--json", "--name", "source"]);
    if let Some(hash) = hash {
        n.args(["--expected-hash", hash]);
    }
    let data: Value = serde_json::from_str(&cmd(n.arg(url))?).map_err(|e| e.to_string())?;
    let path = data["storePath"].as_str().ok_or("missing store path")?;
    physical(path)
}

#[derive(Deserialize)]
struct Index {
    url: String,
    protocol: String,
    files: BTreeMap<String, String>,
}
#[derive(Deserialize)]
struct Download {
    url: String,
    sha256: String,
}

fn select(provider: &Path, desc: &Descriptor, spec: &Value) -> Result<(Version, Download)> {
    let name = desc.get("adapter").ok_or("missing source adapter")?;
    let code = kinds::helper(provider, name)?;
    let range = VersionReq::parse(desc.get("range").ok_or("missing version range")?)
        .map_err(|e| format!("invalid version requirement: {e}"))?;
    let adapter = format!("(({code}) {})", kinds::from_json(spec));
    let index: Index = kinds::evaluate(&format!("{adapter}.index"))?;
    let url = public_url(&index.url)?;
    let root = match index.protocol.as_str() {
        "git" => {
            let dep = Dependency {
                git: Some(index.url.clone()),
                ..Default::default()
            };
            Some(Versions::default().select(provider, &dep, "index", None)?.0)
        }
        "http" if index.url.ends_with('/') => None,
        _ => return Err("unsupported index location".into()),
    };
    let mut files = BTreeMap::new();
    for (name, path) in index.files {
        if !safe_dir(&path) || path.contains([':', '?', '#', '\\']) {
            return Err("invalid index file path".into());
        }
        let contents = if let Some(root) = &root {
            kinds::read_native(root, &path)?
        } else {
            let uri = url.join(&path).map_err(|e| e.to_string())?;
            fs::read_to_string(get(uri.as_str(), None)?).map_err(|e| e.to_string())?
        };
        files.insert(name, contents);
    }
    let downloads: BTreeMap<String, Download> =
        kinds::evaluate(&format!("{adapter}.releases {}", kinds::from_json(&files)))?;
    downloads
        .into_iter()
        .filter_map(|(v, d)| Version::parse(&v).ok().map(|v| (v, d)))
        .filter(|(v, _)| range.matches(v))
        .max_by(|(a, _), (b, _)| a.cmp_precedence(b))
        .ok_or_else(|| format!("no available release matches {range}"))
}

pub(super) fn resolve(
    provider: &Path,
    desc: &Descriptor,
    spec: &Value,
    old: Option<&Source>,
    replay: bool,
) -> Result<(Source, PathBuf)> {
    if replay && old.is_none() {
        return Err("missing source pin. Run yax lock".into());
    }
    if let Some(git) = desc.get("git") {
        let origin = public_url(git)?.to_string();
        let param = |key: &str| desc.get(key).filter(|s| !s.is_empty()).cloned();
        let dep = Dependency {
            git: Some(origin),
            branch: param("branch"),
            rev: param("rev"),
            ..Default::default()
        };
        let previous = match old {
            Some(Source::Git { pin }) => Some(pin),
            _ => None,
        };
        let (path, pin) = Versions::default().select(provider, &dep, "source", previous)?;
        return Ok((Source::Git { pin }, path));
    }
    if let Some(src @ Source::Archive { url, nar_hash, .. }) = old {
        public_url(url)?;
        let mut u = public_url(url)?;
        u.query_pairs_mut().append_pair("narHash", nar_hash);
        let (root, hash) = prefetch(&format!("tarball+{u}"))?;
        if &hash != nar_hash {
            return Err("archive hash mismatch".into());
        }
        return Ok((src.clone(), root));
    }
    let (version, Download { url, sha256 }) = select(provider, desc, spec)?;
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid release checksum".into());
    }
    let archive = get(&url, Some(&sha256))?;
    let local = url::Url::from_file_path(archive).map_err(|_| "invalid local archive")?;
    let (path, nar_hash) = prefetch(&format!("tarball+{local}"))?;
    Ok((
        Source::Archive {
            url,
            version: version.to_string(),
            sha256,
            nar_hash,
        },
        path,
    ))
}
