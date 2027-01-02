//! Video Scopes: Vectorscope YUV / HLS, Histogram, Parade (RGB / YUV / RGB-White) and Waveform
//! (RGB / Luma / YC / YC no Chroma) of the Program frame, in a grid when several are shown.
//!
//! On GPU devices, shared craft-scopes draws all five traces from the displayed Program texture
//! or a separate signal. Software rendering uses the scope worker. VideoScopes owns the cells,
//! graticules and targets. The panel chrome is the footer (colour space, wrench, Clamp Signal,
//! 8 Bit / Float / HDR) and the settings menu (wrench or right-click: Presets, the scopes,
//! Waveform / Parade Type, Colour Space, Brightness, Vectorscope Targets).
//!
//! Automation ids: `scopes.view.<kind>` (each scope), `scopes.wrench`, `scopes.clamp`,
//! `scopes.scale`, `scopes.space`; menu items `scopes.menu.<kind>`, `scopes.menu.preset.<n>`,
//! `scopes.menu.waveformType.<type>`, `scopes.menu.paradeType.<type>`,
//! `scopes.menu.colorSpace.<space>`, `scopes.menu.brightness.<b>`, `scopes.menu.targets.<75|100>`;
//! `scopes.hdrWaveform` while levels are shown in cd/m². State: `ui.panels.scopes`.

#[cfg(test)]
#[path = "scopes_gpu_tests.rs"]
mod gpu_tests;
mod live;

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use craft::behavior::IconId;
use craft::imaging::scopes::{HUES, SATURATIONS};
use craft::imaging::ui::{
    ChannelColor, ChannelOverlay, HistogramSet, LevelCodes, LevelFrame, LevelScale, ScopeChannel, ScopeTarget, VectorscopeFrame, VideoScope, VideoScopeFrame,
    VideoScopes,
};
use craft::theme::variant::Tone;
use craft::ui::bars::{Bar, BarKind};
use craft::ui::buttons::IconButton;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Entry, Gap, Props as _, Show as _, ShowContainer as _, Trigger};
use craft::ui::display::{Divider, Text};
use craft::ui::layout_components::Stack;
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::pickers::Select;
use craft::ui::runtime::env::with_env;
use craft::ui::style::DataChannel;
use egui::{Rect, Response};
use filmcraft_engine::effects_mute::render_revision_of;
use filmcraft_scopes::{self as sc, Brightness, ColorSpace, ParadeType, Params, Scale, ScopeKind, Signal, Targets, WaveformType};

use crate::FilmcraftApp;
use crate::frames::{FrameKey, Target};
use crate::panels::panel_state::{SCOPE_PRESETS, ScopesState};
use crate::scope_worker::Done;

/// A frame prepared for the scopes.
#[derive(Clone)]
pub struct ScopeFrame {
    pub signal: Arc<Signal>,
    /// Identity of the frame (cache key).
    pub key: u64,
    /// PQ code values of a working-space render (levels in cd/m²).
    pub pq: bool,
    pub space: ColorSpace,
    /// The signal is of the frame and project revision asked for, not an earlier one kept
    /// while the new one is made.
    pub exact: bool,
}

