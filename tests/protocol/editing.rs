use super::*;

pub(super) fn pos_at(text: &str, byte: usize) -> Value {
    let (before, tail) = text[..byte]
        .rsplit_once('\n')
        .unwrap_or(("", &text[..byte]));
    json!({"line": if byte == tail.len() { 0 } else { 1 + before.matches('\n').count() }, "character":tail.encode_utf16().count()})
}

pub(super) fn request(id: i64, method: &str, uri: &Url, position: Value) -> Value {
    json!({"id":id,"method":format!("textDocument/{method}"),"params":{"textDocument":{"uri":uri.as_str()},"position":position}})
}

#[test]
fn definitions_follow_lexical_scopes_methods_types_and_unsaved_imports() {
    let w = Workspace::new();
    let main = Url::from_file_path(w.0.join("main.yax")).unwrap();
    let dep = Url::from_file_path(w.0.join("dep.yax")).unwrap();
    w.write("dep.yax", "{ saved: false }");
    let provider = "# unsaved\n{ conf.port: 22 }";
    let src = "struct Host { value: int }\nimpl Host { get(self): int = self.value }\nlet lib = import ./dep.yax; host = Host { value: 3 }; f = host => host; in { unicode: \"😀\", result: lib.conf.port, local: f(host), method: host:get(), builtin: [1]:length() }";
    let mut messages = vec![
        json!({"id":0,"method":"initialize"}),
        open(&dep, provider),
        open(&main, src),
    ];
    let cases = [
        ("host; in", "host =>", false),
        ("lib.conf", "lib = import", false),
        ("port, local", "port:", true),
        ("conf.port, local", "conf.port:", true),
        ("./dep.yax", "# unsaved", true),
        ("Host { value: 3", "Host { value: int", false),
        ("get(), builtin", "get(self)", false),
        ("value }\nlet", "value: int", false),
    ];
    for (i, (site, _, _)) in cases.iter().enumerate() {
        messages.push(request(
            i as i64 + 1,
            "definition",
            &main,
            pos_at(src, src.find(site).unwrap()),
        ));
    }
    messages.push(request(
        30,
        "definition",
        &main,
        pos_at(src, src.find("length()").unwrap()),
    ));
    messages.extend(shutdown());
    let frames = session(&w, messages);
    assert_eq!(
        response(&frames, 0)["result"]["capabilities"]["definitionProvider"],
        true
    );
    for (i, (site, target, external)) in cases.iter().enumerate() {
        let reply = &response(&frames, i as i64 + 1)["result"];
        let (uri, text) = if *external {
            (&dep, provider)
        } else {
            (&main, src)
        };
        assert_eq!(reply["uri"], uri.as_str(), "{site}: {reply}");
        assert_eq!(
            reply["range"]["start"],
            pos_at(text, text.find(target).unwrap()),
            "{site}"
        );
    }
    let location = &response(&frames, 30)["result"];
    let path = Url::parse(location["uri"].as_str().unwrap())
        .unwrap()
        .to_file_path()
        .unwrap();
    assert!(path.ends_with("collections.yax"));
    let source = std::fs::read_to_string(path).unwrap();
    assert_eq!(
        location["range"]["start"],
        pos_at(&source, source.find("length(self)").unwrap())
    );
}

