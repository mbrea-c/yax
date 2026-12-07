mod support;
use serde_json::json;
use support::{Workspace, fails, ok};

#[test]
fn default_override_bound_unbound_and_function_fields_evaluate_in_nix() {
    let w = Workspace::new();
    w.write("map.nix", "builtins.map");
    w.write(
        "hosts.yax",
        r#"
        interface Service extends Ports, Named {}
        interface Named { name: str; }
        interface Ports extends HasPort { portAt(self, n: int): int = self.port + n; }
        interface HasPort { port: int; }
        type View = dyn Named & dyn Ports;
        let
          a = Service { name:"a"; port:10; portAt:(x)=>99; };
          b = Service { name:"b"; port:20; portAt(self, x)=self.port+x+100; };
          view = (s: View) => s:portAt(1);
          f = b::portAt;
          map = import ./map.nix;
        in { field:a.portAt(3); bound:(a:portAt)(3); ports:map(a:portAt,[1,2]);
             override:view(b); rebound:f(b,3); a:a; b:b; }
    "#,
    );
    ok(w.cli(&["compile", "hosts.yax"]));
    assert_eq!(w.eval("let h=import ./hosts.nix; in [ h.field h.bound h.ports h.override h.rebound (h.a.__methods.portAt (h.a // {port=60;}) 4) ]"),json!([99,13,[11,12],121,123,64]));
    w.write("consumer.yax", "let h=import ./hosts.yax; in h.a:portAt(2)");
    ok(w.cli(&["compile", "consumer.yax"]));
    assert_eq!(w.eval("import ./consumer.nix"), json!(12));
}