fn hash_of(v: impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// Identity of a measured signal: every input that changes the sampled values (the frame's
/// target, time, revision and render size, and whether the values are PQ).
fn signal_key(k: FrameKey, pq: bool) -> u64 {
    hash_of((k, pq))
}

/// Whether `k` was rendered at project revision `floor` or later, with the effects muted or not.
fn not_before(k: FrameKey, floor: u64) -> bool {
    render_revision_of(k.revision) >= floor
}

/// The newest candidate whose image is still cached and improves on `current` (if `current` is a
/// measurement of the same sequence and frame), the scopes' own render (`own`) on a tie.
/// A key can outlive its image: the Program monitor keeps a texture key after its CPU image is
/// evicted, so a newer key with nothing behind it does not hide an available older render, while an
/// older cached render must not replace a newer signal already measured for the same frame.
fn newest_cached<T>(shown: Option<FrameKey>, own: Option<FrameKey>, current: Option<FrameKey>, get: impl Fn(&FrameKey) -> Option<T>) -> Option<(FrameKey, T)> {
    let improves = |k: FrameKey, is_own: bool| match current {
        Some(c) if c.target == k.target && c.frame == k.frame => k.revision > c.revision || (is_own && k.revision == c.revision && k != c),
        _ => true,
    };
    [(shown, false), (own, true)]
        .into_iter()
        .filter_map(|(k, is_own)| k.filter(|&k| improves(k, is_own)).map(|k| (k, is_own)))
        .filter_map(|(k, is_own)| get(&k).map(|v| (k, is_own, v)))
        .max_by_key(|(k, is_own, _)| (k.revision, *is_own))
        .map(|(k, _, v)| (k, v))
}

/// While playing, a new HDR scope render starts at most this often: it renders (and decodes) the
/// frame a second time, next to the Program monitor's own work.
const HDR_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// A scope signal the worker made, whether it holds PQ code values, and the render it measured
/// (the frame asked for or, while that renders, a recent stand-in: #4567).
struct SignalOut {
    source: (u64, filmcraft_project::ItemId),
    signal: Arc<Signal>,
    pq: bool,
    measured: FrameKey,
}

/// Whether the newest signal the scope worker finished for `slot` (`"program"`, `"reference"`)
/// holds PQ code values: `None` until the worker has made one.
pub fn worker_signal_pq(app: &FilmcraftApp, slot: &str) -> Option<bool> {
    let (_, done) = app.scope_worker.result(&format!("signal-{slot}"))?;
    let source = (app.session.document_epoch, app.session.state.active_sequence?);
    done.downcast_ref::<SignalOut>().filter(|o| o.source == source).map(|o| o.pq)
}

/// The render the newest signal the scope worker finished for `slot` (`"program"`,
/// `"reference"`) measured, and that signal: `None` until the worker has made one.
pub fn worker_signal(app: &FilmcraftApp, slot: &str) -> Option<(FrameKey, Arc<Signal>)> {
    let (_, done) = app.scope_worker.result(&format!("signal-{slot}"))?;
    let source = (app.session.document_epoch, app.session.state.active_sequence?);
    done.downcast_ref::<SignalOut>().filter(|o| o.source == source).map(|o| (o.measured, o.signal.clone()))
}

/// The active sequence's frame `frame` for the scopes: the monitor picture (¼ resolution, from
/// the frame workers at priority `prio`) or, for Rec. 2100 scopes of an HDR sequence, a small
/// working-space render. Both are turned into a signal on the scope worker, never in the UI pass.
/// While a new frame renders, the newest one ready for a recent revision stands in (#4567); until
/// that is measured, the previous signal of this document, sequence and encoding stays, so a seek
/// or an edit keeps the last counts or traces until the new ones land.
fn frame_signal(app: &mut FilmcraftApp, ctx: &egui::Context, slot: &str, frame: i64, st: &ScopesState, prio: u32) -> Option<ScopeFrame> {
    let seq_id = app.session.state.active_sequence?;
    let q = app.session.active_sequence()?;
    let hdr_seq = q.settings.color.working.is_hdr();
    let space = st.color_space.resolve(hdr_seq);
    let pq = hdr_seq && space == ColorSpace::Rec2100;
    let rate = q.settings.frame_rate;
    let rev = app.session.monitor_revision();
    let source = (app.session.document_epoch, seq_id);
    // A frame key names a sequence by its project-local id and has no document in it, and the
    // frame server keeps its renders when another project replaces this one. Revisions only
    // grow, so a render from before the first revision this panel saw in this document is of
    // another one and never stands in.
    let floor_id = egui::Id::unique(("scope-document-floor", slot));
    let newest = app.session.render_revision();
    let floor = ctx.data_mut(|d| {
        let first = d.get_temp::<(u64, u64)>(floor_id).filter(|(epoch, _)| *epoch == source.0).map_or(newest, |(_, first)| first.min(newest));
        d.insert_temp(floor_id, (source.0, first));
        first
    });
    let fkey = FrameKey { target: Target::Sequence(seq_id), frame, size: 250, revision: rev, draft: false };
    // A signal's key is its document and sequence and the render it measured.
    let key_of = |measured: FrameKey| hash_of((source, signal_key(measured, pq)));
    let key = key_of(fkey);
    // The worker retains the newest result for each slot. Never carry a signal
    // across sequences or documents, even when their frame numbers coincide.
    let wslot = format!("signal-{slot}");
    let wanted = key;
    let kept = app.scope_worker.result(&wslot).and_then(|(key, done)| {
        let out = done.downcast_ref::<SignalOut>()?;
        (out.source == source && out.pq == pq).then(|| (ScopeFrame { signal: out.signal.clone(), key, pq, space, exact: key == wanted }, out.measured))
    });
    let (cached, current) = kept.map_or((None, None), |(s, m)| (Some(s), Some(m)));
    // The render last handed to the worker for this slot, while it is queued or running: a
    // stand-in is never older than it, or an older measurement queued behind a newer one would
    // replace it and move the signal backwards.
    let asked_id = egui::Id::unique(("scope-signal-asked", slot));
    let asked = || ctx.data(|d| d.get_temp::<((u64, filmcraft_project::ItemId), FrameKey, bool)>(asked_id));
    let note_asked = |measured: FrameKey, pq: bool| ctx.data_mut(|d| d.insert_temp(asked_id, (source, measured, pq)));
    if cached.as_ref().is_some_and(|s| s.exact) {
        return cached;
    }
    if pq {
        let at = egui::Id::unique(("scope-signal-at", slot));
        let now = web_time::Instant::now();
        let last: Option<web_time::Instant> = ctx.data(|d| d.get_temp(at));
        if !app.playback.playing || last.is_none_or(|t| now.duration_since(t) >= HDR_INTERVAL) {
            ctx.data_mut(|d| d.insert_temp(at, now));
            note_asked(fkey, true);
            let (project, pool, services, t) = (app.session.monitor_project(), app.session.media.clone(), app.session.services.clone(), rate.tick_of(frame));
            app.scope_worker.submit(ctx, &wslot, key, move || {
                let provider = pool.provider(project.clone(), services);
                let signal = Arc::new(filmcraft_engine::scopes::scope_signal_of(&project, seq_id, &provider, t, 0.125, true));
                Some(Arc::new(SignalOut { source, signal, pq: true, measured: fkey }) as Done)
            });
        }
    } else {
        let project = app.session.monitor_project();
        app.frames.request(fkey, rate.tick_of(frame), 0.25, &project, prio);
        // A dragged value (a colour wheel, a slider) makes a revision per pass, so the frame
        // asked for is never ready yet: measure the newest one rendered for a recent revision
        // instead of the picture from before the drag (#4567). The Program monitor's picture
        // of this frame counts too: its jobs come first, so while each render takes longer than
        // a pass the scopes' own ones wait for the mouse to rest.
        let own = app.frames.recent(fkey, 1, 0, crate::frames::PLAYING_REVISION_LAG).filter(|k| not_before(*k, floor));
        let shown = app.program_shown.filter(|k| {
            k.target == fkey.target
                && k.frame == frame
                && !k.draft
                && k.revision <= rev
                && not_before(*k, floor)
                && k.revision.saturating_add(crate::frames::PLAYING_REVISION_LAG) >= rev
        });
        // The render the worker was last asked to measure in this document while work for the
        // slot is still queued or running (once it is idle its newest result, `cached`, says what
        // was measured: a request the worker took as already running or done may never have
        // replaced a queued one for another frame), else the one it last measured, unless from a
        // later revision.
        let outstanding = app.scope_worker.busy(&wslot);
        let asked = asked().filter(|(s, _, pq)| outstanding && *s == source && !*pq).map(|(_, m, _)| m);
        let current = asked.or(current).filter(|m| m.revision <= rev);
        if let Some((measured, img)) = newest_cached(shown, own, current, |k| app.frames.get(k)) {
            note_asked(measured, false);
            app.scope_worker.submit(ctx, &wslot, key_of(measured), move || {
                Some(Arc::new(SignalOut { source, signal: Arc::new(Signal::from_rgba8(img.w, img.h, &img.px)), pq: false, measured }) as Done)
            });
        }
    }
    cached
}

pub(super) struct ScopePicture {
    space: ColorSpace,
    pq: bool,
    gpu_unavailable: bool,
    software: Option<ScopeFrame>,
    textures: Vec<egui::TextureId>,
}

/// Pick one source for the whole grid. A pending GPU picture must never enqueue
/// CPU trace computation, including when a vectorscope shares a grid with levels.
pub(super) fn scope_picture(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    slot: &str,
    frame: Option<i64>,
    shown: &[ScopeKind],
    st: &ScopesState,
    prio: u32,
) -> ScopePicture {
    let hdr = app.session.active_sequence().is_some_and(|q| q.settings.color.working.is_hdr());
    let space = st.color_space.resolve(hdr);
    let mut picture = ScopePicture { space, pq: hdr && space == ColorSpace::Rec2100, gpu_unavailable: false, software: None, textures: Vec::new() };
    if let Some(frame) = frame
        && !shown.is_empty()
    {
        if app.gpu.is_none() || crate::panels::menu_commands::software_renderer(app) {
            picture.software = frame_signal(app, ctx, slot, frame, st, prio);
        } else if app.supports_gpu_scopes() {
            picture.textures = live::textures(app, ctx, slot, frame, shown, st, prio).unwrap_or_default();
        } else {
            // Some adapters support compositing but lack compute or storage textures.
            picture.gpu_unavailable = true;
        }
    }
    picture
}

/// The Video Scopes panel.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let st = app.ui.panels.scopes.clone();
    let ctx = ui.ctx().clone();
    let frame = app.session.state.active_sequence.map(|_| app.session.sequence_rate().frame_at(app.session.playhead()));
    // while playing, scopes come after the Program monitor's prefetch
    let prio = if app.playback.playing { 40 } else { 2 };
    let picture = scope_picture(app, &ctx, "program", frame, &st.shown, &st, prio);
    let space = picture.space;
    let viewer: &FilmcraftApp = app;
    let mut footer_picks = Vec::new();
    let body = Stack::new().fill().gap(Gap::None).footer(|ui, _| footer_picks = footer(ui, &st, space)).show_at(ui, rect, |ui, _| {
        let view = ScopesView { slot: "program", key: "scopes", outline: None };
        let scopes = show_scopes(viewer, ui, view, &st.shown, &picture, &st);
        // right-click anywhere on the scopes: the settings menu
        Menu::context(tl!("Video Scopes"), &scopes).show(ui, |ui, _| settings_menu(&st, ui)).inner.flatten()
    });
    for id in body.inner.flatten().into_iter().chain(footer_picks) {
        apply_menu_id(&mut app.ui.panels.scopes, &id);
    }
}

