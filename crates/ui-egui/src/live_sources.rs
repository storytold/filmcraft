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
    /// The document ([`Session::document_epoch`]) `pool` is of.
    document: u64,
    /// The snapshot [`Self::newest`] gave last.
    project: Arc<Project>,
    /// The items the last block read.
    playing: HashMap<ItemId, Playing>,
    /// The changed sources being opened away from the mix, each of which tells what it opened.
    opening: HashMap<Asked, Receiver<Option<SharedSource>>>,
}

/// An item, and the pool's key of the source it was asked for under ([`MediaPool::picture_key`]), which moves with every
/// change of the source.
type Asked = (ItemId, u64);

/// The source an item is heard from.
#[derive(Clone)]
struct Playing {
    /// The pool's key of it, or none where it is not the one asked for ([`open_source`]).
    key: Option<u64>,
    /// The pool may still come to have another source under the same key: this is the original for a proxy that is
    /// missing, or a slate, which gives way to the file where the picture was opening it at the same time and found it.
    stands_in: bool,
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
        session.publish_live();
        Self {
            pool: session.media.clone(),
            services: session.services.clone(),
            live: session.previews.live.clone(),
            document: session.document_epoch,
            project: session.project.clone(),
            playing: HashMap::new(),
            opening: HashMap::new(),
        }
    }

    /// The newest snapshot of the document the sound started in, or the last one that `has` what is playing.
    pub(crate) fn newest(&mut self, has: impl Fn(&Project) -> bool) -> Arc<Project> {
        if let Some(project) = self.live.project(self.document).filter(|p| has(p)) {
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
        for asked in closed.into_inner().unwrap_or_else(PoisonError::into_inner) {
            if !self.opening.contains_key(&asked)
                && let Some(told) = self.open(project, asked)
            {
                self.opening.insert(asked, told);
            }
        }
        mixed
    }

    /// The changed sources opened since the last block.
    fn opened(&mut self) -> HashMap<Asked, SharedSource> {
        let mut opened = HashMap::new();
        self.opening.retain(|asked, told| {
            // One still under way is kept. So is one that panicked, which never tells: its file is not tried again.
            let Ok(source) = told.try_recv() else { return true };
            opened.extend(source.map(|source| (*asked, source)));
            false
        });
        opened
    }

    /// Open the source `asked` for on a thread of its own: a file that never opens holds up no other. It tells of none
    /// where another one opened ([`open_source`]), so the one asked for is asked for again. Where the system
    /// has no thread to give, nothing opens, and the next block asks again.
    fn open(&self, project: &Arc<Project>, asked: Asked) -> Option<Receiver<Option<SharedSource>>> {
        let (tell, opened) = channel();
        let open = {
            let (pool, services, project) = (self.pool.clone(), self.services.clone(), project.clone());
            move || {
                // The item may have changed before this thread came round: its file is then no longer to be touched.
                let is_wanted = pool.picture_key(&project, asked.0) == Some(asked.1);
                let source = if is_wanted { open_source(&pool, &project, asked, &*services) } else { None };
                let _ = tell.send(source.filter(|(_, is_asked)| *is_asked).map(|(source, _)| source));
            }
        };
        // A browser has no threads. A file opened here there is not waited for: a read of bytes that are not there yet
        // asks for them and gives up.
        if cfg!(target_arch = "wasm32") {
            open();
        } else {
            std::thread::Builder::new().name("filmcraft-audio-open".into()).spawn(open).ok()?;
        }
        Some(opened)
    }
}

/// Open the source of the item asked for, as `project` names it, and tell whether it is the one asked for. It is not
/// where it stands in for one whose file is still being fetched, nor where the item changed again before it was open.
fn open_source(pool: &MediaPool, project: &Arc<Project>, (item, key): Asked, services: &dyn Services) -> Option<(SharedSource, bool)> {
    // a deferral marked before this open is not this open's
    let _ = pending::take();
    let source = pool.source_for(project, item, services)?;
    Some((source, !pending::take() && pool.picture_key(project, item) == Some(key)))
}

/// What one block reads its items through.
struct Block<'a> {
    pool: &'a MediaPool,
    services: &'a dyn Services,
    /// What the last block read.
    playing: &'a HashMap<ItemId, Playing>,
    project: &'a Arc<Project>,
    /// The changed sources opened since the last block.
    opened: HashMap<Asked, SharedSource>,
    /// The items read so far.
    read: Mutex<HashMap<ItemId, Playing>>,
    /// The changed sources that have to be opened first.
    closed: Mutex<Vec<Asked>>,
}

impl Block<'_> {
    fn made_offline(&self, item: ItemId) -> bool {
        self.project.resolve_media(item).is_some_and(|(_, media, _)| media.offline)
    }

    fn play(&self, item: ItemId) -> Option<Playing> {
        let key = self.pool.picture_key(self.project, item)?;
        let last = self.playing.get(&item);
        let before = last.and_then(Playing::before);
        let known = || last.into_iter().chain(&before);
        // One key names one source, even where the pool has another open of its file by now: the picture opens a changed
        // file too, and going over to its open would start the clip's effects again. One that stands in stays only until
        // the one asked for is open, and a missing file is not looked for in every block.
        if let Some(same) = known().find(|p| p.key == Some(key))
            && (!same.stands_in || self.pool.source_if_open(self.project, item).is_err())
        {
            return Some(same.clone());
        }
        let (source, is_asked) = match (self.pool.source_if_open(self.project, item), self.opened.get(&(item, key)), last) {
            (Ok(source), ..) => (source?, true),
            // What opened need not be what the pool has open now: it gives the original for a proxy that is missing.
            (Err(NotOpen), Some(opened), _) => (opened.clone(), true),
            (Err(NotOpen), None, Some(last)) if !self.made_offline(item) => {
                self.closed.lock().unwrap_or_else(PoisonError::into_inner).push((item, key));
                return Some(last.clone());
            }
            // An item not heard in the last block has nothing to play on from: its file opens here, as at every cut.
            // Media made offline has no file to wait for: it is silent at once.
            (Err(NotOpen), None, _) => open_source(self.pool, self.project, (item, key), self.services)?,
        };
        let key = is_asked.then_some(key);
        let is_open = |open: Option<SharedSource>| open.is_some_and(|open| Arc::ptr_eq(&open, &source));
        let stands_in = source.is_offline_slate() || !self.pool.source_if_open(self.project, item).is_ok_and(is_open);
        if let Some(same) = known().find(|p| Arc::ptr_eq(&p.source, &source)) {
            return Some(Playing { key, stands_in, ..same.clone() });
        }
        let changed = before
            .as_ref()
            .or(last)
            .cloned()
            .map(|before| Arc::new(Changed { source: source.clone(), before: Mutex::new(Some(before)), missed: AtomicBool::new(false) }));
        Some(Playing { key, stands_in, source, changed })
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
