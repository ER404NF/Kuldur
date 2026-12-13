use std::{path::Path, process::Stdio};

use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader},
    process::Command,
    sync::mpsc,
    time::{Duration, Instant},
};

use crate::events::{EmitFn, Event};

const MAX_OUTPUT_CHARS: usize = 6000;

fn pump<R>(stream: Option<R>, tx: mpsc::UnboundedSender<String>)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    if let Some(stream) = stream {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stream).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = tx.send(format!("{line}\n"));
            }
        });
    }
}

pub fn shell_argv(command: &str, windows: bool) -> Vec<String> {
    if windows {
        vec![
            "powershell.exe".into(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            command.into(),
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

async fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

fn truncate_middle(text: String) -> String {
    if text.len() <= MAX_OUTPUT_CHARS {
        return text;
    }
    let half = MAX_OUTPUT_CHARS / 2;
    let mut left = half;
    while !text.is_char_boundary(left) {
        left -= 1;
    }
    let mut right = text.len() - half;
    while !text.is_char_boundary(right) {
        right += 1;
    }
    format!(
        "{}\n... [{} chars omitted] ...\n{}",
        &text[..left],
        text.len() - MAX_OUTPUT_CHARS,
        &text[right..]
    )
}

pub async fn run(
    command: &str,
    cwd: &Path,
    timeout_secs: u64,
    mut emit: Option<&mut EmitFn<'_>>,
) -> String {
    let argv = shell_argv(command, cfg!(windows));
    let mut process = Command::new(&argv[0]);
    process
        .args(&argv[1..])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.as_std_mut().process_group(0);
    }
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(error) => return format!("ERROR: could not start shell: {error}"),
    };
    let pid = child.id().unwrap_or(0);
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    pump(stdout, tx.clone());
    pump(stderr, tx.clone());
    drop(tx);
    let wait = tokio::spawn(async move { child.wait().await });
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut chunks = String::new();
    let mut timed_out = false;
    let mut status = None;
    tokio::pin!(wait);
    loop {
        tokio::select! {
            line = rx.recv() => match line {
                Some(line) => { if let Some(emit) = emit.as_deref_mut() { emit(Event::TerminalOutput { text: line.clone() }); } chunks.push_str(&line); }
                None if status.is_some() => break,
                None => {}
            },
            // The process may exit just before the stdout/stderr pump tasks enqueue
            // their final lines. Keep receiving until both pumps close the channel;
            // an eager `try_recv` here made short commands intermittently lose output.
            result = &mut wait, if status.is_none() => {
                status = result.ok().and_then(Result::ok);
            },
            _ = tokio::time::sleep_until(deadline), if status.is_none() => {
                timed_out = true;
                kill_tree(pid).await;
                status = (&mut wait).await.ok().and_then(Result::ok);
            }
        }
    }
    let out = truncate_middle(chunks.trim().to_string());
    if timed_out {
        format!("[timed out after {timeout_secs}s and was killed]\n{out}")
    } else if let Some(status) = status {
        if status.success() {
            if out.is_empty() {
                "(no output)".into()
            } else {
                out
            }
        } else {
            format!("[exit code {}]\n{out}", status.code().unwrap_or(-1))
        }
    } else {
        format!("ERROR: shell process ended without a status\n{out}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn platform_shell_arguments() {
        assert_eq!(
            &shell_argv("dir", true)[..2],
            ["powershell.exe", "-NoProfile"]
        );
        assert_eq!(&shell_argv("ls", false)[1..], ["-c", "ls"]);
    }
}
