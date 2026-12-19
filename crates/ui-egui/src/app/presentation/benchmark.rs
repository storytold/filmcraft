//! Opt-in Vulkan Program monitor benchmarks, independent of display refresh.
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
    previous: Option<(bool, u64)>,
    after_layout: u64,
    after_replay: u64,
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

    // A gap becomes visible on the next refresh. Charge it to the pass
    // preceding that refresh, even if the new pass uses a different path.
    pub(crate) fn workspace(&mut self, start: Option<Instant>, replay: Option<bool>, missed: u64) {
        let Some(start) = start else {
            self.previous = None;
            return;
        };
        let duration = start.elapsed();
        self.add("workspace", duration);
        let Some(replay) = replay else {
            self.previous = None;
            return;
        };
        self.add(if replay { "dockedPicture" } else { "fullWorkspace" }, duration);
        if let Some((was_replay, before)) = self.previous.replace((replay, missed)) {
            let gaps = missed.saturating_sub(before);
            if was_replay {
                self.after_replay += gaps;
            } else {
                self.after_layout += gaps;
            }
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
        serde_json::json!({
            "requested": requested, "mailboxActive": active, "stages": stages,
            "missedRefreshes": {"afterFullWorkspace": self.after_layout, "afterDockedPicture": self.after_replay}
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_gaps_follow_the_previous_completed_pass_and_stop_at_interruptions() {
        let mut bench = Benchmark { mode: Mode::Unlimited, ..Default::default() };
        bench.workspace(Some(Instant::now()), Some(false), 0);
        bench.workspace(Some(Instant::now()), Some(true), 3);
        bench.workspace(Some(Instant::now()), Some(false), 4);
        bench.workspace(Some(Instant::now()), None, 6);
        bench.workspace(Some(Instant::now()), Some(true), 9);
        bench.workspace(None, None, 9);
        bench.workspace(Some(Instant::now()), Some(true), 0);
        let stats = bench.stats(true);
        assert_eq!(stats["missedRefreshes"]["afterFullWorkspace"], 3);
        assert_eq!(stats["missedRefreshes"]["afterDockedPicture"], 1);
        assert_eq!(stats["stages"]["fullWorkspace"]["count"], 2);
        assert_eq!(stats["stages"]["dockedPicture"]["count"], 3);
        assert_eq!(stats["stages"]["workspace"]["count"], 6);
    }
}
