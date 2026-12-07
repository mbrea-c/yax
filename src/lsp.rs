mod actions;
mod analysis;
mod completion;
mod definition;
mod index;
mod navigation;
mod progress;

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
fn output(msg: Value) -> io::Result<()> {
    send(&mut io::stdout().lock(), msg)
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
    markdown_hover: bool,
    locals: BTreeMap<
        PathBuf,
        (
            navigation::Navigation,
            std::collections::BTreeSet<crate::check::config::Node>,
        ),
    >,
    navigation: BTreeMap<PathBuf, navigation::Navigation>,
    progress: Option<std::sync::Arc<progress::Progress>>,
    request_progress: Option<Value>,
    request_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    background_revision: Option<(std::sync::Arc<std::sync::atomic::AtomicU64>, u64)>,
    checked: BTreeMap<PathBuf, analysis::Checked>,
    contexts: std::cell::RefCell<BTreeMap<PathBuf, crate::modules::Context>>,
    schema_cache: crate::project::SchemaCache,
    root: Option<PathBuf>,
    text: Buffers,
    versions: BTreeMap<PathBuf, (String, i64)>,
}
impl Documents {
    fn hover(&mut self, path: &Path, p: &Value) -> Option<Value> {
        let source = self.text.get(path)?;
        let offset = byte_offset(source, p)?;
        if let Some((span, signature)) =
            self.navigation(path, offset, false).signature(path, offset)
        {
            return Some(self.hover_result(
                self.text.get(path)?,
                &span,
                &signature,
                &Default::default(),
            ));
        }
        self.ensure_checked(path);
        let check = &self.checked.get(path)?.result;
        let (&(start, end), description) = check
            .types
            .range(..=(offset, usize::MAX))
            .rev()
            .filter(|((_, end), _)| *end > offset)
            .min_by_key(|((start, end), _)| end - start)?;
        Some(
            self.hover_result(
                self.text.get(path)?,
                &(start..end),
                description,
                check
                    .patterns
                    .get(&(start, end))
                    .unwrap_or(&Default::default()),
            ),
        )
    }

    fn hover_result(
        &self,
        source: &str,
        span: &Span,
        signature: &str,
        patterns: &std::collections::BTreeSet<String>,
    ) -> Value {
        let (kind, mut value) = if self.markdown_hover {
            ("markdown", fenced("yax", signature))
        } else {
            ("plaintext", signature.to_owned())
        };
        for pattern in patterns {
            if self.markdown_hover {
                value.push_str(&format!(
                    "\n\nNix option pattern\n\n{}",
                    fenced("text", pattern)
                ));
            } else {
                value.push_str(&format!("\nNix option pattern: {pattern}"));
            }
        }
        json!({"contents":{"kind":kind,"value":value},"range":range(source,span)})
    }
}

fn fenced(language: &str, source: &str) -> String {
    let longest = source.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(3.max(longest + 1));
    format!("{fence}{language}\n{source}\n{fence}")
}

