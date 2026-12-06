use super::support::*;
use serde_json::json;

#[test]
fn matches_compile_to_lazy_nix_over_a_public_tag() {
    let w = Workspace::new();
    w.write(
        "foreign.nix",
        r#"{ __tag = "Ssh"; host = "foreign"; port = "bad"; }"#,
    );
    let src = r#"enum Target {
  Local,
  Ssh { host: String, port: Int },
}
let
  host = "builder";
  show = target: Target => match target {
    Target::Local => "localhost",
    Target::Ssh { host, .. } => host,
  };
  target = Target::Ssh { host, port: 2222 };
  foreign = (import ./foreign.nix) as Target;
in {
  deploy.remote: target,
  deploy.local: Target::Local,
  names: [show(target), show(foreign)],
  inline: match (Target::Ssh { host, port: 22 }) { Target::Ssh { host, .. } => host, _ => "?", },
  port: match foreign { Target::Ssh { port, .. } => port, _ => 22 },
  foreign,
}"#;
    let formatted = ok(w.stdin(&["fmt", "-"], src.as_bytes()));
    assert_eq!(formatted, ok(w.stdin(&["fmt", "-"], formatted.as_bytes())));
    w.write("entry.yax", &formatted);
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(
        w.eval("let x = import ./entry.nix; in [x.deploy x.names x.inline x.foreign.host (builtins.tryEval x.port).success]"),
        json!([{
            "remote": {"__tag":"Ssh","host":"builder","port":2222},
            "local": {"__tag":"Local"},
        }, ["builder","foreign"], "builder","foreign", false])
    );
    w.write("foreign.nix", r#"{ __tag = "Typo"; }"#);
    w.write(
        "entry.yax",
        "enum Target { Local, Ssh { port: Int } } match ((import ./foreign.nix) as Target) { _ => 1 }",
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(
        w.eval("(builtins.tryEval (import ./entry.nix)).success"),
        json!(false)
    );
}

#[test]
fn enums_check_cases_nominal_types_payloads_and_method_ambiguity() {
    let w = Workspace::new();
    for (body, diagnostic) in [
        (
            "match E::A { E::A => 1 }",
            "non-exhaustive match on E: missing B",
        ),
        (
            "match E::A { E::A => 1, E::A => 2, _ => 0 }",
            "duplicate match arm A",
        ),
        (
            "match E::A { _ => 0, E::A => 1 }",
            "unreachable arm after wildcard",
        ),
        (
            "match E::A { E::B { missing, .. } => missing, _ => 0 }",
            "unknown field missing",
        ),
        (
            "match E::A { E::B => 2, _ => 0 }",
            "bind every payload field or use '..'",
        ),
        ("E::B", "requires field x"),
        ("E::B { x: true }", "expected Int, found Bool"),
        ("E::A { x: 1 }", "unknown field x"),
        ("E::A { __tag: \"B\" }", "other than __tag"),
        ("E::Other", "unknown variant"),
        (
            "let E = { f(self) = 1 }; in E::A",
            "names both an enum and a value",
        ),
        ("F::A as E", "expected E, found F"),
    ] {
        w.write(
            "entry.yax",
            &format!("enum E {{ A, B {{ x: Int }} }}\nenum F {{ A, B {{ x: Int }} }}\n{body}"),
        );
        fails(w.cli(&["check", "entry.yax"]), diagnostic);
    }
    w.write("entry.yax", "enum E { A { __tag: Int } }");
    fails(
        w.cli(&["check", "entry.yax"]),
        "reserved or duplicate enum field __tag",
    );
    w.write(
        "entry.yax",
        "enum E { A { tag: String } } E::A { tag: \"v1\" }",
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(
        w.eval("import ./entry.nix"),
        json!({"__tag": "A", "tag":"v1"})
    );
}

#[test]
fn discovery_and_mod_mounts_share_one_public_namespace() {
    let w = Workspace::new();
    w.write(
        "policy/package.yax",
        r#"pub mod explicit;
pub mod contracts;
pub recursive mod modules;
import type { Port } from pkg::explicit::network;
import type { Target } from pkg::contracts::ssh;
{
  outputs: i => {
    target: Target::Ssh { port: 22 },
    route: import ./route.yax,
    port: 22 as Port,
  },
}"#,
    );
    w.write("policy/explicit.yax", "pub type network::Port = Int;");
    w.write("policy/contracts.yax", "type Internal = Int;");
    let enum_decl = "pub enum pkg::contracts::ssh::Target { Local, Ssh { port: Int } }\n42";
    w.write("policy/modules/ssh.yax", enum_decl);
    w.write("policy/route.yax", "import type { Target } from pkg::contracts::ssh;\n(t: Target) => match t { Target::Local => 0, Target::Ssh { port } => port }");
    w.write(
        "package.yax",
        r#"import type { Target } from input::policy::contracts::ssh;
{
  inputs.policy.path: ./policy,
  outputs: i => {
    first: i.policy.route(i.policy.target),
    second: i.policy.route(Target::Ssh { port: 33 }),
  },
}"#,
    );
    ok(w.cli(&["lock"]));
    let before = ok(w.cli(&["check"]));
    let reference = ok(w.cli(&["flake-ref"]));
    assert_eq!(
        super::packages::eval(&w.0, reference.trim(), "second"),
        json!(33)
    );
    std::fs::create_dir(w.0.join("policy/modules/moved")).unwrap();
    std::fs::rename(
        w.0.join("policy/modules/ssh.yax"),
        w.0.join("policy/modules/moved/deploy.yax"),
    )
    .unwrap();
    assert_eq!(ok(w.cli(&["check"])), before);

    w.write(
        "policy/contracts.yax",
        "# Relative to pkg::contracts.\npub enum ssh::Target { Local }",
    );
    let result = w.cli(&["check"]);
    assert!(!result.status.success());
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert!(
        diagnostic.contains("duplicate public type pkg::contracts::ssh::Target"),
        "{diagnostic}"
    );
    assert!(
        diagnostic.contains("contracts.yax:2:")
            && diagnostic.contains("modules/moved/deploy.yax:1:"),
        "{diagnostic}"
    );
    w.write("policy/contracts.yax", "type Internal = Int;");
    w.write(
        "policy/modules/moved/deploy.yax",
        &enum_decl.replace("pkg::", ""),
    );
    fails(w.cli(&["check"]), "undeclared module ssh");
    // Without an absolute name the exported type belongs to the file's mount.
    for path in ["package.yax", "policy/package.yax", "policy/route.yax"] {
        w.write(
            path,
            &w.read(path)
                .replace("contracts::ssh;", "modules::moved::deploy::contracts::ssh;"),
        );
    }
    ok(w.cli(&["check"]));
}

#[test]
fn a_local_enum_can_select_lazy_manifest_metadata() {
    let w = Workspace::new();
    w.write(
        "package.yax",
        r#"
enum Mode { Standalone, Fleet { name: String } }
let
  mode = Mode::Standalone;
  unused = unused;
in {
  package.name: match mode {
    Mode::Standalone => "standalone",
    Mode::Fleet { name } => name,
  },
  outputs: inputs => { answer: 42 },
}
"#,
    );
    assert_eq!(ok(w.cli(&["check"])).trim(), "{ answer: Int }");
}
