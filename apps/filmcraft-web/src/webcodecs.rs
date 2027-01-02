//! WebCodecs (hardware) video decoding for MP4/MOV, with our own decoders as the fallback.
//!
//! WebCodecs decodes asynchronously, and our [`VideoDecoder`] trait is synchronous, so the
//! WebCodecs path plugs in one level up, as a media source: [`reader_opener`] (registered ahead of
//! the built-in openers with `filmcraft_codecs::register_reader_opener`) opens H.264, HEVC, VP9 and
//! AV1 MP4/MOV files as a [`WcSource`]. Its audio and media info come from our own
//! [`filmcraft_codecs::Mp4Source`]; its video frames from a browser `VideoDecoder`:
//!
//! - A frame request finds the frame in the decoded-frame cache, or (re)starts a decode session at
//!   the sample's sync sample, feeds samples up to a little past it (read through the Blob chunk
//!   cache), marks the request [`filmcraft_media::pending`] and returns; the frame server retries
//!   the job on a later frame, when the decoder's output callback has delivered the picture.
//! - A session that has not delivered the frame it was started for is not restarted by other
//!   requests (thumbnails and the monitor would otherwise keep resetting each other).
//! - Native YUV planes feed the desktop frame/compositor contract. Unsupported browser formats or geometry use Canvas RGBA.
//! - Any decoder error or unsupported configuration switches the source to our decoder.
//!
//! `?nowebcodecs` disables it. Support is probed at start-up with `VideoDecoder.isConfigSupported`.
//!
//! [`VideoDecoder`]: filmcraft_codecs::VideoDecoder

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use filmcraft_codecs::MAX_SAMPLE_BYTES;
use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_isobmff::{CodecConfig, Mp4File};
use filmcraft_media::{FrameRequest, MediaError, MediaInfo, MediaSource, SharedReader, SharedSource};
use filmcraft_time::Tick;
use serde_json::json;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

mod pictures;
mod pixels;
use pictures::{Attempt, Picture};

#[derive(Default)]
struct Transfers {
    native: u64,
    canvas: u64,
    closed: u64,
    stale: u64,
    bytes: u64,
    native_ms: f64,
    canvas_ms: f64,
    reasons: BTreeMap<&'static str, u64>,
}

/// Decoded frames kept per source.
const CACHE_FRAMES: usize = 40;
/// Chunks allowed in the decoder's queue before feeding pauses.
const MAX_QUEUE: u32 = 24;
/// A session that delivered nothing for this long may be restarted by another request.
const STALE_MS: f64 = 2000.0;

/// Bytes of the sample at `offset`..`offset + size` in a source of `len` bytes: refused before any
/// buffer is allocated when the sample lies outside the source or exceeds [`MAX_SAMPLE_BYTES`].
fn sample_len(offset: u64, size: u32, len: u64) -> std::io::Result<usize> {
    let size = u64::from(size);
    if size > MAX_SAMPLE_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "MP4 sample larger than any picture"));
    }
    if offset.checked_add(size).is_none_or(|end| end > len) {
        return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "MP4 sample runs past the end of the file"));
    }
    usize::try_from(size).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "MP4 sample too large"))
}

thread_local! {
    /// Codec families the browser decodes ("avc", "hevc", "vp9", "av1").
    static SUPPORTED: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    static SESSIONS: RefCell<HashMap<u32, Session>> = RefCell::new(HashMap::new());
    static NEXT_ID: Cell<u32> = const { Cell::new(1) };
    static CANVAS: RefCell<Option<(web_sys::OffscreenCanvas, web_sys::OffscreenCanvasRenderingContext2d)>> = const { RefCell::new(None) };
    static DECODED: Cell<u64> = const { Cell::new(0) };
    static FALLBACKS: Cell<u64> = const { Cell::new(0) };
    static SOURCES: Cell<u64> = const { Cell::new(0) };
    static TRANSFERS: RefCell<Transfers> = RefCell::new(Transfers::default());
}

thread_local! {
    /// Monotonic browser clock. `Date::now()` is wall time and can move backwards across NTP or
    /// suspend/resume; codec idle/staleness accounting must not.
    static CLOCK: web_time::Instant = web_time::Instant::now();
}

