//! `check_project`: find out what kind of project a folder holds, run its tests
//! or build, and return a short verdict with the first failures. A small model
//! gets the part of the output it needs instead of thousands of lines.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::Regex;
use serde_json::{Value, json};

use super::{
    ToolOutcome, schema,
    search::BUILD_FOLDERS,
    terminal::{Capture, Finished, execute, last_chars, timeout_arg},
};
use crate::{
    events::EmitFn,
    permissions::{FileOp, TurnState},
    sandbox::{ConfirmFn, Sandbox},
};

pub const TOOLS: &[&str] = &["check_project"];

/// Test suites are slower than single commands.
const DEFAULT_TIMEOUT_SECS: u64 = 300;
const MAX_FAILURES: usize = 4;
const MAX_FAILURE_LINES: usize = 16;

pub fn schemas() -> Vec<Value> {
    vec![schema(
        "check_project",
        "Run the tests of a project and report pass or fail with the first failures. Works for Cargo, npm, Python, Go and .NET. path is the project folder; mode=build only builds it.",
        json!({"path":{"type":"string"}, "mode":{"type":"string", "enum":["test", "build"]}, "timeout":{"type":"integer"}}),
        &[],
    )]
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Cargo,
    Node,
    Python,
    Go,
    DotNet,
}

#[derive(Debug)]
struct Plan {
    kind: Kind,
    command: String,
    /// Said along with the result, such as "there are no tests".
    note: &'static str,
}

