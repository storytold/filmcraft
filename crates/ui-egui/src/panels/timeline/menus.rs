use craft::keymap::CommandRef;
use craft::menu::{Item, Node};
use craft::timeline::ui::{ContextTarget, LineOwner, TimelineEdit, TimelineToolbar};
use craft::timeline::{ClipEdge, TrimKind};
use craft::ui::contract::overlay::Anchor;
use craft::ui::contract::{Bind, ShowContainer as _};
use craft::ui::menu::Menu;

use super::FilmcraftApp;
use super::model::{KEYFRAMES, track_label};
use crate::i18n::{I18N, lang};
use filmcraft_project::{ClipId, MarkerId, Sequence, TrackId, TrackItem, TransitionId};
use filmcraft_time::Tick;
use serde_json::json;

/// The Timeline's open context menu: one target per request, so no state of an earlier menu survives.
pub struct TimelineMenus {
    target: Option<MenuTarget>,
    anchor: Anchor,
    open: bool,
}

impl Default for TimelineMenus {
    fn default() -> Self {
        Self { target: None, anchor: Anchor::Pointer, open: false }
    }
}

/// What a Timeline menu request is about.
#[derive(Clone, Debug, PartialEq)]
pub enum MenuTarget {
    /// A clip's body, the selection holding the clip; with none, the time area away from any track, where the menu acts
    /// on the selection as it is.
    Clip(Option<ClipId>),
    /// A cut between two clips.
    EditPoint(EditPointTarget),
    /// A transition: the popup of its settings.
    Transition(TransitionId),
    /// Empty time on a track. Between two clips it is the selected gap (`gap_selection` of the session).
    Space {
        /// The track.
        track: TrackId,
        /// The time that was clicked.
        at: Tick,
    },
    /// The ruler, away from a marker.
    Ruler,
    /// A marker of the ruler.
    Marker(MarkerId),
    /// A track header, or the header column away from any track.
    Track(Option<TrackId>),
    /// The keyframes lane of a track.
    Keyframes {
        /// The track.
        track: TrackId,
    },
    /// A key of a clip's Volume line or of a track's automation line, at the time the line shows it.
    Key {
        /// The line.
        line: LineOwner,
        /// The key's time on the line.
        at: Tick,
    },
}

/// Takes a `ContextMenu`, `RulerMenu` or `MarkerMenu` edit, or the `keyframes` track action, as the menu to draw.
pub fn request(app: &mut FilmcraftApp, edit: &TimelineEdit) {
    let (target, anchor, pointer) = match edit {
        TimelineEdit::ContextMenu { track, target, anchor, pointer, .. } => {
            let track = track.map(|t| TrackId(t.0));
            let Some(menu) = context_target(app, track, target.as_ref()) else { return };
            (menu, *anchor, *pointer)
        }
        TimelineEdit::RulerMenu { anchor, pointer, .. } => (MenuTarget::Ruler, *anchor, *pointer),
        TimelineEdit::MarkerMenu { marker, anchor, pointer, .. } => {
            let marker = MarkerId(marker.0);
            let Some(start) = app.session.active_sequence().and_then(|q| q.markers.iter().find(|m| m.id == marker)).map(|m| m.start) else { return };
            // Clear Selected Marker looks for the marker under the playhead (#695).
            app.session.set_playhead(start.max(Tick::ZERO));
            (MenuTarget::Marker(marker), *anchor, *pointer)
        }
        TimelineEdit::TrackAction { track, action, anchor, .. } if *action == KEYFRAMES => (MenuTarget::Keyframes { track: TrackId(track.0) }, *anchor, None),
        _ => return,
    };
    let anchor = match pointer {
        Some(point) => Anchor::Point(point),
        None => Anchor::Rect(anchor),
    };
    app.tl.menus = TimelineMenus { target: Some(target), anchor, open: true };
}