/// Milliseconds from a monotonic browser clock; codec idle and staleness accounting must never use wall time.
fn now_ms() -> f64 {
    CLOCK.with(|clock| clock.elapsed().as_secs_f64() * 1000.0)
}

fn get(o: &JsValue, k: &str) -> JsValue {
    js_sys::Reflect::get(o, &k.into()).unwrap_or(JsValue::UNDEFINED)
}

fn call(o: &JsValue, method: &str, args: &[&JsValue]) -> Result<JsValue, JsValue> {
    let f: js_sys::Function = get(o, method).dyn_into()?;
    let a = js_sys::Array::new();
    for x in args {
        a.push(x);
    }
    f.apply(o, &a)
}

fn ctor(name: &str) -> Option<js_sys::Function> {
    get(&js_sys::global(), name).dyn_into().ok()
}

fn obj(pairs: &[(&str, JsValue)]) -> JsValue {
    let o = js_sys::Object::new();
    for (k, v) in pairs {
        let _ = js_sys::Reflect::set(&o, &(*k).into(), v);
    }
    o.into()
}

/// WebCodecs codec string and decoder `description` for a sample entry.
pub fn codec_string(c: &CodecConfig, fourcc: &str) -> Option<(&'static str, String, Option<Vec<u8>>)> {
    match c {
        CodecConfig::Avc(a) => Some(("avc", format!("avc1.{:02x}{:02x}{:02x}", a.profile, a.compatibility, a.level), Some(a.to_bytes()))),
        CodecConfig::Hevc(h) => {
            let space = ["", "A", "B", "C"][(h.general_profile_space & 3) as usize];
            let compat = h.general_profile_compatibility_flags.reverse_bits();
            let mut s = format!(
                "{}.{space}{}.{compat:x}.{}{}",
                if fourcc == "hev1" { "hev1" } else { "hvc1" },
                h.general_profile_idc,
                if h.general_tier_flag { 'H' } else { 'L' },
                h.general_level_idc
            );
            let bytes = h.general_constraint_indicator_flags.to_be_bytes();
            let cons = &bytes[2..8];
            let last = cons.iter().rposition(|b| *b != 0);
            if let Some(l) = last {
                for b in &cons[..=l] {
                    s.push_str(&format!(".{b:x}"));
                }
            }
            Some(("hevc", s, Some(h.to_bytes())))
        }
        CodecConfig::Vp9(v) => Some(("vp9", format!("vp09.{:02}.{:02}.{:02}", v.profile, v.level, v.bit_depth.max(8)), None)),
        CodecConfig::Av1(a) => {
            let depth = if a.twelve_bit {
                12
            } else if a.high_bitdepth {
                10
            } else {
                8
            };
            Some(("av1", format!("av01.{}.{:02}{}.{depth:02}", a.seq_profile, a.seq_level_idx_0, if a.seq_tier_0 { 'H' } else { 'M' }), Some(a.to_bytes())))
        }
        _ => None,
    }
}

/// Probe which codec families the browser decodes (sets `filmcraft.info().webcodecs`).
pub async fn probe() {
    let Some(vd) = ctor("VideoDecoder") else {
        crate::set_info("webcodecs", json!(false));
        return;
    };
    if web_sys::window().and_then(|w| w.location().search().ok()).is_some_and(|s| s.contains("nowebcodecs")) {
        crate::set_info("webcodecs", json!("disabled"));
        return;
    }
    let mut ok = Vec::new();
    for (family, codec) in [("avc", "avc1.640028"), ("hevc", "hvc1.1.6.L120.90"), ("vp9", "vp09.00.40.08"), ("av1", "av01.0.08M.08")] {
        let cfg = obj(&[("codec", codec.into()), ("codedWidth", 1920.into()), ("codedHeight", 1080.into())]);
        let p = match call(&vd, "isConfigSupported", &[&cfg]).and_then(|p| p.dyn_into::<js_sys::Promise>()) {
            Ok(p) => p,
            Err(e) => {
                log::warn!("{}", crate::fs::js_failure(&format!("WebCodecs isConfigSupported({family})"), &e));
                continue;
            }
        };
        if let Ok(r) = JsFuture::from(p).await
            && get(&r, "supported").as_bool() == Some(true)
        {
            ok.push(family);
        }
    }
    crate::set_info("webcodecs", json!(ok));
    SUPPORTED.with(|s| *s.borrow_mut() = ok);
}

