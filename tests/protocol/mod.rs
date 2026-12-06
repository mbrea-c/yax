mod client;
mod editing;
mod navigation;
mod responsiveness;

use crate::support::{Workspace, ok};
use serde_json::{Value, json};
use url::Url;

fn session(w: &Workspace, messages: Vec<Value>) -> Vec<Value> {
    session_with(w, &["lsp"], messages)
}
fn session_with(w: &Workspace, args: &[&str], messages: Vec<Value>) -> Vec<Value> {
    let mut stdin = Vec::new();
    for mut msg in messages {
        msg["jsonrpc"] = json!("2.0");
        let body = serde_json::to_vec(&msg).unwrap();
        stdin.extend(format!("Content-Length: {}\r\n\r\n", body.len()).bytes());
        stdin.extend(body);
    }
    let output = ok(w.stdin(args, &stdin));
    let mut frames = Vec::new();
    let mut rest = output.as_str();
    while !rest.is_empty() {
        let (header, tail) = rest.split_once("\r\n\r\n").unwrap();
        let length = header
            .strip_prefix("Content-Length: ")
            .unwrap()
            .parse()
            .unwrap();
        let (body, next) = tail.split_at(length);
        frames.push(serde_json::from_str(body).unwrap());
        rest = next;
    }
    frames
}
fn response(frames: &[Value], id: i64) -> &Value {
    frames.iter().find(|v| v["id"] == id).unwrap()
}
fn open(uri: &Url, text: &str) -> Value {
    json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri.as_str(),"version":1,"languageId":"yax","text":text}}})
}
fn shutdown() -> [Value; 2] {
    [
        json!({"id":50,"method":"shutdown"}),
        json!({"method":"exit"}),
    ]
}
// Decode the wire format as an editor would, then compare the text actually
// covered by each token. UTF-16 slicing also catches offsets into a surrogate pair.
fn highlights(source: &str, reply: &Value, legend: &Value) -> Vec<(String, String)> {
    let data = reply["result"]["data"].as_array().unwrap();
    assert!(data.len().is_multiple_of(5));
    let lines: Vec<Vec<u16>> = source.lines().map(|s| s.encode_utf16().collect()).collect();
    let (mut line, mut start, mut end) = (0, 0, 0);
    let mut result = Vec::new();
    for fields in data.as_chunks::<5>().0 {
        let n = |i: usize| fields[i].as_u64().unwrap() as usize;
        if n(0) != 0 {
            line += n(0);
            start = 0;
            end = 0;
        }
        start += n(1);
        assert!(start >= end && n(2) > 0);
        end = start + n(2);
        assert_eq!(n(4), 0);
        let text = String::from_utf16(&lines[line][start..end]).unwrap();
        result.push((text, legend[n(3)].as_str().unwrap().to_string()));
    }
    result
}

