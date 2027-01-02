use super::item::{ItemKind, MediaClip, ProjectItem};
use super::sequence::{conformed_size, sane_par};
use super::{BTreeMap, ClipId, EffectInstance, FrameRate, ItemId, ParamValue, Project, Sequence, TimeRange, TrackItem, Vec2, effect};

/// Resolve NaN "auto" point defaults (frame centre / source centre) in an effect instance.
pub fn resolve_auto_points(e: &mut EffectInstance, frame: (u32, u32), source: (u32, u32)) {
    resolve_auto_points_sized(e, Some(frame), Some(source));
}

/// [`resolve_auto_points`] for the points measured in the frame only: `anchor`, measured in the
/// source, stays "auto" and the renderer centres it in whatever size the source has.
pub fn resolve_frame_auto_points(e: &mut EffectInstance, frame: (u32, u32)) {
    resolve_auto_points_sized(e, Some(frame), None);
}

/// [`resolve_auto_points`] for sizes that may not be known (`None`): the points measured in the
/// frame (`frame`) or in the source (`anchor`, `source`) then stay "auto".
fn resolve_auto_points_sized(e: &mut EffectInstance, frame: Option<(u32, u32)>, source: Option<(u32, u32)>) {
    for (k, p) in e.params.iter_mut() {
        if let ParamValue::Vec2(v) = &mut p.value
            && let Some(auto) = auto_point_in(&e.effect, k, frame, source)
        {
            if v.x.is_nan() {
                v.x = auto.x;
            }
            if v.y.is_nan() {
                v.y = auto.y;
            }
        }
    }
}

/// Where point `param` of `effect` lies while it is "auto", in the size it is measured in: the
/// source's for `anchor`, the frame's for the others. `None` while that size is not known.
fn auto_point_in(effect: &str, param: &str, frame: Option<(u32, u32)>, source: Option<(u32, u32)>) -> Option<Vec2> {
    let (w, h) = (if param == "anchor" { source } else { frame })?;
    let (fx, fy) = effect::auto_point(effect, param).unwrap_or((0.5, if param == "end" { 1.0 } else { 0.5 }));
    Some(Vec2::new(f64::from(w) * fx, f64::from(h) * fy))
}

impl Project {
    /// Lazy upgrade for graphic layers written before they had stable uids: assign a unique
    /// [`crate::graphic_design::LayerExtra::uid`] to every uid-less or duplicated graphic layer
    /// in sequences and source graphics.
    ///
    /// Called when a project file is opened, before undo history starts, so every later undo
    /// snapshot carries the same identity. The field is already optional in the file schema, so
    /// this changes no schema version and older builds still read the file. Returns whether any
    /// layer changed.
    pub fn ensure_graphic_layer_uids(&mut self) -> bool {
        let mut changed = false;
        for item in self.items.values_mut() {
            if let ItemKind::Sequence(seq) = &mut item.kind {
                let seq = std::sync::Arc::make_mut(seq);
                for track in seq.video_tracks.iter_mut().chain(seq.audio_tracks.iter_mut()) {
                    for it in &mut track.items {
                        changed |= crate::graphic::ensure_layer_uids(&mut it.effects);
                    }
                }
            }
        }
        for graphic in self.source_graphics.values_mut() {
            changed |= crate::graphic::ensure_layer_uids(&mut graphic.layers);
        }
        changed
    }

    /// Available picture and sound, resolving a subclip to its parent media. Missing parents,
    /// cycles and overly deep subclip chains carry neither stream.
    pub fn source_streams(&self, item: ItemId) -> (bool, bool) {
        let Some(pi) = self.item(item) else { return (false, false) };
        match &pi.kind {
            ItemKind::Subclip { .. } => self.resolve_media(item).map_or((false, false), |(_, m, _)| (m.info.has_video(), m.info.has_audio())),
            _ => (pi.has_video(), pi.has_audio()),
        }
    }