/// Files up to three levels down, without links and build folders.
fn scan(folder: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if out.len() > 3000 {
            return;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_file() {
            out.push(entry.path());
        } else if kind.is_dir()
            && depth > 0
            && !BUILD_FOLDERS.contains(&entry.file_name().to_string_lossy().as_ref())
        {
            scan(&entry.path(), depth - 1, out);
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn kind_of(folder: &Path) -> Option<Kind> {
    let has = |name: &str| folder.join(name).is_file();
    if has("Cargo.toml") {
        return Some(Kind::Cargo);
    }
    if has("package.json") {
        return Some(Kind::Node);
    }
    if has("go.mod") {
        return Some(Kind::Go);
    }
    let mut top = Vec::new();
    scan(folder, 0, &mut top);
    let ends = |endings: &[&str]| {
        top.iter()
            .any(|p| endings.iter().any(|e| file_name(p).ends_with(e)))
    };
    if ends(&[".sln", ".slnx", ".csproj", ".fsproj", ".vbproj"]) {
        return Some(Kind::DotNet);
    }
    if ends(&[".py"]) || has("pyproject.toml") || has("requirements.txt") {
        return Some(Kind::Python);
    }
    None
}

fn plan(folder: &Path, kind: Kind, build: bool) -> Result<Plan, String> {
    let simple = |command: &str| {
        Ok(Plan {
            kind,
            command: command.into(),
            note: "",
        })
    };
    match (kind, build) {
        (Kind::Cargo, false) => simple("cargo test"),
        (Kind::Cargo, true) => simple("cargo build"),
        (Kind::Go, false) => simple("go test ./..."),
        (Kind::Go, true) => simple("go build ./..."),
        (Kind::DotNet, false) => simple("dotnet test"),
        (Kind::DotNet, true) => simple("dotnet build"),
        (Kind::Node, _) => node_plan(folder, build),
        (Kind::Python, _) => Ok(python_plan(folder, build)),
    }
}

fn node_plan(folder: &Path, build: bool) -> Result<Plan, String> {
    let text = fs::read_to_string(folder.join("package.json")).map_err(|e| e.to_string())?;
    let package: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("package.json is not valid JSON: {e}"))?;
    let script = |name: &str| {
        package["scripts"][name]
            .as_str()
            // What `npm init` writes when there are no tests yet.
            .is_some_and(|s| !s.trim().is_empty() && !s.contains("no test specified"))
    };
    let has = |name: &str| folder.join(name).is_file();
    let manager = if has("pnpm-lock.yaml") {
        "pnpm"
    } else if has("yarn.lock") {
        "yarn"
    } else {
        "npm"
    };
    // PowerShell would pick npm.ps1, which its default policy blocks.
    let manager = if cfg!(windows) {
        format!("{manager}.cmd")
    } else {
        manager.to_string()
    };
    let wants_install = ["dependencies", "devDependencies"]
        .iter()
        .any(|key| package[*key].as_object().is_some_and(|d| !d.is_empty()))
        && !folder.ancestors().any(|p| p.join("node_modules").is_dir());
    let note = if wants_install {
        "node_modules is missing; install the packages first (npm install)."
    } else {
        ""
    };
    let made = |command: String, note| {
        Ok(Plan {
            kind: Kind::Node,
            command,
            note,
        })
    };
    if !build && script("test") {
        return made(format!("{manager} test"), note);
    }
    if !build {
        let mut files = Vec::new();
        scan(folder, 3, &mut files);
        static TEST: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?:^test-.*|[.\-_]test|^test)\.[cm]?js$").unwrap());
        if files.iter().any(|p| TEST.is_match(&file_name(p))) {
            return made("node --test".into(), note);
        }
    }
    if script("build") {
        let note = match (build, note) {
            (false, "") => "There are no tests, so only the build ran.",
            _ => note,
        };
        return made(format!("{manager} run build"), note);
    }
    Err("package.json has no test or build script. Add tests, for example files named *.test.js with \"test\": \"node --test\"".into())
}

fn python_plan(folder: &Path, build: bool) -> Plan {
    let venv = [".venv", "venv"].into_iter().find_map(|name| {
        let inside = if cfg!(windows) {
            "Scripts/python.exe"
        } else {
            "bin/python"
        };
        folder
            .join(name)
            .join(inside)
            .is_file()
            .then(|| format!("./{name}/{inside}"))
    });
    let python = venv.unwrap_or_else(|| {
        if cfg!(windows) { "python" } else { "python3" }.to_string()
    });
    let mut files = Vec::new();
    scan(folder, 3, &mut files);
    let tests: Vec<&PathBuf> = files
        .iter()
        .filter(|p| {
            let name = file_name(p);
            name.ends_with(".py") && (name.starts_with("test") || name.ends_with("_test.py"))
        })
        .collect();
    let made = |arguments: String, note| Plan {
        kind: Kind::Python,
        command: format!("{python} -m {arguments}"),
        note,
    };
    if build || tests.is_empty() {
        let note = if build {
            ""
        } else {
            "There are no tests (files named test_*.py), so this only checked that the code compiles."
        };
        // Python compares cached files by whole seconds, so a quick edit would
        // pass unseen: compile everything, and let later runs compare contents.
        return made("compileall -f -q --invalidation-mode checked-hash -x \"node_modules|venv\" .".into(), note);
    }
    static PYTEST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^\s*(?:import|from) pytest\b|^(?:async )?def test_").unwrap()
    });
    let mentions = |path: &Path, rx: &Regex| {
        fs::read_to_string(path).is_ok_and(|text| rx.is_match(&text))
    };
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new("pytest").unwrap());
    let configured = folder.join("pytest.ini").is_file()
        || ["pyproject.toml", "setup.cfg", "tox.ini", "requirements.txt", "requirements-dev.txt"]
            .iter()
            .any(|name| mentions(&folder.join(name), &NAME));
    if configured
        || tests
            .iter()
            .any(|p| file_name(p).ends_with("_test.py") || mentions(p, &PYTEST))
    {
        return made("pytest -q --tb=short".into(), "");
    }
    // unittest only looks into folders that are packages; name the test folder.
    for name in ["tests", "test"] {
        let inside = folder.join(name);
        if tests.iter().all(|p| p.starts_with(&inside)) {
            let top = if inside.join("__init__.py").is_file() {
                " -t ."
            } else {
                ""
            };
            return made(format!("unittest discover -s {name}{top}"), "");
        }
    }
    made("unittest discover".into(), "")
}

/// The project in `folder`, or the only one directly below it.
fn locate(folder: &Path, sandbox: &Sandbox) -> Result<(PathBuf, Kind), String> {
    if let Some(kind) = kind_of(folder) {
        return Ok((folder.into(), kind));
    }
    let mut found: Vec<(PathBuf, Kind)> = fs::read_dir(folder)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| !BUILD_FOLDERS.contains(&e.file_name().to_string_lossy().as_ref()))
        .filter_map(|e| kind_of(&e.path()).map(|kind| (e.path(), kind)))
        .collect();
    match found.len() {
        0 => Err(format!(
            "no project found in {}. Looked for Cargo.toml, package.json, go.mod, a .NET project and Python files",
            sandbox.show(folder)
        )),
        1 => Ok(found.remove(0)),
        _ => {
            found.sort_by(|a, b| a.0.cmp(&b.0));
            let names: Vec<String> = found.iter().take(20).map(|f| sandbox.show(&f.0)).collect();
            Err(format!("several projects here; set path to one of: {}", names.join(", ")))
        }
    }
}

