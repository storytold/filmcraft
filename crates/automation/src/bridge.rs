//! Client for the desktop app's JSON-lines control protocol. A connection per request in flight,
//! reused once its reply is in. A dead idle connection is dropped for a fresh one before use, and a
//! request that was never written is resent once; any later failure is returned, not retried.
//!
//! Two ways in: `filmcraft --control` takes the token in an `auth` request once per connection
//! (`FILMCRAFT_CONTROL_TOKEN`, [`BridgeClient::new`]); the server the app runs for agents (the ArtCraft Launcher's switch,
//! `craft::automation::agents::AgentLink`) takes the challenge handshake once per connection
//! ([`BridgeClient::signed_in`]): the app first proves it holds the token, and the token itself never
//! crosses the wire.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::Mutex;

use crate::AutomationError;

/// How often a blocking export's app job is polled.
const JOB_POLL: Duration = Duration::from_millis(250);
/// Idle connections kept for reuse; the app serves at most 16 at once.
const MAX_IDLE: usize = 4;

type Conn = (BufReader<tokio::net::tcp::OwnedReadHalf>, tokio::net::tcp::OwnedWriteHalf);

/// How a connection proves it may drive the app.
enum Auth {
    /// The token in an `auth` request once per connection (`filmcraft --control`, the framework's
    /// control server), inherited from the same owner-controlled environment as the desktop app.
    Token(Option<String>),
    /// The challenge handshake once per connection (the agent link's server), with the token from
    /// the app's token file.
    Handshake(String),
}

pub struct BridgeClient {
    addr: String,
    auth: Auth,
    /// Connections with no request in flight. A request takes one (or opens one) for its whole
    /// round trip and puts it back only once the reply is read, so a slow or abandoned request
    /// never holds up the others or leaves its late reply for the next one to read (#1538).
    idle: Mutex<Vec<Conn>>,
    next_id: AtomicU64,
    /// The app answered `project.state`, so it checks `expect` ([`Self::execute_expecting`]).
    guards: AtomicBool,
}

impl BridgeClient {
    /// `addr` such as `127.0.0.1:9886` (loopback only). Reads `FILMCRAFT_CONTROL_TOKEN`
    /// from the environment; each connection authenticates before its first request.
    pub fn new(addr: impl Into<String>) -> Result<Self, AutomationError> {
        Self::with_auth(addr.into(), Auth::Token(std::env::var("FILMCRAFT_CONTROL_TOKEN").ok()))
    }

    /// The open app's agent server at `addr` (`127.0.0.1:<port>` from its connection file), signing in
    /// with the challenge handshake and `token` (from the token file the connection names).
    pub fn signed_in(addr: impl Into<String>, token: String) -> Result<Self, AutomationError> {
        Self::with_auth(addr.into(), Auth::Handshake(token))
    }