    /// Resolve media through at most sixteen items, preserving the outermost subclip range.
    /// Missing parents, cycles and longer chains are unavailable media.
    pub fn resolve_media(&self, item: ItemId) -> Option<(ItemId, &MediaClip, Option<TimeRange>)> {
        let mut id = item;
        let mut range = None;
        for _ in 0..16 {
            match &self.item(id)?.kind {
                ItemKind::Media(media) => return Some((id, media, range)),
                ItemKind::Subclip { parent, range: span, .. } => {
                    range.get_or_insert(*span);
                    id = *parent;
                }
                _ => return None,
            }
        }
        None
    }

    /// The frame rate an item's timecodes read at: a subclip takes the rate of the media its chain
    /// of subclips ends in; an item without such media takes its own rate, a missing item the default.
    pub fn item_rate(&self, item: ItemId) -> FrameRate {
        match self.resolve_media(item) {
            Some((_, m, _)) => m.frame_rate(),
            None => self.item(item).map(|i| i.frame_rate()).unwrap_or_default(),
        }
    }

    /// Size in pixels of what an item shows: a media clip's picture, a sequence's frame, an
    /// adjustment layer or graphic; a subclip has the size of its parent. `None` without
    /// picture. This is the size the renderer centres a clip's "auto" anchor in.
    pub fn source_size(&self, item: ItemId) -> Option<(u32, u32)> {
        let mut id = item;
        // subclips of subclips: bounded, a damaged project could point a subclip at itself
        for _ in 0..16 {
            return match &self.item(id)?.kind {
                ItemKind::Media(m) => m.info.video.as_ref().map(|v| (v.width, v.height)),
                ItemKind::Sequence(q) => Some((q.settings.width, q.settings.height)),
                ItemKind::AdjustmentLayer { width, height, .. } | ItemKind::Graphic { width, height, .. } => Some((*width, *height)),
                ItemKind::Script(_) => None,
                ItemKind::Subclip { parent, .. } => {
                    id = *parent;
                    continue;
                }
            };
        }
        None
    }

    /// Whether a fixed effect of `it`, a clip of `seq`, (Motion, Opacity, Volume…) is not as it starts.
    /// Placing a clip writes its "auto" Position and Anchor Point out as numbers ([`resolve_auto_points`]),
    /// so a point counts as moved only away from the place it has while it is "auto".
    pub fn has_modified_intrinsics(&self, seq: &Sequence, it: &TrackItem) -> bool {
        let (frame, source) = (Some((seq.settings.width, seq.settings.height)), self.source_size(it.item));
        let moved = |v: f64, auto: f64| !v.is_nan() && v != auto;
        it.has_modified_intrinsics()
            || it.effects.iter().filter(|e| e.def().is_some_and(|d| d.intrinsic)).any(|e| {
                e.params.iter().any(|(id, p)| match p.value {
                    ParamValue::Vec2(v) => auto_point_in(&e.effect, id, frame, source).is_some_and(|auto| moved(v.x, auto.x) || moved(v.y, auto.y)),
                    _ => false,
                })
            })
    }

    /// Pixel aspect ratio of what an item shows, in lowest terms: a media clip's
    /// ([`MediaClip::pixel_aspect`], Interpret Footage first), a nested sequence's, a subclip its
    /// parent's. `None` for items drawn in the pixels of whatever sequence they are in (graphics,
    /// adjustment layers) and for an item that doesn't exist.
    pub fn source_par(&self, item: ItemId) -> Option<(u32, u32)> {
        let mut id = item;
        // subclips of subclips: bounded, as in `source_size`
        for _ in 0..16 {
            return match &self.item(id)?.kind {
                ItemKind::Media(m) => Some(m.pixel_aspect()),
                ItemKind::Sequence(q) => Some(sane_par(q.settings.par)),
                ItemKind::AdjustmentLayer { .. } | ItemKind::Graphic { .. } | ItemKind::Script(_) => None,
                ItemKind::Subclip { parent, .. } => {
                    id = *parent;
                    continue;
                }
            };
        }
        None
    }

    /// [`Project::source_size`] in the pixels of a frame whose pixel aspect is `frame_par`
    /// ([`conformed_size`]): what Scale to Frame Size, Set to Frame Size and Fit / Fill fit into
    /// the frame. Items without a pixel aspect of their own take the frame's.
    pub fn conformed_source_size(&self, item: ItemId, frame_par: (u32, u32)) -> Option<(f64, f64)> {
        let size = self.source_size(item)?;
        Some(conformed_size(size, self.source_par(item).unwrap_or(frame_par), frame_par))
    }