/// The automation id of a signal scale's menu row.
fn scale_id(s: Scale) -> String {
    format!("scopes.menu.scale.{}", s.label().replace(' ', ""))
}

/// The footer: the colour space, then the wrench (the settings menu), Clamp Signal and the signal
/// scale at the end. Returns the settings ids it picked, each applied through [`apply_menu_id`].
fn footer(ui: &mut egui::Ui, st: &ScopesState, space: ColorSpace) -> Vec<String> {
    let label = match space {
        ColorSpace::Rec2100 => "Rec. 2100".to_string(),
        s => crate::i18n::t(s.label()).to_string(),
    };
    let mut scale = st.scale;
    let mut clamp = st.clamp;
    let entries: Vec<Entry<Scale>> = Scale::ALL.into_iter().map(|s| Entry::new(s, crate::i18n::t(s.label())).full_key(scale_id(s))).collect();
    let mut picked = None;
    Bar::new(tl!("Video Scopes"), BarKind::Status)
        .trailing(|ui, _| {
            let wrench = IconButton::new(IconId::new("wrench")).label(tl!("Scope settings")).automation_key("scopes.wrench").show(ui);
            picked = Menu::new(tl!("Scope settings")).opened_by(&wrench.response, Trigger::Click).show(ui, |ui, _| settings_menu(st, ui)).inner.flatten();
            Checkbox::new(Bind::bound(&mut clamp)).label(tl!("Clamp Signal")).automation_key("scopes.clamp").show(ui);
            // Production's signal scale dropdown stood 76 points wide, roomier than its widest entry.
            craft::ui::layout_components::Stack::new().sizing(craft::ui::contract::Sizing::RoleWidth(craft::ui::contract::LeastWidth::Points(76))).show(
                ui,
                |ui, _| {
                    Select::new(tl!("Signal scale"), Bind::bound(&mut scale), &entries)
                        .sizing(craft::ui::contract::Sizing::FillWidth)
                        .automation_key("scopes.scale")
                        .show(ui);
                },
            );
        })
        .show(ui, |ui, _| {
            Text::new(label.clone()).automation_key("scopes.space").show(ui);
        });
    // only what the footer itself changed (the wrench menu may have changed more)
    let mut ids: Vec<String> = picked.into_iter().collect();
    if scale != st.scale {
        ids.push(scale_id(scale));
    }
    if clamp != st.clamp {
        ids.push("scopes.menu.clamp".into());
    }
    ids
}

fn menu_row(ui: &mut egui::Ui, picked: &mut Option<String>, id: String, label: &str, on: bool) {
    if MenuItem::new(label.to_owned()).check(on).automation_key(id.clone()).show(ui).ran {
        *picked = Some(id);
    }
}

