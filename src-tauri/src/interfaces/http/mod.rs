//! Explicit loopback-only HTTP gateway (doc/01 §6.12, doc/02 §19.3,
//! doc/03 §28.5). Default is no listener. When enabled it binds strictly to
//! `127.0.0.1:<port>` and exposes:
//! - OpenAI-compatible `/v1/models` and `/v1/chat/completions` (AI proxy),
//! - controlled capability paths under `/api/v1/capabilities/*`,
//! - MCP Streamable HTTP at `/mcp`.
//!
//! All business operations delegate to `CapabilitiesService`, `AiGateway`,
//! `TaskService`, `ServiceService` and `RequestWatch`; no process state machine
//! is reimplemented here.

use crate::application::ai_gateway::{AiGateway, GatewaySettings};
use crate::application::capabilities::{CapabilitiesService, CapabilityError};
use crate::application::task_service::Clock;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration as StdDuration, Instant};
use uuid::Uuid;

const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const IO_TIMEOUT: StdDuration = StdDuration::from_secs(5);

#[derive(Debug)]
struct RunningServer {
    port: u16,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    connections: Arc<Mutex<HashMap<u64, TcpStream>>>,
}

struct ServerState {
    running: Option<RunningServer>,
    bind_error: Option<String>,
}

struct GatewayHttpServerInner {
    capabilities: CapabilitiesService,
    ai_gateway: AiGateway,
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    clock: Arc<dyn Clock>,
    state: Mutex<ServerState>,
    next_connection: Arc<AtomicU64>,
    active_connections: Arc<AtomicUsize>,
}

impl Drop for GatewayHttpServerInner {
    fn drop(&mut self) {
        let running = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .running
            .take();
        if let Some(running) = running {
            running.stop.store(true, Ordering::SeqCst);
            for stream in running
                .connections
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .values()
            {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
            if let Some(thread) = running.accept_thread {
                let _ = thread.join();
            }
        }
    }
}

#[derive(Clone)]
pub struct GatewayHttpServer {
    inner: Arc<GatewayHttpServerInner>,
}

impl GatewayHttpServer {
    pub fn new(
        capabilities: CapabilitiesService,
        ai_gateway: AiGateway,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            inner: Arc::new(GatewayHttpServerInner {
                capabilities,
                ai_gateway,
                clock,
                state: Mutex::new(ServerState {
                    running: None,
                    bind_error: None,
                }),
                next_connection: Arc::new(AtomicU64::new(1)),
                active_connections: Arc::new(AtomicUsize::new(0)),
            }),
        }
    }

    pub fn is_listening(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .running
            .is_some()
    }

    pub fn local_addr(&self) -> Option<SocketAddr> {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let running = state.running.as_ref()?;
        Some(SocketAddr::from(([127, 0, 0, 1], running.port)))
    }

    pub fn port(&self) -> Option<u16> {
        self.local_addr().map(|addr| addr.port())
    }

    pub fn last_bind_error(&self) -> Option<String> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .bind_error
            .clone()
    }

    pub fn active_connections(&self) -> usize {
        self.inner.active_connections.load(Ordering::SeqCst)
    }

    pub fn start(&self, port: u16) -> Result<(), String> {
        if !(1024..=65535).contains(&port) {
            return Err("gateway port must be within 1024..=65535".to_string());
        }
        {
            let state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(running) = &state.running {
                if running.port == port {
                    drop(state);
                    self.inner
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .bind_error = None;
                    return Ok(());
                }
            }
        }
        self.stop();
        let listener = match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => listener,
            Err(error) => {
                let message = format!("cannot bind 127.0.0.1:{port}: {error}");
                self.inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .bind_error = Some(message.clone());
                return Err(message);
            }
        };
        if let Err(error) = listener.set_nonblocking(true) {
            let message = format!("cannot configure gateway listener: {error}");
            self.inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .bind_error = Some(message.clone());
            return Err(message);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let connections = Arc::new(Mutex::new(HashMap::new()));
        let worker_stop = stop.clone();
        let worker_connections = connections.clone();
        let worker_next = self.inner.next_connection.clone();
        let worker_active = self.inner.active_connections.clone();
        let capabilities = self.inner.capabilities.clone();
        let ai_gateway = self.inner.ai_gateway.clone();
        let accept_thread = thread::Builder::new()
            .name("pm-gateway-http".to_string())
            .spawn(move || {
                while !worker_stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            if worker_stop.load(Ordering::SeqCst) {
                                let _ = stream.shutdown(std::net::Shutdown::Both);
                                break;
                            }
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_nodelay(true);
                            let _ = stream.set_read_timeout(Some(StdDuration::from_millis(200)));
                            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                            let connection_id = worker_next.fetch_add(1, Ordering::SeqCst);
                            if let Ok(clone) = stream.try_clone() {
                                worker_connections
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .insert(connection_id, clone);
                            }
                            worker_active.fetch_add(1, Ordering::SeqCst);
                            let capabilities = capabilities.clone();
                            let ai_gateway = ai_gateway.clone();
                            let connections = worker_connections.clone();
                            let active = worker_active.clone();
                            let stop_for_connection = worker_stop.clone();
                            let spawned = thread::Builder::new()
                                .name(format!("pm-gateway-conn-{connection_id}"))
                                .spawn(move || {
                                    let mut stream = stream;
                                    serve_connection(
                                        &mut stream,
                                        &capabilities,
                                        &ai_gateway,
                                        &stop_for_connection,
                                    );
                                    connections
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                                        .remove(&connection_id);
                                    active.fetch_sub(1, Ordering::SeqCst);
                                });
                            if spawned.is_err() {
                                worker_connections
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .remove(&connection_id);
                                worker_active.fetch_sub(1, Ordering::SeqCst);
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(StdDuration::from_millis(10));
                        }
                        Err(_) => {
                            if worker_stop.load(Ordering::SeqCst) {
                                break;
                            }
                            thread::sleep(StdDuration::from_millis(10));
                        }
                    }
                }
            })
            .map_err(|error| {
                let message = format!("cannot start gateway listener thread: {error}");
                self.inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .bind_error = Some(message.clone());
                message
            })?;
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.running = Some(RunningServer {
            port,
            stop,
            accept_thread: Some(accept_thread),
            connections,
        });
        state.bind_error = None;
        Ok(())
    }

    pub fn stop(&self) {
        let running = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .running
            .take();
        let Some(mut running) = running else {
            return;
        };
        running.stop.store(true, Ordering::SeqCst);
        {
            let connections = running
                .connections
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for stream in connections.values() {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        }
        if let Some(thread) = running.accept_thread.take() {
            let _ = thread.join();
        }
        let deadline = std::time::Instant::now() + StdDuration::from_millis(500);
        while self.active_connections() > 0 && std::time::Instant::now() < deadline {
            thread::sleep(StdDuration::from_millis(5));
        }
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .bind_error = None;
    }

    /// Apply the persisted gateway setting: explicit enable starts/stops the
    /// loopback listener; disabling always closes it.
    pub fn apply_settings(&self, settings: &GatewaySettings) -> Result<(), String> {
        if settings.enabled {
            self.start(settings.port)
        } else {
            self.stop();
            Ok(())
        }
    }

    pub fn shutdown(&self) {
        self.stop();
        self.inner.capabilities.release_all_mounts();
    }
}

