//! Parity harness for the Insta360 stitch: compares our stitched equirectangular
//! frames against a reference render of the same recording, region by region.
//!
//! `cargo run --release -p filmcraft-codecs --example insv_parity -- CLIP REFERENCE
//! [--frames START-END-STEP] [--size WxH] [--out DIR] [--shift N] [--ffmpeg BIN] [--per-frame]
//! [--skip-png]`
//!
//! `CLIP` is an `.insv` (spanned parts join as during playback), an `.lrv`, or an
//! `.insp` photo. `REFERENCE` is what the maker's own stitcher made of the same
//! take, from `docs/insta360-stitch.md`: a video file, a directory of its
//! exported frame sequence (`<index>.png` or `<index>.jpg`), or a single image. `--frames` selects frame
//! indices as `start-end-step` inclusive (default: six frames across the middle
//! 60% of the take); `--shift N` moves each reference frame by N for a
//! render whose numbering starts elsewhere; `--size` sets the comparison frame
//! (default: our equirect halved), `--out` where the PGM spreads land
//! (default `target/insv-parity/<clip>/`).
//!
//! Per compared frame it prints RMSE (0…1 of full scale) at the two vertical seam
//! bands (the columns at ±90° longitude), at the bottom eighth of those bands
//! (nadir), off-band and whole-frame, plus band SSIM and the band/off-band
//! doubling ratio; and dumps `ours`, `reference` and a 4×-gain `diff` PGM (PNG
//! too unless `--skip-png`). The acceptance rule lives in
//! `docs/insta360-stitch.md`; run this on a build to baseline that build's seam.

use std::io::Read as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::Arc;

use filmcraft_frame::VideoFrame;
use filmcraft_media::MediaError;
use filmcraft_media::SharedSource;
use filmcraft_time::TICKS_PER_SECOND;

fn main() {
    let opts = match Args::parse(std::env::args().skip(1).collect()) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("insv_parity: {e}");
            std::process::exit(2);
        }
    };
    let photo = opts.clip.extension().is_some_and(|e| e.eq_ignore_ascii_case("insp"));
    let result = if photo { run_photo(&opts) } else { run(&opts) };
    if let Err(e) = result {
        eprintln!("insv_parity: {e}");
        std::process::exit(1);
    }
}

