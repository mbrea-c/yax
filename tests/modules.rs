mod support;
use serde_json::json;
use support::{Workspace, fails, ok};

fn example(w: &Workspace) {
    for (path, text) in [
        (
            "package.yax",
            include_str!("../examples/modules/package.yax"),
        ),
        ("root.yax", include_str!("../examples/modules/root.yax")),
        (
            "features/schema.yax",
            include_str!("../examples/modules/features/schema.yax"),
        ),
        (
            "features/machine/accounts.yax",
            include_str!("../examples/modules/features/machine/accounts.yax"),
        ),
        (
            "features/machine/editor.yax",
            include_str!("../examples/modules/features/machine/editor.yax"),
        ),
    ] {
        w.write(path, text);
    }
}

#[test]
fn distributed_options_follow_the_destination_and_discovery_membership() {
    let w = Workspace::new();
    example(&w);
    ok(w.cli(&["check", ".", "--module", "pkg::root::Configuration"]));
    for path in ["root.yax", "features/machine/accounts.yax"] {
        let formatted = ok(w.stdin(&["fmt", "-"], w.read(path).as_bytes()));
        assert_eq!(formatted, ok(w.stdin(&["fmt", "-"], formatted.as_bytes())));
        w.write(path, &formatted);
    }
    let accounts = w.read("features/machine/accounts.yax");
    // Both accounts still exist. Only the location of the greeting declaration changes.
    w.write(
        "features/machine/accounts.yax",
        &accounts.replace("greeting: Lines {},", "").replace(
            "options: { banner: Lines {} }",
            "options: { banner: Lines {}, greeting: Lines {} }",
        ),
    );
    fails(w.cli(&["check"]), "homes.alice.greeting");
    w.write("features/machine/accounts.yax", &accounts);
    let editor = w.read("features/machine/editor.yax");
    w.write(
        "features/machine/editor.yax",
        &editor.replace("\"Welcome, Alice\"", "42"),
    );
    fails(
        w.cli(&["check"]),
        "homes.alice.banner expects str, found int",
    );
    w.write("features/machine/editor.yax", &editor);
    w.write(
        "features/outside.yax",
        "pub module pkg::features::machine::Extra { missing: true }",
    );
    fails(w.cli(&["check"]), "no option declaration for missing");
    w.write("features/outside.yax", "module Private { missing: true }");
    ok(w.cli(&["check"]));
}

#[test]
fn namespace_imports_select_public_modules_by_name_in_exported_dependencies() {
    let w = Workspace::new();
    w.write(
        "dep/package.yax",
        "pub recursive mod features; { outputs: _ => {} }",
    );
    w.write("dep/features.yax", "pub recursive mod net;");
    w.write(
        "dep/features/net/ssh.yax",
        r#"
        pub type Port = int;
        pub module Ssh { labels: ["ssh"] }
        module Internal { labels: ["private"] }
        pub module pkg::elsewhere::Moved { labels: ["elsewhere"] }
    "#,
    );
    w.write(
        "dep/features/net/dns/client.yax",
        r#"pub module Dns { labels: ["dns"] }"#,
    );
    w.write(
        "dep/features/networks.yax",
        r#"pub module Wrong { labels: ["networks"] }"#,
    );
    w.write(
        "dep/features/other.yax",
        r#"pub module pkg::features::net::Also { labels: ["also"] }"#,
    );
    for path in ["_helper.yax", ".hidden/leaf.yax", "other-package/leaf.yax"] {
        w.write(
            &format!("dep/features/net/{path}"),
            r#"pub module pkg::features::net::Hidden { labels: ["hidden"] }"#,
        );
    }
    w.write(
        "dep/features/net/other-package/package.yax",
        "{ outputs: _ => {} }",
    );
    let main = r#"import type { Port } from input::dep::features::net::ssh;
        pub module Root {
          import modules from input::dep::features::net;
          options: { labels: Opt::new(Strings {}) },
        }
        { inputs.dep.path: "./dep", outputs: _ => { root: Root, port: 22 as Port } }"#;
    w.write("package.yax", main);
    ok(w.cli(&["export", ".", "-o", "release"]));
    assert_eq!(w.eval("let out = (import ./release/flake.nix).outputs { self = {}; }; in [ out.port (map (m: (m {}).config.labels) (out.root {}).imports) ]"),
        json!([22, [["also"], ["dns"], ["ssh"]]]));
    w.write(
        "package.yax",
        &main.replace(
            "from input::dep::features::net;",
            "from input::dep::features::typo;",
        ),
    );
    fails(
        w.cli(&["check"]),
        "unknown module namespace input::dep::features::typo",
    );
}

#[test]
fn directory_declarations_and_relative_namespace_imports() {
    let w = Workspace::new();
    w.write(
        "package.yax",
        "pub recursive mod features; { outputs: _ => { root: pkg::features::fleet::Root } }",
    );
    let fleet = r#"pub module Root {
      import modules from group::nested;
      options: { name: Opt::new(Lines {}) },
    }"#;
    w.write("features/fleet.yax", fleet);
    w.write(
        "features/fleet/group/nested/host.yax",
        r#"pub module Host { name: "a" }"#,
    );
    ok(w.cli(&["check"]));
    w.write(
        "features/fleet/group/nested/host.yax",
        "pub module Host { name: 42 }",
    );
    fails(w.cli(&["check"]), "expects str");
    w.write(
        "features/fleet.yax",
        &fleet.replace(
            "import modules from group::nested",
            "discover modules from ./group",
        ),
    );
    fails(w.cli(&["check"]), "use `import modules from`");
    w.write(
        "package.yax",
        "{ package.discover: [./features], outputs: _ => {} }",
    );
    fails(w.cli(&["check"]), "package.discover has been replaced");
}

