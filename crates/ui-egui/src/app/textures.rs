use super::*;

impl FilmcraftApp {
    // ---------------------------------------------------------------- textures

    /// Upload a rendered frame into a named texture (only when the key changed), opaque: the
    /// picture over black.
    pub fn texture_for(&mut self, ctx: &egui::Context, name: &str, key: FrameKey, img: &frames::Rgba) -> egui::TextureId {
        self.upload_frame(ctx, name, key, img, false)
    }

    /// Like [`Self::texture_for`], keeping the frame's alpha, so what is painted under the
    /// texture (the monitors' Transparency Grid) shows through its transparent areas.
    pub fn texture_with_alpha(&mut self, ctx: &egui::Context, name: &str, key: FrameKey, img: &frames::Rgba) -> egui::TextureId {
        self.upload_frame(ctx, name, key, img, true)
    }

    /// Fetch or create the named texture and upload only when `key` changed; `alpha` selects
    /// transparent or opaque conversion. Returns the texture's stable id.
    fn upload_frame(&mut self, ctx: &egui::Context, name: &str, key: FrameKey, img: &frames::Rgba, alpha: bool) -> egui::TextureId {
        let image = || img.color_image(alpha);
        if let Some((k, tex)) = self.textures.get_mut(name) {
            if *k != key {
                tex.set(image(), TextureOptions::LINEAR);
                *k = key;
            }
            return tex.id();
        }
        let tex = ctx.load_texture(name, image(), TextureOptions::LINEAR);
        let id = tex.id();
        self.textures.insert(name.to_string(), (key, tex));
        id
    }

    /// Like [`Self::texture_for`], uploading `map(img)` (computed only when the key changed).
    pub fn texture_for_mapped(
        &mut self,
        ctx: &egui::Context,
        name: &str,
        key: FrameKey,
        img: &frames::Rgba,
        map: impl FnOnce(&frames::Rgba) -> frames::Rgba,
    ) -> egui::TextureId {
        if let Some((k, tex)) = self.textures.get_mut(name) {
            if *k != key {
                let m = map(img);
                tex.set(egui::ColorImage::from_rgba_unmultiplied([m.w, m.h], &m.px), TextureOptions::LINEAR);
                *k = key;
            }
            return tex.id();
        }
        let m = map(img);
        let tex = ctx.load_texture(name, egui::ColorImage::from_rgba_unmultiplied([m.w, m.h], &m.px), TextureOptions::LINEAR);
        let id = tex.id();
        self.textures.insert(name.to_string(), (key, tex));
        id
    }

    pub fn texture_existing(&self, name: &str) -> Option<(egui::TextureId, egui::Vec2)> {
        self.textures.get(name).map(|(_, t)| (t.id(), t.size_vec2()))
    }

    /// The frame a named texture shows.
    pub fn texture_key(&self, name: &str) -> Option<FrameKey> {
        self.textures.get(name).map(|(k, _)| *k)
    }

    /// The frame whose picture the Program monitor drew last: the frame due at the playhead, or
    /// the stand-in shown while that one renders (`perf.stats`, tests).
    pub fn program_picture(&self) -> Option<FrameKey> {
        self.program_shown
    }

    /// Cache revision of a project item's own frames. Media, and a subclip through the chain of
    /// subclips it ends in, changes only when the media's file does (relink, Make Offline, proxies
    /// on/off) or its colour interpretation does, so its frames survive unrelated edits. Other
    /// items (sequences) follow the project revision.
    pub fn item_revision(&self, item: filmcraft_project::ItemId) -> u64 {
        match self.session.project.resolve_media(item) {
            Some((_, m, _)) => {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                filmcraft_engine::media_pool::media_key(m).hash(&mut h);
                // Not in the media key: the renderer applies it to the decoded frames, so a change
                // keeps the open file. Pixel aspect stays out: monitors apply it as they draw.
                m.interpret.color_space.hash(&mut h);
                (m.proxy.is_some() && self.session.media.use_proxies()).hash(&mut h);
                h.finish()
            }
            None => self.session.revision,
        }
    }

    /// Get a thumbnail texture for an item at a media time (requested at low priority).
    pub fn thumbnail(&mut self, ctx: &egui::Context, item: filmcraft_project::ItemId, t: Tick, width: u32) -> Option<(egui::TextureId, egui::Vec2)> {
        self.thumbnail_in(ctx, self.session.project.clone(), item, t, width, self.item_revision(item))
    }