/// The still path — the calibrated geometry on its own, no time, no gyro: stitch
/// the photo's two circles exactly as the video source does, and compare against
/// a reference render of the same file. Which strip half is the front lens is a
/// convention the files state differently for videos and proxies, so both orders
/// are scored; the order the seam prefers is reported as the one the geometry
/// agrees with.
fn run_photo(opts: &Args) -> Result<(), String> {
    let bytes = std::fs::read(&opts.clip).map_err(|e| format!("{}: {e}", opts.clip.display()))?;
    let picture = image::load_from_memory(&bytes).map_err(|e| format!("{}: {e}", opts.clip.display()))?.into_rgb8();
    let (w, h) = (picture.width() as usize, picture.height() as usize);
    if w != 2 * h || h < 64 {
        return Err(format!("{}: dual-fisheye stills are two squares side by side, not {w}x{h}", opts.clip.display()));
    }
    let meta = filmcraft_insta360::parse(&Bytes::from(bytes)).map_err(|e| format!("trailer: {e}"))?.ok_or("no readable Insta360 trailer")?;
    let [l0, l1] = meta.lenses.ok_or("still carries no lens calibration")?;
    // A still's camera stood somewhere, and the maker's own render stands its picture back
    // up: bake with the same turn, which the file's pre-roll states (see
    // `docs/insta360-stitch.md`), so the comparison is of seam geometry and not of which way
    // was up. A take levels per frame instead, which is the motion tier's job.
    let motion = meta.samples();
    // Which of the 24 mountings a sensor's axes could sit in, told in the camera's own words: the
    // sweep is one number, and a log line should say which one it scored.
    let axes = opts.mounting()?;
    println!("photo {}: mounting {} = {}", name(&opts.clip), opts.axes.map_or("default".to_string(), |a| a.to_string()), mounting_words(axes));
    let level = if opts.no_attitude { None } else { filmcraft_codecs::insta360::settled_attitude(motion, axes) };
    let attitude = level.unwrap_or(filmcraft_codecs::gyro::Orientation::IDENTITY);
    println!(
        "photo {}: levelled {}",
        name(&opts.clip),
        if opts.no_attitude {
            "no (asked for the calibration's own frame)"
        } else if level.is_none() {
            "no (the file states no attitude)"
        } else {
            "yes"
        }
    );
    println!(
        "photo {}: attitude from a reading of {:?} (steadiness {:.3}) is quaternion {:?}",
        name(&opts.clip),
        motion.mean_accel().unwrap_or([0.0; 3]),
        motion.steadiness().unwrap_or(0.0),
        attitude.0
    );
    println!(
        "photo {}: lens 0 xi {:.4} f {:.0} c {:.0},{:.0} sensor {}x{}; lens 1 xi {:.4}; strip {}x{}",
        name(&opts.clip),
        l0.xi,
        l0.fx,
        l0.cx,
        l0.cy,
        l0.sensor_w,
        l0.sensor_h,
        l1.xi,
        w,
        h
    );
    let (c0, c1) = (h as u32, h as u32);
    let (s0, s1) =
        (l0.scale_to_circle(0, c0).ok_or("strip-0 lens cannot scale to circle")?, l1.scale_to_circle(1, c1).ok_or("strip-1 lens cannot scale to circle")?);
    let (lenses_a, lenses_b) = ([s0, s1], [s1, s0]);
    let raw = picture.into_raw();
    let circle_a = VideoFrame::rgba8(h as u32, h as u32, sub_rect_rgb(&raw, w, 0, h));
    let circle_b = VideoFrame::rgba8(h as u32, h as u32, sub_rect_rgb(&raw, w, h, h));
    std::fs::create_dir_all(&opts.out).map_err(|e| format!("{}: {e}", opts.out.display()))?;
    println!("belt: {:?}", filmcraft_codecs::stitch::Belt::measured());
    let (reference, rw, rh) = gray_jpeg(&opts.reference)?;
    let (cw, ch) = opts.size.unwrap_or((rw, rh));
    let (cw, ch) = (cw & !1, ch & !1);
    let reference = if (rw, rh) == (cw, ch) { reference } else { box_down(&reference, rw, rh, cw, ch) };
    for (slot, label, lenses, left, right) in
        [(0_i64, "strip-left = lens 0", &lenses_a, &circle_a, &circle_b), (1, "strip-left = lens 1", &lenses_b, &circle_b, &circle_a)]
    {
        match stitch_photo(lenses, h, cw, ch, left, right, attitude) {
            Ok(ours) => {
                let (l, r) = seam_columns(cw);
                let band = band_px(cw);
                let c = Compared { index: slot, ours, reference: reference.clone(), width: cw, height: ch };
                let band_rmse = c.region_rmse(|x, _| band_x(x, l, r, band));
                let off_rmse = c.region_rmse(|x, _| !band_x(x, l, r, band.max(cw / 16)));
                let whole_rmse = c.region_rmse(|_, _| true);
                let band_ssim = c.region_ssim(|x| band_x(x, l, r, band));
                profile(&c, &opts.profile, l, r, band);
                let doubling = if off_rmse > 1e-6 {
                    band_rmse / off_rmse
                } else if band_rmse > 0.0 {
                    999.0
                } else {
                    1.0
                };
                println!(
                    "photo {} [{label}] {cw}x{ch}: band {band_rmse:.5}  off-band {off_rmse:.5}  whole {whole_rmse:.5}  band ssim {band_ssim:.4}  doubling {doubling:.2}",
                    name(&opts.clip)
                );
                if !opts.no_dump {
                    dump(&opts.out, &c, cw, ch, &opts.ffmpeg, !opts.skip_png);
                }
            }
            Err(why) => println!("photo {} [{label}]: {why}", name(&opts.clip)),
        }
    }
    println!("spreads: {}", opts.out.display());
    Ok(())
}

/// One stitched still at (w, h) from circle-sized RGBA frames, `None` when the
/// bake refuses the geometry.
fn stitch_photo(
    lenses: &[filmcraft_insta360::Lens; 2],
    circle: usize,
    w: usize,
    h: usize,
    left: &VideoFrame,
    right: &VideoFrame,
    attitude: filmcraft_codecs::gyro::Orientation,
) -> Result<Vec<u8>, String> {
    // The apply path converts RGBA frames to 4:2:0 planes internally, so bake for 4:2:0 rather than trusting `left.chroma()`.
    let stitch = filmcraft_codecs::stitch::Stitch::bake_turned(lenses, circle as u32, w, h, filmcraft_frame::Chroma::C420, &attitude)
        .ok_or("bake refused the geometry")?;
    let out = stitch.apply(&filmcraft_codecs::stitch::SeamState::new(), left, right).map(|f| f.luma8());
    out.ok_or_else(|| {
        format!(
            "apply dropped a frame: bake circle {circle} equirect {}x{}, frames {}x{} / {}x{}, chroma {:?}",
            w,
            h,
            left.width,
            left.height,
            right.width,
            right.height,
            left.chroma().label()
        )
    })
}

/// The gray luma of a reference still and its natural size; the same 601-ish luma
/// weights the stitch's own fallback conversion uses, so a still and a video
/// reference land on one grid.
fn gray_jpeg(path: &Path) -> Result<(Vec<u8>, usize, usize), String> {
    let img = image::ImageReader::open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| format!("{}: {e}", path.display()))?
        .into_rgb8();
    let (rw, rh) = (img.width() as usize, img.height() as usize);
    let gray = img.pixels().map(|px| luma(&px.0)).collect();
    Ok((gray, rw, rh))
}

/// BT.601 luma of an RGB triple, integer, like every other luma path in this file.
fn luma(px: &[u8]) -> u8 {
    ((54 * u32::from(px[0]) + 183 * u32::from(px[1]) + 19 * u32::from(px[2])) >> 8) as u8
}

