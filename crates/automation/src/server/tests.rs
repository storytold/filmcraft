use super::*;
use crate::AutomationError;
use crate::scratch::Scratch;

#[test]
fn render_scale_zero_means_no_limit() {
    assert_eq!(render_scale(0, 1920, 1080), 1.0);
    assert_eq!(render_scale(960, 1920, 1080), 0.5);
    assert_eq!(render_scale(960, 640, 360), 1.0);
    assert_eq!(render_scale(960, 0, 0), 1.0);
}

#[tokio::test]
async fn headless_commands_and_render() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let m = FilmcraftMcp::headless(s);
    let v = m.run("sequence.addEditAllTracks", json!({"seconds": 2.0})).await.unwrap();
    assert!(v["cuts"].as_u64().unwrap() >= 2);
    let r = m.render_frame(Parameters(RenderParams { seconds: Some(1.0), max_side: Some(320) })).await.unwrap();
    assert_ne!(r.is_error, Some(true));
}

/// `render_frame` / `render_preview` are annotated read-only (#114): rendering at `seconds`
/// leaves the playhead, and the selection that follows it, where they were, and still renders
/// the frame at `seconds`.
#[tokio::test]
async fn rendering_at_a_time_does_not_move_the_playhead() {
    let m = FilmcraftMcp::headless(demo());
    m.run("sequence.selectionFollowsPlayhead", json!({"on": true})).await.unwrap();
    m.run("playhead.set", json!({"seconds": 1.0})).await.unwrap();
    let before = m.run("sequence.inspect", json!({})).await.unwrap();
    let png = |r: CallToolResult| serde_json::to_string(&r.content).unwrap();
    let at_playhead = png(m.render_frame(Parameters(RenderParams { seconds: None, max_side: Some(64) })).await.unwrap());
    for seconds in [5.0, 8.0] {
        let r = m.render_frame(Parameters(RenderParams { seconds: Some(seconds), max_side: Some(64) })).await.unwrap();
        assert_ne!(png(r), at_playhead, "renders the frame at {seconds} s");
        m.render_preview(Parameters(RenderParams { seconds: Some(seconds), max_side: Some(64) })).await.unwrap();
    }
    let after = m.run("sequence.inspect", json!({})).await.unwrap();
    assert_eq!(after["playhead"], before["playhead"]);
    assert_eq!(after["selection"], before["selection"]);
}

/// One request/response exchange over `serve_io`, as an MCP client sees it.
struct Client {
    tx: tokio::io::DuplexStream,
    rx: tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
}

impl Client {
    fn start(s: Session) -> Self {
        use tokio::io::AsyncBufReadExt;
        let (tx, server_in) = tokio::io::duplex(1 << 22);
        let (server_out, rx) = tokio::io::duplex(1 << 22);
        tokio::spawn(FilmcraftMcp::headless(s).serve_io(server_in, server_out));
        Self { tx, rx: tokio::io::BufReader::new(rx).lines() }
    }
    async fn send(&mut self, line: &str) {
        use tokio::io::AsyncWriteExt;
        self.tx.write_all(format!("{line}\n").as_bytes()).await.unwrap();
    }
    async fn next(&mut self) -> Value {
        serde_json::from_str(&self.rx.next_line().await.unwrap().unwrap()).unwrap()
    }
    async fn ask(&mut self, msg: Value) -> Value {
        self.send(&msg.to_string()).await;
        self.next().await
    }
    async fn init(&mut self) -> Value {
        let r = self.ask(json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}})).await;
        self.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string()).await;
        r
    }
    async fn call(&mut self, id: u64, name: &str, arguments: Value) -> Value {
        self.ask(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}})).await
    }
}

/// #499: `media_import` takes `paths` (a required array), and forwards `bin` / `image_sequence` to `file.import`.
#[test]
fn media_import_schema_and_params() {
    let m = FilmcraftMcp::headless(Session::default());
    let def = m.tool_router.get("media_import").unwrap();
    let schema = Value::Object((*def.input_schema).clone());
    assert_eq!(schema["properties"]["paths"]["type"], "array", "{schema}");
    assert!(schema["required"].as_array().unwrap().iter().any(|r| r == "paths"), "{schema}");
    let p: MediaImportParams = serde_json::from_value(json!({"paths": ["/a.png"], "bin": 7, "image_sequence": true})).unwrap();
    assert_eq!(media_import_params(p), json!({"paths": ["/a.png"], "bin": 7, "imageSequence": true}));
    let p: MediaImportParams = serde_json::from_value(json!({"paths": ["/a.wav"]})).unwrap();
    assert_eq!(media_import_params(p), json!({"paths": ["/a.wav"]}));
    assert!(serde_json::from_value::<MediaImportParams>(json!({"text": "/a.wav"})).is_err());
}

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

/// Every listed tool has a title and the four hints, and the core tools are listed.
#[tokio::test(flavor = "multi_thread")]
async fn tools_are_titled_and_annotated() {
    let mut c = Client::start(demo());
    let init = c.init().await;
    assert_eq!(init["result"]["serverInfo"]["name"], "filmcraft");
    let tools = c.ask(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).await["result"]["tools"].as_array().cloned().unwrap();
    for t in &tools {
        assert!(t["title"].is_string(), "{} has no title", t["name"]);
        for h in ["readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint"] {
            assert!(t["annotations"][h].is_boolean(), "{} lacks {h}", t["name"]);
        }
    }
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    for want in ["command_list", "command_run", "command_batch", "doc_inspect", "render_preview", "project_inspect", "render_frame", "ui_click"] {
        assert!(names.contains(&want), "{want} not listed");
    }
    let ro = |n: &str| tools.iter().find(|t| t["name"] == n).map(|t| t["annotations"]["readOnlyHint"].clone());
    assert_eq!((ro("command_list"), ro("command_run")), (Some(json!(true)), Some(json!(false))));
}

/// Strict arguments, malformed JSON, batch, doc_inspect and render_preview over the raw line
/// protocol.
#[tokio::test(flavor = "multi_thread")]
async fn strict_arguments_and_parse_errors() {
    let mut c = Client::start(demo());
    c.init().await;
    let r = c.call(1, "command_list", json!({"filter": "razor", "enabled_only": true})).await;
    assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("timeline.razor"), "{r}");
    // an unknown argument names itself and the accepted ones
    let r = c.call(2, "command_list", json!({"filtr": "x"})).await;
    assert_eq!(r["error"]["code"], -32602, "{r}");
    let m = r["error"]["message"].as_str().unwrap();
    assert!(m.contains("\"filtr\"") && m.contains("filter") && m.contains("enabled_only"), "{m}");
    let r = c.call(3, "doc_inspect", json!({"verbose": true})).await;
    assert_eq!(r["error"]["code"], -32602, "{r}");
    // command params stay free-form
    let r = c.call(4, "command_run", json!({"id": "playhead.set", "params": {"seconds": 0.5}})).await;
    assert_eq!(r["result"]["isError"], false, "{r}");
    // malformed JSON: a parse error, and the server keeps serving
    c.send("{\"jsonrpc\": \"2.0\", \"id\": 5, BROKEN").await;
    let r = c.next().await;
    assert_eq!((r["error"]["code"].as_i64(), r["id"].is_null()), (Some(-32700), true), "{r}");
    let r = c.ask(json!({"jsonrpc":"2.0","id":6,"method":"ping"})).await;
    assert!(r["result"].is_object(), "{r}");
    // batch: stops at the first failure and reports both
    let r = c.call(7, "command_batch", json!({"steps": [{"id": "playhead.set", "params": {"seconds": 0.5}}, {"id": "no.such"}, {"id": "playhead.set"}]})).await;
    assert_eq!(r["result"]["isError"], true, "{r}");
    let v: Value = serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!((v["completed"].as_u64(), v["failed"].as_u64(), v["results"].as_array().map(Vec::len)), (Some(1), Some(1), Some(2)), "{v}");
    let r = c.call(8, "doc_inspect", json!({})).await;
    let v: Value = serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(v["project"].is_object() && v["sequence"].is_object(), "{v}");
    let r = c.call(9, "render_preview", json!({"max_side": 64})).await;
    assert_eq!(r["result"]["content"][0]["type"], "image", "{r}");
}

