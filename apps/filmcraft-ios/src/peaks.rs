//! Audio waveform peaks for the timeline and the Source monitor, made in the background.
//!
//! Peaks are min / max pairs, one per 256 samples at 48 kHz whatever the file's rate (the grid the
//! desktop timeline uses), so the timeline can draw a clip at any zoom from one list.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use filmcraft_media::SharedSource;
use filmcraft_project::ItemId;

/// Samples per peak at 48 kHz.
pub const PEAK_SAMPLES: usize = 256;
/// Longest audio a list covers: about six hours.
const MAX_PEAKS: usize = 4_000_000;

type Key = (ItemId, usize);

pub struct Peaks {
    done: Arc<Mutex<HashMap<Key, Arc<Vec<(f32, f32)>>>>>,
    pending: Arc<Mutex<HashSet<Key>>>,
    jobs: Option<Sender<(Key, SharedSource)>>,
    thread: Option<JoinHandle<()>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Default for Peaks {
    fn default() -> Self {
        Self::new()
    }
}

impl Peaks {
    pub fn new() -> Peaks {
        let done: Arc<Mutex<HashMap<Key, Arc<Vec<(f32, f32)>>>>> = Arc::default();
        let pending: Arc<Mutex<HashSet<Key>>> = Arc::default();
        let (tx, rx): (Sender<(Key, SharedSource)>, Receiver<(Key, SharedSource)>) = channel();
        let (d, p) = (done.clone(), pending.clone());
        let thread = std::thread::Builder::new()
            .name("filmcraft-peaks".into())
            .spawn(move || {
                while let Ok((key, src)) = rx.recv() {
                    let list = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| source_peaks(&*src, key.1))).unwrap_or_default();
                    lock(&d).insert(key, Arc::new(list));
                    lock(&p).remove(&key);
                }
            })
            .ok();
        Peaks { done, pending, jobs: Some(tx), thread }
    }

    /// The peaks of audio stream `stream` of `item` when they are made.
    pub fn get(&self, item: ItemId, stream: usize) -> Option<Arc<Vec<(f32, f32)>>> {
        lock(&self.done).get(&(item, stream)).cloned()
    }

    /// Whether the peaks are being made.
    pub fn is_pending(&self, item: ItemId, stream: usize) -> bool {
        lock(&self.pending).contains(&(item, stream))
    }

    /// Make the peaks of `src` (once).
    pub fn submit(&self, item: ItemId, stream: usize, src: SharedSource) {
        let key = (item, stream);
        if lock(&self.done).contains_key(&key) || !lock(&self.pending).insert(key) {
            return;
        }
        if let Some(tx) = &self.jobs
            && tx.send((key, src)).is_err()
        {
            lock(&self.pending).remove(&key);
        }
    }

    /// Forget an item's peaks (its media changed or was relinked).
    pub fn forget(&self, item: ItemId) {
        lock(&self.done).retain(|k, _| k.0 != item);
    }

    pub fn clear(&self) {
        lock(&self.done).clear();
    }
}

impl Drop for Peaks {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Min / max peaks of audio stream `stream` of `src` (one per [`PEAK_SAMPLES`] at 48 kHz).
pub fn source_peaks(src: &dyn filmcraft_media::MediaSource, stream: usize) -> Vec<(f32, f32)> {
    let sr = 48_000u32;
    let dur = src.info().duration;
    let total = (dur.to_units_floor(i64::from(sr)).max(0) as usize).min(MAX_PEAKS * PEAK_SAMPLES);
    let mut out = Vec::with_capacity(total / PEAK_SAMPLES + 1);
    let chunk = 48_000 * 4;
    let mut s = 0usize;
    while s < total {
        let n = chunk.min(total - s);
        match src.audio_stream(stream, s as i64, n, sr) {
            Ok(buf) => {
                // mono and stereo alike: the louder of the first two channels
                let a = buf.channels.first().cloned().unwrap_or_default();
                let b = buf.channels.get(1);
                for (i, c) in a.chunks(PEAK_SAMPLES).enumerate() {
                    let (mut lo, mut hi) = c.iter().fold((0f32, 0f32), |(l, h), v| (l.min(*v), h.max(*v)));
                    if let Some(b) = b {
                        let start = i * PEAK_SAMPLES;
                        for v in b.iter().skip(start).take(c.len()) {
                            lo = lo.min(*v);
                            hi = hi.max(*v);
                        }
                    }
                    out.push((lo, hi));
                }
            }
            Err(_) => break,
        }
        s += n;
    }
    out
}
