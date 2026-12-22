//! Local, loopback-only HTTP + WebSocket broadcast for browser game prototypes.
//! WebSocket Origin and Host checks restrict it to local pages, and no remote bind is supported.

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc, watch};
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{StatusCode, header};

fn allowed_request(line: &str) -> bool {
    let parts: Vec<_> = line.split_whitespace().collect();
    if parts.len() != 3 || parts[2] != "HTTP/1.1" { return false; }
    (matches!(parts[0], "GET" | "HEAD" | "OPTIONS") && matches!(parts[1], "/health" | "/health?client=")) ||
        (parts[0] == "GET" && matches!(parts[1], "/" | "/events" | "/health"))
}

const MAX_CLIENTS: usize = 16;

fn allowed_origin(origin: &str) -> bool {
    let Ok(url) = url::Url::parse(origin) else { return false; };
    url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

#[derive(Clone)]
struct Connection {
    outbox: mpsc::Sender<Message>,
    closed: Arc<AtomicBool>,
}

struct State {
    port: u16,
    clients: Mutex<HashMap<u64, Connection>>,
    pending_sessions: Mutex<HashMap<String, Arc<AtomicBool>>>,
    next_id: AtomicU64,
    room: watch::Receiver<String>,
    room_tx: watch::Sender<String>,
    stop: watch::Sender<bool>,
}

impl State {
    fn count(&self) -> usize {
        self.clients.lock().values().filter(|c| !c.closed.load(Ordering::Acquire)).count()
    }
    fn broadcast(&self, value: Value) -> bool {
        let outbox = Message::Text(value.to_string().into());
        let mut live = 0;
        for client in self.clients.lock().values() {
            if client.closed.load(Ordering::Acquire) { continue; }
            match client.outbox.try_send(outbox.clone()) {
                Ok(_) => live += 1,
                Err(mpsc::error::TrySendError::Full(_)) => { client.closed.store(true, Ordering::Release); client.outbox.clone().try_send(Message::Close(None)).ok(); },
                Err(mpsc::error::TrySendError::Closed(_)) => { client.closed.store(true, Ordering::Release); },
            }
        }
        live > 0
    }
}

pub struct Hub {
    pub port: u16,
    pub stop: watch::Sender<bool>,
}

pub async fn start(port: u16, broadcast_rx: broadcast::Receiver<Value>, room: watch::Sender<String>, stop: watch::Receiver<bool>) -> Result<Hub> {
    let requested = port;
    let mut bound = None;
    for offset in 0..21 {
        let candidate = requested.saturating_add(offset);
        if candidate == 0 { continue; }
        if let Ok(listener) = TcpListener::bind((IpAddr::V4(Ipv4Addr::LOCALHOST), candidate)).await {
            bound = Some(listener);
            break;
        }
    }
    let listener = bound.with_context(|| format!("端口 {requested} 起连续 21 个端口均被占用"))?;
    let actual = listener.local_addr()?.port();
    let (stop_tx, mut listener_stop) = watch::channel(false);
    let state = Arc::new(State {
        port: actual,
        clients: Mutex::new(HashMap::new()),
        pending_sessions: Mutex::new(HashMap::new()),
        next_id: AtomicU64::new(1),
        room: room.subscribe(),
        room_tx: room.clone(),
        stop: stop_tx.clone(),
    });
    let listener_state = state.clone();
    let mut listener_hub_stop = stop_tx.subscribe();
    let _ = &mut listener_hub_stop;
    tokio::spawn(async move {
        let state = listener_state;
        loop {
            tokio::select! {
                incoming = listener.accept() => if let Ok((stream, _)) = incoming {
                    tokio::spawn(serve_connection(stream, state.clone()));
                },
                _ = wait_closed(&mut listener_stop) => break,
                _ = wait_closed(&mut listener_hub_stop) => break,
            }
        }
    });
    let mut app_stop = stop;
    let mut hub_stop = stop_tx.subscribe();
    tokio::spawn(async move {
        let mut events = broadcast_rx;
        loop {
            tokio::select! {
                _ = wait_closed(&mut app_stop) => { let _ = state.stop.send(true); },
                _ = wait_closed(&mut hub_stop) => break,
                result = events.recv() => match result {
                    Ok(value) => { state.broadcast(value); },
                    Err(broadcast::error::RecvError::Lagged(_)) => { state.broadcast(json!({"type":"warning","message":"事件突发较多，部分旧事件未推送"})); },
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });
    Ok(Hub { port: actual, stop: stop_tx })
}

async fn wait_closed(stop: &mut watch::Receiver<bool>) {
    if !*stop.borrow() {
        let _ = stop.wait_for(|closed| *closed).await;
    }
}

async fn serve_connection(mut stream: TcpStream, state: Arc<State>) {
    let mut peek = [0u8; 4096];
    let Ok(Ok(size)) = tokio::time::timeout(Duration::from_secs(3), stream.peek(&mut peek)).await else { return; };
    if size == 0 { return; }
    let first_line = String::from_utf8_lossy(&peek[..size]).lines().next().unwrap_or_default().to_string();
    if first_line == "GET /game HTTP/1.1" {
        let headers = String::from_utf8_lossy(&peek[..size]);
        let local_host = headers.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("host").then(|| value.trim())
        }).is_some_and(|host| host == format!("127.0.0.1:{}", state.port) || host == format!("localhost:{}", state.port));
        if !local_host { return; }
        let body = include_str!("../assets/game-page.html");
        let header = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len());
        let _ = stream.write_all(header.as_bytes()).await;
        let _ = stream.write_all(body.as_bytes()).await;
        return;
    }
    if first_line.starts_with("GET /health?client=") { serve_client(stream, &state).await; return; }
    if !allowed_request(&first_line) {
        let response = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(response).await;
        return;
    }
    if first_line.starts_with("GET /health ") { serve_health(stream, &state).await; return; }
    if state.count() >= MAX_CLIENTS {
        let response = b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(response).await;
        return;
    }
    let rejection = Arc::new(Mutex::new(None::<ErrorResponse>));
    let acceptance = tokio::time::timeout(Duration::from_secs(3), accept_hdr_async(stream, |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
        let reject = |status: StatusCode, message: &'static str, slot: &Mutex<Option<ErrorResponse>>| {
            let mut response = ErrorResponse::new(Some(message.to_string()));
            *response.status_mut() = status;
            response.headers_mut().insert(header::CONTENT_TYPE, header::HeaderValue::from_static("text/plain"));
            response.headers_mut().insert(header::CONNECTION, header::HeaderValue::from_static("close"));
            *slot.lock() = Some(response.clone());
            response
        };
        let path = request.uri().path();
        if path != "/" && path != "/events" && path != "/health" { return Err(reject(StatusCode::NOT_FOUND, "Not found", &rejection)); }
        if request.uri().query().is_some() { return Err(reject(StatusCode::FORBIDDEN, "Health endpoint is HTTP only", &rejection)); }
        let host = request.headers().get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or_default();
        let host_is_local = host == format!("127.0.0.1:{}", state.port) || host == format!("localhost:{}", state.port);
        if !host_is_local { return Err(reject(StatusCode::FORBIDDEN, "Invalid loopback host", &rejection)); }
        let origins: Vec<_> = request.headers().get_all(header::ORIGIN).iter().collect();
        if origins.is_empty() || origins.len() != 1 || origins[0].to_str().map_or(true, |origin| !allowed_origin(origin)) {
            return Err(reject(StatusCode::FORBIDDEN, "One loopback HTTP Origin required", &rejection));
        }
        if state.count() >= MAX_CLIENTS { return Err(reject(StatusCode::SERVICE_UNAVAILABLE, "Client limit reached", &rejection)); }
        Ok(response)
    })).await;
    let websocket = match acceptance {
        Ok(Ok(websocket)) => websocket,
        Ok(Err(error)) => {
            if let WsError::Http(response) = &error {
                eprintln!("WebSocket handshake rejected: {}", response.status());
            } else {
                eprintln!("WebSocket handshake failed: {}", error);
            }
            return;
        }
        Err(_) => return,
    };
    let (mut writer, mut reader) = websocket.split();
    let (outbox, mut outgoing) = mpsc::channel::<Message>(128);
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let closed = Arc::new(AtomicBool::new(false));
    state.clients.lock().insert(id, Connection { outbox: outbox.clone(), closed: closed.clone() });
    let mut incoming_stop = state.stop.subscribe();
    let hello = Message::Text(json!({"type":"hello", "room":*state.room.borrow(), "people":0, "client": id}).to_string().into());
    if outbox.try_send(hello).is_err() { return; }
    loop {
        tokio::select! {
            outgoing = outgoing.recv() => if let Some(message) = outgoing {
                if writer.send(message).await.is_err() { break; }
            } else { break; },
            incoming = reader.next() => {
                let Some(Ok(message)) = incoming else { break; };
                match message {
                    Message::Text(text) => {
                        let Ok(command) = serde_json::from_str::<Value>(&text) else { continue; };
                        if command["type"] == "set-room" {
                            if let Some(room) = command["room"].as_str().filter(|room| crate::collector::valid_room(room)) {
                                let _ = state.room_tx.send(room.trim().into());
                                state.broadcast(json!({"type":"hello", "room":room.trim(), "people":0}));
                            }
                        }
                    },
                    Message::Close(_) => break,
                    Message::Ping(data) => { let _ = outbox.try_send(Message::Pong(data)); },
                    _ => {},
                }
            },
            _ = wait_closed(&mut incoming_stop) => { let _ = writer.send(Message::Close(None)).await; break; },
        }
    }
    closed.store(true, Ordering::Release);
    state.clients.lock().remove(&id);
    for pending in state.pending_sessions.lock().values() { pending.store(true, Ordering::Release); }
    state.pending_sessions.lock().clear();
}


