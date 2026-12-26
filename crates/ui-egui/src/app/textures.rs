use super::*;

impl FilmcraftApp {
    // ---------------------------------------------------------------- textures

    /// Upload a rendered frame into a named texture (only when the key changed), opaque: the
    /// picture over black.
    pub fn texture_for(&mut self, ctx: &egui::Context, name: &str, key: FrameKey, img: &frames::Rgba) -> egui::TextureId {
        self.upload_frame(ctx, name, key, img, false, (0, true))
    }

    /// [`Self::texture_for`] with the presentation identity read together with `img`.
    pub fn texture_for_with_presentation(&mut self, ctx: &egui::Context, name: &str, key: FrameKey, img: &frames::Rgba, presentation: u64) -> egui::TextureId {
        self.upload_frame(ctx, name, key, img, false, (presentation, true))
    }

    /// Upload a thumbnail texture, recording whether the picture is settled or a transient
    /// fallback that must still be replaced when its neighbours arrive.
    fn texture_for_thumbnail(
        &mut self,
        ctx: &egui::Context,
        name: &str,
        key: FrameKey,
        img: &frames::Rgba,
        presentation: u64,
        settled: bool,
    ) -> egui::TextureId {
        self.upload_frame(ctx, name, key, img, false, (presentation, settled))
    }

    /// Like [`Self::texture_for`], keeping the frame's alpha, so what is painted under the
    /// texture (the monitors' Transparency Grid) shows through its transparent areas.
    pub fn texture_with_alpha(&mut self, ctx: &egui::Context, name: &str, key: FrameKey, img: &frames::Rgba) -> egui::TextureId {
        self.upload_frame(ctx, name, key, img, true, (0, true))
    }

    /// [`Self::texture_with_alpha`] with the presentation identity read together with `img`.
    pub fn texture_with_alpha_with_presentation(
        &mut self,
        ctx: &egui::Context,
        name: &str,
        key: FrameKey,
        img: &frames::Rgba,
        presentation: u64,
    ) -> egui::TextureId {
        self.upload_frame(ctx, name, key, img, true, (presentation, true))
    }

    /// Fetch or create the named texture and upload only when `key` or its presentation identity
    /// changed; `alpha` selects transparent or opaque conversion. Returns the texture's stable id.
    fn upload_frame(&mut self, ctx: &egui::Context, name: &str, key: FrameKey, img: &frames::Rgba, alpha: bool, meta: (u64, bool)) -> egui::TextureId {
        let (presentation, settled) = meta;
        let image = || img.color_image(alpha);
        if let Some((k, p, tex, s)) = self.textures.get_mut(name) {
            if *k != key || *p != presentation {
                tex.set(image(), TextureOptions::LINEAR);
                *k = key;
                *p = presentation;
            }
            *s = settled;
            return tex.id();
        }
        let tex = ctx.load_texture(name, image(), TextureOptions::LINEAR);
        let id = tex.id();
        self.textures.insert(name.to_string(), (key, presentation, tex, settled));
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
        self.upload_mapped(ctx, name, key, img, 0, map)
    }

    /// [`Self::texture_for_mapped`] with the presentation identity read together with `img`.
    pub fn texture_for_mapped_with_presentation(
        &mut self,
        ctx: &egui::Context,
        name: &str,
        key: FrameKey,
        img: &frames::Rgba,
        presentation: u64,
        map: impl FnOnce(&frames::Rgba) -> frames::Rgba,
    ) -> egui::TextureId {
        self.upload_mapped(ctx, name, key, img, presentation, map)
    }

    fn upload_mapped(
        &mut self,
        ctx: &egui::Context,
        name: &str,
        key: FrameKey,
        img: &frames::Rgba,
        presentation: u64,
        map: impl FnOnce(&frames::Rgba) -> frames::Rgba,
    ) -> egui::TextureId {
        if let Some((k, p, tex, _)) = self.textures.get_mut(name) {
            if *k != key || *p != presentation {
                let m = map(img);
                tex.set(egui::ColorImage::from_rgba_unmultiplied([m.w, m.h], &m.px), TextureOptions::LINEAR);
                *k = key;
                *p = presentation;
            }
            return tex.id();
        }
        let m = map(img);
        let tex = ctx.load_texture(name, egui::ColorImage::from_rgba_unmultiplied([m.w, m.h], &m.px), TextureOptions::LINEAR);
        let id = tex.id();
        self.textures.insert(name.to_string(), (key, presentation, tex, true));
        id
    }

