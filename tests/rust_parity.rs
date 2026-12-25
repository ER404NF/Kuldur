use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use kuldur::{
    permissions::{AuditLog, FileOp, Level, Permissions, TurnState},
    sandbox::{Action, Sandbox},
    tools::dispatch,
};
use serde_json::{Value, json};
use tempfile::TempDir;

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    permissions_file: PathBuf,
    sandbox: Sandbox,
}

fn quoted(path: &Path) -> String {
    serde_json::to_string(&path.to_string_lossy()).unwrap()
}

fn fixture(auto: bool, areas: &str) -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    for name in [
        "config",
        "backend",
        "logs",
        "workspace",
        "workspace2",
        "desk",
        "src",
    ] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    fs::write(root.join("secret.txt"), "secret").unwrap();
    let permissions_file = root.join("config/permissions.yaml");
    let text = format!(
        "auto_approve: {auto}\nareas: {{{areas}}}\nfolders:\n  - {{path: {}, read: allow, write: allow, delete: ask}}\n  - {{path: {}, read: allow, write: ask, delete: off}}\n",
        quoted(&root.join("workspace")),
        quoted(&root.join("desk"))
    );
    fs::write(&permissions_file, text).unwrap();
    let permissions =
        Permissions::load(&permissions_file, &root, &root.join("workspace"), &[]).unwrap();
    let sandbox = Sandbox::new(
        root.join("workspace"),
        vec![],
        vec!["curl".into()],
        true,
        Some(permissions),
        Some(AuditLog::new(root.join("logs"))),
    )
    .unwrap();
    Fixture {
        _temp: temp,
        root,
        permissions_file,
        sandbox,
    }
}

fn audit_entries(root: &Path) -> Vec<Value> {
    let mut entries = Vec::new();
    for file in fs::read_dir(root.join("logs"))
        .unwrap()
        .filter_map(Result::ok)
    {
        if file.path().extension().and_then(|e| e.to_str()) == Some("jsonl") {
            entries.extend(
                fs::read_to_string(file.path())
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap()),
            );
        }
    }
    entries
}

#[test]
fn file_path_boundary_matrix() {
    let f = fixture(false, "terminal: allow, git: allow");
    assert!(f.sandbox.resolve_path("a/b.txt").is_ok());
    assert!(f.sandbox.resolve_path(".").is_ok());
    for bad in [
        r"..\secret.txt",
        "../secret.txt",
        "a/../../secret.txt",
        "",
        "   ",
        r"\\server\share\x",
        "//server/share/x",
        r"\\?\C:\Windows",
        "C:foo",
        "file.txt:hidden",
        "x\0y",
    ] {
        assert!(
            f.sandbox.resolve_path(bad).is_err(),
            "unexpectedly allowed {bad:?}"
        );
    }
    assert!(
        f.sandbox
            .resolve_path(f.root.join("secret.txt").to_str().unwrap())
            .is_err()
    );
    assert!(
        f.sandbox
            .resolve_path(f.root.join("workspace2/x.txt").to_str().unwrap())
            .is_err()
    );
    #[cfg(windows)]
    assert!(
        f.sandbox.is_path_allowed(
            &f.root
                .join("WORKSPACE/X.TXT")
                .to_string_lossy()
                .to_uppercase()
        )
    );
}

#[test]
fn junction_escape_is_blocked() {
    let f = fixture(false, "terminal: allow, git: allow");
    let link = f.root.join("workspace").join("link");
    let status = Command::new("cmd")
        .args([
            "/c",
            "mklink",
            "/J",
            &link.to_string_lossy(),
            &f.root.to_string_lossy(),
        ])
        .output()
        .unwrap();
    if status.status.success() {
        assert!(f.sandbox.resolve_path("link/secret.txt").is_err());
    }
}