    /// Resolve the "auto" (NaN) points of the clips in the sequences `sequences` selects, for
    /// clips that did not go through a placing command (an interchange import builds them with
    /// the effect defaults). Points measured in the frame use the sequence's size. `anchor` is
    /// measured in the clip's source ([`Project::source_size`], a subclip through its parent) and
    /// is resolved only when `size_is_final` says so for that source item (the media item for a
    /// subclip); otherwise it stays "auto", which the renderer centres in whatever size the media
    /// turns out to have. Points that are not NaN are never touched, so this can run again when
    /// more sizes are known.
    pub fn resolve_placed_auto_points(&mut self, sequences: impl Fn(ItemId) -> bool, size_is_final: impl Fn(&ProjectItem) -> bool) {
        self.resolve_placed_points(sequences, true, size_is_final);
    }

    /// Resolve only the "auto" `anchor`s of [`Project::resolve_placed_auto_points`], in every
    /// sequence, for the clips whose source passes `size_is_final`: what relinking needs once a
    /// media item has its real size. Points measured in the frame stay as they are, so a saved
    /// clip whose point is still "auto" keeps rendering where it did, even where new instances of
    /// its effect now start somewhere else.
    pub fn resolve_placed_anchors(&mut self, size_is_final: impl Fn(&ProjectItem) -> bool) {
        self.resolve_placed_points(|_| true, false, size_is_final);
    }

    /// [`Project::resolve_placed_auto_points`]; the points measured in the frame only when
    /// `frame_points`.
    fn resolve_placed_points(&mut self, sequences: impl Fn(ItemId) -> bool, frame_points: bool, size_is_final: impl Fn(&ProjectItem) -> bool) {
        let seq_ids: Vec<ItemId> = self.items.values().filter(|i| matches!(i.kind, ItemKind::Sequence(_)) && sequences(i.id)).map(|i| i.id).collect();
        for seq_id in seq_ids {
            let Some(seq) = self.sequence(seq_id) else { continue };
            // the source size of each clip that has an unresolved point, looked up before the edit
            let sources: BTreeMap<ClipId, Option<(u32, u32)>> = seq
                .all_tracks()
                .flat_map(|t| t.items.iter())
                .filter(|c| c.effects.iter().any(|e| if frame_points { has_auto_point(e) } else { has_auto_anchor(e) }))
                .map(|c| (c.id, self.final_source_size(c.item, &size_is_final)))
                .filter(|(_, source)| frame_points || source.is_some())
                .collect();
            if sources.is_empty() {
                continue;
            }
            let Some(seq) = self.sequence_mut(seq_id) else { continue };
            let frame = frame_points.then_some((seq.settings.width, seq.settings.height));
            for clip in seq.all_tracks_mut().flat_map(|t| t.items.iter_mut()) {
                let Some(source) = sources.get(&clip.id) else { continue };
                for e in &mut clip.effects {
                    resolve_auto_points_sized(e, frame, *source);
                }
            }
        }
    }

    /// [`Project::source_size`] of `item` when the item that carries the size (the media item of
    /// a subclip) passes `size_is_final`.
    fn final_source_size(&self, item: ItemId, size_is_final: &impl Fn(&ProjectItem) -> bool) -> Option<(u32, u32)> {
        let mut id = item;
        for _ in 0..16 {
            let it = self.item(id)?;
            match &it.kind {
                ItemKind::Subclip { parent, .. } => id = *parent,
                _ => return if size_is_final(it) { self.source_size(id) } else { None },
            }
        }
        None
    }
}

fn has_auto_point(e: &EffectInstance) -> bool {
    e.params.values().any(|p| matches!(&p.value, ParamValue::Vec2(v) if v.x.is_nan() || v.y.is_nan()))
}

fn has_auto_anchor(e: &EffectInstance) -> bool {
    matches!(e.params.get("anchor").map(|p| &p.value), Some(ParamValue::Vec2(v)) if v.x.is_nan() || v.y.is_nan())
}
