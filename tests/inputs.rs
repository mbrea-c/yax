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
    let data: Value = serde_json::from_str(&ok(w.cli(&["info", "--json"]))).unwrap();
    let inputs = &data["inputs"];
    for (id, repo) in [("a", "weave"), ("b", "docshow")] {
        assert_eq!(inputs[id]["kind"], "Mirror");
        assert_eq!(inputs[id]["request"]["repo"], repo);
        assert_eq!(inputs[id]["entry"], "shared");
        assert_eq!(inputs[id]["locked"], "2");
    }
    assert!(ok(w.cli(&["info", "a"])).contains("weave"));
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
fn crates_io_rejects_bad_coordinates_before_fetching() {
    let w = Workspace::new();
    let manifest = r#"{
        inputs.src: CratesIo { name: "ripgrep", version: "14.1.1" },
        outputs: inputs => { path: inputs.src.outPath },
    }"#;
    w.write("package.yax", &manifest.replace("ripgrep", "../escape"));
    fails(w.cli(&["lock"]), "invalid crates.io package name");
    w.write("package.yax", &manifest.replace("14.1.1", "^14"));
    fails(w.cli(&["lock"]), "exact crates.io version");
    w.write("package.yax", manifest);
    fails(w.cli(&["check"]), "missing or stale crates.io release");
}

#[test]
#[ignore = "downloads a published crate from crates.io"]
fn crates_io_release_provides_a_locked_cargo_package() {
    let w = Workspace::new();
    cargo_provider(&w);
    let manifest = r#"import type { Cargo } from input::cargo;
    {
        inputs.cargo: Yax { path: "./cargo" },
        inputs.release: CratesIo { name: "ripgrep", version: "14.1.1" },
        inputs.tools: Cargo { inputs.src.follows: "release" },
        outputs: inputs => { rg: inputs.tools.x86_64-linux.bin.rg, hash: inputs.release.narHash },
    }"#;
    w.write("package.yax", manifest);
    ok(w.cli(&["lock"]));
    let before = w.read("yax.lock");
    let lock: Value = serde_json::from_str(&before).unwrap();
    let nodes = &lock["nix"]["nodes"];
    let node = &nodes[nodes["root"]["inputs"]["release"].as_str().unwrap()];
    assert_eq!(node["flake"], false);
    assert_eq!(
        node["locked"]["url"],
        "https://static.crates.io/crates/ripgrep/ripgrep-14.1.1.crate"
    );
    assert!(
        node["locked"]["narHash"]
            .as_str()
            .unwrap()
            .starts_with("sha256-")
    );
    let scope = lock["scopes"].as_object().unwrap().values().next().unwrap();
    assert_eq!(scope["source"], "release");
    let info: Value = serde_json::from_str(&ok(w.cli(&["info", "tools/src", "--json"]))).unwrap();
    assert_eq!(info["kind"], "CratesIo");
    assert_eq!(info["name"], "ripgrep");
    assert_eq!(info["version"], "14.1.1");
    assert_eq!(
        scope["selection"]["entries"]["ripgrep"]["bins"],
        json!({"rg":[]})
    );
    ok(w.cli(&["lock"]));
    assert_eq!(before, w.read("yax.lock"));
    ok(w.cli(&["check"]));
    w.write("package.yax", &manifest.replace("14.1.1", "14.1.0"));
    fails(w.cli(&["check"]), "missing or stale crates.io release");
}

fn cargo_provider(w: &Workspace) {
    w.write(
        "cargo/package.yax",
        include_str!("../providers/cargo/package.yax"),
    );
    w.write(
        "cargo/build.nix",
        include_str!("../providers/cargo/build.nix"),
    );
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
fn info_reports_the_selected_package_and_show_expands_the_output_systems() {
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
                name: system, value: { default: inputs.tools.${system}.bin.hello }
            }):toAttrs(),
        },
    }"#,
    );
    fails(w.cli(&["info"]), "yax lock");
    assert!(!w.0.join("yax.lock").exists());
    ok(w.cli(&["lock"]));
    let before = w.read("yax.lock");
    let details: Value = serde_json::from_str(&ok(w.cli(&["info", "tools", "--json"]))).unwrap();
    assert_eq!(details["kind"], "Cargo");
    assert_eq!(details["source"], ".");
    assert_eq!(details["request"]["manifest"], "Cargo.toml");
    assert_eq!(details["entry"], "hello");
    assert_eq!(details["locked"]["version"], "0.1.0");
    assert_eq!(details["locked"]["bins"], json!({"hello":[], "wave":[]}));
    assert_eq!(details["lockFiles"]["cargo"]["path"], "Cargo.lock");
    assert_eq!(details["outputType"], "Attrs<CargoOutputs>");
    let text = ok(w.cli(&["info", "tools"]));
    assert!(
        text.contains("bin.hello") && text.contains("bin.wave"),
        "{text}"
    );
    let outputs: Value = serde_json::from_str(&ok(w.cli(&["show", "--json"]))).unwrap();
    assert_eq!(outputs["packages"]["aarch64-linux"]["default"], "Package");
    w.write("src/bin/added.rs", "fn main() {}");
    fails(w.cli(&["info", "tools"]), "yax lock");
    fails(w.cli(&["show"]), "yax lock");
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
    rustPlatform.buildRustPackage = args: if args.pname == "wave" then throw "forced unused binary" else {
      type = "derivation";
      inherit system;
      inherit (args) pname;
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
    pick: system => inputs.tools.${system}.bin.hello,
    linux: inputs.tools.x86_64-linux.bin.hello,
  },
}"#,
    );
    ok(w.cli(&["lock"]));
    let before = w.read("yax.lock");
    let types = ok(w.cli(&["check"]));
    assert!(types.contains("tools: Attrs<CargoOutputs>"), "{types}");
    assert!(types.contains("linux: Package"), "{types}");
    ok(w.cli(&["export", "-o", "release"]));
    let expr = "((import ./release/flake.nix).outputs { self = {}; })";
    assert_eq!(
        w.eval(&format!("builtins.attrNames {expr}.tools")),
        json!(["aarch64-darwin", "unused", "x86_64-linux"])
    );
    assert_eq!(w.eval(&format!("{expr}.linux.system")), json!("linux"));
    assert_eq!(
        w.eval(&format!(r#"({expr}.pick "aarch64-darwin").system"#)),
        json!("mac")
    );
    fails(
        w.nix(&format!("{expr}.tools.unused.bin.hello")),
        "forced unused system",
    );
    assert_eq!(
        w.eval(&format!("builtins.attrNames {expr}.tools.x86_64-linux.bin")),
        json!(["hello", "wave"])
    );
    fails(
        w.nix(&format!("{expr}.tools.x86_64-linux.bin.wave")),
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
  outputs: inputs => { packages.x86_64-linux.default: inputs.hello.x86_64-linux.bin.hello },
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
    fails(w.cli(&["lock"]), "Cargo.lock");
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
        &root.replace("inputs.hello.x86_64-linux", "inputs.hello({})"),
    );
    fails(w.cli(&["lock"]), "cannot call Attrs<");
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
    let info: Value = serde_json::from_str(&ok(w.cli(&["info", "app/src", "--json"]))).unwrap();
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
