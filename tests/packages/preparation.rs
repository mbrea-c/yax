use crate::support::{Workspace, fails, ok, run};
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

fn evaluator_probe(w: &Workspace) -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap();
    let bin = w.0.join("bin");
    for name in ["nix", "nix-instantiate"] {
        let real = std::env::split_paths(&path)
            .map(|p| p.join(name))
            .find(|p| p.is_file())
            .unwrap();
        let file = format!("bin/{name}");
        w.write(
            &file,
            &format!(
                r#"#!/bin/sh
case " $* " in
  *' --pure-eval '*|*' --impure --json --file - '*) echo eval >> "$PROBE" ;;
  *' store add-path '*) echo store >> "$PROBE" ;;
esac
exec "{}" "$@"
"#,
                real.display()
            ),
        );
        fs::set_permissions(w.0.join(file), fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap()
}

#[test]
fn two_hosts_reuse_option_declarations_and_recheck_a_changed_provider() {
    let w = Workspace::new();
    let path = evaluator_probe(&w);
    let repo = w.0.join("provider");
    fs::create_dir(&repo).unwrap();
    ok(run(&repo, "git", &["init", "-q"]));
    let url = format!("git+file://{}", repo.display());
    let pin = |kind: &str| {
        w.write(
            "provider/flake.nix",
            &r#"{ outputs = _: { lib.nixosSystem = { modules }: let
            opt = name: { _type = "option"; type = { inherit name; }; };
            cfg = builtins.foldl' (a: m: a // (m {lib.mkForce = x: x;}).config) {} modules;
            in { options = {
                programs.zsh.enable = opt "KIND"; a = opt "bool"; b = opt "bool"; sink = opt "bool";
                dependent = opt (if cfg.programs.zsh.enable then "str" else "bool");
            }; };
        }; }"#
                .replace("KIND", kind),
        );
        ok(run(&repo, "git", &["add", "flake.nix"]));
        ok(run(
            &repo,
            "git",
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                kind,
            ],
        ));
        let rev = ok(run(&repo, "git", &["rev-parse", "HEAD"]));
        let meta = ok(run(
            &repo,
            "nix",
            &[
                "--extra-experimental-features",
                "nix-command flakes",
                "flake",
                "metadata",
                "--offline",
                "--json",
                &format!("{url}?rev={}", rev.trim()),
            ],
        ));
        let mut locked =
            serde_json::from_str::<serde_json::Value>(&meta).unwrap()["locked"].clone();
        // flake metadata includes private fetcher state which flake.lock omits.
        locked.as_object_mut().unwrap().remove("__final");
        locked
    };
    let check =
        |dir: &str, enabled: bool, rhs: &str, provider: &serde_json::Value, plugin: &str| {
            w.write(
                &format!("{dir}/package.yax"),
                &format!(
                    r#"module Host({{ config, ... }}) {{
            programs.zsh.enable: {enabled}, sink: {rhs},
        }}
        {{ inputs.platform: {{kind: "flake", url: "{url}"}},
           inputs.plugin: {{kind: "flake", url: "github:unused/plugin"}},
           outputs: inputs => {{ machine: inputs.platform.lib.nixosSystem({{modules: [Host]}}) }},
        }}"#
                ),
            );
            let lock = serde_json::json!({"version":1, "pins":{}, "locals":{},
            "bindings": {"":{"platform":"platform","plugin":"plugin"}},
            "nix":{"version":7,"root":"root","nodes":{
                "root":{"inputs":{"platform":"platform","plugin":"plugin"}},
                "platform":{"locked":provider},
                "plugin":{"locked":{"type":"path","path":plugin}}
            }}});
            w.write(&format!("{dir}/yax.lock"), &lock.to_string());
            w.write("calls", "");
            Command::new(env!("CARGO_BIN_EXE_yax"))
                .current_dir(w.0.join(dir))
                .env("XDG_CACHE_HOME", w.0.join("cache"))
                .env("PATH", &path)
                .env("PROBE", w.0.join("calls"))
                .arg("check")
                .output()
                .unwrap()
        };
    let boolean = pin("bool");
    ok(check(
        "first",
        true,
        "config.a == config.b",
        &boolean,
        "/unused-a",
    ));
    assert!(!w.read("calls").is_empty());
    ok(check("second", false, "config.b", &boolean, "/unused-b"));
    assert_eq!(w.read("calls"), "");
    // A new declaration must still be checked, even alongside cached siblings.
    fails(
        check("second", false, "config.unknown", &boolean, "/unused-b"),
        "unknown",
    );
    assert!(w.read("calls").contains("eval"));
    ok(check(
        "second",
        false,
        "config.b == config.dependent",
        &boolean,
        "/unused-b",
    ));
    // Rebinding this cached subset to the other host changes its actual type.
    fails(
        check("first", true, "config.dependent", &boolean, "/unused-a"),
        "expects bool",
    );
    assert!(w.read("calls").contains("eval"));
    let string = pin("str");
    fails(
        check("second", false, "config.b", &string, "/unused-b"),
        "expects str",
    );
    assert!(w.read("calls").contains("eval"));
}