/// `filmcraft://document` and `filmcraft://commands` are listed and readable as JSON.
#[tokio::test(flavor = "multi_thread")]
async fn resources_document_and_commands() {
    let mut c = Client::start(demo());
    let init = c.init().await;
    assert!(init["result"]["capabilities"]["resources"].is_object(), "{init}");
    assert!(init["result"]["instructions"].as_str().unwrap().contains("doc_inspect"), "{init}");
    let r = c.ask(json!({"jsonrpc":"2.0","id":1,"method":"resources/list"})).await;
    let uris: Vec<&str> = r["result"]["resources"].as_array().unwrap().iter().filter_map(|x| x["uri"].as_str()).collect();
    assert_eq!(uris, [DOCUMENT_URI, COMMANDS_URI], "{r}");
    let r = c.ask(json!({"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":DOCUMENT_URI}})).await;
    assert_eq!(r["result"]["contents"][0]["mimeType"], "application/json", "{r}");
    let v: Value = serde_json::from_str(r["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert!(v["project"].is_object() && v["sequence"].is_object(), "{v}");
    let r = c.ask(json!({"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"uri":COMMANDS_URI}})).await;
    assert!(r["result"]["contents"][0]["text"].as_str().unwrap().contains("timeline.razor"), "{r}");
    let r = c.ask(json!({"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"filmcraft://nope"}})).await;
    assert!(r["error"]["code"].is_i64(), "{r}");
}

/// MCP 2026-07-28 clients (current Claude Code) negotiate per request and reject list and read
/// results without `resultType`, `ttlMs` and `cacheScope`; sessions that negotiated an older
/// revision through `initialize` get the old shape.
#[tokio::test(flavor = "multi_thread")]
async fn modern_clients_get_result_type_and_cache_hints() {
    let mut c = Client::start(Session::default());
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    let r = c.ask(json!({"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":meta}})).await;
    assert!(r["result"]["supportedVersions"].as_array().unwrap().contains(&json!("2026-07-28")), "{r}");
    for (id, method, params) in [
        (2, "tools/list", json!({"_meta": meta})),
        (3, "resources/list", json!({"_meta": meta})),
        (4, "resources/read", json!({"_meta": meta, "uri": DOCUMENT_URI})),
    ] {
        let r = c.ask(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).await;
        assert_eq!(r["result"]["resultType"], "complete", "{method}: {r}");
        assert!(r["result"]["ttlMs"].is_u64(), "{method}: {r}");
        assert!(matches!(r["result"]["cacheScope"].as_str(), Some("public" | "private")), "{method}: {r}");
    }
    let mut c = Client::start(Session::default());
    c.init().await;
    for (id, method, params) in [(2, "tools/list", json!({})), (3, "resources/list", json!({})), (4, "resources/read", json!({"uri": DOCUMENT_URI}))] {
        let r = c.ask(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).await;
        assert!(r["result"].is_object() && r["result"].get("resultType").is_none() && r["result"].get("ttlMs").is_none(), "{method}: {r}");
    }
}

/// docs/agents.md § Long exports: a blocking export reports `notifications/progress` for its
/// token (none without one), answers `ping` meanwhile, and `notifications/cancelled` stops
/// it, deletes the partial file and sends no response.
#[tokio::test(flavor = "multi_thread")]
async fn export_progress_and_cancel() {
    let dir = Scratch::new("mcp-progress");
    let mut c = Client::start(demo());
    c.init().await;
    let export = |id: u64, name: &str, token: Option<Value>, seconds: f64| {
        let path = dir.join(name).to_string_lossy().to_string();
        let params = json!({"path": path, "format": "h264", "width": 640, "height": 360, "audio": false, "range": "custom", "startSeconds": 0, "endSeconds": seconds, "wait": true});
        let mut call =
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"command_run","arguments":{"id":"file.exportMedia","params":params}}});
        if let Some(t) = token {
            call["params"]["_meta"] = json!({"progressToken": t});
        }
        call.to_string()
    };
    // no token: no notifications, the same response as before
    c.send(&export(1, "quiet.mp4", None, 0.5)).await;
    let m = c.next().await;
    assert_eq!((m["id"].as_u64(), &m["result"]["isError"]), (Some(1), &json!(false)), "{m}");
    // progress, strictly increasing, with a total; ping answered while the export runs. The
    // job is polled every 100 ms, so a fast machine finishes a short export within one poll:
    // a longer one is tried until the export outlasts a few polls.
    let (mut notes, mut pong) = (0, false);
    for (attempt, seconds) in [1.0, 4.0, 16.0].into_iter().enumerate() {
        let (id, ping, name) = (20 + attempt as u64, 30 + attempt as u64, format!("a{attempt}.mp4"));
        c.send(&export(id, &name, Some(json!("tok")), seconds)).await;
        let (mut last, mut pinged) = (-1.0, false);
        (notes, pong) = (0, false);
        let done = loop {
            let m = c.next().await;
            if m["method"] == "notifications/progress" {
                assert_eq!(m["params"]["progressToken"], "tok", "{m}");
                let p = m["params"]["progress"].as_f64().unwrap();
                assert!(p > last && m["params"]["total"].as_f64().unwrap() >= p, "{m}");
                last = p;
                notes += 1;
                if !pinged {
                    pinged = true;
                    c.send(&json!({"jsonrpc": "2.0", "id": ping, "method": "ping"}).to_string()).await;
                }
            } else if m["id"] == ping {
                pong = true;
            } else if m["id"] == id {
                break m;
            }
        };
        assert_eq!(done["result"]["isError"], false, "{done}");
        assert!(notes >= 1, "a finished export reports its progress at least once");
        assert!(dir.join(&name).exists());
        if notes >= 2 && pong {
            break;
        }
        // the ping's answer is still on its way: read it so it cannot be taken for a later reply
        while pinged && !pong {
            pong = c.next().await["id"] == ping;
        }
        pong = false;
    }
    assert!(notes >= 2 && pong, "{notes} notifications, ping answered during the export: {pong}");
    // cancel after the first notification: no response, no partial file
    c.send(&export(4, "b.mp4", Some(json!(7)), 20.0)).await;
    loop {
        let m = c.next().await;
        assert_ne!(m["id"], 4, "finished before the cancel: {m}");
        if m["method"] == "notifications/progress" {
            break;
        }
    }
    c.send(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":4}}"#).await;
    // The export stops at its next frame, which a slow machine (software rendering in a CI
    // container) can be well into: wait until the job has finished, not for a fixed time.
    let (t0, mut id) = (std::time::Instant::now(), 100u64);
    let last = loop {
        id += 1;
        c.send(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"command_run","arguments":{"id":"jobs.list"}}}).to_string()).await;
        let m = loop {
            let m = c.next().await;
            assert_ne!(m["id"], 4, "no response for a cancelled request: {m}");
            if m["id"] == id {
                break m;
            }
        };
        let jobs: Value = serde_json::from_str(m["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let last = jobs.as_array().and_then(|a| a.last()).cloned().unwrap_or_default();
        if last["finished"] == true {
            break last;
        }
        assert!(t0.elapsed().as_secs() < 30, "the cancelled export is still running: {jobs}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    assert_eq!(last["result"]["error"], "cancelled", "{last}");
    while dir.join("b.mp4").exists() {
        assert!(t0.elapsed().as_secs() < 30, "partial file still there");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // and still no response for the cancelled request
    c.send(r#"{"jsonrpc":"2.0","id":5,"method":"ping"}"#).await;
    loop {
        let m = c.next().await;
        assert_ne!(m["id"], 4, "no response for a cancelled request: {m}");
        if m["id"] == 5 {
            break;
        }
    }
}

/// A command that panicked used to poison the session lock, and every later call failed with
/// "session lock poisoned" until the server was restarted.
#[tokio::test(flavor = "multi_thread")]
async fn a_poisoned_session_lock_keeps_serving() {
    let m = FilmcraftMcp::headless(demo());
    let Backend::Headless(s) = &*m.backend else { panic!("headless backend") };
    let s = s.clone();
    let _ = std::thread::spawn(move || {
        let _g = s.lock().unwrap();
        panic!("a command panicked");
    })
    .join();
    let v = m.run("sequence.inspect", json!({})).await.unwrap();
    assert!(v.is_object(), "{v}");
    let r = m.render_frame(Parameters(RenderParams { seconds: Some(0.5), max_side: Some(64) })).await.unwrap();
    assert_ne!(r.is_error, Some(true));
}

/// `doc_inspect` composes `project.inspect` and `sequence.inspect` as two separate round
/// trips to the app. If the active sequence changes between them (another client, or the
/// app's own UI, switching tabs in that window), an unscoped `sequence.inspect` answers for
/// whichever sequence is active *now*, not the one `project.inspect` just reported, so the
/// pair comes back inconsistent (#1477, reproduced with a real bridge client and a flipping
/// `sequence.open` in `race_test.py`: ~300/300 calls mismatched). Pinning the second call to
/// the id the first one reported keeps `sequence`, when not null, always describing the
/// sequence `project.activeSequence` names.
#[tokio::test]
async fn doc_inspect_pins_the_sequence_to_the_reported_active_id() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let (r, mut w) = s.into_split();
        let mut lines = tokio::io::BufReader::new(r).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let req: Value = serde_json::from_str(&line).unwrap();
            let result = match req["params"]["command"].as_str().unwrap_or_default() {
                "project.inspect" => json!({"activeSequence": 21}),
                // The app's own active sequence has since moved on to 54; only an explicit
                // `item` still gets 21's data (an unscoped call would wrongly answer for 54).
                "sequence.inspect" => json!({"id": req["params"]["params"]["item"].as_i64().unwrap_or(54)}),
                _ => Value::Null,
            };
            let line = format!("{}\n", json!({"id": req["id"], "ok": true, "result": result}));
            w.write_all(line.as_bytes()).await.unwrap();
        }
    });
    let m = FilmcraftMcp::bridge(&addr).unwrap();
    let v = m.document().await.unwrap();
    assert_eq!(v["project"]["activeSequence"], json!(21), "{v}");
    assert_eq!(v["sequence"]["id"], json!(21), "sequence must describe the reported active id, not whatever is active now: {v}");
}

/// `activeSequence` is a `u64` (`ItemId`'s representation; `item_p` parses the `item` param
/// with `u64_p`), so an id above `i64::MAX` must still round-trip through `document()`:
/// reading it with `as_i64` would silently return `None` and make `sequence` go null instead
/// of inspecting the (valid) id project.inspect reported.
#[tokio::test]
async fn doc_inspect_handles_an_active_sequence_id_above_i64_max() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    const HUGE: u64 = i64::MAX as u64 + 1;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let (r, mut w) = s.into_split();
        let mut lines = tokio::io::BufReader::new(r).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let req: Value = serde_json::from_str(&line).unwrap();
            let result = match req["params"]["command"].as_str().unwrap_or_default() {
                "project.inspect" => json!({"activeSequence": HUGE}),
                // Echoes back whatever `item` it was actually asked for, so the test can
                // check that `document()` asked for `HUGE` rather than nothing at all.
                "sequence.inspect" => json!({"id": req["params"]["params"]["item"]}),
                _ => Value::Null,
            };
            let line = format!("{}\n", json!({"id": req["id"], "ok": true, "result": result}));
            w.write_all(line.as_bytes()).await.unwrap();
        }
    });
    let m = FilmcraftMcp::bridge(&addr).unwrap();
    let v = m.document().await.unwrap();
    assert_eq!(v["project"]["activeSequence"].as_u64(), Some(HUGE), "{v}");
    assert_eq!(v["sequence"]["id"].as_u64(), Some(HUGE), "an id above i64::MAX must still be inspected, not dropped to a null sequence: {v}");
}