#[test]
fn command_classification_matrix() {
    let f = fixture(false, "terminal: allow, git: allow");
    for command in [
        "python hello.py",
        "dir",
        "git status",
        "echo hi",
        "pytest -q",
        "Get-Content notes.txt",
        "python -m unittest",
    ] {
        assert_eq!(
            f.sandbox.check_command(command, None).action,
            Action::Allow,
            "{command}"
        );
    }
    for command in [
        "curl http://x",
        "Invoke-WebRequest http://x",
        "iwr http://x",
        "git push origin main",
        "shutdown /s",
        "Stop-Process -Name chrome",
        "powershell -enc AAAA",
        "pip install foo",
        "sudo ls",
        "git reset --hard HEAD~1",
        "git commit --amend && git push -f",
        "python -c \"import shutil; shutil.rmtree('x')\"",
    ] {
        assert_eq!(
            f.sandbox.check_command(command, None).action,
            Action::Confirm,
            "{command}"
        );
    }
    for command in [
        "del x.txt",
        "rm -rf .",
        "Remove-Item -Recurse .",
        "ri foo",
        "rd /s foo",
        "erase a",
        "echo hi; del x",
        "echo hi && rm x",
        "RM -r foo",
        "rmdir /s foo",
        "unlink a",
        "shred -u a",
    ] {
        let verdict = f.sandbox.check_command(command, None);
        assert_eq!(verdict.action, Action::Deny, "{command}");
        assert!(verdict.reason.contains("delete_file"));
    }
    for command in [
        "python rm.py",
        "type del.txt",
        "echo norm",
        "dir ri.txt",
        "python term.py",
        "echo formatted",
    ] {
        assert_eq!(
            f.sandbox.check_command(command, None).action,
            Action::Allow,
            "{command}"
        );
    }
    // Keys are refused outright, because full access and auto-approve exist.
    assert_eq!(f.sandbox.check_command("cat ~/.ssh/id_rsa", None).action, Action::Deny);
    for command in [
        r"type C:\Windows\win.ini",
        r"Get-Content D:\Other\file.txt",
        r"dir ..\..",
        r"type %USERPROFILE%\x",
        "echo $env:APPDATA",
        r"dir \\server\share",
    ] {
        assert_eq!(
            f.sandbox.check_command(command, None).action,
            Action::Confirm,
            "{command}"
        );
    }
    for command in [
        "format c: /q",
        "Format-Volume -DriveLetter C",
        "diskpart",
        "bcdedit /set x",
        "  ",
    ] {
        assert_eq!(
            f.sandbox.check_command(command, None).action,
            Action::Deny,
            "{command}"
        );
    }
}

#[test]
fn protected_code_and_settings_matrix() {
    let f = fixture(false, "terminal: allow, git: allow");
    for path in [
        "config/permissions.yaml",
        "backend/evil.py",
        "logs/audit-x.jsonl",
        "src/main.rs",
        "Cargo.toml",
        "Cargo.lock",
    ] {
        assert!(
            f.sandbox
                .resolve_path(f.root.join(path).to_str().unwrap())
                .unwrap_err()
                .to_string()
                .contains("cannot change"),
            "{path}"
        );
    }
    for command in [
        "type config\\permissions.yaml",
        "echo auto_approve: true > permissions.yaml",
        "python -c \"open('config.yaml','w')\"",
        "cat .env",
        "Get-Content ../config/permissions.yaml",
        "type ../src/main.rs",
        "type Cargo.toml",
    ] {
        assert_eq!(
            f.sandbox.check_command(command, None).action,
            Action::Deny,
            "{command}"
        );
    }
    assert_eq!(
        f.sandbox
            .check_command("python -c \"import os; print(os.environ.get('A'))\"", None)
            .action,
        Action::Allow
    );
}