pub fn run(width: usize) -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut worker = None::<analysis::Worker>;
    let mut docs = Documents::default();
    let mut initialized = false;
    let mut augments_syntax = false;
    let mut register_watches = false;
    let mut self_keyword = false;
    let mut semantic_tokens = BTreeMap::<PathBuf, Value>::new();
    let mut shutdown = false;
    while let Some(msg) = read_message(&mut input)? {
        let Some(method) = msg["method"].as_str() else {
            if let Some(w) = &worker {
                w.acknowledge(&msg)?;
            }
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
                if let Some(w) = worker.take() {
                    w.join(!shutdown)?;
                }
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
                docs.markdown_hover = p
                    .pointer("/capabilities/textDocument/hover/contentFormat")
                    .and_then(Value::as_array)
                    .and_then(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .find(|kind| matches!(*kind, "markdown" | "plaintext"))
                    })
                    == Some("markdown");
                register_watches = p
                    .pointer("/capabilities/workspace/didChangeWatchedFiles/dynamicRegistration")
                    .and_then(Value::as_bool)
                    == Some(true);
                docs.versioned_edits = p
                    .pointer("/capabilities/workspace/workspaceEdit/documentChanges")
                    .and_then(Value::as_bool)
                    == Some(true);
                worker = Some(analysis::Worker::start(
                    docs.root.clone(),
                    docs.markdown_hover,
                    docs.versioned_edits,
                    p.pointer("/capabilities/window/workDoneProgress")
                        .and_then(Value::as_bool)
                        == Some(true),
                ));
                augments_syntax = p
                    .pointer("/capabilities/textDocument/semanticTokens/augmentsSyntaxTokens")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self_keyword = augments_syntax
                    || p.pointer("/capabilities/textDocument/semanticTokens/tokenTypes")
                        .and_then(Value::as_array)
                        .is_some_and(|types| types.iter().any(|t| t == "selfKeyword"));
                Ok(
                    json!({"capabilities":{"textDocumentSync":{"openClose":true,"change":1,"save":true},
                    "hoverProvider":true,"definitionProvider":true,"referencesProvider":true,"documentHighlightProvider":true,
                    "completionProvider":{"triggerCharacters":[".",":"]},
                    "codeActionProvider":{"codeActionKinds":["quickfix","refactor.rewrite"]},"documentFormattingProvider":true,"positionEncoding":"utf-16",
                    "semanticTokensProvider":{"legend":{"tokenTypes":crate::semantic::LEGEND,"tokenModifiers":[]},"full":true}},
                    "serverInfo":{"name":"yax","version":env!("CARGO_PKG_VERSION")}}),
                )
            }
            _ if !initialized => Err((-32002, "server not initialized")),
            _ if shutdown => Err((-32600, "server has shut down")),
            "initialized" => {
                if std::mem::take(&mut register_watches) {
                    let watchers = ["**/*.yax", "**/*.nix", "**/yax.lock", "**/flake.lock"]
                        .map(|glob| json!({"globPattern":glob}));
                    output(
                        json!({"jsonrpc":"2.0","id":"yax-watch-files","method":"client/registerCapability","params":{"registrations":[{"id":"yax-files","method":"workspace/didChangeWatchedFiles","registerOptions":{"watchers":watchers}}]}}),
                    )?;
                }
                continue;
            }
            "shutdown" => {
                shutdown = true;
                worker.as_ref().unwrap().shutdown(id)?;
                continue;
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
                        worker
                            .as_ref()
                            .unwrap()
                            .change(Some(path.clone()), Some((uri.into(), version, text.into())))?;
                        semantic_tokens.remove(&path);
                        docs.text.insert(path.clone(), text.into());
                        docs.versions.insert(path, (uri.into(), version));
                    }
                }
                continue;
            }
            "textDocument/didClose" => {
                if let Some(path) = path {
                    worker.as_ref().unwrap().change(Some(path.clone()), None)?;
                    semantic_tokens.remove(&path);
                    docs.text.remove(&path);
                    docs.versions.remove(&path);
                    output(
                        json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":uri,"diagnostics":[]}}),
                    )?;
                }
                continue;
            }
            "textDocument/didSave" | "workspace/didChangeWatchedFiles" => {
                worker.as_ref().unwrap().change(None, None)?;
                continue;
            }
            "textDocument/semanticTokens/full" => {
                match path.filter(|p| docs.text.contains_key(p)) {
                    Some(path) => {
                        let cached = semantic_tokens.entry(path.clone()).or_insert_with(|| {
                            let tokens = crate::semantic::full(
                                &docs.text[&path],
                                augments_syntax,
                                self_keyword,
                            );
                            json!({"data":tokens})
                        });
                        Ok(cached.clone())
                    }
                    None => Err((-32602, "expected an open file URI")),
                }
            }
            "textDocument/formatting" => match path.as_ref().and_then(|p| docs.text.get(p)) {
                Some(source) => {
                    let edits = match format(source, width, path.as_deref()) {
                        Ok(text) if &text != source => {
                            vec![json!({"range":range(source,&(0..source.len())),"newText":text})]
                        }
                        _ => Vec::new(),
                    };
                    Ok(json!(edits))
                }
                None => Err((-32602, "expected an open file URI")),
            },
            "$/cancelRequest" => {
                worker.as_ref().unwrap().cancel(&p["id"]);
                continue;
            }
            "textDocument/references"
            | "textDocument/documentHighlight"
            | "textDocument/definition"
            | "textDocument/hover"
            | "textDocument/codeAction"
            | "textDocument/completion" => {
                if !id.is_null() {
                    worker.as_ref().unwrap().query(id, method, path, p)?;
                }
                continue;
            }
            _ => Err((-32601, "method not found")),
        };
        if msg.get("id").is_some() {
            let response = match result {
                Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
                Err((code, message)) => {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
                }
            };
            output(response)?;
        }
    }
    if let Some(w) = worker {
        w.join(!shutdown)?;
    }
    Ok(())
}
