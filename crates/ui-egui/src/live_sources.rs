//! The media that sound already playing reads, as the project changes under it.
//!
//! Scrubbing mixes in the device callback, and a browser mixes on the only thread it has: neither can wait for a file
//! to open, and one whose bytes are still being fetched is silent until they are there. So an item whose source changes
//! while it is heard (its proxy detached or gone stale, another file linked) plays on from the source it has until the
//! new one is open and has the samples asked for.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_engine::media_pool::NotOpen;
use filmcraft_engine::{MediaPool, Services, Session};
use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaInfo, MediaSource, SharedSource, pending};
use filmcraft_project::{ItemId, Project};
use filmcraft_render::SourceProvider;
use filmcraft_render::mixer::LiveMix;

/// What one stream of sound reads its media through, from its first block to its last.
pub(crate) struct LiveSources {
    pool: Arc<MediaPool>,
    services: Arc<dyn Services>,
    live: Arc<LiveMix>,
    /// The snapshot [`Self::newest`] gave last.
    project: Arc<Project>,
    /// The items the last block read.
    playing: HashMap<ItemId, Playing>,
    /// Told of the changed sources being opened away from the mix, once they were all tried.
    opening: Option<Receiver<Vec<Opened>>>,
}

/// An item's changed source, open, and the key it was asked for under.
type Opened = (ItemId, u64, SharedSource);

/// The source an item is heard from, and the pool's key of it ([`MediaPool::picture_key`]), which moves with every
/// change of the source.
#[derive(Clone)]
struct Playing {
    key: u64,
    source: SharedSource,
    /// What a source that came by a change is read through, from its first block to its last: a clip's effects start
    /// afresh with every other one.
    changed: Option<Arc<Changed>>,
}

impl Playing {
    fn heard(&self) -> SharedSource {
        match &self.changed {
            Some(changed) => changed.clone(),
            None => self.source.clone(),
        }
    }

