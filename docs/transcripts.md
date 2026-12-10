# Transcripts and text-based editing

FilmCraft's Text panel ▸ **Transcript** tab shows dialogue as text: the open sequence's, or the
clip's in the Source monitor. Select words to mark In/Out, then extract or lift them from the
sequence, or insert or overwrite them from the source clip; correct the text and the speakers
without touching the timing; step through pauses, filler words and search results and remove them
one at a time or all at once; turn the transcript into captions. The transcript's data operations
are engine commands (`transcript.*`), so the CLI, the control channel and MCP agents can do them
too; the tab's own workflows (the Transcript workspace, *Follow active monitor*, selecting words
with the mouse and keys) are the GUI's.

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
- The **source transcript** is one clip's own words in media time (`item` on the commands below),
  whatever part of the clip the sequence uses.
- **Paragraphs** are derived too: a new one starts where the speaker changes or after a gap of 1.5 s
  (`paragraphGapSeconds`). A word's optional `para` overrides that at the word: `true` always
  starts a paragraph, `false` never does. Split and Join set it; it is not written when unset.
- A **filler mark** is a word whose text is `[filler]`: a filler sound the recogniser heard and
  did not write out. Transcript files from other editors carry these as empty words tagged
  `disfluency`; `transcript.import` keeps them and `transcript.exportFile` (`json`) writes them back
  the same way. A mark counts as a filler word whatever the filler list is, and is left out of
  text and CSV exports and of captions.
- A **section** is a marker with a duration, read as the words it spans: those whose middle is
  inside its time. Sections are ordinary markers (the timeline, the Markers panel and marker
  export show them); the sequence's in the sequence transcript, a clip's own in its source
  transcript.
- Speaker names come from the clip transcripts, so renaming "Speaker 1" in every transcript renames
  it across the sequence.
