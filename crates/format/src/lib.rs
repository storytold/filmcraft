//! `.fcproj` project files.
//!
//! A project file is UTF-8 JSON with an explicit schema version:
//!
//! ```json
//! { "format": "filmcraft.project", "schema_version": 2, "generator": "FilmCraft 0.1.0", "project": { … } }
//! ```
//!
//! - **Versioning.** [`SCHEMA_VERSION`] is the version this build writes. Older files are upgraded on
//!   load by a chain of single-step migrations ([`MIGRATIONS`]: v1→v2, v2→v3, …) operating on the
//!   JSON document, so every historical shape only needs one small function. Newer files are refused
//!   with [`FormatError::TooNew`] instead of being half-read (and later overwritten with data loss).
//! - **Atomic saves.** [`atomic_write`] writes a temp file in the destination directory, fsyncs it,
//!   renames it over the target and fsyncs the directory: a crash or power cut during a save leaves
//!   either the old file or the new one, never a torn mix.
//! - **Auto-save naming/rotation** lives in [`autosave`] (`<name>-YYYY-MM-DD_HH-MM-SS.fcproj` in an
//!   `Auto-Save` folder next to the project, oldest pruned beyond the version limit).
//!
//! Schema history:
//! - **v1** (M0–M11): the bare serialized `Project` object with a `"version": 1` field.
//! - **v2** (M11.1): the envelope above; `Project.version` dropped (the envelope carries it).
//! - **v3** (M10.2): graphic clips (`ItemKind::Graphic`, text/shape layers). The shape of older
//!   data is unchanged (no-op step); the bump makes builds without graphics refuse such files
//!   cleanly instead of failing to parse them.
//! - **v4** (M7.4): Essential Sound (clip audio types and settings, `EffectInstance::essential`).
//!   No-op step; older builds would otherwise drop these fields silently when saving.
//! - **v5** (M8.8): colour management (sequence working space, Interpret Footage colour space,
//!   project LUT library). No-op step, for the same reason.
//! - **v6** (M11.7/M11.9): media identity fingerprints and ingest settings. No-op step.
//! - **v7** (M5.5): effect masks (keyframable Bézier mask paths on effect instances). No-op step.
//! - **v8** (M12): multi-camera source sequences, multi-camera clips and merged clips. No-op step;
//!   older builds would drop the camera data when saving.
//! - **v12** (M10.7): graphics templates, rolls / crawls, responsive design (pins, intro / outro),
//!   per-character text styles (`TrackItem::graphic`, `EffectInstance::layer`) and source graphics
//!   (`Project::source_graphics`). No-op step; older builds would drop these fields when saving.
//! - **v13**: all container audio streams, and per-timeline-clip stream selection. Old single-stream
//!   `audio` objects read as stream zero; older builds must refuse new multi-stream projects.
//! - **v14** (M7.9): narrations (`Project::narrations`, Text to Speech). No-op step; older builds
//!   would drop them when saving.
//! - **v15**: project notes (`Project::notes`, Window ▸ Project Notes). No-op step; older builds
//!   would drop them when saving.
//! - **v16**: marker authors, named project swatches, and exact marker/clip hex colors.
//! - **v17**: optional marker URLs, independent of notes and retained across marker-type changes.
//! - **v18**: camera raw Source Settings on media items (`Interpretation::raw`, #1078), defined in
//!   storytold/craft-libs. Absent settings use the values from the footage. Builds from before the
//!   craft-libs pin move also wrote Script items as v18; those files read as v18 here and upgrade.
//! - **v19**: Script Project items with linked takes, marks, and independently positioned thumbnails
//!   (#2726), defined in storytold/craft-libs.
//! - **v20**: mask colour ranges, defined in storytold/craft-libs. This build keeps a mask's range as read
//!   (`Mask::color`) and writes it back unchanged; it does not apply it yet.
//! - **v23**: linked-project descriptors; older readers refuse files to avoid dropping links.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod atomic;
pub mod autosave;
#[cfg(not(target_arch = "wasm32"))]
pub mod project_folder;

use filmcraft_project::{Project, ProjectView};
use serde_json::Value;

pub use atomic::{atomic_copy_new, atomic_write, atomic_write_new, atomic_write_no_follow};

pub use craft_fcproj_format::{FORMAT_ID, FormatError, Migration, OLDEST_SCHEMA, detect_version, migrate_with};

// Keep all shipped migrations in the shared crate; only the linked-project no-op belongs here.
const fn linked_migrations() -> [Migration; craft_fcproj_format::MIGRATIONS.len() + 1] {
    let mut table = [linked_project_step as Migration; craft_fcproj_format::MIGRATIONS.len() + 1];
    let mut i = 0;
    while i < craft_fcproj_format::MIGRATIONS.len() {
        table[i] = craft_fcproj_format::MIGRATIONS[i];
        i += 1;
    }
    table
}

/// Shared historical migrations followed by the linked-project schema step.
pub const MIGRATIONS: &[Migration] = &linked_migrations();
/// Linked projects must not be silently discarded by readers of the preceding schema.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32 + 1;