#[test]
fn recursive_mod_supports_file_only_directory_only_and_both() {
    let w = Workspace::new();
    let manifest = r#"pub recursive mod single;
        pub recursive mod features;
        pub recursive mod empty;
        pub mod recursive;
        recursive mod internal;
        import type { Port } from pkg::internal::contracts::ssh;
        pub module Root {
            import modules from pkg::single;
            import modules from pkg::features;
            import modules from pkg::empty;
            options: { labels: Opt::new(Strings {}) },
        }
        { outputs: _ => { root: Root, recursive: (recursive => recursive)(true), port: 22 as Port } }"#;
    w.write("package.yax", manifest);
    w.write("recursive.yax", "{}");
    w.write("internal/contracts/ssh.yax", "pub type Port = int;");
    w.write("single.yax", r#"pub module One { labels: ["file only"] }"#);
    w.write(
        "features.yax",
        r#"pub mod child; pub module Two { labels: ["both"] }"#,
    );
    w.write(
        "features/child.yax",
        r#"pub module Three { labels: ["child"] }"#,
    );
    w.write(
        "empty/_helper.yax",
        r#"pub module Hidden { labels: ["helper"] }"#,
    );
    ok(w.cli(&["export", ".", "-o", "release"]));
    assert_eq!(w.eval("let out = (import ./release/flake.nix).outputs {self = {};}; in [out.recursive (map (m: (m {}).config.labels) (out.root {}).imports)]"),
        json!([true, [["file only"], ["both"], ["child"]]]));
    w.write(
        "package.yax",
        &manifest.replace("pub recursive mod empty;", "pub recursive mod missing;"),
    );
    fails(
        w.cli(&["check"]),
        "recursive module missing requires missing.yax or a missing/ directory",
    );
    w.write(
        "package.yax",
        &manifest.replace("pub recursive mod empty;", "pub mod empty;"),
    );
    fails(w.cli(&["check"]), "empty.yax");
    w.write(
        "package.yax",
        &manifest.replace("pub mod recursive;", "pub mod features;"),
    );
    fails(w.cli(&["check"]), "duplicate module features");
}

#[test]
fn checks_each_import_contract_and_keeps_lexical_captures() {
    let w = Workspace::new();
    let src = r#"
interface Project extends Module<any> { port: int }
interface Base extends Module<any> {}
module Leaf({ port, ... }) { service: port }
module Mid({ ... }: Base) { import modules [Leaf]; }
module Root({ ... }: Project) {
    import modules [Mid];
    options: { service: Opt::new(Int {}) }
}
Root"#;
    w.write("a.yax", src);
    fails(w.cli(&["check", "a.yax"]), "module argument port");
    w.write("a.yax", &src.replace("({ ... }: Base)", "({ ... })"));
    ok(w.cli(&["check", "a.yax"]));
    w.write(
        "a.yax",
        &src.replace(
            "module Leaf({ port, ... })",
            "module Leaf({ port, ... }: Project)",
        ),
    );
    fails(w.cli(&["check", "a.yax"]), "requires argument port");
    w.write(
        "a.yax",
        r#"let mk = value => module {
      options: { result: Opt::new(Lines {}) }, config: { result: value }
    }; in mk("captured")"#,
    );
    ok(w.cli(&["compile", "a.yax"]));
    assert_eq!(
        w.eval("(import ./a.nix {}).config.result"),
        json!("captured")
    );
    w.write("a.yax", "module Bad { options: {}, value: 1 }");
    fails(w.cli(&["check", "a.yax"]), "under config");
    w.write("a.yax", "module Bad {} struct Bad {}");
    fails(w.cli(&["check", "a.yax"]), "duplicate");
}

#[test]
fn declared_read_write_and_merge_types_survive_foreign_imports() {
    let w = Workspace::new();
    w.write("foreign.nix", "{ ... }: {}");
    let src = r#"module Root({ config, lib, ... }) {
      import modules [./foreign.nix];
      options: { names: Opt::new(JoinedLines {}), label: Opt::new(Lines {}) },
      config: lib.mkIf(true, {
        names: lib.mkBefore(["a"]), label: config.names, foreign.setting: config.foreign.value,
      })
    } Root"#;
    w.write("a.yax", src);
    let out = w.cli(&["check", "a.yax"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("unchecked option foreign.setting"));
    ok(out);
    w.write(
        "a.yax",
        &src.replace("lib.mkBefore([\"a\"])", "lib.mkBefore(\"bad\")"),
    );
    fails(w.cli(&["check", "a.yax"]), "expects List<str>, found str");
    w.write(
        "a.yax",
        &src.replace("label: Opt::new(Lines {})", "label: Opt::new(Int {})"),
    );
    fails(w.cli(&["check", "a.yax"]), "expects int, found str");
    w.write("a.yax", &src.replace("lib.mkIf(true", "lib.mkIf(0"));
    fails(w.cli(&["check", "a.yax"]), "expected bool, found int");
    w.write("a.yax","module A { options: { x: Opt::new(Lines {}) } } module B { options: { x: Opt::new(Str {}) } } module { import modules [A,B]; }");
    fails(
        w.cli(&["check", "a.yax"]),
        "incompatible merge policies for x",
    );
}