    /// What this one takes over from, while it still does.
    fn before(&self) -> Option<Playing> {
        self.changed.as_ref()?.before.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// A changed source, with the one heard until it has the samples asked for.
struct Changed {
    source: SharedSource,
    before: Mutex<Option<Playing>>,
    /// The one before stood in for a read since the block began.
    missed: AtomicBool,
}

impl Changed {
    fn read(&self, read: impl Fn(&dyn MediaSource) -> filmcraft_media::Result<AudioBuffer>) -> filmcraft_media::Result<AudioBuffer> {
        let before = self.before.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(Playing::heard);
        let Some(before) = before else { return read(&*self.source) };
        // a deferral marked before this read is not this read's
        let _ = pending::take();
        let sound = read(&*self.source);
        if !pending::take() {
            return sound;
        }
        // Where the one before can't be read either, staying with it keeps nothing.
        let Ok(kept) = read(&*before) else { return sound };
        self.missed.store(true, Ordering::Relaxed);
        Ok(kept)
    }

    /// The block ended: with every sample it asked for, this source has taken over.
    fn end_block(&self) {
        if !self.missed.swap(false, Ordering::Relaxed) {
            *self.before.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
    }
}

impl MediaSource for Changed {
    fn info(&self) -> &MediaInfo {
        self.source.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        self.source.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.read(|s| s.audio(start, frames, sample_rate))
    }
    fn audio_info(&self) -> Option<&AudioStreamInfo> {
        self.source.audio_info()
    }
    fn is_offline_slate(&self) -> bool {
        self.source.is_offline_slate()
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.read(|s| s.audio_stream(stream, start, frames, sample_rate))
    }
}

impl LiveSources {
    pub(crate) fn new(session: &Session) -> Self {
        let live = session.previews.live.clone();
        live.publish_project(session.project.clone());
        Self { pool: session.media.clone(), services: session.services.clone(), live, project: session.project.clone(), playing: HashMap::new(), opening: None }
    }

    /// The newest project snapshot, or the last one that `has` what is playing.
    pub(crate) fn newest(&mut self, has: impl Fn(&Project) -> bool) -> Arc<Project> {
        if let Some(project) = self.live.project().filter(|p| has(p)) {
            self.project = project;
        }
        self.project.clone()
    }

    /// Mix one block of `project` with the sources it gives `mix`.
    pub(crate) fn mix<T>(&mut self, project: &Arc<Project>, mix: impl FnOnce(&dyn SourceProvider) -> T) -> T {
        let opened = self.opened();
        let block =
            Block { pool: &self.pool, services: &*self.services, playing: &self.playing, project, opened, read: Mutex::default(), closed: Mutex::default() };
        let mixed = mix(&block);
        let Block { read, closed, .. } = block;
        self.playing = read.into_inner().unwrap_or_else(PoisonError::into_inner);
        self.playing.values().filter_map(|p| p.changed.as_ref()).for_each(|changed| changed.end_block());
        let closed = closed.into_inner().unwrap_or_else(PoisonError::into_inner);
        if self.opening.is_none() && !closed.is_empty() {
            self.opening = Some(self.open(project, closed));
        }
        mixed
    }

    /// The changed sources opened since the last block.
    fn opened(&mut self) -> Vec<Opened> {
        // An opening that panicked tells nothing and is kept: its file is not tried again, in this mix or beside it.
        let Some(Ok(opened)) = self.opening.as_ref().map(Receiver::try_recv) else { return Vec::new() };
        self.opening = None;
        opened
    }

    /// Open the sources of `items`, as `project` names them, on a thread of its own.
    fn open(&self, project: &Arc<Project>, items: Vec<(ItemId, u64)>) -> Receiver<Vec<Opened>> {
        let (tell, opened) = channel();
        let open = {
            let (pool, services, project) = (self.pool.clone(), self.services.clone(), project.clone());
            move || {
                let open = |(item, key)| {
                    let _ = pending::take();
                    let source = pool.source_for(&project, item, &*services)?;
                    // one still being fetched is asked for again
                    (!pending::take()).then_some((item, key, source))
                };
                let _ = tell.send(items.into_iter().filter_map(open).collect());
            }
        };
        // A browser has no threads. A file opened here there is not waited for: a read of bytes that are not there yet
        // asks for them and gives up.
        if std::thread::Builder::new().name("filmcraft-audio-open".into()).spawn(open.clone()).is_err() {
            open();
        }
        opened
    }
}

/// What one block reads its items through.
struct Block<'a> {
    pool: &'a MediaPool,
    services: &'a dyn Services,
    /// What the last block read.
    playing: &'a HashMap<ItemId, Playing>,
    project: &'a Arc<Project>,
    /// The changed sources opened since the last block.
    opened: Vec<Opened>,
    /// The items read so far.
    read: Mutex<HashMap<ItemId, Playing>>,
    /// The changed sources that have to be opened first.
    closed: Mutex<Vec<(ItemId, u64)>>,
}

impl Block<'_> {
    fn play(&self, item: ItemId) -> Option<Playing> {
        let key = self.pool.picture_key(self.project, item)?;
        let last = self.playing.get(&item);
        let before = last.and_then(Playing::before);
        let known = || last.into_iter().chain(&before);
        let source = match self.pool.source_if_open(self.project, item) {
            Ok(source) => source?,
            Err(NotOpen) => match (known().find(|p| p.key == key), last) {
                // Its proxy could not be opened, and is not looked for again in every block.
                (Some(same), _) if !same.source.is_offline_slate() => return Some(same.clone()),
                // What opened need not be what the pool has open now: it gives the original for a proxy that is missing.
                (None, Some(last)) => match self.opened.iter().find(|(opened, under, _)| (*opened, *under) == (item, key)) {
                    Some((.., source)) => source.clone(),
                    None => {
                        self.closed.lock().unwrap_or_else(PoisonError::into_inner).push((item, key));
                        return Some(last.clone());
                    }
                },
                // An item not heard in the last block has nothing to play on from: its file opens here, as at every
                // cut. So does one heard as the slate, which stands in for a file that is still being fetched.
                _ => self.pool.source_for(self.project, item, self.services)?,
            },
        };
        if let Some(same) = known().find(|p| Arc::ptr_eq(&p.source, &source)) {
            return Some(Playing { key, ..same.clone() });
        }
        let changed = before
            .as_ref()
            .or(last)
            .cloned()
            .map(|before| Arc::new(Changed { source: source.clone(), before: Mutex::new(Some(before)), missed: AtomicBool::new(false) }));
        Some(Playing { key, source, changed })
    }
}

impl SourceProvider for Block<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        let read = || self.read.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(playing) = read().get(&item) {
            return Some(playing.heard());
        }
        let playing = self.play(item)?;
        Some(read().entry(item).or_insert(playing).heard())
    }
}
