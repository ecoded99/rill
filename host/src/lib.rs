mod access;
#[cfg(windows)]
pub mod boot;
#[cfg(windows)]
mod cursor;
#[cfg(windows)]
mod duplication;
mod input;
mod movement;
mod patches;
mod rtc;
mod screen;
#[cfg(windows)]
mod updates;

use access::Access;
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{Method, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use rill_protocol::{
    Call, Device, IceServer, MAX_CALL, RelayRequest, RelayResponse, Role, Route, RouteKind, decode,
};
use rtc::Rtc;
use screen::{Display, Screen};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path as FsPath, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, watch},
    task::JoinHandle,
};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use tower_http::cors::CorsLayer;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RelayConfig {
    pub base: String,
    pub token: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct HostConfig {
    pub label: String,
    pub tailnet: Option<IpAddr>,
    pub port: u16,
    pub relay: Option<RelayConfig>,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            label: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "My PC".into()),
            tailnet: None,
            port: rill_protocol::PORT,
            relay: None,
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct HostStatus {
    pub name: String,
    pub endpoints: Vec<Route>,
    pub devices: Vec<Device>,
    pub displays: Vec<Display>,
    #[serde(default)]
    pub selected_display: Option<String>,
    pub viewers: usize,
    pub relay_online: bool,
    pub direct_online: bool,
    pub starts_at_boot: bool,
}

#[derive(Deserialize)]
struct Answer {
    session: String,
    sdp: String,
}

pub struct Host {
    access: Mutex<Access>,
    rtc: Arc<Rtc>,
    screen: Arc<Screen>,
    config: HostConfig,
    routes: Vec<Route>,
    stopped: watch::Sender<bool>,
    relay_online: AtomicBool,
    direct_online: AtomicBool,
    handshake_limit: Semaphore,
    http: reqwest::Client,
    service: bool,
}

impl Host {
    pub async fn start(directory: &FsPath, config: HostConfig) -> Result<Arc<Self>> {
        Self::start_with_options(directory, config, false, None).await
    }

    pub async fn start_with_options(
        directory: &FsPath,
        config: HostConfig,
        synthetic: bool,
        cap_bps: Option<u32>,
    ) -> Result<Arc<Self>> {
        Self::start_backend(directory, config, synthetic, cap_bps, false).await
    }

    async fn start_backend(
        directory: &FsPath,
        config: HostConfig,
        synthetic: bool,
        cap_bps: Option<u32>,
        service: bool,
    ) -> Result<Arc<Self>> {
        ensure!(
            !config.label.trim().is_empty() && config.label.chars().count() <= 48,
            "enter a host name of up to 48 characters"
        );
        ensure!(config.port > 0, "enter a listening port");
        let direct = config.tailnet.filter(|ip| rill_protocol::is_tailnet(*ip));
        ensure!(
            config.tailnet.is_none() || direct.is_some(),
            "enter a Tailscale address"
        );
        let mut routes = Vec::new();
        let local = TcpListener::bind((Ipv4Addr::LOCALHOST, config.port))
            .await
            .context("the local port is already in use")?;
        if let Some(ip) = direct {
            let address = SocketAddr::new(ip, config.port);
            routes.push(Route {
                kind: RouteKind::Tailscale,
                base: format!("http://{address}"),
            });
        }
        if let Some(relay) = &config.relay {
            let route = Route {
                kind: RouteKind::Kamatera,
                base: relay.base.trim_end_matches('/').into(),
            };
            route.validate()?;
            ensure!(
                (24..=256).contains(&relay.token.len()),
                "enter the relay deployment token"
            );
            routes.push(route);
        }
        if direct.is_none() {
            routes.push(Route {
                kind: RouteKind::Tailscale,
                base: format!("http://127.0.0.1:{}", config.port),
            });
        }
        let access = Access::load(directory)?;
        let screen = Arc::new(Screen::start_backend(synthetic, service));
        let rtc = Arc::new(Rtc::new(screen.clone(), synthetic, cap_bps, service));
        let (stopped, _) = watch::channel(false);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(7))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let host = Arc::new(Self {
            access: Mutex::new(access),
            config,
            routes,
            screen,
            rtc,
            stopped,
            http,
            service,
            handshake_limit: Semaphore::new(4),
            relay_online: AtomicBool::new(false),
            direct_online: AtomicBool::new(false),
        });
        host.listen(local, None);
        if let Some(interface) = direct {
            let host = host.clone();
            tokio::spawn(async move {
                host.connect_direct(interface).await;
            });
        }
        if host.config.relay.is_some() {
            let host = host.clone();
            tokio::spawn(async move {
                host.connect_relay().await;
            });
        }
        Ok(host)
    }

    pub fn status(&self) -> HostStatus {
        let displays = self.screen.displays.borrow().clone();
        HostStatus {
            name: self.config.label.clone(),
            endpoints: self.routes.clone(),
            devices: self.access.lock().unwrap().devices(),
            selected_display: self.screen.selection(&displays),
            displays,
            viewers: self.screen.viewers.load(Ordering::Relaxed),
            relay_online: self.relay_online.load(Ordering::Relaxed),
            direct_online: self.direct_online.load(Ordering::Relaxed),
            starts_at_boot: self.service,
        }
    }

    pub fn invite(&self, role: Role) -> Result<String> {
        ensure!(!*self.stopped.borrow(), "start the host first");
        self.access
            .lock()
            .unwrap()
            .invite(role, self.config.label.clone(), self.routes.clone())
    }

    pub fn select(&self, id: &str) -> Result<()> {
        self.screen.select(id).map(|_| ())
    }

    pub fn revoke(&self, id: &str) -> Result<()> {
        let mut access = self.access.lock().unwrap();
        access.revoke(id)?;
        self.rtc.close_device(id);
        Ok(())
    }

    pub fn stop(&self) {
        self.stopped.send_replace(true);
        self.rtc.close_all();
    }

    fn id(&self) -> String {
        self.access.lock().unwrap().id.clone()
    }

    fn listen(
        self: &Arc<Self>,
        listener: TcpListener,
        interface: Option<IpAddr>,
    ) -> JoinHandle<()> {
        let state = HttpState {
            host: self.clone(),
            interface,
        };
        let router = Router::new()
            .route("/health", get(|| async { "rill" }))
            .route("/v1/host/{id}", post(local_call))
            .layer(DefaultBodyLimit::max(MAX_CALL))
            .layer(cors())
            .with_state(state);
        let mut stop = self.stopped.subscribe();
        tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = stop.wait_for(|stopped| *stopped).await;
                })
                .await
            {
                tracing::warn!(%error, "local listener stopped");
            }
        })
    }

    async fn connect_direct(self: Arc<Self>, interface: IpAddr) {
        let address = SocketAddr::new(interface, self.config.port);
        let mut stop = self.stopped.subscribe();
        while !*stop.borrow() {
            if let Ok(listener) = TcpListener::bind(address).await {
                self.direct_online.store(true, Ordering::Relaxed);
                let _ = self.listen(listener, Some(interface)).await;
                self.direct_online.store(false, Ordering::Relaxed);
            }
            tokio::select! {
                _ = stop.changed() => break,
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
        }
    }

    async fn handle(
        self: &Arc<Self>,
        call: Call,
        interface: Option<IpAddr>,
        relayed: bool,
    ) -> (StatusCode, Value) {
        if *self.stopped.borrow() {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "host is stopped");
        }
        let (authenticated, authorization) = {
            let mut access = self.access.lock().unwrap();
            if matches!(call.action.as_str(), "challenge" | "pair") {
                let result = if call.action == "challenge" {
                    access.challenge(&call)
                } else {
                    access.pair(&call)
                };
                return match result {
                    Ok(reply) => (StatusCode::OK, json!(reply)),
                    Err(error) => error_response(StatusCode::FORBIDDEN, error.to_string()),
                };
            }
            match access.authenticate(&call) {
                Ok(device) => {
                    let authorization = self.rtc.authorization(&device.id);
                    (device, authorization)
                }
                Err(error) => return error_response(StatusCode::FORBIDDEN, error.to_string()),
            }
        };
        self.authenticated(&call, authenticated, interface, relayed, authorization)
            .await
    }

    async fn authenticated(
        self: &Arc<Self>,
        call: &Call,
        device: Device,
        interface: Option<IpAddr>,
        relayed: bool,
        authorization: Arc<AtomicBool>,
    ) -> (StatusCode, Value) {
        let device_id = device.id.clone();
        let result = async {
            match call.action.as_str() {
                "offer" => {
                    let _permit = self
                        .handshake_limit
                        .try_acquire()
                        .context("connection limit reached")?;
                    let ice = if relayed {
                        self.turn_servers().await?
                    } else {
                        Vec::new()
                    };
                    self.rtc.offer(device, ice, interface, authorization.clone()).await
                }
                "answer" => {
                    let answer: Answer = decode(&call.data)?;
                    self.rtc
                        .answer(&device, &answer.session, &answer.sdp)
                        .await?;
                    Ok(json!({ "connected": true }))
                }
                "device" => Ok(json!(device)),
                _ => anyhow::bail!("unknown request"),
            }
        }
        .await;
        let access = self.access.lock().unwrap();
        if authorization.load(Ordering::Acquire) || !access.devices().iter().any(|device| device.id == device_id) || *self.stopped.borrow() {
            return error_response(StatusCode::FORBIDDEN, "device session revoked");
        }
        match result.and_then(|value| access.reply(call, value)) {
            Ok(reply) => (StatusCode::OK, json!(reply)),
            Err(error) => error_response(StatusCode::BAD_REQUEST, error.to_string()),
        }
    }

    async fn turn_servers(&self) -> Result<Vec<IceServer>> {
        let config = self
            .config
            .relay
            .as_ref()
            .context("relay is not configured")?;
        let url = format!("{}/v1/turn", config.base.trim_end_matches('/'));
        let servers: Vec<IceServer> = self
            .http
            .post(url)
            .bearer_auth(&config.token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(!servers.is_empty(), "relay returned no TURN servers");
        Ok(servers)
    }

    async fn connect_relay(self: Arc<Self>) {
        let Some(config) = &self.config.relay else {
            return;
        };
        let url = format!(
            "{}/v1/tunnel/{}",
            config
                .base
                .trim_end_matches('/')
                .replacen("https://", "wss://", 1),
            self.id()
        );
        let mut stop = self.stopped.subscribe();
        let mut retry = Duration::from_secs(1);
        loop {
            if *stop.borrow() {
                break;
            }
            let connect = async {
                let mut request = url.as_str().into_client_request()?;
                request
                    .headers_mut()
                    .insert("authorization", format!("Bearer {}", config.token).parse()?);
                let (socket, _) = tokio_tungstenite::connect_async(request).await?;
                Ok::<_, anyhow::Error>(socket)
            };
            let result = tokio::select! {
                attempt = tokio::time::timeout(Duration::from_secs(8), connect) => attempt,
                _ = stop.changed() => break,
            };
            if let Ok(Ok(socket)) = result {
                self.relay_online.store(true, Ordering::Relaxed);
                retry = Duration::from_secs(1);
                let (mut write, mut read) = socket.split();
                let (output, mut replies) = tokio::sync::mpsc::channel::<Message>(24);
                let pending = Arc::new(Semaphore::new(16));
                loop {
                    tokio::select! {
                        _ = stop.changed() => break,
                        Some(reply) = replies.recv() => {
                            if !matches!(tokio::time::timeout(Duration::from_secs(3), write.send(reply)).await, Ok(Ok(()))) { break; }
                        }
                        next = read.next() => {
                            match next {
                                Some(Ok(Message::Text(data))) if data.len() <= MAX_CALL + 512 => {
                                    let Ok(request) = serde_json::from_str::<RelayRequest>(&data) else { continue; };
                                    let Ok(permit) = pending.clone().try_acquire_owned() else { continue; };
                                    let host = self.clone();
                                    let output = output.clone();
                                    tokio::spawn(async move {
                                        let (status, body) = host.handle(request.call, None, true).await;
                                        let reply = RelayResponse { request_id: request.request_id, status: status.as_u16(), body };
                                        if let Ok(encoded) = serde_json::to_string(&reply) {
                                            let _ = output.try_send(Message::Text(encoded.into()));
                                        }
                                        drop(permit);
                                    });
                                }
                                Some(Ok(Message::Ping(payload))) => {
                                    if write.send(Message::Pong(payload)).await.is_err() { break; }
                                }
                                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                                _ => {}
                            }
                        }
                    }
                }
                self.relay_online.store(false, Ordering::Relaxed);
            }
            tokio::select! {
                _ = stop.changed() => break,
                _ = tokio::time::sleep(retry) => {}
            }
            retry = (retry * 2).min(Duration::from_secs(10));
        }
    }
}