/// The menu a secondary click on `target` opens, after the selection steps the click implies; `None` when the click
/// opens nothing here.
fn context_target(app: &mut FilmcraftApp, track: Option<TrackId>, target: Option<&ContextTarget>) -> Option<MenuTarget> {
    let Some(target) = target else { return Some(MenuTarget::Track(track)) };
    match target {
        ContextTarget::Clip(clip) => Some(clip_target(app, ClipId(clip.0))),
        ContextTarget::Edge { clip, edge, kind, .. } => {
            let clip = ClipId(clip.0);
            let edge = match edge {
                ClipEdge::In => filmcraft_edit::Edge::In,
                ClipEdge::Out => filmcraft_edit::Edge::Out,
            };
            let Some(point) = edit_point_at(app, clip, edge) else { return Some(clip_target(app, clip)) };
            let on_it = app.session.state.edit_points.iter().any(|ep| (ep.out && Some(ep.clip) == point.left) || (!ep.out && Some(ep.clip) == point.right));
            if !on_it {
                let kind = match kind {
                    TrimKind::Ripple => "ripple",
                    TrimKind::Roll => "roll",
                    // The lane resolves Trim, Ripple or Roll for an edge.
                    _ => "trim",
                };
                let edge = if edge == filmcraft_edit::Edge::In { "in" } else { "out" };
                if let Err(e) = app.session.execute("trim.selectEditPoint", json!({"clip": clip.0, "edge": edge, "kind": kind})) {
                    app.ui.status = e.to_string();
                }
            }
            Some(MenuTarget::EditPoint(point))
        }
        ContextTarget::Transition(id) => {
            app.session.execute("timeline.select", json!({"transitions": [id]})).ok()?;
            Some(MenuTarget::Transition(TransitionId(*id)))
        }
        ContextTarget::Gap { track, at, .. } => {
            // Past the last clip there is no gap to select (#648).
            let gap = app.session.execute("timeline.selectGap", json!({"track": track.0, "time": at.0})).is_ok();
            let track = TrackId(track.0);
            (gap || new_layer_space(app, track, *at).is_some()).then_some(MenuTarget::Space { track, at: *at })
        }
        ContextTarget::Key { line, at, .. } => Some(MenuTarget::Key { line: *line, at: *at }),
        // Production opens the selection's clip menu there; with nothing selected its rows are disabled.
        ContextTarget::Room => Some(MenuTarget::Clip(None)),
        _ => None,
    }
}

/// A right click on a clip's body selects an unselected clip first, then opens the clip menu.
fn clip_target(app: &mut FilmcraftApp, clip: ClipId) -> MenuTarget {
    if !app.session.state.selection.contains(&clip)
        && let Err(e) = app.session.execute("timeline.select", json!({"clips": [clip.0]}))
    {
        app.ui.status = e.to_string();
    }
    MenuTarget::Clip(Some(clip))
}

/// The cut at `clip`'s `edge`.
fn edit_point_at(app: &FilmcraftApp, clip: ClipId, edge: filmcraft_edit::Edge) -> Option<EditPointTarget> {
    let seq = app.session.active_sequence()?;
    let (track, _) = seq.find_item(clip)?;
    EditPointTarget::at(seq, track, clip, edge)
}

/// The large current time over the toolbar, for its own menu. The framework's panel hands back no response for that
/// field, so it is found by place: the one control above the toolbar's buttons.
pub fn time_field(ui: &egui::Ui, panel: egui::Rect, toolbar: &TimelineToolbar) -> Option<egui::Response> {
    let buttons = toolbar.lead.iter().fold(toolbar.snap.response.rect.union(toolbar.settings.rect), |all, lead| all.union(lead.rect));
    let place = egui::Rect::from_x_y_ranges(panel.left()..=buttons.right(), panel.top()..=buttons.top());
    let over = |w: &&egui::WidgetRect| w.sense.is_focusable() && place.contains(w.rect.center()) && w.rect.bottom() <= buttons.top();
    let id = ui.ctx().viewport(|v| v.this_pass.widgets.get_layer(ui.layer_id()).find(over).map(|w| w.id))?;
    ui.ctx().read_response(id)
}

