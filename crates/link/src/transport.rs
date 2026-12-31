//! Loopback JSON-lines transport with mutual challenge authentication.
//!
//! One connection performs: client `hello` (protocol, client name, client nonce) → server
//! `challenge` (app, version, capabilities, server nonce) → client `auth` (HMAC proof) → server
//! `welcome` (server HMAC proof), then carries one [`LinkRequest`] and one [`LinkResponse`].
//! The token is never sent; both sides prove they hold it. Connections are bounded by
//! [`MAX_LINE_BYTES`] and timeouts, and the server binds loopback addresses only.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;

use crate::{LinkError, LinkRequest, LinkResponse, MAX_LINE_BYTES, PROTOCOL_VERSION, PeerStatus};

type HmacSha256 = Hmac<Sha256>;

/// Network timeout for handshakes and requests.
pub const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// A peer must authenticate within this time after connecting.
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// Most simultaneous link connections served by one app.
const MAX_CONNECTIONS: usize = 16;

/// Performs the server-side work for an authenticated request.
pub trait LinkHandler: Send + Sync + 'static {
    fn handle(&self, request: LinkRequest) -> LinkResponse;
}

impl<F> LinkHandler for F
where
    F: Fn(LinkRequest) -> LinkResponse + Send + Sync + 'static,
{
    fn handle(&self, request: LinkRequest) -> LinkResponse {
        self(request)
    }
}