#[test]
fn imports_are_early_and_native_input_references_survive_export() {
    let w = Workspace::new();
    w.write(
        "a.yax",
        "module({ config, ... }) { import modules [config.module]; }",
    );
    fails(w.cli(&["check", "a.yax"]), "config is unavailable");
    w.write(
        "a.yax",
        "module({ ... }@args) { import modules [args.config.module]; }",
    );
    fails(w.cli(&["check", "a.yax"]), "config is unavailable");
    w.write("a.yax","module({ config, ... }) { import modules [module { y: config.x }]; options: {x: Opt::new(Int {}), y: Opt::new(Int {})}, config: {x: 42} }");
    ok(w.cli(&["check", "a.yax"]));
    w.write("a.yax","module({ site, ... }) { import modules [site.module]; _module.args.site.module: ./late.nix }");
    fails(
        w.cli(&["check", "a.yax"]),
        "_module.args.site is unavailable",
    );
    let w = Workspace::new();
    w.write(
        "dep/package.yax",
        r#"pub module Shared { options: { title: Opt::new(Lines {}) }, config: { title: "linked" } }
        { package: { name: "dep", version: "1.0.0" }, outputs: _ => {} }"#,
    );
    w.write(
        "package.yax",
        r#"pub module Root { import modules [input::dep::Shared]; }
        { package: { name: "root", version: "1.0.0" }, inputs.dep.path: "./dep", export.flake: true,
          outputs: _ => { root: Root } }"#,
    );
    ok(w.cli(&["export", ".", "-o", "release"]));
    let flake = w.read("release/flake.nix");
    assert!(!flake.contains(w.0.to_str().unwrap()));
    assert_eq!(w.eval("let root = ((import ./release/flake.nix).outputs { self = {}; }).root; in (builtins.head (root {}).imports {}).config.title"),json!("linked"));
}

#[test]
fn deferred_requirements_are_checked_where_selected() {
    let w = Workspace::new();
    let src = include_str!("fixtures/module-policies.yax");
    w.write("root.yax", src);
    ok(w.cli(&["compile", "root.yax"]));
    w.write(
        "root.yax",
        &src.replace("modules: [HomeSchema]", "modules: []"),
    );
    fails(w.cli(&["check", "root.yax"]), "homes.alice.greeting");
    w.write(
        "root.yax",
        &src.replace("Welcome({ who, ... })", "Welcome({ whoops, ... })")
            .replace("greeting: who", "greeting: whoops"),
    );
    fails(w.cli(&["check", "root.yax"]), "module argument whoops");
    w.write(
        "root.yax",
        &src.replace("template: Welcome", "template: 123"),
    );
    fails(w.cli(&["check", "root.yax"]), "option template");
}

#[test]
fn nested_module_captures_keep_the_importing_argument_type() {
    let w = Workspace::new();
    let src = r#"
interface Args extends Module<any> { port: int }
module Schema { options: { homes: Opt::new(AttrsOfSubmodules {}) } }
module Settings({ port, ... }) { homes.alice: module {
  options: { port: Opt::new(Int {}) }, config: { port: port }
} }
module Root({ ... }: Args) { import modules [Settings,Schema]; }
Root"#;
    w.write("root.yax", src);
    ok(w.cli(&["check", "root.yax"]));
    w.write("root.yax", &src.replace("port: int }", "port: str }"));
    fails(
        w.cli(&["check", "root.yax"]),
        "homes.alice.port expects int, found str",
    );
}

#[test]
fn formatter_places_each_family_clause_on_its_own_line() {
    let w = Workspace::new();
    let source = "module Fleet { family Systems params(host: Host) for (key, host) in config.for at systems[key] using args => eval(args);
family Homes within Systems params(user: User) for (login, user) in host.using # per account
at homes[login] entrypoint let chosen = user.entrypoint; in chosen; config: { at: true }, } Fleet";
    let expected = "module Fleet {
  family Systems
    params(host: Host)
    for (key, host) in config.for
    at systems[key]
    using args => eval(args);

  family Homes within Systems
    params(user: User)
    for (login, user) in host.using # per account
    at homes[login]
    entrypoint let
      chosen = user.entrypoint;
    in chosen;

  config: { at: true },
}

Fleet
";
    let fmt =
        |src: &str, width: &str| ok(w.stdin(&["fmt", "--max-width", width, "-"], src.as_bytes()));
    assert_eq!(fmt(source, "120"), expected);
    assert_eq!(fmt(expected, "120"), expected);

    let narrow = fmt(source, "28");
    assert!(narrow.contains("    for (key, host)\n      in config.for"));
    assert!(narrow.lines().all(|line| line.len() <= 28), "{narrow}");
    assert_eq!(fmt(&narrow, "28"), narrow);
}

#[test]
fn formatter_separates_module_items_and_keeps_comments_with_their_item() {
    let w = Workspace::new();
    let source = r#"module Root { import modules [First]; # imported
# Generated modules
import modules from pkg::features; contribute Homes { home.stateVersion: "24.05" }, options: { one: 1, two: 2 }, config: { nested: module { x: 1, y: 2 } }, } Root"#;
    let expected = r#"module Root {
  import modules [First]; # imported

  # Generated modules
  import modules from pkg::features;

  contribute Homes { home.stateVersion: "24.05" }

  options: {
    one: 1,
    two: 2,
  },

  config: {
    nested: module {
      x: 1,
      y: 2,
    },
  },
}

Root
"#;
    for input in [source, expected] {
        assert_eq!(ok(w.stdin(&["fmt", "-"], input.as_bytes())), expected);
    }
}

#[test]
fn formatter_groups_option_assignments_in_contributions() {
    let w = Workspace::new();
    let expected = r#"module Fleet {
  contribute Systems({ inputs, config, ... }) {
    import modules [inputs.home-manager.nixosModules.home-manager];

    system.stateVersion: "24.05",
    "home-manager".extraSpecialArgs.inputs: inputs,
    # Forward the system configuration.
    "home-manager".extraSpecialArgs.nixosConfig: config,
  }
}

Fleet
"#;
    let spaced = expected.replace("    \"home-manager\"", "\n    \"home-manager\"");
    for source in [spaced.as_str(), expected] {
        assert_eq!(ok(w.stdin(&["fmt", "-"], source.as_bytes())), expected);
    }
}