/// Draws the requested menu on the Timeline's response.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, response: &egui::Response) {
    let Some(target) = app.tl.menus.target.clone() else { return };
    let anchor = app.tl.menus.anchor.clone();
    let mut open = app.tl.menus.open;
    if let MenuTarget::Transition(id) = target {
        if !crate::panels::transition_controls::popup(app, ui, id, &anchor) {
            app.tl.menus = TimelineMenus::default();
        }
        return;
    }
    let nodes = if open { nodes_for(app, &target) } else { Vec::new() };
    let keyframes = match target {
        MenuTarget::Keyframes { track } => Some(track),
        _ => None,
    };
    let rect = match &anchor {
        Anchor::Rect(rect) => *rect,
        _ => response.rect,
    };
    // A context menu (its rows show no shortcut in FilmCraft) the Timeline's own requests open and place. It is built
    // only while a request's target is open, so the opener's own secondary clicks never open a stale target.
    Menu::context(tl!("Timeline"), response).anchor(anchor).open(Bind::bound(&mut open)).show(ui, |ui, _| match keyframes {
        Some(track) => crate::panels::timeline_automation::header_menu(app, ui, track, rect),
        None => craft::menu::context::rows(ui, &nodes),
    });
    app.tl.menus.open = open;
    if !open {
        app.tl.menus.target = None;
    }
}

fn nodes_for(app: &FilmcraftApp, target: &MenuTarget) -> Vec<Node> {
    match target {
        MenuTarget::Clip(clip) => clip_nodes(app, *clip),
        MenuTarget::EditPoint(point) => edit_point_nodes(app, *point),
        MenuTarget::Space { track, at } => space_nodes(app, *track, *at),
        MenuTarget::Ruler => ruler_nodes(app),
        MenuTarget::Marker(marker) => marker_nodes(app, *marker),
        MenuTarget::Track(track) => track_menu(app, *track),
        MenuTarget::Keyframes { .. } | MenuTarget::Transition(_) => Vec::new(),
        MenuTarget::Key { line, at } => key_nodes(app, *line, *at),
    }
}

/// The menu of a right-clicked line key: Delete, keyed `<line>.kf.<n>.delete` after the key's part. The engine names
/// a clip's key by its media time, a track's by its time on the line.
fn key_nodes(app: &FilmcraftApp, owner: LineOwner, at: Tick) -> Vec<Node> {
    let (line, command, params) = match owner {
        LineOwner::Clip(clip) => {
            let clip = ClipId(clip.0);
            let Some(it) = app.session.active_sequence().and_then(|seq| seq.find_item(clip)).map(|(_, it)| it) else { return Vec::new() };
            let Some(&(media, _)) = crate::panels::timeline_volume::keys_at(it, &[at]).first() else { return Vec::new() };
            let params = json!({"clip": clip.0, "effect": "volume", "param": "level", "mediaTime": media.0});
            (super::lines::clip_line(app, clip), "effects.deleteKeyframe", params)
        }
        LineOwner::Track(track) => {
            let track = TrackId(track.0);
            let Some(seq) = app.session.active_sequence() else { return Vec::new() };
            let (Some(tr), Some(lane)) = (seq.track(track), app.ui.timeline.track_lanes.get(&track.0)) else { return Vec::new() };
            // the track by its id: a name can be another strip's ("Mix", "A2")
            let params = json!({"strip": tr.id.0, "lane": lane, "time": at.0});
            (super::lines::track_line(app, track), "mixer.deleteKeyframe", params)
        }
        _ => return Vec::new(),
    };
    let Some(line) = line else { return Vec::new() };
    let Some(n) = line.keys.iter().position(|key| key.at == at) else { return Vec::new() };
    let item = Item::new(CommandRef::with_params(command, params), tl!("Delete").to_string()).key(format!("{}.kf.{n}.delete", line.key));
    vec![Node::from(item)]
}

/// A row that runs `command` with no parameters.
fn plain(command: &str, label: &str, key: String) -> Item {
    Item::new(CommandRef::new(command), I18N.t(lang(), label).to_string()).key(key)
}

