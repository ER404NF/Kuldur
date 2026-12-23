//! The tools a coding task needs, driven through `dispatch` the way the agent
//! loop drives them. Needs Python on the PATH; the Node project is skipped when
//! Node is missing.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use kuldur::{
    permissions::{AuditLog, Level, Permissions, TurnState},
    sandbox::{ConfirmFn, Sandbox},
    tools::{dispatch, known_tools, tool_schemas},
};
use serde_json::{Value, json};
use tempfile::TempDir;

const PYTHON: &str = if cfg!(windows) { "python" } else { "python3" };

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    sandbox: Sandbox,
}

/// A Kuldur folder with a workspace, an `ask` folder, and inside the workspace a
/// folder the agent may not read.
fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(temp.path()).unwrap().join("kuldur");
    for name in ["config", "logs", "src", "workspace/private", "desk"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    fs::write(root.join("src/main.rs"), "KULDUR SOURCE").unwrap();
    fs::write(root.join("workspace/private/key.txt"), "SECRET needle").unwrap();
    let quoted = |path: &str| serde_json::to_string(&root.join(path).to_string_lossy()).unwrap();
    let file = root.join("config/permissions.yaml");
    fs::write(
        &file,
        format!(
            "areas: {{terminal: allow, git: allow}}\nfolders:\n  - {{path: {}, read: allow, write: allow, delete: ask}}\n  - {{path: {}, read: off, write: off, delete: off}}\n  - {{path: {}, read: allow, write: ask, delete: off}}\n",
            quoted("workspace"),
            quoted("workspace/private"),
            quoted("desk"),
        ),
    )
    .unwrap();
    let workspace = root.join("workspace");
    let permissions = Permissions::load(&file, &root, &workspace, &[]).unwrap();
    let audit = AuditLog::new(root.join("logs"));
    let sandbox =
        Sandbox::new(workspace, vec![], vec![], true, Some(permissions), Some(audit)).unwrap();
    Fixture {
        _temp: temp,
        root,
        sandbox,
    }
}

impl Fixture {
    async fn call(&self, name: &str, args: Value) -> String {
        self.call_in(name, args, None, &mut TurnState::default()).await
    }

    async fn call_in(
        &self,
        name: &str,
        args: Value,
        confirm: Option<&mut ConfirmFn<'_>>,
        state: &mut TurnState,
    ) -> String {
        dispatch(name, &args, &self.sandbox, None, confirm, 60, state).await
    }

