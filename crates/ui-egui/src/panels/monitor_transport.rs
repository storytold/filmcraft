//! Monitor transport controls and their saved button identities.

use craft::behavior::IconId;
use craft::timeline::ui::{TransportBar, TransportBarSettings, TransportButton as B};
use craft::ui::contract::{Bind, MemoProps, MemoView, Outbox};
use filmcraft_time::Tick;
use serde_json::json;

use crate::{
    FilmcraftApp,
    panels::{monitor::Which, monitor_view},
};

fn entries(which: Which) -> Vec<(B, &'static str)> {
    let source = which == Which::Source;
    let proxy = B::custom_toggle("media.toggleProxies", IconId::new("proxy"), tl!("Toggle Proxies"));
    let mut items = vec![
        (B::AddMarker, "markers.add"),
        (B::MarkIn, if source { "src.markIn" } else { "markers.markIn" }),
        (B::MarkOut, if source { "src.markOut" } else { "markers.markOut" }),
        (B::GoToIn, if source { "src.goIn" } else { "markers.goToIn" }),
    ];
    if !source {
        items.push((B::custom("playhead.prevEdit", IconId::new("previous_edit"), tl!("Go to Previous Edit Point")), "playhead.prevEdit"));
    }
    items.extend([
        (B::StepBack, if source { "src.stepBack" } else { "playhead.stepBack" }),
        (B::PlayStop, if source { "source.playback.toggle" } else { "playback.toggle" }),
        (B::StepForward, if source { "src.stepFwd" } else { "playhead.stepForward" }),
    ]);
    if !source {
        items.push((B::custom("playhead.nextEdit", IconId::new("next_edit"), tl!("Go to Next Edit Point")), "playhead.nextEdit"));
    }
    items.push((B::GoToOut, if source { "src.goOut" } else { "markers.goToOut" }));
    if source {
        items.extend([(B::Insert, "source.insert"), (B::Overwrite, "source.overwrite")]);
    } else {
        items.extend([(B::Lift, "sequence.lift"), (B::Extract, "sequence.extract")]);
    }
    items.extend([(B::ExportFrame, "exportFrame"), (proxy, "media.toggleProxies")]);
    if !source {
        items.push((B::custom_toggle("effects.muteAll", IconId::new("fx_off"), tl!("Mute All Effects")), "effects.muteAll"));
        items.push((B::Loop, "playback.loop"));
    }
    items
}

/// The transport bar settings with the buttons in `hidden` hidden.
pub(crate) fn settings(hidden: &[String], which: Which) -> TransportBarSettings {
    TransportBarSettings::new(entries(which).into_iter().filter_map(|(button, id)| hidden.iter().any(|s| s == id).then_some(button)).collect())
}

/// The saved ids after an edit, preserving unknown ids in their original positions.
pub(crate) fn hidden_ids(saved: &[String], edited: &TransportBarSettings, which: Which) -> Vec<String> {
    let entries = entries(which);
    let mut result: Vec<String> = saved
        .iter()
        .filter(|id| entries.iter().find(|(_, known)| *known == id.as_str()).is_none_or(|(button, _)| edited.hidden.contains(button)))
        .cloned()
        .collect();
    for (button, id) in entries {
        if edited.hidden.contains(&button) && !result.iter().any(|s| s == id) {
            result.push(id.to_owned());
        }
    }
    result
}

/// Whether looping is on for `which`.
pub(crate) fn loop_on(app: &FilmcraftApp, which: Which) -> bool {
    if which == Which::Source { app.source_playback.clock.looping } else { app.playback.looping }
}

