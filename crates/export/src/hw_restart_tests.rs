//! What the job says of a hardware encoder that was started again, or that stopped.

use filmcraft_isobmff::{AvcConfig, SampleEntry};

use crate::tests::project;
use crate::{EncodedPacket, EncoderFrame, ExportError, ExportSettings, Format, FrameRate, Progress, Result, VideoEncoder, export};

/// A made-up hardware encoder: started again at picture 5, or stopped for good at picture 10.
struct Shaky {
    stops: bool,
    restarts: Vec<u64>,
    stopped: Option<u64>,
}

impl VideoEncoder for Shaky {
    fn sample_entry(&self) -> SampleEntry {
        SampleEntry::avc(AvcConfig::new(vec![vec![0x67, 0x64, 0x00, 0x28]], vec![vec![0x68, 0xee, 0x3c, 0x80]], 4), 320, 180)
    }

    fn timescale(&self) -> u32 {
        24
    }

    fn encode(&mut self, frame: &EncoderFrame<'_>) -> Result<Vec<EncodedPacket>> {
        if self.stops && frame.index == 10 {
            self.stopped = Some(10);
            return Err(ExportError::Encode("the made-up hardware gave up".into()));
        }
        if !self.stops && frame.index == 5 {
            self.restarts.push(5);
        }
        Ok(vec![EncodedPacket { data: vec![0, 0, 0, 1, 0x65, 0x88], key: true, duration: 1, composition_offset: 0 }])
    }

    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }

    fn take_restarts(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.restarts)
    }

    fn stopped_at(&self) -> Option<u64> {
        self.stopped
    }

    fn hardware(&self) -> Option<&'static str> {
        Some("made-up hardware")
    }
}

/// Takes only the exports this file marks, so the process-global registry stays harmless to the other tests.
fn shaky(format: Format, _w: u32, _h: u32, _rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    let marked = format == Format::H264 && s.path.contains("made-up-shaky");
    marked.then(|| Ok(Box::new(Shaky { stops: s.path.contains("stops"), restarts: Vec::new(), stopped: None }) as Box<dyn VideoEncoder>))
}

fn settings(name: &str) -> ExportSettings {
    let path = std::env::temp_dir().join(format!("fc-export-{}-made-up-shaky-{name}.mp4", std::process::id())).to_string_lossy().into_owned();
    ExportSettings { format: Format::H264, path, include_audio: false, ..Default::default() }
}

#[test]
fn a_restart_of_the_hardware_encoder_is_a_warning_with_its_time() {
    crate::register_encoder(shaky);
    let (p, seq, m) = project();
    let s = settings("restarts");
    let report = export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let _ = std::fs::remove_file(&s.path);
    assert!(report.warnings.iter().any(|w| w.contains("started again at 00:00:00:05")), "{:?}", report.warnings);
}

#[test]
fn a_hardware_encoder_that_stops_is_named_with_its_time() {
    crate::register_encoder(shaky);
    let (p, seq, m) = project();
    let s = settings("stops");
    let error = export(&p, seq, &s, &m, &Progress::default()).unwrap_err().to_string();
    let _ = std::fs::remove_file(&s.path);
    assert!(error.contains("stopped at 00:00:00:10"), "{error}");
}
