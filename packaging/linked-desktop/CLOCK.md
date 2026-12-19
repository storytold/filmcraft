# FilmCraft and EffectCraft during a render pause

16 December 2026 UTC, spanning local midnight in Berlin. Windows, Vulkan, RTX 5090, 32 logical processors, development profiles. See [linked playback](PLAYBACK.md) for the separate EC composition overlay checks.

## Findings

FilmCraft's worker submitted all 59 follow-up images in each original trial. The application still skipped positions between monitor refreshes. The new path checks whether the audio device advanced two video intervals. Only a finished intervening image with the current sequence, revision, document epoch and worker window qualifies. Its deadline may have passed by at most one third of a frame, capped at 10 ms. The transport still uses absolute audio time for subsequent decisions, stop and loop boundaries. This only applies to regular forward 1× playback. It does not delay a recording or wait for a missing image.

| FilmCraft workload | Main | Prior draft | With clock change |
| --- | ---: | ---: | ---: |
| Opaque cut | 119/120 | 230/240 | 119/120 |
| Five visible tracks | 119/120 | 227/240 | 120/120 |
| Ten visible tracks | 234/240 | 178/180 | 119/120 |

The six clock runs presented 358 of 360 positions, with two missed refreshes, no missing exact pictures at refresh and no reported audio underruns. The clock kept an intervening prediction ten times across eleven observed two-frame advances. The largest observed overrun past the intervening frame's end was 7.458 ms. The displayed picture can therefore be one interval behind the raw device position at a refresh. This is a deadline tolerance, not a physical A/V latency measurement. The timing rule never fired in the two five-track runs. Trial order, startup, OS scheduling and audio callback phase can affect these short clips. The results cannot assign the entire difference to the change.

The draft recorded zero additional compositor upload, readback and decoder readback bytes from the seek-zero sample through stop in every FilmCraft playback trial. Main reported about 0.90 to 1.84 GB of compositor uploads per trial. These counters do not measure physical PCIe traffic.

## Procedure

Use independent fresh app profiles for each row. Check project and executable hashes, set Full and seek to 4, 45, 12, 45 and 0. Play a 1920 × 1080 sequence at 30 fps. Sample the app about every 400 ms. FilmCraft runs through the natural stop. EffectCraft loops during seven samples before stopping. Its disk cache is disabled, GPU preview requested, and it has five seconds before the seek series in each run. FilmCraft receives WGPU_BACKEND=vulkan, FILMCRAFT_MF_VULKAN=1 and FILMCRAFT_MF_DEFER_NV12=1 in both builds. A build may lack an implementation for a requested option. The draft uses the combined desktop with no linked composition in these tables.

Synthetic projects use the same two-second duration and five or ten visible layers or tracks. Both have an opaque base and smaller translucent rotating cards. FilmCraft uses separate H.264 clips with grading. EffectCraft uses solids with gradient and brightness operations. The cut switches between two opaque clips at frame 30 on a ten-track timeline with only one visible source at a time. No audio fixture was used to verify perceptual sync. FilmCraft's output device provides its playback clock.

Main is the unchanged upstream snapshot for each app. Prior denotes the draft before FilmCraft's clock change or the EffectCraft display probe build. The first series alternates main and prior. The follow-up alternates the indicated binaries, adds per-process CPU timing and retries export. The final prior export checks the previous combined build against the current one. Rows are in UTC order and include the playback portion of both interrupted export trials.

System CPU is the mean busy percentage of the whole computer while playing. App CPU is process kernel plus user seconds divided by elapsed seconds from requesting play through the last playback sample. A value of 1.0 corresponds to one continuously busy logical processor. The first series has no process-level CPU measurements. GPU engine counters covered each playback window with a maximum sample gap of 233.0 ms. No Cargo or rustc process was observed during playback. Render ms sums observed Blender, 3ds Max, Premiere and monitored Adobe renderer GPU engine time over intersecting intervals. Other desktop activity remained possible.

UI FPS is the median of UI samples while playing. It does not establish physical display rate. Missing fields are unavailable. The older main meter can omit trailing intervals. In these runs each FilmCraft row accounted for 60 positions.