/// The transport row of `which`.
pub(crate) fn row(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which) {
    let source = which == Which::Source;
    let playing = if source { app.source_playback.clock.playing } else { app.program_playing() };
    let saved = monitor_view::view(app, which).transport_hidden.as_slice();
    let mut events = Vec::new();
    let props = TransportProps {
        source,
        playing,
        looping: loop_on(app, which),
        proxies: app.session.media.use_proxies(),
        effects_muted: app.session.effects_muted(),
        saved,
        language: crate::i18n::generation(),
        events: Outbox::new(&mut events),
    };
    // The static controls beside a changing picture only depend on their transport state.
    // MemoView replays registrations too. Outbox keeps presses and settings edits one-shot.
    let key = if source { "source.transport.row" } else { "program.transport.row" };
    let _ = MemoView::new(key, props, transport).show(ui);
    for event in events {
        match event {
            TransportEvent::Hidden(ids) => monitor_view::view_mut(app, which).transport_hidden = ids,
            TransportEvent::Pressed(id) => invoke(app, ui.ctx(), which, id),
        }
    }
}

enum TransportEvent {
    Hidden(Vec<String>),
    Pressed(&'static str),
}

#[derive(MemoProps)]
struct TransportProps<'a> {
    source: bool,
    playing: bool,
    looping: bool,
    proxies: bool,
    effects_muted: bool,
    saved: &'a [String],
    language: u64,
    events: Outbox<'a, TransportEvent>,
}

fn transport(props: &mut TransportProps<'_>, ui: &mut egui::Ui) {
    let source = props.source;
    let saved = props.saved;
    let which = if source { Which::Source } else { Which::Program };
    let entries = entries(which);
    let buttons: Vec<_> = entries.iter().map(|(button, _)| button.clone()).collect();
    let ids: Vec<_> = entries.iter().map(|(button, id)| (button.clone(), *id)).collect();
    let mut edited = settings(saved, which);
    let reset = settings(&crate::state::MonitorView::default().transport_hidden, which);
    let is_on = |id: &str| match id {
        "media.toggleProxies" => props.proxies,
        "effects.muteAll" => props.effects_muted,
        _ => false,
    };
    let toggled: Vec<_> = entries.iter().filter(|(_, id)| is_on(id)).map(|(b, _)| b.clone()).collect();
    let output = TransportBar::new(tl!("Transport"), &buttons)
        .settings(Bind::bound(&mut edited))
        .playing(props.playing)
        // The Program's Play-Stop shows pressed while it plays (production's playback.toggle state)
        .play_pressed(!source)
        .looping(props.looping)
        .toggled(&toggled)
        .reset_to(reset)
        .ids(&ids)
        .automation_key(if source { "source.transport" } else { "program.transport" })
        .show(ui);
    if output.settings_changed {
        props.events.send(TransportEvent::Hidden(hidden_ids(saved, &edited, which)));
    }
    if let Some(button) = output.pressed
        && let Some((_, id)) = entries.iter().find(|(b, _)| *b == button)
    {
        props.events.send(TransportEvent::Pressed(id));
    }
}

fn invoke(app: &mut FilmcraftApp, ctx: &egui::Context, which: Which, command: &str) {
    let monitor = if which == Which::Source { "source" } else { "program" };
    let result = match command {
        "src.markIn" => app.session.execute("markers.markIn", json!({"target":"source"})).map_err(|e| e.to_string()),
        "src.markOut" => app.session.execute("markers.markOut", json!({"target":"source"})).map_err(|e| e.to_string()),
        "src.goIn" | "src.goOut" | "src.stepBack" | "src.stepFwd" => source_nav(app, command).map_err(|e| e.to_string()),
        "exportFrame" => crate::menus::invoke(app, ctx, "file.exportFrame", json!({"monitor":monitor})),
        _ => crate::menus::invoke(app, ctx, command, json!({"monitor":monitor})),
    };
    if let Err(error) = result {
        app.ui.status = error;
    }
}