#[test]
fn family_contexts_are_checked_before_any_inventory_is_known() {
    let w = Workspace::new();
    let src = include_str!("fixtures/families.yax");
    w.write("fleet.yax", src);
    ok(w.cli(&["check", "fleet.yax", "--module", "Fleet"]));
    let formatted = ok(w.stdin(&["fmt", "-"], src.as_bytes()));
    assert_eq!(formatted, ok(w.stdin(&["fmt", "-"], formatted.as_bytes())));
    w.write("fleet.yax", &formatted);
    ok(w.cli(&["compile", "fleet.yax"]));

    for (before, after, reason) in [
        ("Accounts, Tyrian", "Accounts", "unknown field programs"),
        ("user.userName", "user.typo", "unknown field typo"),
        (
            "params(host: Host, user: User)",
            "params(host: Host, user: User, missing: str)",
            "family parameter missing is unavailable",
        ),
        (
            "params(host: Host, user: User)",
            "params(host: Host, user: User, user: User)",
            "duplicate parameter user",
        ),
        (
            "contribute Homes({ config, ... })",
            "contribute Homes({ user, config, ... })",
            "module argument user is absent",
        ),
        (
            "contribute Homes({ config, ... })",
            "contribute Homes({ config, ... }) params(user)",
            "module header",
        ),
        ("host.label", "host.missing", "unknown field missing"),
        (
            "at homes[login]",
            "at elsewhere[login]",
            "declared keyed submodule option",
        ),
        ("in host.users", "in host.label", "inventory expects Attrs"),
        ("host: Host", "host: str", "cannot select users on str"),
        (
            "contribute Homes({ lib",
            "contribute Typo({ lib",
            "unknown family Typo",
        ),
        (
            "Homes within Systems",
            "Homes within Homes",
            "cyclic family",
        ),
        (
            "programs.tyrian.enable: true",
            "programs.tyrian.enable: 1",
            "expects bool",
        ),
    ] {
        w.write("fleet.yax", &src.replace(before, after));
        fails(w.cli(&["check", "fleet.yax", "--module", "Fleet"]), reason);
    }
}

#[test]
fn routed_modules_bind_the_owner_arguments_inventory_and_destination_arguments() {
    let w = Workspace::new();
    let source = include_str!("fixtures/routed-arguments.yax");
    let check = |s: &str| {
        w.write("fleet.yax", s);
        w.cli(&["check", "fleet.yax", "--module", "Fleet"])
    };
    ok(check(source));
    let formatted = ok(w.stdin(&["fmt", "-"], source.as_bytes()));
    ok(check(&formatted));
    assert_eq!(formatted, ok(w.stdin(&["fmt", "-"], formatted.as_bytes())));
    fails(
        check(
            &source
                .replace("params(user: User)", "params(user: bool)")
                .replace(" + user.login", ""),
        ),
        "family parameter user expects bool",
    );
}

#[test]
fn family_params_and_native_module_args_can_have_the_same_name() {
    let w = Workspace::new();
    let source = include_str!("fixtures/family-args.yax");
    w.write("rows.yax", source);
    ok(w.cli(&["check", "rows.yax", "--module", "Root"]));
    w.write("rows.yax", &source.replace("row: user", "row: \"bad\""));
    fails(w.cli(&["check", "rows.yax"]), "expects int");
    w.write("rows.yax", &source.replace("native: user", "native: 42"));
    fails(w.cli(&["check", "rows.yax"]), "expects str");
}

#[test]
fn module_valued_entrypoints_check_each_selected_graph() {
    let w = Workspace::new();
    let source = include_str!("fixtures/entrypoints.yax");
    let check = |s: &str| {
        w.write("fleet.yax", s);
        w.cli(&["check", "fleet.yax", "--module", "Fleet"])
    };
    ok(check(source));
    let formatted = ok(w.stdin(&["fmt", "-"], source.as_bytes()));
    assert_eq!(formatted, ok(w.stdin(&["fmt", "-"], formatted.as_bytes())));
    ok(check(&formatted));
    let lexical = source
        .replace("module Fleet(", "let user = module(")
        .replace("}\nFleet", "}; in user");
    w.write("lexical.yax", &lexical);
    ok(w.cli(&["check", "lexical.yax"]));
    assert!(!formatted.contains("for (login,\n"));

    // Guest is also imported by Personal. A declaration provided by Radio in
    // Personal cannot make a write in the independently selected Guest valid.
    fails(
        check(&source.replace("params(user: User)", "params(user)")),
        "declare the type",
    );
    fails(
        check(&source.replace(
            "module Guest params(user: User)",
            "module Guest params(user: User, rack: str)",
        )),
        "family parameter rack is unavailable",
    );
    fails(
        check(&source.replace(
            "module Guest params(user: User)",
            "module Guest params(user: User, host: str)",
        )),
        "family parameter host expects str",
    );
    fails(
        check(&source.replace(
            "homes: Opt::new(AttrsOfSubmodules {})",
            "homes: Opt::new(AttrsOfSubmodules { modules: [Personal] })",
        )),
        "base module requires family parameter user",
    );

    let invalid_guest = source.replace(
        "config: { login: user.userName }",
        "config: { login: user.userName, radioUser: user.userName }",
    );
    fails(check(&invalid_guest), "radioUser");
    ok(check(
        &invalid_guest.replace("entrypoint: Guest", "entrypoint: Personal"),
    ));
    fails(
        check(&invalid_guest.replace(
            "entrypoint: Guest",
            "entrypoint: if true then Personal else Guest",
        )),
        "radioUser",
    );
    fails(
        check(&invalid_guest.replace(
            "entrypoint: Guest",
            "entrypoint: let chosen = if true then Personal else Guest; in chosen",
        )),
        "radioUser",
    );
    fails(
        check(&source.replace("entrypoint: Guest", "entrypoint: 42")),
        "Module",
    );
    w.write("opaque.nix", "x: x");
    fails(
        check(&source.replace(
            "entrypoint: Guest",
            "entrypoint: if true then Personal else import ./opaque.nix",
        )),
        "cannot determine every module",
    );
    fails(
        check(&source.replace(
            "entrypoint user.entrypoint",
            "entrypoint import ./opaque.nix",
        )),
        "cannot determine every module",
    );

    fails(
        check(&source.replace(
            "module RadioHost params(host: Host)",
            "module RadioHost params(host: Host, rack: str)",
        )),
        "family parameter rack is unavailable",
    );

    let captured = source
        .replace(
            "module RadioHost params(host: Host)",
            "module RadioHost params(host: Host, user: User)",
        )
        .replace("devices: [\"rtl-sdr\"]", "devices: [user.userName]");
    fails(check(&captured), "captures user");
    let shared = source.replace(
        "import modules [Accounts];",
        "import modules [Accounts]; contribute Homes { radioUser: \"shared\" }",
    );
    fails(check(&shared), "radioUser");
    let imported = source.replace(
        "entrypoint: Guest",
        "entrypoint: (import ./entries.yax).guest",
    );
    w.write(
        "entries.yax",
        "module Other { typo: true }\n{ guest: Other }",
    );
    fails(check(&imported), "typo");
    let conditional_import = source.replace(
        "entrypoint: Guest",
        "entrypoint: (import ./entries.yax).candidate",
    );
    w.write(
        "entries.yax",
        "module A {} module B { typo: true } { candidate: if true then A else B }",
    );
    fails(check(&conditional_import), "typo");
    w.write(
        "entries.yax",
        "module A {} module B {} { candidate: if true then A else B }",
    );
    ok(check(&conditional_import));
}

