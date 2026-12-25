//! Owner-only HTTP API: chats, projects, usage and dictation.
//! None of these are agent tools.

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, authorize, origin_allowed};
use crate::{store::Project, system, voice::Whisper};
use crate::updater;

type ApiResult<T> = Result<Json<T>, (StatusCode, String)>;

/// Writes need a session and a same-origin request.
fn owner(state: &AppState, headers: &HeaderMap) -> Result<(), (StatusCode, String)> {
    authorize(state, headers)?;
    if !origin_allowed(headers, &state.allowed_origins) {
        return Err((StatusCode::FORBIDDEN, "origin is not allowed".into()));
    }
    Ok(())
}

fn bad(error: anyhow::Error) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, error.to_string())
}

pub async fn library(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    authorize(&state, &headers)?;
    Ok(Json(json!({
        "projects": state.store.projects().map_err(bad)?,
        "chats": state.store.chats().map_err(bad)?,
    })))
}

pub async fn info(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    authorize(&state, &headers)?;
    let config = &state.config;
    Ok(Json(json!({
        "model": config.agent_model,
        "backend": config.backend,
        "host": config.ollama_host,
        "context_tokens": config.max_context_tokens,
        "max_steps": config.max_steps,
        "command_timeout": config.command_timeout,
        "workspace": dunce::canonicalize(&config.workspace_dir)
            .unwrap_or_else(|_| config.workspace_dir.clone())
            .display()
            .to_string(),
        "desktop": crate::desktop::AVAILABLE,
        "usual_folders": crate::access::usual_folders(),
        "desktop_missing": crate::desktop::missing_permission(),
        "voice": Whisper::locate(&state.root).is_some(),
        "version": env!("CARGO_PKG_VERSION"),
    })))
}

pub async fn check_update(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<updater::UpdateInfo> {
    authorize(&state, &headers)?;
    Ok(Json(updater::check().await.map_err(bad)?))
}

pub async fn install_update(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<updater::UpdateInfo> {
    owner(&state, &headers)?;
    if state.busy.available_permits() == 0 {
        return Err((StatusCode::CONFLICT, "finish or interrupt the active turn first".into()));
    }
    let update = updater::download_and_launch().await.map_err(bad)?;
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        std::process::exit(0);
    });
    Ok(Json(update))
}

pub async fn usage(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<system::Usage> {
    authorize(&state, &headers)?;
    let ollama = (state.config.backend == "ollama").then_some(state.config.ollama_host.as_str());
    Ok(Json(system::usage(&state.root, ollama).await))
}

#[derive(Deserialize)]
pub struct NewChat {
    project_id: Option<String>,
}

pub async fn create_chat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<NewChat>,
) -> ApiResult<Value> {
    owner(&state, &headers)?;
    let chat = state.store.create_chat(request.project_id).map_err(bad)?;
    Ok(Json(json!({"id": chat.id})))
}

pub async fn get_chat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    authorize(&state, &headers)?;
    let chat = state.store.chat(&id).map_err(bad)?;
    super::warm_up(&state);
    Ok(Json(json!({
        "id": chat.id,
        "title": chat.title,
        "project_id": chat.project_id,
        "transcript": chat.transcript,
    })))
}

#[derive(Deserialize)]
pub struct Rename {
    title: String,
}

pub async fn rename_chat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<Rename>,
) -> ApiResult<Value> {
    owner(&state, &headers)?;
    state.store.rename_chat(&id, &request.title).map_err(bad)?;
    Ok(Json(json!({})))
}

pub async fn delete_chat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    owner(&state, &headers)?;
    state.store.delete_chat(&id).map_err(bad)?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
pub struct ProjectBody {
    name: String,
    #[serde(default)]
    instructions: String,
}

pub async fn create_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ProjectBody>,
) -> ApiResult<Project> {
    owner(&state, &headers)?;
    Ok(Json(state.store.create_project(&request.name).map_err(bad)?))
}

pub async fn update_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<ProjectBody>,
) -> ApiResult<Project> {
    owner(&state, &headers)?;
    let project = state
        .store
        .update_project(&id, &request.name, &request.instructions)
        .map_err(bad)?;
    Ok(Json(project))
}