/// A connected, mutually authenticated link peer. One request per connection; connect again for
/// another request.
pub struct LinkClient {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    pub app: String,
    pub version: String,
    pub capabilities: Vec<String>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum ServerHandshake {
    Challenge { protocol: u32, app: String, version: String, server_nonce: String, capabilities: Vec<String> },
    Welcome { server_proof: String },
    Error { code: String, message: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClientHelloIn {
    method: String,
    protocol: u32,
    client: String,
    nonce: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClientAuthIn {
    method: String,
    proof: String,
}

impl LinkClient {
    /// Connect to `endpoint` (`host:port`, loopback), authenticate with `token`, and verify the
    /// server's proof. `client` is this application's name shown in the handshake.
    pub fn connect(endpoint: &str, token: &str, client: &str, timeout: Duration) -> Result<Self, LinkError> {
        if token.is_empty() {
            return Err(LinkError::Auth("link token is empty".into()));
        }
        let stream = TcpStream::connect(endpoint).map_err(|error| LinkError::Io(format!("connect {endpoint}: {error}")))?;
        stream.set_read_timeout(Some(timeout)).map_err(io)?;
        stream.set_write_timeout(Some(timeout)).map_err(io)?;
        let mut writer = stream;
        let mut reader = BufReader::new(writer.try_clone().map_err(io)?);
        let client_nonce = random_hex()?;
        send(
            &mut writer,
            &json!({
                "method": "hello",
                "protocol": PROTOCOL_VERSION,
                "client": client,
                "nonce": client_nonce,
            }),
        )?;
        let first = read_message::<ServerHandshake>(&mut reader)?;
        let (server_nonce, app, version, capabilities) = match first {
            ServerHandshake::Challenge { protocol, app, version, server_nonce, capabilities } => {
                if protocol != PROTOCOL_VERSION {
                    return Err(LinkError::Protocol(format!("peer speaks link protocol {protocol} but this build speaks {PROTOCOL_VERSION}")));
                }
                (server_nonce, app, version, capabilities)
            }
            ServerHandshake::Error { code, message } => return Err(LinkError::Remote(format!("{code}: {message}"))),
            ServerHandshake::Welcome { .. } => return Err(LinkError::Protocol("peer sent welcome before challenge".into())),
        };
        let client_proof = proof(token, "client", &client_nonce, &server_nonce)?;
        send(&mut writer, &json!({ "method": "auth", "proof": client_proof }))?;
        match read_message::<ServerHandshake>(&mut reader)? {
            ServerHandshake::Welcome { server_proof } => {
                let expected = proof(token, "server", &client_nonce, &server_nonce)?;
                if !constant_time_eq(server_proof.as_bytes(), expected.as_bytes()) {
                    return Err(LinkError::Auth("peer could not prove it holds the link token".into()));
                }
                Ok(Self { reader, writer, app, version, capabilities })
            }
            ServerHandshake::Error { code, message } => Err(auth_error(&code, message)),
            ServerHandshake::Challenge { .. } => Err(LinkError::Protocol("peer sent a second challenge".into())),
        }
    }

    pub fn status(&self) -> PeerStatus {
        PeerStatus { app: self.app.clone(), version: self.version.clone(), protocol: PROTOCOL_VERSION, capabilities: self.capabilities.clone() }
    }

    /// Send one request and wait for its response. Request validation happens before sending; a
    /// remote `Error` response is returned as [`LinkError::Remote`].
    pub fn request(mut self, request: &LinkRequest) -> Result<LinkResponse, LinkError> {
        request.validate()?;
        send(&mut self.writer, request)?;
        let response = read_message::<LinkResponse>(&mut self.reader)?;
        match response {
            LinkResponse::Error { code, message } => Err(LinkError::Remote(format!("{code}: {message}"))),
            other => Ok(other),
        }
    }
}

/// A bound loopback link server. Dropping it stops accepting connections and joins its thread.
pub struct LinkServer {
    endpoint: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl LinkServer {
    /// Bind `bind` (`127.0.0.1:0` picks a free port) and serve authenticated requests with
    /// `handler`. `token` is compared through the handshake proofs, never transmitted.
    pub fn spawn(bind: &str, token: &str, app: &str, version: &str, capabilities: &[&str], handler: impl LinkHandler) -> Result<Self, LinkError> {
        if !bind.starts_with("127.0.0.1:") && !bind.starts_with("[::1]:") {
            return Err(LinkError::Invalid("link server must bind a loopback address".into()));
        }
        if token.is_empty() {
            return Err(LinkError::Invalid("link server token is empty".into()));
        }
        let listener = TcpListener::bind(bind).map_err(|error| LinkError::Io(format!("bind {bind}: {error}")))?;
        listener.set_nonblocking(true).map_err(io)?;
        let endpoint = listener.local_addr().map_err(io)?.to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let token = token.to_owned();
        let app = app.to_owned();
        let version = version.to_owned();
        let capabilities: Vec<String> = capabilities.iter().map(|value| (*value).to_owned()).collect();
        let handler: Arc<dyn LinkHandler> = Arc::new(handler);
        let active = Arc::new(AtomicUsize::new(0));
        let thread = std::thread::Builder::new()
            .name("filmcraft-link-server".into())
            .spawn(move || {
                while !stop_thread.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if active.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
                                active.fetch_sub(1, Ordering::AcqRel);
                                continue;
                            }
                            let token = token.clone();
                            let app = app.clone();
                            let version = version.clone();
                            let capabilities = capabilities.clone();
                            let handler = Arc::clone(&handler);
                            let release = Arc::clone(&active);
                            if let Err(error) = std::thread::Builder::new().name("filmcraft-link-conn".into()).spawn(move || {
                                struct Release(Arc<AtomicUsize>);
                                impl Drop for Release {
                                    fn drop(&mut self) {
                                        self.0.fetch_sub(1, Ordering::AcqRel);
                                    }
                                }
                                let _release = Release(release);
                                serve_connection(stream, &token, &app, &version, &capabilities, &*handler);
                            }) {
                                active.fetch_sub(1, Ordering::AcqRel);
                                log::warn!("link connection thread could not start: {error}");
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(2)),
                    }
                }
            })
            .map_err(io)?;
        Ok(Self { endpoint, stop, thread: Some(thread) })
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

impl Drop for LinkServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve_connection(stream: TcpStream, token: &str, app: &str, version: &str, capabilities: &[String], handler: &dyn LinkHandler) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(AUTH_TIMEOUT));
    let _ = stream.set_write_timeout(Some(AUTH_TIMEOUT));
    let Ok(mut writer) = stream.try_clone() else { return };
    let mut reader = BufReader::new(stream);
    let hello = match read_line(&mut reader) {
        Ok(line) => serde_json::from_str::<ClientHelloIn>(&line)
            .ok()
            .filter(|hello| hello.method == "hello" && hello.protocol == PROTOCOL_VERSION && !hello.client.is_empty() && !hello.nonce.is_empty()),
        Err(_) => None,
    };
    let Some(hello) = hello else {
        let _ = send(&mut writer, &json!({"kind":"error","code":"protocol","message":"invalid link hello"}));
        return;
    };
    let Ok(server_nonce) = random_hex() else {
        let _ = send(&mut writer, &json!({"kind":"error","code":"internal","message":"cannot generate server nonce"}));
        return;
    };
    let challenge = json!({
        "kind": "challenge",
        "protocol": PROTOCOL_VERSION,
        "app": app,
        "version": version,
        "serverNonce": server_nonce,
        "capabilities": capabilities,
    });
    if send(&mut writer, &challenge).is_err() {
        return;
    }
    let auth = read_line(&mut reader).ok().and_then(|line| serde_json::from_str::<ClientAuthIn>(&line).ok());
    let Some(auth) = auth.filter(|auth| auth.method == "auth") else {
        let _ = send(&mut writer, &json!({"kind":"error","code":"auth","message":"invalid authentication frame"}));
        return;
    };
    let expected = match proof(token, "client", &hello.nonce, &server_nonce) {
        Ok(expected) => expected,
        Err(_) => return,
    };
    if !constant_time_eq(auth.proof.as_bytes(), expected.as_bytes()) {
        let _ = send(&mut writer, &json!({"kind":"error","code":"auth","message":"bad link token"}));
        return;
    }
    let Ok(server_proof) = proof(token, "server", &hello.nonce, &server_nonce) else { return };
    if send(&mut writer, &json!({"kind":"welcome","serverProof":server_proof})).is_err() {
        return;
    }
    stream_set_timeout(&reader, IO_TIMEOUT);
    let Ok(line) = read_line(&mut reader) else { return };
    let request = match serde_json::from_str::<LinkRequest>(&line) {
        Ok(request) => request,
        Err(error) => {
            let _ = send(&mut writer, &LinkResponse::error("protocol", error.to_string()));
            return;
        }
    };
    if let Err(error) = request.validate() {
        let _ = send(&mut writer, &LinkResponse::error("invalid", error.to_string()));
        return;
    }
    let response = handler.handle(request);
    let _ = send(&mut writer, &response);
}

fn stream_set_timeout(reader: &BufReader<TcpStream>, timeout: Duration) {
    let stream = reader.get_ref();
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
}

fn io(error: std::io::Error) -> LinkError {
    LinkError::Io(error.to_string())
}

fn random_hex() -> Result<String, LinkError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| LinkError::Io(format!("random source unavailable: {error}")))?;
    Ok(crate::hex(&bytes))
}

