use std::{fs, path::Path};

use anyhow::Result;

use crate::{
    config::Config,
    permissions::{AuditLog, Permissions},
    runtime_root,
    sandbox::Sandbox,
};

pub fn build_sandbox(config: &Config) -> Result<Sandbox> {
    let root = runtime_root();
    build_sandbox_at(config, &root)
}

pub fn build_sandbox_at(config: &Config, root: &Path) -> Result<Sandbox> {
    fs::create_dir_all(&config.workspace_dir)?;
    let permissions = Permissions::load(
        &root.join("config/permissions.yaml"),
        root,
        &config.workspace_dir,
        &config.allowed_dirs,
    )?;
    Sandbox::new(
        config.workspace_dir.clone(),
        config.allowed_dirs.clone(),
        config.risky_patterns.clone(),
        config.confirm_risky,
        Some(permissions),
        Some(AuditLog::new(root.join("logs"))),
    )
}