pub async fn delete_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    owner(&state, &headers)?;
    state.store.delete_project(&id).map_err(bad)?;
    Ok(Json(json!({})))
}

pub async fn transcribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    audio: Bytes,
) -> ApiResult<Value> {
    owner(&state, &headers)?;
    let whisper = Whisper::locate(&state.root).ok_or((
        StatusCode::NOT_IMPLEMENTED,
        "dictation is not set up: add whisper-cli and ggml-base.bin to tools/whisper".to_string(),
    ))?;
    let text = whisper
        .transcribe(&audio, &state.root.join("data").join("tmp"))
        .await
        .map_err(bad)?;
    Ok(Json(json!({"text": text})))
}

pub async fn setup_status(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    authorize(&state, &headers)?;
    let status = crate::setup::status(&state.config, &state.root).await;
    Ok(Json(json!({"status": status, "job": state.setup_jobs.current()})))
}

pub async fn setup_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    owner(&state, &headers)?;
    state
        .setup_jobs
        .start(&id, state.config.clone(), state.root.as_ref().clone())
        .map_err(bad)?;
    Ok(Json(json!({})))
}

// ---- Models and memory (owner only; none of these are agent tools) ----

pub async fn models_status(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    authorize(&state, &headers)?;
    let config = &state.config;
    let prefs = crate::models::Prefs::load(&state.root, config);
    let ollama = config.backend == "ollama";
    let installed = if ollama {
        crate::setup::installed_models(&config.ollama_host).await
    } else {
        None
    };
    let usage = system::usage(&state.root, None).await;
    let have = installed.clone().unwrap_or_default();
    let suggestions: Vec<Value> = crate::models::SUGGESTIONS
        .iter()
        .map(|s| {
            json!({
                "name": s.name,
                "tier": s.tier.name(),
                "gigabytes": s.gigabytes,
                "note": s.note,
                "fit": crate::models::fit(s, usage.ram.total, usage.vram.as_ref().map(|v| v.total), usage.unified),
                "installed": crate::setup::has_model(&have, s.name),
            })
        })
        .collect();
    Ok(Json(json!({
        "backend": config.backend,
        "ollama_running": ollama.then(|| installed.is_some()),
        "prefs": prefs,
        "installed": have,
        "suggestions": suggestions,
        "vision": {
            "name": crate::senses::VISION_MODEL,
            "gigabytes": crate::senses::VISION_GIGABYTES,
            "installed": crate::setup::has_model(&have, crate::senses::VISION_MODEL),
            "in_use": crate::setup::has_model(&have, crate::senses::VISION_MODEL),
        },
        "machine": {
            "ram": usage.ram.total,
            "vram": usage.vram.as_ref().map(|v| v.total),
            "unified": usage.unified,
        },
        "job": state.setup_jobs.current(),
    })))
}

pub async fn models_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(prefs): Json<crate::models::Prefs>,
) -> ApiResult<Value> {
    owner(&state, &headers)?;
    prefs.save(&state.root).map_err(bad)?;
    Ok(Json(json!({"prefs": prefs})))
}

#[derive(Deserialize)]
pub struct ModelName {
    name: String,
}

pub async fn models_pull(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ModelName>,
) -> ApiResult<Value> {
    owner(&state, &headers)?;
    state
        .setup_jobs
        .start_pull(&request.name, state.config.clone())
        .map_err(bad)?;
    Ok(Json(json!({})))
}

pub async fn models_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ModelName>,
) -> ApiResult<Value> {
    owner(&state, &headers)?;
    if state.config.backend != "ollama" {
        return Err(bad(anyhow::anyhow!("models are managed by the llama.cpp server")));
    }
    if state.busy.available_permits() == 0 {
        return Err((StatusCode::CONFLICT, "finish or interrupt the active turn first".into()));
    }
    let prefs = crate::models::Prefs::load(&state.root, &state.config);
    if [&prefs.fast, &prefs.balanced, &prefs.deep].contains(&&request.name) {
        return Err(bad(anyhow::anyhow!(
            "it is chosen for a tier; pick another model for that tier first"
        )));
    }
    crate::setup::delete_model(&state.config.ollama_host, &request.name)
        .await
        .map_err(bad)?;
    Ok(Json(json!({})))
}

