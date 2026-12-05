mod actions;
mod completion;
mod definition;
mod index;

use crate::format::format;
use crate::project::{Buffers, Project, absolute, position};
use crate::syntax::Span;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use url::Url;

fn read_message(input: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut length = None;
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        if line.trim_end().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("Content-Length")
        {
            length = v.trim().parse::<usize>().ok();
        }
    }
    let len = length
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length"))?;
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}
fn send(out: &mut impl Write, msg: Value) -> io::Result<()> {
    let body = serde_json::to_vec(&msg)?;
    write!(out, "Content-Length: {}\r\n\r\n", body.len())?;
    out.write_all(&body)?;
    out.flush()
}
fn pos(source: &str, byte: usize) -> Value {
    let (line, character) = position(source, byte);
    json!({"line":line,"character":character})
}
fn range(source: &str, span: &Span) -> Value {
    json!({"start":pos(source,span.start),"end":pos(source,span.end)})
}
fn byte_offset(source: &str, p: &Value) -> Option<usize> {
    let line = p["line"].as_u64()? as usize;
    let column = p["character"].as_u64()? as usize;
    let start = if line == 0 {
        0
    } else {
        source.match_indices('\n').nth(line - 1)?.0 + 1
    };
    let remaining = source[start..].split('\n').next()?;
    let mut units = 0;
    for (i, c) in remaining.char_indices() {
        if units == column {
            return Some(start + i);
        }
        units += c.len_utf16();
    }
    (units == column).then_some(start + remaining.len())
}

type Marked = (
    crate::syntax::File,
    BTreeMap<usize, crate::parser::NameRole>,
);

fn marked(source: &str) -> crate::syntax::Result<Marked> {
    let mut roles = BTreeMap::new();
    let file = crate::parser::parse_tokens(crate::parser::lex(source)?, &mut |i, role| {
        roles.insert(i, role);
    })?;
    Ok((file, roles))
}

#[derive(Default)]
struct Documents {
    versioned_edits: bool,
    root: Option<PathBuf>,
    text: Buffers,
    versions: BTreeMap<PathBuf, (String, i64)>,
}
impl Documents {
    fn publish(&self, out: &mut impl Write) -> io::Result<()> {
        for (path, (uri, version)) in &self.versions {
            let mut items = Vec::new();
            if let Err(d) = Project::in_workspace(&self.text, path, self.root.as_deref())
                .and_then(|mut project| project.load(path, &path.with_extension("nix")))
            {
                let (range, message) = if d.path == *path {
                    (range(&d.source, &d.error.span), d.error.message)
                } else {
                    (range("", &(0..0)), d.render())
                };
                items.push(json!({"range":range,"severity":1,"source":"yax","message":message}));
            }
            send(
                out,
                json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics",
                "params":{"uri":uri,"version":version,"diagnostics":items}}),
            )?;
        }
        Ok(())
    }
    fn hover(&self, path: &Path, p: &Value) -> Option<Value> {
        let source = self.text.get(path)?;
        let offset = byte_offset(source, p)?;
        let (span, description) =
            Project::hover_at(&self.text, path, offset, self.root.as_deref())?;
        Some(
            json!({"contents":{"kind":"plaintext","value":description},"range":range(source,&span)}),
        )
    }
}

