//! Memory, disk and model-footprint readings for the usage meter.

use std::{path::Path, time::Duration};

use serde::Serialize;
use serde_json::Value;
use sysinfo::{
    Disks, MemoryRefreshKind, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System, UpdateKind,
};

#[derive(Debug, Serialize)]
pub struct Meter {
    pub used: u64,
    pub total: u64,
}

#[derive(Debug, Serialize)]
pub struct LoadedModel {
    pub name: String,
    pub size: u64,
    pub vram: u64,
}

#[derive(Debug, Serialize)]
pub struct Usage {
    pub ram: Meter,
    /// Apple Silicon shares one pool between CPU and GPU.
    pub unified: bool,
    pub vram: Option<Meter>,
    pub disk: Option<Meter>,
    pub models: Vec<LoadedModel>,
}

fn ram() -> Meter {
    let system = System::new_with_specifics(
        RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram()),
    );
    Meter {
        used: system.used_memory(),
        total: system.total_memory(),
    }
}

/// The disk holding `path`: the mount point with the longest matching prefix.
fn disk(path: &Path) -> Option<Meter> {
    let path = dunce::canonicalize(path).ok()?;
    let disks = Disks::new_with_refreshed_list();
    let disk = disks
        .list()
        .iter()
        .filter(|d| path.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())?;
    Some(Meter {
        used: disk.total_space().saturating_sub(disk.available_space()),
        total: disk.total_space(),
    })
}

/// "used, total" in MiB, as printed by nvidia-smi's CSV output.
fn parse_vram(text: &str) -> Option<Meter> {
    let (used, total) = text.lines().next()?.split_once(',')?;
    let mib = |v: &str| v.trim().parse::<u64>().ok().map(|n| n * 1024 * 1024);
    Some(Meter {
        used: mib(used)?,
        total: mib(total)?,
    })
}

