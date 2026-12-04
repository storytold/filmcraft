# Wingman command index — FilmCraft

[Guide](wingman.md) · [Command index](wingman-commands.md) · [Capability map](wingman-parity.md)

Clip and effect parameters use the units in their individual tool descriptions. For example a marker frame is not a raw timeline tick. Pause playback before editing. The catalog below names the model-facing functions; the active section and access mode determine which ones are offered on a turn.

## Direct tools

| Tool | Use |
| --- | --- |
| `sequence_info` | Read the active film sequence, playhead and timebase. |
| `list_tracks` | List video and audio tracks in pages of 40, including IDs and clip counts. |
| `list_clips` | List clips on one track in timeline ticks, in pages of 40. |
| `list_markers` | Read sequence markers in pages of 40. |
| `add_marker` | Add a named marker at an exact frame of the active sequence. |
| `move_clip` | Move a timeline clip to a track and frame with normal linked-selection behavior; native overwrite mode. |
| `trim_clip` | Trim a clip edge by a signed frame count with the native regular or ripple trim command; linked selection is respected. |
| `rename_clip` | Rename one timeline clip by ID, leaving the project media name unchanged. |
| `list_transitions` | Inspect transitions on a timeline track, including adjacent clip IDs, effect and exact timeline ticks. |
| `apply_transition` | Apply Cross Dissolve on a video clip or Constant Power on an audio clip. The edge and duration in sequence frames are explicit. |
| `split_all_tracks` | Cut all editable timeline tracks at the supplied frame, as Add Edit to All Tracks. |
| `find_film_command` | Find a native editing operation by name, menu or ID. Read its argument contract before use. |
| `list_media` | List existing project item IDs and names for timeline placement. Import external media with the normal file picker. |
| `find_effect` | Search effects by name, ID or category. Supply the exact effect ID to list parameter types, limits and animation support. |
| `inspect_clip_effect` | Inspect a clip's stack or one effect's parameter values and keyframe counts. Supply a parameter for its paged keyframes (source-media ticks; effects.setParam time uses sequence ticks). |
| `read_film_command` | Inspect one listed native command with its declared parameters. |
| `edit_film_command` | Apply one listed native timeline edit. |

## Native command IDs

Use the discovery tool above for the argument names, units and availability of a specific ID. These IDs are arguments to a tool, not independently advertised functions.