## FilmCraft Program monitor

Submitted and used refer to the worker. Steps and kept are the new two-frame audio step and retained prediction counters. Late ms is maximum accepted boundary overrun. Upload B is the compositor delta after the seek to zero.

| UTC | Scene | Build | Shown | Dropped | No refresh | No exact | Submitted | Used | Steps | Kept | Late ms | Upload B | UI FPS | App CPU | System CPU % | Render ms |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 225906 | cut | main | 60 | 0 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | 1744934400 | 32.4 | n/a | 15.1 | 0 |
| 225914 | cut | prior | 59 | 1 | 1 | 0 | 59 | 58 | n/a | n/a | n/a | 0 | 32.5 | n/a | 9.9 | 0 |
| 225922 | cut | prior | 56 | 4 | 4 | 0 | 59 | 55 | n/a | n/a | n/a | 0 | 32.4 | n/a | 12.6 | 0 |
| 225931 | cut | main | 59 | 1 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | 1716940800 | 32.4 | n/a | 14.9 | 0 |
| 225939 | 10 | prior | 59 | 1 | 1 | 0 | 59 | 58 | n/a | n/a | n/a | 0 | 32.3 | n/a | 12.4 | 0 |
| 225947 | 10 | main | 58 | 2 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | 1772928000 | 32.4 | n/a | 13.9 | 0 |
| 225956 | 10 | main | 57 | 3 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | 1741824000 | 32.3 | n/a | 10.8 | 0 |
| 230004 | 10 | prior | 59 | 1 | 1 | 0 | 59 | 58 | n/a | n/a | n/a | 0 | 32.6 | n/a | 11.9 | 0 |
| 230012 | 5 | main | 59 | 1 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | 902016000 | 32.4 | n/a | 10.0 | 0 |
| 230021 | 5 | prior | 56 | 4 | 4 | 0 | 59 | 55 | n/a | n/a | n/a | 0 | 32.5 | n/a | 12.4 | 0 |
| 230029 | 5 | prior | 56 | 4 | 4 | 0 | 59 | 55 | n/a | n/a | n/a | 0 | 32.5 | n/a | 12.0 | 0 |
| 230037 | 5 | main | 60 | 0 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | 917568000 | 32.6 | n/a | 12.9 | 0 |
| 230506 | cut | prior | 59 | 1 | 1 | 0 | 59 | 58 | n/a | n/a | n/a | 0 | 32.4 | 0.56 | 14.8 | 0 |
| 230515 | cut | clock | 59 | 1 | 1 | 0 | 59 | 58 | 1 | 1 | 7.458 | 0 | 32.3 | 0.49 | 20.7 | 0 |
| 230524 | cut | clock | 60 | 0 | 0 | 0 | 59 | 59 | 0 | 0 | 0.0 | 0 | 32.3 | 0.49 | 18.6 | 0 |
| 230532 | cut | prior | 56 | 4 | 4 | 0 | 59 | 55 | n/a | n/a | n/a | 0 | 32.3 | 0.53 | 21.6 | 0 |
| 230540 | 5 | clock | 60 | 0 | 0 | 0 | 59 | 59 | 0 | 0 | 0.0 | 0 | 32.6 | 0.83 | 15.5 | 0 |
| 230549 | 5 | prior | 59 | 1 | 1 | 0 | 59 | 58 | n/a | n/a | n/a | 0 | 32.3 | 0.83 | 17.0 | 0 |
| 230557 | 5 | prior | 56 | 4 | 4 | 0 | 59 | 55 | n/a | n/a | n/a | 0 | 32.3 | 0.89 | 19.2 | 0 |
| 230606 | 5 | clock | 60 | 0 | 0 | 0 | 59 | 59 | 0 | 0 | 0.0 | 0 | 32.2 | 0.82 | 18.0 | 0 |
| 230614 | 10 | main | 60 | 0 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | 1835136000 | 32.3 | 0.79 | 16.6 | 0 |
| 230623 | 10 | clock | 59 | 1 | 1 | 0 | 59 | 58 | 5 | 4 | 0.792 | 0 | 32.5 | 1.02 | 16.5 | 0 |
| 230634 | 10 | clock | 60 | 0 | 0 | 0 | 59 | 59 | 5 | 5 | 7.458 | 0 | 31.9 | 0.9 | 12.0 | 0 |
| 230645 | 10 | main | 59 | 1 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | 1804032000 | 32.4 | 0.65 | 11.5 | 0 |
| 230905 | 10 | prior | 60 | 0 | 0 | 0 | 59 | 59 | n/a | n/a | n/a | 0 | 32.6 | 1.12 | 20.1 | 0 |