/// Bridge `render_frame` with `seconds` moves the app's single playhead, screenshots the single
/// Program monitor and moves the playhead back. Parallel calls (the tool is annotated read-only and
/// idempotent, so clients send them that way) interleaved those steps and got each other's frames
/// (#3837). Each call has to return the frame at its own time.
#[tokio::test]
async fn parallel_bridge_render_frames_each_return_their_own_frame() {
    use base64::Engine as _;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let playhead = Arc::new(std::sync::atomic::AtomicI64::new(200));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let app_playhead = playhead.clone();
    tokio::spawn(async move {
        while let Ok((s, _)) = listener.accept().await {
            let playhead = app_playhead.clone();
            tokio::spawn(async move {
                let (r, mut w) = s.into_split();
                let mut lines = tokio::io::BufReader::new(r).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let req: Value = serde_json::from_str(&line).unwrap();
                    let params = &req["params"]["params"];
                    let result = match (req["method"].as_str().unwrap_or_default(), req["params"]["command"].as_str().unwrap_or_default()) {
                        (_, "sequence.inspect") => json!({"playhead": playhead.load(std::sync::atomic::Ordering::SeqCst)}),
                        (_, "playhead.set") => {
                            let t = params["seconds"].as_f64().map(|x| x as i64).or_else(|| params["time"].as_i64()).unwrap_or(0);
                            playhead.store(t, std::sync::atomic::Ordering::SeqCst);
                            Value::Null
                        }
                        ("ui.screenshot", _) => {
                            // the monitor shows whatever the playhead is at when the screenshot is taken
                            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                            let shade = playhead.load(std::sync::atomic::Ordering::SeqCst) as u8;
                            let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([shade, 0, 0, 255]));
                            img.save(req["params"]["path"].as_str().unwrap()).unwrap();
                            Value::Null
                        }
                        _ => Value::Null,
                    };
                    let line = format!("{}\n", json!({"id": req["id"], "ok": true, "result": result}));
                    w.write_all(line.as_bytes()).await.unwrap();
                }
            });
        }
    });
    let m = FilmcraftMcp::bridge(&addr).unwrap();
    let call = |seconds: f64| m.render_frame(Parameters(RenderParams { seconds: Some(seconds), max_side: Some(640) }));
    let results = tokio::join!(call(5.0), call(20.0), call(35.0), call(50.0));
    for (res, want) in [(results.0, 5u8), (results.1, 20), (results.2, 35), (results.3, 50)] {
        let v = serde_json::to_value(res.unwrap()).unwrap();
        let png = base64::engine::general_purpose::STANDARD.decode(v["content"][0]["data"].as_str().unwrap()).unwrap();
        let px = image::load_from_memory(&png).unwrap().to_rgba8().get_pixel(0, 0).0;
        assert_eq!(px[0], want, "frame at {want} s came from another call's playhead");
    }
    assert_eq!(playhead.load(std::sync::atomic::Ordering::SeqCst), 200, "the playhead must end where it started");
}