| Access | Group | IDs |
| --- | --- | --- |
| Read | captions | `captions.list` |
| Read | color | `color.spaces` |
| Read | essentialSound | `essentialSound.inspect` |
| Read | graphics | `graphics.fonts.used`, `graphics.list` |
| Read | lumetri | `lumetri.presets` |
| Read | masks | `masks.list` |
| Read | mixer | `mixer.inspect` |
| Read | multicam | `multicam.inspect` |
| Read | script | `script.inspect` |
| Read | transcript | `transcript.inspect`, `transcript.search` |
| Edit | captions | `captions.add`, `captions.copyStyle`, `captions.delete`, `captions.deleteTrack`, `captions.duplicate`, `captions.hideAll`, `captions.merge`, `captions.move`, `captions.newTrack`, `captions.next`, `captions.pasteStyle`, `captions.previous`, `captions.select`, `captions.setStyle`, `captions.setText`, `captions.setTimes`, `captions.setTrack`, `captions.showActiveOnly`, `captions.showAll`, `captions.split`, `captions.trim` |
| Edit | clip | `clip.audioChannels`, `clip.audioGain`, `clip.automateToSequence`, `clip.breakoutToMono`, `clip.clearPosterFrame`, `clip.createMulticam`, `clip.editSubclip`, `clip.enable`, `clip.fieldOptions`, `clip.fillFrame`, `clip.fitToFrame`, `clip.frameHold`, `clip.frameHoldOptions`, `clip.group`, `clip.insertFrameHoldSegment`, `clip.interpretFootage`, `clip.link`, `clip.makeSubclip`, `clip.mergeClips`, `clip.modifyTimecode`, `clip.multicamEnable`, `clip.multicamFlatten`, `clip.nest`, `clip.nudgeVolumeDown1`, `clip.nudgeVolumeDown3`, `clip.nudgeVolumeUp1`, `clip.nudgeVolumeUp3`, `clip.replaceFromBin`, `clip.replaceFromSource`, `clip.replaceFromSourceMatchFrame`, `clip.restoreCaptionsFromSource`, `clip.revealInProject`, `clip.scaleToFrameSize`, `clip.setPosterFrame`, `clip.setTimeInterpolation`, `clip.speedDuration`, `clip.synchronize`, `clip.timeInterpolation.frameBlending`, `clip.timeInterpolation.frameSampling`, `clip.timeInterpolation.opticalFlow`, `clip.ungroup`, `clip.volumeDown`, `clip.volumeDownMany`, `clip.volumeUp`, `clip.volumeUpMany` |
| Edit | clipMixer | `clipMixer.set` |
| Edit | edit | `edit.clear`, `edit.duplicate`, `edit.label`, `edit.label.blue`, `edit.label.brown`, `edit.label.caribbean`, `edit.label.cerulean`, `edit.label.forest`, `edit.label.green`, `edit.label.iris`, `edit.label.lavender`, `edit.label.magenta`, `edit.label.mango`, `edit.label.purple`, `edit.label.rose`, `edit.label.tan`, `edit.label.teal`, `edit.label.violet`, `edit.label.yellow`, `edit.removeAttributes`, `edit.rippleDelete`, `edit.rippleDeleteHead` |
| Edit | effects | `effects.addKeyframe`, `effects.apply`, `effects.deleteKeyframe`, `effects.moveKeyframe`, `effects.moveKeyframes`, `effects.remove`, `effects.reset`, `effects.resetParam`, `effects.select`, `effects.setInterpolation`, `effects.setKeyframe`, `effects.setParam`, `effects.toggleAnimation`, `effects.toggleEnabled` |
| Edit | essentialSound | `essentialSound.applyPreset`, `essentialSound.clearType`, `essentialSound.set`, `essentialSound.setType` |
| Edit | file | `file.newAdjustmentLayer`, `file.newBarsAndTone`, `file.newBin`, `file.newBlackVideo`, `file.newColorMatte`, `file.newCountingLeader`, `file.newSequence`, `file.newTransparentVideo` |
| Edit | graphics | `graphics.align`, `graphics.alignFrame.bottom`, `graphics.alignFrame.hcenter`, `graphics.alignFrame.left`, `graphics.alignFrame.right`, `graphics.alignFrame.top`, `graphics.alignFrame.vcenter`, `graphics.alignGroup.bottom`, `graphics.alignGroup.hcenter`, `graphics.alignGroup.left`, `graphics.alignGroup.right`, `graphics.alignGroup.top`, `graphics.alignGroup.vcenter`, `graphics.alignSelection.bottom`, `graphics.alignSelection.hcenter`, `graphics.alignSelection.left`, `graphics.alignSelection.right`, `graphics.alignSelection.top`, `graphics.alignSelection.vcenter`, `graphics.alignTextCenter`, `graphics.alignTextLeft`, `graphics.alignTextRight`, `graphics.arrangeLayer`, `graphics.bringForward`, `graphics.bringToFront`, `graphics.deleteLayer`, `graphics.distribute`, `graphics.distributeHorizontally`, `graphics.distributeSpaceHorizontally`, `graphics.distributeSpaceVertically`, `graphics.distributeVertically`, `graphics.fontSizeDown`, `graphics.fontSizeDown5`, `graphics.fontSizeUp`, `graphics.fontSizeUp5`, `graphics.leadingDown`, `graphics.leadingDown5`, `graphics.leadingUp`, `graphics.leadingUp5`, `graphics.moveLayers`, `graphics.newEllipse`, `graphics.newPolygon`, `graphics.newRectangle`, `graphics.newShape`, `graphics.newText`, `graphics.newVerticalText`, `graphics.nudgeDown`, `graphics.nudgeDown5`, `graphics.nudgeLeft`, `graphics.nudgeLeft5`, `graphics.nudgeRight`, `graphics.nudgeRight5`, `graphics.nudgeUp`, `graphics.nudgeUp5`, `graphics.pin`, `graphics.resetAllParameters`, `graphics.resetDuration`, `graphics.selectLayer`, `graphics.selectNextGraphic`, `graphics.selectNextLayer`, `graphics.selectPreviousGraphic`, `graphics.selectPreviousLayer`, `graphics.sendBackward`, `graphics.sendToBack`, `graphics.set`, `graphics.setCharStyle`, `graphics.setResponsiveTime`, `graphics.setRoll`, `graphics.setText`, `graphics.setTextType`, `graphics.upgradeCaption`, `graphics.upgradeToSourceGraphic` |
| Edit | lumetri | `lumetri.applyPreset`, `lumetri.setSection` |
| Edit | markers | `markers.add`, `markers.addChapter`, `markers.addFlashCue`, `markers.addRange`, `markers.addRangeInOut`, `markers.clearAll`, `markers.clearCurrent`, `markers.clearIn`, `markers.clearInOut`, `markers.clearOut`, `markers.delete`, `markers.edit`, `markers.markClip`, `markers.markIn`, `markers.markOut`, `markers.markSelection`, `markers.markSplitAudioIn`, `markers.markSplitAudioOut`, `markers.markSplitVideoIn`, `markers.markSplitVideoOut`, `markers.rippleSequenceMarkers`, `markers.showAllMarkerColors` |
| Edit | masks | `masks.add`, `masks.addVertex`, `masks.moveVertex`, `masks.remove`, `masks.removeVertex`, `masks.roundCorners`, `masks.select`, `masks.set`, `masks.toggleVertexSmooth`, `masks.translate` |
| Edit | mixer | `mixer.addInsert`, `mixer.addSend`, `mixer.addSubmix`, `mixer.clearLane`, `mixer.deleteKeyframe`, `mixer.deleteSubmix`, `mixer.moveKeyframe`, `mixer.removeInsert`, `mixer.removeSend`, `mixer.setInsert`, `mixer.setKeyframe`, `mixer.setSend`, `mixer.setStrip`, `mixer.setValue`, `mixer.writeAutomation` |
| Edit | multicam | `multicam.cut`, `multicam.cutToCamera`, `multicam.editCameras`, `multicam.switchAngle` |
| Edit | playhead | `playhead.end`, `playhead.nextEdit`, `playhead.prevEdit`, `playhead.selectedClipEnd`, `playhead.selectedClipStart`, `playhead.set`, `playhead.start`, `playhead.step`, `playhead.stepBack`, `playhead.stepBack5`, `playhead.stepForward`, `playhead.stepForward5` |
| Edit | project | `project.moveToBin`, `project.select`, `project.setMarks`, `project.setNotes` |
| Edit | script | `script.addMark`, `script.addSlate`, `script.addTake`, `script.create`, `script.deleteLine`, `script.deleteMark`, `script.deleteSlate`, `script.deleteTake`, `script.editLine`, `script.importText`, `script.insertLine`, `script.mergeWithPrevious`, `script.moveMark`, `script.moveTake`, `script.moveThumbnail`, `script.pasteSection`, `script.pasteText`, `script.rebindTake`, `script.setCoverage`, `script.setLabel`, `script.setMarkTime`, `script.setTakeStyle`, `script.setThumbnailTime`, `script.shiftSlate`, `script.splitLine` |
| Edit | sequence | `sequence.addEdit`, `sequence.addEditAllTracks`, `sequence.addTracks`, `sequence.applyAudioTransition`, `sequence.applyDefaultTransitionsToSelection`, `sequence.applyVideoTransition`, `sequence.colorSettings`, `sequence.deleteTrack`, `sequence.deleteTracks`, `sequence.extract`, `sequence.lift`, `sequence.linkedSelection`, `sequence.makeSubsequence`, `sequence.matchFrame`, `sequence.moveTab`, `sequence.nestSequences`, `sequence.open`, `sequence.removeTransition`, `sequence.revealInProject`, `sequence.revealNested`, `sequence.reverseMatchFrame`, `sequence.setTransition`, `sequence.setWorkArea`, `sequence.setWorkAreaIn`, `sequence.setWorkAreaOut`, `sequence.settings`, `sequence.simplify`, `sequence.snap`, `sequence.workAreaBar` |
| Edit | source | `source.insert`, `source.open`, `source.overwrite`, `source.setPlayhead` |
| Edit | timeline | `timeline.delete`, `timeline.move`, `timeline.moveAudioTargetsDown`, `timeline.moveAudioTargetsUp`, `timeline.moveVideoTargetsDown`, `timeline.moveVideoTargetsUp`, `timeline.nudgeDown`, `timeline.nudgeLeft`, `timeline.nudgeLeft5`, `timeline.nudgeRight`, `timeline.nudgeRight5`, `timeline.nudgeUp`, `timeline.place`, `timeline.rateStretch`, `timeline.razor`, `timeline.roll`, `timeline.select`, `timeline.selectClipAtPlayhead`, `timeline.selectGap`, `timeline.selectNextClip`, `timeline.selectPrevClip`, `timeline.setTargeting`, `timeline.setTrack`, `timeline.slide`, `timeline.slideLeft`, `timeline.slideLeft5`, `timeline.slideRight`, `timeline.slideRight5`, `timeline.slip`, `timeline.slipLeft`, `timeline.slipLeft5`, `timeline.slipRight`, `timeline.slipRight5`, `timeline.toggleAllAudioTargets`, `timeline.toggleAllSourceAudio`, `timeline.toggleAllSourceVideo`, `timeline.toggleAllVideoTargets`, `timeline.toggleMuteTargetedAudio`, `timeline.toggleOutputTargetedVideo`, `timeline.toggleSoloTargetedAudio`, `timeline.trim` |
| Edit | transcript | `transcript.createCaptions`, `transcript.delete`, `transcript.removeFillers`, `transcript.removePauses`, `transcript.renameSpeaker`, `transcript.select`, `transcript.set` |
| Edit | trim | `trim.applyDefaultTransition`, `trim.backward`, `trim.backwardMany`, `trim.clear`, `trim.edit`, `trim.extendNextEdit`, `trim.extendPreviousEdit`, `trim.extendToPlayhead`, `trim.forward`, `trim.forwardMany`, `trim.next`, `trim.nudge`, `trim.previous`, `trim.rippleNext`, `trim.ripplePrevious`, `trim.selectEditPoint`, `trim.selectNearest`, `trim.toggleType` |