## EffectCraft viewer

Median process CPU on five layers was 13.54 on main and 1.16 on the draft. Ten layers used 13.5 and 0.86 respectively. Each figure covers two process measurements. The app builds differ in several ways. These observations cannot isolate one optimization.

Peak counts concurrent GPU render jobs. Native counts additional native frames from seek zero through stop, including loop activity. Read total includes open, setup and calibration. Read and upload deltas cover seek zero through stop. They refer to the renderer counters, excluding other paths such as UI uploads. Main lacks the corresponding instrumentation. A native frame count cannot prove an exact presentation for every timeline position.

| UTC | Layers | Build | UI FPS | Peak | Native | Read total B | Read delta B | Upload delta B | Failed GPU passes | App CPU | System CPU % | Render ms |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 230045 | 5 | prior | 32.3 | 2 | 85 | 244684800 | 0 | 0 | 0 | n/a | 14.7 | 0 |
| 230102 | 5 | main | 32.3 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | 51.3 | 0 |
| 230118 | 5 | main | 32.0 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | 52.9 | 0 |
| 230133 | 5 | prior | 32.2 | 2 | 85 | 244684800 | 0 | 0 | 0 | n/a | 13.2 | 0 |
| 230149 | 10 | main | 32.2 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | 50.1 | 0 |
| 230205 | 10 | prior | 32.1 | 2 | 85 | 427161600 | 0 | 0 | 0 | n/a | 14.8 | 0 |
| 230222 | 10 | prior | 32.1 | 2 | 86 | 427161600 | 0 | 0 | 0 | n/a | 15.6 | 0 |
| 230238 | 10 | main | 32.3 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | 51.0 | 0 |
| 230653 | 5 | main | 32.2 | n/a | n/a | n/a | n/a | n/a | n/a | 13.61 | 52.1 | 0 |
| 230709 | 5 | prior | 32.3 | 2 | 84 | 252979200 | 0 | 0 | 0 | 1.06 | 17.7 | 0 |
| 230725 | 5 | prior | 32.2 | 2 | 83 | 252979200 | 0 | 0 | 0 | 1.25 | 16.3 | 0 |
| 230741 | 5 | main | 32.2 | n/a | n/a | n/a | n/a | n/a | n/a | 13.47 | 53.7 | 0 |
| 230757 | 10 | prior | 32.2 | 2 | 85 | 410572800 | 0 | 0 | 0 | 0.94 | 18.5 | 0 |
| 230813 | 10 | main | 32.1 | n/a | n/a | n/a | n/a | n/a | n/a | 13.49 | 51.4 | 0 |
| 230829 | 10 | main | 32.3 | n/a | n/a | n/a | n/a | n/a | n/a | 13.51 | 52.0 | 0 |
| 230846 | 10 | prior | 32.1 | 2 | 85 | 418867200 | 0 | 0 | 0 | 0.78 | 14.1 | 0 |

## FilmCraft export, ten visible tracks

Use automatic GPU composition with H.264 hardware encoding off. Verify stream dimensions and frame count with ffprobe. The software encoder requires final host images. Both main processes exited with code 101 after the export request. Neither produced a usable job result or a captured panic location. No main speed ratio is available.