/// A client that floods malformed lines and never reads its output stalls its own input: parse
/// errors wait for the writer instead of piling up in memory without bound.
#[tokio::test(flavor = "multi_thread")]
async fn unread_parse_errors_stall_the_input() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let (mut tx, server_in) = tokio::io::duplex(4096);
    let (server_out, rx) = tokio::io::duplex(4096);
    tokio::spawn(FilmcraftMcp::headless(Session::default()).serve_io(server_in, server_out));
    // Each 2-byte line answers with a ~100-byte error: far more than the pipes, the read buffer and the queue hold.
    const LINES: usize = 1 << 16;
    let junk = "x\n".repeat(LINES);
    // The write stays in this task and is polled alongside the reads; a spawned task would drop `tx` on
    // completion and end the server while replies are still queued.
    let mut write = std::pin::pin!(tx.write_all(junk.as_bytes()));
    // With the output unread the server stops reading, so the write stays pending.
    let early = tokio::time::timeout(std::time::Duration::from_millis(500), &mut write).await;
    assert!(early.is_err(), "the server kept reading input while its output was not read: {early:?}");
    // Reading the output lets the input drain, and the pending write completes.
    let drain = async {
        let mut lines = tokio::io::BufReader::new(rx).lines();
        let first: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(first["error"]["code"], -32700, "{first}");
        for n in 1..LINES {
            let got = lines.next_line().await.unwrap();
            assert!(got.is_some(), "replies stopped after {n} of {LINES}");
        }
    };
    let both = tokio::time::timeout(std::time::Duration::from_secs(120), async { tokio::join!(write, drain) });
    let (written, ()) = both.await.expect("the drain stalled: input stopped being read");
    written.expect("the pending write completes once the output is read");
}

/// When the output fails, the reader stops: the server ends instead of waiting on an input whose replies cannot be delivered.
#[tokio::test(flavor = "multi_thread")]
async fn failed_output_stops_the_reader() {
    use tokio::io::AsyncWriteExt;
    let (mut tx, server_in) = tokio::io::duplex(4096);
    let (server_out, rx) = tokio::io::duplex(4096);
    drop(rx);
    let server = tokio::spawn(FilmcraftMcp::headless(Session::default()).serve_io(server_in, server_out));
    tx.write_all(b"x\n").await.unwrap(); // `tx` stays open: only a failed output can end the server
    let ended = tokio::time::timeout(std::time::Duration::from_secs(30), server).await;
    assert!(ended.is_ok(), "the server kept reading after its output failed");
}

/// #985: with roots in force, a command reading outside the read root or writing outside the
/// write root is refused with an error the agent can act on, and one inside passes.
#[tokio::test(flavor = "multi_thread")]
async fn confined_server_rejects_paths_outside_the_roots() {
    let base = Scratch::new("mcp-roots");
    for d in ["in", "out", "outside"] {
        std::fs::create_dir_all(base.join(d)).unwrap();
    }
    std::fs::write(base.join("outside/clip.wav"), b"x").unwrap();
    let roots = AutomationRoots::new(Some(&base.join("in").to_string_lossy()), Some(&base.join("out").to_string_lossy())).unwrap().unwrap();
    let m = FilmcraftMcp::headless(demo()).with_roots(Some(Arc::new(roots))).unwrap();
    // A write inside the write root works and lands there.
    let r = m.run("markers.exportCsv", json!({"path": base.join("out/markers.csv").to_string_lossy()})).await.unwrap();
    assert!(base.join("out/markers.csv").exists(), "{r}");
    // The same write into the read root is refused before the engine touches anything.
    let e = m.run("markers.exportCsv", json!({"path": base.join("in/markers.csv").to_string_lossy()})).await.unwrap_err();
    assert!(e.to_string().contains("outside the write root"), "{e}");
    // Reading a file outside the read root is refused before the engine opens it.
    let e = m.run("file.mediaPropertiesFile", json!({"path": base.join("outside/clip.wav").to_string_lossy()})).await.unwrap_err();
    assert!(e.to_string().contains("outside the read root"), "{e}");
    // Inside the root the request reaches the engine, which reads the file: a real image there gives its properties.
    let png = base.join("in/clip.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 255, 0, 255])).save(&png).unwrap();
    let info = m.run("file.mediaPropertiesFile", json!({"path": png.to_string_lossy()})).await.unwrap();
    assert!(!info.is_null(), "{info}");
}

/// #985: while confined, the tools that drive the live app's input are refused (they could
/// drive its file dialogs past the roots), and `initialize` names the confinement.
#[tokio::test(flavor = "multi_thread")]
async fn driving_the_ui_is_refused_while_confined() {
    let base = Scratch::new("mcp-roots-ui");
    let roots = AutomationRoots::new(Some(&base.to_string_lossy()), None).unwrap().unwrap();
    let plain = FilmcraftMcp::headless(Session::default());
    assert!(!plain.get_info().instructions.unwrap().contains("confined"), "unconfined by default");
    let m = plain.with_roots(Some(Arc::new(roots))).unwrap();
    assert!(m.get_info().instructions.unwrap().contains("confined"), "{:?}", m.get_info().instructions);
    let click = Parameters(ClickParams { id: Some("tools.Razor".into()), x: None, y: None, button: None, count: None, modifiers: None });
    let r = m.ui_click(click).await.unwrap();
    assert_eq!(r.is_error, Some(true));
    let text = serde_json::to_string(&r.content).unwrap();
    assert!(text.contains("not available while file access is confined"), "{text}");
    let r = m.ui_control(Parameters(ControlParams { method: "ui.set".into(), params: None })).await.unwrap();
    assert_eq!(r.is_error, Some(true), "{r:?}");
}

/// A fresh `in` (read root), `out` (write root) and `outside`, with an all-red PNG in `outside`.
/// The folder goes when the guard does, also if the test fails.
fn roots_base(name: &str) -> (Scratch, Arc<AutomationRoots>) {
    let base = Scratch::new(&format!("mcp-roots-{name}"));
    for d in ["in", "out", "outside"] {
        std::fs::create_dir_all(base.join(d)).unwrap();
    }
    let red = image::RgbaImage::from_pixel(64, 64, image::Rgba([255, 0, 0, 255]));
    red.save(base.join("outside/secret.png")).unwrap();
    let roots = AutomationRoots::new(Some(&base.join("in").to_string_lossy()), Some(&base.join("out").to_string_lossy())).unwrap().unwrap();
    (base, Arc::new(roots))
}

/// The names in `dir`, sorted.
fn file_names(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// #985: the take's folder is held to the write root, on a real recording.
#[tokio::test(flavor = "multi_thread")]
async fn voiceover_take_is_held_to_the_write_root() {
    let (base, roots) = roots_base("voiceover");
    let m = FilmcraftMcp::headless(demo()).with_roots(Some(roots)).unwrap();
    let started = m.run("audio.voiceover.start", json!({"preroll": 0})).await.unwrap();
    let record_start = started["recordStart"].as_i64().unwrap();
    for (params, want) in [
        (json!({}), "needs `dir`"),
        (json!({"dir": "../outside"}), "give an absolute path"),
        (json!({"dir": base.join("outside").to_string_lossy()}), "outside the write root"),
        (json!({"dir": base.join("in").to_string_lossy()}), "outside the write root"),
    ] {
        let e = m.run("audio.voiceover.stop", params).await.unwrap_err();
        assert!(e.to_string().contains(want), "{e}");
    }
    let stop_at = record_start + filmcraft_time::TICKS_PER_SECOND;
    m.run("audio.voiceover.stop", json!({"dir": base.join("out").to_string_lossy(), "time": stop_at})).await.unwrap();
    assert_eq!(file_names(&base.join("out")), ["Voice-over 1.wav"]);
    assert!(std::fs::metadata(base.join("out/Voice-over 1.wav")).unwrap().len() > 44);
    assert_eq!(file_names(&base.join("outside")), ["secret.png"]);
    assert!(file_names(&base.join("in")).is_empty());
}

/// #985: a project inside the read root that names footage outside it. Unconfined the footage
/// reaches the frame (the control); confined it is read as missing.
#[tokio::test(flavor = "multi_thread")]
async fn footage_a_project_names_is_held_to_the_read_root() {
    let (base, roots) = roots_base("footage");
    let secret = base.join("outside/secret.png").to_string_lossy().into_owned();
    let project = base.join("in/p.fcproj").to_string_lossy().into_owned();
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "p"})).unwrap();
    s.execute("file.newSequence", json!({"name": "s", "width": 64, "height": 64})).unwrap();
    let item = s.execute("file.import", json!({"paths": [secret]})).unwrap()["items"][0].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": item, "track": "V1", "seconds": 0.0})).unwrap();
    s.execute("file.saveAs", json!({"path": project})).unwrap();

    let frame = async |m: &FilmcraftMcp, name: &str| {
        let out = base.join("out").join(name);
        m.run("file.exportFrame", json!({"path": out.to_string_lossy(), "time": 0})).await.unwrap();
        image::open(&out).unwrap().to_rgba8().get_pixel(32, 32).0
    };
    let plain = FilmcraftMcp::headless(Session::default());
    plain.run("file.open", json!({"path": project})).await.unwrap();
    assert_eq!(frame(&plain, "plain.png").await[..3], [255, 0, 0], "the control: unconfined, the footage is read");

    let confined = FilmcraftMcp::headless(Session::default()).with_roots(Some(roots)).unwrap();
    confined.run("file.open", json!({"path": project})).await.unwrap();
    assert_ne!(frame(&confined, "confined.png").await[..3], [255, 0, 0], "the footage outside the read root reached the frame");
}