#[test]
fn module_imports_families_and_receivers_have_consistent_semantic_roles() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("fleet.yax")).unwrap();
    let source = include_str!("../fixtures/editor-highlights.yax");
    for augment in [false, true] {
        let mut messages = vec![
            json!({"id":0,"method":"initialize","params":{"capabilities":{"textDocument":{"semanticTokens":{"augmentsSyntaxTokens":augment}}}}}),
            open(&uri, source),
            json!({"id":1,"method":"textDocument/semanticTokens/full","params":{"textDocument":{"uri":uri.as_str()}}}),
        ];
        messages.extend(shutdown());
        let frames = session(&w, messages);
        let tokens = highlights(
            source,
            response(&frames, 1),
            &response(&frames, 0)["result"]["capabilities"]["semanticTokensProvider"]["legend"]["tokenTypes"],
        );
        for name in ["nixframe", "minikit", "gitslayer", "panopticon"] {
            let import = [
                ("pkg", "keyword"),
                ("::", "operator"),
                ("hosts", "namespace"),
                ("::", "operator"),
                (name, "namespace"),
                ("::", "operator"),
                ("Inventory", "type"),
            ]
            .map(|(a, b)| (a.into(), b.into()));
            assert!(
                tokens.windows(import.len()).any(|w| w == import),
                "{name}: {tokens:?}"
            );
        }
        for (child, role) in [
            ("types", "keyword"),
            ("fleet", "keyword"),
            ("machines", "keyword"),
            ("Editor", "namespace"),
        ] {
            assert!(
                tokens.windows(3).any(|w| w[0].0 == "pkg"
                    && w[0].1 == role
                    && w[1].0 == "::"
                    && w[2].0 == child),
                "pkg before {child} should be {role}: {tokens:?}"
            );
        }
        for (token, role) in [
            ("pkg", "property"),
            ("import", "keyword"),
            ("modules", "keyword"),
            ("input", "namespace"),
            ("policy", "namespace"),
            ("contracts", "namespace"),
            ("recursive", "keyword"),
            ("machines", "namespace"),
            ("network", "namespace"),
            ("features", "namespace"),
            ("Base", "type"),
            ("contribute", "keyword"),
            ("requires", "keyword"),
            ("at", "keyword"),
            ("within", "keyword"),
            ("param", "keyword"),
            ("Homes", "type"),
            ("channel", "method"),
            ("self", "property"),
        ] {
            assert!(
                tokens.contains(&(token.into(), role.into())),
                "{token}: {tokens:?}"
            );
        }
        assert!(
            tokens
                .iter()
                .filter(|(s, _)| s == "host")
                .all(|(_, ty)| ty == "parameter")
        );
        assert_eq!(
            tokens
                .iter()
                .filter(
                    |(s, ty)| s == "self" && ty == if augment { "selfKeyword" } else { "keyword" }
                )
                .count(),
            2
        );
    }
}

#[test]
fn computed_key_and_float_have_editor_types_and_tokens() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("key.yax")).unwrap();
    let source = r#"key: String => { value: 0.25 }.${key}"#;
    let doc = json!({"uri":uri.as_str()});
    let mut requests = vec![
        json!({"id":0,"method":"initialize"}),
        open(&uri, source),
        json!({"id":1,"method":"textDocument/semanticTokens/full","params":{"textDocument":doc}}),
    ];
    for (id, offset) in [
        (2, source.find("0.25").unwrap()),
        (3, source.rfind("key").unwrap()),
    ] {
        requests.push(json!({"id":id,"method":"textDocument/hover","params":{"textDocument":doc,"position":{"line":0,"character":offset}}}));
    }
    requests.extend(shutdown());
    let frames = session(&w, requests);
    assert_eq!(response(&frames, 2)["result"]["contents"]["value"], "Float");
    assert_eq!(
        response(&frames, 3)["result"]["contents"]["value"],
        "String"
    );
    let legend = &response(&frames, 0)["result"]["capabilities"]["semanticTokensProvider"]["legend"]
        ["tokenTypes"];
    let tokens = highlights(source, response(&frames, 1), legend);
    assert!(tokens.contains(&("0.25".into(), "number".into())));
    assert!(tokens.contains(&("${".into(), "operator".into())));
    assert_eq!(
        tokens
            .iter()
            .filter(|(s, role)| s == "key" && role == "parameter")
            .count(),
        2
    );
}

#[test]
fn invalid_record_assignment_points_at_the_equals_sign() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("fields.yax")).unwrap();
    let mut requests = vec![
        json!({"id":0,"method":"initialize"}),
        open(&uri, "{ port = 22; }"),
    ];
    requests.extend(shutdown());
    let frames = client::checked_session(&w, &["lsp"], requests, &uri);
    let diagnostic = frames
        .iter()
        .find(|f| f["method"] == "textDocument/publishDiagnostics")
        .unwrap()["params"]["diagnostics"][0]
        .clone();
    assert!(
        diagnostic["message"]
            .as_str()
            .unwrap()
            .contains("expected ':'")
    );
    assert_eq!(
        diagnostic["range"],
        json!({
            "start": {"line":0,"character":7}, "end": {"line":0,"character":8}
        })
    );
}

