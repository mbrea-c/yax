use super::*;
use semver::{Version, VersionReq};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    pub origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_rev: Option<String>,
    pub rev: String,
    pub version: Option<String>,
    pub nar_hash: String,
}

#[derive(Default)]
pub struct Versions {
    tags: BTreeMap<String, BTreeMap<Version, String>>,
    pub requests: BTreeMap<String, BTreeMap<String, (Option<VersionReq>, bool)>>,
    pub choices: BTreeMap<String, Version>,
    sources: BTreeMap<(String, String), (PathBuf, String)>,
}
fn git_url(url: &str, parent: &Path) -> Result<url::Url, String> {
    if let Ok(url) = url::Url::parse(url.trim_start_matches("git+")) {
        return Ok(url);
    }
    url::Url::from_file_path(absolute(&parent.join(url)))
        .map_err(|_| format!("invalid Git origin {url}"))
}
// Use the exact same URL for prefetching and the non-flake input in the export.
pub(super) fn pinned_url(parent: &Path, origin: &str, rev: &str) -> Result<String> {
    let mut url = git_url(origin, parent)?;
    url.query_pairs_mut()
        .append_pair("rev", rev)
        .append_pair("allRefs", "1");
    Ok(format!("git+{url}"))
}

fn refs(url: &str, pattern: &str) -> Result<Vec<(String, String)>, String> {
    let s = cmd(Command::new("git").args(["ls-remote", "--", url, pattern]))?;
    Ok(s.lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(r, n)| (n.to_owned(), r.to_owned()))
        .collect())
}
impl Versions {
    pub fn select(
        &mut self,
        parent: &Path,
        dep: &Dependency,
        edge: &str,
        old: Option<&Pin>,
    ) -> Result<(PathBuf, Pin), String> {
        let origin = dep
            .git
            .as_deref()
            .ok_or("native input requires path or git")?;
        let url = git_url(origin, parent)?;
        let sub = dep.dir.as_deref().unwrap_or("");
        let identity = format!("{url}#{sub}");
        let old = old.filter(|p| {
            p.origin == origin
                && p.dir == dep.dir
                && p.range == dep.version
                && p.branch == dep.branch
                && p.requested_rev == dep.rev
        });
        if [
            dep.version.is_some(),
            dep.rev.is_some(),
            dep.branch.is_some(),
        ]
        .into_iter()
        .filter(|x| *x)
        .count()
            > 1
        {
            return Err(format!("{edge}: choose one of version, rev or branch"));
        }
        let range = dep
            .version
            .as_deref()
            .map(VersionReq::parse)
            .transpose()
            .map_err(|e| format!("{edge}: {e}"))?;
        self.requests
            .entry(identity.clone())
            .or_default()
            .insert(edge.into(), (range.clone(), dep.shared));
        let (rev, version) = if let Some(req) = range {
            let choice = self
                .choices
                .get(&identity)
                .filter(|v| req.matches(v))
                .cloned();
            let wanted = choice.as_ref();
            let locked = old
                .and_then(|p| {
                    p.version
                        .as_ref()
                        .and_then(|s| Version::parse(s).ok())
                        .map(|v| (p, v))
                })
                .filter(|(_, v)| req.matches(v) && wanted.is_none_or(|w| w == v));
            if let Some((pin, v)) = locked {
                (pin.rev.clone(), Some(v.to_string()))
            } else {
                let tags = self.tags(&url)?;
                let (v, r) = tags
                    .iter()
                    .rev()
                    .find(|(v, _)| req.matches(v) && wanted.is_none_or(|w| w == *v))
                    .ok_or_else(|| format!("{edge}: no release of {origin} satisfies {req}"))?;
                (r.clone(), Some(v.to_string()))
            }
        } else if let Some(p) = old {
            (p.rev.clone(), None)
        } else if let Some(r) = &dep.rev {
            if r.len() != 40 || !r.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("{edge}: rev must be a full Git commit hash"));
            }
            (r.clone(), None)
        } else {
            let branch = dep
                .branch
                .as_ref()
                .map(|b| format!("refs/heads/{b}"))
                .unwrap_or("HEAD".into());
            let r = refs(url.as_str(), &branch)?
                .into_iter()
                .find(|(n, _)| n == &branch)
                .ok_or_else(|| format!("{edge}: missing Git ref {branch}"))?;
            (r.1, None)
        };
        let key = (url.to_string(), rev.clone());
        if !self.sources.contains_key(&key) {
            let pinned = pinned_url(parent, origin, &rev)?;
            self.sources.insert(key.clone(), prefetch(&pinned)?);
        }
        let (path, hash) = &self.sources[&key];
        if old.is_some_and(|p| p.rev == rev && &p.nar_hash != hash) {
            return Err(format!("{edge}: locked source hash mismatch"));
        }
        Ok((
            path.clone(),
            Pin {
                origin: origin.into(),
                dir: dep.dir.clone(),
                range: dep.version.clone(),
                branch: dep.branch.clone(),
                requested_rev: dep.rev.clone(),
                rev,
                version,
                nar_hash: hash.clone(),
            },
        ))
    }
    fn tags(&mut self, url: &url::Url) -> Result<&BTreeMap<Version, String>, String> {
        if !self.tags.contains_key(url.as_str()) {
            let mut tags = BTreeMap::new();
            for (name, rev) in refs(url.as_str(), "refs/tags/*")? {
                let name = name
                    .trim_start_matches("refs/tags/")
                    .trim_end_matches("^{}");
                if let Ok(v) = Version::parse(name.strip_prefix('v').unwrap_or(name)) {
                    tags.insert(v, rev);
                }
            }
            self.tags.insert(url.to_string(), tags);
        }
        Ok(&self.tags[url.as_str()])
    }
    pub fn unify(&mut self, pins: &BTreeMap<String, Pin>) -> Result<bool, String> {
        let mut choices = BTreeMap::new();
        for (id, requests) in self.requests.clone() {
            if requests.len() < 2 {
                continue;
            }
            let ranges: Vec<_> = requests
                .values()
                .filter_map(|(range, _)| range.as_ref())
                .collect();
            let shared = requests.values().any(|(_, shared)| *shared);
            let conflict = || {
                format!(
                    "incompatible shared input {id}: {}",
                    requests
                        .keys()
                        .map(|edge| {
                            let p = &pins[edge];
                            let selector = p.range.as_ref().or(p.branch.as_ref()).unwrap_or(&p.rev);
                            format!("{edge} requires {selector} ({})", p.rev)
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            let fixed_revs: BTreeSet<_> = requests
                .iter()
                .filter(|(_, (range, _))| shared && range.is_none())
                .map(|(edge, _)| &pins[edge].rev)
                .collect();
            if fixed_revs.len() > 1 {
                return Err(conflict());
            }
            let fixed = fixed_revs.first().copied();
            if ranges.is_empty() || (ranges.len() == 1 && fixed.is_none()) {
                continue;
            }
            let compatible = |v: &Version, rev: &String| {
                ranges.iter().all(|range| range.matches(v)) && fixed.is_none_or(|r| r == rev)
            };
            // Keep compatible locked diamonds usable offline.
            let locked = requests
                .keys()
                .filter_map(|k| {
                    let pin = pins.get(k)?;
                    let v = pin.version.as_deref()?.parse::<Version>().ok()?;
                    compatible(&v, &pin.rev).then_some(v)
                })
                .max();
            let choice = if locked.is_some() {
                locked
            } else {
                let url =
                    url::Url::parse(id.rsplit_once('#').unwrap().0).map_err(|e| e.to_string())?;
                self.tags(&url)?
                    .iter()
                    .rev()
                    .find(|(v, rev)| compatible(v, rev))
                    .map(|(v, _)| v.clone())
            };
            if let Some(v) = choice {
                choices.insert(id, v);
            } else if shared {
                return Err(conflict());
            }
        }
        let changed = choices != self.choices;
        self.choices = choices;
        Ok(changed)
    }
}
