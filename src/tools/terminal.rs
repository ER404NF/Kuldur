use std::{path::Path, process::Stdio, sync::{LazyLock, atomic::AtomicBool}};

use regex::Regex;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
    sync::{watch, mpsc},
    time::{Duration, Instant, sleep_until},
};

use super::{ToolOutcome, schema, string_arg, tree::Tree};
use crate::{
    events::{EmitFn, Event},
    permissions::TurnState,
    sandbox::{ConfirmFn, Sandbox},
};

/// The agent loop cuts tool results at 6000 characters, which would drop the end.
/// Staying below that keeps the last lines, where errors are.
const KEEP_HEAD: usize = 1200;
const KEEP_TAIL: usize = 4200;
/// Longest time one command may ask for.
pub const MAX_TIMEOUT_SECS: u64 = 600;
/// How long to wait for the last output once the shell itself has ended. A
/// program it left behind can hold the pipe open forever.
const DRAIN: Duration = Duration::from_secs(2);

tokio::task_local! {
    /// Turns true when the owner stops the job this task belongs to.
    static STOP: watch::Receiver<bool>;
}

/// Run one tool call that ends early when `cancel` is set, for example when the
/// owner presses Stop. The call still returns normally, so it is audited. Only
/// this call is stopped, never a command of another job.
pub async fn stoppable<F: Future>(cancel: Option<&AtomicBool>, work: F) -> F::Output {
    let (stop, stopped) = watch::channel(false);
    let work = STOP.scope(stopped, work);
    tokio::pin!(work);
    tokio::select! {
        output = &mut work => return output,
        _ = crate::model::wait_for_cancel(cancel) => {}
    }
    let _ = stop.send(true);
    work.await
}

/// Resolves when the current job is stopped; never outside [`stoppable`].
pub(super) async fn interrupted() {
    if let Ok(mut stopped) = STOP.try_with(Clone::clone)
        && stopped.wait_for(|stop| *stop).await.is_ok()
    {
        return;
    }
    std::future::pending().await
}

pub fn schemas() -> Vec<Value> {
    vec![schema(
        "run_command",
        "Run a shell command in the workspace and return its output. For installs and long tests give timeout in seconds (up to 600). For servers and watchers use start_process. Deleting is disabled; use delete_file.",
        json!({"command":{"type":"string"}, "timeout":{"type":"integer"}}),
        &["command"],
    )]
}

/// The per-call timeout, kept between 1 second and the ceiling. Models send
/// numbers as text now and then.
pub(super) fn timeout_arg(args: &Value, default: u64) -> u64 {
    let asked = args.get("timeout").and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
    });
    match asked {
        Some(secs) if secs > 0.0 => (secs.ceil() as u64).clamp(1, MAX_TIMEOUT_SECS.max(default)),
        _ => default,
    }
}

pub async fn run_tool(
    args: &Value,
    sandbox: &Sandbox,
    emit: Option<&mut EmitFn<'_>>,
    confirm: Option<&mut ConfirmFn<'_>>,
    timeout_secs: u64,
    state: &mut TurnState,
) -> ToolOutcome {
    let command = match string_arg(args, "command") {
        Ok(command) => command,
        Err(error) => return ToolOutcome::invalid(error),
    };
    let verdict = sandbox.check_command(command, Some(state));
    let permit = match super::permit(sandbox, verdict, confirm, command, state) {
        Ok(permit) => permit,
        Err(refused) => return refused.explain("command not run"),
    };
    let timeout = timeout_arg(args, timeout_secs);
    permit.done(run(command, &sandbox.workspace, timeout, emit).await)
}

/// Keeps the start and the end of a stream in bounded memory.
pub(super) struct Capture {
    head: String,
    tail: String,
    total: usize,
    head_max: usize,
    tail_max: usize,
}

impl Capture {
    pub fn new(head_max: usize, tail_max: usize) -> Self {
        Self {
            head: String::new(),
            tail: String::new(),
            total: 0,
            head_max,
            tail_max,
        }
    }

