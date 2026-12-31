//! A hung encoder stays hung when the app is started again: only a restart of the Mac clears it, and the small HEVC
//! session of the probe opens and answers on it all the same. So the watchdog leaves a note in the app's data folder
//! with the id of this boot, and an app started in the same boot opens no session.

use std::io::{self, Read, Write};
use std::path::Path;

use super::watched::Health;

/// The note's name in the app's data folder.
pub(super) const NAME: &str = "hardware-encoder-silent";

/// No boot id is longer; a longer file is not ours.
const LONGEST: u64 = 128;

/// The id of this boot (`kern.bootsessionuuid`), which the next one does not share. Asked of the system's `sysctl` tool,
/// which needs no new `unsafe` here (ADR 0001); it is run only when there is a note to write or to read.
pub(super) fn boot_id() -> Option<String> {
    let out = std::process::Command::new("/usr/sbin/sysctl").args(["-n", "kern.bootsessionuuid"]).output().ok()?;
    let text = std::str::from_utf8(&out.stdout).ok()?.trim();
    (out.status.success() && !text.is_empty() && text.len() as u64 <= LONGEST).then(|| text.to_owned())
}

/// Note in `folder` that the encoder stopped answering in the boot `boot`. The note is there whole or not at all.
pub(super) fn leave(folder: &Path, boot: &str) -> io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let part = folder.join(format!("{NAME}.{}.part", std::process::id()));
    let written = std::fs::File::create(&part)
        .and_then(|mut file| file.write_all(boot.as_bytes()).and_then(|()| file.sync_all()))
        .and_then(|()| std::fs::rename(&part, folder.join(NAME)));
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}

/// Read the note in `folder` before any session is opened. Left in this boot: `health` is hung from the start. Anything
/// else (an earlier boot, unreadable, not ours) says nothing and is removed.
pub(super) fn heed(health: &Health, folder: &Path, boot: &str) {
    let path = folder.join(NAME);
    let Ok(found) = std::fs::symlink_metadata(&path) else { return };
    // only a plain file is opened: reading a pipe would wait for its writer
    let mut text = String::new();
    let read = found.is_file() && std::fs::File::open(&path).and_then(|file| file.take(LONGEST + 1).read_to_string(&mut text)).is_ok();
    if read && text.len() as u64 <= LONGEST && text.trim() == boot {
        log::warn!("the hardware video encoder stopped answering earlier in this boot of the Mac");
        health.trip();
    } else if let Err(why) = std::fs::remove_file(&path) {
        log::warn!("could not remove {}: {why}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::watched::{LIMITS, Silent, Watched};
    use super::*;

    /// A folder of the test's own, never the app's.
    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("fc-hw-note-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        folder
    }

    fn untold() {}

    #[test]
    fn a_note_of_this_boot_refuses_every_session() {
        static TOLD: AtomicUsize = AtomicUsize::new(0);
        fn told() {
            TOLD.fetch_add(1, Ordering::SeqCst);
        }
        static HEALTH: Health = Health::new(told);
        let folder = folder("same");
        leave(&folder, "boot-A").unwrap();
        heed(&HEALTH, &folder, "boot-A");
        assert!(HEALTH.hung());
        assert_eq!(TOLD.load(Ordering::SeqCst), 1);
        // no thread is made, so there is nothing a session could be opened on
        assert_eq!(Watched::<()>::start(&HEALTH, LIMITS).err(), Some(Silent::Hung));
        assert!(folder.join(NAME).is_file(), "it holds until the Mac restarts");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn any_other_note_is_removed_and_refuses_nothing() {
        static HEALTH: Health = Health::new(untold);
        let folder = folder("other");
        let long = "boot-B".repeat(100);
        let padded = format!("boot-B{}", " ".repeat(200));
        for content in [&b"boot-A"[..], b"", b"\xff\xfe", long.as_bytes(), padded.as_bytes()] {
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(NAME), content).unwrap();
            heed(&HEALTH, &folder, "boot-B");
            assert!(!HEALTH.hung(), "{content:?}");
            assert!(!folder.join(NAME).exists(), "{content:?}");
        }
        // no note at all
        heed(&HEALTH, &folder, "boot-B");
        assert!(!HEALTH.hung());
        assert!(Watched::<()>::start(&HEALTH, LIMITS).is_ok());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn this_boot_has_an_id() {
        let id = boot_id().expect("kern.bootsessionuuid");
        assert!(id.len() >= 32 && id.len() as u64 <= LONGEST, "{id}");
        assert_eq!(boot_id().as_ref(), Some(&id));
    }
}
