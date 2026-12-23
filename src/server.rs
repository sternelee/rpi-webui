use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{Html, IntoResponse},
    routing::get,
    Router,
};
use std::{path::PathBuf, sync::Arc};
use tower_http::services::ServeDir;

/// Supplemental UI preferences only (pin/archive/tags); native transcripts on
/// disk remain the source of the session list. Kept separate from rpi-webui's
/// `~/.rpi-webui/sessions.json` so the two apps never clobber each other.
pub fn default_registry_path() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".rpi-webui")
        .join("sessions.json")
}

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub project: PathBuf,
    /// Additional roots explicitly made available to the browser.
    pub projects: Vec<PathBuf>,
    pub projects_root: Option<PathBuf>,
    /// Web assets are independent of the agent's working directory.
    pub assets: Option<PathBuf>,
    pub rpi_bin: PathBuf,
    pub bind: String,
    pub port: u16,
    /// Optional Host allowlist; RPI_WEB_ALLOWED_HOSTS takes precedence.
    pub allowed_hosts: Option<Vec<String>>,
    /// Optional `--session-dir` forwarded to the native host.
    pub session_dir: Option<PathBuf>,
    /// A local Host v1 Unix socket for all Web sessions.
    pub local_host_socket: Option<PathBuf>,
    /// Where the bridge remembers session ids across restarts.
    pub registry: PathBuf,
    /// Idle timeout for live native hosts, in seconds. Zero/None disables it.
    pub session_timeout_seconds: Option<u64>,
    /// Ask a bounded native child for smart session names.
    ///
    /// Off by default: each name is one extra model call, so enabling it is an
    /// explicit choice through `autoName: true` or `--auto-name`.
    pub auto_name: bool,
    /// Discover projects and sessions directly from the native session root.
    pub native_catalog: bool,
    /// Reach this workspace through an outbound relay (see `relay.rs`).
    pub relay: Option<crate::relay::RelayConfig>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            project: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            projects: Vec::new(),
            projects_root: None,
            assets: None,
            rpi_bin: PathBuf::from("rpi"),
            bind: "127.0.0.1".into(),
            port: 3030,
            allowed_hosts: None,
            session_dir: None,
            local_host_socket: None,
            registry: default_registry_path(),
            session_timeout_seconds: Some(30 * 60),
            auto_name: false,
            native_catalog: true,
            relay: None,
        }
    }
}

#[derive(Clone)]
struct FrontendState {
    config: Option<Arc<AppConfig>>,
}
pub async fn run(config: AppConfig) -> Result<(), Box<dyn std::error::Error>> {
    run_with_host_area(config, None).await
}

/// Run Web with a native area selection. An empty selection uses the default area.
pub async fn run_with_host_area(
    config: AppConfig,
    area: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    run_until(config, area, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}

pub(crate) async fn run_until(
    config: AppConfig,
    host_area: Option<String>,
    stop: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), Box<dyn std::error::Error>> {
    if config.local_host_socket.is_some() && host_area.is_some() {
        return Err("localHostSocket and hostArea cannot be enabled together".into());
    }
    // Route service-manager shutdown through the same drain as Ctrl+C and the
    // extension lifecycle callback, while native session owners are still alive.
    #[cfg(unix)]
    let stop = async move {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = stop => {},
                _ = terminate.recv() => {},
            }
        } else {
            stop.await;
        }
    };
    let socket = config.local_host_socket.clone();
    let update_routes = crate::updates::routes(Arc::new(config.clone()));
    let suggestion_routes = crate::prompt_suggest::routes(Arc::new(config.clone()));
    let frontend = frontend(Some(config.clone()))
        .merge(update_routes)
        .merge(suggestion_routes);
    let http = rpi_httpcore::AppConfig {
        service_name: "rpi-webui",
        service_version: Some(env!("CARGO_PKG_VERSION")),
        project: config.project.clone(),
        projects: config.projects.clone(),
        projects_root: config.projects_root.clone(),
        rpi_bin: config.rpi_bin.clone(),
        bind: config.bind.clone(),
        port: config.port,
        allowed_hosts: config.allowed_hosts.clone(),
        session_dir: config.session_dir.clone(),
        registry: config.registry.clone(),
        session_timeout_seconds: config.session_timeout_seconds,
        admission_limit: 64,
        auto_name: config.auto_name,
        native_catalog: config.native_catalog,
        extra_allowed_hosts: config
            .relay
            .as_ref()
            .map(crate::relay::RelayConfig::public_hosts)
            .unwrap_or_default(),
    };
    let on_listen = move |info: rpi_httpcore::Listening| {
        println!(
            "{}",
            crate::startup::page(info.address, &config, &info.hosts, info.password_enabled)
        );
        // Remote access dials out, so it starts once the listener is bound: the
        // relay has to replay requests into a real port, and an unreachable
        // relay must never keep the local workspace from starting.
        if let Some(relay) = config.relay.clone() {
            let server = loopback_target(info.address);
            tokio::spawn(crate::relay::serve(
                std::sync::Arc::new(relay),
                server,
                std::future::pending(),
            ));
        }
    };
    rpi_httpcore::serve_until_with_client_tools(
        http,
        frontend,
        on_listen,
        stop,
        host_area.as_deref(),
        socket,
        crate::web_docs::CLIENT_TOOLS,
    )
    .await
    .map_err(|error| error as Box<dyn std::error::Error>)
}
/// The address the relay replays requests into: a wildcard listener answers on
/// loopback, and an explicitly bound address answers where it is bound.
fn loopback_target(address: std::net::SocketAddr) -> std::net::SocketAddr {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    let ip = match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    SocketAddr::new(ip, address.port())
}