/// Groups of nodes with a separator between them.
fn separated(groups: Vec<Vec<Node>>) -> Vec<Node> {
    let mut out = Vec::new();
    for (i, group) in groups.into_iter().enumerate() {
        if i > 0 {
            out.push(Node::Separator);
        }
        out.extend(group);
    }
    out
}

pub(crate) const CLIP_MENU: &[&[(&str, &str)]] = &[
    &[
        ("Cut", "edit.cut"),
        ("Copy", "edit.copy"),
        ("Paste Attributes…", "edit.pasteAttributes"),
        ("Remove Attributes…", "edit.removeAttributes"),
        ("Clear", "edit.clear"),
        ("Ripple Delete", "edit.rippleDelete"),
    ],
    &[("Edit Original", "edit.editOriginal"), ("Replace With Clip From Source Monitor", "clip.replaceFromSource")],
    &[
        ("Enable", "clip.enable"),
        ("Link", "clip.link"),
        ("Group", "clip.group"),
        ("Ungroup", "clip.ungroup"),
        ("Synchronize…", "clip.synchronize"),
        ("Merge Clips…", "clip.mergeClips"),
        ("Nest…", "clip.nest"),
        ("Make Subsequence", "sequence.makeSubsequence"),
        ("Reveal Nested Sequence", "sequence.revealNested"),
        ("Multi-Camera", "clip.multicam"),
    ],
    &[("Label", "edit.label")],
    &[("Add Marker", "markers.add")],
    &[("Speed/Duration…", "clip.speedDuration"), ("Scene Edit Detection…", "clip.sceneEditDetection")],
    &[
        ("Frame Hold Options…", "clip.frameHoldOptions"),
        ("Add Frame Hold", "clip.frameHold"),
        ("Insert Frame Hold Segment", "clip.insertFrameHoldSegment"),
        ("Field Options…", "clip.fieldOptions"),
        ("Scale to Frame Size", "clip.scaleToFrameSize"),
        ("Fit to frame", "clip.fitToFrame"),
        ("Fill frame", "clip.fillFrame"),
    ],
    &[("Reveal in Project", "clip.revealInProject"), ("Join Through Edits", "sequence.joinThroughEdits")],
];

/// The clip menu for the right-clicked `clip`, or for the time area away from the clips: every row of [`CLIP_MENU`]
/// acts on the selection.
fn clip_nodes(app: &FilmcraftApp, clip: Option<ClipId>) -> Vec<Node> {
    let selection = &app.session.state.selection;
    let picked: Vec<&TrackItem> =
        app.session.active_sequence().map(|seq| selection.iter().filter_map(|c| seq.find_item(*c).map(|(_, it)| it)).collect()).unwrap_or_default();
    let all_enabled = !picked.is_empty() && picked.iter().all(|it| it.enabled);
    // Unlink when any selected clip is linked, as the command and the Clip menu say (#1103)
    let linked = filmcraft_engine::commands::link_unlinks(&app.session, selection);
    let any = !selection.is_empty();
    let groups = CLIP_MENU
        .iter()
        .map(|group| {
            group
                .iter()
                .map(|&(label, cmd)| match cmd {
                    "edit.label" => label_node(app, label, any),
                    "clip.multicam" => multicam_nodes(app, label, &picked),
                    _ => {
                        let key = format!("timeline.clipMenu.{cmd}");
                        let enabled = any && app.session.is_enabled(cmd);
                        let item = match cmd {
                            "clip.enable" => plain(cmd, label, key).check(all_enabled),
                            // One command links and unlinks, and leaves the right-clicked clip selected after an Unlink.
                            "clip.link" => {
                                let label = if linked { tl!("Unlink") } else { I18N.t(lang(), label) };
                                let command = match clip {
                                    Some(clip) => CommandRef::with_params("timeline.linkClip", json!({"clip": clip.0})),
                                    None => CommandRef::new(cmd),
                                };
                                Item::new(command, label.to_string()).key(key)
                            }
                            _ => plain(cmd, label, key),
                        };
                        Node::from(item.enabled(enabled))
                    }
                })
                .collect()
        })
        .collect();
    separated(groups)
}

