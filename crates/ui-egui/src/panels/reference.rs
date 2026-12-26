//! Reference Monitor: a second view of the active sequence for comparing shots while grading. It
//! is either ganged to the Program monitor (follows the playhead) or parked on its own frame,
//! and shows the picture (Composite Video) or Video Scopes of that frame.
//!
//! Automation ids: `reference.picture`, `reference.timecode`, `reference.stepBack`,
//! `reference.stepForward`, `reference.matchPlayhead`, `reference.gang`, `reference.display`,
//! `reference.display.<composite|scopes>`, `reference.scope.<kind>` (right-click menu in Scopes
//! mode), `reference.scopes.view.<kind>`. State: `ui.panels.reference`.

use craft::theme::Variant;
use craft::theme::variant::Tone;
use craft::timeline::ui::transport::TransportButton;
use craft::timeline::ui::{FramePreview, OutlineAround};
use craft::ui::bars::{Bar, BarKind};
use craft::ui::buttons::{ActiveLook, Button, IconButton, ToggleButton};
use craft::ui::contract::{Bind, Entry, Pad, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Text;
use craft::ui::layout_components::Stack;
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::pickers::Select;
use craft::ui::style::TypeRole;
use egui::{Pos2, Rect, vec2};
use filmcraft_scopes::ScopeKind;
use filmcraft_time::{Tick, format_time};

use crate::FilmcraftApp;
use crate::frames::{FrameKey, Target};
use crate::panels::monitor::{fit, quantize_scale};
use crate::panels::panel_state::RefDisplay;
use crate::panels::scopes::{ScopesView, scope_picture, show_scopes};

/// The frame the Reference Monitor shows (None without a sequence).
pub fn frame(app: &FilmcraftApp) -> Option<i64> {
    let q = app.session.active_sequence()?;
    let rate = q.settings.frame_rate;
    let r = &app.ui.panels.reference;
    let t = if r.ganged { app.session.playhead() } else { Tick(r.time) };
    let last = rate.frame_at(q.duration()).max(1) - 1;
    Some(rate.frame_at(t).clamp(0, last))
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let Some(seq_id) = app.session.state.active_sequence else {
        FramePreview::new(tl!("Reference"), None).status(tl!("(no sequences)")).show_at(ui, rect);
        return;
    };
    let Some(frame) = frame(app) else { return };
    let Some(q) = app.session.active_sequence().cloned() else { return };
    let rate = q.settings.frame_rate;
    let st = app.ui.panels.reference.clone();
    let sst = app.ui.panels.scopes.clone();
    let ctx = ui.ctx().clone();
    let picture = scope_picture(app, &ctx, "reference", (st.display == RefDisplay::Scopes).then_some(frame), &st.scopes, &sst, 3);
    let (w, h) = (q.settings.width.max(1) as f32, q.settings.height.max(1) as f32);
    let (tick, revision, ppp) = (rate.tick_of(frame), app.session.render_revision(), ctx.pixels_per_point());
    let tc = format_time(tick, rate, q.settings.drop_frame, q.settings.display, 48000);
    let mut step = 0i64;
    let mut matched = false;
    let mut ganged = st.ganged;
    let mut display = st.display;
    let entries =
        [Entry::new(RefDisplay::Composite, tl!("Composite Video")).key("composite"), Entry::new(RefDisplay::Scopes, tl!("Video Scopes")).key("scopes")];
    let body = Stack::new()
        .fill()
        // The view stands in from the panel's edges, as production's area did, so a ganged view's outline shows whole.
        .pad(Pad::Tight)
        // ---- control bar: timecode · ◀ ▶ · Match Playhead · Gang · [Composite Video ▾]
        .footer(|ui, _| {
            Bar::new(tl!("Reference"), BarKind::Options)
                .trailing(|ui, _| {
                    Select::new(tl!("Display"), Bind::bound(&mut display), &entries).automation_key("reference.display").show(ui);
                })
                .show(ui, |ui, _| {
                    // The current time as the other monitors write theirs: large, in the accent.
                    Text::new(tc.clone()).role(TypeRole::BodyLarge).tone(Tone::Accent).automation_key("reference.timecode").show(ui);
                    // The step buttons draw the Program transport's step glyphs, as production's bar did.
                    let back = IconButton::new(TransportButton::StepBack.icon_in(craft::timeline::ui::TransportLook::Media, false))
                        .label(tl!("Step Back 1 Frame"))
                        .tooltip(tl!("Step Back 1 Frame"))
                        .automation_key("reference.stepBack")
                        .show(ui)
                        .clicked();
                    let forward = IconButton::new(TransportButton::StepForward.icon_in(craft::timeline::ui::TransportLook::Media, false))
                        .label(tl!("Step Forward 1 Frame"))
                        .tooltip(tl!("Step Forward 1 Frame"))
                        .automation_key("reference.stepForward")
                        .show(ui)
                        .clicked();
                    step = if back { -1 } else { i64::from(forward) };
                    // production's bar buttons are flat until hovered; Gang shows on in the pressed fill, as
                    // production's bar painted its on button (`t.pressed`), not the labelled toggles' accent tile
                    matched = Button::new(tl!("Match Playhead"))
                        .tooltip(tl!("Move to the current playhead position"))
                        .variant(Variant::GHOST)
                        .automation_key("reference.matchPlayhead")
                        .show(ui)
                        .clicked();
                    ToggleButton::new(tl!("Gang to Program"), Bind::bound(&mut ganged))
                        .tooltip(tl!("Follow the Program Monitor playhead"))
                        .variant(Variant::GHOST)
                        .active_look(ActiveLook::Pressed)
                        .automation_key("reference.gang")
                        .show(ui);
                });
        })
        .show_at(ui, rect, |ui, _| match st.display {
            RefDisplay::Composite => {
                // the picture is requested at the scale bucket of the size the preview lays it out at
                let mut preview = FramePreview::new(tl!("Reference"), None)
                    .frame_provider(|size| {
                        let pic = fit(Rect::from_min_size(Pos2::ZERO, size), w, h);
                        let scale = quantize_scale((pic.width() * ppp / w).clamp(1.0 / 32.0, 1.0));
                        let key = FrameKey { target: Target::Sequence(seq_id), frame, size: (scale * 1000.0) as u32, revision, draft: false };
                        let project = app.session.project.clone();
                        app.frames.request_shown(key, tick, scale, &project, 3);
                        match app.frames.get(&key) {
                            Some(img) => Some((app.texture_for(&ctx, "reference-monitor", key, &img), vec2(w, h))),
                            None => app.texture_existing("reference-monitor"),
                        }
                    })
                    .automation_key("reference.picture");
                // Ganged, the whole view is outlined, as the scopes view is, not only the picture.
                if st.ganged {
                    preview = preview.outline(Tone::Accent).outline_around(OutlineAround::View);
                }
                preview.show(ui);
                None
            }
            RefDisplay::Scopes => {
                let view = ScopesView { slot: "reference", key: "reference.scopes", outline: st.ganged.then_some(Tone::Accent) };
                let scopes = show_scopes(app, ui, view, &st.scopes, &picture, &sst);
                // the whole scope area is the panel's picture, as in Composite, before the first signal too
                crate::automation::access_region(ui, "reference.picture", scopes.rect, "reference scopes");
                Menu::context(tl!("Video Scopes"), &scopes).show(ui, |ui, _| scope_checks(ui, &st.scopes)).inner.flatten()
            }
        });
    let r = &mut app.ui.panels.reference;
    if let Some(k) = body.inner.flatten() {
        if r.scopes.contains(&k) {
            // at least one scope stays: another kind than `k` (a restored list may hold one kind twice)
            if r.scopes.iter().any(|x| *x != k) {
                r.scopes.retain(|x| *x != k);
            }
        } else {
            r.scopes.push(k);
            r.scopes.sort_by_key(|x| ScopeKind::ALL.iter().position(|a| a == x));
        }
    }
    r.display = display;
    if ganged != st.ganged {
        r.ganged = !r.ganged;
        if !r.ganged {
            r.time = tick.0;
        }
    }
    if matched {
        r.ganged = false;
        r.time = app.session.playhead().0;
    }
    if step != 0 {
        r.ganged = false;
        r.time = rate.tick_of((frame + step).max(0)).0;
    }
}

/// The scope checks of the Scopes view's right-click menu: the scope picked in this pass.
fn scope_checks(ui: &mut egui::Ui, shown: &[ScopeKind]) -> Option<ScopeKind> {
    let mut picked = None;
    for k in ScopeKind::ALL {
        let row = MenuItem::new(crate::i18n::t(k.label())).check(shown.contains(&k)).automation_key(format!("reference.scope.{}", k.name())).show(ui);
        if row.ran {
            picked = Some(k);
        }
    }
    picked
}
