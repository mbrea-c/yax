mod support;
use serde_json::json;
use support::{Workspace, fails, ok};

#[test]
fn theme_defaults_inference_and_bound_methods() {
    let w = Workspace::new();
    w.write("theme.yax", include_str!("../examples/generics/theme.yax"));
    ok(w.cli(&["fmt", "theme.yax"]));
    ok(w.cli(&["fmt", "--check", "theme.yax"]));
    let formatted = w.read("theme.yax");
    assert_eq!(ok(w.stdin(&["fmt", "-"], formatted.as_bytes())), formatted);
    ok(w.cli(&["compile", "theme.yax"]));
    assert_eq!(
        w.eval("import ./theme.nix"),
        json!({"background":"#2e3440","levels":[100,30]})
    );
}

#[test]
fn generic_functions_and_record_methods_survive_import_and_extraction() {
    let w = Workspace::new();
    w.write(
        "lib.yax",
        r#"{
      singleton: <T>(x: T) => [x],
      choose<T>(self, a:T, b:T):T = if self.dark then b else a,
      dark: true,
    }"#,
    );
    w.write(
        "entry.yax",
        r#"let lib=import ./lib.yax; pick=lib:choose; other=lib::choose; in {
        names: lib.singleton("hi"), ints:lib.singleton<int>(2), a:pick(1,2), b:pick(false,true),
        c:other(lib,"left","right"),
    }"#,
    );
    ok(w.cli(&["fmt", "lib.yax"]));
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(
        w.eval("import ./entry.nix"),
        json!({"names":["hi"],"ints":[2],"a":2,"b":true,"c":"right"})
    );
}

#[test]
fn list_and_attrset_builtins_typecheck_chain_and_dispatch() {
    let w = Workspace::new();
    w.write(
        "foreign.nix",
        "{ __methods.keys = self: _: [ \"custom\" ]; }",
    );
    w.write(
        "entry.yax",
        r#"let
        xs=[{v:1, keep:true},{v:9,keep:false}];
        keep=xs:filter(x=>x.keep):map(x=>x.v);
        map=keep:map;
        attrs={a:1,b:2};
        custom={keys(self):str="mine"};
        foreign=import ./foreign.nix;
    in {
        ints:map(x=>x+1), strings:map(x=>"s"), total:keep:fold(10,(sum,n)=>sum+n),
        empty:[]:fold(7,(acc,n)=>acc), all:xs:all(x=>x.keep), any:xs:any(x=>x.keep),
        length:xs:length(), keys:attrs:keys(), vals:attrs:values(),
        changed:attrs:mapAttrs((k,v)=>v+1), custom:custom:keys(), dynamic:foreign:keys(),
        unbound:keep::map([4],x=>x+1),
    }"#,
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(
        w.eval("import ./entry.nix"),
        json!({"ints":[2],"strings":["s"],"total":11,"empty":7,"all":false,"any":true,"length":2,"keys":["a","b"],"vals":[1,2],"changed":{"a":2,"b":3},"custom":"mine","dynamic":["custom"],"unbound":[5]})
    );
}

#[test]
fn invalid_generic_programs_fail_at_check_time() {
    let w = Workspace::new();
    for (source, error) in [
        (
            "interface Theme<T>{a:T,b:T} Theme{a:1,b:false}",
            "expected int",
        ),
        ("interface Theme<T>{a:T} Theme<str>{a:1}", "expected"),
        (
            "interface Theme<T>{a:T} Theme<int,str>{a:1}",
            "expected 1 type arguments",
        ),
        (
            "interface Theme<T>{a:T} x: dyn Theme => x",
            "missing type arguments",
        ),
        ("interface A { dup<T>(self,x:T):T=x+1 } 1", "expected int"),
        ("let id=<T>(x:T)=>x; in id<int>(true)", "expected int"),
        ("[{red:1}]:map(c=>c.reed)", "unknown field reed"),
        ("[1]:filter(x=>x+1)", "expected"),
        ("[1]:fold(0,(a,b)=>true)", "expected"),
        (
            "interface A { f<T>(self,x:T):T } A { f(self,x:int):int=x }",
            "incompatible signature",
        ),
    ] {
        w.write("entry.yax", source);
        fails(w.cli(&["check", "entry.yax"]), error);
    }
}
#[test]
fn specialized_inheritance_overrides_and_polymorphic_callbacks() {
    let w = Workspace::new();
    w.write(
        "entry.yax",
        r#"
        interface Theme<T> { a:T, pick(self):T=self.a }
        interface Named<T> extends Theme<T> { name:str }
        interface Fixed extends Named<int> {}
        interface Choose { f<T>(self,x:T):T }
        interface Also { f<U>(self,x:U):U }
        interface Both extends Choose, Also {}
        let
          fixed=Fixed {a:7, name:"seven"};
          generic=Both { f<S>(self,x:S):S=x };
          id=<A>(x:A)=>x;
          first=<A,B>(a:A,b:B)=>a;
          keep=first(11);
          patt=<T>({v:T})=>v;
        in { inherited:fixed::pick(fixed)(), mapped:[1,2]:map(id), overridden:generic:f("x"),
             partially:[keep("x"),keep(true)], pat:patt({v:17}) }
    "#,
    );
    ok(w.cli(&["fmt", "entry.yax"]));
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(
        w.eval("import ./entry.nix"),
        json!({"inherited":7,"mapped":[1,2],"overridden":"x","partially":[11,11],"pat":17})
    );
}

#[test]
fn generic_contracts_check_dynamic_nix_values_when_forced() {
    let w = Workspace::new();
    w.write("wrong.nix", r#"{ __methods.id = self: x: false; }"#);
    w.write("entry.yax",r#"interface A { id<T>(self,x:T):T }
        let a=import ./wrong.nix as dyn A; in { lazy:42, inferred:a:id(7), explicit:(a:id<str>)("ok") }"#);
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(w.eval("(import ./entry.nix).lazy"), json!(42));
    fails(w.nix("(import ./entry.nix).inferred"), "expected int");
    fails(w.nix("(import ./entry.nix).explicit"), "expected str");
}
#[test]
fn specialized_named_functions_preserve_nix_formals() {
    let w = Workspace::new();
    w.write(
        "entry.yax",
        "let f=<T>({builtins:T, yaxCheckedCall:T ? builtins,...})=>yaxCheckedCall; in f<int>",
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(
        w.eval("builtins.functionArgs (import ./entry.nix)"),
        json!({"builtins":false,"yaxCheckedCall":true})
    );
    assert_eq!(w.eval("import ./entry.nix { builtins=42; }"), json!(42));
    fails(
        w.nix("import ./entry.nix { builtins=false; }"),
        "expected int",
    );
}
#[test]
fn open_records_accept_hidden_fields_and_custom_collection_methods() {
    let w = Workspace::new();
    w.write(
        "entry.yax",
        r#"
        interface Visible { a:int }
        let
          values=x:dyn Visible=>x:values();
          keys=x:dyn Visible=>x:keys();
          attrs={a:1};
          unbound=attrs::values;
        in {
          open:values({a:1,b:"two"}),
          unbound:unbound({a:1,b:false})(),
          overridden:keys({a:1,keys(self)=["custom"]}),
          exact:attrs:values():map(x=>x+1),
        }
    "#,
    );
    ok(w.cli(&["compile", "entry.yax"]));
    assert_eq!(
        w.eval("import ./entry.nix"),
        json!({"open":[1,"two"],"unbound":[1,false],"overridden":["custom"],"exact":[2]})
    );
}