pub async fn run(
    args: &Value,
    sandbox: &Sandbox,
    emit: Option<&mut EmitFn<'_>>,
    confirm: Option<&mut ConfirmFn<'_>>,
    timeout_secs: u64,
    state: &mut TurnState,
) -> ToolOutcome {
    let raw = match args.get("path").and_then(Value::as_str) {
        Some(path) if !path.trim().is_empty() => path,
        _ => ".",
    };
    let build = args.get("mode").and_then(Value::as_str) == Some("build");
    let folder = match sandbox.resolve_path(raw) {
        Ok(path) => path,
        Err(error) => return ToolOutcome::denied(format!("blocked by sandbox - {error}")),
    };
    // Without read access not even the kind of project may be told.
    let mut verdict = sandbox.file_verdict(&folder, FileOp::Read, Some(state));
    if verdict.action == crate::sandbox::Action::Deny {
        return ToolOutcome::denied(verdict.reason);
    }
    if !folder.is_dir() {
        return ToolOutcome::invalid(format!("not a folder: {raw}"));
    }
    let located = locate(&folder, sandbox)
        .and_then(|(folder, kind)| plan(&folder, kind, build).map(|plan| (folder, plan)));
    let (folder, plan) = match located {
        Ok(found) => found,
        Err(error) => return ToolOutcome::invalid(error),
    };
    // A project one level down can be under a stricter rule than its parent.
    let folder = match sandbox.resolve_path(&folder.to_string_lossy()) {
        Ok(path) => path,
        Err(error) => return ToolOutcome::denied(format!("blocked by sandbox - {error}")),
    };
    verdict = verdict
        .combine(sandbox.file_verdict(&folder, FileOp::Read, Some(state)))
        .combine(sandbox.check_command(&plan.command, Some(state)));
    let shown = sandbox.show(&folder);
    let describe = format!("{} (in {shown})", plan.command);
    let permit = match super::permit(sandbox, verdict, confirm, &describe, state) {
        Ok(permit) => permit,
        Err(refused) => return refused.explain(&format!("{} not run", plan.command)),
    };
    let timeout = timeout_arg(args, timeout_secs.max(DEFAULT_TIMEOUT_SECS));
    let env: &[(&str, &str)] = match plan.kind {
        // Keeps test runners from staying open to watch for changes.
        Kind::Node => &[("CI", "true")],
        // Leaves no cached files that a quick edit could make out of date.
        Kind::Python => &[("PYTHONDONTWRITEBYTECODE", "1")],
        _ => &[("CARGO_TERM_COLOR", "never")],
    };
    let capture = Capture::new(60_000, 120_000);
    let done = execute(&plan.command, &folder, timeout, env, capture, emit).await;
    permit.result(done.map(|done| report(&plan, &describe, &done, timeout)))
}

fn report(plan: &Plan, what: &str, done: &Finished, timeout: u64) -> String {
    let counts = counts(&done.output);
    let empty = nothing_ran(plan.kind, done);
    let mut out = match done.code {
        None if done.timed_out => format!("FAIL: {what} was killed after {timeout}s."),
        None => format!("STOPPED by the user: {what}"),
        _ if empty => format!("NO TESTS RAN: {what}. The project has no tests that this command finds."),
        Some(0) => format!("PASS: {what}"),
        Some(_) => format!("FAIL: {what}"),
    };
    if !plan.note.is_empty() {
        out.push_str(&format!("\n{}", plan.note));
    }
    if !counts.is_empty() {
        out.push_str(&format!("\n{counts}"));
    }
    if done.code == Some(0) || empty {
        return out;
    }
    let failures = failures(plan.kind, &done.output);
    if failures.is_empty() {
        out.push_str(&format!("\nEnd of the output:\n{}", last_chars(&done.output, 3000)));
    } else {
        out.push_str(&format!("\nFirst failures:\n{}", failures.join("\n\n")));
    }
    if done.output.contains("No module named pytest") {
        out.push_str("\npytest is not installed (python -m pip install pytest).");
    }
    out
}

fn nothing_ran(kind: Kind, done: &Finished) -> bool {
    match kind {
        Kind::Python => {
            done.output.contains("Ran 0 tests") || done.output.contains("no tests ran in")
        }
        Kind::Node => done
            .output
            .lines()
            .any(|l| matches!(l.trim(), "ℹ tests 0" | "# tests 0")),
        _ => false,
    }
}