// ---------------------------------------------------------------------------
// Minimal HTTP/1.1 connection handling (one request per connection)
// ---------------------------------------------------------------------------

struct ParsedRequest {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

enum ReadFailure {
    Empty,
    BadRequest(String),
    TooLarge,
}

impl From<std::io::Error> for ReadFailure {
    fn from(_: std::io::Error) -> Self {
        Self::Empty
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
}

fn read_http_request(
    stream: &mut TcpStream,
    stop: &AtomicBool,
) -> Result<ParsedRequest, ReadFailure> {
    let started = Instant::now();
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if stop.load(Ordering::SeqCst) {
            return Err(ReadFailure::Empty);
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err(ReadFailure::TooLarge);
        }
        if started.elapsed() >= IO_TIMEOUT {
            return Err(ReadFailure::BadRequest("request timed out".into()));
        }
        let read = match stream.read(&mut chunk) {
            Ok(read) => read,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(_) => return Err(ReadFailure::Empty),
        };
        if read == 0 {
            if buffer.is_empty() {
                return Err(ReadFailure::Empty);
            }
            return Err(ReadFailure::BadRequest("incomplete HTTP headers".into()));
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_header_end(&buffer) {
            break position;
        }
    };
    let head_bytes = &buffer[..header_end];
    let head = String::from_utf8_lossy(head_bytes);
    let mut lines = head.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| ReadFailure::BadRequest("missing request line".into()))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| ReadFailure::BadRequest("missing method".into()))?
        .to_ascii_uppercase();
    let target = parts
        .next()
        .ok_or_else(|| ReadFailure::BadRequest("missing request target".into()))?;
    let target = if let Some(stripped) = target.strip_prefix("http://127.0.0.1") {
        stripped
    } else {
        target
    };
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_string(), query.to_string()),
        None => (target.to_string(), String::new()),
    };
    if !path.starts_with('/') {
        return Err(ReadFailure::BadRequest("request target must be absolute path".into()));
    }
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(ReadFailure::BadRequest("malformed header".into()));
        };
        headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
    }
    if headers
        .get("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
    {
        return Err(ReadFailure::BadRequest(
            "Transfer-Encoding: chunked is not supported".into(),
        ));
    }
    let content_length = match headers.get("content-length") {
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| ReadFailure::BadRequest("invalid Content-Length".into()))?,
        None => 0,
    };
    if content_length > MAX_BODY_BYTES {
        return Err(ReadFailure::TooLarge);
    }
    let body_start = header_end + 4;
    while buffer.len() < body_start + content_length {
        if stop.load(Ordering::SeqCst) {
            return Err(ReadFailure::Empty);
        }
        if started.elapsed() >= IO_TIMEOUT {
            return Err(ReadFailure::BadRequest("request timed out".into()));
        }
        let read = match stream.read(&mut chunk) {
            Ok(read) => read,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(_) => return Err(ReadFailure::Empty),
        };
        if read == 0 {
            return Err(ReadFailure::BadRequest("incomplete request body".into()));
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > body_start + MAX_BODY_BYTES {
            return Err(ReadFailure::TooLarge);
        }
    }
    let body = buffer[body_start..body_start + content_length].to_vec();
    Ok(ParsedRequest {
        method,
        path,
        query,
        headers,
        body,
    })
}

struct OutgoingResponse {
    status: u16,
    content_type: String,
    body: String,
    sse: bool,
}

fn json_response(status: u16, value: Value) -> OutgoingResponse {
    OutgoingResponse {
        status,
        content_type: "application/json".to_string(),
        body: value.to_string(),
        sse: false,
    }
}

