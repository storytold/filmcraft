# Transcripts and text-based editing

FilmCraft's Text panel ▸ **Transcript** tab shows the dialogue of the open sequence as text. Select
words to mark In/Out, then extract or lift them; remove filler words and long pauses in one step;
turn the transcript into captions. Every action is an engine command (`transcript.*`), so the CLI,
the control channel and MCP agents can do the same.

## Model

- A **transcript** belongs to a media item (`Project::transcripts`, saved in the `.fcproj` since
  schema v9). It lists **words** with media-time bounds (`Tick`s), an optional speaker index and a
  confidence, plus the speaker names and the language. Because the times are media time, the
  transcript stays valid however the clip is trimmed, moved, sped up or reused.
- The **sequence transcript** is derived, never stored (`filmcraft_edit::transcript::sequence_words`):
  audio tracks are read top first; a word is heard through the first enabled clip whose range
  covers the word's midpoint (duplicates of the same dialogue on lower tracks read once); disabled,
  reversed and frame-hold clips contribute nothing. A clip of a subclip reads the transcript of the
  subclip's media item; the clip's source range, which counts in that media's time, picks the
  words, so words outside it don't show. Transcribing or importing a transcript for a subclip
  stores it on its media item, so every subclip of that media shares it.
- Speaker names come from the clip transcripts, so renaming "Speaker 1" in every transcript renames
  it across the sequence.
- **Re-use across projects.** With Settings ▸ Media Analysis & Transcription ▸ Cache analysis
  results for re-use set to **In the Media Cache** (the default), `transcript.generate` also keeps
  what the recogniser returned in `<media cache>/Transcripts/`, one JSON file per result, and looks
  there before transcribing. Importing the same file into another project on this computer (from
  any folder) then brings its transcript in without running the recogniser; the result lists those
  items in `cached`. An entry is reused only for the same file (its size and content fingerprint,
  read from the file when transcribing, as relinking uses), the same item duration, the same model,
  the same requested language (auto-detect is its own key) and the same speaker labelling and
  speaker limit. The cache is used only when the file's identity matches the item's record. The
  record is updated when the file is imported or linked, and when a file that changes while the
  project is open is refreshed (Settings ▸ Media ▸ Automatically refresh growing files, or
  `media.refreshChanged`). A file that changed while the project was closed is therefore not
  cached until it is relinked (a refresh alone does not update the record, since it only notices
  changes made while the project is open), and items from projects older than identity records
  are not cached. Only a transcript of the file's own audio is stored: not one made when proxies
  are on and the item has a proxy attached (the proxy's audio may differ from the original), nor
  one of the offline slate's silence (the file was missing or unreadable when the project opened
  it, even if it is back now), nor one read while the browser was still loading the file. A
  recording that is silent is still stored. A damaged, unreadable, incomplete or oversized entry
  is a miss; it is replaced when the new transcript may be stored and the write succeeds. A
  transcript too large to read back is not written, and the project keeps it. The folder is part
  of the media cache, so Media Cache ▸ Delete… and the automatic deletion policy remove its
  entries. **In the project** keeps transcripts in the `.fcproj` only: nothing is read
  from or written to the cache. Transcripts brought with `transcript.set` and later edits (renamed
  speakers) are not cached; the cache holds the recogniser's results.

## Commands

