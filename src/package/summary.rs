use super::{Local, Lock, Pin, edge, export::fname};
use crate::status;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::{fs::File, io, path::Path};

#[derive(PartialEq)]
pub(super) enum Input<'a> {
    Git(&'a Pin),
    Local(&'a Local),
    Flake(&'a Value),
    Typed(String),
    Follows(String),
}

impl Input<'_> {
    fn label(&self, full: bool) -> String {
        let short = |s: &str| {
            if full {
                s.to_owned()
            } else {
                s.chars().take(9).collect()
            }
        };
        let hash = |s: &str| match s.split_once('-') {
            Some((algorithm, digest)) => format!("{algorithm}-{}", short(digest)),
            None => short(s),
        };
        match self {
            Self::Git(pin) => match &pin.version {
                Some(version) => format!("v{version} ({})", short(&pin.rev)),
                None => short(&pin.rev),
            },
            Self::Local(local) => hash(&local.nar_hash),
            Self::Flake(locked) => {
                if let Some(rev) = locked["rev"].as_str() {
                    short(rev)
                } else if let Some(nar_hash) = locked["narHash"].as_str() {
                    hash(nar_hash)
                } else {
                    locked["path"]
                        .as_str()
                        .or(locked["type"].as_str())
                        .unwrap_or("source")
                        .into()
                }
            }
            Self::Typed(digest) => short(digest),
            Self::Follows(target) => format!("follows {target}"),
        }
    }
}

impl Lock {
    pub(crate) fn from_flake_file(path: &Path) -> io::Result<Self> {
        let nix = match File::open(path) {
            Ok(file) => serde_json::from_reader(file)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Value::Null,
            Err(e) => return Err(e),
        };
        Ok(Self {
            nix,
            ..Self::default()
        })
    }

    pub(super) fn input_pins(&self) -> BTreeMap<String, Input<'_>> {
        let mut pins = BTreeMap::new();
        let mut names = BTreeMap::new();
        for (owner, edges) in &self.bindings {
            for (name, target) in edges {
                let path = edge(owner, name);
                names.insert(fname(&path), path.clone());
                if &path != target {
                    pins.insert(path, Input::Follows(target.clone()));
                }
            }
        }
        pins.extend(self.pins.iter().map(|(k, v)| (k.clone(), Input::Git(v))));
        pins.extend(
            self.locals
                .iter()
                .map(|(k, v)| (k.clone(), Input::Local(v))),
        );

        for scope in self.scopes.values() {
            pins.extend(
                scope
                    .pins()
                    .map(|(k, hash)| (k.clone(), Input::Typed(hash))),
            );
        }

        // Nix node IDs can be renumbered by an unrelated update. Compare by the
        // input paths the author uses, including paths inside external flakes.
        let Some(root) = self.nix["root"].as_str() else {
            return pins;
        };
        let nodes = &self.nix["nodes"];
        let mut pending = VecDeque::from([(root, String::new())]);
        let mut visited = BTreeSet::new();
        while let Some((id, parent)) = pending.pop_front() {
            if !visited.insert(id) {
                continue;
            }
            let Some(edges) = nodes[id]["inputs"].as_object() else {
                continue;
            };
            for (name, target) in edges {
                let path = if id == root {
                    names.get(name).cloned().unwrap_or_else(|| name.clone())
                } else {
                    edge(&parent, name)
                };
                if let Some(child) = target.as_str() {
                    if let Some(locked) = nodes[child].get("locked") {
                        pins.insert(path.clone(), Input::Flake(locked));
                    }
                    pending.push_back((child, path));
                } else if let Some(segments) = target.as_array() {
                    let mut parts = segments.iter().filter_map(Value::as_str);
                    let first = parts.next().unwrap_or("");
                    let target = parts.fold(
                        names.get(first).cloned().unwrap_or_else(|| first.into()),
                        |p, n| edge(&p, n),
                    );
                    pins.insert(path, Input::Follows(target));
                }
            }
        }
        pins
    }

    pub(crate) fn report_updates(&self, previous: &Self) {
        let old = previous.input_pins();
        let new = self.input_pins();
        if old == new {
            status::line("Already", "up to date");
            return;
        }
        for path in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
            match (old.get(path), new.get(path)) {
                (Some(a), Some(b)) if a != b => {
                    let (mut before, mut after) = (a.label(false), b.label(false));
                    if before == after {
                        (before, after) = (a.label(true), b.label(true));
                    }
                    if before == after {
                        status::line(
                            "Updated",
                            format_args!("{path} {after} (lock metadata changed)"),
                        );
                    } else {
                        status::line("Updated", format_args!("{path} {before} → {after}"));
                    }
                }
                (None, Some(b)) => status::line("Added", format_args!("{path} {}", b.label(false))),
                (Some(a), None) => {
                    status::line("Removed", format_args!("{path} {}", a.label(false)))
                }
                _ => {}
            }
        }
    }
}