fn raw_response(status: u16, content_type: String, body: String, sse: bool) -> OutgoingResponse {
    OutgoingResponse {
        status,
        content_type,
        body,
        sse,
    }
}

fn capability_error_response(error: &CapabilityError) -> OutgoingResponse {
    json_response(error.status_code(), error.to_json())
}

fn openai_error(message: &str) -> String {
    json!({
        "error": {
            "message": message,
            "type": "invalid_request_error",
            "code": "invalid_request",
        }
    })
    .to_string()
}

fn bearer_token(headers: &HashMap<String, String>) -> String {
    headers
        .get("authorization")
        .and_then(|value| {
            let (scheme, token) = value.split_once(' ')?;
            if scheme.eq_ignore_ascii_case("bearer") {
                Some(token.trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_default()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                out.push(((high << 4) | low) as u8);
                index += 3;
                continue;
            }
        }
        if bytes[index] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[index]);
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        let (name, value) = match pair.split_once('=') {
            Some((name, value)) => (name, value),
            None => (pair, ""),
        };
        if percent_decode(name) == key {
            return Some(percent_decode(value));
        }
    }
    None
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "OK",
    }
}

fn serve_connection(
    stream: &mut TcpStream,
    capabilities: &CapabilitiesService,
    ai_gateway: &AiGateway,
    stop: &AtomicBool,
) {
    let mount_id = format!("http-{}", Uuid::new_v4());
    let response = match read_http_request(stream, stop) {
        Ok(request) => route_request(&request, capabilities, ai_gateway),
        Err(ReadFailure::Empty) => return,
        Err(ReadFailure::BadRequest(message)) => json_response(
            400,
            json!({"code": "bad_request", "message": message}),
        ),
        Err(ReadFailure::TooLarge) => json_response(
            413,
            json!({"code": "payload_too_large", "message": "request exceeds gateway limits"}),
        ),
    };
    let _ = write_outgoing_response(stream, &response, capabilities, &mount_id);
    capabilities.connection_closed(&mount_id);
}

fn write_outgoing_response(
    stream: &mut TcpStream,
    response: &OutgoingResponse,
    capabilities: &CapabilitiesService,
    mount_id: &str,
) -> std::io::Result<()> {
    let head = if response.sse {
        format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nCache-Control: no-cache\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n\r\n",
            response.status,
            reason_phrase(response.status),
            response.content_type,
        )
    } else {
        format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\r\n",
            response.status,
            reason_phrase(response.status),
            response.content_type,
            response.body.len(),
        )
    };
    if response.sse {
        let stream_id = capabilities.begin_stream(mount_id);
        if stream.write_all(head.as_bytes()).is_err() {
            capabilities.abort_mount_streams(mount_id);
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "client disconnected",
            ));
        }
        let mut ok = true;
        for piece in response.body.split_inclusive('\n') {
            if stream.write_all(piece.as_bytes()).is_err() || stream.flush().is_err() {
                ok = false;
                break;
            }
        }
        if ok {
            capabilities.end_stream(mount_id, &stream_id);
            Ok(())
        } else {
            capabilities.abort_mount_streams(mount_id);
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "client disconnected during SSE stream",
            ))
        }
    } else {
        stream.write_all(head.as_bytes())?;
        if !response.body.is_empty() {
            stream.write_all(response.body.as_bytes())?;
        }
        stream.flush()
    }
}

fn route_request(
    request: &ParsedRequest,
    capabilities: &CapabilitiesService,
    ai_gateway: &AiGateway,
) -> OutgoingResponse {
    let token = bearer_token(&request.headers);
    if request.path == "/v1/models" && request.method == "GET" {
        let response = ai_gateway.list_models(&token);
        return raw_response(
            response.status_code,
            response.content_type,
            response.body,
            false,
        );
    }
    if request.path == "/v1/chat/completions" && request.method == "POST" {
        let value: Value = match serde_json::from_slice(&request.body) {
            Ok(value) => value,
            Err(_) => {
                return raw_response(
                    400,
                    "application/json".to_string(),
                    openai_error("request body must be valid JSON"),
                    false,
                )
            }
        };
        let response = ai_gateway.proxy_chat_completion(&token, value);
        if response.streamed && response.status_code == 200 {
            return raw_response(
                response.status_code,
                response.content_type,
                response.body,
                true,
            );
        }
        return raw_response(
            response.status_code,
            response.content_type,
            response.body,
            false,
        );
    }
    if request.path == "/mcp" {
        return route_mcp(request, &token, capabilities);
    }
    if request.path == "/api/v1/capabilities"
        || request.path.starts_with("/api/v1/capabilities/")
    {
        return route_capabilities(request, &token, capabilities);
    }
    json_response(
        404,
        json!({"code": "not_found", "message": "endpoint was not found"}),
    )
}

fn route_mcp(
    request: &ParsedRequest,
    token: &str,
    capabilities: &CapabilitiesService,
) -> OutgoingResponse {
    if request.method != "POST" {
        return json_response(
            405,
            json!({"code": "method_not_allowed", "message": "MCP endpoint accepts POST only"}),
        );
    }
    let caller = match capabilities.authenticate(token, crate::application::ai_gateway::GatewayEntryType::Mcp) {
        Ok(caller) => caller,
        Err(error) => return capability_error_response(&error),
    };
    let payload: Value = match serde_json::from_slice(&request.body) {
        Ok(payload) => payload,
        Err(_) => {
            return json_response(
                400,
                json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": {"code": -32700, "message": "Parse error"}
                }),
            )
        }
    };
    match crate::interfaces::mcp::handle_json_rpc(capabilities, &caller, &payload) {
        Some(response) => json_response(200, response),
        None => raw_response(202, "application/json".to_string(), String::new(), false),
    }
}