/// One circle's RGBA bytes out of the side-by-side still's raw rows.
fn sub_rect_rgb(raw: &[u8], full_w: usize, x0: usize, side: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(side * side * 4);
    for y in 0..side {
        for x in 0..side {
            let i = 3 * (y * full_w + x0 + x);
            out.extend_from_slice(&[raw[i], raw[i + 1], raw[i + 2], 255]);
        }
    }
    out
}

/// A mounting told as what each of a file's three sensor axes is in the camera's own frame —
/// `up,front,-right` for the map an X4's parts measured as — so a sweep's log says what its
/// numbers scored and can be read months later.
fn mounting_words(m: filmcraft_codecs::gyro::AxisMap) -> String {
    use filmcraft_codecs::gyro::camera::FRONT;
    use filmcraft_codecs::gyro::camera::RIGHT;
    use filmcraft_codecs::gyro::camera::UP;
    use filmcraft_codecs::gyro::camera::neg;
    let named = [(RIGHT, "right"), (neg(RIGHT), "-right"), (UP, "up"), (neg(UP), "-up"), (FRONT, "front"), (neg(FRONT), "-front")];
    m.camera_axes.iter().map(|row| named.iter().find(|(a, _)| a == row).map_or("?", |(_, n)| *n)).collect::<Vec<_>>().join(",")
}

/// A whole file in memory as the trailer parser's byte source.
struct Bytes(Arc<[u8]>);

impl From<Vec<u8>> for Bytes {
    fn from(v: Vec<u8>) -> Self {
        Bytes(v.into())
    }
}

impl filmcraft_insta360::ByteSource for Bytes {
    fn len(&self) -> u64 {
        self.0.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let start = usize::try_from(offset).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()))?;
        let want = start.checked_add(buf.len()).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "past the file"))?;
        if want > self.0.as_ref().len() {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "short read"));
        }
        buf.copy_from_slice(&self.0[start..want]);
        Ok(())
    }
}