    pub fn texture_existing(&self, name: &str) -> Option<(egui::TextureId, egui::Vec2)> {
        self.textures.get(name).map(|(_, _, t, _)| (t.id(), t.size_vec2()))
    }

    /// The frame a named texture shows.
    pub fn texture_key(&self, name: &str) -> Option<FrameKey> {
        self.textures.get(name).map(|(k, _, _, _)| *k)
    }

    /// The presentation identity a named texture shows.
    pub fn texture_presentation(&self, name: &str) -> Option<u64> {
        self.textures.get(name).map(|(_, p, _, _)| *p)
    }

    /// Whether a named texture holds a settled picture, not a transient fallback.
    fn texture_settled(&self, name: &str) -> bool {
        self.textures.get(name).is_some_and(|(_, _, _, settled)| *settled)
    }

    /// The frame whose picture the Program monitor drew last: the frame due at the playhead, or
    /// the stand-in shown while that one renders (`perf.stats`, tests).
    pub fn program_picture(&self) -> Option<FrameKey> {
        self.program_shown
    }

    /// Cache revision of a project item's own frames. Media, and a subclip through the chain of
    /// subclips it ends in, change only when the media's pictures do
    /// ([`filmcraft_engine::MediaPool::picture_key`]), so their frames survive unrelated edits;
    /// other items (sequences) follow the project's render revision.
    pub fn item_revision(&self, item: filmcraft_project::ItemId) -> u64 {
        self.session.media.picture_key(&self.session.project, item).unwrap_or_else(|| self.session.render_revision())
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
        // The texture may outlive the decoded image. Reusing the exact upload
        // avoids scheduling another decode after eviction from the frame cache.
        if self.texture_key(&name) == Some(key) && self.texture_settled(&name) {
            let unchanged = match self.frames.presentation_id(&key) {
                Some(presentation) => self.texture_presentation(&name) == Some(presentation),
                None => true,
            };
            if unchanged {
                self.thumb_touched(ctx, &name);
                return self.texture_existing(&name);
            }
        }
        // Keep decode and upload work out of a live scrub. The release
        // event repaints and requests only the final visible set of tiles.
        if Arc::ptr_eq(&project, &self.session.project)
            && self.ui.monitors.iter().any(|monitor| monitor.editing_picture)
            && ctx.input(|i| i.pointer.primary_down() && i.pointer.is_decidedly_dragging())
        {
            return self.thumbnail_stale(ctx, &name);
        }
        if let Some((img, presentation, settled)) = self.frames.get_with_presentation_settled(&key) {
            let id = self.texture_for_thumbnail(ctx, &name, key, &img, presentation, settled);
            self.thumb_touched(ctx, &name);
            if settled {
                return Some((id, egui::vec2(img.w as f32, img.h as f32)));
            }
        }
        let scale = width as f32 / src_w.max(1) as f32;
        if let Some(wait) = self.frames.thumbnail_wait() {
            // Cache hits still paint during motion. Fetch only the tiles that
            // remain visible once scrolling or zooming has stopped. A tile keeps
            // the picture it already has meanwhile.
            ctx.request_repaint_after(wait);
            return self.thumbnail_stale(ctx, &name);
        }
        self.frames.request_thumbnail(key, rate.tick_of(frame), scale, &project);
        self.thumbnail_stale(ctx, &name)
    }

