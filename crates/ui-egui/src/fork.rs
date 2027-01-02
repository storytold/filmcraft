//! The visual registry of features added in this fork: the overview panel draws it and menu,
//! workspace and panel rows carry a `[Fork]` badge when they match one of its commands, workspaces
//! or panels.

use crate::dock::PanelKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ForkCategory {
    Premiere,
    Capture,
    Compositing,
    Script,
    Graphics,
    Timeline,
    Media,
    Interface,
}

impl ForkCategory {
    pub(crate) const ALL: [ForkCategory; 8] = [
        ForkCategory::Premiere,
        ForkCategory::Capture,
        ForkCategory::Compositing,
        ForkCategory::Script,
        ForkCategory::Graphics,
        ForkCategory::Timeline,
        ForkCategory::Media,
        ForkCategory::Interface,
    ];

    /// The category heading as an English translation key.
    pub(crate) fn title(self) -> &'static str {
        match self {
            ForkCategory::Premiere => "Premiere Pro & interchange",
            ForkCategory::Capture => "Capture",
            ForkCategory::Compositing => "Compositing",
            ForkCategory::Script => "Social Media Script",
            ForkCategory::Graphics => "Graphics",
            ForkCategory::Timeline => "Timeline & workspaces",
            ForkCategory::Media => "Media",
            ForkCategory::Interface => "Interface & fork overview",
        }
    }

    /// The heading as shown in the interface language.
    pub(crate) fn label(self) -> String {
        crate::i18n::t(self.title()).to_string()
    }
}

/// One feature added in this fork, as shown in the Fork Additions panel and used to find the
/// commands, workspaces and panels that carry the `[Fork]` badge. Command entries ending in `*`
/// match a prefix.
pub(crate) struct ForkFeature {
    pub(crate) id: &'static str,
    pub(crate) category: ForkCategory,
    /// English translation key for the feature title.
    pub(crate) title: &'static str,
    /// English translation key for the short description.
    pub(crate) description: &'static str,
    pub(crate) commands: &'static [&'static str],
    pub(crate) workspaces: &'static [&'static str],
    pub(crate) panels: &'static [PanelKind],
}

const ALL_PANELS: &[PanelKind] = &[];