fn source_nav(app: &mut FilmcraftApp, command: &str) -> Result<serde_json::Value, impl std::fmt::Display> {
    let Some(item) = app.session.state.source_item else { return Ok(serde_json::Value::Null) };
    let Some(view) = filmcraft_engine::clip_ops::source_view(&app.session, item) else { return Ok(serde_json::Value::Null) };
    let rate = view.rate;
    let current = app.session.state.source_playhead;
    let time = match command {
        "src.goIn" => view.mark_in.unwrap_or(view.start),
        "src.goOut" => view.mark_out.unwrap_or(view.end - rate.frame_duration()),
        _ if rate.frame_duration() == Tick::ZERO => current,
        "src.stepBack" => rate.tick_of(rate.frame_at(current).saturating_sub(1)),
        _ => rate.tick_of(rate.frame_at(current).saturating_add(1)),
    };
    app.session.execute("source.setPlayhead", json!({"time":time.0}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loop_command_turns_the_monitor_loop_state_on_and_off() {
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        for (which, other, name) in [(Which::Program, Which::Source, "program"), (Which::Source, Which::Program, "source")] {
            assert!(!loop_on(&app, which));
            crate::menus::invoke(&mut app, &ctx, "playback.loop", json!({"monitor":name})).unwrap();
            assert!(loop_on(&app, which));
            assert!(!loop_on(&app, other));
            crate::menus::invoke(&mut app, &ctx, "playback.loop", json!({"monitor":name})).unwrap();
            assert!(!loop_on(&app, which));
        }
    }

    #[test]
    fn button_editor_updates_visibility_without_affecting_other_monitor() {
        let source = vec!["src.markIn".into(), "future.x".into(), "src.goIn".into()];
        let program = vec!["markers.markIn".into(), "playhead.prevEdit".into(), "future.y".into()];
        let program_before = settings(&program, Which::Program).hidden;
        let mut edit = settings(&source, Which::Source);
        edit.hidden.retain(|b| *b != B::MarkIn);
        edit.hidden.push(B::StepBack);
        let changed = hidden_ids(&source, &edit, Which::Source);
        assert_eq!(changed, ["future.x", "src.goIn", "src.stepBack"]);
        assert_eq!(settings(&program, Which::Program).hidden, program_before);
        assert_eq!(hidden_ids(&program, &settings(&program, Which::Program), Which::Program), program);
    }

    #[test]
    fn replay_keeps_proxy_accessible_until_hidden_and_does_not_repeat_clicks() {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        ctx.enable_accesskit();
        let mut pressed = Vec::new();
        let mut frame = |saved: &[String], events: Vec<egui::Event>| {
            let input =
                egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 100.0))), events, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                let mut sent = Vec::new();
                let props = TransportProps {
                    source: false,
                    playing: false,
                    looping: false,
                    proxies: false,
                    effects_muted: false,
                    saved,
                    language: crate::i18n::generation(),
                    events: Outbox::new(&mut sent),
                };
                let _ = MemoView::new("program.transport.row", props, transport).show(ui);
                for event in sent {
                    match event {
                        TransportEvent::Pressed(id) => pressed.push(id),
                        TransportEvent::Hidden(_) => panic!("unexpected button edit"),
                    }
                }
            });
            // This headless test consumes the accessibility tree without a painter.
            output.textures_delta.clear();
            let tree = output.platform_output.accesskit_update.unwrap();
            tree.nodes.iter().find_map(|(_, node)| {
                let bounds = node.bounds()?;
                node.label()?
                    .starts_with(crate::i18n::t("Toggle Proxies"))
                    .then(|| egui::pos2(((bounds.x0 + bounds.x1) * 0.5) as f32, ((bounds.y0 + bounds.y1) * 0.5) as f32))
            })
        };
        let saved = crate::state::MonitorView::default().transport_hidden;
        for _ in 0..4 {
            frame(&saved, vec![]);
        }
        let pos = frame(&saved, vec![]).expect("replayed proxy control");
        frame(&saved, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(&saved, vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        frame(&saved, vec![egui::Event::PointerGone]);
        for _ in 0..5 {
            frame(&saved, vec![]);
        }
        assert!(frame(&["media.toggleProxies".into()], vec![]).is_none());
        assert!(frame(&saved, vec![]).is_some());
        assert_eq!(pressed, ["media.toggleProxies"]);
    }
}
