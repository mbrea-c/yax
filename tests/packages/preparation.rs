use crate::support::{Workspace, fails, ok, run};
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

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
    let prepare = |ty: &str| {
        w.write("calls", "");
        Command::new(env!("CARGO_BIN_EXE_yax"))
            .current_dir(&root)
            .env(
                "PATH",
                std::env::join_paths(
                    std::iter::once(bin.clone()).chain(std::env::split_paths(&path)),
                )
                .unwrap(),
            )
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
