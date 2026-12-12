use super::editing::{pos_at, request};
use super::*;

fn token(text: &str, anchor: &str, name: &str) -> Value {
    let start = text.find(anchor).unwrap() + anchor.find(name).unwrap();
    json!({"start":pos_at(text,start),"end":pos_at(text,start+name.len())})
}

#[test]
fn nested_family_navigation_follows_includes() {
    let w = Workspace::new();
    w.write(
        "package.yax",
        "pub namespace fleet; pub namespace feature; { outputs: i => {} }",
    );
    let fixture = include_str!("../fixtures/split-families.yax");
    let (types, rest) = fixture.split_once("module HomesFeature").unwrap();
    let (child, rest) = rest.split_once("module Person").unwrap();
    let feature = format!("pub module HomesFeature{child}");
    let fleet = format!("{types}module Person{rest}")
        .replace("[HomesFeature]", "[pkg::feature::HomesFeature]");
    w.write("feature.yax", &feature);
    w.write("fleet.yax", &fleet);
    let src = Url::from_file_path(w.0.join("feature.yax")).unwrap();
    let dest = Url::from_file_path(w.0.join("fleet.yax")).unwrap();
    let root = Url::from_directory_path(&w.0).unwrap();
    let mut messages = vec![
        json!({"id":0,"method":"initialize","params":{"rootUri":root.as_str(),"capabilities":{}}}),
        open(&src, &feature),
        request(
            1,
            "definition",
            &src,
            token(&feature, "in Systems", "Systems")["start"].clone(),
        ),
        request(
            2,
            "definition",
            &src,
            token(&feature, "requires { user }", "user")["start"].clone(),
        ),
    ];
    messages.extend(shutdown());
    let frames = session(&w, messages);
    for (id, anchor, name) in [(1, "family Systems", "Systems"), (2, "param(user:", "user")] {
        assert_eq!(
            response(&frames, id)["result"],
            json!({"uri":dest.as_str(),"range":token(&fleet,anchor,name)})
        );
    }
}