async fn vram() -> Option<Meter> {
    let mut command = tokio::process::Command::new("nvidia-smi");
    command
        .args([
            "--query-gpu=memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // no console window
    let output = tokio::time::timeout(Duration::from_secs(3), command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| parse_vram(&String::from_utf8_lossy(&output.stdout)))?
}

/// Names of the models Ollama currently holds in memory.
pub async fn loaded_names(host: &str) -> Vec<String> {
    loaded_models(host).await.into_iter().map(|m| m.name).collect()
}

/// Models Ollama currently holds in memory. Empty for other backends.
async fn loaded_models(host: &str) -> Vec<LoadedModel> {
    let Ok(client) = crate::http_builder()
        .timeout(Duration::from_secs(2))
        .build()
    else {
        return Vec::new();
    };
    let Ok(response) = client
        .get(format!("{}/api/ps", host.trim_end_matches('/')))
        .send()
        .await
    else {
        return Vec::new();
    };
    let Ok(body) = response.json::<Value>().await else {
        return Vec::new();
    };
    body.get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|m| LoadedModel {
            name: m
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("model")
                .to_string(),
            size: m.get("size").and_then(Value::as_u64).unwrap_or(0),
            vram: m.get("size_vram").and_then(Value::as_u64).unwrap_or(0),
        })
        .collect()
}

pub async fn usage(root: &Path, ollama_host: Option<&str>) -> Usage {
    let unified = cfg!(all(target_os = "macos", target_arch = "aarch64"));
    let models = match ollama_host {
        Some(host) => loaded_models(host).await,
        None => Vec::new(),
    };
    Usage {
        ram: ram(),
        unified,
        vram: if unified { None } else { vram().await },
        disk: disk(root),
        models,
    }
}

/// Programs that must never be offered for closing: the system, the shell,
/// the model server and Kuldur itself.
const PROTECTED: &[&str] = &[
    "system", "system idle process", "registry", "memory compression", "smss", "csrss",
    "wininit", "winlogon", "services", "lsass", "svchost", "dwm", "explorer", "fontdrvhost",
    "sihost", "taskhostw", "runtimebroker", "searchhost", "startmenuexperiencehost",
    "shellexperiencehost", "textinputhost", "ctfmon", "conhost", "audiodg", "wudfhost",
    "spoolsv", "securityhealthservice", "msmpeng", "nissrv", "ollama", "ollama app",
    "ollama_llama_server", "llama-server", "kuldur", "claude", "launchd", "kernel_task",
    "loginwindow", "windowserver", "finder", "dock", "systemd", "init",
];

#[derive(Debug, Serialize)]
pub struct App {
    pub name: String,
    pub memory: u64,
    pub processes: usize,
    pub protected: bool,
}

fn app_name(raw: &str) -> String {
    let lower = raw.to_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

fn is_protected(name: &str, exe: Option<&Path>) -> bool {
    PROTECTED.contains(&name)
        || exe.is_some_and(|p| {
            let p = p.to_string_lossy().to_lowercase();
            p.starts_with("c:\\windows\\") || p.starts_with("/system/") || p.starts_with("/usr/sbin/")
        })
}

fn scan() -> Vec<(String, u64, sysinfo::Pid, bool)> {
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_memory()
            .with_exe(UpdateKind::OnlyIfNotSet),
    );
    let own = std::process::id();
    system
        .processes()
        .values()
        .map(|p| {
            let name = app_name(&p.name().to_string_lossy());
            let protected = p.pid().as_u32() == own || is_protected(&name, p.exe());
            (name, p.memory(), p.pid(), protected)
        })
        .collect()
}

/// Programs using the most memory, grouped by name (a browser is one entry).
pub fn heavy_apps() -> Vec<App> {
    let mut groups = std::collections::HashMap::<String, App>::new();
    for (name, memory, _, protected) in scan() {
        let app = groups.entry(name.clone()).or_insert(App {
            name,
            memory: 0,
            processes: 0,
            protected: false,
        });
        app.memory += memory;
        app.processes += 1;
        app.protected |= protected;
    }
    let mut apps: Vec<App> = groups
        .into_values()
        .filter(|a| a.memory >= 80 * 1024 * 1024)
        .collect();
    apps.sort_by_key(|a| std::cmp::Reverse(a.memory));
    apps.truncate(15);
    apps
}

#[derive(Debug, Serialize)]
pub struct CloseReport {
    pub asked: usize,
    /// Programs that were still running a few seconds later.
    pub still_open: Vec<String>,
    pub freed: u64,
}

/// Ask programs to close the polite way (the same as clicking their close
/// button), so they can offer to save. Nothing is force-killed.
pub async fn close_apps(names: &[String]) -> CloseReport {
    let wanted: Vec<String> = names.iter().map(|n| app_name(n)).collect();
    let before = ram().used;
    let targets: Vec<_> = tokio::task::spawn_blocking(scan)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|(name, _, _, protected)| !protected && wanted.contains(name))
        .collect();
    for (_, _, pid, _) in &targets {
        let mut command = if cfg!(windows) {
            let mut c = tokio::process::Command::new("taskkill");
            c.arg("/PID").arg(pid.as_u32().to_string());
            c
        } else {
            let mut c = tokio::process::Command::new("kill");
            c.arg("-TERM").arg(pid.as_u32().to_string());
            c
        };
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let _ = tokio::time::timeout(Duration::from_secs(3), command.status()).await;
    }
    tokio::time::sleep(Duration::from_secs(4)).await;
    let remaining = tokio::task::spawn_blocking(scan).await.unwrap_or_default();
    let mut still_open: Vec<String> = wanted
        .iter()
        .filter(|w| remaining.iter().any(|(n, ..)| &n == w && targets.iter().any(|t| &t.0 == *w)))
        .cloned()
        .collect();
    still_open.dedup();
    CloseReport {
        asked: targets.len(),
        still_open,
        freed: before.saturating_sub(ram().used),
    }
}

/// Make Ollama drop every model from memory right now.
pub async fn unload_models(host: &str) -> usize {
    let loaded = loaded_models(host).await;
    let Ok(client) = crate::http_builder()
        .timeout(Duration::from_secs(10))
        .build()
    else {
        return 0;
    };
    let mut count = 0;
    for model in &loaded {
        let sent = client
            .post(format!("{}/api/generate", host.trim_end_matches('/')))
            .json(&serde_json::json!({"model": model.name, "keep_alive": 0}))
            .send()
            .await;
        if sent.is_ok_and(|r| r.status().is_success()) {
            count += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nvidia_smi_output() {
        let meter = parse_vram("2461, 8188\n").unwrap();
        assert_eq!(meter.used, 2461 * 1024 * 1024);
        assert_eq!(meter.total, 8188 * 1024 * 1024);
        assert!(parse_vram("N/A, N/A").is_none());
    }

    #[test]
    fn system_programs_and_kuldur_are_never_offered() {
        assert!(is_protected("explorer", None));
        assert!(is_protected("ollama", None));
        assert!(is_protected("whatever", Some(Path::new("C:\\Windows\\System32\\x.exe"))));
        assert!(!is_protected("chrome", Some(Path::new("C:\\Program Files\\Chrome\\chrome.exe"))));
        assert_eq!(app_name("Chrome.EXE"), "chrome");
        assert!(heavy_apps().iter().all(|a| a.memory > 0));
    }

    #[test]
    fn reads_this_machine() {
        let ram = ram();
        assert!(ram.total > 0 && ram.used <= ram.total);
        assert!(disk(Path::new(".")).is_some_and(|d| d.total > 0));
    }
}
