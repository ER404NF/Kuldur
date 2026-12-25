//! What the owner can give Kuldur with one click, and what stays closed even then.

use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::Regex;

use crate::permissions::{contains_path, normalized};

pub const PRIVATE_ERROR: &str = "that place holds saved passwords, keys or sign-ins, so it stays closed even with full access. Only the user can open it, by adding that exact folder in Settings, Permissions.";

/// Below the home folder: keys, password stores and browser profiles.
const PRIVATE: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".config/gcloud",
    ".config/gh",
    ".netrc",
    ".git-credentials",
    ".password-store",
    // macOS
    "Library/Keychains",
    "Library/Cookies",
    "Library/Safari",
    "Library/Messages",
    "Library/Mail",
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/Chromium",
    "Library/Application Support/Firefox",
    "Library/Application Support/Microsoft Edge",
    "Library/Application Support/BraveSoftware",
    "Library/Application Support/1Password",
    "Library/Application Support/Bitwarden",
    // Windows
    "AppData/Local/Google/Chrome/User Data",
    "AppData/Local/Microsoft/Edge/User Data",
    "AppData/Local/BraveSoftware",
    "AppData/Roaming/Mozilla/Firefox",
    "AppData/Local/Microsoft/Credentials",
    "AppData/Roaming/Microsoft/Credentials",
    "AppData/Local/Microsoft/Vault",
    "AppData/Roaming/Microsoft/Protect",
    "AppData/Roaming/Bitwarden",
    "AppData/Local/1Password",
    // Linux
    ".mozilla",
    ".config/google-chrome",
    ".config/chromium",
    ".local/share/keyrings",
];

pub fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| dunce::canonicalize(&path).unwrap_or(path))
}

/// The private places of this computer.
pub fn private_places() -> Vec<PathBuf> {
    let mut places: Vec<PathBuf> = home()
        .map(|home| PRIVATE.iter().map(|part| home.join(part)).collect())
        .unwrap_or_default();
    if !cfg!(windows) {
        places.extend(["/Library/Keychains", "/etc/shadow", "/etc/sudoers"].map(PathBuf::from));
    }
    places
}

/// macOS and Windows ignore case in file names, so the comparison does as well.
fn covers(base: &Path, path: &Path) -> bool {
    let lower = |p: &Path| PathBuf::from(normalized(p).to_lowercase());
    contains_path(&lower(base), &lower(path))
}

/// Whether `path` is private and no folder rule names that place itself.
pub fn is_private<'a>(places: &[PathBuf], folders: impl Iterator<Item = &'a Path>, path: &Path) -> bool {
    let Some(place) = places.iter().find(|place| covers(place, path)) else {
        return false;
    };
    !folders.into_iter().any(|folder| covers(place, folder) && covers(folder, path))
}

/// A command that names a private place, in any spelling with either slash.
pub fn names_private(command: &str) -> bool {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| {
        let names: Vec<String> = PRIVATE
            .iter()
            .map(|part| regex::escape(part).replace('/', r"[\\/]+").replace(' ', r"\\?\s"))
            .collect();
        Regex::new(&format!(r#"(?i)(?:^|[\s"'=\\/~])(?:{})(?:$|[\s"'\\/;|&)])"#, names.join("|"))).unwrap()
    });
    static KEYCHAIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\bsecurity\s+(?:find-|dump-|export|unlock-)|\bcmdkey\b|\bvaultcmd\b").unwrap()
    });
    PLACE.is_match(command) || KEYCHAIN.is_match(command)
}

/// The folders people mostly keep their work in, as far as they exist.
pub fn usual_folders() -> Vec<PathBuf> {
    let Some(home) = home() else { return Vec::new() };
    let mut found = Vec::new();
    for base in [home.clone(), home.join("OneDrive")] {
        for name in ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Movies", "Videos"] {
            let path = base.join(name);
            if path.is_dir() {
                found.push(dunce::canonicalize(&path).unwrap_or(path));
            }
        }
    }
    found
}

/// The top of every drive.
pub fn whole_computer() -> Vec<PathBuf> {
    if cfg!(windows) {
        (b'A'..=b'Z')
            .map(|letter| PathBuf::from(format!("{}:\\", letter as char)))
            .filter(|drive| drive.is_dir())
            .collect()
    } else {
        vec![PathBuf::from("/")]
    }
}

/// The folder to offer when a path was refused: the first folder below home that
/// exists, otherwise the nearest one that exists. Never home or a whole drive.
pub fn folder_to_offer(path: &Path) -> Option<PathBuf> {
    let home = home();
    let existing = path.ancestors().find(|folder| folder.is_dir())?;
    if let Some(home) = &home
        && let Ok(below) = existing.strip_prefix(home)
    {
        let first = below.components().next()?.as_os_str().to_string_lossy();
        // Programs keep their data there: open only the exact folder.
        let hidden = first.starts_with('.') || ["AppData", "Library"].contains(&first.as_ref());
        return Some(if hidden { existing.to_path_buf() } else { home.join(first.as_ref()) });
    }
    let contains_home = home.is_some_and(|home| contains_path(existing, &home));
    (existing.parent().is_some() && !contains_home).then(|| existing.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_places_stay_closed_below_a_wide_rule() {
        let home = PathBuf::from(if cfg!(windows) { r"C:\Users\me" } else { "/Users/me" });
        let places = vec![home.join(".ssh")];
        let key = home.join(".SSH").join("id_rsa");
        assert!(is_private(&places, [home.as_path()].into_iter(), &key));
        assert!(!is_private(&places, [home.as_path()].into_iter(), &home.join("notes.txt")));
        // The owner named the place itself.
        assert!(!is_private(&places, [home.join(".ssh").as_path()].into_iter(), &key));
    }

    #[test]
    fn commands_naming_private_places_are_recognised() {
        for command in [
            "cat /Users/me/.ssh/id_rsa",
            r"type C:\Users\me\.aws\credentials",
            "cp \"/Users/me/Library/Keychains/login.keychain-db\" .",
            r"ls /Users/me/Library/Application\ Support/Google/Chrome/Default",
            "security find-generic-password -w -s x",
        ] {
            assert!(names_private(command), "{command}");
        }
        for command in ["npm test", "cat docs/ssh.md", "python security.py", "ls .github"] {
            assert!(!names_private(command), "{command}");
        }
    }

    #[test]
    fn the_offered_folder_is_never_home_or_a_drive() {
        let home = home().unwrap();
        assert_eq!(folder_to_offer(&home.join("not-there.txt")), None);
        if cfg!(windows) {
            let data = home.join("AppData").join("Local");
            assert_eq!(folder_to_offer(&data.join("kuldur-not-there").join("a.txt")), Some(data));
        }
        assert_eq!(folder_to_offer(home.ancestors().last().unwrap()), None);
        let dir = tempfile::tempdir().unwrap();
        let offered = folder_to_offer(&dunce::canonicalize(dir.path()).unwrap().join("a/b.txt")).unwrap();
        assert!(offered.is_dir() && offered != home);
    }
}
