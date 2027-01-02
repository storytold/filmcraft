//! End-to-end tests of the CLI binary (headless backend).

use std::io::{BufRead, Write};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

fn cli(args: &[&str]) -> Output {
    crate::filmcraft_command().args(args).output().expect("spawn filmcraft-cli")
}

fn json_out(o: &Output) -> Value {
    assert!(o.status.success(), "failed: {}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).expect("JSON on stdout")
}

#[test]
fn help_and_usage_errors() {
    let h = cli(&["help"]);
    assert!(h.status.success());
    assert!(String::from_utf8_lossy(&h.stdout).contains("exec <id>"));
    assert_eq!(cli(&[]).status.code(), Some(2));
    assert_eq!(cli(&["frobnicate"]).status.code(), Some(2));
    assert_eq!(cli(&["exec", "file.newBin", "notkv"]).status.code(), Some(2));
    // Invalid --bridge is a usage error (exit 2) for both exec and mcp (#921).
    assert_eq!(cli(&["--bridge", "0.0.0.0:9886", "exec", "inspect.project"]).status.code(), Some(2));
    assert_eq!(cli(&["mcp", "--bridge", "0.0.0.0:9886"]).status.code(), Some(2));
}

/// `mcp`'s window options: `--when-closed` takes one of the three choices and only means something
/// for a session that may use the window; `mcp --bridge` still works for one release and says it
/// is going away.
#[test]
fn mcp_window_options() {
    assert_eq!(cli(&["mcp", "--when-closed", "later"]).status.code(), Some(2));
    assert_eq!(cli(&["mcp", "--headless", "--when-closed", "launch"]).status.code(), Some(2));
    assert_eq!(cli(&["mcp", "--bridge", "127.0.0.1:1", "--headless"]).status.code(), Some(2));
    let o = crate::filmcraft_command().args(["mcp", "--bridge", "127.0.0.1:1"]).stdin(Stdio::null()).output().expect("spawn filmcraft-cli");
    assert!(String::from_utf8_lossy(&o.stderr).contains("deprecated"), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn version_after_global_options() {
    let want = format!("filmcraft-cli {}\n", env!("CARGO_PKG_VERSION"));
    for args in [&["--version"][..], &["-V"], &["version"], &["--demo", "--version"], &["--compact", "-V"], &["--demo", "version"]] {
        let o = cli(args);
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(String::from_utf8_lossy(&o.stdout), want, "{args:?}");
    }
}

#[test]
fn long_help_matches_help_command() {
    let reference = cli(&["help"]);
    assert!(reference.status.success());
    let long_help = cli(&["--help"]);
    assert!(long_help.status.success(), "--help failed: {}", String::from_utf8_lossy(&long_help.stderr));
    assert_eq!(long_help.stdout, reference.stdout);
    assert!(long_help.stderr.is_empty());
    let short_help = cli(&["-h"]);
    assert!(short_help.status.success());
    assert_eq!(short_help.stdout, reference.stdout);
    let sub_help = cli(&["export", "--help"]);
    assert!(sub_help.status.success(), "export --help failed: {}", String::from_utf8_lossy(&sub_help.stderr));
    assert_eq!(sub_help.stdout, reference.stdout);
}

#[test]
fn probe_reports_mpeg_transport_and_program_streams() {
    let Some(ffmpeg) = ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg", "/usr/bin/ffmpeg"].into_iter().find(|p| std::path::Path::new(p).exists()) else {
        eprintln!("SKIPPED (probe_reports_mpeg_transport_and_program_streams): ffmpeg not found");
        return;
    };
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/cli-tests").join(format!("mpeg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, fmt, extra) in [("a.ts", "mpegts", &["-mpegts_m2ts_mode", "0"][..]), ("b.vob", "vob", &[][..])] {
        let out = dir.join(name);
        let st = Command::new(ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=25", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
            .args(["-t", "0.5", "-c:v", "mpeg2video", "-c:a", "mp2", "-ac", "2", "-f", fmt])
            .args(extra)
            .arg(&out)
            .status()
            .unwrap();
        assert!(st.success());
        let v = json_out(&cli(&["probe", out.to_str().unwrap()]));
        assert!(v["video"]["codec"].as_str().unwrap().starts_with("MPEG-2 Video"), "{v}");
        assert_eq!(v["audio_streams"][0]["codec"], "MPEG Audio");
        let streams = v["mpeg"]["streams"].as_array().unwrap();
        assert_eq!(streams.len(), 2, "{v}");
        assert_eq!(streams[0]["codec"], "MPEG-2 Video");
        assert!(streams[0]["pictures"]["I"].as_u64().unwrap() >= 1);
        assert_eq!(v["mpeg"]["format"], if fmt == "mpegts" { "MPEG-2 TS" } else { "MPEG-2 PS" });
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn exec_inspect_and_describe() {
    let seq = json_out(&cli(&["--demo", "inspect", "sequence", "--compact"]));
    assert!(seq["tracks"].is_array() || seq.is_object(), "{seq}");
    let d = json_out(&cli(&["describe", "timeline.razor"]));
    assert_eq!(d["id"], "timeline.razor");
    assert!(d["params"].is_string());
    let list = json_out(&cli(&["commands", "razor", "--json"]));
    assert!(list.as_array().unwrap().iter().any(|c| c["id"] == "timeline.razor"));
    // An unknown command fails with exit status 1.
    let bad = cli(&["--demo", "exec", "no.such.command"]);
    assert_eq!(bad.status.code(), Some(1));
}

/// A new folder only this user can enter, never one that already existed in the shared temp dir.
fn private_dir(prefix: &str) -> std::path::PathBuf {
    let mut b = tempfile::Builder::new();
    b.prefix(prefix);
    // tempfile creates with 0777 before the umask, so ask for owner-only
    #[cfg(unix)]
    b.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    b.tempdir().unwrap().keep()
}

/// A project in a new folder of its own.
fn lock_test_project(tag: &str) -> (std::path::PathBuf, String) {
    let dir = private_dir(&format!("fc-cli-lock-{tag}"));
    let proj = dir.join("p.fcproj").to_str().unwrap().to_string();
    json_out(&cli(&["--demo", "--save-as", &proj, "exec", "file.newBin", "name=start"]));
    (dir, proj)
}

/// The lock of the project file `name`, held by this process.
fn hold_lock(dir: &std::path::Path, name: &str) -> std::fs::File {
    let lock = std::fs::File::options().create(true).truncate(false).read(true).write(true).open(dir.join(format!(".{name}.lock"))).unwrap();
    lock.lock().unwrap();
    lock
}

/// Start a run that has to wait for a lock this process holds; returns once it says it is waiting.
fn start_waiting_run(args: &[&str]) -> std::process::Child {
    use std::io::BufRead;
    let mut child = crate::filmcraft_command().args(args).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(child.stderr.take().unwrap()).read_line(&mut line).unwrap();
    assert!(line.contains("waiting for another run saving"), "{args:?}: {line}");
    assert!(child.try_wait().unwrap().is_none(), "{args:?} did not wait");
    child
}

#[test]
fn parallel_saves_keep_every_edit() {
    let (dir, proj) = lock_test_project("parallel");
    let names = |writer: usize| (0..300).map(move |i| format!("edit-{writer}-{i}"));
    let mut writers: Vec<_> = (0..4)
        .map(|_| {
            crate::filmcraft_command()
                .args(["--project", &proj, "--save", "run", "-"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    // Each writer reads its whole script before it opens the project, so closing the stdins together
    // starts all the edits at once, and long scripts keep each read-to-save span over the others.
    for (n, writer) in writers.iter_mut().enumerate() {
        let script: String = names(n).map(|name| format!("{}\n", json!({"id": "file.newBin", "params": {"name": name}}))).collect();
        writer.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
    }
    for mut writer in writers {
        assert!(writer.wait().unwrap().success());
    }
    let tree = json_out(&cli(&["--project", &proj, "inspect", "project"])).to_string();
    let lost: Vec<String> = (0..4).flat_map(names).filter(|name| !tree.contains(&format!("\"{name}\""))).collect();
    assert!(lost.is_empty(), "lost {} edits: {lost:?}", lost.len());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_save_in_place_waits_for_the_lock_then_edits_the_latest_project() {
    let (dir, proj) = lock_test_project("wait");
    for save in [&["--save"][..], &["--save-as", proj.as_str()]] {
        let held = hold_lock(&dir, "p.fcproj");
        let before = std::fs::read(&proj).unwrap();
        let name = format!("name=waited-{}", save.len());
        let args = [&["--project", proj.as_str()][..], save, &["exec", "file.newBin", &name]].concat();
        let mut child = start_waiting_run(&args);
        assert_eq!(std::fs::read(&proj).unwrap(), before, "{save:?} wrote while another run held the lock");
        // an edit made meanwhile by the holder must survive: the waiter reads only after the lock is free
        json_out(&cli(&["--project", &proj, "--save-as", &format!("{proj}.tmp"), "exec", "file.newBin", &format!("name=held-{}", save.len())]));
        std::fs::rename(format!("{proj}.tmp"), &proj).unwrap();
        drop(held);
        assert!(child.wait().unwrap().success(), "{save:?}");
        let tree = json_out(&cli(&["--project", &proj, "inspect", "project"])).to_string();
        for want in [format!("waited-{}", save.len()), format!("held-{}", save.len())] {
            assert!(tree.contains(&want), "{save:?} lost {want}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Runs through a symlink take the same lock before and after a save, or a run still waiting on
/// the old one could overwrite a later run's save.
#[cfg(unix)]
#[test]
fn a_symlinked_project_keeps_its_lock_after_a_save() {
    let (dir, proj) = lock_test_project("symlink");
    let link = dir.join("link.fcproj");
    std::os::unix::fs::symlink(&proj, &link).unwrap();
    for name in ["name=first", "name=second"] {
        let held = hold_lock(&dir, "p.fcproj");
        let mut child = start_waiting_run(&["--project", link.to_str().unwrap(), "--save", "exec", "file.newBin", name]);
        drop(held);
        assert!(child.wait().unwrap().success(), "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A save through a symlink edits the file the link points to, and the link stays (#4005).
#[cfg(unix)]
#[test]
fn a_save_through_a_symlink_edits_the_file_it_points_to() {
    let (dir, proj) = lock_test_project("through-link");
    let link = dir.join("link.fcproj");
    std::os::unix::fs::symlink("p.fcproj", &link).unwrap();
    let link = link.to_str().unwrap();
    json_out(&cli(&["--project", link, "--save", "exec", "file.newBin", "name=via-save"]));
    json_out(&cli(&["--project", link, "--save-as", link, "exec", "file.newBin", "name=via-save-as"]));
    assert!(std::fs::symlink_metadata(link).unwrap().file_type().is_symlink(), "the save replaced the link");
    let tree = json_out(&cli(&["--project", &proj, "inspect", "project"])).to_string();
    for name in ["via-save", "via-save-as"] {
        assert!(tree.contains(&format!("\"{name}\"")), "{proj} lost {name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn runs_that_do_not_save_in_place_ignore_the_lock() {
    let (dir, proj) = lock_test_project("ignore");
    let other = dir.join("other.fcproj").to_str().unwrap().to_string();
    let _held = hold_lock(&dir, "p.fcproj");
    let cases: [&[&str]; 3] = [
        &["--project", &proj, "inspect", "project"],
        &["--project", &proj, "exec", "file.newBin", "name=copy-only"],
        &["--project", &proj, "--save-as", &other, "exec", "file.newBin", "name=copy-only"],
    ];
    for args in cases {
        let mut child = crate::filmcraft_command().args(args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                panic!("{args:?} is waiting for a lock it doesn't need");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(status.success(), "{args:?}");
    }
    assert!(!std::fs::read_to_string(&proj).unwrap().contains("\"copy-only\""));
    assert!(std::fs::read_to_string(&other).unwrap().contains("\"copy-only\""));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A run through a symlink edits the same file as a run through the real path, or through another
/// link to it, so it waits while either holds the lock (#4151).
#[cfg(unix)]
#[test]
fn a_save_through_a_symlink_waits_for_a_save_through_the_real_path() {
    use std::os::unix::fs::symlink;
    let (dir, _) = lock_test_project("link-and-real");
    std::fs::create_dir_all(dir.join("links")).unwrap();
    // one run through a direct link and one through a chain of two links
    let direct = dir.join("links/direct.fcproj");
    symlink("../p.fcproj", &direct).unwrap();
    let (first, chained) = (dir.join("links/first.fcproj"), dir.join("chained.fcproj"));
    symlink("../p.fcproj", &first).unwrap();
    symlink(&first, &chained).unwrap();
    for (n, through) in [&direct, &chained].into_iter().enumerate() {
        // what a run through the real path holds while it edits
        let held = hold_lock(&dir, "p.fcproj");
        let name = format!("name=through-link-{n}");
        let mut child = start_waiting_run(&["--project", through.to_str().unwrap(), "--save", "exec", "file.newBin", &name]);
        drop(held);
        assert!(child.wait().unwrap().success(), "{through:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A link and its file whose names share their first 200 bytes have one lock file between them,
/// and the run through the link takes it once instead of waiting on itself.
#[cfg(unix)]
#[test]
fn a_link_sharing_a_lock_file_with_its_file_does_not_wait_on_itself() {
    let (dir, _) = lock_test_project("long-names");
    let prefix = "p".repeat(200);
    let real = dir.join(format!("{prefix}-real.fcproj"));
    json_out(&cli(&["--demo", "--save-as", real.to_str().unwrap(), "exec", "file.newBin", "name=start"]));
    let link = dir.join(format!("{prefix}-link.fcproj"));
    std::os::unix::fs::symlink(real.file_name().unwrap(), &link).unwrap();
    let mut child = crate::filmcraft_command()
        .args(["--project", link.to_str().unwrap(), "--save", "exec", "file.newBin", "name=long"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("the run is waiting on its own lock");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(status.success());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two links whose names match each other's targets in their first 200 bytes: each run takes the
/// lock of its own file only, so the two can't each hold a lock the other is waiting for (#5968).
#[cfg(unix)]
#[test]
fn runs_through_two_crossed_links_do_not_wait_on_each_other() {
    let (dir, _) = lock_test_project("crossed");
    let (a, b) = ("a".repeat(200), "b".repeat(200));
    let (target_a, target_b) = (format!("{b}-target-a.fcproj"), format!("{a}-target-b.fcproj"));
    for target in [&target_a, &target_b] {
        json_out(&cli(&["--demo", "--save-as", dir.join(target).to_str().unwrap(), "exec", "file.newBin", "name=start"]));
    }
    let (link_a, link_b) = (dir.join(format!("{a}-link-a.fcproj")), dir.join(format!("{b}-link-b.fcproj")));
    std::os::unix::fs::symlink(&target_a, &link_a).unwrap();
    std::os::unix::fs::symlink(&target_b, &link_b).unwrap();
    let held = hold_lock(&dir, &b);
    let run = |link: &std::path::Path| {
        let args = ["--project", link.to_str().unwrap(), "--save", "exec", "file.newBin", "name=crossed"];
        crate::filmcraft_command().args(args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    };
    // with a lock of its own, the run through link b waits for that lock first and gets it first
    let through_b = run(&link_b);
    std::thread::sleep(std::time::Duration::from_millis(500));
    let through_a = run(&link_a);
    std::thread::sleep(std::time::Duration::from_millis(500));
    drop(held);
    let mut runs = [through_b, through_a];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !runs.iter_mut().all(|run| run.try_wait().unwrap().is_some()) {
        if std::time::Instant::now() > deadline {
            for run in &mut runs {
                let _ = run.kill();
            }
            panic!("the two runs are waiting on each other");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    for run in &mut runs {
        assert!(run.wait().unwrap().success());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two writers through one link, the second unable to write the lock file of the file the link
/// points to (another user's). It must take turns with the first, or fail, and every edit a writer
/// reports as saved must be in the project.
#[cfg(unix)]
#[test]
fn two_writers_through_one_link_keep_every_saved_edit() {
    use std::io::{BufRead, Read};
    use std::os::unix::fs::PermissionsExt;
    let (dir, proj) = lock_test_project("mixed-access");
    let link = dir.join("team.fcproj");
    std::os::unix::fs::symlink("p.fcproj", &link).unwrap();
    let link = link.to_str().unwrap();
    // The first writer takes the lock, reads the project and starts editing. Its results fill the
    // pipe this test doesn't read yet, so it stops there with the lock held and its edits unsaved.
    let names: Vec<String> = (0..2000).map(|i| format!("first-{i}")).collect();
    let mut first = crate::filmcraft_command()
        .args(["--project", link, "--save", "run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let script: String = names.iter().map(|name| format!("{}\n", json!({"id": "file.newBin", "params": {"name": name}}))).collect();
    first.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
    let mut results = std::io::BufReader::new(first.stdout.take().unwrap());
    let mut line = String::new();
    results.read_line(&mut line).unwrap();
    assert!(line.contains("\"ok\":true"), "{line}");
    let file_lock = dir.join(".p.fcproj.lock");
    std::fs::set_permissions(&file_lock, std::fs::Permissions::from_mode(0o444)).unwrap();
    // root writes it anyway, and then the second writer is no different from the first
    let skip = std::fs::OpenOptions::new().write(true).open(&file_lock).is_ok();
    let second = (!skip).then(|| {
        crate::filmcraft_command()
            .args(["--project", link, "--save", "exec", "file.newBin", "name=second-writer"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    });
    std::thread::sleep(std::time::Duration::from_secs(1));
    let drain = std::thread::spawn(move || results.read_to_end(&mut Vec::new()));
    let mut runs: Vec<_> = std::iter::once(first).chain(second).collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while !runs.iter_mut().all(|run| run.try_wait().unwrap().is_some()) {
        if std::time::Instant::now() > deadline {
            for run in &mut runs {
                let _ = run.kill();
            }
            panic!("the writers are still running");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    drain.join().unwrap().unwrap();
    let saved: Vec<bool> = runs.iter_mut().map(|run| run.wait().unwrap().success()).collect();
    let tree = json_out(&cli(&["--project", &proj, "inspect", "project"])).to_string();
    let has = |name: &str| tree.contains(&format!("\"{name}\""));
    assert!(saved[0], "the first writer failed");
    let lost = names.iter().filter(|name| !has(name)).count();
    assert_eq!(lost, 0, "the first writer reported {} edits saved and {lost} are missing", names.len());
    if saved.get(1) == Some(&true) {
        assert!(has("second-writer"), "the second writer reported its edit saved and it is missing");
    }
    let _ = std::fs::set_permissions(&file_lock, std::fs::Permissions::from_mode(0o644));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A lock file the run can't open at all may be held by another run, so the save stops before it
/// reads the project, says so, and leaves the project as it was.
#[cfg(unix)]
#[test]
fn a_lock_file_the_run_cannot_open_stops_the_save() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, proj) = lock_test_project("unreadable-lock");
    let file_lock = dir.join(".p.fcproj.lock");
    std::fs::write(&file_lock, b"").unwrap();
    std::fs::set_permissions(&file_lock, std::fs::Permissions::from_mode(0o000)).unwrap();
    // root opens it anyway
    if std::fs::File::open(&file_lock).is_err() {
        let out = cli(&["--project", &proj, "--save", "exec", "file.newBin", "name=blocked"]);
        assert_eq!(out.status.code(), Some(1), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stderr).contains("nothing was saved"));
        let tree = json_out(&cli(&["--project", &proj, "inspect", "project"])).to_string();
        assert!(!tree.contains("\"blocked\""));
    }
    let _ = std::fs::set_permissions(&file_lock, std::fs::Permissions::from_mode(0o644));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Any failure to open the lock file stops the save, not only a permission error: here the lock's
/// path is a folder, which no user can open as a file.
#[test]
fn a_lock_path_that_is_a_folder_stops_the_save() {
    let (dir, proj) = lock_test_project("folder-lock");
    std::fs::create_dir(dir.join(".p.fcproj.lock")).unwrap();
    let out = cli(&["--project", &proj, "--save", "exec", "file.newBin", "name=unlocked"]);
    assert_eq!(out.status.code(), Some(1), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stderr).contains("nothing was saved"));
    let tree = json_out(&cli(&["--project", &proj, "inspect", "project"])).to_string();
    assert!(!tree.contains("\"unlocked\""));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_project_gets_no_lock_file_and_keeps_its_error() {
    let (dir, _) = lock_test_project("missing");
    let gone = dir.join("gone.fcproj").to_str().unwrap().to_string();
    let plain = cli(&["--project", &gone, "inspect", "project"]);
    assert_eq!(plain.status.code(), Some(1));
    let other = dir.join("other.fcproj").to_str().unwrap().to_string();
    // saving in place, saving elsewhere, or not saving: the error is the one opening gives
    for save in [&["--save"][..], &["--save-as", gone.as_str()], &["--save-as", other.as_str()], &[]] {
        let args = [&["--project", gone.as_str()][..], save, &["exec", "file.newBin", "name=copy-only"]].concat();
        let o = cli(&args);
        assert_eq!(o.status.code(), Some(1), "{save:?}");
        assert_eq!(String::from_utf8_lossy(&o.stderr), String::from_utf8_lossy(&plain.stderr), "{save:?}");
    }
    assert!(!dir.join(".gone.fcproj.lock").exists());
    assert!(!dir.join("other.fcproj").exists());
    // --project with --bridge stays a usage error.
    assert_eq!(cli(&["--bridge", "127.0.0.1:1", "--project", &gone, "--save", "exec", "file.newBin", "name=copy-only"]).status.code(), Some(2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A run that stops at a failed line skips its save, all or nothing, and says so; `--keep-going`
/// saves the lines that pass. A malformed line is caught before anything runs (#4598).
#[test]
fn a_run_that_stops_saves_nothing_and_says_so() {
    let (dir, proj) = lock_test_project("run-stops");
    let run = |args: &[&str], script: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_filmcraft-cli"))
            .args(["--project", &proj])
            .args(args)
            .args(["run", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let saved = |name: &str| std::fs::read_to_string(&proj).unwrap().contains(&format!("\"{name}\""));
    let fails = "{\"id\":\"no.such.command\"}\n";
    let bin = |name: &str| format!("{{\"id\":\"file.newBin\",\"params\":{{\"name\":\"{name}\"}}}}\n");

    let (code, stdout, stderr) = run(&["--save"], &(bin("stopped") + fails));
    assert_eq!(code, Some(1));
    assert!(stdout.contains("\"ok\":true"), "{stdout}");
    assert!(stderr.contains("line 2 failed, so the run stopped before saving to"), "{stderr}");
    assert!(!saved("stopped"));

    let other = dir.join("other.fcproj").to_str().unwrap().to_string();
    let (code, _, stderr) = run(&["--save-as", &other], &(bin("stopped-as") + fails));
    assert_eq!(code, Some(1));
    assert!(stderr.contains(&format!("stopped before saving to {other}.")), "{stderr}");
    assert!(!dir.join("other.fcproj").exists());
    // a line of the script saved the file already: the message mustn't call it unchanged
    let save_line = format!("{}\n", json!({"id": "file.saveAs", "params": {"path": other}}));
    let (code, _, stderr) = run(&["--save-as", &other], &(bin("saved-by-a-line") + &save_line + fails));
    assert_eq!(code, Some(1));
    assert!(stderr.contains(&format!("stopped before saving to {other}.")) && !stderr.contains("unchanged"), "{stderr}");
    assert!(std::fs::read_to_string(&other).unwrap().contains("saved-by-a-line"));

    let (code, _, stderr) = run(&["--save", "--keep-going"], &(bin("kept") + fails));
    assert_eq!(code, Some(1));
    assert!(!stderr.contains("stopped before saving"), "{stderr}");
    assert!(saved("kept"));

    let (code, stdout, stderr) = run(&[], &(bin("not-saving") + fails));
    assert_eq!(code, Some(1));
    assert!(stdout.contains("\"ok\":false"), "{stdout}");
    assert!(!stderr.contains("stopped before saving"), "a run that doesn't save has nothing to say about it: {stderr}");

    let (code, stdout, stderr) = run(&["--save", "--keep-going"], &(bin("before-bad-json") + "{not json\n"));
    assert_eq!(code, Some(2), "{stderr}");
    assert!(stdout.is_empty(), "a line ran before the malformed one was read: {stdout}");
    assert!(!saved("before-bad-json"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn exec_save_as_then_reopen() {
    let dir = private_dir("fc-cli");
    let proj = dir.join("p.fcproj");
    let p = proj.to_str().unwrap();
    json_out(&cli(&["--demo", "exec", "file.newBin", "name=CLI Selects", "--save-as", p]));
    let tree = json_out(&cli(&["--project", p, "inspect", "project"]));
    assert!(tree.to_string().contains("CLI Selects"), "{tree}");
    // `run` from stdin, editing and saving back in place.
    let mut child = crate::filmcraft_command().args(["--project", p, "--save", "run", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"# comment\n{\"id\":\"file.newBin\",\"params\":{\"name\":\"Second\"}}\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let line: Value = serde_json::from_slice(out.stdout.split(|b| *b == b'\n').next().unwrap()).unwrap();
    assert_eq!(line["ok"], true);
    assert!(json_out(&cli(&["--project", p, "inspect", "project"])).to_string().contains("Second"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A `--project` run without `--save` or `--save-as` drops its edits when the process exits; it must
/// say so on stderr instead of looking like it changed the project (#4607).
#[test]
fn edits_without_save_warn_that_they_were_not_saved() {
    let (dir, proj) = lock_test_project("unsaved");
    let warned = |o: &Output| String::from_utf8_lossy(&o.stderr).contains("changes were not saved");
    let before = std::fs::read(&proj).unwrap();
    let edit = cli(&["--project", &proj, "exec", "file.newBin", "name=dropped"]);
    assert!(edit.status.success(), "{}", String::from_utf8_lossy(&edit.stderr));
    assert!(warned(&edit), "no warning: {}", String::from_utf8_lossy(&edit.stderr));
    assert!(String::from_utf8_lossy(&edit.stderr).contains("add --save to"));
    assert_eq!(std::fs::read(&proj).unwrap(), before);
    let mut child =
        crate::filmcraft_command().args(["--project", &proj, "run", "-"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"{\"id\":\"file.newBin\",\"params\":{\"name\":\"dropped\"}}\n").unwrap();
    let run = child.wait_with_output().unwrap();
    assert!(run.status.success() && warned(&run), "{}", String::from_utf8_lossy(&run.stderr));
    // reading, saving in place, or saving a copy: nothing is dropped, so nothing to warn about
    let other = dir.join("other.fcproj").to_str().unwrap().to_string();
    let quiet: [&[&str]; 3] = [
        &["--project", &proj, "exec", "sequence.inspect"],
        &["--project", &proj, "--save", "exec", "file.newBin", "name=kept"],
        &["--project", &proj, "--save-as", &other, "exec", "file.newBin", "name=copied"],
    ];
    for args in quiet {
        let o = cli(args);
        assert!(o.status.success() && !warned(&o), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edits_after_switching_projects_warn_with_active_path_not_launch_save() {
    let dir = private_dir("fc-cli-switch");
    let a = dir.join("a.fcproj").to_str().unwrap().to_string();
    let b = dir.join("b.fcproj").to_str().unwrap().to_string();
    json_out(&cli(&["--demo", "--save-as", &a, "exec", "file.newBin", "name=a"]));
    std::fs::copy(&a, &b).unwrap();
    let before_a = std::fs::read(&a).unwrap();
    let before_b = std::fs::read(&b).unwrap();

    let run_script = |args: &[&str], lines: &[Value]| -> Output {
        let mut child = crate::filmcraft_command().args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        for line in lines {
            writeln!(stdin, "{line}").unwrap();
        }
        drop(stdin);
        child.wait_with_output().unwrap()
    };

    // Switching from A to B via `file.open` and editing B must report B (not A) and suggest `file.save` / `--save-as`, not `--save`.
    let switched = run_script(
        &["--project", &a, "run", "-"],
        &[json!({"id": "file.open", "params": {"path": &b}}), json!({"id": "file.newBin", "params": {"name": "dropped"}})],
    );
    assert!(switched.status.success(), "{}", String::from_utf8_lossy(&switched.stderr));
    let stderr = String::from_utf8_lossy(&switched.stderr);
    assert!(stderr.contains(&format!("the changes were not saved to {b}")), "{stderr}");
    assert!(!stderr.contains(&a), "{stderr}");
    assert!(stderr.contains("file.save") && stderr.contains("--save-as"), "{stderr}");
    assert!(!stderr.contains("--save "), "{stderr}");
    assert_eq!(std::fs::read(&a).unwrap(), before_a);
    assert_eq!(std::fs::read(&b).unwrap(), before_b);

    // Switching to an unsaved new project (`file.newProject`) clears the active path; editing it still warns generically and suggests `--save-as`.
    let new_proj = run_script(
        &["--project", &a, "run", "-"],
        &[json!({"id": "file.newProject", "params": {"name": "Scratch"}}), json!({"id": "file.newBin", "params": {"name": "dropped"}})],
    );
    assert!(new_proj.status.success(), "{}", String::from_utf8_lossy(&new_proj.stderr));
    let stderr = String::from_utf8_lossy(&new_proj.stderr);
    assert!(stderr.contains("the changes were not saved;") && stderr.contains("--save-as"), "{stderr}");
    assert!(!stderr.contains(&a) && !stderr.contains("--save ") && !stderr.contains("file.save"), "{stderr}");
    assert_eq!(std::fs::read(&a).unwrap(), before_a);

    // Starting without `--project` and opening B via `file.open` still warns about B with `file.save` / `--save-as`.
    let opened = run_script(&["run", "-"], &[json!({"id": "file.open", "params": {"path": &b}}), json!({"id": "file.newBin", "params": {"name": "dropped"}})]);
    assert!(opened.status.success(), "{}", String::from_utf8_lossy(&opened.stderr));
    let stderr = String::from_utf8_lossy(&opened.stderr);
    assert!(stderr.contains(&format!("the changes were not saved to {b}")), "{stderr}");
    assert!(stderr.contains("file.save") && stderr.contains("--save-as"), "{stderr}");
    assert!(!stderr.contains("--save "), "{stderr}");
    assert_eq!(std::fs::read(&b).unwrap(), before_b);

    // Saving explicitly in the script leaves B clean, emits no warning, and leaves A untouched.
    let saved_b = run_script(
        &["--project", &a, "run", "-"],
        &[
            json!({"id": "file.open", "params": {"path": &b}}),
            json!({"id": "file.newBin", "params": {"name": "saved-b"}}),
            json!({"id": "file.save", "params": {}}),
        ],
    );
    assert!(saved_b.status.success(), "{}", String::from_utf8_lossy(&saved_b.stderr));
    assert!(!String::from_utf8_lossy(&saved_b.stderr).contains("changes were not saved"), "{}", String::from_utf8_lossy(&saved_b.stderr));
    assert_eq!(std::fs::read(&a).unwrap(), before_a);
    assert!(json_out(&cli(&["--project", &b, "inspect", "project"])).to_string().contains("saved-b"));

    let _ = std::fs::remove_dir_all(&dir);
}

/// A script that stops at a failing line skips the save at the end, and one that opens or creates
/// another project leaves the edits made before it unsaved: both say so on stderr (#4607).
#[test]
fn run_that_stops_early_or_replaces_the_project_warns_about_dropped_edits() {
    let (dir, proj) = lock_test_project("dropped");
    let before = std::fs::read(&proj).unwrap();
    let run_script = |args: &[&str], script: &str| -> Output {
        let mut child = crate::filmcraft_command().args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    };
    let new_bin = "{\"id\":\"file.newBin\",\"params\":{\"name\":\"lost\"}}\n";

    for (second, code) in [("{\"id\":\"no.such\"}\n", 1), ("not json\n", 2), ("{\"params\":{}}\n", 2)] {
        for save in [&[][..], &["--save"][..]] {
            let mut args = vec!["--project", proj.as_str()];
            args.extend_from_slice(save);
            args.extend_from_slice(&["run", "-"]);
            let o = run_script(&args, &format!("{new_bin}{second}"));
            let stderr = String::from_utf8_lossy(&o.stderr);
            assert_eq!(o.status.code(), Some(code), "{second}: {stderr}");
            if code == 1 {
                // one line says it: with `--save`, the one about the save that was skipped (#4598)
                let says = if save.is_empty() { "stopped early" } else { "stopped before saving" };
                assert!(stderr.contains(says) && stderr.contains(&proj), "{second} {save:?}: {stderr}");
                assert_eq!(stderr.matches("filmcraft-cli:").count(), 1, "{second} {save:?}: {stderr}");
            } else {
                // every line is read before any runs (#4598): a malformed one runs nothing, so no edit was dropped
                assert!(stderr.contains("line 2") && !stderr.contains("stopped early"), "{second} {save:?}: {stderr}");
            }
            assert_eq!(std::fs::read(&proj).unwrap(), before, "{second} {save:?}");
        }
    }
    // stopped after a `file.save` line, in a script that opens the project itself: running the lines after the
    // save with --project, as the line says, keeps both edits, each once
    let path = dir.join("resumed.fcproj").to_str().unwrap().to_string();
    std::fs::copy(&proj, &path).unwrap();
    let bin = |name: &str| format!("{{\"id\":\"file.newBin\",\"params\":{{\"name\":\"{name}\"}}}}\n");
    let opens = format!("{{\"id\":\"file.open\",\"params\":{{\"path\":{}}}}}\n", json!(path));
    let save = "{\"id\":\"file.save\"}\n";
    let o = run_script(&["run", "-"], &format!("{opens}{}{save}{}{{\"id\":\"no.such\"}}\n{save}", bin("before"), bin("after")));
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains(&format!("start after it, with --project {path}")), "{stderr}");
    let o = run_script(&["--project", &path, "run", "-"], &format!("{}{save}", bin("after")));
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let resumed = json_out(&cli(&["--project", &path, "inspect", "project"])).to_string();
    assert_eq!((resumed.matches("before").count(), resumed.matches("after").count()), (1, 1), "{resumed}");
    // a run that stops before any edit has nothing to report
    let o = run_script(&["--project", &proj, "run", "-"], "{\"id\":\"no.such\"}\n");
    assert!(!String::from_utf8_lossy(&o.stderr).contains("stopped early"), "{}", String::from_utf8_lossy(&o.stderr));

    let other = dir.join("other.fcproj").to_str().unwrap().to_string();
    std::fs::copy(&proj, &other).unwrap();
    let opens_other = format!("{{\"id\":\"file.open\",\"params\":{{\"path\":{}}}}}\n", json!(other));
    for (replace, kind) in [
        (opens_other.as_str(), "file.open"),
        ("{\"id\":\"file.newProject\"}\n", "file.newProject"),
        ("{\"id\":\"file.openDemoProject\"}\n", "file.openDemoProject"),
    ] {
        let o = run_script(&["--project", &proj, "run", "-"], &format!("{new_bin}{replace}"));
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success(), "{kind}: {stderr}");
        assert!(stderr.contains(&format!("changes to {proj} were not saved before a command replaced")), "{kind}: {stderr}");
        assert!(!stderr.contains("--save"), "{kind}: {stderr}");
        // the engine kept the edits as an auto-save version, and the line names that file
        let kept = stderr.split_once("they are kept in ").and_then(|(_, rest)| rest.split_once(';')).unwrap_or_else(|| panic!("{kind}: {stderr}")).0;
        assert!(json_out(&cli(&["--project", kept, "inspect", "project"])).to_string().contains("lost"), "{kind}: {kept}");
        assert_eq!(std::fs::read(&proj).unwrap(), before, "{kind}");
    }
    // `file.import` with `replace` starts a new project inside the engine: the line comes too, whether
    // or not the import itself then succeeds
    let import = format!("{{\"id\":\"file.import\",\"params\":{{\"paths\":[{}],\"replace\":true}}}}\n", json!(dir.join("missing.mov").to_str().unwrap()));
    let o = run_script(&["--project", &proj, "--keep-going", "run", "-"], &format!("{new_bin}{import}"));
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains(&format!("changes to {proj} were not saved before a command replaced")), "file.import: {stderr}");
    assert_eq!(std::fs::read(&proj).unwrap(), before, "file.import");
    // saving first, as the line says, or reverting on purpose leaves nothing to report
    for (script, kind) in [
        (format!("{new_bin}{{\"id\":\"file.save\"}}\n{{\"id\":\"file.newProject\"}}\n"), "file.save"),
        (format!("{new_bin}{{\"id\":\"file.revert\"}}\n"), "file.revert"),
    ] {
        let o = run_script(&["--project", &other, "run", "-"], &script);
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success() && !stderr.contains("not saved"), "{kind}: {stderr}");
        assert!(json_out(&cli(&["--project", &other, "inspect", "project"])).to_string().contains("lost"), "{kind}: the saved edit stays");
    }
    // `--save` writes the project open at the end over `--project`, so the line says to leave it out
    // too, but not when the script opened that project again
    let opens_proj = format!("{{\"id\":\"file.open\",\"params\":{{\"path\":{}}}}}\n", json!(proj));
    for (replace, warns) in [(opens_proj.as_str(), false), ("{\"id\":\"file.newProject\"}\n", true)] {
        let o = run_script(&["--project", &proj, "--save", "run", "-"], &format!("{new_bin}{replace}"));
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success() && stderr.contains("they are kept in "), "{replace}: {stderr}");
        assert_eq!(stderr.contains(&format!("leave out --save: it writes the project open at the end over {proj}")), warns, "{replace}: {stderr}");
    }
    // the script names `--project` in another way: `--save` still writes over that file
    let path = std::path::Path::new(&proj);
    let spelled = path.parent().unwrap().join(".").join(path.file_name().unwrap()).to_str().unwrap().to_string();
    let opens_spelled = format!("{{\"id\":\"file.open\",\"params\":{{\"path\":{}}}}}\n", json!(spelled));
    let o = run_script(&["--project", &proj, "--save", "run", "-"], &format!("{opens_other}{opens_spelled}{new_bin}{{\"id\":\"file.newProject\"}}\n"));
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success() && stderr.contains("leave out --save: it writes"), "{stderr}");
    // `--save-as` onto the `--project` file writes over it too
    let o = run_script(&["--project", &proj, "--save-as", &proj, "run", "-"], &format!("{new_bin}{{\"id\":\"file.newProject\"}}\n"));
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success() && stderr.contains("leave out --save-as: it writes"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_keep_going_reports_failures() {
    let mut child = crate::filmcraft_command().args(["--demo", "--keep-going", "run", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"{\"id\":\"no.such\"}\n{\"id\":\"file.newBin\",\"params\":{\"name\":\"x\"}}\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["ok"], false);
    assert_eq!(lines[1]["ok"], true);
}

#[test]
fn export_wav_waits_for_job() {
    let dir = private_dir("fc-cli-x");
    let out = dir.join("still.wav");
    let o = cli(&["--demo", "export", out.to_str().unwrap()]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(std::fs::metadata(&out).map(|m| m.len() > 44).unwrap_or(false));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_waits_for_an_export_on_its_last_line() {
    // #2342: `file.exportMedia` as the last line of a script is written before `run` exits
    let dir = private_dir("fc-cli-run-x");
    let out = dir.join("last.wav");
    // `"wait": null` waits too: only an explicit `false` doesn't
    let script = json!({"id": "file.exportMedia", "params": {"path": out.to_str().unwrap(), "format": "wav", "wait": null}}).to_string();
    let mut child = crate::filmcraft_command().args(["--demo", "run", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(format!("{script}\n").as_bytes()).unwrap();
    let o = child.wait_with_output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    assert!(std::fs::metadata(&out).map(|m| m.len() > 44).unwrap_or(false), "{}", String::from_utf8_lossy(&o.stdout));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_waits_for_background_jobs() {
    // #4143: the export queue and Project Manager finish their jobs before `run` exits
    let dir = private_dir("fc-cli-run-jobs");
    let queued = dir.join("queued.wav");
    let collected = dir.join("collected");
    let script = [
        json!({"id": "export.queue.add", "params": {"path": queued.to_str().unwrap(), "format": "wav"}}),
        json!({"id": "export.queue.start", "params": {}}),
        json!({"id": "file.projectManager", "params": {"destination": collected.to_str().unwrap(), "mode": "collect", "projectName": "collected"}}),
    ]
    .map(|line| format!("{line}\n"))
    .concat();
    let mut child = crate::filmcraft_command().args(["--demo", "run", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
    let o = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{stdout}");
    assert_eq!(queue_start_item_status(&stdout), "done", "{stdout}");
    assert!(std::fs::metadata(&queued).map(|m| m.len() > 44).unwrap_or(false), "{stdout}");
    assert!(collected.join("collected.fcproj").is_file(), "{stdout}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_waits_when_a_lines_params_are_null() {
    // #4143: `"params": null` is no params, so a job command on that line waits as with `{}`
    let dir = private_dir("fc-cli-null-params");
    let queued = dir.join("queued.wav");
    let script =
        [json!({"id": "export.queue.add", "params": {"path": queued.to_str().unwrap(), "format": "wav"}}), json!({"id": "export.queue.start", "params": null})]
            .map(|line| format!("{line}\n"))
            .concat();
    let mut child = crate::filmcraft_command().args(["--demo", "run", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
    let o = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{stdout}");
    assert_eq!(queue_start_item_status(&stdout), "done", "{stdout}");
    assert!(std::fs::metadata(&queued).map(|m| m.len() > 44).unwrap_or(false), "{stdout}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The status of the first queue item in the `export.queue.start` line of a `run`'s output.
fn queue_start_item_status(stdout: &str) -> String {
    let start =
        stdout.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v["id"] == "export.queue.start").expect("an export.queue.start line");
    start["result"]["items"][0]["status"].as_str().unwrap_or_default().to_string()
}

#[test]
fn run_and_exec_keep_an_explicit_wait_false() {
    // #4143: a caller can still start a job and return at once, from both entry points
    let dir = private_dir("fc-cli-no-wait");
    let started = cli(&["--demo", "exec", "file.exportMedia", &format!("path={}", dir.join("e.wav").display()), "format=wav", "wait=false"]);
    let r = json_out(&started);
    assert!(r["job"].is_u64() && r.get("result").is_none(), "{r}");
    let script = [
        json!({"id": "export.queue.add", "params": {"path": dir.join("q.wav").to_str().unwrap(), "format": "wav"}}),
        json!({"id": "export.queue.start", "params": {"wait": false}}),
    ]
    .map(|line| format!("{line}\n"))
    .concat();
    let mut child = crate::filmcraft_command().args(["--demo", "run", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
    let o = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{stdout}");
    let start: Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert_eq!(start["result"]["items"][0]["status"], "encoding", "{stdout}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `export --preset`: a built-in preset by name (dash or en dash), a custom range, a user preset
/// from `--data-dir`, `--list-presets`, `--queue`, and a clean failure for an unknown preset.
#[test]
fn single_frame_in_out_export_warns_in_json_and_stderr() {
    let dir = private_dir("fc-cli-single-frame");
    let project = dir.join("marked.fcproj");
    let script = dir.join("marks.jsonl");
    std::fs::write(&script, "{\"id\":\"markers.markIn\",\"params\":{\"frame\":12}}\n{\"id\":\"markers.markOut\",\"params\":{\"frame\":12}}\n").unwrap();
    let setup = cli(&["--demo", "--save-as", project.to_str().unwrap(), "run", script.to_str().unwrap()]);
    assert!(setup.status.success(), "{}", String::from_utf8_lossy(&setup.stderr));
    for (name, bounds, warned) in [
        ("marked.wav", vec![], true),
        ("explicit.wav", vec!["--start", "0", "--end", "0.04"], false),
        ("queued.wav", vec!["--queue"], true),
        ("queued-explicit.wav", vec!["--queue", "--start", "0", "--end", "0.04"], false),
    ] {
        let path = dir.join(name);
        let mut args = vec!["--project", project.to_str().unwrap(), "export", path.to_str().unwrap()];
        args.extend(bounds);
        let output = cli(&args);
        let v = json_out(&output);
        assert_eq!(v["warnings"].as_array().unwrap().len(), usize::from(warned));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.contains("In/Out range is 1 frame"), warned, "{stderr}");
        if warned {
            assert!(stderr.contains("--range entire"), "{stderr}");
        }
        assert!(path.exists());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A stand-in for the desktop app's control channel: every request gets `reply` as its result.
fn fake_app(reply: Value) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let reply = reply.clone();
            std::thread::spawn(move || {
                let mut w = conn.try_clone().unwrap();
                for line in std::io::BufReader::new(conn).lines().map_while(Result::ok) {
                    let req: Value = serde_json::from_str(&line).unwrap();
                    if writeln!(w, "{}", json!({"id": req["id"], "ok": true, "result": reply})).is_err() {
                        return;
                    }
                }
            });
        }
    });
    addr
}

/// `export --queue` judges only the items it queued. `export.queue.add` answers with the whole queue,
/// and with `--bridge` the app's queue can hold items queued earlier: one that failed, drew offline
/// media or wrote another file is not this export's, while the new item's own failure still counts.
#[test]
fn a_queued_export_reads_only_the_items_it_added() {
    let offline = json!([{"item": 8, "name": "a.mp4", "path": "/m/a.mp4", "status": "missing", "error": ""}]);
    let item = |id: u64, status: &str, path: &str, offline: &Value| json!({"id": id, "status": status, "path": path, "offlineMedia": offline});
    let new = item(2, "done", "new.wav", &json!([]));
    let cases = [
        ("an older item failed", item(1, "failed", "earlier-item.wav", &json!([])), new.clone(), true, "exported new.wav in "),
        ("an older item drew offline media", item(1, "done", "earlier-item.wav", &offline), new.clone(), true, "exported new.wav in "),
        ("an older item wrote its file", item(1, "done", "earlier-item.wav", &json!([])), new.clone(), true, "exported new.wav in "),
        ("the new item failed", item(1, "done", "earlier-item.wav", &json!([])), item(2, "failed", "new.wav", &json!([])), false, "queue: "),
        (
            "the new item drew offline media",
            item(1, "done", "earlier-item.wav", &json!([])),
            item(2, "done", "new.wav", &offline),
            false,
            "1 offline media item(s)",
        ),
    ];
    let mut wrong = Vec::new();
    for (name, older, new, ok, says) in cases {
        let addr = fake_app(json!({"added": [2], "items": [older, new], "warnings": []}));
        let o = cli(&["--bridge", &addr, "--compact", "export", "new.wav", "--format", "wav", "--queue"]);
        let stderr = String::from_utf8_lossy(&o.stderr).to_string();
        if o.status.success() != ok || !stderr.contains(says) || stderr.contains("earlier-item") {
            wrong.push(format!("{name}: exit {:?}, stderr {stderr:?}", o.status.code()));
        }
    }
    // nothing in `added`: a failure already in the app's queue is still not this call's, so the call
    // succeeds and names only the file it was asked for
    let addr = fake_app(json!({"added": [], "items": [item(1, "failed", "earlier-item.wav", &json!([]))], "warnings": []}));
    let o = cli(&["--bridge", &addr, "--compact", "export", "new.wav", "--format", "wav", "--queue"]);
    let stderr = String::from_utf8_lossy(&o.stderr).to_string();
    if !o.status.success() || !stderr.contains("exported new.wav in ") || stderr.contains("earlier-item") {
        wrong.push(format!("empty added: exit {:?}, stderr {stderr:?}", o.status.code()));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// #3952: an H.264 export that asks for hardware encoding and gets the software encoder says so, in
/// its report and on stderr, whether it runs now or through the queue. No hardware encoder takes a
/// two-pass export, so this holds on every machine. With hardware encoding Off there is nothing to say.
#[test]
fn export_says_when_the_software_encoder_ran_instead_of_hardware() {
    let dir = std::env::temp_dir().join(format!("fc-cli-hw-fallback-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let auto = r#"{"hardwareEncoding":"auto","bitrateMode":"vbr2Pass"}"#;
    let off = r#"{"bitrateMode":"vbr2Pass"}"#;
    for (name, queued, settings, report, warned) in [
        ("direct.mp4", false, auto, "/result", true),
        ("queued.mp4", true, auto, "/items/0/result", true),
        ("direct-off.mp4", false, off, "/result", false),
        ("queued-off.mp4", true, off, "/items/0/result", false),
    ] {
        let path = dir.join(name);
        let mut args = vec!["--demo", "export", path.to_str().unwrap(), "--format", "h264", "--start", "0", "--end", "0.1", "--scale", "0.25", "--no-audio"];
        args.extend(["--settings", settings]);
        if queued {
            args.push("--queue");
        }
        let o = cli(&args);
        let v = json_out(&o);
        let r = v.pointer(report).unwrap_or_else(|| panic!("{name}: no report in {v}"));
        assert_eq!(r["encoder"], "software", "{name}: {v}");
        let warnings: Vec<&str> = r["warnings"].as_array().map(|w| w.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        assert_eq!(warnings.len(), usize::from(warned), "{name}: {v}");
        let stderr = String::from_utf8_lossy(&o.stderr);
        for w in warnings {
            assert!(w.contains("software") && w.ends_with("encoder ran"), "{name}: {w}");
            assert!(stderr.contains(&format!("filmcraft-cli: warning: {w}")), "{name}: {stderr}");
        }
        assert_eq!(stderr.contains("encoder ran"), warned, "{name}: {stderr}");
        assert!(path.exists(), "{name}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn export_with_presets() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/export-tests").join(format!("cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let data = dir.join("data");
    let data_s = data.to_str().unwrap();
    let out = dir.join("proxy.mov");
    let o = cli(&["--demo", "--data-dir", data_s, "export", out.to_str().unwrap(), "--preset", "Apple ProRes 422 Proxy", "--start", "0", "--end", "0.25"]);
    let v = json_out(&o);
    assert_eq!(v["preset"], "Apple ProRes 422 Proxy");
    assert!(std::fs::metadata(&out).map(|m| m.len() > 1000).unwrap_or(false));
    if let Some(ffprobe) = ["/opt/homebrew/bin/ffprobe", "/usr/local/bin/ffprobe", "/usr/bin/ffprobe"].into_iter().find(|p| std::path::Path::new(p).exists()) {
        let p = Command::new(ffprobe)
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name,profile,width", "-of", "csv=p=0", out.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&p.stdout).trim(), "prores,Proxy,1920");
    }
    // the extension comes from the preset; a hyphen finds the en-dash name
    let base = dir.join("adaptive");
    json_out(&cli(&[
        "--demo",
        "--data-dir",
        data_s,
        "export",
        base.to_str().unwrap(),
        "--preset",
        "Match Source - Adaptive Low Bitrate",
        "--start",
        "0",
        "--end",
        "0.2",
    ]));
    assert!(dir.join("adaptive.mp4").exists());
    // a user preset saved into the data directory is found by later runs
    json_out(&cli(&[
        "--data-dir",
        data_s,
        "exec",
        "export.presets.save",
        "name=Tiny WAV",
        "from=Waveform Audio 48 kHz 16-bit",
        "settings={\"audio\":{\"channels\":1}}",
    ]));
    let list = json_out(&cli(&["--data-dir", data_s, "export", "--list-presets", "tiny"]));
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    let wav = dir.join("tiny.wav");
    json_out(&cli(&["--demo", "--data-dir", data_s, "export", wav.to_str().unwrap(), "--preset", "Tiny WAV", "--start", "0", "--end", "0.5"]));
    let b = std::fs::read(&wav).unwrap();
    assert_eq!(u16::from_le_bytes([b[22], b[23]]), 1, "mono from the user preset");
    // through the queue
    let q = dir.join("queued.wav");
    let v = json_out(&cli(&["--demo", "--data-dir", data_s, "export", q.to_str().unwrap(), "--preset", "Tiny WAV", "--queue", "--range", "entire"]));
    assert_eq!(v["items"][0]["status"], "done", "{v}");
    assert!(q.exists());
    // a format that changes the extension: the completion message names the file written (#341)
    let apv = dir.join("apv.mp4");
    let o =
        cli(&["--demo", "--data-dir", data_s, "export", apv.to_str().unwrap(), "--preset", "APV 422-10", "--start", "0", "--end", "0.1", "--scale", "0.125"]);
    let v = json_out(&o);
    let written = v["path"].as_str().unwrap().to_string();
    assert!(written.ends_with("apv.mp4.mov") && std::path::Path::new(&written).exists(), "{v}");
    let msg = String::from_utf8_lossy(&o.stderr);
    assert!(msg.contains(&format!("exported {written} in ")), "{msg}");
    let qa = dir.join("queued-apv.mp4");
    let o = cli(&[
        "--demo",
        "--data-dir",
        data_s,
        "export",
        qa.to_str().unwrap(),
        "--preset",
        "APV 422-10",
        "--queue",
        "--start",
        "0",
        "--end",
        "0.1",
        "--scale",
        "0.125",
    ]);
    let v = json_out(&o);
    let written = v["items"][0]["path"].as_str().unwrap().to_string();
    assert!(written.ends_with("queued-apv.mp4.mov"), "{v}");
    assert!(String::from_utf8_lossy(&o.stderr).contains(&format!("exported {written} in ")), "{}", String::from_utf8_lossy(&o.stderr));
    // an image sequence writes numbered stills: the result and the message name the first and
    // the last, not the path given (#4009)
    let stills = dir.join("a.png");
    let o = cli(&[
        "--demo",
        "--data-dir",
        data_s,
        "export",
        stills.to_str().unwrap(),
        "--format",
        "png",
        "--start",
        "0",
        "--end",
        "0.05",
        "--no-audio",
        "--scale",
        "0.125",
    ]);
    let v = json_out(&o);
    let (first, last) = (v["path"].as_str().unwrap().to_string(), v["lastPath"].as_str().unwrap().to_string());
    assert!(first.ends_with("a000.png") && std::path::Path::new(&first).exists() && std::path::Path::new(&last).exists() && !stills.exists(), "{v}");
    assert!(String::from_utf8_lossy(&o.stderr).contains(&format!("exported {first} to {last} in ")), "{}", String::from_utf8_lossy(&o.stderr));
    // unknown preset: exit status 1 and a message naming it
    let bad = cli(&["--demo", "--data-dir", data_s, "export", dir.join("x.mp4").to_str().unwrap(), "--preset", "No Such Preset"]);
    assert_eq!(bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("No Such Preset"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `filmcraft-cli commands | head -c 10` panicked with "failed printing to stdout: Broken pipe
/// (os error 32)" and exit status 101 (#285).
#[test]
fn closed_stdout_ends_quietly() {
    use std::io::Read;
    for args in [&["commands"][..], &["help"], &["--demo", "commands", "--json"]] {
        let mut child = crate::filmcraft_command().args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let mut first = [0u8; 10];
        child.stdout.as_mut().unwrap().read_exact(&mut first).unwrap();
        drop(child.stdout.take());
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && err.is_empty(), "{args:?}: {:?}: {err}", out.status);
    }
}

/// `run -` with stdout already closed: `run` reads its script to the end before it prints, so its
/// first write fails for sure. The rest of the script and the save still happen, and the exit status
/// still reports a failing command.
fn run_with_closed_stdout(args: &[&str], script: &[u8]) -> Output {
    let mut child = crate::filmcraft_command().args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    drop(child.stdout.take());
    child.stdin.take().unwrap().write_all(script).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn closed_stdout_still_runs_the_script_and_saves() {
    let dir = private_dir("fc-cli-pipe");
    let proj = dir.join("p.fcproj");
    let p = proj.to_str().unwrap();
    let script = b"{\"id\":\"file.newBin\",\"params\":{\"name\":\"Piped One\"}}\n{\"id\":\"file.newBin\",\"params\":{\"name\":\"Piped Two\"}}\n";
    let out = run_with_closed_stdout(&["--demo", "--save-as", p, "run", "-"], script);
    assert!(out.status.success(), "{:?}: {}", out.status, String::from_utf8_lossy(&out.stderr));
    let tree = json_out(&cli(&["--project", p, "inspect", "project"])).to_string();
    assert!(tree.contains("Piped One") && tree.contains("Piped Two"), "{tree}");

    // a failing command is still a failure, whether or not anyone reads stdout
    let out = run_with_closed_stdout(&["--demo", "run", "-"], b"{\"id\":\"no.such.command\"}\n");
    assert_eq!(out.status.code(), Some(1));
    let out = run_with_closed_stdout(
        &["--demo", "--keep-going", "run", "-"],
        b"{\"id\":\"no.such.command\"}\n{\"id\":\"file.newBin\",\"params\":{\"name\":\"x\"}}\n",
    );
    assert_eq!(out.status.code(), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `render` with a non-numeric or non-finite `--seconds` / `--scale` is a usage error (exit 2) and
/// writes nothing, instead of silently rendering frame 0 at full scale.
#[test]
fn render_rejects_bad_numbers() {
    let dir = private_dir("fc-cli-render-nan");
    let still = dir.join("s.png").to_str().unwrap().to_string();
    for (opt, bad) in
        [("--seconds", "1s"), ("--seconds", "1,5"), ("--seconds", "abc"), ("--seconds", "NaN"), ("--seconds", "inf"), ("--scale", "xyz"), ("--scale", "NaN")]
    {
        let (secs, scale) = if opt == "--seconds" { (bad, "0.1") } else { ("1", bad) };
        let o = cli(&["--demo", "render", "--seconds", secs, "--scale", scale, "--out", &still]);
        let err = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(2), "{opt} {bad}: {err}");
        assert!(err.contains("filmcraft-cli:") && err.contains(opt), "{opt} {bad}: {err}");
        assert!(!std::path::Path::new(&still).exists(), "{opt} {bad} wrote a file");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// #1054: exporting or rendering a project whose media is missing fails (exit 1) and names the
/// offline items on stderr and in the result's `offlineMedia`, unless `--allow-offline` accepts the
/// placeholder frames; then it still warns.
#[test]
fn export_with_missing_media_fails_unless_allowed() {
    let dir = private_dir("fc-cli-1054");
    let f = |n: &str| dir.join(n).to_str().unwrap().to_string();
    let (still, proj) = (f("still.png"), f("p.fcproj"));
    let o = cli(&["--demo", "render", "--seconds", "1", "--scale", "0.1", "--out", &still]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    json_out(&cli(&["exec", "file.newSequence", "name=s", "width=64", "height=36", "fps=24", "--save-as", &proj]));
    let paths = format!("paths=[\"{}\"]", still.replace('\\', "\\\\"));
    let item = json_out(&cli(&["--project", &proj, "--save", "exec", "file.import", &paths]))["items"][0].as_u64().unwrap();
    json_out(&cli(&["--project", &proj, "--save", "exec", "timeline.place", &format!("item={item}"), "track=V1", "frame=0", "audio=false"]));
    let export = |out: &str, extra: &[&str]| {
        let mut args = vec!["--project", proj.as_str(), "--compact", "export", out, "--format", "png", "--start", "0", "--end", "0.05"];
        args.extend_from_slice(extra);
        cli(&args)
    };

    let on = export(&f("on.png"), &[]);
    let v = json_out(&on);
    assert_eq!(v["offlineMedia"], serde_json::json!([]), "{v}");
    assert!(!String::from_utf8_lossy(&on.stderr).contains("warning"), "{}", String::from_utf8_lossy(&on.stderr));

    std::fs::remove_file(&still).unwrap();
    let off = export(&f("off.png"), &[]);
    let err = String::from_utf8_lossy(&off.stderr);
    assert_eq!(off.status.code(), Some(1), "{err}");
    assert!(err.contains("still.png") && err.contains("missing") && err.contains("--allow-offline"), "{err}");
    let v: Value = serde_json::from_slice(&off.stdout).expect("the result JSON is still printed");
    assert_eq!(v["offlineMedia"][0]["item"], item, "{v}");
    assert_eq!(v["offlineMedia"][0]["status"], "missing", "{v}");

    let allowed = export(&f("allowed.png"), &["--allow-offline"]);
    let err = String::from_utf8_lossy(&allowed.stderr);
    assert!(allowed.status.success(), "{err}");
    assert!(err.contains("still.png") && err.contains("missing"), "still warns: {err}");
    assert_eq!(json_out(&allowed)["offlineMedia"][0]["status"], "missing");

    let render = cli(&["--project", &proj, "render", "--seconds", "0", "--out", &f("r.png")]);
    let err = String::from_utf8_lossy(&render.stderr);
    assert_eq!(render.status.code(), Some(1), "{err}");
    assert!(err.contains("still.png") && err.contains("--allow-offline"), "{err}");
    let render = cli(&["--project", &proj, "render", "--seconds", "0", "--out", &f("r.png"), "--allow-offline"]);
    assert!(render.status.success(), "{}", String::from_utf8_lossy(&render.stderr));
    assert!(String::from_utf8_lossy(&render.stderr).contains("still.png"));
    let _ = std::fs::remove_dir_all(&dir);
}