/// #985: a project's ingest settings can't copy an imported file to a folder of their own.
#[tokio::test(flavor = "multi_thread")]
async fn ingest_is_skipped_while_confined() {
    let (base, roots) = roots_base("ingest");
    let clip = base.join("in/clip.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 255, 255])).save(&clip).unwrap();
    let mut s = demo();
    s.execute("project.ingestSettings", json!({"enabled": true, "action": "copy", "destination": base.join("outside/ingest").to_string_lossy()})).unwrap();
    let m = FilmcraftMcp::headless(s).with_roots(Some(roots)).unwrap();
    let r = m.run("file.import", json!({"paths": [clip.to_string_lossy()]})).await.unwrap();
    assert_eq!(r["ingest"]["skipped"], "file access is confined", "{r}");
    assert_eq!(file_names(&base.join("outside")), ["secret.png"]);
}

/// #985: sources a session opened before it was confined (`--project` at start-up, say) were made
/// with unrestricted services. They must not keep reading: a still decoded earlier, and an image
/// sequence whose later frames load on demand. Each is exported unconfined first, as the control.
#[tokio::test(flavor = "multi_thread")]
async fn sources_opened_before_confinement_are_dropped() {
    let (base, roots) = roots_base("cached");
    let red = image::RgbaImage::from_pixel(64, 64, image::Rgba([255, 0, 0, 255]));
    for n in 1..=48 {
        red.save(base.join(format!("outside/seq_{n:04}.png"))).unwrap();
    }
    let imports = [
        json!({"paths": [base.join("outside/secret.png").to_string_lossy()]}),
        json!({"paths": [base.join("outside/seq_0001.png").to_string_lossy()], "imageSequence": true}),
    ];
    for (n, import) in imports.into_iter().enumerate() {
        let mut s = Session::default();
        s.execute("file.newProject", json!({"name": "p"})).unwrap();
        s.execute("file.newSequence", json!({"name": "s", "width": 64, "height": 64})).unwrap();
        let item = s.execute("file.import", import).unwrap()["items"][0].as_u64().unwrap();
        s.execute("timeline.place", json!({"item": item, "track": "V1", "seconds": 0.0})).unwrap();
        let before = base.join(format!("out/before{n}.png"));
        s.execute("file.exportFrame", json!({"path": before.to_string_lossy(), "seconds": 0.0})).unwrap();
        assert_eq!(image::open(&before).unwrap().to_rgba8().get_pixel(32, 32).0[..3], [255, 0, 0], "the control, case {n}");

        let m = FilmcraftMcp::headless(s).with_roots(Some(roots.clone())).unwrap();
        // Later in the clip, so a sequence has to load a frame it hasn't loaded yet.
        let after = base.join(format!("out/after{n}.png"));
        m.run("file.exportFrame", json!({"path": after.to_string_lossy(), "seconds": 0.5})).await.unwrap();
        assert_ne!(image::open(&after).unwrap().to_rgba8().get_pixel(32, 32).0[..3], [255, 0, 0], "case {n}: footage outside the read root reached the frame");
    }
}

/// A session holding one export job, still running while `result` is `None`.
fn session_with_job(result: Option<Result<filmcraft_engine::export::Report, String>>) -> Session {
    let mut s = Session::default();
    s.jobs.push(filmcraft_engine::Job {
        id: 1,
        label: "export".into(),
        kind: filmcraft_engine::JobKind::Export,
        progress: Arc::default(),
        result: Arc::new(Mutex::new(result)),
    });
    s
}

/// A running job holds sources opened before the roots, which reads through them would not check.
#[test]
fn confining_a_session_with_a_running_job_is_refused() {
    let (_base, roots) = roots_base("running-job");
    let e = FilmcraftMcp::headless(session_with_job(None)).with_roots(Some(roots)).err();
    assert!(matches!(e, Some(AutomationError::BadRequest(ref m)) if m == "confine the session before starting jobs"), "{e:?}");
}

/// A job that has finished holds nothing, so it doesn't stand in the way.
#[test]
fn confining_a_session_after_a_job_finished_works() {
    let (_base, roots) = roots_base("finished-job");
    let _ = FilmcraftMcp::headless(session_with_job(Some(Err("done".into())))).with_roots(Some(roots)).unwrap();
}

/// With ingest on, an import in the app copies files to a folder of ingest's own. Only a clear
/// "off" lets a command that names files through, and a command naming none needs no answer.
#[tokio::test]
async fn the_bridge_refuses_commands_naming_files_unless_ingest_is_off() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let (base, roots) = roots_base("bridge-ingest");
    let inspect = [json!({"ingestEnabled": true}), json!({}), json!({"ingestEnabled": false})];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let (r, mut w) = s.into_split();
        let mut lines = tokio::io::BufReader::new(r).lines();
        let mut answers = inspect.into_iter();
        while let Ok(Some(line)) = lines.next_line().await {
            let req: Value = serde_json::from_str(&line).unwrap();
            let result = match req["params"]["command"].as_str().unwrap_or_default() {
                "project.inspect" => answers.next().unwrap(),
                "prefs.get" => json!(false),
                "file.import" => json!({"items": []}),
                _ => Value::Null,
            };
            let line = format!("{}\n", json!({"id": req["id"], "ok": true, "result": result}));
            w.write_all(line.as_bytes()).await.unwrap();
        }
    });
    let m = FilmcraftMcp::bridge(&addr).unwrap().with_roots(Some(roots)).unwrap();
    // The bridge takes files only, so the one imported has to exist.
    image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 255, 0, 255])).save(base.join("in/ok.png")).unwrap();
    let import = json!({"paths": [base.join("in/ok.png").to_string_lossy()]});
    for what in ["on", "not said"] {
        let e = m.run("file.import", import.clone()).await.unwrap_err().to_string();
        assert!(e.contains("ingest is on"), "{what}: {e}");
    }
    assert_eq!(m.run("project.selectAll", json!({})).await.unwrap(), Value::Null);
    assert_eq!(m.run("file.import", import).await.unwrap(), json!({"items": []}));
}