fn run(opts: &Args) -> Result<(), String> {
    let levelling = if opts.no_attitude {
        filmcraft_codecs::insta360::Levelling::Off
    } else if opts.per_frame {
        filmcraft_codecs::insta360::Levelling::PerFrame
    } else {
        filmcraft_codecs::insta360::Levelling::Settled
    };
    let axes = opts.mounting()?;
    let src = open(&opts.clip, levelling, axes).map_err(|e| format!("{}: {e}", opts.clip.display()))?;
    let info = src.info();
    let v = info.video.clone().ok_or("clip has no video stream")?;
    let reference = Reference::open(opts)?;
    let (num, den) = (v.frame_rate.num.max(1), v.frame_rate.den.max(1));
    let ticks_per_frame = TICKS_PER_SECOND * den / num;
    let last = info.duration.0.max(ticks_per_frame) / ticks_per_frame;
    let frames = opts.frames.clone().or_else(|| reference.indices()).unwrap_or_else(|| default_frames(last));
    let (cw, ch) = opts.size.unwrap_or((v.width as usize / 2, v.height as usize / 2));
    let (cw, ch) = (cw & !1, ch & !1);
    if cw < 16 || ch < 8 {
        return Err(format!("comparison frame {cw}x{ch} is too small to hold a seam band"));
    }
    std::fs::create_dir_all(&opts.out).map_err(|e| format!("{}: {e}", opts.out.display()))?;
    let band = band_px(cw);
    let (l, r) = seam_columns(cw);
    println!(
        "insv_parity {} ↔ {}: {}x{}, {} frame{} {}, attitudes {}",
        name(&opts.clip),
        name(&opts.reference),
        cw,
        ch,
        frames.len(),
        if frames.len() == 1 { "" } else { "s" },
        frame_range(&frames),
        if opts.no_attitude {
            "off"
        } else if opts.per_frame {
            "per frame"
        } else {
            "settled"
        },
    );
    // Which law divided the band, since a band number means nothing without it.
    println!("belt: {:?}", filmcraft_codecs::stitch::Belt::measured());
    // A video run measures the attitude tier, so say what it put on each frame and what the file
    // had to decide it from; a run with the tier off has nothing to explain.
    println!("{}: mounting {} = {}", name(&opts.clip), opts.axes.map_or("default".to_string(), |a| a.to_string()), mounting_words(axes));
    if levelling != filmcraft_codecs::insta360::Levelling::Off {
        match filmcraft_insta360::parse(&Bytes::from(std::fs::read(&opts.clip).map_err(|e| format!("{}: {e}", opts.clip.display()))?)) {
            Ok(Some(meta)) => {
                let stream = meta.samples();
                println!(
                    "{}: {} motion reading(s) in {} stream(s), longest {} ms, its mean {:?}, steadiness {:?}",
                    name(&opts.clip),
                    stream.len(),
                    stream.runs().len(),
                    stream.longest().and_then(|r| r.span_us()).unwrap_or_default() / 1000,
                    stream.mean_accel().map(|a| a.map(|v| (v * 100.0).round() / 100.0)),
                    stream.steadiness().map(|s| (s * 1000.0).round() / 1000.0),
                );
                match levelling {
                    // What the frames will actually be baked at: one turn for the file, or the
                    // turn each frame's own reading gives. Saying which is the point: printing a
                    // per-frame track under a settled policy describes a bake that never happened.
                    filmcraft_codecs::insta360::Levelling::PerFrame => {
                        for index in &frames {
                            let t = filmcraft_time::Tick(index.saturating_mul(ticks_per_frame));
                            println!(
                                "  frame {index} attitude {:?}",
                                filmcraft_codecs::insta360::frame_attitude(stream, t, axes).0.map(|v| (v * 1e5).round() / 1e5)
                            );
                        }
                    }
                    other => println!(
                        "  every frame at the file's {other:?} turn {:?}",
                        filmcraft_codecs::insta360::settled_attitude(stream, axes).map(|a| a.0.map(|v| (v * 1e5).round() / 1e5))
                    ),
                }
            }
            Ok(None) => println!("{}: no trailer, so no attitude either", name(&opts.clip)),
            Err(e) => println!("{}: motion records unreadable: {e}", name(&opts.clip)),
        }
    }
    let mut lines = Vec::new();
    for index in &frames {
        let t = filmcraft_time::Tick(index.saturating_mul(ticks_per_frame));
        // A frame's own stitch (its bake, then the seam) is the slow part of a run, and the part
        // a sweep of many runs wants told about as it goes, so say so before asking for it.
        println!("  frame {index}…");
        let started = std::time::Instant::now();
        let ours_raw = src.video_frame(filmcraft_media::FrameRequest::full(t)).map_err(|e| format!("frame {index}: {e}"))?;
        println!("  frame {index} stitched in {:.2} s", started.elapsed().as_secs_f64());
        let ours = box_down(&ours_raw.luma8(), v.width.max(1) as usize, v.height.max(1) as usize, cw, ch);
        let reference = reference.frame(opts, *index, cw, ch)?;
        let c = Compared { index: *index, ours, reference, width: cw, height: ch };
        let band_rmse = c.region_rmse(|x, _| band_x(x, l, r, band));
        let off_rmse = c.region_rmse(|x, _| !band_x(x, l, r, band.max(cw / 16)));
        let nadir_rmse = c.region_rmse(|x, y| band_x(x, l, r, band) && y * 8 >= ch * 7);
        let whole_rmse = c.region_rmse(|_, _| true);
        let band_ssim = c.region_ssim(|x| band_x(x, l, r, band));
        profile(&c, &opts.profile, l, r, band);
        let doubling = if off_rmse > 1e-6 {
            band_rmse / off_rmse
        } else if band_rmse > 0.0 {
            999.0
        } else {
            1.0
        };
        lines.push(format!("frame {:>6}  band {band_rmse:.5}  off-band {off_rmse:.5}  bottom {nadir_rmse:.5}  whole {whole_rmse:.5}  band ssim {band_ssim:.4}  doubling {doubling:.2}", c.index));
        if !opts.no_dump {
            dump(&opts.out, &c, cw, ch, &opts.ffmpeg, !opts.skip_png);
        }
    }
    for line in &lines {
        println!("{line}");
    }
    report_spread(&lines);
    println!("spreads: {}", opts.out.display());
    Ok(())
}

/// The maker's render, in whichever shape it was saved.
enum Reference {
    Video(PathBuf),
    Sequence(PathBuf),
    Image(PathBuf),
}

impl Reference {
    fn open(opts: &Args) -> Result<Self, String> {
        let p = &opts.reference;
        if p.is_dir() {
            Ok(Self::Sequence(p.clone()))
        } else if p.is_file() {
            // A still picture the tools can read is an image; anything else is whatever
            // container ffmpeg picks up.
            let image = p.extension().is_some_and(|e| ["png", "jpg", "jpeg"].iter().any(|x| e.eq_ignore_ascii_case(x)));
            Ok(if image { Self::Image(p.clone()) } else { Self::Video(p.clone()) })
        } else {
            Err(format!("{} is not a file or a frame sequence directory", p.display()))
        }
    }

    /// The frame indices a sequence directory holds, ascending; `None` when the
    /// reference isn't a sequence and the caller should fall back to the clip's length.
    fn indices(&self) -> Option<Vec<i64>> {
        let Self::Sequence(dir) = self else { return None };
        let mut out = Vec::new();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                let path = e.path();
                let stem = path.file_stem()?.to_string_lossy().into_owned();
                if let Ok(i) = stem.parse::<i64>()
                    && matches!(path.extension().and_then(|e| e.to_str()), Some("png") | Some("jpg") | Some("jpeg"))
                {
                    out.push(i);
                }
            }
        }
        out.sort_unstable();
        (!out.is_empty()).then_some(out)
    }

    fn frame(&self, opts: &Args, index: i64, w: usize, h: usize) -> Result<Vec<u8>, String> {
        match self {
            Self::Video(file) => reference_frame(&opts.ffmpeg, file, index.saturating_add(opts.shift), w, h),
            Self::Image(file) => {
                let (gray, rw, rh) = gray_jpeg(file)?;
                Ok(if (rw, rh) == (w, h) { gray } else { box_down(&gray, rw, rh, w, h) })
            }
            Self::Sequence(dir) => {
                // The sequence's own numbering, offset by --shift so it can meet our indices.
                let wanted = index.saturating_add(opts.shift);
                let path = find_frame(dir, wanted).ok_or_else(|| format!("{} holds no frame {wanted}", dir.display()))?;
                let (gray, rw, rh) = gray_jpeg(&path)?;
                Ok(if (rw, rh) == (w, h) { gray } else { box_down(&gray, rw, rh, w, h) })
            }
        }
    }
}

