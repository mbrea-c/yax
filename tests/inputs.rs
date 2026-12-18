mod support;

use serde_json::{Value, json};
use support::{Workspace, fails, ok};

const PROVIDER: &str = r#"
import type { InputKind } from input::std::inputs;
pub struct Mirror { group: str, repo: str }
impl InputKind for Mirror {
  type Output = str;
  type Locked = str;
  scope(self) = self.group,
  resolve(ctx) = {
    entries: { shared: ctx.requests:keys():length():toString() },
    bindings: ctx.requests:mapAttrs((name, spec) => "shared"),
  },
  materialize(lock, ctx) = "count=" + lock,
}
"#;
const ROOT: &str = r#"
import type { Mirror } from input::provider;
{
  inputs.provider: Yax { path: "./provider" },
  inputs.a: Mirror { group: "editor", repo: "weave" },
  inputs.b: Mirror { group: "editor", repo: "docshow" },
  inputs.c: Mirror { group: "other", repo: "other" },
  outputs: { a, b, c, ... } => { inheritA: a, result: b + c },
}
"#;

fn setup() -> Workspace {
    let w = Workspace::new();
    w.write(
        "provider/package.yax",
        &format!("{PROVIDER}\n{{ outputs: inputs => {{}} }}"),
    );
    w.write("package.yax", ROOT);
    w
}

#[test]
fn associated_types_and_methods() {
    let w = Workspace::new();
    w.write(
        "main.yax",
        r#"
interface Render {
  type Output;
  render(item: Self): Output,
}
struct Item { label: str }
impl Render for Item {
  type Output = str;
  render(item) = item.label,
}
Item::render(Item { label: "ready" })
"#,
    );
    ok(w.cli(&["compile", "main.yax"]));
    assert_eq!(w.eval("import ./main.nix"), json!("ready"));
}

#[test]
fn info_keeps_a_request_separate_from_its_shared_locked_entry() {
    let w = setup();
    ok(w.cli(&["lock"]));
    let data: Value = serde_json::from_str(&ok(w.cli(&["info", "inputs", "--json"]))).unwrap();
    let inputs = &data["inputs"];
    for (id, repo) in [("a", "weave"), ("b", "docshow")] {
        assert_eq!(inputs[id]["kind"], "Mirror");
        assert_eq!(inputs[id]["request"]["repo"], repo);
        assert_eq!(inputs[id]["entry"], "shared");
        assert_eq!(inputs[id]["locked"], "2");
    }
    assert!(ok(w.cli(&["info", "inputs", "a"])).contains("weave"));
}

#[test]
fn typed_inputs_group_replay_and_export() {
    let w = setup();
    ok(w.cli(&["lock"]));
    let lock = w.read("yax.lock");
    let v: Value = serde_json::from_str(&lock).unwrap();
    assert_eq!(v["scopes"].as_object().unwrap().len(), 2);
    ok(w.cli(&["lock"]));
    assert_eq!(lock, w.read("yax.lock"));
    ok(w.cli(&["check"]));
    ok(w.cli(&["export", "-o", "release"]));
    assert_eq!(
        w.eval("((import ./release/flake.nix).outputs { self = {}; }).result"),
        json!("count=2count=1")
    );
    w.write("package.yax", &ROOT.replace("docshow", "new"));
    fails(w.cli(&["check"]), "yax lock");
    assert_eq!(lock, w.read("yax.lock"));
    ok(w.cli(&["update", "b"]));
    w.write("package.yax", &ROOT.replace("\"docshow\"", "42"));
    fails(w.cli(&["lock"]), "b.repo");
}

#[test]
fn archive_example() {
    let w = Workspace::new();
    let provider = include_str!("../examples/input-kinds/archives/package.yax");
    w.write("archives/package.yax", provider);
    w.write(
        "package.yax",
        include_str!("../examples/input-kinds/package.yax"),
    );
    ok(w.cli(&["lock"]));
    let lock: Value = serde_json::from_str(&w.read("yax.lock")).unwrap();
    let scope = lock["scopes"].as_object().unwrap().values().next().unwrap();
    assert_eq!(scope["scope"], "default");
    assert_eq!(scope["selection"]["bindings"]["docshow"], "docshow");
    ok(w.cli(&["export", "-o", "release"]));
    assert_eq!(
        w.eval("((import ./release/flake.nix).outputs { self = {}; }).url"),
        json!(
            "https://github.com/mbrea-c/docshow.nvim/archive/f17e67757bc7592d74eacba78f0bf08bafe3fbdd.tar.gz"
        )
    );
}

#[test]
fn typed_provider_format_roundtrip() {
    let w = Workspace::new();
    for s in [PROVIDER, include_str!("../src/stdlib/inputs.yax")] {
        let format = |input: &str| ok(w.stdin(&["fmt", "-"], input.as_bytes()));
        let formatted = format(s);
        assert_eq!(formatted, format(&formatted));
        assert!(formatted.contains("type Locked"));
    }
}

