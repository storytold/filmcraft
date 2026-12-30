//! The hook of [`register_decode_thread_start`] runs on every thread of the decode pool. This file
//! has its own process: the pool is made once, for the first frame decoded on it.

use std::collections::HashSet;
use std::sync::Mutex;
use std::thread::ThreadId;

use filmcraft_codecs::gop::{GopCache, VideoSamples};
use filmcraft_codecs::{DecodedFrame, Result, VideoDecoder, register_decode_thread_start};
use filmcraft_frame::VideoFrame;

static STARTED: Mutex<Vec<ThreadId>> = Mutex::new(Vec::new());
static DECODED_ON: Mutex<Vec<ThreadId>> = Mutex::new(Vec::new());

fn note_then_panic() {
    STARTED.lock().unwrap().push(std::thread::current().id());
    panic!("a hook that fails");
}

struct Dec;

impl VideoDecoder for Dec {
    fn decode(&mut self, _: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        // every thread that could take part of a decoder's parallel work here
        DECODED_ON.lock().unwrap().extend(rayon::broadcast(|_| std::thread::current().id()));
        Ok(vec![DecodedFrame { pts, frame: VideoFrame::rgba8(1, 1, vec![1, 2, 3, 255]), draft: false }])
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        Vec::new()
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        "test"
    }
}

struct One;

impl VideoSamples for One {
    fn count(&self) -> usize {
        1
    }
    fn pts(&self, _: usize) -> i64 {
        0
    }
    fn sync_before(&self, _: usize) -> usize {
        0
    }
    fn sample_at(&self, _: i64) -> Option<usize> {
        Some(0)
    }
    fn read(&self, _: usize) -> Result<Vec<u8>> {
        Ok(vec![0])
    }
    fn make_decoder(&self) -> Result<Box<dyn VideoDecoder>> {
        Ok(Box::new(Dec))
    }
}

/// Also when the caller asks from a pool of its own, whose threads are not the decoder's, and when
/// the hook panics: the picture still comes out.
#[test]
fn every_decode_thread_runs_the_start_hook() {
    register_decode_thread_start(note_then_panic);
    let callers = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    callers.install(|| GopCache::new(None).frame(&One, 0)).expect("a frame");
    let started: HashSet<_> = STARTED.lock().unwrap().iter().copied().collect();
    let decoded_on = DECODED_ON.lock().unwrap();
    assert!(!decoded_on.is_empty(), "the test decoder ran");
    assert!(decoded_on.iter().all(|t| started.contains(t)), "a thread of the decode pool did not run the hook");
    assert!(!started.contains(&callers.install(|| std::thread::current().id())), "the caller's own thread ran it");
}
