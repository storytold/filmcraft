//! Long recordings: whether to transcribe in one pass or in parts ([`plan`]), and where the parts
//! of an unfinished run are kept so the next run continues from them ([`Store`]).
//!
//! In one pass, Whisper analyses the whole recording at once: the samples, a padded copy, the
//! power spectrum and the mel spectrogram all live in memory (about 1 GB per hour plus the model).
//! In parts, each part of about ten minutes is decoded, transcribed and saved before the next one,
//! so memory stays at one part's worth and a run that stops (Cancel, an error, the app closing)
//! continues where it stopped. Parts end at the quietest point near their end, so a word is rarely
//! cut in two.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use filmcraft_project::Transcript;

/// Speech rate samples per second.
const RATE: u64 = craft_asr::transcribe::SAMPLE_RATE as u64;
/// The length of a part; the cut is the quietest point in the last [`CUT_SEARCH_SECONDS`].
pub(crate) const PART_SECONDS: u64 = 600;
pub(crate) const CUT_SEARCH_SECONDS: u64 = 60;
/// Recordings shorter than this are transcribed in one pass without asking.
const ASK_FROM_SECONDS: u64 = 20 * 60;
/// Recordings this long are transcribed in parts unless the memory is known to be ample.
const LONG_SECONDS: u64 = 60 * 60;
/// Resume folders older than this are removed.
const KEEP_DAYS: u64 = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    Whole,
    Segmented,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Whole => "whole",
            Mode::Segmented => "segmented",
        }
    }

    /// `whole` / `segmented`; `auto` and anything else is `None` (follow the plan).
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "whole" => Some(Mode::Whole),
            "segmented" => Some(Mode::Segmented),
            _ => None,
        }
    }
}

/// What [`plan`] recommends for one recording, and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub duration_seconds: f64,
    /// Estimated memory of a one-pass run.
    pub need_bytes: u64,
    /// Memory available for it (physical memory free minus the "RAM reserved for other
    /// applications" setting), when the host can tell.
    pub available_bytes: Option<u64>,
    /// Effective duration of each part (zero is never returned).
    pub part_seconds: u64,
    /// Number of parts at the selected duration.
    pub parts: u64,
    pub recommended: Mode,
    /// `short`, `resume`, `memory`, `fits` or `long` (see [`plan`]).
    pub reason: &'static str,
    /// Seconds already transcribed by an unfinished run, and the total.
    pub resume: Option<(f64, f64)>,
    /// Whether the host should let the user choose (long recordings only).
    pub ask_user: bool,
}

/// Approximate size of a speech model in memory.
fn model_bytes(model: &str) -> u64 {
    match model {
        "whisper-tiny" => 250_000_000,
        "whisper-base" => 450_000_000,
        "whisper-small" => 1_300_000_000,
        _ => 1_500_000_000,
    }
}

/// Estimated peak memory of transcribing `samples` (speech rate) in one pass with `model`: the
/// samples and their padded copy (f32), the power spectrum (201 bins) and the mel spectrogram (80
/// bands) at one frame per 160 samples, and the model.
pub fn need_bytes(samples: u64, model: &str) -> u64 {
    let frames = samples / 160;
    samples
        .saturating_mul(4 * 2)
        .saturating_add(frames.saturating_mul(201 * 4))
        .saturating_add(frames.saturating_mul(80 * 4))
        .saturating_add(model_bytes(model))
}

/// The recommendation for a recording of `samples` (speech rate), checked in this order:
/// 1. `resume`: an unfinished run left parts → in parts (it continues);
/// 2. `short`: under 20 minutes → one pass, without asking;
/// 3. `memory`: the one-pass estimate exceeds current available memory → in parts;
/// 4. `fits`: it fits current available memory and is under an hour → one pass;
/// 5. `long`: otherwise (an hour or more, or the memory is unknown) → in parts.
pub fn plan(samples: u64, model: &str, available: Option<u64>, resumed_samples: Option<u64>, requested_part_seconds: u64) -> Plan {
    plan_with_model_loaded(samples, model, available, resumed_samples, requested_part_seconds, false)
}