    fn with_auth(addr: String, auth: Auth) -> Result<Self, AutomationError> {
        let host = addr.rsplit_once(':').map(|(h, _)| h).unwrap_or(&addr);
        if !matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1") {
            return Err(AutomationError::BadRequest(format!("bridge address must be loopback, got `{addr}`")));
        }
        Ok(Self { addr, auth, idle: Mutex::new(Vec::new()), next_id: AtomicU64::new(1), guards: AtomicBool::new(false) })
    }

    /// Run engine command `id` in the app. A blocking export (`file.exportMedia` with
    /// `wait: true`, see [`crate::long_job::LONG_COMMANDS`]) is started as an app job and polled
    /// here until it finishes, so the app keeps repainting (its status bar shows the progress) and
    /// answering other requests, and no request waits on the control server's 60 s reply limit
    /// (#91, #92). The reply is the same as a blocking export's: `{job, path, result}`, or the
    /// export's error.
    pub async fn execute(&self, id: &str, params: Value) -> Result<Value, AutomationError> {
        Ok(self.execute_guarded(id, params, None).await?.0)
    }

    /// [`Self::execute`], but the app runs the command only if its project is in state `expect`
    /// (`project.state`), checked where the command runs. Returns the result and the state after it.
    /// An app from before `expect` would run the command unguarded, so it is asked for
    /// `project.state` first and the call is refused if it has none.
    pub async fn execute_expecting(&self, id: &str, params: Value, expect: &str) -> Result<(Value, String), AutomationError> {
        if !self.guards.load(Ordering::Relaxed) {
            match self.call("engine.execute", json!({"command": "project.state", "params": {}})).await {
                Ok(_) => self.guards.store(true, Ordering::Relaxed),
                Err(AutomationError::App(_)) => {
                    return Err(AutomationError::App("this FilmCraft build does not support expect_state: update the app, or leave expect_state out".into()));
                }
                Err(e) => return Err(e),
            }
        }
        let (result, state) = self.execute_guarded(id, params, Some(expect)).await?;
        state.map(|state| (result, state)).ok_or_else(|| AutomationError::App("the app did not report the state after the command".into()))
    }

    /// One `engine.execute`: with `expect` the reply is `{result, state}`, taken apart here.
    async fn execute_once(&self, id: &str, params: &Value, expect: Option<&str>) -> Result<(Value, Option<String>), AutomationError> {
        let Some(expect) = expect else {
            return Ok((self.call("engine.execute", json!({"command": id, "params": params})).await?, None));
        };
        let mut reply = self.call("engine.execute", json!({"command": id, "params": params, "expect": expect})).await?;
        let state = reply.get("state").and_then(Value::as_str).map(str::to_string);
        Ok((reply.get_mut("result").map(Value::take).unwrap_or(Value::Null), state))
    }

    async fn execute_guarded(&self, id: &str, mut params: Value, expect: Option<&str>) -> Result<(Value, Option<String>), AutomationError> {
        if !crate::long_job::is_long(id, &params) {
            return self.execute_once(id, &params, expect).await;
        }
        if let Some(p) = params.as_object_mut() {
            p.insert("wait".into(), json!(false));
        }
        let (mut start, state) = self.execute_once(id, &params, expect).await?;
        let Some(job) = start.get("job").and_then(Value::as_u64) else { return Ok((start, state)) };
        let (result, offline) = loop {
            tokio::time::sleep(JOB_POLL).await;
            let jobs = self.call("engine.execute", json!({"command": "jobs.list", "params": {}})).await?;
            let Some(j) = jobs.as_array().and_then(|a| a.iter().find(|j| j["id"].as_u64() == Some(job))).cloned() else {
                break (Value::Null, None);
            };
            if j["finished"].as_bool() == Some(true) {
                break (j["result"].clone(), j.get("offlineMedia").cloned());
            }
        };
        if let Some(e) = result.get("error").and_then(Value::as_str) {
            return Err(AutomationError::App(format!("export failed: {e}")));
        }
        if let Some(o) = start.as_object_mut() {
            o.insert("result".into(), result);
            if let Some(off) = offline {
                o.insert("offlineMedia".into(), off);
            }
        }
        Ok((start, state))
    }

    /// Call a control method; returns `result` or the app's error.
    ///
    /// Only a request that was never written is resent. Once the app may have read it, the command
    /// may have run, and the app keeps no request ids to drop a repeat, so a later failure (no
    /// reply, timeout, a reply it would not send) is reported instead of run twice.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, AutomationError> {
        let gone =
            |e: &std::io::Error| matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::NotConnected);
        for attempt in 0..2 {
            // A retry gets a fresh connection: the failed one may have been closed by an app restart.
            let idle = if attempt == 0 { self.take_idle().await } else { None };
            let mut conn = match idle {
                Some(c) => c,
                None => {
                    let mut conn = self.open().await?;
                    match self.sign_in(&mut conn).await {
                        Ok(()) => conn,
                        // The connection failed under the token sign-in (closed by an app restart, say), as a first
                        // request carrying the token used to: a fresh connection, once. A refused token is final.
                        Err(AutomationError::Bridge(_)) if attempt == 0 && matches!(self.auth, Auth::Token(_)) => continue,
                        Err(e) => return Err(e),
                    }
                }
            };
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let line = format!("{}\n", json!({"id": id, "method": method, "params": params}));
            if let Err((e, sent)) = write_request(&mut conn.1, line.as_bytes()).await {
                // Bytes that reached the socket may reach the app, which runs a request left
                // without its newline when the connection closes, so only an unsent one is resent.
                if attempt == 0 && !sent {
                    continue;
                }
                return Err(if gone(&e) {
                    AutomationError::Bridge(format!("{} closed the connection without a reply", self.addr))
                } else {
                    AutomationError::Bridge(e.to_string())
                });
            }
            let v = read_reply(&mut conn, id, &self.addr).await?;
            let mut idle = self.idle.lock().await;
            if idle.len() < MAX_IDLE {
                idle.push(conn);
            }
            drop(idle);
            return reply_result(&v);
        }
        Err(AutomationError::Bridge("unreachable".into()))
    }

    /// An idle connection that is still open. Nothing is owed on one, so a connection that reads
    /// as closed, failed or holding stray bytes (the app restarted or hung up since its last reply)
    /// is dropped here, before a request is written to it and then cannot be safely resent.
    async fn take_idle(&self) -> Option<Conn> {
        let mut idle = self.idle.lock().await;
        while let Some(mut conn) = idle.pop() {
            // `timeout` polls the read once before the zero deadline: still pending means open and quiet.
            if tokio::time::timeout(Duration::ZERO, conn.0.fill_buf()).await.is_err() {
                return Some(conn);
            }
        }
        None
    }

    /// The peer answered but not as the control server does (`{"ok": …}` per line): another
    /// program owns the port. The classic case is a different tool's server, which used to
    /// surface as a bare JSON parse error (#3313).
    fn wrong_server(addr: &str) -> String {
        format!("{addr} is not a FilmCraft control server: something else is listening on this port")
    }

    /// A new connection to the app, not signed in yet ([`Self::sign_in`]).
    async fn open(&self) -> Result<Conn, AutomationError> {
        let s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(&self.addr))
            .await
            .map_err(|_| AutomationError::Bridge(format!("timed out connecting to {}", self.addr)))?
            .map_err(|e| AutomationError::Bridge(self.cannot_connect(&e)))?;
        let (r, w) = s.into_split();
        Ok((BufReader::new(r), w))
    }

    /// Sign a new connection in, the way this client authenticates.
    async fn sign_in(&self, conn: &mut Conn) -> Result<(), AutomationError> {
        match &self.auth {
            Auth::Handshake(token) => self.handshake(conn, token).await,
            Auth::Token(token) => self.token_auth(conn, token.as_deref()).await,
        }
    }

    /// Why a connection failed and what to do, for the way this client signs in: the agent link's
    /// server comes and goes with the app and the launcher's switch; `--control` needs its token.
    fn cannot_connect(&self, e: &std::io::Error) -> String {
        match self.auth {
            Auth::Handshake(_) => format!(
                "cannot connect to FilmCraft on {} ({e}): it may have quit or stopped taking agents; open FilmCraft again and check that agents are on in its Settings ▸ AI Integrations (with the suite's AI-MCP flag: ArtCraft Launcher › Settings › AI agents)",
                self.addr
            ),
            Auth::Token(_) => format!(
                "cannot connect to {} ({e}); start the app with `filmcraft --control <port>` and set FILMCRAFT_CONTROL_TOKEN to the same 64-hex-character value on both sides (see docs/control-protocol.md)",
                self.addr
            ),
        }
    }

    /// The challenge handshake (`craft::automation::security::ServerHandshake`): send a nonce, check the
    /// app's proof that it holds the token, then send this side's proof. Nothing derived from the
    /// token is sent before the app has proved itself, so a program that took the port of an app
    /// that quit learns nothing.
    async fn handshake(&self, conn: &mut Conn, token: &str) -> Result<(), AutomationError> {
        use craft::automation::security::{AUTH_METHOD, CHALLENGE_METHOD, ProofRole, generate_nonce, handshake_proof, proof_matches};
        let refused = |why: &str| AutomationError::Bridge(format!("FilmCraft on {} refused the agent connection: {why}", self.addr));
        let client_nonce = generate_nonce().map_err(|e| AutomationError::Bridge(e.to_string()))?;
        let challenge = self.auth_frame(conn, CHALLENGE_METHOD, json!({"clientNonce": client_nonce})).await?;
        if challenge.get("ok") != Some(&Value::Bool(true)) {
            return Err(refused(challenge.get("error").and_then(Value::as_str).unwrap_or("no challenge")));
        }
        let field = |key: &str| challenge.pointer(&format!("/result/{key}")).and_then(Value::as_str).unwrap_or_default().to_string();
        let (server_nonce, server_proof) = (field("serverNonce"), field("serverProof"));
        if !proof_matches(token, ProofRole::Server, &client_nonce, &server_nonce, &server_proof) {
            return Err(AutomationError::Bridge(format!(
                "the program on {} did not prove it is the FilmCraft that published the agent connection; start FilmCraft again",
                self.addr
            )));
        }
        let proof = handshake_proof(token, ProofRole::Client, &client_nonce, &server_nonce).map_err(|e| AutomationError::Bridge(e.to_string()))?;
        let signed = self.auth_frame(conn, AUTH_METHOD, json!({"proof": proof})).await?;
        if signed.get("ok") != Some(&Value::Bool(true)) {
            return Err(refused(signed.get("error").and_then(Value::as_str).unwrap_or("authentication failed")));
        }
        Ok(())
    }

    /// One handshake frame (id 0; requests count from 1) and its reply.
    async fn auth_frame(&self, conn: &mut Conn, method: &str, params: Value) -> Result<Value, AutomationError> {
        let line = format!("{}\n", json!({"id": 0, "method": method, "params": params}));
        conn.1.write_all(line.as_bytes()).await.map_err(|e| AutomationError::Bridge(e.to_string()))?;
        let mut buf = String::new();
        let n = tokio::time::timeout(Duration::from_secs(10), conn.0.read_line(&mut buf))
            .await
            .map_err(|_| AutomationError::Bridge(format!("{} did not answer the sign-in", self.addr)))?
            .map_err(|e| AutomationError::Bridge(e.to_string()))?;
        if n == 0 {
            return Err(AutomationError::Bridge(format!("{} closed the connection during the sign-in", self.addr)));
        }
        serde_json::from_str(&buf).map_err(|_| AutomationError::Bridge(Self::wrong_server(&self.addr)))
    }

    /// The framework control server's sign-in for `--control`: an `auth` request with the token, once per connection,
    /// before the connection's first request.
    async fn token_auth(&self, conn: &mut Conn, token: Option<&str>) -> Result<(), AutomationError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let line = format!("{}\n", json!({"id": id, "method": craft::automation::security::AUTH_METHOD, "params": {"token": token.unwrap_or("")}}));
        conn.1.write_all(line.as_bytes()).await.map_err(|e| AutomationError::Bridge(e.to_string()))?;
        let reply = read_reply(conn, id, &self.addr).await?;
        reply_result(&reply)?;
        Ok(())
    }
}