/// The image in `dir` whose name is the frame index `want` (padded or not, either
/// picture format the exports come in).
fn find_frame(dir: &Path, want: i64) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let stem = path.file_stem().map(|s| s.to_string_lossy().parse::<i64>().ok())?;
            (stem? == want && matches!(path.extension().and_then(|x| x.to_str()), Some("png") | Some("jpg") | Some("jpeg"))).then_some(path)
        })
        .next()
}

/// A stitch result against one reference frame, on the comparison grid.
struct Compared {
    index: i64,
    ours: Vec<u8>,
    reference: Vec<u8>,
    width: usize,
    height: usize,
}

impl Compared {
    /// Root mean squared error over the pixels `keep` selects, as a fraction of full scale.
    fn region_rmse(&self, keep: impl Fn(usize, usize) -> bool) -> f64 {
        let (mut sum, mut n) = (0_f64, 0_u64);
        for y in 0..self.height {
            for x in 0..self.width {
                if keep(x, y) {
                    let d = i32::from(self.ours[y * self.width + x]) - i32::from(self.reference[y * self.width + x]);
                    sum += f64::from(d * d);
                    n += 1;
                }
            }
        }
        if n == 0 { 0.0 } else { (sum / n as f64).sqrt() / 255.0 }
    }

    /// Mean 8×8 block-SSIM over blocks starting inside the kept columns: a
    /// structure measure, so an exposure difference alone still scores — bands
    /// read low here only when the detail itself doubles.
    fn region_ssim(&self, keep_x: impl Fn(usize) -> bool) -> f64 {
        let (mut total, mut n) = (0_f64, 0_u64);
        for by in (0..self.height.saturating_sub(7)).step_by(8) {
            for bx in (0..self.width.saturating_sub(7)).step_by(8) {
                if keep_x(bx) {
                    total += ssim_block(&self.ours, &self.reference, self.width, bx, by);
                    n += 1;
                }
            }
        }
        if n == 0 { 1.0 } else { total / n as f64 }
    }
}

/// Structural similarity of one 8×8 luma patch pair (Wang constants at 8-bit).
fn ssim_block(a: &[u8], b: &[u8], stride: usize, x0: usize, y0: usize) -> f64 {
    let (mut sa, mut sb, mut saa, mut sbb, mut sab) = (0_f64, 0_f64, 0_f64, 0_f64, 0_f64);
    for y in y0..y0 + 8 {
        for x in x0..x0 + 8 {
            let va = f64::from(a[y * stride + x]);
            let vb = f64::from(b[y * stride + x]);
            sa += va;
            sb += vb;
            saa += va * va;
            sbb += vb * vb;
            sab += va * vb;
        }
    }
    let n = 64_f64;
    let (ma, mb) = (sa / n, sb / n);
    let (var_a, var_b, cov_ab) = (saa / n - ma * ma, sbb / n - mb * mb, sab / n - ma * mb);
    let (c1, c2) = (6.5025, 58.5225);
    ((2.0 * ma * mb + c1) * (2.0 * cov_ab + c2)) / ((ma * ma + mb * mb + c1) * (var_a + var_b + c2))
}

/// The seam columns of a 2:1 equirect from back-to-back fisheyes sit at the
/// longitudes ±90°; the nadir taper concentrates at the bottom of the same columns.
fn seam_columns(w: usize) -> (usize, usize) {
    (w / 4, 3 * w / 4)
}

fn band_x(x: usize, l: usize, r: usize, band: usize) -> bool {
    x.abs_diff(l) <= band || x.abs_diff(r) <= band
}

/// One band either side of each seam: half a percent of the frame wide.
fn band_px(w: usize) -> usize {
    (w / 200).max(2)
}