| UTC | Build | Frames | Wall seconds or exit code | Combined draws |
| --- | --- | ---: | ---: | ---: |
| 230614 | main | incomplete | 101 | n/a |
| 230623 | clock | 60 | 1.73 | 60 |
| 230634 | clock | 60 | 1.647 | 60 |
| 230645 | main | incomplete | 101 | n/a |
| 230905 | prior | 60 | 1.724 | 60 |

The two clock files and the previous combined build's file were byte-identical (SHA-256 360fd95df175c049dd257eeaf1285853aea8f50744423a484eb00684b45bb3c5). The earlier 18:25:12 UTC standalone build d47aa9b46 produced a different file (81f5a18e8e0c9bb1052b81cc9846745bea7eaa77637d1935ff0397c4d940db13). A decoded FFmpeg PSNR comparison across all 60 frames against 23:06:23 UTC gave 47.723 dB overall and 45.935 dB minimum. The difference predates the clock patch. Its cause is unresolved. The older binary is not a pixel-exact reference for the combined build.

## Linked desktop recheck

The clock executable also repeated the [mixed overlay workflow](PLAYBACK.md) with full-size playback and two slots. The first run validated edit, undo and invalid project rejection. The second exported twice after playback. Both active windows and both export windows had continuous load samples with zero observed renderer engine time.

| UTC | Mode | Shown | No refresh | No exact | Buffered | Presented | Peak | Retries | Reply p95 ms | Paint gap max ms | Audio underruns |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 230916 | finalbuffer | 60 | 0 | 0 | 59 | 59 | 2 | 0 | 9.567 | 66.422 | 0 |
| 230925 | finalexport | 59 | 1 | 0 | 59 | 58 | 2 | 0 | 13.495 | 105.572 | 0 |

Both exports received 60 device inputs and matched the linked reference SHA-256 84c147812bbdb234ef3e958f13c08e3a24b9e0a1dc76689f9d9ec9715f32186a. Job times were 0.511 and 0.474 s. Preview resumed, and the invalid export left no nonempty output. The single missed position in the second playback occurred between refreshes.

## Provenance

| Build | Source | Executable SHA-256 |
| --- | --- | --- |
| FilmCraft main | b9ad778140a32770e3d019818dcc966712038b36 | a26ac761ebb8f41b6188094cbfbc759d3cb2bb4cb1a1173f2b7954f9236d7e27 |
| FilmCraft prior | fc88e0f84 with the changes in 329803684 before extracting finish_at_stop | a2286a3e88e3050bad6401b9184b36ba6cbdd2d3c36736aa81a8c26576bb3126 |
| FilmCraft clock | 329803684 with this clock change, including the extracted helper | dafbef513ed7247aded843fe2bead76e3bc2b9537bd0595e7105975872958250 |
| EffectCraft main | 34159e56ed2f435fe9b3035ac57b83f8e0da194f | d29415af2ab0a96a79ec9368f5c64c9428c1a83ff1433635dfd669904e7297bd |
| EffectCraft prior | 12d792dbc including adaptive display probes, built from 5280e476a plus changes | f97996d657e5bffcf5b1f2e506e7cd175cf54c0b2e274aaf2aeebcca11d4da61 |

| Project | SHA-256 |
| --- | --- |
| FilmCraft cut | c9c67a9847b7c90137ff92b09af86cff9e5f7a4d44394499b9da41f339e2974d |
| FilmCraft five | e48790f40b82b47dfd44602f5f3f8fb110dbf85cde51b327de7dbd56f83f88df |
| FilmCraft ten | 1f8a7eb2c0ba0780bb13706accb93647f81d9de35646d4b35e2c6325d94688cd |
| EffectCraft five | cc682e36d5fb9fcb65dd88783fc3638ea63cb45d08eb200e7f2ff4bae3570f24 |
| EffectCraft ten | 2b8a95e54eccb3ec5634f9249e322ec715d77e355c250e56bf96c7c8ea1c31bc |

Scoped tests passed for 48 UI and 13 platform cases. Strict Clippy passed for FilmCraft, UI and platform with all targets and no dependencies. The combined package built offline with its lockfile. Local checks used the sibling craft-gpu-link override. Full workspace CI is outstanding. No claims for other GPUs or release builds.