/// Read one bounded reply line for request `id` and check that the control server sent it.
async fn read_reply(conn: &mut Conn, id: u64, addr: &str) -> Result<Value, AutomationError> {
    let closed = || AutomationError::Bridge(format!("{addr} closed the connection without a reply"));
    let mut buf = String::new();
    let n =
        tokio::time::timeout(craft::automation::client::CALL_TIMEOUT, (&mut conn.0).take(craft::automation::client::MAX_REPLY_BYTES + 1).read_line(&mut buf))
            .await
            .map_err(|_| AutomationError::Bridge("timeout".into()))?
            .map_err(|e| {
                if matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::NotConnected) {
                    closed()
                } else {
                    AutomationError::Bridge(e.to_string())
                }
            })?;
    if n == 0 {
        return Err(closed());
    }
    if n as u64 > craft::automation::client::MAX_REPLY_BYTES || !buf.ends_with('\n') {
        return Err(AutomationError::Bridge("reply exceeds the limit or is incomplete".into()));
    }
    let wrong_server = || AutomationError::Bridge(BridgeClient::wrong_server(addr));
    let v: Value = serde_json::from_str(&buf).map_err(|_| wrong_server())?;
    // A reply the app never sends (another program on the port, e.g. a different tool's server)
    // used to surface as a bare parse or `ok` error (#3313). The app echoes the request's `id` on
    // success; its own `ok: false` rejects (bad token, junk line) carry none.
    let known = match v.get("ok") {
        Some(Value::Bool(true)) => v.get("id") == Some(&json!(id)),
        Some(Value::Bool(false)) => true,
        _ => false,
    };
    if known { Ok(v) } else { Err(wrong_server()) }
}