async fn serve_client(mut stream: TcpStream, state: &State) {
    let mut buf = [0u8; 4096];
    let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(1), stream.read(&mut buf)).await else { return; };
    if n == 0 { return; }
    let request = String::from_utf8_lossy(&buf[..n]);
    let Some(first) = request.lines().next() else { return; };
    let parts: Vec<&str> = first.split_whitespace().collect();
    if parts.len() != 3 || parts[0] != "GET" || parts[2] != "HTTP/1.1" { return; }
    let client_id = first.split_whitespace().nth(1).and_then(|target| target.strip_prefix("/health?client="));
    let (status, reason, ok) = match client_id.and_then(|id| id.parse::<u64>().ok()) {
        Some(id) if state.clients.lock().contains_key(&id) => (200, "OK", true),
        Some(_) => (409, "Conflict", false),
        None => (400, "Bad Request", false),
    };
    let body = json!({"ok": ok}).to_string();
    let response = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let _ = stream.write_all(response.as_bytes()).await;
}

async fn serve_health(mut stream: TcpStream, state: &State) {
    let mut buf = [0u8; 4096];
    let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(1), stream.read(&mut buf)).await else { return; };
    if n == 0 { return; }
    let request = String::from_utf8_lossy(&buf[..n]);
    let Some(first) = request.lines().next() else { return; };
    let parts: Vec<&str> = first.split_whitespace().collect();
    if parts.len() != 3 || !matches!(parts[0], "GET" | "HEAD" | "OPTIONS") || parts[2] != "HTTP/1.1" { return; }
    let (status, body) = if parts[0] == "OPTIONS" { (204, String::new()) }
        else if parts[1] == "/health" { (200, json!({"ok":true, "clients":state.count(), "room":*state.room.borrow()}).to_string()) }
        else { (404, json!({"ok":false}).to_string()) };
    let reason = match status { 200 => "OK", 204 => "No Content", 404 => "Not Found", _ => "Conflict" };
    let response = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n", body.len());
    let _ = stream.write_all(response.as_bytes()).await;
    if parts[0] != "HEAD" { let _ = stream.write_all(body.as_bytes()).await; }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn origins_are_loopback_http_only() {
        assert!(allowed_origin("http://localhost:5500"));
        assert!(allowed_origin("http://127.0.0.1:5500"));
        assert!(!allowed_origin("https://douyin.com"));
        assert!(!allowed_origin("null"));
    }
}