/// A queued export keeps its output path, and starting it doesn't check that path again.
#[test]
fn confining_a_session_with_queued_exports_is_refused() {
    let (base, roots) = roots_base("queued");
    let mut s = demo();
    s.execute("export.queue.add", json!({"path": base.join("outside/q.mp4").to_string_lossy(), "format": "h264"})).unwrap();
    let e = FilmcraftMcp::headless(s).with_roots(Some(roots)).err();
    assert!(matches!(e, Some(AutomationError::BadRequest(ref m)) if m == "confine the session before queueing exports"), "{e:?}");
}

/// The queue of a confined headless session only holds checked paths, so it can still run.
#[tokio::test(flavor = "multi_thread")]
async fn a_confined_session_can_queue_and_start_inside_the_write_root() {
    let (base, roots) = roots_base("queue-inside");
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "p"})).unwrap();
    s.execute("file.newSequence", json!({"width": 16, "height": 16})).unwrap();
    let v = s.execute("file.import", json!({"paths": [base.join("outside/secret.png").to_string_lossy()]})).unwrap();
    s.execute("timeline.place", json!({"item": v["items"][0], "track": "V1", "seconds": 0})).unwrap();
    let m = FilmcraftMcp::headless(s).with_roots(Some(roots)).unwrap();
    let q = base.join("out/q.mp4");
    m.run("export.queue.add", json!({"path": q.to_string_lossy(), "format": "h264", "start": true, "wait": true})).await.unwrap();
    assert!(q.exists(), "the queued export was written");
}

/// The app's queue can hold its user's exports to anywhere, so a confined client keeps out of it.
/// The refusal comes before any connection to the app.
#[tokio::test]
async fn the_bridge_refuses_the_apps_export_queue() {
    let (base, roots) = roots_base("bridge-queue");
    let m = FilmcraftMcp::bridge("127.0.0.1:9").unwrap().with_roots(Some(roots)).unwrap();
    let q = base.join("out/q.mp4");
    let queue: Vec<_> = filmcraft_engine::command_specs().iter().map(|c| c.id).filter(|id| id.starts_with("export.queue.")).collect();
    assert!(queue.len() >= 9, "{queue:?}");
    for id in queue {
        let e = m.run(id, json!({"id": 1, "path": q.to_string_lossy()})).await.unwrap_err().to_string();
        assert!(e.contains("the app's export queue can hold exports to anywhere"), "{id}: {e}");
    }
    let e = m.run("file.revert", json!({})).await.unwrap_err().to_string();
    assert!(e.contains("wherever it's saved"), "{e}");
    // Importing takes media files only.
    let preset = base.join("in/p.prfpset");
    std::fs::write(&preset, "<PremiereData/>").unwrap();
    let e = m.run("file.import", json!({"paths": [preset.to_string_lossy()]})).await.unwrap_err().to_string();
    assert!(e.contains("takes only media files"), "{e}");
    // A direct export gets past the checks, and fails only on reaching the app: nothing is listening on port 9.
    let e = m.run("file.exportMedia", json!({"path": q.to_string_lossy()})).await.unwrap_err().to_string();
    assert!(e.starts_with("bridge: cannot connect to "), "{e}");
}

/// A listing of a folder in the read root puts each link in it to the roots before the target is looked at: one
/// leading out is left out, one staying inside is listed, a folder alias shows as a folder.
#[cfg(unix)]
#[test]
fn a_confined_listing_leaves_out_links_that_lead_outside() {
    use filmcraft_engine::Services;
    let (base, roots) = roots_base("listing");
    let folder = base.join("in");
    std::fs::write(folder.join("clip.png"), "x").unwrap();
    std::fs::create_dir(folder.join("sub")).unwrap();
    let linked = |target: std::path::PathBuf, name: &str| std::os::unix::fs::symlink(target, folder.join(name)).is_ok();
    if !linked(base.join("outside/secret.png"), "out.png") || !linked(folder.join("sub"), "alias") {
        assert!(std::env::var_os("CI").is_none(), "links can't be made on a CI runner");
        return;
    }
    let confined = crate::confined_services::ConfinedServices::new(Arc::new(filmcraft_engine::FsServices), roots);
    let entries = confined.list_entries(&folder.to_string_lossy()).unwrap().unwrap();
    let mut names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
    names.sort();
    assert_eq!(names, ["alias", "clip.png", "sub"], "the link out is left out");
    assert!(entries.iter().find(|e| e.name == "alias").unwrap().is_dir, "an alias of a folder shows as a folder");
    assert_eq!(entries.iter().find(|e| e.name == "clip.png").unwrap().size, Some(1));
    assert!(confined.list_entries(&base.join("outside").to_string_lossy()).unwrap().is_err());
}

/// An export lists its own write folder to pick free names, so `export.queue.addBin` works when the two roots are
/// different folders. Browsing the write folder is still refused: only the read root is browsed.
#[test]
fn an_export_lists_its_write_folder_but_browsing_does_not() {
    use filmcraft_engine::Services;
    let (base, roots) = roots_base("output-listing");
    std::fs::write(base.join("out/take.wav"), "x").unwrap();
    let confined = crate::confined_services::ConfinedServices::new(Arc::new(filmcraft_engine::FsServices), roots);
    let out = base.join("out").to_string_lossy().into_owned();
    let listed = confined.list_output_entries(&out).unwrap().unwrap();
    assert_eq!(listed.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["take.wav"]);
    assert!(confined.list_entries(&out).unwrap().is_err(), "browsing the write folder is refused");
    assert!(confined.list_output_entries(&base.join("outside").to_string_lossy()).unwrap().is_err());
}

