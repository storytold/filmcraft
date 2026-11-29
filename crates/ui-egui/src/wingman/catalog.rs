//! Limit agent dispatch to project operations; recording devices, jobs, file I/O,
//! shell integration, external presets and application preferences stay user-operated.
use super::*;
const WRITE: &str = "captions.add captions.delete captions.deleteTrack captions.duplicate captions.hideAll captions.merge captions.move
captions.newTrack captions.next captions.previous captions.select captions.setStyle captions.setText captions.setTimes
captions.setTrack captions.showActiveOnly captions.showAll captions.split captions.trim clip.audioChannels
clip.audioGain clip.automateToSequence clip.breakoutToMono clip.clearPosterFrame clip.createMulticam clip.editSubclip
clip.enable clip.fieldOptions clip.fillFrame clip.fitToFrame clip.frameHold clip.frameHoldOptions clip.group
clip.insertFrameHoldSegment clip.interpretFootage clip.link clip.makeSubclip clip.mergeClips clip.modifyTimecode
clip.multicamEnable clip.multicamFlatten clip.nest clip.nudgeVolumeDown1 clip.nudgeVolumeDown3 clip.nudgeVolumeUp1
clip.nudgeVolumeUp3  clip.replaceFromBin clip.replaceFromSource clip.replaceFromSourceMatchFrame
clip.restoreCaptionsFromSource clip.revealInProject clip.scaleToFrameSize clip.setPosterFrame clip.setTimeInterpolation
clip.speedDuration clip.synchronize clip.timeInterpolation.frameBlending clip.timeInterpolation.frameSampling
clip.timeInterpolation.opticalFlow clip.ungroup clip.volumeDown clip.volumeDownMany clip.volumeUp clip.volumeUpMany
clipMixer.set edit.clear edit.duplicate edit.label edit.label.blue edit.label.brown edit.label.caribbean
edit.label.cerulean edit.label.forest edit.label.green edit.label.iris edit.label.lavender edit.label.magenta
edit.label.mango edit.label.purple edit.label.rose edit.label.tan edit.label.teal edit.label.violet edit.label.yellow
edit.removeAttributes edit.rippleDelete edit.rippleDeleteHead effects.addKeyframe effects.apply effects.deleteKeyframe
effects.moveKeyframe effects.moveKeyframes effects.remove effects.reset effects.resetParam effects.select
effects.setInterpolation effects.setKeyframe effects.setParam effects.toggleAnimation effects.toggleEnabled
essentialSound.applyPreset essentialSound.clearType essentialSound.set essentialSound.setType file.newAdjustmentLayer
file.newBarsAndTone file.newBin file.newBlackVideo file.newColorMatte file.newCountingLeader file.newSequence
file.newTransparentVideo graphics.align graphics.alignFrame.bottom graphics.alignFrame.hcenter graphics.alignFrame.left
graphics.alignFrame.right graphics.alignFrame.top graphics.alignFrame.vcenter graphics.alignGroup.bottom
graphics.alignGroup.hcenter graphics.alignGroup.left graphics.alignGroup.right graphics.alignGroup.top
graphics.alignGroup.vcenter graphics.alignSelection.bottom graphics.alignSelection.hcenter graphics.alignSelection.left
graphics.alignSelection.right graphics.alignSelection.top graphics.alignSelection.vcenter graphics.alignTextCenter
graphics.alignTextLeft graphics.alignTextRight graphics.arrangeLayer graphics.bringForward graphics.bringToFront
graphics.deleteLayer graphics.distribute graphics.distributeHorizontally graphics.distributeSpaceHorizontally
graphics.distributeSpaceVertically graphics.distributeVertically graphics.fontSizeDown graphics.fontSizeDown5
graphics.fontSizeUp graphics.fontSizeUp5 graphics.leadingDown graphics.leadingDown5 graphics.leadingUp
graphics.leadingUp5 graphics.moveLayers graphics.newEllipse graphics.newPolygon graphics.newRectangle graphics.newShape
graphics.newText graphics.newVerticalText graphics.nudgeDown graphics.nudgeDown5 graphics.nudgeLeft graphics.nudgeLeft5
graphics.nudgeRight graphics.nudgeRight5 graphics.nudgeUp graphics.nudgeUp5 graphics.pin graphics.resetAllParameters
graphics.resetDuration graphics.selectLayer graphics.selectNextGraphic graphics.selectNextLayer
graphics.selectPreviousGraphic graphics.selectPreviousLayer graphics.sendBackward graphics.sendToBack graphics.set
graphics.setCharStyle graphics.setResponsiveTime graphics.setRoll graphics.setText graphics.setTextType
graphics.upgradeCaption graphics.upgradeToSourceGraphic lumetri.applyPreset lumetri.setSection markers.add
markers.addChapter markers.addFlashCue markers.addRange markers.addRangeInOut markers.clearAll markers.clearCurrent
markers.clearIn markers.clearInOut markers.clearOut markers.delete markers.edit markers.markClip markers.markIn
markers.markOut markers.markSelection markers.markSplitAudioIn markers.markSplitAudioOut markers.markSplitVideoIn
markers.markSplitVideoOut markers.rippleSequenceMarkers markers.showAllMarkerColors masks.add masks.addVertex
masks.moveVertex masks.remove masks.removeVertex masks.roundCorners masks.select masks.set masks.toggleVertexSmooth
masks.translate mixer.addInsert mixer.addSend mixer.addSubmix mixer.clearLane mixer.deleteKeyframe mixer.deleteSubmix
mixer.moveKeyframe mixer.removeInsert mixer.removeSend mixer.setInsert mixer.setKeyframe mixer.setSend mixer.setStrip
mixer.setValue mixer.writeAutomation multicam.cut multicam.cutToCamera multicam.editCameras multicam.switchAngle
playhead.end playhead.nextEdit playhead.prevEdit playhead.selectedClipEnd playhead.selectedClipStart playhead.set
playhead.start playhead.step playhead.stepBack playhead.stepBack5 playhead.stepForward playhead.stepForward5
project.moveToBin project.select project.setMarks project.setNotes script.addMark script.addSlate script.addTake
script.create script.deleteLine script.deleteMark script.deleteSlate script.deleteTake script.editLine
script.importText script.insertLine script.mergeWithPrevious script.moveMark script.moveTake script.moveThumbnail
script.pasteSection script.pasteText script.rebindTake script.setCoverage script.setLabel script.setMarkTime
script.setTakeStyle script.setThumbnailTime script.shiftSlate script.splitLine sequence.addEdit
sequence.addEditAllTracks sequence.addTracks sequence.applyAudioTransition sequence.applyDefaultTransitionsToSelection
sequence.applyVideoTransition sequence.colorSettings sequence.deleteTrack sequence.deleteTracks sequence.extract
sequence.lift sequence.linkedSelection sequence.makeSubsequence sequence.matchFrame sequence.moveTab
sequence.nestSequences sequence.open sequence.removeTransition sequence.revealInProject sequence.revealNested
sequence.reverseMatchFrame sequence.setTransition sequence.setWorkArea sequence.setWorkAreaIn sequence.setWorkAreaOut
sequence.settings sequence.simplify sequence.snap sequence.workAreaBar source.insert source.open source.overwrite
source.setPlayhead timeline.delete timeline.move timeline.moveAudioTargetsDown timeline.moveAudioTargetsUp
timeline.moveVideoTargetsDown timeline.moveVideoTargetsUp timeline.nudgeDown timeline.nudgeLeft timeline.nudgeLeft5
timeline.nudgeRight timeline.nudgeRight5 timeline.nudgeUp timeline.place timeline.rateStretch timeline.razor
timeline.roll timeline.select timeline.selectClipAtPlayhead timeline.selectGap timeline.selectNextClip
timeline.selectPrevClip timeline.setTargeting timeline.setTrack timeline.slide timeline.slideLeft timeline.slideLeft5
timeline.slideRight timeline.slideRight5 timeline.slip timeline.slipLeft timeline.slipLeft5 timeline.slipRight
timeline.slipRight5 timeline.toggleAllAudioTargets timeline.toggleAllSourceAudio timeline.toggleAllSourceVideo
timeline.toggleAllVideoTargets timeline.toggleMuteTargetedAudio timeline.toggleOutputTargetedVideo
timeline.toggleSoloTargetedAudio timeline.trim transcript.createCaptions transcript.delete transcript.removeFillers
transcript.removePauses transcript.renameSpeaker transcript.select transcript.set trim.applyDefaultTransition
trim.backward trim.backwardMany trim.clear trim.edit trim.extendNextEdit trim.extendPreviousEdit trim.extendToPlayhead
trim.forward trim.forwardMany trim.next trim.nudge trim.previous trim.rippleNext trim.ripplePrevious
trim.selectEditPoint trim.selectNearest trim.toggleType";
const READ: &str = "captions.list color.spaces essentialSound.inspect graphics.fonts.used graphics.list lumetri.presets masks.list
mixer.inspect multicam.inspect script.inspect transcript.inspect transcript.search";
fn allowed(id: &str, w: bool) -> bool {
    (if w { WRITE } else { READ }).split_ascii_whitespace().any(|s| s == id)
}
// Native signatures are JSON-shaped help, not JSON Schema. Only quoted keys followed
// by a colon in the outer argument object count; enum values and nested keys do not.
fn admits_key(signature: &str, key: &str) -> bool {
    let mut depth = 0usize;
    let mut chars = signature.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '{' | '[' => depth += 1,
            '}' | ']' => depth = depth.saturating_sub(1),
            '"' => {
                let mut escaped = false;
                while let Some((j, ch)) = chars.next() {
                    if escaped {
                        escaped = false;
                        continue;
                    }
                    if ch == '\\' {
                        escaped = true;
                        continue;
                    }
                    if ch == '"' {
                        if depth == 1 && signature[j + 1..].trim_start().starts_with(':') && signature[i + 1..j].split('|').any(|s| s == key) {
                            return true;
                        }
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    false
}
pub(super) fn tools() -> Vec<Tool> {
    let mut t = vec![
        Tool::new(
            "find_film_command",
            "Find a native editing operation by name, menu or ID. Read its argument contract before use.",
            schema(&[("query", title()), ("offset", integer())], &[]),
            false,
        ),
        Tool::new(
            "list_media",
            "List existing project item IDs and names for timeline placement. Import external media with the normal file picker.",
            schema(&[("offset", integer())], &[]),
            false,
        ),
        Tool::new(
            "find_effect",
            "Search effects by name, ID or category. Supply the exact effect ID to list parameter types, limits and animation support.",
            schema(&[("query", title()), ("effect", title()), ("offset", integer())], &[]),
            false,
        ),
        Tool::new(
            "inspect_clip_effect",
            "Inspect a clip's stack or one effect's parameter values and keyframe counts. Supply a parameter for its paged keyframes (source-media ticks; effects.setParam time uses sequence ticks).",
            schema(&[("clip", integer()), ("index", integer()), ("param", title()), ("offset", integer())], &["clip"]),
            false,
        ),
    ];
    for (name, w) in [("read_film_command", false), ("edit_film_command", true)] {
        t.push(Tool::new(
            name,
            "Use an ID from find_film_command with its native arguments. Editing uses the timeline's command dispatcher.",
            schema(&[("id", title()), ("parameters", json!({"type":"object"}))], &["id", "parameters"]),
            w,
        ));
    }
    t.into_iter().map(|t| t.section("Film tools")).collect()
}
pub(super) fn call(app: &mut FilmcraftApp, name: &str, p: &Value) -> Result<Value, String> {
    let skip = offset(p)?;
    let query = p["query"].as_str().unwrap_or_default().to_lowercase();
    let seq = app.session.active_sequence().ok_or("No active sequence")?;
    match name {
        "find_film_command" => {
            let v = filmcraft_engine::command_specs().iter().filter(|c| {
                (allowed(c.id, true) || allowed(c.id, false))
                    && (c.id.to_lowercase().contains(&query)
                        || c.label.to_lowercase().contains(&query)
                        || c.menu.iter().any(|m| m.to_lowercase().contains(&query)))
            });
            Ok(
                json!({"total":v.clone().count(),"offset":skip,"operations":v.skip(skip).take(12).map(|c|json!({"id":c.id,"label":c.label,"menu":c.menu,"parameters":c.params,"writes":allowed(c.id,true),"selectionHint":(c.enabled)(&app.session).err()})).collect::<Vec<_>>()}),
            )
        }
        "list_media" => Ok(
            json!({"total":app.session.project.items.len(),"items":app.session.project.items.values().skip(skip).take(PAGE).map(|i|json!({"id":i.id,"name":short(&i.name),"kind":match i.kind {filmcraft_project::ItemKind::Media(_)=>"media",filmcraft_project::ItemKind::Sequence(_)=>"sequence",filmcraft_project::ItemKind::Script(_)=>"script",filmcraft_project::ItemKind::Subclip{..}=>"subclip",filmcraft_project::ItemKind::AdjustmentLayer{..}=>"adjustment",filmcraft_project::ItemKind::Graphic{..}=>"graphic"}})).collect::<Vec<_>>()}),
        ),
        "find_effect" => {
            if let Some(id) = p["effect"].as_str() {
                let e = filmcraft_project::find_effect(id).ok_or("Unknown effect")?;
                return Ok(json!({"effect":e.id,"total":e.params.len(),"parameters":e.params.iter().skip(skip).take(16).collect::<Vec<_>>()}));
            }
            let m = filmcraft_project::effect_defs()
                .iter()
                .filter(|d| d.name.to_lowercase().contains(&query) || d.id.contains(&query) || d.category.iter().any(|s| s.to_lowercase().contains(&query)));
            Ok(
                json!({"total":m.clone().count(),"effects":m.skip(skip).take(32).map(|d|json!({"id":d.id,"name":d.name,"kind":d.kind,"category":d.category})).collect::<Vec<_>>()}),
            )
        }
        "inspect_clip_effect" => {
            let (_, c) = seq.find_item(filmcraft_project::ClipId(id(p, "clip")?)).ok_or("Unknown clip")?;
            if p.get("index").is_none() {
                return Ok(
                    json!({"total":c.effects.len(),"effects":c.effects.iter().enumerate().skip(skip).take(32).map(|(i,e)|json!({"index":i,"id":e.effect,"enabled":e.enabled,"masks":e.masks.len()})).collect::<Vec<_>>()}),
                );
            }
            let e = c.effects.get(id(p, "index")? as usize).ok_or("Unknown effect index")?;
            if let Some(key) = p["param"].as_str() {
                let a = e.params.get(key).ok_or("Unknown parameter")?;
                return Ok(
                    json!({"value":a.value,"clipStart":c.start,"sourceIn":c.source_in,"speed":c.speed,"reverse":c.reverse,"frameHold":c.frame_hold,"total":a.keyframes.len(),"keyframes":a.keyframes.iter().skip(skip).take(32).map(|k|json!({"mediaTime":k.time,"value":k.value,"interpolation":k.interp,"inInfluence":k.in_influence,"outInfluence":k.out_influence})).collect::<Vec<_>>()}),
                );
            }
            Ok(
                json!({"total":e.params.len(),"parameters":e.params.iter().skip(skip).take(32).map(|(k,v)|json!({"id":k,"value":v.value,"keyframes":v.keyframes.len()})).collect::<Vec<_>>()}),
            )
        }
        "read_film_command" | "edit_film_command" => {
            let command = p["id"].as_str().ok_or("Missing command ID")?;
            let write = name == "edit_film_command";
            if !allowed(command, write) {
                return Err("Command unavailable in this access mode".into());
            }
            if write && (app.playback.playing || app.dialog.is_some() || app.native_dialog_open()) {
                return Err("Pause playback and finish the open dialog before editing".into());
            }
            let spec = filmcraft_engine::find_command(command).ok_or("Unknown film command")?;
            let a = p["parameters"].as_object().ok_or("Supply a parameters object")?;
            if p["parameters"].to_string().len() > 65536 {
                return Err("Parameters exceed 64 KiB".into());
            }
            for (key, v) in a {
                if matches!(key.as_str(), "begin" | "merge" | "coalesce") {
                    return Err("Gesture coalescing is reserved for the manual editor".into());
                }
                if key.is_empty() || !admits_key(spec.params, key) {
                    return Err(format!("Unknown {command} parameter {key}; see find_film_command"));
                }
                if (matches!(key.as_str(), "clips" | "items" | "fromItems" | "layers") || (key == "captions" && command.starts_with("captions.")))
                    && !v.as_array().is_some_and(|l| !l.is_empty() && l.len() <= 256 && l.iter().all(Value::is_u64))
                {
                    return Err(format!("Supply explicit numeric IDs for {key}"));
                }
                if key == "mask" && (command.starts_with("masks.") || command.starts_with("effects.")) && !v.is_u64() {
                    return Err("mask must be a nonnegative index".into());
                }
                if (key == "effect" || (key == "layer" && command.starts_with("graphics."))) && !(v.is_u64() || v.as_str().is_some_and(|s| !s.is_empty())) {
                    return Err(format!("{key} must be a name or a nonnegative index"));
                }
                if key == "target" && command.starts_with("markers.") && !matches!(v.as_str(), Some("source" | "program")) {
                    return Err("Choose program or source".into());
                }
                if matches!(key.as_str(), "clip" | "item" | "caption") && !v.is_u64() {
                    return Err(format!("{key} must be an integer ID"));
                }
            }
            if command == "file.newColorMatte"
                && a.get("color").is_some_and(|v| {
                    !v.as_str().is_some_and(|s| s.strip_prefix('#').is_some_and(|h| matches!(h.len(), 6 | 8) && h.bytes().all(|b| b.is_ascii_hexdigit())))
                })
            {
                return Err("Use a hex color such as #305588".into());
            }
            if command.starts_with("captions.") {
                if let Some(t) = a.get("track")
                    && !(t.as_u64().is_some_and(|id| seq.caption_track(filmcraft_project::TrackId(id)).is_some())
                        || t.as_str()
                            .and_then(|s| s.strip_prefix(['C', 'c']))
                            .and_then(|s| s.parse::<usize>().ok())
                            .is_some_and(|i| i > 0 && i <= seq.caption_tracks.len()))
                {
                    return Err("Specify an existing caption track ID or C1-style track".into());
                }
                if a.get("caption")
                    .and_then(Value::as_u64)
                    .into_iter()
                    .chain(a.get("captions").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64))
                    .any(|v| seq.find_caption(filmcraft_project::ClipId(v)).is_none())
                {
                    return Err("Unknown caption ID".into());
                }
            }
            app.session.execute(command, p["parameters"].clone()).map_err(|e| e.to_string())
        }
        _ => Err("Unknown film operation".into()),
    }
}

#[cfg(test)]
#[test]
fn wingman_index_matches_native_command_access() {
    use std::collections::BTreeSet;
    let expected: BTreeSet<_> =
        [("Read", READ), ("Edit", WRITE)].into_iter().flat_map(|(access, ids)| ids.split_whitespace().map(move |id| (access, id))).collect();
    let index = include_str!("../../../../docs/wingman-commands.md");
    let documented: BTreeSet<_> = index
        .lines()
        .filter_map(|line| {
            let mut columns = line.strip_prefix("| ")?.strip_suffix(" |")?.split(" | ");
            let access = columns.next()?;
            if !matches!(access, "Read" | "Edit") {
                return None;
            }
            let ids = columns.nth(1)?;
            Some(ids.split(", ").map(move |id| (access, id.trim_matches('`'))))
        })
        .flatten()
        .collect();
    assert_eq!(expected, documented, "update documented native command IDs and access together");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn labels_and_nested_names_are_not_argument_keys() {
        let sig = r#"{"target":"source"|"program","time":{"frame":n},"startTime|startFrame":n}"#;
        for key in ["source", "program", "frame"] {
            assert!(!admits_key(sig, key));
        }
        for key in ["target", "time", "startTime", "startFrame"] {
            assert!(admits_key(sig, key));
        }
    }
}