    pub fn push(&mut self, text: &str) {
        self.total += text.len();
        let mut rest = text;
        if self.tail.is_empty() && self.head.len() < self.head_max {
            let cut = floor_boundary(rest, self.head_max - self.head.len());
            self.head.push_str(&rest[..cut]);
            rest = &rest[cut..];
            if !rest.is_empty() && cut == 0 {
                // A wide character did not fit; the head is full from here on.
                self.head_max = self.head.len();
            }
        }
        self.tail.push_str(rest);
        if self.tail.len() > self.tail_max * 2 {
            self.tail = last_chars(&self.tail, self.tail_max).to_string();
        }
    }

    pub fn render(&self) -> String {
        let tail = last_chars(&self.tail, self.tail_max);
        let omitted = self.total - self.head.len() - tail.len();
        if omitted == 0 {
            return format!("{}{tail}", self.head).trim().to_string();
        }
        format!(
            "{}\n... [{omitted} chars omitted] ...\n{}",
            self.head.trim(),
            tail.trim()
        )
    }
}

fn floor_boundary(text: &str, mut at: usize) -> usize {
    if at >= text.len() {
        return text.len();
    }
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// The last `max` bytes of `text`, starting on a character.
pub(super) fn last_chars(text: &str, max: usize) -> &str {
    let mut from = text.len().saturating_sub(max);
    while !text.is_char_boundary(from) {
        from += 1;
    }
    &text[from..]
}

/// Decode output for reading: no colour codes, and only the final state of
/// progress bars that redraw their line.
fn clean(bytes: &[u8]) -> String {
    static ANSI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\))").unwrap()
    });
    let text = String::from_utf8_lossy(bytes);
    let text = ANSI.replace_all(&text, "");
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let (body, end) = match line.strip_suffix('\n') {
            Some(body) => (body, "\n"),
            None => (line, ""),
        };
        let body = body.trim_end_matches('\r');
        out.push_str(body.rsplit('\r').next().unwrap_or(body));
        out.push_str(end);
    }
    out
}

fn pump<R>(stream: Option<R>, tx: mpsc::Sender<String>)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let Some(mut stream) = stream else { return };
    tokio::spawn(async move {
        let mut buffer = vec![0u8; 8192];
        let mut pending = Vec::new();
        while let Ok(count) = stream.read(&mut buffer).await {
            if count == 0 {
                break;
            }
            pending.extend_from_slice(&buffer[..count]);
            let ready = match pending.iter().rposition(|b| *b == b'\n') {
                Some(at) => at + 1,
                None if pending.len() > 16_384 => pending.len(),
                None => continue,
            };
            let rest = pending.split_off(ready);
            if tx.send(clean(&pending)).await.is_err() {
                return;
            }
            pending = rest;
        }
        if !pending.is_empty() {
            let mut last = clean(&pending);
            last.push('\n');
            let _ = tx.send(last).await;
        }
    });
}