#[test]
fn dependent_list_parameters_check_each_contribution_in_its_destination() {
    let w = Workspace::new();
    let src = include_str!("fixtures/row-parameters.yax");
    let check = |text: &str| {
        w.write("rows.yax", text);
        w.cli(&["check", "rows.yax", "--module", "Fleet"])
    };
    ok(check(src));
    let formatted = ok(w.stdin(&["fmt", "-"], src.as_bytes()));
    assert_eq!(formatted, ok(w.stdin(&["fmt", "-"], formatted.as_bytes())));
    assert!(formatted.contains("requires { host: Host }"));
    // An independent row can address Systems even when it shares no parameters
    // with the destination. Its contributions must still be checked.
    let independent = r#"param(site: str) from ["lab"] entrypoint module params(site: str) {
        contribute Systems { typo: site }
    };
    param(host: Host)"#;
    fails(
        check(&src.replace("param(host: Host)", independent)),
        "typo",
    );
    // Without any users, this optional contributor cannot supply a declaration
    // for a shared host write.
    fails(
        check(
            &src.replace("logins: Opt::new(Strings {}),", "")
                .replace(
                    "logins: [user.login],",
                    "options: { logins: Opt::new(Strings {}) }, config: { logins: [user.login] },",
                )
                .replace(
                    "  options: {\n    systems:",
                    "  contribute Systems { logins: [\"required\"] }\n  options: {\n    systems:",
                ),
        ),
        "logins",
    );
    let narrow = ok(w.stdin(&["fmt", "--max-width", "35", "-"], src.as_bytes()));
    assert_eq!(
        narrow,
        ok(w.stdin(&["fmt", "--max-width", "35", "-"], narrow.as_bytes()))
    );
    for (before, after, error) in [
        ("from host.users", "from host.name", "expects List<User>"),
        (
            "requires { host: Host }",
            "requires { host: str }",
            "requirement type",
        ),
        (
            "requires { host } from",
            "requires { user } from",
            "cyclic parameter",
        ),
        (
            "requires { host } from",
            "requires { missing } from",
            "unknown row parameter",
        ),
        ("when user.manageHome", "when user.login", "bool"),
        ("homes[user.login]", "homes[user.manageHome]", "str"),
        ("accounts[user.login]", "accounts[user.manageHome]", "str"),
        ("enabled: true", "enabled: 3", "expects bool"),
        ("enabled: true", "typo: true", "typo"),
        (
            "contribute Homes { import modules [Shell]; }",
            "contribute Unknown {}",
            "unknown family",
        ),
    ] {
        fails(check(&src.replace(before, after)), error);
    }
}

#[test]
fn foreign_schemas_use_the_inventory_of_each_selected_module() {
    let w = Workspace::new();
    w.write(
        "eval.nix",
        r#"{ modules, platform ? null }:
      let
        lib = {
          mkForce = x: x;
          mkOption = o: o // { _type = "option"; };
          types = { raw.name = "raw"; package.check = x: x.type or "" == "derivation"; };
        };
        pkgs.hello.type = "derivation";
        parts = map (m: m { inherit lib pkgs; }) modules;
        collect = key: builtins.foldl' (a: m: a // (m.${key} or {})) {} parts;
        config = collect "config";
        system = config.nixpkgs.system;
        login = config.home.username;
        str = { _type = "option"; type = { name = "str"; check = builtins.isString; }; };
      in assert config.home.homeDirectory == "/home/${login}";
         assert platform == null || platform == system;
         assert (login == "alice" && system == "linux") || (login == "bob" && system == "darwin");
         { options = collect "options" // {
           home = { username = str; homeDirectory = str; };
           nixpkgs.system = str;
           package = { _type = "option"; type = { name = "package"; check = _: true; }; };
         }; }"#,
    );
    let src = r#"import type { Value } from input::std::options;
    struct Home { login: str, system: str }
    module Person params(home: Home) to Homes({ pkgs, ... }) {
      home.username: home.login,
      home.homeDirectory: "/home/${home.login}",
      nixpkgs.system: home.system,
      package: pkgs.hello,
    }
    module Fleet({ config, ... }) {
      param(home: Home) from config.inventory entrypoint Person;
      family Homes requires { home } {
        path: homes[home.login],
        evaluate: import ./eval.nix,
      }
      options: { inventory: Value<List<Home>> {}, homes: Value<Attrs<any>> {} },
      config: { inventory: [
        Home { login: "alice", system: "linux" },
        Home { login: "bob", system: "darwin" },
      ] },
    }
    Fleet"#;
    let check = |text: &str| {
        w.write("fleet.yax", text);
        w.cli(&["check", "fleet.yax", "--module", "Fleet"])
    };
    ok(check(src));
    ok(check(&src.replace(
        "evaluate: import ./eval.nix",
        "evaluate: args => (import ./eval.nix)({ modules: args.modules, platform: home.system })",
    )));
    fails(
        check(&src.replace("\"darwin\"", "\"wrong\"")),
        "cannot inspect option declarations",
    );
    fails(
        check(&src.replace("home.system,", "pkgs.system,")),
        "runtime-dependent definition of nixpkgs.system",
    );
}