#[test]
fn semantic_tokens_follow_syntax_scope_and_unsaved_edits() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("colors.yax")).unwrap();
    let doc = json!({"uri":uri.as_str()});
    let source = "interface Opt { if: Int; }\r\nlet f = (x: dyn Opt) => x.if + 1;\r\nin { \"🦊\": f({ if: 2; }); file: import ./old.nix; } # 尾";
    let broken = "🦊 \"unfinished\r\n# still highlighted\r\ntrue";
    let tokens = |id| json!({"id":id,"method":"textDocument/semanticTokens/full","params":{"textDocument":doc}});
    let mut requests = vec![
        json!({"id":0,"method":"initialize"}),
        open(&uri, source),
        tokens(1),
        json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri.as_str(),"version":2},"contentChanges":[{"text":broken}]}}),
        tokens(2),
        json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri.as_str(),"version":3},"contentChanges":[{"text":""}]}}),
        tokens(3),
        json!({"method":"textDocument/didClose","params":{"textDocument":doc}}),
        tokens(4),
    ];
    requests.extend(shutdown());
    let frames = session(&w, requests);
    let provider = &response(&frames, 0)["result"]["capabilities"]["semanticTokensProvider"];
    assert_eq!(provider["full"], true);
    let legend = &provider["legend"]["tokenTypes"];
    let expected = [
        ("interface", "keyword"),
        ("Opt", "type"),
        ("if", "property"),
        ("Int", "type"),
        ("let", "keyword"),
        ("f", "function"),
        ("=", "operator"),
        ("x", "parameter"),
        ("dyn", "keyword"),
        ("Opt", "type"),
        ("=>", "operator"),
        ("x", "parameter"),
        ("if", "property"),
        ("+", "operator"),
        ("1", "number"),
        ("in", "keyword"),
        ("\"🦊\"", "property"),
        ("f", "function"),
        ("if", "property"),
        ("2", "number"),
        ("file", "property"),
        ("import", "keyword"),
        ("./old.nix", "string"),
        ("# 尾", "comment"),
    ]
    .map(|(a, b)| (a.to_owned(), b.to_owned()));
    assert_eq!(highlights(source, response(&frames, 1), legend), expected);
    assert_eq!(
        highlights(broken, response(&frames, 2), legend),
        [
            ("\"unfinished", "string"),
            ("# still highlighted", "comment"),
            ("true", "keyword")
        ]
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
    );
    assert_eq!(response(&frames, 3)["result"]["data"], json!([]));
    assert_eq!(response(&frames, 4)["error"]["code"], -32602);
}

#[test]
fn grouped_parameters_accept_arbitrary_line_breaks_in_the_editor() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("multiline.yax")).unwrap();
    let source = "let add = (\r\n  first: Int, # first operand\n\tsecond: Int,\nthird: Int,\n)\n=> first + second + third; in add(1,\n 2,\t3)";
    let args = ["--max-width", "23"];
    let expected = ok(w.stdin(&["fmt", args[0], args[1], "-"], source.as_bytes()));
    let mut requests = vec![
        json!({"id":0,"method":"initialize"}),
        open(&uri, source),
        json!({"id":1,"method":"textDocument/formatting","params":{"textDocument":{"uri":uri.as_str()},"options":{"tabSize":2,"insertSpaces":true}}}),
    ];
    requests.extend(shutdown());
    let frames = client::checked_session(&w, &["lsp", args[0], args[1]], requests, &uri);
    let diagnostics = frames
        .iter()
        .find(|frame| frame["method"] == "textDocument/publishDiagnostics")
        .unwrap();
    assert_eq!(diagnostics["params"]["diagnostics"], json!([]));
    assert_eq!(response(&frames, 1)["result"][0]["newText"], expected);
}

#[test]
fn native_input_hover_and_diagnostics_follow_unsaved_provider_signatures() {
    let w = Workspace::new();
    let manifest = r#"{inputs.policy.path:"./policy";outputs:{policy,...}=>{port:policy.lib.ssh({port:22;});};}"#;
    let provider =
        "interface Options { port: Int; } { outputs:i=>{lib.ssh:o: dyn Options=>o.port;}; }";
    w.write("package.yax", manifest);
    w.write("policy/package.yax", provider);
    let root = Url::from_file_path(w.0.join("package.yax")).unwrap();
    let dependency = Url::from_file_path(w.0.join("policy/package.yax")).unwrap();
    let mut requests = vec![
        json!({"id":0,"method":"initialize","params":{"rootUri":Url::from_directory_path(&w.0).unwrap().as_str()}}),
        open(&root, manifest),
        json!({"id":1,"method":"textDocument/hover","params":{"textDocument":{"uri":root.as_str()},"position":{"line":0,"character":manifest.find("ssh(").unwrap()}}}),
        open(&dependency, &provider.replace("Int", "String")),
    ];
    requests.extend(shutdown());
    let frames = client::checked_session(&w, &["lsp"], requests, &root);
    let hover = response(&frames, 1)["result"]["contents"]["value"]
        .as_str()
        .unwrap();
    assert_eq!(hover, "(dyn Options) -> Int");
    let error = frames
        .iter()
        .filter(|f| f["params"]["uri"] == root.as_str())
        .flat_map(|f| f["params"]["diagnostics"].as_array().into_iter().flatten())
        .find(|d| {
            d["message"]
                .as_str()
                .is_some_and(|m| m.contains("field port: expected String, found Int"))
        })
        .unwrap();
    assert_eq!(
        error["range"]["start"]["character"],
        manifest.find("22").unwrap()
    );
}

