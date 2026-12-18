//! MXF output of the stepped exporter: OP1a (one file, frame-wrapped picture + one PCM track) or
//! OP-Atom (Avid style: the picture in `path`, one mono PCM file per audio channel next to it,
//! `<stem>_A1.mxf`, `<stem>_A2.mxf`, …), written with [`craft_media::mxf::MxfWriter`].

use craft_media::mxf::{
    CodedKind, ColorSpace, FrameInfo, MxfWriter, PackageIds, Pattern, PictureCoding, PictureDesc, Rational, SoundDesc, StartTimecode, Timestamp, WriterConfig,
};
use filmcraft_time::FrameRate;

use crate::{ColorSignal, EncodedPacket, ExportError, ExportSettings, Format, H264Profile, Out, Result};

/// The identification set FilmCraft's MXF files carry (company, product, version).
fn named(cfg: &mut WriterConfig) {
    cfg.company = "FilmCraft".into();
    cfg.product = "FilmCraft".into();
    cfg.version = env!("CARGO_PKG_VERSION").into();
}

/// Paths of the OP-Atom audio files for an export to `path` with `channels` channels.
pub fn opatom_audio_paths(path: &str, channels: usize) -> Vec<String> {
    let p = std::path::Path::new(path);
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "export".into());
    (1..=channels)
        .map(|k| {
            let name = format!("{stem}_A{k}.mxf");
            match p.parent().filter(|d| !d.as_os_str().is_empty()) {
                Some(d) => d.join(name).to_string_lossy().to_string(),
                None => name,
            }
        })
        .collect()
}

fn io(e: std::io::Error) -> ExportError {
    ExportError::Io(e.to_string())
}

/// The picture essence description for an export (codec from the MXF video codec setting).
fn picture(settings: &ExportSettings, w: u32, h: u32) -> PictureDesc {
    let coding = match settings.video_format() {
        Format::ProRes => {
            use craft_video::prores::Profile;
            PictureCoding::ProRes {
                profile: match crate::prores_profile(&settings.prores_profile) {
                    Profile::Proxy => 1,
                    Profile::Lt => 2,
                    Profile::Standard => 3,
                    Profile::Hq => 4,
                    Profile::P4444 => 5,
                    Profile::P4444Xq => 6,
                },
            }
        }
        Format::H264 => PictureCoding::Avc {
            profile_idc: match settings.h264_profile {
                H264Profile::Baseline => 66,
                H264Profile::Main => 77,
                H264Profile::High => 100,
                H264Profile::High10 => 110,
            },
            intra: settings.h264_intra_only,
        },
        _ => PictureCoding::Vc3 { cid: crate::dnx_profile(&settings.dnx_profile).cid() },
    };
    let mut d = PictureDesc::new(coding, w, h);
    if matches!(coding, PictureCoding::Avc { .. }) {
        d.depth = u32::from(settings.h264_profile.bit_depth());
    }
    d.color = match settings.signal {
        s if s == ColorSignal::PQ => ColorSpace::Rec2020Pq,
        s if s == ColorSignal::HLG => ColorSpace::Rec2020Hlg,
        _ => ColorSpace::Rec709,
    };
    if let Some((n, dn)) = settings.pixel_aspect.filter(|(n, d)| *n > 0 && *d > 0 && n != d) {
        let (a, b) = (w as u64 * n as u64, h as u64 * dn as u64);
        let g = gcd(a, b);
        d.aspect = Rational::new((a / g) as i32, (b / g) as i32);
    }
    d
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a.max(1) } else { gcd(b, a % b) }
}

/// Everything the MXF muxer needs from the export.
pub(crate) struct MxfSetup<'a> {
    pub settings: &'a ExportSettings,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub rate: FrameRate,
    /// (sample rate, channels) of the audio, if any.
    pub audio: Option<(u32, usize)>,
    /// Start timecode in frames of `rate`, and drop-frame.
    pub timecode: (i64, bool),
}

/// An MXF export in progress.
pub(crate) struct MxfMux {
    video: MxfWriter<Out>,
    /// OP-Atom: one writer per audio channel.
    audio: Vec<(String, MxfWriter<Out>)>,
    atom: bool,
    bits: u32,
    channels: usize,
    /// Stored pictures so far, and the composition offset of the first (H.264 reorder delay).
    stored: i64,
    first_offset: Option<i64>,
    max_display: i64,
    frame_den: i64,
}