/// Register the WebCodecs opener (when the browser decodes anything).
pub fn install() {
    if SUPPORTED.with(|s| !s.borrow().is_empty()) {
        filmcraft_codecs::register_reader_opener(reader_opener);
    }
}

/// Live counters for `filmcraft.info()`.
pub fn stats() -> serde_json::Value {
    let sessions: Vec<serde_json::Value> = SESSIONS.with(|ss| {
        ss.borrow()
            .iter()
            .map(|(id, s)| {
                json!({"id": id, "start": s.start, "next": s.next, "target": s.target.map_or(i64::MIN, |(_, pts)| pts), "needsKey": s.needs_key, "flushing": s.flushing.get(),
                    "errored": s.errored.get(), "queue": s.queue(), "copies": s.copying.get(), "idleMs": now_ms() - s.last_output.get()})
            })
            .collect()
    });
    let transfers = TRANSFERS.with(|s| {
        let s = s.borrow();
        json!({"nativeFrames":s.native,"canvasFrames":s.canvas,"closedFrames":s.closed,"staleFrames":s.stale,"nativeBytes":s.bytes,"nativeMs":s.native_ms,"canvasMs":s.canvas_ms,"canvasReasons":s.reasons})
    });
    json!({"sources": SOURCES.with(Cell::get), "framesDecoded": DECODED.with(Cell::get), "fallbacks": FALLBACKS.with(Cell::get), "sessions": sessions,"transfers":transfers})
}

/// A [`SharedReader`] as the demuxer's byte source.
struct ReaderSrc(SharedReader);

impl filmcraft_isobmff::ByteSource for ReaderSrc {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.0.read_at(offset, buf)
    }
}

/// MP4/MOV with a WebCodecs-decodable video track → [`WcSource`].
pub fn reader_opener(name: &str, head: &[u8], reader: &SharedReader) -> Option<Result<SharedSource, MediaError>> {
    if !filmcraft_codecs::mp4::sniff(head) {
        return None;
    }
    let inner = match filmcraft_codecs::Mp4Source::open_reader(name, reader.clone()) {
        Ok(s) => s,
        Err(e) => return Some(Err(e.into())),
    };
    // the track Mp4Source plays: it passes over one the file was cut short of
    let played = inner.video_track();
    let inner: SharedSource = Arc::new(inner);
    let file = match filmcraft_isobmff::open(ReaderSrc(reader.clone())) {
        Ok(f) => f,
        Err(_) => return Some(Ok(inner)),
    };
    let Some(track) = played else { return Some(Ok(inner)) };
    // the description the samples name for their decoder, as Mp4Source makes its decoder from —
    // not necessarily the first in the file
    let Some(entry) = file.tracks.get(track).and_then(|t| t.decoded_entry()) else { return Some(Ok(inner)) };
    let fourcc = entry.format.to_string();
    let Some((family, codec, description)) = codec_string(&entry.codec, &fourcc) else { return Some(Ok(inner)) };
    if !SUPPORTED.with(|s| s.borrow().contains(&family)) {
        return Some(Ok(inner));
    }
    let info = inner.info().clone();
    // the decoder wants the stored coded picture size; `info` reports the display size after the
    // track's rotation and clean aperture, so read the size before the aperture is cut
    let rotation = file.tracks[track].display_rotation().unwrap_or(0);
    let (w, h) = match filmcraft_codecs::hw::NalStreamInfo::from_entry(entry) {
        Some(Ok(stream)) if stream.crop.2 > 0 && stream.crop.3 > 0 => (stream.crop.2, stream.crop.3),
        _ => entry
            .video
            .as_ref()
            .filter(|v| v.width > 0 && v.height > 0)
            .map(|v| (v.width as u32, v.height as u32))
            .unwrap_or_else(|| info.video.as_ref().map(|v| if rotation % 2 == 1 { (v.height, v.width) } else { (v.width, v.height) }).unwrap_or((0, 0))),
    };
    let id = NEXT_ID.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    });
    SOURCES.with(|c| c.set(c.get() + 1));
    log::info!("{name}: video decoded with WebCodecs ({codec})");
    let color = info.video.as_ref().map(|v| v.color).unwrap_or_default();
    let par = info.video.as_ref().map(|v| if rotation % 2 == 1 { (v.par.1, v.par.0) } else { v.par }).unwrap_or((1, 1));
    Some(Ok(Arc::new(WcSource {
        inner,
        info,
        reader: reader.clone(),
        file,
        track,
        id,
        config: Config { codec, description, width: w, height: h, rotation, color, par },
        state: Mutex::new(Cache::default()),
    })))
}

