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
    /// subclips it ends in, change only when the media's pictures do
    /// ([`filmcraft_engine::MediaPool::picture_key`]), so their frames survive unrelated edits;
    /// other items (sequences) follow the project revision.
    pub fn item_revision(&self, item: filmcraft_project::ItemId) -> u64 {
        match self.session.project.resolve_media(item) {
            Some((_, m, _)) => self.session.media.picture_key(m),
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
    use filmcraft_project::{ItemId, ItemKind, Label};
    use filmcraft_time::TimeRange;

    use super::*;

    /// A still imported from disk, a subclip of it and a subclip of that subclip, in an app. The
    /// subclips are added to the project directly: Make Subclip always parents on the media, and
    /// a loaded project can hold a subclip of a subclip. The folder holds the still until dropped.
    fn subclip_chain() -> (FilmcraftApp, [ItemId; 3], tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let still = dir.path().join("still.png");
        image::RgbaImage::new(16, 9).save(&still).unwrap();
        let mut session = Session::default();
        let imported = session.execute("file.import", json!({"paths": [still.to_string_lossy()]})).unwrap();
        let media = ItemId(imported["items"][0].as_u64().unwrap());
        let range = TimeRange::new(Tick::ZERO, session.project.item(media).unwrap().as_media().unwrap().duration());
        let mut project = (*session.project).clone();
        let subclip = project.add_item("Subclip", Label::Iris, ItemKind::Subclip { parent: media, range, restrict_trims: false }, None);
        let nested = project.add_item("Nested", Label::Iris, ItemKind::Subclip { parent: subclip, range, restrict_trims: false }, None);
        session.project = Arc::new(project);
        (FilmcraftApp::new(session, &egui::Context::default()), [media, subclip, nested], dir)
    }

    fn revisions(app: &FilmcraftApp, items: [ItemId; 3]) -> [u64; 3] {
        items.map(|i| app.item_revision(i))
    }

    /// The items whose revision `moved` (or stayed, with `moved` false) between `before` and `after`.
    fn items_where(items: [ItemId; 3], before: [u64; 3], after: [u64; 3], moved: bool) -> Vec<ItemId> {
        (0..3).filter(|&i| (before[i] != after[i]) == moved).map(|i| items[i]).collect()
    }

    /// The renderer converts the decoded frames into the media's interpreted colour space, so a
    /// change of it must reach the cached pictures of the media and of every subclip over it, or
    /// they keep the old colours; an edit elsewhere must keep them, or they are decoded again.
    #[test]
    fn a_colour_space_change_reaches_the_frames_of_media_and_every_subclip_over_it_and_an_unrelated_edit_does_not() {
        let (mut app, items, _dir) = subclip_chain();
        let (before, project_before) = (revisions(&app, items), app.session.revision);
        app.session.execute("file.newBin", json!({"name": "Elsewhere"})).unwrap();
        assert_ne!(app.session.revision, project_before, "the unrelated edit is an edit");
        let after_edit = revisions(&app, items);
        app.session.execute("clip.interpretFootage", json!({"items": [items[0].0], "colorSpace": "slog3-sgamut3cine"})).unwrap();
        let after_colour = revisions(&app, items);
        let (dropped, kept) = (items_where(items, before, after_edit, true), items_where(items, after_edit, after_colour, false));
        assert!(
            dropped.is_empty() && kept.is_empty(),
            "of [media, subclip, nested] = {items:?}: decoded again after an unrelated edit {dropped:?}, keep the old colours {kept:?}"
        );
    }

    /// With proxies on, the pool opens a proxy by its path, so attaching a different one must reach
    /// the cached pictures of the media and of every subclip over it. With proxies off it reads the
    /// original, so the cached full-resolution pictures must stay.
    #[test]
    fn a_different_proxy_reaches_the_frames_of_media_and_every_subclip_over_it_only_while_proxies_are_on() {
        let (mut app, items, dir) = subclip_chain();
        assert!(!app.session.media.use_proxies(), "the premise: proxies start off");
        let attach = |app: &mut FilmcraftApp, name: &str| {
            let path = dir.path().join(name);
            app.session.execute("media.attachProxies", json!({"item": items[0].0, "path": path.to_string_lossy(), "force": true})).unwrap();
        };
        attach(&mut app, "first proxy.mov");
        let before_off = revisions(&app, items);
        attach(&mut app, "second proxy.mov");
        let dropped = items_where(items, before_off, revisions(&app, items), true);
        app.session.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
        let before_on = revisions(&app, items);
        attach(&mut app, "third proxy.mov");
        let kept = items_where(items, before_on, revisions(&app, items), false);
        assert!(
            dropped.is_empty() && kept.is_empty(),
            "of [media, subclip, nested] = {items:?}: proxies off, decoded again {dropped:?}; proxies on, keep the old proxy's pictures {kept:?}"
        );
    }

    /// Another app saves `picture` over the chain's still, at the same path, and the watcher looks
    /// and must read the file again. The save's modification time is set past the one the watcher
    /// saw, so it sees the save on file systems of any time resolution, without waiting.
    fn save_over_the_still(app: &mut FilmcraftApp, items: [ItemId; 3], dir: &tempfile::TempDir, picture: &image::RgbaImage) {
        let still = dir.path().join("still.png");
        app.session.execute("media.refreshChanged", json!({})).unwrap(); // a first look only remembers the stamps
        let seen = std::fs::metadata(&still).unwrap().modified().unwrap();
        picture.save(&still).unwrap();
        std::fs::File::options().write(true).open(&still).unwrap().set_modified(seen + std::time::Duration::from_secs(1)).unwrap();
        let refreshed = app.session.execute("media.refreshChanged", json!({})).unwrap();
        assert_eq!(refreshed, json!({"refreshed": [items[0].0]}), "the watcher read the saved file again");
    }

    fn red() -> image::RgbaImage {
        image::RgbaImage::from_pixel(16, 9, image::Rgba([255, 0, 0, 255]))
    }

    /// A file saved over in place: the watcher reads it again and the pool opens the new bytes, so
    /// the cached pictures of the media and of every subclip over it must change, or they keep
    /// showing frames of the old file. The same bytes saved again keep them.
    #[test]
    fn a_file_replaced_on_disk_reaches_the_frames_of_media_and_every_subclip_over_it_and_the_same_bytes_do_not() {
        let (mut app, items, dir) = subclip_chain();
        let before = revisions(&app, items);
        save_over_the_still(&mut app, items, &dir, &image::RgbaImage::new(16, 9));
        let after_same = revisions(&app, items);
        save_over_the_still(&mut app, items, &dir, &red());
        let (dropped, kept) = (items_where(items, before, after_same, true), items_where(items, after_same, revisions(&app, items), false));
        assert!(
            dropped.is_empty() && kept.is_empty(),
            "of [media, subclip, nested] = {items:?}: decoded again after the same bytes {dropped:?}, keep the old file's pictures {kept:?}"
        );
    }

    /// An undo takes the project back but not the file on disk: undoing an edit made before the
    /// file was replaced must not give the media and its subclips the old file's revision back, or
    /// they show the old file's cached pictures while the pool reads the new one.
    #[test]
    fn an_undo_past_a_replaced_file_does_not_bring_back_the_old_files_frames() {
        let (mut app, items, dir) = subclip_chain();
        let old = revisions(&app, items);
        app.session.execute("file.newBin", json!({"name": "Before the save"})).unwrap();
        save_over_the_still(&mut app, items, &dir, &red());
        assert!(app.session.undo().is_some(), "the new bin is taken back");
        let back = items_where(items, old, revisions(&app, items), false);
        assert!(back.is_empty(), "of [media, subclip, nested] = {items:?}: the old file's pictures after the undo {back:?}");
    }
}