pub(crate) const FEATURES: &[ForkFeature] = &[
    ForkFeature {
        id: "premiere-projects",
        category: ForkCategory::Premiere,
        title: "Premiere Pro projects (.prproj)",
        description: "Open, save and export Premiere Pro projects with captions, text graphics, common effects and keyframes.",
        commands: &["file.exportPremiereProject"],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "effectcraft-links",
        category: ForkCategory::Compositing,
        title: "EffectCraft linked projects (.ecproj)",
        description: "Open linked .ecproj compositions, follow external edits, resolve conflicts, inspect the write lease and render cached frames.",
        commands: &[
            "composition.openEffectCraft",
            "composition.openRecentEffectCraft.*",
            "composition.clearRecentEffectCraft",
            "composition.reloadLinked",
            "composition.unlink",
            "composition.resolveConflict",
            "composition.selectLinkedComp",
            "composition.renderLinkedFrame",
            "composition.leaseStatus",
        ],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "capture-workspace",
        category: ForkCategory::Capture,
        title: "Capture workspace",
        description: "Record the screen and sources with scenes, layers, a live preview, transport, takes and automatic sequence creation.",
        commands: &["window.workspace.capture"],
        workspaces: &["Capture"],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "capture-columns",
        category: ForkCategory::Capture,
        title: "Resizable Capture columns",
        description: "Drag dividers to resize the scenes/layers and inspector columns, collapse either side and remember the layout.",
        commands: &["capture.panel"],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "capture-review",
        category: ForkCategory::Capture,
        title: "Capture review, overlays and tools",
        description: "Setup/Review inspector, filmstrip trim, cursor effects, overlays, annotations, presets, assisted edits, layouts, GIF and thumbnail exports, and recovery.",
        commands: &[
            "capture.cursor.*",
            "capture.overlay.*",
            "capture.annotation.*",
            "capture.preset*",
            "capture.marker",
            "capture.assist",
            "capture.audio.*",
            "capture.layout*",
            "capture.exportGif",
            "capture.thumbnail",
            "capture.recovery.*",
            "capture.recover",
            "sequence.detectPauses",
            "sequence.removePauses",
        ],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "capture-triggers",
        category: ForkCategory::Capture,
        title: "Capture triggers and capabilities",
        description: "Application and window-title scene triggers on macOS with explicit platform capability reporting.",
        commands: &["capture.scene.*"],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "layer-compositing",
        category: ForkCategory::Compositing,
        title: "Layer compositing",
        description: "Per-clip layer documents on the EffectCraft CPU compositor with 308 effects, masks with draggable Bezier tangent and variable feather handles (arrow-key nudge), roto mask tracking over clip footage or rendered standalone compositions with a tracking method picker, layer-property expressions with recursive layer/exposed references, autocomplete, built-in and project-saved presets with rename/reorder/copy between projects and live validation with richer previews, a keyframe graph editor with draggable easing handles, marquee selection, grouped key moves and deletes, key copy/paste, spatial motion-path tangents with keyboard fields and key options, time remap/freeze, layer and composition markers and work-area handles, keyframes, 3D layers, cameras, lights, trackers and flattening a clip composition with its linked audio to ProRes, DNxHR or H.264 media in place with output size, range, frame rate and audio-track choices.",
        commands: &["compositing.*", "window.workspace.compositing"],
        workspaces: &["Compositing"],
        panels: &[
            PanelKind::Compositing,
            PanelKind::CompositingLayers,
            PanelKind::CompositingControls,
            PanelKind::CompositingEffects,
            PanelKind::CompositingTimeline,
            PanelKind::CompositingTracker,
        ],
    },
    ForkFeature {
        id: "standalone-compositions",
        category: ForkCategory::Compositing,
        title: "Standalone compositions",
        description: "Create reusable composition items, insert them as nested clips, edit their settings, keep documents across cuts and copies, and flatten a composition to ProRes, DNxHR or H.264 media in place with output size, range, frame rate and audio-track choices.",
        commands: &[
            "composition.create",
            "composition.open",
            "composition.set",
            "composition.insert",
            "composition.delete",
            "composition.flatten",
            "composition.settings",
        ],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "social-media-script",
        category: ForkCategory::Script,
        title: "Social Media Script workspace and pacing",
        description: "Script-led workspace with roles, Markdown import, target durations and generated markers, captions and text clips, with a target-sequence picker, linked-marker upsert, hand-edit detection by output stamps, sync preview with overwrite or keep choice, dry-run conflicts and multi-sequence sync.",
        commands: &[
            "script.setMode",
            "script.setRole",
            "script.setPacing",
            "script.setLineDuration",
            "script.importText",
            "script.createMarkers",
            "script.createCaptions",
            "script.createClips",
            "script.syncGenerated",
            "script.generatedStatus",
            "window.workspace.socialmediascript",
        ],
        workspaces: &["Social Media Script"],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "script-media-links",
        category: ForkCategory::Script,
        title: "Script B-roll media links and shooting plan",
        description: "Link project media to script lines by selection or drag and drop, suggest matches for unlinked B-roll lines from text, role and linked media, review the cumulative shooting plan with thumbnails, shot checkboxes and missing-media status, copy or export the plan text, insert the linked B-roll on a dedicated track in one undo step, and sync inserted B-roll timing, new lines and deleted lines back to the script pacing.",
        commands: &[
            "script.linkMedia",
            "script.unlinkMedia",
            "script.suggestMedia",
            "script.shootingPlan",
            "script.setShot",
            "script.shootingPlanText",
            "script.insertMedia",
            "script.syncMedia",
        ],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "teleprompter",
        category: ForkCategory::Script,
        title: "Teleprompter",
        description: "Large-type prompter with a target timer, elapsed and speech timers, marked pauses, line and role stepping, pacing alerts, display options (text size, line spacing, roles), fullscreen and a synchronized second display window.",
        commands: &["script.teleprompter"],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "graphics-templates-v2",
        category: ForkCategory::Graphics,
        title: "Graphics templates v2",
        description: "Control groups, choices, defaults, validation, built-in presets and saved presets on placed graphics.",
        commands: &["graphics.template.*"],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "graphic-styles-palettes",
        category: ForkCategory::Graphics,
        title: "Graphic styles and linked palettes",
        description: "Reusable layer styles and project colour palettes that follow every linked layer and apply to the selected layers.",
        commands: &["graphics.styles.*", "graphics.palettes.*"],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "graphic-panels",
        category: ForkCategory::Graphics,
        title: "Templates, Graphic Styles and Palettes panels",
        description: "Standalone dockable panels with their own automation ids and a roomier All Panels workspace.",
        commands: &[],
        workspaces: &[],
        panels: &[PanelKind::GraphicTemplates, PanelKind::GraphicStyles, PanelKind::GraphicPalettes],
    },
    ForkFeature {
        id: "animated-captions",
        category: ForkCategory::Graphics,
        title: "Animated captions",
        description: "Word-by-word highlight and 15 animation styles with intensity, speed, direction and entry or continuous modes.",
        commands: &[],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "text-animations",
        category: ForkCategory::Graphics,
        title: "Text animation presets",
        description: "Fade, slide, pop, zoom, typewriter, word reveal, tracking, shake, bounce, pulse, spin, light sweep, mask reveal, neon pulse, zoom blur, glitch and per-glyph cascade, wave, bounce and spin presets in Properties, plus a saved library of named custom presets and a free keyframe builder (parameter, values, times and per-key curves, including character-by-character Source Text curves, hold keys on Source Text, boolean and choice parameters, morphing curve lists such as shape Path Points, graphic-layer mask paths with editable Bézier tangents and clip-effect opacity/video masks) that reloads saved presets for editing; written as editable keyframes in one undo step.",
        commands: &["graphics.animation.*"],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "animated-templates",
        category: ForkCategory::Graphics,
        title: "Animated built-in templates",
        description: "Lower Third Reveal, Title Reveal, Callout Pop, Counter Count Up, Neon Title, Blur Backdrop and Cascade Title built-in templates with baked keyframes and presets.",
        commands: &[],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "transition-preview-range",
        category: ForkCategory::Timeline,
        title: "Transition A/B previews and Start / End range",
        description: "Effect Controls A/B previews with Show Actual Sources, Start and End percentage sliders (Shift moves both), and an animated transition picture with Play the Transition.",
        commands: &[],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "quick-edit",
        category: ForkCategory::Timeline,
        title: "Quick Edit workspace and timeline overview",
        description: "Short-form editing workspace with the timeline overview band, toggled from the Timeline wrench menu.",
        commands: &["window.workspace.quickedit"],
        workspaces: &["Quick Edit"],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "all-panels",
        category: ForkCategory::Timeline,
        title: "All Panels workspace spacing",
        description: "Templates, Graphic Styles and Palettes grouped together so every panel stays visible without overflow.",
        commands: &[],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "vectorcraft-stills",
        category: ForkCategory::Media,
        title: "VectorCraft and PhotoCraft stills",
        description: "Import .vectorcraft and legacy .drawcraft previews as stills and refresh changed PhotoCraft and VectorCraft files in place.",
        commands: &[],
        workspaces: &[],
        panels: ALL_PANELS,
    },
    ForkFeature {
        id: "fork-overview",
        category: ForkCategory::Interface,
        title: "Fork additions overview",
        description: "This visual guide, opened from Help > Fork Additions… and Window > Fork Additions, with Fork badges on added commands, workspaces and panels.",
        commands: &["help.forkAdditions"],
        workspaces: &[],
        panels: &[PanelKind::ForkAdditions],
    },
];