    /// The thumbnail of `item` of `project` (Help's private examples as well as the session's), at revision `rev`.
    pub(crate) fn thumbnail_in(
        &mut self,
        ctx: &egui::Context,
        project: Arc<filmcraft_project::Project>,
        item: filmcraft_project::ItemId,
        t: Tick,
        width: u32,
        rev: u64,
    ) -> Option<(egui::TextureId, egui::Vec2)> {
        let pi = project.item(item)?;
        let src_w = match &pi.kind {
            filmcraft_project::ItemKind::Media(m) => m.info.video.as_ref()?.width,
            filmcraft_project::ItemKind::Sequence(s) => s.settings.width,
            _ => return None,
        };
        let rate = pi.frame_rate();
        let frame = rate.frame_at(t);
        let key = FrameKey { target: Target::Item(item), frame, size: width, revision: rev, draft: false };
        let name = format!("thumb-{}-{}-{}", item.0, frame, width);
        if let Some(img) = self.frames.get(&key) {
            let id = self.texture_for(ctx, &name, key, &img);
            self.thumb_touched(ctx, &name);
            return Some((id, egui::vec2(img.w as f32, img.h as f32)));
        }
        let scale = width as f32 / src_w.max(1) as f32;
        self.frames.request(key, rate.tick_of(frame), scale, &project, 50);
        let shown = self.texture_existing(&name);
        if shown.is_some() {
            self.thumb_touched(ctx, &name);
        }
        shown
    }

    /// Note that thumbnail texture `name` is used in this pass, and free the least recently used
    /// thumbnails once there are more than [`MAX_THUMB_TEXTURES`]: every frame shown in a timeline
    /// tile or a hover scrub got a texture of its own that was never freed (#1682).
    fn thumb_touched(&mut self, ctx: &egui::Context, name: &str) {
        let pass = ctx.cumulative_pass_nr();
        if self.thumb_used.insert(name.to_string(), pass).is_some() || self.thumb_used.len() <= MAX_THUMB_TEXTURES {
            return;
        }
        // down to three quarters, never a thumbnail already drawn in this pass
        let mut old: Vec<(u64, String)> = self.thumb_used.iter().filter(|(_, p)| **p < pass).map(|(n, p)| (*p, n.clone())).collect();
        old.sort_unstable();
        let excess = self.thumb_used.len().saturating_sub(MAX_THUMB_TEXTURES * 3 / 4);
        for (_, n) in old.into_iter().take(excess) {
            self.thumb_used.remove(&n);
            self.textures.remove(&n);
        }
    }

    /// The number of thumbnail textures held (tests, diagnostics).
    pub fn thumbnail_textures(&self) -> usize {
        self.textures.keys().filter(|n| n.starts_with("thumb-")).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The renderer applies the media's colour interpretation to its decoded frames, so a
    /// change of it has to reach the cache revision of every item that shows the media, the
    /// media and each subclip of a chain over it, or their cached pictures keep the old
    /// colours. An edit elsewhere keeps their pictures.
    #[test]
    fn a_colour_interpretation_change_reaches_the_frames_of_media_and_every_subclip_over_it() {
        let (session, media, subclip, nested) = crate::panels::project_views::subclip_tests::subclip_chain();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        let items = [media, subclip, nested];
        let revisions = |app: &FilmcraftApp| items.map(|i| app.item_revision(i));

        let (before, project_before) = (revisions(&app), app.session.revision);
        app.session.execute("file.newBin", json!({"name": "Elsewhere"})).unwrap();
        assert_ne!(app.session.revision, project_before, "the unrelated edit is an edit");
        assert_eq!(revisions(&app), before, "an unrelated edit keeps the cached pictures of [media, subclip, nested]");

        app.session.execute("clip.interpretFootage", json!({"items": [media.0], "colorSpace": "slog3-sgamut3cine"})).unwrap();
        let after = revisions(&app);
        let kept: Vec<_> = items.iter().zip(before.iter().zip(&after)).filter(|(_, (b, a))| b == a).map(|(i, _)| *i).collect();
        assert!(kept.is_empty(), "items whose cached pictures keep the old colours: {kept:?} (media {media:?}, subclip {subclip:?}, nested {nested:?})");
    }
}