/// The scopes' settings menu (wrench and right-click): the id of the row picked in this pass.
pub fn settings_menu(st: &ScopesState, ui: &mut egui::Ui) -> Option<String> {
    let mut picked = None;
    Menu::submenu_row_keyed(ui, tl!("Presets"), "scopes.menu.presets", true, None, |ui, _| {
        for (i, p) in SCOPE_PRESETS.iter().enumerate() {
            menu_row(ui, &mut picked, format!("scopes.menu.preset.{i}"), crate::i18n::t(p.0), st.preset == p.0);
        }
    });
    // production's groups: presets, the scopes, their types, the signal
    Divider::horizontal().show(ui);
    for k in ScopeKind::ALL {
        let label = match k {
            ScopeKind::Parade => tlf!("Parade ({kind})", kind = crate::i18n::t(st.parade_type.label())),
            ScopeKind::Waveform => tlf!("Waveform ({kind})", kind = crate::i18n::t(st.waveform_type.label())),
            k => crate::i18n::t(k.label()).to_string(),
        };
        menu_row(ui, &mut picked, format!("scopes.menu.{}", k.name()), &label, st.shown.contains(&k));
    }
    Divider::horizontal().show(ui);
    Menu::submenu_row_keyed(ui, tl!("Parade Type"), "scopes.menu.paradeTypes", true, None, |ui, _| {
        for p in ParadeType::ALL {
            menu_row(ui, &mut picked, format!("scopes.menu.paradeType.{}", serde_name(&p)), crate::i18n::t(p.label()), st.parade_type == p);
        }
    });
    Menu::submenu_row_keyed(ui, tl!("Waveform Type"), "scopes.menu.waveformTypes", true, None, |ui, _| {
        for w in WaveformType::ALL {
            menu_row(ui, &mut picked, format!("scopes.menu.waveformType.{}", serde_name(&w)), crate::i18n::t(w.label()), st.waveform_type == w);
        }
    });
    Menu::submenu_row_keyed(ui, tl!("Vectorscope Targets"), "scopes.menu.vectorscopeTargets", true, None, |ui, _| {
        for v in [Targets::Percent75, Targets::Percent100] {
            menu_row(ui, &mut picked, format!("scopes.menu.targets.{}", serde_name(&v)), crate::i18n::t(v.label()), st.targets == v);
        }
    });
    Divider::horizontal().show(ui);
    Menu::submenu_row_keyed(ui, tl!("Colour Space"), "scopes.menu.colorSpaces", true, None, |ui, _| {
        for c in ColorSpace::ALL {
            menu_row(ui, &mut picked, format!("scopes.menu.colorSpace.{}", serde_name(&c)), crate::i18n::t(c.label()), st.color_space == c);
        }
    });
    Menu::submenu_row_keyed(ui, tl!("Brightness"), "scopes.menu.brightnesses", true, None, |ui, _| {
        for b in Brightness::ALL {
            menu_row(ui, &mut picked, format!("scopes.menu.brightness.{}", serde_name(&b)), crate::i18n::t(b.label()), st.brightness == b);
        }
    });
    Menu::submenu_row_keyed(ui, tl!("Signal Scale"), "scopes.menu.scales", true, None, |ui, _| {
        for s in Scale::ALL {
            menu_row(ui, &mut picked, scale_id(s), crate::i18n::t(s.label()), st.scale == s);
        }
    });
    menu_row(ui, &mut picked, "scopes.menu.clamp".into(), tl!("Clamp Signal"), st.clamp);
    picked
}

fn serde_name<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

/// Apply a settings menu item by its automation id (`scopes.menu.…`).
pub fn apply_menu_id(st: &mut ScopesState, id: &str) -> bool {
    let Some(rest) = id.strip_prefix("scopes.menu.") else { return false };
    let from = |s: &str, all: &[String]| all.iter().position(|x| x == s);
    if let Some(i) = rest.strip_prefix("preset.").and_then(|n| n.parse::<usize>().ok()) {
        return SCOPE_PRESETS.get(i).is_some_and(|p| st.apply_preset(p.0));
    }
    if let Some(k) = ScopeKind::ALL.into_iter().find(|k| k.name() == rest) {
        st.toggle(k);
        return true;
    }
    let (group, name) = rest.split_once('.').unwrap_or((rest, ""));
    let ok = match group {
        "paradeType" => from(name, &ParadeType::ALL.map(|x| serde_name(&x))).map(|i| st.parade_type = ParadeType::ALL[i]).is_some(),
        "waveformType" => from(name, &WaveformType::ALL.map(|x| serde_name(&x))).map(|i| st.waveform_type = WaveformType::ALL[i]).is_some(),
        "targets" => from(name, &[Targets::Percent75, Targets::Percent100].map(|x| serde_name(&x)))
            .map(|i| st.targets = [Targets::Percent75, Targets::Percent100][i])
            .is_some(),
        "colorSpace" => from(name, &ColorSpace::ALL.map(|x| serde_name(&x))).map(|i| st.color_space = ColorSpace::ALL[i]).is_some(),
        "brightness" => from(name, &Brightness::ALL.map(|x| serde_name(&x))).map(|i| st.brightness = Brightness::ALL[i]).is_some(),
        "scale" => Scale::from_name(name).map(|s| st.scale = s).is_some(),
        "clamp" => {
            st.clamp = !st.clamp;
            true
        }
        _ => false,
    };
    if ok && !matches!(group, "colorSpace" | "brightness" | "targets") {
        st.preset.clear();
    }
    ok
}

/// Scope parameters; `rows` = the levels of a waveform or parade.
fn params(st: &ScopesState, sf: &ScopeFrame, rows: usize) -> Params {
    Params { matrix: sf.space.matrix(), clamp: st.clamp, rows, ..Params::default() }
}

/// Levels on a cd/m² axis: HDR frames, or the HDR scale.
fn nits_axis(st: &ScopesState, sf: &ScopeFrame) -> bool {
    sf.pq || st.scale == Scale::Hdr
}

/// The level axis of `sf` under the settings `st`: cd/m² for HDR, else percent of the signal range.
fn level_scale(st: &ScopesState, sf: Option<&ScopeFrame>) -> LevelScale {
    let nits = sf.map_or(st.scale == Scale::Hdr, |sf| nits_axis(st, sf));
    let codes = if st.scale == Scale::Float { LevelCodes::Float } else { LevelCodes::Bits8 };
    let range = Params { clamp: st.clamp, ..Params::default() }.range();
    if nits { LevelScale::nits(10_000.0) } else { LevelScale::percent(range, codes) }
}

/// The frame's signal on the axis the scale asks for (SDR frames on the HDR scale go to PQ).
fn plotted(st: &ScopesState, sf: &ScopeFrame) -> Arc<Signal> {
    if st.scale == Scale::Hdr && !sf.pq { Arc::new(sf.signal.map(|c| c.map(sc::sdr_to_pq))) } else { sf.signal.clone() }
}

/// The levels a waveform or parade is counted in. The plot's height is the framework's, so the
/// counts take the most levels a plot shows and levels are not resampled.
const LEVEL_ROWS: usize = 256;

/// Signal value of the vectorscope's outer ring: saturation 1 of the polar grid.
const RING: f32 = 0.5;

/// The counts of one level scope: channel-major, each channel level-major with columns across.
struct Levels {
    counts: Vec<u32>,
    columns: usize,
    levels: usize,
    channels: usize,
    /// The channels overlay across the whole plot (an RGB waveform's traces in their colours).
    overlaid: bool,
}