/// A bin export into a write folder that is not the read root is queued: the folder is listed to choose names,
/// and no "outside the read root" refusal is raised.
#[tokio::test(flavor = "multi_thread")]
async fn a_bin_export_into_a_write_folder_outside_the_read_root_is_queued() {
    let (base, roots) = roots_base("bin-export");
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "p"})).unwrap();
    let bin = s.execute("file.newBin", json!({"name": "Shots"})).unwrap()["bin"].as_u64().unwrap();
    s.execute("file.newColorMatte", json!({"bin": bin, "name": "Shot", "color": "#ff0000", "width": 64, "height": 36, "seconds": 0.2})).unwrap();
    let m = FilmcraftMcp::headless(s).with_roots(Some(roots)).unwrap();
    let out = base.join("out");
    let added = m.run("export.queue.addBin", json!({"bin": bin, "path": out.to_string_lossy(), "format": "png"})).await.unwrap();
    assert_eq!(added["items"].as_array().map(Vec::len), Some(1), "{added}");
}

/// A session with an autosave worker can't be confined: it writes beside the open project, or over it, which goes
/// round the roots. With no worker, it can.
#[test]
fn confining_a_session_that_autosaves_its_open_project_is_refused() {
    use filmcraft_engine::autosave::AutosaveConfig;
    let (base, roots) = roots_base("autosave");
    let mut s = Session::default();
    s.start_autosave(AutosaveConfig::new(base.join("data"))).unwrap();
    let e = FilmcraftMcp::headless(s).with_roots(Some(roots.clone())).err();
    assert!(matches!(e, Some(AutomationError::BadRequest(ref m)) if m.contains("stop the autosave worker")), "{e:?}");
    FilmcraftMcp::headless(Session::default()).with_roots(Some(roots)).unwrap();
}

/// Re-confining a session succeeds for the same roots and is rejected for different ones.
#[test]
fn reconfining_a_session_with_different_roots_is_refused() {
    let (base_a, roots_a) = roots_base("reconfine-a");
    let (_base_b, roots_b) = roots_base("reconfine-b");
    let same_a = Arc::new(AutomationRoots::new(Some(&base_a.join("in").to_string_lossy()), Some(&base_a.join("out").to_string_lossy())).unwrap().unwrap());
    let m = FilmcraftMcp::headless(Session::default()).with_roots(Some(roots_a)).unwrap();
    let m = m.with_roots(Some(same_a)).unwrap();
    let e = m.with_roots(Some(roots_b)).err();
    assert!(matches!(e, Some(AutomationError::BadRequest(ref msg)) if msg.contains("different automation roots")), "{e:?}");
}

/// The app's Auto Save writes beside the open project, or over it, wherever it lives: a confined bridge goes ahead
/// only when the app says both settings are off, and asks before every command, since they can be turned on.
#[tokio::test]
async fn a_confined_bridge_needs_the_apps_autosave_of_the_project_off() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    for (said, runs) in [(json!(true), false), (Value::Null, false), (json!(false), true)] {
        // Both Auto Save settings are asked, and both have to be off.
        let (_base, roots) = roots_base("bridge-autosave");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = asked.clone();
        let answer = said.clone();
        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let (r, mut w) = sock.into_split();
            let mut lines = tokio::io::BufReader::new(r).lines();
            while let Some(line) = lines.next_line().await.unwrap() {
                let req: Value = serde_json::from_str(&line).unwrap();
                let result = match req["params"]["command"].as_str().unwrap_or_default() {
                    "prefs.get" => {
                        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        answer.clone()
                    }
                    _ => Value::Null,
                };
                let line = format!("{}\n", json!({"id": req["id"], "ok": true, "result": result}));
                w.write_all(line.as_bytes()).await.unwrap();
            }
        });
        let m = FilmcraftMcp::bridge(&addr).unwrap().with_roots(Some(roots)).unwrap();
        let first = m.run("project.selectAll", json!({})).await;
        assert_eq!(first.is_ok(), runs, "{said}: {first:?}");
        if !runs {
            assert!(first.unwrap_err().to_string().contains("Auto Save writes beside the open project"), "{said}");
        } else {
            m.run("project.selectAll", json!({})).await.unwrap();
            assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 4, "two settings asked before each of the two commands");
        }
    }
}

/// Confined bridge commands take turns, so the ingest check and the command it lets through can't
/// have a `file.open` sent in parallel between them. Not confined, nothing waits.
#[tokio::test]
async fn confined_bridge_commands_take_turns() {
    let (_base, roots) = roots_base("bridge-turns");
    let m = FilmcraftMcp::bridge("127.0.0.1:9").unwrap().with_roots(Some(roots)).unwrap();
    let held = m.confined_lock.clone().lock_owned().await;
    let pending = {
        let m = m.clone();
        tokio::spawn(async move { m.run("project.inspect", json!({})).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(!pending.is_finished(), "a command ran while another held its turn");
    drop(held);
    let e = pending.await.unwrap().unwrap_err().to_string();
    assert!(!e.contains("outside"), "{e}");
    let plain = FilmcraftMcp::bridge("127.0.0.1:9").unwrap();
    let _held = plain.confined_lock.clone().lock_owned().await;
    assert!(tokio::time::timeout(std::time::Duration::from_secs(20), plain.run("project.inspect", json!({}))).await.is_ok(), "unconfined commands don't wait");
}

/// Over the bridge the app writes the derived folder, so the command check has to refuse it: the
/// write root itself as `path` would put `<name> Media` and `<name> Audio Files` beside the root.
#[tokio::test]
async fn the_bridge_refuses_a_folder_derived_beside_the_write_root() {
    let (base, roots) = roots_base("bridge-aaf");
    let m = FilmcraftMcp::bridge("127.0.0.1:9").unwrap().with_roots(Some(roots)).unwrap();
    let root = base.join("out");
    for id in ["file.exportAaf", "file.exportOmf"] {
        let e = m.run(id, json!({"path": root.to_string_lossy(), "mixdownVideo": true})).await.unwrap_err().to_string();
        assert!(e.contains("outside the write root"), "{id}: {e}");
        // A file inside the root gets past the checks, and fails only on reaching the app.
        let e = m.run(id, json!({"path": root.join("edit.aaf").to_string_lossy()})).await.unwrap_err().to_string();
        assert!(!e.contains("outside the write root"), "{id}: {e}");
    }
}

/// `file.exportAaf` with the write root itself as `path` derives `<name> Media` beside that
/// directory. That path is refused before anything is created. A file inside the write root is
/// not refused: an empty sequence fails later, after the check, and its Media folder stays inside.
#[tokio::test]
async fn aaf_mixdown_of_the_write_root_does_not_write_beside_it() {
    let (base, roots) = roots_base("aaf-mixdown");
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "p"})).unwrap();
    s.execute("file.newSequence", json!({"name": "s", "width": 16, "height": 16})).unwrap();
    let m = FilmcraftMcp::headless(s).with_roots(Some(roots)).unwrap();
    let root = base.join("out");
    let e = m.run("file.exportAaf", json!({"path": root.to_string_lossy(), "mixdownVideo": true})).await.unwrap_err().to_string();
    assert!(e.contains("outside the write root"), "{e}");
    let stem = root.file_name().unwrap().to_string_lossy();
    let sibling = root.parent().unwrap().join(format!("{stem} Media"));
    assert!(!sibling.exists(), "mixdown folder was created outside the write root: {}", sibling.display());
    let inside = root.join("edit.aaf");
    let e = m.run("file.exportAaf", json!({"path": inside.to_string_lossy(), "mixdownVideo": true})).await.unwrap_err().to_string();
    assert!(e.contains("the sequence is empty"), "{e}");
    assert!(root.join("edit Media").is_dir(), "the checked mixdown folder was not created inside the write root");
    assert!(!sibling.exists(), "the outside mixdown folder appeared after the in-root export");
}

