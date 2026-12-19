//! Opt-in Windows Program monitor benchmarks, independent of display refresh.
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    Normal,
    Hz240,
    Unlimited,
}

impl Mode {
    pub(super) fn parse(value: Option<&str>) -> Self {
        match value {
            Some("240") => Self::Hz240,
            Some("unlimited") => Self::Unlimited,
            _ => Self::Normal,
        }
    }
}

#[derive(Default)]
pub(crate) struct Benchmark {
    pub(super) mode: Mode,
    // Only fixed stage names and built-in panel names are ever used.
    totals: BTreeMap<&'static str, (u64, Duration)>,
}

impl Benchmark {
    pub(crate) fn enabled(&self) -> bool {
        self.mode != Mode::Normal
    }

    pub(crate) fn start(&self, playing: bool) -> Option<Instant> {
        (playing && self.enabled()).then(Instant::now)
    }

    pub(crate) fn end(&mut self, stage: &'static str, start: Option<Instant>) {
        if let Some(start) = start {
            self.add(stage, start.elapsed());
        }
    }

    pub(crate) fn count(&mut self, stage: &'static str) {
        self.add(stage, Duration::ZERO);
    }

    fn add(&mut self, stage: &'static str, duration: Duration) {
        let (count, time) = self.totals.entry(stage).or_default();
        *count += 1;
        *time += duration;
    }

    pub(crate) fn previous_frame(&mut self, seconds: Option<f32>) {
        if let Some(time) = seconds.and_then(|s| Duration::try_from_secs_f32(s).ok()) {
            self.add("eframe", time);
        }
    }

    pub(crate) fn stats(&self, active: bool) -> serde_json::Value {
        let requested = match self.mode {
            Mode::Normal => return serde_json::Value::Null,
            Mode::Hz240 => "240",
            Mode::Unlimited => "unlimited",
        };
        let stages: BTreeMap<_, _> =
            self.totals.iter().map(|(name, (count, time))| (name, serde_json::json!({"count": count, "ms": time.as_secs_f64()*1000.0}))).collect();
        serde_json::json!({"requested": requested, "mailboxActive": active, "stages": stages})
    }
}