#[test]
fn invalid_providers_and_bindings_are_rejected_atomically() {
    let w = setup();
    ok(w.cli(&["lock"]));
    let before = w.read("yax.lock");
    for (provider, message) in [
        (
            PROVIDER.replace("resolve(ctx)", "resolve(self, ctx)"),
            "receiver mismatch",
        ),
        (
            PROVIDER.replace("type Locked", "type Missing"),
            "associated types",
        ),
        (
            PROVIDER.replace("=> \"shared\"", "=> \"absent\""),
            "dangling binding",
        ),
        (
            PROVIDER.replace("ctx.requests:mapAttrs((name, spec) => \"shared\")", "{}"),
            "bind exactly",
        ),
        (
            "pub struct Mirror { group: str, repo: str }".to_owned(),
            "must implement",
        ),
    ] {
        w.write(
            "provider/package.yax",
            &format!("{provider}\n{{ outputs: inputs => {{}} }}"),
        );
        fails(w.cli(&["lock"]), message);
        assert_eq!(before, w.read("yax.lock"));
    }
}

#[test]
fn updates_are_scoped_and_receive_previous_entries() {
    let w = setup();
    let provider = PROVIDER.replace(
        "ctx.requests:keys():length():toString()",
        r#"ctx.previous:keys():length():toString() + "/" + ctx.updates:length():toString()"#,
    );
    w.write(
        "provider/package.yax",
        &format!("{provider}\n{{ outputs: inputs => {{}} }}"),
    );
    ok(w.cli(&["lock"]));
    let status = w.cli(&["update", "b"]);
    let stderr = String::from_utf8_lossy(&status.stderr).into_owned();
    ok(status);
    assert!(!stderr.contains("Already up to date"));
    let lock: Value = serde_json::from_str(&w.read("yax.lock")).unwrap();
    for scope in lock["scopes"].as_object().unwrap().values() {
        let expected = if scope["scope"] == "editor" {
            "1/1"
        } else {
            "0/0"
        };
        assert_eq!(scope["selection"]["entries"]["shared"], expected);
    }
}

