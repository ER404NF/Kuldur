pub mod access;
pub mod agent;
pub mod browser;
pub mod config;
pub mod desktop;
pub mod documents;
pub mod events;
pub mod factory;
pub mod fury;
pub mod live;
pub mod media;
pub mod model;
pub mod permissions;
pub mod sandbox;
pub mod senses;
pub mod server;
pub mod models;
pub mod setup;
pub mod store;
pub mod system;
pub mod tools;
pub mod updater;
pub mod voice;
pub mod watch;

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
    mac_bundle().unwrap_or_else(|| ROOT.into())
}

/// The data folder inside Kuldur.app, when this program is the app's own.
pub fn mac_bundle() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok().filter(|_| cfg!(target_os = "macos"))?;
    let resources = exe.parent()?.parent()?.join("Resources");
    resources.join("config/config.example.yaml").is_file().then_some(resources)
}

/// Pick the TLS provider for https requests (updates, model downloads).
/// Safe to call more than once.
#[allow(deprecated)] // the replacement adds post-quantum suites we do not need
pub fn init_tls() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Every HTTP client starts here so https always has a TLS provider.
pub fn http_builder() -> reqwest::ClientBuilder {
    init_tls();
    reqwest::Client::builder()
}
pub mod work;
