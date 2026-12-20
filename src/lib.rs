pub mod agent;
pub mod browser;
pub mod config;
pub mod events;
pub mod factory;
pub mod model;
pub mod permissions;
pub mod sandbox;
pub mod server;
pub mod models;
pub mod setup;
pub mod store;
pub mod system;
pub mod tools;
pub mod updater;
pub mod voice;

pub const ROOT: &str = env!("CARGO_MANIFEST_DIR");

/// Mutable installation data lives beside a packaged executable. Development
/// builds fall back to the checkout so `cargo run` keeps working.
pub fn runtime_root() -> std::path::PathBuf {
    if let Some(root) = std::env::var_os("KULDUR_ROOT") {
        return root.into();
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
        && parent.join("config/config.example.yaml").is_file()
    {
        return parent.to_path_buf();
    }
    std::path::PathBuf::from(ROOT)
}
