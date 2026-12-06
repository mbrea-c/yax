use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

pub(super) struct Client {
    child: Child,
    replies: Receiver<Value>,
}

impl Client {
    pub fn command(w: &Workspace, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_yax"));
        cmd.args(args).current_dir(&w.0);
        cmd
    }
    pub fn start(mut cmd: Command) -> Self {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut read = BufReader::new(child.stdout.take().unwrap());
        let (tx, replies) = mpsc::channel();
        std::thread::spawn(move || {
            loop {
                let mut header = String::new();
                if read.read_line(&mut header).unwrap() == 0 {
                    break;
                }
                let len = header
                    .trim()
                    .strip_prefix("Content-Length: ")
                    .unwrap()
                    .parse()
                    .unwrap();
                header.clear();
                read.read_line(&mut header).unwrap();
                let mut body = vec![0; len];
                read.read_exact(&mut body).unwrap();
                if tx.send(serde_json::from_slice(&body).unwrap()).is_err() {
                    break;
                }
            }
        });
        Self { child, replies }
    }
    pub fn send(&mut self, mut message: Value) {
        message["jsonrpc"] = json!("2.0");
        let body = serde_json::to_vec(&message).unwrap();
        let input = self.child.stdin.as_mut().unwrap();
        write!(input, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
        input.write_all(&body).unwrap();
        input.flush().unwrap();
    }
    pub fn read(&self) -> Value {
        self.replies
            .recv_timeout(Duration::from_secs(10))
            .expect("timed out waiting for Yax LSP")
    }
    pub fn until(&self, mut matches: impl FnMut(&Value) -> bool) -> Vec<Value> {
        let mut frames = Vec::new();
        loop {
            let frame = self.read();
            let done = matches(&frame);
            frames.push(frame);
            if done {
                return frames;
            }
        }
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// Synchronize on actual diagnostics for tests that inspect intermediate
// revisions. A real editor can send its next edit before or after publication.
pub(super) fn checked_session(
    w: &Workspace,
    args: &[&str],
    messages: Vec<Value>,
    uri: &Url,
) -> Vec<Value> {
    let mut client = Client::start(Client::command(w, args));
    let mut frames = vec![];
    for msg in messages {
        let method = msg["method"].as_str().unwrap().to_owned();
        let id = msg["id"].clone();
        client.send(msg);
        if !id.is_null() {
            frames.extend(client.until(|f| f["id"] == id));
        } else if matches!(
            method.as_str(),
            "textDocument/didOpen" | "textDocument/didChange" | "textDocument/didClose"
        ) {
            frames.extend(client.until(|f| {
                f["method"] == "textDocument/publishDiagnostics"
                    && f["params"]["uri"] == uri.as_str()
            }));
        }
    }
    assert!(client.child.wait().unwrap().success());
    frames
}