pub async fn models_unload(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    owner(&state, &headers)?;
    if state.config.backend != "ollama" {
        return Err(bad(anyhow::anyhow!("the llama.cpp server holds its own model")));
    }
    if state.busy.available_permits() == 0 {
        return Err((StatusCode::CONFLICT, "finish or interrupt the active turn first".into()));
    }
    let count = system::unload_models(&state.config.ollama_host).await;
    Ok(Json(json!({"unloaded": count})))
}

pub async fn memory_apps(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    authorize(&state, &headers)?;
    let apps = tokio::task::spawn_blocking(system::heavy_apps)
        .await
        .map_err(|e| bad(e.into()))?;
    Ok(Json(json!({"apps": apps})))
}

#[derive(Deserialize)]
pub struct CloseApps {
    names: Vec<String>,
}

pub async fn memory_close(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CloseApps>,
) -> ApiResult<system::CloseReport> {
    owner(&state, &headers)?;
    if request.names.is_empty() || request.names.len() > 15 {
        return Err(bad(anyhow::anyhow!("choose between 1 and 15 programs")));
    }
    Ok(Json(system::close_apps(&request.names).await))
}

pub async fn browser_status(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    authorize(&state, &headers)?;
    let choice = crate::browser::choice();
    Ok(Json(json!({
        "kind": crate::browser::kind(),
        "os": std::env::consts::OS,
        "available": crate::browser::available(),
        "executable": crate::browser::executable().map(|p| p.display().to_string()),
        "candidates": crate::browser::candidates().into_iter().map(|(label, path)| json!({"label": label, "path": path.display().to_string()})).collect::<Vec<_>>(),
        "fury_installed": crate::fury::agent().is_some(),
        "fury_profile": choice.fury_profile,
        "window": choice.window,
        "open": crate::browser::is_open().await,
        "takeover": crate::browser::takeover_active(),
    })))
}

pub async fn browser_open(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    owner(&state, &headers)?;
    crate::browser::open_window()
        .await
        .map_err(|e| bad(anyhow::anyhow!(e)))?;
    Ok(Json(json!({"open": true})))
}

#[derive(Deserialize)]
pub struct BrowserChoice {
    /// chrome, safari or fury. Absent: only the Chromium path changes.
    kind: Option<crate::browser::Kind>,
    path: Option<String>,
    fury_profile: Option<String>,
    /// Also show Chrome in a window of its own.
    window: Option<bool>,
}

pub async fn browser_set_path(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<BrowserChoice>,
) -> ApiResult<Value> {
    owner(&state, &headers)?;
    if let Some(on) = request.window {
        crate::browser::set_window(on).await.map_err(|e| bad(anyhow::anyhow!(e)))?;
        return Ok(Json(json!({})));
    }
    match request.kind {
        Some(kind) => crate::browser::set_choice(kind, request.fury_profile).await,
        None => {
            let result = crate::browser::set_executable(request.path.as_deref());
            crate::browser::shutdown().await;
            result
        }
    }
    .map_err(|e| bad(anyhow::anyhow!(e)))?;
    Ok(Json(json!({})))
}

pub async fn fury_profiles(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    owner(&state, &headers)?;
    if crate::fury::agent().is_none() {
        return Ok(Json(json!({"installed": false, "profiles": []})));
    }
    match crate::fury::profiles().await {
        Ok(profiles) => Ok(Json(json!({"installed": true, "profiles": profiles}))),
        Err(error) => Ok(Json(json!({"installed": true, "profiles": [], "error": error}))),
    }
}

#[derive(Deserialize)]
pub struct NewFuryProfile {
    name: String,
    proxy: Option<String>,
}

pub async fn fury_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<NewFuryProfile>,
) -> ApiResult<Value> {
    owner(&state, &headers)?;
    let id = crate::fury::create(&request.name, request.proxy.as_deref())
        .await
        .map_err(|e| bad(anyhow::anyhow!(e)))?;
    Ok(Json(json!({"id": id})))
}
