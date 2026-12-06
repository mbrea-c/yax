use super::client::Client;
use super::*;

#[cfg(unix)]
#[test]
fn formatting_and_progress_stay_responsive_during_a_nix_query() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};
    let w = Workspace::new();
    w.write(
        "eval.nix",
        r#"_: { options.hostname = { _type = "option"; type.name = "str"; }; }"#,
    );
    // Hold the evaluator open until the old check is cancelled. The timeout is
    // only a failure bound. Synchronize the test on the actual subprocess.
    w.write(
        "bin/nix",
        r#"#!/bin/sh
echo started >> calls
count=0
while [ "$count" -lt 350 ]; do
  sleep 0.02
  count=$((count + 1))
done
echo timeout >> calls
exit 1
"#,
    );
    std::fs::set_permissions(w.0.join("bin/nix"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("nix", w.0.join("bin/nix-instantiate")).unwrap();
    let mut cmd = Client::command(&w, &["lsp"]);
    cmd.env("XDG_CACHE_HOME", w.0.join("cache"));
    let path = std::env::var_os("PATH").unwrap();
    let paths = std::iter::once(w.0.join("bin")).chain(std::env::split_paths(&path));
    cmd.env("PATH", std::env::join_paths(paths).unwrap());
    let mut client = Client::start(cmd);
    let uri = Url::from_file_path(w.0.join("fleet.yax")).unwrap();
    let doc = json!({"uri":uri.as_str()});
    client.send(json!({"id":0,"method":"initialize","params":{"capabilities":{"window":{"workDoneProgress":true}}}}));
    client.until(|f| f["id"] == 0);
    client.send(open(&uri,"module Editor { hostname: \"laptop\" }\nevalModulesWith(import ./eval.nix,{modules:[Editor]})"));
    let create = client.read();
    assert_eq!(create["method"], "window/workDoneProgress/create");
    let token = &create["params"]["token"];
    let deadline = Instant::now() + Duration::from_secs(5);
    while !w.0.join("calls").exists() {
        assert!(Instant::now() < deadline, "Nix was never started");
        std::thread::sleep(Duration::from_millis(5));
    }
    client.send(json!({"id":1,"method":"textDocument/formatting","params":{"textDocument":doc}}));
    let format = client.read();
    assert_eq!(
        format["id"], 1,
        "unexpected notification before work-token acknowledgement: {format}"
    );
    assert!(!format["result"].as_array().unwrap().is_empty());
    assert_eq!(w.read("calls"), "started\n");
    client.send(json!({"id":create["id"],"result":null}));
    let begin = client.read();
    assert_eq!(begin["params"]["token"], *token);
    assert_eq!(begin["params"]["value"]["kind"], "begin");
    let message = begin["params"]["value"]["message"].as_str().unwrap();
    for detail in [
        "Inspecting option contracts",
        "Editor",
        "import ./eval.nix",
        "fleet.yax",
        "hostname",
    ] {
        assert!(message.contains(detail), "{message}");
    }
    for version in 2..=10 {
        client.send(json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri.as_str(),"version":version},"contentChanges":[{"text":version.to_string()}]}}));
    }
    let frames = client.until(|f| f["method"] == "textDocument/publishDiagnostics");
    assert!(
        frames
            .iter()
            .any(|f| f["params"]["token"] == *token && f["params"]["value"]["kind"] == "end")
    );
    assert_eq!(frames.last().unwrap()["params"]["version"], 10);
    assert_eq!(frames.last().unwrap()["params"]["diagnostics"], json!([]));
    assert_eq!(
        w.read("calls"),
        "started\n",
        "superseded subprocess ran to timeout"
    );
    // A client may decline a newly requested progress token.
    for f in &frames {
        if f["method"] == "window/workDoneProgress/create" {
            client.send(json!({"id":f["id"],"error":{"code":-32601,"message":"unsupported"}}));
        }
    }
    client.send(json!({"id":2,"method":"textDocument/hover","params":{"textDocument":doc,"position":{"line":0,"character":0},"workDoneToken":"client-hover"}}));
    let frames = client.until(|f| f["id"] == 2);
    let kinds: Vec<_> = frames
        .iter()
        .filter(|f| f["params"]["token"] == "client-hover")
        .map(|f| &f["params"]["value"]["kind"])
        .collect();
    assert_eq!(kinds, vec![&json!("begin"), &json!("end")]);
    assert_eq!(frames.last().unwrap()["result"]["contents"]["value"], "Int");
    client.send(shutdown()[0].clone());
    client.until(|f| f["id"] == 50);
    client.send(shutdown()[1].clone());
}