/// The Label submenu: the user's label names and colours, then the custom colours.
fn label_node(app: &FilmcraftApp, label: &str, enabled: bool) -> Node {
    let prefs = &app.session.prefs.labels;
    let sel = &app.session.state.selection;
    let mut children: Vec<Node> = filmcraft_project::Label::ALL
        .into_iter()
        .map(|l| {
            Node::from(
                Item::new(
                    CommandRef::with_params("edit.label", json!({"label": l.name()})),
                    crate::panels::labels::menu_name(prefs, l, app.session.prefs.general.show_english_labels),
                )
                .swatch(crate::panels::labels::rgba(prefs, l, None))
                .key(format!("timeline.clipMenu.label.{}", l.name())),
            )
        })
        .collect();
    let params = json!({"clips": sel.iter().map(|id| id.0).collect::<Vec<_>>(), "items": [], "sequence": app.session.state.active_sequence.map(|id| id.0)});
    children.extend(crate::panels::custom_colors::items(app, &params, "timeline.clipMenu.label"));
    Node::submenu(I18N.t(lang(), label).to_string(), children).keyed("timeline.clipMenu.edit.label").enabled(enabled)
}

/// The Multi-Camera submenu: Enable, Flatten, and the cameras of the first selected nested sequence.
fn multicam_nodes(app: &FilmcraftApp, label: &str, picked: &[&TrackItem]) -> Node {
    let nests: Vec<&TrackItem> = picked.iter().copied().filter(|it| app.session.project.sequence(it.item).is_some()).collect();
    let enabled = !nests.is_empty() && nests.iter().all(|it| it.multicam.is_some_and(|m| m.enabled));
    let cameras: Vec<(usize, String)> = nests
        .first()
        .and_then(|it| app.session.project.sequence(it.item))
        .map(|q| q.cameras().video_angles().map(|(i, c)| (i, c.name.clone())).collect())
        .unwrap_or_default();
    let shown = nests.first().and_then(|it| it.multicam).filter(|m| m.enabled).map(|m| m.angle as usize);
    let row = |cmd: &str, text: &str| plain(cmd, text, format!("timeline.clipMenu.{cmd}")).enabled(app.session.is_enabled(cmd));
    let mut children = vec![Node::from(row("clip.multicamEnable", "Enable").check(enabled)), Node::from(row("clip.multicamFlatten", "Flatten"))];
    if enabled && !cameras.is_empty() {
        children.push(Node::Separator);
        let clips: Vec<u64> = nests.iter().map(|it| it.id.0).collect();
        for (angle, name) in cameras {
            children.push(Node::from(
                Item::new(CommandRef::with_params("multicam.switchAngle", json!({"angle": angle, "clips": clips})), name)
                    .radio(shown == Some(angle))
                    .key(format!("timeline.clipMenu.multicam.camera.{angle}")),
            ));
        }
    }
    Node::submenu(I18N.t(lang(), label).to_string(), children).keyed("timeline.clipMenu.clip.multicam").enabled(!nests.is_empty())
}

/// The cut right-clicked on a track (#219): the clip ending there and the clip starting there,
/// either missing at the ends of a gap. Its menu offers the edit point's trim types, Apply Default
/// Transitions and Join Through Edits, like Premiere's edit point menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditPointTarget {
    /// The clip ending at the cut.
    pub left: Option<ClipId>,
    /// The clip starting at the cut.
    pub right: Option<ClipId>,
}

impl EditPointTarget {
    pub(super) fn at(seq: &Sequence, track: TrackId, clip: ClipId, edge: filmcraft_edit::Edge) -> Option<Self> {
        let tr = seq.track(track)?;
        let it = tr.item(clip)?;
        Some(match edge {
            filmcraft_edit::Edge::Out => Self { left: Some(clip), right: tr.items.iter().find(|x| x.start == it.end()).map(|x| x.id) },
            filmcraft_edit::Edge::In => Self { left: tr.items.iter().find(|x| x.end() == it.start).map(|x| x.id), right: Some(clip) },
        })
    }
}