#[test]
fn completions_work_mid_token_after_separators_and_in_unfinished_buffers() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("editing.yax")).unwrap();
    let dep = Url::from_file_path(w.0.join("dep.yax")).unwrap();
    let mut messages = vec![
        json!({"id":0,"method":"initialize"}),
        open(&dep, "{ port: 22, enabled: true, \"odd name\": 1 }"),
    ];
    let cases = [
        (
            "let hidden = (private => private); public = 22; in |",
            "public",
            "private",
        ),
        (
            "let lib = import ./dep.yax; in { emoji: \"😀\", value: lib.po|rt }",
            "port",
            "enabled",
        ),
        ("let lib = import ./dep.yax; in lib.|", "odd name", "map"),
        ("{ values: [1, 2]:|", "map", "readFile"),
        (
            "let hosts = [1]; selected = hosts:fi|",
            "filter",
            "readFile",
        ),
        ("let lib = import ./de|", "dep.yax", "missing.yax"),
        ("let lib = import ./|", "dep.yax", "missing.yax"),
        (
            "enum State { Ready, Waiting } State::Re|",
            "Ready",
            "Waiting",
        ),
        ("interface Host { port: int } x: Ho| => x", "Host", "false"),
        ("let r = { m(self): int = 2 }; in r:|", "m", "map"),
        ("let local = 9; in \"lo|cal\"", "", "local"),
        ("let local = 9; in 0 # lo|", "", "local"),
    ];
    for (i, (marked, _, _)) in cases.iter().enumerate() {
        let at = marked.find('|').unwrap();
        let src = marked.replace('|', "");
        if i == 0 {
            messages.push(open(&uri, &src));
        } else {
            messages.push(json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri.as_str(),"version":i+1},"contentChanges":[{"text":src}]}}));
        }
        messages.push(request(i as i64 + 1, "completion", &uri, pos_at(&src, at)));
    }
    messages.extend(shutdown());
    let frames = session(&w, messages);
    for (i, (marked, want, absent)) in cases.iter().enumerate() {
        let items = response(&frames, i as i64 + 1)["result"]
            .as_array()
            .unwrap();
        assert!(
            !items.iter().any(|x| x["label"] == *absent),
            "{marked}: {items:?}"
        );
        if want.is_empty() {
            assert!(items.is_empty());
            continue;
        }
        let item = items
            .iter()
            .find(|x| x["label"] == *want)
            .unwrap_or_else(|| panic!("{marked}: {items:?}"));
        if *want == "odd name" {
            assert_eq!(item["textEdit"]["newText"], "\"odd name\"");
        }
        if *want == "port" {
            let src = marked.replace('|', "");
            let offset = src.rfind("port }").unwrap();
            assert_eq!(
                item["textEdit"]["range"],
                json!({"start":pos_at(&src,offset),"end":pos_at(&src,offset+4)})
            );
        }
    }
}

#[test]
fn actions_apply_safe_range_and_kind_filtered_edits() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("editing.yax")).unwrap();
    let mut messages = vec![
        json!({"id":0,"method":"initialize","params":{"capabilities":{"workspace":{"workspaceEdit":{"documentChanges":true}}}}}),
    ];
    let cases = [
        (
            "{ \"😀\": 0, port |= 22 }",
            "quickfix",
            Some("{ \"😀\": 0, port : 22 }"),
        ),
        (
            "host => { |host: host }",
            "refactor",
            Some("host => { host }"),
        ),
        (
            "host => { |host }",
            "refactor.rewrite",
            Some("host => { host: host }"),
        ),
        (
            "{ |outer.inner: 1 }",
            "refactor.rewrite",
            Some("{ outer: { inner: 1 } }"),
        ),
        (
            "{ |outer: { inner: 1 } }",
            "refactor.rewrite",
            Some("{ outer.inner: 1 }"),
        ),
        (
            "{ a.b: 1, |a.c: 2 }",
            "refactor",
            Some("{ a: { b: 1, c: 2 } }"),
        ),
        (
            "{ |a.b: 1, x: 2, a.d.e: 3 }",
            "refactor",
            Some("{ a: { b: 1, d.e: 3 }, x: 2 }"),
        ),
        (
            "{ |a.b.c: 1, a.x: 2, a.b.d: 3 }",
            "refactor",
            Some("{ a.b: { c: 1, d: 3 }, a.x: 2 }"),
        ),
        (
            "{ \"😀\": 0, |\"a b\".first: 1, /* keep */ \"a b\".second: 2 }",
            "refactor",
            Some("{ \"😀\": 0, \"a b\": { first: 1, /* keep */ second: 2 } }"),
        ),
        (
            "{ |a.b: 1, /* belongs to x */ x: 2, a.c: 3 }",
            "refactor",
            None,
        ),
        (
            "{ |a /* belongs to path */ .b: 1, a.c: 2 }",
            "refactor",
            None,
        ),
        (
            "{\n  a.b: 1,\n  # comment for c\n  |a.c: 2,\n}",
            "refactor",
            Some("{\n  a: {\n    b: 1,\n    # comment for c\n    c: 2\n  },\n}"),
        ),
        ("host => { |host /* keep */: host }", "refactor", None),
        ("{ |port = 22 }", "refactor", None),
        ("{ |port = 22 }", "quickfix", None),
    ];
    for (i, (marked, kind, _)) in cases.iter().enumerate() {
        let text = marked.replace('|', "");
        let pos = pos_at(&text, marked.find('|').unwrap());
        if i == 0 {
            messages.push(open(&uri, &text));
        } else {
            messages.push(json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri.as_str(),"version":i+1},"contentChanges":[{"text":text}]}}));
        }
        messages.push(json!({"id":i+1,"method":"textDocument/codeAction","params":{"textDocument":{"uri":uri.as_str()},"range":{"start":pos,"end":pos},"context":{"diagnostics":[],"only":[kind]}}}));
    }
    messages.extend(shutdown());
    let frames = session(&w, messages);
    for (i, (marked, _, want)) in cases.iter().enumerate() {
        let items = response(&frames, i as i64 + 1)["result"]
            .as_array()
            .unwrap();
        let Some(want) = want else {
            assert!(items.is_empty(), "{marked}: {items:?}");
            continue;
        };
        assert_eq!(items.len(), 1, "{marked}: {items:?}");
        let change = &items[0]["edit"]["documentChanges"][0];
        assert_eq!(
            change["textDocument"],
            json!({"uri":uri.as_str(),"version":i+1})
        );
        let edit = &change["edits"][0];
        let text = marked.replace('|', "");
        let mut line: Vec<_> = text.encode_utf16().collect();
        let range = &edit["range"];
        let utf16_offset = |pos: &Value| {
            text.split_inclusive('\n')
                .take(pos["line"].as_u64().unwrap() as usize)
                .map(|line| line.encode_utf16().count())
                .sum::<usize>()
                + pos["character"].as_u64().unwrap() as usize
        };
        line.splice(
            utf16_offset(&range["start"])..utf16_offset(&range["end"]),
            edit["newText"].as_str().unwrap().encode_utf16(),
        );
        let revised = String::from_utf16(&line).unwrap();
        assert_eq!(&revised, want);
        w.write("result.yax", &revised);
        ok(w.cli(&["check", "result.yax"]));
    }
}

