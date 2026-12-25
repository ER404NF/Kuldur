//! Where Kuldur.app keeps the owner's data: `~/KuldurData`, outside the app,
//! because installing a new version replaces everything inside the app.
//!
//! Version 0.3.0 and earlier kept it in the app. `packaging/macos/preinstall`
//! copies it out before an installer replaces the app; the first start copies
//! whatever is still inside. Nothing is ever overwritten or removed.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub const FOLDER: &str = "KuldurData";
/// Written once everything is copied. The installer script checks it as well.
const READY: &str = ".ready";

/// The data folder for the app whose own files are in `resources`.
pub fn prepare(resources: &Path, home: &Path) -> io::Result<PathBuf> {
    let data = home.join(FOLDER);
    let first = !data.join(READY).is_file();
    fs::create_dir_all(&data)?;
    if first {
        copy_missing(resources, &data)?;
        // Rules saved by an earlier version name the folders inside the app.
        let rules = data.join("config/permissions.yaml");
        if let Ok(text) = fs::read_to_string(&rules) {
            let moved = text.replace(&*resources.to_string_lossy(), &data.to_string_lossy());
            if moved != text {
                fs::write(&rules, moved)?;
            }
        }
        fs::write(data.join(READY), "")?;
    }
    // These belong to the version and are the only files replaced.
    for own in ["config/config.example.yaml", "tools/whisper/whisper-cli"] {
        let (from, to) = (resources.join(own), data.join(own));
        if from.is_file() && fs::read(&from)? != fs::read(&to).unwrap_or_default() {
            fs::create_dir_all(to.parent().unwrap_or(&data))?;
            let fresh = to.with_extension("new");
            fs::copy(&from, &fresh)?;
            fs::rename(&fresh, &to)?;
        }
    }
    Ok(data)
}

fn copy_missing(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_missing(&source, &target)?;
        } else if target.symlink_metadata().is_ok() {
            continue;
        } else if kind.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(fs::read_link(&source)?, &target)?;
        } else if kind.is_file() {
            // Complete or absent, also when this is interrupted.
            let part = to.join(".kuldur-copying");
            fs::copy(&source, &part)?;
            fs::rename(&part, &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_moves_out_of_the_app_once_and_nothing_is_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let (app, home) = (temp.path().join("Resources"), temp.path().join("home"));
        let put = |path: PathBuf, text: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        put(app.join("data/chats/a.json"), "chat");
        put(app.join("workspace/site/index.html"), "page");
        put(app.join("config/config.example.yaml"), "v1");
        put(app.join("config/permissions.yaml"), &format!("path: {}/workspace", app.display()));
        // Already rescued by the installer.
        put(home.join(FOLDER).join("workspace/site/index.html"), "newer");

        let data = prepare(&app, &home).unwrap();
        let read = |path: &str| fs::read_to_string(data.join(path)).unwrap();
        assert_eq!(read("data/chats/a.json"), "chat");
        assert_eq!(read("workspace/site/index.html"), "newer");
        assert_eq!(read("config/permissions.yaml"), format!("path: {}/workspace", data.display()));
        assert!(app.join("data/chats/a.json").exists());

        // Later starts bring no deleted file back, only the version's own files.
        fs::remove_file(data.join("data/chats/a.json")).unwrap();
        put(app.join("config/config.example.yaml"), "v2");
        prepare(&app, &home).unwrap();
        assert!(!data.join("data/chats/a.json").exists());
        assert_eq!(read("config/config.example.yaml"), "v2");
    }
}