fn route_capabilities(
    request: &ParsedRequest,
    token: &str,
    capabilities: &CapabilitiesService,
) -> OutgoingResponse {
    let caller = match capabilities.authenticate(
        token,
        crate::application::ai_gateway::GatewayEntryType::HttpApi,
    ) {
        Ok(caller) => caller,
        Err(error) => return capability_error_response(&error),
    };
    let rest = request
        .path
        .strip_prefix("/api/v1/capabilities")
        .unwrap_or("")
        .trim_matches('/');
    let segments: Vec<String> = if rest.is_empty() {
        Vec::new()
    } else {
        rest.split('/').map(percent_decode).collect()
    };
    let segment = |index: usize| segments.get(index).map(String::as_str);
    let method = request.method.as_str();
    let result: Result<(u16, Value), CapabilityError> = match (method, segments.len()) {
        ("GET", 0) => capabilities
            .targets(&caller)
            .and_then(|targets| {
                serde_json::to_value(targets)
                    .map_err(|error| CapabilityError::internal(error.to_string()))
            })
            .map(|value| (200, Value::Array(value.as_array().cloned().unwrap_or_default()))),
        ("GET", 1) if segment(0) == Some("targets") => capabilities
            .targets(&caller)
            .and_then(|targets| {
                serde_json::to_value(targets)
                    .map_err(|error| CapabilityError::internal(error.to_string()))
            })
            .map(|value| (200, Value::Array(value.as_array().cloned().unwrap_or_default()))),
        ("POST", 3) if segment(0) == Some("tasks") && segment(2) == Some("run") => {
            let registration_id = segment(1).unwrap_or("");
            let idempotency_key = request
                .headers
                .get("idempotency-key")
                .map(String::as_str);
            parse_run_inputs(&request.body).and_then(|inputs| {
                capabilities
                    .run_task(&caller, registration_id, inputs, idempotency_key)
                    .and_then(|receipt| {
                        serde_json::to_value(receipt)
                            .map_err(|error| CapabilityError::internal(error.to_string()))
                    })
                    .map(|value| (202, value))
            })
        }
        ("GET", 2) if segment(0) == Some("requests") => capabilities
            .get_request(&caller, segment(1).unwrap_or(""))
            .map(|value| (200, value)),
        ("POST", 3) if segment(0) == Some("requests") && segment(2) == Some("cancel") => {
            capabilities
                .cancel_request(&caller, segment(1).unwrap_or(""))
                .map(|value| (200, value))
        }
        ("GET", 2) if segment(0) == Some("executions") => capabilities
            .get_execution(&caller, segment(1).unwrap_or(""))
            .map(|value| (200, value)),
        ("GET", 3) if segment(0) == Some("executions") && segment(2) == Some("result") => {
            let cursor = query_param(&request.query, "cursor");
            capabilities
                .get_execution_result(&caller, segment(1).unwrap_or(""), cursor.as_deref())
                .map(|value| (200, value))
        }
        ("GET", 3) if segment(0) == Some("executions") && segment(2) == Some("artifacts") => {
            let cursor = query_param(&request.query, "cursor");
            capabilities
                .get_artifacts(&caller, segment(1).unwrap_or(""), cursor.as_deref())
                .map(|value| (200, value))
        }
        ("POST", 3) if segment(0) == Some("executions") && segment(2) == Some("stop") => {
            capabilities
                .stop_execution(&caller, segment(1).unwrap_or(""))
                .map(|value| (202, value))
        }
        ("GET", 3) if segment(0) == Some("services") && segment(2) == Some("status") => {
            capabilities
                .service_status(&caller, segment(1).unwrap_or(""))
                .map(|value| (200, value))
        }
        ("POST", 3) if segment(0) == Some("services") && segment(2) == Some("start") => {
            capabilities
                .service_start(&caller, segment(1).unwrap_or(""))
                .and_then(|receipt| {
                    serde_json::to_value(receipt)
                        .map_err(|error| CapabilityError::internal(error.to_string()))
                })
                .map(|value| (202, value))
        }
        ("POST", 3) if segment(0) == Some("services") && segment(2) == Some("stop") => {
            capabilities
                .service_stop(&caller, segment(1).unwrap_or(""))
                .and_then(|receipt| {
                    serde_json::to_value(receipt)
                        .map_err(|error| CapabilityError::internal(error.to_string()))
                })
                .map(|value| (202, value))
        }
        ("POST", 3) if segment(0) == Some("services") && segment(2) == Some("restart") => {
            capabilities
                .service_restart(&caller, segment(1).unwrap_or(""))
                .and_then(|receipt| {
                    serde_json::to_value(receipt)
                        .map_err(|error| CapabilityError::internal(error.to_string()))
                })
                .map(|value| (202, value))
        }
        _ => {
            return json_response(
                404,
                json!({"code": "not_found", "message": "capability endpoint was not found"}),
            )
        }
    };
    match result {
        Ok((status, value)) => json_response(status, value),
        Err(error) => capability_error_response(&error),
    }
}