pub fn shell_argv(command: &str, windows: bool) -> Vec<String> {
    if windows {
        vec![
            "powershell.exe".into(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            // Without this, accented text arrives in the console's old code page.
            format!(
                "[Console]::OutputEncoding=New-Object System.Text.UTF8Encoding $false; {command}"
            ),
        ]
    } else {
        let shell = if Path::new("/bin/zsh").exists() {
            "/bin/zsh"
        } else if Path::new("/bin/bash").exists() {
            "/bin/bash"
        } else {
            "/bin/sh"
        };
        vec![shell.into(), "-c".into(), command.into()]
    }
}

/// Start a command with its output going to the returned channel.
pub(super) fn spawn_shell(
    command: &str,
    cwd: &Path,
    env: &[(&str, &str)],
    background: bool,
) -> Result<(Child, Tree, mpsc::Receiver<String>), String> {
    let argv = shell_argv(command, cfg!(windows));
    let mut process = Command::new(&argv[0]);
    process
        .args(&argv[1..])
        .current_dir(cwd)
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUNBUFFERED", "1")
        .env("NO_COLOR", "1")
        // Nobody can answer a password prompt here; fail instead of hanging.
        .env("GIT_TERMINAL_PROMPT", "0")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    process.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    #[cfg(unix)]
    process.process_group(0);
    let mut child = process
        .spawn()
        .map_err(|error| format!("could not start shell: {error}"))?;
    let tree = match Tree::attach(&child, background) {
        Ok(tree) => tree,
        Err(error) => {
            // Never run something that could not be stopped later.
            let _ = child.start_kill();
            return Err(format!("could not take control of the process: {error}"));
        }
    };
    let (tx, rx) = mpsc::channel(256);
    pump(child.stdout.take(), tx.clone());
    pump(child.stderr.take(), tx);
    Ok((child, tree, rx))
}

pub(super) struct Finished {
    pub output: String,
    /// `None` when the command was stopped before it ended by itself.
    pub code: Option<i32>,
    pub timed_out: bool,
}

/// Run a command to its end, its timeout, or a stop. Dropping the future
/// kills the whole process tree.
pub(super) async fn execute(
    command: &str,
    cwd: &Path,
    timeout_secs: u64,
    env: &[(&str, &str)],
    mut capture: Capture,
    mut emit: Option<&mut EmitFn<'_>>,
) -> Result<Finished, String> {
    let (mut child, tree, mut rx) = spawn_shell(command, cwd, env, false)?;
    let stop = interrupted();
    tokio::pin!(stop);
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut drained = deadline;
    let (mut open, mut timed_out, mut stopped) = (true, false, false);
    let mut status = None;
    while open || status.is_none() {
        tokio::select! {
            text = rx.recv(), if open => match text {
                Some(text) => {
                    capture.push(&text);
                    if let Some(emit) = emit.as_deref_mut() {
                        emit(Event::TerminalOutput { text });
                    }
                }
                None => open = false,
            },
            result = child.wait(), if status.is_none() => {
                status = Some(result.map_err(|e| format!("lost the shell process: {e}"))?);
                drained = Instant::now() + DRAIN;
            }
            _ = sleep_until(deadline), if status.is_none() && !timed_out && !stopped => {
                timed_out = true;
                tree.kill();
            }
            _ = &mut stop, if status.is_none() && !timed_out && !stopped => {
                stopped = true;
                tree.kill();
            }
            _ = sleep_until(drained), if status.is_some() => break,
        }
    }
    if !timed_out && !stopped {
        tree.release();
    }
    Ok(Finished {
        output: capture.render(),
        code: if timed_out || stopped {
            None
        } else {
            status.map(|s| s.code().unwrap_or(-1))
        },
        timed_out,
    })
}

/// Advice for PowerShell errors that small models rarely work out themselves.
fn shell_hint(output: &str) -> &'static str {
    if !cfg!(windows) {
        ""
    } else if output.contains("InvalidEndOfLine") {
        "\nHint: this is Windows PowerShell. Join commands with ; instead of && or ||."
    } else if output.contains("PSSecurityException") {
        "\nHint: scripts are blocked in this shell. Call the .cmd version, for example npm.cmd or npx.cmd."
    } else {
        ""
    }
}

