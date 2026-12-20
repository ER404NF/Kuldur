//! GitHub Releases update channel and self-replacement helper.

use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub available: bool,
    pub release_url: String,
    pub downloads_url: String,
    pub asset_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

fn repository() -> Result<String> {
    let value = std::env::var("KULDUR_UPDATE_REPOSITORY")
        .ok()
        .or_else(|| option_env!("KULDUR_UPDATE_REPOSITORY").map(str::to_string))
        .or_else(|| option_env!("GITHUB_REPOSITORY").map(str::to_string))
        .unwrap_or_default();
    let valid = value.split_once('/').is_some_and(|(owner, repo)| {
        !owner.is_empty()
            && !repo.is_empty()
            && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && repo
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    });
    if !valid {
        bail!("update repository is not configured; set KULDUR_UPDATE_REPOSITORY=owner/repo")
    }
    Ok(value)
}

fn platform_asset() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("kuldur-windows-x86_64.exe"),
        ("macos", "aarch64") => Some("kuldur-macos-aarch64"),
        ("macos", "x86_64") => Some("kuldur-macos-x86_64"),
        ("linux", "x86_64") => Some("kuldur-linux-x86_64"),
        _ => None,
    }
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(format!("Kuldur/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(180))
        .build()?)
}

async fn latest_release() -> Result<Release> {
    Ok(client()?
        .get(format!(
            "https://api.github.com/repos/{}/releases/latest",
            repository()?
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

fn version(value: &str) -> Result<Version> {
    Version::parse(value.trim_start_matches('v')).context("release tag is not semantic versioning")
}

pub async fn check() -> Result<UpdateInfo> {
    let repository = repository()?;
    let release = latest_release().await?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let latest = version(&release.tag_name)?;
    let asset_name = platform_asset().map(str::to_string);
    let (owner, repo) = repository.split_once('/').unwrap();
    Ok(UpdateInfo {
        current: current.to_string(),
        latest: latest.to_string(),
        available: latest > current
            && asset_name
                .as_ref()
                .is_some_and(|name| release.assets.iter().any(|asset| &asset.name == name)),
        release_url: release.html_url,
        downloads_url: format!("https://{owner}.github.io/{repo}/"),
        asset_name,
    })
}

fn checksum_for(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let digest = fields.next()?;
        let file = fields.next()?.trim_start_matches('*');
        (file == name
            && digest.len() == 64
            && digest.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| digest.to_ascii_lowercase())
    })
}

pub async fn download_and_launch() -> Result<UpdateInfo> {
    let repository = repository()?;
    let release = latest_release().await?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let latest = version(&release.tag_name)?;
    if latest <= current {
        bail!("Kuldur is already up to date")
    }
    let name = platform_asset().context("this operating system or CPU is not supported")?;
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.name == name)
        .context("this release has no update for the current platform")?;
    let sums = release
        .assets
        .iter()
        .find(|asset| asset.name == "SHA256SUMS.txt")
        .context("release checksums are missing")?;
    let client = client()?;
    let checksum_text = client
        .get(&sums.browser_download_url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let expected = checksum_for(&checksum_text, name).context("asset checksum is missing")?;
    let bytes = client
        .get(&asset.browser_download_url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    let actual = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if actual != expected {
        bail!("downloaded update failed its SHA-256 check")
    }

    let target = std::env::current_exe()?.canonicalize()?;
    let parent = target.parent().context("the executable has no parent folder")?;
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    let staged = parent.join(format!(".kuldur-update-{}{suffix}", latest));
    fs::write(&staged, &bytes).context("the install folder is not writable")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))?;
    }
    let restart_file = parent.join(format!(".kuldur-restart-{}.json", latest));
    let restart_args: Vec<String> = std::env::args().skip(1).collect();
    fs::write(&restart_file, serde_json::to_vec(&restart_args)?)?;
    let mut command = Command::new(&staged);
    command
        .args(["--finish-update", &target.to_string_lossy()])
        .args(["--wait-pid", &std::process::id().to_string()])
        .args(["--restart-file", &restart_file.to_string_lossy()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    command.spawn().context("could not start the update helper")?;
    let (owner, repo) = repository.split_once('/').unwrap();
    Ok(UpdateInfo {
        current: current.to_string(),
        latest: latest.to_string(),
        available: true,
        release_url: release.html_url,
        downloads_url: format!("https://{owner}.github.io/{repo}/"),
        asset_name: Some(name.to_string()),
    })
}

fn process_exists(pid: u32) -> bool {
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as i32, 0) == 0
    }
    #[cfg(windows)]
    {
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .creation_flags(0x0800_0000)
            .output()
            .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()))
    }
}

pub fn finish_update(target: &Path, wait_pid: u32, restart_file: &Path) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(90);
    while process_exists(wait_pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    if process_exists(wait_pid) {
        bail!("the previous Kuldur process did not exit")
    }
    let staged = std::env::current_exe()?;
    let replacement = target.with_extension("kuldur-new");
    fs::copy(&staged, &replacement)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o755))?;
    }
    if target.exists() {
        fs::remove_file(target)?;
    }
    fs::rename(&replacement, target)?;
    let args: Vec<String> = serde_json::from_slice(&fs::read(restart_file)?)?;
    let _ = fs::remove_file(restart_file);
    Command::new(target)
        .args(args)
        .current_dir(target.parent().unwrap_or_else(|| Path::new(".")))
        .spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_named_checksum_only() {
        let digest = "a".repeat(64);
        let text = format!("{}  kuldur-linux-x86_64\n{}  other\n", digest, "b".repeat(64));
        assert_eq!(checksum_for(&text, "kuldur-linux-x86_64"), Some(digest));
        assert_eq!(checksum_for(&text, "missing"), None);
    }

    #[test]
    fn release_versions_allow_v_prefix() {
        assert_eq!(version("v0.2.0").unwrap(), Version::new(0, 2, 0));
        assert!(version("latest").is_err());
    }
}
