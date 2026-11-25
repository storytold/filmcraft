//! The time strip and the waveform under a monitor.

#![allow(dead_code)] // P3(monitors-w12): mn.A8, no reader yet

use filmcraft_time::{FrameRate, Tick};

use crate::FilmcraftApp;
use crate::panels::monitor::Which;

/// Ticks in one sample at 48 kHz.
pub(crate) const TICKS_PER_SAMPLE_48K: f64 = filmcraft_time::TICKS_PER_SECOND as f64 / 48_000.0;

/// What the strip and the waveform of a monitor show: the strip's origin, end, rate, format and marks.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StripCtx {
    /// The time at the strip's left end.
    pub origin: Tick,
    /// The time at the strip's right end.
    pub end: Tick,
    /// The monitor's current time.
    pub time: Tick,
    /// The frame rate the strip counts in.
    pub rate: FrameRate,
    /// How the strip shows times.
    pub format: craft::timeline::TimeFormat,
    /// The In mark.
    pub mark_in: Option<Tick>,
    /// The Out mark.
    pub mark_out: Option<Tick>,
}

/// The time strip of `which`.
pub(crate) fn strip(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which, ctx: &StripCtx) {
    let _ = (app, ui, which, ctx);
    todo!("mn.A8")
}

/// The waveform of `which`.
pub(crate) fn waveform(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which, ctx: &StripCtx) {
    let _ = (app, ui, which, ctx);
    todo!("mn.A8")
}