#[derive(Clone)]
struct Config {
    codec: String,
    description: Option<Vec<u8>>,
    width: u32,
    height: u32,
    /// Clockwise quarter turns from the track matrix, applied by `video_frame` or left to the caller
    /// (`video_frame_unturned`); the cached pictures are as decoded.
    rotation: u8,
    color: filmcraft_color::ColorInfo,
    par: (u32, u32),
}

#[derive(Default)]
struct Cache {
    frames: BTreeMap<i64, Picture<Arc<VideoFrame>>>,
    failed: bool,
}

/// The browser decoder of one source (UI thread only; JS objects are not `Send`).
struct Session {
    decoder: JsValue,
    /// Sync sample the session started at, next sample to feed.
    start: usize,
    next: usize,
    /// The decoder must restart at a key frame (new, or after a flush).
    needs_key: bool,
    flushing: Rc<Cell<bool>>,
    errored: Rc<Cell<bool>>,
    /// Sample index and presentation time this session is working toward.
    target: Option<(usize, i64)>,
    last_output: Rc<Cell<f64>>,
    /// Highest presentation time output since the session (re)started.
    out_max: Rc<Cell<i64>>,
    out: Rc<RefCell<Vec<(i64, VideoFrame)>>>,
    copying: Rc<Cell<u32>>,
    generation: Rc<Cell<u64>>,
    alive: Rc<Cell<bool>>,
    _closures: (Closure<dyn FnMut(JsValue)>, Closure<dyn FnMut(JsValue)>),
}

/// Draw a WebCodecs `VideoFrame` and read it back as RGBA.
fn to_rgba(frame: &JsValue) -> Option<VideoFrame> {
    let w = get(frame, "displayWidth").as_f64()? as u32;
    let h = get(frame, "displayHeight").as_f64()? as u32;
    CANVAS.with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            let canvas = web_sys::OffscreenCanvas::new(w.max(1), h.max(1)).ok()?;
            let opts = obj(&[("willReadFrequently", true.into())]);
            let ctx = canvas.get_context_with_context_options("2d", &opts).ok()??.dyn_into::<web_sys::OffscreenCanvasRenderingContext2d>().ok()?;
            *c = Some((canvas, ctx));
        }
        let (canvas, ctx) = c.as_ref()?;
        if canvas.width() != w || canvas.height() != h {
            canvas.set_width(w);
            canvas.set_height(h);
        }
        if let Err(e) = call(ctx, "drawImage", &[frame, &0.into(), &0.into(), &w.into(), &h.into()]) {
            log::debug!("{}", crate::fs::js_failure("WebCodecs frame readback", &e));
            return None;
        }
        let img = match ctx.get_image_data(0.0, 0.0, w as f64, h as f64) {
            Ok(img) => img,
            Err(e) => {
                log::debug!("{}", crate::fs::js_failure("WebCodecs frame pixel read", &e));
                return None;
            }
        };
        Some(VideoFrame::rgba8(w, h, img.data().0))
    })
}

