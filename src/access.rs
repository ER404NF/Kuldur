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

/// The home folder a path was meant to be in. The model cannot see the user's
/// name, so it guesses: `/Users/user/Desktop`, `/home/me`, `C:\Users\You` or
/// `/Desktop`. Such a place does not exist, and creating it is refused by the
/// system whatever the owner allowed (error 13). None when the path is fine.
pub fn at_home(raw: &str) -> Option<PathBuf> {
    meant_home(raw, &home()?)
}

fn meant_home(raw: &str, home: &Path) -> Option<PathBuf> {
    let raw = raw.trim().trim_matches('"');
    if let Some(rest) = ["$HOME", "${HOME}", "%USERPROFILE%"].iter().find_map(|name| raw.strip_prefix(name)) {
        return (rest.is_empty() || rest.starts_with(['/', '\\']))
            .then(|| home.join(rest.trim_start_matches(['/', '\\'])));
    }
    let path = Path::new(raw);
    let mut bases = vec![home.parent()?.to_path_buf()];
    if !cfg!(windows) {
        bases.extend(["/Users", "/home"].map(PathBuf::from));
    }
    for base in bases {
        let Ok(below) = path.strip_prefix(&base) else { continue };
        let mut parts = below.components();
        let Some(user) = parts.next() else { continue };
        // A folder that exists belongs to someone; the system decides about it.
        // macOS has an empty /home that cannot hold anything.
        if !base.join(user).exists() {
            return Some(home.join(parts.as_path()));
        }
    }
    let below = path.strip_prefix("/").ok().filter(|_| !cfg!(windows))?;
    let first = below.components().next()?;
    let usual = ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Movies"];
    (usual.iter().any(|name| first.as_os_str() == *name) && !Path::new("/").join(first).exists())
        .then(|| home.join(below))
}

/// The first guessed home folder in a command, with the real one.
pub fn guessed_home(command: &str) -> Option<(String, PathBuf)> {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:^|[\s"'=(])((?:/Users|/home|[a-z]:[\\/]Users)[\\/][^\\/\s"';|&)]+)"#).unwrap()
    });
    let home = home()?;
    PLACE.captures_iter(command).find_map(|found| {
        let place = &found[1];
        meant_home(place, &home).map(|real| (place.to_string(), real))
    })
}

/// Why the system itself refused, in words that lead to a way out.
pub fn explain(error: &std::io::Error) -> String {
    if error.kind() != std::io::ErrorKind::PermissionDenied {
        return error.to_string();
    }
    if cfg!(target_os = "macos") && error.raw_os_error() == Some(1) {
        return format!(
            "macOS did not let Kuldur use that folder ({error}). Kuldur's own permissions are not the reason. Tell the user: open System Settings, Privacy & Security, Files and Folders, switch Kuldur on for that folder, then quit and reopen Kuldur"
        );
    }
    let home = home().map(|home| format!(" The user's own folders are in {}.", home.display()));
    format!(
        "the system does not let this user write or read there ({error}). Kuldur's own permissions are not the reason.{}",
        home.unwrap_or_default()
    )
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
    fn a_guessed_home_folder_becomes_the_real_one() {
        let temp = tempfile::tempdir().unwrap();
        let users = dunce::canonicalize(temp.path()).unwrap();
        let home = users.join("anna");
        std::fs::create_dir_all(home.join("Desktop")).unwrap();
        std::fs::create_dir_all(users.join("Shared")).unwrap();
        let meant = |path: &Path| meant_home(&path.to_string_lossy(), &home);
        assert_eq!(meant(&users.join("user/Desktop/a.txt")), Some(home.join("Desktop/a.txt")));
        assert_eq!(meant(&users.join("<your name>/Desktop")), Some(home.join("Desktop")));
        assert_eq!(meant_home("$HOME/Desktop/a.txt", &home), Some(home.join("Desktop/a.txt")));
        // Real places stay what they are.
        for real in ["anna/Desktop/a.txt", "Shared/a.txt"] {
            assert_eq!(meant(&users.join(real)), None, "{real}");
        }
        for other in ["notes.txt", "Desktop/a.txt", "~/Desktop/a.txt", "$HOMEWORK/a", "/opt/x"] {
            assert_eq!(meant_home(other, &home), None, "{other}");
        }
        if !cfg!(windows) {
            assert_eq!(meant_home("/Users/nobody-here/Desktop/a", &home), Some(home.join("Desktop/a")));
            assert_eq!(meant_home("/Desktop/a", &home), Some(home.join("Desktop/a")));
        }
    }

    #[test]
    fn a_command_with_a_guessed_home_folder_is_noticed() {
        let users = home().unwrap().parent().unwrap().to_path_buf();
        let ghost = users.join("nobody-here").join("Desktop");
        let (guess, real) = guessed_home(&format!("mkdir \"{}\"", ghost.display())).unwrap();
        assert!(guess.ends_with("nobody-here"));
        assert_eq!(real, home().unwrap());
        assert_eq!(guessed_home(&format!("ls {}", home().unwrap().display())), None);
        assert_eq!(guessed_home("cargo test"), None);
    }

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