#[test]
fn a_body_edit_rechecks_its_importer_and_leaves_unrelated_buffers_cached() {
    let w = Workspace::new();
    w.write("package.yax", "mod lib; mod other; {outputs: i => {}}");
    w.write("lib.yax", "1");
    w.write("other.yax", "true");
    let root = Url::from_file_path(w.0.join("package.yax")).unwrap();
    let lib = Url::from_file_path(w.0.join("lib.yax")).unwrap();
    let other = Url::from_file_path(w.0.join("other.yax")).unwrap();
    let mut client = Client::start(Client::command(&w, &["lsp"]));
    client.send(json!({"id":0,"method":"initialize"}));
    client.until(|f| f["id"] == 0);
    for (uri, text) in [
        (&lib, "1"),
        (&other, "true"),
        (
            &root,
            "mod lib; mod other; {outputs:i=>{n:(import ./lib.yax) + 1}}",
        ),
    ] {
        client.send(open(uri, text));
        client.until(|f| {
            f["method"] == "textDocument/publishDiagnostics" && f["params"]["uri"] == uri.as_str()
        });
    }
    client.send(json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":lib.as_str(),"version":2},"contentChanges":[{"text":"false"}]}}));
    let frames = client.until(|f| {
        f["method"] == "textDocument/publishDiagnostics"
            && f["params"]["uri"] == root.as_str()
            && f["params"]["diagnostics"]
                .as_array()
                .is_some_and(|d| !d.is_empty())
    });
    // Diagnostic batches are path-sorted; other.yax would precede package.yax.
    assert!(!frames.iter().any(|f| f["params"]["uri"] == other.as_str()));
    assert!(
        frames
            .iter()
            .any(|f| f["params"]["uri"] == lib.as_str() && f["params"]["version"] == 2)
    );
    client.send(shutdown()[0].clone());
    client.until(|f| f["id"] == 50);
    client.send(shutdown()[1].clone());
}

#[cfg(unix)]
#[test]
fn reopens_reuse_option_contracts_and_edits_invalidate_their_dependencies() {
    use std::os::unix::fs::PermissionsExt;
    let w = Workspace::new();
    let path = std::env::var_os("PATH").unwrap();
    for binary in ["nix", "nix-instantiate"] {
        let real = std::env::split_paths(&path)
            .map(|p| p.join(binary))
            .find(|p| p.is_file())
            .unwrap();
        let shim = format!("bin/{binary}");
        w.write(
            &shim,
            &format!(
                "#!/bin/sh\necho {binary} >> calls\ncat > last-query\nexec '{}' \"$@\" < last-query\n",
                real.display()
            ),
        );
        std::fs::set_permissions(w.0.join(shim), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let start = || {
        let mut cmd = Client::command(&w, &["lsp"]);
        cmd.env("XDG_CACHE_HOME", w.0.join("cache")).env(
            "PATH",
            std::env::join_paths(
                std::iter::once(w.0.join("bin")).chain(std::env::split_paths(&path)),
            )
            .unwrap(),
        );
        Client::start(cmd)
    };
    let mut client = start();
    w.write("eval.nix", "_: { options.hostname = import ./type.nix; }");
    w.write(
        "type.nix",
        r#"{ _type = "option"; type = {name = "strMatching"; check = v: v == "laptop";}; }"#,
    );
    let src = r#"module Editor { hostname: "laptop" }
evalModulesWith(import ./eval.nix, { modules: [Editor] })"#;
    let uri = Url::from_file_path(w.0.join("main.yax")).unwrap();
    let evaluator = Url::from_file_path(w.0.join("type.nix")).unwrap();
    client.send(json!({"id":0,"method":"initialize","params":{"capabilities":{"workspace":{"didChangeWatchedFiles":{"dynamicRegistration":true}}}}}));
    client.until(|f| f["id"] == 0);
    client.send(json!({"method":"initialized","params":{}}));
    let watch = client.read();
    assert_eq!(watch["method"], "client/registerCapability");
    client.send(json!({"id":watch["id"],"result":null}));
    client.send(open(&uri, src));
    client.send(json!({"id":3,"method":"textDocument/hover","params":{"textDocument":{"uri":uri.as_str()},"position":{"line":0,"character":17},"workDoneToken":"checking-hostname"}}));
    let hover = client.until(|f| f["id"] == 3);
    assert!(hover.iter().any(|f| {
        f["params"]["token"] == "checking-hostname"
            && f["params"]["value"]["kind"] == "report"
            && f["params"]["value"]["message"]
                .as_str()
                .is_some_and(|s| s.contains("hostname"))
    }));
    let diagnostics = |c: &Client| {
        c.until(|f| f["method"] == "textDocument/publishDiagnostics")
            .pop()
            .unwrap()["params"]["diagnostics"]
            .clone()
    };
    assert_eq!(diagnostics(&client), json!([]));
    let calls = w.read("calls");
    assert_eq!(
        calls, "nix-instantiate\n",
        "one cold query should check both the contract and the literal"
    );
    client.send(json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri.as_str(),"version":2},"contentChanges":[{"text":format!("{src}\n# editing")}]}}));
    assert_eq!(diagnostics(&client), json!([]));
    client.send(super::editing::request(
        1,
        "hover",
        &uri,
        json!({"line":0,"character":17}),
    ));
    let frames = client.until(|f| f["id"] == 1);
    assert_eq!(
        frames.last().unwrap()["result"]["contents"]["value"],
        "String"
    );
    assert_eq!(w.read("calls"), calls, "same evaluator query ran again");
    client.send(shutdown()[0].clone());
    client.until(|f| f["id"] == 50);
    client.send(shutdown()[1].clone());
    drop(client);
    let mut client = start();
    client.send(json!({"id":0,"method":"initialize", "params":{}}));
    client.until(|f| f["id"] == 0);
    client.send(open(&uri, src));
    assert_eq!(diagnostics(&client), json!([]));
    assert_eq!(
        w.read("calls"),
        calls,
        "reopening in a fresh server evaluated Nix"
    );
    let reflection = "contract = builtins.toFile";
    assert!(w.read("last-query").contains(reflection));
    client.send(json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri.as_str(),"version":2},"contentChanges":[{"text":src.replace("laptop","desktop")}]}}));
    assert!(
        diagnostics(&client)[0]["message"]
            .as_str()
            .unwrap()
            .contains("rejects literal")
    );
    let literal_query = w.read("last-query");
    assert!(literal_query.contains("inherit (result) invalid;"));
    assert!(
        !literal_query.contains(reflection),
        "literal edit also reevaluated the option contract"
    );
    w.write("type.nix", r#"{ _type = "option"; type.name = "bool"; }"#);
    client.send(json!({"method":"workspace/didChangeWatchedFiles","params":{"changes":[{"uri":evaluator.as_str(),"type":2}]}}));
    assert!(
        diagnostics(&client)[0]["message"]
            .as_str()
            .unwrap()
            .contains("expects Bool")
    );
    assert!(w.read("calls").len() > calls.len());
    client.send(shutdown()[0].clone());
    client.until(|f| f["id"] == 50);
    client.send(shutdown()[1].clone());
}
