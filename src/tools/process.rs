//! Background processes: dev servers and watchers that outlive one tool call.
//!
//! Starting one is authorized exactly like `run_command`. Every process is owned
//! by Kuldur: `stop_process` kills its whole tree, and so does Kuldur ending.

use std::{
    path::Path,
    sync::{
        Arc, LazyLock, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

use serde_json::{Value, json};
use tokio::{
    sync::Notify,
    time::{Duration, Instant, timeout_at},
};

use super::{
    ToolOutcome, schema, string_arg,
    terminal::{interrupted, last_chars, spawn_shell},
    tree::Tree,
};
use crate::{
    permissions::{Level, TurnState},
    sandbox::{ConfirmFn, Sandbox},
};

pub const TOOLS: &[&str] = &["start_process", "read_process", "stop_process"];

const MAX_RUNNING: usize = 8;
const MAX_KEPT: usize = 24;
const LOG_LIMIT: usize = 200_000;
const READ_LIMIT: usize = 5000;
const MAX_WAIT_SECS: u64 = 60;

pub fn schemas() -> Vec<Value> {
    vec![
        schema(
            "start_process",
            "Start a dev server or watcher in the background. Returns its id and first output.",
            json!({"command":{"type":"string"}}),
            &["command"],
        ),
        schema(
            "read_process",
            "Show new output of a background process. wait = seconds to wait for output. Without id, lists all processes.",
            json!({"id":{"type":"integer"}, "wait":{"type":"integer"}}),
            &[],
        ),
        schema(
            "stop_process",
            "Stop a background process and everything it started.",
            json!({"id":{"type":"integer"}}),
            &["id"],
        ),
    ]
}

#[derive(Default)]
struct Log {
    text: String,
    /// How much of `text` the agent has already seen.
    read: usize,
    ended: Option<String>,
}

impl Log {
    fn push(&mut self, text: &str) {
        self.text.push_str(text);
        if self.text.len() > LOG_LIMIT * 2 {
            let kept = last_chars(&self.text, LOG_LIMIT).to_string();
            self.read = self.read.saturating_sub(self.text.len() - kept.len());
            self.text = kept;
        }
    }

    /// Output since the last read, newest part first to survive a cut.
    fn take_new(&mut self) -> String {
        let new = self.text[self.read..].trim();
        let shown = last_chars(new, READ_LIMIT);
        let out = if shown.len() < new.len() {
            format!("... [{} earlier chars skipped]\n{shown}", new.len() - shown.len())
        } else {
            shown.to_string()
        };
        self.read = self.text.len();
        out
    }
}

struct Process {
    id: u64,
    command: String,
    folder: std::path::PathBuf,
    started: Instant,
    tree: Tree,
    log: Mutex<Log>,
    changed: Notify,
}

impl Process {
    fn log(&self) -> MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn state(&self) -> String {
        self.log().ended.clone().unwrap_or_else(|| "running".into())
    }

    /// Wait until `ready` holds, the time is up, or the owner presses Stop.
    async fn wait_for(&self, limit: Duration, ready: impl Fn(&Log) -> bool) {
        let deadline = Instant::now() + limit;
        let wait = async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                // Its own statement, so the log is not locked while waiting.
                let done = ready(&self.log());
                if done || timeout_at(deadline, changed).await.is_err() {
                    return;
                }
            }
        };
        tokio::select! {
            _ = wait => {}
            _ = interrupted() => {}
        }
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static PROCESSES: LazyLock<Mutex<Vec<Arc<Process>>>> = LazyLock::new(Mutex::default);

fn processes() -> MutexGuard<'static, Vec<Arc<Process>>> {
    PROCESSES.lock().unwrap_or_else(|e| e.into_inner())
}

fn running(process: &Process) -> bool {
    process.log().ended.is_none()
}

/// Stop every background process. Kuldur ending does this by itself.
pub fn stop_all() {
    for process in processes().iter().filter(|p| running(p)) {
        process.tree.kill();
    }
}

async fn start(command: &str, cwd: &Path) -> Result<String, String> {
    let process = {
        let mut all = processes();
        if let Some(same) = all
            .iter()
            .find(|p| p.command == command && p.folder == cwd && running(p))
        {
            return Ok(format!(
                "already running as process {}. Use read_process to see its output, or stop_process first to restart it.",
                same.id
            ));
        }
        if all.iter().filter(|p| running(p)).count() >= MAX_RUNNING {
            return Err(format!(
                "{MAX_RUNNING} background processes are already running; stop one first"
            ));
        }
        while all.len() >= MAX_KEPT {
            let Some(at) = all.iter().position(|p| !running(p)) else {
                break;
            };
            all.remove(at);
        }
        let (mut child, tree, mut output) = spawn_shell(command, cwd, &[], true)?;
        let process = Arc::new(Process {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            command: command.into(),
            folder: cwd.into(),
            started: Instant::now(),
            tree,
            log: Mutex::default(),
            changed: Notify::new(),
        });
        all.push(process.clone());
        let owned = process.clone();
        tokio::spawn(async move {
            let status = loop {
                tokio::select! {
                    Some(text) = output.recv() => {
                        owned.log().push(&text);
                        owned.changed.notify_waiters();
                    }
                    status = child.wait() => break status,
                }
            };
            // The shell is gone: nothing it started may live on unseen.
            owned.tree.kill();
            let drain = Instant::now() + Duration::from_secs(2);
            while let Ok(Some(text)) = timeout_at(drain, output.recv()).await {
                owned.log().push(&text);
            }
            owned.log().ended = Some(match status.ok().and_then(|s| s.code()) {
                Some(code) => format!("ended with exit code {code}"),
                None => "ended".into(),
            });
            owned.changed.notify_waiters();
        });
        process
    };
    // Give it a moment, so an early crash is reported right here.
    process
        .wait_for(Duration::from_secs(4), |log| {
            log.ended.is_some() || !log.text.is_empty()
        })
        .await;
    process
        .wait_for(Duration::from_secs(1), |log| log.ended.is_some())
        .await;
    let state = process.state();
    let output = process.log().take_new();
    let id = process.id;
    Ok(match (state == "running", output.is_empty()) {
        (true, true) => format!(
            "started process {id}. No output yet; use read_process id={id} wait=10 to see more."
        ),
        (true, false) => format!("started process {id}. Output so far:\n{output}"),
        (false, _) => format!("ERROR: process {id} {state} right after starting.\n{output}"),
    })
}

fn id_arg(args: &Value) -> Option<u64> {
    let id = args.get("id")?;
    id.as_u64()
        .or_else(|| id.as_str().and_then(|s| s.trim().parse().ok()))
}

fn find(id: u64) -> Result<Arc<Process>, String> {
    // Its own statement: `list` below takes the same lock.
    let found = processes().iter().find(|p| p.id == id).cloned();
    found.ok_or_else(|| format!("no background process {id}. {}", list()))
}

fn list() -> String {
    let lines: Vec<String> = processes()
        .iter()
        .map(|p| {
            format!(
                "{}: {} ({}s ago) {}",
                p.id,
                p.state(),
                p.started.elapsed().as_secs(),
                p.command
            )
        })
        .collect();
    if lines.is_empty() {
        "No background processes.".into()
    } else {
        format!("Background processes:\n{}", lines.join("\n"))
    }
}

async fn read(id: u64, wait: u64) -> Result<String, String> {
    let process = find(id)?;
    process
        .wait_for(Duration::from_secs(wait.min(MAX_WAIT_SECS)), |log| {
            log.ended.is_some() || log.read < log.text.len()
        })
        .await;
    let state = process.state();
    let mut log = process.log();
    let new = log.take_new();
    Ok(if !new.is_empty() {
        format!("process {id} {state}\n{new}")
    } else {
        let last = last_chars(log.text.trim(), 600);
        format!("process {id} {state}. No new output. Last output:\n{last}")
    })
}

async fn stop(id: u64) -> Result<String, String> {
    let process = find(id)?;
    if !running(&process) {
        return Ok(format!("process {id} had already {}", process.state()));
    }
    process.tree.kill();
    process
        .wait_for(Duration::from_secs(5), |log| log.ended.is_some())
        .await;
    if running(&process) {
        return Err(format!("process {id} did not stop"));
    }
    Ok(format!("stopped process {id} ({})", process.command))
}

pub async fn run(
    name: &str,
    args: &Value,
    sandbox: &Sandbox,
    confirm: Option<&mut ConfirmFn<'_>>,
    state: &mut TurnState,
) -> ToolOutcome {
    if name == "start_process" {
        let command = match string_arg(args, "command") {
            Ok(command) => command.trim(),
            Err(error) => return ToolOutcome::invalid(error),
        };
        let verdict = sandbox.check_command(command, Some(state));
        let describe = format!("start in the background: {command}");
        return match super::permit(sandbox, verdict, confirm, &describe, state) {
            Ok(permit) => permit.result(start(command, &sandbox.workspace).await),
            Err(refused) => refused.explain("process not started"),
        };
    }
    // Reading and stopping only concern processes the owner already allowed.
    // Stopping stays possible even after the terminal was turned off.
    if name == "read_process" && sandbox.permissions.terminal == Level::Off {
        return ToolOutcome::denied("terminal access is turned off");
    }
    let id = id_arg(args);
    let result = match (name, id) {
        ("read_process", None) => Ok(list()),
        ("read_process", Some(id)) => {
            let wait = args.get("wait").and_then(Value::as_u64).unwrap_or(0);
            read(id, wait).await
        }
        (_, Some(id)) => stop(id).await,
        (_, None) => Err(format!("missing or invalid required argument 'id'. {}", list())),
    };
    ToolOutcome::allowed(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_is_bounded_and_reads_only_new_text() {
        let mut log = Log::default();
        log.push("first\n");
        assert_eq!(log.take_new(), "first");
        assert_eq!(log.take_new(), "");
        log.push("second é\n");
        assert_eq!(log.take_new(), "second é");
        for _ in 0..50_000 {
            log.push("0123456789\n");
        }
        assert!(log.text.len() <= LOG_LIMIT * 2);
        let new = log.take_new();
        assert!(new.contains("earlier chars skipped") && new.ends_with("0123456789"));
        assert!(new.len() < 6000);
    }
}