impl Levels {
    /// The traces of `w`: each its own channel (`separate`, the parade's panels and the RGB
    /// waveform's coloured traces) or added into one (a luma or YC waveform).
    fn of(w: &sc::Waveform, separate: bool) -> Option<Levels> {
        let first = w.traces.first()?;
        let (columns, levels) = (first.cols, first.rows);
        let counts = if separate {
            w.traces.iter().flat_map(|g| g.data.iter().copied()).collect()
        } else {
            let mut sum = vec![0u32; columns * levels];
            for g in &w.traces {
                for (s, c) in sum.iter_mut().zip(&g.data) {
                    *s = s.saturating_add(*c);
                }
            }
            sum
        };
        Some(Levels { counts, columns, levels, channels: if separate { w.traces.len() } else { 1 }, overlaid: false })
    }

    /// A YC waveform's luma and chroma traces over each other in their own tints: Y in the luma tint, C in the blue
    /// (the overlaid frame's fourth and third channels; red and green stay empty).
    fn luma_chroma(w: &sc::Waveform) -> Option<Levels> {
        let (y, c) = (w.trace("Y")?, w.trace("C")?);
        let (columns, levels) = (y.cols, y.rows);
        let cells = columns.checked_mul(levels)?;
        if (c.cols, c.rows) != (columns, levels) || y.data.len() != cells || c.data.len() != cells {
            return None;
        }
        let mut counts = vec![0u32; cells.checked_mul(2)?];
        counts.extend_from_slice(&c.data);
        counts.extend_from_slice(&y.data);
        Some(Levels { counts, columns, levels, channels: 4, overlaid: true })
    }

    fn frame(&self, revision: u64) -> LevelFrame<'_> {
        let frame = LevelFrame::new(&self.counts, self.columns, self.levels, self.channels, revision);
        if self.overlaid { frame.overlaid() } else { frame }
    }
}

struct WorkerCounts {
    source: (u64, Option<filmcraft_project::ItemId>),
    counts: ScopeCounts,
}

/// What the scope worker counted of one frame for the scopes shown.
struct ScopeCounts {
    /// The level axis the counts were made for: they are drawn on it until counts on the new one land.
    scale: LevelScale,
    waveform: Option<Levels>,
    parade: Option<Levels>,
    histogram: Option<sc::Histogram>,
    /// The vectorscopes on the hue-major polar grid ([`polar_counts`]).
    yuv: Option<Vec<u32>>,
    hls: Option<Vec<u32>>,
}

/// Count the scopes `shown` of `sf` (on the scope worker).
fn scope_counts(sf: &ScopeFrame, st: &ScopesState, shown: &[ScopeKind]) -> ScopeCounts {
    let p = params(st, sf, LEVEL_ROWS);
    let red = sc::red_angle(p.matrix);
    let levels = plotted(st, sf);
    let mut out = ScopeCounts { scale: level_scale(st, Some(sf)), waveform: None, parade: None, histogram: None, yuv: None, hls: None };
    for k in shown {
        match k {
            // production draws the RGB waveform's R, G and B traces over each other in their colours, and the YC
            // waveform's Y and C traces each in its own
            ScopeKind::Waveform => {
                let w = sc::waveform(&levels, st.waveform_type, &p);
                out.waveform = match st.waveform_type {
                    WaveformType::Rgb => Levels::of(&w, true).map(|l| Levels { overlaid: true, ..l }),
                    WaveformType::Yc => Levels::luma_chroma(&w),
                    _ => Levels::of(&w, false),
                };
            }
            ScopeKind::Parade => out.parade = Levels::of(&sc::parade(&levels, st.parade_type, &p), true),
            ScopeKind::Histogram => out.histogram = Some(sc::histogram(&levels, &p)),
            ScopeKind::VectorscopeYuv => out.yuv = Some(polar_counts(&sc::vectorscope_yuv(&sf.signal, &p), red)),
            ScopeKind::VectorscopeHls => out.hls = Some(polar_counts(&sc::vectorscope_hls(&sf.signal, &p), red)),
        }
    }
    out
}

/// The hue (turns counter-clockwise from the matrix's red at `red_deg`, the framework plot's
/// convention) and saturation (1 on the outer ring) of a chroma point.
fn polar(cb: f32, cr: f32, red_deg: f32) -> (f32, f32) {
    (((sc::angle_deg(cb, cr) - red_deg) / 360.0).rem_euclid(1.0), cb.hypot(cr) / RING)
}

/// The engine's Cartesian Cb/Cr cells re-binned into the hue-major `HUES × SATURATIONS` grid the
/// framework plot takes. A cell beyond the outer ring counts in the outermost saturation, so every
/// sample stays counted.
fn polar_counts(v: &sc::Vectorscope, red_deg: f32) -> Vec<u32> {
    let mut out = vec![0u32; HUES * SATURATIONS];
    let size = v.size.max(1);
    for (i, &count) in v.data.iter().enumerate().filter(|(_, c)| **c > 0) {
        let [cb, cr] = v.point(i % size, i / size);
        let (hue, saturation) = polar(cb, cr, red_deg);
        let h = (hue * HUES as f32).round() as usize % HUES;
        let s = ((saturation * (SATURATIONS - 1) as f32).round() as usize).min(SATURATIONS - 1);
        if let Some(bin) = out.get_mut(h * SATURATIONS + s) {
            *bin = bin.saturating_add(count);
        }
    }
    out
}

fn video_scope(k: ScopeKind) -> VideoScope {
    match k {
        ScopeKind::Waveform => VideoScope::Waveform,
        ScopeKind::Parade => VideoScope::Parade,
        ScopeKind::Histogram => VideoScope::Histogram,
        ScopeKind::VectorscopeYuv => VideoScope::VectorscopeYuv,
        ScopeKind::VectorscopeHls => VideoScope::VectorscopeHls,
    }
}

/// Which panel's scopes these are.
pub struct ScopesView<'a> {
    /// The panel's slot on the scope worker.
    pub slot: &'a str,
    /// The automation key (`scopes`, `reference.scopes`).
    pub key: &'a str,
    /// The focus border (the ganged Reference view passes `Tone::Accent`).
    pub outline: Option<Tone>,
}

