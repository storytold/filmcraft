use super::{Arc, AtomicBool, Footage, Image, ItemId, ItemKind, Layer, Ordering, Tick};
use crate::reads::ReadLog;

/// How a [`FootageSource`] hands over float footage (OpenEXR, float TIFF), whose values are
/// linear light: encoded with a curve, as the compositor takes footage, or as stored. Other
/// footage is decoded the same way whatever it says. Interpret Footage ▸ Preserve RGB always
/// reads the values as stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FloatCurve {
    /// The sRGB curve (managed projects, and Working Gamma 2.2).
    #[default]
    Srgb,
    /// A pure 2.4 power curve (no working space, Working Gamma 2.4).
    Gamma24,
    /// The linear values as stored (Interpret As Linear Light encodes them afterwards).
    Linear,
    /// Light decoded from an HLG or PQ picture (10- to 16-bit RGB) encoded back into that
    /// signal, for a pipeline that decodes the footage's Rec. 2100 profile. Other float footage
    /// has no such signal and is encoded as the project encodes float footage otherwise:
    /// [`FloatCurve::Gamma24`] with `gamma24`, else [`FloatCurve::Srgb`].
    Signal { gamma24: bool },
}

/// How a queued layer uses a file. A proxy selected for a continuously
/// rasterized vector is only decoded if drawing the original fails.
#[derive(Clone, Copy, PartialEq)]
pub enum RenderRead {
    Ordinary,
    /// Only a known matching scale can reuse a drawing limit. A document parse
    /// error matters at any scale when the ordinary fallback already failed.
    Continuous {
        scale: Option<f64>,
        fallback_failed: bool,
    },
    Fallback,
}

