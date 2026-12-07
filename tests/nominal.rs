mod support;
use serde_json::json;
use support::{Workspace, fails, ok};

#[test]
fn fleet_compiles_to_lazy_native_nix() {
    let w = Workspace::new();
    w.write("fleet.yax", include_str!("../examples/backends.yax"));
    ok(w.cli(&["fmt", "fleet.yax"]));
    let formatted = w.read("fleet.yax");
    assert_eq!(ok(w.stdin(&["fmt", "-"], formatted.as_bytes())), formatted);
    ok(w.cli(&["compile", "fleet.yax"]));
    assert_eq!(
        w.eval("import ./fleet.nix"),
        json!({"addresses":["dev.example.org","localhost"],"host":"dev.example.org","local":{"__tag":"Local","name":"workstation"}})
    );
}

#[test]
fn separate_interface_implementations_and_receiver_identity() {
    let w = Workspace::new();
    let decl = "interface A { f(self):int } interface B { f(self):int } struct S {n:int} impl A for S { f(self):int=self.n } impl B for S { f(self):int=self.n+1 }";
    w.write(
        "main.yax",
        &format!("{decl} let s=S{{n:41}}; in [A::f(s),<S as B>::f(s),(s as dyn B):f()]"),
    );
    ok(w.cli(&["compile", "main.yax"]));
    assert_eq!(w.eval("import ./main.nix"), json!([41, 42, 42]));
    for (source, error) in [
        (format!("{decl} S{{n:1}}:f()"), "ambiguous"),
        (format!("{decl} A::f"), ""),
        (format!("{decl} (s: dyn A) => s::f"), "concrete receiver"),
        (
            "interface A {name:str} enum E {X,Y{name:str}} impl A for E {} 1".into(),
            "E::X is missing field",
        ),
        (
            "let a={f(self):int=1}; b={f(self):int=2}; in a::f(b)()".into(),
            "expected",
        ),
        (
            "interface A {name:str} let id=<T:A>(x:T)=>x; in id(42)".into(),
            "expected",
        ),
    ] {
        w.write("bad.yax", &source);
        fails(w.cli(&["check", "bad.yax"]), error);
    }
    w.write(
        "captures.yax",
        "let make = (n:int) => {n:n, f(self):int=n+self.n}; a=make(2); b=make(40); in a::f(b)()",
    );
    ok(w.cli(&["compile", "captures.yax"]));
    assert_eq!(w.eval("import ./captures.nix"), json!(42));
}

#[test]
fn default_methods_and_bounded_calls_preserve_the_public_value() {
    let w = Workspace::new();
    let defs = "interface A {n:int, f(self):int, g(self):int=self:f()+1} enum E {V{n:int}} impl A for E {f(self):int=self.n}";
    w.write("main.yax",&format!("{defs} let e=E::V{{n:41}}; keep=<T:A>(x:T)=>x; call=<T:A>(x:T)=>x:g(); in {{first:keep(e),second:keep<E>(e),answer:call<E>(e),list:[e] as List<dyn A>}}"));
    ok(w.cli(&["compile", "main.yax"]));
    assert_eq!(
        w.eval("let r=import ./main.nix; in [r.first r.second r.answer]"),
        json!([{"__tag":"V","n":41},{"__tag":"V","n":41},42])
    );
    w.write(
        "bad.yax",
        &format!("{defs} let keep=<T:A>(x:T)=>x; in keep<int>"),
    );
    fails(w.cli(&["check", "bad.yax"]), "does not satisfy");
}

#[test]
fn bounds_are_checked_on_generic_methods_and_explicit_instantiations() {
    let w = Workspace::new();
    let defs = "interface A {n:int} interface Tools {read<T:A>(self,x:T):int=x.n} struct S {n:int}";
    w.write(
        "main.yax",
        &format!("{defs} let t=Tools{{}}; in [t:read(S{{n:42}}),t:read<S>(S{{n:7}})]"),
    );
    ok(w.cli(&["compile", "main.yax"]));
    assert_eq!(w.eval("import ./main.nix"), json!([42, 7]));
    for expr in [
        "Tools{}:read<int>(1)",
        "let f=<T:A>(x:int)=>x; in f<int>(1)",
    ] {
        w.write("bad.yax", &format!("{defs} {expr}"));
        fails(w.cli(&["check", "bad.yax"]), "does not satisfy");
    }
}

#[test]
fn intersections_adapt_at_fields_lists_and_branches_without_forcing_payloads() {
    let w = Workspace::new();
    w.write("foreign.nix", r#"{payload=throw "unused payload";}"#);
    w.write("main.yax",r#"interface A {f(self):int} interface B {f(self):int}
        struct S {n:int,payload:str} impl A for S {f(self):int=self.n} impl B for S {f(self):int=self.n+1}
        let s=S{n:41,payload:(import ./foreign.nix).payload};
          pair = x:dyn A & dyn B => [A::f(x), B::f(x)];
          read = x:{ items:List<dyn A> } => x.items:map(b=>b:f());
          values={items:[s]};
        in {pair:pair(s), items:read(values), yes: (if true then s else s) as dyn A}"#);
    ok(w.cli(&["compile", "main.yax"]));
    assert_eq!(
        w.eval("let v=import ./main.nix; in [v.pair v.items]"),
        json!([[41, 42], [41]])
    );
}

#[test]
fn generic_interface_defaults_dispatch_on_a_bounded_field() {
    let w = Workspace::new();
    w.write("main.yax","interface A {f(self):int} struct S {n:int} impl A for S {f(self):int=self.n} interface Box<T:A> {item:T, get(self):T=self.item, call(self):int=self.item:f()} let b=Box{item:S{n:42}}; in [b:call(),b:get():f()]");
    ok(w.cli(&["compile", "main.yax"]));
    assert_eq!(w.eval("import ./main.nix"), json!([42, 42]));
}

#[test]
fn bounded_callback_and_explicit_nix_boundary() {
    let w = Workspace::new();
    w.write("raw.nix", r#"{__tag="V";n=42;}"#);
    w.write("main.yax","interface A {f(self):int} enum E {V{n:int}} impl A for E {f(self):int=self.n} let op=<T:A>(x:T)=>x:f(); raw=import ./raw.nix as E; in [raw]:map(op)");
    ok(w.cli(&["compile", "main.yax"]));
    assert_eq!(w.eval("import ./main.nix"), json!([42]));
}