#[test]
fn native_package_definitions_follow_reexports_and_output_bindings() {
    let w = Workspace::new();
    let manifest = r#"import type { Host } from input::lib;
{inputs.lib.path:"./lib", outputs:{lib,...}=>{ host:lib.build, port:(h: dyn Host => h.port) }}"#;
    let provider =
        "mod types; pub import type { Host } from pkg::types; { outputs: i => { build: 42 } }";
    let types = "# unsaved declaration\npub interface Host { port: int }";
    w.write("package.yax", manifest);
    w.write("lib/package.yax", provider);
    w.write("lib/types.yax", "pub interface Host { port: int }");
    let main = Url::from_file_path(w.0.join("package.yax")).unwrap();
    let dep = Url::from_file_path(w.0.join("lib/package.yax")).unwrap();
    let decl = Url::from_file_path(w.0.join("lib/types.yax")).unwrap();
    let mut messages = vec![
        json!({"id":0,"method":"initialize","params":{"rootUri":Url::from_directory_path(&w.0).unwrap().as_str()}}),
        open(&decl, types),
        open(&main, manifest),
    ];
    for (id, at) in [
        (1, manifest.find("Host }").unwrap()),
        (2, manifest.find("Host =>").unwrap()),
        (3, manifest.find("h.port").unwrap() + 2),
        (4, manifest.find("lib.build").unwrap() + 4),
    ] {
        messages.push(request(id, "definition", &main, pos_at(manifest, at)));
    }
    messages.extend(shutdown());
    let frames = session(&w, messages);
    for (id, uri, source, needle) in [
        (1, &decl, types, "Host"),
        (2, &decl, types, "Host"),
        (3, &decl, types, "port"),
        (4, &dep, provider, "build"),
    ] {
        let result = &response(&frames, id)["result"];
        assert_eq!(result["uri"], uri.as_str(), "{id}: {result}");
        assert_eq!(
            result["range"]["start"],
            pos_at(source, source.find(needle).unwrap())
        );
    }
}