impl Session {
    fn new(cfg: &Config) -> Result<Session, JsValue> {
        let vd = ctor("VideoDecoder").ok_or("no VideoDecoder")?;
        let out: Rc<RefCell<Vec<(i64, VideoFrame)>>> = Rc::default();
        let errored = Rc::new(Cell::new(false));
        let last_output = Rc::new(Cell::new(now_ms()));
        let out_max = Rc::new(Cell::new(i64::MIN));
        let copying = Rc::new(Cell::new(0u32));
        let generation = Rc::new(Cell::new(0u64));
        let alive = Rc::new(Cell::new(true));
        let (o, lo, om) = (out.clone(), last_output.clone(), out_max.clone());
        let (copies, epoch, active, config, errors) = (copying.clone(), generation.clone(), alive.clone(), cfg.clone(), errored.clone());
        let on_output = Closure::<dyn FnMut(JsValue)>::new(move |frame: JsValue| {
            let ts = get(&frame, "timestamp").as_f64().unwrap_or(0.0) as i64;
            let expected = epoch.get();
            let (o, lo, om, copies, epoch, active, config, errors) =
                (o.clone(), lo.clone(), om.clone(), copies.clone(), epoch.clone(), active.clone(), config.clone(), errors.clone());
            copies.set(copies.get().saturating_add(1));
            wasm_bindgen_futures::spawn_local(async move {
                let begin = now_ms();
                let converted = match pixels::read(&frame, &config).await {
                    Ok((f, bytes)) => {
                        TRANSFERS.with(|s| {
                            let mut s = s.borrow_mut();
                            s.native = s.native.saturating_add(1);
                            s.bytes = s.bytes.saturating_add(bytes as u64);
                            s.native_ms += now_ms() - begin;
                        });
                        Some(f)
                    }
                    Err(reason) => {
                        let begin = now_ms();
                        let f = to_rgba(&frame);
                        TRANSFERS.with(|s| {
                            let mut s = s.borrow_mut();
                            s.canvas = s.canvas.saturating_add(1);
                            s.canvas_ms += now_ms() - begin;
                            let count = s.reasons.entry(reason).or_default();
                            *count = count.saturating_add(1);
                        });
                        f
                    }
                };
                if let Err(e) = call(&frame, "close", &[]) {
                    log::debug!("{}", crate::fs::js_failure("WebCodecs frame close", &e));
                }
                copies.set(copies.get().saturating_sub(1));
                TRANSFERS.with(|s| {
                    let mut s = s.borrow_mut();
                    s.closed = s.closed.saturating_add(1);
                });
                if !active.get() || epoch.get() != expected {
                    TRANSFERS.with(|s| {
                        let mut s = s.borrow_mut();
                        s.stale = s.stale.saturating_add(1);
                    });
                    return;
                }
                if let Some(f) = converted {
                    o.borrow_mut().push((ts, f));
                    om.set(om.get().max(ts));
                    DECODED.with(|c| c.set(c.get().saturating_add(1)));
                } else {
                    errors.set(true);
                }
                lo.set(now_ms());
                crate::repaint();
            });
        });
        let e = errored.clone();
        let on_error = Closure::<dyn FnMut(JsValue)>::new(move |err: JsValue| {
            log::warn!("WebCodecs decoder error: {err:?}");
            e.set(true);
            crate::repaint();
        });
        let init = obj(&[("output", on_output.as_ref().clone()), ("error", on_error.as_ref().clone())]);
        let decoder = js_sys::Reflect::construct(&vd, &js_sys::Array::of1(&init))?;
        let s = Session {
            decoder,
            start: 0,
            next: 0,
            needs_key: true,
            flushing: Rc::new(Cell::new(false)),
            errored,
            target: None,
            last_output,
            out_max,
            out,
            copying,
            generation,
            alive,
            _closures: (on_output, on_error),
        };
        s.configure(cfg)?;
        Ok(s)
    }

    fn configure(&self, cfg: &Config) -> Result<(), JsValue> {
        let mut pairs = vec![
            ("codec", JsValue::from_str(&cfg.codec)),
            ("codedWidth", cfg.width.into()),
            ("codedHeight", cfg.height.into()),
            ("optimizeForLatency", true.into()),
        ];
        if let Some(d) = &cfg.description {
            pairs.push(("description", js_sys::Uint8Array::from(&d[..]).into()));
        }
        call(&self.decoder, "configure", &[&obj(&pairs)]).map(|_| ())
    }