#[test]
fn hover_distinguishes_inventory_and_native_arguments_with_the_same_name() {
    let w = Workspace::new();
    let source = include_str!("../fixtures/family-args.yax");
    let uri = Url::from_file_path(w.0.join("family.yax")).unwrap();
    let mut messages = vec![json!({"id":0,"method":"initialize"}), open(&uri, source)];
    for (id, line) in [
        "contribute Homes({ user",
        "native: user",
        "contribute Homes params(user)",
        "row: user",
    ]
    .iter()
    .enumerate()
    {
        let (index, text) = source
            .lines()
            .enumerate()
            .find(|(_, s)| s.contains(line))
            .unwrap();
        messages.push(json!({"id":id+1,"method":"textDocument/hover","params":{
            "textDocument":{"uri":uri.as_str()},"position":{"line":index,"character":text.find("user").unwrap()}}}));
    }
    messages.extend(shutdown());
    let frames = session(&w, messages);
    for (id, expected) in [(1, "String"), (2, "String"), (3, "Int"), (4, "Int")] {
        assert_eq!(
            response(&frames, id)["result"]["contents"]["value"],
            expected
        );
    }
}

#[test]
fn hover_shows_the_evaluators_string_predicate_on_the_option_key() {
    let w = Workspace::new();
    w.write(
        "eval.nix",
        r#"_: { options.hostname = { _type = "option"; type = {
      name = "strMatching"; functor.payload.pattern = "[a-z]+";
      check = s: builtins.match "[a-z]+" s != null;
    }; }; }"#,
    );
    let uri = Url::from_file_path(w.0.join("editor.yax")).unwrap();
    let source = r#"module Editor { hostname: "laptop" }
evalModulesWith(import ./eval.nix, { modules: [Editor] })"#;
    let mut requests = vec![
        json!({"id":0,"method":"initialize"}),
        open(&uri, source),
        json!({"id":1,"method":"textDocument/hover","params":{
            "textDocument":{"uri":uri.as_str()},"position":{"line":0,"character":source.find("hostname").unwrap()}
        }}),
    ];
    requests.extend(shutdown());
    let frames = session(&w, requests);
    assert_eq!(
        response(&frames, 1)["result"]["contents"],
        json!({"kind":"plaintext","value":"String\nNix option pattern: [a-z]+"})
    );
    let mut messages = vec![
        json!({"id":0,"method":"initialize","params":{"capabilities":{"textDocument":{"hover":{"contentFormat":["markdown","plaintext"]}}}}}),
        open(&uri, source),
        editing::request(
            1,
            "hover",
            &uri,
            editing::pos_at(source, source.find("hostname").unwrap()),
        ),
    ];
    messages.extend(shutdown());
    let frames = session(&w, messages);
    assert_eq!(
        response(&frames, 1)["result"]["contents"],
        json!({"kind":"markdown","value":"```yax\nString\n```\n\nNix option pattern\n\n```text\n[a-z]+\n```"})
    );
}

