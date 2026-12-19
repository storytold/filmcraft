# Stitching Insta360's two fisheyes into one sphere

> **Status:** seam rewrite targeting the camera's own stitch quality — see "Where FilmCraft stands" and the acceptance rule at the end.

Insta360's dual-lens cameras record two back-to-back fisheye circles and stitch them into an
equirectangular frame with their own software. FilmCraft's promise is that opening an `.insv`
shows what the camera's stitcher would, without requiring that software in the workflow: the seam
must not double, brighten or wander between frames. That makes the camera's own output the
reference for "right", and this page records what it takes to match it.

## Reference behaviour, from the files and from the camera's own stitcher

The factory calibration in the trailer (`OffsetV3`, per lens: `xi`, intrinsics, Brown distortion,
pose) is exact, so both circles can be projected onto one sphere without guessing ([`filmcraft_insta360`]
parses it; [`crates/codecs/src/stitch.rs`] bakes the maps). Beyond the geometry, the reference
stitcher was observed in four tiers, from an analysis of its publicly downloadable Linux SDK
(`MediaSDKTest` + `libMediaSDK.so`, version 3.2.0) run over our own footage:

| Tier | What the output shows | Evidence |
|---|---|---|
| **static maps** | the calibration projection with a fixed crossfade band per seam | `template` renders |
| **gyro belt alignment** ("dynamic stitch", the camera's default: FlowState on) | each seam's overlap is unrolled into a small belt; the belt halves are aligned with the rotation implied by the file's own 1 kHz inertial samples (a stabilised quaternion, pre-buffered ~0.2–0.4 s ahead of the first frame) before the same band blend runs | `dynamicstitch` renders; stream layout in the trailer analysis (motion samples: `u64 µs` + 6 × `u16` offset-binary, accelerometer ×3 then gyroscope ×3, full scales from the manifest's chip entry) |
| **belt optical flow** ("precise stitching") | per seam belt block-matching instead of / on top of the gyro term, seeded from the previous frame's result, with low-texture rows falling back to the prior flow and magnitudes clamped | renders differ from tier 2 at the band; analysis strings/logs recovered during the RE |
| **learned models** | a bundled neural pair (video/photo variants) further refines the band | differs from tier 2 only when the AES-bundled models are present |

FilmCraft deliberately does **not** re-read the SDK's source: it is proprietary, and the tiers
above are the behaviour a viewer can see in the SDK's renders of our own clips. Where FilmCraft's
result can be shown worse than the render (doubling at the band, per-frame seam wobble, luma step),
that is a bug; where it differs without an observable artefact, it is not yet a defect to chase.

## Where FilmCraft stands

- Tier 1 (**static maps**): MEI projection, feather band across the geometry the calibration
  overlaps, nadir taper, per-block brightness ratios (the gain-map trick) — met on videos by the
  baseline numbers below, with caveats the stills table exposes: at photo resolution the same bake
  shows seam doubling on some files and a global offset on others — see "Stills: the static tier".
- Tier 2 (**gyro belt alignment**) is the current work: the motion streams are read by the Insta360 reader
  on the craft-libs branch `feat/media-insta360` (pushed to a fork; its pull request waits on the
  placement decision in storytold/craft-libs#6890, since storytold/craft-libs#8611 already holds a
  live claim on the same scope). Until that lands, this repository's own vendored trailer reader
  carries the same records: `filmcraft_insta360::Meta::samples` hands over what a file's trailer holds,
  and `Sample::accel_g`/`Sample::gyro_dps` turn counts into g and degrees a second at whatever full
  scales the caller was given — this reader does not read the manifest, so the chip entry's numbers are
  a caller's to supply (`ACCEL_FULL_SCALE_G`, `GYRO_FULL_SCALE_DPS` name the ones on our footage).
  A from-scratch rewrite replaces the seam-selection machinery (the
  optical-flow / graph-cut band logic of early rounds) with belt warping from the gyro poses, because
  the graph-cut seam does not reach the reference's steadiness on moving-head shots.
- Tier 3 (**belt optical flow**) stays opt-in after that, behind a stitch-quality command, and only
  if parity numbers defend it.
- Tier 4 (learned models) is out of scope, and the parity table will keep saying so.

## The measurement call (clean-room)

The standard treats numbers measured from another product's *output*, or parameters fitted to them,
as needing their own decision before work uses them (clean-room standard §3). This work is that
decision, recorded here by the operator: **renders out of the camera maker's own SDK, made of
FilmCraft's own footage, may be used as measurement goldens.** The renders are never committed —
they live beside the corpus files under `~/Videos` and the reverse-engineering workspace, as the
corpus rule has them; nothing of the SDK goes into the repository's links, fixtures or git history;
constants used by the FilmCraft implementation are fitted to those measurements or shown by the
files themselves, and the fitting is reproducible from the commands below.

## Goldens on this machine, and how to make more

Camera: Insta360 X4, firmware `v1.9.21_build5`. Sources (sha256, first 12):

| take | `.insv` | `.lrv` | already rendered |
|---|---|---|---|
| 2026‑11‑30 23:43:42 `_062` | `f8b61d91aa8f…` | `bff62929f0ee…` | inertial extract |
| 2026‑12‑06 01:20:51 `_063` | `5692784d3d81…` | `e36fd92f6ef2…` | inertial extract |
| 2026‑12‑10 23:37:26 `_064` | `e6b1566e8c24…` | `be7d6780ed5e…` | full video render, SDK default stitch |
| 2026‑12‑10 23:37:47 `_065` | `9e576f211206…` | `8584b05ba61d…` | inertial extract |
| 2026‑12‑10 23:42:02 `_070` | `1267fdc4d7d1…` | `15e85bf15c4c…` | inertial extract |
| 2026‑12‑10 photos `_066–_072` | (six `.insp`, 11–12 MB) | — | all four tiers per photo (`out/modes_models/`) |

SDK artifacts: `libMediaSDK.so` `5a76cf19e955…`, `MediaSDKTest` `08b5a280ec65…` (full hashes and
dependency inventory live with the RE workspace: `insta360-rea`, `rea/FINDINGS.md` +
`rea/mediaSDK_deps.json`).

Make a frame-sequence golden of a take (CPU path, so renders are deterministic across machines):

```sh
MediaSDKTest \
    -inputs  VID_20261210_233726_00_064.insv \
    -output  ref_064.mp4 \
    -stitch_type dynamicstitch -enable_flowstate \
    -image_processing_accel cpu -disable_cuda \
    -output_size 3840x1920 \
    -image_sequence_dir ref_064 -image_type png \
    -export_frame_index 20-50-3
```

and a band-exercise golden of the same take by driving the SDK with a synthetic source: a
low-texture frame followed by a sharp pan with a near object crossing the overlap (the case the
current seam is worst at). `-export_frame_index`'s `start-end-step` semantics are "derived" per the
RE notes, so first frames of a sequence must be confirmed by index before being trusted.

## Stills: the geometry tiers, measured 2026-12-14

Six `.insp` photos, each with the reference stitcher run over it three ways on this machine (CPU,
`-output_size 1920x960`): `-stitch_type template`, `-stitch_type dynamicstitch` (its motion term on,
as shipped), and `-stitch_type dynamicstitch -disable_flowstate`. `insv_parity` takes a `.insp` and
one rendered image and scores both circle assignments:

| photo | ours vs motion-off render: band / off-band / doubling | ours vs motion-on render: band / off-band | the maker's two renders differ by | explained as a rotation |
|---|---|---|---|---|
| `_066` | 0.087 / 0.114 / 0.76 | 0.087 / 0.118 | 0.078 | to 0.008 at pitch −1.2° |
| `_067` | 0.098 / 0.098 / 1.00 | 0.110 / 0.102 | 0.075 | to 0.008 |
| `_068` | 0.195 / 0.108 / 1.82 | 0.214 / 0.110 | 0.059 | 1.8° |
| `_069` | 0.185 / 0.108 / 1.72 | 0.265 / 0.119 | 0.088 | 1.2° |
| `_071` | 0.241 / 0.120 / 2.01 | **0.418 / 0.411** | **0.441** | to 0.082 at **91.3°** |
| `_072` | 0.206 / 0.109 / 1.88 | **0.403 / 0.383** | **0.394** | to 0.030 at **−91.0°** |

Four things fall out, and each changes what the rewrite has to do:

1. **The reference levels stills to gravity; we do not, and that is a whole-frame error, not a seam
   error.** Comparing the maker's own two renders of the same photo isolates its motion term with no
   FilmCraft code in the middle: for the two photos whose camera was upright it is a fraction of a
   degree, for `_071` and `_072` it is a 91° rotation (their inertial pre-rolls put gravity on a body
   axis 91° off the standing direction the calibration implies). Our bake matches the *motion-off*
   render, so the entire 0.4 off-band disagreement on those two files is that rotation. Photos are
   the simplest possible test of the attitude layer: one rotation, no belt, no time.
2. **Our fixed crossfade doubles at the seam at full resolution.** Against the motion-off render — same
   geometry, same attitude, no time axis — four of six photos show band error ≈ 2× off-band error, while
   video frames at 1920 wide show 1.4–1.5×. This is the seam defect the rewrite exists for, measurable
   on single frames, with nothing else in the number.
3. **Circle order for photos was a red herring.** Under the motion-off reference, every photo takes the
   same assignment and the 180° alternative the earlier sweep liked is that same panorama turned half
   around: order and attitude are one choice of what sits at longitude zero, and the motion-off renders
   settle it — the assignment our bake already uses is the one that agrees.
4. **Off-band agreement has a floor around 0.10–0.12 at picture scale that is not geometry**: the
   maker's two renders of the *same* photo differ by 0.06–0.09 there, and rotation alone explains most
   of that difference. Demanding better than that off-band at stills scale would be chasing the maker's
   own encoder. The seam metrics (item 2) and the video-tier numbers below are what to drive down.

### What the maker's own two renders say the motion term is

Same still, `-disable_flowstate` against the plain default run, at matched 1920×960 luma,
and a search for the rigid turn that best explains one from the other:

| still | RMSE as rendered | after the best turn | the turn |
| --- | --- | --- | --- |
| `_066` | 0.078 | 0.0076 | 1.9° about ≈(+X, small) |
| `_067` | 0.068 | 0.0006 | 1.6° |
| `_068` | 0.059 | 0.0058 | 1.6° |
| `_069` | 0.048 | 0.0032 | 1.2° |
| `_071` | 0.441 | 0.0817 | 90.1° about ≈(0.016, −0.016, −1.0) |
| `_072` | 0.394 | 0.0300 | 90.0° about ≈(0.005, −0.005, −1.0) |

Both renders come from one camera at one instant, so everything the pipeline other than the
motion term does is *shared*, and what is left is a plain rotation. Four stills answer a
degree or two (the head stood as the calibration says, ± its own mount tolerance). Two answer
**90°**. The stills' motion term is therefore a rigid *attitude* rotation — gravity levelling,
which the maker's pipeline applies to stills and our bake does not — and the residual after the
fit (≤0.08) is the maker's own belt and encoder difference, not ours.

The camera's own accelerometer says exactly the same story: the mean reading of a standing
camera is −1 g along `axis0`, and of `_071` and `_072` it is −1 g and +1 g along `axis1` — a
body axis 91.3° and −91.0° off the standing direction, matching the two fits above to
0.3°, on files whose camera was standing sideways. So the two questions the module used to
leave open collapse into one that is answered by reading the file:

* **Which sensor axis is which camera axis** is a device fact stated by
  `gyro::AxisMap`: for these parts the file's first axis, negated, is the camera's up. The
  remaining sign choice — which camera direction the *third* axis is — is exactly what the
  two tipped stills discriminate, and `insv_parity`'s photo sweep is how it is read for a
  device nobody has levelled yet.
* **What longitude the levelled frame keeps** is `gyro::levelled`'s `front` argument. The
  maker's answer is where its two lenses' coverage meets, which is a *measured* consequence
  of the axis map rather than a guess.