impl MxfMux {
    pub fn new(s: MxfSetup) -> Result<Self> {
        let settings = s.settings;
        let atom = settings.format == Format::MxfOpAtom;
        let linked = settings.requires_linked_composition();
        let rate = Rational::new(s.rate.num as i32, s.rate.den as i32);
        let now = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let seed = format!("{}|{now}", settings.path);
        let ids = PackageIds::from_seed(&seed, &s.name);
        // integers only: `ExportSettings::validate` refuses float PCM in MXF
        let bits = u32::from(settings.audio.sample_format().bits());
        let mut cfg = WriterConfig::new(if atom { Pattern::OpAtom } else { Pattern::Op1a }, rate, ids.clone());
        named(&mut cfg);
        cfg.picture = Some(picture(settings, s.width, s.height));
        cfg.modified = Timestamp::from_unix((now / 1_000_000_000) as i64);
        cfg.timecode = Some(StartTimecode { frames: s.timecode.0, rate, drop_frame: s.timecode.1 && s.rate.supports_drop_frame() });
        if !atom && let Some((sr, ch)) = s.audio {
            cfg.sound = vec![SoundDesc { sample_rate: sr, channels: ch as u32, bits }];
        }
        let mut audio = Vec::new();
        let video = (|| {
            if atom && let Some((sr, ch)) = s.audio {
                for (k, path) in opatom_audio_paths(&settings.path, ch).into_iter().enumerate() {
                    // Avid style: the files share the material package; each has its own file package.
                    let mut a = WriterConfig::new(
                        Pattern::OpAtom,
                        rate,
                        PackageIds {
                            material: ids.material,
                            file: craft_media::mxf::Umid::from_seed(format!("file:{seed}:A{}", k + 1).as_bytes()),
                            material_name: ids.material_name.clone(),
                            file_name: format!("{} A{}", s.name, k + 1),
                        },
                    );
                    named(&mut a);
                    a.first_track_id = 3 + k as u32;
                    a.sound = vec![SoundDesc { sample_rate: sr, channels: 1, bits }];
                    a.timecode = cfg.timecode;
                    a.modified = cfg.modified;
                    let out = Out::create_new_video_path(settings, &path, linked)?;
                    audio.push((path, MxfWriter::new(out, a).map_err(io)?));
                }
            }
            // OP-Atom with audio cannot replace an existing set atomically. Stage
            // linked sets only for fresh paths, including the picture itself.
            let out = if audio.is_empty() { Out::create_video(settings, linked)? } else { Out::create_new_video_path(settings, &settings.path, linked)? };
            MxfWriter::new(out, cfg).map_err(io)
        })();
        let video = match video {
            Ok(video) => video,
            Err(error) => {
                // An exclusive export created these audio files itself: do not leave them behind
                // when the picture file cannot be opened. Close them first.
                let created: Vec<String> = audio.drain(..).map(|(path, _)| path).collect();
                if settings.exclusive_output && settings.sink.is_none() {
                    for path in created {
                        let _ = std::fs::remove_file(path);
                    }
                }
                return Err(error);
            }
        };
        Ok(MxfMux {
            video,
            audio,
            atom,
            bits,
            channels: s.audio.map_or(0, |a| a.1),
            stored: 0,
            first_offset: None,
            max_display: -1,
            frame_den: s.rate.den.max(1),
        })
    }

    pub fn write_video(&mut self, packets: Vec<EncodedPacket>) -> Result<()> {
        for p in packets {
            let intra = !matches!(self.video.config().picture.as_ref().map(|p| p.coding), Some(PictureCoding::Avc { .. }));
            let info = if intra {
                FrameInfo::intra()
            } else {
                // display position from the composition offset (pts − dts) relative to the first
                let off = p.composition_offset as i64;
                let first = *self.first_offset.get_or_insert(off);
                let display = self.stored + (off - first) / self.frame_den;
                let kind = if p.key {
                    CodedKind::Intra
                } else if display < self.max_display {
                    CodedKind::Bidirectional
                } else {
                    CodedKind::Predicted
                };
                self.max_display = self.max_display.max(display);
                FrameInfo { key: p.key, kind, display: Some(display) }
            };
            self.video.push_picture(&p.data, info).map_err(io)?;
            self.stored += 1;
        }
        Ok(())
    }

    pub fn write_audio(&mut self, planar: &[Vec<f32>]) -> Result<()> {
        if self.channels == 0 || planar.first().is_none_or(Vec::is_empty) {
            return Ok(());
        }
        if self.atom {
            for (k, (_, w)) in self.audio.iter_mut().enumerate() {
                if let Some(c) = planar.get(k) {
                    w.push_sound(0, &craft_media::mxf::encode_pcm(std::slice::from_ref(c), self.bits)).map_err(io)?;
                }
            }
            Ok(())
        } else {
            self.video.push_sound(0, &craft_media::mxf::encode_pcm(planar, self.bits)).map_err(io)
        }
    }

    /// Finish every file; returns (total bytes, extra files written besides `settings.path`).
    pub fn finish(self, settings: &ExportSettings, progress: &crate::Progress) -> Result<(u64, Vec<String>)> {
        let video = self.video.finish().map_err(io)?;
        if self.audio.is_empty() {
            return Ok((video.finish_video(settings, progress)?, Vec::new()));
        }
        // Finish every muxer before publishing any file. For staged sets the
        // picture is published last, so a failed sound file never leaves a
        // picture pointing at an incomplete set. Preserve sink delivery order.
        let mut files = Vec::with_capacity(self.audio.len() + 1);
        files.push((settings.path.clone(), video));
        for (path, w) in self.audio {
            files.push((path, w.finish().map_err(io)?));
        }
        for (_, out) in &mut files {
            out.preflight_video(progress)?;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(files[0].1, Out::Staged(..)) {
            files.rotate_left(1);
        }
        let mut total = 0;
        let mut extra = Vec::new();
        let mut group = crate::output::VideoGroup::default();
        for (path, out) in files {
            match out.finish_video_path(settings, &path, progress, Some(&mut group)) {
                Ok(bytes) => total += bytes,
                Err(error) => return Err(group.rollback(error)),
            }
            if path != settings.path {
                extra.push(path);
            }
        }
        Ok((total, extra))
    }
}