/// Where a graded frame's error sits. Region names, case-insensitive:
///
/// * `band` — the columns straddling either seam,
/// * `seam` — a narrow window at the boundary itself,
/// * `band_rows` — the band in eight row buckets, zenith first,
/// * `nadir` / `zenith` — the band's bottom and top eighths,
/// * `off` — everything outside the band,
/// * `cols` — the whole frame in buckets ~6° of longitude wide, so a moved boundary reads as a
///   spike at one bucket and a wrong belt shape as a wide one.
///
/// The band itself is switched with `FILMCRAFT_STITCH_BELT=cut|<degrees>` (see
/// [`filmcraft_codecs::stitch::Belt`], whose Debug form a run prints in its header), because a seam's
/// *place* and its belt's *width* are separate claims and a sweep has to say which it moved.
fn profile(c: &Compared, want: &[String], l: usize, r: usize, band: usize) {
    let (w, h) = (c.width, c.height);
    let in_band = |x: usize| band_x(x, l, r, band);
    let edge = (band / 4).max(1);
    let region = |keep: &dyn Fn(usize, usize) -> bool| c.region_rmse(keep);
    for name in want {
        match name.as_str() {
            "band" => println!("  profile band: rmse {:.5}", region(&|x, _| in_band(x))),
            "seam" => println!("  profile seam: rmse {:.5}", region(&|x, _| x.abs_diff(l) <= edge || x.abs_diff(r) <= edge)),
            "nadir" => println!("  profile nadir: rmse {:.5}", region(&|x, y| in_band(x) && y * 8 >= h * 7)),
            "zenith" => println!("  profile zenith: rmse {:.5}", region(&|x, y| in_band(x) && y * 8 < h)),
            "off" => println!("  profile off-band: rmse {:.5}", region(&|x, _| !in_band(x))),
            "band_rows" => {
                let rows: Vec<String> = (0..8)
                    .map(|i| {
                        let (y0, y1) = (h * i / 8, h * (i + 1) / 8);
                        format!("{:.5}", region(&|x, y| in_band(x) && (y0..y1).contains(&y)))
                    })
                    .collect();
                println!("  profile band rows, zenith first: {}", rows.join(", "));
            }
            "cols" => {
                let bucket = (w / 32).clamp(1, 60);
                let cols: Vec<String> = (0..w).step_by(bucket).map(|x0| format!("{:.5}", region(&|x, _| x0 <= x && x < (x0 + bucket).min(w)))).collect();
                println!("  profile columns, {} wide: {}", bucket, cols.join(", "));
            }
            other => println!("  profile {other}: unknown region (band, seam, band_rows, nadir, zenith, off, cols)"),
        }
    }
}

/// Box-average a luma plane down, so a wide stitch and a narrower render compare
/// on one grid; a box filter adds no ringing of its own to judge a seam against.
fn box_down(src: &[u8], w: usize, h: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut out = vec![0_u8; dw * dh];
    for oy in 0..dh {
        let y0 = (oy * h / dh).min(h - 1);
        let y1 = ((oy + 1) * h / dh).max(y0 + 1).min(h);
        for ox in 0..dw {
            let x0 = (ox * w / dw).min(w - 1);
            let x1 = ((ox + 1) * w / dw).max(x0 + 1).min(w);
            let (mut sum, mut n) = (0_u64, 0_u64);
            for y in y0..y1 {
                for x in x0..x1 {
                    sum += u64::from(src[y * w + x]);
                    n += 1;
                }
            }
            out[oy * dw + ox] = (sum / n.max(1)).min(255) as u8;
        }
    }
    out
}