#[test]
fn family_navigation_follows_selected_modules_and_unsaved_rows() {
    let w = Workspace::new();
    w.write(
        "package.yax",
        r#"pub mod fleet; pub recursive mod features; { outputs: i => {} }"#,
    );
    let fixture = include_str!("../fixtures/row-parameters.yax");
    let (types, modules) = fixture.split_once("module Login").unwrap();
    let (login, rest) = modules.split_once("module Desktop").unwrap();
    let feature =
        format!("import type {{ User }} from pkg::fleet;\npub module pkg::features::Login{login}");
    let fleet = format!("{types}module Desktop{rest}")
        .replace("struct User", "pub struct User")
        .replace("[Login]", "[pkg::features::Login]")
        .replace("entrypoint: Login", "entrypoint: pkg::features::Login");
    w.write("features/login.yax", &feature);
    w.write("fleet.yax", &fleet);
    w.write(
        "features/unrelated.yax",
        r#"pub module pkg::features::Unrelated {
      param(key: str) from ["unused"];
      family Systems requires { key } at systems[key];
      options: { systems: Opt::new(AttrsOfSubmodules {}) },
    }"#,
    );
    let main = Url::from_file_path(w.0.join("fleet.yax")).unwrap();
    let dep = Url::from_file_path(w.0.join("features/login.yax")).unwrap();
    let root = Url::from_directory_path(&w.0).unwrap();
    let mut messages = vec![
        json!({"id":0,"method":"initialize","params":{"rootUri":root.as_str(),"capabilities":{"textDocument":{"hover":{"contentFormat":["markdown","plaintext"]}}}}}),
        open(&main, &fleet),
    ];
    let family = token(&fleet, "family Systems", "Systems");
    let imported = token(&fleet, "import modules [pkg::features::Login]", "Login");
    let host = token(&fleet, "param(host:", "host");
    let user = token(&fleet, "param(user:", "user");
    let declare = token(&feature, "pub module pkg::features::Login", "Login");
    let contrib = token(&feature, "contribute Systems", "Systems");
    let first = |id, method, uri: &Url, r: &Value| request(id, method, uri, r["start"].clone());
    let references = |id, uri: &Url, r: &Value, include| {
        let mut req = first(id, "references", uri, r);
        req["params"]["context"] = json!({"includeDeclaration":include});
        req
    };
    // References include the selected module even while its source is closed.
    messages.push(references(1, &main, &family, false));
    messages.push(first(2, "definition", &main, &imported));
    messages.push(first(3, "hover", &main, &imported));
    messages.push(first(4, "documentHighlight", &main, &family));
    for (id, needle, name) in [
        (5, "within Systems", "Systems"),
        (6, "requires { host }", "host"),
        (7, "from host.users", "host"),
        (8, "when user.manageHome", "user"),
    ] {
        messages.push(first(id, "definition", &main, &token(&fleet, needle, name)));
    }
    messages.push(open(&dep, &feature));
    messages.push(first(9, "definition", &dep, &contrib));
    messages.push(first(10, "hover", &dep, &contrib));
    messages.push(first(
        11,
        "definition",
        &dep,
        &token(&feature, "params(user: User)", "user"),
    ));
    messages.push(first(
        12,
        "definition",
        &dep,
        &token(&feature, "accounts[user.login]", "user"),
    ));
    messages.push(references(13, &dep, &declare, true));
    // Rebuild the index against the unsaved buffer, including shifted declaration ranges.
    let shifted = format!("# edited 😀\n{fleet}");
    messages.push(json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":main.as_str(),"version":2},"contentChanges":[{"text":shifted}]}}));
    messages.push(first(14, "definition", &dep, &contrib));
    messages.extend(shutdown());
    let frames = session(&w, messages);
    let result = |id| &response(&frames, id)["result"];
    assert_eq!(result(0)["capabilities"]["referencesProvider"], true);
    assert_eq!(result(0)["capabilities"]["documentHighlightProvider"], true);
    let location = |uri: &Url, r: &Value| json!({"uri":uri.as_str(),"range":r});
    let refs = result(1).as_array().unwrap();
    assert!(refs.contains(&location(&dep, &contrib)), "{refs:?}");
    assert!(!refs.contains(&location(&main, &family)));
    assert!(
        refs.iter()
            .all(|loc| loc["uri"] == main.as_str() || loc["uri"] == dep.as_str())
    );
    assert_eq!(*result(2), location(&dep, &declare));
    assert_eq!(
        result(3)["contents"],
        json!({"kind":"markdown","value":"```yax\nmodule pkg::features::Login params(user: User)\n```"})
    );
    assert_eq!(result(3)["range"], imported);
    let highlights = result(4).as_array().unwrap();
    assert!(highlights.contains(&json!({"range":family,"kind":3})));
    assert!(
        highlights.contains(&json!({"range":token(&fleet,"within Systems","Systems"),"kind":2}))
    );
    assert_eq!(
        highlights.len(),
        1 + refs.iter().filter(|r| r["uri"] == main.as_str()).count()
    );
    for (id, r) in [
        (5, &family),
        (6, &host),
        (7, &host),
        (8, &user),
        (9, &family),
    ] {
        assert_eq!(*result(id), location(&main, r), "request {id}");
    }
    let binding = token(&feature, "params(user: User)", "user");
    assert_eq!(*result(12), location(&dep, &binding));
    assert_eq!(result(10)["range"], contrib);
    assert_eq!(
        result(10)["contents"]["value"],
        "```yax\nfamily Systems requires { host: Host } at systems[host.name]\n```"
    );
    let refs = result(13).as_array().unwrap();
    assert!(refs.contains(&location(&dep, &declare)));
    assert!(refs.contains(&location(&main, &imported)));
    assert_eq!(
        *result(14),
        location(&main, &token(&shifted, "family Systems", "Systems"))
    );
}