#[test]
fn native_preparation_caches_checked_snapshots_and_batches_keyed_options() {
    let w = Workspace::new();
    let src = r#"module Machine {
      mounts.root.label: "root",
      mounts.boot.label: "boot",
      mounts.home.label: "home",
      other.backup.enabled: true,
    }
    { inputs.helper.path: "../helper",
      outputs: _ => evalModulesWith(import ./eval.nix, { modules: [Machine] }),
    }"#;
    w.write("project/package.yax", src);
    w.write("helper/package.yax", "{ outputs: _ => { v: 1 } }");
    w.write(
        "project/eval.nix",
        r#"_: let
      option = type: { _type = "option"; inherit type; };
      keyed = fields: option { name = "attrsOf"; nestedTypes.elemType = rec {
        name = "submodule"; getSubModules = []; substSubModules = _: { getSubOptions = _: fields; };
      }; };
    in { options.mounts = keyed { label = option (import ./label.nix); };
         options.other = keyed { enabled = option { name = "bool"; }; }; }"#,
    );
    let label = r#"{ name = "strMatching"; functor.payload.pattern = "[a-z]+";
        check = s: builtins.match "[a-z]+" s != null; }"#;
    w.write("project/label.nix", label);
    let root = w.0.join("project");
    ok(run(&root, "git", &["init", "-q"]));
    ok(run(&root, "git", &["add", "."]));
    let path = evaluator_probe(&w);
    let prepare = |ty: &str| {
        w.write("calls", "");
        Command::new(env!("CARGO_BIN_EXE_yax"))
            .current_dir(&root)
            .env("PATH", &path)
            .env("PROBE", w.0.join("calls"))
            .env("YAX_MOUNT_TYPE", ty)
            .env("XDG_CACHE_HOME", w.0.join("cache"))
            .arg("flake-ref")
            .output()
            .unwrap()
    };
    let first = ok(prepare("str"));
    // Root plus one shared evaluation for three mounts and a *different*
    // submodule type. Each member retains its own option declarations.
    assert_eq!(w.read("calls"), "eval\neval\nstore\n");
    assert_eq!(first, ok(prepare("str")));
    assert_eq!(w.read("calls"), "");
    w.write("project/untracked.txt", "asset");
    let edited = ok(prepare("str"));
    assert_ne!(first, edited);
    assert_eq!(w.read("calls"), "store\n"); // option cache survived relocation
    w.write("helper/package.yax", "{ outputs: _ => { v: 2 } }");
    assert_ne!(edited, ok(prepare("str")));
    assert_eq!(w.read("calls"), "store\n");
    w.write(
        "project/package.yax",
        &src.replace(r#"label: "boot""#, r#"label: "9""#),
    );
    fails(prepare("str"), "mounts.boot.label rejects literal");
    w.write("project/package.yax", src);
    w.write("project/label.nix", r#"{ name = "bool"; }"#);
    fails(prepare("str"), "expects bool");
    w.write(
        "project/label.nix",
        r#"{ name = builtins.getEnv "YAX_MOUNT_TYPE"; }"#,
    );
    ok(prepare("str"));
    fails(prepare("bool"), "expects bool");
    assert!(!root.join("flake.nix").exists());
}