fn parse_run_inputs(
    body: &[u8],
) -> Result<Option<Map<String, Value>>, CapabilityError> {
    if body.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Ok(None);
    }
    let value: Value = serde_json::from_slice(body)
        .map_err(|_| CapabilityError::invalid_argument("request body must be valid JSON"))?;
    let object = value
        .as_object()
        .ok_or_else(|| CapabilityError::invalid_argument("request body must be a JSON object"))?;
    if let Some(extra) = object.keys().find(|key| key.as_str() != "inputs") {
        return Err(CapabilityError::invalid_argument(format!(
            "unexpected request field `{extra}`"
        )));
    }
    match object.get("inputs") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(inputs)) => Ok(Some(inputs.clone())),
        Some(_) => Err(CapabilityError::invalid_argument(
            "inputs must be a JSON object",
        )),
    }
}

// ---------------------------------------------------------------------------
// Tests (offline; loopback temporary ports only, no external network)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::ai_gateway::{
        ExternalCallerInput, GatewayAuditQuery, GatewayEntryType,
    };
    use crate::application::capabilities::test_support::{Harness, Reply};
    use chrono::Duration as ChronoDuration;
    use std::net::TcpStream;

    struct RawResponse {
        status: u16,
        headers: HashMap<String, String>,
        body: String,
    }

    impl RawResponse {
        fn json(&self) -> Value {
            serde_json::from_str(&self.body).unwrap_or_else(|error| {
                panic!("invalid JSON response body `{}`: {error}", self.body)
            })
        }
    }

    fn free_loopback_port() -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.local_addr().unwrap().port()
    }

    fn send_http(
        port: u16,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> RawResponse {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let _ = stream.set_read_timeout(Some(StdDuration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(StdDuration::from_secs(5)));
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        );
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str("\r\n");
        request.push_str(body);
        stream.write_all(request.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        parse_raw_response(&raw)
    }

    fn parse_raw_response(raw: &[u8]) -> RawResponse {
        let split = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("malformed HTTP response: {}", String::from_utf8_lossy(raw)));
        let head = String::from_utf8_lossy(&raw[..split]);
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap();
        let status = status_line
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        let mut headers = HashMap::new();
        for line in lines {
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
            }
        }
        RawResponse {
            status,
            headers,
            body: String::from_utf8_lossy(&raw[split + 4..]).into_owned(),
        }
    }

    fn test_server(label: &str) -> (Harness, GatewayHttpServer, u16) {
        let h = Harness::new(label);
        let server = GatewayHttpServer::new(
            h.capabilities.clone(),
            h.ai_gateway.clone(),
            h.clock.clone(),
        );
        let port = free_loopback_port();
        server.start(port).unwrap();
        (h, server, port)
    }

    fn ok_chat_reply() -> Reply {
        Reply::Ok(
            200,
            json!({
                "id": "chatcmpl-http",
                "object": "chat.completion",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "hello back"}}],
                "usage": {"prompt_tokens": 5, "completion_tokens": 7, "total_tokens": 12}
            })
            .to_string(),
        )
    }

    #[test]
    fn gateway_listener_defaults_off_binds_loopback_only_and_starts_stops_explicitly() {
        let h = Harness::new("http-default-off");
        let server = GatewayHttpServer::new(
            h.capabilities.clone(),
            h.ai_gateway.clone(),
            h.clock.clone(),
        );
        assert!(!server.is_listening());
        assert!(server.local_addr().is_none());
        assert!(server.last_bind_error().is_none());

        // Invalid port rejected without listening.
        assert!(server.start(80).is_err());
        assert!(!server.is_listening());

        // Occupied port reports an explicit bind error and stays stopped.
        let port = free_loopback_port();
        let occupied = TcpListener::bind(("127.0.0.1", port)).unwrap();
        assert!(server.start(port).is_err());
        assert!(!server.is_listening());
        assert!(server.last_bind_error().unwrap().contains("cannot bind"));
        drop(occupied);

        // Explicit start binds only 127.0.0.1:<port> and serves loopback.
        server.start(port).unwrap();
        assert!(server.is_listening());
        assert_eq!(
            server.local_addr().unwrap(),
            SocketAddr::from(([127, 0, 0, 1], port))
        );
        assert!(server.last_bind_error().is_none());
        let response = send_http(port, "GET", "/api/v1/capabilities", &[], "");
        assert_eq!(response.status, 401);
        assert_eq!(response.json()["code"], "unauthorized");

        // Explicit stop closes the listener.
        server.stop();
        assert!(!server.is_listening());
        assert!(server.local_addr().is_none());
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    }

    #[test]
    fn http_ai_proxy_lists_models_charges_and_streams_sse_with_injected_transport() {
        let (h, server, port) = test_server("http-ai");
        let auth_models = format!("Bearer {}", h.caller_token);
        let headers = [("Authorization", auth_models.as_str())];

        // Unauthorized /v1/models.
        let unauth = send_http(port, "GET", "/v1/models", &[], "");
        assert_eq!(unauth.status, 401);
        assert_eq!(unauth.json()["error"]["code"], "invalid_token");

        // Authorized logical models only.
        let models = send_http(port, "GET", "/v1/models", &headers, "");
        assert_eq!(models.status, 200);
        assert_eq!(models.headers.get("content-type").unwrap(), "application/json");
        assert_eq!(models.json()["object"], "list");
        assert_eq!(models.json()["data"][0]["id"], "fast");

        // Non-streaming chat completion.
        let auth_chat = format!("Bearer {}", h.caller_token);
        let chat_headers = [
            ("Authorization", auth_chat.as_str()),
            ("Content-Type", "application/json"),
        ];
        h.transport.push(ok_chat_reply());
        let chat = send_http(
            port,
            "POST",
            "/v1/chat/completions",
            &chat_headers,
            &json!({
                "model": "fast",
                "messages": [{"role": "user", "content": "HTTP-PROMPT-MARKER"}]
            })
            .to_string(),
        );
        assert_eq!(chat.status, 200, "body {}", chat.body);
        assert_eq!(chat.json()["choices"][0]["message"]["content"], "hello back");
        assert_eq!(chat.json()["usage"]["prompt_tokens"], 5);

        // Streaming chat completion writes SSE chunks with usage requested.
        h.transport.push(Reply::Ok(
            200,
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n".to_string(),
        ));
        let streamed = send_http(
            port,
            "POST",
            "/v1/chat/completions",
            &chat_headers,
            &json!({
                "model": "fast",
                "stream": true,
                "messages": [{"role": "user", "content": "stream prompt"}]
            })
            .to_string(),
        );
        assert_eq!(streamed.status, 200, "body {}", streamed.body);
        assert_eq!(
            streamed.headers.get("content-type").unwrap(),
            "text/event-stream"
        );
        assert!(streamed.body.contains("data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}"));
        assert!(streamed.body.contains("data: [DONE]"));
        assert_eq!(h.capabilities.active_streams(), 0);

        let calls = h.transport.calls();
        assert!(calls.len() >= 2);
        let last_body: Value = serde_json::from_slice(&calls.last().unwrap().body).unwrap();
        assert_eq!(last_body["stream"], true);
        assert_eq!(last_body["stream_options"]["include_usage"], true);

        let audit = h
            .ai_gateway
            .list_gateway_audit(GatewayAuditQuery {
                principal_id: Some(h.caller_id.clone()),
                entry_type: Some(GatewayEntryType::AiProxy),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(audit.len(), 2);
        assert!(audit.iter().all(|record| record.status_code == 200));
        let ledger = format!("{audit:?}");
        assert!(!ledger.contains("HTTP-PROMPT-MARKER"));
        assert!(!ledger.contains(&h.caller_token));
        server.stop();
    }

    #[test]
    fn http_capabilities_enforce_tokens_and_acl_audit_and_share_control_rate_limit_with_mcp() {
        let (h, server, port) = test_server("http-cap");
        let auth = format!("Bearer {}", h.caller_token);
        let headers = [("Authorization", auth.as_str())];

        let unauth = send_http(port, "GET", "/api/v1/capabilities", &[], "");
        assert_eq!(unauth.status, 401);
        assert_eq!(unauth.json()["code"], "unauthorized");

        let empty = send_http(port, "GET", "/api/v1/capabilities", &headers, "");
        assert_eq!(empty.status, 200);
        assert_eq!(empty.json(), json!([]));

        let run_path = format!(
            "/api/v1/capabilities/tasks/{}/run",
            h.task_registration
        );
        let denied = send_http(
            port,
            "POST",
            &run_path,
            &headers,
            &json!({"inputs": {"message": "HTTP-CAP-IN"}}).to_string(),
        );
        assert_eq!(denied.status, 403);
        assert_eq!(denied.json()["code"], "acl_denied");

        h.grant(&h.caller_id, &h.task_registration, true, true, false);
        let listed = send_http(port, "GET", "/api/v1/capabilities", &headers, "");
        assert_eq!(listed.status, 200);
        let targets = listed.json();
        assert_eq!(targets.as_array().unwrap().len(), 1);
        assert_eq!(targets[0]["registrationId"], h.task_registration);
        assert_eq!(targets[0]["grants"]["trigger"], true);

        let mut run_headers = vec![
            ("Authorization".to_string(), auth.clone()),
            ("Idempotency-Key".to_string(), "http-idem-1".to_string()),
        ];
        let started = send_http(
            port,
            "POST",
            &run_path,
            &run_headers
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect::<Vec<_>>(),
            &json!({"inputs": {"message": "HTTP-CAP-IN"}}).to_string(),
        );
        assert_eq!(started.status, 202, "body {}", started.body);
        let receipt = started.json();
        assert_eq!(receipt["outcome"], "started");
        let request_id = receipt["requestId"].as_str().unwrap().to_string();
        let execution_id = h.wait_execution_terminal(&request_id);

        let request = send_http(
            port,
            "GET",
            &format!("/api/v1/capabilities/requests/{request_id}"),
            &headers,
            "",
        );
        assert_eq!(request.status, 200);
        assert_eq!(request.json()["requestId"], request_id);

        let execution = send_http(
            port,
            "GET",
            &format!("/api/v1/capabilities/executions/{execution_id}"),
            &headers,
            "",
        );
        assert_eq!(execution.status, 200);
        assert_eq!(execution.json()["executionId"], execution_id);

        let result = send_http(
            port,
            "GET",
            &format!("/api/v1/capabilities/executions/{execution_id}/result"),
            &headers,
            "",
        );
        assert_eq!(result.status, 200);
        assert_eq!(result.json()["executionId"], execution_id);
        let artifacts = send_http(
            port,
            "GET",
            &format!("/api/v1/capabilities/executions/{execution_id}/artifacts"),
            &headers,
            "",
        );
        assert_eq!(artifacts.status, 200);
        assert_eq!(artifacts.json()["items"], json!([]));

        // Other caller has no grant -> object hidden (404).
        let second_auth = format!("Bearer {}", h.second_caller_token);
        let second_headers = [("Authorization", second_auth.as_str())];
        let hidden = send_http(
            port,
            "GET",
            &format!("/api/v1/capabilities/requests/{request_id}"),
            &second_headers,
            "",
        );
        assert_eq!(hidden.status, 404);
        assert_eq!(hidden.json()["code"], "not_found");

        // Stop requires explicit stop grant; after grant, terminal conflict is 409.
        let no_stop = send_http(
            port,
            "POST",
            &format!("/api/v1/capabilities/executions/{execution_id}/stop"),
            &headers,
            "",
        );
        assert_eq!(no_stop.status, 403);
        assert_eq!(no_stop.json()["code"], "acl_denied");
        h.grant(&h.caller_id, &h.task_registration, true, true, true);
        let conflict = send_http(
            port,
            "POST",
            &format!("/api/v1/capabilities/executions/{execution_id}/stop"),
            &headers,
            "",
        );
        assert_eq!(conflict.status, 409);
        assert_eq!(conflict.json()["code"], "conflict");
        let cancel_conflict = send_http(
            port,
            "POST",
            &format!("/api/v1/capabilities/requests/{request_id}/cancel"),
            &headers,
            "",
        );
        assert_eq!(cancel_conflict.status, 409);

        // Envelope / idempotency validation.
        let bad_body = send_http(port, "POST", &run_path, &headers, "[]");
        assert_eq!(bad_body.status, 400);
        assert_eq!(bad_body.json()["code"], "invalid_argument");
        run_headers.push(("Idempotency-Key".to_string(), "bad!".to_string()));
        let bad_inputs = send_http(
            port,
            "POST",
            &run_path,
            &[
                ("Authorization", auth.as_str()),
                ("Idempotency-Key", "bad!"),
            ],
            &json!({"inputs": {"message": "x"}}).to_string(),
        );
        assert_eq!(bad_inputs.status, 400);
        assert_eq!(bad_inputs.json()["code"], "invalid_argument");

        let ledger = h
            .ai_gateway
            .list_gateway_audit(GatewayAuditQuery {
                principal_id: Some(h.caller_id.clone()),
                entry_type: Some(GatewayEntryType::HttpApi),
                limit: Some(100),
                ..Default::default()
            })
            .unwrap();
        assert!(ledger
            .iter()
            .any(|record| record.action == "task.run" && record.status_code == 202));
        assert!(ledger
            .iter()
            .any(|record| record.action == "task.run" && record.status_code == 403));
        assert!(ledger.iter().all(|record| record.status_code != 401));
        let ledger_text = format!("{ledger:?}");
        assert!(!ledger_text.contains("HTTP-CAP-IN"));
        assert!(!ledger_text.contains(&h.caller_token));

        // Control-plane RPM bucket is shared between HTTP API and MCP.
        h.clock.advance(ChronoDuration::seconds(61));
        let mut update = ExternalCallerInput::new("Bot");
        update.allowed_models = vec!["fast".into()];
        update.default_model = Some("fast".into());
        update.control_rpm_limit = 2;
        h.ai_gateway
            .update_external_caller(&h.caller_id, update)
            .unwrap();
        let first = send_http(port, "GET", "/api/v1/capabilities", &headers, "");
        assert_eq!(first.status, 200);
        let mcp_body = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-03-26", "capabilities": {}}
        })
        .to_string();
        let mcp = send_http(
            port,
            "POST",
            "/mcp",
            &[
                ("Authorization", auth.as_str()),
                ("Content-Type", "application/json"),
            ],
            &mcp_body,
        );
        assert_eq!(mcp.status, 200, "body {}", mcp.body);
        let limited = send_http(port, "GET", "/api/v1/capabilities", &headers, "");
        assert_eq!(limited.status, 429);
        assert_eq!(limited.json()["code"], "rate_limited");
        let limited_mcp = send_http(
            port,
            "POST",
            "/mcp",
            &[
                ("Authorization", auth.as_str()),
                ("Content-Type", "application/json"),
            ],
            &mcp_body,
        );
        assert_eq!(limited_mcp.status, 429);
        // AI model proxy has its own rpm policy and is not throttled by control bucket.
        let models = send_http(port, "GET", "/v1/models", &headers, "");
        assert_eq!(models.status, 200);

        // Revoking model permissions stops model calls; disabling caller stops auth.
        let mut revoked = ExternalCallerInput::new("Bot");
        revoked.control_rpm_limit = 100;
        h.ai_gateway
            .update_external_caller(&h.caller_id, revoked)
            .unwrap();
        h.grant(&h.caller_id, &h.task_registration, false, false, false);
        let after_revoke = send_http(port, "POST", &run_path, &headers, "{}");
        assert_eq!(after_revoke.status, 403);
        h.ai_gateway
            .set_external_caller_enabled(&h.caller_id, false)
            .unwrap();
        let disabled = send_http(port, "GET", "/api/v1/capabilities", &headers, "");
        assert_eq!(disabled.status, 401);
        server.stop();
    }

    #[test]
    fn http_mcp_endpoint_round_trip_and_stop_cleans_partial_connections() {
        let (h, server, port) = test_server("http-mcp");
        h.grant(&h.caller_id, &h.task_registration, true, true, true);
        let auth = format!("Bearer {}", h.caller_token);
        let headers = [
            ("Authorization", auth.as_str()),
            ("Content-Type", "application/json"),
        ];

        let unauth = send_http(port, "POST", "/mcp", &[("Content-Type", "application/json")], "{}");
        assert_eq!(unauth.status, 401);
        let get_method = send_http(port, "GET", "/mcp", &headers, "");
        assert_eq!(get_method.status, 405);

        let init = send_http(
            port,
            "POST",
            "/mcp",
            &headers,
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": "2025-03-26", "capabilities": {}}
            })
            .to_string(),
        );
        assert_eq!(init.status, 200);
        assert_eq!(init.json()["result"]["protocolVersion"], "2025-03-26");

        let notification = send_http(
            port,
            "POST",
            "/mcp",
            &headers,
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
        );
        assert_eq!(notification.status, 202);
        assert!(notification.body.is_empty());

        let tools = send_http(
            port,
            "POST",
            "/mcp",
            &headers,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}).to_string(),
        );
        assert_eq!(tools.status, 200);
        let names: Vec<String> = tools.json()["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_string())
            .collect();
        assert!(names.contains(&"task_run__home_test_task-a".to_string()));
        assert!(names.contains(&"task_stop__home_test_task-a".to_string()));
        assert!(!names.iter().any(|name| name.starts_with("service_")));

        let call = send_http(
            port,
            "POST",
            "/mcp",
            &headers,
            &json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "task_run__home_test_task-a",
                    "arguments": {"inputs": {"message": "MCP-HTTP-IN"}, "idempotencyKey": "mcp-http-1"}
                }
            })
            .to_string(),
        );
        assert_eq!(call.status, 200);
        assert_eq!(call.json()["result"]["isError"], false);
        let receipt: Value = serde_json::from_str(
            call.json()["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(receipt["outcome"], "started");
        let request_id = receipt["requestId"].as_str().unwrap().to_string();
        h.wait_execution_terminal(&request_id);
        let audit = h
            .ai_gateway
            .list_gateway_audit(GatewayAuditQuery {
                principal_id: Some(h.caller_id.clone()),
                entry_type: Some(GatewayEntryType::Mcp),
                ..Default::default()
            })
            .unwrap();
        assert!(audit
            .iter()
            .any(|record| record.action == "task.run" && record.status_code == 202));

        // PM_AI_TOKEN cannot access MCP control entry points.
        let run_token = h
            .ai_gateway
            .issue_run_token(&h.task_registration, "run-mcp-forbidden")
            .unwrap()
            .token;
        let forbidden = send_http(
            port,
            "POST",
            "/mcp",
            &[
                ("Authorization", &format!("Bearer {run_token}")),
                ("Content-Type", "application/json"),
            ],
            &json!({"jsonrpc": "2.0", "id": 4, "method": "ping"}).to_string(),
        );
        assert_eq!(forbidden.status, 403);

        // A half-open client connection is closed and cleaned up on stop.
        let mut idle = TcpStream::connect(("127.0.0.1", port)).unwrap();
        idle.write_all(b"GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1\r\n")
            .unwrap();
        let deadline = std::time::Instant::now() + StdDuration::from_secs(2);
        while server.active_connections() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(StdDuration::from_millis(5));
        }
        assert_eq!(server.active_connections(), 1);
        server.stop();
        assert!(!server.is_listening());
        let deadline = std::time::Instant::now() + StdDuration::from_secs(2);
        while server.active_connections() > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(StdDuration::from_millis(5));
        }
        assert_eq!(server.active_connections(), 0);
        drop(idle);
    }

    #[test]
    fn http_service_capability_endpoints_use_shared_service_control_and_acl() {
        let (h, server, port) = test_server("http-service");
        h.grant(&h.caller_id, &h.service_registration, true, true, true);
        let auth = format!("Bearer {}", h.caller_token);
        let headers = [("Authorization", auth.as_str())];

        let start_path = format!(
            "/api/v1/capabilities/services/{}/start",
            h.service_registration
        );
        let started = send_http(port, "POST", &start_path, &headers, "");
        assert_eq!(started.status, 202, "body {}", started.body);
        assert_eq!(started.json()["outcome"], "started");
        assert!(started.json()["sessionId"].is_string());

        let again = send_http(port, "POST", &start_path, &headers, "");
        assert_eq!(again.status, 202);
        assert_eq!(again.json()["outcome"], "already_running");

        let status_path = format!(
            "/api/v1/capabilities/services/{}/status",
            h.service_registration
        );
        let status = send_http(port, "GET", &status_path, &headers, "");
        assert_eq!(status.status, 200);
        assert_eq!(status.json()["registrationId"], h.service_registration);

        let restart = send_http(
            port,
            "POST",
            &format!(
                "/api/v1/capabilities/services/{}/restart",
                h.service_registration
            ),
            &headers,
            "",
        );
        assert_eq!(restart.status, 202);
        assert_eq!(restart.json()["outcome"], "restarted");

        // Trigger-only second caller cannot read another caller's service status.
        h.grant(&h.second_caller_id, &h.service_registration, false, true, false);
        let second_auth = format!("Bearer {}", h.second_caller_token);
        let hidden = send_http(
            port,
            "GET",
            &status_path,
            &[("Authorization", second_auth.as_str())],
            "",
        );
        assert_eq!(hidden.status, 404);
        let denied_stop = send_http(
            port,
            "POST",
            &format!(
                "/api/v1/capabilities/services/{}/stop",
                h.service_registration
            ),
            &[("Authorization", second_auth.as_str())],
            "",
        );
        assert_eq!(denied_stop.status, 403);
        assert_eq!(denied_stop.json()["code"], "acl_denied");

        let stop = send_http(
            port,
            "POST",
            &format!(
                "/api/v1/capabilities/services/{}/stop",
                h.service_registration
            ),
            &headers,
            "",
        );
        assert_eq!(stop.status, 202);
        assert_eq!(stop.json()["outcome"], "stopped");
        server.stop();
    }
}
