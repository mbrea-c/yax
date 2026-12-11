mod packages;
#[path = "prepare/mod.rs"]
mod prepare;
mod protocol;
mod support;
mod tagged;

use serde_json::json;
use std::{fs, path::Path};
use support::{Workspace, fails, ok, run};

#[test]
fn cli_help_version_and_usage_errors() {
    let w = Workspace::new();
    assert_eq!(ok(w.cli(&[])).trim_end(), ok(w.cli(&["--help"])).trim_end());
    let compile_help = ok(w.cli(&["compile", "--help"]));
    assert_eq!(compile_help, ok(w.cli(&["help", "compile"])));
    assert!(compile_help.contains("--check") && compile_help.contains("-o"));
    assert_eq!(
        ok(w.cli(&["-V"])).trim(),
        concat!("yax ", env!("CARGO_PKG_VERSION"))
    );

    for args in [
        &["compile", "-o"][..],
        &["check", "--check"],
        &["lsp", "extra"],
    ] {
        assert_eq!(w.cli(args).status.code(), Some(2), "{args:?}");
    }
    fails(w.cli(&["fmt", "--check", "-"]), "use fmt - on its own");
}

#[test]
fn check_progress_keeps_stdout_scriptable() {
    let w = Workspace::new();
    w.write("main.yax", "42");
    let result = w.cli(&["check", "main.yax"]);
    let log = String::from_utf8(result.stderr.clone()).unwrap();
    assert_eq!(ok(result), "int\n");
    assert!(
        log.contains("Checking main.yax") && log.contains("Finished in "),
        "{log}"
    );
    assert!(!log.contains('\x1b'));
    let quiet = w.cli(&["check", "-q", "main.yax"]);
    assert!(quiet.stderr.is_empty());
    assert_eq!(ok(quiet), "int\n");

    w.write("main.yax", "undefinedName");
    for args in [&["check", "main.yax"][..], &["-q", "check", "main.yax"]] {
        let failure = w.cli(args);
        assert!(!String::from_utf8_lossy(&failure.stderr).contains("Finished"));
        fails(failure, "undefinedName");
    }
}

