mod inspect;
mod preparation;
use crate::support::{Workspace, fails, ok, run};
use serde_json::{Value, json};
use std::{fs, path::Path};

pub(super) fn eval(dir: &Path, ref_: &str, attr: &str) -> Value {
    let text = ok(run(
        dir,
        "nix",
        &[
            "--extra-experimental-features",
            "nix-command flakes",
            "eval",
            "--offline",
            "--no-write-lock-file",
            "--json",
            &format!("{ref_}#{attr}"),
        ],
    ));
    serde_json::from_str(&text).unwrap()
}
fn fleet(w: &Workspace) {
    w.write(
        "policy/package.yax",
        "pub mod contracts; { outputs: i => { lib.ssh: import pkg/ssh.yax; }; }",
    );
    w.write("policy/contracts.yax", "pub mod ssh; mod hidden;");
    w.write("policy/contracts/hidden.yax", "pub type Secret = str;");
    w.write(
        "policy/contracts/ssh.yax",
        "pub interface Options { port: int; } type Secret = int;",
    );
    w.write(
        "policy/ssh.yax",
        "import type { Options } from pkg::contracts::ssh; opt: dyn Options => opt.port",
    );
    w.write("package.yax",r#"{inputs.policy.path:"./policy"; export.flake:true; outputs:{policy,...}=>{value:policy.lib.ssh({port:22;});};}"#);
}
#[test]
fn typed_inputs_work_without_a_type_import_and_missing_exports_report_the_import() {
    let w = Workspace::new();
    fleet(&w);
    let root = w.read("package.yax");
    assert!(ok(w.cli(&["check"])).contains("value: int"));
    w.write("package.yax", &root.replace("port:22", "port:\"bad\""));
    fails(w.cli(&["check"]), "field port: expected int, found str");
    for (path, name) in [("ssh", "Secret"), ("hidden", "Secret"), ("ssh", "Missing")] {
        w.write(
            "package.yax",
            &format!("import type {{ {name} }} from input::policy::contracts::{path};\n{root}"),
        );
        assert!(!w.cli(&["check"]).status.success());
    }
    w.write(
        "package.yax",
        &format!("import type {{ Options }} from ./policy/contracts/ssh.yax;\n{root}"),
    );
    fails(w.cli(&["check"]), "module path");
}
#[test]
fn source_only_export_relocates_assets_and_verifies_publication() {
    let w = Workspace::new();
    fleet(&w);
    w.write("policy/config.nix", "{n=42;}");
    w.write("policy/assets/icon.txt", "icon");
    w.write(
        "policy/sub/settings.yax",
        "{ n:(import pkg/config.nix).n; icon:pkg/assets/icon.txt; }",
    );
    let policy = w.read("policy/package.yax").replace(
        "lib.ssh:",
        "lib.settings:import ./sub/settings.yax; lib.ssh:",
    );
    w.write("policy/package.yax", &policy);
    let root = w
        .read("package.yax")
        .replace("value:policy", "settings:policy.lib.settings; value:policy");
    w.write("package.yax", &root);
    fs::create_dir(w.0.join("out")).unwrap();
    ok(w.cli(&[
        "compile",
        "policy/sub/settings.yax",
        "-o",
        "out/relocated.nix",
    ]));
    assert_eq!(
        w.eval("builtins.readFile (import ./out/relocated.nix).icon"),
        json!("icon")
    );
    ok(w.cli(&["lock"]));
    ok(w.cli(&["export", "-o", "release"]));
    assert!(!w.0.join("policy/package.nix").exists());
    ok(w.cli(&["export", "-o", "release", "--check"]));
    fs::rename(w.0.join("release"), w.0.join("moved")).unwrap();
    assert_eq!(eval(&w.0, "path:./moved", "settings.n"), json!(42));
    assert_eq!(eval(&w.0, "path:./moved", "value"), json!(22));
    assert!(
        !w.0.join("moved/yax-packages/p706f6c696379/contracts.nix")
            .exists()
    );
    // A package may also publish the generated tree in its own checkout.
    ok(w.cli(&["compile"]));
    ok(w.cli(&["compile", "--check"]));
    w.write("yax-interface.json", "{}");
    fails(w.cli(&["compile", "--check"]), "stale");
    ok(w.cli(&["compile"]));
    ok(w.cli(&["compile", "--check"]));
}
#[test]
fn manifest_evaluation_forces_only_demanded_metadata() {
    let w = Workspace::new();
    fleet(&w);
    let root = w
        .read("package.yax")
        .replace("\"./policy\"", "if true then locate(\"policy\") else loop");
    w.write(
        "package.yax",
        &format!(r#"let loop=loop; locate=name=>"./${{name}}"; in {root}"#),
    );
    ok(w.cli(&["lock"]));
    w.write(
        "package.yax",
        &w.read("package.yax").replace("if true", "if false"),
    );
    fails(w.cli(&["lock"]), "recursion");
}
#[test]
fn manifest_operators_and_methods_find_the_same_input_as_the_checker() {
    let w = Workspace::new();
    fleet(&w);
    let manifest = w.read("package.yax").replace(
        "\"./policy\"",
        r#"if (["p"] ++ ["olicy"]):length() == 2 then "./" + "POLICY":replaceStrings(["POLICY"], ["policy"]) else null"#,
    );
    w.write("package.yax", &manifest);
    ok(w.cli(&["lock"]));
    ok(w.cli(&["check"]));
}

#[test]
fn follows_checks_the_callers_used_signature_including_return_types() {
    let w = Workspace::new();
    w.write("provider/package.yax",r#"{inputs.helper.path:"../original"; outputs:{helper,...}=>{lib.n:helper.lib.parse("42");};}"#);
    w.write(
        "original/package.yax",
        "{outputs:i=>{lib.parse:s: str=>42;lib.unrelated:true;};}",
    );
    w.write("other/package.yax", "{outputs:i=>{lib.parse:s: str=>99;};}");
    w.write("package.yax",r#"{inputs.provider:{path:"./provider";inputs.helper.follows:"other";};inputs.other.path:"./other";outputs:i=>{n:i.provider.lib.n;};}"#);
    ok(w.cli(&["lock"]));
    let reference = ok(w.cli(&["flake-ref"]));
    assert_eq!(eval(&w.0, reference.trim(), "n"), json!(99));
    let lock = w.read("yax.lock");
    w.write(
        "other/package.yax",
        r#"{outputs:i=>{lib.parse:s: str=>"wrong";};}"#,
    );
    fails(
        w.cli(&["update"]),
        "incompatible replacement for helper.lib.parse",
    );
    assert_eq!(w.read("yax.lock"), lock);
}

#[test]
fn package_self_inputs_and_outputs_follow_each_instances_bindings() {
    let w = Workspace::new();
    w.write("base/package.yax", "{outputs: _ => {n: 42}}");
    w.write("other/package.yax", "{outputs: _ => {n: 77}}");
    w.write(
        "provider/package.yax",
        r#"{
      inputs.helper.path: "../base",
      outputs: args => {
        n: input::self.inputs.helper.n,
        viaArgs: args.self.outputs.n,
        names: builtins.attrNames(args.self.inputs),
      },
    }"#,
    );
    w.write(
        "package.yax",
        r#"{
      inputs.other.path: "./other",
      inputs.provider: {path: "./provider", inputs.helper.follows: "other"},
      outputs: i => { probe: [
        i.provider.viaArgs, input::self.inputs.provider.n, i.provider.inputs.helper.n,
        i.provider.outputs.n, i.provider.names, builtins.attrNames(input::self.inputs)
      ] },
    }"#,
    );
    ok(w.cli(&["lock"]));
    let reference = ok(w.cli(&["flake-ref"]));
    assert_eq!(
        eval(&w.0, reference.trim(), "probe"),
        json!([77, 77, 77, 77, ["helper"], ["other", "provider"]])
    );
}

#[test]
fn package_preparation_accepts_a_symlinked_temp_directory() {
    let w = Workspace::new();
    let root = w.0.join("project");
    w.write("project/package.yax", "{outputs: _ => {n: 42}}");
    fs::create_dir(w.0.join("physical")).unwrap();
    let tmp = w.0.join("link");
    std::os::unix::fs::symlink(w.0.join("physical"), &tmp).unwrap();
    let reference = ok(std::process::Command::new(env!("CARGO_BIN_EXE_yax"))
        .current_dir(&root)
        .env("TMPDIR", &tmp)
        .arg("flake-ref")
        .output()
        .unwrap());
    assert_eq!(eval(&root, reference.trim(), "n"), json!(42));
}

#[test]
fn downstream_evaluators_inherit_transitive_option_type_adapters() {
    let w = Workspace::new();
    w.write(
        "provider/types.nix",
        "_: { customFlag = _: {name = \"bool\";}; }",
    );
    w.write(
        "provider/package.yax",
        r#"{package.optionTypes: ./types.nix, outputs: _ => {}}"#,
    );
    w.write(
        "middle/package.yax",
        r#"{inputs.provider.path: "../provider", outputs: _ => {}}"#,
    );
    w.write(
        "eval.nix",
        "_: { options.enabled = { _type = \"option\"; type.name = \"customFlag\"; }; }",
    );
    let src = r#"module Config { enabled: true }
        { inputs.middle.path: "./middle", outputs: _ => evalModulesWith(import ./eval.nix, {modules: [Config]}) }"#;
    w.write("package.yax", src);
    ok(w.cli(&["lock"]));
    ok(w.cli(&["check"]));
    w.write("package.yax", &src.replace("enabled: true", "enabled: 3"));
    fails(w.cli(&["check"]), "expects bool");

    // The same provider reached twice is still a single declaration.
    let diamond = src.replace(
        "inputs.middle.path:",
        r#"inputs.direct.path: "./provider", inputs.middle.path:"#,
    );
    w.write("package.yax", &diamond);
    ok(w.cli(&["lock"]));

    w.write(
        "second/package.yax",
        r#"{package.optionTypes: ./types.nix, outputs: _ => {}}"#,
    );
    w.write(
        "second/types.nix",
        "_: {customFlag = _: {name = \"str\";};}",
    );
    let conflict = src.replace(
        "inputs.middle.path:",
        r#"inputs.second.path: "./second", inputs.middle.path:"#,
    );
    w.write("package.yax", &conflict);
    fails(
        w.cli(&["lock"]),
        "conflicting option type adapters for customFlag",
    );
    w.write("selected.nix", "_: {customFlag = _: {name = \"bool\";};}");
    w.write(
        "package.yax",
        &conflict.replace(
            "inputs.middle.path:",
            "package.optionTypes: ./selected.nix, inputs.middle.path:",
        ),
    );
    ok(w.cli(&["lock"]));
}

fn tag(w: &Workspace, version: &str, n: i32) {
    let git = w.0.join("library");
    w.write(
        "library/package.yax",
        &format!(r#"{{package.version:"{version}"; outputs:i=>{{lib.n:{n};}};}}"#),
    );
    ok(run(&git, "git", &["add", "package.yax"]));
    ok(run(
        &git,
        "git",
        &[
            "-c",
            "user.name=Yax",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            version,
        ],
    ));
    ok(run(&git, "git", &["tag", &format!("v{version}")]));
}
#[test]
fn git_diamonds_unify_compatible_versions_and_keep_locked_revisions() {
    let w = Workspace::new();
    fs::create_dir(w.0.join("library")).unwrap();
    ok(run(&w.0.join("library"), "git", &["init", "--quiet"]));
    tag(&w, "1.1.0", 1);
    tag(&w, "1.9.0", 9);
    for (p, v) in [("left", "^1"), ("right", "~1.1")] {
        w.write(&format!("{p}/package.yax"),&format!(r#"{{inputs.lib:{{git:"../library";version:"{v}";}};outputs:i=>{{v:i.lib.lib.n;}};}}"#));
    }
    w.write("package.yax",r#"{inputs.left.path:"./left";inputs.right.path:"./right";outputs:i=>{values:[i.left.v,i.right.v];};}"#);
    ok(w.cli(&["lock"]));
    let lock: Value = serde_json::from_str(&w.read("yax.lock")).unwrap();
    assert_eq!(lock["pins"]["left/lib"]["version"], "1.1.0");
    assert_eq!(
        lock["bindings"]["left"]["lib"],
        lock["bindings"]["right"]["lib"]
    );
    tag(&w, "1.1.3", 3);
    ok(w.cli(&["lock"]));
    assert_eq!(
        lock,
        serde_json::from_str::<Value>(&w.read("yax.lock")).unwrap()
    );
    ok(w.cli(&["update"]));
    let r = ok(w.cli(&["flake-ref"]));
    assert_eq!(eval(&w.0, r.trim(), "values"), json!([3, 3]));
    tag(&w, "2.0.0", 2);
    w.write(
        "right/package.yax",
        &w.read("right/package.yax").replace("~1.1", "^2"),
    );
    ok(w.cli(&["update"]));
    let r = ok(w.cli(&["flake-ref"]));
    assert_eq!(eval(&w.0, r.trim(), "values"), json!([9, 2]));
    w.write(
        "right/package.yax",
        &w.read("right/package.yax")
            .replace("version:", "shared:true;version:"),
    );
    let out = w.cli(&["update"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("left/lib") && err.contains("right/lib"),
        "{err}"
    );
}

#[test]
fn shared_branch_and_range_select_the_same_revision() {
    let w = Workspace::new();
    let repo = w.0.join("library");
    fs::create_dir(&repo).unwrap();
    ok(run(&repo, "git", &["init", "--quiet"]));
    tag(&w, "1.0.0", 1);
    ok(run(&repo, "git", &["branch", "stable"]));
    tag(&w, "1.2.0", 2);
    w.write(
        "child/package.yax",
        r#"{inputs.lib:{git:"../library";version:"^1";};outputs:i=>{v:i.lib.lib.n;};}"#,
    );
    w.write("package.yax", r#"{inputs.child.path:"./child";inputs.lib:{git:"./library";branch:"stable";shared:true;};outputs:i=>{values:[i.lib.lib.n,i.child.v];};}"#);
    ok(w.cli(&["lock"]));
    let lock: Value = serde_json::from_str(&w.read("yax.lock")).unwrap();
    assert_eq!(lock["pins"]["child/lib"]["version"], "1.0.0");
    assert_eq!(lock["pins"]["lib"]["rev"], lock["pins"]["child/lib"]["rev"]);

    let head = ok(run(&repo, "git", &["rev-parse", "HEAD"]));
    w.write(
        "child/package.yax",
        &w.read("child/package.yax")
            .replace("version:\"^1\"", &format!("rev:\"{}\"", head.trim())),
    );
    let out = w.cli(&["update"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("lib requires stable") && err.contains("child/lib requires"),
        "{err}"
    );
    assert_eq!(
        lock,
        serde_json::from_str::<Value>(&w.read("yax.lock")).unwrap()
    );
}

#[test]
fn native_flake_inputs_honor_transitive_bindings_and_trusted_function_signatures() {
    let w = Workspace::new();
    w.write("old/flake.nix", "{ outputs=i:{lib.n=1;}; }");
    w.write("new/flake.nix", "{ outputs=i:{lib.n=2;}; }");
    w.write(
        "inventory/flake.nix",
        r#"{ inputs.source.url="path:../old"; outputs={source,...}:{lib.add = x: source.lib.n + x;}; }"#,
    );
    w.write(
        "inventory-types.yax",
        "interface Library { add: int -> int; } pub interface Outputs { lib: dyn Library; }",
    );
    let root = r#"{inputs.inventory:{kind:"flake";url:"path:./inventory";trusted:"./inventory-types.yax";inputs.source.follows:"shared";};inputs.shared:{kind:"flake";url:"path:./new";};outputs:{inventory,...}=>{n:inventory.lib.add(40);};}"#;
    w.write("package.yax", root);
    ok(w.cli(&["lock"]));
    assert_eq!(ok(w.cli(&["check"])).trim(), "{ n: int }");
    ok(w.cli(&["export", "-o", "release"]));
    assert_eq!(eval(&w.0, "path:./release", "n"), json!(42));
    w.write("package.yax", &root.replace("add(40)", "add(true)"));
    fails(w.cli(&["check"]), "expected int, found bool");
}

#[test]
fn follows_descendants_of_external_flakes_without_repinning() {
    let w = Workspace::new();
    w.write("nested/leaf/flake.nix", "{ outputs = _: { value = 42; }; }");
    w.write(
        "nested/provider/flake.nix",
        r#"{ inputs.leaf.url = "path:../leaf"; outputs = _: {}; }"#,
    );
    w.write(
        "consumer/flake.nix",
        r#"{ inputs.leaf.url = "path:../unused"; outputs = i: { inherit (i.leaf) value; }; }"#,
    );
    // The external provider lives inside a native input, so its published
    // Nix input name is different from its Yax path.
    w.write(
        "nested/package.yax",
        r#"{
        inputs.origin: { kind: "flake", path: "./provider" },
        inputs.inner.follows: "origin/leaf",
        outputs: i => { value: i.inner.value, scale: x: float => x + 0.5 },
    }"#,
    );
    let root = r#"{
        inputs.nested.path: { here: "./nested" }.${"here"},
        inputs.alias.follows: "nested/origin/leaf",
        inputs.consumer: { kind: "flake", path: "./consumer", inputs.leaf.follows: "alias" },
        outputs: i => { values: [i.alias.value, i.consumer.value, i.nested.value], scale: i.nested.scale(1e0) },
    }"#;
    w.write("package.yax", root);
    ok(w.cli(&["lock"]));
    let lock: Value = serde_json::from_str(&w.read("yax.lock")).unwrap();
    let root_inputs = &lock["nix"]["nodes"]["root"]["inputs"];
    let info: Value = serde_json::from_str(&ok(w.cli(&["info", "inputs", "--json"]))).unwrap();
    assert_eq!(info["inputs"]["alias"]["follows"], "nested/origin/leaf");
    assert_eq!(
        info["inputs"]["consumer"]["inputs"]["leaf"]["follows"],
        "alias"
    );
    let leaf: Value =
        serde_json::from_str(&ok(w.cli(&["info", "inputs", "consumer/leaf", "--json"]))).unwrap();
    assert_eq!(leaf["follows"], "nested/origin/leaf");
    assert_eq!(leaf["locked"]["type"], "path");
    let path = root_inputs["alias"].as_array().unwrap();
    assert_eq!(path[1], "leaf");
    assert!(root_inputs.get(path[0].as_str().unwrap()).is_some());
    assert_eq!(
        lock["nix"]["nodes"][root_inputs["consumer"].as_str().unwrap()]["inputs"]["leaf"],
        json!(["alias"])
    );
    ok(w.cli(&["update", "alias"]));
    let reference = ok(w.cli(&["flake-ref"]));
    assert_eq!(eval(&w.0, reference.trim(), "values"), json!([42, 42, 42]));
    assert_eq!(eval(&w.0, reference.trim(), "scale"), json!(1.5));
    w.write("package.yax", &root.replace("scale(1e0)", "scale(1)"));
    fails(w.cli(&["check"]), "expected float, found int");
    w.write(
        "package.yax",
        &root.replace("nested/origin/leaf", "nested/origin/absent"),
    );
    fails(w.cli(&["lock"]), "absent");
    assert_eq!(
        serde_json::from_str::<Value>(&w.read("yax.lock")).unwrap(),
        lock
    );
}

#[test]
fn named_git_update_rechecks_uses_and_preserves_a_working_lock_on_failure() {
    let w = Workspace::new();
    let git = w.0.join("library");
    fs::create_dir_all(git.join("sub")).unwrap();
    ok(run(&git, "git", &["init", "-q", "-b", "main"]));
    let commit = |message: &str| {
        ok(run(&git, "git", &["add", "sub/package.yax"]));
        ok(run(
            &git,
            "git",
            &[
                "-c",
                "user.name=Yax",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                message,
            ],
        ));
    };
    w.write("library/sub/package.yax", "{outputs:i=>{f:n: int=>n;};}");
    commit("integer");
    let rev = ok(run(&git, "git", &["rev-parse", "HEAD"]));
    w.write("package.yax",&format!(r#"{{inputs.lib:{{git:"./library";dir:"sub";branch:"main";}};inputs.fixed:{{git:"./library";dir:"sub";rev:"{}";}};outputs:i=>{{n:i.lib.f(42);m:i.fixed.f(7);}};}}"#,rev.trim()));
    ok(w.cli(&["lock"]));
    let lock = w.read("yax.lock");
    w.write("library/sub/package.yax", "{outputs:i=>{f:n: str=>n;};}");
    commit("string");
    ok(w.cli(&["check"]));
    let failure = w.cli(&["update", "lib"]);
    assert!(!String::from_utf8_lossy(&failure.stderr).contains("Updated lib"));
    fails(failure, "expected str, found int");
    assert_eq!(w.read("yax.lock"), lock);
    w.write(
        "package.yax",
        &w.read("package.yax").replace("lib.f(42)", "lib.f(\"yes\")"),
    );
    let updated = w.cli(&["update", "lib"]);
    let new_rev = ok(run(&git, "git", &["rev-parse", "HEAD"]));
    let summary = format!("Updated lib {} → {}", &rev[..9], &new_rev[..9]);
    assert!(String::from_utf8_lossy(&updated.stderr).contains(&summary));
    assert!(ok(updated).is_empty());
    let unchanged = w.cli(&["update", "lib"]);
    assert!(String::from_utf8_lossy(&unchanged.stderr).contains("Already up to date"));
    ok(unchanged);
    let quiet = w.cli(&["update", "-q", "lib"]);
    assert!(quiet.stderr.is_empty());
    assert!(ok(quiet).is_empty());
    let pins: Value = serde_json::from_str(&w.read("yax.lock")).unwrap();
    assert_ne!(pins["pins"]["lib"]["rev"], pins["pins"]["fixed"]["rev"]);
    ok(w.cli(&["check"]));
}

#[test]
fn update_reports_nix_flake_revisions_by_their_package_input_path() {
    let w = Workspace::new();
    let repo = w.0.join("upstream");
    fs::create_dir(&repo).unwrap();
    ok(run(&repo, "git", &["init", "-qb", "main"]));
    let commit = |value| {
        w.write(
            "upstream/flake.nix",
            &format!("{{ outputs = _: {{ n = {value}; }}; }}"),
        );
        ok(run(&repo, "git", &["add", "flake.nix"]));
        ok(run(
            &repo,
            "git",
            &[
                "-c",
                "user.name=Yax",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                "flake",
            ],
        ));
        ok(run(&repo, "git", &["rev-parse", "HEAD"]))
            .trim()
            .to_owned()
    };
    let set_input = |rev: &str| {
        w.write("helper/package.yax", &format!(
            r#"{{ inputs.provider: {{kind: "flake", url: "git+file://{}?rev={rev}"}}, outputs: i => {{ n: i.provider.n }} }}"#, repo.display()));
    };
    w.write(
        "package.yax",
        r#"{ inputs.helper.path: "./helper", outputs: i => { n: i.helper.n } }"#,
    );
    let old = commit(1);
    set_input(&old);
    ok(w.cli(&["lock"]));

    let new = commit(2);
    set_input(&new);
    let result = w.cli(&["update", "helper/provider"]);
    let log = String::from_utf8_lossy(&result.stderr);
    assert!(
        log.contains(&format!(
            "Updated helper/provider {} → {}",
            &old[..9],
            &new[..9]
        )),
        "{log}"
    );
    ok(result);
    let again = w.cli(&["update", "helper/provider"]);
    assert!(String::from_utf8_lossy(&again.stderr).contains("Already up to date"));
    ok(again);

    w.write("helper/package.yax", "{outputs: _ => { n: 3 }}");
    let removed = w.cli(&["update"]);
    assert!(
        String::from_utf8_lossy(&removed.stderr)
            .contains(&format!("Removed helper/provider {}", &new[..9]))
    );
    ok(removed);
}

#[test]
fn imported_interfaces_keep_structural_methods_and_public_reexports() {
    let w = Workspace::new();
    w.write("policy/contracts.yax","pub interface Port { base: int; at(self, n: int): int = self.base + n; }\n{ make: n: int => Port { base: n; }; }");
    w.write("policy/package.yax","mod contracts; pub import type { Port } from pkg::contracts; {outputs:i=>{make:(import ./contracts.yax).make;};}");
    w.write("package.yax",r#"import type { Port } from input::policy;
        {inputs.policy.path:"./policy";outputs:i=>let h=i.policy.make(40) as dyn Port; in {n:h:at(2);};}"#);
    ok(w.cli(&["lock"]));
    let r = ok(w.cli(&["flake-ref"]));
    assert_eq!(eval(&w.0, r.trim(), "n"), json!(42));
    w.write(
        "package.yax",
        &w.read("package.yax")
            .replace("from input::policy;", "from input::policy::contracts;"),
    );
    fails(w.cli(&["check"]), "unknown public module");
}
#[test]
fn generic_interfaces_and_values_cross_a_package_boundary() {
    let w = Workspace::new();
    w.write(
        "lib/package.yax",
        r#"pub mod types; {outputs:i=>{id:<T>(x:T)=>x}}"#,
    );
    w.write(
        "lib/types.yax",
        "pub interface Theme<T> { light:T, dark:T }",
    );
    let root = r#"import type { Theme } from input::lib::types;
        { inputs.lib.path:"./lib", outputs:i=>{
          theme:i.lib.id(Theme<int>{light:7,dark:4}).dark,
          label:i.lib.id("ok"),
        } }"#;
    w.write("package.yax", root);
    ok(w.cli(&["lock"]));
    let reference = ok(w.cli(&["flake-ref"]));
    assert_eq!(eval(&w.0, reference.trim(), "theme"), json!(4));
    assert_eq!(eval(&w.0, reference.trim(), "label"), json!("ok"));
    w.write("package.yax", &root.replace("dark:4", "dark:false"));
    fails(w.cli(&["check"]), "expected");
}
#[test]
fn dependency_discovery_uses_generic_defaults_and_collection_methods() {
    let w = Workspace::new();
    w.write("lib/package.yax", "{ outputs:i=>{answer:42} }");
    w.write(
        "package.yax",
        r#"
        interface Location<T> { value:T, path<U>(self,f:T -> U):U=f(self.value) }
        interface Local extends Location<str> {}
        let identity=<T>(x:T)=>x; entry=Local { value:"./lib" };
        in { inputs.lib.path: [entry:path(identity)]:fold("",(acc,path)=>path),
             outputs:i=>{answer:i.lib.answer} }
    "#,
    );
    ok(w.cli(&["lock"]));
    let reference = ok(w.cli(&["flake-ref"]));
    assert_eq!(eval(&w.0, reference.trim(), "answer"), json!(42));
}

#[test]
fn published_nominal_types_link_implementations_from_the_owning_package() {
    let w = Workspace::new();
    w.write(
        "lib/package.yax",
        "pub mod api; mod methods; {outputs:i=>{}}",
    );
    w.write(
        "lib/api.yax",
        "pub struct Host {name:str} pub interface Backend { endpoint(self):str, address(self):str=self:endpoint() }",
    );
    w.write("lib/methods.yax","import type {Host, Backend} from pkg::api; impl Backend for Host { endpoint(self):str=self.name }");
    let root = r#"import type {Host,Backend} from input::lib::api;
        {inputs.lib.path:"./lib",outputs:i=>let host=Host{name:"dev"}; in {a:host:endpoint(),b:Backend::endpoint(host),c:(host as dyn Backend):endpoint(),d:host:address(),e:Backend{endpoint(self):str="dev"}:address()}}"#;
    w.write("package.yax", root);
    ok(w.cli(&["lock"]));
    let r = ok(w.cli(&["flake-ref"]));
    for k in ["a", "b", "c", "d", "e"] {
        assert_eq!(eval(&w.0, r.trim(), k), json!("dev"));
    }
    w.write(
        "package.yax",
        &root.replace(
            "{inputs.lib.path",
            "impl Host { f(self):int=1 } {inputs.lib.path",
        ),
    );
    fails(w.cli(&["check"]), "owned by this package");
}

#[test]
fn manifest_methods_can_select_a_dependency_lazily() {
    let w = Workspace::new();
    w.write("lib/package.yax", "{outputs:i=>{answer:42}}");
    w.write("package.yax",r#"interface Locator { path(self):str } enum Source { Local {dir:str} }
        impl Locator for Source {path(self):str=self.dir}
        let src=Source::Local{dir:"./lib"}; in {inputs.lib.path:Locator::path(src), outputs:i=>{answer:i.lib.answer}}"#);
    ok(w.cli(&["lock"]));
    let r = ok(w.cli(&["flake-ref"]));
    assert_eq!(eval(&w.0, r.trim(), "answer"), json!(42));
}

#[test]
fn lexical_inputs_capture_the_owning_package_and_follow_overrides() {
    let w = Workspace::new();
    w.write(
        "tools/package.yax",
        r#"{outputs: _ => { label: "replacement" }}"#,
    );
    w.write(
        "editor/tools/package.yax",
        r#"{outputs: _ => { label: "original" }}"#,
    );
    w.write("editor/package.yax",r#"pub namespace home; {inputs.tools.path:"./tools", outputs: _ => { homeManagerModules.default: pkg::home::Editor }}"#);
    w.write(
        "editor/home.yax",
        r#"pub module Editor({ tools, ... }) {
        value: { local: tools, captured: input::tools.label, imported: import ./label.yax },
    }"#,
    );
    w.write("editor/label.yax", "tools.label");
    let manifest = r#"{ inputs.editor.path:"./editor", inputs.tools.path:"./tools", outputs: _ => { value: editor.homeManagerModules.default } }"#;
    for (index, expected) in ["original", "replacement"].iter().enumerate() {
        let manifest = if index == 0 {
            manifest.to_owned()
        } else {
            manifest.replace(
                "inputs.editor.path:",
                r#"inputs.editor.inputs.tools.follows:"tools", inputs.editor.path:"#,
            )
        };
        w.write("package.yax", &manifest);
        let dest = format!("export-{index}");
        ok(w.cli(&["export", ".", "-o", &dest]));
        let expr = format!(
            r#"let f = (import ./{dest}/flake.nix).outputs {{ self = {{}}; }}; in (f.value {{ tools = "argument"; }}).config.value"#
        );
        assert_eq!(
            w.eval(&expr),
            json!({"local":"argument","captured":expected,"imported":expected})
        );
    }
    w.write("tools/package.yax", r#"{outputs: _ => { label: 42 }}"#);
    fails(w.cli(&["check"]), "tools.label");
}

#[test]
fn imported_option_policies_have_independent_write_and_read_types() {
    let w = Workspace::new();
    w.write(
        "policy/package.yax",
        include_str!("../../examples/policies/package.yax"),
    );
    w.write(
        "policy/text.yax",
        include_str!("../../examples/policies/text.yax"),
    );
    w.write("package.yax",r#"pub namespace home;
        { inputs.policy.path:"./policy",
          outputs: _ => { hm: pkg::home::Editor, simple: policy.paragraphs:merge([], ["one","two"]) } }"#);
    let home = r#"import type { Opt, JoinedLines } from input::std::options;
        pub module Editor({ config, ... }) {
          options: {
            text: policy.paragraphs,
            joined: Opt { policy: JoinedLines {}, default: ["hello"], description: "Lua" },
          },
          config: { text: config.joined, joined: ["world"] },
        }"#;
    w.write("home.yax", home);
    ok(w.cli(&["export", ".", "-o", "published"]));
    let outputs = "(import ./published/flake.nix).outputs {self={};}";
    assert_eq!(w.eval(&format!("({outputs}).simple")), json!("one\n\ntwo"));
    // The public Nix module API supplies the survivors in its chosen order.
    let expr = format!(
        r#"let lib = {{mkOption = x: x; types.mkOptionType = x: x;}}; opt = (({outputs}).hm {{inherit lib;config={{}};}}).options.text; in opt.type.merge ["text"] [{{value="one";}} {{value="two";}}]"#
    );
    assert_eq!(w.eval(&expr), json!("one\n\ntwo"));
    for (before, after) in [
        (r#"default: ["hello"]"#, r#"default: "bad""#),
        (r#"joined: ["world"]"#, r#"joined: "bad""#),
        ("text: config.joined", "text: [config.joined]"),
    ] {
        w.write("home.yax", &home.replace(before, after));
        fails(w.cli(&["check"]), "expects");
    }
}