/// Plan when the recogniser is already resident, so the estimate does not charge its model twice.
pub(crate) fn plan_with_model_loaded(
    samples: u64,
    model: &str,
    available: Option<u64>,
    resumed_samples: Option<u64>,
    requested_part_seconds: u64,
    model_loaded: bool,
) -> Plan {
    let duration_seconds = samples as f64 / RATE as f64;
    let need = estimated_need(samples, model, model_loaded);
    let resume = resumed_samples.filter(|&d| d > 0 && d <= samples).map(|d| (d as f64 / RATE as f64, duration_seconds));
    let seconds = samples / RATE;
    let part_seconds = part_seconds_with_model_loaded(samples, model, available, requested_part_seconds, model_loaded);
    let parts = samples.div_ceil(part_seconds.saturating_mul(RATE).max(1));
    let (recommended, reason) = if resume.is_some() {
        (Mode::Segmented, "resume")
    } else if seconds < ASK_FROM_SECONDS {
        (Mode::Whole, "short")
    } else if available.is_some_and(|a| need > a) {
        (Mode::Segmented, "memory")
    } else if available.is_some() && seconds < LONG_SECONDS {
        (Mode::Whole, "fits")
    } else {
        (Mode::Segmented, "long")
    };
    Plan {
        duration_seconds,
        need_bytes: need,
        available_bytes: available,
        part_seconds,
        parts,
        recommended,
        reason,
        resume,
        ask_user: seconds >= ASK_FROM_SECONDS,
    }
}

fn estimated_need(samples: u64, model: &str, model_loaded: bool) -> u64 {
    let need = need_bytes(samples, model);
    if model_loaded { need.saturating_sub(model_bytes(model)) } else { need }
}

/// Largest automatic part whose estimate fits currently available memory. A requested duration
/// is a maximum; when memory is unknown, automatic mode falls back to ten minutes.
pub fn part_seconds(samples: u64, model: &str, available: Option<u64>, requested: u64) -> u64 {
    part_seconds_with_model_loaded(samples, model, available, requested, false)
}

