//! Outbound relay client for remote access.
//!
//! `rpi --web --relay=webui.example.com` dials **out** to a relay Worker and
//! keeps that socket open, so the workspace is reachable from anywhere without
//! a port forward, a VPN or a public address. Everything the browser sends
//! rides that one socket: HTTP requests, streamed responses (SSE) and
//! WebSockets.
//!
//! ```text
//! this server ──outbound WSS──▶ relay Worker (Durable Object) ◀──HTTPS/WSS── browser
//! ```
//!
//! The relay only routes: it addresses a tunnel by `sha256(token)`, never
//! stores a body, and holds no state beyond the frames in flight. Requests are
//! replayed into the loopback listener, so this file is a reverse proxy and the
//! router, security layer and session code stay untouched.
//!
//! The wire protocol is documented in `relay/README.md`; `relay/worker.mjs` is
//! the server half and must be changed with this file.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::{body::Bytes, header};
use hyper_util::rt::TokioIo;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fmt, fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot, Mutex},
};
use tokio_tungstenite::{
    tungstenite::{
        client::IntoClientRequest,
        http::{HeaderName, HeaderValue, Request as WsRequest, Uri},
        Message,
    },
    MaybeTlsStream, WebSocketStream,
};

/// Wire protocol version spoken by this client and `relay/worker.mjs`.
pub const PROTOCOL: u32 = 1;

/// Response body bytes per relay frame. Small enough for a Durable Object to
/// hold cheaply, large enough that a static bundle is a few hundred frames.
const CHUNK: usize = 32 * 1024;

/// A relay frame is capped at 32 MiB by Durable Object WebSockets; the base64
/// of a 23 MiB body already fills that, so the Relay Worker refuses more.
const MAX_BODY: usize = 23 * 1024 * 1024;

/// Reconnect ceiling: a sleeping laptop reconnects within half a minute.
const BACKOFF_MAX: Duration = Duration::from_secs(30);

const TOKEN_ENV: &str = "RPI_WEB_RELAY_TOKEN";
const ENDPOINT_ENV: &str = "RPI_WEB_RELAY";

/// Headers the relay consumes itself; forwarding them would corrupt the
/// loopback request (or the response the browser sees).
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
    "content-length",
];

/// Where this desktop is reachable through the relay.
///
/// `endpoint` is the public base (`https://webui.example.com`), `token` is the
/// per-desktop secret that appears once in the printed URL and that the relay
/// only ever sees as `sha256`.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayConfig {
    pub endpoint: String,
    pub token: String,
    /// Where the token lives, so the public URL survives a restart.
    pub token_path: PathBuf,
}

impl fmt::Debug for RelayConfig {
    /// Never let a debug print or a panic message leak the URL secret.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RelayConfig")
            .field("endpoint", &self.endpoint)
            .field("token", &"<redacted>")
            .field("token_path", &self.token_path)
            .finish()
    }
}

impl RelayConfig {
    /// Resolve an endpoint plus an explicit or persisted token.
    pub fn new(endpoint: &str, token: Option<&str>, token_path: PathBuf) -> Result<Self, String> {
        let endpoint = normalize_endpoint(endpoint)?;
        let token = match token.map(str::trim).filter(|value| !value.is_empty()) {
            Some(token) => validate_token(token)?.to_string(),
            None => load_or_create_token(&token_path)?,
        };
        Ok(Self {
            endpoint,
            token,
            token_path,
        })
    }

    /// The public authority the relay serves this workspace on.
    pub fn authority(&self) -> String {
        endpoint_authority(&self.endpoint).unwrap_or_default()
    }

    /// Authorities the local Host/Origin policy must admit, because the relay
    /// forwards the browser's own Host and Origin rather than rewriting them.
    pub fn public_hosts(&self) -> Vec<String> {
        let authority = self.authority().to_ascii_lowercase();
        if authority.is_empty() {
            return Vec::new();
        }
        let mut hosts = vec![authority.clone()];
        // A browser omits the port of an https:// URL, an endpoint may spell it.
        if let Some((host, port)) = authority.rsplit_once(':') {
            if port == "443" || port == "80" {
                hosts.push(host.to_string());
            }
        }
        hosts
    }

    /// `wss://<relay>/agent?th=…` — the socket this client keeps open.
    pub fn agent_url(&self) -> String {
        let socket = match self.scheme() {
            "https" => "wss",
            "http" => "ws",
            other => other,
        };
        let path = endpoint_path(&self.endpoint);
        format!(
            "{socket}://{}{path}/agent?th={}",
            self.authority(),
            self.token_hash()
        )
    }

