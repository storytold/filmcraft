//! What a mix leaves behind for the one that goes on after it: the histories of its effects (a
//! reverb's tail, a compressor's envelope) and the grains of its time-stretched clips.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, OnceLock};

use filmcraft_frame::AudioBuffer;
use filmcraft_project::{Project, Sequence};

use crate::audio::Pass;
use crate::mixer::{lock, mix_graph_at};
use crate::{SourceProvider, audio_fx, mixer, stretch};

/// The states mixes go on from, found by what they belong to and the sample they stand at. So
/// whoever comes to that sample goes on from what another reader played before it: playback,
/// previews and single mixes share one of these, and a run of blocks that must sound the same
/// whatever else plays ([`Self::mix`]) has its own.
#[derive(Default)]
pub struct MixStates {
    pub(crate) graphs: Mutex<Kept<u64, mixer::GraphState>>,
    pub(crate) effects: Mutex<Kept<audio_fx::Key, audio_fx::Chain>>,
    pub(crate) stretches: Mutex<Kept<stretch::Key, stretch::Chain>>,
}

impl MixStates {
    /// The one for every mix that has none of its own.
    pub(crate) fn shared() -> &'static Self {
        static SHARED: OnceLock<MixStates> = OnceLock::new();
        SHARED.get_or_init(|| Self {
            graphs: Mutex::new(Kept::limited(4, 64)),
            effects: Mutex::new(Kept::limited(4, 256)),
            // a clip's readers: playback, scrubs, a loudness pass, a nest used several times
            stretches: Mutex::new(Kept::limited(8, 256)),
        })
    }

    /// Mix the block `[start, start + frames)` at the Mix's width ([`mixer::mix_graph`]), going on
    /// from the block mixed before it with these states.
    pub fn mix(&self, project: &Project, seq: &Sequence, start: i64, frames: usize, sources: &dyn SourceProvider) -> AudioBuffer {
        let out = mix_graph_at(project, seq, start, frames, sources, None, Pass { states: self, ..Pass::default() });
        lock(&self.graphs).settle();
        lock(&self.effects).settle();
        lock(&self.stretches).settle();
        out
    }

    /// Read all the sound that [`Self::mix`] of the same block would, and mix none of it: the states
    /// stay as they are. Whether everything was there; if not, some of it is still loading
    /// ([`filmcraft_media::pending`]).
    ///
    /// A mix that runs over missing sound takes the silence into the states it leaves. So a caller
    /// that can wait asks first, and mixes once this says yes.
    pub fn loaded(&self, project: &Project, seq: &Sequence, start: i64, frames: usize, sources: &dyn SourceProvider) -> bool {
        let standing = Standing {
            graphs: Mutex::new(lock(&self.graphs).map(|g| g.latency)),
            effects: Mutex::new(lock(&self.effects).map(|c| c.latency)),
            stretches: Mutex::new(lock(&self.stretches).map(|c| *c)),
        };
        let pass = Pass { asks: Some(&standing), states: self, ..Pass::default() };
        let (_, deferred) = filmcraft_media::pending::watch(|| mix_graph_at(project, seq, start, frames, sources, None, pass));
        !deferred
    }
}

/// Where the states of a [`MixStates`] stand, and how far ahead of its output each reads. A question
/// ([`MixStates::loaded`]) takes these and puts them back as its mix does the states themselves, so
/// it finds one wherever the mix will and reads a pre-roll wherever the mix starts anew. That takes
/// both to read the tracks in one order, which they do in the browser, where media can still be
/// loading: it has a single thread.
#[derive(Default)]
pub(crate) struct Standing {
    pub graphs: Mutex<Kept<u64, usize>>,
    pub effects: Mutex<Kept<audio_fx::Key, usize>>,
    /// Only taken: where a read leaves the grains depends on the sound. One that goes on from another
    /// of its block is asked for as if it started anew, which reads all of that and more, and where
    /// that is too much for one read, as both.
    pub stretches: Mutex<Kept<stretch::Key, stretch::Chain>>,
}

/// States of one kind, by what they belong to: one for each reader (a nest used several times, a
/// clip and its handles in a fade), in the order they were left.
pub(crate) struct Kept<K, S> {
    states: HashMap<K, Vec<Left<S>>>,
    /// Counts the states left.
    clock: u64,
    /// The clock after the last block of a run ([`Self::settle`]).
    settled: u64,
    /// The most states of one key, and the most keys. A run of blocks has no limit: a state dropped
    /// in the middle of a block could be one that a later reader of that block goes on from.
    limits: Option<(usize, usize)>,
}

struct Left<S> {
    /// The sample a read starts at to go on from it.
    next: i64,
    when: u64,
    state: S,
}