/// The lines in which test runners sum up, shortened.
fn counts(output: &str) -> String {
    static CARGO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^test result: \w+\. (\d+) passed; (\d+) failed").unwrap()
    });
    let (mut passed, mut failed, mut any) = (0u64, 0u64, false);
    for found in CARGO.captures_iter(output) {
        any = true;
        passed += found[1].parse::<u64>().unwrap_or(0);
        failed += found[2].parse::<u64>().unwrap_or(0);
    }
    if any {
        return format!("{passed} passed, {failed} failed");
    }
    static LINES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:=* ?\d+ (?:passed|failed|errors?)\b.*|Ran \d+ tests? in .*|FAILED \(.*\)|(?:#|ℹ) (?:pass|fail) \d+|\s*Tests:?\s+\d+ .*|\s*\d+ (?:passing|failing)\b.*|(?:ok|FAIL)\s+\S+\s+.*|(?:Passed|Failed)!\s+-.*|\s*\d+ Error\(s\))$",
        )
        .unwrap()
    });
    let lines: Vec<String> = output
        .lines()
        .map(str::trim_end)
        .filter(|l| LINES.is_match(l))
        .map(|l| l.trim_matches(['=', ' ']).chars().take(160).collect())
        .collect();
    lines[lines.len().saturating_sub(5)..].join("\n")
}

