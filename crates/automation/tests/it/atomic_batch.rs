//! #4152: `command_batch` with `atomic: true` is all or nothing. It makes one undo step, a failing
//! step leaves the project, the selection, the history and the modified flag as they were, and a
//! step that would act outside the project is refused before any step runs.

use std::path::{Path, PathBuf};

use filmcraft_automation::FilmcraftMcp;
use filmcraft_engine::Session;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};

/// An MCP client on a headless server over `serve_io`.
struct Client {
    tx: DuplexStream,
    rx: Lines<BufReader<DuplexStream>>,
    id: u64,
}

impl Client {
    async fn start(s: Session) -> Self {
        Self::serve(FilmcraftMcp::headless(s)).await
    }
    async fn serve(server: FilmcraftMcp) -> Self {
        let (tx, server_in) = tokio::io::duplex(1 << 22);
        let (server_out, rx) = tokio::io::duplex(1 << 22);
        tokio::spawn(server.serve_io(server_in, server_out));
        let mut c = Self { tx, rx: BufReader::new(rx).lines(), id: 0 };
        c.request("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})).await;
        c.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
        c
    }
    async fn send(&mut self, msg: Value) {
        self.tx.write_all(format!("{msg}\n").as_bytes()).await.unwrap();
    }
    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params})).await;
        serde_json::from_str(&self.rx.next_line().await.unwrap().unwrap()).unwrap()
    }
    /// A tool call's result (`content`, `isError`).
    async fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let r = self.request("tools/call", json!({"name": name, "arguments": arguments})).await;
        r["result"].clone()
    }
    /// The JSON a command returns through `command_run`; the command must succeed.
    async fn run(&mut self, id: &str, params: Value) -> Value {
        let r = self.tool("command_run", json!({"id": id, "params": params})).await;
        assert_eq!(r["isError"], false, "{id}: {r}");
        serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
    }
    /// The project as `file.saveCopy` writes it.
    async fn saved(&mut self, path: &Path) -> Vec<u8> {
        self.run("file.saveCopy", json!({"path": path})).await;
        std::fs::read(path).unwrap()
    }
}

/// The demo project, saved (so it starts unmodified), and a folder for the copies the tests write.
fn saved_demo() -> (Session, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.saveAs", json!({"path": dir.path().join("demo.fcproj")})).unwrap();
    assert!(!s.is_dirty());
    (s, dir)
}

fn copy(dir: &tempfile::TempDir, name: &str) -> PathBuf {
    dir.path().join(format!("{name}.fcproj"))
}

fn razor(seconds: f64) -> Value {
    json!({"id": "timeline.razor", "params": {"seconds": seconds}})
}

