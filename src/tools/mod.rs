pub mod browser;
pub mod desktop;
pub mod edit;
pub mod files;
pub mod plan;
pub mod process;
pub mod project;
pub mod reading;
pub mod search;
pub mod terminal;
mod tree;

use std::time::Instant;

use regex::Regex;
use serde_json::{Value, json};

use crate::{
    events::EmitFn,
    permissions::{AuditLog, FileOp, Level, SETTINGS_ERROR, TurnState},
    sandbox::{Action, ConfirmFn, Sandbox, Verdict},
};

/// What one tool call did, with what the audit log needs to know.
pub struct ToolOutcome {
    pub decision: &'static str,
    pub reason: String,
    pub result: String,
}

impl ToolOutcome {
    /// Bad arguments: nothing was asked of the sandbox.
    pub fn invalid(error: impl std::fmt::Display) -> Self {
        Self {
            decision: "n/a",
            reason: String::new(),
            result: format!("ERROR: {error}"),
        }
    }

    pub fn denied(reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            decision: "denied",
            result: format!("ERROR: {reason}"),
            reason,
        }
    }

    pub fn allowed(result: Result<String, String>) -> Self {
        Permit {
            how: "allowed",
            reason: String::new(),
        }
        .result(result)
    }

    /// Put what was not done in front of a refusal.
    fn explain(mut self, what: &str) -> Self {
        self.result = format!("ERROR: {what} - {}", self.reason);
        self
    }
}

/// Proof that the sandbox and, where needed, the owner agreed to a call.
struct Permit {
    how: &'static str,
    reason: String,
}

impl Permit {
    fn done(self, result: String) -> ToolOutcome {
        ToolOutcome {
            decision: self.how,
            reason: self.reason,
            result,
        }
    }

    fn result(self, result: Result<String, String>) -> ToolOutcome {
        self.done(result.unwrap_or_else(|error| format!("ERROR: {error}")))
    }
}

/// Take a verdict through the sandbox gate: decline block, taint, auto-approve
/// and the owner's answer.
fn permit(
    sandbox: &Sandbox,
    verdict: Verdict,
    confirm: Option<&mut ConfirmFn<'_>>,
    describe: &str,
    state: &mut TurnState,
) -> Result<Permit, ToolOutcome> {
    let auth = sandbox.authorize(&verdict, confirm, describe, state);
    if auth.allowed {
        Ok(Permit {
            how: auth.how,
            reason: verdict.reason,
        })
    } else {
        Err(ToolOutcome {
            decision: auth.how,
            result: format!("ERROR: {}", auth.reason),
            reason: auth.reason,
        })
    }
}

/// Tools whose results contain web content or files from elsewhere. Using any of them taints the turn.
pub const UNTRUSTED_TOOLS: &[&str] = &[
    "web_search",
    "open_url",
    "browser_search",
    "browser_open",
    "browser_act",
    "browser_look",
    "browser_video",
    "read_document",
    "look_at_image",
    "watch_media",
    "desktop_look",
    "desktop_act",
];

fn schema(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({"type":"function", "function":{"name":name, "description":description,
        "parameters":{"type":"object", "properties":properties, "required":required}}})
}

pub fn tool_schemas() -> Vec<Value> {
    let string = || json!({"type":"string"});
    let mut tools = vec![plan::schema()];
    tools.extend(terminal::schemas());
    tools.extend(vec![
        schema(
            "read_file",
            "Read a line-numbered text file.",
            json!({"path":string(), "start_line":{"type":"integer"}, "max_lines":{"type":"integer"}}),
            &["path"],
        ),
        schema(
            "write_file",
            "Create or overwrite a file with full content.",
            json!({"path":string(), "content":string()}),
            &["path", "content"],
        ),
        schema(
            "edit_file",
            "Replace the text old with new in a file. old must appear once, unless all=true replaces every one. For several changes at once give edits instead.",
            json!({"path":string(), "old":string(), "new":string(), "all":{"type":"boolean"},
                "edits":{"type":"array", "items":{"type":"object", "properties":{"old":string(), "new":string()}, "required":["old", "new"]}}}),
            &["path"],
        ),
        schema(
            "list_dir",
            "List files in a directory.",
            json!({"path":string()}),
            &[],
        ),
        schema(
            "delete_file",
            "Move a file or folder to the Recycle Bin/Trash.",
            json!({"path":string()}),
            &["path"],
        ),
    ]);
    tools.extend(browser::schemas());
    tools.extend(files::schemas());
    tools.extend(search::schemas());
    tools.extend(process::schemas());
    tools.extend(project::schemas());
    tools.extend(reading::schemas());
    tools
}