/// The first few failures, each cut to its useful lines.
fn failures(kind: Kind, output: &str) -> Vec<String> {
    let start = match kind {
        Kind::Cargo => r"^error(?:\[E\d+\])?: |^thread '.*panicked at",
        Kind::Python => r"^(?:FAIL|ERROR): |^_{3,} .+ _{3,}$|^\*\*\* Error compiling",
        Kind::Node => r"^\s*✖ |^\s*not ok |^\s*● |^\s+\d+\) |^\S*SyntaxError|\berror TS\d+:",
        Kind::Go => r"^\s*--- FAIL: |^\S+\.go:\d+:\d+: |^panic: ",
        Kind::DotNet => r"^\s*Failed \S+|\berror [A-Z]+\d+:",
    };
    let start = Regex::new(start).unwrap();
    // Cargo repeats itself with lines that only say that something failed.
    let noise = Regex::new(
        r"^error: (?:test failed|could not compile|aborting|\d+ target)|✖ failing tests:",
    )
    .unwrap();
    // Node lists every failure first and explains them afterwards.
    let output = match output.split_once("✖ failing tests:") {
        Some((_, details)) => details,
        None => output,
    };
    let mut blocks: Vec<String> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut finish = |current: &mut Vec<String>| {
        let block = current.join("\n").trim_end().to_string();
        current.clear();
        if !block.is_empty() && blocks.len() < MAX_FAILURES && !blocks.contains(&block) {
            blocks.push(block);
        }
    };
    for line in output.lines() {
        let line = line.trim_end();
        let starts = start.is_match(line);
        let blank_ends =
            line.is_empty() && matches!(kind, Kind::Cargo | Kind::Python) && current.len() > 2;
        if starts || blank_ends || line.starts_with("====") || current.len() >= MAX_FAILURE_LINES {
            finish(&mut current);
        }
        if (starts && !noise.is_match(line)) || (!current.is_empty() && !line.is_empty()) {
            current.push(line.chars().take(240).collect());
        }
    }
    finish(&mut current);
    // Together they must stay well inside one tool result.
    let mut size = 0;
    blocks.retain(|block| {
        size += block.len();
        size < 4500
    });
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempdir().unwrap();
        for (name, text) in files {
            let path = tmp.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        tmp
    }

    fn command(files: &[(&str, &str)], build: bool) -> String {
        let tmp = project(files);
        let kind = kind_of(tmp.path()).expect("kind");
        plan(tmp.path(), kind, build)
            .unwrap()
            .command
            .replace(".cmd", "")
            .replace("python3", "python")
    }

    #[test]
    fn detects_project_kinds_and_commands() {
        assert_eq!(command(&[("Cargo.toml", "")], false), "cargo test");
        assert_eq!(command(&[("go.mod", "")], true), "go build ./...");
        assert_eq!(command(&[("A.csproj", "")], false), "dotnet test");
        let npm = |scripts: &str| format!("{{\"scripts\":{scripts}}}");
        assert_eq!(
            command(&[("package.json", &npm("{\"test\":\"jest\"}"))], false),
            "npm test"
        );
        assert_eq!(
            command(&[("package.json", &npm("{\"test\":\"x\"}")), ("yarn.lock", "")], false),
            "yarn test"
        );
        assert_eq!(command(&[("package.json", "{}"), ("test/a.test.js", "")], false), "node --test");
        let none = npm("{\"test\":\"echo \\\"Error: no test specified\\\" && exit 1\",\"build\":\"tsc\"}");
        assert_eq!(command(&[("package.json", &none)], false), "npm run build");
        let tmp = project(&[("package.json", "{}")]);
        assert!(plan(tmp.path(), Kind::Node, false).unwrap_err().contains("no test or build"));
        assert_eq!(
            command(&[("a.py", ""), ("tests/test_a.py", "import unittest\nclass T(unittest.TestCase):\n    def test_x(self): pass")], false),
            "python -m unittest discover -s tests"
        );
        assert_eq!(
            command(&[("a.py", ""), ("tests/__init__.py", ""), ("tests/test_a.py", "import unittest")], false),
            "python -m unittest discover -s tests -t ."
        );
        assert_eq!(
            command(&[("test_a.py", "def test_x():\n    assert 1")], false),
            "python -m pytest -q --tb=short"
        );
        assert!(command(&[("a.py", "")], false).contains("compileall"));
        assert!(kind_of(project(&[("notes.txt", "")]).path()).is_none());
    }

    fn done(output: &str, code: i32) -> Finished {
        Finished {
            output: output.into(),
            code: Some(code),
            timed_out: false,
        }
    }

    fn summary(kind: Kind, output: &str, code: i32) -> String {
        let plan = Plan {
            kind,
            command: "x".into(),
            note: "",
        };
        report(&plan, "x (in app)", &done(output, code), 10)
    }

    #[test]
    fn cargo_output_is_summed_up() {
        let out = summary(
            Kind::Cargo,
            "running 2 tests\ntest a ... ok\ntest b ... FAILED\n\n---- b stdout ----\n\nthread 'b' panicked at src/lib.rs:9:5:\nassertion `left == right` failed\n  left: 1\n right: 2\nnote: run with\n\nfailures:\n    b\n\ntest result: FAILED. 1 passed; 1 failed; 0 ignored\n\nerror: test failed, to rerun pass `--lib`\n",
            101,
        );
        assert!(out.starts_with("FAIL: x (in app)\n1 passed, 1 failed\nFirst failures:\nthread 'b' panicked at src/lib.rs:9:5:"), "{out}");
        assert!(out.contains("right: 2") && !out.contains("to rerun"));
        let out = summary(
            Kind::Cargo,
            "error[E0425]: cannot find value `y`\n --> src/lib.rs:2:5\n  |\n2 |     y\n  |     ^\n\nerror: could not compile `app` (lib) due to 1 previous error\n",
            101,
        );
        assert!(out.contains("src/lib.rs:2:5") && !out.contains("could not compile"), "{out}");
        assert_eq!(
            summary(Kind::Cargo, "test result: ok. 3 passed; 0 failed; 0 ignored\ntest result: ok. 2 passed; 0 failed;", 0),
            "PASS: x (in app)\n5 passed, 0 failed"
        );
    }

    #[test]
    fn other_runners_are_summed_up() {
        let out = summary(
            Kind::Python,
            "F.\n=====\nFAIL: test_add (test_a.T.test_add)\n-----\nTraceback (most recent call last):\n  File \"test_a.py\", line 6, in test_add\nAssertionError: -1 != 3\n\n-----\nRan 2 tests in 0.001s\n\nFAILED (failures=1)",
            1,
        );
        assert!(out.contains("Ran 2 tests") && out.contains("AssertionError: -1 != 3"), "{out}");
        let out = summary(
            Kind::Python,
            "=== FAILURES ===\n_____ test_x _____\ntest_a.py:3: in test_x\n    assert add(1, 2) == 3\nE   assert -1 == 3\n=== short test summary info ===\nFAILED test_a.py::test_x\n1 failed, 4 passed in 0.03s",
            1,
        );
        assert!(out.contains("1 failed, 4 passed") && out.contains("E   assert -1 == 3"), "{out}");
        assert!(summary(Kind::Python, "Ran 0 tests in 0.000s\n\nNO TESTS RAN", 5).starts_with("NO TESTS RAN"));
        let out = summary(
            Kind::Node,
            "✖ adds (1ms)\nℹ pass 0\nℹ fail 1\n\n✖ failing tests:\n\ntest at a.test.js:3:1\n✖ adds (1ms)\n  AssertionError: Expected values to be strictly equal:\n\n  -1 !== 3\n",
            1,
        );
        assert!(out.contains("ℹ fail 1") && out.contains("-1 !== 3"), "{out}");
        let out = summary(Kind::Go, "--- FAIL: TestAdd (0.00s)\n    a_test.go:7: got -1\nFAIL\nFAIL\tapp\t0.1s", 1);
        assert!(out.contains("a_test.go:7: got -1"), "{out}");
        let out = summary(Kind::DotNet, "strange failure without a pattern", 1);
        assert!(out.contains("End of the output:\nstrange failure"));
    }
}