/// The reference frame at a time offset, grayscale, at the comparison size.
/// One frame of a reference video, counted from its first frame. `select` picks the
/// index exactly, where seeking by timestamp lands on its neighbour whenever the
/// reference is cut at a rate with a rounding in it.
fn reference_frame(ffmpeg: &str, file: &Path, index: i64, w: usize, h: usize) -> Result<Vec<u8>, String> {
    let mut child = Command::new(ffmpeg)
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(file)
        .args([
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-vf",
            &format!("select='eq(n\\,{index})',scale={w}:{h}:flags=area,format=gray"),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "gray",
            "-",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{ffmpeg}: {e} (pass --ffmpeg PATH if it lives elsewhere)"))?;
    let mut out = Vec::new();
    if let Some(so) = child.stdout.as_mut() {
        so.read_to_end(&mut out).map_err(|e| e.to_string())?;
    }
    let done = child.wait_with_output().map_err(|e| e.to_string())?;
    if !done.status.success() {
        return Err(format!("{ffmpeg} reference decode failed: {}", String::from_utf8_lossy(&done.stderr).trim()));
    }
    if out.len() < w * h {
        return Err(format!("{ffmpeg} returned {} of the {} bytes of one frame", out.len(), w * h));
    }
    out.truncate(w * h);
    Ok(out)
}

/// Writes the frame pair and a 4×-gain |difference| as PGMs, converted to PNG
/// too when an ffmpeg is around, so a diff can be eyed without a viewer.
fn dump(out_dir: &Path, c: &Compared, w: usize, h: usize, ffmpeg: &str, png: bool) {
    let index = c.index;
    let (ours, reference) = (&c.ours, &c.reference);
    let mut diff = Vec::with_capacity(ours.len());
    for (a, b) in ours.iter().zip(reference.iter()) {
        diff.push(i16::from(*a).saturating_sub(i16::from(*b)).abs().min(63) as u8 * 4);
    }
    for (label, data) in [("ours", ours.as_slice()), ("reference", reference.as_slice()), ("diff-4x", diff.as_slice())] {
        let path = out_dir.join(format!("{label}-{index:06}.pgm"));
        let header = format!("P5\n{w} {h}\n255\n");
        if std::fs::write(&path, [header.as_bytes(), data].concat()).is_err() {
            continue;
        }
        if png && !ffmpeg.is_empty() {
            let _ = Command::new(ffmpeg)
                .args(["-v", "error", "-y", "-nostdin", "-i", &path.display().to_string(), &path.with_extension("png").display().to_string()])
                .status();
        }
    }
}

/// Band error across the sampled frames: the floor is the tolerance the
/// acceptance rule quotes, and the swing between consecutive samples is the
/// wobble the gyro term has to remove.
fn report_spread(lines: &[String]) {
    let bands: Vec<f64> = lines.iter().filter_map(|l| l.split("band ").nth(1)?.split(' ').next()?.parse().ok()).collect();
    if bands.len() < 2 {
        return;
    }
    let (min, max) = bands.iter().fold((f64::INFINITY, 0_f64), |(lo, hi), b| (lo.min(*b), hi.max(*b)));
    let swing = bands.windows(2).map(|p| (p[1] - p[0]).abs()).fold(0_f64, f64::max);
    println!("seam band: min {min:.5}, max {max:.5}, swing {swing:.5} (full-scale fractions across {} frames)", bands.len());
}

fn default_frames(last: i64) -> Vec<i64> {
    let (start, end) = (last / 5, last * 4 / 5);
    (start..=end).step_by(((end - start) / 5).max(1) as usize).collect()
}

fn frame_range(frames: &[i64]) -> String {
    match (frames.first(), frames.last()) {
        (Some(a), Some(b)) if a == b => a.to_string(),
        (Some(a), Some(b)) => format!("{a}…{b}"),
        _ => "none".to_string(),
    }
}

fn name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

struct Args {
    clip: PathBuf,
    reference: PathBuf,
    frames: Option<Vec<i64>>,
    size: Option<(usize, usize)>,
    out: PathBuf,
    shift: i64,
    ffmpeg: String,
    skip_png: bool,
    /// Which of the 24 ways a sensor's axes could sit inside the camera is used to read a
    /// file's attitude; `AxisMap::ALL` is the sweep, so a new device's mounting is one number.
    /// `None` keeps the mounting this build measured, which is what every other caller gets.
    axes: Option<usize>,
    /// Score the calibration's own frame, levelled by nothing: how a tier is measured with
    /// and without the attitude tier.
    no_attitude: bool,
    per_frame: bool,
    /// Write no `ours`/`reference`/`diff` spreads: a sweep of a hundred runs scores numbers and
    /// means to eye none of their frames.
    no_dump: bool,
    /// Where a frame's disagreement sits, not just how much of it there is: the named regions'
    /// errors and a per-column profile. A boundary in the wrong place shows at the columns it moved
    /// through; a wrong parallax depth shows across the whole band. See `profile`.
    profile: Vec<String>,
}

impl Args {
    /// The mounting this run reads a file's sensor axes as: `None` is the one this build measured
    /// for its parts, an index is the sweep `insv_parity` was given for a device nobody has
    /// levelled yet.
    fn mounting(&self) -> Result<filmcraft_codecs::gyro::AxisMap, String> {
        match self.axes {
            None => Ok(filmcraft_codecs::gyro::AxisMap::default()),
            Some(n) => filmcraft_codecs::gyro::AxisMap::ALL
                .get(n)
                .copied()
                .ok_or_else(|| format!("--axes names mounting {n}, and a sensor has {} of them", filmcraft_codecs::gyro::AxisMap::ALL.len())),
        }
    }
}

const USAGE: &str = "usage: insv_parity CLIP REFERENCE [--frames START-END-STEP] [--size WxH] [--out DIR] [--shift N] [--ffmpeg BIN] [--skip-png] [--axes N] [--no-attitude] [--per-frame] [--no-dump] [--profile LIST]";

impl Args {
    fn parse(argv: Vec<String>) -> Result<Self, String> {
        let mut pos: Vec<String> = Vec::new();
        let mut frames = None;
        let mut size = None;
        let mut out = None;
        let mut shift = 0_i64;
        let mut ffmpeg = "ffmpeg".to_string();
        let mut skip_png = false;
        let mut axes = None;
        let mut no_attitude = false;
        let mut per_frame = false;
        let mut no_dump = false;
        let mut profile: Vec<String> = Vec::new();
        let mut i = 0;
        while i < argv.len() {
            let flag_value = |at: usize| argv.get(at + 1).cloned().ok_or_else(|| format!("{} needs a value", argv[at]));
            match argv[i].as_str() {
                "--frames" => {
                    let spec = flag_value(i)?;
                    frames = Some(parse_span(&spec)?);
                    i += 2;
                }
                "--size" => {
                    let v = flag_value(i)?;
                    let (w, h) = v.rsplit_once('x').ok_or_else(|| format!("--size wants WxH, got {v}"))?;
                    size = Some((w.parse::<usize>().map_err(|e| e.to_string())?, h.parse::<usize>().map_err(|e| e.to_string())?));
                    i += 2;
                }
                "--out" => {
                    out = Some(PathBuf::from(flag_value(i)?));
                    i += 2;
                }
                "--shift" => {
                    shift = flag_value(i)?.parse::<i64>().map_err(|e: std::num::ParseIntError| e.to_string())?;
                    i += 2;
                }
                "--ffmpeg" => {
                    ffmpeg = flag_value(i)?;
                    i += 2;
                }
                "--skip-png" => {
                    skip_png = true;
                    i += 1;
                }
                "--axes" => {
                    axes = Some(flag_value(i)?.parse::<usize>().map_err(|e: std::num::ParseIntError| e.to_string())?);
                    i += 2;
                }
                "--no-attitude" => {
                    no_attitude = true;
                }
                "--per-frame" => {
                    per_frame = true;
                    i += 1;
                }
                "--no-dump" => {
                    no_dump = true;
                    i += 1;
                }
                "--profile" => {
                    let spec = argv.get(i + 1).cloned().ok_or("--profile wants a comma-separated region list")?;
                    profile = spec.split(',').map(|r| r.trim().to_ascii_lowercase()).filter(|r| !r.is_empty()).collect();
                    i += 2;
                }
                "-h" | "--help" => return Err(USAGE.to_string()),
                a if a.starts_with("--") => return Err(format!("unknown flag {a}\n{USAGE}")),
                _ => {
                    pos.push(argv[i].clone());
                    i += 1;
                }
            }
        }
        if pos.len() != 2 {
            return Err(USAGE.to_string());
        }
        let clip = PathBuf::from(&pos[0]);
        let reference = PathBuf::from(&pos[1]);
        if !clip.is_file() {
            return Err(format!("{} is not a file", clip.display()));
        }
        let default_out = PathBuf::from(format!("target/insv-parity/{}", name(&clip)));
        Ok(Self { clip, reference, frames, size, out: out.unwrap_or(default_out), shift, ffmpeg, skip_png, axes, no_attitude, per_frame, no_dump, profile })
    }
}

/// `START-END-STEP` frame selection, both ends inclusive.
fn parse_span(spec: &str) -> Result<Vec<i64>, String> {
    let (a, rest) = spec.split_once('-').ok_or_else(|| format!("--frames wants START-END-STEP, got {spec}"))?;
    let (b, c) = rest.rsplit_once('-').ok_or_else(|| format!("--frames wants START-END-STEP, got {spec}"))?;
    let (start, end, step) =
        (a.parse::<i64>().map_err(|e| e.to_string())?, b.parse::<i64>().map_err(|e| e.to_string())?, c.parse::<usize>().map_err(|e| e.to_string())?.max(1));
    if end < start {
        return Err(format!("--frames end {end} sits before start {start}"));
    }
    Ok((start..=end).step_by(step).collect())
}

/// Open one `.insv` alone or its spanned family, exactly as `insv_stitch` does, with the
/// attitude tier decided: `Levelling::Off` is how `--no-attitude` reaches a video, since a
/// registry opener is a function pointer and cannot be told anything.
fn open(path: &Path, levelling: filmcraft_codecs::insta360::Levelling, axes: filmcraft_codecs::gyro::AxisMap) -> Result<SharedSource, MediaError> {
    let single = |p: &Path| -> Result<SharedSource, MediaError> {
        let r = filmcraft_media::reader::FileReader::open(p).map_err(|e| MediaError::Io(format!("{}: {e}", p.display())))?;
        let reader = Arc::new(r) as filmcraft_media::SharedReader;
        // This module decides its own containers, levelled as asked; anything it refuses (or a
        // clip whose levelling it read the same way playback would) goes to the plain openers.
        if let Some(opened) = filmcraft_codecs::insta360::open_levelling(&name(p), &reader, levelling, axes) {
            return opened;
        }
        filmcraft_media::reader::open_reader(&name(p), reader, &filmcraft_codecs::reader_openers(), &filmcraft_codecs::openers())
    };
    let found = path.file_name().map(|n| n.to_string_lossy().to_string()).and_then(|n| filmcraft_codecs::insta360::spanned_part(&n));
    let Some((prefix, _)) = found else { return single(path) };
    let Some(dir) = path.parent() else { return single(path) };
    let Ok(entries) = std::fs::read_dir(dir) else { return single(path) };
    let mut parts: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            filmcraft_codecs::insta360::spanned_part(&n).filter(|(p, _)| *p == prefix).map(|(_, seg)| (seg, e.path()))
        })
        .collect();
    parts.sort_by_key(|(seg, _)| *seg);
    if parts.len() < 2 {
        return single(path);
    }
    let opened: Result<Vec<SharedSource>, MediaError> = parts.iter().map(|(_, p)| single(p)).collect();
    match opened.and_then(|v| filmcraft_codecs::SpannedSource::new(&name(path), v).map(|s| Arc::new(s) as SharedSource)) {
        Ok(s) => Ok(s),
        // parts that will not join (or did not open): the file still plays standalone
        Err(_) => single(path),
    }
}
