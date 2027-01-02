//! Tests of [`crate::publish`] against a local fake Google (token endpoint and resumable upload
//! endpoint on one socket) and a fake browser.

use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize};

const CLIENT_ID: &str = "123-test.apps.googleusercontent.com";

/// What the fake Google saw and how it should answer.
#[derive(Default)]
struct Google {
    refreshes: usize,
    exchanges: usize,
    /// Answer refreshes with `invalid_grant` (the user revoked access).
    revoked: bool,
    /// Answer refreshes made with this refresh token only with `invalid_grant`.
    revoked_token: Option<String>,
    /// The refresh token of every refresh, and the access token of every upload start.
    refreshed_with: Vec<String>,
    started_with: Vec<String>,
    /// Refuse the first upload start made with this access token.
    reject_token: Option<String>,
    /// Refuse the first chunk sent with this access token (it expired during the upload).
    reject_chunk_token: Option<String>,
    /// Refuse every upload start (the account can't upload, whatever the token).
    reject_always: bool,
    challenge: String,
    title: String,
    privacy: String,
    total: usize,
    received: Vec<u8>,
}

struct Fake {
    base: String,
    google: Arc<Mutex<Google>>,
}

impl Fake {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let google = Arc::new(Mutex::new(Google::default()));
        let (shared, b) = (google.clone(), base.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut g = shared.lock().unwrap_or_else(PoisonError::into_inner);
                let _ = serve(stream, &mut g, &b);
            }
        });
        Self { base, google }
    }

    fn g<T>(&self, f: impl FnOnce(&mut Google) -> T) -> T {
        f(&mut self.google.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn client(&self) -> ClientConfig {
        let file = json!({"installed": {
            "client_id": CLIENT_ID, "client_secret": "test-secret",
            "auth_uri": "https://accounts.google.com/o/oauth2/auth", "token_uri": "https://oauth2.googleapis.com/token",
        }});
        let mut client = ClientConfig::from_google_json(file.to_string().as_bytes()).unwrap();
        client.token_uri = format!("{}/token", self.base);
        client
    }
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                out.push(u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap(), 16).unwrap());
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap()
}

fn param(query: &str, name: &str) -> String {
    query.split('&').find_map(|p| p.strip_prefix(&format!("{name}="))).map(decode).unwrap_or_default()
}