/// The edit point menu's trim types: label, id (`timeline.editPointMenu.<id>`), trim kind, and
/// which side of the cut it selects (the incoming clip's In or the outgoing clip's Out).
pub(crate) const EDIT_POINT_TYPES: &[(&str, &str, &str, filmcraft_edit::Edge)] = &[
    ("Ripple Trim In", "rippleIn", "ripple", filmcraft_edit::Edge::In),
    ("Ripple Trim Out", "rippleOut", "ripple", filmcraft_edit::Edge::Out),
    ("Roll Edit", "roll", "roll", filmcraft_edit::Edge::Out),
    ("Trim In", "trimIn", "trim", filmcraft_edit::Edge::In),
    ("Trim Out", "trimOut", "trim", filmcraft_edit::Edge::Out),
];

/// The edit point context menu (#219).
fn edit_point_nodes(app: &FilmcraftApp, target: EditPointTarget) -> Vec<Node> {
    let selected = app.session.state.edit_points.first().copied();
    let types = EDIT_POINT_TYPES
        .iter()
        .map(|&(label, id, kind, edge)| {
            let clip = match edge {
                filmcraft_edit::Edge::In => target.right,
                filmcraft_edit::Edge::Out => target.left,
            };
            // a roll needs a clip on both sides of the cut
            let clip = clip.filter(|_| kind != "roll" || (target.left.is_some() && target.right.is_some()));
            let out = edge == filmcraft_edit::Edge::Out;
            let current = selected.is_some_and(|ep| Some(ep.clip) == clip && ep.out == out && serde_json::to_value(ep.kind).ok() == Some(json!(kind)));
            let params = clip.map_or_else(|| json!({}), |c| json!({"clip": c.0, "edge": if out { "out" } else { "in" }, "kind": kind}));
            Node::from(
                Item::new(CommandRef::with_params("trim.selectEditPoint", params), I18N.t(lang(), label).to_string())
                    .enabled(clip.is_some())
                    .check(current)
                    .key(format!("timeline.editPointMenu.{id}")),
            )
        })
        .collect();
    // only this cut (and its linked partners), and only when it is a through edit
    let through = app
        .session
        .active_sequence()
        .is_some_and(|seq| filmcraft_edit::through::through_edits(seq).iter().any(|e| Some(e.left) == target.left && Some(e.right) == target.right));
    let cut = match (target.left, target.right) {
        (Some(left), Some(right)) => json!({"cut": [left.0, right.0]}),
        _ => json!({}),
    };
    let apply = plain("trim.applyDefaultTransition", "Apply Default Transitions", "timeline.editPointMenu.applyDefaultTransitions".into())
        .enabled(app.session.is_enabled("trim.applyDefaultTransition"));
    let join = Item::new(CommandRef::with_params("sequence.joinThroughEdits", cut), tl!("Join Through Edits").to_string())
        .enabled(through)
        .key("timeline.editPointMenu.joinThroughEdits");
    separated(vec![types, vec![Node::from(apply), Node::from(join)]])
}

/// The menu of a right-clicked ruler (not on a marker): the In and Out points and the marker, at
/// the playhead. Groups of (label, command id); automation ids `timeline.rulerMenu.<command>`.
const RULER_MENU: &[&[(&str, &str)]] = &[
    &[("Mark In", "markers.markIn"), ("Mark Out", "markers.markOut"), ("Mark Clip", "markers.markClip"), ("Mark Selection", "markers.markSelection")],
    &[("Go to In", "markers.goToIn"), ("Go to Out", "markers.goToOut")],
    &[("Clear In", "markers.clearIn"), ("Clear Out", "markers.clearOut"), ("Clear In and Out", "markers.clearInOut")],
    &[("Add Marker", "markers.add")],
];

fn ruler_nodes(app: &FilmcraftApp) -> Vec<Node> {
    let groups = RULER_MENU
        .iter()
        .map(|group| {
            group.iter().map(|&(label, cmd)| Node::from(plain(cmd, label, format!("timeline.rulerMenu.{cmd}")).enabled(app.session.is_enabled(cmd)))).collect()
        })
        .collect();
    separated(groups)
}