- **Correcting text keeps the timing.** The typed words are aligned with the old ones: words that
  are unchanged keep their times; a changed run shares the time of the words it replaces (word
  for word when the counts match, else by length); an added word takes a spoken length from the
  silence beside its neighbour. Media and cuts are never touched, and a correction that reaches
  across a cut is applied to each clip's own transcript in one undo step.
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
| `transcript.generate` | Transcribe media items (`items`, else the Project selection, else the media of the sequence's audio clips). Params: `model` (default `whisper-base`), `language` (`auto` = detect), `diarize`, `maxSpeakers`; `channel` (a channel index of the primary audio stream, 0 = the first, or `mix`, the default, which mixes every channel down; a channel index always reads the original media, not a proxy, and is refused when the original can't be read); `range` (`{start, end}` in media ticks, clamped to each item) or `inOut: true` (the active sequence's In to Out, mapped to the media of the enabled audio clips there; without `items` it transcribes those clips' media); `merge: true` (keep the existing words outside the transcribed ranges and replace those inside; without it the result replaces the transcript). One undo step. The result lists each item's word count, speakers, language and model (`items`), the items without audio (`skipped`) and the items whose transcript came from the media cache (`cached`); only a whole-item `mix` without `merge` reads or writes the media cache. |
| `transcript.set` | Store a transcript you bring (JSON: `language`, `speakers`, `words` with `text`/`start`/`end`/`speaker`); it is sorted and made well formed. |
| `transcript.delete` | Remove transcripts. |
| `transcript.inspect` | The sequence transcript, or with `item` that clip's: words (index, text, times, speaker, clip), paragraphs, speakers, the word at the playhead. |
| `transcript.search` | Word-index ranges matching a phrase (case and punctuation ignored; the last word may be a prefix). `wholeWord`, `matchCase`, `item`. |
| `transcript.select` | Mark In/Out around words `from..=to` (frame-snapped outward) and move the playhead there. |
| `transcript.selectSource` | The same for a clip (`item`, `from`, `to`): opens it in the Source monitor and marks source In/Out around the words, ready for `source.insert` / `source.overwrite`. |
| `transcript.extract` / `transcript.lift` | Extract (ripple) or lift the words' frames on the targeted tracks. The cut goes to the clipboard, as the sequence's own Lift and Extract do. |
| `transcript.copy` | Put the words `from..=to` (their clips on the targeted tracks) on the clipboard without changing the sequence. |
| `transcript.paste` | Paste the clipboard before word `at` (the word count: after the last word; absent: at the playhead). Insert by default; `mode: "overwrite"` writes over what is there. |
| `transcript.move` | Move the words `from..=to` and their clips (targeted tracks) before word `at` (the word count: after the last word), in one undo step: where they were closes up, what follows `at` moves later, and the moved words are selected where they land. The clipboard is left as it was. Refused when `at` is one of the words or the word after them. |
| `transcript.editText` | Replace words `from..=to` with `text`, keeping the timing (see Model). `item` for a clip's own transcript. |
| `transcript.replace` | Find and replace: `query`, `with`, `all` (default) or one result by `index`; `wholeWord`, `matchCase`, `item`. |
| `transcript.setSpeaker` | Give words `from..=to` to `speaker` (a name, added when new; `null` for none). |
| `transcript.addSpeaker` / `transcript.removeSpeaker` | Add a speaker name to a clip's transcript / remove one (`replaceWith` gives its words to another). |
| `transcript.renameSpeaker` | Rename a speaker by name (every transcript) or by index in one `item`. |
| `transcript.splitParagraph` / `transcript.mergeParagraphs` | Start a paragraph at word `at` / join the paragraphs of words `from..=to`. |
| `transcript.findPauses` / `transcript.findFillers` | List the pauses longer than `minSeconds` / the filler words, without changing anything. |
| `transcript.removeFillers` | Remove filler words (`fillers`, default um/uh/erm/…; phrases such as "you know" allowed). `at: [word]` removes only those; `mode: "lift"` leaves the gap. |
| `transcript.removePauses` | Remove pauses longer than `minSeconds`, keeping `keepSeconds` of air on both sides. `after: [word]` removes only the pauses after those words; `mode: "lift"` leaves the gap. |
| `transcript.removeMatches` | Remove every search result for `query` (`wholeWord`, `matchCase`). `at: [word]` removes only those; `mode: "lift"` leaves the gap. |
| `transcript.exportFile` | Write the transcript to `path`: `format` `json` (the layout other editors' text panels read and write: segments with speaker and words, seconds; a paragraph joined across a speaker change goes out as one segment a speaker), `native` (FilmCraft's own, ticks), `txt` (timecodes, speaker, paragraph) or `csv` (speaker, start, end, text). `item` for one clip. |
| `transcript.import` | Read a `json` or `native` transcript file into `item`. Segment starts become paragraph starts. |
| `transcript.mergeText` | Apply a corrected text file (`path`, or `text`) to `item`: the `txt` export after editing, or plain text. Words and speakers change; timing is kept. |
| `transcript.markSection` | Make a section: a marker spanning words `from..=to` (frame-snapped outward), named from its first words unless `name` is given (`""`: no name), with `color` and `comment`. With `item`, a marker of that clip (it opens in the Source monitor). One undo step. |
| `transcript.sections` | The sections of the transcript, in order: each duration marker's id, name, first and last word, times and text. A marker with no duration is not a section. `item` for a clip's own. |
| `transcript.selectSection` | Mark the words of section `marker` as In and Out (the Source monitor's with `item`), as `transcript.select` does. |
| `transcript.goToSection` | Go to the next section after the playhead (`direction: "previous"`: the one before) and select its words; `{"section": null}` when there is none. |
| `transcript.createCaptions` | Lay the words out as captions on a new caption track (`maxChars`, `lines`, `minSeconds`, `maxSeconds`, `gapFrames`). |
| `transcript.models` / `transcript.downloadModel` | List the speech models (size, licence, installed) / download one. |

## The Transcript tab

- **Two views**, switched at the bottom left: the sequence transcript and the source transcript
  (the clip in the Source monitor). With no clip in the Source monitor, choosing the source view
  opens the clip being read (the selected word's, else the one at the playhead) at that word.
  With *Follow active monitor* the tab shows whichever monitor was used last.
  Window ▸ Workspaces ▸ **Transcript** puts the tab beside both monitors and shows it.
- **Selecting**: click a word, Shift+click or drag for a range. In/Out follow the selection, in
  the sequence or in the source clip; clicks one after another are one undo step. Escape lets go
  of the selection and of the In and Out it marked, so an export afterwards is of the whole
  sequence. Lift and Extract (sequence) or Insert and Overwrite (source) are on the toolbar and the
  right-click menu.
- **Moving**: in the sequence transcript, Cut (or Extract) and Copy put the selected words' clips
  on the clipboard; click the word they should go before and Paste. The words and their footage
  move together, and what follows is pushed later. Edit ▸ Cut, Copy and Paste and their keys act
  on the selected words while the tab has the keyboard (Cut and Copy also put the words' text
  on the system clipboard, to paste into a script or a message); the right-click menu has Cut and
  Copy (the same, text included), Paste before and Paste after (after the last word, to reach the end of a paragraph or of the
  sequence). The delete key extracts the selected words (the gap closes) and Option+delete lifts
  them (a gap is left); Edit ▸ Clear and Edit ▸ Ripple Delete do the same from the menu, and are
  enabled for selected words with no Timeline clip selected. In the source view Cut, Clear and
  Ripple Delete are refused (a clip's own words are not cut) rather than acting on the Timeline.
  The arrow keys move by word and line, Shift extends the selection; Insert and Overwrite use the
  words selected that way.
- **Dragging bites**: with words selected, a blue grip shows in the gutter left of them. Drag it:
  a thin blue line marks the gap between words nearest the pointer (any gap is a cut point), and
  the list scrolls near its top and bottom edge. Drop to move the words and their footage there
  (`transcript.move`, one undo step); they stay selected. Dropped on or next to the words
  themselves, nothing moves. Cut and Paste do the same from the keyboard.
- **Correcting**: double-click a word (or select words and press the pen, or right-click ▸ Correct
  text): its paragraph becomes a text field with those words selected, so typing replaces them.
  Enter applies, Shift+Enter is a new line, Escape leaves the text as it was.
- **Speakers**: click a paragraph's speaker to give it to another speaker, add a new name, rename
  the speaker everywhere, or remove it.
- **Paragraphs**: Split at the selected word, Join the selected paragraphs.
- **Filter**: Text (search, with Replace and Replace all), Filler words, Pauses, Speakers, Sections. The
  results bar counts the results and steps through them, bringing the current one into view (also
  when the filter is chosen and after a Delete); Delete removes the current one, Delete all
  every one (search results, filler words or pauses), by Extract or Lift. Pauses show inline as `[···]` and filler words in italics.
- **Markers**: the sequence's markers (the clip's own, in the source view) are drawn in the text
  in their colour, before the word they sit on or the next word spoken. Hover for the name, time
  and comment; click to go there; double-click or right-click to edit, right-click to delete.
  Right-click a word ▸ Add marker puts one there. They can be left out from the menu (Show ▸
  Markers).
- **Sections**: a marker with a duration is a section of the text. Its words are tinted in the
  marker's colour, its name (or "Section") is written where they begin, in a frame of that colour
  with the marker's glyph, and a closing bracket follows its last word, so a section shows without
  its colour too. The tint is as strong as it can be while the words on it keep 4.5 to 1 contrast
  in every theme; on it every word is in the plain text colour (filler words keep their italics,
  the word at the playhead is underlined).
  - Making one: select two or more words and press M (or Add Marker on a monitor or in the
    Markers menu): the marker spans those words and is named from them. Right-click ▸ Add marker
    does the same; Add marker and name it… leaves the name empty and opens Edit Marker to type it.
    With one word selected M adds an ordinary marker at the playhead.
  - Using one: click its name (or Option+click one of its words, or right-click ▸ Select section)
    to select its words. In the sequence transcript they are then ready to cut, copy, move, lift
    or extract as one piece; in the source view selecting a section marks the Source monitor's In
    and Out, ready for Insert or Overwrite. Hover the name
    for its times, word count and comment; double-click it to edit the marker, right-click to
    edit or delete it.
  - The Sections filter lists them in order and its arrows step to the previous or next one,
    selecting it. Show ▸ Markers off hides sections with the other markers.
- **Files**: Export (transcript JSON, text, CSV); in the menu, Import transcript and Merge with
  corrected transcript, Re-transcribe (language, separate speakers), what to show, the minimum
  pause, whole-word and capitals search, and the text size at the bottom right.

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
stays on the computer, and warns that a long recording keeps the editor busy while it transcribes.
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

## Limits

- Transcription runs synchronously inside the command (no background job or progress bar yet).
- A censored-words list and spell check are not there yet.
- The transcript cache recognises a file by its size and a fingerprint of its first and last MiB
  (the identity relinking uses), not a hash of every byte. A file rewritten in the middle without
  changing its size, length or ends would reuse the old transcript; delete the media cache (or
  choose In the project) to transcribe it again. A cached entry is at most 64 MiB.
- `channel` picks a channel of the primary audio stream only; the other audio streams of a file
  are not transcribed yet.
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