#[test]
fn hover_targets_the_attribute_name_and_its_inferred_type() {
    let w = Workspace::new();
    let flake = Url::from_file_path(w.0.join("flake.yax")).unwrap();
    let fleet = r#"{
      description: "Laptop";
      inputs.inventory.url: "path:./inventory";
      inputs.policy.url: "path:./policy";
      outputs: { policy, inventory, ... } => let laptop = inventory.lib.laptop;
        in policy.lib.ssh(laptop);
    }"#;
    let module = Url::from_file_path(w.0.join("module.yax")).unwrap();
    let quoted = r#"let cfg = { "🦊"."a\u002eb": 42; }; in cfg."🦊"."a.b""#;
    let mut requests = vec![
        json!({"id":0,"method":"initialize"}),
        open(&flake, fleet),
        open(&module, quoted),
    ];
    // Each needle starts at the key being requested. The expected range covers
    // the literal source spelling, including quotes and escapes.
    let cases = [
        (&flake, fleet, "description:", "description", "String"),
        (
            &flake,
            fleet,
            "inputs.inventory.url:",
            "inputs",
            "{ inventory: { url: String }, policy: { url: String } }",
        ),
        (
            &flake,
            fleet,
            "inputs.policy.url:",
            "inputs",
            "{ inventory: { url: String }, policy: { url: String } }",
        ),
        (
            &flake,
            fleet,
            "inventory.url:",
            "inventory",
            "{ url: String }",
        ),
        (&flake, fleet, "url: \"path:./inventory\"", "url", "String"),
        (&flake, fleet, "ssh(laptop)", "ssh", "Dyn"),
        (&module, quoted, r#""a\u002eb":"#, r#""a\u002eb""#, "Int"),
        (&module, quoted, r#""a.b""#, r#""a.b""#, "Int"),
    ];
    let mut expected = Vec::new();
    for (uri, source, needle, key, ty) in cases {
        let before = &source[..source.find(needle).unwrap()];
        let line = before.bytes().filter(|b| *b == b'\n').count();
        let start = before.rsplit('\n').next().unwrap().encode_utf16().count();
        let end = start + key.encode_utf16().count();
        let id = expected.len() as i64 + 1;
        requests.push(json!({"id":id,"method":"textDocument/hover","params":{
            "textDocument":{"uri":uri.as_str()},"position":{"line":line,"character":end-1}
        }}));
        expected.push((id, json!({"contents":{"kind":"plaintext","value":ty},
            "range":{"start":{"line":line,"character":start},"end":{"line":line,"character":end}}
        })));
    }
    requests.extend(shutdown());
    let frames = session(&w, requests);
    for (id, result) in expected {
        assert_eq!(
            response(&frames, id)["result"],
            result,
            "hover request {id}"
        );
    }
}

#[test]
fn stdio_advertises_features_and_formats_the_unsaved_buffer() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("example 💡.yax")).unwrap();
    let source = "{ text:\"🦊\"; count:42; }";
    let expected = ok(w.stdin(&["fmt", "-"], source.as_bytes()));
    let mut requests = vec![
        json!({"id":0,"method":"initialize","params":{"capabilities":{}}}),
        open(&uri, source),
        json!({"id":1,"method":"textDocument/formatting","params":{"textDocument":{"uri":uri.as_str()},"options":{"tabSize":2,"insertSpaces":true}}}),
        json!({"id":2,"method":"textDocument/hover","params":{"textDocument":{"uri":uri.as_str()},"position":{"line":0,"character":source.split_once("42").unwrap().0.encode_utf16().count()}}}),
        json!({"id":3,"method":"unknown/request"}),
    ];
    requests.extend(shutdown());
    let frames = session(&w, requests);
    let caps = &response(&frames, 0)["result"]["capabilities"];
    assert_eq!(caps["documentFormattingProvider"], true);
    assert_eq!(caps["textDocumentSync"]["change"], 1);
    assert_eq!(response(&frames, 1)["result"][0]["newText"], expected);
    assert_eq!(
        response(&frames, 1)["result"][0]["range"]["end"]["character"],
        source.encode_utf16().count()
    );
    assert_eq!(response(&frames, 2)["result"]["contents"]["value"], "Int");
    assert_eq!(response(&frames, 3)["error"]["code"], -32601);
    assert_eq!(response(&frames, 50)["result"], Value::Null);
}