/// Draw the GPU traces or the latest completed software counts for this panel.
pub(super) fn show_scopes(
    app: &FilmcraftApp,
    ui: &mut egui::Ui,
    view: ScopesView<'_>,
    shown: &[ScopeKind],
    picture: &ScopePicture,
    st: &ScopesState,
) -> Response {
    let sf = picture.software.as_ref();
    let live = !picture.textures.is_empty();
    let ScopesView { slot, key, outline } = view;
    // one slot per set of scopes shown, so a job for one set never replaces the last counts of another
    let wslot = format!("counts-{slot}-{:x}", hash_of(shown));
    let source = (app.session.document_epoch, app.session.state.active_sequence);
    let done = sf.and_then(|sf| {
        let want = hash_of((sf.key, sf.space, shown, st.waveform_type, st.parade_type, st.scale, st.clamp));
        let (sf, st, kinds) = (sf.clone(), st.clone(), shown.to_vec());
        app.scope_worker.submit(ui.ctx(), &wslot, want, move || Some(Arc::new(WorkerCounts { source, counts: scope_counts(&sf, &st, &kinds) }) as Done));
        app.scope_worker.result(&wslot)
    });
    let counts = done.as_ref().and_then(|(revision, d)| {
        let out = d.downcast_ref::<WorkerCounts>()?;
        (out.source == source).then_some((*revision, &out.counts))
    });
    // the axis of the counts drawn: until counts on a new scale land, the last ones keep their own
    let scale = counts.map_or_else(|| if picture.pq { LevelScale::nits(10_000.) } else { level_scale(st, sf) }, |(_, c)| c.scale);
    // the colour-bar targets of both amplitudes, one box per colour each as production drew them: the chosen
    // amplitude's strong and captioned, the other's weak
    let m = picture.space.matrix();
    let red = sc::red_angle(m);
    let targets: Vec<ScopeTarget> = [Targets::Percent75, Targets::Percent100]
        .into_iter()
        .flat_map(|amp| {
            sc::targets(m, amp.amplitude()).map(|tg| {
                let (hue, saturation) = polar(tg.cb, tg.cr, red);
                ScopeTarget::new(hue, saturation, tg.name, amp == st.targets)
            })
        })
        .collect();
    // Empty plots supply just the shared graticule when a native trace is ready.
    // They never enter the worker or report invented saturation or hue readings.
    let channels: Vec<ScopeChannel<'_>> = counts
        .and_then(|(_, c)| c.histogram.as_ref())
        .map(|h| [h.y.as_slice(), h.r.as_slice(), h.g.as_slice(), h.b.as_slice()])
        .or_else(|| (live && shown.contains(&ScopeKind::Histogram)).then_some([&[0, 0][..]; 4]))
        .map(|[y, r, g, b]| {
            vec![
                ScopeChannel::new("luma", tl!("Luma"), ChannelColor::Channel(DataChannel::Luma), y, false),
                ScopeChannel::new("red", tl!("Red"), ChannelColor::Channel(DataChannel::Red), r, true),
                ScopeChannel::new("green", tl!("Green"), ChannelColor::Channel(DataChannel::Green), g, true),
                ScopeChannel::new("blue", tl!("Blue"), ChannelColor::Channel(DataChannel::Blue), b, true),
            ]
        })
        .unwrap_or_default();
    // R, G and B added, as light
    let histogram = (!channels.is_empty()).then(|| HistogramSet::new(&channels).colors(ChannelOverlay::Light));
    let yuv = counts.and_then(|(_, c)| c.yuv.as_deref()).or(live.then_some(&[])).map(|v| VectorscopeFrame::new(v, HUES, SATURATIONS, None).targets(&targets));
    // the plot's own hue letters are the HLS scope's labels
    let hls = counts.and_then(|(_, c)| c.hls.as_deref()).or(live.then_some(&[])).map(|v| VectorscopeFrame::new(v, HUES, SATURATIONS, None));
    // each level scope is named by its type, as production's cells are ("Waveform (RGB)")
    let mut frame = VideoScopeFrame::new(scale)
        .gain(st.brightness.gain())
        .name(VideoScope::Waveform, tlf!("Waveform ({kind})", kind = crate::i18n::t(st.waveform_type.label())))
        .name(VideoScope::Parade, tlf!("Parade ({kind})", kind = crate::i18n::t(st.parade_type.label())));
    if live {
        let parts = if st.parade_type == ParadeType::RgbWhite { 4 } else { 3 };
        frame = frame.levels(LevelFrame::new(&[0], 1, 1, 1, 0)).parade(LevelFrame::new(&[0; 4][..parts], 1, 1, parts, 0));
    } else if let Some((revision, c)) = counts {
        if let Some(l) = &c.waveform {
            frame = frame.levels(l.frame(revision));
        }
        if let Some(l) = &c.parade {
            frame = frame.parade(l.frame(revision));
        }
    }
    if let Some(h) = &histogram {
        frame = frame.histogram(h);
    }
    if let Some(v) = &yuv {
        frame = frame.yuv(v);
    }
    if let Some(v) = &hls {
        frame = frame.hls(v);
    }
    let kinds: Vec<VideoScope> = shown.iter().copied().map(video_scope).collect();
    let mut scopes = VideoScopes::new(tl!("Video Scopes"), &kinds, &frame).automation_key(key.to_owned());
    // With no sequence there is nothing to scope: one line in place of the cells, as production's panel said it.
    if app.session.state.active_sequence.is_none() {
        scopes = scopes.status(tl!("(no sequence)"));
    } else if picture.gpu_unavailable {
        scopes = scopes.status(format!("{}{}", tl!("GPU Rendering"), tl!(" (unavailable)")));
    }
    let scopes = match outline {
        Some(tone) => scopes.outline(tone),
        None => scopes,
    };
    with_env(
        ui,
        |overrides| {
            overrides.words = Some(hue_words());
            if live {
                overrides.values.set(craft::imaging::ui::ScopeCells::Plot);
            }
        },
        |ui| {
            let response = scopes.show(ui);
            if live {
                // The GPU API returns a texture without the polar counts the widget
                // uses for its numeric summary. Make that state explicit in the tree.
                if shown.iter().any(|kind| matches!(kind, ScopeKind::VectorscopeHls | ScopeKind::VectorscopeYuv)) {
                    ui.ctx().accesskit_node_builder(response.id, |node| {
                        node.set_description(format!("{} / {}{}", tl!("Hue"), tl!("Saturation"), tl!(" (unavailable)")));
                    });
                }
                live::paint(ui, response.rect, shown, &picture.textures, red);
            }
            response
        },
    )
}