#[tokio::test(flavor = "multi_thread")]
async fn a_successful_atomic_batch_is_one_undo_step_that_restores_the_project() {
    let (s, dir) = saved_demo();
    let mut c = Client::start(s).await;
    let before = c.saved(&copy(&dir, "before")).await;
    let undo_before = c.run("history.list", json!({})).await["undo"].as_array().unwrap().len();
    let label = "Rough cut";

    let r = c.tool("command_batch", json!({"atomic": true, "steps": [razor(2.0), razor(3.0)], "label": label})).await;
    assert_eq!(r["isError"], false, "{r}");
    let v: Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(v["completed"].as_u64(), Some(2), "{v}");
    assert_ne!(c.saved(&copy(&dir, "after")).await, before, "the steps edited the project");
    let undo = c.run("history.list", json!({})).await["undo"].as_array().unwrap().clone();
    assert_eq!(undo.len(), undo_before + 1, "two edits, one undo step");
    assert_eq!(undo.last().and_then(Value::as_str), Some(label), "the undo step has the caller's name: {undo:?}");

    c.run("edit.undo", json!({})).await;
    assert_eq!(c.saved(&copy(&dir, "undone")).await, before, "one undo takes the whole batch back");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_atomic_batch_leaves_everything_as_it_was_and_names_the_step() {
    let (s, dir) = saved_demo();
    let mut c = Client::start(s).await;
    let before = c.saved(&copy(&dir, "before")).await;
    let history = c.run("history.list", json!({})).await;
    let sequence = c.run("sequence.inspect", json!({})).await;
    let clip = sequence["video"][0]["items"][0]["clip"].clone();
    assert!(clip.is_u64(), "{sequence}");
    assert_eq!(c.run("project.inspect", json!({})).await["dirty"], false);

    let steps = [
        json!({"id": "timeline.select", "params": {"clips": [clip]}}),
        razor(2.0),
        razor(3.0),
        json!({"id": "timeline.trim", "params": {"clip": 999_999, "edge": "in", "delta": 1}}),
    ];
    let r = c.tool("command_batch", json!({"atomic": true, "steps": steps})).await;
    assert_eq!(r["isError"], true, "{r}");
    let message = r["content"][0]["text"].as_str().unwrap();
    assert!(message.contains("step 4") && message.contains("timeline.trim"), "{message}");

    assert_eq!(c.saved(&copy(&dir, "after")).await, before, "the project is as it was");
    assert_eq!(c.run("history.list", json!({})).await, history, "no undo step was added");
    assert_eq!(c.run("sequence.inspect", json!({})).await["selection"], sequence["selection"], "the selection is as it was");
    assert_eq!(c.run("project.inspect", json!({})).await["dirty"], false, "the project is still unmodified");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_atomic_batch_refuses_a_step_that_writes_a_file_before_running_any() {
    let (s, dir) = saved_demo();
    let mut c = Client::start(s).await;
    let before = c.saved(&copy(&dir, "before")).await;
    let history = c.run("history.list", json!({})).await;
    let written = copy(&dir, "written");

    let steps = [razor(2.0), json!({"id": "file.saveCopy", "params": {"path": written}})];
    let r = c.tool("command_batch", json!({"atomic": true, "steps": steps})).await;
    assert_eq!(r["isError"], true, "{r}");
    assert!(r["content"][0]["text"].as_str().unwrap().contains("file.saveCopy"), "{r}");

    assert!(!written.exists(), "the refused step wrote nothing");
    assert_eq!(c.saved(&copy(&dir, "after")).await, before, "the step before it did not run either");
    assert_eq!(c.run("history.list", json!({})).await, history);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_atomic_batch_refuses_a_step_with_a_key_it_does_not_know_before_running_any() {
    let (s, dir) = saved_demo();
    let mut c = Client::start(s).await;
    let before = c.saved(&copy(&dir, "before")).await;
    let history = c.run("history.list", json!({})).await;

    // `param` for `params`: run with default params, the razor would cut at the playhead
    let steps = [razor(2.0), json!({"id": "timeline.razor", "param": {"seconds": 3.0}})];
    let r = c.tool("command_batch", json!({"atomic": true, "steps": steps})).await;
    assert_eq!(r["isError"], true, "{r}");
    let message = r["content"][0]["text"].as_str().unwrap();
    assert!(message.contains("step 2") && message.contains("`param`"), "{message}");

    assert_eq!(c.saved(&copy(&dir, "after")).await, before, "no step ran");
    assert_eq!(c.run("history.list", json!({})).await, history, "no undo step was added");
}

/// In bridge mode the batch reaches the app as one control request (`engine.execute` of
/// `command.batch`), so the app runs every step in one go and its rollback covers them all.
#[tokio::test(flavor = "multi_thread")]
async fn over_the_bridge_an_atomic_batch_is_one_request() {
    // a stand-in for the app's control channel that keeps every request it answers
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (seen, mut requests) = tokio::sync::mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        while let Ok((conn, _)) = listener.accept().await {
            let (r, mut w) = conn.into_split();
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let req: Value = serde_json::from_str(&line).unwrap();
                let n = req["params"]["params"]["steps"].as_array().map_or(0, Vec::len);
                let reply = json!({"id": req["id"], "ok": true, "result": {"steps": n, "results": vec![Value::Null; n]}});
                let _ = seen.send(req);
                if w.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                    break;
                }
            }
        }
    });
    let mut c = Client::serve(FilmcraftMcp::bridge(&addr).unwrap()).await;
    while requests.try_recv().is_ok() {}

    let steps = [razor(2.0), razor(3.0), json!({"id": "edit.deselectAll"})];
    let r = c.tool("command_batch", json!({"atomic": true, "steps": steps})).await;
    assert_eq!(r["isError"], false, "{r}");
    let mut sent = Vec::new();
    while let Ok(req) = requests.try_recv() {
        sent.push(req);
    }
    assert_eq!(sent.len(), 1, "one request for the whole batch: {sent:?}");
    assert_eq!(sent[0]["params"]["command"], "command.batch", "{sent:?}");
    let ids: Vec<&str> = sent[0]["params"]["params"]["steps"].as_array().unwrap().iter().filter_map(|s| s["id"].as_str()).collect();
    assert_eq!(ids, ["timeline.razor", "timeline.razor", "edit.deselectAll"], "every step, in order");
}