pub async fn run(
    command: &str,
    cwd: &Path,
    timeout_secs: u64,
    emit: Option<&mut EmitFn<'_>>,
) -> String {
    let capture = Capture::new(KEEP_HEAD, KEEP_TAIL);
    let done = match execute(command, cwd, timeout_secs, &[], capture, emit).await {
        Ok(done) => done,
        Err(error) => return format!("ERROR: {error}"),
    };
    let out = done.output;
    match done.code {
        Some(0) if out.is_empty() => "(no output)".into(),
        Some(0) => out,
        Some(code) => format!("[exit code {code}]\n{out}{}", shell_hint(&out)),
        None if done.timed_out => format!(
            "[timed out after {timeout_secs}s and was killed. If it needs longer, pass a larger timeout; for a server use start_process]\n{out}"
        ),
        None => format!("[stopped by the user]\n{out}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn platform_shell_arguments() {
        assert_eq!(
            &shell_argv("dir", true)[..2],
            ["powershell.exe", "-NoProfile"]
        );
        assert_eq!(&shell_argv("ls", false)[1..], ["-c", "ls"]);
    }

    #[test]
    fn capture_keeps_start_and_end_in_bounded_memory() {
        let mut capture = Capture::new(20, 60);
        for n in 0..5000 {
            capture.push(&format!("línea {n}\n"));
        }
        assert!(capture.tail.len() <= 120 + 16);
        let text = capture.render();
        assert!(text.starts_with("línea 0") && text.ends_with("línea 4999"), "{text}");
        assert!(text.contains("chars omitted"));
        let mut small = Capture::new(20, 60);
        small.push("one\ntwo\n");
        small.push(&"é".repeat(20));
        assert_eq!(small.render(), format!("one\ntwo\n{}", "é".repeat(20)));
    }

    #[test]
    fn output_is_readable() {
        assert_eq!(clean(b"\x1b[31mred\x1b[0m\r\n10%\r50%\r100%\n"), "red\n100%\n");
        assert_eq!(clean(b"bad \xff byte"), "bad \u{fffd} byte");
    }

    #[test]
    fn timeouts_have_a_ceiling() {
        assert_eq!(timeout_arg(&json!({}), 60), 60);
        assert_eq!(timeout_arg(&json!({"timeout":300}), 60), 300);
        assert_eq!(timeout_arg(&json!({"timeout":"90"}), 60), 90);
        assert_eq!(timeout_arg(&json!({"timeout":99999}), 60), MAX_TIMEOUT_SECS);
        assert_eq!(timeout_arg(&json!({"timeout":-5}), 60), 60);
        // An owner who configured a longer default keeps it.
        assert_eq!(timeout_arg(&json!({"timeout":99999}), 900), 900);
    }

    fn sleeper(secs: u32) -> String {
        if cfg!(windows) {
            format!("Write-Output started; Start-Sleep {secs}")
        } else {
            format!("echo started; sleep {secs}")
        }
    }

    #[tokio::test]
    async fn stopping_one_job_leaves_another_alone() {
        let cancel = AtomicBool::new(true);
        let cwd = std::env::temp_dir();
        let (first, second) = (sleeper(60), sleeper(2));
        let (stopped, other) = tokio::join!(
            stoppable(Some(&cancel), run(&first, &cwd, 60, None)),
            stoppable(None, run(&second, &cwd, 60, None)),
        );
        assert!(stopped.starts_with("[stopped by the user]"), "{stopped}");
        assert!(other.contains("started") && !other.contains("stopped by the user"), "{other}");
    }

    #[tokio::test]
    async fn the_owner_can_stop_a_running_command() {
        let started = std::time::Instant::now();
        let command = sleeper(60);
        let cwd = std::env::temp_dir();
        let cancel = AtomicBool::new(false);
        let task = stoppable(Some(&cancel), run(&command, &cwd, 60, None));
        let stop = async {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            cancel.store(true, Ordering::Relaxed);
        };
        let (out, ()) = tokio::join!(task, stop);
        assert!(out.starts_with("[stopped by the user]"), "{out}");
        assert!(started.elapsed().as_secs() < 20);
    }

    #[tokio::test]
    async fn accents_and_the_end_of_long_output_survive() {
        let command = if cfg!(windows) {
            "1..3000 | ForEach-Object { \"line $_\" }; Write-Output 'fin é'; exit 4"
        } else {
            "seq 3000; echo 'fin é'; exit 4"
        };
        let out = run(command, &std::env::temp_dir(), 60, None).await;
        assert!(out.starts_with("[exit code 4]") && out.ends_with("fin é"), "{out}");
        assert!(out.chars().count() < 6000);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn powershell_mistakes_get_a_hint() {
        let out = run("echo a && echo b", &std::env::temp_dir(), 30, None).await;
        assert!(out.contains("Hint: this is Windows PowerShell"), "{out}");
    }
}