#[test]
fn anonymous_methods_capture_lexical_values_and_can_call_each_other() {
    let w = Workspace::new();
    w.write("entry.yax",r#"let a = { port:20; next(self,n:int):int=self.port+n; twice(self,n:int)=self:next(n)+self:next(n); value(self):int=k; }; k=3;
      in [a:twice(1), a:value(), (a::value)(a)()]"#);
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix"), json!([42, 3, 3]));
}

#[test]
fn diamonds_require_an_override_only_for_distinct_implementations() {
    let w = Workspace::new();
    let shared = "interface Root { f(self,x:int):int=x; } interface L extends Root {} interface R extends Root {} interface Child extends L,R {}";
    w.write("entry.yax", &format!("{shared} Child {{}}:f(42)"));
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix"), json!(42));
    let clash = "interface L { f(self,x:int):int=x; } interface R { f(self,y:int):int=y+1; } interface Child extends L,R {}";
    w.write("entry.yax", &format!("{clash} Child {{}}"));
    fails(w.cli(&["check", "entry.yax"]), "conflicting defaults");
    w.write(
        "entry.yax",
        &format!("{clash} Child {{ f(self,x)=x+2; }}:f(40)"),
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix"), json!(42));
    w.write(
        "entry.yax",
        &format!(
            "{clash} interface Final extends Child {{ f(self,x:int):int=x+3; }} Final {{}}:f(39)"
        ),
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix"), json!(42));
}

#[test]
fn foreign_methods_are_checked_lazily_and_casts_do_not_install_defaults() {
    let w = Workspace::new();
    w.write(
        "native.nix",
        r#"{ port=40; __methods.inc=self: n: self.port+n; broken="bad"; }"#,
    );
    let prefix = "interface Port { port:int; broken:int; inc(self, n:int):int=1; } let h=import ./native.nix as dyn Port; in ";
    w.write("entry.yax", &format!("{prefix} h:inc(2)"));
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix"), json!(42));
    w.write("native.nix", "{port=40;}");
    fails(w.nix("import ./entry.nix"), "missing required field");
    w.write(
        "native.nix",
        r#"{port=40; __methods.inc=self: n: "wrong";}"#,
    );
    fails(w.nix("import ./entry.nix"), "expected int");
    w.write("native.nix", "{port=40; __methods.inc=7;}");
    fails(w.nix("import ./entry.nix"), "expected");
}

#[test]
fn interfaces_report_invalid_programs_before_writing() {
    let w = Workspace::new();
    for (source, error) in [
        (
            "interface A extends B {} interface B extends A {} 1",
            "cyclic interface",
        ),
        ("interface A extends Missing {} 1", "unknown parent"),
        (
            "interface A { v:int; } interface B { v:str; } type C=dyn A & dyn B; 1",
            "incompatible requirements",
        ),
        (
            "interface A { f(self,x:int):int; } interface B { f(self,x:str):int; } interface C extends A,B {} 1",
            "incompatible signatures",
        ),
        (
            "interface A { f(self,x:int):int; } A {}",
            "missing required method",
        ),
        (
            "interface A { f(self,x:int):int; } A { f(self,x:str)=1; }",
            "incompatible signature",
        ),
        ("interface A { f(self,x:int):int=false; } 1", "expected int"),
        ("interface A { v:int; } A {v:false;}", "expected"),
        ("interface A { v:int; } A {}", "expected"),
        ("let a={f:(x)=>x;}; in a:f(1)", "unknown method"),
        (
            "interface A { f(self,x:int):int=x; } A {}.f(1)",
            "unknown field",
        ),
        (
            "interface A { f(self,x:int):int=x; } A {}:f(true)",
            "expected int",
        ),
        (
            "interface A { f(self,x:int):int=x; } A {}::f(2,1)",
            "expected",
        ),
        (
            "interface A { v:int; } type B=dyn A & int; 1",
            "intersection requires record",
        ),
    ] {
        w.write("bad.yax", source);
        fails(w.cli(&["compile", "bad.yax"]), error);
        assert!(!w.0.join("bad.nix").exists());
    }
}

#[test]
fn formatter_preserves_selectors_annotations_and_top_level_item_boundaries() {
    let w = Workspace::new();
    let source = "type N=int;interface A{v:N;f(self,x:N):N=self.v+x;}interface B extends A{}\nlet a=B{v:40;};in(a : f)(2)";
    w.write("entry.yax", source);
    ok(w.cli(&["fmt", "entry.yax"]));
    let formatted = w.read("entry.yax");
    assert!(formatted.contains("type N = int;\n\ninterface A {\n  v: N,\n  f(self, x: N): N = self.v + x,\n}\n\ninterface B extends A {}\n\nlet"),"{formatted}");
    assert!(formatted.contains("(a:f)(2)"));
    assert_eq!(ok(w.stdin(&["fmt", "-"], formatted.as_bytes())), formatted);
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix"), json!(42));
}

#[test]
fn inherited_unbound_method_rejects_a_different_concrete_receiver() {
    let w = Workspace::new();
    w.write("entry.yax","interface A { n:int; f(self,x:int):int=self.n+x; } interface B extends A { extra:bool; } let a=B{n:1;extra:true; comment:2;}; b=A{n:40;}; in a::f(b,2)");
    fails(w.cli(&["check", "entry.yax"]), "expected");
}

#[test]
fn more_specific_diamond_override_dominates_its_ancestor() {
    let w = Workspace::new();
    w.write("entry.yax","interface Root { f(self):int=0; } interface Left extends Root { f(self):int=42; } interface Right extends Root {} interface Child extends Right,Left {} Child {}:f()");
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix"), json!(42));
}

#[test]
fn raw_method_tables_keep_their_receiver_contract_at_a_dynamic_boundary() {
    let w = Workspace::new();
    w.write(
        "native.nix",
        "{ v=42; __methods.f=self: n: if builtins.isBool self.v then 0 else self.v+n; }",
    );
    w.write("wrong.nix", "{v=false;}");
    w.write("entry.yax","interface A { v:int; f(self,n:int):int; } let a=import ./native.nix as dyn A; in a::f(import ./wrong.nix,0)");
    fails(w.cli(&["check", "entry.yax"]), "concrete receiver");
    w.write(
        "entry.yax",
        "interface A { f(self,n:int):int; } { __methods.f:(receiver:int,n:int)=>receiver+n; } as dyn A",
    );
    fails(w.cli(&["check", "entry.yax"]), "expected");
    w.write(
        "entry.yax",
        "let a={__methods.f:(receiver,n:int)=>receiver+n;}; in a::f(40,2)",
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("import ./entry.nix"), json!(42));
}

#[test]
fn flake_outputs_can_use_defaults_that_construct_other_interfaces() {
    let w = Workspace::new();
    w.write("flake.yax","interface A { answer(self):int=B {}:number(); } interface B { number(self):int=42; } { outputs:(inputs)=>{lib.answer:A {}:answer();}; }");
    ok(w.cli(&["compile"]));
    assert_eq!(
        ok(support::run(
            &w.0,
            "nix",
            &[
                "--extra-experimental-features",
                "nix-command flakes",
                "eval",
                "--offline",
                "--no-write-lock-file",
                "--json",
                "path:.#lib.answer"
            ]
        ))
        .trim(),
        "42"
    );
}

#[test]
fn anonymous_unbound_method_requires_its_own_concrete_receiver() {
    let w = Workspace::new();
    let defs = "let proto={n:1; unrelated:true; f(self,p:int)=self.n+p;}; in ";
    w.write("entry.yax", &format!("{defs} proto::f({{n:40;}},2)"));
    fails(w.cli(&["check", "entry.yax"]), "expected");
    w.write("entry.yax", &format!("{defs} proto::f({{n:false;}},2)"));
    fails(w.cli(&["check", "entry.yax"]), "expected");
}
