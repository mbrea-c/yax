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
    let unlocked = read(&w, &["info", "lib", "--package", "app", "--json"]);
    assert!(unlocked["locked"].is_null());
    assert!(!w.0.join("app/yax.lock").exists());
    ok(w.cli(&["lock", "app"]));
    let before = w.read("app/yax.lock");
    let root = read(&w, &["info", "--package", "app", "--json"]);
    assert_eq!(root["name"], "app");
    assert_eq!(root["version"], "1.2.3");
    assert_eq!(root["inputs"]["lib"]["kind"], "Yax");
    assert_eq!(root["inputs"]["alias"], json!({"follows":"lib"}));
    let nested = read(&w, &["info", "alias/util", "--package", "app", "--json"]);
    assert_eq!(nested["follows"], "lib/util");
    assert_eq!(nested["name"], "utils");
    assert!(
        nested["locked"]["nar_hash"]
            .as_str()
            .unwrap()
            .starts_with("sha256-")
    );
    let text = ok(w.cli(&["info", "--package", "app"]));
    assert!(
        text.contains("follows lib") && text.contains("my-lib"),
        "{text}"
    );
    fails(
        w.cli(&["info", "--package", "app", "lib/missing"]),
        "unknown input",
    );
    assert_eq!(w.read("app/yax.lock"), before);
    assert!(!w.0.join("app/flake.nix").exists());
}

#[test]
fn show_lists_dynamic_keys_and_types_without_forcing_the_values() {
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
    assert_eq!(read(&w, &["show", "--json"]), expected);
    let text = ok(w.cli(&["show", "."]));
    assert!(
        text.contains("linux") && text.contains("unused  str"),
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
    assert_eq!(read(&w, &["info", "--json"])["inputs"], json!({}));
    assert_eq!(read(&w, &["show", "--json"]), json!({}));
    assert!(ok(w.cli(&["info"])).contains("(none)"));
    assert!(ok(w.cli(&["show"])).contains("(none)"));
}
