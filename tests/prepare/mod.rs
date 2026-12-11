use crate::support::{Workspace, fails, ok, run};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn yax(w: &Workspace, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_yax"))
        .args(args)
        .current_dir(w.0.join("project"))
        .env("XDG_CACHE_HOME", w.0.join("cache"))
        .output()
        .unwrap()
}

fn eval(dir: &Path, reference: &str, attr: &str) -> String {
    ok(run(
        dir,
        "nix",
        &[
            "--extra-experimental-features",
            "nix-command flakes",
            "eval",
            "--offline",
            "--no-write-lock-file",
            "--json",
            &format!("{}#{attr}", reference.trim()),
        ],
    ))
}

#[test]
fn source_only_flake_caches_edits_assets_and_dynamically_discovered_modules() {
    let w = Workspace::new();
    w.write(
        "project/flake.yax",
        "{ outputs:(inputs)=>(import ./entry.nix); }",
    );
    w.write(
        "project/entry.nix",
        r#"{
      value = import ./modules/dynamic.nix;
      names = builtins.attrNames (builtins.readDir ./modules);
      data = builtins.readFile ./data.txt;
    }"#,
    );
    w.write("project/modules/dynamic.yax", "40 + 2");
    w.write("project/data.txt", "first");
    w.write("project/.gitignore", "ignored*\n");
    ok(run(&w.0.join("project"), "git", &["init", "--quiet"]));
    ok(run(&w.0.join("project"), "git", &["add", "."]));
    let first = ok(yax(&w, &["flake-ref"]));
    assert!(first.starts_with("path:"));
    assert_eq!(eval(&w.0, &first, "value").trim(), "42");
    assert_eq!(
        eval(&w.0, &first, "names").trim(),
        r#"["dynamic.nix","dynamic.yax"]"#
    );
    w.write("project/ignored.yax", "invalid syntax!");
    assert_eq!(first, ok(yax(&w, &["flake-ref", "."])));
    w.write("project/modules/dynamic.yax", "13");
    w.write("project/modules/new.yax", "true");
    w.write("project/data.txt", "second");
    let second = ok(yax(&w, &["flake-ref"]));
    assert_ne!(first, second);
    assert_eq!(eval(&w.0, &first, "value").trim(), "42");
    assert_eq!(eval(&w.0, &second, "value").trim(), "13");
    assert_eq!(eval(&w.0, &second, "data").trim(), r#""second""#);
    assert!(eval(&w.0, &second, "names").contains("new.nix"));
    fs::remove_file(w.0.join("project/modules/dynamic.yax")).unwrap();
    assert!(!eval(&w.0, &ok(yax(&w, &["flake-ref"])), "names").contains("dynamic"));
    for path in [
        "flake.nix",
        "modules/dynamic.nix",
        "modules/new.nix",
        "flake.lock",
    ] {
        assert!(!w.0.join("project").join(path).exists());
    }
}

#[test]
fn update_writes_source_lock_and_preserves_relative_source_only_input() {
    let w = Workspace::new();
    w.write(
        "project/flake.yax",
        r#"{ inputs.policy.url:"path:./policy"; outputs:(inputs)=>{ n:inputs.policy.lib.n; }; }"#,
    );
    w.write(
        "project/policy/flake.yax",
        "{ outputs:(inputs)=>{ lib.n:3; }; }",
    );
    let result = yax(&w, &["update"]);
    assert!(String::from_utf8_lossy(&result.stderr).contains("Added policy"));
    ok(result);
    let lock = w.read("project/flake.lock");
    assert!(
        lock.contains("./policy") && !lock.contains("/nix/store/") && !lock.contains("/cache/")
    );
    let update = yax(&w, &["update", "policy"]);
    assert!(String::from_utf8_lossy(&update.stderr).contains("Already up to date"));
    ok(update);
    assert_eq!(eval(&w.0, &ok(yax(&w, &["flake-ref"])), "n").trim(), "3");
    assert!(!w.0.join("project/.git").exists());
    assert!(!w.0.join("project/policy/flake.nix").exists());
    w.write("project/broken.yax", "unknown");
    fails(yax(&w, &["update"]), "unknown variable");
    assert_eq!(w.read("project/flake.lock"), lock);
}

#[test]
fn failed_preparation_preserves_native_files_and_confines_yax_imports() {
    let w = Workspace::new();
    w.write("project/flake.yax", "{ outputs:(i)=>{}; }");
    w.write("project/flake.nix", "# maintained by hand\n{}");
    fails(yax(&w, &["flake-ref"]), "hand-written");
    assert_eq!(w.read("project/flake.nix"), "# maintained by hand\n{}");
    fs::remove_file(w.0.join("project/flake.nix")).unwrap();
    w.write("project/other.yax", "import ../outside.yax");
    fails(yax(&w, &["flake-ref"]), "outside the prepared flake");
    assert!(!w.0.join("project/flake.nix").exists());
}