    fn workspace(&self, path: &str) -> PathBuf {
        self.root.join("workspace").join(path)
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.workspace(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn audit(&self) -> Vec<Value> {
        fs::read_dir(self.root.join("logs"))
            .unwrap()
            .flat_map(|f| {
                let text = fs::read_to_string(f.unwrap().path()).unwrap();
                text.lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect::<Vec<Value>>()
            })
            .collect()
    }
}

fn link_folder(link: &Path, target: &Path) {
    #[cfg(windows)]
    let made = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        // mklink reads a forward slash as an option.
        .args([link, target].map(|p| p.to_string_lossy().replace('/', "\\")))
        .output()
        .is_ok_and(|o| o.status.success());
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, link).is_ok();
    assert!(made, "could not create a test link");
}

#[test]
fn every_tool_has_one_schema() {
    let mut names: Vec<String> = tool_schemas()
        .iter()
        .map(|s| s["function"]["name"].as_str().unwrap().to_string())
        .collect();
    let mut known: Vec<String> = known_tools().iter().map(|n| n.to_string()).collect();
    // Offered only when the owner has turned desktop control on.
    names.extend(kuldur::tools::desktop::TOOLS.iter().map(|n| n.to_string()));
    println!("tool schemas: {} characters", json!(tool_schemas()).to_string().len());
    names.sort();
    known.sort();
    assert_eq!(names, known);
}

#[tokio::test]
async fn folders_are_created_moved_and_copied() {
    let f = fixture();
    assert_eq!(f.call("create_folder", json!({"path":"app/src"})).await, "created folder app/src");
    assert!(f.call("create_folder", json!({"path":"app"})).await.contains("already exists"));
    f.write("app/src/a.txt", "one");
    let out = f.call("copy_file", json!({"from":"app/src/a.txt", "to":"app/new/b.txt"})).await;
    assert_eq!(out, "copied app/src/a.txt to app/new/b.txt");
    let out = f.call("move_file", json!({"from":"app/new/b.txt", "to":"app/c.txt"})).await;
    assert_eq!(out, "moved app/new/b.txt to app/c.txt");
    assert!(!f.workspace("app/new/b.txt").exists());
    // An existing folder as the destination means "into it".
    f.call("move_file", json!({"from":"app/c.txt", "to":"app/src"})).await;
    assert_eq!(fs::read_to_string(f.workspace("app/src/c.txt")).unwrap(), "one");
    let out = f.call("copy_file", json!({"from":"app", "to":"app2"})).await;
    assert!(out.contains("(2 files)"), "{out}");
    assert!(f.workspace("app2/src/c.txt").exists());

    f.write("other.txt", "keep");
    for args in [
        json!({"from":"app/src/a.txt", "to":"other.txt"}),
        json!({"from":"app", "to":"app/inner"}),
        json!({"from":"missing", "to":"x"}),
        json!({"from":"app"}),
    ] {
        for tool in ["move_file", "copy_file"] {
            let out = f.call(tool, args.clone()).await;
            assert!(out.starts_with("ERROR"), "{tool} {args}: {out}");
        }
    }
    assert_eq!(fs::read_to_string(f.workspace("other.txt")).unwrap(), "keep");
}

#[tokio::test]
async fn moves_and_copies_cannot_leave_or_raid_protected_places() {
    let f = fixture();
    f.write("a.txt", "x");
    let source = f.root.join("src/main.rs").to_string_lossy().into_owned();
    link_folder(&f.workspace("link"), &f.root);
    for tool in ["move_file", "copy_file"] {
        for args in [
            json!({"from":"a.txt", "to":"../a.txt"}),
            json!({"from":"../src/main.rs", "to":"stolen.rs"}),
            json!({"from":source, "to":"stolen.rs"}),
            json!({"from":"link/src/main.rs", "to":"stolen.rs"}),
            json!({"from":"a.txt", "to":"link/src/evil.rs"}),
            json!({"from":"a.txt", "to":"link"}),
            json!({"from":"private/key.txt", "to":"key.txt"}),
            json!({"from":"a.txt", "to":"private/a.txt"}),
        ] {
            let mut yes = |_: &str, _: &str, _: bool| true;
            let out = f
                .call_in(tool, args.clone(), Some(&mut yes), &mut TurnState::default())
                .await;
            assert!(out.starts_with("ERROR"), "{tool} {args}: {out}");
        }
    }
    assert!(f.call("create_folder", json!({"path":"../evil"})).await.starts_with("ERROR"));
    assert!(f.call("create_folder", json!({"path":"link/src/evil"})).await.starts_with("ERROR"));
    assert!(f.workspace("a.txt").exists() && !f.root.join("src/evil.rs").exists());
    assert!(!f.workspace("stolen.rs").exists() && !f.workspace("key.txt").exists());

    // A copied tree leaves out links and files under a stricter rule.
    f.write("tree/a.txt", "x");
    link_folder(&f.workspace("tree/link"), &f.root);
    let out = f.call("copy_file", json!({"from":"tree", "to":"tree2"})).await;
    assert!(out.contains("(1 files)") && out.contains("skipped 1"), "{out}");
    assert!(!f.workspace("tree2/link").exists());
    let desk = f.root.join("desk/all").to_string_lossy().into_owned();
    let mut yes = |_: &str, _: &str, _: bool| true;
    let out = f
        .call_in("move_file", json!({"from":".", "to":desk}), Some(&mut yes), &mut TurnState::default())
        .await;
    assert!(out.contains("own permissions"), "{out}");
}

#[tokio::test]
async fn moves_follow_folder_levels_decline_and_taint() {
    let f = fixture();
    f.write("a.txt", "x");
    let desk = f.root.join("desk/a.txt").to_string_lossy().into_owned();
    // Writing on the desk asks; with nobody to ask it fails closed.
    let out = f.call("copy_file", json!({"from":"a.txt", "to":desk})).await;
    assert!(out.contains("no confirmation channel"), "{out}");
    let mut state = TurnState::default();
    let mut no = |_: &str, _: &str, _: bool| false;
    let out = f
        .call_in("move_file", json!({"from":"a.txt", "to":desk}), Some(&mut no), &mut state)
        .await;
    assert!(out.contains("declined") && f.workspace("a.txt").exists());
    // After a no, nothing that needs a yes runs in this turn.
    let mut yes = |_: &str, _: &str, _: bool| true;
    let out = f
        .call_in("copy_file", json!({"from":"a.txt", "to":desk}), Some(&mut yes), &mut state)
        .await;
    assert!(out.contains("already declined"), "{out}");
    // Moving away from a folder with delete: off is a removal.
    fs::write(f.root.join("desk/keep.txt"), "x").unwrap();
    let keep = f.root.join("desk/keep.txt").to_string_lossy().into_owned();
    let out = f
        .call_in("move_file", json!({"from":keep, "to":"keep.txt"}), Some(&mut yes), &mut TurnState::default())
        .await;
    assert!(out.contains("delete access is turned off"), "{out}");

    let mut tainted = TurnState {
        tainted: true,
        declined: false, ..Default::default() };
    let mut human = Vec::new();
    for (tool, args) in [
        ("create_folder", json!({"path":"t"})),
        ("copy_file", json!({"from":"a.txt", "to":"b.txt"})),
        ("move_file", json!({"from":"b.txt", "to":"c.txt"})),
    ] {
        let mut ask = |_: &str, _: &str, required: bool| {
            human.push(required);
            true
        };
        let out = f.call_in(tool, args, Some(&mut ask), &mut tainted).await;
        assert!(!out.starts_with("ERROR"), "{out}");
    }
    assert_eq!(human, [true, true, true]);
}

#[tokio::test]
async fn searches_respect_ignores_and_permissions() {
    let f = fixture();
    f.write(".gitignore", "ignored/\n*.log\n");
    f.write("app/main.py", "import os\ndef Needle(x):\n    return needle(x)\n");
    f.write("app/deep/more.py", "# nothing\n");
    f.write("ignored/a.py", "needle");
    f.write("out.log", "needle");
    f.write("node_modules/lib/a.py", "needle");
    f.write(".github/ci.yml", "needle: 1");
    fs::write(f.workspace("app/data.bin"), b"needle\0needle").unwrap();
    link_folder(&f.workspace("link"), &f.root);

    let out = f.call("find_files", json!({"pattern":"*.py"})).await;
    assert!(out.starts_with("app/deep/more.py\napp/main.py\n(not searched: node_modules"), "{out}");
    let out = f.call("find_files", json!({"pattern":"app/*.py"})).await;
    assert!(out.starts_with("app/main.py") && !out.contains("more.py"));
    let out = f.call("find_files", json!({"pattern":"*.txt"})).await;
    assert!(out.starts_with("no files match"), "a file that may not be read was listed: {out}");
    let out = f.call("find_files", json!({"pattern":"*.rs"})).await;
    assert!(out.starts_with("no files match"), "followed a link out: {out}");

    let out = f.call("search_code", json!({"pattern":"needle"})).await;
    assert_eq!(
        out.lines().filter(|l| l.contains("needle") || l.contains("Needle")).count(),
        3,
        "{out}"
    );
    assert!(out.contains("app/main.py:2: def Needle(x):") && out.contains(".github/ci.yml:1:"));
    assert!(!out.contains("SECRET"));
    let out = f.call("search_code", json!({"pattern":"Needle"})).await;
    assert!(out.contains("main.py:2:") && !out.contains("main.py:3:"));
    let out = f.call("search_code", json!({"pattern":"needle(", "files":"*.py"})).await;
    assert!(out.contains("main.py:3:") && out.contains("plain text"), "{out}");
    let out = f.call("search_code", json!({"pattern":"needle", "path":"app/main.py"})).await;
    assert!(out.contains("app/main.py:3:"), "{out}");
    for path in ["..", "link", "private", "../src"] {
        for tool in ["search_code", "find_files"] {
            let out = f.call(tool, json!({"pattern":"e", "path":path})).await;
            assert!(out.starts_with("ERROR"), "{tool} {path}: {out}");
        }
    }

    for n in 0..200 {
        f.write(&format!("many/file{n}.txt"), &"needle and more text\n".repeat(30));
    }
    let out = f.call("search_code", json!({"pattern":"needle", "path":"many"})).await;
    assert!(out.contains("more matches") && out.chars().count() < 6000);
    let out = f.call("find_files", json!({"pattern":"*", "path":"many"})).await;
    assert!(out.contains("50 more") && out.chars().count() < 6000, "{out}");
}

#[tokio::test]
async fn several_edits_are_applied_and_never_logged() {
    let f = fixture();
    f.write("a.py", "x = 1  \r\ny = 2\r\nz = x\r\n");
    let edits = json!([{"old":"x = 1\ny = 2", "new":"x = 10\ny = 20"}, {"old":"z = x", "new":"z = PRIVATE_TEXT"}]);
    let out = f.call("edit_file", json!({"path":"a.py", "edits":edits})).await;
    assert_eq!(out, "edited a.py (2 places)");
    assert_eq!(
        fs::read_to_string(f.workspace("a.py")).unwrap(),
        "x = 10\r\ny = 20\r\nz = PRIVATE_TEXT\r\n"
    );
    let out = f
        .call("edit_file", json!({"path":"a.py", "edits":[{"old":"y = 20", "new":"y = 0"}, {"old":"nope", "new":""}]}))
        .await;
    assert!(out.contains("No edit was saved"), "{out}");
    assert!(fs::read_to_string(f.workspace("a.py")).unwrap().contains("y = 20"));
    let log = serde_json::to_string(&f.audit()).unwrap();
    assert_eq!(f.audit().len(), 2);
    assert!(!log.contains("PRIVATE_TEXT"), "{log}");
}

/// A program that starts a child which keeps touching `beat.txt`.
fn write_heartbeat(f: &Fixture) {
    f.write(
        "beat.py",
        "import sys, time, subprocess\n\
         if len(sys.argv) == 1:\n    \
             print('server ready', flush=True)\n    \
             subprocess.run([sys.executable, 'beat.py', 'child'])\n\
         while True:\n    \
             open('beat.txt', 'a').write('.')\n    \
             time.sleep(0.05)\n",
    );
}

fn beats(f: &Fixture) -> u64 {
    fs::metadata(f.workspace("beat.txt")).map_or(0, |m| m.len())
}

async fn wait_for_beats(f: &Fixture) {
    let limit = Instant::now() + Duration::from_secs(20);
    while beats(f) == 0 {
        assert!(Instant::now() < limit, "the child never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn assert_dead(f: &Fixture) {
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = beats(f);
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(beats(f), before, "a child process is still running");
}

#[tokio::test]
async fn a_timeout_kills_the_whole_tree() {
    let f = fixture();
    write_heartbeat(&f);
    let started = Instant::now();
    let out = f
        .call("run_command", json!({"command":format!("{PYTHON} beat.py"), "timeout":5}))
        .await;
    assert!(out.starts_with("[timed out after 5s") && out.contains("server ready"), "{out}");
    assert!(started.elapsed() < Duration::from_secs(20) && beats(&f) > 0);
    assert_dead(&f).await;
}

fn id_of(started: &str) -> u64 {
    let rest = started.strip_prefix("started process ").expect(started);
    rest.split(['.', ' ']).next().unwrap().parse().unwrap()
}

#[tokio::test]
async fn background_processes_start_report_and_stop() {
    let f = fixture();
    write_heartbeat(&f);
    let command = json!({"command":format!("{PYTHON} beat.py")});
    let out = f.call("start_process", command.clone()).await;
    let id = id_of(&out);
    wait_for_beats(&f).await;
    let read = f.call("read_process", json!({"id":id, "wait":5})).await;
    assert!(out.contains("server ready") || read.contains("server ready"), "{out} {read}");
    let again = f.call("read_process", json!({"id":id})).await;
    assert!(again.contains("running. No new output"), "{again}");
    // The same command is not started twice.
    let twice = f.call("start_process", command).await;
    assert!(twice.contains(&format!("already running as process {id}")), "{twice}");
    let list = f.call("read_process", json!({})).await;
    assert!(list.contains(&format!("{id}: running")), "{list}");
    let out = f.call("stop_process", json!({"id":id})).await;
    assert!(out.starts_with("stopped process"), "{out}");
    assert_dead(&f).await;
    let out = f.call("stop_process", json!({"id":id})).await;
    assert!(out.contains("already ended"), "{out}");
    assert!(f.call("stop_process", json!({"id":999_999})).await.starts_with("ERROR"));

    let out = f
        .call("start_process", json!({"command":format!("{PYTHON} missing_server.py")}))
        .await;
    assert!(out.starts_with("ERROR") && out.contains("missing_server.py"), "{out}");
    let log = f.audit();
    assert_eq!(log.len(), 9);
    assert_eq!(log[0]["decision"], "allowed");
}

#[tokio::test]
async fn background_processes_pass_the_same_gate_as_commands() {
    let mut f = fixture();
    let start = |command: &str| json!({"command":command});
    for denied in ["rm -rf .", "cat ../src/main.rs", ""] {
        let out = f.call("start_process", start(denied)).await;
        assert!(out.starts_with("ERROR: process not started"), "{denied}: {out}");
    }
    let out = f.call("start_process", start("curl http://example.test")).await;
    assert!(out.contains("no confirmation channel"), "{out}");
    let mut state = TurnState::default();
    let mut no = |_: &str, _: &str, _: bool| false;
    let out = f
        .call_in("start_process", start("npm install"), Some(&mut no), &mut state)
        .await;
    assert!(out.contains("declined") && state.declined);
    let mut asked = Vec::new();
    let mut ask = |what: &str, _: &str, human: bool| {
        asked.push((what.to_string(), human));
        false
    };
    let mut tainted = TurnState {
        tainted: true,
        declined: false, ..Default::default() };
    f.sandbox.permissions.auto_approve = true;
    let out = f
        .call_in("start_process", start("python server.py"), Some(&mut ask), &mut tainted)
        .await;
    assert!(out.contains("declined"));
    assert_eq!(asked, [("start in the background: python server.py".to_string(), true)]);
    f.sandbox.permissions.terminal = Level::Off;
    for (tool, args) in [
        ("start_process", start("python server.py")),
        ("read_process", json!({})),
        ("check_project", json!({})),
    ] {
        f.write("server.py", "");
        let out = f.call(tool, args).await;
        assert!(out.contains("terminal access is turned off"), "{tool}: {out}");
    }
}

/// Not a test by itself: the process that `kuldur_ending_...` starts and lets die.
#[tokio::test]
async fn helper_that_dies_with_a_server_running() {
    let Some(root) = std::env::var_os("KULDUR_TEST_DIE_IN") else {
        return;
    };
    let workspace = PathBuf::from(root);
    let sandbox = Sandbox::new(workspace.clone(), vec![workspace.clone()], vec![], true, None, None).unwrap();
    let args = json!({"command":format!("{PYTHON} beat.py")});
    let mut state = TurnState::default();
    dispatch("start_process", &args, &sandbox, None, None, 60, &mut state).await;
    while !workspace.join("beat.txt").exists() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    std::process::abort();
}

#[tokio::test]
async fn kuldur_ending_ends_its_background_processes() {
    let f = fixture();
    write_heartbeat(&f);
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "helper_that_dies_with_a_server_running"])
        .env("KULDUR_TEST_DIE_IN", f.workspace(""))
        .output()
        .unwrap()
        .status;
    assert!(!status.success() && beats(&f) > 0);
    assert_dead(&f).await;
}

#[tokio::test]
async fn check_project_is_authorized_and_finds_the_project() {
    let f = fixture();
    let out = f.call("check_project", json!({})).await;
    assert!(out.contains("no project found"), "{out}");
    for path in ["..", "private", "../src", "missing"] {
        let out = f.call("check_project", json!({"path":path})).await;
        assert!(out.starts_with("ERROR"), "{path}: {out}");
    }
    f.write("one/a.py", "x = 1\n");
    f.write("two/package.json", "{}");
    let out = f.call("check_project", json!({})).await;
    assert!(out.contains("several projects here") && out.contains("one, two"), "{out}");
    let out = f.call("check_project", json!({"path":"one"})).await;
    assert!(out.starts_with("PASS") && out.contains("no tests"), "{out}");
    f.write("one/a.py", "def broken(:\n");
    let out = f.call("check_project", json!({"path":"one"})).await;
    assert!(out.starts_with("FAIL") && out.contains("SyntaxError"), "{out}");

    let mut tainted = TurnState {
        tainted: true,
        declined: false, ..Default::default() };
    let mut asked = Vec::new();
    let mut ask = |what: &str, _: &str, human: bool| {
        asked.push((what.to_string(), human));
        false
    };
    let out = f
        .call_in("check_project", json!({"path":"one"}), Some(&mut ask), &mut tainted)
        .await;
    assert!(out.contains("declined"), "{out}");
    assert!(asked[0].0.contains("compileall") && asked[0].0.ends_with("(in one)") && asked[0].1);
}

/// An edit within the same second must not be judged by Python's cached file.
#[tokio::test]
async fn check_project_sees_an_edit_with_the_same_time() {
    let f = fixture();
    let same_time = |text: &str| {
        f.write("app/a.py", text);
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::File::options()
            .write(true)
            .open(f.workspace("app/a.py"))
            .unwrap()
            .set_modified(time)
            .unwrap();
    };
    same_time("x = 1\n");
    let out = f.call("check_project", json!({"path":"app"})).await;
    assert!(out.starts_with("PASS"), "{out}");
    same_time("def broken(:\n");
    let out = f.call("check_project", json!({"path":"app"})).await;
    assert!(out.starts_with("FAIL") && out.contains("SyntaxError"), "{out}");
}

/// The whole loop on a small project: create it, see a test fail, read why,
/// find the code, fix it, pass, run it.
#[tokio::test]
async fn builds_tests_and_fixes_a_python_project() {
    let f = fixture();
    f.call("create_folder", json!({"path":"shop/tests"})).await;
    f.call("write_file", json!({"path":"shop/cart.py", "content":
        "def total(prices, discount=0):\n    \"\"\"Sum of prices, minus a discount in percent.\"\"\"\n    return sum(prices) - discount\n\n\nif __name__ == '__main__':\n    print('total', total([10, 30], discount=50))\n"})).await;
    f.call("write_file", json!({"path":"shop/tests/test_cart.py", "content":
        "import unittest\n\nfrom cart import total\n\n\nclass CartTest(unittest.TestCase):\n    def test_plain(self):\n        self.assertEqual(total([1, 2]), 3)\n\n    def test_discount(self):\n        self.assertEqual(total([10, 30], discount=50), 20)\n"})).await;

    let out = f.call("check_project", json!({"path":"shop"})).await;
    assert!(out.starts_with("FAIL: ") && out.contains("Ran 2 tests"), "{out}");
    assert!(out.contains("test_discount") && out.contains("AssertionError: -10 != 20"), "{out}");

    let out = f.call("search_code", json!({"pattern":"def total", "files":"*.py"})).await;
    assert_eq!(out, "shop/cart.py:1: def total(prices, discount=0):");
    let out = f.call("read_file", json!({"path":"shop/cart.py"})).await;
    assert!(out.contains("3:     return sum(prices) - discount"));
    let out = f.call("edit_file", json!({"path":"shop/cart.py",
        "old":"3:     return sum(prices) - discount", "new":"3:     return sum(prices) * (100 - discount) / 100"})).await;
    assert_eq!(out, "edited shop/cart.py");

    let out = f.call("check_project", json!({"path":"shop"})).await;
    assert!(out.starts_with("PASS: ") && out.contains("Ran 2 tests"), "{out}");
    let out = f.call("run_command", json!({"command":format!("cd shop; {PYTHON} cart.py")})).await;
    assert_eq!(out.trim(), "total 20.0");
    let log = f.audit();
    assert_eq!(log.len(), 9);
    assert!(log.iter().all(|e| e["decision"] == "allowed"), "{log:?}");
}

#[tokio::test]
async fn builds_tests_and_serves_a_node_project() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("skipped: Node is not installed");
        return;
    }
    let f = fixture();
    f.call("write_file", json!({"path":"web/package.json", "content":
        "{\"name\":\"web\",\"version\":\"1.0.0\",\"scripts\":{\"test\":\"node --test\",\"start\":\"node server.js\"}}"})).await;
    f.call("write_file", json!({"path":"web/greet.js", "content":"module.exports = (name) => `Hello ${nme}`;\n"})).await;
    f.call("write_file", json!({"path":"web/greet.test.js", "content":
        "const test = require('node:test');\nconst assert = require('node:assert');\nconst greet = require('./greet');\ntest('greets by name', () => assert.strictEqual(greet('Ada'), 'Hello Ada'));\n"})).await;
    f.call("write_file", json!({"path":"web/server.js", "content":
        "const greet = require('./greet');\nconst server = require('node:http').createServer((_, res) => res.end(greet('web')));\nserver.listen(0, '127.0.0.1', () => console.log(`listening on ${server.address().port}`));\n"})).await;

    let out = f.call("check_project", json!({"path":"web"})).await;
    assert!(out.starts_with("FAIL: ") && out.contains("nme is not defined"), "{out}");
    f.call("edit_file", json!({"path":"web/greet.js", "old":"${nme}", "new":"${name}"})).await;
    let out = f.call("check_project", json!({"path":"web"})).await;
    assert!(out.starts_with("PASS: "), "{out}");

    let out = f.call("start_process", json!({"command":"cd web; node server.js"})).await;
    let id = id_of(&out);
    let more = f.call("read_process", json!({"id":id, "wait":3})).await;
    let text = format!("{out}\n{more}");
    let port: u16 = text
        .split("listening on ")
        .nth(1)
        .and_then(|t| t.lines().next())
        .and_then(|t| t.trim().parse().ok())
        .expect(&text);
    // A local address needs a yes: Kuldur's own API listens on this machine too.
    let mut yes = |_: &str, _: &str, _: bool| true;
    let fetch = json!({"command":format!(
        "node -e \"fetch('http://127.0.0.1:{port}/').then(r => r.text()).then(t => console.log(t))\"")});
    let out = f.call_in("run_command", fetch, Some(&mut yes), &mut TurnState::default()).await;
    assert_eq!(out.trim(), "Hello web");
    assert!(f.call("stop_process", json!({"id":id})).await.starts_with("stopped"));
}
