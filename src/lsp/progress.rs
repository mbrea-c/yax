use super::*;
use std::sync::Mutex;

// The reader acknowledges server-created tokens while the analysis thread is
// busy. Serialize each transition with its notification so end cannot race begin.
#[derive(Default)]
pub(super) struct Progress(Mutex<State>);

#[derive(Default)]
struct State {
    next: u64,
    current: Option<Job>,
}
struct Job {
    token: String,
    ready: bool,
    finished: bool,
    title: &'static str,
    message: String,
}

fn notify(token: &str, value: Value) -> io::Result<()> {
    output(json!({"jsonrpc":"2.0","method":"$/progress","params":{"token":token,"value":value}}))
}

pub(super) struct Operation<'a>(&'a Progress);
impl Drop for Operation<'_> {
    fn drop(&mut self) {
        let _ = self.0.finish();
    }
}
impl Progress {
    pub fn operation(&self, title: &'static str, path: &Path) -> Operation<'_> {
        let _ = self.start(
            title,
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
        );
        Operation(self)
    }
    pub fn start(&self, title: &'static str, message: String) -> io::Result<()> {
        let mut state = self.0.lock().unwrap();
        if let Some(job) = &mut state.current {
            // If the client is still creating the token, describe the current
            // work when it eventually replies. Keep at most one request pending.
            job.title = title;
            job.message = message;
            job.finished = false;
            return Ok(());
        }
        state.next += 1;
        let token = format!("yax-work-{}", state.next);
        output(
            json!({"jsonrpc":"2.0","id":token,"method":"window/workDoneProgress/create","params":{"token":token}}),
        )?;
        state.current = Some(Job {
            token,
            ready: false,
            finished: false,
            title,
            message,
        });
        Ok(())
    }

    pub fn acknowledge(&self, reply: &Value) -> io::Result<()> {
        let mut state = self.0.lock().unwrap();
        let Some(job) = &mut state.current else {
            return Ok(());
        };
        if reply["id"].as_str() != Some(&job.token) || job.ready {
            return Ok(());
        }
        if reply.get("error").is_some() {
            state.current = None;
            return Ok(());
        }
        job.ready = true;
        notify(
            &job.token,
            json!({"kind":"begin","title":job.title,"message":job.message,"cancellable":false}),
        )?;
        if job.finished {
            notify(&job.token, json!({"kind":"end"}))?;
            state.current = None;
        }
        Ok(())
    }

    pub fn report(&self, message: String) -> io::Result<()> {
        let mut state = self.0.lock().unwrap();
        if let Some(job) = &mut state.current {
            job.message = message;
            if job.ready {
                notify(&job.token, json!({"kind":"report","message":job.message}))?;
            }
        }
        Ok(())
    }

    pub fn finish(&self) -> io::Result<()> {
        let mut state = self.0.lock().unwrap();
        if let Some(job) = &mut state.current {
            if job.ready {
                notify(&job.token, json!({"kind":"end"}))?;
                state.current = None;
            } else {
                job.finished = true;
            }
        }
        Ok(())
    }
}
