//! The media that sound already playing reads, as the project changes under it.
//!
//! Scrubbing mixes in the device callback, and a browser mixes on the only thread it has: neither can wait for a file
//! to open, and one whose bytes are still being fetched is silent until they are there. So an item whose source changes
//! while it is heard (its proxy detached or gone stale, another file linked) plays on from the source it has until the
//! new one is open and has the samples asked for.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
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
    opening: Option<Opening>,
}

/// The source an item is heard from, and the pool's key of it ([`MediaPool::picture_key`]), which moves with every
/// change of the source.
#[derive(Clone)]
struct Playing {
    key: u64,
    source: SharedSource,
    /// The changed source that takes over, under its own key.
    next: Option<(u64, Arc<TakingOver>)>,
}

impl Playing {
    fn heard(&self) -> SharedSource {
        match &self.next {
            Some((_, next)) => next.clone(),
            None => self.source.clone(),
        }
    }

    /// This item after a block: a new source that had every sample the block asked for has taken over.
    fn after_block(self) -> Self {
        match self.next {
            Some((key, next)) if !next.missed.swap(false, Ordering::Relaxed) => Self { key, source: next.source.clone(), next: None },
            _ => self,
        }
    }
}

/// A changed source, with the one heard until it has the samples asked for.
struct TakingOver {
    source: SharedSource,
    playing: SharedSource,
    /// `playing` stood in for a read since the block began.
    missed: AtomicBool,
}

impl TakingOver {
    fn read(&self, read: impl Fn(&dyn MediaSource) -> filmcraft_media::Result<AudioBuffer>) -> filmcraft_media::Result<AudioBuffer> {
        // a deferral marked before this read is not this read's
        let _ = pending::take();
        let sound = read(&*self.source);
        if !pending::take() {
            return sound;
        }
        // Where the one playing can't be read either, staying with it keeps nothing.
        let Ok(kept) = read(&*self.playing) else { return sound };
        self.missed.store(true, Ordering::Relaxed);
        Ok(kept)
    }
}

impl MediaSource for TakingOver {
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

/// Changed sources being opened away from the mix.
struct Opening {
    items: Vec<(ItemId, u64)>,
    /// Told once they were all tried: whether their files could be read, or are still being fetched.
    done: Receiver<bool>,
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
        self.playing = read.into_inner().unwrap_or_else(PoisonError::into_inner).into_iter().map(|(item, p)| (item, p.after_block())).collect();
        let closed = closed.into_inner().unwrap_or_else(PoisonError::into_inner);
        if self.opening.is_none() && !closed.is_empty() {
            self.opening = Some(self.open(project, closed));
        }
        mixed
    }

    /// The changed sources whose opening ended since the last block. None of them has to be there now: a proxy that is
    /// missing never is, and the pool gives the original in its place.
    fn opened(&mut self) -> Vec<(ItemId, u64)> {
        let readable = match self.opening.as_ref().map(|o| o.done.try_recv()) {
            None | Some(Err(TryRecvError::Empty)) => return Vec::new(),
            Some(Ok(readable)) => readable,
            Some(Err(TryRecvError::Disconnected)) => true,
        };
        self.opening.take().filter(|_| readable).map(|o| o.items).unwrap_or_default()
    }

    /// Open the sources of `items`, as `project` names them, on a thread of its own.
    fn open(&self, project: &Arc<Project>, items: Vec<(ItemId, u64)>) -> Opening {
        let (tell, done) = channel();
        let open = {
            let (pool, services, project, items) = (self.pool.clone(), self.services.clone(), project.clone(), items.clone());
            move || {
                let _ = pending::take();
                for (item, _) in &items {
                    let _ = pool.source_for(&project, *item, &*services);
                }
                let _ = tell.send(!pending::take());
            }
        };
        // A browser has no threads. A file opened here there is not waited for: a read of bytes that are not there yet
        // asks for them and gives up.
        if std::thread::Builder::new().name("filmcraft-audio-open".into()).spawn(open.clone()).is_err() {
            open();
        }
        Opening { items, done }
    }
}

/// What one block reads its items through.
struct Block<'a> {
    pool: &'a MediaPool,
    services: &'a dyn Services,
    /// What the last block read.
    playing: &'a HashMap<ItemId, Playing>,
    project: &'a Arc<Project>,
    /// The changed sources tried since the last block.
    opened: Vec<(ItemId, u64)>,
    /// The items read so far.
    read: Mutex<HashMap<ItemId, Playing>>,
    /// The changed sources that have to be opened first.
    closed: Mutex<Vec<(ItemId, u64)>>,
}

impl Block<'_> {
    fn play(&self, item: ItemId) -> Option<Playing> {
        let key = self.pool.picture_key(self.project, item)?;
        let open = || self.pool.source_for(self.project, item, self.services);
        // An item not heard in the last block has nothing to play on from: its file opens here, as at every cut.
        let Some(before) = self.playing.get(&item).filter(|p| p.key != key) else { return Some(Playing { key, source: open()?, next: None }) };
        let source = match self.pool.source_if_open(self.project, item) {
            Ok(source) => source?,
            Err(NotOpen) if self.opened.contains(&(item, key)) => open()?,
            Err(NotOpen) => {
                self.closed.lock().unwrap_or_else(PoisonError::into_inner).push((item, key));
                return Some(before.clone());
            }
        };
        if Arc::ptr_eq(&source, &before.source) {
            return Some(Playing { key, source, next: None });
        }
        // Effects continue from block to block only while their source is the same one.
        let next = before.next.as_ref().map(|(_, next)| next).filter(|next| Arc::ptr_eq(&next.source, &source)).cloned();
        let next = next.unwrap_or_else(|| Arc::new(TakingOver { source, playing: before.source.clone(), missed: AtomicBool::new(false) }));
        Some(Playing { next: Some((key, next)), ..before.clone() })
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