fn pattern_matches(pattern: &str, id: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => id.starts_with(prefix),
        None => pattern == id,
    }
}

pub(crate) fn is_fork_command(id: &str) -> bool {
    if let Some(rest) = id.strip_prefix("window.panel.")
        && let Some(panel) = PanelKind::ALL.iter().copied().find(|panel| panel.id() == rest)
    {
        return is_fork_panel(panel);
    }
    FEATURES.iter().any(|feature| feature.commands.iter().any(|pattern| pattern_matches(pattern, id)))
}

pub(crate) fn is_fork_workspace(name: &str) -> bool {
    FEATURES.iter().any(|feature| feature.workspaces.contains(&name))
}

pub(crate) fn is_fork_panel(panel: PanelKind) -> bool {
    FEATURES.iter().any(|feature| feature.panels.contains(&panel))
}

fn add_badge(row: &mut craft::menu::Row) {
    let badge = crate::i18n::t("Fork");
    row.label = format!("{} [{}]", row.label, badge);
    let tip = crate::i18n::t("Added in this fork").to_string();
    row.tooltip = Some(match row.tooltip.take() {
        Some(existing) => format!("{existing} · {tip}"),
        None => tip,
    });
}

/// Add the visible `[Fork]` label and its tooltip to a menu or panel row added by this fork. The
/// English name stays unchanged, so name lookups keep matching the base label.
pub(crate) fn mark_row(mut row: craft::menu::Row) -> craft::menu::Row {
    if is_fork_command(&row.command.id) {
        add_badge(&mut row);
    }
    row
}

/// Add the visible `[Fork]` label to a Window ▸ Workspaces row for a built-in workspace added by
/// this fork (custom workspaces keep their own name without a badge).
pub(crate) fn mark_workspace_row(mut row: craft::menu::Row, name: &str) -> craft::menu::Row {
    if is_fork_workspace(name) {
        add_badge(&mut row);
    }
    row
}
