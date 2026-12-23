use std::{
    collections::{HashMap, HashSet},
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use axum::{
    body::Body,
    Json, Router,
    extract::{
        DefaultBodyLimit, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{
        HeaderMap, StatusCode,
        header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE},
    },
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use rust_embed::RustEmbed;
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle};
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::{
    agent::run_agent_with,
    config::Config,
    events::Event,
    factory::build_sandbox_at,
    model::{ChatClient, client_for},
    permissions::Level,
    sandbox::Sandbox,
    store::{Chat, Entry, Store},
    runtime_root,
};

mod api;
mod upload;
mod watch;
pub use upload::FOLDER as ATTACHMENTS;

#[derive(RustEmbed)]
#[folder = "frontend/"]
struct Frontend;

async fn embedded_frontend(uri: axum::http::Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let Some(file) = Frontend::get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let content_type = match Path::new(path).extension().and_then(|value| value.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    };
    ([(CONTENT_TYPE, content_type)], Body::from(file.data)).into_response()
}

const SESSION_COOKIE: &str = "kuldur_session";

#[derive(Clone)]
struct AuthState {
    required: bool,
    token_hash: Option<[u8; 32]>,
    sessions: Arc<Mutex<HashSet<String>>>,
}

impl AuthState {
    fn local() -> Self {
        Self {
            required: false,
            token_hash: None,
            sessions: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    fn protected(token: &str) -> Result<Self> {
        if token.chars().count() < 16 {
            bail!("KULDUR_AUTH_TOKEN must contain at least 16 characters");
        }
        Ok(Self {
            required: true,
            token_hash: Some(Sha256::digest(token.as_bytes()).into()),
            sessions: Arc::new(Mutex::new(HashSet::new())),
        })
    }

    fn token_matches(&self, token: &str) -> bool {
        let Some(expected) = self.token_hash else {
            return !self.required;
        };
        let candidate: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        expected
            .iter()
            .zip(candidate)
            .fold(0_u8, |difference, (left, right)| {
                difference | (left ^ right)
            })
            == 0
    }

    fn authenticated(&self, headers: &HeaderMap) -> bool {
        if !self.required {
            return true;
        }
        let Some(session) = cookie(headers, SESSION_COOKIE) else {
            return false;
        };
        self.sessions
            .lock()
            .is_ok_and(|sessions| sessions.contains(session))
    }
}

#[derive(Clone)]
pub struct AppState {
    config: Arc<Config>,
    sandbox: Arc<tokio::sync::RwLock<Arc<Sandbox>>>,
    permissions_gate: Arc<tokio::sync::RwLock<()>>,
    client: Arc<dyn ChatClient>,
    allowed_origins: Arc<Vec<String>>,
    root: Arc<PathBuf>,
    auth: AuthState,
    store: Arc<Store>,
    /// One model turn at a time across every window.
    busy: Arc<tokio::sync::Semaphore>,
    setup_jobs: Arc<crate::setup::Jobs>,
    /// Live seeing and listening; off until the owner starts it.
    watch: Arc<crate::watch::Hub>,
}

impl AppState {
    fn new(config: Config, address: SocketAddr, root: PathBuf, auth: AuthState) -> Result<Self> {
        let sandbox = build_sandbox_at(&config, &root)?;
        let client = client_for(&config)?;
        let port = address.port();
        let mut origins = vec![
            format!("http://127.0.0.1:{port}"),
            format!("http://localhost:{port}"),
        ];
        if address.is_ipv6() {
            origins.push(format!("http://[::1]:{port}"));
        }
        Ok(Self {
            config: Arc::new(config),
            sandbox: Arc::new(tokio::sync::RwLock::new(Arc::new(sandbox))),
            permissions_gate: Arc::new(tokio::sync::RwLock::new(())),
            client,
            store: Arc::new(Store::new(root.join("data"))),
            busy: Arc::new(tokio::sync::Semaphore::new(1)),
            setup_jobs: Arc::default(),
            watch: Arc::default(),
            allowed_origins: Arc::new(origins),
            root: Arc::new(root),
            auth,
        })
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum PermissionLevel {
    Off,
    Ask,
    Allow,
}

impl From<Level> for PermissionLevel {
    fn from(level: Level) -> Self {
        match level {
            Level::Off => Self::Off,
            Level::Ask => Self::Ask,
            Level::Allow => Self::Allow,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct AreaPermissions {
    terminal: PermissionLevel,
    git: PermissionLevel,
    web: PermissionLevel,
    downloads: PermissionLevel,
    /// Left out by older clients, which must not switch it on.
    #[serde(default = "level_off")]
    desktop: PermissionLevel,
}

fn level_off() -> PermissionLevel {
    PermissionLevel::Off
}

#[derive(Debug, Deserialize, Serialize)]
struct FolderPermissions {
    path: String,
    read: PermissionLevel,
    write: PermissionLevel,
    delete: PermissionLevel,
}

#[derive(Debug, Deserialize, Serialize)]
struct PermissionsDocument {
    auto_approve: bool,
    areas: AreaPermissions,
    folders: Vec<FolderPermissions>,
}

impl PermissionsDocument {
    fn from_sandbox(sandbox: &Sandbox) -> Self {
        let permissions = &sandbox.permissions;
        Self {
            auto_approve: permissions.auto_approve,
            areas: AreaPermissions {
                terminal: permissions.terminal.into(),
                git: permissions.git.into(),
                web: permissions.web.into(),
                downloads: permissions.downloads.into(),
                desktop: permissions.desktop.into(),
            },
            folders: permissions
                .folders
                .iter()
                .map(|folder| FolderPermissions {
                    path: folder.path.display().to_string(),
                    read: folder.read.into(),
                    write: folder.write.into(),
                    delete: folder.delete.into(),
                })
                .collect(),
        }
    }

    fn validate(&self) -> Result<()> {
        if self.folders.is_empty() {
            bail!("at least one folder rule is required");
        }
        if self.folders.len() > 64 {
            bail!("no more than 64 folder rules are allowed");
        }
        for folder in &self.folders {
            let path = folder.path.trim();
            if path.is_empty() {
                bail!("folder paths cannot be empty");
            }
            if path.chars().count() > 4096 || path.contains('\0') {
                bail!("folder path is invalid or too long");
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct LoginRequest {
    token: String,
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMessage {
    Chat {
        text: String,
        #[serde(default = "default_role")]
        role: String,
        /// Saved chat to continue. Without one the conversation is not stored.
        #[serde(default)]
        chat_id: Option<String>,
        /// "auto" (or absent), "fast", "balanced" or "deep" for this message.
        #[serde(default)]
        model: Option<String>,
        /// Send along what Live has seen and heard.
        #[serde(default)]
        live: bool,
    },
    Cancel,
    /// Owner takes over (true) or returns (false) control of Kuldur's browser window.
    Takeover {
        on: bool,
    },
    ConfirmResponse {
        id: String,
        approved: bool,
    },
}

fn default_role() -> String {
    "agent".into()
}

struct ConfirmationBroker {
    pending: Mutex<HashMap<String, std::sync::mpsc::SyncSender<bool>>>,
    events: mpsc::UnboundedSender<Event>,
    disconnected: AtomicBool,
}

impl ConfirmationBroker {
    fn new(events: mpsc::UnboundedSender<Event>) -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
            events,
            disconnected: AtomicBool::new(false),
        }
    }

    fn request(&self, action: &str, reason: &str, human_required: bool) -> bool {
        if self.disconnected.load(Ordering::Relaxed) {
            return false;
        }
        let id = Uuid::new_v4().to_string();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(id.clone(), tx);
        } else {
            return false;
        }
        if self
            .events
            .send(Event::ConfirmRequest {
                id: id.clone(),
                action: action.into(),
                reason: reason.into(),
                human_required,
            })
            .is_err()
        {
            self.remove(&id);
            return false;
        }
        let answer = rx.recv_timeout(Duration::from_secs(300)).unwrap_or(false);
        self.remove(&id);
        answer
    }

    fn respond(&self, id: &str, approved: bool) {
        let sender = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(id));
        if let Some(sender) = sender {
            let _ = sender.send(approved);
        }
    }

    fn remove(&self, id: &str) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(id);
        }
    }

    fn disconnect(&self) {
        self.disconnected.store(true, Ordering::Relaxed);
        self.reject_pending();
    }

    fn reject_pending(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            for (_, sender) in pending.drain() {
                let _ = sender.send(false);
            }
        }
    }
}

pub fn router(state: AppState, frontend: impl AsRef<Path>) -> Router {
    let _ = frontend;
    Router::new()
        .route("/api/health", get(health))
        .route("/api/auth", get(auth_status))
        .route("/api/login", post(login))
        .route(
            "/api/permissions",
            get(get_permissions).put(put_permissions),
        )
        .route("/api/library", get(api::library))
        .route("/api/info", get(api::info))
        .route("/api/usage", get(api::usage))
        .route("/api/setup", get(api::setup_status))
        .route("/api/setup/{id}", post(api::setup_start))
        .route("/api/models", get(api::models_status).put(api::models_save))
        .route("/api/models/pull", post(api::models_pull))
        .route("/api/models/delete", post(api::models_delete))
        .route("/api/models/unload", post(api::models_unload))
        .route("/api/browser", get(api::browser_status).put(api::browser_set_path))
        .route("/api/browser/open", post(api::browser_open))
        .route("/api/browser/fury", get(api::fury_profiles).post(api::fury_create))
        .route("/api/memory/apps", get(api::memory_apps))
        .route("/api/memory/close", post(api::memory_close))
        .route("/api/update", get(api::check_update).post(api::install_update))
        .route("/api/chats", post(api::create_chat))
        .route(
            "/api/chats/{id}",
            get(api::get_chat)
                .put(api::rename_chat)
                .delete(api::delete_chat),
        )
        .route("/api/chats/{id}/files", post(upload::attach))
        .route("/api/projects", post(api::create_project))
        .route(
            "/api/projects/{id}",
            put(api::update_project).delete(api::delete_project),
        )
        .route(
            "/api/transcribe",
            post(api::transcribe).layer(DefaultBodyLimit::max(12 * 1024 * 1024)),
        )
        .route("/ws", get(websocket_upgrade))
        .route("/ws/browser", get(browser_view_upgrade))
        .route("/ws/live", get(watch::upgrade))
        .route("/api/live/windows", get(watch::windows))
        .fallback(embedded_frontend)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn health() -> Json<Value> {
    Json(json!({"status":"ok", "service":"kuldur"}))
}

async fn auth_status(State(state): State<AppState>, headers: HeaderMap) -> Json<Value> {
    Json(json!({
        "required": state.auth.required,
        "authenticated": state.auth.authenticated(&headers),
    }))
}

async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<LoginRequest>,
) -> Response {
    if !origin_allowed(&headers, &state.allowed_origins) {
        return (StatusCode::FORBIDDEN, "origin is not allowed").into_response();
    }
    if !state.auth.required {
        return StatusCode::NO_CONTENT.into_response();
    }
    if !state.auth.token_matches(&request.token) {
        return (StatusCode::UNAUTHORIZED, "invalid access token").into_response();
    }
    let session = Uuid::new_v4().to_string();
    let Ok(mut sessions) = state.auth.sessions.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    sessions.insert(session.clone());
    drop(sessions);
    let mut response = StatusCode::NO_CONTENT.into_response();
    if let Ok(value) =
        format!("{SESSION_COOKIE}={session}; HttpOnly; SameSite=Strict; Path=/; Max-Age=86400")
            .parse()
    {
        response.headers_mut().insert(SET_COOKIE, value);
    }
    response
}

async fn get_permissions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<PermissionsDocument>, (StatusCode, String)> {
    authorize(&state, &headers)?;
    let sandbox = state.sandbox.read().await;
    Ok(Json(PermissionsDocument::from_sandbox(&sandbox)))
}

async fn put_permissions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(document): Json<PermissionsDocument>,
) -> Result<Json<PermissionsDocument>, (StatusCode, String)> {
    authorize(&state, &headers)?;
    if !origin_allowed(&headers, &state.allowed_origins) {
        return Err((StatusCode::FORBIDDEN, "origin is not allowed".into()));
    }
    document
        .validate()
        .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    let _gate = state
        .permissions_gate
        .clone()
        .try_write_owned()
        .map_err(|_| {
            (
                StatusCode::CONFLICT,
                "wait for the active Kuldur turn to finish before saving permissions".into(),
            )
        })?;
    let yaml = serde_yaml_ng::to_string(&document)
        .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    let config_dir = state.root.join("config");
    fs::create_dir_all(&config_dir)
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    let permissions_path = config_dir.join("permissions.yaml");
    let candidate_path = config_dir.join(format!(".permissions-{}.tmp", Uuid::new_v4()));
    fs::write(&candidate_path, &yaml)
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    let validation = crate::permissions::Permissions::load(
        &candidate_path,
        &state.root,
        &state.config.workspace_dir,
        &state.config.allowed_dirs,
    );
    let _ = fs::remove_file(&candidate_path);
    validation.map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;

    let previous = fs::read(&permissions_path).ok();
    fs::write(&permissions_path, &yaml)
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    let replacement = match build_sandbox_at(&state.config, &state.root) {
        Ok(sandbox) => sandbox,
        Err(error) => {
            if let Some(previous) = previous {
                let _ = fs::write(&permissions_path, previous);
            } else {
                let _ = fs::remove_file(&permissions_path);
            }
            return Err((StatusCode::BAD_REQUEST, error.to_string()));
        }
    };
    if let Some(audit) = &replacement.audit {
        audit.record(json!({
            "event": "permissions_update",
            "source": "owner_web_ui",
            "folder_count": replacement.permissions.folders.len(),
            "auto_approve": replacement.permissions.auto_approve,
            "desktop": format!("{:?}", replacement.permissions.desktop).to_lowercase(),
        }));
    }
    let response = PermissionsDocument::from_sandbox(&replacement);
    *state.sandbox.write().await = Arc::new(replacement);
    Ok(Json(response))
}

fn authorize(state: &AppState, headers: &HeaderMap) -> Result<(), (StatusCode, String)> {
    if state.auth.authenticated(headers) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, "authentication required".into()))
    }
}

async fn websocket_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    if !origin_allowed(&headers, &state.allowed_origins) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !state.auth.authenticated(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(ws
        .on_upgrade(move |socket| websocket_session(socket, state))
        .into_response())
}

/// The live browser view on the Research tab: frames out, the owner's input in.
async fn browser_view_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    if !origin_allowed(&headers, &state.allowed_origins) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !state.auth.authenticated(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(ws.on_upgrade(browser_view_session).into_response())
}

async fn browser_view_session(socket: WebSocket) {
    let (mut socket_tx, mut socket_rx) = socket.split();
    let (first, mut feed) = crate::live::subscribe();
    for message in first {
        if socket_tx.send(Message::Text(message.to_string().into())).await.is_err() {
            return;
        }
    }
    loop {
        tokio::select! {
            outgoing = feed.recv() => match outgoing {
                Ok(message) => {
                    if socket_tx.send(Message::Text(message.to_string().into())).await.is_err() {
                        break;
                    }
                }
                // A slow viewer skips frames rather than falling behind.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
            incoming = socket_rx.next() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    let Ok(message) = serde_json::from_str::<Value>(&text) else { continue };
                    if let Err(error) = crate::live::input(&message).await {
                        let reply = json!({"type": "error", "message": error}).to_string();
                        if socket_tx.send(Message::Text(reply.into())).await.is_err() {
                            break;
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
}

fn origin_allowed(headers: &HeaderMap, allowed: &[String]) -> bool {
    let Some(origin) = headers.get(ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    if allowed
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(origin.trim_end_matches('/')))
    {
        return true;
    }
    let Some(host) = headers.get(HOST).and_then(|value| value.to_str().ok()) else {
        return false;
    };
    [format!("http://{host}"), format!("https://{host}")]
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(origin.trim_end_matches('/')))
}

/// Open workbench windows. The desktop launcher quits Kuldur when this stays 0.
static UI_CONNECTIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn ui_connections() -> usize {
    UI_CONNECTIONS.load(Ordering::SeqCst)
}

struct ConnectionCount;

impl ConnectionCount {
    fn new() -> Self {
        UI_CONNECTIONS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for ConnectionCount {
    fn drop(&mut self) {
        UI_CONNECTIONS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Load the everyday model in the background so the first reply is quick.
fn warm_up(state: &AppState) {
    // A running turn is using the model already.
    if state.busy.available_permits() == 0 {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let desktop = state.sandbox.read().await.permissions.desktop != Level::Off;
        crate::models::warm(&state.config, &state.root, state.client.as_ref(), desktop).await;
    });
}

async fn websocket_session(socket: WebSocket, state: AppState) {
    warm_up(&state);
    let _counted = ConnectionCount::new();
    let (mut socket_tx, mut socket_rx) = socket.split();
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<Event>();
    let broker = Arc::new(ConfirmationBroker::new(event_tx.clone()));
    let writer = tokio::spawn(async move {
        while let Some(event) = event_rx.recv().await {
            let Ok(payload) = serde_json::to_string(&event) else {
                continue;
            };
            if socket_tx.send(Message::Text(payload.into())).await.is_err() {
                break;
            }
        }
    });
    let history = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
    let mut active: Option<JoinHandle<()>> = None;
    let mut cancellation: Option<Arc<AtomicBool>> = None;

    while let Some(incoming) = socket_rx.next().await {
        if active.as_ref().is_some_and(JoinHandle::is_finished) {
            if let Some(done) = active.take() {
                let _ = done.await;
            }
            cancellation = None;
        }
        let message = match incoming {
            Ok(Message::Text(text)) => serde_json::from_str::<ClientMessage>(&text),
            Ok(Message::Close(_)) | Err(_) => break,
            Ok(_) => continue,
        };
        let message = match message {
            Ok(message) => message,
            Err(error) => {
                let _ = event_tx.send(Event::Error {
                    message: format!("invalid client message: {error}"),
                });
                continue;
            }
        };
        match message {
            ClientMessage::Chat {
                text,
                role,
                chat_id,
                model,
                live,
            } => {
                if active.is_some() {
                    let _ = event_tx.send(Event::Error {
                        message:
                            "a turn is already running; cancel it before sending another message"
                                .into(),
                    });
                    continue;
                }
                let text = text.trim().to_string();
                if text.is_empty() || text.chars().count() > 20_000 {
                    let _ = event_tx.send(Event::Error {
                        message: "message must contain 1–20,000 characters".into(),
                    });
                    continue;
                }
                let mut role = if role == "coder" { "coder" } else { "agent" }.to_string();
                let Ok(permit) = state.busy.clone().try_acquire_owned() else {
                    let _ = event_tx.send(Event::Error {
                        message: "Kuldur is busy in another chat; one job runs at a time".into(),
                    });
                    let _ = event_tx.send(Event::Done {
                        reason: "busy".into(),
                    });
                    continue;
                };
                let store = state.store.clone();
                let mut chat: Option<Chat> = None;
                let mut instructions = String::new();
                if let Some(id) = chat_id {
                    match store.chat(&id) {
                        Ok(found) => {
                            if let Some(project) = &found.project_id {
                                instructions = store
                                    .projects()
                                    .unwrap_or_default()
                                    .into_iter()
                                    .find(|p| &p.id == project)
                                    .map(|p| p.instructions)
                                    .unwrap_or_default();
                            }
                            chat = Some(found);
                        }
                        Err(error) => {
                            let _ = event_tx.send(Event::Error {
                                message: error.to_string(),
                            });
                            let _ = event_tx.send(Event::Done {
                                reason: "error".into(),
                            });
                            continue;
                        }
                    }
                }
                if role == "agent" && state.config.backend == "ollama" {
                    let prefs = crate::models::Prefs::load(&state.root, &state.config);
                    let installed =
                        crate::setup::installed_models(&state.config.ollama_host).await;
                    let loaded = crate::system::loaded_names(&state.config.ollama_host).await;
                    let (tier, name) =
                        prefs.choose(&text, model.as_deref(), installed.as_deref(), &loaded);
                    let _ = event_tx.send(Event::ModelChoice {
                        tier: tier.name().into(),
                        model: name.clone(),
                    });
                    role = format!("model:{name}");
                }
                // Only for the model: the saved chat keeps the owner's words alone.
                let notes = if live { state.watch.notes(&text) } else { None };
                let cancel = Arc::new(AtomicBool::new(false));
                cancellation = Some(cancel.clone());
                let mut config = (*state.config).clone();
                config.project_instructions = instructions;
                let permissions_guard = state.permissions_gate.clone().read_owned().await;
                let sandbox = state.sandbox.read().await.clone();
                let client = state.client.clone();
                let history = history.clone();
                let events = event_tx.clone();
                let confirmations = broker.clone();
                active = Some(tokio::task::spawn_blocking(move || {
                    let _permissions_guard = permissions_guard;
                    let _permit = permit;
                    tokio::runtime::Handle::current().block_on(async move {
                        let mut connection_history = history.lock().await;
                        let mut chat_history = match &mut chat {
                            Some(chat) => {
                                chat.transcript.push(Entry {
                                    kind: "user".into(),
                                    text: text.clone(),
                                });
                                let _ = store.save_turn(chat);
                                Some(std::mem::take(&mut chat.history))
                            }
                            None => None,
                        };
                        let mut entries = Vec::<Entry>::new();
                        let mut emit = |event: Event| {
                            record(&mut entries, &event);
                            let done = matches!(event, Event::Done { .. });
                            if !done {
                                let _ = events.send(event);
                            }
                        };
                        let mut confirm = |action: &str, reason: &str, human_required: bool| {
                            confirmations.request(action, reason, human_required)
                        };
                        let _ = run_agent_with(
                            &text,
                            notes.as_deref(),
                            &mut emit,
                            &config,
                            &sandbox,
                            client.as_ref(),
                            chat_history.as_mut().unwrap_or(&mut *connection_history),
                            Some(&mut confirm),
                            Some(&cancel),
                            &role,
                        )
                        .await;
                        if let Some(mut chat) = chat {
                            chat.history = chat_history.unwrap_or_default();
                            chat.transcript.extend(entries);
                            if let Err(error) = store.save_turn(&chat) {
                                let _ = events.send(Event::Error {
                                    message: format!("could not save the chat: {error}"),
                                });
                            }
                        }
                        // Sent after saving so the page can refresh the chat list.
                        let _ = events.send(Event::Done {
                            reason: if cancel.load(Ordering::Relaxed) {
                                "cancelled".into()
                            } else {
                                "complete".into()
                            },
                        });
                    });
                }));
            }
            ClientMessage::Cancel => {
                if let Some(cancel) = &cancellation {
                    cancel.store(true, Ordering::Relaxed);
                }
                broker.reject_pending();
            }
            ClientMessage::Takeover { on } => crate::browser::set_takeover(on),
            ClientMessage::ConfirmResponse { id, approved } => broker.respond(&id, approved),
        }
    }
    if let Some(cancel) = cancellation {
        cancel.store(true, Ordering::Relaxed);
    }
    broker.disconnect();
    if let Some(mut active) = active
        && tokio::time::timeout(Duration::from_secs(2), &mut active)
            .await
            .is_err()
    {
        active.abort();
    }
    // The broker also holds a sender; release both so the writer can finish.
    drop(broker);
    drop(event_tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
}

/// Keep the readable parts of a turn for the saved transcript.
fn record(entries: &mut Vec<Entry>, event: &Event) {
    let (kind, text) = match event {
        Event::ChatToken { text } => {
            if let Some(last) = entries.last_mut()
                && last.kind == "assistant"
            {
                last.text.push_str(text);
                return;
            }
            ("assistant", text.clone())
        }
        Event::ToolCall { name, .. } => ("activity", name.clone()),
        Event::ToolResult { text, .. } if text.starts_with("ERROR") => ("error", text.clone()),
        Event::Error { message } => ("error", message.clone()),
        Event::StepLimit { steps } => (
            "error",
            format!("Kuldur stopped after {steps} tool steps."),
        ),
        _ => return,
    };
    entries.push(Entry {
        kind: kind.into(),
        text,
    });
}

pub async fn serve(config: Config, bind: &str, allow_lan: bool) -> Result<()> {
    let address: SocketAddr = bind
        .parse()
        .with_context(|| format!("invalid bind address {bind:?}"))?;
    let token = std::env::var("KULDUR_AUTH_TOKEN").ok();
    let auth = auth_for_bind(address, allow_lan, token.as_deref())?;
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("cannot bind {address}"))?;
    let actual = listener.local_addr()?;
    let root = runtime_root();
    let state = AppState::new(config, actual, root.clone(), auth)?;
    let frontend = root.join("frontend");
    warm_up(&state);
    println!("Kuldur web UI: http://{actual}");
    // Live needs to know whether a browser is on this computer.
    axum::serve(listener, router(state, frontend).into_make_service_with_connect_info::<SocketAddr>())
        .await
        .context("web server failed")
}

fn auth_for_bind(address: SocketAddr, allow_lan: bool, token: Option<&str>) -> Result<AuthState> {
    if address.ip().is_loopback() {
        return Ok(AuthState::local());
    }
    if !allow_lan {
        bail!("refusing non-loopback bind without --allow-lan");
    }
    AuthState::protected(token.context("KULDUR_AUTH_TOKEN is required for --allow-lan")?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, fs};

    use async_trait::async_trait;
    use tokio_tungstenite::{connect_async, tungstenite::Message as ClientWsMessage};

    use crate::model::{ChatResponse, ModelError, ToolCall};

    struct FakeClient {
        script: Mutex<VecDeque<Result<ChatResponse, ModelError>>>,
    }

    #[async_trait]
    impl ChatClient for FakeClient {
        async fn chat(
            &self,
            _messages: &[Value],
            _tools: &[Value],
            _role: &str,
            on_token: &mut (dyn FnMut(String) + Send),
            _cancel: Option<&AtomicBool>,
        ) -> Result<ChatResponse, ModelError> {
            let response = self.script.lock().unwrap().pop_front().unwrap();
            if let Ok(response) = &response
                && !response.text.is_empty()
            {
                on_token(response.text.clone());
            }
            response
        }
    }

    fn test_config(workspace: PathBuf) -> Config {
        Config {
            agent_model: "fake".into(),
            coder_model: "fake".into(),
            embed_model: "fake".into(),
            ollama_host: "http://127.0.0.1:11434".into(),
            max_context_tokens: 8192,
            brain_vault: workspace.clone(),
            skills_dir: workspace.clone(),
            workspace_dir: workspace.clone(),
            allowed_dirs: vec![workspace],
            confirm_risky: true,
            risky_patterns: vec![],
            max_steps: 6,
            command_timeout: 5,
            keep_alive: "30m".into(),
            backend: "ollama".into(),
            api_key: None,
            project_instructions: String::new(),
        }
    }

    pub(super) async fn start_test_server(
        workspace: PathBuf,
        script: Vec<Result<ChatResponse, ModelError>>,
    ) -> (SocketAddr, JoinHandle<()>) {
        start_test_server_with_auth(workspace, script, AuthState::local()).await
    }

    async fn start_test_server_with_auth(
        workspace: PathBuf,
        script: Vec<Result<ChatResponse, ModelError>>,
        auth: AuthState,
    ) -> (SocketAddr, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let config = test_config(workspace.clone());
        let root = workspace.parent().unwrap().to_path_buf();
        fs::create_dir_all(root.join("config")).unwrap();
        let sandbox =
            Sandbox::new(workspace.clone(), vec![workspace], vec![], true, None, None).unwrap();
        let state = AppState {
            store: Arc::new(Store::new(root.join("data"))),
            busy: Arc::new(tokio::sync::Semaphore::new(1)),
            setup_jobs: Arc::default(),
            watch: Arc::default(),
            config: Arc::new(config),
            sandbox: Arc::new(tokio::sync::RwLock::new(Arc::new(sandbox))),
            permissions_gate: Arc::new(tokio::sync::RwLock::new(())),
            client: Arc::new(FakeClient {
                script: Mutex::new(script.into()),
            }),
            allowed_origins: Arc::new(vec![format!("http://127.0.0.1:{}", address.port())]),
            root: Arc::new(root),
            auth,
        };
        let app = router(state, PathBuf::from(crate::ROOT).join("frontend"));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
        });
        (address, task)
    }

    /// A state without a running server, rooted in a temporary folder.
    pub(super) fn test_state(root: &Path) -> AppState {
        let workspace = root.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        AppState::new(
            test_config(workspace),
            "127.0.0.1:0".parse().unwrap(),
            root.to_path_buf(),
            AuthState::local(),
        )
        .unwrap()
    }

    #[test]
    fn client_protocol_is_tagged_and_defaults_role() {
        let message: ClientMessage =
            serde_json::from_str(r#"{"type":"chat","text":"hello"}"#).unwrap();
        assert!(
            matches!(message, ClientMessage::Chat { text, role, .. } if text == "hello" && role == "agent")
        );
        let message: ClientMessage =
            serde_json::from_str(r#"{"type":"confirm_response","id":"1","approved":true}"#)
                .unwrap();
        assert!(
            matches!(message, ClientMessage::ConfirmResponse { id, approved } if id == "1" && approved)
        );
    }

    #[test]
    fn browser_origins_are_restricted_to_local_ui() {
        let allowed = vec![
            "http://127.0.0.1:8765".into(),
            "http://localhost:8765".into(),
        ];
        let mut headers = HeaderMap::new();
        assert!(origin_allowed(&headers, &allowed));
        headers.insert(ORIGIN, "http://localhost:8765".parse().unwrap());
        assert!(origin_allowed(&headers, &allowed));
        headers.insert(ORIGIN, "https://evil.example".parse().unwrap());
        assert!(!origin_allowed(&headers, &allowed));
        headers.insert(HOST, "kuldur.lan:8765".parse().unwrap());
        headers.insert(ORIGIN, "http://kuldur.lan:8765".parse().unwrap());
        assert!(origin_allowed(&headers, &allowed));
    }

    #[test]
    fn lan_requires_explicit_opt_in_and_a_strong_token() {
        let loopback: SocketAddr = "127.0.0.1:8765".parse().unwrap();
        assert!(!auth_for_bind(loopback, false, None).unwrap().required);
        let lan: SocketAddr = "0.0.0.0:8765".parse().unwrap();
        assert!(auth_for_bind(lan, false, None).is_err());
        assert!(auth_for_bind(lan, true, None).is_err());
        assert!(auth_for_bind(lan, true, Some("too-short")).is_err());
        let auth = auth_for_bind(lan, true, Some("sixteen-characters-or-more")).unwrap();
        assert!(auth.required);
        assert!(auth.token_matches("sixteen-characters-or-more"));
        assert!(!auth.token_matches("sixteen-characters-or-less"));
    }

    #[test]
    fn authenticated_sessions_use_http_only_cookie_values() {
        let auth = AuthState::protected("sixteen-characters-or-more").unwrap();
        let session = "session-id".to_string();
        auth.sessions.lock().unwrap().insert(session.clone());
        let mut headers = HeaderMap::new();
        assert!(!auth.authenticated(&headers));
        headers.insert(
            COOKIE,
            format!("other=x; {SESSION_COOKIE}={session}")
                .parse()
                .unwrap(),
        );
        assert!(auth.authenticated(&headers));
    }

    #[test]
    fn confirmation_disconnect_fails_closed() {
        let (events, _receiver) = mpsc::unbounded_channel();
        let broker = ConfirmationBroker::new(events);
        broker.disconnect();
        assert!(!broker.request("delete x", "delete is ask", true));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn websocket_streams_chat_tokens_and_done() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let (address, server) = start_test_server(
            workspace,
            vec![Ok(ChatResponse {
                text: "hello from Kuldur".into(),
                calls: vec![],
                ..Default::default()
            })],
        )
        .await;
        let (mut socket, _) = connect_async(format!("ws://{address}/ws")).await.unwrap();
        socket
            .send(ClientWsMessage::Text(
                r#"{"type":"chat","text":"hello"}"#.into(),
            ))
            .await
            .unwrap();
        let events = tokio::time::timeout(Duration::from_secs(5), async {
            let mut events = Vec::new();
            while let Some(Ok(message)) = socket.next().await {
                let ClientWsMessage::Text(text) = message else {
                    continue;
                };
                let event: Event = serde_json::from_str(&text).unwrap();
                let done = matches!(event, Event::Done { .. });
                events.push(event);
                if done {
                    break;
                }
            }
            events
        })
        .await
        .unwrap();
        assert!(
            events.iter().any(
                |event| matches!(event, Event::ChatToken { text } if text == "hello from Kuldur")
            )
        );
        assert!(matches!(events.last(), Some(Event::Done { reason }) if reason == "complete"));
        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn release_binary_serves_embedded_workbench() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let (address, server) = start_test_server(workspace, vec![]).await;
        let response = reqwest::get(format!("http://{address}/"))
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(
            response.headers().get(CONTENT_TYPE).unwrap(),
            "text/html; charset=utf-8"
        );
        let body = response.text().await.unwrap();
        assert!(body.contains("<title>Kuldur</title>"));
        assert!(body.contains("data-page=\"updates\""));
        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn websocket_confirmation_decline_preserves_file() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let keep = workspace.join("keep.txt");
        fs::write(&keep, "keep").unwrap();
        let (address, server) = start_test_server(
            workspace,
            vec![
                Ok(ChatResponse {
                    text: String::new(),
                    calls: vec![ToolCall {
                        name: "delete_file".into(),
                        arguments: json!({"path":"keep.txt"}),
                    }],
                    ..Default::default()
                }),
                Ok(ChatResponse {
                    text: "not deleted".into(),
                    calls: vec![],
                    ..Default::default()
                }),
            ],
        )
        .await;
        let (mut socket, _) = connect_async(format!("ws://{address}/ws")).await.unwrap();
        socket
            .send(ClientWsMessage::Text(
                r#"{"type":"chat","text":"Delete keep.txt"}"#.into(),
            ))
            .await
            .unwrap();
        let saw_decline = tokio::time::timeout(Duration::from_secs(5), async {
            let mut saw_decline = false;
            while let Some(Ok(message)) = socket.next().await {
                let ClientWsMessage::Text(text) = message else {
                    continue;
                };
                let event: Event = serde_json::from_str(&text).unwrap();
                match event {
                    Event::ConfirmRequest { id, .. } => {
                        socket
                            .send(ClientWsMessage::Text(
                                json!({"type":"confirm_response", "id":id, "approved":false})
                                    .to_string()
                                    .into(),
                            ))
                            .await
                            .unwrap();
                    }
                    Event::ToolResult { text, .. } if text.contains("declined") => {
                        saw_decline = true;
                    }
                    Event::Done { .. } => break,
                    _ => {}
                }
            }
            saw_decline
        })
        .await
        .unwrap();
        assert!(saw_decline);
        assert!(keep.exists());
        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn saved_chat_keeps_transcript_after_a_turn() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let (address, server) = start_test_server(
            workspace,
            vec![Ok(ChatResponse {
                text: "hello back".into(),
                calls: vec![],
                ..Default::default()
            })],
        )
        .await;
        let client = crate::http_builder().build().unwrap();
        let base = format!("http://{address}");
        let created: Value = client
            .post(format!("{base}/api/chats"))
            .json(&serde_json::json!({"project_id": null}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = created["id"].as_str().unwrap();
        let (mut socket, _) = connect_async(format!("ws://{address}/ws")).await.unwrap();
        let chat = serde_json::json!({"type":"chat","text":"hello","chat_id":id});
        socket
            .send(ClientWsMessage::Text(chat.to_string().into()))
            .await
            .unwrap();
        while let Some(Ok(message)) = socket.next().await {
            if message.to_text().unwrap().contains(r#""type":"done""#) {
                break;
            }
        }
        let saved: Value = client
            .get(format!("{base}/api/chats/{id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved["title"], "hello");
        assert_eq!(saved["transcript"][0]["kind"], "user");
        assert_eq!(saved["transcript"][1]["text"], "hello back");

        let cross_site = client
            .post(format!("{base}/api/projects"))
            .header("origin", "https://evil.example")
            .json(&serde_json::json!({"name":"x"}))
            .send()
            .await
            .unwrap();
        assert_eq!(cross_site.status(), 403);
        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn owner_api_validates_saves_and_reloads_permissions() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let (address, server) = start_test_server(workspace.clone(), vec![]).await;
        let client = crate::http_builder().build().unwrap();
        let url = format!("http://{address}/api/permissions");
        let initial: PermissionsDocument = client
            .get(&url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(!initial.folders.is_empty());

        let updated = PermissionsDocument {
            auto_approve: true,
            areas: AreaPermissions {
                terminal: PermissionLevel::Ask,
                git: PermissionLevel::Allow,
                web: PermissionLevel::Off,
                downloads: PermissionLevel::Ask,
                desktop: PermissionLevel::Off,
            },
            folders: vec![FolderPermissions {
                path: workspace.display().to_string(),
                read: PermissionLevel::Allow,
                write: PermissionLevel::Ask,
                delete: PermissionLevel::Off,
            }],
        };
        let saved: PermissionsDocument = client
            .put(&url)
            .json(&updated)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(saved.auto_approve);
        assert!(matches!(saved.areas.terminal, PermissionLevel::Ask));
        assert!(matches!(saved.folders[0].write, PermissionLevel::Ask));
        let yaml = fs::read_to_string(temp.path().join("config/permissions.yaml")).unwrap();
        assert!(yaml.contains("auto_approve: true"));
        assert!(yaml.contains("terminal: ask"));
        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn protected_server_issues_session_before_owner_api_access() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let token = "a-strong-local-token";
        let (address, server) =
            start_test_server_with_auth(workspace, vec![], AuthState::protected(token).unwrap())
                .await;
        let client = crate::http_builder().build().unwrap();
        let permissions_url = format!("http://{address}/api/permissions");
        assert_eq!(
            client.get(&permissions_url).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let login_response = client
            .post(format!("http://{address}/api/login"))
            .json(&json!({"token": token}))
            .send()
            .await
            .unwrap();
        assert_eq!(login_response.status(), StatusCode::NO_CONTENT);
        let session_cookie = login_response
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let response = client
            .get(&permissions_url)
            .header(COOKIE, session_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        server.abort();
    }
}