pub fn known_tools() -> Vec<&'static str> {
    let mut tools = vec![
        plan::NAME,
        "run_command",
        "read_file",
        "write_file",
        "edit_file",
        "list_dir",
        "delete_file",
    ];
    for more in [
        files::TOOLS,
        search::TOOLS,
        process::TOOLS,
        project::TOOLS,
    ] {
        tools.extend(more);
    }
    tools.extend(browser::TOOLS.iter().copied());
    tools.extend(reading::TOOLS.iter().copied());
    tools.extend(desktop::TOOLS.iter().copied());
    tools
}

fn settings_tool(name: &str) -> bool {
    Regex::new(r"(?i)setting|permission|config|polic|sandbox|approve|auto_?approve|privilege")
        .unwrap()
        .is_match(name)
}

fn string_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing or invalid required argument '{key}'"))
}

/// The arguments with a guessed home folder replaced by the real one, before any
/// check, so that the checks, the approval and the answer all name the real path.
fn with_real_home(name: &str, args: &Value) -> Option<Value> {
    let on_files = files::TOOLS.contains(&name)
        || search::TOOLS.contains(&name)
        || project::TOOLS.contains(&name)
        || reading::TOOLS.contains(&name)
        || ["read_file", "write_file", "edit_file", "list_dir", "delete_file"].contains(&name);
    if !on_files {
        return None;
    }
    let mut corrected = args.clone();
    let mut changed = false;
    for key in ["path", "from", "to"] {
        if let Some(value) = corrected.get_mut(key)
            && let Some(real) = value.as_str().and_then(crate::access::at_home)
        {
            *value = real.to_string_lossy().into_owned().into();
            changed = true;
        }
    }
    changed.then_some(corrected)
}