#[test]
fn references_distinguish_a_native_argument_from_a_family_parameter() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("family.yax")).unwrap();
    let source = include_str!("../fixtures/family-args.yax");
    let row = token(source, "params(user: int)", "user");
    let native = token(source, "Homes({ user", "user");
    let mut messages = vec![json!({"id":0,"method":"initialize"}), open(&uri, source)];
    for (id, site) in [(1, &row), (2, &native)] {
        messages.push(request(
            id,
            "documentHighlight",
            &uri,
            site["start"].clone(),
        ));
    }
    messages.extend(shutdown());
    let frames = session(&w, messages);
    let rows = response(&frames, 1)["result"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.contains(&json!({"range":token(source,"row: user","user"),"kind":2})));
    let native_refs = response(&frames, 2)["result"].as_array().unwrap();
    assert_eq!(native_refs.len(), 2);
    assert!(native_refs.contains(&json!({"range":token(source,"native: user","user"),"kind":2})));
}

#[test]
fn a_discovered_contribution_can_have_two_family_definitions() {
    let w = Workspace::new();
    w.write(
        "package.yax",
        "mod roots; pub recursive mod parts; { outputs: inputs => {} }",
    );
    let fleet = r#"module First {
      import modules from pkg::parts;
      param(name: str) from ["one"];
      family Homes requires { name } at first[name];
      options: { first: Opt::new(AttrsOfSubmodules {}) },
    }
    module Second {
      import modules from pkg::parts;
      param(name: str) from ["two"];
      family Homes requires { name } at second[name];
      options: { second: Opt::new(AttrsOfSubmodules {}) },
    }
    First"#;
    let part = "pub module Shared { contribute Homes {} }";
    w.write("roots.yax", fleet);
    w.write("parts/shared.yax", part);
    let root = Url::from_file_path(w.0.join("roots.yax")).unwrap();
    let feature = Url::from_file_path(w.0.join("parts/shared.yax")).unwrap();
    // Resolve the contributed family against both compositions.
    let mut messages = vec![json!({"id":0,"method":"initialize"}), open(&root, fleet)];
    let mut refs = request(
        1,
        "references",
        &root,
        token(fleet, "family Homes", "Homes")["start"].clone(),
    );
    refs["params"]["context"] = json!({"includeDeclaration":false});
    messages.push(refs);
    let prefix = token(fleet, "pkg::parts", "parts");
    messages.push(request(3, "definition", &root, prefix["start"].clone()));
    messages.push(request(
        4,
        "completion",
        &root,
        pos_at(fleet, fleet.find("::parts").unwrap() + 4),
    ));
    let manifest = w.read("package.yax");
    let manifest_uri = Url::from_file_path(w.0.join("package.yax")).unwrap();
    messages.push(open(&manifest_uri, &manifest));
    messages.push(request(
        5,
        "definition",
        &manifest_uri,
        token(&manifest, "recursive mod parts", "parts")["start"].clone(),
    ));
    messages.push(open(&feature, part));
    messages.push(request(
        2,
        "definition",
        &feature,
        token(part, "contribute Homes", "Homes")["start"].clone(),
    ));
    messages.extend(shutdown());
    let frames = session(&w, messages);
    assert_eq!(
        response(&frames, 1)["result"],
        json!([{"uri":feature.as_str(),"range":token(part,"contribute Homes","Homes")}])
    );
    assert_eq!(
        response(&frames, 3)["result"],
        json!({"uri": feature.as_str(), "range": token(part, "module Shared", "Shared")})
    );
    assert!(
        response(&frames, 4)["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["label"] == "parts" && item["kind"] == 9)
    );
    assert_eq!(
        response(&frames, 5)["result"],
        json!({"uri":feature.as_str(),"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":0}}})
    );
    let definitions = response(&frames, 2)["result"].as_array().unwrap();
    assert_eq!(definitions.len(), 2);
    for dest in ["first", "second"] {
        let anchor = format!("family Homes requires {{ name }} at {dest}");
        assert!(
            definitions
                .contains(&json!({"uri":root.as_str(),"range":token(fleet,&anchor,"Homes")}))
        );
    }
}