pub fn run(width: usize) -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    let mut docs = Documents::default();
    let mut initialized = false;
    let mut augments_syntax = false;
    let mut shutdown = false;
    while let Some(msg) = read_message(&mut input)? {
        let Some(method) = msg["method"].as_str() else {
            continue;
        };
        let p = &msg["params"];
        let doc = &p["textDocument"];
        let uri = doc["uri"].as_str().unwrap_or("");
        let path = Url::parse(uri)
            .ok()
            .and_then(|u| u.to_file_path().ok())
            .map(|p| absolute(&p));
        let id = &msg["id"];
        let result = match method {
            "exit" => {
                return if shutdown {
                    Ok(())
                } else {
                    Err(io::Error::other("exit before shutdown"))
                };
            }
            "initialize" if !initialized => {
                initialized = true;
                docs.root = p["rootUri"]
                    .as_str()
                    .or_else(|| p.pointer("/workspaceFolders/0/uri").and_then(Value::as_str))
                    .and_then(|uri| Url::parse(uri).ok())
                    .and_then(|url| url.to_file_path().ok())
                    .map(|p| absolute(&p));
                docs.versioned_edits = p
                    .pointer("/capabilities/workspace/workspaceEdit/documentChanges")
                    .and_then(Value::as_bool)
                    == Some(true);
                augments_syntax = p
                    .pointer("/capabilities/textDocument/semanticTokens/augmentsSyntaxTokens")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                Ok(
                    json!({"capabilities":{"textDocumentSync":{"openClose":true,"change":1},
                    "hoverProvider":true,"definitionProvider":true,
                    "completionProvider":{"triggerCharacters":[".",":"]},
                    "codeActionProvider":{"codeActionKinds":["quickfix","refactor.rewrite"]},"documentFormattingProvider":true,"positionEncoding":"utf-16",
                    "semanticTokensProvider":{"legend":{"tokenTypes":crate::semantic::LEGEND,"tokenModifiers":[]},"full":true}},
                    "serverInfo":{"name":"yax","version":env!("CARGO_PKG_VERSION")}}),
                )
            }
            _ if !initialized => Err((-32002, "server not initialized")),
            _ if shutdown => Err((-32600, "server has shut down")),
            "shutdown" => {
                shutdown = true;
                Ok(Value::Null)
            }
            "textDocument/didOpen" | "textDocument/didChange" => {
                if let (Some(path), Some(version)) = (path, doc["version"].as_i64()) {
                    let text = if method.ends_with("didOpen") {
                        doc["text"].as_str()
                    } else if docs.versions.get(&path).is_some_and(|(_, v)| version > *v) {
                        p["contentChanges"]
                            .as_array()
                            .and_then(|a| a.last())
                            .filter(|change| change.get("range").is_none())
                            .and_then(|c| c["text"].as_str())
                    } else {
                        None
                    };
                    if let Some(text) = text {
                        docs.text.insert(path.clone(), text.into());
                        docs.versions.insert(path, (uri.into(), version));
                        docs.publish(&mut out)?;
                    }
                }
                continue;
            }
            "textDocument/didClose" => {
                if let Some(path) = path {
                    docs.text.remove(&path);
                    docs.versions.remove(&path);
                    send(
                        &mut out,
                        json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":uri,"diagnostics":[]}}),
                    )?;
                    docs.publish(&mut out)?;
                }
                continue;
            }
            "textDocument/semanticTokens/full" => {
                match path.as_ref().and_then(|p| docs.text.get(p)) {
                    Some(source) => {
                        Ok(json!({"data":crate::semantic::full(source, augments_syntax)}))
                    }
                    None => Err((-32602, "expected an open file URI")),
                }
            }
            "textDocument/formatting" => match path.as_ref().and_then(|p| docs.text.get(p)) {
                Some(source) => {
                    let edits = match format(source, width) {
                        Ok(text) if &text != source => {
                            vec![json!({"range":range(source,&(0..source.len())),"newText":text})]
                        }
                        _ => Vec::new(),
                    };
                    Ok(json!(edits))
                }
                None => Err((-32602, "expected an open file URI")),
            },
            "textDocument/definition" => Ok(path
                .and_then(|path| docs.definition(&path, &p["position"]))
                .unwrap_or(Value::Null)),
            "textDocument/completion" => Ok(json!(
                path.and_then(|path| docs.complete(&path, &p["position"]))
                    .unwrap_or_default()
            )),
            "textDocument/codeAction" => Ok(json!(
                path.map(|path| docs.actions(&path, uri, p))
                    .unwrap_or_default()
            )),
            "textDocument/hover" => Ok(path
                .and_then(|path| docs.hover(&path, &p["position"]))
                .unwrap_or(Value::Null)),
            _ => Err((-32601, "method not found")),
        };
        if msg.get("id").is_some() {
            let response = match result {
                Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
                Err((code, message)) => {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
                }
            };
            send(&mut out, response)?;
        }
    }
    Ok(())
}