fn part_seconds_with_model_loaded(samples: u64, model: &str, available: Option<u64>, requested: u64, model_loaded: bool) -> u64 {
    let duration = (samples / RATE).max(1);
    let rounded_duration = samples.div_ceil(RATE).max(1);
    let max_seconds = if requested == 0 { rounded_duration } else { rounded_duration.min(requested.max(1)) };
    let Some(available) = available else { return if requested == 0 { PART_SECONDS.min(rounded_duration) } else { max_seconds } };
    let mut low = 0u64;
    let mut high = max_seconds;
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        if estimated_need(mid.saturating_mul(RATE), model, model_loaded) <= available {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    if rounded_duration <= max_seconds && estimated_need(samples, model, model_loaded) <= available {
        // `partSeconds` is whole seconds. Round up the final sub-second so the reader does not
        // make a second, nearly empty part at the end of a clip.
        return rounded_duration;
    }
    low.max(1).min(max_seconds).min(duration)
}

/// Where a part ends: the quietest 100 ms of `audio` (one part's samples) within its last
/// [`CUT_SEARCH_SECONDS`], so the cut falls in a pause rather than inside a word. The whole part
/// when it is shorter than the search window.
pub(crate) fn cut_point(audio: &[f32]) -> usize {
    let win = (RATE / 10) as usize;
    let search = (CUT_SEARCH_SECONDS * RATE) as usize;
    if audio.len() <= search + win {
        return audio.len();
    }
    let from = audio.len() - search;
    let mut best = (f32::INFINITY, audio.len());
    let mut i = from;
    while i + win <= audio.len() {
        let e: f32 = audio.get(i..i + win).map_or(f32::INFINITY, |w| w.iter().map(|v| v * v).sum());
        if e < best.0 {
            best = (e, i + win / 2);
        }
        i += win / 2;
    }
    best.1
}

/// Shift a part's words (times relative to the part) by its start, and merge it into `all`.
/// Speaker indexes are local to each independently transcribed part, so each part receives a
/// disjoint range. Default names (`Speaker N`, as diarization writes them) are renumbered to the
/// merged index, so no new display text is added and merging again leaves them as they are.
pub(crate) fn merge_part(all: &mut Transcript, mut part: Transcript, start_samples: u64) {
    part.normalize();
    let ticks_per_sample = filmcraft_time::TICKS_PER_SECOND / RATE as i64;
    let offset = filmcraft_time::Tick(i64::try_from(start_samples).unwrap_or(i64::MAX).saturating_mul(ticks_per_sample));
    for w in &mut part.words {
        w.start += offset;
        w.end += offset;
    }
    let speaker_offset = u32::try_from(all.speakers.len()).unwrap_or(u32::MAX);
    let local_count = u32::try_from(part.speakers.len()).unwrap_or(u32::MAX);
    for speaker in part.speakers {
        let name = renumber_default_speaker(&speaker.name, all.speakers.len() + 1).unwrap_or(speaker.name);
        all.speakers.push(filmcraft_project::Speaker { name });
    }
    // one pass, so an index already moved is never moved again
    for word in &mut part.words {
        if let Some(local) = word.speaker.filter(|&local| local < local_count) {
            word.speaker = Some(speaker_offset.saturating_add(local));
        }
    }
    if all.language.is_empty() {
        all.language = part.language;
    }
    if all.source.is_empty() {
        all.source = part.source;
    }
    all.words.extend(part.words);
}

fn renumber_default_speaker(name: &str, merged_number: usize) -> Option<String> {
    let rest = name.strip_prefix("Speaker ")?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let suffix = rest.get(digits..)?;
    if !suffix.is_empty() && !(suffix.starts_with(" (") && suffix.ends_with(')')) {
        return None;
    }
    Some(format!("Speaker {merged_number}{suffix}"))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Manifest {
    total_samples: u64,
    language: String,
    parts: Vec<PartRecord>,
    /// Identifies the execution that most recently published this checkpoint instance.
    instance_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartRecord {
    start: u64,
    end: u64,
    file: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct CheckpointGeneration {
    instance_id: Option<String>,
    part_count: usize,
    next_start: u64,
}

impl From<&Manifest> for CheckpointGeneration {
    fn from(manifest: &Manifest) -> Self {
        Self { instance_id: manifest.instance_id.clone(), part_count: manifest.parts.len(), next_start: manifest.parts.last().map_or(0, |part| part.end) }
    }
}

/// The saved parts of one unfinished run: `<data dir>/transcribe-resume/<key>/` with a
/// `manifest.json` and one `part-NNNN.json` transcript per finished part (word times already
/// shifted to the recording). Every failure here only loses the ability to continue, never the
/// transcription.
#[derive(Clone)]
pub(crate) struct Store {
    dir: PathBuf,
    instance_id: String,
    observed_generation: Option<CheckpointGeneration>,
}

pub(crate) fn new_instance_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |duration| duration.as_nanos());
    format!("{}-{time}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// What a store holds: the parts merged so far, where the next part starts, the language the run
/// detected.
pub(crate) struct Resumed {
    pub transcript: Transcript,
    pub next_start: u64,
    pub language: String,
}

#[cfg(test)]
thread_local! {
    /// Tests keep their resume folders in a temporary directory (`transcript.generate` runs on
    /// the calling thread).
    pub(crate) static TEST_ROOT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn root() -> Option<PathBuf> {
    // Engine tests must never fall back to a real user's resume directory.
    TEST_ROOT.with(|r| r.borrow().clone())
}

#[cfg(not(test))]
fn root() -> Option<PathBuf> {
    crate::autosave::default_data_dir().map(|d| d.join("transcribe-resume"))
}

/// FNV-1a: a stable key for the folder name (std's hasher may change between Rust releases).
pub(crate) fn key(parts: &[&str]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in p.bytes().chain(std::iter::once(0u8)) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

impl Store {
    pub fn open(key: &str, instance_id: &str) -> Option<Store> {
        Some(Store::with_instance(root()?.join(key), instance_id.to_owned()))
    }

    #[cfg(test)]
    pub fn at(dir: PathBuf) -> Store {
        Store::with_instance(dir, new_instance_id())
    }

    fn with_instance(dir: PathBuf, instance_id: String) -> Store {
        let observed_generation = std::fs::read(dir.join("manifest.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Manifest>(&bytes).ok())
            .as_ref()
            .map(CheckpointGeneration::from);
        Store { dir, instance_id, observed_generation }
    }

    fn manifest(&self) -> Option<Manifest> {
        let bytes = std::fs::read(self.dir.join("manifest.json")).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Samples already transcribed for a recording of `total` samples whose parts can be loaded.
    pub fn done_samples(&self, total: u64) -> Option<u64> {
        self.load(total).map(|resumed| resumed.next_start)
    }

    /// The finished parts of a run over `total` samples, merged; `None` when there are none or they
    /// cannot be read (the run then starts over).
    pub fn load(&self, total: u64) -> Option<Resumed> {
        let m = self.manifest().filter(|m| m.total_samples == total && !m.parts.is_empty())?;
        let mut transcript = Transcript::default();
        let mut next = 0;
        for p in &m.parts {
            if p.start != next {
                return None;
            }
            let bytes = std::fs::read(self.dir.join(&p.file)).ok()?;
            let part: Transcript = serde_json::from_slice(&bytes).ok()?;
            merge_part(&mut transcript, part, 0);
            next = p.end;
        }
        Some(Resumed { transcript, next_start: next, language: m.language })
    }

    /// Save a finished part (`part` already shifted to the recording) covering `start..end`.
    pub fn save_part(&self, total: u64, language: &str, start: u64, end: u64, part: &Transcript) -> std::result::Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let mut m = self.manifest().filter(|m| m.total_samples == total).unwrap_or_default();
        m.total_samples = total;
        if !language.is_empty() {
            m.language = language.to_string();
        }
        m.instance_id = Some(self.instance_id.clone());
        m.parts.retain(|p| p.end <= start);
        let file = format!("part-{:04}.json", m.parts.len() + 1);
        let json = serde_json::to_vec(part).map_err(|e| e.to_string())?;
        std::fs::write(self.dir.join(&file), json).map_err(|e| e.to_string())?;
        m.parts.push(PartRecord { start, end, file });
        // the manifest last, through a temporary file, so a stop mid-write leaves the previous one
        let tmp = self.dir.join("manifest.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&m).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, self.dir.join("manifest.json")).map_err(|e| e.to_string())
    }

    pub fn remove(&self) {
        let current = self.manifest();
        let current_generation = current.as_ref().map(CheckpointGeneration::from);
        let current_instance_id = current.and_then(|manifest| manifest.instance_id);
        if current_generation == self.observed_generation || current_instance_id.as_deref() == Some(&self.instance_id) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    pub fn shares_directory(&self, other: &Store) -> bool {
        self.dir == other.dir
    }
}

/// Remove resume folders untouched for [`KEEP_DAYS`].
pub(crate) fn cleanup_old() {
    let Some(root) = root() else { return };
    let Ok(entries) = std::fs::read_dir(&root) else { return };
    let limit = std::time::Duration::from_secs(KEEP_DAYS * 24 * 3600);
    for e in entries.flatten() {
        let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age > limit);
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

#[cfg(test)]
#[test]
fn test_storage_is_disabled_without_an_override() {
    TEST_ROOT.with(|root| *root.borrow_mut() = None);
    assert!(root().is_none(), "tests must not fall back to the user's resume directory");
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::Word;
    use filmcraft_time::Tick;

    const MIN: u64 = 60 * RATE;

    #[test]
    fn the_plan_follows_the_table() {
        let gb = 1_000_000_000u64;
        assert_eq!(plan(10 * MIN, "whisper-small", Some(16 * gb), None, 0).reason, "short");
        assert!(!plan(10 * MIN, "whisper-small", Some(16 * gb), None, 0).ask_user);
        assert_eq!(plan(30 * MIN, "whisper-small", Some(16 * gb), Some(5 * MIN), 0).reason, "resume");
        // a finished run kept for a retry is reused, not transcribed again in one pass
        let done = plan(30 * MIN, "whisper-small", Some(64 * gb), Some(30 * MIN), 0);
        assert_eq!((done.recommended, done.reason), (Mode::Segmented, "resume"));
        let tight = plan(100 * MIN, "whisper-small", Some(gb), None, 0);
        assert_eq!((tight.recommended, tight.reason), (Mode::Segmented, "memory"));
        let fits = plan(40 * MIN, "whisper-small", Some(16 * gb), None, 0);
        assert_eq!((fits.recommended, fits.reason, fits.ask_user), (Mode::Whole, "fits", true));
        assert_eq!(plan(90 * MIN, "whisper-small", Some(64 * gb), None, 0).reason, "long");
        assert_eq!(plan(40 * MIN, "whisper-small", None, None, 0).reason, "long", "unknown memory: the safe way");
        // an hour of speech in one pass is about a gigabyte plus the model
        let hour = need_bytes(60 * MIN, "whisper-base");
        assert!(hour > gb && hour < 2 * gb, "{hour}");
    }

    #[test]
    fn one_pass_uses_current_available_memory_without_a_share_factor() {
        let samples = 30 * MIN;
        let need = need_bytes(samples, "whisper-small");
        let enough = plan(samples, "whisper-small", Some(need + 1), None, 0);
        assert_eq!((enough.recommended, enough.reason), (Mode::Whole, "fits"));
        let short = plan(samples, "whisper-small", Some(need - 1), None, 0);
        assert_eq!((short.recommended, short.reason), (Mode::Segmented, "memory"));
    }

    #[test]
    fn automatic_parts_fit_memory_and_fixed_or_unknown_size_is_ten_minutes() {
        let samples = 90 * MIN;
        let available = need_bytes(30 * MIN, "whisper-small");
        let automatic = plan(samples, "whisper-small", Some(available), None, 0);
        let part_samples = automatic.part_seconds * RATE;
        assert!(automatic.part_seconds > PART_SECONDS && automatic.part_seconds < samples / RATE);
        assert!(need_bytes(part_samples, "whisper-small") <= available);
        assert!(need_bytes(part_samples + RATE, "whisper-small") > available);
        assert_eq!(automatic.parts, samples.div_ceil(part_samples));

        let fixed = plan(samples, "whisper-small", Some(available), None, PART_SECONDS);
        assert_eq!(fixed.part_seconds, PART_SECONDS);
        let unknown = plan(samples, "whisper-small", None, None, 0);
        assert_eq!(unknown.part_seconds, PART_SECONDS);
        assert_eq!(plan(4 * MIN, "whisper-small", Some(available), None, 0).part_seconds, 4 * 60);
    }

    #[test]
    fn requested_part_limit_is_not_exceeded_by_final_fraction_rounding() {
        let samples = 600 * RATE + RATE / 2;
        let planned = part_seconds(samples, "whisper-small", Some(need_bytes(samples, "whisper-small")), 600);
        assert!(planned <= 600, "requested maximum was exceeded: {planned}");
    }

    #[test]
    fn a_fitting_fractional_recording_keeps_one_rounded_part() {
        let samples = 3_600 * RATE + RATE / 2;
        let planned = plan(samples, "whisper-small", Some(need_bytes(3_601 * RATE, "whisper-small")), None, 0);
        assert_eq!(planned.part_seconds, 3_601);
        assert_eq!(planned.parts, 1);
    }

    #[test]
    fn a_resumed_short_recording_uses_its_saved_parts() {
        let planned = plan(10 * MIN, "whisper-small", Some(16_000_000_000), Some(5 * MIN), 0);
        assert_eq!((planned.recommended, planned.reason), (Mode::Segmented, "resume"));
    }

    #[test]
    fn auto_part_rounds_up_a_subsecond_final_remainder() {
        let samples = 1_189 * RATE + RATE / 3;
        let available = need_bytes(samples, "whisper-small");
        let planned = plan(samples, "whisper-small", Some(available), None, 0);
        assert_eq!(planned.part_seconds, 1_190);
        assert_eq!(planned.parts, 1);
    }

    #[test]
    fn under_limit_fractional_recording_is_one_part() {
        let samples = 240 * RATE + 1;
        let planned = plan(samples, "whisper-small", None, None, 0);
        assert_eq!(planned.part_seconds, 241);
        assert_eq!(planned.parts, 1);
        assert_eq!(plan(samples, "whisper-small", None, None, PART_SECONDS).parts, 1);
    }

    #[test]
    fn a_part_ends_at_the_quietest_point_near_its_end() {
        let mut audio = vec![0.5f32; (PART_SECONDS * RATE) as usize];
        let quiet = audio.len() - (20 * RATE) as usize;
        for v in &mut audio[quiet..quiet + (RATE / 2) as usize] {
            *v = 0.0;
        }
        let cut = cut_point(&audio);
        assert!(cut >= quiet && cut <= quiet + (RATE / 2) as usize, "{cut} vs {quiet}");
        assert_eq!(cut_point(&audio[..1000]), 1000, "a short part is kept whole");
    }

    fn part(words: &[(&str, f64, f64)]) -> Transcript {
        let mut t = Transcript { language: "ko".into(), source: "fixed".into(), ..Default::default() };
        for (w, a, b) in words {
            t.words.push(Word::new(*w, Tick::from_seconds_f64(*a), Tick::from_seconds_f64(*b)));
        }
        t
    }

    #[test]
    fn parts_merge_at_their_offsets_and_resume_from_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("k"));
        let total = 30 * MIN;
        let mut first = Transcript::default();
        merge_part(&mut first, part(&[("하나", 1.0, 1.5)]), 0);
        store.save_part(total, "ko", 0, 10 * MIN, &first).unwrap();
        let mut second = Transcript::default();
        merge_part(&mut second, part(&[("둘", 1.0, 1.5)]), 10 * MIN);
        store.save_part(total, "ko", 10 * MIN, 20 * MIN, &second).unwrap();
        assert_eq!(store.done_samples(total), Some(20 * MIN));
        assert_eq!(store.done_samples(total + 1), None, "another recording");
        let r = store.load(total).unwrap();
        assert_eq!(r.next_start, 20 * MIN);
        assert_eq!(r.language, "ko");
        let texts: Vec<_> = r.transcript.words.iter().map(|w| (w.text.clone(), w.start)).collect();
        assert_eq!(texts, [("하나".to_string(), Tick::from_seconds_f64(1.0)), ("둘".to_string(), Tick::from_seconds_f64(601.0))]);
        store.remove();
        assert!(store.load(total).is_none());
    }

    #[test]
    fn a_gapped_manifest_does_not_claim_resumable_progress() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = Store::at(dir.path().join("k"));
        let total = 30 * MIN;
        assert!(store.save_part(total, "ko", 0, 10 * MIN, &Transcript::default()).is_ok());
        assert!(store.save_part(total, "ko", 20 * MIN, 30 * MIN, &Transcript::default()).is_ok());
        assert!(store.load(total).is_none(), "the gap is rejected by load");
        assert_eq!(store.done_samples(total), None, "progress must agree with load");
        Ok(())
    }

    #[test]
    fn independently_numbered_speakers_remain_distinct_between_parts() {
        let mut all = Transcript::default();
        let mut first = part(&[("Alice", 0.0, 0.5)]);
        first.speakers.push(filmcraft_project::Speaker { name: "Speaker 1".into() });
        first.words[0].speaker = Some(0);
        let mut second = part(&[("Bob", 0.0, 0.5)]);
        second.words[0].speaker = Some(0);
        merge_part(&mut all, first, 0);
        merge_part(&mut all, second, 10 * RATE);
        assert_eq!(all.words.iter().map(|word| word.speaker).collect::<Vec<_>>(), [Some(0), Some(1)]);
        assert_eq!(all.speakers.iter().map(|speaker| speaker.name.as_str()).collect::<Vec<_>>(), ["Speaker 1", "Speaker 2"]);
    }

    #[test]
    fn degraded_speaker_names_are_renumbered_with_their_explanation() {
        let mut all = Transcript::default();
        for start in [0, 10 * RATE] {
            let mut degraded = part(&[("word", 0.0, 0.5)]);
            degraded.speakers = vec![filmcraft_project::Speaker { name: "Speaker 1 (speaker labeling degraded: test fallback)".into() }];
            degraded.words[0].speaker = Some(0);
            merge_part(&mut all, degraded, start);
        }
        assert_eq!(
            all.speakers.iter().map(|speaker| speaker.name.as_str()).collect::<Vec<_>>(),
            ["Speaker 1 (speaker labeling degraded: test fallback)", "Speaker 2 (speaker labeling degraded: test fallback)"]
        );
        assert_eq!(all.words.iter().map(|word| word.speaker).collect::<Vec<_>>(), [Some(0), Some(1)]);
    }

    #[test]
    fn speakers_are_moved_once_when_their_ranges_overlap() {
        let mut all = Transcript::default();
        let mut first = part(&[("a", 0.0, 0.5), ("b", 1.0, 1.5)]);
        first.speakers = vec![filmcraft_project::Speaker { name: "Speaker 1".into() }, filmcraft_project::Speaker { name: "Speaker 2".into() }];
        first.words[0].speaker = Some(0);
        first.words[1].speaker = Some(1);
        merge_part(&mut all, first, 0);
        let mut second = part(&[("c", 0.0, 0.5), ("d", 1.0, 1.5), ("e", 2.0, 2.5)]);
        second.speakers = (1..=3).map(|n| filmcraft_project::Speaker { name: format!("Speaker {n}") }).collect();
        for (i, w) in second.words.iter_mut().enumerate() {
            w.speaker = Some(i as u32);
        }
        merge_part(&mut all, second, 10 * RATE);
        // the second part's speakers 0, 1, 2 become 2, 3, 4: speaker 0 must not be moved twice
        assert_eq!(all.words.iter().map(|w| w.speaker).collect::<Vec<_>>(), [Some(0), Some(1), Some(2), Some(3), Some(4)]);
        assert_eq!(all.speakers.len(), 5);
    }

    #[test]
    fn a_damaged_store_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("k"));
        std::fs::create_dir_all(dir.path().join("k")).unwrap();
        std::fs::write(dir.path().join("k").join("manifest.json"), b"{not json").unwrap();
        assert!(store.load(10 * MIN).is_none());
        assert_eq!(store.done_samples(10 * MIN), None);
        assert_ne!(key(&["a", "b"]), key(&["ab", ""]), "parts are separated");
    }

    #[test]
    fn resume_progress_requires_part_files_to_load() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("k"));
        let total = 30 * MIN;
        store.save_part(total, "en", 0, 10 * MIN, &Transcript::default()).unwrap();
        std::fs::remove_file(store.dir.join("part-0001.json")).unwrap();

        assert!(store.load(total).is_none());
        assert_eq!(store.done_samples(total), None, "unreadable progress must not select resume");
    }
}