fn reply_result(reply: &Value) -> Result<Value, AutomationError> {
    if reply["ok"] == true {
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    } else {
        Err(AutomationError::App(reply.get("error").and_then(Value::as_str).unwrap_or("unknown error").to_owned()))
    }
}

/// Write a whole request. On failure, also says whether any of its bytes were sent.
async fn write_request<W: AsyncWrite + Unpin>(w: &mut W, bytes: &[u8]) -> Result<(), (std::io::Error, bool)> {
    let mut sent = 0;
    while sent < bytes.len() {
        match w.write(&bytes[sent..]).await {
            Ok(0) => return Err((std::io::ErrorKind::WriteZero.into(), sent > 0)),
            Ok(n) => sent += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err((e, sent > 0)),
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::net::TcpListener;

    /// A stand-in for the app's control server: the export starts job 7, which `jobs.list` reports
    /// running twice and then finished with `result`. Every request is recorded.
    async fn fake_app(result: Value) -> (String, Arc<Mutex<Vec<Value>>>) {
        fake_app_with(result, None).await
    }

    /// [`fake_app`] whose finished job also lists `offline` as its `offlineMedia`.
    async fn fake_app_with(result: Value, offline: Option<Value>) -> (String, Arc<Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let (r, mut w) = s.into_split();
            let mut lines = BufReader::new(r).lines();
            let mut polls = 0;
            while let Ok(Some(line)) = lines.next_line().await {
                let req: Value = serde_json::from_str(&line).unwrap();
                if req["method"] == craft::automation::security::AUTH_METHOD {
                    w.write_all(format!("{}\n", json!({"id": req["id"], "ok": true})).as_bytes()).await.unwrap();
                    continue;
                }
                log.lock().await.push(req.clone());
                let reply = match req["params"]["command"].as_str() {
                    Some("file.exportMedia") => json!({"job": 7, "path": "/tmp/out.mov"}),
                    Some("jobs.list") => {
                        polls += 1;
                        let finished = polls >= 3;
                        let mut j = json!({"id": 7, "finished": finished, "result": if finished { result.clone() } else { Value::Null }});
                        if let Some(o) = offline.clone().filter(|_| finished) {
                            j["offlineMedia"] = o;
                        }
                        json!([j])
                    }
                    _ => json!(null),
                };
                let line = format!("{}\n", json!({"id": req["id"], "ok": true, "result": reply}));
                w.write_all(line.as_bytes()).await.unwrap();
            }
        });
        (addr, seen)
    }

    /// A refused connection names the launch command and the token requirement (#3436): the
    /// reporter spent two ports and a debug-level console capture on a bare "connection refused".
    #[tokio::test]
    async fn refused_connection_error_names_the_token_requirement() {
        // Bind and drop: connecting to the freed address is deterministically refused.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let b = BridgeClient::new(addr.as_str()).unwrap();
        let err = b.call("ui.inspect", json!({})).await.unwrap_err().to_string();
        assert!(err.contains("--control"), "{err}");
        assert!(err.contains("FILMCRAFT_CONTROL_TOKEN"), "{err}");
    }

    /// A blocking bridge export runs as an app job (#91, #92): the app never sees `wait: true` (it
    /// would encode on its UI thread and the reply would time out after 60 s), and the caller still
    /// gets the finished result.
    #[tokio::test]
    async fn a_blocking_export_is_polled_as_a_job() {
        let (addr, seen) = fake_app(json!({"frames": 642})).await;
        let b = BridgeClient::new(addr).unwrap();
        let r = b.execute("file.exportMedia", json!({"path": "/tmp/out.mov", "wait": true})).await.unwrap();
        assert_eq!(r, json!({"job": 7, "path": "/tmp/out.mov", "result": {"frames": 642}}));
        let seen = seen.lock().await;
        assert_eq!(seen[0]["params"]["params"]["wait"], json!(false));
        assert!(seen.iter().all(|q| q["params"]["params"]["wait"] != json!(true)));
        assert_eq!(seen.iter().filter(|q| q["params"]["command"] == "file.exportMedia").count(), 1, "started once");
        assert_eq!(seen.iter().filter(|q| q["params"]["command"] == "jobs.list").count(), 3);
    }

    /// The offline media a polled export drew comes back as in a blocking export's reply (#1054).
    #[tokio::test]
    async fn a_polled_export_reports_its_offline_media() {
        let off = json!([{"item": 8, "status": "missing"}]);
        let (addr, _) = fake_app_with(json!({"frames": 3}), Some(off.clone())).await;
        let b = BridgeClient::new(addr).unwrap();
        let r = b.execute("file.exportMedia", json!({"path": "/tmp/out.mov", "wait": true})).await.unwrap();
        assert_eq!(r["offlineMedia"], off, "{r}");
    }

    #[tokio::test]
    async fn a_failed_blocking_export_is_an_error() {
        let (addr, _) = fake_app(json!({"error": "encode: disk full"})).await;
        let b = BridgeClient::new(addr).unwrap();
        let e = b.execute("file.exportMedia", json!({"path": "/tmp/out.mov", "wait": true})).await.unwrap_err();
        assert!(e.to_string().contains("export failed: encode: disk full"), "{e}");
    }

    /// A stand-in for the app that serves any number of connections and answers each request on
    /// its own, as the app does: `slow` after `slow_reply` (never when `None`), anything else at
    /// once with its command id. The ids of the requests it receives are sent to the returned channel.
    async fn slow_app(slow_reply: Option<Duration>) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (seen, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                let seen = seen.clone();
                tokio::spawn(async move {
                    let (r, w) = s.into_split();
                    let w = Arc::new(Mutex::new(w));
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let req: Value = serde_json::from_str(&line).unwrap();
                        if req["method"] == craft::automation::security::AUTH_METHOD {
                            let _ = w.lock().await.write_all(format!("{}\n", json!({"id": req["id"], "ok": true})).as_bytes()).await;
                            continue;
                        }
                        let cmd = req["params"]["command"].as_str().unwrap_or_default().to_string();
                        let _ = seen.send(cmd.clone());
                        let delay = if cmd == "slow" { slow_reply } else { Some(Duration::ZERO) };
                        let w = w.clone();
                        tokio::spawn(async move {
                            let Some(d) = delay else { return };
                            tokio::time::sleep(d).await;
                            let line = format!("{}\n", json!({"id": req["id"], "ok": true, "result": cmd}));
                            let _ = w.lock().await.write_all(line.as_bytes()).await;
                        });
                    }
                });
            }
        });
        (addr, rx)
    }

    /// A command the app is slow to answer holds up only itself: a later call is answered at once
    /// instead of queueing behind it, and behind every call queued after it (#1538).
    #[tokio::test]
    async fn a_slow_command_does_not_block_later_calls() {
        let (addr, mut seen) = slow_app(None).await;
        let b = Arc::new(BridgeClient::new(addr).unwrap());
        let slow = tokio::spawn({
            let b = b.clone();
            async move { b.execute("slow", json!({})).await }
        });
        assert_eq!(seen.recv().await.as_deref(), Some("slow"));
        let fast = tokio::time::timeout(Duration::from_secs(5), b.execute("fast", json!({}))).await;
        assert_eq!(fast.expect("the later call waited on the slow one").unwrap(), json!("fast"));
        slow.abort();
    }

    /// A call given up while it waits leaves no late reply on a connection for the next call to read
    /// as its own (#1538).
    #[tokio::test]
    async fn an_abandoned_call_leaves_no_late_reply_behind() {
        let (addr, mut seen) = slow_app(Some(Duration::from_millis(100))).await;
        let b = Arc::new(BridgeClient::new(addr).unwrap());
        let slow = tokio::spawn({
            let b = b.clone();
            async move { b.execute("slow", json!({})).await }
        });
        assert_eq!(seen.recv().await.as_deref(), Some("slow"));
        slow.abort();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(b.execute("fast", json!({})).await.unwrap(), json!("fast"));
    }

    /// A stand-in for another program's server (the Blender MCP add-on that also defaults to a
    /// nearby port, #3313): it answers every line, just never as the control server would.
    async fn foreign_app(reply: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let reply = reply.to_string();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                let reply = reply.clone();
                tokio::spawn(async move {
                    let (r, mut w) = s.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(_)) = lines.next_line().await {
                        let _ = w.write_all(format!("{reply}\n").as_bytes()).await;
                    }
                });
            }
        });
        addr
    }

    /// A non-FilmCraft reply used to surface as `bad reply: …` (a JSON parse error) or a bare
    /// `app: error`; the port's real owner is named instead (#3313).
    #[tokio::test]
    async fn a_reply_from_another_program_is_named() {
        for reply in [
            "{\"status\": \"error\", \"message\": \"unknown command\"}",
            "{\"jsonrpc\": \"2.0\", \"id\": 1, \"result\": {}}",
            "not json at all",
            "{\"ok\": true}",
            "{\"ok\": true, \"id\": 9999}",
        ] {
            let addr = foreign_app(reply).await;
            let b = BridgeClient::new(addr.clone()).unwrap();
            let e = b.call("ui.inspect", json!({})).await.unwrap_err();
            let e = e.to_string();
            assert!(e.contains("not a FilmCraft control server") && e.contains(&addr), "{reply}: {e}");
        }
    }

    /// The app's own unsolicited rejects (`{"ok": false, "error": …}`) carry no `id` (bad token,
    /// junk line): they must reach the caller as the app's error, not as a foreign server.
    #[tokio::test]
    async fn an_error_reply_without_an_id_is_the_apps_own_error() {
        let addr = foreign_app("{\"ok\": false, \"error\": \"control authentication failed; closing the connection\"}").await;
        let b = BridgeClient::new(addr).unwrap();
        let e = b.call("ui.inspect", json!({})).await.unwrap_err();
        assert_eq!(e.to_string(), "app: control authentication failed; closing the connection");
    }

    /// A peer that hangs up silently is named too, not "EOF while parsing a value". Closing
    /// after reading the request sends a clean FIN; closing without reading sends a reset.
    #[tokio::test]
    async fn a_connection_closed_without_reply_is_named() {
        for read_first in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap().to_string();
            tokio::spawn(async move {
                while let Ok((s, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        if read_first {
                            let (r, _w) = s.into_split();
                            let _ = BufReader::new(r).lines().next_line().await;
                        }
                    });
                }
            });
            let b = BridgeClient::new(addr).unwrap();
            let e = b.call("ui.inspect", json!({})).await.unwrap_err();
            assert!(e.to_string().contains("closed the connection without a reply"), "read_first={read_first}: {e}");
        }
    }

    /// A connection that closes during the token sign-in (an app restarting) is replaced once, as a
    /// first request carrying the token used to be; a refused token is not tried again.
    #[tokio::test]
    async fn a_sign_in_cut_off_retries_on_a_fresh_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let worker = tokio::spawn(async move {
            // the first connection reads the sign-in and hangs up
            let (s, _) = listener.accept().await.unwrap();
            let (r, _w) = s.into_split();
            let _ = BufReader::new(r).lines().next_line().await;
            // the second answers the sign-in and the request
            let (s, _) = listener.accept().await.unwrap();
            let (r, mut w) = s.into_split();
            let mut lines = BufReader::new(r).lines();
            let mut methods = Vec::new();
            for _ in 0..2 {
                let req: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                w.write_all(format!("{}\n", json!({"id": req["id"], "ok": true, "result": "done"})).as_bytes()).await.unwrap();
                methods.push(req["method"].clone());
            }
            // the third refuses the token
            let (s, _) = listener.accept().await.unwrap();
            let (r, mut w) = s.into_split();
            let _ = BufReader::new(r).lines().next_line().await;
            w.write_all(b"{\"ok\": false, \"error\": \"authentication required\"}\n").await.unwrap();
            // a fourth connection would be a retry of the refusal
            let again = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await.is_ok();
            (methods, again)
        });
        let mut b = BridgeClient::new(addr).unwrap();
        b.auth = Auth::Token(Some("0123456789abcdef".repeat(4)));
        assert_eq!(b.call("ui.inspect", json!({})).await.unwrap(), json!("done"));
        b.idle.lock().await.clear();
        let e = b.call("ui.inspect", json!({})).await.unwrap_err();
        assert_eq!(e.to_string(), "app: authentication required");
        let (methods, again) = worker.await.unwrap();
        assert_eq!(methods, [json!("auth"), json!("ui.inspect")]);
        assert!(!again, "a refused token is final");
    }

    /// A request the app has read may have run, so a failure after that is reported, not resent:
    /// the resend used to run the command a second time.
    #[tokio::test]
    async fn a_request_the_app_read_is_not_resent() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (seen, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                let seen = seen.clone();
                tokio::spawn(async move {
                    let (r, mut w) = s.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let req: Value = serde_json::from_str(&line).unwrap();
                        if req["method"] == craft::automation::security::AUTH_METHOD {
                            let _ = w.write_all(format!("{}\n", json!({"id": req["id"], "ok": true})).as_bytes()).await;
                            continue;
                        }
                        let _ = seen.send(line);
                        break;
                    }
                });
            }
        });
        let b = BridgeClient::new(addr).unwrap();
        b.execute("timeline.addTitle", json!({})).await.unwrap_err();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut received = 0;
        while rx.try_recv().is_ok() {
            received += 1;
        }
        assert_eq!(received, 1, "the request reached the app {received} times");
    }

    /// A socket that takes `room` bytes, then fails as a hung-up peer does.
    struct Cut {
        room: usize,
    }

    impl AsyncWrite for Cut {
        fn poll_write(mut self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
            let n = buf.len().min(self.room);
            self.room -= n;
            std::task::Poll::Ready(if n == 0 { Err(std::io::ErrorKind::BrokenPipe.into()) } else { Ok(n) })
        }
        fn poll_flush(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// The object can reach the app without its newline, and the app runs it at end of stream,
    /// so a write cut short anywhere after its first byte must not count as unsent.
    #[tokio::test]
    async fn a_request_cut_short_counts_as_sent() {
        let line = format!("{}\n", json!({"id": 1, "method": "engine.execute", "params": {}}));
        let (_, sent) = write_request(&mut Cut { room: line.len() - 1 }, line.as_bytes()).await.unwrap_err();
        assert!(sent, "a request missing only its newline was reported unsent");
        let (_, sent) = write_request(&mut Cut { room: 0 }, line.as_bytes()).await.unwrap_err();
        assert!(!sent, "a request no byte of which was written was reported sent");
    }

    /// An idle connection the app closed since its last reply (an app restart) is not used: the
    /// next call goes out on a fresh connection and succeeds.
    #[tokio::test]
    async fn an_idle_connection_the_app_closed_is_replaced() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let mut closed_tx = Some(closed_tx);
            while let Ok((s, _)) = listener.accept().await {
                let (r, mut w) = s.into_split();
                let mut lines = BufReader::new(r).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let req: Value = serde_json::from_str(&line).unwrap();
                    let reply = format!("{}\n", json!({"id": req["id"], "ok": true, "result": "done"}));
                    let _ = w.write_all(reply.as_bytes()).await;
                    if req["method"] != craft::automation::security::AUTH_METHOD {
                        break;
                    }
                }
                // One request per connection, then hang up, as an app that restarts does.
                drop((lines, w));
                if let Some(tx) = closed_tx.take() {
                    let _ = tx.send(());
                }
            }
        });
        let b = BridgeClient::new(addr).unwrap();
        assert_eq!(b.call("ui.inspect", json!({})).await.unwrap(), json!("done"));
        closed_rx.await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(b.call("ui.inspect", json!({})).await.unwrap(), json!("done"));
    }

    #[tokio::test]
    async fn the_credential_is_sent_once_per_connection_in_an_auth_request() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let worker = tokio::spawn(async move {
            let mut seen = Vec::new();
            for count in [3, 2] {
                let (s, _) = listener.accept().await.unwrap();
                let (r, mut w) = s.into_split();
                let mut lines = BufReader::new(r).lines();
                for _ in 0..count {
                    let req: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                    w.write_all(format!("{}\n", json!({"id": req["id"], "ok": true})).as_bytes()).await.unwrap();
                    seen.push(req);
                }
            }
            seen
        });
        let mut b = BridgeClient::new(addr).unwrap();
        let token = "0123456789abcdef".repeat(4);
        b.auth = Auth::Token(Some(token.clone()));
        b.call("ui.inspect", json!({})).await.unwrap();
        b.call("ui.inspect", json!({})).await.unwrap();
        b.idle.lock().await.clear();
        b.call("ui.inspect", json!({})).await.unwrap();
        let seen = worker.await.unwrap();
        for i in [0, 3] {
            assert_eq!(seen[i]["method"], "auth");
            assert_eq!(seen[i]["params"]["token"], token);
        }
        for i in [1, 2, 4] {
            assert_ne!(seen[i]["method"], craft::automation::security::AUTH_METHOD);
            assert!(seen[i].get("token").is_none());
        }
    }

    pub(crate) const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    /// A stand-in for the agent link's server (`craft::automation::server`): the challenge handshake
    /// with `token`, then every request answered with `{"window": true}`. Every line is recorded.
    pub(crate) async fn agent_server(token: &'static str) -> (String, Arc<Mutex<Vec<Value>>>) {
        use craft::automation::security::{AuthStep, ServerHandshake};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                let log = log.clone();
                tokio::spawn(async move {
                    let (r, mut w) = s.into_split();
                    let mut lines = BufReader::new(r).lines();
                    let mut handshake = ServerHandshake::new();
                    let mut signed_in = false;
                    while let Ok(Some(line)) = lines.next_line().await {
                        log.lock().await.push(serde_json::from_str::<Value>(&line).unwrap());
                        let reply = if signed_in {
                            let req: Value = serde_json::from_str(&line).unwrap();
                            json!({"id": req["id"], "ok": true, "result": {"window": true}})
                        } else {
                            let (reply, step) = handshake.reply(&line, token);
                            signed_in = step == AuthStep::Authenticated;
                            if step == AuthStep::Rejected {
                                let _ = w.write_all(format!("{reply}\n").as_bytes()).await;
                                break;
                            }
                            reply
                        };
                        w.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                    }
                });
            }
        });
        (addr, seen)
    }

    /// An agent connection that can't be reached (the app quit after publishing it) points to
    /// opening FilmCraft and the launcher's switch, not to `--control` and its token.
    #[tokio::test]
    async fn a_lost_agent_connection_says_to_open_filmcraft() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let err = BridgeClient::signed_in(addr, TOKEN.to_string()).unwrap().call("ui.inspect", json!({})).await.unwrap_err().to_string();
        assert!(err.contains("AI agents"), "{err}");
        assert!(!err.contains("FILMCRAFT_CONTROL_TOKEN"), "{err}");
    }

    /// The agent link's server takes the challenge handshake once per connection: the token never
    /// crosses the wire, in the sign-in or in the requests after it.
    #[tokio::test]
    async fn a_signed_in_client_reaches_the_agent_server_without_sending_the_token() {
        let (addr, seen) = agent_server(TOKEN).await;
        let b = BridgeClient::signed_in(addr, TOKEN.to_string()).unwrap();
        assert_eq!(b.call("ui.inspect", json!({})).await.unwrap(), json!({"window": true}));
        assert_eq!(b.call("ui.inspect", json!({})).await.unwrap(), json!({"window": true}));
        let seen = seen.lock().await;
        assert!(!serde_json::to_string(&*seen).unwrap().contains(TOKEN), "{seen:?}");
        assert_eq!(seen.iter().filter(|line| line["method"] == "auth.challenge").count(), 1, "one sign-in for the reused connection");
    }

    /// A program on the port that doesn't hold the token (it took the port of an app that quit)
    /// can't answer the challenge: the client stops before it sends anything derived from the token.
    #[tokio::test]
    async fn a_server_without_the_token_gets_no_proof() {
        let (addr, seen) = agent_server(OTHER).await;
        let b = BridgeClient::signed_in(addr, TOKEN.to_string()).unwrap();
        let err = b.call("ui.inspect", json!({})).await.unwrap_err().to_string();
        assert!(err.contains("did not prove"), "{err}");
        let seen = seen.lock().await;
        assert!(seen.iter().all(|line| line["method"] == "auth.challenge"), "nothing after the challenge: {seen:?}");
    }
}