#[test]
fn imports_keep_types_and_paths_when_output_moves() {
    let w = Workspace::new();
    w.write("data/settings.nix", "{ n = 10; }");
    w.write("lib/add.yax", "(x: int) => x + 1");
    w.write("entry.yax","let f = import ./lib/add.yax; cfg = import ./data/settings.nix; in { value: f(cfg.n); file: ./data/settings.nix; }");
    fs::create_dir(w.0.join("out here")).unwrap();
    assert!(ok(w.cli(&["check", "entry.yax"])).contains("value: int"));
    ok(w.cli(&["compile", "entry.yax", "-o", "out here/result.nix"]));
    assert!(w.0.join("lib/add.nix").exists());
    assert_eq!(
        w.eval(
            r#"let r = import (./. + "/out here/result.nix"); in [ r.value (import r.file).n ]"#
        ),
        json!([11, 10])
    );
    w.write("entry.yax", r#"(import ./lib/add.yax)("wrong")"#);
    fails(w.cli(&["check", "entry.yax"]), "expected int, found str");
}

#[test]
fn aliases_records_lists_and_lazy_boundary_checks() {
    let w = Workspace::new();
    w.write("policy.yax","interface Config { ports: Ports; enabled: bool; } type Ports = List<int>; (cfg: dyn Config) => { inheritPorts: cfg.ports; enabled: cfg.enabled; }");
    ok(w.cli(&["compile", "policy.yax"]));
    let call =
        "(import ./policy.nix { ports = [ 22 false ]; enabled = true; extra = throw \"unused\"; })";
    assert_eq!(
        w.eval(&format!("builtins.head {call}.inheritPorts")),
        json!(22)
    );
    fails(
        w.nix(&format!("builtins.elemAt {call}.inheritPorts 1")),
        "cfg.ports[]: expected int",
    );
    assert_eq!(
        w.eval("(import ./policy.nix { enabled = true; }).enabled"),
        json!(true)
    );
    fails(
        w.nix("(import ./policy.nix { enabled = true; }).inheritPorts"),
        "missing required field",
    );
    fails(w.nix("(import ./policy.nix 42).enabled"), "expected {");
    w.write("old.nix", "{ value = false; }");
    w.write("entry.yax", "(import ./old.nix).value as int");
    ok(w.cli(&["compile", "entry.yax"]));
    fails(
        w.nix("import ./entry.nix"),
        "entry.yax:1: cast: expected int",
    );
}

#[test]
fn untagged_unions_and_package_contracts_across_nix() {
    let w = Workspace::new();
    w.write(
        "api.yax",
        r#"type Scalar = str | bool | int;
        {
          scalar: (v: Scalar) => v,
          mixed: (xs: List<Scalar>) => xs,
          homogeneous: (xs: List<str> | List<int>) => xs,
          optional: (xs: List<int> | bool) => xs,
          item: (v: Package | int) => v,
          narrow: (v: Scalar) => v as str,
          inc: (v: int | float) => v + 1,
          package: (v: Package) => v,
        }"#,
    );
    ok(w.cli(&["compile", "api.yax"]));
    let values = r#"let a = import ./api.nix; in [
      (a.scalar true) (a.mixed [ "s" 42 ]) (a.homogeneous [1 2])
      (a.inc 2.5) (a.narrow "x")
    ]"#;
    assert_eq!(w.eval(values), json!([true, ["s", 42], [1, 2], 3.5, "x"]));
    fails(
        w.nix("(import ./api.nix).homogeneous [1 true]"),
        "expected List<str> | List<int>",
    );
    assert_eq!(
        w.eval(r#"builtins.head ((import ./api.nix).optional [ 42 (throw "unused") ])"#),
        json!(42)
    );
    assert_eq!(
        w.eval(r#"((import ./api.nix).item { type = "derivation"; }).type"#),
        json!("derivation")
    );
    fails(w.nix("(import ./api.nix).narrow 42"), "expected str");
    fails(
        w.nix("(import ./api.nix).scalar {}"),
        "expected str | bool | int",
    );
    fails(w.nix("(import ./api.nix).package {}"), "expected Package");
    assert_eq!(
        w.eval(r#"let p = builtins.storeDir + "/example"; in (import ./api.nix).package p == p"#),
        json!(true)
    );
    assert_eq!(
        w.eval(r#"((import ./api.nix).package {type="derivation"; unused=throw "lazy";}).type"#),
        json!("derivation")
    );
    w.write("client.yax", r#"(import ./api.yax).mixed(["s", 42, true])"#);
    ok(w.cli(&["compile", "client.yax"]));
    assert_eq!(w.eval("import ./client.nix"), json!(["s", 42, true]));
    w.write("bad.yax", "(v: int | str) => v + 1");
    fails(w.cli(&["check", "bad.yax"]), "numeric addition");
}

#[test]
fn conditional_and_dynamic_addition_preserve_types() {
    let w = Workspace::new();
    w.write(
        "entry.yax",
        "(opts) => if opts.enabled then opts.port + 2 else 22",
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix { enabled = false; }"), json!(22));
    assert_eq!(
        w.eval("import ./entry.nix { enabled = true; port = 20; }"),
        json!(22)
    );
    fails(
        w.nix(r#"import ./entry.nix { enabled = true; port = "20"; }"#),
        "addition: expected int",
    );
}

#[test]
fn float_literals_addition_and_foreign_contracts() {
    let w = Workspace::new();
    w.write(
        "entry.yax",
        r#"{
        neg: -0.125, whole: 1e2, total: (x: float => x + 2)(2.5),
        tiny: 1e-310, add: (x, y) => x + y, accept: x: float => x,
    }"#,
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("let v = import ./entry.nix; in [v.neg (builtins.typeOf v.whole) v.total (v.tiny > 0) (v.add 1 2.5)]"),
               json!([-0.125, "float", 4.5, true, 3.5]));
    fails(w.nix("(import ./entry.nix).accept 3"), "expected float");
    for (body, msg) in [
        ("1e999", "float out of range"),
        ("1.5e-", "expected digits"),
        ("(x: float => x)(1)", "expected float, found int"),
        ("false + 1.2", "expected int or float"),
    ] {
        w.write("bad.yax", body);
        fails(w.cli(&["check", "bad.yax"]), msg);
    }
}

#[test]
fn native_operators_preserve_types_precedence_and_nix_path_context() {
    let w = Workspace::new();
    w.write("asset.txt", "asset");
    w.write(
        "entry.yax",
        r#"{
        same: []++[1]++[2]==[1,2],
        unequal: "a"+"b"!="a",
        add: [1,2]:map(10:add),
        fractional: 2:add(0.5),
        path: ./asset.txt + ".bak",
        store: "asset=" + ./asset.txt,
        append: [1]:append([2]),
        filter: [1,2,1]:filter(1:equal),
        dynamic: (a,b) => a ++ b,
        empty: ([] ++ [41]):map(x => x + 1),
    }"#,
    );
    ok(w.cli(&["fmt", "entry.yax"]));
    let formatted = w.read("entry.yax");
    assert!(
        formatted.contains("[] ++ [1] ++ [2] == [1, 2]"),
        "{formatted}"
    );
    ok(w.cli(&["fmt", "--check", "entry.yax"]));
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("let v = import ./entry.nix; in [v.same v.unequal v.add v.fractional (builtins.typeOf v.path) (builtins.hasContext v.store) v.append v.filter (v.dynamic [0] [3]) v.empty]"),
        json!([true,true,[11,12],2.5,"path",true,[1,2],[1,1],[0,3],[42]]));
    for (source, msg) in [
        ("[1] ++ [false]", "incompatible types"),
        ("[1] ++ 2", "expected a list"),
        ("[1]:append([false])", "expected List<int>"),
        ("2:add(false)", "no overload"),
        ("1 == 2 != false", "parenthesize"),
        ("false + true", "cannot add"),
        (r#""hi" + 2"#, "expected int or float"),
    ] {
        w.write("bad.yax", source);
        fails(w.cli(&["check", "bad.yax"]), msg);
    }
}

#[test]
fn filesystem_json_and_dictionary_methods_preserve_value_types() {
    let w = Workspace::new();
    w.write("data/file.json", r#"{"n":42}"#);
    w.write(
        "entry.yax",
        r#"let
        file = ./data/file.json;
        entries = [{name: "a", value: 1}, {name: "a", value: 2}]:toAttrs();
        grow = (attrs: Attrs<int>) => attrs:mapAttrs((name, n) => n + 1);
    in {
        kind: ./data:readDir().${file:baseNameOf()},
        value: file:readFile():fromJSON().n,
        rendered: entries:toJSON(),
        replaced: "a-b":replaceStrings(["-"], ["+"]),
        count: grow(entries).a,
        first: entries:values(),
        text: 42:toString(),
        nil: null,
        shadow: let null = 4; in null,
        dynamic: x => x:baseNameOf(),
        bound: file:readFile,
        unbound: file::readFile,
        checked: attrs: Attrs<int> => attrs,
    }"#,
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval(r#"let v = import ./entry.nix; in [v.kind v.value v.rendered v.replaced v.count v.first v.text v.nil v.shadow (v.dynamic "a/b") (v.bound null) (v.unbound ./data/file.json null)]"#),
        json!(["regular",42,"{\"a\":1}","a+b",2,[1],"42",null,4,"b","{\"n\":42}","{\"n\":42}"]));
    assert_eq!(
        w.eval(r#"((import ./entry.nix).checked { a = 1; bad = false; }).a"#),
        json!(1)
    );
    fails(
        w.nix("((import ./entry.nix).checked { bad = false; }).bad"),
        "expected int",
    );
    for (source, msg) in [
        ("dict: Attrs<any> => dict::keys", "known concrete receiver"),
        ("[1]:toAttrs()", "toAttrs expects"),
        ("[{name: 2, value: false}]:toAttrs()", "toAttrs expects"),
        ("./data:readDir().a as int", "expected int, found str"),
        (
            "[{name: \"a\", value: 2}]:toAttrs().a as bool",
            "expected bool, found int",
        ),
        ("false:readFile()", "method"),
        ("(x => x):toJSON()", "method"),
        (r#""data":replaceStrings([1], [])"#, "List<str>"),
    ] {
        w.write("bad.yax", source);
        fails(w.cli(&["check", "bad.yax"]), msg);
    }
}

#[test]
fn computed_selections_parse_format_check_and_evaluate() {
    let w = Workspace::new();
    let source = r#"let lookup = (den, system: str, host: str) => den.hosts.${system}.${host};
        key = "ssh"; cfg = { hosts.dev.ssh: 22, "a.b": "ok" };
        in { port: lookup(cfg, "dev", key), dotted: cfg.${"a.b"},
             nested: "set ${cfg.${{ name: "a.b" }.name}}" }"#;
    let fmt = |s: &str| ok(w.stdin(&["fmt", "--max-width", "40", "-"], s.as_bytes()));
    let formatted = fmt(source);
    assert_eq!(fmt(&formatted), formatted);
    w.write("entry.yax", &formatted);
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(
        w.eval("import ./entry.nix"),
        json!({"port":22,"dotted":"ok","nested":"set ok"})
    );
    for (body, msg) in [
        ("{a:1}.${42}", "expected str"),
        ("{a:1}.${\"missing\"}", "unknown field missing"),
        ("42.${\"x\"}", "cannot select"),
        ("(key: int => {a:1}.${key})", "expected str"),
    ] {
        w.write("bad.yax", body);
        fails(w.cli(&["check", "bad.yax"]), msg);
    }
}

#[test]
fn explicit_record_fields_require_colons() {
    let w = Workspace::new();
    for source in [
        "{ n = 42; }",
        r#"{ outer: { "inner" = 42 } }"#,
        "{ den.default = {} }",
        "struct Host { port: int } Host { port = 22 }",
        "enum E { V { n: int } } E::V { n = 42 }",
        r#""${{ n = "text" }.n}""#,
    ] {
        w.write("entry.yax", source);
        for cmd in ["check", "compile", "fmt"] {
            fails(
                w.cli(&[cmd, "entry.yax"]),
                "expected ':' for an attribute value",
            );
        }
        assert_eq!(w.read("entry.yax"), source);
        assert!(!w.0.join("entry.nix").exists());
    }
}

#[test]
fn diagnostics_cover_parse_names_types_fields_and_cycles() {
    let w = Workspace::new();
    for (source, error) in [
        ("type A = Missing; true", "unknown type Missing"),
        ("type A = B; type B = A; 1", "cyclic type alias"),
        ("type int = bool; 1", "duplicate type"),
        ("(a: {x: int, x: bool}) => a", "duplicate field"),
        (
            "type Host = { port: int }; 1",
            "declare record fields in an interface",
        ),
        (
            "type Hosts = List<{ port: int }>; 1",
            "declare record fields in an interface",
        ),
        (
            "interface A {} type B = A & { port: int }; 1",
            "declare record fields in an interface",
        ),
        ("{ a.b: 1, a: {} }", "conflicting attribute"),
        ("{ a: {}, a.b: 1 }", "conflicting attribute"),
        ("(x: { a: int }) => x.missing", "unknown field missing"),
        (
            "((x: { a: int }) => x.a)({ a: true; })",
            "field a: expected int, found bool",
        ),
        ("[42, true]", "incompatible types"),
        ("if 0 then 1 else 2", "expected bool"),
        ("1(2)", "cannot call int"),
        ("true.x", "cannot select"),
        ("1 as str", "expected str"),
        ("let x = 1; in\n bad", "entry.yax:2:2: unknown variable"),
        ("{ unfinished: true next: 1 }", "expected ',' or '}'"),
        ("import ./missing.nix", "missing Nix import"),
        ("42 43", "expected end of file"),
    ] {
        w.write("entry.yax", source);
        fails(w.cli(&["compile", "entry.yax"]), error);
        assert!(!w.0.join("entry.nix").exists());
    }
    w.write("entry.yax", "import ./other.yax");
    w.write("other.yax", "import ./entry.yax");
    fails(w.cli(&["check", "entry.yax"]), "cyclic import");
    w.write("flake.yax", "{ outputs: 42; }");
    fails(w.cli(&["check"]), "outputs function");
}

#[test]
fn generated_files_are_reproducible_and_checked_before_writing() {
    let w = Workspace::new();
    w.write("entry.yax", "import ./lib.yax");
    w.write("lib.yax", "42");
    fails(
        w.cli(&["compile", "--check", "entry.yax"]),
        "missing generated",
    );
    ok(w.cli(&["compile", "entry.yax"]));
    ok(w.cli(&["compile", "--check", "entry.yax"]));
    let first = w.read("entry.nix");
    w.write("lib.yax", "41");
    fails(w.cli(&["compile", "--check", "entry.yax"]), "lib.nix");
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(first, w.read("entry.nix"));
    assert_eq!(w.eval("import ./entry.nix"), json!(41));
    w.write("entry.nix", "# hand-written\n1");
    w.write("lib.yax", "39");
    fails(w.cli(&["compile", "entry.yax"]), "hand-written");
    assert_eq!(w.read("entry.nix"), "# hand-written\n1");
    assert_eq!(w.eval("import ./lib.nix"), json!(41));
}

#[test]
fn literals_quoted_keys_shadowing_and_nested_lambdas_survive_nix() {
    let w = Workspace::new();
    w.write(
        "entry.yax",
        r#"let x = base + 1; base = 1; f = (raw: int) => (v: int) => raw + v; in {
        "if".value: f(x)(20); text: "\${literal}\\\"\n🦊"; min: -9223372036854775808;
    }"#,
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(
        w.eval("import ./entry.nix"),
        json!({"if":{"value":22},"text":"${literal}\\\"\n🦊","min":i64::MIN})
    );
}

#[test]
fn grouped_parameters_and_arguments_preserve_partial_application() {
    let w = Workspace::new();
    w.write("entry.yax", "let add = (x: int, y: int, z: int,) => x + y + z; inc = add(1, 2); in [add(10, 20, 12,), inc(39), add(1)(2)(39)]");
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix"), json!([42, 42, 42]));
    w.write("entry.yax", "((x, y: int) => y)(0, true)");
    fails(w.cli(&["check", "entry.yax"]), "expected int, found bool");
    w.write("entry.yax", "(x, x) => x");
    fails(w.cli(&["check", "entry.yax"]), "duplicate parameter x");
}

#[test]
fn formatting_wraps_calls_lambdas_and_lists_at_the_requested_display_width() {
    use unicode_width::UnicodeWidthStr;
    let w = Workspace::new();
    let source = r#"{ perSystem:nix.args.open-lib-pkgs-system((lib,pkgs,system)=>lib.optionalAttrs(nix.equal(system,"x86_64-linux"),{packages.vm:pkgs.vm;})); names:["界界","界界","界界","界界"]; }"#;
    for width in [24, 44, 80, 100] {
        let width_arg = width.to_string();
        let args = ["fmt", "--max-width", &width_arg, "-"];
        let formatted = ok(w.stdin(&args, source.as_bytes()));
        for line in formatted.lines() {
            assert!(line.width() <= width, "{width}: {line}");
        }
        assert_eq!(ok(w.stdin(&args, formatted.as_bytes())), formatted);
        if width == 100 {
            assert!(formatted.contains("(lib, pkgs, system) =>"), "{formatted}");
        } else if width == 44 {
            let lines: Vec<_> = formatted.lines().map(str::trim).collect();
            assert!(
                lines
                    .windows(3)
                    .any(|args| args == ["lib,", "pkgs,", "system"]),
                "{formatted}"
            );
        }
    }
    let source = "{ value: \"a single literal wider than the budget\"; }";
    let result = ok(w.stdin(&["fmt", "--max-width", "12", "-"], source.as_bytes()));
    assert!(
        result
            .lines()
            .filter(|line| line.width() > 12)
            .eq(["\"a single literal wider than the budget\""])
    );
    fails(w.cli(&["fmt", "--max-width", "0"]), "invalid value");
}

#[test]
fn formatter_separates_top_level_items_by_one_blank_line() {
    let w = Workspace::new();
    let source = "type Port=int;interface Host{port:Port;} # host\n\n\n# Configuration\nlet a=1;b=2;in{x:a;y:b;}";
    let expected = "type Port = int;\n\ninterface Host {\n  port: Port,\n} # host\n\n# Configuration\nlet\n  a = 1;\n  b = 2;\nin {\n  x: a,\n  y: b,\n}\n";
    for input in [source, expected] {
        assert_eq!(ok(w.stdin(&["fmt", "-"], input.as_bytes())), expected);
    }
}

#[test]
fn formatting_is_idempotent_preserves_comments_and_meaning() {
    let w = Workspace::new();
    let src = "interface Opt{ n:int; } # options\nlet f=(x:dyn Opt)=>x.n+1;in{# kept\nanswer:f({n:41;});}";
    w.write("entry.yax", src);
    fails(w.cli(&["fmt", "--check", "entry.yax"]), "needs formatting");
    let expected = ok(w.stdin(&["fmt", "-"], src.as_bytes()));
    ok(w.cli(&["fmt", "entry.yax"]));
    assert_eq!(expected, w.read("entry.yax"));
    assert!(expected.contains("} # options\n") && expected.contains("{ # kept\n"));
    ok(w.cli(&["fmt", "--check", "entry.yax"]));
    assert_eq!(expected, ok(w.stdin(&["fmt", "-"], expected.as_bytes())));
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix"), json!({"answer":42}));
    w.write("bad.yax", "{ x: ");
    fails(w.cli(&["fmt", "bad.yax"]), "expected an expression");
    assert_eq!(w.read("bad.yax"), "{ x: ");
}

#[test]
fn let_bindings_see_forward_references_and_respect_nested_scopes() {
    let w = Workspace::new();
    w.write(
        "entry.yax",
        "let x = f(1); f = (x: int) => x + y; y = let x = z; z = 40; in x + 1; in x",
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix"), json!(42));
    w.write("entry.yax", "let x = y; y = x; in x");
    fails(w.cli(&["check", "entry.yax"]), "recursive let binding");
    w.write("entry.yax", "let x = 1; x = 2; in x");
    fails(w.cli(&["check", "entry.yax"]), "duplicate let binding x");
}

#[test]
fn formatter_keeps_selection_after_literal_import_paths() {
    let w = Workspace::new();
    w.write("old.nix", "{ field = 42; }");
    w.write("entry.yax", "import ./old.nix  .field");
    ok(w.cli(&["fmt", "entry.yax"]));
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix"), json!(42));
}

#[test]
fn published_examples_interoperate_in_all_three_directions_offline() {
    let w = Workspace::new();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    ok(run(
        &root,
        env!("CARGO_BIN_EXE_yax"),
        &["compile", "--check", "legacy/service.yax"],
    ));
    ok(run(
        &root,
        env!("CARGO_BIN_EXE_yax"),
        &[
            "export",
            "fleet",
            "-o",
            w.0.join("release").to_str().unwrap(),
        ],
    ));
    let eval_flake = |s: &str| {
        let out = ok(run(
            &w.0,
            "nix",
            &[
                "--extra-experimental-features",
                "nix-command flakes",
                "eval",
                "--offline",
                "--no-write-lock-file",
                "--json",
                s,
            ],
        ));
        serde_json::from_str::<serde_json::Value>(&out).unwrap()
    };
    assert_eq!(
        eval_flake("path:./release#nixosModules.default.services.openssh.ports"),
        json!([2222])
    );
    w.write("flake.nix",r#"{
        inputs.fleet.url = "path:./release";
        outputs = { self, fleet }: { lib.ports = fleet.nixosModules.default.services.openssh.ports; };
    }"#);
    assert_eq!(eval_flake("path:.#lib.ports"), json!([2222]));
}

#[test]
fn pattern_defaults_whole_argument_and_reflection_match_nix() {
    let w = Workspace::new();
    w.write("module.yax", r#"let x = 5; in (args@{ yax_x, yaxBody, yaxArgs, builtins, y: int ? z + x, z: int ? 2, ... }) =>
        { value: y; args: args; }"#);
    ok(w.cli(&["compile", "module.yax"]));
    assert_eq!(
        w.eval("builtins.functionArgs (import ./module.nix)"),
        json!({
            "yax_x":false, "yaxBody":false, "yaxArgs":false, "builtins":false, "y":true, "z":true
        })
    );
    let apply = "let f=import ./module.nix; a={yax_x=100; yaxBody=0; yaxArgs=0; builtins=null; extra=true;}; in ";
    assert_eq!(
        w.eval(&format!(
            "{apply} [(f a).value (f (a // {{z=10;}})).value ((f a).args == a)]"
        )),
        json!([7, 15, true])
    );
    for path in ["value", "args.y"] {
        fails(
            w.nix(&format!("{apply} (f (a // {{y=true;}})).{path}")),
            "y: expected int",
        );
    }
    assert_eq!(
        w.eval(&format!("{apply} (f (a // {{y=true;}})).args.extra")),
        json!(true)
    );
    fails(w.nix("import ./module.nix {}"), "required argument");
}

#[test]
fn nix_callers_get_the_same_check_through_a_required_field_or_its_alias() {
    let w = Workspace::new();
    w.write(
        "port.yax",
        "args@{ port: int } => { direct: port; aliased: args.port; }",
    );
    ok(w.cli(&["compile", "port.yax"]));
    assert_eq!(
        w.eval("import ./port.nix { port = 22; }"),
        json!({"direct": 22, "aliased": 22})
    );
    for field in ["direct", "aliased"] {
        fails(
            w.nix(&format!(
                r#"(import ./port.nix {{ port = "oops"; }}).{field}"#
            )),
            "port.yax:1: port: expected int",
        );
    }
}

#[test]
fn pattern_contract_survives_yax_import_and_partial_application() {
    let w = Workspace::new();
    w.write("add.yax", "(n: int, { x: int, y: int ? n }) => x + y");
    w.write(
        "entry.yax",
        "let f = (import ./add.yax)(40); in f({ x:2; })",
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix"), json!(42));
    for arg in [
        "{}",
        "{ x:true; }",
        "{ x:2; y:false; }",
        "{ x:2; extra:0; }",
        "1",
    ] {
        w.write("entry.yax", &format!("(import ./add.yax)(40,{arg})"));
        fails(w.cli(&["check", "entry.yax"]), "expected {");
    }
    fails(
        w.nix("(import ./add.nix) 3 { x=1; extra=null; }"),
        "unexpected argument",
    );
    for (src, err) in [
        ("(a@{ a }) => a", "duplicate parameter"),
        ("({ x, x }) => x", "duplicate parameter"),
        ("({ x }, x) => x", "duplicate parameter"),
        ("({ x: int ? false }) => x", "expected int"),
        ("({ with }) => 0", "reserved Nix"),
        ("({ ..., x }) => x", "expected '}'"),
    ] {
        w.write("bad.yax", src);
        fails(w.cli(&["check", "bad.yax"]), err);
    }
}

#[test]
fn search_paths_use_nix_lookup_scope_and_keep_ambient_resolution_lazy() {
    let w = Workspace::new();
    w.write("dependency/default.nix", "{ value = 42; }");
    w.write(
        "entry.yax",
        r#"{ imported:(import <fixture>).value; unused:<missing/path>; }"#,
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(
        ok(run(
            &w.0,
            "nix-instantiate",
            &[
                "-I",
                "fixture=./dependency",
                "--eval",
                "--expr",
                "(import ./entry.nix).imported"
            ]
        ))
        .trim(),
        "42"
    );
    w.write(
        "entry.yax",
        r#"let
      answer = <kiln/amethyst>;
      __findFile = (scope: int, key: str) => { n:scope; name:key; };
      __nixPath = 42;
      module = ({ __findFile, ... }) => <other>;
    in { result:answer; injected:module({ __findFile:(ignored,key)=>key; }); }"#,
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(
        w.eval("import ./entry.nix"),
        json!({"result":{"n":42,"name":"kiln/amethyst"},"injected":"other"})
    );
    for src in [
        "<a//b>",
        "<a/>",
        "</escape>",
        "<>",
        "<has space>",
        "<unfinished",
        "<a${b}>",
    ] {
        w.write("bad.yax", src);
        assert!(!w.cli(&["check", "bad.yax"]).status.success(), "{src}");
    }
}

#[test]
fn patterns_and_search_paths_round_trip_through_the_formatter() {
    let w = Workspace::new();
    let short = "({__findFile,...})=>[<kiln/amethyst>]";
    assert_eq!(
        ok(w.stdin(&["fmt", "-"], short.as_bytes())),
        "{ __findFile, ... } => [<kiln/amethyst>]\n"
    );
    let src =
        "({firstArgument:List\n<List<int>>, # typed\nsecondArgument?firstArgument,...}@args)=>args";
    let args = ["fmt", "--max-width", "32", "-"];
    let formatted = ok(w.stdin(&args, src.as_bytes()));
    assert!(formatted.lines().all(|l| l.len() <= 32), "{formatted}");
    assert!(formatted.contains("\n  secondArgument"), "{formatted}");
    assert_eq!(ok(w.stdin(&args, formatted.as_bytes())), formatted);
    w.write("formatted.yax", &formatted);
    ok(w.cli(&["compile", "formatted.yax"]));
}

#[test]
fn flake_outputs_remain_reflectable_when_an_input_shadows_nix_builtins() {
    let w = Workspace::new();
    fs::create_dir(w.0.join("out")).unwrap();
    w.write(
        "flake.yax",
        "{ outputs:({ self, builtins, ... }) => { value:(builtins.value as int) + 1; }; }",
    );
    ok(w.cli(&["compile", "-o", "out/flake.nix", "flake.yax"]));
    let f = "(import ./out/flake.nix).outputs";
    assert_eq!(
        w.eval(&format!("builtins.functionArgs {f}")),
        json!({"self":false,"builtins":false})
    );
    assert_eq!(
        w.eval(&format!("({f} {{self={{}}; builtins.value=41;}}).value")),
        json!(42)
    );
    ok(w.cli(&["compile", "--check", "-o", "out/flake.nix", "flake.yax"]));
    w.write(
        "out/flake.yax-outputs.nix",
        "# Generated by yax. Edit the .yax source.\n0\n",
    );
    fails(
        w.cli(&["compile", "--check", "-o", "out/flake.nix", "flake.yax"]),
        "stale or missing",
    );
}

#[test]
fn bare_parameters_have_the_same_application_and_nix_pattern_semantics() {
    let w = Workspace::new();
    w.write("map.nix", "builtins.map");
    w.write(
        "entry.yax",
        r#"
        interface A { x: int; }
        interface B { y: int; }
        let
          map = import ./map.nix;
          add = x: int => y: int => x + y;
          both = pair: dyn A & dyn B => pair.x + pair.y;
          select = r: { xs: List<int> } => r.xs;
          f = all@{ x, bump ? n => n + 1, ... } => bump(all.x);
          g = { x: int, ... }@all => all.x + x;
          host = { port(self, n: int): int = 20 + n; };
        in {
          mapped: map(n => add(1)(n), select({ xs:[1, 2]; }));
          typed: both({ x:19; y:23; });
          direct: (n: int => n + 1)(41);
          bound: (host:port)(22);
          method: (if true then host:port else n: int => n)(2);
          defaults: f({ x:41; });
          aliases: g({ x:21; });
          f: f;
        }"#,
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("let e=import ./entry.nix; in [e.mapped e.typed e.direct e.bound e.method e.defaults e.aliases (builtins.functionArgs e.f)]"),
        json!([[2,3],42,42,42,22,42,42,{"x":false,"bump":true}]));
    w.write("bad.yax", "(port: int => port)(true)");
    fails(w.cli(&["check", "bad.yax"]), "expected int, found bool");
    w.write("bad.yax", "x, y => x + y");
    fails(w.cli(&["check", "bad.yax"]), "expected end of file");
}

#[test]
fn formatting_removes_redundant_lambda_delimiters() {
    let w = Workspace::new();
    let fmt = |s: &str| ok(w.stdin(&["fmt", "-"], s.as_bytes()));
    for (input, expected) in [
        ("((x,)=>x)(1)", "(x => x)(1)"),
        ("map((x:T)=>x:f(1),xs)", "map(x: T => x:f(1), xs)"),
        ("({ x, ... }@args,) => args.x", "{ x, ... }@args => args.x"),
        ("(x,y)=>(z)=>x+y+z", "(x, y) => z => x + y + z"),
        ("(obj:method)(1)", "(obj:method)(1)"),
        (
            "lib.mapAttrs((((hostName,_)=>mkAspectDag({hostName}))),hosts)",
            "lib.mapAttrs((hostName, _) => mkAspectDag({ hostName }), hosts)",
        ),
        ("f(xs, (x => x))", "f(xs, x => x)"),
        ("f((<T>(x: T) => x))", "f(<T>(x: T) => x)"),
        ("f((x => x)(42))", "f((x => x)(42))"),
        ("f((x => x) as any)", "f((x => x) as any)"),
    ] {
        let formatted = fmt(input);
        assert_eq!(formatted, format!("{expected}\n"));
        assert_eq!(fmt(&formatted), formatted);
    }
    let commented = "( # before\n x: int # type\n , # trailing\n ) # head\n => x";
    let formatted = fmt(commented);
    assert_eq!(fmt(&formatted), formatted);
    for comment in ["# before", "# type", "# trailing", "# head"] {
        assert!(formatted.contains(comment));
    }
    assert!(!formatted.contains(['(', ')', ',']));
    w.write("comments.yax", &formatted);
    ok(w.cli(&["check", "comments.yax"]));
}

#[test]
fn list_trailing_commas_follow_the_printed_layout() {
    let w = Workspace::new();
    let fmt =
        |src: &str, width: &str| ok(w.stdin(&["fmt", "--max-width", width, "-"], src.as_bytes()));
    for src in ["[1,2]", "[1, 2,]", "[\n  1,\n  2,\n]"] {
        let inline = fmt(src, "6");
        let vertical = fmt(src, "5");
        assert_eq!(inline, "[1, 2]\n");
        assert_eq!(vertical, "[\n  1,\n  2,\n]\n");
        assert_eq!(fmt(&vertical, "6"), inline);
        assert_eq!(fmt(&inline, "5"), vertical);
        w.write("list.yax", src);
        ok(w.cli(&["compile", "list.yax"]));
        assert_eq!(w.eval("import ./list.nix"), json!([1, 2]));
    }
    for (src, width, expected) in [
        ("[]", "6", "[]\n"),
        ("[]", "1", "[\n]\n"),
        ("[ # empty\n]", "20", "[ # empty\n]\n"),
        ("[1,]", "3", "[1]\n"),
        ("[{},]", "4", "[{}]\n"),
        ("[f({})]", "7", "[f({})]\n"),
        ("[12345678]", "9", "[\n12345678,\n]\n"),
        ("[[1,2,],[3,4,]]", "11", "[\n  [1, 2],\n  [3, 4],\n]\n"),
        (
            "[1, # first\n2 # last\n,]",
            "20",
            "[\n  1, # first\n  2, # last\n]\n",
        ),
        ("[{ k:1; }]", "80", "[{ k: 1 }]\n"),
        (
            "[{ k:1; other:2; }]",
            "80",
            "[\n  {\n    k: 1,\n    other: 2,\n  },\n]\n",
        ),
        ("[obj:f,]", "7", "[obj:f]\n"),
        (
            "[1,2]+reallylongname",
            "14",
            "[1, 2]\n  +\nreallylongname\n",
        ),
        ("f([1,2,],)", "80", "f([1, 2],)\n"),
        ("(x, y,) => [x,y,]", "80", "(x, y,) => [x, y]\n"),
    ] {
        let actual = fmt(src, width);
        assert_eq!(actual, expected, "{src}");
        assert_eq!(fmt(&actual, width), actual, "{src}");
    }
}

#[test]
fn single_field_attribute_sets_fit_in_bindings_and_calls() {
    let w = Workspace::new();
    let fmt =
        |src: &str, width: &str| ok(w.stdin(&["fmt", "--max-width", width, "-"], src.as_bytes()));
    let src = "{root:den.lib.resolveEntity(\"host\",{\nhost:host;\n});ctx:{\nhost:host;\n};}";
    let flat =
        "{\n  root: den.lib.resolveEntity(\"host\", { host: host }),\n  ctx: { host: host },\n}\n";
    let wrapped_call = "{\n  root: den.lib.resolveEntity(\n    \"host\",\n    { host: host }\n  ),\n  ctx: { host: host },\n}\n";
    for (input, width, expected) in [
        (src, "54", flat),
        (src, "53", wrapped_call),
        (
            "{ctx:{host:host;};a:0;}",
            "21",
            "{\n  ctx: {\n    host: host,\n  },\n  a: 0,\n}\n",
        ),
        (
            "{host:host; # keep\n}",
            "120",
            "{\n  host: host, # keep\n}\n",
        ),
        (
            "{host:let x=1; in x;}",
            "120",
            "{\n  host: let\n    x = 1;\n  in x,\n}\n",
        ),
        (
            "{ nested.foo:{x:1;}; }",
            "120",
            "{ nested.foo: { x: 1 } }\n",
        ),
        (
            "{ x:{a:1; b:2;}; }",
            "120",
            "{\n  x: {\n    a: 1,\n    b: 2,\n  },\n}\n",
        ),
        ("Host {port:2;}", "120", "Host { port: 2 }\n"),
        (
            "{ f(self): int = 3; }",
            "120",
            "{\n  f(self): int = 3,\n}\n",
        ),
        ("[1,{x:1;}]", "10", "[\n  1,\n  {\n    x: 1,\n  },\n]\n"),
        ("{x:\"界\";}", "11", "{ x: \"界\" }\n"),
        ("{x:\"界\";}", "10", "{\n  x: \"界\",\n}\n"),
    ] {
        let actual = fmt(input, width);
        assert_eq!(actual, expected, "{input} at width {width}");
        assert_eq!(fmt(&actual, width), actual);
    }
    assert_eq!(fmt(wrapped_call, "120"), flat);
}

#[test]
fn string_interpolation_preserves_scope_escapes_and_nix_context() {
    let w = Workspace::new();
    w.write("asset", "hello\n");
    w.write("native.nix", "x: x");
    let src = r#"let
      text = "hello ${{ value: "${name}"; }.value}!";
      name = "Yax";
      fromNix = import ./native.nix;
    in {
      text: text;
      dollars: ["\${name}", "$${name}", "\u0024${name}"];
      block: ''
        echo ''${HOME}
        echo "${fromNix(name)}"
      '';
      path: "${./asset}";
      drv: "${{ outPath: name; }}";
    }"#;
    w.write("entry.yax", src);
    ok(w.cli(&["fmt", "--max-width", "28", "entry.yax"]));
    ok(w.cli(&["fmt", "--max-width", "28", "--check", "entry.yax"]));
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("let x=import ./entry.nix; in [x.text x.dollars x.block x.drv (builtins.hasContext x.path) (x.path == \"${./asset}\")]"),
        json!(["hello Yax!", ["${name}", "$${name}", "$Yax"], "echo ${HOME}\necho \"Yax\"\n", "Yax", true, true]));
    for (source, diagnostic) in [
        (r#""${unknown}""#, "unknown variable unknown"),
        (r#""${42}""#, "cannot interpolate int"),
        (r#""${true}""#, "cannot interpolate bool"),
        (r#""${{ outPath: 42; }}""#, "cannot interpolate"),
        (r#""${{ __toString: true; }}""#, "cannot interpolate"),
        (r#"let a="${a}"; in a"#, "recursive let binding"),
        (r#""${}""#, "expected an expression"),
        ("''unfinished", "unterminated string"),
    ] {
        w.write("bad.yax", source);
        fails(w.cli(&["check", "bad.yax"]), diagnostic);
    }
}