#[test]
fn diagnostics_use_unsaved_imports_versions_and_utf16_ranges() {
    let w = Workspace::new();
    w.write("lib.yax", "(n: Int) => n");
    let entry = Url::from_file_path(w.0.join("entry.yax")).unwrap();
    let lib = Url::from_file_path(w.0.join("lib.yax")).unwrap();
    let initial = r#"let emoji = "🦊"; in (import ./lib.yax)(false)"#;
    let doc = json!({"uri":lib.as_str(),"version":2});
    let mut requests = vec![
        json!({"id":0,"method":"initialize"}),
        open(&entry, initial),
        open(&lib, "(n: Int) => n"),
        json!({"method":"textDocument/didChange","params":{"textDocument":doc,"contentChanges":[{"text":"(n: Bool) => n"}]}}),
        json!({"method":"textDocument/didClose","params":{"textDocument":doc}}),
    ];
    requests.extend(shutdown());
    let frames = client::checked_session(&w, &["lsp"], requests, &entry);
    let updates: Vec<_> = frames
        .iter()
        .filter(|m| m["params"]["uri"] == entry.as_str())
        .map(|m| &m["params"]["diagnostics"])
        .collect();
    assert_eq!(updates.len(), 4);
    let error = &updates[0][0];
    assert_eq!(
        error["range"]["start"]["character"],
        initial
            .split_once("false")
            .unwrap()
            .0
            .encode_utf16()
            .count()
    );
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("expected Int, found Bool")
    );
    assert_eq!(*updates[2], json!([]));
    assert_eq!(updates[3], updates[0]);
}

#[test]
fn interface_selectors_share_parsing_hover_and_semantic_tokens() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("host.yax")).unwrap();
    let doc = json!({"uri":uri.as_str()});
    let src = "interface A { f(self, n:Int):Int=n; }\ninterface B extends A {}\nlet a=B{}; in [(a : f)(1),a :: f(a,2)]";
    let expected = ok(w.stdin(&["fmt", "-"], src.as_bytes()));
    let mut req = vec![
        json!({"id":0,"method":"initialize"}),
        open(&uri, src),
        json!({"id":1,"method":"textDocument/formatting","params":{"textDocument":doc,"options":{}}}),
        json!({"id":2,"method":"textDocument/semanticTokens/full","params":{"textDocument":doc}}),
    ];
    for (id, needle) in [(3, ": f"), (4, ":: f")] {
        let col = src.lines().last().unwrap().find(needle).unwrap() + needle.len() - 1;
        req.push(json!({"id":id,"method":"textDocument/hover","params":{"textDocument":doc,"position":{"line":2,"character":col}}}));
    }
    req.extend(shutdown());
    let frames = client::checked_session(&w, &["lsp"], req, &uri);
    assert!(
        frames
            .iter()
            .any(|f| f["method"] == "textDocument/publishDiagnostics"
                && f["params"]["diagnostics"] == json!([]))
    );
    assert_eq!(response(&frames, 1)["result"][0]["newText"], expected);
    let legend = &response(&frames, 0)["result"]["capabilities"]["semanticTokensProvider"]["legend"]
        ["tokenTypes"];
    let tokens = highlights(src, response(&frames, 2), legend);
    for (word, kind) in [
        ("interface", "keyword"),
        ("extends", "keyword"),
        ("self", "keyword"),
        ("::", "operator"),
        (":", "operator"),
        ("B", "type"),
        ("f", "method"),
    ] {
        assert!(
            tokens.contains(&(word.to_owned(), kind.to_owned())),
            "missing highlight on {word}"
        );
    }
    assert_eq!(
        response(&frames, 3)["result"]["contents"]["value"],
        "(Int) -> Int"
    );
    assert!(
        response(&frames, 4)["result"]["contents"]["value"]
            .as_str()
            .unwrap()
            .ends_with("-> (Int) -> Int")
    );
}