fn linked_project_step(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// Largest project file this build will read (256 MiB). Project JSON is read whole, so
/// larger files would commit several times their size in memory before validation.
pub const MAX_PROJECT_BYTES: u64 = 256 << 20;

/// A project read from disk.
#[derive(Debug)]
pub struct Loaded {
    pub project: Project,
    /// Schema version found in the file (before migration).
    pub schema_version: u32,
    /// The `generator` string of the writer, if recorded.
    pub generator: Option<String>,
    /// What was open when the file was saved (sequence tabs and how each was shown), when the
    /// file records it and it can be read.
    pub view: Option<ProjectView>,
}

impl Loaded {
    /// True when the file was written in an older schema and upgraded on load.
    pub fn migrated(&self) -> bool {
        self.schema_version < SCHEMA_VERSION
    }
}

/// Writer identification stored in the envelope.
pub fn generator() -> String {
    format!("FilmCraft {}", env!("CARGO_PKG_VERSION"))
}

fn loaded(env: craft_fcproj_format::EnvelopeIn<Project>, schema_version: u32) -> Loaded {
    let view = env.view.and_then(|v| serde_json::from_value(v).ok());
    Loaded { project: env.project, schema_version, generator: env.generator, view }
}

/// Serialize a project in the current schema. `pretty` = indented (human-diffable; used for the
/// project file itself), compact otherwise (recovery snapshots).
pub fn encode(project: &Project, pretty: bool) -> Vec<u8> {
    encode_with_view(project, None, pretty)
}

/// [`encode`], with what is open in the editor (`view`) stored beside the project. The view is
/// outside the schema's promises: builds that do not know it ignore it, and it is dropped rather
/// than migrated when it cannot be read.
pub fn encode_with_view(project: &Project, view: Option<&ProjectView>, pretty: bool) -> Vec<u8> {
    // The shared envelope is reusable, but its convenience writer stamps the shared schema.
    let env = craft_fcproj_format::EnvelopeOut { format: FORMAT_ID, schema_version: SCHEMA_VERSION, generator: generator(), project, view };
    let result = if pretty { serde_json::to_vec_pretty(&env) } else { serde_json::to_vec(&env) };
    result.unwrap_or_default()
}

/// Read a project file (any supported schema).
pub fn decode(bytes: &[u8]) -> Result<Loaded, FormatError> {
    if bytes.len() as u64 > MAX_PROJECT_BYTES {
        return Err(FormatError::Corrupt(format!("project file is {} bytes, over the {MAX_PROJECT_BYTES} byte limit", bytes.len())));
    }
    let (env, found) = match craft_fcproj_format::decode::<Project>(bytes) {
        Ok(file) => file,
        // The linked schema adds a defaulted map and needs no JSON transformation. Reuse the shared
        // decoder for all earlier shapes, and its typed envelope for current linked files.
        Err(FormatError::TooNew { found, .. }) if found == SCHEMA_VERSION => {
            let env = serde_json::from_slice(bytes).map_err(|e| FormatError::Corrupt(e.to_string()))?;
            (env, found)
        }
        Err(FormatError::TooNew { found, .. }) => return Err(FormatError::TooNew { found, supported: SCHEMA_VERSION }),
        Err(error) => return Err(error),
    };
    validate_loaded(loaded(env, found))
}

/// Refuse an item that can't be opened.
fn check_item(item: &filmcraft_project::ProjectItem) -> Result<(), FormatError> {
    let name = &item.name;
    match &item.kind {
        filmcraft_project::ItemKind::Media(media) => match &media.info.video {
            Some(video) if (video.width, video.height) != (0, 0) => {
                filmcraft_project::validate_frame_size(video.width, video.height).map_err(|e| FormatError::Corrupt(format!("media `{name}`: {e}")))
            }
            _ => Ok(()),
        },
        filmcraft_project::ItemKind::Sequence(sequence) => sequence.check_bounds().map_err(|e| FormatError::Corrupt(format!("sequence `{name}`: {e}"))),
        filmcraft_project::ItemKind::Script(doc) => doc.validate().map_err(|e| FormatError::Corrupt(format!("script `{name}`: {e}"))),
        filmcraft_project::ItemKind::Subclip { .. } | filmcraft_project::ItemKind::Graphic { .. } | filmcraft_project::ItemKind::AdjustmentLayer { .. } => {
            Ok(())
        }
    }
}

/// Refuse only values that would overflow or exhaust memory later (`Sequence::check_bounds`);
/// structural rules such as overlaps are left to the editor, so projects that open today still open.
fn validate_loaded(mut loaded: Loaded) -> Result<Loaded, FormatError> {
    // Graphic layers written before they carried a uid get a stable identity now, before any
    // undo history exists. The field is optional in the schema, so this is not a schema upgrade.
    loaded.project.ensure_graphic_layer_uids();
    // Embedded LUT text is rendered on the hot path. Drop oversize entries at load time so a
    // hostile project cannot retain an unrenderable multi-megabyte source or repeatedly offer it
    // to renderers. Clips that refer to one simply have no LUT, like a deleted library entry.
    let max_lut = filmcraft_project::MAX_LUT_TEXT_BYTES;
    loaded.project.luts.retain(|lut| {
        let keep = lut.text.len() <= max_lut;
        if !keep {
            log::warn!("LUT `{}`: {} bytes, dropping entry above {max_lut} byte limit", lut.name, lut.text.len());
        }
        keep
    });
    // Out-of-range audio stream data is repaired, not refused: failing the load would lose the
    // whole project over one bad index. A media item keeps its first `MAX_AUDIO_STREAMS` streams; a
    // clip pointing past that plays stream 0.
    let max = filmcraft_media::MAX_AUDIO_STREAMS;
    for item in loaded.project.items.values_mut() {
        let name = item.name.clone();
        match &mut item.kind {
            filmcraft_project::ItemKind::Media(m) => {
                if m.info.audio_streams.len() > max {
                    log::warn!("media `{name}`: {} audio streams, keeping the first {max}", m.info.audio_streams.len());
                    m.info.audio_streams.truncate(max);
                }
            }
            filmcraft_project::ItemKind::Sequence(sequence) => {
                let sequence = std::sync::Arc::make_mut(sequence);
                // Old Hard Limiters always shared gain. Materialize the switch so it can also be edited.
                let tracks = sequence.audio_tracks.iter_mut().chain(&mut sequence.submix_tracks);
                let effects = tracks.flat_map(|track| track.effects.iter_mut().chain(track.items.iter_mut().flat_map(|clip| &mut clip.effects)));
                for fx in effects.chain(&mut sequence.master_effects) {
                    if fx.effect == "hard_limiter" && !fx.params.contains_key("link") {
                        fx.params.insert("link".into(), filmcraft_project::Param::new(filmcraft_project::ParamValue::Bool(true)));
                    }
                }
                for clip in sequence.audio_tracks.iter_mut().flat_map(|t| t.items.iter_mut()) {
                    if clip.audio_stream >= max {
                        log::warn!("sequence `{name}`: clip `{}` uses audio stream {}, reset to 0", clip.name, clip.audio_stream);
                        clip.audio_stream = 0;
                    }
                }
            }
            _ => {}
        }
    }
    loaded.project.items.values().try_for_each(check_item)?;
    // A missing linked clip must not make an otherwise sound project impossible to open.
    let valid_take_sources: std::collections::HashSet<_> = loaded
        .project
        .items
        .keys()
        .copied()
        .filter(|source| {
            loaded.project.item(*source).is_some_and(|linked| match &linked.kind {
                filmcraft_project::ItemKind::Media(_) => true,
                filmcraft_project::ItemKind::Subclip { .. } => loaded.project.resolve_media(*source).is_some(),
                filmcraft_project::ItemKind::Sequence(sequence) => sequence.multicam.is_some(),
                _ => false,
            })
        })
        .collect();
    for item in loaded.project.items.values_mut() {
        let name = item.name.clone();
        if let Some(doc) = item.as_script_mut() {
            for take in doc.slates.iter_mut().flat_map(|slate| &mut slate.takes) {
                if take.source.is_some_and(|source| !valid_take_sources.contains(&source)) {
                    log::warn!("script `{name}`: take {} lost its source, unlinked", take.id.0);
                    take.source = None;
                }
            }
        }
    }
    let next_id = next_id(&loaded.project)?;
    if next_id > loaded.project.next_id {
        log::warn!("next id {} is not past the largest id in the project, raised to {next_id}", loaded.project.next_id);
        loaded.project.next_id = next_id;
    }
    Ok(loaded)
}

/// The id `project` should hand out next. Every new id is `next_id`, read from the file as is. One
/// that lags behind the ids in it (an older build, a hand edit) would hand out an id in use, and
/// the new item replace the old (#2809).
fn next_id(project: &Project) -> Result<u64, FormatError> {
    let max = project.max_id();
    let past = max.checked_add(1).ok_or_else(|| FormatError::Corrupt(format!("project ID space exhausted (id {max} in use)")))?;
    let next_id = project.next_id.max(past);
    if next_id > Project::MAX_NEXT_ID {
        return Err(FormatError::Corrupt(format!("project ID space exhausted (next id {next_id})")));
    }
    Ok(next_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The schema this build writes is the last row of the schema history in docs/project-files.md, whose rows run
    /// 1, 2, … without a gap: a schema bump (here or in craft-fcproj-format) fails until the table records it, with
    /// one migration step for each row after the first. The format example shows the same version.
    #[test]
    fn schema_version_matches_table() {
        let doc = include_str!("../../../docs/project-files.md");
        let history = doc.split("### Schema history").nth(1).expect("the schema history section");
        let table = history.split("\n### ").next().unwrap_or(history);
        let versions: Vec<u32> = table.lines().filter_map(|line| line.strip_prefix("| ")?.split(" |").next()?.trim().parse().ok()).collect();
        let expected: Vec<u32> = (1..=SCHEMA_VERSION).collect();
        assert_eq!(versions, expected, "the schema history lists every version up to the one this build writes");
        assert_eq!(MIGRATIONS.len() + 1, versions.len(), "one migration step per row after the first");
        assert!(doc.contains(&format!("\"schema_version\": {SCHEMA_VERSION},")), "the format example shows the written schema");
    }

    /// Schema 22 allows a discrete 7.1 master, which this build cannot hold yet: such a file is refused, not opened
    /// with the layout dropped (a save would then lose it).
    #[test]
    fn a_7_1_audio_master_is_refused_rather_than_dropped() {
        let mut p = Project::new("Surround");
        let id = p.new_sequence("Mix", filmcraft_project::SequenceSettings::default(), 1, 1, None);
        let mut file: Value = serde_json::from_slice(&encode(&p, false)).unwrap();
        assert!(decode(&serde_json::to_vec(&file).unwrap()).is_ok());
        let settings = &mut file["project"]["items"][id.0.to_string()]["kind"]["Sequence"]["settings"];
        assert!(settings.get("audio_master").is_some(), "the master layout is in the sequence settings: {settings}");
        settings["audio_master"] = Value::from("Surround71");
        assert!(decode(&serde_json::to_vec(&file).unwrap()).is_err());
    }

    #[test]
    fn linked_envelopes_round_trip_and_pre_link_readers_refuse_them() {
        use filmcraft_project::{ItemId, project_link::ProjectLink};
        let mut project = Project::new("Linked");
        project.project_links.insert(
            ItemId(100),
            ProjectLink {
                version: 1,
                provider: "effectcraft".into(),
                project_path: "title.ecproj".into(),
                object: "composition-1".into(),
                object_name: "Title".into(),
                revision: "cached-revision".into(),
                cache_generation: 7,
                baked: false,
            },
        );
        for pretty in [false, true] {
            let bytes = encode(&project, pretty);
            assert!(matches!(craft_fcproj_format::decode::<Value>(&bytes), Err(FormatError::TooNew { found: 23, supported: 22 })));
            let loaded = decode(&bytes).unwrap();
            assert_eq!(loaded.schema_version, 23);
            assert!(!loaded.migrated());
            assert_eq!(loaded.project.project_links, project.project_links);
            // Earlier versions of this unmerged contribution wrote links as v18 or v20.
            // Preserve those descriptors while applying the shared historical migrations.
            for version in [18, 20] {
                let mut old: Value = serde_json::from_slice(&bytes).unwrap();
                old["schema_version"] = Value::from(version);
                let upgraded = decode(&serde_json::to_vec(&old).unwrap()).unwrap();
                assert!(upgraded.migrated());
                assert_eq!(upgraded.project.project_links, project.project_links);
            }
        }
    }

    #[test]
    fn shared_schema_twenty_two_loads_and_is_saved_as_link_capable() {
        let project = Project::new("Before links");
        let bytes = craft_fcproj_format::encode(&project, None::<&ProjectView>, "FilmCraft before links".into(), false);
        let loaded = decode(&bytes).unwrap();
        assert_eq!(loaded.schema_version, 22);
        assert!(loaded.migrated());
        assert!(loaded.project.project_links.is_empty());
        let saved: Value = serde_json::from_slice(&encode(&loaded.project, false)).unwrap();
        assert_eq!(saved["schema_version"], 23);
    }

    #[test]
    fn damaged_sequence_settings_are_rejected_before_rendering() {
        let mut p = Project::new("Invalid sequence");
        let id = p.new_sequence("Bad", filmcraft_project::SequenceSettings::default(), 1, 1, None);
        for (width, height, sample_rate) in [(0, 90, 48000), (160, 0, 48000), (160, 90, 0), (65536, 90, 48000), (32768, 16384, 48000)] {
            let settings = &mut p.sequence_mut(id).unwrap().settings;
            (settings.width, settings.height, settings.sample_rate) = (width, height, sample_rate);
            assert!(matches!(decode(&encode(&p, false)), Err(FormatError::Corrupt(_))));
        }
    }

    /// #210 review: load-time validation refuses only overflowing values. A project that breaks a
    /// structural rule an older build may have written (overlapping or zero-length clips) still
    /// opens, as it did before; and 16K sequences are not "too large".
    #[test]
    fn structural_rule_breaks_still_open() {
        use filmcraft_project::{ItemKind, SequenceSettings, TrackKind};
        use filmcraft_time::{FrameRate, Tick, TimeRange};
        let mut p = Project::new("Legacy");
        let rate = FrameRate::FPS_24;
        let layer = p.add_item(
            "Layer",
            filmcraft_project::Label::Iris,
            ItemKind::AdjustmentLayer { width: 1920, height: 1080, rate, duration: rate.tick_of(48) },
            None,
        );
        let settings = SequenceSettings { width: 15360, height: 8640, ..Default::default() };
        let seq = p.new_sequence("Sequence 01", settings, 1, 1, None);
        let range = TimeRange::new(Tick::ZERO, rate.tick_of(48));
        let a = p.make_track_item(layer, TrackKind::Video, Tick::ZERO, range, rate).unwrap();
        let b = p.make_track_item(layer, TrackKind::Video, rate.tick_of(24), range, rate).unwrap();
        let mut c = p.make_track_item(layer, TrackKind::Video, rate.tick_of(200), range, rate).unwrap();
        c.duration = Tick::ZERO;
        p.sequence_mut(seq).unwrap().video_tracks[0].items = vec![a, b, c];
        assert!(p.sequence(seq).unwrap().check().is_err(), "the sequence breaks the editor's invariants");
        let loaded = decode(&encode(&p, false)).unwrap_or_else(|e| panic!("a project that opened before is refused: {e}"));
        assert_eq!(loaded.project.sequence(seq).unwrap().video_tracks[0].items.len(), 3);
    }

    #[test]
    fn legacy_limiter_link_is_editable_on_every_mixer_strip_after_reopen() {
        use filmcraft_project::{ParamValue, SequenceSettings, Track, TrackId, TrackKind};

        let mut p = Project::new("Limiter inserts");
        let seq = p.new_sequence("Mix", SequenceSettings::default(), 1, 1, None);
        let submix = Track::new(TrackId(p.alloc_id()), TrackKind::Audio, "Submix".into());
        let mix = p.sequence_mut(seq).unwrap();
        mix.submix_tracks.push(submix);
        let mut legacy = filmcraft_project::find_effect("hard_limiter").unwrap().instance();
        legacy.params.remove("link");
        for id in mix.strip_ids() {
            mix.with_strip_mut(id, |track| track.effects.push(legacy.clone())).unwrap();
        }

        let mut reopened = decode(&encode(&p, false)).unwrap().project;
        let mix = reopened.sequence_mut(seq).unwrap();
        for id in mix.strip_ids() {
            mix.with_strip_mut(id, |track| {
                let link = track.effects[0].param_mut("link").expect("editable Link Channels");
                assert_eq!(link.value, ParamValue::Bool(true));
                link.value = ParamValue::Bool(false);
            })
            .unwrap();
        }
        let saved = decode(&encode(&reopened, false)).unwrap();
        let mix = saved.project.sequence(seq).unwrap();
        for id in mix.strip_ids() {
            assert_eq!(mix.strip(id).unwrap().effects[0].param("link").unwrap().value, ParamValue::Bool(false));
        }
    }

    #[test]
    fn limiter_link_is_per_clip_and_legacy_clips_open_linked() {
        use filmcraft_project::{ParamValue, SequenceSettings, TrackKind};
        use filmcraft_time::{FrameRate, Tick, TimeRange};

        let mut p = Project::new("Limiter");
        let rate = FrameRate::FPS_25;
        let source = p.new_sequence("Source", SequenceSettings::default(), 1, 1, None);
        let seq = p.new_sequence("Mix", SequenceSettings::default(), 1, 1, None);
        for i in 0..3 {
            let mut clip = p.make_track_item(source, TrackKind::Audio, rate.tick_of(i * 25), TimeRange::new(Tick::ZERO, rate.tick_of(25)), rate).unwrap();
            let mut fx = filmcraft_project::find_effect("hard_limiter").unwrap().instance();
            if i == 0 {
                fx.params.remove("link");
            } else if i == 1 {
                fx.param_mut("link").unwrap().value = ParamValue::Bool(false);
            }
            clip.effects.push(fx);
            p.sequence_mut(seq).unwrap().audio_tracks[0].items.push(clip);
        }
        let loaded = decode(&encode(&p, false)).unwrap();
        let clips = &loaded.project.sequence(seq).unwrap().audio_tracks[0].items;
        for (i, clip) in clips.iter().enumerate() {
            assert_eq!(clip.effect("hard_limiter").unwrap().param("link").unwrap().value, ParamValue::Bool(i != 1));
        }
    }

    /// #6340: open → save → reopen keeps each VR Projection's Pan direction. An instance from a
    /// project saved before the change (no `reference_sign` flag) comes back without the flag and
    /// with its keyframes; a new instance keeps the flag.
    #[test]
    fn vr_projection_pan_direction_survives_save_and_reopen() {
        use filmcraft_project::{Keyframe, ParamValue, SequenceSettings, TrackKind};
        use filmcraft_time::{FrameRate, Tick, TimeRange};
        // the flag's name as files store it (`filmcraft_project::effect::REFERENCE_SIGN`)
        const REFERENCE_SIGN: &str = "reference_sign";

        let mut p = Project::new("VR");
        let rate = FrameRate::FPS_25;
        let source = p.new_sequence("Source", SequenceSettings::default(), 1, 1, None);
        let seq = p.new_sequence("Sequence 01", SequenceSettings::default(), 1, 1, None);
        let mut clip = p.make_track_item(source, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(50)), rate).unwrap();
        let mut new = filmcraft_project::find_effect("vr_projection").unwrap().instance();
        new.param_mut("pan").unwrap().keyframes =
            vec![Keyframe::new(Tick::ZERO, ParamValue::Float(0.0)), Keyframe::new(rate.tick_of(25), ParamValue::Float(90.0))];
        let mut old = new.clone();
        old.params.remove(REFERENCE_SIGN);
        clip.effects.extend([old, new]);
        let effects = clip.effects.clone();
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(clip);

        let opened = decode(&encode(&p, true)).unwrap().project;
        let reopened = decode(&encode(&opened, true)).unwrap().project;
        let item = &reopened.sequence(seq).unwrap().video_tracks[0].items[0];
        assert_eq!(item.effects, effects);
        let fx: Vec<_> = item.effects.iter().filter(|e| e.effect == "vr_projection").collect();
        assert!(fx[0].param(REFERENCE_SIGN).is_none(), "the saved instance keeps the old direction");
        assert_eq!(fx[1].param(REFERENCE_SIGN).map(|p| &p.value), Some(&ParamValue::Bool(true)), "the new instance keeps the reference direction");
    }

    /// #6331: open → save → reopen keeps each 3D Rotate's X and Y tilt. An instance from a project
    /// saved before the change (no `reference_sign` flag) comes back without the flag and with its
    /// keyframes; a new instance keeps the flag.
    #[test]
    fn rotate_3d_tilt_survives_save_and_reopen() {
        use filmcraft_project::{Keyframe, ParamValue, SequenceSettings, TrackKind};
        use filmcraft_time::{FrameRate, Tick, TimeRange};
        // the flag's name as files store it (`filmcraft_project::effect::REFERENCE_SIGN`)
        const REFERENCE_SIGN: &str = "reference_sign";

        let mut p = Project::new("3D Rotate");
        let rate = FrameRate::FPS_25;
        let source = p.new_sequence("Source", SequenceSettings::default(), 1, 1, None);
        let seq = p.new_sequence("Sequence 01", SequenceSettings::default(), 1, 1, None);
        let mut clip = p.make_track_item(source, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(50)), rate).unwrap();
        let mut new = filmcraft_project::find_effect("rotate_3d").unwrap().instance();
        for axis in ["rot_x", "rot_y"] {
            new.param_mut(axis).unwrap().keyframes =
                vec![Keyframe::new(Tick::ZERO, ParamValue::Float(0.0)), Keyframe::new(rate.tick_of(25), ParamValue::Float(30.0))];
        }
        let mut old = new.clone();
        old.params.remove(REFERENCE_SIGN);
        clip.effects.extend([old, new]);
        let effects = clip.effects.clone();
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(clip);

        let opened = decode(&encode(&p, true)).unwrap().project;
        let reopened = decode(&encode(&opened, true)).unwrap().project;
        let item = &reopened.sequence(seq).unwrap().video_tracks[0].items[0];
        assert_eq!(item.effects, effects);
        let fx: Vec<_> = item.effects.iter().filter(|e| e.effect == "rotate_3d").collect();
        assert!(fx[0].param(REFERENCE_SIGN).is_none(), "the saved instance keeps the old tilt");
        assert_eq!(fx[1].param(REFERENCE_SIGN).map(|p| &p.value), Some(&ParamValue::Bool(true)), "the new instance keeps the reference tilt");
    }

    /// Opening a project written before graphic layers had uids assigns stable, unique identities
    /// without a schema upgrade. The old file still opens, and its two byte-identical layers (same
    /// geometry, different text) can no longer be confused after a reorder.
    #[test]
    fn opening_a_legacy_project_assigns_unique_graphic_layer_uids() {
        use filmcraft_project::graphic::{layer_indices, new_text_layer};
        use filmcraft_project::{ItemKind, SequenceSettings, TrackKind};
        use filmcraft_time::{FrameRate, Tick, TimeRange};
        let mut p = Project::new("Legacy graphics");
        let rate = FrameRate::FPS_25;
        let seq = p.new_sequence("Sequence 01", SequenceSettings::default(), 1, 1, None);
        let graphic = p.add_item("Graphic", filmcraft_project::Label::Rose, ItemKind::Graphic { width: 1920, height: 1080, rate }, None);
        let mut item = p.make_track_item(graphic, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(100)), rate).unwrap();
        item.effects = vec![new_text_layer("one", Default::default(), 100.0), new_text_layer("two", Default::default(), 100.0)];
        assert!(item.effects.iter().all(|e| filmcraft_project::gtemplate::layer_uid(e) == 0));
        p.sequence_mut(seq).unwrap().video_tracks[0].items = vec![item];
        let loaded = decode(&encode(&p, false)).expect("an old project still opens");
        let item = &loaded.project.sequence(seq).unwrap().video_tracks[0].items[0];
        let uids: Vec<u64> = layer_indices(&item.effects).into_iter().map(|i| filmcraft_project::gtemplate::layer_uid(&item.effects[i])).collect();
        assert_eq!(uids.len(), 2);
        assert!(uids.iter().all(|uid| *uid != 0), "opening assigned uids: {uids:?}");
        assert_ne!(uids[0], uids[1], "identical geometry and different text still get distinct identities");
        let again = decode(&encode(&loaded.project, false)).expect("the upgraded project round-trips");
        assert_eq!(again.project, loaded.project, "assigned uids are stable across saves");
    }

    /// A Warp Stabilizer analysis saved with its effect opens again unchanged, at the shared schema
    /// version (the optional field needs no schema step of its own), and a file without it still opens.
    #[test]
    fn warp_stabilizer_analysis_round_trips_without_a_schema_step() {
        use filmcraft_project::TrackMethod;
        use filmcraft_project::effect::{StabilizerAnalysis, pack_steps};
        use filmcraft_project::{ItemKind, SequenceSettings, TrackKind};
        use filmcraft_time::{FrameRate, Tick, TimeRange};
        let mut p = Project::new("Stabilized");
        let rate = FrameRate::FPS_25;
        let seq = p.new_sequence("Sequence 01", SequenceSettings::default(), 1, 1, None);
        let graphic = p.add_item("Graphic", filmcraft_project::Label::Rose, ItemKind::Graphic { width: 1920, height: 1080, rate }, None);
        let mut item = p.make_track_item(graphic, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(100)), rate).unwrap();
        let mut fx = filmcraft_project::find_effect("warp_stabilizer").expect("Warp Stabilizer is a built-in effect").instance();
        let steps = pack_steps(&[[1.0, -2.0, 0.01, 0.0], [0.5, 0.25, -0.02, 0.001]]);
        let analysis = StabilizerAnalysis {
            clip: 42,
            fps: 25.0,
            width: 480,
            height: 270,
            method: TrackMethod::Position,
            detailed: false,
            identity: filmcraft_project::effect::steps_identity(&steps),
            steps,
        };
        fx.analysis = Some(analysis.clone());
        item.effects.push(fx);
        p.sequence_mut(seq).unwrap().video_tracks[0].items = vec![item];
        let bytes = encode(&p, false);
        let loaded = decode(&bytes).expect("a project with an analysis opens");
        assert_eq!(loaded.schema_version, SCHEMA_VERSION);
        assert!(!loaded.migrated());
        let fx = loaded.project.sequence(seq).unwrap().video_tracks[0].items[0].effects.iter().find(|e| e.effect == "warp_stabilizer").unwrap();
        assert_eq!(fx.analysis.as_ref(), Some(&analysis));
        // a file written without the field (an older build) opens with no analysis
        let mut doc: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(serde_json::to_string(&doc).unwrap().contains("\"analysis\""), "the analysis is written with the effect");
        fn strip(v: &mut Value) {
            match v {
                Value::Object(o) => {
                    o.remove("analysis");
                    o.values_mut().for_each(strip);
                }
                Value::Array(a) => a.iter_mut().for_each(strip),
                _ => {}
            }
        }
        strip(&mut doc);
        let older = decode(&serde_json::to_vec(&doc).unwrap()).expect("a file without analyses opens");
        let fx = older.project.sequence(seq).unwrap().video_tracks[0].items[0].effects.iter().find(|e| e.effect == "warp_stabilizer").unwrap();
        assert!(fx.analysis.is_none());
    }

    #[test]
    fn roundtrip_current() {
        let p = Project::new("Round Trip");
        for pretty in [true, false] {
            let b = encode(&p, pretty);
            let l = decode(&b).unwrap();
            assert_eq!(l.project, p);
            assert_eq!(l.schema_version, SCHEMA_VERSION);
            assert!(!l.migrated());
            assert_eq!(l.generator.as_deref(), Some(generator().as_str()));
        }
    }

    #[test]
    fn damaged_script_ids_are_rejected_and_missing_links_are_unbound_on_load() {
        use filmcraft_project::{ItemId, ItemKind, Label, ScriptColor, ScriptDocument, ScriptSlate, ScriptSlateId, ScriptTake, ScriptTakeId};
        use std::sync::Arc;
        let mut p = Project::new("script validation");
        let doc = ScriptDocument::from_text("one\ntwo").unwrap();
        let first = doc.lines[0].id;
        let second = doc.lines[1].id;
        let script = p.add_item("dialogue", Label::Blue, ItemKind::Script(Arc::new(doc)), None);
        assert!(decode(&encode(&p, false)).is_ok());
        // Earlier Script builds saved these items in schema 17, and builds before the shared Script
        // step in schema 18. Shared migrations must keep them.
        for version in [17, 18] {
            let mut older: Value = serde_json::from_slice(&encode(&p, false)).unwrap();
            older["schema_version"] = Value::from(version);
            let loaded = decode(&serde_json::to_vec(&older).unwrap()).unwrap();
            assert!(loaded.migrated());
            assert_eq!(loaded.project, p);
        }
        let doc = p.item_mut(script).unwrap().as_script_mut().unwrap();
        doc.lines[1].id = first;
        assert!(matches!(decode(&encode(&p, false)), Err(FormatError::Corrupt(_))));
        let doc = p.item_mut(script).unwrap().as_script_mut().unwrap();
        doc.lines[1].id = second;
        doc.next_id = second.0;
        assert!(matches!(decode(&encode(&p, false)), Err(FormatError::Corrupt(_))));
        let doc = p.item_mut(script).unwrap().as_script_mut().unwrap();
        doc.next_id = 5;
        doc.slates.push(ScriptSlate {
            outline_color: ScriptColor::Rose,
            id: ScriptSlateId(3),
            name: "setup".into(),
            thumbnail_line: None,
            thumbnail_x: None,
            takes: vec![ScriptTake {
                id: ScriptTakeId(4),
                source: Some(ItemId(999)),
                source_name: "gone".into(),
                start_line: first,
                end_line: second,
                thumbnail_time: None,
                color: ScriptColor::Blue,
                line_colors: vec![],
                offscreen_lines: vec![],
                marks: vec![],
                source_identity: None,
            }],
        });
        // Both load repairs must apply together: stale project IDs and missing Script sources.
        p.next_id = script.0;
        let repaired = decode(&encode(&p, false)).unwrap();
        assert!(repaired.project.next_id > script.0);
        assert_eq!(repaired.project.item(script).unwrap().as_script().unwrap().slates[0].outline_color, ScriptColor::Rose);
        let take = &repaired.project.item(script).unwrap().as_script().unwrap().slates[0].takes[0];
        assert_eq!(take.source, None);
        assert_eq!(take.source_name, "gone");
        p.item_mut(script).unwrap().as_script_mut().unwrap().slates[0].takes[0].source = None;
        assert!(decode(&encode(&p, false)).is_ok(), "unlinked take slots remain valid");
    }

    #[test]
    fn oversized_embedded_luts_are_dropped_on_load() {
        let mut p = Project::new("LUT limit");
        p.luts.push(filmcraft_project::ProjectLut {
            id: "huge".into(),
            name: "huge".into(),
            source_path: None,
            format: "cube".into(),
            text: "#".repeat(filmcraft_project::MAX_LUT_TEXT_BYTES + 1).into(),
        });
        let loaded = decode(&encode(&p, false)).unwrap();
        assert!(loaded.project.luts.is_empty());
    }

    /// What is open is stored beside the project. A file without it, or with one that cannot be
    /// read, opens all the same.
    #[test]
    fn the_view_is_kept_beside_the_project_and_never_stops_a_file_from_opening() {
        use filmcraft_project::{ItemId, SequenceSettings, SequenceView};
        let mut p = Project::new("Tabs");
        let seq = p.new_sequence("Sequence 01", SequenceSettings::default(), 1, 1, None);
        let view = ProjectView {
            script_tabs: Default::default(),
            open_sequences: vec![seq],
            active_sequence: Some(seq),
            sequences: [(seq, SequenceView { pps: 80.0, scroll: 1.5, v_scroll: 0.0, a_scroll: 4.0, video_track_h: 60.0, audio_track_h: 56.0 })].into(),
            playheads: [(seq, filmcraft_time::Tick(3 * filmcraft_time::TICKS_PER_SECOND))].into(),
        };
        for pretty in [true, false] {
            let l = decode(&encode_with_view(&p, Some(&view), pretty)).unwrap();
            assert_eq!((l.view.as_ref(), &l.project), (Some(&view), &p));
            assert_eq!(decode(&encode(&p, pretty)).unwrap().view, None);
        }
        // the project is the same bytes with or without a view beside it
        let mut doc: Value = serde_json::from_slice(&encode_with_view(&p, Some(&view), false)).unwrap();
        assert_eq!(doc["project"], serde_json::from_slice::<Value>(&encode(&p, false)).unwrap()["project"]);
        // a view that is not one: dropped, the project loads
        for junk in [serde_json::json!(7), serde_json::json!({"open_sequences": {"a": 1}}), serde_json::json!({"sequences": [1]}), Value::Null] {
            doc["view"] = junk;
            let l = decode(&serde_json::to_vec(&doc).unwrap()).unwrap();
            assert_eq!((l.view, &l.project), (None, &p));
        }
        // unknown ids are not this crate's business (the editor checks them against the project)
        doc["view"] = serde_json::json!({"open_sequences": [424242]});
        assert_eq!(decode(&serde_json::to_vec(&doc).unwrap()).unwrap().view.unwrap().open_sequences, [ItemId(424242)]);
    }

    /// A clip with unresolved "auto" points (NaN) is written with `null` coordinates. Such a file
    /// used to be refused as damaged; it opens, and the points are still "auto".
    #[test]
    fn auto_points_written_as_null_open_again() {
        use filmcraft_project::{ItemKind, SequenceSettings, TrackKind};
        use filmcraft_time::{FrameRate, Tick, TimeRange};
        let mut p = Project::new("Imported");
        let layer = p.add_item(
            "Layer",
            filmcraft_project::Label::Iris,
            ItemKind::AdjustmentLayer { width: 3840, height: 2160, rate: FrameRate::FPS_24, duration: FrameRate::FPS_24.tick_of(48) },
            None,
        );
        let seq = p.new_sequence("Sequence 01", SequenceSettings::default(), 1, 1, None);
        let ti = p.make_track_item(layer, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(48)), FrameRate::FPS_24).unwrap();
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(ti);
        for pretty in [true, false] {
            let bytes = encode(&p, pretty);
            let text = String::from_utf8(bytes.clone()).unwrap();
            assert!(text.replace([' ', '\n'], "").contains(r#"{"Vec2":{"x":null,"y":null}}"#), "the file holds NaN points as null");
            let l = decode(&bytes).unwrap_or_else(|e| panic!("a file with `null` points is refused: {e}"));
            let motion = l.project.sequence(seq).unwrap().video_tracks[0].items[0].effect("motion").unwrap().clone();
            let anchor = motion.params["anchor"].value.as_vec2().unwrap();
            assert!(anchor.x.is_nan() && anchor.y.is_nan(), "still auto");
            assert_eq!(motion.params["scale"].value.as_f64(), Some(100.0));
            assert_eq!(encode(&l.project, pretty), bytes, "and the file is written back the same");
            // a `null` where no "auto" exists is still a damaged file
            let broken = text.replacen("3840", "null", 1);
            assert!(matches!(decode(broken.as_bytes()), Err(FormatError::Corrupt(_))));
        }
    }

    #[test]
    fn envelope_has_explicit_schema_version() {
        let v: Value = serde_json::from_slice(&encode(&Project::new("x"), true)).unwrap();
        assert_eq!(v["schema_version"], SCHEMA_VERSION);
        assert_eq!(v["format"], FORMAT_ID);
        assert!(v["project"]["items"].is_object());
        assert!(v["project"].get("version").is_none());
    }

    #[test]
    fn refuses_newer() {
        let mut v: Value = serde_json::from_slice(&encode(&Project::new("x"), false)).unwrap();
        v["schema_version"] = Value::from(SCHEMA_VERSION + 1);
        let e = decode(&serde_json::to_vec(&v).unwrap()).unwrap_err();
        assert!(matches!(e, FormatError::TooNew { .. }));
        assert!(e.to_string().contains("newer version of FilmCraft"), "{e}");
    }

    #[test]
    fn rejects_foreign_and_damaged() {
        assert!(matches!(decode(br#"{"hello": 1}"#), Err(FormatError::NotAProject(_))));
        assert!(matches!(decode(br#"{"format":"other","schema_version":1}"#), Err(FormatError::NotAProject(_))));
        let b = encode(&Project::new("x"), false);
        assert!(matches!(decode(&b[..b.len() / 2]), Err(FormatError::Corrupt(_))));
    }

    #[test]
    fn chain_runs_each_step_in_order() {
        fn a(mut d: Value) -> Result<Value, String> {
            d["trail"] = Value::from(format!("{}a", d["trail"].as_str().unwrap_or("")));
            Ok(d)
        }
        fn b(mut d: Value) -> Result<Value, String> {
            d["trail"] = Value::from(format!("{}b", d["trail"].as_str().unwrap_or("")));
            Ok(d)
        }
        fn fail(_: Value) -> Result<Value, String> {
            Err("boom".into())
        }
        let table: &[Migration] = &[a, b, a];
        let out = migrate_with(table, serde_json::json!({}), 1).unwrap();
        assert_eq!(out["trail"], "aba");
        assert_eq!(out["schema_version"], 4);
        let out = migrate_with(table, serde_json::json!({}), 3).unwrap();
        assert_eq!(out["trail"], "a");
        let out = migrate_with(table, serde_json::json!({"x": 1}), 4).unwrap();
        assert_eq!(out, serde_json::json!({"x": 1}));
        assert!(matches!(migrate_with(table, serde_json::json!({}), 5), Err(FormatError::TooNew { found: 5, supported: 4 })));
        let e = migrate_with(&[a, fail], serde_json::json!({}), 1).unwrap_err();
        assert!(matches!(e, FormatError::Migration { from: 2, .. }), "{e}");
    }
}