/// The menu of a right-clicked Timeline marker (automation ids `timeline.markerMenu.<command>`);
/// the marker is under the playhead, where Clear Selected Marker looks for it (#695).
fn marker_nodes(app: &FilmcraftApp, marker: MarkerId) -> Vec<Node> {
    let marker = app.session.active_sequence().and_then(|q| q.markers.iter().find(|m| m.id == marker));
    let owned = match (marker, crate::panels::marker_properties::Owner::current(app, false)) {
        (Some(marker), Some(owner)) => crate::panels::marker_menu::owned_nodes(app, marker, owner, "timeline.markerMenu"),
        _ => Vec::new(),
    };
    let clear = [("Clear Selected Marker", "markers.clearCurrent"), ("Clear Markers", "markers.clearAll")]
        .into_iter()
        .map(|(label, cmd)| {
            Node::from(
                Item::new(CommandRef::with_params(cmd, json!({"target": "program"})), I18N.t(lang(), label).to_string())
                    .key(format!("timeline.markerMenu.{cmd}")),
            )
        })
        .collect();
    if owned.is_empty() { clear } else { separated(vec![owned, clear]) }
}

/// The menu of a right-clicked track header: add or delete tracks here, or through the dialogs of
/// Sequence ▸ Add Tracks… / Delete Tracks… (#1117). With no track (the header column's room) only the dialogs.
/// Automation ids `timeline.track.<V1|A1…>.menu.<item>`, or `timeline.tracks.menu.<item>` with no track.
fn track_menu(app: &FilmcraftApp, track: Option<TrackId>) -> Vec<Node> {
    if let Some(nodes) = track.and_then(|id| caption_track_menu(app, id)) {
        return nodes;
    }
    let placed = track.and_then(|id| {
        let seq = app.session.active_sequence()?;
        let video = seq.video_tracks.iter().any(|t| t.id == id);
        Some((id, video, track_label(seq, id)?))
    });
    let item = |key: &str, text: &str, command: &str, params: serde_json::Value| {
        let key = match &placed {
            Some((_, _, label)) => format!("timeline.track.{label}.menu.{key}"),
            None => format!("timeline.tracks.menu.{key}"),
        };
        Node::from(Item::new(CommandRef::with_params(command, params), I18N.t(lang(), text).to_string()).enabled(app.session.is_enabled(command)).key(key))
    };
    let dialogs = |nodes: &mut Vec<Node>| {
        nodes.push(item("addTracks", "Add Tracks…", "sequence.addTracks", json!({})));
    };
    let Some((id, video, label)) = &placed else {
        let mut nodes = Vec::new();
        dialogs(&mut nodes);
        nodes.push(item("deleteTracks", "Delete Tracks…", "sequence.deleteTracks", json!({})));
        return nodes;
    };
    let after = if *video { json!({"video": 1, "audio": 0, "videoAfter": label}) } else { json!({"video": 0, "audio": 1, "audioAfter": label}) };
    let mut add = vec![item("addTrack", "Add Track", "sequence.addTracks", after)];
    dialogs(&mut add);
    let delete = vec![
        item("deleteTrack", "Delete Track", "sequence.deleteTrack", json!({"track": id.0})),
        item("deleteTracks", "Delete Tracks…", "sequence.deleteTracks", json!({})),
    ];
    separated(vec![add, delete])
}

/// The menu of a caption track's header: delete this track, or every empty caption track (greyed out while none is
/// empty). `None` when `track` is no caption track.
fn caption_track_menu(app: &FilmcraftApp, track: TrackId) -> Option<Vec<Node>> {
    let seq = app.session.active_sequence()?;
    let at = seq.caption_tracks.iter().position(|t| t.id == track)?;
    let label = format!("C{}", at + 1);
    let any_empty = seq.caption_tracks.iter().any(|t| t.captions.is_empty());
    let item = |key: &str, text: &str, command: &str, params: serde_json::Value, enabled: bool| {
        Node::from(
            Item::new(CommandRef::with_params(command, params), I18N.t(lang(), text).to_string())
                .enabled(enabled && app.session.is_enabled(command))
                .key(format!("timeline.captionTrack.{label}.menu.{key}")),
        )
    };
    Some(vec![
        item("delete", "Delete Caption Track", "captions.deleteTrack", json!({"track": track.0}), true),
        item("deleteEmpty", "Delete Empty Caption Tracks", "sequence.deleteTracks", json!({"captions": "empty"}), any_empty),
    ])
}

