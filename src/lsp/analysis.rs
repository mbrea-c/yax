use super::progress::Progress;
use super::*;
use crate::project::EditorCheck;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

const EDIT_DELAY: Duration = Duration::from_millis(250);

pub(super) struct Checked {
    pub result: EditorCheck,
    owner: Option<PathBuf>,
    sources: BTreeSet<PathBuf>,
    packages: BTreeSet<PathBuf>,
    published: bool,
}

impl Documents {
    pub(super) fn project(&self, path: &Path) -> Result<Project<'_>, crate::project::Diagnostic> {
        let owner = path.ancestors().skip(1).find(|dir| {
            let manifest = dir.join("package.yax");
            self.text.contains_key(&manifest) || manifest.is_file()
        });
        let mut project = Project::new(&self.text);
        if let Some(owner) = owner {
            let mut contexts = self.contexts.borrow_mut();
            if !contexts.contains_key(owner) {
                let project = Project::in_workspace(&self.text, path, self.root.as_deref())?;
                contexts.insert(owner.to_owned(), project.context);
            }
            project.context = contexts[owner].clone();
        }
        if let Some((clock, generation)) = &self.background_revision {
            let clock = clock.clone();
            let generation = *generation;
            project.cancelled = Some(Box::new(move || {
                clock.load(Ordering::Acquire) != generation
            }));
        }
        if let Some(flag) = &self.request_cancel {
            let flag = flag.clone();
            project.cancelled = Some(Box::new(move || flag.load(Ordering::Acquire)));
        }
        if let Some(token) = self.request_progress.clone() {
            project.schema_reporter = Some(Arc::new(move |progress_event| {
                let message = progress_event.to_string();
                let _ = output(
                    json!({"jsonrpc":"2.0","method":"$/progress","params":{"token":token,"value":{"kind":"report","message":message}}}),
                );
            }));
        } else if let Some(progress) = self.progress.clone() {
            project.schema_reporter = Some(Arc::new(move |progress_event| {
                let message = progress_event.to_string();
                let _ = progress.report(message);
            }));
        }
        project.schema_cache = self.schema_cache.clone();
        Ok(project)
    }

    pub(super) fn ensure_checked(&mut self, path: &Path) {
        if self.checked.contains_key(path) {
            return;
        }
        let _work = self
            .progress
            .as_ref()
            .filter(|_| self.background_revision.is_none())
            .map(|p| p.operation("Checking Yax", path));
        let checked = match self.project(path) {
            Ok(mut project) => {
                let result = project.check_for_editor(path);
                let packages = project
                    .context
                    .root
                    .iter()
                    .chain(project.context.package_roots.values())
                    .cloned()
                    .collect();
                let sources = project.files.into_keys().collect();
                Checked {
                    result,
                    owner: project.context.root,
                    packages,
                    sources,
                    published: false,
                }
            }
            Err(error) => Checked {
                result: EditorCheck {
                    error: Some(error),
                    ..Default::default()
                },
                owner: None,
                packages: Default::default(),
                sources: Default::default(),
                published: false,
            },
        };
        if !self
            .request_cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            self.checked.insert(path.to_owned(), checked);
        }
    }

    fn invalidate(&mut self, changed: Option<&Path>, next: Option<&str>) {
        if let Some(path) = changed {
            self.locals.remove(path);
        } else {
            self.locals.clear();
        }
        self.navigation.clear();
        self.contexts.get_mut().clear();
        if next.is_some() && changed.is_some_and(|p| self.text.contains_key(p)) {
            self.schema_cache.borrow_mut().next_revision();
        } else {
            *self.schema_cache.borrow_mut() = Default::default();
        }
        // An ordinary module body affects its importers. Changes to declarations
        // can also affect package-wide discovery, type exports and method lookup.
        let public_changed = changed.is_none_or(|path| {
            path.file_name().is_some_and(|n| n == "package.yax")
                || (self.checked.iter().any(|(p, c)| {
                    p != path && c.owner.as_ref().is_some_and(|root| path.starts_with(root))
                }) && self.text.get(path).zip(next).is_none_or(|(old, new)| {
                    declarations(old)
                        .zip(declarations(new))
                        .is_none_or(|(a, b)| a != b)
                }))
        });
        self.checked.retain(|file, checked| {
            changed.is_some_and(|path| {
                file != path
                    && checked.result.error.is_none()
                    && !checked.sources.contains(path)
                    && !checked.packages.iter().any(|root| {
                        path.starts_with(root)
                            && (public_changed || Some(root) != checked.owner.as_ref())
                    })
            })
        });
    }

    fn diagnostics(&mut self, generation: u64, shared: &Shared) -> io::Result<()> {
        let files: Vec<_> = self
            .versions
            .keys()
            .filter(|p| !self.checked.get(*p).is_some_and(|c| c.published))
            .cloned()
            .collect();
        if files.is_empty() {
            return Ok(());
        }
        let progress = shared.progress.as_ref();
        if let Some(p) = progress {
            p.start("Checking Yax", label(&files[0]))?;
        }
        for (i, path) in files.iter().enumerate() {
            if generation != shared.revision.load(Ordering::Acquire) {
                break;
            }
            if i > 0
                && let Some(p) = progress
            {
                p.report(label(path))?;
            }
            self.progress = shared.progress.clone();
            self.background_revision = Some((shared.revision.clone(), generation));
            self.ensure_checked(path);
            self.background_revision = None;
            self.progress = None;
            let checked = self.checked.get_mut(path).unwrap();
            let diagnostics: Vec<_> = checked
                .result
                .error
                .iter()
                .map(|d| {
                    let (range, message) = if d.path == *path {
                        (range(&d.source, &d.error.span), d.error.message.clone())
                    } else {
                        (range("", &(0..0)), d.render())
                    };
                    json!({"range":range,"message":message,"severity":1,"source":"yax"})
                })
                .collect();
            let (uri, version) = &self.versions[path];
            let mut out = io::stdout().lock();
            if generation != shared.revision.load(Ordering::Acquire) {
                break;
            }
            send(
                &mut out,
                json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":uri,"version":version,"diagnostics":diagnostics}}),
            )?;
            checked.published = true;
        }
        if let Some(p) = progress {
            p.finish()?;
        }
        Ok(())
    }

    fn query(&mut self, path: Option<&Path>, method: &str, p: &Value) -> Value {
        let Some(path) = path else {
            return if matches!(
                method,
                "textDocument/completion" | "textDocument/codeAction"
            ) {
                json!([])
            } else {
                Value::Null
            };
        };
        match method {
            "textDocument/definition" => self
                .symbol_locations(path, method, p)
                .or_else(|| self.definition(path, &p["position"])),
            "textDocument/references" | "textDocument/documentHighlight" => {
                self.symbol_locations(path, method, p)
            }
            "textDocument/hover" => self.hover(path, &p["position"]),
            "textDocument/codeAction" => Some(json!(self.actions(
                path,
                p["textDocument"]["uri"].as_str().unwrap_or(""),
                p
            ))),
            "textDocument/completion" => Some(json!(
                self.complete(path, &p["position"]).unwrap_or_default()
            )),
            _ => None,
        }
        .unwrap_or(Value::Null)
    }
}