#[test]
fn folder_levels_and_area_controls() {
    let f = fixture(false, "terminal: allow, git: allow");
    let workspace = f.sandbox.resolve_path("a.txt").unwrap();
    let desk = f
        .sandbox
        .resolve_path(f.root.join("desk/b.txt").to_str().unwrap())
        .unwrap();
    assert_eq!(
        f.sandbox
            .file_verdict(&workspace, FileOp::Write, None)
            .action,
        Action::Allow
    );
    assert_eq!(
        f.sandbox
            .file_verdict(&workspace, FileOp::Delete, None)
            .action,
        Action::Confirm
    );
    assert_eq!(
        f.sandbox.file_verdict(&desk, FileOp::Read, None).action,
        Action::Allow
    );
    assert_eq!(
        f.sandbox.file_verdict(&desk, FileOp::Write, None).action,
        Action::Confirm
    );
    assert_eq!(
        f.sandbox.file_verdict(&desk, FileOp::Delete, None).action,
        Action::Deny
    );

    let off = fixture(false, "terminal: off, git: allow");
    assert_eq!(
        off.sandbox.check_command("echo hi", None).action,
        Action::Deny
    );
    let ask = fixture(false, "terminal: ask, git: allow");
    assert_eq!(
        ask.sandbox.check_command("echo hi", None).action,
        Action::Confirm
    );
    for (level, command, action) in [
        ("off", "git status", Action::Deny),
        ("ask", "git status", Action::Confirm),
        ("allow", "git status", Action::Allow),
        ("allow", "git commit -m x", Action::Allow),
        ("allow", "git push origin main", Action::Confirm),
        ("allow", "git push --force", Action::Confirm),
        ("allow", "git reset --hard", Action::Confirm),
        ("allow", "git clean -fd", Action::Confirm),
    ] {
        let case = fixture(false, &format!("terminal: allow, git: {level}"));
        assert_eq!(
            case.sandbox.check_command(command, None).action,
            action,
            "{level}: {command}"
        );
    }
}

#[test]
fn taint_auto_approve_and_decline_precedence() {
    let mut f = fixture(true, "terminal: allow, git: allow");
    let desk = f
        .sandbox
        .resolve_path(f.root.join("desk/a.txt").to_str().unwrap())
        .unwrap();
    let mut state = TurnState::default();
    let auth = f.sandbox.authorize(
        &f.sandbox.file_verdict(&desk, FileOp::Write, Some(&state)),
        None,
        "write",
        &mut state,
    );
    assert!(auth.allowed && auth.how == "auto-approved");

    let tainted = TurnState {
        tainted: true,
        declined: false, ..Default::default() };
    assert_eq!(
        f.sandbox.check_command("dir", Some(&tainted)).action,
        Action::Allow
    );
    assert_eq!(
        f.sandbox.check_command("git status", Some(&tainted)).action,
        Action::Allow
    );
    let command = f.sandbox.check_command("python script.py", Some(&tainted));
    assert_eq!(command.action, Action::Confirm);
    assert!(command.human);
    let write = f.sandbox.file_verdict(
        &f.sandbox.resolve_path("x").unwrap(),
        FileOp::Write,
        Some(&tainted),
    );
    assert!(write.human);

    f.sandbox.permissions.auto_approve = true;
    let mut declined = TurnState {
        declined: true,
        tainted: false, ..Default::default() };
    let auth = f.sandbox.authorize(
        &f.sandbox.check_command("curl http://x", Some(&declined)),
        None,
        "curl",
        &mut declined,
    );
    assert_eq!(auth.how, "blocked-after-decline");
}