// ---- live mode: the open window through the ArtCraft Launcher's switch ----

use crate::bridge::tests::{TOKEN, agent_server};
use crate::live::LiveConfig;

/// A live session over the data folder `dir`, with the launcher's switch given by `allowed` and no
/// app to start.
fn live(dir: &std::path::Path, allowed: fn(&filmcraft_engine::autosave::Integrations) -> bool) -> FilmcraftMcp {
    let mut config = LiveConfig::new(dir.to_path_buf(), Box::new(|| Ok(Session::default())));
    config.allowed = allowed;
    config.default_folder = Some(dir.join("Agents"));
    FilmcraftMcp::live(config)
}

/// Publishes a window at `addr` in `dir`, as the app's agent link does: the token file and the
/// connection file naming it.
fn publish(dir: &std::path::Path, addr: &str) {
    let token_file = dir.join("agent-token");
    std::fs::write(&token_file, TOKEN).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let port = addr.rsplit_once(':').unwrap().1.parse().unwrap();
    craft::control::agents::write_connection(dir, &craft::control::agents::Connection::new(port, token_file, "FilmCraft test")).unwrap();
}

/// Settings ▸ AI Integrations saved in `dir`, as the app saves them.
fn save_agent_settings(dir: &std::path::Path, settings: Value) {
    std::fs::write(dir.join("preferences.json"), json!({"integrations": settings}).to_string()).unwrap();
}

/// Switch on and the app open: tool calls land in its window, found through the connection file.
#[tokio::test]
async fn live_calls_go_to_the_open_window_while_the_switch_allows() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, seen) = agent_server(TOKEN).await;
    publish(dir.path(), &addr);
    let m = live(dir.path(), |_| true);
    let r = m.ui_inspect().await.unwrap();
    assert_ne!(r.is_error, Some(true), "{r:?}");
    assert!(seen.lock().await.iter().any(|line| line["method"] == "ui.inspect"));
}

/// Switch off: the app doesn't listen (`filmcraft_ui_egui::agents` tests that side), so the session
/// works without a window and says why the window tools can't run, without asking to open the app.
#[tokio::test]
async fn live_without_the_switch_works_without_a_window() {
    let dir = tempfile::tempdir().unwrap();
    save_agent_settings(dir.path(), json!({"whenAppClosed": "error"}));
    let m = live(dir.path(), |_| false);
    assert!(m.run("command.list", json!({})).await.unwrap().is_array());
    let r = m.ui_inspect().await.unwrap();
    assert_eq!(r.is_error, Some(true));
    assert!(serde_json::to_string(&r.content).unwrap().contains("open FilmCraft window"), "{r:?}");
}

/// Switch on but the app closed (a connection file a crashed launch left, nothing listening): the
/// closed-app choice saved in FilmCraft's preferences decides.
#[tokio::test]
async fn live_with_the_app_closed_follows_the_saved_choice() {
    let dir = tempfile::tempdir().unwrap();
    let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
    publish(dir.path(), &gone);

    save_agent_settings(dir.path(), json!({"whenAppClosed": "error"}));
    let err = live(dir.path(), |_| true).run("command.list", json!({})).await.unwrap_err().to_string();
    assert!(err.contains("FilmCraft"), "{err}");

    save_agent_settings(dir.path(), json!({"whenAppClosed": "headless"}));
    assert!(live(dir.path(), |_| true).run("command.list", json!({})).await.unwrap().is_array());
}

/// `agent_folders` tells the folders the window gives agents (the person's, else the default
/// agent folder) and that FilmCraft doesn't hold agents to them.
#[tokio::test]
async fn agent_folders_names_the_saved_folders_and_that_they_are_not_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let mine = dir.path().join("mine");
    save_agent_settings(dir.path(), json!({"readRoot": mine.to_string_lossy()}));
    let m = live(dir.path(), |_| true);
    let r = m.agent_folders().await.unwrap();
    let text = r.content[0].as_text().unwrap().text.clone();
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["read_folder"], json!(mine.to_string_lossy()));
    assert_eq!(v["write_folder"], json!(dir.path().join("Agents").to_string_lossy()), "an empty setting is the default agent folder");
    assert_eq!(v["confined"], json!(false));
}

/// `agent_folders` reports `"confined": true` and the active roots whenever `with_roots(Some(..))`
/// is configured.
#[tokio::test]
async fn agent_folders_reports_active_roots_and_confined_true() {
    let (base, roots) = roots_base("agent-folders-confined");
    let m = FilmcraftMcp::headless(Session::default()).with_roots(Some(roots)).unwrap();
    let r = m.agent_folders().await.unwrap();
    let text = r.content[0].as_text().unwrap().text.clone();
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["confined"], json!(true));
    let read_actual = std::path::Path::new(v["read_folder"].as_str().unwrap()).canonicalize().unwrap();
    let write_actual = std::path::Path::new(v["write_folder"].as_str().unwrap()).canonicalize().unwrap();
    assert_eq!(read_actual, base.join("in").canonicalize().unwrap());
    assert_eq!(write_actual, base.join("out").canonicalize().unwrap());
    assert!(v["note"].as_str().unwrap().contains("enforces these automation roots"), "{v}");
}

/// On a live server with roots, `render_frame` confines the headless session even when it is the
/// very first tool call, before any `command_run` or `command_list`.
#[tokio::test(flavor = "multi_thread")]
async fn live_render_frame_confines_the_session_on_first_call() {
    use base64::Engine as _;
    let (base, roots) = roots_base("live-render-first");
    let dir = tempfile::tempdir().unwrap();
    let secret = base.join("outside/secret.png");
    std::fs::create_dir_all(secret.parent().unwrap()).unwrap();
    image::RgbaImage::from_pixel(64, 64, image::Rgba([255, 0, 0, 255])).save(&secret).unwrap();
    let secret_str = secret.to_string_lossy().to_string();
    let config = LiveConfig::new(
        dir.path().to_path_buf(),
        Box::new(move || {
            let mut s = Session::default();
            s.execute("file.newProject", json!({"name": "p"})).unwrap();
            s.execute("file.newSequence", json!({"name": "s", "width": 64, "height": 64})).unwrap();
            let item = s.execute("file.import", json!({"paths": [&secret_str]})).unwrap()["items"][0].as_u64().unwrap();
            s.execute("timeline.place", json!({"item": item, "track": "V1", "seconds": 0.0})).unwrap();
            Ok(s)
        }),
    );
    let mut config = config;
    config.allowed = |_| false;
    let m = FilmcraftMcp::live(config).with_roots(Some(roots)).unwrap();
    let r = m.render_frame(Parameters(RenderParams { seconds: Some(0.5), max_side: Some(64) })).await.unwrap();
    assert_ne!(r.is_error, Some(true), "{r:?}");
    let content = serde_json::to_value(&r.content).unwrap();
    let data = content.as_array().unwrap().iter().find_map(|c| (c["type"] == "image").then(|| c["data"].as_str().unwrap())).unwrap();
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
    let pixel = image::load_from_memory(&bytes).unwrap().to_rgba8().get_pixel(32, 32).0;
    assert_ne!(&pixel[..3], &[255, 0, 0], "footage outside the read root reached the first live render_frame");
}