#[test]
fn named_parameters_and_lookups_are_highlighted_in_unsaved_buffers() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("module.yax")).unwrap();
    let doc = json!({"uri":uri.as_str()});
    let source = "{ xs: List\n<Int>, __findFile, ... } => { xs:xs; aspect:<kiln/amethyst>; }";
    let mut req = vec![
        json!({"id":0,"method":"initialize"}),
        open(&uri, source),
        json!({"id":1,"method":"textDocument/semanticTokens/full","params":{"textDocument":doc}}),
        json!({"id":2,"method":"textDocument/hover","params":{"textDocument":doc,"position":{"line":0,"character":3}}}),
    ];
    req.extend(shutdown());
    let frames = session(&w, req);
    let legend = &response(&frames, 0)["result"]["capabilities"]["semanticTokensProvider"]["legend"]
        ["tokenTypes"];
    let tokens = highlights(source, response(&frames, 1), legend);
    for (word, kind) in [
        ("xs", "parameter"),
        ("Int", "type"),
        ("<kiln/amethyst>", "string"),
    ] {
        assert!(tokens.contains(&(word.into(), kind.into())), "{tokens:?}");
    }
    assert_eq!(
        response(&frames, 2)["result"]["contents"]["value"],
        "List<Int>"
    );
}

#[test]
fn bare_annotation_and_method_selection_have_distinct_editor_roles() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("bare.yax")).unwrap();
    let doc = json!({"uri":uri.as_str()});
    let source = "let inc = n:\n Int => n + 1; host = { port(self, n: Int): Int = n; }; in (host:port)(inc(41))";
    let mut req = vec![
        json!({"id":0,"method":"initialize"}),
        open(&uri, source),
        json!({"id":1,"method":"textDocument/semanticTokens/full","params":{"textDocument":doc}}),
        json!({"id":2,"method":"textDocument/hover","params":{"textDocument":doc,"position":{"line":0,"character":10}}}),
    ];
    req.extend(shutdown());
    let frames = session(&w, req);
    let legend = &response(&frames, 0)["result"]["capabilities"]["semanticTokensProvider"]["legend"]
        ["tokenTypes"];
    let tokens = highlights(source, response(&frames, 1), legend);
    assert!(tokens.contains(&("n".into(), "parameter".into())));
    assert!(tokens.contains(&("Int".into(), "type".into())));
    assert_eq!(
        tokens
            .iter()
            .filter(|(word, kind)| word == ":" && kind == "operator")
            .count(),
        1
    );
    assert_eq!(response(&frames, 2)["result"]["contents"]["value"], "Int");
}

#[test]
fn lsp_formats_lists_and_attribute_sets_at_its_configured_width() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("lists.yax")).unwrap();
    let mut req = vec![
        json!({"id":0,"method":"initialize"}),
        open(&uri, "{ short:[1,]; ctx:{x:1;}; long:[111,222,333]; }"),
        json!({"id":1,"method":"textDocument/formatting","params":{"textDocument":{"uri":uri.as_str()},"options":{}}}),
    ];
    req.extend(shutdown());
    let frames = session_with(&w, &["lsp", "--max-width", "19"], req);
    assert_eq!(
        response(&frames, 1)["result"][0]["newText"],
        "{\n  short: [1],\n  ctx: { x: 1 },\n  long: [\n    111,\n    222,\n    333,\n  ],\n}\n"
    );
}

#[test]
fn interpolation_hover_and_semantic_tokens_inside_embedded_lua() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("embedded.yax")).unwrap();
    let source = "host: String => { extraConfigLua: ''\r\n  print(\"🦊 ${host}\")\r\n''; }";
    let col = "  print(\"🦊 ${".encode_utf16().count();
    for augment in [true, false] {
        let mut requests = vec![
            json!({"id":0,"method":"initialize","params":{"capabilities":{"textDocument":{"semanticTokens":{"augmentsSyntaxTokens":augment}}}}}),
            open(&uri, source),
            json!({"id":1,"method":"textDocument/semanticTokens/full","params":{"textDocument":{"uri":uri.as_str()}}}),
            json!({"id":2,"method":"textDocument/hover","params":{"textDocument":{"uri":uri.as_str()},"position":{"line":1,"character":col+1}}}),
        ];
        requests.extend(shutdown());
        let frames = session(&w, requests);
        let legend = &response(&frames, 0)["result"]["capabilities"]["semanticTokensProvider"]["legend"]
            ["tokenTypes"];
        let tokens = highlights(source, response(&frames, 1), legend);
        assert_eq!(
            tokens
                .iter()
                .filter(|(v, k)| v == "host" && k == "parameter")
                .count(),
            2
        );
        assert_eq!(
            tokens
                .iter()
                .any(|(v, k)| v.contains("print") && k == "string"),
            !augment
        );
        let hover = &response(&frames, 2)["result"];
        assert_eq!(hover["contents"]["value"], "String");
        assert_eq!(hover["range"]["start"], json!({"line":1,"character":col}));
    }
}