/// Supplies decoded footage frames (implemented by the media layer).
pub trait FootageSource: Send + Sync {
    /// The frame of `item` at source time `t`, straight from the file (any size).
    fn frame(&self, item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<Image>>;
    /// [`FootageSource::frame`] for a render that shows it at `width` × `height`, at most half its
    /// size: either that frame or, when the source can make it more cheaply than the whole frame
    /// (movies, see `effectcraft-media`), the frame already resampled to that size as
    /// [`effectcraft_raster::resample`] would.
    fn frame_at_size(&self, item: ItemId, footage: &Footage, t: Tick, _width: u32, _height: u32) -> Option<Arc<Image>> {
        self.frame(item, footage, t)
    }
    /// [`FootageSource::frame`] (`size: None`) or [`FootageSource::frame_at_size`] with float
    /// footage handed over as `float` says ([`FootageSource::frame`] uses [`FloatCurve::Srgb`]).
    /// Sources without float footage can leave the default, which ignores `float`.
    fn frame_with(&self, item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<Image>> {
        let _ = float;
        match size {
            Some((w, h)) => self.frame_at_size(item, footage, t, w, h),
            None => self.frame(item, footage, t),
        }
    }
    /// [`FootageSource::frame_with`] where only the rows `rows` (of the footage's frame, at
    /// full resolution) are shown (#3271: a viewer region of interest mapped back through the
    /// layer): a source may leave the other rows empty (any value) and read only those. Sources
    /// that read whole frames can leave the default, which reads it all.
    fn frame_rows(&self, item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve, rows: (i64, i64)) -> Option<Arc<Image>> {
        let _ = rows;
        self.frame_with(item, footage, t, size, float)
    }
    /// Whether [`FootageSource::frame_rows`] reads only the rows asked for of `footage` at `t`
    /// (#3271). A source that reads the whole frame anyway leaves the default: the renderer then
    /// asks for the whole frame, which its layer cache keeps.
    fn reads_rows(&self, footage: &Footage, t: Tick) -> bool {
        let _ = (footage, t);
        false
    }
    /// [`FootageSource::frame_with`]'s frame (full size, or resampled to `size`) as 8-bit levels:
    /// each pixel is [`effectcraft_raster::quantize_px_u8`] of the float pixel `frame_with` would
    /// give, so [`effectcraft_raster::expand_u8`] makes that frame quantised to 8 bpc, bit for bit,
    /// from a quarter of the memory (an 8 bpc render of 8-bit footage). `None` when the source has
    /// no cheaper way than the float frame; the renderer then takes that.
    fn frame8(&self, _item: ItemId, _footage: &Footage, _t: Tick, _size: Option<(u32, u32)>, _float: FloatCurve) -> Option<Arc<crate::disk_cache::Frame8>> {
        None
    }
    /// `frames` interleaved stereo sample frames of `item`'s audio from source time `t` at
    /// `rate` Hz (`None` when unavailable). The first sample is `t.to_units_floor(rate)`;
    /// a sample boundary uses the earliest representable tick that selects that sample.
    fn audio(&self, _item: ItemId, _footage: &Footage, _t: Tick, _frames: usize, _rate: u32) -> Option<Vec<f32>> {
        None
    }
    /// [`FootageSource::audio`], failing where the source can't be read instead of answering
    /// silence. Sources that can't fail keep the default.
    fn try_audio(&self, item: ItemId, footage: &Footage, t: Tick, frames: usize, rate: u32) -> Result<Option<Vec<f32>>, String> {
        Ok(self.audio(item, footage, t, frames, rate))
    }
    /// Auxiliary 3D channels of `item` at source time `t` (multi-layer OpenEXR: depth, IDs,
    /// Cryptomatte, any named channel), with `scale` relative to the file's pixels. `None` when
    /// the footage has none.
    fn aux(&self, _item: ItemId, _footage: &Footage, _t: Tick) -> Option<Arc<effectcraft_raster::AuxChannels>> {
        None
    }
    /// [`FootageSource::aux`] of only what `need` reads (#3271): the channels its lookups find,
    /// or more (sources may hand over a set that holds them; [`effectcraft_raster::AuxChannels::listed`]
    /// then names every channel). Sources that read every channel anyway can leave the default.
    fn aux_for(
        &self,
        item: ItemId,
        footage: &Footage,
        t: Tick,
        need: &effectcraft_raster::channels3d::AuxNeed,
    ) -> Option<Arc<effectcraft_raster::AuxChannels>> {
        let _ = need;
        self.aux(item, footage, t)
    }
    /// The channel names of [`FootageSource::aux`] (planes may be empty: read from the file's
    /// headers alone), for channel lists and popups. Never handed to an effect.
    fn aux_names(&self, item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<effectcraft_raster::AuxChannels>> {
        self.aux(item, footage, t)
    }
    /// The footage files (by [`Footage::path`]) whose channels effects of the project read
    /// through [`FootageSource::aux`] (EXtractoR, Cryptomatte and the other 3D Channel effects),
    /// replacing the set given before. A source that decodes a file's picture and its channels
    /// separately can decode both at once for these from the first frame on. Sources that don't
    /// ignore it.
    fn set_aux_footage(&self, _paths: &[String]) {}
    /// What the effects reading the channels of each footage file (by [`Footage::path`], as
    /// [`FootageSource::set_aux_footage`] names them) read of them (#3271), replacing what was
    /// given before: the picture of such footage is then decoded together with those channels
    /// only. A file not named here reads every channel. Sources that don't care ignore it.
    fn set_aux_needs(&self, _needs: &[(String, effectcraft_raster::channels3d::AuxNeed)]) {}
    /// The disk cache (Settings ▸ Media & Disk Cache), `None` when it is off: sources that
    /// decode costly footage keep what they decoded there too (#3271: OpenEXR channels).
    /// Sources without such a tier ignore it.
    fn set_disk_cache(&self, _cache: Option<Arc<crate::disk_cache::DiskCache>>) {}
    /// Settings ▸ Disk ▸ Localize Network Footage: copy network footage in the background and
    /// read the copies once they are complete and verified (`None`: off). Sources that don't read
    /// files ignore it.
    fn set_localizer(&self, _config: Option<LocalizeConfig>) {}
    /// What the localizer is doing (`None`: off or not supported).
    fn localize_status(&self) -> Option<LocalizeReport> {
        None
    }
    /// The parsed 3D model of a [`effectcraft_project::FootageKind::Model`] item (Advanced 3D).
    fn model(&self, _item: ItemId, _footage: &Footage) -> Option<Arc<effectcraft_model::Model>> {
        None
    }
    /// Set the decoded-frame cache budget in bytes (Settings ▸ Memory & CPU); sources without
    /// a cache ignore it.
    fn set_cache_budget(&self, _bytes: usize) {}
    /// Drop the decoded frames it keeps (Edit ▸ Purge ▸ All Memory / Image Cache Memory): the
    /// next reads decode again. Sources without a cache ignore it.
    fn purge(&self) {}
    /// The file at `path` changed on disk (Reload Footage), or the project showing it closed:
    /// drop what it keeps of it (decoded frames, open decoders, parsed models), so the next reads
    /// see the new contents. Sources without a cache ignore it.
    fn forget(&self, _path: &str) {}
    /// Settings ▸ Disk ▸ Conformed Audio Folder: where decoded audio is kept between reads
    /// (`None` = off); sources that don't decode audio ignore it.
    fn set_conform_folder(&self, _folder: Option<std::path::PathBuf>) {}
    /// The decoded-frame cache budget in bytes, if the source has a cache.
    fn cache_budget(&self) -> Option<usize> {
        None
    }
    /// Vector footage (SVG, PDF, Illustrator, EPS: [`is_vector_footage`]) rasterised at `scale` ×
    /// its size as [`vector_fit`] draws it, for Continuously Rasterize. `None` when the footage
    /// is not vector or cannot be read.
    fn vector_frame(&self, _item: ItemId, _footage: &Footage, _scale: f64) -> Option<Arc<Image>> {
        None
    }
    /// Run `f`, which reads frames from this source, as work that can be called off: once
    /// `cancel` is set, long decodes it starts (a movie seeking back to a keyframe and decoding
    /// forward) stop early and their frames come back `None`. Sources that can't stop a decode
    /// just run `f`. See [`CancellableFootage`].
    fn cancellable(&self, _cancel: &Arc<AtomicBool>, f: &mut dyn FnMut()) {
        f()
    }
    /// Reads through this source have been called off: frames may have come back `None` that
    /// exist, so what was made from them must not be kept.
    fn called_off(&self) -> bool {
        false
    }
    /// Run `f`, which reads from this source on this thread, noting in `reads` every source file
    /// those reads use, with its identity as read (see [`crate::reads`]): the file a frame was
    /// decoded from, also when it comes from the source's own memory cache (without reading the
    /// file again). Sources that can't tell which files they read keep the default, which marks
    /// `reads` incomplete.
    fn recording(&self, reads: &ReadLog, f: &mut dyn FnMut()) {
        reads.mark_incomplete();
        f()
    }
    /// Check the stored movie clock before strict export, including when only sound
    /// is needed. Unlike the passive status query this may open a source.
    fn clock_problem(&self, _footage: &Footage) -> Option<String> {
        None
    }
    /// Why `footage` shows no picture although its file is there: a read of it failed because
    /// no decoder handles its codec, profile, chroma format or bit depth, or the stream is damaged
    /// (e.g. "H.264 (High 4:2:2) isn't supported by the built-in decoder: ..."). `None` while it
    /// decodes, and for sources that don't track failures. Stays set until the file is forgotten.
    fn problem(&self, _footage: &Footage) -> Option<String> {
        None
    }
    /// A failure relevant to this layer's draw. An ordinary frame can be a
    /// fallback for failed continuous rasterization, so the two can disagree.
    fn render_problem(&self, footage: &Footage, _usage: RenderRead) -> Option<String> {
        self.problem(footage)
    }
    /// Missing files and [`Self::problem`] of what `item` shows: its proxy's while Use Proxy shows the proxy
    /// instead (the reason then says it is the proxy's), else the footage item's own. A
    /// composition has one only through its proxy.
    fn item_problem(&self, item: &effectcraft_project::Item) -> Option<String> {
        match item.proxy.as_deref().filter(|px| px.enabled && px.footage.has_video) {
            Some(px) => {
                missing_problem(&px.footage, "Use Set Proxy to locate the proxy file.").or_else(|| self.problem(&px.footage)).map(|why| format!("Proxy: {why}"))
            }
            None => match &item.kind {
                ItemKind::Footage(f) => missing_problem(f, "Use File ▸ Dependencies ▸ Relink Missing Footage or Replace Footage.").or_else(|| self.problem(f)),
                _ => None,
            },
        }
    }
}

/// A known offline source, without filesystem access while painting or querying.
fn missing_problem(f: &Footage, remedy: &str) -> Option<String> {
    (f.missing && !f.path.is_empty() && f.kind != effectcraft_project::FootageKind::Data).then(|| format!("Missing footage: {}. {remedy}", f.path))
}

/// Inventory warning, including an unused proxy or an original currently replaced by a proxy.
/// Viewer warnings instead use `item_problem`, which follows the active render source.
pub fn missing_item_problem(item: &effectcraft_project::Item) -> Option<String> {
    if let ItemKind::Footage(f) = &item.kind
        && let Some(why) = missing_problem(f, "Use File ▸ Dependencies ▸ Relink Missing Footage or Replace Footage.")
    {
        return Some(why);
    }
    item.proxy.as_ref().and_then(|p| missing_problem(&p.footage, "Use Set Proxy to locate the proxy file.")).map(|why| format!("Proxy: {why}"))
}

/// A render's view of a [`FootageSource`] whose frame reads can be called off with `cancel`
/// (a viewer frame nobody waits for any more, #329). Every read goes through
/// [`FootageSource::cancellable`] on its own, so reads made for this render on another thread
/// (a parallel loop) answer to this render's flag, and reads for other renders never do.
pub struct CancellableFootage<'a> {
    pub inner: &'a dyn FootageSource,
    pub cancel: Arc<AtomicBool>,
    /// Set once a read of a frame's picture comes back with one (`None`: not noted). A read that
    /// fails leaves its layer out of the render, so the rendered frame can't tell it from footage
    /// that reads as transparent.
    pub pictured: Option<&'a AtomicBool>,
}

impl CancellableFootage<'_> {
    fn read<R>(&self, f: impl FnOnce() -> Option<R>) -> Option<R> {
        if self.cancel.load(Ordering::Relaxed) {
            return None;
        }
        let (mut f, mut out) = (Some(f), None);
        self.inner.cancellable(&self.cancel, &mut || out = f.take().and_then(|f| f()));
        out
    }

    /// [`Self::read`] of a frame's picture, noted in [`Self::pictured`] when it gives one.
    fn picture<P>(&self, f: impl FnOnce() -> Option<P>) -> Option<P> {
        let out = self.read(f);
        if out.is_some()
            && let Some(pictured) = self.pictured
        {
            pictured.store(true, Ordering::Relaxed);
        }
        out
    }
}

impl FootageSource for CancellableFootage<'_> {
    fn frame(&self, item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<Image>> {
        self.picture(|| self.inner.frame(item, footage, t))
    }
    fn frame_at_size(&self, item: ItemId, footage: &Footage, t: Tick, width: u32, height: u32) -> Option<Arc<Image>> {
        self.picture(|| self.inner.frame_at_size(item, footage, t, width, height))
    }
    fn audio(&self, item: ItemId, footage: &Footage, t: Tick, frames: usize, rate: u32) -> Option<Vec<f32>> {
        self.inner.audio(item, footage, t, frames, rate)
    }
    fn try_audio(&self, item: ItemId, footage: &Footage, t: Tick, frames: usize, rate: u32) -> Result<Option<Vec<f32>>, String> {
        self.inner.try_audio(item, footage, t, frames, rate)
    }
    // (decoding channels is a read like a frame's: called off with the render, between batches)
    fn aux(&self, item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<effectcraft_raster::AuxChannels>> {
        self.read(|| self.inner.aux(item, footage, t))
    }
    fn aux_for(
        &self,
        item: ItemId,
        footage: &Footage,
        t: Tick,
        need: &effectcraft_raster::channels3d::AuxNeed,
    ) -> Option<Arc<effectcraft_raster::AuxChannels>> {
        self.read(|| self.inner.aux_for(item, footage, t, need))
    }
    fn aux_names(&self, item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<effectcraft_raster::AuxChannels>> {
        self.inner.aux_names(item, footage, t)
    }
    fn set_aux_footage(&self, paths: &[String]) {
        self.inner.set_aux_footage(paths)
    }
    fn set_aux_needs(&self, needs: &[(String, effectcraft_raster::channels3d::AuxNeed)]) {
        self.inner.set_aux_needs(needs)
    }
    fn set_disk_cache(&self, cache: Option<Arc<crate::disk_cache::DiskCache>>) {
        self.inner.set_disk_cache(cache)
    }
    fn set_localizer(&self, config: Option<LocalizeConfig>) {
        self.inner.set_localizer(config)
    }
    fn localize_status(&self) -> Option<LocalizeReport> {
        self.inner.localize_status()
    }
    fn model(&self, item: ItemId, footage: &Footage) -> Option<Arc<effectcraft_model::Model>> {
        self.inner.model(item, footage)
    }
    fn set_cache_budget(&self, bytes: usize) {
        self.inner.set_cache_budget(bytes)
    }
    fn purge(&self) {
        self.inner.purge()
    }
    fn forget(&self, path: &str) {
        self.inner.forget(path)
    }
    fn set_conform_folder(&self, folder: Option<std::path::PathBuf>) {
        self.inner.set_conform_folder(folder)
    }
    fn cache_budget(&self) -> Option<usize> {
        self.inner.cache_budget()
    }
    fn vector_frame(&self, item: ItemId, footage: &Footage, scale: f64) -> Option<Arc<Image>> {
        self.picture(|| self.inner.vector_frame(item, footage, scale))
    }
    fn cancellable(&self, cancel: &Arc<AtomicBool>, f: &mut dyn FnMut()) {
        self.inner.cancellable(cancel, f)
    }
    fn called_off(&self) -> bool {
        self.cancel.load(Ordering::Relaxed) || self.inner.called_off()
    }
    /// Runs `f` with the inner source, collecting the files it reads into `reads`.
    fn recording(&self, reads: &ReadLog, f: &mut dyn FnMut()) {
        self.inner.recording(reads, f)
    }
    fn clock_problem(&self, footage: &Footage) -> Option<String> {
        self.inner.clock_problem(footage)
    }
    fn problem(&self, footage: &Footage) -> Option<String> {
        self.inner.problem(footage)
    }
    fn render_problem(&self, footage: &Footage, usage: RenderRead) -> Option<String> {
        self.inner.render_problem(footage, usage)
    }
    fn item_problem(&self, item: &effectcraft_project::Item) -> Option<String> {
        self.inner.item_problem(item)
    }
    fn frame_with(&self, item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<Image>> {
        self.picture(|| self.inner.frame_with(item, footage, t, size, float))
    }
    fn frame_rows(&self, item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve, rows: (i64, i64)) -> Option<Arc<Image>> {
        self.picture(|| self.inner.frame_rows(item, footage, t, size, float, rows))
    }
    fn reads_rows(&self, footage: &Footage, t: Tick) -> bool {
        self.inner.reads_rows(footage, t)
    }
    fn frame8(&self, item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<crate::disk_cache::Frame8>> {
        self.picture(|| self.inner.frame8(item, footage, t, size, float))
    }
}

/// Footage that can be rasterised at any scale: SVG, PDF, Illustrator and EPS files, and a
/// placed page of an After Effects project (its codec is not stored there).
pub fn is_vector_footage(f: &Footage) -> bool {
    matches!(f.codec.as_str(), "SVG" | "PDF" | "AI" | "EPS" | "VectorCraft") || f.placed_page
}

/// `layer` draws its footage `f` continuously rasterised (the Continuously Rasterize switch on
/// vector footage): from the document at the layer's on-screen scale where the source rasterises
/// it ([`FootageSource::vector_frame`]), not from decoded frames, so without the interpretation
/// those get (Invert Alpha, Interpret As Linear Light).
pub fn continuously_rasterised(layer: &Layer, f: &Footage) -> bool {
    layer.switches.collapse && is_vector_footage(f)
}

/// How vector footage `f` is drawn at `scale` × its size: the image size, and the x and y scale
/// from document pixels (`doc` = the document's width and height, `own` = its pixel size, the
/// size rounded up) to image pixels.
///
/// Footage from an After Effects project ([`Footage::placed_page`]) fills its stored size, which
/// can round or measure the page differently: the layer's anchor and masks are measured against
/// that size, and the renderer resamples a reduced-resolution frame to it, so drawn at its own
/// size the art was scaled by the width ratio alone at full resolution (off against the masks)
/// and stretched to the stored aspect below 3/4 resolution (#3099). Other footage is drawn 1:1 at
/// the document's own size, as it always was.
pub fn vector_fit(f: &Footage, doc: [f64; 2], own: (u32, u32), scale: f64) -> ((u32, u32), [f64; 2]) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let side = |px: u32| (f64::from(px) * scale).ceil().clamp(1.0, f64::from(u32::MAX)) as u32;
    let size = (f.width, f.height);
    let fills = f.placed_page && size != own && size.0 > 0 && size.1 > 0 && doc.iter().all(|d| d.is_finite() && *d > 0.0);
    if !fills {
        return ((side(own.0), side(own.1)), [scale, scale]);
    }
    ((side(size.0), side(size.1)), [scale * f64::from(size.0) / doc[0], scale * f64::from(size.1) / doc[1]])
}

/// No footage available (renders footage layers as transparent).
pub struct NoFootage;

impl FootageSource for NoFootage {
    /// Always `None`: there is no footage.
    fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
        None
    }
    /// Reads no files.
    fn recording(&self, _: &ReadLog, f: &mut dyn FnMut()) {
        f()
    }
}

/// Settings ▸ Disk ▸ Localize Network Footage (#3271): where network footage is copied, how much
/// the copies may take, which locations count as network besides UNC paths, and how to read the
/// copies' disk's free space (the disk cache's reserve stays free there).
#[derive(Clone)]
pub struct LocalizeConfig {
    pub folder: std::path::PathBuf,
    pub max_bytes: u64,
    /// Path prefixes that count as network footage (a drive letter mapped to a share, `P:\`).
    pub network: Vec<std::path::PathBuf>,
    /// The copies' disk: `(total, available)` bytes, `None` unknown.
    pub disk_space: Option<Arc<dyn Fn() -> Option<(u64, u64)> + Send + Sync>>,
}

/// What the footage localizer is doing (Settings ▸ Disk shows it).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocalizeReport {
    /// Complete local copies and their bytes, and the most they may take.
    pub files: usize,
    pub bytes: u64,
    pub max_bytes: u64,
    /// Files waiting to be copied, and those too large or that failed to copy.
    pub queued: usize,
    pub skipped: usize,
    /// The file being copied now.
    pub copying: Option<String>,
    /// The locations that count as network besides UNC paths.
    pub network: Vec<String>,
    /// Free disk space holds the copies below the size limit.
    pub reserve_limited: bool,
}