#[test]
fn nested_families_resolve_the_enclosing_composition() {
    let w = Workspace::new();
    let src = include_str!("fixtures/split-families.yax");
    let check = |text: &str| {
        w.write("fleet.yax", text);
        w.cli(&["check", "fleet.yax", "--module", "Fleet"])
    };
    ok(check(src));
    let inherited = src.replace("homes[user.login]", "homes[host.name + user.login]");
    ok(check(&inherited));
    fails(
        check(&inherited.replace("host.name +", "host.typo +")),
        "typo",
    );
    fails(
        check(&inherited.replace("host.name +", "other.name +")),
        "unknown row parameter other",
    );
    fails(
        check(&src.replace("in Systems", "in Missing")),
        "unknown enclosing parameterized family Missing",
    );
    fails(
        check(&src.replace(
            "family Systems requires",
            "family Systems in Homes requires",
        )),
        "cyclic family nesting",
    );
    fails(
        check(&src.replace("homes[user.login]", "homes[user.typo]")),
        "typo",
    );
    fails(
        check(&src.replace("homes[user.login]", "typo[user.login]")),
        "declared keyed submodule",
    );
    fails(
        check(&src.replace("requires { user }", "requires { user: str }")),
        "requirement type",
    );
}

#[test]
fn foreign_keyed_destinations_come_from_the_evaluators_imports() {
    let w = Workspace::new();
    // A tiny evaluator with the same public options API as lib.evalModules.
    // No registry or network is needed for the positive and negative cases.
    w.write("eval.nix",r#"{ modules }: { options = if modules == [] then {} else (import (builtins.head modules)).options; }"#);
    w.write(
        "accounts.nix",
        r#"{
      options.accounts = {
        _type = "option";
        type = { name = "attrsOf"; nestedTypes.elemType = rec {
          name = "submodule"; getSubModules = []; substSubModules = _: { inherit getSubOptions; };
          getSubOptions = _: {
            enabled = { _type = "option"; type.name = "bool"; };
            _module.specialArgs.value = { osClass = throw "only inspect argument names"; };
          };
        }; };
      };
    }"#,
    );
    let src = r#"
    module Bind { contribute Systems { import modules [./accounts.nix]; } }
    module Feature params(user: str) { contribute Homes({ osClass, ... }) { enabled: user == osClass } }
    module Root {
      import modules [Bind];
      param(host: str) from ["desktop"];
      param(user: str) requires { host } from ["alice"];
      family Systems requires { host } { path: systems[host], evaluate: import ./eval.nix }
      family Homes in Systems requires { user } { path: accounts[user], entrypoint: Feature }
      options: { systems: Opt::new(Value<Attrs<any>> {}) },
    }
    Root"#;
    w.write("root.yax", src);
    ok(w.cli(&["check", "root.yax"]));
    w.write("root.yax", &src.replace("[Bind]", "[]"));
    fails(
        w.cli(&["check", "root.yax"]),
        "declared keyed submodule option at systems.<Systems>.accounts",
    );
    w.write("root.yax", &src.replace("osClass", "missingArg"));
    fails(
        w.cli(&["check", "root.yax"]),
        "module argument missingArg is absent",
    );
    w.write("root.yax", &src.replace("user == osClass", "25"));
    fails(w.cli(&["check", "root.yax"]), "enabled expects bool");

    w.write(
        "package.yax",
        r#"pub namespace root; { package.name: "fleet", outputs: _ => {} }"#,
    );
    w.write("root.yax", &src.replace("module Root", "pub module Root"));
    let checked = std::process::Command::new(env!("CARGO_BIN_EXE_yax"))
        .current_dir(&w.0)
        .env("XDG_CACHE_HOME", w.0.join("cache"))
        .args(["check", ".", "--module", "pkg::root::Root"])
        .output()
        .unwrap();
    let progress = String::from_utf8(checked.stderr.clone()).unwrap();
    ok(checked);
    for family in ["Systems", "Homes"] {
        assert!(
            progress.contains(&format!("family fleet::root::Root::{family}")),
            "{progress}"
        );
    }
}