    /// The link to open once the tunnel is up. The token rides the query string
    /// exactly once: the Worker swaps it for an HttpOnly cookie and redirects.
    pub fn public_url(&self) -> String {
        let path = endpoint_path(&self.endpoint);
        format!(
            "{}://{}{path}/?k={}",
            self.scheme(),
            self.authority(),
            self.token
        )
    }

    fn scheme(&self) -> &str {
        self.endpoint
            .split_once("://")
            .map(|(scheme, _)| scheme)
            .unwrap_or("https")
    }

    /// What the relay keys this tunnel by. The plaintext token never reaches it
    /// after this one hash.
    pub fn token_hash(&self) -> String {
        sha256_hex(&self.token)
    }
}

/// Accept `host`, `host:port`, or a full `https://…`/`wss://…` base URL.
fn normalize_endpoint(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("--relay needs a host, for example webui.example.com".into());
    }
    let base = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let (scheme, rest) = base
        .split_once("://")
        .ok_or("--relay needs a host, for example webui.example.com")?;
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "https" | "http" | "wss" | "ws") {
        return Err(format!(
            "--relay must be an https:// or http:// address, not {scheme}://"
        ));
    }
    if rest.is_empty() || rest.contains(['?', '#', '@']) {
        return Err(format!(
            "--relay must be a bare host or an https:// address, not {raw}"
        ));
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.chars().any(char::is_whitespace) {
        return Err(format!("--relay has no host: {raw}"));
    }
    let scheme = match scheme.as_str() {
        "wss" => "https",
        "ws" => "http",
        other => other,
    };
    let path = endpoint_path(&format!("{scheme}://{rest}"));
    Ok(format!("{scheme}://{authority}{path}"))
}

/// The path prefix a relay mounted under a sub-path needs (empty by default).
fn endpoint_path(endpoint: &str) -> String {
    let rest = endpoint
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(endpoint);
    let path = rest.find('/').map(|at| &rest[at..]).unwrap_or("");
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        String::new()
    } else {
        path.to_string()
    }
}

fn endpoint_authority(endpoint: &str) -> Option<String> {
    let rest = endpoint.split_once("://")?.1;
    let authority = rest.split('/').next()?;
    Some(authority.to_string())
}

fn validate_token(token: &str) -> Result<&str, String> {
    if !(16..=128).contains(&token.len())
        || !token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(
            "the relay token must be 16-128 characters of A-Z, a-z, 0-9, '-' or '_'".into(),
        );
    }
    Ok(token)
}

/// Read the persisted token, or mint one. 256 random bits so the URL alone is
/// not guessable; the file is `0600` because it is a password for this desktop.
fn load_or_create_token(path: &Path) -> Result<String, String> {
    if let Ok(text) = fs::read_to_string(path) {
        let token = text.trim().to_string();
        if validate_token(&token).is_ok() {
            return Ok(token);
        }
        return Err(format!(
            "{} does not hold a valid relay token; delete it to mint a new one",
            path.display()
        ));
    }
    let token = mint_token();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(mut file) => {
            use std::io::Write;
            writeln!(file, "{token}")
                .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
            Ok(token)
        }
        // Another instance won the race: use the token it persisted.
        Err(_) => {
            let text = fs::read_to_string(path)
                .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
            validate_token(text.trim())
                .map(str::to_string)
                .map_err(|error| format!("{}: {error}", path.display()))
        }
    }
}