pub(crate) fn frontend(config: Option<AppConfig>) -> Router {
    let router = match &config {
        Some(config) => {
            let files = ServeDir::new(asset_root(config).join("assets"));
            let files = if config.assets.is_none() {
                files.fallback(get(crate::assets::asset))
            } else {
                files.fallback(get(|| async { StatusCode::NOT_FOUND }))
            };
            Router::new().nest_service("/assets", files)
        }
        None => Router::new().nest("/assets", Router::new().fallback(get(crate::assets::asset))),
    };
    router
        .route("/", get(index))
        .route("/favicon.svg", get(favicon))
        // `public/` files land in the bundle root, and the installed-app
        // metadata is linked from `index.html` at `/`, so it needs its own
        // route instead of the `/assets` mount.
        .route("/manifest.webmanifest", get(manifest))
        .route("/sw.js", get(service_worker))
        .route("/manifest-icon-192.png", get(manifest_icon_192))
        .route("/manifest-icon-512.png", get(manifest_icon_512))
        .route("/manifest-icon-maskable.png", get(manifest_icon_maskable))
        .with_state(FrontendState {
            config: config.map(Arc::new),
        })
}

fn asset_root(config: &AppConfig) -> PathBuf {
    if let Some(path) = &config.assets {
        return path.clone();
    }
    let executable = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.join("assets")));
    let candidates = [
        executable,
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets")),
        Some(config.project.join("packages/rpi-webui/assets")),
        Some(config.project.join("assets")),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|p| p.join("index.html").is_file())
        .unwrap_or_else(|| config.project.join("packages/rpi-webui/assets"))
}
async fn index(State(state): State<FrontendState>) -> axum::response::Response {
    // Read the bundle manifest on each request so a frontend rebuild does not
    // require recompiling the Rust server. The embedded copy is the fallback
    // for a binary shipped without its `assets/` directory.
    let html = match &state.config {
        Some(config) => tokio::fs::read_to_string(asset_root(config).join("index.html"))
            .await
            .ok(),
        None => None,
    }
    .unwrap_or_else(|| crate::assets::index_html().to_owned());
    // The manifest names content-hashed bundles. A cached HTML from a previous
    // install points at old hash filenames, so a rebuilt/replaced extension
    // must never be served from cache.
    (
        [(header::CACHE_CONTROL, "no-store, must-revalidate")],
        Html(html),
    )
        .into_response()
}

/// A root-level bundle file (`public/`): served from the external assets
/// directory when there is one, otherwise from the embedded inventory.
async fn bundle_file(
    state: &FrontendState,
    name: &str,
    mime: &'static str,
) -> axum::response::Response {
    if let Some(config) = &state.config {
        match tokio::fs::read(asset_root(config).join(name)).await {
            Ok(bytes) => return ([(header::CONTENT_TYPE, mime)], bytes).into_response(),
            Err(_) if config.assets.is_some() => return StatusCode::NOT_FOUND.into_response(),
            Err(_) => {}
        }
    }
    crate::assets::named(name, mime)
}

async fn manifest(State(state): State<FrontendState>) -> axum::response::Response {
    bundle_file(&state, "manifest.webmanifest", "application/manifest+json").await
}

async fn service_worker(State(state): State<FrontendState>) -> axum::response::Response {
    let mut response = bundle_file(&state, "sw.js", "text/javascript; charset=utf-8").await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-cache"),
    );
    response.headers_mut().insert(
        "service-worker-allowed",
        axum::http::HeaderValue::from_static("/"),
    );
    response
}

// Explicit routes, not a path parameter: the icon set is fixed by the manifest,
// so no requested name is ever turned into a bundle lookup.
async fn manifest_icon_192(State(state): State<FrontendState>) -> axum::response::Response {
    bundle_file(&state, "manifest-icon-192.png", "image/png").await
}

async fn manifest_icon_512(State(state): State<FrontendState>) -> axum::response::Response {
    bundle_file(&state, "manifest-icon-512.png", "image/png").await
}

async fn manifest_icon_maskable(State(state): State<FrontendState>) -> axum::response::Response {
    bundle_file(&state, "manifest-icon-maskable.png", "image/png").await
}

async fn favicon(State(state): State<FrontendState>) -> axum::response::Response {
    if let Some(config) = &state.config {
        match tokio::fs::read(asset_root(config).join("favicon.svg")).await {
            Ok(bytes) => return ([(header::CONTENT_TYPE, "image/svg+xml")], bytes).into_response(),
            Err(_) if config.assets.is_some() => return StatusCode::NOT_FOUND.into_response(),
            Err(_) => {}
        }
    }
    crate::assets::favicon().await
}