fn serve(stream: TcpStream, g: &mut Google, base: &str) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut words = line.split(' ');
    let (method, target) = (words.next().unwrap_or_default().to_string(), words.next().unwrap_or_default().to_string());
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h)?;
        if h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let header = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()).unwrap_or_default();
    let mut body = vec![0; header("content-length").parse().unwrap_or(0)];
    reader.read_exact(&mut body)?;
    let mut out = stream;
    let mut answer =
        |status: &str, extra: &str, body: &str| write!(out, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}", body.len());
    if method == "POST" && target == "/token" {
        let form = String::from_utf8_lossy(&body).to_string();
        if param(&form, "grant_type") == "refresh_token" {
            g.refreshes += 1;
            let with = param(&form, "refresh_token");
            let revoked = g.revoked || g.revoked_token.as_deref() == Some(with.as_str());
            g.refreshed_with.push(with);
            if revoked {
                return answer("400 Bad Request", "", r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#);
            }
            let token = format!("ya29.n{}", g.refreshes);
            return answer(
                "200 OK",
                "",
                &format!(r#"{{"access_token":"{token}","expires_in":3599,"token_type":"Bearer","scope":"https://www.googleapis.com/auth/youtube.upload"}}"#),
            );
        }
        g.exchanges += 1;
        use base64::Engine as _;
        let verifier = param(&form, "code_verifier");
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(<sha2::Sha256 as sha2::Digest>::digest(verifier.as_bytes()));
        if param(&form, "code") != "4/good" || challenge != g.challenge {
            return answer("400 Bad Request", "", r#"{"error":"invalid_grant"}"#);
        }
        return answer(
            "200 OK",
            "",
            r#"{"access_token":"ya29.signin","refresh_token":"1//fresh","expires_in":3599,"token_type":"Bearer","scope":"https://www.googleapis.com/auth/youtube.upload"}"#,
        );
    }
    if method == "POST" && target.starts_with("/upload/youtube/v3/videos?") {
        let token = header("authorization").trim_start_matches("Bearer ").to_string();
        g.started_with.push(token.clone());
        if g.reject_always || g.reject_token.as_deref() == Some(token.as_str()) {
            g.reject_token = None;
            return answer("401 Unauthorized", "", r#"{"error":{"code":401,"message":"Invalid Credentials","errors":[{"reason":"authError"}]}}"#);
        }
        let video: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        g.title = video["snippet"]["title"].as_str().unwrap_or_default().into();
        g.privacy = video["status"]["privacyStatus"].as_str().unwrap_or_default().into();
        g.total = header("x-upload-content-length").parse().unwrap_or(0);
        g.received.clear();
        return answer("200 OK", &format!("Location: {base}/upload/session?upload_id=1\r\n"), "");
    }
    if method == "PUT" {
        let token = header("authorization").trim_start_matches("Bearer ").to_string();
        let range = header("content-range");
        if !range.starts_with("bytes */") && g.reject_chunk_token.as_deref() == Some(token.as_str()) {
            g.reject_chunk_token = None;
            return answer("401 Unauthorized", "", r#"{"error":{"code":401,"message":"Invalid Credentials","errors":[{"reason":"authError"}]}}"#);
        }
        if !range.starts_with("bytes */") {
            g.received.extend_from_slice(&body);
        }
        if g.received.len() == g.total {
            return answer("201 Created", "", r#"{"id":"engineVid_1"}"#);
        }
        return match g.received.len() {
            0 => answer("308 Resume Incomplete", "", ""),
            n => answer("308 Resume Incomplete", &format!("Range: bytes=0-{}\r\n", n - 1), ""),
        };
    }
    answer("404 Not Found", "", "")
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("filmcraft-publish-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A session with a fresh publishing directory and a credential store in memory.
fn session(name: &str) -> (Session, PathBuf) {
    let dir = tmp(name);
    let mut s = Session::default();
    s.publish.set_dir(dir.join("publish"));
    s.publish.set_secrets(Arc::new(secrets::MemoryStore::default()));
    (s, dir)
}

/// A session talking to `fake`, signed in with a stored refresh token.
fn signed_in(name: &str, fake: &Fake) -> (Session, PathBuf) {
    let (mut s, dir) = session(name);
    s.publish.client = Some(fake.client());
    s.publish.upload_url = Some(format!("{}/upload/youtube/v3/videos", fake.base));
    store_account(&s, "1//stored");
    (s, dir)
}

fn video(dir: &Path, len: usize) -> (String, Vec<u8>) {
    let data: Vec<u8> = (0..len).map(|i| (i * 13 % 256) as u8).collect();
    let path = dir.join("film.mp4");
    std::fs::write(&path, &data).unwrap();
    (path.to_string_lossy().into_owned(), data)
}

fn job(s: &Session, id: u64) -> Value {
    s.jobs.iter().find(|j| j.id == id).unwrap().to_json()
}

/// Wait for job `id` to finish and return its JSON.
fn finished(s: &Session, id: u64) -> Value {
    let started = std::time::Instant::now();
    loop {
        let j = job(s, id);
        if j["finished"] == true {
            return j;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "job {id} still running: {j}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A FIFO with no writer is refused without being opened (opening it would wait for a writer).
#[cfg(unix)]
#[test]
fn a_fifo_client_file_is_refused_without_waiting() {
    let (mut s, dir) = session("fifo");
    let fifo = dir.join("client.fifo");
    // mkfifo is in coreutils on every Unix this runs on: failing here, not skipping, keeps the test
    // from passing without testing anything
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    assert!(made.as_ref().is_ok_and(|st| st.success()), "mkfifo: {made:?}");
    let e = s.execute("publish.youtube.setClient", json!({"path": fifo})).unwrap_err().to_string();
    assert!(e.contains("not a regular file"), "{e}");
    // the open itself, as when a FIFO replaces the file after the path was checked: it must not
    // wait for a writer (run on a thread, so a blocked open fails the test instead of hanging it)
    let (tx, rx) = std::sync::mpsc::channel();
    let path = fifo.clone();
    std::thread::spawn(move || {
        let _ = tx.send(open_regular(&path).map(drop).map_err(|e| e.to_string()));
    });
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(r) => assert_eq!(r, Err("not a regular file".to_string())),
        Err(_) => panic!("opening the FIFO waited for a writer"),
    }
}

fn desktop_client_file() -> String {
    json!({"installed": {
        "client_id": CLIENT_ID, "project_id": "filmcraft-test", "client_secret": "GOCSPX-test",
        "auth_uri": "https://accounts.google.com/o/oauth2/auth", "token_uri": "https://oauth2.googleapis.com/token",
        "redirect_uris": ["http://localhost"],
    }})
    .to_string()
}

#[test]
fn the_client_file_is_checked_and_kept() {
    let (mut s, dir) = session("client");
    let st = s.execute("publish.youtube.status", json!({})).unwrap();
    assert_eq!(st["client"], Value::Null);
    assert_eq!(st["signedIn"], false);
    assert_eq!(st["available"], true, "the tests build the HTTPS transport");

    let web = dir.join("web.json");
    std::fs::write(&web, json!({"web": {"client_id": CLIENT_ID}}).to_string()).unwrap();
    let e = s.execute("publish.youtube.setClient", json!({"path": web})).unwrap_err().to_string();
    assert!(e.contains("Desktop app"), "{e}");
    assert!(s.execute("publish.youtube.setClient", json!({"path": dir.join("missing.json")})).is_err());
    // not a regular file (a folder here; devices and pipes report no length either), and a file
    // over the bound: refused without reading it all
    let e = s.execute("publish.youtube.setClient", json!({"path": dir})).unwrap_err().to_string();
    assert!(e.contains("can't read"), "{e}");
    let big = dir.join("big.json");
    std::fs::write(&big, vec![b' '; MAX_CLIENT_FILE as usize + 1]).unwrap();
    let e = s.execute("publish.youtube.setClient", json!({"path": big})).unwrap_err().to_string();
    assert!(e.contains("too large"), "{e}");
    assert_eq!(read_small(&big, MAX_CLIENT_FILE + 1).map(|b| b.len()).ok(), Some(MAX_CLIENT_FILE as usize + 1), "the bound itself is allowed");

    let good = dir.join("client_secret.json");
    std::fs::write(&good, desktop_client_file()).unwrap();
    assert_eq!(s.execute("publish.youtube.setClient", json!({"path": good})).unwrap()["clientId"], CLIENT_ID);
    std::fs::remove_file(&good).unwrap();
    let st = s.execute("publish.youtube.status", json!({})).unwrap();
    assert_eq!(st["client"]["clientId"], CLIENT_ID, "a copy is kept, so moving the download doesn't matter");
    assert!(!st.to_string().contains("GOCSPX"), "the secret is never shown");
    assert!(!file_contents(&dir).contains("GOCSPX"), "nor kept in a file");
}

/// `--data-dir` keeps a run's client and account apart from the user's own, in the same store.
#[test]
fn each_data_directory_has_its_own_credentials() {
    let dir = tmp("data-dir");
    let store = Arc::new(secrets::MemoryStore::default());
    let client = dir.join("client_secret.json");
    std::fs::write(&client, desktop_client_file()).unwrap();
    let open = |name: &str| {
        let mut s = Session::default();
        s.publish.set_secrets(store.clone());
        s.start_autosave(crate::autosave::AutosaveConfig::new(dir.join(name))).unwrap();
        s
    };
    let mut first = open("a");
    first.execute("publish.youtube.setClient", json!({"path": client})).unwrap();
    store_account(&first, "1//stored");
    first.shutdown();

    let mut other = open("b");
    assert_eq!(other.execute("publish.youtube.status", json!({})).unwrap()["client"], Value::Null);
    other.execute("publish.youtube.setClient", json!({"path": client})).unwrap();
    other.execute("publish.youtube.signOut", json!({})).unwrap();
    other.shutdown();

    let mut again = open("a");
    assert_eq!(again.execute("publish.youtube.status", json!({})).unwrap()["signedIn"], true, "kept, and untouched by the other one");
    again.shutdown();
}

/// A credential store with parts that fail.
#[derive(Default)]
struct Faulty {
    entries: secrets::MemoryStore,
    no_get: AtomicBool,
    no_put: AtomicBool,
    no_remove: AtomicBool,
}

impl Faulty {
    fn check(refuse: &AtomicBool) -> std::result::Result<(), String> {
        if refuse.load(Ordering::Relaxed) { Err("locked".into()) } else { Ok(()) }
    }
}

impl SecretStore for Faulty {
    fn get(&self, key: &str) -> std::result::Result<Option<String>, String> {
        Self::check(&self.no_get)?;
        self.entries.get(key)
    }

    fn put(&self, key: &str, value: &str) -> std::result::Result<(), String> {
        Self::check(&self.no_put)?;
        self.entries.put(key, value)
    }

    fn remove(&self, key: &str) -> std::result::Result<(), String> {
        Self::check(&self.no_remove)?;
        self.entries.remove(key)
    }
}

/// Everything in the files under `dir`.
fn file_contents(dir: &Path) -> String {
    let Ok(entries) = std::fs::read_dir(dir) else { return String::new() };
    entries
        .flatten()
        .map(|e| if e.path().is_dir() { file_contents(&e.path()) } else { String::from_utf8_lossy(&std::fs::read(e.path()).unwrap()).into() })
        .collect()
}

#[test]
fn without_a_credential_store_nothing_is_kept() {
    let (mut s, dir) = session("no-store");
    s.publish.secrets = None;
    let client = dir.join("client_secret.json");
    std::fs::write(&client, desktop_client_file()).unwrap();
    for (cmd, p) in [("publish.youtube.setClient", json!({"path": client})), ("publish.youtube.signIn", json!({}))] {
        let e = s.execute(cmd, p).unwrap_err().to_string();
        assert!(e.contains("no credential store"), "{cmd}: {e}");
    }
    assert!(s.drain_events().iter().all(|e| !matches!(e, crate::Event::OpenUrl(_))), "the browser stays closed");
    let st = s.execute("publish.youtube.status", json!({})).unwrap();
    assert!(st["error"].as_str().is_some_and(|e| e.contains("no credential store")), "{st}");
    assert_eq!(file_contents(&dir.join("publish")), "");
}

#[test]
fn a_sign_in_the_store_refuses_fails_and_leaves_no_token() {
    let fake = Fake::start();
    let (mut s, dir) = session("store-refuses");
    let store = Arc::new(Faulty::default());
    s.publish.set_secrets(store.clone());
    s.publish.client = Some(fake.client());
    let j = sign_in_while(&mut s, &fake, |_| store.no_put.store(true, Ordering::Relaxed));
    assert!(j["result"]["error"].as_str().is_some_and(|e| e.contains("credential store failed")), "{j}");
    assert!(!j.to_string().contains("1//fresh"), "{j}");
    assert!(stored_account(&s).is_none());
    assert!(s.publish.access.lock().unwrap().is_none());
    assert!(!file_contents(&dir).contains("1//fresh"));
}

#[test]
fn a_store_that_cannot_be_read_is_not_a_signed_out_account() {
    let fake = Fake::start();
    let (mut s, _) = signed_in("store-locked", &fake);
    let store = Arc::new(Faulty::default());
    s.publish.set_secrets(store.clone());
    store_account(&s, "1//stored");
    store.no_get.store(true, Ordering::Relaxed);
    assert!(s.execute("publish.youtube.status", json!({})).unwrap()["error"].is_string());
    let e = s.execute("publish.youtube.check", json!({"title": "Trip"})).unwrap_err().to_string();
    assert!(e.contains("credential store failed") && !e.contains("sign in to YouTube first"), "{e}");
    store.no_get.store(false, Ordering::Relaxed);
    let st = s.execute("publish.youtube.status", json!({})).unwrap();
    assert_eq!((&st["signedIn"], &st["error"]), (&json!(true), &Value::Null));
}

#[test]
fn a_sign_out_the_store_refuses_is_reported() {
    let fake = Fake::start();
    let (mut s, _) = signed_in("sign-out-refused", &fake);
    let store = Arc::new(Faulty::default());
    s.publish.set_secrets(store.clone());
    store_account(&s, "1//stored");
    store.no_remove.store(true, Ordering::Relaxed);
    let e = s.execute("publish.youtube.signOut", json!({})).unwrap_err().to_string();
    assert!(e.contains("still signed in"), "{e}");
    assert_eq!(s.execute("publish.youtube.status", json!({})).unwrap()["signedIn"], true);
}

#[test]
fn signing_out_without_the_store_still_drops_the_access_token() {
    let fake = Fake::start();
    let (mut s, _) = session("sign-out-no-store");
    s.publish.client = Some(fake.client());
    sign_in_while(&mut s, &fake, |_| ());
    assert!(s.publish.access.lock().unwrap().is_some());
    s.publish.secrets = None;
    s.execute("publish.youtube.signOut", json!({})).unwrap();
    assert!(s.publish.access.lock().unwrap().is_none());
}

/// The old account can't be forgotten, so the client it belongs to stays too.
#[test]
fn a_client_change_the_store_refuses_changes_nothing() {
    let (mut s, dir) = session("client-refused");
    let store = Arc::new(Faulty::default());
    s.publish.set_secrets(store.clone());
    let (first, second) = (dir.join("first.json"), dir.join("second.json"));
    std::fs::write(&first, desktop_client_file()).unwrap();
    std::fs::write(&second, desktop_client_file().replace(CLIENT_ID, "456-other.apps.googleusercontent.com")).unwrap();
    s.execute("publish.youtube.setClient", json!({"path": first})).unwrap();
    store_account(&s, "1//stored");
    store.no_remove.store(true, Ordering::Relaxed);
    assert!(s.execute("publish.youtube.setClient", json!({"path": second})).is_err());
    let st = s.execute("publish.youtube.status", json!({})).unwrap();
    assert_eq!((&st["client"]["clientId"], &st["signedIn"]), (&json!(CLIENT_ID), &json!(true)));
}

/// Earlier builds of this feature kept both in plain text.
#[test]
fn credential_files_of_earlier_builds_are_removed() {
    let (mut s, dir) = session("old-files");
    let publish = dir.join("publish");
    std::fs::create_dir_all(&publish).unwrap();
    for name in OLD_FILES {
        std::fs::write(publish.join(name), "1//old").unwrap();
    }
    std::fs::write(publish.join("notes.txt"), "mine").unwrap();
    let st = s.execute("publish.youtube.status", json!({})).unwrap();
    assert_eq!(st["signedIn"], false);
    assert_eq!(file_contents(&publish), "mine");
}

/// They go when the app opens its data directory: YouTube need not be used, nor a store be there.
#[test]
fn old_credential_files_go_without_using_youtube() {
    let dir = tmp("old-files-unused");
    let publish = dir.join("publish");
    std::fs::create_dir_all(&publish).unwrap();
    for name in OLD_FILES {
        std::fs::write(publish.join(name), "1//old").unwrap();
    }
    let mut s = Session::default();
    s.start_autosave(crate::autosave::AutosaveConfig::new(&dir)).unwrap();
    assert_eq!(file_contents(&publish), "");
    s.shutdown();
}

#[test]
fn an_old_credential_file_that_stays_is_reported() {
    let fake = Fake::start();
    let (mut s, dir) = signed_in("old-file-stays", &fake);
    let client = dir.join("client_secret.json");
    std::fs::write(&client, desktop_client_file()).unwrap();
    // A folder of that name can't be removed as a file, on any system.
    let old = dir.join("publish").join(OLD_FILES[2]);
    std::fs::create_dir_all(&old).unwrap();
    let st = s.execute("publish.youtube.status", json!({})).unwrap();
    assert!(st["oldFiles"].as_str().is_some_and(|e| e.contains(OLD_FILES[2])), "{st}");
    assert_eq!((&st["signedIn"], &st["error"]), (&json!(true), &Value::Null), "the account itself is fine");
    for (cmd, p) in [("publish.youtube.setClient", json!({"path": client})), ("publish.youtube.signIn", json!({}))] {
        let e = s.execute(cmd, p).unwrap_err().to_string();
        assert!(e.contains(OLD_FILES[2]), "{cmd}: {e}");
    }
    let e = s.execute("publish.youtube.signOut", json!({})).unwrap_err().to_string();
    assert!(e.contains(OLD_FILES[2]) && !e.contains("still signed in"), "{e}");
    assert!(stored_account(&s).is_none(), "signed out all the same");

    std::fs::remove_dir(&old).unwrap();
    assert_eq!(s.execute("publish.youtube.status", json!({})).unwrap()["oldFiles"], Value::Null);
    s.execute("publish.youtube.signOut", json!({})).unwrap();
}

/// Checking and uploading are refused while a plain-text file of an earlier build remains, as setting
/// the client and signing in are; the status still says so.
#[test]
fn an_old_credential_file_refuses_check_and_upload() {
    let fake = Fake::start();
    let (mut s, dir) = signed_in("old-file-upload", &fake);
    let (path, _) = video(&dir, 1000);
    let old = dir.join("publish").join(OLD_FILES[2]);
    std::fs::create_dir_all(&old).unwrap();
    for (cmd, p) in [("publish.youtube.check", json!({"title": "Trip"})), ("publish.youtube.upload", json!({"path": path, "title": "Trip"}))] {
        let e = s.execute(cmd, p).unwrap_err().to_string();
        assert!(e.contains(OLD_FILES[2]), "{cmd}: {e}");
    }
    assert!(s.jobs.is_empty(), "no upload was started");
    let st = s.execute("publish.youtube.status", json!({})).unwrap();
    assert!(st["oldFiles"].as_str().is_some_and(|e| e.contains(OLD_FILES[2])), "{st}");

    std::fs::remove_dir(&old).unwrap();
    s.execute("publish.youtube.check", json!({"title": "Trip"})).unwrap();
}

/// A store that answers `put` and `remove` only when told to, or once nobody is left to tell it.
struct Slow {
    entries: secrets::MemoryStore,
    go: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Slow {
    fn wait(&self) {
        let _ = self.go.lock().unwrap().recv();
    }
}

impl SecretStore for Slow {
    fn get(&self, key: &str) -> std::result::Result<Option<String>, String> {
        self.entries.get(key)
    }

    fn put(&self, key: &str, value: &str) -> std::result::Result<(), String> {
        self.wait();
        self.entries.put(key, value)
    }

    fn remove(&self, key: &str) -> std::result::Result<(), String> {
        self.wait();
        self.entries.remove(key)
    }
}

/// A keyring unlocked long after the sign-in gave up on it must not sign the account in then, nor
/// lose the account that was there before.
#[test]
fn a_write_that_was_given_up_on_does_not_stay() {
    for before in [None, Some("1//before")] {
        let (go, wait) = std::sync::mpsc::channel();
        let slow = Arc::new(Slow { entries: secrets::MemoryStore::default(), go: Mutex::new(wait) });
        if let Some(before) = before {
            slow.entries.put("account", before).unwrap();
        }
        let impatient = secrets::queued::Queued::new(slow.clone(), Duration::from_millis(50));
        assert!(impatient.put("account", "1//late").is_err());
        assert!(impatient.get("account").is_err(), "still busy with the write");
        // From here on every write goes through.
        drop(go);
        // Asked after the write was undone, so an answer means that is over.
        let patient = std::time::Instant::now();
        let found = loop {
            match impatient.get("account") {
                Ok(found) => break found,
                Err(e) => assert!(patient.elapsed() < Duration::from_secs(30), "{e}"),
            }
        };
        assert_eq!(found.as_deref(), before);
    }
}

/// A removal the caller gave up on, which the keyring carries out later, must not take the account
/// away after the caller was told it failed: the account it held stays.
#[test]
fn a_removal_that_was_given_up_on_does_not_land() {
    for before in [None, Some("1//before")] {
        let (go, wait) = std::sync::mpsc::channel();
        let slow = Arc::new(Slow { entries: secrets::MemoryStore::default(), go: Mutex::new(wait) });
        if let Some(before) = before {
            slow.entries.put("account", before).unwrap();
        }
        let impatient = secrets::queued::Queued::new(slow.clone(), Duration::from_millis(50));
        assert!(impatient.remove("account").is_err());
        assert!(impatient.get("account").is_err(), "still busy with the removal");
        // From here on every call goes through.
        drop(go);
        // Asked after the removal was undone, so an answer means that is over.
        let patient = std::time::Instant::now();
        let found = loop {
            match impatient.get("account") {
                Ok(found) => break found,
                Err(e) => assert!(patient.elapsed() < Duration::from_secs(30), "{e}"),
            }
        };
        assert_eq!(found.as_deref(), before);
    }
}

/// A store whose writes and removals wait for `go` (once it is dropped they don't wait). Writes are
/// numbered from 0 and refused from `allowed` on; removals are refused while `no_remove` is set.
struct Late {
    entries: secrets::MemoryStore,
    go: Mutex<std::sync::mpsc::Receiver<()>>,
    allowed: AtomicUsize,
    writes: AtomicUsize,
    no_remove: AtomicBool,
}

impl Late {
    fn new(go: std::sync::mpsc::Receiver<()>, allowed: usize) -> Arc<Self> {
        Arc::new(Self {
            entries: secrets::MemoryStore::default(),
            go: Mutex::new(go),
            allowed: AtomicUsize::new(allowed),
            writes: AtomicUsize::new(0),
            no_remove: AtomicBool::new(false),
        })
    }

    fn wait(&self) {
        let _ = self.go.lock().unwrap().recv();
    }
}

impl SecretStore for Late {
    fn get(&self, key: &str) -> std::result::Result<Option<String>, String> {
        self.entries.get(key)
    }

    fn put(&self, key: &str, value: &str) -> std::result::Result<(), String> {
        self.wait();
        let write = self.writes.fetch_add(1, Ordering::Relaxed);
        if write >= self.allowed.load(Ordering::Relaxed) {
            return Err("locked".into());
        }
        self.entries.put(key, value)
    }

    fn remove(&self, key: &str) -> std::result::Result<(), String> {
        self.wait();
        Faulty::check(&self.no_remove)?;
        self.entries.remove(key)
    }
}

/// Read `key` once the requests given up on before this read are over: while they run, the store
/// does not answer.
fn read_settled(store: &dyn SecretStore, key: &str) -> std::result::Result<Option<String>, String> {
    let patient = std::time::Instant::now();
    loop {
        match store.get(key) {
            Err(e) if e.contains("did not answer") => assert!(patient.elapsed() < Duration::from_secs(30), "{e}"),
            done => break done,
        }
    }
}

/// A write the caller gave up on, which the keyring carries out late and cannot then undo, leaves its
/// entry unknown: reads of it fail until a write of it goes through. Other entries are not affected.
#[test]
fn a_given_up_write_that_cannot_be_undone_needs_recovery() {
    for (before, no_remove) in [(None, true), (Some("1//before"), false), (Some("1//before"), true)] {
        let (go, wait) = std::sync::mpsc::channel();
        // The late write is the first one; the restoration after it is refused.
        let late = Late::new(wait, 1);
        late.no_remove.store(no_remove, Ordering::Relaxed);
        if let Some(before) = before {
            late.entries.put("account", before).unwrap();
        }
        let impatient = secrets::queued::Queued::new(late.clone(), Duration::from_millis(50));
        assert!(impatient.put("account", "1//late").is_err());
        assert!(impatient.get("account").is_err(), "still busy with the write");
        drop(go);
        let e = read_settled(&impatient, "account").unwrap_err();
        assert!(e.contains("could not be restored"), "{e}");
        assert_eq!(read_settled(&impatient, "other"), Ok(None));
        // Writes are accepted again: a write of the entry is what makes it known again.
        late.allowed.store(usize::MAX, Ordering::Relaxed);
        impatient.put("account", "1//new").unwrap();
        assert_eq!(read_settled(&impatient, "account"), Ok(Some("1//new".into())));
    }
}

/// A removal the caller gave up on, which the keyring carries out late and whose restoration is then
/// refused, leaves its entry unknown too. With nothing to restore, nothing is unknown.
#[test]
fn a_given_up_removal_that_cannot_be_restored_needs_recovery() {
    for before in [None, Some("1//before")] {
        let (go, wait) = std::sync::mpsc::channel();
        // No write is allowed, so the restoration is refused.
        let late = Late::new(wait, 0);
        if let Some(before) = before {
            late.entries.put("account", before).unwrap();
        }
        let impatient = secrets::queued::Queued::new(late.clone(), Duration::from_millis(50));
        assert!(impatient.remove("account").is_err());
        assert!(impatient.get("account").is_err(), "still busy with the removal");
        drop(go);
        match before {
            None => assert_eq!(read_settled(&impatient, "account"), Ok(None)),
            Some(_) => {
                let e = read_settled(&impatient, "account").unwrap_err();
                assert!(e.contains("could not be restored"), "{e}");
            }
        }
        // A removal of the entry goes through and makes it known again.
        impatient.remove("account").unwrap();
        assert_eq!(read_settled(&impatient, "account"), Ok(None));
    }
}

/// A client change whose account cannot be forgotten, and whose change back is refused too, leaves
/// the stored client and account apart: credential use is refused until a sign-out goes through.
#[test]
fn a_client_change_that_cannot_be_undone_needs_recovery() {
    let (mut s, dir) = session("client-undo");
    let (go, wait) = std::sync::mpsc::channel();
    drop(go);
    let store = Late::new(wait, usize::MAX);
    s.publish.set_secrets(store.clone());
    let (first, second) = (dir.join("first.json"), dir.join("second.json"));
    std::fs::write(&first, desktop_client_file()).unwrap();
    std::fs::write(&second, desktop_client_file().replace(CLIENT_ID, "456-other.apps.googleusercontent.com")).unwrap();
    s.execute("publish.youtube.setClient", json!({"path": first})).unwrap();
    store_account(&s, "1//stored");

    // The change writes the new client; forgetting the account is refused, and so is writing back.
    store.writes.store(0, Ordering::Relaxed);
    store.allowed.store(1, Ordering::Relaxed);
    store.no_remove.store(true, Ordering::Relaxed);
    let e = s.execute("publish.youtube.setClient", json!({"path": second.clone()})).unwrap_err().to_string();
    assert!(e.contains("need recovery"), "{e}");
    for (cmd, p) in
        [("publish.youtube.check", json!({"title": "Trip"})), ("publish.youtube.signIn", json!({})), ("publish.youtube.setClient", json!({"path": second}))]
    {
        let e = s.execute(cmd, p).unwrap_err().to_string();
        assert!(e.contains("need recovery"), "{cmd}: {e}");
    }
    let st = s.execute("publish.youtube.status", json!({})).unwrap();
    assert!(st["error"].as_str().is_some_and(|e| e.contains("need recovery")), "{st}");
    assert_eq!(st["signedIn"], false, "{st}");

    // A sign-out the store refuses keeps the recovery; one that goes through ends it.
    let e = s.execute("publish.youtube.signOut", json!({})).unwrap_err().to_string();
    assert!(e.contains("still signed in"), "{e}");
    store.no_remove.store(false, Ordering::Relaxed);
    s.execute("publish.youtube.signOut", json!({})).unwrap();
    let st = s.execute("publish.youtube.status", json!({})).unwrap();
    assert_eq!(st["error"], Value::Null, "{st}");
}

#[test]
fn uploads_need_an_account_and_valid_details() {
    let fake = Fake::start();
    let (mut s, dir) = session("checks");
    s.publish.client = Some(fake.client());
    let (path, _) = video(&dir, 1000);
    let e = s.execute("publish.youtube.upload", json!({"path": path, "title": "Trip"})).unwrap_err().to_string();
    assert!(e.contains("sign in to YouTube first"), "{e}");
    for (p, expected) in [
        (json!({"path": path, "title": ""}), "title is empty"),
        (json!({"path": path, "title": "a <b>"}), "can't contain"),
        (json!({"path": path, "title": "Trip", "privacy": "secret"}), "unknown variant"),
        (json!({"path": path, "title": "Trip", "privacy": "public"}), "confirmPublic"),
        (json!({"path": path, "title": "Trip", "privacy": "public", "confirmPublic": false}), "confirmPublic"),
        (json!({"path": dir.join("none.mp4"), "title": "Trip"}), "can't read"),
        (json!({"title": "Trip"}), "need `path`"),
    ] {
        let e = s.execute("publish.youtube.upload", p).unwrap_err().to_string();
        assert!(e.contains(expected), "{e}");
    }
    assert!(s.jobs.is_empty());
}

#[test]
fn an_upload_refreshes_the_token_once_and_sends_the_whole_file() {
    let fake = Fake::start();
    let (mut s, dir) = signed_in("upload", &fake);
    assert_eq!(s.execute("publish.youtube.status", json!({})).unwrap()["signedIn"], true);
    let (path, data) = video(&dir, 600_000);
    let r = s.execute("publish.youtube.upload", json!({"path": path, "title": "Trip to Crete", "privacy": "unlisted", "wait": true})).unwrap();
    let j = finished(&s, r["job"].as_u64().unwrap());
    assert_eq!(j["result"]["path"], "https://www.youtube.com/watch?v=engineVid_1", "{j}");
    assert_eq!(j["status"], "Uploaded to YouTube: https://www.youtube.com/watch?v=engineVid_1");
    assert_eq!(j["label"], "Uploading “Trip to Crete” to YouTube");
    assert_eq!(j["progress"], 1.0);
    fake.g(|g| {
        assert_eq!(g.received, data);
        assert_eq!((g.title.as_str(), g.privacy.as_str()), ("Trip to Crete", "unlisted"));
        assert_eq!(g.refreshes, 1);
    });

    // The access token is reused while it is fresh.
    let r = s.execute("publish.youtube.upload", json!({"path": path, "title": "Again", "wait": true})).unwrap();
    assert!(finished(&s, r["job"].as_u64().unwrap())["result"]["path"].is_string());
    fake.g(|g| {
        assert_eq!(g.refreshes, 1);
        assert_eq!(g.privacy, "private", "private unless asked otherwise");
    });
    assert!(!s.jobs.iter().any(|j| j.to_json().to_string().contains("ya29")), "no token in any job");
}

/// An export job the test finishes by hand.
fn export_job(s: &mut Session) -> crate::Job {
    let export = new_job(s, "Export film".into());
    s.jobs.push(export.clone());
    export
}

fn end_export(export: &crate::Job, result: std::result::Result<filmcraft_export::Report, String>) {
    *export.result.lock().unwrap() = Some(result);
    export.progress.finished.store(true, Ordering::Relaxed);
}

#[test]
fn an_upload_after_an_export_waits_for_the_file() {
    let fake = Fake::start();
    let (mut s, dir) = signed_in("after-export", &fake);
    let export = export_job(&mut s);
    let planned = dir.join("film.mp4").to_string_lossy().into_owned();
    assert!(!Path::new(&planned).exists(), "the export hasn't written it yet");
    let r = s.execute("publish.youtube.upload", json!({"path": planned, "title": "Trip", "afterJob": export.id})).unwrap();
    let id = r["job"].as_u64().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(job(&s, id)["status"], WAITING_FOR_EXPORT);
    fake.g(|g| assert_eq!(g.refreshes, 0, "nothing goes to Google before the file exists"));

    let (path, data) = video(&dir, 300_000);
    let report = filmcraft_export::Report { path, frames: 24, seconds: 1.0, bytes: data.len() as u64, render_fps: 24.0, ..Default::default() };
    end_export(&export, Ok(report));
    let j = finished(&s, id);
    assert_eq!(j["result"]["path"], "https://www.youtube.com/watch?v=engineVid_1", "{j}");
    assert_eq!(j["progress"], 1.0);
    fake.g(|g| assert_eq!(g.received, data));
}

/// The export marks itself finished a moment before it stores its report (as
/// `filmcraft_export::export` does): the upload waits for the report instead of reading nothing.
#[test]
fn an_upload_waits_for_the_report_of_a_finished_export() {
    let fake = Fake::start();
    let (mut s, dir) = signed_in("report-late", &fake);
    let export = export_job(&mut s);
    let (path, data) = video(&dir, 300_000);
    let r = s.execute("publish.youtube.upload", json!({"path": path, "title": "Trip", "afterJob": export.id})).unwrap();
    export.progress.finished.store(true, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(400));
    let report = filmcraft_export::Report { path, frames: 24, seconds: 1.0, bytes: data.len() as u64, render_fps: 24.0, ..Default::default() };
    *export.result.lock().unwrap() = Some(Ok(report));
    let j = finished(&s, r["job"].as_u64().unwrap());
    assert_eq!(j["result"]["path"], "https://www.youtube.com/watch?v=engineVid_1", "{j}");
    fake.g(|g| assert_eq!(g.received, data));
}

/// `publish.youtube.check` refuses what `upload` would refuse, without a file or a job.
#[test]
fn check_applies_the_upload_rules_without_uploading() {
    let fake = Fake::start();
    let (mut s, _) = signed_in("check", &fake);
    assert_eq!(s.execute("publish.youtube.check", json!({"title": "Trip", "description": "Crete", "tags": ["sea"]})).unwrap()["ok"], true);
    for bad in [
        json!({"title": "Trip", "description": "1 > 0"}),
        json!({"title": "x".repeat(101)}),
        json!({"title": "Trip", "description": "x".repeat(5001)}),
        json!({"title": "Trip", "tags": ["x".repeat(501)]}),
        json!({"title": "  "}),
        json!({"title": "Trip", "privacy": "public"}),
    ] {
        assert!(s.execute("publish.youtube.check", bad.clone()).is_err(), "{bad}");
    }
    // public only when the caller confirms it (the Export page does when Public is picked)
    assert_eq!(s.execute("publish.youtube.check", json!({"title": "Trip", "privacy": "public", "confirmPublic": true})).unwrap()["ok"], true);
    assert!(s.jobs.is_empty());
    s.execute("publish.youtube.signOut", json!({})).unwrap();
    let e = s.execute("publish.youtube.check", json!({"title": "Trip"})).unwrap_err();
    assert!(e.to_string().contains("sign in to YouTube first"), "{e}");
    fake.g(|g| assert_eq!(g.refreshes, 0, "nothing goes to Google"));
}

#[test]
fn a_failed_or_unknown_export_uploads_nothing() {
    let fake = Fake::start();
    let (mut s, dir) = signed_in("export-failed", &fake);
    let planned = dir.join("film.mp4").to_string_lossy().into_owned();

    let export = export_job(&mut s);
    let r = s.execute("publish.youtube.upload", json!({"path": planned, "title": "Trip", "afterJob": export.id})).unwrap();
    end_export(&export, Err("cancelled".into()));
    let j = finished(&s, r["job"].as_u64().unwrap());
    assert_eq!(j["result"]["error"], "the export was cancelled, so nothing was uploaded", "{j}");

    let export = export_job(&mut s);
    let r = s.execute("publish.youtube.upload", json!({"path": planned, "title": "Trip", "afterJob": export.id})).unwrap();
    end_export(&export, Err("disk full".into()));
    let j = finished(&s, r["job"].as_u64().unwrap());
    assert_eq!(j["result"]["error"], "the export failed (disk full), so nothing was uploaded", "{j}");

    // Cancelling the upload while it waits leaves the export alone.
    let export = export_job(&mut s);
    let r = s.execute("publish.youtube.upload", json!({"path": planned, "title": "Trip", "afterJob": export.id})).unwrap();
    let id = r["job"].as_u64().unwrap();
    s.execute("jobs.cancel", json!({"job": id})).unwrap();
    assert_eq!(finished(&s, id)["result"]["error"], "stopped");
    assert!(!export.progress.cancel.load(Ordering::Relaxed));

    let e = s.execute("publish.youtube.upload", json!({"path": planned, "title": "Trip", "afterJob": 999})).unwrap_err();
    assert!(e.to_string().contains("no job 999"), "{e}");
    fake.g(|g| {
        assert_eq!(g.refreshes, 0);
        assert!(g.received.is_empty());
    });
}

#[test]
fn a_refused_access_token_is_refreshed_and_the_upload_goes_on() {
    let fake = Fake::start();
    fake.g(|g| g.reject_token = Some("ya29.cached".into()));
    let (mut s, dir) = signed_in("refused", &fake);
    // a token from earlier in the session, which Google has stopped taking
    let until = web_time::Instant::now() + Duration::from_secs(600);
    *s.publish.access.lock().unwrap() =
        Some(Access { token: "ya29.cached".into(), account: Account { client_id: CLIENT_ID.into(), refresh_token: "1//stored".into() }, until });
    let (path, data) = video(&dir, 1000);
    let r = s.execute("publish.youtube.upload", json!({"path": path, "title": "Trip", "wait": true})).unwrap();
    let j = finished(&s, r["job"].as_u64().unwrap());
    assert!(j["result"]["path"].is_string(), "{j}");
    fake.g(|g| {
        assert_eq!(g.refreshes, 1);
        assert_eq!(g.received, data);
    });
}

/// An upload that outlives its access token refreshes again during the chunks, however many
/// times it already refreshed.
#[test]
fn a_long_upload_refreshes_the_token_again() {
    let fake = Fake::start();
    fake.g(|g| {
        g.reject_token = Some("ya29.n1".into());
        g.reject_chunk_token = Some("ya29.n2".into());
    });
    let (mut s, dir) = signed_in("long", &fake);
    s.publish.fresh_token = Some(Duration::ZERO);
    let (path, data) = video(&dir, 1000);
    let r = s.execute("publish.youtube.upload", json!({"path": path, "title": "Trip", "wait": true})).unwrap();
    let j = finished(&s, r["job"].as_u64().unwrap());
    assert_eq!(j["result"]["path"], "https://www.youtube.com/watch?v=engineVid_1", "{j}");
    fake.g(|g| {
        assert_eq!(g.refreshes, 3, "the start and a chunk each got a new token");
        assert_eq!(g.received, data);
    });
}

/// A 401 for a token fetched moments ago is about the account, not the token: no refresh loop,
/// and the refresh token (which Google just accepted) is kept.
#[test]
fn a_refusal_of_a_fresh_token_keeps_the_account() {
    let fake = Fake::start();
    fake.g(|g| g.reject_always = true);
    let (mut s, dir) = signed_in("fresh-refused", &fake);
    let (path, _) = video(&dir, 1000);
    let r = s.execute("publish.youtube.upload", json!({"path": path, "title": "Trip", "wait": true})).unwrap();
    let j = finished(&s, r["job"].as_u64().unwrap());
    assert_eq!(j["result"]["error"], "the account needs to sign in again", "{j}");
    fake.g(|g| assert_eq!(g.refreshes, 1));
    assert_eq!(s.execute("publish.youtube.status", json!({})).unwrap()["signedIn"], true);
    assert!(stored_account(&s).is_some());
}

#[test]
fn a_revoked_account_is_forgotten() {
    let fake = Fake::start();
    fake.g(|g| g.revoked = true);
    let (mut s, dir) = signed_in("revoked", &fake);
    let (path, _) = video(&dir, 1000);
    let r = s.execute("publish.youtube.upload", json!({"path": path, "title": "Trip", "wait": true})).unwrap();
    let j = finished(&s, r["job"].as_u64().unwrap());
    assert_eq!(j["result"]["error"], "the account needs to sign in again", "{j}");
    assert_eq!(s.execute("publish.youtube.status", json!({})).unwrap()["signedIn"], false);
    assert!(stored_account(&s).is_none());
}

/// Google's side of a sign-in: the browser comes back to the app with `code`.
fn browser_returns(url: &str, code: &str) -> std::thread::JoinHandle<String> {
    let query = url.split_once('?').unwrap().1.to_string();
    let (redirect, state, code) = (param(&query, "redirect_uri"), param(&query, "state"), code.to_string());
    std::thread::spawn(move || {
        let addr = redirect.trim_start_matches("http://").to_string();
        let mut stream = TcpStream::connect(&addr).unwrap();
        write!(stream, "GET /?state={state}&code={code}&scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fyoutube.upload HTTP/1.1\r\nHost: {addr}\r\n\r\n")
            .unwrap();
        let mut page = String::new();
        stream.read_to_string(&mut page).unwrap();
        page
    })
}

#[test]
fn sign_in_opens_the_browser_and_keeps_the_account() {
    let fake = Fake::start();
    let (mut s, dir) = session("sign-in");
    s.publish.client = Some(fake.client());
    let r = s.execute("publish.youtube.signIn", json!({})).unwrap();
    let url = r["url"].as_str().unwrap().to_string();
    assert!(url.starts_with("https://accounts.google.com/o/oauth2/auth?"), "{url}");
    assert!(s.drain_events().iter().any(|e| matches!(e, crate::Event::OpenUrl(u) if *u == url)), "the UI is asked to open it");
    let id = r["job"].as_u64().unwrap();
    assert_eq!(job(&s, id)["status"], "Waiting for the browser");

    fake.g(|g| g.challenge = param(url.split_once('?').unwrap().1, "code_challenge"));
    let page = browser_returns(&url, "4%2Fgood").join().unwrap();
    assert!(page.contains("FilmCraft is signed in"), "{page}");
    let j = finished(&s, id);
    assert_eq!(j["status"], "Signed in to YouTube", "{j}");
    assert_eq!(s.execute("publish.youtube.status", json!({})).unwrap()["signedIn"], true);
    let account = stored_account(&s).unwrap();
    assert!(account.contains("1//fresh") && account.contains(CLIENT_ID));
    assert!(!file_contents(&dir).contains("1//fresh"), "no file holds the token");

    // The sign-in's access token is used at once: no refresh.
    let (path, _) = video(&dir, 1000);
    s.publish.upload_url = Some(format!("{}/upload/youtube/v3/videos", fake.base));
    let r = s.execute("publish.youtube.upload", json!({"path": path, "title": "Trip", "wait": true})).unwrap();
    assert!(finished(&s, r["job"].as_u64().unwrap())["result"]["path"].is_string());
    fake.g(|g| assert_eq!((g.exchanges, g.refreshes), (1, 0)));

    assert_eq!(s.execute("publish.youtube.signOut", json!({})).unwrap()["signedIn"], false);
    assert!(stored_account(&s).is_none());
    assert!(s.execute("publish.youtube.upload", json!({"path": path, "title": "Trip"})).is_err());
}

#[test]
fn a_sign_in_can_be_cancelled() {
    let fake = Fake::start();
    let (mut s, _) = session("cancel");
    s.publish.client = Some(fake.client());
    let id = s.execute("publish.youtube.signIn", json!({})).unwrap()["job"].as_u64().unwrap();
    s.execute("jobs.cancel", json!({"job": id})).unwrap();
    assert_eq!(finished(&s, id)["result"]["error"], "stopped");
    assert_eq!(s.execute("publish.youtube.status", json!({})).unwrap()["signedIn"], false);
}

#[test]
fn a_sign_in_the_token_server_refuses_keeps_no_account() {
    let fake = Fake::start();
    let (mut s, _) = session("denied");
    s.publish.client = Some(fake.client());
    let r = s.execute("publish.youtube.signIn", json!({})).unwrap();
    fake.g(|g| g.challenge = "something else".into());
    browser_returns(r["url"].as_str().unwrap(), "4%2Fgood").join().unwrap();
    let j = finished(&s, r["job"].as_u64().unwrap());
    assert_eq!(j["result"]["error"], "the account needs to sign in again", "the token server refused the verifier: {j}");
    assert_eq!(s.execute("publish.youtube.status", json!({})).unwrap()["signedIn"], false);
}

/// Another account signs in while jobs of the first one are still going.
const OTHER_TOKEN: &str = "1//other";

fn store_account(s: &Session, refresh_token: &str) {
    vault(s).unwrap().save_account(&Account { client_id: CLIENT_ID.into(), refresh_token: refresh_token.into() }).unwrap();
}

fn stored_account(s: &Session) -> Option<String> {
    let vault = vault(s).unwrap();
    vault.store.get(&vault.account_key()).unwrap()
}

/// An upload that waits for `export`, started for the account signed in now.
fn waiting_upload(s: &mut Session, dir: &Path) -> (crate::Job, u64, String) {
    let (path, _) = video(dir, 1000);
    let export = export_job(s);
    let r = s.execute("publish.youtube.upload", json!({"path": path, "title": "Trip", "afterJob": export.id})).unwrap();
    (export, r["job"].as_u64().unwrap(), path)
}

fn export_done(export: &crate::Job, path: &str) {
    end_export(export, Ok(filmcraft_export::Report { path: path.into(), ..Default::default() }));
}

#[test]
fn a_revoked_account_does_not_take_the_next_one_with_it() {
    let fake = Fake::start();
    fake.g(|g| g.revoked_token = Some("1//stored".into()));
    let (mut s, dir) = signed_in("revoked-old", &fake);
    let (export, id, path) = waiting_upload(&mut s, &dir);
    s.execute("publish.youtube.signOut", json!({})).unwrap();
    store_account(&s, OTHER_TOKEN);

    export_done(&export, &path);
    assert_eq!(finished(&s, id)["result"]["error"], "the account needs to sign in again");
    assert!(stored_account(&s).is_some_and(|a| a.contains(OTHER_TOKEN)), "the account signed in since is kept");
    let r = s.execute("publish.youtube.upload", json!({"path": path, "title": "Mine", "wait": true})).unwrap();
    assert!(finished(&s, r["job"].as_u64().unwrap())["result"]["path"].is_string());
    fake.g(|g| assert_eq!(g.refreshed_with, ["1//stored", OTHER_TOKEN]));
}

#[test]
fn uploads_keep_to_the_account_they_were_started_for() {
    let fake = Fake::start();
    let (mut s, dir) = signed_in("two-accounts", &fake);
    let (export, first, path) = waiting_upload(&mut s, &dir);
    s.execute("publish.youtube.signOut", json!({})).unwrap();
    store_account(&s, OTHER_TOKEN);
    let upload = |s: &mut Session| {
        let r = s.execute("publish.youtube.upload", json!({"path": path, "title": "Other", "wait": true})).unwrap();
        assert!(finished(s, r["job"].as_u64().unwrap())["result"]["path"].is_string());
    };
    // The second account's access token is in memory when the first account's upload begins.
    upload(&mut s);
    export_done(&export, &path);
    assert!(finished(&s, first)["result"]["path"].is_string());
    // And the first account's token doesn't replace it.
    upload(&mut s);
    fake.g(|g| {
        assert_eq!(g.refreshed_with, [OTHER_TOKEN, "1//stored"]);
        assert_eq!(g.started_with, ["ya29.n1", "ya29.n2", "ya29.n1"]);
    });
}

#[test]
fn an_upload_of_a_signed_out_account_does_not_sign_it_in_again() {
    // The upload itself goes on: `jobs.cancel` stops an upload, signing out doesn't.
    let fake = Fake::start();
    let (mut s, dir) = signed_in("signed-out", &fake);
    let (export, id, path) = waiting_upload(&mut s, &dir);
    s.execute("publish.youtube.signOut", json!({})).unwrap();
    export_done(&export, &path);
    assert!(finished(&s, id)["result"]["path"].is_string());
    assert_eq!(s.execute("publish.youtube.status", json!({})).unwrap()["signedIn"], false);
    assert!(stored_account(&s).is_none());
    assert!(s.publish.access.lock().unwrap().is_none(), "no token of a signed-out account stays in memory");
}

/// Start a sign-in, bring the browser back, and run `meanwhile` while Google is still answering the
/// code exchange (the fake answers nothing while its state is locked). Returns the job's end.
fn sign_in_while(s: &mut Session, fake: &Fake, meanwhile: impl FnOnce(&mut Session)) -> Value {
    let r = s.execute("publish.youtube.signIn", json!({})).unwrap();
    let url = r["url"].as_str().unwrap().to_string();
    let mut google = fake.google.lock().unwrap();
    google.challenge = param(url.split_once('?').unwrap().1, "code_challenge");
    browser_returns(&url, "4%2Fgood").join().unwrap();
    meanwhile(s);
    drop(google);
    finished(s, r["job"].as_u64().unwrap())
}

#[test]
fn signing_out_ends_a_sign_in_that_is_under_way() {
    let fake = Fake::start();
    let (mut s, _) = session("out-during-in");
    s.publish.client = Some(fake.client());
    let j = sign_in_while(&mut s, &fake, |s| {
        s.execute("publish.youtube.signOut", json!({})).unwrap();
    });
    assert_eq!(j["result"]["error"], "stopped", "{j}");
    assert!(stored_account(&s).is_none());
    assert!(s.publish.access.lock().unwrap().is_none());
}

#[test]
fn another_client_ends_a_sign_in_that_is_under_way() {
    let fake = Fake::start();
    let (mut s, dir) = session("client-during-in");
    s.publish.client = Some(fake.client());
    let file = dir.join("client.json");
    std::fs::write(&file, desktop_client_file().replace(CLIENT_ID, "456-other.apps.googleusercontent.com")).unwrap();
    let j = sign_in_while(&mut s, &fake, |s| {
        let r = s.execute("publish.youtube.setClient", json!({"path": file})).unwrap();
        assert_ne!(r["clientId"], CLIENT_ID);
    });
    assert_eq!(j["result"]["error"], "stopped", "{j}");
    assert!(stored_account(&s).is_none());
}

#[test]
fn a_newer_sign_in_replaces_the_one_under_way() {
    let fake = Fake::start();
    let (mut s, _) = session("in-during-in");
    s.publish.client = Some(fake.client());
    let mut second = Value::Null;
    let j = sign_in_while(&mut s, &fake, |s| second = s.execute("publish.youtube.signIn", json!({})).unwrap());
    assert_eq!(j["result"]["error"], "stopped", "{j}");
    assert!(stored_account(&s).is_none(), "the replaced sign-in kept no account");

    let url = second["url"].as_str().unwrap();
    fake.g(|g| g.challenge = param(url.split_once('?').unwrap().1, "code_challenge"));
    browser_returns(url, "4%2Fgood").join().unwrap();
    assert_eq!(finished(&s, second["job"].as_u64().unwrap())["status"], "Signed in to YouTube");
    assert!(stored_account(&s).is_some());
}

#[test]
fn file_types_are_named_for_youtube() {
    assert_eq!(content_type("a/b/Film.MP4"), "video/mp4");
    assert_eq!(content_type("x.mov"), "video/quicktime");
    assert_eq!(content_type("x.webm"), "video/webm");
    assert_eq!(content_type("x.mxf"), "application/octet-stream");
    assert_eq!(content_type("noext"), "application/octet-stream");
}
