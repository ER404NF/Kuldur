//! Fury (antidetect browser) support.
//!
//! Kuldur never touches Fury's files or private channel. It runs Fury's own
//! `fury-agent mcp` command, the same one Fury offers to AI assistants, to
//! list, create and open profiles. A profile Fury opens this way listens for
//! automation on 127.0.0.1, and Kuldur drives that window like any other.
//! Profiles live on this machine: no Fury account or server is needed.

use std::{path::PathBuf, process::Stdio, time::Duration};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

const CALL_TIMEOUT: Duration = Duration::from_secs(60);

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Where `fury-agent` can be on this computer, most likely first.
fn agent_candidates() -> Vec<PathBuf> {
    let mut list = Vec::new();
    if let Some(custom) = env_path("KULDUR_FURY_AGENT") {
        list.push(custom);
    }
    if cfg!(windows) {
        if let Some(local) = env_path("LOCALAPPDATA") {
            list.push(local.join("Fury").join("fury-agent.exe"));
            list.push(local.join("Programs").join("Fury").join("fury-agent.exe"));
        }
        for root in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(dir) = env_path(root) {
                list.push(dir.join("Fury").join("fury-agent.exe"));
            }
        }
    } else {
        let home = env_path("HOME");
        let mut apps = vec![PathBuf::from("/Applications")];
        if let Some(home) = &home {
            apps.push(home.join("Applications"));
        }
        for dir in apps {
            for app in ["Fury.app", "Fury Desktop.app"] {
                let contents = dir.join(app).join("Contents");
                list.push(contents.join("MacOS").join("fury-agent"));
                list.push(contents.join("Resources").join("fury-agent"));
                list.push(contents.join("Resources").join("bin").join("fury-agent"));
            }
        }
        if let Some(home) = &home {
            list.push(home.join("Library").join("Application Support").join("Fury").join("fury-agent"));
            list.push(home.join(".local").join("share").join("Fury").join("fury-agent"));
            list.push(home.join(".local").join("bin").join("fury-agent"));
        }
        list.push(PathBuf::from("/usr/local/bin/fury-agent"));
        list.push(PathBuf::from("/opt/homebrew/bin/fury-agent"));
    }
    if let Some(paths) = std::env::var_os("PATH") {
        let name = if cfg!(windows) { "fury-agent.exe" } else { "fury-agent" };
        list.extend(std::env::split_paths(&paths).map(|dir| dir.join(name)));
    }
    list
}

/// Fury's agent program, if Fury is installed.
pub fn agent() -> Option<PathBuf> {
    agent_candidates().into_iter().find(|p| p.is_file())
}

/// Folders where Fury keeps profile data, one folder per profile id.
fn profile_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(custom) = env_path("KULDUR_FURY_PROFILES") {
        roots.push(custom);
    }
    if cfg!(windows) {
        if let Some(appdata) = env_path("APPDATA") {
            roots.push(appdata.join("Fury").join("profiles"));
        }
        if let Some(local) = env_path("LOCALAPPDATA") {
            roots.push(local.join("Fury").join("profiles"));
        }
    } else if let Some(home) = env_path("HOME") {
        roots.push(home.join("Library").join("Application Support").join("Fury").join("profiles"));
        roots.push(home.join(".local").join("share").join("Fury").join("profiles"));
        roots.push(home.join(".config").join("Fury").join("profiles"));
    }
    roots
}

/// The profile folder a running Fury window uses, read from its command line.
/// Covers installs that keep profiles somewhere this file does not know.
async fn running_profile_dir(id: &str) -> Option<PathBuf> {
    if cfg!(windows) {
        return None; // Windows installs keep profiles in %APPDATA%\Fury\profiles.
    }
    let output = Command::new("ps").args(["-axww", "-o", "command="]).stdin(Stdio::null()).output().await.ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines().filter(|l| l.contains(id)) {
        let Some(start) = line.find("--user-data-dir=") else { continue };
        let rest = &line[start + "--user-data-dir=".len()..];
        let value = if let Some(quoted) = rest.strip_prefix('"') {
            quoted.split('"').next().unwrap_or("")
        } else {
            // Unquoted: runs to the next " --" flag (paths may hold spaces on macOS).
            rest.split(" --").next().unwrap_or("").trim()
        };
        if value.contains(id) {
            return Some(PathBuf::from(value));
        }
    }
    None
}

/// The DevTools address of an open Fury profile: `ws://127.0.0.1:port/path`.
pub async fn devtools_endpoint(id: &str) -> Option<String> {
    let read = |dir: PathBuf| {
        let text = std::fs::read_to_string(dir.join("DevToolsActivePort")).ok()?;
        let mut lines = text.lines();
        let (port, path) = (lines.next()?, lines.next()?);
        Some(format!("ws://127.0.0.1:{}{}", port.trim(), path.trim()))
    };
    if let Some(found) = profile_roots().into_iter().find_map(|root| read(root.join(id))) {
        return Some(found);
    }
    read(running_profile_dir(id).await?)
}