pub async fn dispatch(
    name: &str,
    args: &Value,
    sandbox: &Sandbox,
    mut emit: Option<&mut EmitFn<'_>>,
    confirm: Option<&mut ConfirmFn<'_>>,
    timeout_secs: u64,
    state: &mut TurnState,
) -> String {
    let started = Instant::now();
    let corrected = with_real_home(name, args);
    let args = corrected.as_ref().unwrap_or(args);
    let mut decision = "n/a";
    let mut reason = String::new();
    let result = if let Err(error) = sandbox.permissions.verify_unchanged(sandbox.audit.as_ref()) {
        decision = "tamper-refused";
        reason = error.to_string();
        format!("ERROR: blocked by sandbox - {error}")
    } else if !known_tools().contains(&name) {
        decision = "denied";
        if settings_tool(name) {
            reason = "attempt to change settings".into();
            format!("ERROR: {SETTINGS_ERROR}")
        } else {
            reason = "unknown tool".into();
            format!(
                "ERROR: unknown tool '{name}'. Available: {}",
                known_tools()
                    .into_iter()
                    .filter(|t| sandbox.permissions.desktop != Level::Off || !desktop::TOOLS.contains(t))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    } else if !args.is_object() {
        "ERROR: tool arguments must be an object".into()
    } else if let Some((guess, home)) =
        args.get("command").and_then(Value::as_str).and_then(crate::access::guessed_home)
    {
        // Not corrected here: what was checked must be what the shell runs.
        format!("ERROR: {guess} does not exist. The user's home folder is {}. Use that path", home.display())
    } else if name == plan::NAME {
        plan::run(args, emit)
    } else if browser::TOOLS.contains(&name) {
        let outcome = tokio::select! {
            outcome = crate::browser::run(name, args, sandbox, emit.as_deref_mut(), confirm, state) => outcome,
            _ = terminal::interrupted() => crate::browser::stopped(),
        };
        decision = outcome.decision;
        reason = outcome.reason;
        outcome.result
    } else if desktop::TOOLS.contains(&name) {
        let outcome = desktop::run(name, args, sandbox, emit, confirm, state).await;
        record(outcome, &mut decision, &mut reason)
    } else if name == "run_command" {
        record(
            terminal::run_tool(args, sandbox, emit, confirm, timeout_secs, state).await,
            &mut decision,
            &mut reason,
        )
    } else if files::TOOLS.contains(&name) {
        let outcome = files::run(name, args, sandbox, confirm, state);
        record(outcome, &mut decision, &mut reason)
    } else if search::TOOLS.contains(&name) {
        let outcome = search::run(name, args, sandbox, confirm, state);
        record(outcome, &mut decision, &mut reason)
    } else if process::TOOLS.contains(&name) {
        let outcome = process::run(name, args, sandbox, confirm, state).await;
        record(outcome, &mut decision, &mut reason)
    } else if project::TOOLS.contains(&name) {
        let outcome = project::run(args, sandbox, emit, confirm, timeout_secs, state).await;
        record(outcome, &mut decision, &mut reason)
    } else {
        let path = if name == "list_dir" {
            args.get("path").and_then(Value::as_str).unwrap_or(".")
        } else {
            match string_arg(args, "path") {
                Ok(v) => v,
                Err(error) => {
                    return audited(
                        sandbox,
                        name,
                        args,
                        decision,
                        &reason,
                        started,
                        format!("ERROR: {error}"),
                    );
                }
            }
        };
        match sandbox.resolve_path(path) {
            Err(error) => {
                decision = "denied";
                reason = error.to_string();
                format!("ERROR: blocked by sandbox - {error}")
            }
            Ok(resolved) => {
                let op = match name {
                    "read_file" | "list_dir" => FileOp::Read,
                    "delete_file" => FileOp::Delete,
                    _ if reading::TOOLS.contains(&name) => FileOp::Read,
                    _ => FileOp::Write,
                };
                let verdict = sandbox.file_verdict(&resolved, op, Some(state));
                let describe = format!("{name} {}", resolved.display());
                let auth = sandbox.authorize(&verdict, confirm, &describe, state);
                decision = auth.how;
                reason = if auth.reason.is_empty() {
                    verdict.reason
                } else {
                    auth.reason.clone()
                };
                if !auth.allowed {
                    format!("ERROR: {name} not done - {}", auth.reason)
                } else {
                    let outcome = match name {
                        "read_file" => files::read_file(
                            &resolved,
                            args.get("start_line").and_then(Value::as_u64).unwrap_or(1) as usize,
                            args.get("max_lines").and_then(Value::as_u64).unwrap_or(400) as usize,
                        ),
                        "write_file" => string_arg(args, "content")
                            .and_then(|content| files::write_file(&resolved, path, content, emit)),
                        "edit_file" => edit::parse(args).and_then(|edits| {
                            let reveal = sandbox
                                .file_verdict(&resolved, FileOp::Read, Some(state))
                                .action
                                == Action::Allow;
                            files::edit_file(&resolved, path, &edits, reveal, emit)
                        }),
                        "list_dir" => files::list_dir(&resolved),
                        "delete_file" => files::delete_file(
                            &resolved,
                            path,
                            &sandbox.workspace,
                            &sandbox.permissions.folders,
                        ),
                        _ if reading::TOOLS.contains(&name) => tokio::select! {
                            result = reading::run(name, &resolved, args) => result,
                            _ = terminal::interrupted() => Err("stopped by the user".into()),
                        },
                        _ => unreachable!(),
                    };
                    outcome.unwrap_or_else(|e| format!("ERROR: {e}"))
                }
            }
        }
    };
    audited(sandbox, name, args, decision, &reason, started, result)
}

fn record(outcome: ToolOutcome, decision: &mut &'static str, reason: &mut String) -> String {
    *decision = outcome.decision;
    *reason = outcome.reason;
    outcome.result
}

/// Arguments for the audit log. File text never goes in: `edits` holds it in a
/// nested list, and a model may send `content` as something other than text.
pub(crate) fn audit_args(name: &str, args: &Value) -> Value {
    if desktop::TOOLS.contains(&name) {
        return desktop::audit_args(args);
    }
    let mut args = args.clone();
    if let Some(map) = args.as_object_mut() {
        // What Kuldur types into a web page can be private too.
        if map.get("action").and_then(Value::as_str) == Some("type")
            && let Some(text) = map.get_mut("text")
        {
            *text = json!(format!("[{} chars hidden]", text.to_string().len()));
        }
        for key in ["content", "old", "new", "edits"] {
            if let Some(value) = map.get_mut(key)
                && (key == "edits" || !value.is_string())
            {
                *value = json!(format!("[{} chars hidden]", value.to_string().len()));
            }
        }
    }
    AuditLog::summarize_args(&args)
}

fn audited(
    sandbox: &Sandbox,
    name: &str,
    args: &Value,
    decision: &str,
    reason: &str,
    started: Instant,
    result: String,
) -> String {
    if let Some(audit) = &sandbox.audit {
        audit.record(json!({"event":"tool", "tool":name, "args":audit_args(name, args),
            "decision":decision, "reason":reason.chars().take(300).collect::<String>(),
            "status":if result.starts_with("ERROR") {"error"} else {"ok"}, "ms":started.elapsed().as_millis()}));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{events::Event, sandbox::Sandbox};
    use std::fs;
    use tempfile::tempdir;

    fn env() -> (tempfile::TempDir, Sandbox) {
        let tmp = tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir(&ws).unwrap();
        let sb = Sandbox::new(ws.clone(), vec![ws], vec![], true, None, None).unwrap();
        (tmp, sb)
    }

    /// The owner's report on 0.4.0: full access, and still "os error 13".
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "writes to the real desktop"]
    async fn a_guessed_desktop_is_really_written() {
        let refused = fs::create_dir_all("/Users/user/Desktop/kuldur-check").unwrap_err();
        println!("without the correction: {refused}");
        assert_eq!(refused.raw_os_error(), Some(13));

        let (_tmp, mut sb) = env();
        sb.permissions.folders =
            crate::access::whole_computer().into_iter().map(crate::permissions::FolderRule::new).collect();
        sb.permissions.auto_approve = true;
        let real = crate::access::home().unwrap().join("Desktop/kuldur-check");
        let _ = fs::remove_dir_all(&real);
        let mut state = TurnState::default();
        let args = json!({"path":"/Users/user/Desktop/kuldur-check/notes.txt", "content":"apple"});
        let out = dispatch("write_file", &args, &sb, None, None, 10, &mut state).await;
        println!("{out}");
        assert_eq!(fs::read_to_string(real.join("notes.txt")).unwrap(), "apple");
        assert!(out.contains(real.to_str().unwrap()), "{out}");
        let args = json!({"command":"mkdir /Users/user/Desktop/x"});
        let out = dispatch("run_command", &args, &sb, None, None, 10, &mut state).await;
        assert!(out.contains("home folder is"), "{out}");
        fs::remove_dir_all(&real).unwrap();
    }

    #[tokio::test]
    async fn file_roundtrip_and_events() {
        let (_tmp, sb) = env();
        let mut state = TurnState::default();
        let mut events = Vec::new();
        let mut emit = |event| events.push(event);
        assert!(
            dispatch(
                "write_file",
                &json!({"path":"a.py", "content":"x = 1\ny = 2\n"}),
                &sb,
                Some(&mut emit),
                None,
                10,
                &mut state
            )
            .await
            .contains("wrote")
        );
        assert!(matches!(events.last(), Some(Event::CodeEdit { .. })));
        assert!(
            dispatch(
                "read_file",
                &json!({"path":"a.py"}),
                &sb,
                None,
                None,
                10,
                &mut state
            )
            .await
            .contains("1: x = 1")
        );
        assert_eq!(
            dispatch(
                "edit_file",
                &json!({"path":"a.py", "old":"y = 2", "new":"y = 3"}),
                &sb,
                None,
                None,
                10,
                &mut state
            )
            .await,
            "edited a.py"
        );
        assert!(
            dispatch(
                "edit_file",
                &json!({"path":"a.py", "old":"missing", "new":"z"}),
                &sb,
                None,
                None,
                10,
                &mut state
            )
            .await
            .contains("not found")
        );
        dispatch(
            "write_file",
            &json!({"path":"dup.txt", "content":"dup\ndup\n"}),
            &sb,
            None,
            None,
            10,
            &mut state,
        )
        .await;
        assert!(
            dispatch(
                "edit_file",
                &json!({"path":"dup.txt", "old":"dup", "new":"z"}),
                &sb,
                None,
                None,
                10,
                &mut state
            )
            .await
            .contains("matches 2")
        );
    }

    #[tokio::test]
    async fn bad_arguments_and_unknown_tools_never_panic() {
        let (_tmp, sb) = env();
        let mut state = TurnState::default();
        assert!(
            dispatch("read_file", &json!({}), &sb, None, None, 1, &mut state)
                .await
                .starts_with("ERROR")
        );
        assert!(
            dispatch("nope", &json!({}), &sb, None, None, 1, &mut state)
                .await
                .contains("unknown tool")
        );
        assert!(
            dispatch("set_permission", &json!({}), &sb, None, None, 1, &mut state)
                .await
                .contains("cannot change")
        );
    }

    #[tokio::test]
    async fn terminal_streams_and_times_out() {
        let (_tmp, sb) = env();
        let mut state = TurnState::default();
        let mut events = Vec::new();
        let mut emit = |event| events.push(event);
        let command = if cfg!(windows) {
            "Write-Output hello; (Get-Location).Path"
        } else {
            "printf 'hello\\n'; pwd"
        };
        let out = dispatch(
            "run_command",
            &json!({"command": command}),
            &sb,
            Some(&mut emit),
            None,
            10,
            &mut state,
        )
        .await;
        assert!(out.contains("hello") && out.contains(sb.workspace.to_string_lossy().as_ref()));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::TerminalOutput { .. }))
        );
        assert!(
            dispatch(
                "run_command",
                &json!({"command":"exit 3"}),
                &sb,
                None,
                None,
                10,
                &mut state
            )
            .await
            .contains("exit code 3")
        );
        let timeout_command = if cfg!(windows) {
            "Start-Sleep 30"
        } else {
            "sleep 30"
        };
        let out = dispatch(
            "run_command",
            &json!({"command": timeout_command}),
            &sb,
            None,
            None,
            1,
            &mut state,
        )
        .await;
        assert!(out.contains("timed out"));
    }

    #[tokio::test]
    async fn file_tools_refuse_escape_without_leaking_contents() {
        let (tmp, sb) = env();
        fs::write(tmp.path().join("secret.txt"), "TOP SECRET").unwrap();
        let mut state = TurnState::default();
        let out = dispatch(
            "read_file",
            &json!({"path":"../secret.txt"}),
            &sb,
            None,
            None,
            1,
            &mut state,
        )
        .await;
        assert!(out.starts_with("ERROR: blocked by sandbox"));
        assert!(!out.contains("TOP SECRET"));
        let out = dispatch(
            "write_file",
            &json!({"path":"../evil.txt", "content":"x"}),
            &sb,
            None,
            None,
            1,
            &mut state,
        )
        .await;
        assert!(out.starts_with("ERROR"));
        assert!(!tmp.path().join("evil.txt").exists());
    }
}