| Command | What it does |
|---|---|
| `transcript.generate` | Transcribe media items (`items`, else the Project selection, else the media of the sequence's audio clips). Params: `model` (default `whisper-base`), `language` (`auto` = detect), `diarize`, `maxSpeakers`; `channel` (a channel index of the primary audio stream, 0 = the first, or `mix`, the default, which mixes every channel of that stream down; for MXF files the index counts across all recorded tracks in file order and the mix includes every track; a channel index always reads the original media, not a proxy, and is refused when the original can't be read); `range` (`{start, end}` in media ticks, clamped to each item) or `inOut: true` (the active sequence's In to Out, mapped to the media of the enabled audio clips there; without `items` it transcribes those clips' media); `merge: true` (keep the existing words outside the transcribed ranges and replace those inside; without it the result replaces the transcript); `wait` (default `true`; `false` runs it as a background job with progress and `jobs.cancel`, and returns `{job, skipped, cached}`; items whose transcript is in the media cache need no job, so then it finishes at once). One undo step, stored when the job finishes; a cancelled job, or one whose project was replaced meanwhile, stores nothing (and keeps nothing new in the media cache; a long recording transcribed in parts keeps its finished parts, and the next run continues from them), and an item changed meanwhile (new footage, or its transcript set or edited) is left as it is. The result lists each item's word count, speakers, language and model (`items`, with the `ranges` read when `range` or `inOut` is given), the items without audio (`skipped`) and the items whose transcript came from the media cache (`cached`); only a whole-item `mix` without `merge` reads or writes the media cache. The app's Transcribe and Transcribe Sequence… run in the background, and the Text panel's Transcript tab shows the progress and Cancel. |
| `transcript.set` | Store a transcript you bring (JSON: `language`, `speakers`, `words` with `text`/`start`/`end`/`speaker`); it is sorted and made well formed. |
| `transcript.delete` | Remove transcripts. |
| `transcript.inspect` | The sequence transcript: words (`i`, the word's place in the sequence transcript; `index`, its place in its media `item`'s transcript; text, sequence times, speaker, clip), paragraphs, speakers, the word at the playhead. |
| `transcript.search` | Word-index ranges matching a phrase (case and punctuation ignored). `scope`: `sequence` (default; the last word may be a prefix) or `project`, which searches every source's transcript for whole words (see below). `limit` (1–500) caps the matches in both scopes: the project scope defaults to 100, the sequence scope to no cap; `incomplete` says the cap cut matches off. |
| `transcript.openSearchResult` | Open a project search result's source in the Source monitor at its words. Changes no marks and adds no undo step. |
| `transcript.select` | Mark In/Out around words `from..=to` (frame-snapped outward) and move the playhead there. |
| `transcript.extract` / `transcript.lift` | Extract (ripple) or lift the words' frames on the targeted tracks. |
| `transcript.renameSpeaker` | Rename a speaker by name (every transcript) or by index in one `item`. An `item` that is not a media item is an error rather than every transcript; `expected` (the speaker's name as read) refuses a rename made from a stale view. Names are trimmed, at most 256 bytes, without control characters. |
| `transcript.correctWord` | Correct one word's spelling: `item`, the word's `index` in that item's transcript (as `transcript.inspect` lists it), and `text` (one word, at most 1024 bytes, no spaces). Its timing and speaker stay, and it counts as certain (confidence 1). `expected` (the word as read) refuses a correction made from a stale view. One undo step; the same text again changes nothing. In the app: pick one word in the Transcript tab, type its spelling in **Correct word** and press Enter. |
| `transcript.assignSpeaker` | Give the words `indices` (1 to 10,000, indices in `item`'s transcript) to the speaker `speaker` (its index, or `null` for none) or to the speaker called `name`, added when the transcript has none by that name (at most 64 speakers). Exactly those words change, so a passage cut apart in the sequence never takes the words between its pieces with it. `expected` (`[{index, text}]` in index order) refuses a change made from a stale view. One undo step. |
| `transcript.identifySpeakers` | Label the speakers of existing transcripts again from their audio, without recognising the words again, so no speech model is needed (`items`, else the Project selection, else the media of the sequence's audio clips; items without a transcript are skipped). The words keep their text and timing; the speakers and who says which word are replaced. `maxSpeakers` (1 to 32, default 6) is an upper bound, not a count. `wait: false` runs it as a background job like `transcript.generate` (one of them at a time); a transcript changed meanwhile keeps that change. One undo step. In the app: **Identify Speakers** in the Transcript tab's toolbar, or Sequence ▸ Transcript. |
| `transcript.removeFillers` | Ripple-delete filler words (`fillers`, default um/uh/erm/…; phrases such as "you know" allowed). |
| `transcript.removePauses` | Ripple-delete pauses longer than `minSeconds`, keeping `keepSeconds` of air on both sides. |
| `transcript.createCaptions` | Lay the words out as captions on a new caption track (`maxChars`, `lines`, `minSeconds`, `maxSeconds`, `gapFrames`). |
| `transcript.export` | Write the sequence transcript to `path` as a script to read, edit or print: the sequence's name, then a paragraph per speaker turn or pause (`paragraphGapSeconds`, default 1.5). `format` is `txt`, `docx` or `hwpx` (default: from the file extension, else `txt`); `timecodes` (default off) and `speakers` (default on) label each paragraph. `replace: false` refuses to write over a file. In the app: File ▸ Export ▸ Export Transcript…, or the button in the Transcript tab. |
| `transcript.models` / `transcript.downloadModel` | List the speech models (size, licence, installed) / download one. |

## Speech recognition

Recognition goes through the `Transcriber` trait of [craft-asr](https://github.com/storytold/craft-libs/tree/main/crates/asr)
(`craft_asr::transcribe`, shared with the other Craft apps; the engine converts each result to the
project's `Transcript`, which has the same fields). The built-in recogniser is
OpenAI's Whisper, run in pure Rust on [candle](https://github.com/huggingface/candle) on the CPU,
with timestamp decoding, language detection and word times from cross-attention alignment (see the
`craft_asr::transcribe::whisper` module docs). The alignment makes words contiguous (each word ends where
the next starts) and places a start that follows a pause late, so the word bounds are then measured
against the audio (`craft_asr::transcribe::vad`): a pause of 0.2 s or more inside a word's span ends
the word and starts the next one after the pause, and silence at the edges is trimmed. That is
what `transcript.removePauses` and the extract / lift cuts see. Speakers are labelled by
clustering per-chunk MFCC statistics (`craft_asr::transcribe::diarize`); no model is involved.

Both are **features**: on by default in the `filmcraft` and `filmcraft-cli` apps, so release
builds can transcribe (G19), off by default in the library crates and never built for the web:

- `whisper` (on `filmcraft-engine`, and the `filmcraft` / `filmcraft-cli` apps, where it is on by
  default and also enables downloads; craft-asr's `candle`): candle inference.
  `--no-default-features` builds the apps without it.
- `speech-download` (on the engine; craft-asr's `download`): HTTPS model downloads through
  craft-asr's consent-gated downloader. Running `transcript.downloadModel` is the user's consent:
  hosts show the size, source and licence first.

Without `whisper`, and with no recogniser installed, `transcript.generate` and Transcribe Sequence
are disabled, with "speech-to-text is not available in this build" as the reason (`describe`,
`command_list {"enabled_only": true}` and the menus show it); with Automatically transcribe clips
on with the all-imported scope, `file.import` reports the same reason as a `transcription: …`
entry in its `errors`.

The default sequence-only scope waits until enabled audio is placed in a sequence (including
Source Insert/Overwrite, timeline placement, paste and sequence expansion). It transcribes the
underlying media once, preserving any existing transcript, and includes the new transcript in
the placement's undo step. Undo/Redo and opening or recovering a project do not run recognition.
If recognition fails, the clips stay placed and a warning appears in the Events panel and a toast.

Without `speech-download`, `transcript.downloadModel` is disabled the same way. Transcripts can
still be imported with `transcript.set` and edited with every other command. Hosts and tests can
install any recogniser in `Session::transcriber`, which enables transcription in any build.

### Models

Weights are **never** bundled or committed. In the app, Transcribe (Text panel, or Sequence ▸
Transcribe Sequence…) without the chosen model asks first: a notice in the Transcript tab, which
comes forward, names the model, its download
size, its source and every licence its publishers state (each linked to its terms), says the audio
stays on the computer.
Download and Transcribe runs `transcript.downloadModel {"wait": false}` as a background job (the
notice shows its progress and Cancel stops it; a file only counts once it is complete and its
SHA-256 checks out), then transcribes the clips that were chosen when Transcribe was
clicked (not whatever is selected by then; nothing, if another project was opened meanwhile).
A second download of the same model is refused until a cancelled one has stopped, and Transcribe
during a download keeps that download's notice. From `engine.execute`, `transcript.generate`
without the model goes on to the engine and answers that the model is missing; from a menu or
`ui.click` it answers `{"dialog": "speechModel"}` and the notice opens. Settings ▸ Media Analysis &
Transcription shows whether the chosen model is downloaded, and **Remove…** (then confirm) deletes
its files, partial downloads included (`transcript.removeModel`; a file it can't read is an error). Downloads go through
craft-asr's downloader, whose connect, response and read timeouts stop a stalled connection with
an error instead of hanging. Agents call `transcript.models`, `transcript.downloadModel` and
`transcript.removeModel` themselves (`wait` defaults to true).

**Licences (G19).** FilmCraft discloses the terms each publisher states and links them; the
person reads them and decides. OpenAI states MIT for the Whisper code and weights; the safetensors
files in OpenAI's Hugging Face repositories are labelled Apache-2.0. The notice and
`transcript.models` (`licences`) list both. The inference code is ours on candle (MIT OR
Apache-2.0), and nothing model-derived is shipped in the app.

The catalogue is craft-asr's (`craft_asr::transcribe::models`); the licence labels are an interim
FilmCraft table (`crates/engine/src/speech_models.rs`) until craft-asr carries them. The
upgrade is the shared AI layer in storytold/craft-ai-integrations: a person chooses a speech model
once under `audio.transcribe`, downloads go through its guarded resolver, and model folders are
shared between Craft apps.

Models are downloaded into
`<data dir>/models/<id>/` (see `filmcraft_engine::autosave::default_data_dir`), each file pinned to a
revision of OpenAI's Hugging Face repositories and checked against its SHA-256:

| Id | Languages | Licence |
|---|---|---|
| `whisper-tiny` | multilingual | Weights: MIT (stated by OpenAI); files: Apache-2.0 (as labelled on Hugging Face) |
| `whisper-base` (default) | multilingual | Weights: MIT (stated by OpenAI); files: Apache-2.0 (as labelled on Hugging Face) |
| `whisper-small` | multilingual | Weights: MIT (stated by OpenAI); files: Apache-2.0 (as labelled on Hugging Face) |

### Testing

Unit and engine tests use a fake `Transcriber` (`FixedTranscriber`), so CI needs no model. The
end-to-end test is craft-asr's `tests/it/whisper_model.rs` (feature `candle`, in craft-libs); it runs only when weights are
in `target/models/<id>/` (or `$CRAFT_ASR_MODELS_DIR`) and speech samples (mono 16 kHz f32 with a
reference `.txt`) are in `target/fixtures/speech/`; it reports the word error rate and otherwise
prints SKIPPED. Measured on 2026-10-01: `whisper-tiny`, English, 12.2 % WER over 797 words of
the local speech samples (LibriSpeech read speech and dialogue clips) (about 9.5 minutes for the run in a release build on an
Apple-silicon laptop CPU).

## Search all project sources

Open **Text → Search** and type a phrase. Results include transcribed sources that are not used in
any sequence, with clip name, source In/Out timecodes and surrounding words. Click a result to open
its source at the matching passage; searching and opening results do not change project marks or
undo history. Search uses Unicode lowercase and ignores punctuation at word edges, matching whole
word phrases. It does not transcribe missing sources automatically; the result summary reports
transcribed and untranscribed audio-source counts. By keyboard, Tab from the query field into
the results, move with the arrow keys, and press Enter to open one; moving through the results
opens none of them.

`transcript.search {"scope":"project","query":"hello world","limit":100}` returns `matches` (`item`,
`name`, `from`, `to`, `start`, `end`, `text`, `context`), source counts, `scannedWords`,
`skippedWords` (words over 8 KB, which are not searched), `outOfRangeMatches` (matches whose times
fall outside their source, which are not listed) and `incomplete` (the search stopped at a limit or
was cancelled). Times are source ticks; `end` is exclusive; a match on a zero-length word has
`start` equal to `end` and opens at that time. Without `scope` the search is the sequence
search, as before; any `scope` other than `sequence` or `project` (including `null` or a number) is
refused. Project queries accept up to 1024 bytes / 32 words and 1–500 results; work is capped at
100,000 project items and one million words. The panel asks for a narrower query when a result
is incomplete, and says separately how many words were skipped or matches left out. `transcript.openSearchResult {"item":id,"from":word,"to":word}` validates the current
transcript and seeks the Source monitor, snapping its playhead to the source frame rate; it refuses
a source that is gone and, with a different message, a source that has no transcript.

On desktop, typing is debounced and search runs on a cancellable snapshot worker. Project edits,
undo and project replacement invalidate results; playhead movement does not repeat the search.
The browser build has no worker thread yet, so it reads at most 20,000 words per frame and
a newer query drops an unfinished search; only the latest query's result is shown.

## Limits

- The transcript cache recognises a file by its size and a fingerprint of its first and last MiB
  (the identity relinking uses), not a hash of every byte. A file rewritten in the middle without
  changing its size, length or ends would reuse the old transcript; delete the media cache (or
  choose In the project) to transcribe it again. A cached entry is at most 64 MiB.
- For MXF files `channel` counts across all recorded tracks in file order, and the mix includes
  every track. For other formats `channel` picks a channel of the primary audio stream only, and
  the other audio streams of a file are not transcribed yet.
- With `range`, `inOut` or `merge`, a word belongs to a range when its midpoint is inside it.
  Words kept outside a range keep their bounds; a new word that overlaps one is cut back to it.
  Words cut by a range edge are recognised from part of their audio, so the words next to the
  edges can differ from a whole-item run. When merging, speakers of the new words are matched to
  the existing ones by name (Speaker 1 to Speaker 1), which is only right when speaker labels
  agree between the runs: each run numbers its speakers on its own.
- `inOut` skips reversed and frame-hold clips (as the sequence transcript does).
- In the web build, a `channel`, `range`, `inOut` or `merge` run is refused while the file's bytes
  are still loading, instead of transcribing the placeholder's silence into the transcript; run it
  again once the file has loaded.
- Word bounds are only moved across pauses. A start that the alignment places late inside
  continuous speech (no pause of 0.2 s between the two words) stays where it is, so the word
  before it can hold the beginning of the next one: the audio level gives no boundary to move it
  to. Words that the alignment places a whole sentence away are not moved back either.