Implementation: `filmcraft-codecs::gyro` now owns `levelled`, `AxisMap` and an `arc`
(shortest-turn) helper; `Stitch::bake_turned` takes the attitude, and `insv_parity --photo`
bakes with it (`settled_attitude` states when a file's own stream says nothing and we keep the
calibration's frame). `craft_media::insta360` gains `Photo::motion` for the same records.
Everything a still needs to stand level is in the file; the tier that is genuinely still
missing is a *take*'s changing attitude, which § A take's attitude, per frame now does per frame,
with the timebase anchor still to be confirmed there.

### All 24 mountings, measured on all six stills

`insv_parity --axes N` bakes with `gyro::AxisMap::ALL[N]` — every right-handed signed permutation of
the sensor frame — so the mounting is read off the renders instead of guessed. Each cell is the
better of the two strip/lens assignments (`band / off-band` RMSE as a full-scale fraction), at
1920×960, one run per (file, reference, map): 312 runs. `0` is the identity map; `AxisMap::default()`
is map 6.

Against the maker's **levelled** renders (its default mode):

| map | mounting (`right,up,front` = the file's three axes in camera terms) | `_066` | `_067` | `_068` | `_069` | `_071` | `_072` |
|---|---|---|---|---|---|---|---|
| axes | `mount` | 066 | 067 | 068 | 069 | 071 | 072 |
| 0 | `right,-up,front` | 0.288/0.349 | 0.464/0.368 | 0.302/0.244 | 0.219/0.224 | 0.305/0.443 | 0.420/0.358 |
| 1 | `right,up,-front` | 0.296/0.347 | 0.411/0.357 | 0.290/0.247 | 0.266/0.223 | 0.457/0.396 | 0.294/0.423 |
| 2 | `-right,-up,-front` | 0.380/0.351 | 0.353/0.361 | 0.317/0.248 | 0.362/0.220 | 0.407/0.456 | 0.422/0.356 |
| 3 | `-right,up,front` | 0.379/0.354 | 0.456/0.377 | 0.314/0.250 | 0.386/0.212 | 0.379/0.377 | 0.298/0.426 |
| 4 | `-up,front,right` | 0.362/0.368 | 0.363/0.363 | 0.258/0.218 | 0.321/0.234 | 0.229/0.178 | 0.170/0.180 |
| 5 | `-up,-front,-right` | 0.359/0.373 | 0.367/0.382 | 0.259/0.219 | 0.339/0.230 | 0.382/0.164 | 0.282/0.138 |
| 6 | `up,front,-right` | 0.091/0.126 | 0.177/0.141 | 0.228/0.110 | 0.270/0.133 | 0.201/0.170 | 0.274/0.128 |
| 7 | `up,-front,right` | 0.096/0.115 | 0.154/0.138 | 0.243/0.113 | 0.278/0.121 | 0.184/0.179 | 0.269/0.179 |
| 8 | `front,right,-up` | 0.508/0.376 | 0.476/0.383 | 0.337/0.376 | 0.262/0.380 | 0.423/0.411 | 0.343/0.384 |
| 9 | `front,-right,up` | 0.506/0.404 | 0.474/0.364 | 0.365/0.372 | 0.453/0.313 | 0.406/0.431 | 0.349/0.406 |
| 10 | `-front,right,up` | 0.431/0.381 | 0.531/0.383 | 0.374/0.377 | 0.379/0.378 | 0.412/0.399 | 0.374/0.393 |
| 11 | `-front,-right,-up` | 0.410/0.406 | 0.469/0.365 | 0.360/0.370 | 0.461/0.298 | 0.351/0.428 | 0.339/0.412 |
| 12 | `up,-right,-front` | 0.102/0.122 | 0.174/0.142 | 0.234/0.110 | 0.274/0.135 | 0.383/0.430 | 0.353/0.408 |
| 13 | `up,right,front` | 0.095/0.117 | 0.149/0.125 | 0.234/0.117 | 0.274/0.109 | 0.361/0.396 | 0.368/0.391 |
| 14 | `-up,-right,front` | 0.356/0.368 | 0.366/0.371 | 0.253/0.216 | 0.319/0.231 | 0.351/0.424 | 0.354/0.411 |
| 15 | `-up,right,-front` | 0.360/0.372 | 0.362/0.372 | 0.251/0.222 | 0.339/0.231 | 0.433/0.414 | 0.369/0.387 |
| 16 | `-right,-front,up` | 0.380/0.352 | 0.459/0.365 | 0.320/0.252 | 0.381/0.215 | 0.187/0.159 | 0.371/0.175 |
| 17 | `-right,front,-up` | 0.381/0.353 | 0.350/0.367 | 0.318/0.246 | 0.372/0.218 | 0.322/0.150 | 0.182/0.175 |
| 18 | `right,-front,-up` | 0.296/0.351 | 0.459/0.370 | 0.284/0.247 | 0.217/0.225 | 0.342/0.182 | 0.178/0.174 |
| 19 | `right,front,up` | 0.297/0.345 | 0.411/0.351 | 0.286/0.243 | 0.258/0.223 | 0.179/0.188 | 0.242/0.175 |
| 20 | `-front,up,-right` | 0.449/0.359 | 0.594/0.309 | 0.367/0.359 | 0.379/0.358 | 0.421/0.381 | 0.309/0.427 |
| 21 | `-front,-up,right` | 0.457/0.379 | 0.448/0.389 | 0.372/0.370 | 0.368/0.328 | 0.327/0.446 | 0.422/0.361 |
| 22 | `front,up,right` | 0.478/0.375 | 0.512/0.350 | 0.390/0.371 | 0.365/0.334 | 0.453/0.394 | 0.294/0.422 |
| 23 | `front,-up,-right` | 0.506/0.351 | 0.347/0.321 | 0.392/0.362 | 0.200/0.349 | 0.354/0.452 | 0.400/0.353 |
| none | `no attitude` | 0.087/0.119 | 0.110/0.102 | 0.225/0.111 | 0.264/0.121 | 0.458/0.386 | 0.422/0.357 |

Against its **motion-off** renders (`nflow_*.jpg`, no attitude in them at all):

| map | mounting (`right,up,front` = the file's three axes in camera terms) | `_066` | `_067` | `_068` | `_069` | `_071` | `_072` |
|---|---|---|---|---|---|---|---|
| axes | `mount` | 066 | 067 | 068 | 069 | 071 | 072 |
| 0 | `right,-up,front` | 0.289/0.353 | 0.464/0.367 | 0.288/0.244 | 0.251/0.224 | 0.226/0.212 | 0.211/0.115 |
| 1 | `right,up,-front` | 0.297/0.350 | 0.412/0.357 | 0.287/0.249 | 0.268/0.218 | 0.285/0.140 | 0.213/0.198 |
| 2 | `-right,-up,-front` | 0.381/0.352 | 0.356/0.362 | 0.310/0.251 | 0.318/0.216 | 0.291/0.213 | 0.208/0.110 |
| 3 | `-right,up,front` | 0.381/0.355 | 0.457/0.376 | 0.306/0.252 | 0.337/0.210 | 0.243/0.127 | 0.210/0.195 |
| 4 | `-up,front,right` | 0.355/0.365 | 0.363/0.362 | 0.274/0.219 | 0.299/0.228 | 0.355/0.359 | 0.248/0.339 |
| 5 | `-up,-front,-right` | 0.352/0.371 | 0.367/0.381 | 0.274/0.220 | 0.315/0.226 | 0.349/0.381 | 0.270/0.339 |
| 6 | `up,front,-right` | 0.096/0.119 | 0.168/0.138 | 0.200/0.109 | 0.200/0.122 | 0.334/0.395 | 0.260/0.347 |
| 7 | `up,-front,right` | 0.089/0.112 | 0.164/0.139 | 0.210/0.111 | 0.196/0.109 | 0.341/0.341 | 0.267/0.335 |
| 8 | `front,right,-up` | 0.507/0.377 | 0.480/0.385 | 0.315/0.377 | 0.385/0.378 | 0.263/0.195 | 0.188/0.186 |
| 9 | `front,-right,up` | 0.503/0.403 | 0.477/0.363 | 0.335/0.373 | 0.393/0.307 | 0.224/0.176 | 0.197/0.175 |
| 10 | `-front,right,up` | 0.428/0.382 | 0.531/0.384 | 0.365/0.378 | 0.353/0.374 | 0.224/0.184 | 0.185/0.186 |
| 11 | `-front,-right,-up` | 0.409/0.406 | 0.467/0.365 | 0.339/0.371 | 0.404/0.293 | 0.237/0.169 | 0.196/0.176 |
| 12 | `up,-right,-front` | 0.097/0.115 | 0.166/0.137 | 0.203/0.111 | 0.190/0.119 | 0.283/0.187 | 0.202/0.173 |
| 13 | `up,right,front` | 0.097/0.114 | 0.159/0.131 | 0.199/0.111 | 0.200/0.105 | 0.225/0.192 | 0.186/0.185 |
| 14 | `-up,-right,front` | 0.349/0.366 | 0.366/0.370 | 0.263/0.217 | 0.299/0.228 | 0.228/0.168 | 0.206/0.174 |
| 15 | `-up,right,-front` | 0.353/0.369 | 0.363/0.370 | 0.262/0.225 | 0.307/0.226 | 0.297/0.201 | 0.183/0.184 |
| 16 | `-right,-front,up` | 0.381/0.353 | 0.460/0.364 | 0.312/0.253 | 0.332/0.212 | 0.350/0.363 | 0.300/0.350 |
| 17 | `-right,front,-up` | 0.382/0.354 | 0.354/0.368 | 0.310/0.247 | 0.324/0.213 | 0.371/0.377 | 0.246/0.357 |
| 18 | `right,-front,-up` | 0.297/0.354 | 0.460/0.369 | 0.283/0.248 | 0.243/0.223 | 0.354/0.359 | 0.252/0.324 |
| 19 | `right,front,up` | 0.298/0.348 | 0.413/0.351 | 0.282/0.244 | 0.261/0.219 | 0.332/0.374 | 0.279/0.331 |
| 20 | `-front,up,-right` | 0.448/0.362 | 0.595/0.310 | 0.351/0.361 | 0.343/0.352 | 0.250/0.128 | 0.216/0.196 |
| 21 | `-front,-up,right` | 0.455/0.380 | 0.451/0.391 | 0.349/0.372 | 0.308/0.324 | 0.224/0.208 | 0.209/0.111 |
| 22 | `front,up,right` | 0.474/0.376 | 0.512/0.353 | 0.383/0.373 | 0.308/0.330 | 0.253/0.134 | 0.212/0.199 |
| 23 | `front,-up,-right` | 0.505/0.352 | 0.351/0.321 | 0.377/0.363 | 0.252/0.352 | 0.239/0.208 | 0.209/0.113 |
| none | `no attitude` | 0.087/0.114 | 0.098/0.098 | 0.195/0.108 | 0.185/0.108 | 0.241/0.120 | 0.206/0.109 |

What the two tables say:

* **Only the maps whose first row is `up` leave the standing files looking unmoved, and they are
  pinning the sign, not just the axis.** Maps 6, 7, 12 and 13 (first row `up`) hold `_066`, `_068`
  and `_069` within 0.02 of their no-attitude baselines — off-band 0.109–0.135 against 0.111–0.121
  with the attitude tier switched out — while every map that puts `right` or `front` first takes
  those never-moved files to 0.21–0.40, which is a stand-it-up rotation applied to something already
  standing. Maps 4 and 14–15 (first row `-up`) land in between at 0.22–0.37 and are wrong the other
  way round, so the file's first axis, negated, is the camera's up — as § above reads it from the
  accelerometer alone, now confirmed on the renders.
* **The tipped pair discriminates the rest of the mounting, and it picks map 6.** Maps 12 and 13 keep
  `_066`–`_069` as well as 6 and 7 do, but leave the tipped files at 0.396/0.391 and 0.430/0.408
  off-band against the maker's levelled renders — no better than no attitude at all (0.386/0.357) —
  while maps 6 and 7 pull them to 0.170/0.128 and 0.179/0.179. The mounting for these parts is
  therefore map 6, `up,front,-right`, which is what `AxisMap::default()` states; the 0.34/0.44 the
  first cut of this layer reported for `_071`/`_072` was the guessed third row, not the geometry.
* **No map reaches the ≤0.13 criterion on `_071`.** Anywhere in the 24, its best is 0.150 (maps 3 and
  17, both of which fail the level files as above), and under map 6 it is 0.170, against the 0.0817
  that a *fitted* turn achieves. So the axis rows are not what is missing. Under map 6, `_071`'s
  `top` lies 2.8° off the camera's own `front` (`_072`'s lies 1.3° off it) — the case `gyro::levelled`
  documents as undecidable by
  gravity, where every longitude is level and the `front` anchor decides the answer — and the
  disagreement is not a pure longitude error either: rolling our render against the reference through
  a whole circle only takes its off-band from 0.1842 to 0.1639 (best at 63.8° from where we put it),
  so what is left is a tilt, not a pan. A single accelerometer reading cannot tell a quarter turn
  about `front` from one about `right`; § above puts the measured turn at 91.3° *off the standing
  direction*, which is exactly the ambiguous case.
* **The four level files are not all helped.** `_066`, `_068` and `_069` keep their baseline, but
  `_067` worsens from 0.102 to 0.141 off-band under map 6 (0.110 → 0.177 in-band, doubling 1.08 →
  1.25). Its pre-roll reads (−0.9920, −0.0863, −0.0920) at steadiness 0.876 — 7.2° off the axis the
  other three level files sit 1.3°, 1.5° and 2.9° off — the camera still being set down when the
  shutter fired, so its own pre-roll states a lean that never reached the reference's picture: ours is
  the mean of everything the trailer holds for the file (~2.9 s of readings at 1 kHz), while the maker
  averages a stabiliser's own estimate, which is weighted toward recent *settled* history. This is the
  still gate being cruder than the maker's, not the mounting being wrong — with the tier switched out
  `_067` is the best of the six files.

### Which records to level by, and what a turn costs

`Settled` levelling (`insta360::settled_attitude`, the default) reads **the pose most of a file's
records agree on** — `filmcraft_insta360::dominant`, a per-axis median with the share of records
within 6° of it — rather than their mean. `cargo run --release -p filmcraft-codecs --example
attitude_probe -- [clip…]` prints both for a file, and this is what our own files say:

| file | records | mean | median | agreement | the turn it states |
|---|---|---|---|---|---|
| `_062` | 33520 over 33.5 s | (−0.998, −0.061, −0.032) | (−0.998, −0.061, −0.032) | 0.994 | 4.0° |
| `_064` | 13328 over 13.3 s | (−0.999, −0.004, −0.038) | (−0.999, −0.004, −0.039) | 0.995 | 2.2° |
| `_065` | 16960 over 16.9 s | (−0.999, −0.002, −0.043) | (−0.999, −0.003, −0.043) | 0.982 | 2.5° |
| `_070` | 23568 over 23.5 s | (−0.166, −0.901, −0.402) | (0.007, −1.000, −0.015) | 0.259 | none |
| `_063` | 21600 over 21.6 s | (−0.996, −0.083, 0.012) | (−0.996, −0.085, 0.011) | 0.313 | none |
| `_066` | 2912 over 2.9 s | (−1.000, 0.021, −0.010) | (−1.000, 0.022, −0.010) | 0.989 | 1.4° |
| `_067` | 3152 over 3.1 s | (−0.992, −0.086, −0.092) | (−1.000, 0.004, 0.027) | 0.770 | 1.6° |
| `_068` | 2912 over 2.9 s | (−1.000, −0.008, −0.026) | (−1.000, −0.011, −0.025) | 0.974 | 1.5° |
| `_069` | 2912 over 2.9 s | (−0.999, 0.030, −0.040) | (−0.998, 0.038, −0.042) | 0.926 | 3.2° |
| `_071` | 2880 over 2.9 s | (0.023, −0.999, −0.043) | (0.031, −0.999, −0.043) | 0.991 | the tipped 91°, plus its longitude part |
| `_072` | 2912 over 2.9 s | (0.021, 1.000, −0.008) | (0.018, 1.000, 0.004) | 0.913 | the tipped −91°, plus its longitude part |

Three things that table decides, none of which a mean could:

1. **The two walked takes refuse to state a pose at all.** `_070` and `_063` agree on less than a
   third of their own records, so `Settled` returns `None` and the file is stitched in the frame its
   calibration describes. Grading one of the maker's world-locked renders with a pose invented from
   a carried camera is worse than grading with none: `_070`'s raw per-frame readings swung 0.15–2.66 g
   and produced turns of 108–124°, which took its off-band error from 0.088 to 0.26–0.42 against a
   render with no motion term at all. A moving head needs the *integrated* pose, which is the belt's
   tier's job, not one accelerometer sample at a time.
2. **A pre-roll that spans two setups names the one it was held at longer.** `_067`'s mean sits 6.6°
   off either pose where its median sits on the majority one; scored against the maker's own levelled
   render of the same photo, that is the difference between 0.185 and **0.105** whole-frame error
   (band 0.105, off-band 0.101, doubling 1.03) — the same still under any other reading of its own
   accelerometer. See § All 24 mountings for the sweep this sits inside.
3. **A still taken in the hand and a take on a table say the same thing, because both were held
   still**: agreement 0.97–0.99, and turns of 1.4–4.0° for the upright ones, which is the tilt of
   whatever the camera stood on rather than anything about the file.

What it costs, on the real calibration (`cargo run --release -p filmcraft-codecs --example
attitude_bench`, release build, one desktop CPU, both lens maps per call):

| fisheye circle | output | a bake | the same bake levelled |
|---|---|---|---|
| 960 | 1280×640 | 166 ms | 131 ms |
| 1920 | 2560×1280 | 583 ms | 518 ms |
| 2880 | 3840×1920 | 1342 ms | 1275 ms |

Turning the camera costs a bake nothing: the levelled column is the same operation with one extra
matrix in the ray. What costs is *changing* the turn, because every distinct attitude is a distinct
remap. A take that pans through a quarter of a turn does that 9001 times at a hundredth of a degree
— one remap per frame, at 55 times a 24 fps frame's budget at INSV size, measured end to end at
2.1–4.8 s per stitched frame. So:

* `Settled` (one turn, from the pose the file agrees on) is what playback does, at one bake per file:
  it buys the maker's `dynamicstitch` framing for these stills at full accuracy, and it is the same
  one static remap the maker's own `template` mode builds.
* `PerFrame` remains for measuring, and is what the tables in § A take's attitude, per frame were
  graded with.
* `Off` is `insv_parity --no-attitude`: the seam number with the tier out of the way — and what every
  Insta360 source did before this tier existed.

The key's own coalescing is not the problem: a quantum of 1e-5 hides a turn of 2.1 arcseconds, 0.003
of a pixel across 1920 columns. The problem is only the count, so the turn has to move out of the bake
key into the resample the belt rewrite is building (§ Roadmap) — after which `PerFrame` is free and this
table becomes a footnote.

### A take's attitude, per frame

`Levelling::PerFrame`, which `insv_parity` grades with: a source holds its file's gravity track
(`Meta::samples()`, the longest run) and its calibration, and asks the track for a turn at each
frame's own moment —
one reading at a time, `AxisMap` to name the camera direction it points at, `gyro::levelled` to
stand it up. `BakeKey` carries the attitude as a quantised quaternion (a step of 1e-5, which hides
a turn of 2.1 arcseconds: 0.003 of a pixel across 1920 columns), so a frame at a new angle cannot
reuse the previous frame's map. `Levelling` decides how often the question is asked:
`Settled` (the default) gives a file the one turn its sensor settled on, `PerFrame` gives each
frame its own, and `Off` (`insv_parity --no-attitude`) keeps the pre-tier behaviour exactly.

The two clocks are *not* aligned by anything in the file: a record is stamped in microseconds of
camera uptime, a frame is asked for in `Tick`s from the take's first frame, and nothing states where
one clock's zero sits in the other. The track's earliest reading is therefore held to be the take's
first frame. A wrong answer there is a constant time offset — the true tilt arriving at the wrong
frames, not a different tilt — and the two steady takes cannot see the difference at all: every frame
of `_064` after its head asks for the same turn to within 0.06°, and of `_065` to 0.06° (the head
frame differs because the earliest readings in both are the ones the rolling buffer left from *before*
the take started). Only a take that is actually moving can time its own track, and `_070` is that
measurement.

Measured at 1920×960 against the maker's motion-off renders, the harness's own frames 0/78/156
(band / off-band / whole, full-scale fractions):

| take | with attitudes | without | the turn it adds |
|---|---|---|---|
| `_064` | 0.14758/0.09547/0.11065, 0.13050/0.08671/0.09884, 0.13096/0.08781/0.09975 | 0.09696/0.05635/0.06490, 0.08771/0.05449/0.06128, 0.08730/0.05481/0.06142 | 3.45°, 2.32°, 2.37° |
| `_065` | 0.17545/0.11932/0.13302, 0.12090/0.09035/0.09976, 0.13555/0.09154/0.10287 | 0.09505/0.06116/0.06829, 0.09478/0.05538/0.06192, 0.08858/0.05561/0.06186 | 4.76°, 2.58°, 2.64° |
| `_070` | 0.24583/0.26005/0.26240, 0.37294/0.42335/0.42535, 0.34959/0.40986/0.40914 | 0.20098/0.08795/0.12316, 0.26131/0.09175/0.14571, 0.18716/0.09479/0.12975 | 108.1°, 115.3°, 123.7° |

Against a render made *without* the motion term, a correct attitude has to make the number worse by
the tilt it adds, which is what the first two rows do. `_064` and `_065` stood on a table tilted 2.3°
from level — their tracks average to (−1.0, −0.0, −0.04) in the file's axes at steadiness 1.0 — so the
turn moves us off their frame by that angle and off-band goes 0.055 → 0.087 and 0.055 → 0.092. Their world-locked renders say the opposite, as they must: against
`065_flow.mp4` the attitude *helps* at the later frames (band 0.132 → 0.102 and 0.131 → 0.086, off-band
0.106 → 0.100), and only frame 0 — where the track's first reading is 4.5° off the rest — is worse
(0.112 → 0.147).

`_070` is the tier's known failure: a take filmed walking, whose raw readings swing between 0.15 g
and 2.66 g and average out to 0.167 g long — direction (−0.17, −0.90, −0.40), steadiness 0.165, which
is the file saying it has no single lean to state. Answering each frame off one instantaneous sample of
a jouncing camera gives turns of 108–124° about three different axes, most of it carriage motion rather
than lean, and off-band against a render with no motion term goes 0.088 → 0.26–0.42 (and *away* from its
world-locked render too, 0.38/0.44/0.39 → 0.39/0.57/0.57): the tier is faithfully applying a number that
is not an attitude. What it needs is a gravity estimate that survives carriage — an average over a
window the camera was actually level within, or the gyro-integrated poses `gyro::Poses` builds from the
same records — rather than one raw sample at a time, which is the belt's tier's job (§ Roadmap). This
layer is where its result gets baked; on a head that stayed put it is already right.

What it costs: a bake was timed here on the real calibration at 300 samples — 2155 ms to bake the
plain map for 1920-pixel circles and 2283 ms with a levelled turn (3840×1920 output), 469 and 332 ms
at 960 (1920×960), 2976 and 3200 ms at 2880 (5760×2880). So a take that turns re-bakes ~2.3 s per
41.7 ms of video at INSV size — about 50× the frame budget, on one file's numbers, with the ~180 MB
map itself shared process-wide by `BAKES`. Playback of a moving camera is therefore bounded by this,
not by the warp: the quantum has to coarsen (or one map be warped into another) before per-frame
attitude is affordable at full size, which is why the 1e-5 key is kept as *correct* rather than cheap.

### One turn per file, not one per frame

`Settled` is the default, and `PerFrame` measures with it (`insv_parity --per-frame`;
`--no-attitude` takes the tier out altogether). Graded against the maker's motion-off renders —
the same geometry, no time axis, so any difference is the attitude tier's own — one turn per file
costs one remap instead of one per frame and is no less accurate:

| `_064`, frames 0 / 78 / 156 | band | off-band | whole |
|---|---|---|---|
| `Settled`: one turn for the take | 0.137 / 0.132 / 0.132 | 0.087 / 0.086 / 0.086 | 0.101 / 0.098 / 0.099 |
| `PerFrame`: a turn per frame | 0.148 / 0.130 / 0.131 | 0.095 / 0.087 / 0.088 | 0.111 / 0.099 / 0.100 |
| `Off`: the calibration's own frame | 0.097 / 0.088 / 0.087 | 0.056 / 0.054 / 0.055 | 0.065 / 0.061 / 0.061 |

The two levelling rows agree to within a frame's worth of sensor noise, and both are *worse*
numbers than the third — which is the expected shape of that comparison, not a regression: the
reference has no tilt in it, so a correct tilt moves the picture off its own reference by exactly
the tilt (`_064`'s camera stood 2.2° off level on a table, its records agreeing on 0.995 of
themselves). The frame that matters is where the reference *does* have the tier: world-locked
renders, § The video tier, where the same turn takes `_065`'s band error from 0.131 to 0.086.

Against a world-locked render, then, `PerFrame` has to be *better* than one turn for the whole
file — a take that turns is not at one angle — and against the motion-off renders both can only
add their tilt. Measured here on `_064` and `_065`, `Settled` reproduces every `PerFrame` figure
to within the noise while asking for 1 remap instead of 157. For `_070`, the walked take, the two
policies cannot differ at all: its records agree on 0.26 of themselves, so `Settled` states no
pose and leaves the file in the frame its calibration describes — which § Which records to level
by argues is the right answer for a moving head anyway, since its per-frame readings swing
108–124° and are carriage motion, not attitude.

Where the reference *has* the tier, one settled turn already reaps most of the reward. `_065`,
graded against the maker's motion-off and world-locked renders of itself, band / off-band / whole:

| policy | vs motion-off: frames 0 / 78 / 156 | vs world-locked: frames 0 / 78 / 156 |
|---|---|---|
| `Settled` | 0.146/0.093/0.106, 0.125/0.089/0.099, 0.138/0.090/0.101 | 0.107/0.083/0.088, 0.108/0.100/0.098, 0.092/0.098/0.098 |
| `Off` | 0.095/0.061/0.068, 0.095/0.055/0.062, 0.089/0.056/0.062 | 0.147/0.112/0.115, 0.132/0.106/0.110, 0.131/0.104/0.110 |

Against the render with no motion term the tier costs the 2.5° it adds (first column, as it must);
against the one the camera's own attitude steered, the same single turn takes the band error from
0.131 to 0.092 and pushes band-vs-offband doubling below 1 (0.94) at the last frame graded — the
acceptance shape § Acceptance asks for, on the take that has the least parallax to hide behind.

The last of those comparisons is the one that decides the default. A turn that lives in a bake key
is paid for per *distinct* turn: at circle 2880 (3840×1920) a remap pair takes 1.34 s to bake on
this machine's CPU — 32× a 24 fps frame's 41.7 ms — and a take that pans through a quarter of a
turn in hundredths of a degree would ask for 9001 of them (§ Which records to level by). The
attitude therefore belongs after the bake, in the resample the seam rewrite is building, where it
is one rotation of a direction vector per output pixel and costs nothing extra at all; until it
moves there, per-frame attitude is what `PerFrame` measures with and not what plays back.

### The video tier, with the same confound removed

Stills isolate the geometry; takes are where the belt lives. Three of them were rendered here
with the motion term off (`dynamicstitch -disable_flowstate -disable_cuda -image_processing_accel
cpu -output_size 1920x960`, exact frame counts 315/402/560, so frame *n* means the same picture
on both sides), and scored at frames counted from frame 0 — the harness selects frames by count,
not by seconds, because the reference tool's own `-export_frame_index` file names cannot be
trusted to line up. `the maker's two renders differ` is the same file run with the motion term on
against with it off: a floor on what any comparison of these two pipelines can show.

| take | ours vs motion-off render: band / off-band at frames 0, 78, 156 | doubling | the maker's two renders differ by |
|---|---|---|---|
| `_064` | 0.082 / 0.055, 0.086 / 0.058, 0.086 / 0.058 | 1.43–1.54 | band 0.130, whole 0.093 |
| `_065` | 0.097 / 0.058, 0.095 / 0.055, 0.087 / 0.061 | 1.57–1.59 | band 0.142, off-band 0.113–0.119 |
| `_070` | 0.192 / 0.096, 0.231 / 0.080, 0.265 / 0.085 | 2.0–2.9 | band 0.32–0.34, off-band 0.38–0.45 |

Read against the world-locked goldens every one of those numbers is worse (`_064`'s band error is
0.125 rather than 0.082), which is what the attitude term in § What the maker's own two renders
says predicts. Three conclusions:

1. **A band error 1.4–1.6× the frame's own off-band error is FilmCraft's, not the pipeline's.** On
   `_064` and `_065` the maker's two renders differ *less* in the band (0.13, 0.14) than our
   distance to either, so the seam tier — width, profile, parallax depth — is where the remaining
   error is, and it is a real defect, not a resampling artefact.
2. **`_070` is the moving-camera case**: its off-band error against a motion-off render (0.08) is
   *smaller* than the maker's own mode-to-mode spread (0.38–0.45), so nothing there is a defect
   beyond the rotation. Its band ratio (2.0–2.9) is the doubled seam again, worst on the take with
   the most near-field parallax.
3. **A no-integer-shift disagreement means a rotation, not a pan**: `_070`'s frames cannot be
   matched to the motion-off render by any whole-pixel longitude shift, which is the attitude term
   showing up in a take the way it shows up in `_071` and `_072` in a still.

## What the maker's seam actually is, from its own machine code

The manufacturer's SDK was reconstructed for another purpose (an REA of MediaSDK 3.2.0 for
Linux) and its decompiled function bodies answer the seam question directly, where a width sweep
could only guess. Symbols and call sites are `rea/gen/libMediaSDK/functions/` in that workspace;
the file-level addresses below are where each claim can be re-checked. Nothing here is copied code —
the reconstruction states behaviour, and what it states is a *pipeline*, not a formula:

| Function | Address | What it does |
|---|---|---|
| `ins::SeamFinder::seamCut` | `0x5ae4670` | Builds a canvas from the two lens images and their masks and hands it to OpenCV's `cv::detail::GraphCutSeamFinder`, constructed `GraphCutSeamFinder(this, 0, 10000.0, 1000.0)` |
| `ins::SeamFinder::setEye2SphereAlpha` | `0x5ae41b0` | Warps each lens's per-pixel alpha through the same fisheye→sphere map the picture uses, so ownership lives on the sphere, not in the fisheye |
| `ins::SeamFinder::updateAlphaWidthMask` | `0x5ae00b0` | Turns the cut into a band of finite width around it (a SIMD per-pixel pass over the mask) |
| `ins::SeamFinder::normalizeAlpha` | `0x5ae31d0` | Normalises the overlapping weights row-band by row-band across a worker pool, so the two alphas sum to one |
| `bcv::MultiBlender2::PyramidBlend`, `MultiFreqFusion` | — | Blends the ownership map with a multi-band pyramid, not a linear crossfade |
| `ins::StitcherImpl::FlowstateAndBlenderToMap`, `SetFlowstateMapToBlender` | — | Feeds the motion term into the *same* blender, which is why `-disable_flowstate` moves the seam region and not just the framing |

So the boundary is **minimised over the image content** — a graph cut picks the cheapest path through
the overlap — and then feathered by distance from that path and blended in frequency bands. FilmCraft
instead owns a fixed meridian (±90° in longitude, shared at the poles) and crossfades a S-curve over
`FEATHER_DEG` of it, tapered at the nadir. Three consequences for this rewrite, in the order they
cost us:

1. **A band measured on a meridian cannot be a fair grade.** Where the cut chooses a different path,
   the two pipelines disagree by parallax across the whole displaced strip, and agree where they happen
   to pick the same lens. That is the shape `_070`'s 2.0–2.9× band ratio has: a content cut moves
   between frames while a fixed line does not.
2. **The maker's two renders disagreeing by 1.4× in their own band means a *seam*, not a feather.**
   `flow` vs `noflow` of `_065`, per-column mean |diff|, 24-column buckets (0 = −180°): the profile is
   flat at 8–22 out of 255 across all 1920 columns with no peak at either meridian, while the same
   comparison per row runs 83.6 at the top row, 3.1 by row 96, and back to 15.9 around row 288 — the
   motion term lands at the zenith, where both horizontal lenses share the view, and not along a line.
   A pipeline whose seam is a fixed feather would show the opposite profile.
3. **A parallax-compensating crossfade is the cheap half of it.** Where the two pipelines must agree
   is at the poles, because a graph cut across a shared hemisphere has no cheaper option than the
   50/50 we already do. The per-row profile above is the evidence that the maker's remaining difference
   is at those shared latitudes rather than at a meridian, which is why `--belt` measures bands by
   rows as well as by columns.

### The flat-view surface law, ported, and what it is worth at the belt (2026-12-19)

`insta360-reframe-rea/SPEC-reframe-lens.md` sections 1.3, 3.1 and 3.2 recover a shipped effect's
back-projection into two paths, ported here as `codecs::stitch::path_eye` (path O: where a ray reads
the unit sphere when the eye stands `reach` radii along its own axis) and `codecs::stitch::path_arc`
(path G: the generalised Panini arc, whose window is `1 + 2 asin(reach sin(h/2)) / h` times the plain
field, so `reach` 1 doubles it and anything past `1 / sin(h/2)` has no surface at all and reads
black). `Belt::sample_ray` blends them across a band's boundary — forward `+z` in the lens frame is
out through the boundary, up is the axis, and the ray has no component along the boundary itself, so
what is being *aimed* at the band's own meridian.

That is craft-libs' `crates/insv/src/flatview.rs` re-expressed in this file's axes: the copy upstream
is uncommitted parallel work and the current pin predates the crate entirely (rule 10), so the law
lands here first and should move there in its own PR once the pin catches up. It applies to a
*held* view rather than our per-lens bake, which is why the port is of the algebra, not of the
`Map`/`plane` sampler around it.

`FILMCRAFT_STITCH_WARP=<reach>:<flatten>` sets both knobs; a belt with none of it (the shipped
default) gets its rays back unchanged, so `Belt::SHIPPED` bakes byte-for-byte what this file baked
before the port. The switch is band-local by construction — it bends only rays the other lens also
owns — and the baseline shift still comes off afterwards: how the overlap is seen and where the two
lenses sit are separate claims.

What it is worth, graded against frame 20…22 of `_070` (the take with the largest parallax in the
room) at 3840×1920, one variable at a time:

| reach, gate | frame 20 band | frame 21 band | frame 22 band | off-band |
|---|---|---|---|---|
| shipped, 0.0:0.0 | 0.21153 | 0.22906 | 0.23603 | 0.0866–0.0872 |
| eye, 0.3:0.0 | 0.20976 | 0.22832 | 0.23831 | 0.0879–0.0887 |
| eye, 0.6:0.0 | **0.19854** | **0.22630** | **0.19944** | 0.0896–0.0908 |
| arc, 0.6:1.0 | 0.21171 | 0.22953 | 0.23860 | 0.0880–0.0886 |

The displaced eye buys 6–16 % of the band error at `reach` 0.6 for a third of a point off-band; the
flattened surface at the same displacement buys essentially nothing. Taken across the three takes,
though, the buy is uneven, and the even-handed way to read the switch is the ratio it moves:

| take | frames | band, shipped → eye 0.6 | off-band, shipped → eye 0.6 |
|---|---|---|---|
| `_064` (held) | 8, 10, 12 | 0.1299 / 0.1294 / 0.1293 → 0.1286 / 0.1269 / 0.1257 | 0.0875 → 0.0894 |
| `_065` (held) | 8, 10, 12 | 0.1459 / 0.1450 / 0.1386 → 0.1444 / 0.1401 / 0.1418 | 0.0911 → 0.0926 |
| `_070` (moving) | 20, 21, 22 | 0.2115 / 0.2291 / 0.2360 → 0.1985 / 0.2263 / 0.1994 | 0.0866 → 0.0896 |

So it is a seam-parallax term, most visible where the parallax is: it pays best on the take that moves
and costs the same small amount off-band everywhere. That is the first parameter in this section to
move a band in the right direction, and it is the shape the row profile predicted — the residual is
parallax in the overlap, and a finite eye is a statement about parallax — but it is nowhere near the
whole residual (band against off-band is still 2.2, against an acceptance of 1.2), and on the stills
lane the same switch moves each photo's band by less than the harness's own lens-assignment step. The
claim it supports is "the belt wants a displaced eye", not "the belt is finished"; `reach` stays off
by default. On stills the same lever goes the other way, where a held camera can show it:

| still | band, shipped → eye 0.6 | band, arc at reach 0.6 |
|---|---|---|
| `_066` | 0.0932 → 0.0914 | 0.0965 |
| `_067` | 0.1189 → 0.1184 | 0.1202 |
| `_068` | 0.2168 → 0.2107 | 0.2131 |
| `_069` | 0.2154 → **0.2834** | 0.2236 |

Three of four are flat to the touch and the fourth is 32 % worse, which is the opposite sign to the
moving lane — as it should be, since the term stands in for parallax that a still, which holds
neither the camera nor the scene moving apart, does not have. The port is therefore graded, not
shipped: `Belt::SHIPPED` keeps `reach` and `flatten` at zero, the harness prints whichever a run used,
and `Belt::flow_limit` still caps the along-seam shift at half the band so the two switches stay
independent and their interaction stays measurable. What the stills do say is that if the eye is the
right shape for a moving overlap it has to be *off* for a held one, which is a policy question (what
the app decides from the file's own steadiness, § The stills lane) before it is a geometry one.

### Belt width is free; belt *profile* is not, measured on stills 2026-12-18

Six `.insp` photos, each graded against the maker's motion-off render of the same still
(`insta360-rea/out/nflow_*.jpg`) through `codecs::stitch::Stitch`, with only
`FILMCRAFT_STITCH_BELT` varied — the band's ownership law, its extents and its depth left as shipped.
Band RMSE at the belt's full width in degrees of longitude, and with the same band divided by a hard
boundary (`cut`) instead of a ramp:

| still | 6° | 12° | 18° | 30° (shipped) | 45° | 60° | 120° | cut | doubling 30° → cut |
|---|---|---|---|---|---|---|---|---|---|
| `_066` | 0.1025 | 0.0972 | 0.0977 | 0.0981 | 0.0912 | 0.0876 | 0.1034 | **0.1639** | 0.82 → 1.34 |
| `_067` | 0.1210 | 0.1165 | 0.1192 | 0.1232 | 0.1142 | 0.1184 | 0.1106 | **0.1883** | 1.19 → 1.81 |
| `_068` | 0.2004 | 0.2194 | 0.2190 | 0.2012 | 0.2158 | 0.2081 | 0.2017 | **0.2615** | 1.84 → 2.31 |
| `_069` | 0.2607 | 0.2281 | 0.2125 | 0.1983 | 0.2028 | 0.2097 | 0.1970 | **0.3383** | 1.57 → 2.80 |

**Width is flat.** From 6° to 120° each file's band error moves by less than a quarter of its own
off-band error, with no consistent direction, and the one number that does fall monotonically with
width (`_067` at 120°: doubling 1.06) falls because the *off-band* rose with it — a belt a third of
the sphere wide has not localised the seam, it has dissolved it. So "widen the feather to the
maker's mask sizes" buys nothing by itself.

**Cutting is not flat.** Dividing the same band at the boundary instead of ramping across it costs
1.7–2.0× on the band and lifts doubling with it, while the off-band number does not move at all
(`_066`: 0.1198 → 0.1227). So the blend's shape at the boundary is load-bearing: which lens a pixel
near the seam sees, and how gradually, is where our remaining band error lives. Graded the same way
on frames of the held takes `_064`/`_065`, a cut scored *no* worse (0.082→0.079, 0.087→0.092) — in a
take the attitude confound is larger than the effect, and that is the measurement this section used
to lean on; a still has no motion term to hide behind, which is why the stills number is the one to
plan from.

What the maker does instead of either law is in its own machine code: the width and shape of the
alpha at each pixel come from the **distance transform of its ownership masks**
(`MultiBlender2::updateAlphaWidthMask`, whose inner/outer distances feed
`_LeftRasterAccess`/`_RightRasterAccess`), and the two sides are then *warped* to meet there — not a
fixed ramp of a fixed width, and not a step. The parallax term is ours to compute (`STITCH_DEPTH_M`,
a fixed 0.3 m tuned by eye; `flow_limits()` = ±2× / ±4× of `FLOW_MAX_PX`, and measured on `_065`
changing depth alone does not buy the band back), and the boundary it must land on is per-frame. The
row profile under `--profile band_rows` is what any of this has to beat: a flat band with a 2–3×
spike in the top bucket (the zenith, where both horizontal lenses share the view and a placement has
nowhere cheap to go), which is the shape of a fixed feather, not of a transformed alpha.

Switches: `codecs::stitch::Belt` (`FILMCRAFT_STITCH_BELT=cut` or a degree count), which is part of the
bake key so a switched run cannot borrow the other law's remap; `insv_parity --profile
band,seam,band_rows,nadir,zenith,off,cols`; and `FILMCRAFT_STITCH_FLOW_LIMIT` to cap the along-seam
shift for a sweep.

One caveat, measured, before that becomes a plan: the manufacturer's own default lane runs with
`stitch_fusion` **off** — its Feature Status block prints `stitch_fusion: OFF` for a plain
`MediaSDKTest` render, which is the lane every golden in this document was made in — and the
per-column profile of the pair we do have dips *at* columns 480/1440 and rises on both sides
(0.080 at the meridian, 0.093–0.098 four degrees either side), which is a boundary sitting on the
assumed meridian with a mismatch either side of it, not a cut that wandered away from it. So the
graph-cut path is a real part of this SDK and still not the part we disagree with: the disagreement
is in the belt's *profile and depth*.

The A/B said so, measured 2026-12-18: `insta360-rea/out/nofuse_064.mp4` and `out/fuse_064.mp4` are
one take rendered with `stitch_fusion` off and on at the same size and frame count, and their frame 0
differs by **12.7 luma mean |Δ| (4.9 % of full scale, RMSE 0.094) with 58 % of pixels apart by more
than 4**. It is not a registration change — the best integer alignment is `dx = 0, dy = −1` and it
improves the difference by 0.004 of a luma — and not an exposure one (mean luma 129.05 against
129.55). It is content, everywhere: 10.4 mean |Δ| off-band against 17.3 inside the seam belts, worst
in the lower hemisphere (15.7). So fusion refines the whole overlap, the belts a little more than the
rest, which is what a learned pair would do and nothing like a cut line moving. Two consequences: the
unfused lane these goldens came from stays the ladder — and that is now checked rather than
inferred, because the same frame of the golden we grade against sits 0.79 mean |Δ| (RMSE 0.010) from
`nofuse_064` and 12.7 from `fuse_064`. There is no seam-shaped part of the SDK left to discover: what
is owed is the belt itself.

The consequence for the roadmap is honest and unpleasant: matching this render needs the cut itself —
energy from the two warped lens images, a min-cut over the overlap, a width-limited feather around the
result, and a multi-band blend — all of it per frame, which is why it belongs in the GPU/warp lane
alongside the flow. The sweep in the next section says how much of our present error is *position* of
the boundary versus the *softness* across it: if a hard ownership cut at the meridian scores close to
our feather, the feather is not the problem and only the cut is; if it scores much worse, both need
doing.


## Acceptance

The parity harness (`cargo run -p filmcraft-codecs --example insv_parity -- <clip> <reference> [--size WxH] [--frames S-E-N]`)
reports, for name-matched source/reference frames: band-relative error at each seam (the columns
either side of ±90° and the nadir), a doubling metric, per-frame wobble of band error, and whole-frame
SSIM below the seam — plus PNG spreads into `target/insv-parity/`. The rewrite is done when,
on ≥ 2 takes including one filmed while walking:

1. band-relative error is at or under the take's own run-to-run render variance (SDK renders of the
   same clip with and without `--debug` re-encode are the variance probe);
2. the doubling metric improves on the current build's baseline number, recorded by running the
   harness against `02c571372`; and
3. per-frame band error has no sawtooth in time at periods the gyro term already explains.

These are relations, not pixels; the gated real-footage tests assert them and say `SKIPPED` with the
command above when a machine has no footage.

**Baseline, recorded 2026-12-14 at `02c571372`.** Take `_064` against the SDK's own full-take render
(its default mode, world-lock on): band RMSE 0.125, off-band 0.081, doubling ratio 1.5–1.6 per frame,
band-error swing between sampled frames 0.003. Confounded on purpose to start with: that reference
rotates inside the frame, so geometry, stabilisation and seam are all in the number together. With
the static-calibration renders (flow state off) in place, the same command will isolate the seam term
— which is the number the rewrite must beat, not this one.

[`filmcraft_insta360`]: ../crates/insta360/src/lib.rs
[`crates/codecs/src/stitch.rs`]: ../crates/codecs/src/stitch.rs

### One turn per file, not one per turn of the head

`Settled` levelling is the default, and it is a deliberate second best. The turn a frame is baked
at lives in the bake key ([`BakeKey`]), so a *new* turn means a *new* remap pair, and on this
machine a remap pair at INSV size costs

| fisheye circle | equirect output | bake, both maps | the same bake levelled |
|---|---|---|---|
| 960 | 1280×640 | 166 ms | 131 ms |
| 1920 | 2560×1280 | 583 ms | 518 ms |
| 2880 | 3840×1920 | 1342 ms | 1275 ms |

(`cargo run --release -p filmcraft-codecs --example attitude_bench`; a 24 fps frame has 41.7 ms of
budget). Levelled and unlevelled bake at the same speed — a turn is 18 multiplications a ray — so
the money is entirely in *changing* one: a take that pans through a quarter of a turn, tracked in
hundredths of a degree, is 9001 distinct remaps, which is 100× that frame budget on every frame of
it. Measured end to end, `PerFrame` takes 2.1–4.8 s per 1920×960 frame where `Off` takes 2.1–2.7 s.

And it buys nothing a single settled turn does not already buy, on files where the camera stayed
put. Graded against the maker's renders, `_064` at frames 0/78/156, band / off-band / whole error:

| policy | frame 0 | frame 78 | frame 156 |
|---|---|---|---|
| `Settled` | 0.137 / 0.087 / 0.101 | 0.132 / 0.086 / 0.098 | 0.132 / 0.086 / 0.099 |
| `PerFrame` | 0.148 / 0.095 / 0.111 | 0.130 / 0.087 / 0.099 | 0.131 / 0.088 / 0.100 |
| `Off` | 0.097 / 0.056 / 0.065 | 0.088 / 0.054 / 0.061 | 0.087 / 0.055 / 0.061 |

The first two rows are the same picture to within a frame's sensor noise, at 1 remap where the
second asks for one per frame; the third is the one to read if you want the seam without the tilt
(§ The video tier). Once the turn moves out of the key and into the resample the seam rewrite is
building — one rotation of a direction vector per output pixel, which the belt resample pays
anyway — `PerFrame` becomes free and this section becomes a footnote. Until then, re-baking 100×
over budget to add a turn that the settled one already states is a trade nobody should make
unaware, which is why the default is `Settled` and the flag that asks for the other is
`--per-frame`, not the reverse.
