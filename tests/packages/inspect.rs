use crate::support::{Workspace, fails, ok};
use serde_json::{Value, json};

fn read(w: &Workspace, args: &[&str]) -> Value {
    serde_json::from_str(&ok(w.cli(args))).unwrap()
}

#[test]
fn inspect_names_versions_and_followed_subtrees_without_changing_the_lock() {
    let w = Workspace::new();
    w.write(
        "app/package.yax",
        r#"{
        package.name: "app",
        package.version: "1.2.3",
        inputs.lib: Yax { path: "./lib" },
        inputs.alias.follows: "lib",
        outputs: _ => {},
    }"#,
    );
    w.write(
        "app/lib/package.yax",
        r#"{
        package.name: "my-lib",
        inputs.util.path: "./util",
        outputs: _ => {},
    }"#,
    );
    w.write(
        "app/lib/util/package.yax",
        r#"{ package.name: "utils", outputs: _ => {} }"#,
    );
    let unlocked = read(&w, &["info", "inputs", "lib", "--package", "app", "--json"]);
    assert!(unlocked["locked"].is_null());
    assert!(!w.0.join("app/yax.lock").exists());
    ok(w.cli(&["lock", "app"]));
    let before = w.read("app/yax.lock");
    let root = read(&w, &["info", "inputs", "--package", "app", "--json"]);
    assert_eq!(root["name"], "app");
    assert_eq!(root["version"], "1.2.3");
    assert_eq!(root["inputs"]["lib"]["kind"], "Yax");
    assert_eq!(root["inputs"]["alias"], json!({"follows":"lib"}));
    let nested = read(
        &w,
        &["info", "inputs", "alias/util", "--package", "app", "--json"],
    );
    assert_eq!(nested["follows"], "lib/util");
    assert_eq!(nested["name"], "utils");
    assert!(
        nested["locked"]["nar_hash"]
            .as_str()
            .unwrap()
            .starts_with("sha256-")
    );
    let text = ok(w.cli(&["info", "inputs", "--package", "app"]));
    assert!(
        text.contains("follows lib") && text.contains("my-lib"),
        "{text}"
    );
    fails(
        w.cli(&["info", "inputs", "--package", "app", "lib/missing"]),
        "unknown input",
    );
    assert_eq!(w.read("app/yax.lock"), before);
    assert!(!w.0.join("app/flake.nix").exists());
}

#[test]
fn outputs_list_dynamic_keys_and_types_without_forcing_the_values() {
    let w = Workspace::new();
    w.write(
        "package.yax",
        r#"{
        outputs: _ => {
            enabled: true,
            packages: ["linux", "mac"]:map(system => {
                name: system,
                value: { version: 1, unused: builtins.throw("forced output") as str },
            }):toAttrs(),
        },
    }"#,
    );
    let expected = json!({"enabled":"bool","packages":{
        "linux":{"version":"int","unused":"str"},
        "mac":{"version":"int","unused":"str"}
    }});
    assert_eq!(read(&w, &["info", "outputs", "--json"]), expected);
    let text = ok(w.cli(&["info", "outputs", "."]));
    assert!(
        text.contains("linux")
            && text
                .lines()
                .any(|l| l.contains("unused") && l.ends_with("str")),
        "{text}"
    );
    for path in ["yax.lock", "package.nix", "flake.nix", "flake.lock"] {
        assert!(!w.0.join(path).exists());
    }
}

#[test]
fn inspection_handles_empty_packages() {
    let w = Workspace::new();
    w.write("package.yax", "{ outputs: _ => {} }");
    assert_eq!(read(&w, &["info", "inputs", "--json"])["inputs"], json!({}));
    assert_eq!(read(&w, &["info", "outputs", "--json"]), json!({}));
    assert!(ok(w.cli(&["info", "inputs"])).contains("(none)"));
    assert!(ok(w.cli(&["info", "outputs"])).contains("(none)"));
}

#[test]
fn info_views_align_types_and_respect_output_mode() {
    let w = Workspace::new();
    w.write(
        "package.yax",
        r#"{
        inputs.a.path: "./dep",
        inputs.longer_name.follows: "a",
        outputs: _ => { x: 1, nested.value: true },
    }"#,
    );
    w.write("dep/package.yax", "{ outputs: _ => {} }");
    let help = ok(w.cli(&["info", "--help"]));
    assert!(help.contains("inputs") && help.contains("outputs"));
    let plain = ok(w.cli(&["info", "inputs"]));
    assert!(!plain.contains('\x1b'));
    let column = plain.lines().find_map(|line| line.find("Kind")).unwrap();
    for key in ["─ a ", "─ longer_name "] {
        let line = plain.lines().find(|line| line.contains(key)).unwrap();
        let (indent, _) = line.split_once("Yax").unwrap();
        assert_eq!(
            unicode_width::UnicodeWidthStr::width(indent),
            column,
            "{plain}"
        );
    }
    assert!(plain.contains("follows a"));
    for view in ["inputs", "outputs"] {
        let auto = ok(w.cli(&["info", view]));
        let never = ok(w.cli(&["info", view, "--color", "never"]));
        assert_eq!(auto, never);
        assert!(!never.contains('\x1b'));
        let color = ok(w.cli(&["info", "--color", "always", view]));
        assert!(color.contains("\x1b[") && color.contains("\x1b[0m"));
        let raw = ok(w.cli(&["info", view, "--color", "always", "--json"]));
        assert!(!raw.contains('\x1b'));
        assert_eq!(
            serde_json::from_str::<Value>(&raw).unwrap(),
            read(&w, &["info", "--json", view])
        );
    }
    let selected = ok(w.cli(&["info", "inputs", "a", "--color", "always"]));
    assert!(selected.contains("\x1b[") && selected.contains("Yax"));
}