    /// The picture a thumbnail tile already has under `name`, possibly of an older frame key,
    /// marked as used in this pass.
    fn thumbnail_stale(&mut self, ctx: &egui::Context, name: &str) -> Option<(egui::TextureId, egui::Vec2)> {
        let shown = self.texture_existing(name);
        if shown.is_some() {
            self.thumb_touched(ctx, name);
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
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use filmcraft_engine::{FsServices, Services};
    use filmcraft_project::{ItemId, ItemKind, Label, MediaRef};
    use filmcraft_time::TimeRange;

    use super::*;

    /// `still` saved as `name`, whose extension picks the format, and imported from disk by
    /// `session`, then a subclip of it and a subclip of that subclip, in an app. The subclips are
    /// added to the project directly: Make Subclip always parents on the media, and a loaded
    /// project can hold a subclip of a subclip. The folder holds the still until dropped.
    fn chain_over(mut session: Session, name: &str, still: &image::RgbaImage) -> (FilmcraftApp, [ItemId; 3], tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        still.save(&path).unwrap();
        let imported = session.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap();
        let media = ItemId(imported["items"][0].as_u64().unwrap());
        let range = TimeRange::new(Tick::ZERO, session.project.item(media).unwrap().as_media().unwrap().duration());
        let mut project = (*session.project).clone();
        let subclip = project.add_item("Subclip", Label::Iris, ItemKind::Subclip { parent: media, range, restrict_trims: false }, None);
        let nested = project.add_item("Nested", Label::Iris, ItemKind::Subclip { parent: subclip, range, restrict_trims: false }, None);
        session.project = Arc::new(project);
        (FilmcraftApp::new(session, &egui::Context::default()), [media, subclip, nested], dir)
    }

    /// [`chain_over`] a small PNG.
    fn subclip_chain() -> (FilmcraftApp, [ItemId; 3], tempfile::TempDir) {
        chain_over(Session::default(), "still.png", &image::RgbaImage::new(16, 9))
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

    /// The file media `item` reads.
    fn file_of(app: &FilmcraftApp, item: ItemId) -> PathBuf {
        let Some((_, m, _)) = app.session.project.resolve_media(item) else { panic!("{item:?} has no media") };
        let MediaRef::File { path } = &m.media else { panic!("{item:?} reads no file") };
        PathBuf::from(path)
    }

    /// Another app saves `picture` over `still`, at the same path. The save's modification time is
    /// set a second past the file's last one, so the watcher sees the save on file systems of any
    /// time resolution, without waiting.
    fn save_over(still: &Path, picture: &image::RgbaImage) {
        let last = std::fs::metadata(still).unwrap().modified().unwrap();
        picture.save(still).unwrap();
        std::fs::File::options().write(true).open(still).unwrap().set_modified(last + std::time::Duration::from_secs(1)).unwrap();
    }

    /// The watcher looks once, which only remembers the files' stamps, then another app saves
    /// `picture` over the chain's still.
    fn save_over_the_still(app: &mut FilmcraftApp, items: [ItemId; 3], picture: &image::RgbaImage) {
        app.session.execute("media.refreshChanged", json!({})).unwrap();
        save_over(&file_of(app, items[0]), picture);
    }

    /// The watcher looks again and must read the files of exactly `items` again.
    fn assert_read_again(app: &mut FilmcraftApp, items: &[ItemId]) {
        let refreshed = app.session.execute("media.refreshChanged", json!({})).unwrap();
        assert_eq!(refreshed, json!({"refreshed": items.iter().map(|i| i.0).collect::<Vec<_>>()}), "the items the watcher read again");
    }

    fn plain(rgba: [u8; 4]) -> image::RgbaImage {
        image::RgbaImage::from_pixel(16, 9, image::Rgba(rgba))
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    /// The picture media `item`'s pool source holds at its first frame, as a view decodes it.
    fn picture_of(app: &FilmcraftApp, item: ItemId) -> Vec<u8> {
        let src = app.session.media.source_for(&app.session.project, item, &*app.session.services).expect("the item has a source");
        src.video_frame(filmcraft_media::FrameRequest { time: Tick::ZERO, scale: 1.0 }).expect("the first frame").to_rgba8()
    }

    /// A save that changes only a row in the middle of an uncompressed still of over 2 MiB keeps the
    /// file's size and its first and last MiB, all its recorded identity sees. The watcher reads
    /// it again and the pool opens the new bytes, so the cached pictures of the media and of every
    /// subclip over it must change, or they keep showing frames of the old file.
    #[test]
    fn a_file_saved_over_in_place_reaches_the_frames_of_media_and_every_subclip_over_it_even_with_its_size_and_ends_unchanged() {
        let black = image::RgbaImage::new(1024, 768);
        let mut middle = black.clone();
        for x in 0..black.width() {
            middle.put_pixel(x, black.height() / 2, image::Rgba(RED));
        }
        let (mut app, items, _dir) = chain_over(Session::default(), "still.bmp", &black);
        let identity = |app: &FilmcraftApp| app.session.project.item(items[0]).and_then(|i| i.as_media()).and_then(|m| m.identity);
        let (before, recorded) = (revisions(&app, items), identity(&app));
        save_over_the_still(&mut app, items, &middle);
        assert_read_again(&mut app, &items[..1]);
        assert!(recorded.is_some() && identity(&app) == recorded, "the premise: the file's identity can't tell the two saves apart");
        let kept = items_where(items, before, revisions(&app, items), false);
        assert!(kept.is_empty(), "of [media, subclip, nested] = {items:?}: keep the old file's pictures {kept:?}");
    }

    /// Two media items on one file, as when it is imported twice. Replace Footage opens the file
    /// anew for the item it is given; the other keeps the source it opened before, until the
    /// watcher reads the file again for it. An item's cached pictures must change when its own
    /// source does, not when another item's does, or they are frames of one source under the key
    /// of another.
    #[test]
    fn each_item_on_a_file_changes_its_pictures_when_its_own_source_is_read_again() {
        let (mut app, items, _dir) = subclip_chain();
        let still = file_of(&app, items[0]);
        let imported = app.session.execute("file.import", json!({"paths": [still.to_string_lossy()]})).unwrap();
        let other = ItemId(imported["items"][0].as_u64().unwrap());
        assert!(other != items[0] && file_of(&app, other) == still, "the premise: another item on the same file");
        save_over_the_still(&mut app, items, &plain(RED));
        let (before, other_before) = (revisions(&app, items), app.item_revision(other));
        app.session.execute("media.replaceFootage", json!({"item": items[0].0, "path": still.to_string_lossy()})).unwrap();
        let (replaced, other_replaced) = (revisions(&app, items), app.item_revision(other));
        assert_read_again(&mut app, &[items[0], other]);
        let kept = items_where(items, before, replaced, false);
        let (other_moved_early, other_kept) = (other_replaced != other_before, app.item_revision(other) == other_replaced);
        assert!(
            kept.is_empty() && !other_moved_early && !other_kept,
            "of [media, subclip, nested] = {items:?}: Replace Footage kept the old pictures of {kept:?}; the other item's moved with it: \
             {other_moved_early}, and stayed at its own read: {other_kept}"
        );
    }

    /// The native file system without a random-access reader, so a file opens from its bytes read
    /// whole and its source keeps the save it read. What is `armed` runs after the next whole read:
    /// the watcher's open of a changed file.
    #[derive(Default)]
    struct SaveDuringRead {
        armed: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl Services for SaveDuringRead {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            let bytes = FsServices.read_file(path);
            let armed = self.armed.lock().unwrap().take();
            if let Some(save) = armed {
                save();
            }
            bytes
        }
        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            FsServices.write_file(path, data)
        }
        fn file_size(&self, path: &str) -> std::io::Result<u64> {
            FsServices.file_size(path)
        }
        fn read_range(&self, path: &str, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
            FsServices.read_range(path, offset, len)
        }
    }

    /// Another app saves the still again right after the watcher opens its first save. The pool's
    /// new source holds the first save's pictures and the item its identity, so the second save
    /// must still reach the cached pictures of the media and of every subclip over it when the
    /// watcher next looks.
    #[test]
    fn a_save_during_the_watchers_read_reaches_the_frames_at_its_next_look() {
        let services = Arc::new(SaveDuringRead::default());
        let (mut app, items, _dir) = chain_over(Session::new(services.clone()), "still.png", &image::RgbaImage::new(16, 9));
        save_over_the_still(&mut app, items, &plain(RED));
        let still = file_of(&app, items[0]);
        let first_save = std::fs::read(&still).unwrap();
        *services.armed.lock().unwrap() = Some(Box::new(move || save_over(&still, &plain([0, 0, 255, 255]))));
        assert_read_again(&mut app, &items[..1]);
        assert!(services.armed.lock().unwrap().is_none(), "the premise: the second save came during that read");
        let identity = app.session.project.item(items[0]).and_then(|i| i.as_media()).and_then(|m| m.identity);
        assert_eq!(identity, Some(filmcraft_engine::relink::identity_of_bytes(&first_save)), "the identity is of the file the watcher opened");
        let first = revisions(&app, items);
        assert_read_again(&mut app, &items[..1]);
        let kept = items_where(items, first, revisions(&app, items), false);
        assert!(kept.is_empty(), "of [media, subclip, nested] = {items:?}: keep the first save's pictures {kept:?}");
    }

    /// An undo takes the project back but not the file on disk: undoing an edit made before the
    /// file was replaced must not give the media and its subclips the old file's revision back, or
    /// they show the old file's cached pictures while the pool reads the new one.
    #[test]
    fn an_undo_past_a_replaced_file_does_not_bring_back_the_old_files_frames() {
        let (mut app, items, _dir) = subclip_chain();
        let old = revisions(&app, items);
        app.session.execute("file.newBin", json!({"name": "Before the save"})).unwrap();
        save_over_the_still(&mut app, items, &plain(RED));
        assert_read_again(&mut app, &items[..1]);
        assert!(app.session.undo().is_some(), "the new bin is taken back");
        let back = items_where(items, old, revisions(&app, items), false);
        assert!(back.is_empty(), "of [media, subclip, nested] = {items:?}: the old file's pictures after the undo {back:?}");
    }

    /// The watcher writes a read file's details into its clip without an undo step, so undoing an
    /// edit made before the read brings back the old file's details: here its picture size, which
    /// a thumbnail's scale is worked out from, as an HDR file's peak brightness, which the
    /// renderer tone maps with, comes back the same way. Frames decoded with the new details must
    /// then not stand in for frames of the old ones.
    #[test]
    fn an_undo_that_brings_back_a_read_files_old_details_does_not_keep_the_frames_decoded_with_its_new_ones() {
        let (mut app, items, _dir) = subclip_chain();
        let size =
            |app: &FilmcraftApp| app.session.project.item(items[0]).and_then(|i| i.as_media()).and_then(|m| m.info.video.as_ref()).map(|v| (v.width, v.height));
        let old = size(&app);
        app.session.execute("file.newBin", json!({"name": "Before the save"})).unwrap();
        save_over_the_still(&mut app, items, &image::RgbaImage::new(32, 18));
        assert_read_again(&mut app, &items[..1]);
        let (new, read) = (size(&app), revisions(&app, items));
        assert!(app.session.undo().is_some(), "the new bin is taken back");
        assert!(new != old && size(&app) == old, "the premise: the undo brings back the old file's picture size");
        let kept = items_where(items, read, revisions(&app, items), false);
        assert!(kept.is_empty(), "of [media, subclip, nested] = {items:?}: keep the frames decoded with the new file's details {kept:?}");
    }

    /// Convert to Master makes a subclip media of its own, a copy of its media's clip, whose file
    /// the pool opens anew for it. The subclip over it then reads that source, so neither may take
    /// back the key of the media's pictures from before its file was read again, or they show the
    /// old file's frames; nor after the undo, when they read the media's source again.
    #[test]
    fn a_subclip_converted_to_master_does_not_bring_back_a_read_files_old_frames_to_itself_or_the_subclip_over_it() {
        let (mut app, items, _dir) = subclip_chain();
        let old = revisions(&app, items);
        save_over_the_still(&mut app, items, &plain(RED));
        assert_read_again(&mut app, &items[..1]);
        app.session.execute("clip.editSubclip", json!({"item": items[1].0, "convertToMaster": true})).unwrap();
        assert!(app.session.project.item(items[1]).and_then(|i| i.as_media()).is_some(), "the premise: the subclip is media now");
        let converted = items_where(items, old, revisions(&app, items), false);
        assert!(app.session.undo().is_some(), "the conversion is taken back");
        let undone = items_where(items, old, revisions(&app, items), false);
        assert!(
            converted.is_empty() && undone.is_empty(),
            "of [media, subclip, nested] = {items:?}: the old file's pictures after the conversion {converted:?}, after its undo {undone:?}"
        );
    }

    /// Opens the source of each of `items` as the views do when they show it.
    fn show(app: &FilmcraftApp, items: impl IntoIterator<Item = ItemId>) {
        for item in items {
            assert!(app.session.media.source_for(&app.session.project, item, &*app.session.services).is_some(), "{item:?} has a source");
        }
    }

    /// Deleting media lets go of its source, and the watcher stops looking at a file no item uses.
    /// Undo brings the items back and the pool opens the file anew, as it is now, so their
    /// pictures must not take back their keys from before the delete, or they show the old file's
    /// frames. That fresh source holds what the file says now, not what it said before the delete.
    /// That open itself changes nothing the items show: the keys must stay through it, or
    /// every item the pool opens is decoded twice when it is shown.
    #[test]
    fn deleted_media_brought_back_by_undo_reads_its_file_anew_under_keys_of_its_own_that_the_open_keeps() {
        let (mut app, items, _dir) = subclip_chain();
        let still = file_of(&app, items[0]);
        show(&app, items);
        let shown = revisions(&app, items);
        app.session.execute("project.delete", json!({"items": items.map(|i| i.0)})).unwrap();
        assert!(items.iter().all(|i| app.session.project.item(*i).is_none()), "the premise: the chain is gone");
        save_over(&still, &plain(RED));
        assert!(app.session.undo().is_some(), "the delete is taken back");
        let back = revisions(&app, items);
        show(&app, items);
        let (old, moved, picture) =
            (items_where(items, shown, back, false), items_where(items, back, revisions(&app, items), true), picture_of(&app, items[0]));
        assert!(
            old.is_empty() && moved.is_empty() && picture == plain(RED).into_raw(),
            "of [media, subclip, nested] = {items:?}: the old file's pictures after the undo {old:?}; moved at the open {moved:?}; the read-anew \
             source does not decode the red file: {picture:?}"
        );
    }

    /// The watcher does not look at the file of media made offline, which can change meanwhile.
    /// Once the media is back online, here by undo, the pool opens its file anew, as it is now, so
    /// its pictures and those of every subclip over it must not take back their keys from before
    /// it went offline, or they show the old file's frames.
    #[test]
    fn media_back_online_after_its_file_changed_offline_does_not_bring_back_the_old_files_frames() {
        let (mut app, items, _dir) = subclip_chain();
        let still = file_of(&app, items[0]);
        show(&app, items);
        let online = revisions(&app, items);
        app.session.execute("media.makeOffline", json!({"items": [items[0].0]})).unwrap();
        show(&app, items);
        let made_offline = app.session.media.offline_status(items[0]).is_some_and(|s| s.reason == filmcraft_render::offline::OfflineReason::MadeOffline);
        assert!(made_offline, "the premise: the views show the slate of media made offline");
        save_over(&still, &plain(RED));
        assert!(app.session.undo().is_some(), "Make Offline is taken back");
        let old = items_where(items, online, revisions(&app, items), false);
        assert!(old.is_empty(), "of [media, subclip, nested] = {items:?}: the old file's pictures back online {old:?}");
    }

    /// Making media offline moves its pictures and those of every subclip over it off their keys
    /// at once, before any view asks for the slate and whether any ever will, so no undo can hand
    /// back the online frames. Caching the first slate is then an open like any other, keeping the
    /// generation: advancing it afterwards too would leave the drawing the views asked for under
    /// the key it no longer has, and ask every monitor for one render more than it needs.
    #[test]
    fn made_offline_media_moves_its_pictures_at_once_and_its_first_slate_keeps_the_key_it_asked_under() {
        let (mut app, items, _dir) = subclip_chain();
        show(&app, items);
        let online = revisions(&app, items);
        app.session.execute("media.makeOffline", json!({"items": [items[0].0]})).unwrap();
        let offline = revisions(&app, items);
        let at_home = items_where(items, online, offline, false);
        assert!(at_home.is_empty(), "of [media, subclip, nested] = {items:?}: the online pictures stand for the slate {at_home:?}");
        show(&app, items);
        let moved = items_where(items, offline, revisions(&app, items), true);
        assert!(moved.is_empty(), "of [media, subclip, nested] = {items:?}: the first slate moved the keys it was asked under {moved:?}");
    }

    /// Undoing Make Offline when no view drew the slate meanwhile: the pool may still hold the
    /// source it opened before the media went offline, and the watcher need not have looked at
    /// the file, which a second app may have replaced unseen. The pictures after the undo may
    /// therefore not be keyed as they were before the offline state, and the source the undo
    /// opens must be the file as it is now: a new key that decodes the old file's frames still
    /// shows them.
    #[test]
    fn undoing_a_make_offline_nobody_saw_reopens_the_changed_file_not_the_source_held_from_before() {
        let (mut app, items, _dir) = subclip_chain();
        let still = file_of(&app, items[0]);
        show(&app, items);
        let online = revisions(&app, items);
        app.session.execute("media.makeOffline", json!({"items": [items[0].0]})).unwrap();
        save_over(&still, &plain(RED));
        assert!(app.session.undo().is_some(), "the offline state is taken back");
        let back = revisions(&app, items);
        let (same, picture) = (items_where(items, online, back, false), picture_of(&app, items[0]));
        assert!(
            same.is_empty() && picture == plain(RED).into_raw(),
            "of [media, subclip, nested] = {items:?}: the pictures from before the offline state stand after the undo {same:?}; what the opened \
             source decodes is not the red file: {picture:?}"
        );
    }

    /// History applies and takes back the offline state, and every offline stretch in between may
    /// see the file swapped unseen: each move of the flag, the command's and the history's, must
    /// let go of the source the pool holds, so every showing back online opens the file as it is
    /// now, under keys no frame decoded earlier may match.
    #[test]
    fn every_trip_of_history_over_make_offline_reads_the_file_as_it_is_now() {
        let (mut app, items, _dir) = subclip_chain();
        let still = file_of(&app, items[0]);
        show(&app, items);
        app.session.execute("media.makeOffline", json!({"items": [items[0].0]})).unwrap();
        save_over(&still, &plain(RED));
        assert!(app.session.undo().is_some(), "the offline state is taken back");
        show(&app, items);
        let red = revisions(&app, items);
        assert_eq!(picture_of(&app, items[0]), plain(RED).into_raw(), "the first undo opens the red file");
        assert!(app.session.redo().is_some(), "the offline state is applied again");
        save_over(&still, &plain(BLUE));
        assert!(app.session.undo().is_some(), "the offline state is taken back again");
        show(&app, items);
        let (kept, picture) = (items_where(items, red, revisions(&app, items), false), picture_of(&app, items[0]));
        assert!(
            kept.is_empty() && picture == plain(BLUE).into_raw(),
            "of [media, subclip, nested] = {items:?}: the red file's pictures stand after the second undo {kept:?}; the second undo decodes \
             {picture:?} instead of the blue file"
        );
    }

    /// A history change lets go only of the media whose offline flag it moves. Undoing Convert to
    /// Master over media made offline turns the converted item, offline media of its own, back
    /// into a subclip of that media, whose flag the undo leaves as it was: the media's slate must
    /// keep its key, or it and the slate of every subclip over it are drawn again for nothing.
    #[test]
    fn undoing_a_conversion_to_master_over_offline_media_keeps_the_slate_of_the_media_it_came_from() {
        let (mut app, items, _dir) = subclip_chain();
        app.session.execute("media.makeOffline", json!({"items": [items[0].0]})).unwrap();
        app.session.execute("clip.editSubclip", json!({"item": items[1].0, "convertToMaster": true})).unwrap();
        let converted = app.session.project.item(items[1]).and_then(|i| i.as_media()).is_some_and(|m| m.offline);
        assert!(converted, "the premise: the subclip is offline media of its own");
        let before = app.item_revision(items[0]);
        assert!(app.session.undo().is_some(), "the conversion is taken back");
        assert_eq!(app.item_revision(items[0]), before, "the slate of the media whose flag stayed offline is keyed anew");
    }

    /// Opening a project starts the pool again: every item then reads one generation, which tells
    /// apart only the sources of one item. Two media items on one file with equal clips each open
    /// it when first shown, so each source holds the file as it was then. The views key frames on
    /// the item they show, and an undo hands that item's id to the next new item: a subclip of the
    /// other media then reads the other source under the same id. Its pictures must not take the
    /// key of the frames read from the first source, or they show the file as it was before.
    #[test]
    fn a_subclip_given_an_undone_subclips_id_over_other_media_on_its_file_keeps_none_of_its_frames() {
        let (mut app, items, _dir) = subclip_chain();
        let still = file_of(&app, items[0]);
        let imported = app.session.execute("file.import", json!({"paths": [still.to_string_lossy()]})).unwrap();
        let other = ItemId(imported["items"][0].as_u64().unwrap());
        let clip = |app: &FilmcraftApp, item: ItemId| app.session.project.resolve_media(item).unwrap().1.clone();
        assert!(other != items[0] && clip(&app, other) == clip(&app, items[0]), "the premise: other media on the same file, with the same clip");
        app.session.media.clear();
        let subclip_of = |app: &mut FilmcraftApp, media: ItemId| {
            ItemId(app.session.execute("clip.makeSubclip", json!({"item": media.0})).unwrap()["item"].as_u64().unwrap())
        };
        let first = subclip_of(&mut app, items[0]);
        show(&app, [first]);
        let shown = app.item_revision(first);
        save_over(&still, &plain(RED));
        assert!(app.session.undo().is_some(), "the subclip is taken back");
        let second = subclip_of(&mut app, other);
        assert_eq!(second, first, "the premise: the new subclip has the undone one's id");
        show(&app, [second]);
        assert_ne!(app.item_revision(second), shown, "the subclip over the other media keeps the frames read from the first media's source");
    }
}