/// Run one Fury tool through `fury-agent mcp` and return its JSON answer.
pub async fn call(tool: &str, arguments: Value) -> Result<Value, String> {
    let exe = agent().ok_or("Fury is not installed on this computer (fury-agent was not found)")?;
    let mut child = Command::new(&exe)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("could not start Fury's agent: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("no input to Fury's agent")?;
    let stdout = child.stdout.take().ok_or("no output from Fury's agent")?;
    let messages = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"kuldur","version":env!("CARGO_PKG_VERSION")}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":tool,"arguments":arguments}}),
    ];
    let work = async {
        for message in messages {
            stdin
                .write_all(format!("{message}\n").as_bytes())
                .await
                .map_err(|e| format!("Fury's agent stopped: {e}"))?;
        }
        stdin.flush().await.map_err(|e| e.to_string())?;
        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = lines.next_line().await.map_err(|e| e.to_string())? {
            let Ok(reply) = serde_json::from_str::<Value>(&line) else { continue };
            if reply.get("id").and_then(Value::as_u64) != Some(2) {
                continue;
            }
            if let Some(error) = reply.get("error") {
                return Err(format!(
                    "Fury: {}",
                    error.get("message").and_then(Value::as_str).unwrap_or("unknown error")
                ));
            }
            let result = reply.get("result").cloned().unwrap_or(Value::Null);
            let text = result
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if result.get("isError").and_then(Value::as_bool) == Some(true) {
                return Err(format!("Fury: {}", text.trim()));
            }
            return Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)));
        }
        Err("Fury's agent closed without answering".to_string())
    };
    let outcome = tokio::time::timeout(CALL_TIMEOUT, work)
        .await
        .unwrap_or_else(|_| Err(format!("Fury did not answer {tool} in time")));
    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    let _ = child.kill().await;
    outcome
}

#[derive(Serialize, Clone, Debug)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub open: bool,
    pub proxy: Option<String>,
}

/// This machine's Fury profiles. Team profiles need the Fury window and are left out.
pub async fn profiles() -> Result<Vec<Profile>, String> {
    let answer = call("fury_list_profiles", json!({})).await?;
    let list = answer.get("profiles").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(list
        .iter()
        .filter(|p| p.get("origin").and_then(Value::as_str).unwrap_or("local") == "local")
        .filter_map(|p| {
            Some(Profile {
                id: p.get("id")?.as_str()?.to_string(),
                name: p.get("name").and_then(Value::as_str).unwrap_or("Unnamed").to_string(),
                open: p.get("open").and_then(Value::as_bool).unwrap_or(false),
                proxy: p.get("proxy").and_then(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    Value::Object(o) => o.get("name").or_else(|| o.get("host")).and_then(Value::as_str).map(str::to_string),
                    _ => None,
                }),
            })
        })
        .collect())
}

/// Make a new local profile, with an optional proxy line. Returns its id when Fury says it.
pub async fn create(name: &str, proxy_line: Option<&str>) -> Result<Option<String>, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("give the profile a name".into());
    }
    let mut args = json!({"name": name, "count": 1});
    if let Some(proxy) = proxy_line.map(str::trim).filter(|p| !p.is_empty()) {
        args["proxy_line"] = json!(proxy);
    }
    let answer = call("fury_create_profiles", args).await?;
    let id = answer
        .pointer("/created/0/id")
        .or_else(|| answer.pointer("/profiles/0/id"))
        .or_else(|| answer.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(id)
}

/// Open a profile's window through Fury and return its DevTools address.
pub async fn start(id: &str) -> Result<String, String> {
    if let Some(endpoint) = devtools_endpoint(id).await
        && reachable(&endpoint).await
    {
        return Ok(endpoint);
    }
    call("fury_start_profile", json!({"profile": id, "background": true})).await?;
    for _ in 0..75 {
        if let Some(endpoint) = devtools_endpoint(id).await
            && reachable(&endpoint).await
        {
            return Ok(endpoint);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Err("Fury opened the profile, but Kuldur could not find its control port. If the profile was already open from the Fury window, close it there and choose it again here.".into())
}

/// Close a profile's window through Fury. Its cookies stay in the profile.
pub async fn stop(id: &str) {
    let _ = call("fury_stop_profile", json!({"profile": id})).await;
}

async fn reachable(endpoint: &str) -> bool {
    let Some(port) = endpoint
        .strip_prefix("ws://127.0.0.1:")
        .and_then(|rest| rest.split('/').next())
        .and_then(|p| p.parse::<u16>().ok())
    else {
        return false;
    };
    tokio::time::timeout(Duration::from_secs(1), tokio::net::TcpStream::connect(("127.0.0.1", port)))
        .await
        .is_ok_and(|r| r.is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_candidates_cover_the_platform() {
        let list = agent_candidates();
        if cfg!(windows) {
            assert!(list.iter().any(|p| p.ends_with("Fury/fury-agent.exe") || p.ends_with(r"Fury\fury-agent.exe")));
        } else {
            assert!(list.iter().any(|p| p.to_string_lossy().contains("Fury.app")));
        }
    }
}