    fn queue(&self) -> u32 {
        get(&self.decoder, "decodeQueueSize").as_f64().unwrap_or(0.0) as u32
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.alive.set(false);
        self.generation.set(self.generation.get().wrapping_add(1));
        if let Err(e) = call(&self.decoder, "close", &[]) {
            log::warn!("{}", crate::fs::js_failure("WebCodecs decoder close", &e));
        }
    }
}

/// An MP4/MOV source whose video is decoded by the browser.
pub struct WcSource {
    inner: SharedSource,
    info: MediaInfo,
    reader: SharedReader,
    file: Mp4File,
    track: usize,
    id: u32,
    config: Config,
    state: Mutex<Cache>,
}

enum Drive {
    /// Work is under way (or bytes are loading): retry later.
    Waiting,
    /// Missing source bytes cannot be repaired by switching decoders.
    ReadError(std::io::Error),
    /// The decoder failed: use our own.
    Failed,
}

impl WcSource {
    /// Cut a browser-decoded picture to the container's clean aperture as `Mp4Source` does. Coded
    /// reads use the field-aligned aperture; `None` refuses a picture whose size or result does not
    /// match the aperture instead of handing over an uncut picture.
    fn cut_aperture(&self, f: Arc<VideoFrame>) -> Option<Arc<VideoFrame>> {
        let aperture = self.file.tracks.get(self.track).and_then(|t| t.decoded_entry()).and_then(|e| e.video.as_ref()).and_then(|v| v.clean_aperture.as_ref());
        let Some(aperture) = aperture else { return Some(f) };
        if (f.width, f.height) != (self.config.width, self.config.height) {
            return None;
        }
        let region = if filmcraft_media::coded::is_active() {
            filmcraft_codecs::mp4::coded_clean_aperture_region(aperture, (f.width, f.height))
        } else {
            filmcraft_codecs::mp4::clean_aperture_region(aperture, (f.width, f.height))
        };
        let Some(r) = region else { return Some(f) };
        if r.w == 0 || r.h == 0 || r.x + r.w > f.width as usize || r.y + r.h > f.height as usize {
            return None;
        }
        let out = f.cropped(r);
        ((out.width as usize, out.height as usize) == (r.w, r.h)).then_some(Arc::new(out))
    }

    /// Decode through the browser decoder, falling back to FilmCraft's decoder on failure.
    fn browser_unturned(&self, req: FrameRequest) -> Result<(Arc<VideoFrame>, u8), MediaError> {
        let mut c = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if c.failed {
            drop(c);
            return self.inner.video_frame_unturned(req);
        }
        let t = &self.file.tracks[self.track];
        let n = t.samples.len();
        // nearest, as `Mp4Source` looks frames up (sample times are rounded to the timescale)
        let target = req.time.max(Tick::ZERO).to_rational_round(1, t.timescale.max(1) as i64);
        let i = t.sample_at_presentation_time(target).unwrap_or(n - 1).min(n - 1);
        let want = t.samples[i].pts;
        self.collect(&mut c, want);
        let answer = |f: &Picture<Arc<VideoFrame>>| f.answer().ok_or_else(|| MediaError::Decode("frame not produced".into()));
        if let Some(f) = c.frames.get(&want) {
            let f = answer(f)?;
            if let Some(f) = self.cut_aperture(f) {
                return Ok((f, self.config.rotation));
            }
            log::warn!("{}: WebCodecs clean aperture mismatch, using FilmCraft's decoder", self.info.name);
            FALLBACKS.with(|f| f.set(f.get() + 1));
            c.failed = true;
            drop(c);
            return self.inner.video_frame_unturned(req);
        }
        match self.drive(i, want) {
            Drive::ReadError(e) => Err(MediaError::Io(format!("{}: {e}", self.info.name))),
            Drive::Waiting => {
                self.collect(&mut c, want);
                if let Some(f) = c.frames.get(&want) {
                    let f = answer(f)?;
                    if let Some(f) = self.cut_aperture(f) {
                        return Ok((f, self.config.rotation));
                    }
                    log::warn!("{}: WebCodecs clean aperture mismatch, using FilmCraft's decoder", self.info.name);
                    FALLBACKS.with(|f| f.set(f.get() + 1));
                    c.failed = true;
                    drop(c);
                    return self.inner.video_frame_unturned(req);
                }
                filmcraft_media::pending::mark();
                Err(MediaError::Decode("WebCodecs: decoding".into()))
            }
            Drive::Failed => {
                log::warn!("{}: WebCodecs failed, using FilmCraft's decoder", self.info.name);
                FALLBACKS.with(|f| f.set(f.get() + 1));
                c.failed = true;
                drop(c);
                self.inner.video_frame_unturned(req)
            }
        }
    }

