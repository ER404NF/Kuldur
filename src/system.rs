//! Memory, disk and model-footprint readings for the usage meter.

use std::{path::Path, time::Duration};

use serde::Serialize;
use serde_json::Value;
use sysinfo::{Disks, MemoryRefreshKind, RefreshKind, System};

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

/// Models Ollama currently holds in memory. Empty for other backends.
async fn loaded_models(host: &str) -> Vec<LoadedModel> {
    let Ok(client) = reqwest::Client::builder()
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
    fn reads_this_machine() {
        let ram = ram();
        assert!(ram.total > 0 && ram.used <= ram.total);
        assert!(disk(Path::new(".")).is_some_and(|d| d.total > 0));
    }
}