/// The HLS vectorscope's hue letters as production wrote them: two letters for yellow, cyan and magenta ("Yl", "Cy",
/// "Mg"), the names its colour-bar targets carry.
fn hue_words() -> craft::ui::runtime::env::WordsOverride {
    use craft::i18n::{Word, WordRows};
    let rows = WordRows::new()
        .row(Word::keyed("scopes.hueYellow", "Y"), tl!("Yl"))
        .row(Word::keyed("scopes.hueCyan", "C"), tl!("Cy"))
        .row(Word::keyed("scopes.hueMagenta", "M"), tl!("Mg"));
    craft::ui::runtime::env::WordsOverride::Overlay(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Whether `bins` has a count within one bin of (`hue`, `saturation`), hue wrapping.
    fn hit(bins: &[u32], hue: usize, saturation: usize) -> bool {
        (0..HUES).any(|h| {
            let d = h.abs_diff(hue).min(HUES - h.abs_diff(hue));
            d <= 1 && (saturation.saturating_sub(1)..=saturation + 1).any(|s| s < SATURATIONS && bins[h * SATURATIONS + s] > 0)
        })
    }

    fn frame_of(rgb: [f32; 3], pq: bool) -> ScopeFrame {
        ScopeFrame { signal: Arc::new(Signal::from_fn(8, 8, |_, _| rgb)), key: 1, pq, space: ColorSpace::default(), exact: true }
    }

    /// The YC waveform keeps luma and chroma apart: Y in the luma channel, C in the blue, over each other; Luma and
    /// YC no Chroma stay one channel.
    #[test]
    fn the_yc_waveform_draws_luma_and_chroma_apart() {
        let st = ScopesState { waveform_type: WaveformType::Yc, ..ScopesState::default() };
        let counts = scope_counts(&frame_of([1.0, 0.0, 0.0], false), &st, &[ScopeKind::Waveform]);
        let w = counts.waveform.expect("a waveform");
        assert_eq!((w.channels, w.overlaid), (4, true));
        let cells = w.columns * w.levels;
        let channel = |n: usize| &w.counts[n * cells..(n + 1) * cells];
        assert!(channel(0).iter().chain(channel(1)).all(|c| *c == 0), "red and green stay empty");
        assert!(channel(2).iter().any(|c| *c > 0) && channel(3).iter().any(|c| *c > 0), "chroma and luma each have a trace");
        assert_ne!(channel(2), channel(3), "the chroma trace is not the luma's");
        for kind in [WaveformType::Luma, WaveformType::YcNoChroma] {
            let st = ScopesState { waveform_type: kind, ..ScopesState::default() };
            let w = scope_counts(&frame_of([1.0, 0.0, 0.0], false), &st, &[ScopeKind::Waveform]).waveform.expect("a waveform");
            assert_eq!(w.channels, 1, "{kind:?}");
        }
    }

    /// Counts carry the axis they were made on: SDR counts keep the percent axis after the scale turns to HDR.
    #[test]
    fn counts_keep_the_axis_they_were_made_on() {
        let sdr = ScopesState { scale: Scale::Bits8, ..ScopesState::default() };
        let hdr = ScopesState { scale: Scale::Hdr, ..ScopesState::default() };
        let frame = frame_of([0.5, 0.5, 0.5], false);
        let counts = scope_counts(&frame, &sdr, &[ScopeKind::Waveform]);
        assert_eq!(counts.scale, level_scale(&sdr, Some(&frame)));
        assert_ne!(counts.scale, level_scale(&hdr, Some(&frame)), "the scales differ, so the counts must carry theirs");
    }

    /// Without a GPU, a paused seek keeps the last readings on screen until the new frame's signal lands.
    #[test]
    fn a_paused_software_seek_keeps_the_last_counts_until_the_new_ones_arrive() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", serde_json::json!({})).expect("demo sequence");
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        ctx.enable_accesskit();
        let mut app = FilmcraftApp::new(session, &ctx);
        let st = ScopesState::default();
        let shown = [ScopeKind::VectorscopeYuv];
        // one pass: the signal picked and the readings the scope announces
        let mut draw = |frame| {
            crate::framework::before_input(&ctx, &mut app);
            let mut signal = None;
            let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let picture = scope_picture(&mut app, ui.ctx(), "program", Some(frame), &shown, &st, 3);
                signal = picture.software.as_ref().map(|sf| sf.signal.clone());
                let _ = show_scopes(&app, ui, ScopesView { slot: "program", key: "scopes", outline: None }, &shown, &picture, &st);
            });
            out.textures_delta.clear();
            let tree = out.platform_output.accesskit_update.expect("accessibility tree");
            let readings: std::collections::BTreeSet<String> = tree.nodes.iter().filter_map(|(_, node)| node.value().map(str::to_owned)).collect();
            (signal, readings)
        };
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let pause = || {
            assert!(std::time::Instant::now() < until, "the scope worker never finished");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let (none, blank) = draw(5);
        assert!(none.is_none());
        let (first, readings) = loop {
            let (signal, readings) = draw(5);
            if let Some(signal) = signal
                && readings != blank
            {
                break (signal, readings);
            }
            pause();
        };
        let (kept, still) = draw(40);
        assert!(kept.is_some_and(|kept| Arc::ptr_eq(&kept, &first)), "the last signal stays");
        assert_eq!(still, readings, "the last counts stay drawn");
        while draw(40).0.is_some_and(|signal| Arc::ptr_eq(&signal, &first)) {
            pause();
        }
    }

    #[test]
    fn a_vectorscope_cell_lands_in_the_polar_bin_of_its_hue_and_radius() {
        let m = sc::Matrix::Bt709;
        let bars = sc::targets(m, 191.0 / 255.0);
        // the six 75 % bars and a neutral grey, one column each
        let colours: Vec<[f32; 3]> = bars.iter().map(|b| b.rgb).chain([[0.5, 0.5, 0.5]]).collect();
        let signal = Signal::from_fn(colours.len(), 4, |x, _| colours[x]);
        let v = sc::vectorscope_yuv(&signal, &Params::default());
        let red = sc::red_angle(m);
        let bins = polar_counts(&v, red);
        assert_eq!(bins.iter().map(|&c| u64::from(c)).sum::<u64>(), u64::from(v.samples), "every sample stays counted");
        // each bar alone: its fullest bin is where its samples land, with no formula of ours
        let mut hues = Vec::new();
        for (i, b) in bars.iter().enumerate() {
            let one = Signal::from_fn(1, 4, |_, _| colours[i]);
            let alone = polar_counts(&sc::vectorscope_yuv(&one, &Params::default()), red);
            let top = (0..alone.len()).max_by_key(|&k| alone[k]).unwrap_or(0);
            let (h, s) = (top / SATURATIONS, top % SATURATIONS);
            assert!(hit(&bins, h, s), "{}: nothing near hue bin {h}, saturation bin {s}", b.name);
            assert!(s > 0, "{} is a colour, off the centre", b.name);
            hues.push(h);
        }
        // red is hue 0; the other bars (Mg, B, Cy, G, Yl) go clockwise from it, hue falling
        assert!(hues[0].min(HUES - hues[0]) <= 1, "red sits at hue 0: {hues:?}");
        assert!(hues[1..].windows(2).all(|w| w[0] > w[1]), "the bars' hues turn the plot's way: {hues:?}");
        assert!((0..HUES).any(|h| bins[h * SATURATIONS] > 0), "the grey lands at saturation 0");
    }

    fn key(revision: u64, size: u32) -> FrameKey {
        FrameKey { target: Target::Sequence(filmcraft_project::ItemId(1)), frame: 0, size, revision, draft: false }
    }

    /// The Program monitor's texture key can outlive its CPU image: the scopes must still measure
    /// an available older render instead of keeping the previous signal.
    #[test]
    fn a_newer_key_without_an_image_does_not_hide_a_cached_one() {
        let (shown, own) = (key(2, 500), key(1, 250));
        let cache = HashMap::from([(own, ())]);
        assert_eq!(newest_cached(Some(shown), Some(own), None, |k| cache.get(k).copied()), Some((own, ())));
    }

    /// A Program monitor render at another size samples differently and must not be served as
    /// the scopes' own size-250 render.
    #[test]
    fn the_signal_key_covers_the_render_size() {
        assert_ne!(signal_key(key(2, 500), false), signal_key(key(2, 250), false));
    }

    /// On a tie the scopes' own render replaces the Program monitor's picture.
    #[test]
    fn the_own_render_wins_a_tie() {
        let (shown, own) = (key(2, 500), key(2, 250));
        let cache = HashMap::from([(shown, ()), (own, ())]);
        assert_eq!(newest_cached(Some(shown), Some(own), None, |k| cache.get(k).copied()), Some((own, ())));
    }

    /// A frame with muted effects from before the project was opened is no more this project's than any other.
    #[test]
    fn a_muted_render_is_as_old_as_its_project_revision() {
        let mut session = filmcraft_engine::Session::default();
        let revision = session.render_revision();
        session.execute("effects.muteAll", serde_json::json!({"on": true})).expect("mute effects");
        let muted = key(session.monitor_revision(), 250);
        assert!(not_before(muted, revision));
        assert!(!not_before(muted, revision + 1));
    }

    #[test]
    fn a_newer_cached_render_wins() {
        let (shown, own) = (key(2, 500), key(1, 250));
        let cache = HashMap::from([(shown, ()), (own, ())]);
        assert_eq!(newest_cached(Some(shown), Some(own), None, |k| cache.get(k).copied()), Some((shown, ())));
    }

    /// Once the scopes have measured a newer Program render, evicting its CPU image must not let
    /// an older cached `own` render replace that signal for the same sequence and frame.
    #[test]
    fn evicting_a_measured_program_image_keeps_it_over_an_older_own_render() {
        let (shown, own) = (key(2, 500), key(1, 250));
        let cache = HashMap::from([(own, ())]);
        assert_eq!(newest_cached(Some(shown), Some(own), Some(shown), |k| cache.get(k).copied()), None);

        let newer_evicted_shown = key(3, 500);
        assert_eq!(newest_cached(Some(newer_evicted_shown), Some(own), Some(shown), |k| cache.get(k).copied()), None);

        let newer_own = key(2, 250);
        let cache_with_newer_own = HashMap::from([(newer_own, ())]);
        assert_eq!(
            newest_cached(Some(newer_evicted_shown), Some(newer_own), Some(key(1, 500)), |k| cache_with_newer_own.get(k).copied()),
            Some((newer_own, ())),
        );
    }

    /// On a revision tie, the scopes' own render still replaces an already-measured Program render,
    /// whereas a Program render does not replace an already-measured own render or re-select itself.
    #[test]
    fn the_own_render_replaces_a_measured_program_render_on_a_tie() {
        let (shown, own) = (key(2, 500), key(2, 250));
        let cache_own = HashMap::from([(own, ())]);
        assert_eq!(newest_cached(Some(shown), Some(own), Some(shown), |k| cache_own.get(k).copied()), Some((own, ())));

        let cache_shown = HashMap::from([(shown, ())]);
        assert_eq!(newest_cached(Some(shown), None, Some(own), |k| cache_shown.get(k).copied()), None);
        assert_eq!(newest_cached(Some(shown), Some(own), Some(own), |k| cache_own.get(k).copied()), None);
    }

    /// Moving to another frame or sequence accepts an older revision than the previous frame's
    /// measurement.
    #[test]
    fn an_older_revision_replaces_a_measurement_from_another_frame_or_sequence() {
        let current = key(5, 500);
        let own_other_frame = FrameKey { frame: 1, ..key(1, 250) };
        let own_other_seq = FrameKey { target: Target::Sequence(filmcraft_project::ItemId(2)), ..key(1, 250) };
        let cache = HashMap::from([(own_other_frame, ()), (own_other_seq, ())]);
        assert_eq!(newest_cached(None, Some(own_other_frame), Some(current), |k| cache.get(k).copied()), Some((own_other_frame, ())));
        assert_eq!(newest_cached(None, Some(own_other_seq), Some(current), |k| cache.get(k).copied()), Some((own_other_seq, ())));
    }
}
