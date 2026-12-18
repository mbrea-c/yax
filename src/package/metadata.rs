//! Readers are provider-owned Nix derivations producing a JSON file. Only
//! their data crosses into resolve. No host executable is selected by a spec.
use super::*;
use crate::{
    check::quote,
    prepare::{Scratch, snapshot},
};
use serde_json::json;

/// Opaque provider key covering all inputs to native lock generation.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct GeneratedFile {
    pub key: String,
    pub text: String,
}
pub(super) type Generated = BTreeMap<String, GeneratedFile>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    pub facts: Value,
    #[serde(default)]
    pub generated: Generated,
}

fn io(e: std::io::Error) -> String {
    e.to_string()
}

pub(super) fn packages<'g>(g: &'g Graph, id: &str) -> Option<&'g Value> {
    let pkgs = g.nodes[id]
        .edges
        .get("nixpkgs")
        .or_else(|| g.nodes[""].edges.get("nixpkgs"))?;
    g.lock
        .nix_input(pkgs)?
        .get("locked")
        .filter(|v| v["type"] != "path")
}

pub(super) struct Reader<'a> {
    pub graph: &'a Graph,
    pub owner: &'a str,
    pub id: &'a str,
    pub root: &'a Path,
    pub spec: &'a Value,
    pub generated: &'a Generated,
    pub allow_generate: bool,
}

impl Reader<'_> {
    pub fn run(&self, name: &str, path: &str) -> Result<Report> {
        let graph = self.graph;
        let id = self.id;
        kinds::helper(&graph.nodes[self.owner].root, name)?;
        let scratch = Scratch::new(&std::env::temp_dir()).map_err(io)?;
        let stage = scratch.0.join("reader");
        let vendor = stage.join("yax-packages");
        fs::create_dir_all(&vendor).map_err(io)?;
        let mut providers = BTreeSet::from([self.owner]);
        let mut todo = vec![id];
        let mut seen = BTreeSet::new();
        let mut scope = String::new();
        let mut inputs = String::new();
        let mut deps = String::new();
        // Materialize already-resolved typed dependencies with their own
        // provider methods. A dependent reader can use their host packages.
        while let Some(current) = todo.pop() {
            for (key, child) in &graph.nodes[current].edges {
                if let Some(binding) = graph.custom.get(child) {
                    if current == id {
                        deps.push_str(&format!("{} = values.{}; ", quote(key), quote(child)));
                    }
                    if !seen.insert(child) {
                        continue;
                    }
                    todo.push(child);
                    providers.insert(&binding.owner);
                    let (parent, field) = child.rsplit_once('/').unwrap_or(("", child));
                    inputs.push_str(&format!("\n  {} = {};", quote(child), binding.expression));
                    scope.push_str(&format!(
                        "{}.{} = values.{}; ",
                        quote(parent),
                        quote(field),
                        quote(child)
                    ));
                }
            }
        }
        for owner in providers {
            let dir = vendor.join(export::encoded(owner));
            snapshot(&graph.nodes[owner].root, &dir, &scratch.0, true).map_err(io)?;
            for binding in graph.custom.values().filter(|b| b.owner == owner) {
                let file = dir.join(&binding.helper.0);
                if file.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
                    return Err("invalid provider helper".into());
                }
                fs::write(file, &binding.helper.1).map_err(io)?;
            }
        }
        if !path.is_empty() {
            snapshot(self.root, &stage.join("source"), &scratch.0, true).map_err(io)?;
        }
        let system = cmd(nix().args([
            "eval",
            "--impure",
            "--raw",
            "--expr",
            "builtins.currentSystem",
        ]))?;
        let data = json!({"path":path,"spec":self.spec,"generated":self.generated,"system":system,
             "nixpkgs":packages(graph,id),"allowGenerate":self.allow_generate});
        fs::write(stage.join("input.json"), data.to_string()).map_err(io)?;
        let reader = format!("yax-packages/{}/{name}.nix", export::encoded(self.owner));
        let code = format!(
            r#"hash: let
  args = builtins.fromJSON (builtins.readFile ./input.json);
  pkgs = if args.nixpkgs == null then null else
    import (builtins.fetchTree args.nixpkgs).outPath {{ inherit (args) system; }};
  yaxOwnedImport = builtins.scopedImport {{ inherit yaxPackageInputs yaxOwnedImport; }};
  yaxPackageInputs = {{ {scope} "".nixpkgs.legacyPackages.${{args.system}} = pkgs; }};
  values = {{ {inputs} }};
in import ./{reader} (args // {{
  inherit hash pkgs;
  deps = {{ {deps} }};
  source = if args.path == "" then null else ./source;
}})
"#
        );
        fs::write(stage.join("read.nix"), code).map_err(io)?;
        let store = cmd(nix()
            .args(["store", "add-path", "--name", "source"])
            .arg(&stage))?;
        let nar = cmd(nix().args(["hash", "path"]).arg(&stage))?;
        let tree = kinds::from_json(&json!({"type":"path","path":store,"narHash":nar}));
        let build = |hash: &str| {
            let expr = format!(
                "import ((builtins.fetchTree {tree}).outPath + \"/read.nix\") {}",
                quote(hash)
            );
            cmd(nix().args([
                "build",
                "--no-link",
                "--print-out-paths",
                "--option",
                "allow-import-from-derivation",
                "false",
                "--expr",
                &expr,
            ]))
        };
        let out = match build("") {
            Ok(p) => p,
            // A first-time networked native lock is a fixed-output derivation.
            Err(e)
                if self.allow_generate
                    && e.contains("hash mismatch in fixed-output derivation") =>
            {
                let hash = e
                    .lines()
                    .find_map(|l| l.trim().strip_prefix("got:").map(str::trim))
                    .filter(|s| s.starts_with("sha256-") && s.len() == 51)
                    .ok_or_else(|| e.clone())?;
                build(hash)?
            }
            Err(e) => return Err(e),
        };
        let bytes = fs::read(physical(&out)?).map_err(io)?;
        serde_json::from_slice(&bytes).map_err(|e| format!("invalid {name} reader output: {e}"))
    }
}