#[test]
fn checked_evaluators_inspect_selected_packages_refinements_and_nested_unions() {
    let w = Workspace::new();
    // This evaluator has a private package overlay and an unrelated throwing
    // attribute. The checker must use its actual module arguments lazily.
    w.write("editor.nix", r#"{ modules, platform }:
      let
        pkgs = { custom = { type = "derivation"; }; lib = {}; label = "text"; unused = throw "unrelated package"; };
        option = type: { _type = "option"; inherit type; };
        str = { name = "str"; check = builtins.isString; };
        bool = { name = "bool"; check = builtins.isBool; };
        either = l: r: { name = "either"; nestedTypes = { left = l; right = r; }; check = x: l.check x || r.check x; };
        dict = t: { name = "attrsOf"; nestedTypes.elemType = t; check = builtins.isAttrs; };
        list = t: { name = "listOf"; nestedTypes.elemType = t; check = builtins.isList; };
        package = { name = "package"; check = v: (v.type or "") == "derivation"; };
        lib = { mkOption = o: o // { _type = "option"; }; types = { inherit package str; raw.name = "raw"; }; };
        extra = builtins.foldl' (a: m: a // ((m { inherit lib pkgs; }).options or {})) {} modules;
      in assert platform == "test"; { options = extra // {
        enabled = option bool; packages = option (list package);
        hostname = option { name = "strMatching"; check = s: builtins.match "[a-z]+" s != null; };
        settings = option (either (dict (either str bool)) (list str));
        uniform = option (either (dict str) (dict bool));
      }; }"#);
    let src = r#"module Editor({ pkgs, ... }) {
        enabled: true, packages: [pkgs.custom], hostname: "laptop",
        settings: { name: "laptop", show: true }, uniform: { a: true, b: true },
    }
    evalModulesWith(import ./editor.nix, { modules: [Editor], platform: "test" })"#;
    for (from, to, error) in [
        (
            "pkgs.custom",
            "pkgs.typo",
            "unknown package attribute pkgs.typo",
        ),
        ("pkgs.custom", "pkgs.lib", "expects List<Package>"),
        ("pkgs.custom", "pkgs.label", "expects List<Package>"),
        (
            "[pkgs.custom]",
            r#"["bad", pkgs.custom]"#,
            "rejects literal",
        ),
        (
            "modules: [Editor]",
            "modules: [{ typo: true }]",
            "use a native module",
        ),
        (
            "enabled: true",
            "missing: true",
            "no option declaration for missing",
        ),
        ("enabled: true", "enabled: 42", "expects bool, found int"),
        (
            "hostname: \"laptop\"",
            "hostname: \"bad name\"",
            "rejects literal",
        ),
        (
            "hostname: \"laptop\"",
            "hostname: 42",
            "expects str, found int",
        ),
        ("show: true", "show: 42", "settings.show expects str | bool"),
        ("b: true", "b: \"x\"", "do not fit a single alternative"),
        (
            "modules: [Editor]",
            "extra: [Editor]",
            "needs a modules field",
        ),
    ] {
        w.write("root.yax", &src.replace(from, to));
        fails(w.cli(&["check", "root.yax"]), error);
    }
    w.write("root.yax", src);
    ok(w.cli(&["check", "root.yax"]));
    let lexical = r#"module Editor({ lib, ... }) {
        options: let wrap = t => lib.mkOption({ type: t }); in {
            font: let face = wrap; in face(lib.types.str),
        },
        config: { font: "mono" },
    }
    evalModulesWith(import ./editor.nix, { modules: [Editor], platform: "test" })"#;
    w.write("root.yax", lexical);
    ok(w.cli(&["check", "root.yax"]));
    w.write("root.yax", &lexical.replace(r#"font: "mono""#, "font: 42"));
    fails(w.cli(&["check", "root.yax"]), "font expects str");
    w.write(
        "root.yax",
        &src.replace(
            "[pkgs.custom]",
            "(pkgs => [pkgs.shadow])({ shadow: pkgs.custom })",
        ),
    );
    ok(w.cli(&["check", "root.yax"]));
}

#[test]
fn persisted_option_types_track_forced_config_and_live_evaluators() {
    let w = Workspace::new();
    let src = r#"module Editor { strict: true, name: "laptop" }
evalModulesWith(import ./eval.nix, { modules: [Editor] })"#;
    w.write("main.yax", src);
    w.write("eval.nix", r#"{ modules }: let
      config = builtins.foldl' (a: m: a // ((m { lib.mkForce = x: x; }).config or {})) {} modules;
      option = name: { _type = "option"; type = { inherit name; }; };
    in { options = { strict = option "bool"; name = option (if config.strict then "str" else "bool"); }; }"#);
    let check = |value: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_yax"))
            .current_dir(&w.0)
            .env("XDG_CACHE_HOME", w.0.join("cache"))
            .env("YAX_TEST_TYPE", value)
            .args(["check", "main.yax"])
            .output()
            .unwrap()
    };
    let cold = check("str");
    let log = String::from_utf8_lossy(&cold.stderr);
    assert!(
        log.contains("Inspecting option contracts") && log.contains("Editor"),
        "{log}"
    );
    ok(cold);
    let warm = check("str");
    assert!(!String::from_utf8_lossy(&warm.stderr).contains("Inspecting option contracts"));
    ok(warm);
    w.write("main.yax", &src.replace("strict: true", "strict: false"));
    fails(check("str"), "expects bool");
    w.write("main.yax", src);
    ok(check("str"));
    // A runtime-selected builtin can observe a different environment each session.
    w.write(
        "eval.nix",
        r#"_: let b = builtins; name = b.getEnv "YAX_TEST_TYPE";
      in { options.strict = { _type = "option"; type.name = "bool"; };
           options.name = { _type = "option"; type = { inherit name; }; }; }"#,
    );
    ok(check("str"));
    fails(check("bool"), "expects bool");
}

#[test]
fn reflects_custom_types_coercions_and_partial_submodule_definitions() {
    let w = Workspace::new();
    w.write("types.nix", "_: { customFlag = _: { name = \"bool\"; }; }");
    w.write("eval.nix", r#"_: let
        option = type: { _type = "option"; inherit type; };
        str = { name = "str"; check = builtins.isString; };
        list = elemType: { name = "listOf"; nestedTypes = { inherit elemType; }; check = builtins.isList; };
        row = { name = "submodule"; getSubOptions = _: { title = option str; }; };
    in { options = {
        enabled = option { name = "customFlag"; };
        rows = option (list row);
        names = option { name = "coercedTo"; nestedTypes = { coercedType = str; finalType = list str; }; };
    }; }"#);
    let src = r#"module Editor({ lib, ... }) {
        config: lib.mkMerge([{ enabled: true }, { names: "one", rows: [{ title: "two" }] }]),
    }
    { package.name: "test", package.optionTypes: ./types.nix,
      outputs: inputs => evalModulesWith(import ./eval.nix, { modules: [Editor] }),
    }"#;
    w.write("package.yax", src);
    ok(w.cli(&["check"]));
    for (before, after, diagnostic) in [
        ("enabled: true", "enabled: 17", "expects bool"),
        ("names: \"one\"", "names: true", "expects"),
        ("title: \"two\"", "title: 3", "rows expects"),
        ("title: \"two\"", "titel: \"two\"", "rows expects"),
    ] {
        w.write("package.yax", &src.replace(before, after));
        fails(w.cli(&["check"]), diagnostic);
    }
}

#[test]
fn native_modules_check_json_and_freeform_fields_across_imports() {
    let w = Workspace::new();
    let src = include_str!("fixtures/freeform.yax");
    w.write("root.yax", src);
    ok(w.cli(&["compile", "root.yax"]));
    for (from, to, error) in [
        ("enable: true", "enable: 42", "enable expects bool"),
        (
            "theme.contrast: 1.25",
            "theme.contrast: x => x",
            "expects Json",
        ),
        ("[2]", "[x => x]", "settings.theme.palette expects Json"),
        (
            "enable: true",
            "enable.typo: true",
            "cannot define enable.typo",
        ),
    ] {
        w.write("root.yax", &src.replace(from, to));
        fails(w.cli(&["check", "root.yax", "--module", "Root"]), error);
    }
    w.write(
        "explicit.yax",
        r#"{ mixed: [1, true, [null, "ok"]] } as Json"#,
    );
    ok(w.cli(&["compile", "explicit.yax"]));
    assert_eq!(
        w.eval("import ./explicit.nix"),
        json!({"mixed":[1,true,[null,"ok"]]})
    );
    w.write("api.yax", "v: Json => v");
    ok(w.cli(&["compile", "api.yax"]));
    assert_eq!(
        w.eval("(import ./api.nix) { a = [ 2 true null ]; }"),
        json!({"a":[2,true,null]})
    );
    fails(
        w.nix("(import ./api.nix) { a = [ (x: x) ]; }"),
        "expected Json",
    );
}

#[test]
fn freeform_submodules_keep_declared_namespaces_and_recursive_contracts() {
    let w = Workspace::new();
    w.write("eval.nix", r#"_: let
      option = type: { _type = "option"; inherit type; };
      bool = { name = "bool"; check = builtins.isBool; };
      str = { name = "str"; check = builtins.isString; };
      attrs = t: { name = "attrsOf"; nestedTypes.elemType = t; check = builtins.isAttrs; };
      list = t: { name = "listOf"; nestedTypes.elemType = t; check = builtins.isList; };
      either = a: b: { name = "either"; nestedTypes = { left=a; right=b; }; check = x: a.check x || b.check x; };
      tree = either bool (either (attrs tree) (list tree));
      sub = options: rec { name = "submodule"; getSubModules = []; substSubModules = _: { inherit getSubOptions; }; getSubOptions = _: options; };
    in { options = {
      settings = option (sub { _module.freeformType.value = attrs tree; nested.enabled = option bool; title = option str; });
      strict = option (sub { title = option str; });
      items = option (sub { _module.freeformType.value = attrs (sub { title = option str; }); });
      strings = option (sub { _module.freeformType.value = attrs str; });
      deepStrings = option (list (list (list (list str))));
      answer = option str;
    }; }"#);
    let src = r#"module Editor({ config, ... }) {
      settings.nested.free: true,
      settings.title: "hello",
      settings.nested.enabled: true,
      settings.table.a.b.c: [{ d: [true] }],
      items.arbitrary.title: "ok",
      answer: config.strings.anyName,
    }
    evalModulesWith(import ./eval.nix, { modules: [Editor] })"#;
    w.write("root.yax", src);
    ok(w.cli(&["check", "root.yax"]));
    for (from, to, error) in [
        ("[true]", "[42]", "settings.table.a.b.c"),
        (
            "settings.title: \"hello\"",
            "settings.title: true",
            "expects str",
        ),
        ("nested.enabled: true", "nested.enabled: 42", "expects bool"),
        ("nested.enabled: true", "nested.free: 42", "nested.free"),
        (
            "settings.table.a.b.c",
            "strict.table.a.b.c",
            "no option declaration",
        ),
        ("arbitrary.title", "arbitrary.typo", "no option declaration"),
    ] {
        w.write("root.yax", &src.replace(from, to));
        fails(w.cli(&["check", "root.yax"]), error);
    }
    w.write(
        "root.yax",
        r#"module Schema { options: { source: Opt::new(Value<List<List<List<int>>>> {}) } }
      module Case({ config, ... }) {
        import modules [Schema];
        settings.fromSource: config.source,
      }
      evalModulesWith(import ./eval.nix, { modules: [Case] })"#,
    );
    fails(w.cli(&["check", "root.yax"]), "settings.fromSource");
    w.write(
        "root.yax",
        &src.replace(
            "settings.table.a.b.c: [{ d: [true] }]",
            "settings.table: config.deepStrings",
        ),
    );
    fails(w.cli(&["check", "root.yax"]), "settings.table");
    w.write(
        "root.yax",
        &src.replace(
            "settings.nested.enabled: true",
            "settings.nested.enabled: config.strings.anyName",
        ),
    );
    fails(w.cli(&["check", "root.yax"]), "expects bool, found str");
}

#[test]
fn ordinary_evaluator_calls_use_the_locked_flake_input_before_export() {
    let w = Workspace::new();
    w.write(
        "platform/flake.nix",
        r#"{
      outputs = _: { lib.nixosSystem = { modules }: {
        options.enabled = { _type = "option"; type.name = "bool"; };
      }; };
    }"#,
    );
    let package = r#"module Host { enabled: true }
    {
      package.name: "local-platform",
      inputs.platform: { kind: "flake", path: "./platform" },
      outputs: inputs => { machine: inputs.platform.lib.nixosSystem({ modules: [Host] }) },
    }"#;
    w.write("package.yax", package);
    ok(w.cli(&["lock"]));
    ok(w.cli(&["check"]));
    w.write(
        "package.yax",
        &package.replace("enabled: true", "enabled: 123"),
    );
    fails(w.cli(&["check"]), "option enabled expects bool, found int");
}