impl<K, S> Default for Kept<K, S> {
    fn default() -> Self {
        Self { states: HashMap::new(), clock: 0, settled: 0, limits: None }
    }
}

impl<K: Clone + Eq + Hash, S> Kept<K, S> {
    pub fn limited(per_key: usize, keys: usize) -> Self {
        Self { limits: Some((per_key, keys)), ..Self::default() }
    }

    /// Takes out the state that a read of `key` from sample `start` goes on from. It is back only
    /// when that read [`put`](Self::put)s it, so no other goes on from it meanwhile.
    pub fn take(&mut self, key: &K, start: i64) -> Option<S> {
        let left = self.states.get_mut(key)?;
        let i = left.iter().position(|l| l.next == start)?;
        Some(left.remove(i).state)
    }

    /// The same with what `of` makes of each state.
    fn map<T>(&self, of: impl Fn(&S) -> T) -> Kept<K, T> {
        let left = |l: &Left<S>| Left { next: l.next, when: l.when, state: of(&l.state) };
        let states = self.states.iter().map(|(k, v)| (k.clone(), v.iter().map(left).collect())).collect();
        Kept { states, clock: self.clock, settled: self.settled, limits: self.limits }
    }

    /// Keeps `state` for the read of `key` that starts at `next`. Past the limits, the key's oldest
    /// goes, and the states of the key left longest ago: those of what plays now stay.
    pub fn put(&mut self, key: K, next: i64, state: S) {
        self.clock += 1;
        if self.limits.is_some_and(|(_, keys)| self.states.len() >= keys)
            && !self.states.contains_key(&key)
            && let Some(oldest) = self.states.iter().min_by_key(|(_, left)| left.last().map(|l| l.when)).map(|(k, _)| k.clone())
        {
            self.states.remove(&oldest);
        }
        let left = self.states.entry(key).or_default();
        left.push(Left { next, when: self.clock, state });
        if self.limits.is_some_and(|(per_key, _)| left.len() > per_key) {
            left.remove(0);
        }
    }

    /// [`put`](Self::put) for states of which only the newest at a sample is of use. One from an
    /// earlier block of a run stays: a reader of this block may still go on from it.
    pub fn put_only(&mut self, key: K, next: i64, state: S) {
        if let Some(left) = self.states.get_mut(&key) {
            left.retain(|l| l.next != next || l.when <= self.settled);
        }
        self.put(key, next, state);
    }

    /// Ends a block of a run: what an earlier block left and this one had no use for goes.
    fn settle(&mut self) {
        self.states.retain(|_, left| {
            left.retain(|l| l.when > self.settled);
            !left.is_empty()
        });
        self.settled = self.clock;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Full, it drops the states left longest ago, not all at once: a state dropped in the middle of
    /// playback starts anew and the sound changes there (a click).
    #[test]
    fn full_it_drops_only_what_was_left_longest_ago() {
        let mut k = Kept::limited(2, 3);
        for key in 0..3 {
            k.put(key, 10, key);
        }
        // key 0 plays on: it is read again before there are too many
        assert_eq!(k.take(&0, 10), Some(0));
        k.put(0, 20, 0);
        k.put(3, 10, 3);
        assert_eq!(k.states.len(), 3);
        assert_eq!((k.take(&0, 20), k.take(&1, 10), k.take(&3, 10)), (Some(0), None, Some(3)));
        for next in 0..3 {
            k.put(2, next, next);
        }
        assert_eq!((k.take(&2, 10), k.take(&2, 0), k.take(&2, 1), k.take(&2, 2)), (None, None, Some(1), Some(2)));
    }

    /// A read goes on only from a state that stands where it starts, and holds it while it runs.
    #[test]
    fn a_read_goes_on_only_from_a_state_at_its_start() {
        let mut k = Kept::limited(4, 4);
        k.put((), 10, 'a');
        k.put((), 50, 'b');
        k.put((), 10, 'c');
        assert_eq!(k.take(&(), 20), None);
        assert_eq!((k.take(&(), 10), k.take(&(), 10), k.take(&(), 10)), (Some('a'), Some('c'), None));
        k.put_only((), 50, 'd');
        assert_eq!((k.take(&(), 50), k.take(&(), 50)), (Some('d'), None), "the newer of the two");
    }

    /// In a run of blocks every state left by one block is there for the next, however many they are,
    /// until that one is over.
    #[test]
    fn a_run_keeps_what_its_last_block_left() {
        let mut k = Kept::default();
        for i in 0..100 {
            k.put(i % 2, i, i);
        }
        k.settle();
        k.put_only(0, 98, -1);
        assert_eq!((k.take(&0, 98), k.take(&1, 1), k.take(&1, 99)), (Some(98), Some(1), Some(99)));
        k.settle();
        assert_eq!((k.take(&0, 98), k.take(&0, 0)), (Some(-1), None));
    }
}