#[test]
fn enum_patterns_expose_types_and_semantic_tokens() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("target.yax")).unwrap();
    let source = "enum Target { Local, Ssh { port: Int } }\ntarget: Target => match target {\n  Target::Local => 22,\n  Target::Ssh { port } => port,\n}";
    let doc = json!({"uri":uri.as_str()});
    let mut requests = vec![
        json!({"id":0,"method":"initialize"}),
        open(&uri, source),
        json!({"id":1,"method":"textDocument/semanticTokens/full","params":{"textDocument":doc}}),
        json!({"id":2,"method":"textDocument/hover","params":{"textDocument":doc,"position":{"line":3,"character":16}}}),
    ];
    requests.extend(shutdown());
    let frames = session(&w, requests);
    let legend = &response(&frames, 0)["result"]["capabilities"]["semanticTokensProvider"]["legend"]
        ["tokenTypes"];
    let tokens = highlights(source, response(&frames, 1), legend);
    for (word, kind) in [
        ("match", "keyword"),
        ("Ssh", "enumMember"),
        ("port", "parameter"),
    ] {
        assert!(tokens.iter().any(|(text, ty)| text == word && ty == kind));
    }
    assert_eq!(response(&frames, 2)["result"]["contents"]["value"], "Int");
}
#[test]
fn generic_method_hover_and_tokens_follow_callback_types() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("palette.yax")).unwrap();
    let src = "interface Box<T> { item:T }\nlet id=<U>(x:U)=>x; in [Box<Int>{item:7}]:map(box=>id(box.item))";
    let doc = json!({"uri":uri.as_str()});
    let col = src.lines().nth(1).unwrap().find("box=>").unwrap();
    let mut req = vec![
        json!({"id":0,"method":"initialize"}),
        open(&uri, src),
        json!({"id":1,"method":"textDocument/semanticTokens/full","params":{"textDocument":doc}}),
        json!({"id":2,"method":"textDocument/hover","params":{"textDocument":doc,"position":{"line":1,"character":col}}}),
    ];
    req.extend(shutdown());
    let frames = session(&w, req);
    let legend = &response(&frames, 0)["result"]["capabilities"]["semanticTokensProvider"]["legend"]
        ["tokenTypes"];
    let tokens = highlights(src, response(&frames, 1), legend);
    for (word, role) in [
        ("T", "type"),
        ("U", "type"),
        ("map", "method"),
        ("box", "parameter"),
    ] {
        assert!(tokens.contains(&(word.into(), role.into())));
    }
    assert_eq!(
        response(&frames, 2)["result"]["contents"]["value"],
        "Box<Int>"
    );
}

#[test]
fn nominal_method_hover_and_qualified_semantic_tokens() {
    let w = Workspace::new();
    let uri = Url::from_file_path(w.0.join("backend.yax")).unwrap();
    let src = "interface Backend {f(self):Int}\nstruct Host {n:Int}\nimpl Backend for Host {f(self):Int=self.n}\nlet h=Host{n:42}; in Backend::f(h)";
    let doc = json!({"uri":uri.as_str()});
    let mut req = vec![
        json!({"id":0,"method":"initialize"}),
        open(&uri, src),
        json!({"id":1,"method":"textDocument/semanticTokens/full","params":{"textDocument":doc}}),
        json!({"id":2,"method":"textDocument/hover","params":{"textDocument":doc,"position":{"line":2,"character":src.lines().nth(2).unwrap().find("self.n").unwrap()}}}),
    ];
    req.extend(shutdown());
    let frames = session(&w, req);
    let legend = &response(&frames, 0)["result"]["capabilities"]["semanticTokensProvider"]["legend"]
        ["tokenTypes"];
    let tokens = highlights(src, response(&frames, 1), legend);
    for (word, kind) in [
        ("struct", "keyword"),
        ("impl", "keyword"),
        ("for", "keyword"),
        ("Host", "type"),
        ("f", "method"),
    ] {
        assert!(tokens.contains(&(word.into(), kind.into())));
    }
    assert_eq!(response(&frames, 2)["result"]["contents"]["value"], "Host");
}