/// The menu of right-clicked empty time on a track: the rows of the gap there, if any, and New Layer.
fn space_nodes(app: &FilmcraftApp, track: TrackId, at: Tick) -> Vec<Node> {
    let mut groups = Vec::new();
    if gap_selected_at(app, track, at) {
        groups.push(gap_nodes(app));
    }
    groups.extend(new_layer_space(app, track, at).map(|space| vec![new_layer_node(&space)]));
    separated(groups)
}

/// Whether the selected gap is the one at `at` on `track`: a click outside every gap leaves an earlier one selected.
fn gap_selected_at(app: &FilmcraftApp, track: TrackId, at: Tick) -> bool {
    app.session.state.gap_selection.is_some_and(|gap| gap.track == track && gap.range.contains(at))
}

/// Where a graphic made from the menu of empty time goes.
struct NewLayerSpace {
    /// Index of the video track.
    track: usize,
    at: Tick,
    seconds: f64,
}

/// The free time from `at` on the video track `track`, as long as a new graphic at most; `None` where no graphic can go.
fn new_layer_space(app: &FilmcraftApp, track: TrackId, at: Tick) -> Option<NewLayerSpace> {
    let seq = app.session.active_sequence()?;
    let index = seq.video_tracks.iter().position(|t| t.id == track)?;
    let track = &seq.video_tracks[index];
    let at = seq.settings.frame_rate.snap(at.max(Tick::ZERO));
    if track.locked || track.item_at(at).is_some() {
        return None;
    }
    let free = track.items.iter().map(|it| it.start).filter(|start| *start > at).min().map_or(NEW_GRAPHIC_SECONDS, |next| (next - at).seconds());
    Some(NewLayerSpace { track: index, at, seconds: free.min(NEW_GRAPHIC_SECONDS) })
}

/// The length of a new graphic with room after it, as the Graphics menu makes it.
const NEW_GRAPHIC_SECONDS: f64 = 5.0;

/// The rows of Graphics ▸ New Layer that need no file.
const NEW_LAYER_MENU: &[(&str, &str)] = &[
    ("Text", "graphics.newText"),
    ("Vertical Text", "graphics.newVerticalText"),
    ("Rectangle", "graphics.newRectangle"),
    ("Ellipse", "graphics.newEllipse"),
    ("Polygon", "graphics.newPolygon"),
];

fn new_layer_node(space: &NewLayerSpace) -> Node {
    let params = json!({"track": space.track, "time": space.at.0, "seconds": space.seconds});
    let rows = NEW_LAYER_MENU
        .iter()
        .map(|&(label, command)| {
            let item = Item::new(CommandRef::with_params(command, params.clone()), I18N.t(lang(), label).to_string());
            Node::from(item.key(format!("timeline.gapMenu.{command}")))
        })
        .collect();
    Node::submenu(I18N.t(lang(), "New Layer").to_string(), rows).keyed("timeline.gapMenu.newLayer")
}

/// The rows of a gap: Ripple Delete closes it, greyed out with the reason as its tooltip when the gap can't close (a
/// sync-locked track has a clip in the way, #2960).
fn gap_nodes(app: &FilmcraftApp) -> Vec<Node> {
    let why = filmcraft_engine::find_command("edit.rippleDelete").map_or(Ok(()), |c| (c.enabled)(&app.session)).err();
    let item = plain("edit.rippleDelete", "Ripple Delete", "timeline.gapMenu.edit.rippleDelete".into())
        .enabled(app.session.state.gap_selection.is_some() && why.is_none());
    vec![Node::from(match why {
        Some(why) => item.tooltip(why.to_string()),
        None => item,
    })]
}