fn proof(token: &str, role: &str, client_nonce: &str, server_nonce: &str) -> Result<String, LinkError> {
    let mut mac = HmacSha256::new_from_slice(token.as_bytes()).map_err(|error| LinkError::Auth(format!("invalid link token: {error}")))?;
    mac.update(b"filmcraft-link/v1/");
    mac.update(role.as_bytes());
    mac.update(b"\n");
    mac.update(client_nonce.as_bytes());
    mac.update(b"\n");
    mac.update(server_nonce.as_bytes());
    Ok(crate::hex(&mac.finalize().into_bytes()))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

fn auth_error(code: &str, message: String) -> LinkError {
    if code == "auth" { LinkError::Auth(message) } else { LinkError::Remote(format!("{code}: {message}")) }
}

fn send<T: Serialize>(writer: &mut TcpStream, value: &T) -> Result<(), LinkError> {
    let mut line = serde_json::to_vec(value).map_err(|error| LinkError::Invalid(format!("serialization failed: {error}")))?;
    if line.len() + 1 > MAX_LINE_BYTES {
        return Err(LinkError::Protocol(format!("link message is over the {MAX_LINE_BYTES} byte limit")));
    }
    line.push(b'\n');
    writer.write_all(&line).map_err(io)?;
    writer.flush().map_err(io)
}

fn read_message<T: for<'de> Deserialize<'de>>(reader: &mut BufReader<TcpStream>) -> Result<T, LinkError> {
    let line = read_line(reader)?;
    serde_json::from_str(&line).map_err(|error| LinkError::Protocol(format!("invalid link reply: {error}")))
}

fn read_line(reader: &mut BufReader<TcpStream>) -> Result<String, LinkError> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().map_err(io)?;
        if available.is_empty() {
            return Err(LinkError::Protocol("link connection closed".into()));
        }
        if let Some(pos) = available.iter().position(|&byte| byte == b'\n') {
            if buf.len() + pos + 1 > MAX_LINE_BYTES {
                return Err(LinkError::Protocol(format!("link message is over the {MAX_LINE_BYTES} byte limit")));
            }
            buf.extend_from_slice(&available[..=pos]);
            reader.consume(pos + 1);
            break;
        }
        if buf.len() + available.len() > MAX_LINE_BYTES {
            return Err(LinkError::Protocol(format!("link message is over the {MAX_LINE_BYTES} byte limit")));
        }
        let len = available.len();
        buf.extend_from_slice(available);
        reader.consume(len);
    }
    String::from_utf8(buf).map_err(|error| LinkError::Protocol(format!("link message is not UTF-8: {error}")))
}