    /// Make progress towards sample `i` (presentation `want`).
    fn drive(&self, i: usize, want: i64) -> Drive {
        let t = &self.file.tracks[self.track];
        let n = t.samples.len();
        SESSIONS.with(|ss| {
            let mut ss = ss.borrow_mut();
            let s = match ss.entry(self.id) {
                std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                std::collections::hash_map::Entry::Vacant(v) => match Session::new(&self.config) {
                    Ok(s) => v.insert(s),
                    Err(e) => {
                        log::warn!("WebCodecs: {e:?}");
                        return Drive::Failed;
                    }
                },
            };
            if s.errored.get() {
                return Drive::Failed;
            }
            if s.flushing.get() {
                return Drive::Waiting;
            }
            let key = t.sync_sample_before(i);
            // The session reaches the frame by feeding on: it has not output it yet (a frame it
            // already output but the cache dropped needs a restart).
            let covers = !s.needs_key && s.start <= i && key <= s.next && (i >= s.next || want > s.out_max.get());
            if !covers {
                // Don't interrupt a session that is still working towards its own frame, unless it
                // has gone quiet for STALE_MS (a copyTo that never settles must not wedge it).
                let fresh = now_ms() - s.last_output.get() < STALE_MS;
                let busy = fresh && (s.copying.get() > 0 || (!s.needs_key && s.target.is_some_and(|(_, pts)| s.out_max.get() < pts)));
                if busy {
                    return Drive::Waiting;
                }
                if !s.needs_key || s.next > 0 {
                    s.generation.set(s.generation.get().wrapping_add(1));
                    if let Err(e) = call(&s.decoder, "reset", &[]) {
                        log::debug!("{}", crate::fs::js_failure("WebCodecs decoder reset", &e));
                    }
                    if s.configure(&self.config).is_err() {
                        return Drive::Failed;
                    }
                }
                s.out.borrow_mut().clear();
                s.start = key;
                s.next = key;
                s.needs_key = false;
                s.target = Some((i, want));
                s.out_max.set(i64::MIN);
                s.last_output.set(now_ms());
            } else if s.target.is_none() {
                s.target = Some((i, want));
            }
            let waiting = s.queue() == 0 && s.copying.get() == 0 && s.out_max.get() < want;
            let end = pictures::feed_end(i, s.next, n, waiting);
            while s.next < end && s.queue().saturating_add(s.copying.get()) < MAX_QUEUE {
                let smp = &t.samples[s.next];
                // the sample table is the file's claim: check it against the bytes that exist first
                let size = match sample_len(smp.offset, smp.size, self.reader.len()) {
                    Ok(n) => n,
                    Err(e) => return Drive::ReadError(e),
                };
                let mut data = vec![0u8; size];
                match self.reader.read_at(smp.offset, &mut data) {
                    Ok(()) => {}
                    // the bytes are being fetched (pending is marked): feed on the next try
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Drive::Waiting,
                    Err(e) => return Drive::ReadError(e),
                }
                let Some(chunk_ctor) = ctor("EncodedVideoChunk") else { return Drive::Failed };
                let init = obj(&[
                    ("type", (if smp.is_sync || s.next == s.start { "key" } else { "delta" }).into()),
                    ("timestamp", (smp.pts as f64).into()),
                    ("duration", (smp.duration as f64).into()),
                    ("data", js_sys::Uint8Array::from(&data[..]).into()),
                ]);
                let Ok(chunk) = js_sys::Reflect::construct(&chunk_ctor, &js_sys::Array::of1(&init)) else { return Drive::Failed };
                if call(&s.decoder, "decode", &[&chunk]).is_err() {
                    return Drive::Failed;
                }
                s.next += 1;
            }
            // End of the stream: pictures held for reordering only come out on a flush.
            if s.next >= n && s.queue() == 0 {
                s.flushing.set(true);
                s.needs_key = true;
                if let Ok(p) = call(&s.decoder, "flush", &[]).and_then(|p| p.dyn_into::<js_sys::Promise>()) {
                    let f = s.flushing.clone();
                    let errors = s.errored.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        if JsFuture::from(p).await.is_err() {
                            errors.set(true);
                        }
                        f.set(false);
                        crate::repaint();
                    });
                } else {
                    s.flushing.set(false);
                    return Drive::Failed;
                }
            }
            Drive::Waiting
        })
    }

    /// Move decoded pictures into the cache.
    fn collect(&self, c: &mut Cache, want: i64) {
        let out = SESSIONS.with(|ss| {
            let ss = ss.borrow();
            let Some(s) = ss.get(&self.id) else { return Vec::new() };
            std::mem::take(&mut *s.out.borrow_mut())
        });
        for (pts, f) in out {
            c.frames.insert(pts, Picture::Decoded(Arc::new(f)));
        }
        // Decide the session's own request, even if a thumbnail collected the
        // output for another timestamp. A failed decoder goes to the fallback.
        let target = SESSIONS.with(|ss| {
            let mut sessions = ss.borrow_mut();
            let s = sessions.get_mut(&self.id)?;
            let (sample, pts) = s.target?;
            let samples = &self.file.tracks[self.track].samples;
            let start = samples.get(s.start)?;
            let attempt = Attempt {
                start: s.start,
                start_pts: start.pts,
                sample,
                pts,
                next: s.next,
                latest: s.out_max.get(),
                copying: s.copying.get(),
                flushing: s.flushing.get(),
                drained: s.needs_key && s.next == samples.len() && !s.flushing.get(),
            };
            if !s.errored.get() && pictures::finish(&mut c.frames, attempt) {
                s.target = None;
            }
            Some(pts)
        });
        pictures::trim(&mut c.frames, want, target, CACHE_FRAMES);
    }
}