/// 32 random bytes, hex. Two version-4 UUIDs give 244 bits of randomness from a
/// crate that is already a dependency, and both survive a copy-paste into a URL.
pub fn mint_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn sha256_hex(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Default location of the persisted relay token.
pub fn default_token_path() -> PathBuf {
    crate::server::default_registry_path()
        .parent()
        .map(|dir| dir.join("relay-token"))
        .unwrap_or_else(|| PathBuf::from("relay-token"))
}

/// Read `RPI_WEB_RELAY` / `RPI_WEB_RELAY_TOKEN`, so a shell profile can switch
/// remote access on without editing `webui.json`.
pub fn from_env() -> Option<(String, Option<String>)> {
    let endpoint = std::env::var(ENDPOINT_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())?;
    let token = std::env::var(TOKEN_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    Some((endpoint, token))
}

/// Read `RPI_WEB_RELAY_TOKEN`, so a shell profile can pin the URL secret
/// without editing `webui.json`.
pub fn token_from_env() -> Option<String> {
    std::env::var(TOKEN_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Sink = tokio::sync::Mutex<futures_util::stream::SplitSink<Socket, Message>>;

/// Everything both halves of one relay session share: the outbound socket and
/// what is in flight on it.
struct Session {
    out: Sink,
    /// Response bodies still being streamed, so `hcancel` can stop one.
    requests: StdMutex<HashMap<String, oneshot::Sender<()>>>,
    /// Bridged WebSocket ids mapped to the channel feeding their local socket.
    sockets: StdMutex<HashMap<String, mpsc::UnboundedSender<Message>>>,
    /// Ids whose browser closed while the local socket was still opening.
    /// Without this the desktop would finish opening and relay into a socket
    /// that no longer has a peer.
    closed_early: StdMutex<HashSet<String>>,
}

impl Session {
    async fn send(&self, frame: Value) -> bool {
        let mut out = self.out.lock().await;
        out.send(Message::Text(frame.to_string().into()))
            .await
            .is_ok()
    }

    async fn send_chunk(&self, id: &str, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return true;
        }
        self.send(json!({"t": "hchunk", "id": id, "b": BASE64.encode(bytes)}))
            .await
    }
}

/// Keep the tunnel up for as long as the server runs.
pub async fn serve(
    config: Arc<RelayConfig>,
    server: SocketAddr,
    stop: impl std::future::Future<Output = ()> + Send,
) {
    tokio::pin!(stop);
    let mut backoff = Duration::from_secs(1);
    loop {
        tokio::select! {
            _ = &mut stop => {
                println!("\n  Relay       Stopped");
                return;
            }
            outcome = connect(&config, server) => {
                match outcome {
                    Ok(()) => backoff = Duration::from_secs(1),
                    Err(message) => {
                        eprintln!("\n  Relay       {message}");
                    }
                }
            }
        }
        tokio::select! {
            _ = &mut stop => return,
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

/// One connection: register, then serve frames until the socket dies.
async fn connect(config: &RelayConfig, server: SocketAddr) -> Result<(), String> {
    let url = config.agent_url();
    let (socket, _) = tokio_tungstenite::connect_async(url.as_str())
        .await
        .map_err(|error| format!("cannot reach the relay: {error}"))?;
    let (sink, mut source) = socket.split();
    let session = Arc::new(Session {
        out: Mutex::new(sink),
        requests: StdMutex::new(HashMap::new()),
        sockets: StdMutex::new(HashMap::new()),
        closed_early: StdMutex::new(HashSet::new()),
    });
    let name = std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_else(|| config.authority());
    let mut register = json!({
        "t": "register",
        "tokenHash": config.token_hash(),
        "proto": PROTOCOL,
        "name": name,
        "ver": env!("CARGO_PKG_VERSION"),
    });
    if let Some(key) = registration_key() {
        register["key"] = Value::String(key);
    }
    if !session.send(register).await {
        return Err("the relay closed before registration".into());
    }
    // A tunnel with no traffic can look alive long after the path between here
    // and the relay died (a sleeping laptop, a NAT table expiry). A periodic
    // ping turns that into a prompt reconnect.
    let mut heartbeat = tokio::time::interval(Duration::from_secs(25));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat.tick().await;
    loop {
        let message = tokio::select! {
            _ = heartbeat.tick() => {
                let mut out = session.out.lock().await;
                if out.send(Message::Ping(b"rpi".to_vec().into())).await.is_err() {
                    break;
                }
                continue;
            }
            message = source.next() => message,
        };
        let Some(message) = message else {
            break;
        };
        let message = message.map_err(|error| format!("relay socket closed: {error}"))?;
        let text = match message {
            Message::Text(text) => text.to_string(),
            Message::Binary(bytes) => match String::from_utf8(bytes.to_vec()) {
                Ok(text) => text,
                Err(_) => continue,
            },
            Message::Ping(payload) => {
                let mut out = session.out.lock().await;
                let _ = out.send(Message::Pong(payload)).await;
                continue;
            }
            Message::Close(frame) => {
                // Another desktop took over this tunnel. Redialing right away
                // would just fight it, so report it and let the reconnect
                // backoff grow instead of resetting.
                if let Some(frame) = frame {
                    let code = u16::from(frame.code);
                    if code == 4000 {
                        return Err("replaced by another desktop using the same relay token".into());
                    }
                    if code != 1000 && code != 1001 {
                        return Err(format!(
                            "the relay closed the socket: {code} {}",
                            frame.reason
                        ));
                    }
                }
                break;
            }
            Message::Pong(_) | Message::Frame(_) => continue,
        };
        let frame: Value = match serde_json::from_str(&text) {
            Ok(frame) => frame,
            // A frame this build cannot parse is not a reason to drop a working
            // tunnel; the relay never depends on the client echoing anything.
            Err(_) => continue,
        };
        dispatch(&session, config, server, frame).await?;
    }
    Ok(())
}

/// `RPI_WEB_RELAY_KEY`, for a relay that requires a registration key so
/// strangers cannot open tunnels on it.
fn registration_key() -> Option<String> {
    std::env::var("RPI_WEB_RELAY_KEY")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

async fn dispatch(
    session: &Arc<Session>,
    config: &RelayConfig,
    server: SocketAddr,
    frame: Value,
) -> Result<(), String> {
    let id = text(&frame, "id").to_string();
    match text(&frame, "t") {
        "registered" => {
            println!(
                "\n  Relay       Connected\n  Public      {}",
                config.public_url()
            );
            Ok(())
        }
        "error" => Err(format!(
            "the relay refused this desktop: {}",
            text(&frame, "message")
        )),
        "hreq" => {
            let (cancel, cancelled) = oneshot::channel();
            session
                .requests
                .lock()
                .expect("relay state")
                .insert(id.clone(), cancel);
            let session = Arc::clone(session);
            tokio::spawn(async move {
                forward_http(session, server, frame, cancelled).await;
            });
            Ok(())
        }
        "hcancel" => {
            if let Some(cancel) = session.requests.lock().expect("relay state").remove(&id) {
                let _ = cancel.send(());
            }
            Ok(())
        }
        "wopen" => {
            session
                .closed_early
                .lock()
                .expect("relay state")
                .remove(&id);
            let session = Arc::clone(session);
            tokio::spawn(async move {
                bridge_socket(session, server, frame).await;
            });
            Ok(())
        }
        "wmsg" => {
            let sender = session
                .sockets
                .lock()
                .expect("relay state")
                .get(&id)
                .cloned();
            let Some(sender) = sender else {
                return Ok(());
            };
            let message = if let Some(bytes) = frame.get("b").and_then(Value::as_str) {
                match BASE64.decode(bytes) {
                    Ok(bytes) => Message::Binary(bytes.into()),
                    Err(_) => return Ok(()),
                }
            } else {
                Message::Text(text(&frame, "s").to_string().into())
            };
            let _ = sender.send(message);
            Ok(())
        }
        "wclose" => {
            let sender = session.sockets.lock().expect("relay state").remove(&id);
            match sender {
                Some(sender) => {
                    let code = frame
                        .get("code")
                        .and_then(Value::as_u64)
                        .and_then(|code| u16::try_from(code).ok())
                        .unwrap_or(1000);
                    let _ = sender.send(Message::Close(Some(
                        tokio_tungstenite::tungstenite::protocol::CloseFrame {
                            code: tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::from(
                                code,
                            ),
                            reason: text(&frame, "reason").to_string().into(),
                        },
                    )));
                }
                None => {
                    // The socket may still be opening; remember the close so
                    // `bridge_socket` can drop it instead of relaying into it.
                    let mut early = session.closed_early.lock().expect("relay state");
                    if early.len() > 64 {
                        early.clear();
                    }
                    early.insert(id);
                }
            }
            Ok(())
        }
        // A frame from a newer relay: ignore it instead of dropping the tunnel.
        _ => Ok(()),
    }
}

fn text<'a>(frame: &'a Value, name: &str) -> &'a str {
    frame.get(name).and_then(Value::as_str).unwrap_or_default()
}

/// Replay one relayed HTTP request against the loopback listener and stream the
/// answer back as `hres` + `hchunk`… + `hend`.
async fn forward_http(
    session: Arc<Session>,
    server: SocketAddr,
    frame: Value,
    cancelled: oneshot::Receiver<()>,
) {
    let id = text(&frame, "id").to_string();
    let outcome = tokio::select! {
        _ = cancelled => return,
        outcome = relay_request(&session, server, &frame, &id) => outcome,
    };
    if let Err(message) = outcome {
        session
            .send(json!({"t": "herr", "id": id, "message": message}))
            .await;
    }
    session.requests.lock().expect("relay state").remove(&id);
}

async fn relay_request(
    session: &Session,
    server: SocketAddr,
    frame: &Value,
    id: &str,
) -> Result<(), String> {
    let method = text(frame, "method");
    let method = if method.is_empty() { "GET" } else { method };
    let path = text(frame, "path");
    let path = if path.starts_with('/') { path } else { "/" };
    let body = match frame.get("b").and_then(Value::as_str) {
        Some(encoded) if !encoded.is_empty() => BASE64
            .decode(encoded)
            .map_err(|_| "malformed request body")?,
        _ => Vec::new(),
    };
    if body.len() > MAX_BODY {
        return Err("request body too large for the relay".into());
    }

    let mut request = hyper::Request::builder()
        .method(method)
        .uri(path)
        .body(Full::new(Bytes::from(body)))
        .map_err(|error| format!("bad relayed request: {error}"))?;
    let headers = request.headers_mut();
    if let Some(fields) = frame.get("headers").and_then(Value::as_object) {
        for (name, value) in fields {
            let Ok(name) = HeaderName::try_from(name.as_str()) else {
                continue;
            };
            if HOP_BY_HOP.contains(&name.as_str()) {
                continue;
            }
            for value in header_values(value) {
                if let Ok(value) = HeaderValue::from_str(&value) {
                    headers.append(name.clone(), value);
                }
            }
        }
    }
    // Forward the browser's own Host and Origin: the relay host is part of the
    // server's allowlist (`extra_allowed_hosts`), so the Host/Origin policy
    // still compares what the browser actually sent.
    let host = text(frame, "host");
    let authority = if host.is_empty() {
        server.to_string()
    } else {
        host.to_string()
    };
    headers.insert(
        header::HOST,
        HeaderValue::from_str(&authority).expect("valid authority"),
    );

    let stream = TcpStream::connect(server)
        .await
        .map_err(|error| format!("cannot reach the local server: {error}"))?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|error| format!("local server handshake failed: {error}"))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });

    let response = sender
        .send_request(request)
        .await
        .map_err(|error| format!("local server did not answer: {error}"))?;
    let (parts, mut body) = response.into_parts();

    let mut head = Map::new();
    for (name, value) in &parts.headers {
        if HOP_BY_HOP.contains(&name.as_str()) {
            continue;
        }
        let Ok(value) = value.to_str() else {
            continue;
        };
        match head.get_mut(name.as_str()) {
            // `set-cookie` legitimately repeats; the Worker appends each value.
            Some(Value::Array(values)) => values.push(Value::String(value.to_string())),
            Some(existing) => {
                let first = existing.take();
                head.insert(
                    name.as_str().to_string(),
                    Value::Array(vec![first, Value::String(value.to_string())]),
                );
            }
            None => {
                head.insert(name.as_str().to_string(), Value::String(value.to_string()));
            }
        }
    }
    if !session
        .send(json!({"t": "hres", "id": id, "status": parts.status.as_u16(), "headers": head}))
        .await
    {
        return Ok(());
    }

    let mut pending: Vec<u8> = Vec::with_capacity(CHUNK);
    while let Some(next) = body.frame().await {
        let next = next.map_err(|error| format!("local response failed: {error}"))?;
        let Some(data) = next.data_ref() else {
            continue;
        };
        pending.extend_from_slice(data);
        while pending.len() >= CHUNK {
            let rest = pending.split_off(CHUNK);
            if !session.send_chunk(id, &pending).await {
                return Ok(());
            }
            pending = rest;
        }
    }
    if !session.send_chunk(id, &pending).await {
        return Ok(());
    }
    session.send(json!({"t": "hend", "id": id})).await;
    Ok(())
}

/// A header value is a string, or an array when it repeats.
fn header_values(value: &Value) -> Vec<String> {
    match value {
        Value::String(value) => vec![value.clone()],
        Value::Array(values) => values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Bridge one browser WebSocket onto the loopback listener.
async fn bridge_socket(session: Arc<Session>, server: SocketAddr, frame: Value) {
    let id = text(&frame, "id").to_string();
    let path = text(&frame, "path").to_string();
    let socket = match open_socket(server, frame).await {
        Ok(socket) => socket,
        Err(message) => {
            // Operators need this: a refused socket otherwise surfaces as a bare
            // 1011 in the browser, with nothing on either side to act on.
            eprintln!("  Relay       WebSocket {path} refused: {message}");
            session
                .send(json!({"t": "werr", "id": id, "message": message}))
                .await;
            return;
        }
    };
    // The browser may have closed while the local handshake was in flight;
    // dropping the socket here keeps the desktop from relaying into a peer that
    // is already gone.
    if session
        .closed_early
        .lock()
        .expect("relay state")
        .remove(&id)
    {
        return;
    }
    if !session.send(json!({"t": "wopened", "id": id})).await {
        return;
    }
    let (outbound, mut outbound_rx) = mpsc::unbounded_channel::<Message>();
    session
        .sockets
        .lock()
        .expect("relay state")
        .insert(id.clone(), outbound);
    // Re-check after publishing the id: a close that raced with the insert was
    // recorded as early and would otherwise be missed here.
    if session
        .closed_early
        .lock()
        .expect("relay state")
        .remove(&id)
    {
        session.sockets.lock().expect("relay state").remove(&id);
        session
            .send(json!({"t": "wclose", "id": id, "code": 1000}))
            .await;
        return;
    }
    let (mut sink, mut source) = socket.split();
    // Exactly one `wclose` leaves this bridge, carrying why it ended.
    let mut ended = (1000u16, String::new());
    loop {
        tokio::select! {
            incoming = source.next() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    if !session.send(json!({"t": "wmsg", "id": id, "s": text.to_string()})).await {
                        break;
                    }
                }
                Some(Ok(Message::Binary(bytes))) => {
                    if !session.send(json!({"t": "wmsg", "id": id, "b": BASE64.encode(&bytes)})).await {
                        break;
                    }
                }
                Some(Ok(Message::Close(frame))) => {
                    if let Some(frame) = frame {
                        ended = (u16::from(frame.code), frame.reason.to_string());
                    }
                    break;
                }
                // Ping/Pong are answered by the socket itself.
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
                Some(Err(_)) | None => {
                    ended = (1011, String::new());
                    break;
                }
            },
            outgoing = outbound_rx.recv() => match outgoing {
                Some(message) => {
                    if sink.send(message).await.is_err() {
                        break;
                    }
                }
                None => break,
            },
        }
    }
    session.sockets.lock().expect("relay state").remove(&id);
    session
        .send(json!({"t": "wclose", "id": id, "code": ended.0, "reason": ended.1}))
        .await;
}

/// Open the loopback half of a bridged socket, replaying the browser's
/// handshake headers so the server sees the same Origin, cookies and
/// subprotocols it would have seen locally.
async fn open_socket(server: SocketAddr, frame: Value) -> Result<Socket, String> {
    let path = text(&frame, "path");
    let path = if path.starts_with('/') { path } else { "/" };
    let uri: Uri = format!("ws://{server}{path}")
        .parse()
        .map_err(|error| format!("bad WebSocket path: {error}"))?;
    let mut request: WsRequest<()> = uri
        .into_client_request()
        .map_err(|error| format!("cannot build the WebSocket handshake: {error}"))?;
    let base = text(&frame, "host");
    let authority = if base.is_empty() {
        server.to_string()
    } else {
        base.to_string()
    };
    let headers = request.headers_mut();
    headers.insert(
        header::HOST,
        HeaderValue::from_str(&authority).expect("valid authority"),
    );
    let fields: Vec<&str> = vec![
        "cookie",
        "origin",
        "authorization",
        "sec-websocket-protocol",
        "user-agent",
        "accept-language",
        "x-rpi-web",
    ];
    if let Some(source) = frame.get("headers").and_then(Value::as_object) {
        for name in fields {
            let Some(value) = source.get(name) else {
                continue;
            };
            let Ok(name) = HeaderName::try_from(name) else {
                continue;
            };
            for value in header_values(value) {
                if let Ok(value) = HeaderValue::from_str(&value) {
                    headers.append(name.clone(), value);
                }
            }
        }
    }
    let stream = TcpStream::connect(server)
        .await
        .map_err(|error| format!("cannot reach the local server: {error}"))?;
    if std::env::var_os("RPI_WEB_RELAY_DEBUG").is_some() {
        for (name, value) in request.headers() {
            // Never print credentials, even behind a debug switch.
            let shown = if matches!(name.as_str(), "cookie" | "authorization") {
                "<redacted>".to_string()
            } else {
                format!("{value:?}")
            };
            eprintln!("  Relay       ws> {name}: {shown}");
        }
    }
    let (socket, _) = tokio_tungstenite::client_async(request, MaybeTlsStream::Plain(stream))
        .await
        .map_err(|error| match &error {
            // axum puts the rejection reason in the body; without it a refused
            // upgrade is just "400 Bad Request".
            tokio_tungstenite::tungstenite::Error::Http(response) => format!(
                "the local server refused the socket: {} {}",
                response.status(),
                response
                    .body()
                    .as_deref()
                    .map(|body| String::from_utf8_lossy(body).to_string())
                    .unwrap_or_default()
            ),
            other => format!("the local server refused the socket: {other}"),
        })?;
    Ok(socket)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::ws::{Message as WsMessage, WebSocketUpgrade},
        routing::get,
        Router,
    };

    fn sample(endpoint: &str) -> RelayConfig {
        RelayConfig::new(
            endpoint,
            Some("abcdef0123456789abcdef0123456789"),
            PathBuf::from("/tmp/t"),
        )
        .expect("valid relay")
    }

    #[test]
    fn endpoints_normalize_to_a_public_https_base() {
        for (raw, expected) in [
            ("webui.example.com", "https://webui.example.com"),
            ("  webui.example.com/ ", "https://webui.example.com"),
            ("https://webui.example.com", "https://webui.example.com"),
            ("wss://webui.example.com", "https://webui.example.com"),
            ("http://localhost:8787", "http://localhost:8787"),
            ("ws://localhost:8787/", "http://localhost:8787"),
            // A relay mounted under a prefix keeps it.
            ("https://example.com/rpi/", "https://example.com/rpi"),
        ] {
            assert_eq!(normalize_endpoint(raw).as_deref(), Ok(expected), "{raw}");
        }
        for raw in [
            "",
            "  ",
            "ftp://example.com",
            "https://",
            "https://example.com/#frag",
            "https://example.com/?a=b",
        ] {
            assert!(normalize_endpoint(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn the_agent_url_and_public_link_carry_the_hash_and_the_token() {
        let relay = sample("webui.example.com");
        assert_eq!(relay.authority(), "webui.example.com");
        let hash = relay.token_hash();
        assert_eq!(hash.len(), 64);
        assert!(hash
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(
            relay.agent_url(),
            format!("wss://webui.example.com/agent?th={hash}")
        );
        assert_eq!(
            relay.public_url(),
            format!("https://webui.example.com/?k={}", relay.token)
        );
        // A local Worker run keeps its port and its scheme.
        let local = sample("http://127.0.0.1:8787");
        assert!(local
            .agent_url()
            .starts_with("ws://127.0.0.1:8787/agent?th="));
        assert!(local.public_url().starts_with("http://127.0.0.1:8787/?k="));
        // A prefixed relay routes to `<prefix>/agent`.
        let prefixed = sample("https://example.com/rpi");
        assert!(prefixed
            .agent_url()
            .starts_with("wss://example.com/rpi/agent?th="));
        assert!(prefixed
            .public_url()
            .starts_with("https://example.com/rpi/?k="));
    }

    #[test]
    fn tokens_are_checked_and_never_printed() {
        for token in ["short", "has space here 123", "with/slash/1234567"] {
            assert!(
                RelayConfig::new("webui.example.com", Some(token), PathBuf::from("/tmp/t"))
                    .is_err(),
                "{token}"
            );
        }
        let relay = sample("webui.example.com");
        let debug = format!("{relay:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains(&relay.token));
        assert_eq!(relay.token.len(), 32);
    }

    #[test]
    fn a_persisted_token_is_reused_and_minted_once() {
        let dir = std::env::temp_dir().join(format!("rpi-relay-token-{}", uuid::Uuid::new_v4()));
        let path = dir.join("relay-token");
        let first = load_or_create_token(&path).expect("minted");
        assert_eq!(first.len(), 64);
        let second = load_or_create_token(&path).expect("reused");
        assert_eq!(first, second);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::write(&path, "not a valid token").expect("write");
        assert!(load_or_create_token(&path).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn header_values_keep_repeats() {
        assert_eq!(header_values(&json!("a")), vec!["a"]);
        assert_eq!(header_values(&json!(["a", "b"])), vec!["a", "b"]);
        assert!(header_values(&json!(1)).is_empty());
    }

    /// What the desktop must do with one relayed request, with no network in
    /// between: the frames arrive in order and carry the local answer.
    #[tokio::test]
    async fn a_relayed_request_round_trips_through_the_local_listener() {
        let local = bind_app(Router::new().route(
            "/hello",
            get(|headers: axum::http::HeaderMap| async move {
                // The browser's own Host is what the local policy must admit.
                let host = headers
                    .get("host")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                format!("hello from {host}")
            }),
        ))
        .await;
        let (frames, relay) = fake_relay().await;
        let relay_config = Arc::new(RelayConfig {
            endpoint: format!("http://{relay}"),
            token: "abcdef0123456789abcdef0123456789".into(),
            token_path: PathBuf::from("/tmp/unused"),
        });
        tokio::spawn(serve(relay_config, local, std::future::pending()));

        let frames = collect(frames).await;
        assert_eq!(frames[0]["t"], "register");
        let head = frames
            .iter()
            .find(|frame| frame["t"] == "hres")
            .expect("a response head");
        assert_eq!(head["status"], 200);
        let body = frames
            .iter()
            .filter(|frame| frame["t"] == "hchunk")
            .filter_map(|frame| frame["b"].as_str())
            .flat_map(|chunk| BASE64.decode(chunk).expect("chunk is base64"))
            .collect::<Vec<u8>>();
        assert_eq!(
            String::from_utf8(body).expect("utf-8 body"),
            "hello from webui.example.com"
        );
        assert_eq!(frames.last().expect("a last frame")["t"], "hend");
    }

    /// A bridged socket carries messages both ways, and a close reaches the
    /// browser with the code the local server chose.
    #[tokio::test]
    async fn a_bridged_socket_echoes_both_ways() {
        let local = bind_app(Router::new().route(
            "/ws",
            get(|upgrade: WebSocketUpgrade| async move {
                upgrade.on_upgrade(|mut socket| async move {
                    while let Some(Ok(WsMessage::Text(text))) = socket.recv().await {
                        if socket
                            .send(WsMessage::Text(format!("echo:{text}").into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                })
            }),
        ))
        .await;
        let (frames, relay) = fake_relay_at(|index, frame| {
            if index == 0 {
                return vec![
                    json!({"t": "registered"}),
                    json!({"t": "wopen", "id": "w1", "path": "/ws"}),
                ];
            }
            match text(frame, "t") {
                "wopened" => vec![json!({"t": "wmsg", "id": "w1", "s": "hi"})],
                "wmsg" => vec![json!({"t": "wclose", "id": "w1", "code": 1000})],
                _ => Vec::new(),
            }
        })
        .await;
        let relay_config = Arc::new(RelayConfig {
            endpoint: format!("http://{relay}"),
            token: "abcdef0123456789abcdef0123456789".into(),
            token_path: PathBuf::from("/tmp/unused"),
        });
        tokio::spawn(serve(relay_config, local, std::future::pending()));

        let frames = collect(frames).await;
        let echoed = frames
            .iter()
            .find(|frame| frame["t"] == "wmsg")
            .expect("the socket answered");
        assert_eq!(echoed["s"], "echo:hi");
        assert!(frames.iter().any(|frame| frame["t"] == "wclose"));
    }

    /// Serve a router on an ephemeral port and return its address.
    async fn bind_app(app: Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local listener");
        let address = listener.local_addr().expect("local address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        address
    }

    /// A relay that greets the desktop and immediately asks for one request.
    async fn fake_relay() -> (mpsc::Receiver<Value>, SocketAddr) {
        fake_relay_at(|index, _| {
            if index != 0 {
                return Vec::new();
            }
            vec![
                json!({"t": "registered"}),
                json!({
                    "t": "hreq",
                    "id": "h1",
                    "method": "GET",
                    "path": "/hello",
                    "host": "webui.example.com",
                    "headers": {"accept": "text/plain"},
                }),
            ]
        })
        .await
    }

    /// `reply` gets each frame from the desktop and answers with zero or more.
    async fn fake_relay_at(
        reply: fn(usize, &Value) -> Vec<Value>,
    ) -> (mpsc::Receiver<Value>, SocketAddr) {
        let (sender, frames) = mpsc::channel(64);
        let app = Router::new().route(
            "/agent",
            get(move |upgrade: WebSocketUpgrade| {
                let sender = sender.clone();
                async move {
                    upgrade.on_upgrade(move |mut socket| async move {
                        let mut index = 0usize;
                        while let Some(Ok(message)) = socket.recv().await {
                            let WsMessage::Text(text) = message else {
                                continue;
                            };
                            let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                                continue;
                            };
                            if sender.send(frame.clone()).await.is_err() {
                                return;
                            }
                            for answer in reply(index, &frame) {
                                if socket
                                    .send(WsMessage::Text(answer.to_string().into()))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            index += 1;
                        }
                    })
                }
            }),
        );
        let address = bind_app(app).await;
        (frames, address)
    }

    /// Collect frames until the desktop says it is done, or the test times out.
    async fn collect(mut frames: mpsc::Receiver<Value>) -> Vec<Value> {
        tokio::time::timeout(Duration::from_secs(10), async move {
            let mut seen = Vec::new();
            while let Some(frame) = frames.recv().await {
                let done = matches!(text(&frame, "t"), "hend" | "wclose");
                seen.push(frame);
                if done {
                    // Let the frame that answered the last one land too.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    break;
                }
            }
            seen
        })
        .await
        .expect("the desktop answered in time")
    }
}