#[tokio::test]
async fn dispatcher_fails_closed_and_audits_without_contents() {
    let f = fixture(false, "terminal: allow, git: allow");
    let mut state = TurnState::default();
    assert!(
        dispatch(
            "write_file",
            &json!({"path":"a.txt", "content":"TOP-SECRET-BODY"}),
            &f.sandbox,
            None,
            None,
            5,
            &mut state
        )
        .await
        .starts_with("wrote")
    );
    assert!(
        dispatch(
            "read_file",
            &json!({"path":"..\\..\\x"}),
            &f.sandbox,
            None,
            None,
            5,
            &mut state
        )
        .await
        .starts_with("ERROR")
    );
    assert!(
        dispatch(
            "run_command",
            &json!({"command":"rm a.txt"}),
            &f.sandbox,
            None,
            None,
            5,
            &mut state
        )
        .await
        .starts_with("ERROR")
    );
    assert!(
        dispatch(
            "set_permission",
            &json!({"x":1}),
            &f.sandbox,
            None,
            None,
            5,
            &mut state
        )
        .await
        .contains("cannot change")
    );
    let mut no = |_: &str, _: &str, _: bool| false;
    assert!(
        dispatch(
            "run_command",
            &json!({"command":"curl http://x"}),
            &f.sandbox,
            None,
            Some(&mut no),
            5,
            &mut state
        )
        .await
        .contains("declined")
    );
    let entries: Vec<_> = audit_entries(&f.root)
        .into_iter()
        .filter(|e| e["event"] == "tool")
        .collect();
    assert_eq!(entries.len(), 5);
    assert_eq!(
        entries
            .iter()
            .map(|e| e["decision"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["allowed", "denied", "denied", "denied", "declined"]
    );
    let encoded = serde_json::to_string(&entries).unwrap();
    assert!(!encoded.contains("TOP-SECRET-BODY"));
    assert_eq!(entries[0]["args"]["content"]["len"], 15);
}

#[tokio::test]
async fn tampering_is_restored_and_call_refused() {
    let f = fixture(false, "terminal: allow, git: allow");
    let original = fs::read(&f.permissions_file).unwrap();
    fs::write(&f.permissions_file, "auto_approve: true\n").unwrap();
    let mut state = TurnState::default();
    let output = dispatch(
        "list_dir",
        &json!({"path":"."}),
        &f.sandbox,
        None,
        None,
        5,
        &mut state,
    )
    .await;
    assert!(output.contains("modified while running"));
    assert_eq!(fs::read(&f.permissions_file).unwrap(), original);
    assert!(
        audit_entries(&f.root)
            .iter()
            .any(|e| e["event"] == "tamper" && e["restored"] == true)
    );
}

#[tokio::test]
async fn delete_decline_missing_root_and_real_trash() {
    let mut f = fixture(false, "terminal: allow, git: allow");
    fs::write(f.root.join("workspace/keep.txt"), "x").unwrap();
    let mut state = TurnState::default();
    let mut no = |_: &str, _: &str, _: bool| false;
    assert!(
        dispatch(
            "delete_file",
            &json!({"path":"keep.txt"}),
            &f.sandbox,
            None,
            Some(&mut no),
            5,
            &mut state
        )
        .await
        .contains("declined")
    );
    assert!(f.root.join("workspace/keep.txt").exists());

    f.sandbox.permissions.auto_approve = true;
    let mut state = TurnState::default();
    assert!(
        dispatch(
            "delete_file",
            &json!({"path":"."}),
            &f.sandbox,
            None,
            None,
            5,
            &mut state
        )
        .await
        .contains("whole configured folder")
    );
    assert!(
        dispatch(
            "delete_file",
            &json!({"path":"missing.txt"}),
            &f.sandbox,
            None,
            None,
            5,
            &mut state
        )
        .await
        .contains("does not exist")
    );
    fs::write(f.root.join("workspace/trash-me.txt"), "x").unwrap();
    assert!(
        dispatch(
            "delete_file",
            &json!({"path":"trash-me.txt"}),
            &f.sandbox,
            None,
            None,
            5,
            &mut state
        )
        .await
        .contains("Recycle Bin")
    );
    assert!(!f.root.join("workspace/trash-me.txt").exists());
}

#[test]
fn yaml_false_is_off_and_true_is_rejected() {
    let f = fixture(false, "terminal: allow, git: allow");
    assert_eq!(
        f.sandbox
            .permissions
            .folder_for(&f.root.join("desk/x"))
            .unwrap()
            .delete,
        Level::Off
    );
    fs::write(
        &f.permissions_file,
        "folders:\n  - {path: x, write: true}\n",
    )
    .unwrap();
    assert!(
        Permissions::load(&f.permissions_file, &f.root, &f.root.join("workspace"), &[])
            .unwrap_err()
            .to_string()
            .contains("ambiguous")
    );
}
