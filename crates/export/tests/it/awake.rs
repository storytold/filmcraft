//! The computer is kept awake from the start of an export to its end, however it ends. The hook is counted here, so
//! nothing asks the system for anything.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering;

use filmcraft_export::{ExportSettings, Exporter, Format, Progress, export, register_awake_hook};
use filmcraft_media::SharedSource;
use filmcraft_project::ItemId;

use crate::pool_trim::project;

thread_local! {
    /// Guards taken and let go on this thread. Other tests export on their own threads.
    static AWAKE: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
}

struct Awake;

impl Drop for Awake {
    fn drop(&mut self) {
        let (taken, dropped) = AWAKE.get();
        AWAKE.set((taken, dropped + 1));
    }
}

fn counting_awake(_: &str) -> Box<dyn Send> {
    let (taken, dropped) = AWAKE.get();
    AWAKE.set((taken + 1, dropped));
    Box::new(Awake)
}

/// Every guard taken was let go, and at least one more was taken than `before`.
fn taken_and_let_go(before: u32, what: &str) -> u32 {
    let (taken, dropped) = AWAKE.get();
    assert!(taken > before, "{what}: the computer was not kept awake");
    assert_eq!(taken, dropped, "{what}: a guard is still held");
    taken
}

#[test]
fn the_computer_is_kept_awake_while_an_export_runs_and_no_longer() {
    let _pool = crate::hold_frame_pool();
    register_awake_hook(counting_awake);
    let (p, seq, sources) = project();
    let dir = std::env::temp_dir().join(format!("fc-awake-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let settings =
        |format: Format, name: &str| ExportSettings { format, path: dir.join(name).to_string_lossy().to_string(), include_audio: false, ..Default::default() };

    // stepped by the host: held from the set-up until the exporter is dropped
    let ex = Exporter::new(p.clone(), seq, &settings(Format::ProRes, "a.mov"), &Progress::default()).unwrap();
    assert_eq!(AWAKE.get(), (1, 0), "held while the export runs");
    drop(ex);
    let mut n = taken_and_let_go(0, "a dropped export");

    export(&p, seq, &settings(Format::ProRes, "b.mov"), &sources, &Progress::default()).unwrap();
    n = taken_and_let_go(n, "a finished video");

    // images and sound files are written without the stepped exporter
    export(&p, seq, &settings(Format::PngSequence, "seq.png"), &sources, &Progress::default()).unwrap();
    n = taken_and_let_go(n, "an image sequence");
    export(&p, seq, &ExportSettings { include_audio: true, ..settings(Format::Wav, "c.wav") }, &sources, &Progress::default()).unwrap();
    n = taken_and_let_go(n, "a sound file");

    let cancelled = Progress::default();
    cancelled.cancel.store(true, Ordering::Relaxed);
    assert!(export(&p, seq, &settings(Format::ProRes, "d.mov"), &sources, &cancelled).is_err());
    n = taken_and_let_go(n, "a cancelled export");

    assert!(export(&p, seq, &settings(Format::ProRes, "b.mov/e.mov"), &sources, &Progress::default()).is_err());
    n = taken_and_let_go(n, "a failed export");

    let broken = |_: ItemId| -> Option<SharedSource> { panic!("a source that panics") };
    for (format, name) in [(Format::ProRes, "f.mov"), (Format::PngSequence, "g.png")] {
        assert!(catch_unwind(AssertUnwindSafe(|| export(&p, seq, &settings(format, name), &broken, &Progress::default()))).is_err());
        n = taken_and_let_go(n, "a panic");
    }

    let _ = std::fs::remove_dir_all(&dir);
}