#[test]
fn file_backed_locks_hooks_and_followed_inputs() {
    let w = Workspace::new();
    w.write("provider/package.yax", r#"
import type { InputKind } from input::std::inputs;
pub struct Workspace { name: str }
impl InputKind for Workspace {
  type Locked = str;
  type Output = str;
  resolve(ctx) = {
    entries: ctx.lockFiles:mapAttrs((name, files) => files:keys():length():toString()),
    bindings: ctx.requests:mapAttrs((name, spec) => name),
  },
  buildHooks(lock) = [{
    tools: [], environment: { COUNT: lock }, requiredSystemFeatures: [],
  }],
  materialize(lock, ctx) =
    lock + "/" + ctx.hooks:length():toString() + "/" + ctx.lockFiles.cargo + "/" + ctx.deps.tool.label,
}
{ outputs: inputs => {} }
"#);
    w.write(
        "tool/package.yax",
        r#"{ outputs: inputs => { label: "tool" } }"#,
    );
    let manifest = r#"
import type { Workspace } from input::provider;
{
  inputs.provider.path: "./provider",
  inputs.tool.path: "./tool",
  inputs.app: Workspace {
    name: "demo",
    lockFiles.cargo: "Cargo.lock",
    inputs.tool.follows: "tool",
  },
  outputs: { app, ... } => { result: app },
}
"#;
    w.write("package.yax", manifest);
    w.write("Cargo.lock", "version = 3");
    ok(w.cli(&["lock"]));
    let before = w.read("yax.lock");
    assert!(!before.contains("version = 3"));
    let lock: Value = serde_json::from_str(&before).unwrap();
    let scope = lock["scopes"].as_object().unwrap().values().next().unwrap();
    let file = &scope["lockFiles"]["app"]["cargo"];
    assert_eq!(file["path"], "Cargo.lock");
    assert_eq!(
        file["blake3"],
        blake3::hash(b"version = 3").to_hex().as_str()
    );
    w.write("Cargo.lock", "version = 4");
    fails(w.cli(&["check"]), "yax lock");
    assert_eq!(w.read("yax.lock"), before);
    ok(w.cli(&["lock"]));
    assert_eq!(w.read("Cargo.lock"), "version = 4");
    ok(w.cli(&["export", "-o", "release"]));
    assert_eq!(
        w.eval("((import ./release/flake.nix).outputs { self = {}; }).result"),
        json!("1/1/version = 4/tool")
    );
    w.write(
        "package.yax",
        &manifest.replace("Cargo.lock", "../Cargo.lock"),
    );
    fails(w.cli(&["lock"]), "inside the requesting package");
    w.write(
        "package.yax",
        &manifest.replace("follows: \"tool\"", "follows: \"app\""),
    );
    fails(w.cli(&["lock"]), "cyclic input");
}

#[test]
fn imported_constructor_and_materialized_output_are_checked() {
    let w = Workspace::new();
    w.write(
        "provider/package.yax",
        "pub namespace inputs;\n{ outputs: inputs => {} }\n",
    );
    w.write(
        "provider/inputs.yax",
        r#"
import type { InputKind } from input::std::inputs;
pub struct PackSpec { repo: str }
pub struct Plugin { name: str }
impl InputKind for PackSpec {
  type Locked = str;
  type Output = Plugin;
  resolve(ctx) = {
    entries: ctx.requests:mapAttrs((id, request) => request.repo),
    bindings: ctx.requests:mapAttrs((id, request) => id),
  },
  materialize(lock, ctx) = Plugin { name: lock },
}
"#,
    );
    let manifest = r#"
import type { PackSpec } from input::packspec2yax::inputs;
{
  inputs.packspec2yax: Yax { path: "./provider" },
  inputs.weave: PackSpec { repo: "mbrea-c/weave.nvim" },
  outputs: { weave, ... } => { result: weave.name },
}
"#;
    w.write("package.yax", manifest);
    ok(w.cli(&["lock"]));
    ok(w.cli(&["export", "-o", "release"]));
    assert_eq!(
        w.eval("((import ./release/flake.nix).outputs { self = {}; }).result"),
        json!("mbrea-c/weave.nvim")
    );
    w.write(
        "package.yax",
        &manifest.replace("weave.name", "weave.missing"),
    );
    fails(w.cli(&["check"]), "missing");
    w.write("package.yax", &manifest.replace("repo:", "typo:"));
    fails(w.cli(&["lock"]), "missing field repo");
    w.write("package.yax", &manifest.replace("repo:", "extra: 2, repo:"));
    fails(w.cli(&["lock"]), "unknown field extra");
}

#[test]
fn replay_validates_serialized_entries_and_bindings() {
    let w = setup();
    ok(w.cli(&["lock"]));
    let mut lock: Value = serde_json::from_str(&w.read("yax.lock")).unwrap();
    assert_eq!(lock["version"], 2);
    let key = lock["scopes"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    let scope = &mut lock["scopes"][key.clone()];
    scope["selection"]["entries"]["shared"] = json!(false);
    w.write("yax.lock", &lock.to_string());
    fails(w.cli(&["check"]), ".locked");
    lock["scopes"][key]["selection"]["bindings"] = json!({});
    w.write("yax.lock", &lock.to_string());
    fails(w.cli(&["check"]), "bind exactly");
}

#[test]
fn associated_calls_have_no_self_and_require_a_type() {
    let w = Workspace::new();
    let syntax = r#"
struct Counter { n: int }
impl Counter {
  zero(): int = 0,
}
Counter::zero()
"#;
    w.write("main.yax", syntax);
    ok(w.cli(&["compile", "main.yax"]));
    assert_eq!(w.eval("import ./main.nix"), json!(0));
    w.write("main.yax", &syntax.replace("= 0", "= self.n"));
    fails(w.cli(&["compile", "main.yax"]), "self");
    w.write(
        "main.yax",
        &syntax.replace("Counter::zero()", "Counter { n: 3 }:zero()"),
    );
    fails(w.cli(&["compile", "main.yax"]), "associated method");
}

#[test]
fn registry_coordinates_are_owned_by_the_provider() {
    let w = Workspace::new();
    cargo_provider(&w);
    let root = r#"import type { Cargo } from input::cargo;
      { inputs.cargo: Yax {path:"./cargo"},
        inputs.tools: Cargo { crate: "../escape", version: "^14" },
        outputs: _ => {} }"#;
    w.write("package.yax", root);
    fails(w.cli(&["lock"]), "invalid registry package name");
    w.write(
        "package.yax",
        &root.replace("../escape", "ripgrep").replace("^14", "bogus"),
    );
    fails(w.cli(&["lock"]), "invalid version requirement");
    w.write(
        "package.yax",
        &root.replace("tools: Cargo", "tools: CratesIo"),
    );
    fails(w.cli(&["lock"]), "unknown input constructor");
}

#[test]
#[ignore = "downloads a published crate from crates.io"]
fn registry_range_replays_the_selected_archive() {
    let w = Workspace::new();
    cargo_provider(&w);
    w.write(
        "package.yax",
        r#"import type { Cargo } from input::cargo;
    {
        inputs.cargo: Yax {path:"./cargo"},
        inputs.tools: Cargo {crate:"ripgrep",version:"^14"},
        outputs: inputs => { rg:inputs.tools.bySystem.x86_64-linux.bin.rg },
    }"#,
    );
    ok(w.cli(&["lock"]));
    let before = w.read("yax.lock");
    let info: Value =
        serde_json::from_str(&ok(w.cli(&["info", "inputs", "tools", "--json"]))).unwrap();
    assert_eq!(info["kind"], "Cargo");
    assert!(
        info["origin"]["version"]
            .as_str()
            .unwrap()
            .starts_with("14.")
    );
    assert_eq!(info["origin"]["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(info["origin"]["version"], info["locked"]["version"]);
    assert_eq!(info["locked"]["bins"], json!({"rg":[]}));
    ok(w.cli(&["lock"]));
    assert_eq!(w.read("yax.lock"), before);
}

fn cargo_provider(w: &Workspace) {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("providers/cargo");
    for item in std::fs::read_dir(src).unwrap() {
        let file = item.unwrap().path();
        if file.is_file() {
            w.write(
                &format!("cargo/{}", file.file_name().unwrap().to_str().unwrap()),
                &std::fs::read_to_string(file).unwrap(),
            );
        }
    }
}

const HELLO_MANIFEST: &str = include_str!("../examples/cargo/hello/Cargo.toml");
const HELLO_LOCK: &str = include_str!("../examples/cargo/hello/Cargo.lock");

fn hello_source(w: &Workspace, prefix: &str) {
    for (path, contents) in [
        ("Cargo.toml", HELLO_MANIFEST),
        ("Cargo.lock", HELLO_LOCK),
        ("src/main.rs", "fn main() {}"),
        ("src/bin/wave/main.rs", "fn main() {}"),
        (
            "greeting/Cargo.toml",
            include_str!("../examples/cargo/hello/greeting/Cargo.toml"),
        ),
        ("greeting/src/lib.rs", ""),
    ] {
        w.write(&format!("{prefix}{path}"), contents);
    }
}

#[test]
fn followed_selections_are_available_before_materialization() {
    let w = Workspace::new();
    w.write(
        "package.yax",
        r#"
import type { InputKind } from input::std::inputs;
pub struct Link { group: str, suffix: str }
impl InputKind for Link {
  type Locked = str;
  type Output = str;
  scope(self) = self.group,
  resolve(ctx) = {
    bindings: ctx.requests:mapAttrs((id, spec) => id),
    entries: ctx.requests:mapAttrs((id, spec) => let
      edges = builtins.getAttr(id, ctx.deps);
      prefix = if builtins.hasAttr("parent", edges) then edges.parent as str else "";
    in prefix + spec.suffix),
  },
  materialize(lock, ctx) = builtins.throw("output was forced during resolution"),
}
{
  inputs.a: Link { group:"a", suffix:"!", inputs.parent.follows:"m" },
  inputs.m: Link { group:"m", suffix:"b", inputs.parent.follows:"z" },
  inputs.z: Link { group:"z", suffix:"a" },
  outputs: _ => {},
}"#,
    );
    let original = w.read("package.yax");
    let selected = || {
        let info: Value =
            serde_json::from_str(&ok(w.cli(&["info", "inputs", "a", "--json"]))).unwrap();
        info["locked"].clone()
    };
    ok(w.cli(&["lock"]));
    assert_eq!(selected(), "ab!");
    w.write(
        "package.yax",
        &original.replace("suffix:\"a\"", "suffix:\"x\""),
    );
    fails(w.cli(&["check"]), "yax lock");
    ok(w.cli(&["lock"]));
    assert_eq!(selected(), "xb!");
    let before = w.read("yax.lock");
    w.write(
        "package.yax",
        &original.replace("group:\"z\"", "group:\"a\""),
    );
    fails(
        w.cli(&["lock"]),
        "cyclic dependency between resolution scopes",
    );
    assert_eq!(w.read("yax.lock"), before);
}

mod nix_builds {
    use super::*;

    #[test]
    #[ignore = "resolves a Python dependency from PyPI"]
    fn uv_generates_and_replays_a_consumer_lock() {
        let w = Workspace::new();
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for path in ["package.yax", "pyproject.toml", "src/hello/__init__.py"] {
            let content = std::fs::read_to_string(repo.join("examples/uv").join(path)).unwrap();
            w.write(path, &content.replace("../../providers/uv", "./provider"));
        }
        for path in ["package.yax", "metadata.py", "uv.nix", "build.nix"] {
            let content = std::fs::read_to_string(repo.join("providers/uv").join(path)).unwrap();
            w.write(&format!("provider/{path}"), &content);
        }
        ok(w.cli(&["lock"]));
        let saved = w.read("yax.lock");
        let lock: Value = serde_json::from_str(&saved).unwrap();
        let scope = lock["scopes"].as_object().unwrap().values().next().unwrap();
        assert!(
            scope["generated"]["uv.lock"]["text"]
                .as_str()
                .unwrap()
                .contains("click")
        );
        ok(w.cli(&["check"]));
        let out = ok(w.cli(&["build", "--", "--no-link", "--print-out-paths"]));
        let script = format!("{}/bin/hello", out.trim());
        assert_eq!(ok(support::run(&w.0, &script, &[])).trim(), "Hello from uv");
        assert_eq!(w.read("yax.lock"), saved);
        assert!(!w.0.join("uv.lock").exists());
    }

    #[test]
    fn uv_example_exports_a_runnable_script_and_environment() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/uv");
        let exe = env!("CARGO_BIN_EXE_yax");
        let before = std::fs::read(root.join("yax.lock")).unwrap();
        let env = ok(support::run(
            &root,
            exe,
            &["build", "--", "--no-link", "--print-out-paths"],
        ));
        let script = std::path::Path::new(env.trim()).join("bin/hello");
        assert_eq!(
            ok(support::run(&root, script.to_str().unwrap(), &[])).trim(),
            "Hello from uv"
        );
        let info: Value = serde_json::from_str(&ok(support::run(
            &root,
            exe,
            &["info", "inputs", "hello", "--json"],
        )))
        .unwrap();
        assert_eq!(info["locked"]["scripts"], json!(["hello"]));
        assert_eq!(std::fs::read(root.join("yax.lock")).unwrap(), before);
    }

    #[test]
    fn info_reports_the_selected_package_and_expands_the_output_systems() {
        let w = Workspace::new();
        cargo_provider(&w);
        hello_source(&w, "");
        w.write(
            "package.yax",
            r#"import type { Cargo } from input::cargo;
    {
        inputs.cargo: Yax { path: "./cargo" },
        inputs.tools: Cargo {},
        outputs: inputs => {
            packages: ["x86_64-linux", "aarch64-linux"]:map(system => {
                name: system, value: { default: inputs.tools.bySystem.${system}.bin.hello }
            }):toAttrs(),
        },
    }"#,
        );
        fails(w.cli(&["info", "inputs"]), "yax lock");
        assert!(!w.0.join("yax.lock").exists());
        ok(w.cli(&["lock"]));
        let before = w.read("yax.lock");
        let details: Value =
            serde_json::from_str(&ok(w.cli(&["info", "inputs", "tools", "--json"]))).unwrap();
        assert_eq!(details["kind"], "Cargo");
        assert_eq!(details["source"], ".");
        assert_eq!(details["request"]["manifest"], "Cargo.toml");
        assert_eq!(details["entry"], "hello");
        assert_eq!(details["locked"]["version"], "0.1.0");
        assert_eq!(details["locked"]["bins"], json!({"hello":[], "wave":[]}));
        assert_eq!(details["lockFiles"]["cargo"]["path"], "Cargo.lock");
        assert_eq!(details["outputType"], "CargoOutput");
        let text = ok(w.cli(&["info", "inputs", "tools"]));
        assert!(
            text.contains("bin.hello") && text.contains("bin.wave"),
            "{text}"
        );
        let outputs: Value =
            serde_json::from_str(&ok(w.cli(&["info", "outputs", "--json"]))).unwrap();
        assert_eq!(outputs["packages"]["aarch64-linux"]["default"], "Package");
        w.write("src/bin/added.rs", "fn main() {}");
        fails(w.cli(&["info", "inputs", "tools"]), "yax lock");
        fails(w.cli(&["info", "outputs"]), "yax lock");
        assert_eq!(w.read("yax.lock"), before);
    }

    #[test]
    fn cargo_inputs_are_lazy_by_system_and_binary() {
        let w = Workspace::new();
        cargo_provider(&w);
        hello_source(&w, "");
        w.write(
            "pkgs/package.yax",
            r#"{ outputs: _ => { legacyPackages: import ./mock.nix } }"#,
        );
        w.write(
        "pkgs/mock.nix",
        r#"
let
  forSystem = system: {
    lib.cleanSourceWith = args: args.src;
    lib.unique = values: values;
    stdenv.buildPlatform.isLinux = system == "linux";
    writeShellScript = name: body: "wrapper";
    rustPlatform.buildRustPackage = args: if args.pname == "wave" then throw "forced unused binary" else {
      type = "derivation";
      inherit system;
      inherit (args) pname;
      features = args.requiredSystemFeatures or [];
      wrapper = (args.env or {}).RUSTC_WRAPPER or null;
    };
  };
in {
  x86_64-linux = forSystem "linux";
  aarch64-darwin = forSystem "mac";
  unused = throw "forced unused system";
}
"#,
    );
        w.write(
            "package.yax",
            r#"
import type { Cargo } from input::cargo;
{
  inputs.cargo: Yax { path: "./cargo" },
  inputs.nixpkgs: Yax { path: "./pkgs" },
  inputs.tools: Cargo {},
  outputs: inputs => {
    tools: inputs.tools,
    cached: inputs.tools:withCrateCache():withOverrides(_ => {
      requiredSystemFeatures: ["big-parallel"],
    }),
    conflicting: inputs.tools:withOverrides(_ => {
      env.RUSTC_WRAPPER: "sccache",
    }):withCrateCache(),
    pick: system => inputs.tools.bySystem.${system}.bin.hello,
    linux: inputs.tools.bySystem.x86_64-linux.bin.hello,
  },
}"#,
        );
        ok(w.cli(&["lock"]));
        let before = w.read("yax.lock");
        let types = ok(w.cli(&["check"]));
        assert!(types.contains("tools: CargoOutput"), "{types}");
        assert!(types.contains("linux: Package"), "{types}");
        ok(w.cli(&["export", "-o", "release"]));
        let expr = "((import ./release/flake.nix).outputs { self = {}; })";
        assert_eq!(
            w.eval(&format!("builtins.attrNames {expr}.tools.bySystem")),
            json!(["aarch64-darwin", "unused", "x86_64-linux"])
        );
        assert_eq!(w.eval(&format!("{expr}.linux.system")), json!("linux"));
        assert_eq!(w.eval(&format!("{expr}.linux.features")), json!([]));
        assert_eq!(w.eval(&format!("{expr}.linux.wrapper")), Value::Null);
        let cached = format!("{expr}.cached.bySystem.x86_64-linux.bin.hello");
        assert_eq!(w.eval(&format!("{cached}.wrapper")), json!("wrapper"));
        assert_eq!(
            w.eval(&format!("{cached}.features")),
            json!(["big-parallel", "recursive-nix"])
        );
        fails(
            w.nix(&format!(
                "{expr}.conflicting.bySystem.x86_64-linux.bin.hello"
            )),
            "cannot compose another Rust compiler wrapper",
        );
        fails(
            w.nix(&format!("{expr}.cached.bySystem.aarch64-darwin.bin.hello")),
            "Linux builder",
        );
        assert_eq!(
            w.eval(&format!(r#"({expr}.pick "aarch64-darwin").system"#)),
            json!("mac")
        );
        fails(
            w.nix(&format!("{expr}.tools.bySystem.unused.bin.hello")),
            "forced unused system",
        );
        assert_eq!(
            w.eval(&format!(
                "builtins.attrNames {expr}.tools.bySystem.x86_64-linux.bin"
            )),
            json!(["hello", "wave"])
        );
        fails(
            w.nix(&format!("{expr}.tools.bySystem.x86_64-linux.bin.wave")),
            "forced unused binary",
        );
        w.write("src/bin/extra.rs", "fn main() {}");
        fails(w.cli(&["check"]), "yax lock");
        assert_eq!(w.read("yax.lock"), before);
        ok(w.cli(&["lock"]));
        let lock: Value = serde_json::from_str(&w.read("yax.lock")).unwrap();
        let scope = lock["scopes"].as_object().unwrap().values().next().unwrap();
        assert_eq!(
            scope["selection"]["entries"]["hello"]["bins"],
            json!({"extra": [], "hello": [], "wave": []})
        );
    }

    #[test]
    fn cargo_requests_share_one_workspace_but_keep_separate_locks() {
        let w = Workspace::new();
        cargo_provider(&w);
        for name in ["one", "two"] {
            hello_source(&w, &format!("{name}/"));
            w.write(&format!("{name}/greeting/src/bin/hello.rs"), "fn main() {}");
        }
        w.write(
            "package.yax",
            r#"
import type { Cargo } from input::cargo;
{
  inputs.cargo: Yax { path: "./cargo" },
  inputs.a: Cargo { manifest: "one/Cargo.toml" },
  inputs.alias: Cargo { manifest: "one/Cargo.toml" },
  inputs.b: Cargo { manifest: "one/Cargo.toml", package: "greeting" },
  inputs.c: Cargo { manifest: "two/Cargo.toml" },
  outputs: { a, b, ... } => { first: a, second: b },
}"#,
        );
        ok(w.cli(&["lock"]));
        let before = w.read("yax.lock");
        let lock: Value = serde_json::from_str(&before).unwrap();
        let scopes = lock["scopes"].as_object().unwrap();
        assert_eq!(scopes.len(), 2);
        let one = scopes
            .values()
            .find(|s| s["requests"]["a"].is_object())
            .unwrap();
        assert!(one["requests"]["b"].is_object());
        assert_eq!(
            one["selection"]["bindings"],
            json!({"a":"hello","alias":"hello","b":"greeting"})
        );
        assert_eq!(one["selection"]["entries"].as_object().unwrap().len(), 2);
        assert_eq!(one["selection"]["entries"]["hello"]["version"], "0.1.0");
        assert_eq!(
            one["selection"]["entries"]["greeting"]["bins"],
            json!({"hello": []})
        );
        assert_eq!(one["lockFiles"]["a"]["cargo"]["path"], "one/Cargo.lock");
        assert_eq!(one["lockFiles"]["a"]["manifest"]["path"], "one/Cargo.toml");
        let (other, old) = scopes
            .iter()
            .find(|(_, s)| s["requests"]["c"].is_object())
            .unwrap();
        w.write("one/Cargo.lock", &HELLO_LOCK.replace("0.1.0", "1.0.0"));
        fails(w.cli(&["lock"]), "Cargo.lock is stale");
        assert_eq!(w.read("yax.lock"), before);
        w.write("one/Cargo.lock", "invalid = [");
        fails(w.cli(&["check"]), "yax lock");
        fails(w.cli(&["lock"]), "TOML");
        assert_eq!(w.read("yax.lock"), before);
        w.write("one/Cargo.lock", &format!("{HELLO_LOCK}\n# local change\n"));
        ok(w.cli(&["update", "a"]));
        let new: Value = serde_json::from_str(&w.read("yax.lock")).unwrap();
        assert_eq!(new["scopes"][other], *old);
        w.write("one/Cargo.toml", "[bogus]\n");
        fails(w.cli(&["check"]), "yax lock");
        fails(w.cli(&["lock"]), "Cargo.toml");
    }

    #[test]
    fn cargo_requires_a_confined_manifest_lock_and_known_package() {
        let w = Workspace::new();
        cargo_provider(&w);
        let root = r#"import type { Cargo } from input::cargo;
{
  inputs.cargo: Yax { path: "./cargo" },
  inputs.toolchain: Yax { path: "./pkgs" },
  inputs.hello: Cargo {
    inputs.nixpkgs.follows: "toolchain",
    manifest: "hello/Cargo.toml",
    package: "hello",
  },
  outputs: inputs => { packages.x86_64-linux.default: inputs.hello.bySystem.x86_64-linux.bin.hello },
}"#;
        w.write(
            "pkgs/package.yax",
            r#"{ outputs: _ => { legacyPackages.x86_64-linux: import ./mock.nix } }"#,
        );
        w.write(
            "pkgs/mock.nix",
            r#"{
      lib.cleanSourceWith = args: args.src;
      rustPlatform.buildRustPackage = args: args // { type = "derivation"; };
    }"#,
        );
        w.write("hello/Cargo.toml", HELLO_MANIFEST);
        w.write("package.yax", root);
        fails(w.cli(&["lock"]), "Cargo.toml");
        assert!(!w.0.join("hello/Cargo.lock").exists());
        hello_source(&w, "hello/");
        w.write(
            "package.yax",
            &root.replace("hello/Cargo.toml", "../Cargo.toml"),
        );
        fails(w.cli(&["lock"]), "inside the requesting package");
        w.write(
            "package.yax",
            &root.replace("package: \"hello\"", "package: \"unknown\""),
        );
        fails(w.cli(&["lock"]), "unknown Cargo package");
        w.write(
            "package.yax",
            &root.replace("inputs.hello.bySystem.x86_64-linux", "inputs.hello({})"),
        );
        fails(w.cli(&["lock"]), "cannot call");
        w.write("package.yax", root);
        ok(w.cli(&["lock"]));
        ok(w.cli(&["export", "-o", "release"]));
        let flags = w.eval(
            r#"let
      app = ((import ./release/flake.nix).outputs {self = {};}).packages.x86_64-linux.default;
    in { inherit (app) pname cargoBuildFlags; lock = builtins.readFile app.cargoLock.lockFile; }"#,
        );
        assert_eq!(flags["pname"], "hello");
        assert_eq!(
            flags["cargoBuildFlags"],
            json!(["-p", "hello", "--bin", "hello"])
        );
        assert_eq!(flags["lock"], HELLO_LOCK);
    }

    #[test]
    fn git_without_a_package_supplies_cargo_files_from_the_pinned_revision() {
        use support::run;
        let w = Workspace::new();
        let repo = Workspace::new();
        cargo_provider(&w);
        // Like the package resolver tests, use an isolated throwaway repository.
        let git = |args: &[&str]| ok(run(&repo.0, "git", args));
        git(&["init", "-q", "-b", "main"]);
        hello_source(&repo, "rust/");
        let pin = || {
            git(&["add", "rust"]);
            git(&[
                "-c",
                "user.name=Yax",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                "fixture",
            ]);
            git(&["rev-parse", "HEAD"]).trim().to_owned()
        };
        let first = pin();
        hello_source(&w, "");
        let root = r#"
import type { Cargo } from input::cargo;
{
  inputs.cargo: Yax { path: "./cargo" },
  inputs.repo: Git { url: "REPO", branch: "main" },
  inputs.local: Cargo {},
  inputs.app: Cargo { inputs.src.follows: "repo", manifest: "rust/Cargo.toml" },
  outputs: { app, repo, ... } => { build: app, revision: repo.rev, src: repo.outPath },
}"#
        .replace("REPO", repo.0.to_str().unwrap());
        w.write("package.yax", &root);
        ok(w.cli(&["lock"]));
        let original = w.read("yax.lock");
        let lock: Value = serde_json::from_str(&original).unwrap();
        let sources = lock["scopes"]
            .as_object()
            .unwrap()
            .values()
            .map(|s| (s["source"].as_str().unwrap(), s["scope"].as_str().unwrap()))
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            sources,
            std::collections::BTreeSet::from([(".", "Cargo.toml"), ("repo", "rust/Cargo.toml")])
        );
        assert_eq!(lock["pins"]["repo"]["rev"], first);
        let info: Value =
            serde_json::from_str(&ok(w.cli(&["info", "inputs", "app/src", "--json"]))).unwrap();
        assert_eq!(info["kind"], "Git");
        assert_eq!(info["follows"], "repo");
        assert_eq!(info["locked"]["rev"], first);
        let nodes = &lock["nix"]["nodes"];
        let node = &nodes[nodes["root"]["inputs"]["repo"].as_str().unwrap()];
        assert_eq!(node["flake"], false);
        assert_eq!(node["locked"]["rev"], first);
        assert_eq!(node["locked"]["narHash"], lock["pins"]["repo"]["nar_hash"]);
        repo.write("rust/Cargo.lock", &format!("{HELLO_LOCK}\n# update\n"));
        let second = pin();
        ok(w.cli(&["lock"]));
        assert_eq!(original, w.read("yax.lock"));
        ok(w.cli(&["update", "repo"]));
        let latest: Value = serde_json::from_str(&w.read("yax.lock")).unwrap();
        assert_eq!(latest["pins"]["repo"]["rev"], second);
        assert_ne!(latest["scopes"], lock["scopes"]);
        w.write("package.yax", &root.replace("Git { url:", "Yax { git:"));
        fails(w.cli(&["lock"]), "package.yax");
    }

    #[test]
    fn cargo_virtual_workspace_selects_members_and_discovers_explicit_bins() {
        let w = Workspace::new();
        cargo_provider(&w);
        w.write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"one\", \"two\"]\nresolver=\"2\"",
        );
        let mut lock = "version = 4\n".to_owned();
        for name in ["one", "two"] {
            w.write(
                &format!("{name}/Cargo.toml"),
                &format!(
                    r#"
[package]
name = "{name}"
version = "1.0.0"
edition = "2021"
autobins = false
[features]
cli = []
[[bin]]
name = "server"
path = "app.rs"
required-features = ["cli"]
"#
                ),
            );
            w.write(&format!("{name}/app.rs"), "fn main() {}");
            w.write(&format!("{name}/src/bin/ignored.rs"), "fn main() {}");
            lock.push_str(&format!(
                "\n[[package]]\nname = \"{name}\"\nversion = \"1.0.0\"\n"
            ));
        }
        w.write("Cargo.lock", &lock);
        let root = r#"import type { Cargo } from input::cargo;
{
  inputs.cargo: Yax { path: "./cargo" },
  inputs.a: Cargo { package: "one" },
  inputs.b: Cargo { package: "two" },
  outputs: inputs => { a: inputs.a, b: inputs.b },
}"#;
        w.write("package.yax", &root.replace("package: \"one\"", ""));
        fails(w.cli(&["lock"]), "choose a workspace package");
        w.write("package.yax", root);
        ok(w.cli(&["lock"]));
        let pinned: Value = serde_json::from_str(&w.read("yax.lock")).unwrap();
        let scopes = pinned["scopes"].as_object().unwrap();
        assert_eq!(scopes.len(), 1);
        let selection = &scopes.values().next().unwrap()["selection"];
        assert_eq!(selection["bindings"], json!({"a":"one","b":"two"}));
        for name in ["one", "two"] {
            assert_eq!(
                selection["entries"][name]["bins"],
                json!({"server":["cli"]})
            );
        }
        assert_eq!(w.read("Cargo.lock"), lock);
    }

    #[test]
    fn missing_lock_is_owned_by_consumer_and_shared_by_members() {
        let w = Workspace::new();
        cargo_provider(&w);
        hello_source(&w, "project/");
        std::fs::remove_file(w.0.join("project/Cargo.lock")).unwrap();
        let spec = r#"import type { Cargo } from input::cargo;
    {
      inputs.cargo: Yax { path:"./cargo" },
      inputs.app: Cargo { manifest:"project/Cargo.toml" },
      inputs.lib: Cargo { manifest:"project/Cargo.toml", package:"greeting" },
      outputs: inputs => { package: inputs.app.bySystem.x86_64-linux.bin.hello },
    }"#;
        w.write("package.yax", spec);
        fails(w.cli(&["check"]), "yax lock");
        ok(w.cli(&["lock"]));
        let saved = w.read("yax.lock");
        let lock: Value = serde_json::from_str(&saved).unwrap();
        let scopes = lock["scopes"].as_object().unwrap();
        assert_eq!(scopes.len(), 1);
        let scope = scopes.values().next().unwrap();
        assert!(
            scope["generated"]["project/Cargo.lock"]["text"]
                .as_str()
                .unwrap()
                .contains("greeting")
        );
        assert_eq!(
            scope["lockFiles"]["lib"]["cargo"],
            scope["lockFiles"]["app"]["cargo"]
        );
        ok(w.cli(&["lock"]));
        ok(w.cli(&["check"]));
        assert_eq!(w.read("yax.lock"), saved);
        assert!(!w.0.join("project/Cargo.lock").exists());
        let member = "project/greeting/Cargo.toml";
        let old = w.read(member);
        w.write(member, &old.replace("0.1.0", "0.1.1"));
        fails(w.cli(&["check"]), "yax lock");
        ok(w.cli(&["lock"]));
        let changed: Value = serde_json::from_str(&w.read("yax.lock")).unwrap();
        assert!(
            changed["scopes"]
                .as_object()
                .unwrap()
                .values()
                .next()
                .unwrap()["generated"]["project/Cargo.lock"]["text"]
                .as_str()
                .unwrap()
                .contains("0.1.1")
        );
        w.write(member, &old);
        w.write("project/Cargo.lock", HELLO_LOCK);
        fails(w.cli(&["check"]), "yax lock");
        ok(w.cli(&["lock"]));
        assert!(!w.read("yax.lock").contains("\"generated\""));
    }

    #[test]
    fn followed_toolchain_precedes_metadata_and_is_checked() {
        let w = Workspace::new();
        cargo_provider(&w);
        hello_source(&w, "");
        let spec = r#"import type { Cargo, RustToolchain } from input::cargo;
    {
      inputs.cargo: Yax { path:"./cargo" },
      inputs.app: Cargo { inputs.toolchain.follows:"rust" },
      inputs.rust: RustToolchain {},
      outputs: inputs => { rust: inputs.app.bySystem.x86_64-linux.toolchain },
    }"#;
        w.write("package.yax", spec);
        ok(w.cli(&["lock"]));
        let saved = w.read("yax.lock");
        w.write(
            "package.yax",
            &spec.replace(
                "inputs.toolchain.follows:",
                r#"toolchainVersion:"0.0.1", inputs.toolchain.follows:"#,
            ),
        );
        fails(w.cli(&["lock"]), "followed toolchain");
        w.write("package.yax", spec);
        w.write(
            "Cargo.toml",
            &HELLO_MANIFEST.replace("[package]", "[package]\nrust-version = \"9.0\""),
        );
        fails(w.cli(&["lock"]), "rust-version");
        assert_eq!(w.read("yax.lock"), saved);
    }
}