impl Drop for WcSource {
    fn drop(&mut self) {
        SESSIONS.with(|ss| {
            if let Ok(mut ss) = ss.try_borrow_mut() {
                ss.remove(&self.id);
            }
        });
    }
}

impl MediaSource for WcSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn video_frame(&self, req: FrameRequest) -> Result<Arc<VideoFrame>, MediaError> {
        let (f, turns) = self.video_frame_unturned(req)?;
        Ok(if turns % 4 == 0 { f } else { Arc::new(f.rotated(turns)) })
    }

    /// The picture as decoded, with the track's rotation as the turns still to apply. The fallback to
    /// FilmCraft's decoder goes through `Mp4Source`, which also honours [`filmcraft_media::coded`].
    fn video_frame_unturned(&self, req: FrameRequest) -> Result<(Arc<VideoFrame>, u8), MediaError> {
        // The browser decoder does not apply the container's clean aperture; coded reads
        // (deinterlacing) of a clip with one need the rectangle the fallback Mp4Source honours.
        // Prefer the native decoder there (4:2:0/4:2:2 keep their coded rows unchanged), but retry
        // through WebCodecs when it fails, for example on the progressive 4:4:4 AVC Chrome decodes.
        let has_aperture = self.file.tracks[self.track].decoded_entry().and_then(|e| e.video.as_ref().and_then(|v| v.clean_aperture.as_ref())).is_some();
        if filmcraft_media::coded::is_active() && has_aperture {
            let earlier = filmcraft_media::pending::save();
            match self.inner.video_frame_unturned(req) {
                Ok(frame) => {
                    let later = filmcraft_media::pending::save();
                    filmcraft_media::pending::restore(earlier.combined(later));
                    return Ok(frame);
                }
                Err(_) => {
                    // Drop only the failed native read's deferral; keep the caller's earlier state
                    // while the browser fallback runs.
                    filmcraft_media::pending::restore(earlier);
                    return self.browser_unturned(req);
                }
            }
        }
        self.browser_unturned(req)
    }

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer, MediaError> {
        self.inner.audio(start, frames, sample_rate)
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer, MediaError> {
        self.inner.audio_stream(stream, start, frames, sample_rate)
    }
}