#[derive(Clone)]
struct HttpState {
    host: Arc<Host>,
    interface: Option<IpAddr>,
}

async fn local_call(
    State(state): State<HttpState>,
    Path(id): Path<String>,
    Json(call): Json<Call>,
) -> impl IntoResponse {
    let (status, body) = if id == state.host.id() {
        state.host.handle(call, state.interface, false).await
    } else {
        error_response(StatusCode::NOT_FOUND, "host not found")
    };
    (status, Json(body))
}

fn error_response(status: StatusCode, message: impl Into<String>) -> (StatusCode, Value) {
    (status, json!({ "error": message.into() }))
}

pub fn cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin([
            "http://tauri.localhost".parse().unwrap(),
            "https://tauri.localhost".parse().unwrap(),
            "http://127.0.0.1:5173".parse().unwrap(),
            "http://localhost:5173".parse().unwrap(),
        ])
        .allow_methods([Method::POST, Method::GET])
        .allow_headers([header::CONTENT_TYPE])
}

pub async fn find_tailscale() -> Option<IpAddr> {
    let executable = if cfg!(windows) {
        PathBuf::from(std::env::var_os("ProgramFiles")?)
            .join("Tailscale")
            .join("tailscale.exe")
    } else {
        PathBuf::from("tailscale")
    };
    let mut command = tokio::process::Command::new(executable);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let output = tokio::time::timeout(Duration::from_secs(3), command.args(["ip", "-4"]).output())
        .await
        .ok()?
        .ok()?;
    let ip = String::from_utf8(output.stdout).ok()?.trim().parse().ok()?;
    rill_protocol::is_tailnet(ip).then_some(ip)
}
