use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Path, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use rill_protocol::{
    Call, IceServer, MAX_CALL, RelayRequest, RelayResponse, fingerprint, token, unb64,
};
use serde_json::{Value, json};
use sha1::Sha1;
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{mpsc, oneshot};
use tower_http::cors::CorsLayer;

type HttpResult = (StatusCode, Json<Value>);

#[derive(Clone)]
struct Tunnel {
    id: String,
    send: mpsc::Sender<Forward>,
}

struct Forward {
    packet: RelayRequest,
    reply: oneshot::Sender<RelayResponse>,
}

struct Relay {
    peers: Mutex<HashMap<String, Tunnel>>,
    authorization: String,
    turn_secret: String,
    turn_urls: Vec<String>,
}

impl Relay {
    fn authorize(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|key| key.len() <= 256)
            .is_some_and(|key| fingerprint(key.as_bytes()) == self.authorization)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();
    let listen: SocketAddr = std::env::var("RILL_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:47851".into())
        .parse()?;
    let authorization = std::env::var("RILL_RELAY_TOKEN").context("set RILL_RELAY_TOKEN")?;
    let turn_secret = std::env::var("RILL_TURN_SECRET").context("set RILL_TURN_SECRET")?;
    ensure!(
        authorization.len() >= 32 && turn_secret.len() >= 32,
        "use separate random tokens of at least 32 characters"
    );
    let turn_urls: Vec<String> = std::env::var("RILL_TURN_URLS")
        .context("set RILL_TURN_URLS")?
        .split(',')
        .map(str::trim)
        .map(str::to_owned)
        .collect();
    ensure!(
        !turn_urls.is_empty()
            && turn_urls
                .iter()
                .all(|url| url.starts_with("turn:") || url.starts_with("turns:")),
        "invalid TURN URLs"
    );
    let state = Arc::new(Relay {
        peers: Mutex::new(HashMap::new()),
        authorization: fingerprint(authorization.as_bytes()),
        turn_secret,
        turn_urls,
    });
    let router = Router::new()
        .route("/health", get(|| async { "rill relay" }))
        .route("/v1/host/{host}", post(forward))
        .route("/v1/tunnel/{host}", get(upgrade))
        .route("/v1/turn", post(credentials))
        .layer(DefaultBodyLimit::max(MAX_CALL))
        .layer(
            CorsLayer::new()
                .allow_origin([
                    "http://tauri.localhost".parse().unwrap(),
                    "https://tauri.localhost".parse().unwrap(),
                    "http://127.0.0.1:5173".parse().unwrap(),
                    "http://localhost:5173".parse().unwrap(),
                ])
                .allow_headers([header::CONTENT_TYPE])
                .allow_methods([Method::POST]),
        )
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(listen).await?;
    tracing::info!(%listen, "rendezvous ready");
    axum::serve(listener, router).await?;
    Ok(())
}

async fn forward(
    State(relay): State<Arc<Relay>>,
    Path(host): Path<String>,
    Json(call): Json<Call>,
) -> HttpResult {
    let Some(tunnel) = relay.peers.lock().unwrap().get(&host).cloned() else {
        return fail(StatusCode::NOT_FOUND, "host is offline");
    };
    let (reply, receive) = oneshot::channel();
    if tunnel
        .send
        .try_send(Forward {
            packet: RelayRequest {
                request_id: token(),
                call,
            },
            reply,
        })
        .is_err()
    {
        return fail(StatusCode::SERVICE_UNAVAILABLE, "host is busy or offline");
    }
    match tokio::time::timeout(Duration::from_secs(12), receive).await {
        Ok(Ok(response)) => {
            let status = StatusCode::from_u16(response.status).unwrap_or(StatusCode::BAD_GATEWAY);
            (status, Json(response.body))
        }
        _ => fail(StatusCode::GATEWAY_TIMEOUT, "host did not respond"),
    }
}

async fn upgrade(
    State(relay): State<Arc<Relay>>,
    Path(host): Path<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !relay.authorize(&headers) || unb64(&host).map_or(true, |hash| hash.len() != 32) {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.max_message_size(MAX_CALL + 512)
        .max_frame_size(MAX_CALL + 512)
        .on_upgrade(move |socket| tunnel(relay, host, socket))
}

async fn tunnel(relay: Arc<Relay>, host: String, mut socket: WebSocket) {
    let id = token();
    let (send, mut requests) = mpsc::channel::<Forward>(24);
    {
        let mut peers = relay.peers.lock().unwrap();
        if peers.len() >= 32 && !peers.contains_key(&host) {
            return;
        }
        peers.insert(
            host.clone(),
            Tunnel {
                id: id.clone(),
                send,
            },
        );
    }
    let mut pending = HashMap::<String, oneshot::Sender<RelayResponse>>::new();
    let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
    let mut heard = std::time::Instant::now();
    loop {
        let outgoing = tokio::select! {
            _ = heartbeat.tick() => {
                if heard.elapsed() > Duration::from_secs(35) { break; }
                pending.retain(|_, reply| !reply.is_closed());
                Message::Ping("rill".into())
            }
            request = requests.recv() => {
                let Some(request) = request else { break; };
                pending.retain(|_, reply| !reply.is_closed());
                if pending.len() >= 24 || request.reply.is_closed() { continue; }
                let Ok(encoded) = serde_json::to_string(&request.packet) else { continue; };
                pending.insert(request.packet.request_id, request.reply);
                Message::Text(encoded.into())
            }
            message = socket.recv() => {
                match message {
                    Some(Ok(Message::Text(text))) => {
                        heard = std::time::Instant::now();
                        let Ok(response) = serde_json::from_str::<RelayResponse>(&text) else { continue; };
                        if let Some(reply) = pending.remove(&response.request_id) { let _ = reply.send(response); }
                    }
                    Some(Ok(Message::Pong(_))) => heard = std::time::Instant::now(),
                    Some(Ok(Message::Ping(_))) => {}
                    _ => break,
                }
                continue;
            }
        };
        if !matches!(
            tokio::time::timeout(Duration::from_secs(3), socket.send(outgoing)).await,
            Ok(Ok(()))
        ) {
            break;
        }
    }
    let mut peers = relay.peers.lock().unwrap();
    if peers.get(&host).is_some_and(|previous| previous.id == id) {
        peers.remove(&host);
    }
}

async fn credentials(State(relay): State<Arc<Relay>>, headers: HeaderMap) -> HttpResult {
    if !relay.authorize(&headers) {
        return fail(StatusCode::FORBIDDEN, "deployment credentials required");
    }
    let expires = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        + 3600;
    let username = format!("{expires}:{}", token());
    let mut mac = Hmac::<Sha1>::new_from_slice(relay.turn_secret.as_bytes()).expect("TURN secret");
    mac.update(username.as_bytes());
    let credential = STANDARD.encode(mac.finalize().into_bytes());
    (
        StatusCode::OK,
        Json(json!([IceServer {
            urls: relay.turn_urls.clone(),
            username,
            credential
        }])),
    )
}

fn fail(status: StatusCode, message: &str) -> HttpResult {
    (status, Json(json!({ "error": message })))
}
