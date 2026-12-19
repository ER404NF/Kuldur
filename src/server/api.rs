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