fn declarations(source: &str) -> Option<Vec<&str>> {
    let file = crate::parser::parse(source).ok()?;
    let modules: BTreeMap<_, _> = file
        .config_modules
        .iter()
        .map(|(n, e)| (e.span.end, file.type_names[n].end))
        .collect();
    let mut start = 0;
    Some(
        file.declaration_ends
            .into_iter()
            .map(|end| {
                let signature = &source[start..*modules.get(&end).unwrap_or(&end)];
                start = end;
                signature
            })
            .chain(crate::modules::value_imports(source).map(|t| t.text))
            .collect(),
    )
}

fn label(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

enum Work {
    Change {
        revision: u64,
        path: Option<PathBuf>,
        document: Option<(String, i64, String)>,
    },
    Query {
        id: Value,
        method: String,
        path: Option<PathBuf>,
        params: Value,
    },
    Shutdown(Value),
}
struct Shared {
    revision: Arc<AtomicU64>,
    requests: Mutex<BTreeMap<String, Arc<AtomicBool>>>,
    progress: Option<Arc<Progress>>,
}
pub(super) struct Worker {
    shared: Arc<Shared>,
    tx: mpsc::Sender<Work>,
    thread: thread::JoinHandle<io::Result<()>>,
}

impl Worker {
    pub fn start(
        root: Option<PathBuf>,
        markdown_hover: bool,
        versioned_edits: bool,
        progress: bool,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            revision: Arc::new(AtomicU64::new(0)),
            requests: Default::default(),
            progress: progress.then(Arc::default),
        });
        let state = shared.clone();
        let thread = thread::spawn(move || {
            let mut docs = Documents {
                root,
                markdown_hover,
                versioned_edits,
                ..Default::default()
            };
            let mut deadline = None::<Instant>;
            let mut revision = 0;
            loop {
                let work = if let Some(when) = deadline {
                    match rx.recv_timeout(when.saturating_duration_since(Instant::now())) {
                        Ok(work) => work,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if revision == state.revision.load(Ordering::Acquire) {
                                docs.diagnostics(revision, &state)?;
                            }
                            deadline = None;
                            continue;
                        }
                    }
                } else {
                    match rx.recv() {
                        Ok(work) => work,
                        Err(_) => break,
                    }
                };
                match work {
                    Work::Change {
                        revision: next,
                        path,
                        document,
                    } => {
                        docs.invalidate(
                            path.as_deref(),
                            document.as_ref().map(|(_, _, text)| text.as_str()),
                        );
                        if let Some(path) = path {
                            if let Some((uri, version, text)) = document {
                                docs.text.insert(path.clone(), text);
                                docs.versions.insert(path, (uri, version));
                            } else {
                                docs.text.remove(&path);
                                docs.versions.remove(&path);
                            }
                        }
                        revision = next;
                        deadline = Some(Instant::now() + EDIT_DELAY);
                    }
                    Work::Query {
                        id,
                        method,
                        path,
                        params,
                    } => {
                        let key = id.to_string();
                        let flag = state.requests.lock().unwrap()[&key].clone();
                        let value = if flag.load(Ordering::Acquire) {
                            Value::Null
                        } else {
                            let token = params
                                .get("workDoneToken")
                                .filter(|t| t.is_string() || t.is_number());
                            if let Some(token) = token {
                                output(
                                    json!({"jsonrpc":"2.0","method":"$/progress","params":{"token":token,"value":{"kind":"begin","title":"Inspecting Yax","cancellable":false}}}),
                                )?;
                            } else {
                                docs.progress = state.progress.clone();
                            }
                            docs.request_progress = token.cloned();
                            docs.request_cancel = Some(flag.clone());
                            let value = docs.query(path.as_deref(), &method, &params);
                            docs.request_progress = None;
                            docs.request_cancel = None;
                            docs.progress = None;
                            if let Some(token) = token {
                                output(
                                    json!({"jsonrpc":"2.0","method":"$/progress","params":{"token":token,"value":{"kind":"end"}}}),
                                )?;
                            }
                            value
                        };
                        state.requests.lock().unwrap().remove(&key);
                        if flag.load(Ordering::Acquire) {
                            docs.navigation.clear();
                            output(
                                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32800,"message":"Request cancelled"}}),
                            )?;
                        } else {
                            output(json!({"jsonrpc":"2.0","id":id,"result":value}))?;
                        }
                    }
                    Work::Shutdown(id) => {
                        output(json!({"jsonrpc":"2.0","id":id,"result":null}))?;
                        break;
                    }
                }
            }
            Ok(())
        });
        Self { tx, shared, thread }
    }

    fn send(&self, work: Work) -> io::Result<()> {
        self.tx
            .send(work)
            .map_err(|_| io::Error::other("analysis worker stopped"))
    }
    pub fn change(
        &self,
        path: Option<PathBuf>,
        document: Option<(String, i64, String)>,
    ) -> io::Result<()> {
        let revision = self.shared.revision.fetch_add(1, Ordering::AcqRel) + 1;
        self.send(Work::Change {
            revision,
            path,
            document,
        })
    }
    pub fn query(
        &self,
        id: &Value,
        method: &str,
        path: Option<PathBuf>,
        params: &Value,
    ) -> io::Result<()> {
        self.shared
            .requests
            .lock()
            .unwrap()
            .insert(id.to_string(), Arc::new(AtomicBool::new(false)));
        self.send(Work::Query {
            id: id.clone(),
            method: method.to_owned(),
            path,
            params: params.clone(),
        })
    }
    pub fn cancel(&self, id: &Value) {
        if let Some(flag) = self
            .shared
            .requests
            .lock()
            .unwrap()
            .get_mut(&id.to_string())
        {
            flag.store(true, Ordering::Release);
        }
    }
    pub fn acknowledge(&self, msg: &Value) -> io::Result<()> {
        if let Some(p) = &self.shared.progress {
            p.acknowledge(msg)?;
        }
        Ok(())
    }
    pub fn shutdown(&self, id: &Value) -> io::Result<()> {
        self.shared.revision.fetch_add(1, Ordering::AcqRel);
        self.send(Work::Shutdown(id.clone()))
    }
    pub fn join(self, abort: bool) -> io::Result<()> {
        if abort {
            self.shared.revision.fetch_add(1, Ordering::AcqRel);
            for flag in self.shared.requests.lock().unwrap().values() {
                flag.store(true, Ordering::Release);
            }
        }
        drop(self.tx);
        self.thread
            .join()
            .map_err(|_| io::Error::other("analysis worker panicked"))?
    }
}
