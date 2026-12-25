# Localization parity

> **Last reviewed:** 2026-10-10 · **Last updated:** 2026-12-24 · **Change:** minor (Mongolian covers all strings measured by the interface report; previously minor: Traditional Chinese font fallback and Hindi catalog, Bosnian covers the strings added since it landed; German covers the whole interface; Czech and Polish interface catalogs; Swedish and Russian cover the whole interface; Turkish catalog; Bosnian covers the whole interface) · **Target:** Adobe Premiere Pro 2026 (26.5.2)

Per-language status of FilmCraft's interface. Premiere 26.5.2 ships 10 interface languages (the
installed bundle's `.lproj` folders): German, English, Spanish, French, Italian, Japanese, Korean,
Portuguese (Brazil), Russian, Simplified Chinese.

## How it works

Edit ▸ Language (also Settings ▸ General, `general.interfaceLanguage`) switches the interface and
persists across restarts; System Language (the default) follows the OS's or browser's preferred
languages and falls back to English. Commands `app.language.<english|japanese|spanish|portuguese|ukrainian|chinese|german|russian|french|indonesian|italian|korean|czech|polish|swedish|turkish|bosnian|mongolian|traditionalChinese>`
are reachable over the control channel. One catalog per language,
`crates/ui-egui/src/i18n/<code>.tsv` (format in the header of `es.tsv`); UI code wraps strings in
`tl!("…")` / `tlf!("…{name}", name)`, and registry names (effects and their parameters, settings,
commands, panels, workspaces, presets) are translated where they are drawn. Searches match the
displayed labels as well as English sources. Tests fail when a `tl!` literal, a menu label or a
registry name has no Spanish entry; `zh-cn.tsv` must also cover every `tl!` literal and menu
label; `ja.tsv`, `fr.tsv`, `pt-br.tsv` and `de.tsv` have the same entries but are not yet required by tests
(French and German must cover the core menus, Brazilian Portuguese every menu label, and neither may keep an
entry without a Spanish one). Engine error messages, the
control channel, the CLI and MCP stay English.

Fonts come from [craft-fonts](https://github.com/storytold/craft-fonts) (`CRAFT_FONTS_DIR`, all
official releases) or an installed system face; without one, switching to Japanese or Chinese is
refused with a message. Simplified Chinese is picked for `zh`, `zh-CN`, `zh-SG`, `zh-Hans`, not
Traditional locales. Ukrainian uses the bundled Cyrillic interface fonts. Vertical text in titles
is supported. The interface (egui) shapes each font run with harfrust and has Arabic and Hebrew
fallback fonts, and its text primitive (craft_ui's `TextRun`/`TextLayout`,
`crates/ui-contract/src/primitives/text.rs` in craft-libs) lays out each paragraph in the caller's
`env.direction` (the text's first strong letter only decides which end an ellipsis cuts), but the
interface has no bidi pass of its own: only captions (timeline
blocks, the Text panel list when not being edited) are laid out in reading order, and the interface
itself is never mirrored right to left. The title engine (`crates/text`, harfrust + bidi) lays out
right to left, but Arabic titles are reported broken (#395).

The shared font stack prefers Taiwan glyph forms when Traditional Chinese is selected. If the
available fonts cannot draw the interface, both Edit ▸ Language and Settings use the English font
stack and show the same English fallback message. The requested preference is kept for next launch.

## Status

Measured 2026-10-19 by counting entries in each catalog. The denominator is the union of all
catalogs' sources (**3,593 strings**); strings not yet wrapped in `tl!` and engine messages are
not in it, so real coverage is somewhat lower than shown. Estimates calibrated from #449 (Japanese,
whole interface, one PR) at ~4–8 h per language for the catalog plus tests.

| Language | Code | UI strings | Dialogs / tooltips / help | Script support | Native review | Status | To `full` |
|---|---|---|---|---|---|---|---|
| English | en | 3,593 (100%, source) | yes; no help docs in-app | Latin | n/a | **full** | — |
| Simplified Chinese | zh-cn | 3,485 (99.6%) | dialogs, Settings, effects, shortcuts, status; engine errors English | CJK font fallback; system IME via winit | not recorded | partial | 6–10 h + review |
| Spanish | es | 3,592 (the reference catalog) | as above | Latin | not recorded | partial | 4–8 h + review |
| Hindi | hi | 3,784 (every key of the other catalogs; shared with craft-i18n `locales/hi/`) | as Spanish | Devanagari: craft-fonts or an installed system face (Nirmala UI, Noto Sans Devanagari…); refused without one; System Language picks it for `hi` tags | not yet line by line; welcome | partial | native review |
| Arabic | ar | 0 (0%) | — | **no RTL interface layout**; fallback fonts and shaping in the interface, captions in reading order, other text in egui's left-to-right run order; titles broken (#395) | — | none | 40–70 h |
| French | fr | 3,526 (same entries as Spanish, plus the macOS Settings item) | as Spanish | Latin (bundled fonts) | not recorded; welcome | partial (#498) | review |
| Portuguese (Brazil) | pt-br | 3,541 (same entries as Spanish, plus the macOS Settings item) | as Spanish | Latin (bundled fonts) | not recorded; welcome | partial (#859) | review |
| Indonesian | id | 3,541 (same entries as Spanish, plus the macOS Settings item) | as Spanish | Latin (bundled fonts); System Language also maps the legacy `in` code | not recorded; welcome | partial (#867) | review |
| Japanese | ja | 3,487 (99.7%) | as zh-cn; system-font kanji may pick the Chinese fallback (#547) | CJK fonts, vertical title text | not recorded | partial | 4–8 h + review |
| German | de | 3,590 (same entries as Spanish) | as Spanish | Latin (bundled fonts) | menus yes (#630); the rest not recorded, welcome | partial | review |
| Korean | ko | 3,573 (same entries as Spanish, plus the macOS Settings item) | as Spanish | installed system Hangul font (Malgun Gothic, Apple SD Gothic Neo, Noto Sans CJK KR…); refused without one | not recorded; welcome | partial (#508) | review; Hangul in craft-fonts for the web |
| Traditional Chinese (Taiwan) | zh-tw | 3,596 entries; missing keys fall back to English | dialogs, Settings, effects, shortcuts and status; engine errors English | native builds; the shared font stack prefers Taiwan glyph forms | Taiwan terminology corrections from WavJaby; further review welcome | partial | native-speaker review |
| Mongolian | mn | 4,186 of 4,186 strings in the 2026-12-24 interface report | All measured labels, dialogs, tooltips and messages | Cyrillic (bundled fonts) | AI-assisted, desktop layout checks | partial | native review and remaining states |
| Russian | ru | 3,592 (100%; every Spanish entry) | dialogs, Settings, effects, shortcuts, status; engine errors English | Cyrillic (bundled fonts), «ё» | not recorded; welcome | partial | native review |
| Vietnamese | vi | 0 (0%) | — | Latin with stacked diacritics (font coverage to check) | — | none | 6–12 h + review |
| *Other shipped:* Italian | it | 3,573 (same entries as Spanish, plus the macOS Settings item) | as Spanish | Latin (bundled fonts) | not recorded; welcome | partial | review |
| Czech | cs | 3,617 (all Spanish source keys, plus the playback-resolution label `1/2` the two Work Area Bar commands and the seven audio-output and update strings Spanish lacks) | dialogs, Settings, effects, shortcuts, status; engine errors English | Latin (bundled fonts) | not reviewed | partial | native review |
| *Other shipped:* Polish | pl | every Spanish entry plus the native macOS menu items; counts written count-neutral | as Spanish | Latin (bundled fonts) | not recorded; AI-drafted, review welcome | partial | review |
| *Other shipped:* Swedish | sv | 3,581 (100%) | as Spanish | Latin (bundled fonts, å ä ö) | not recorded; welcome | partial | review |
| *Other shipped:* Turkish | tr | 3,590 (same entries as Spanish, plus the macOS Settings item) | as Spanish | Latin (bundled fonts) | not recorded; welcome | partial | review |
| *Other shipped:* Bosnian | bs | 3,749 (every entry of the other catalogs) | as Spanish | Latin (bundled fonts) | AI-assisted, not yet native-reviewed; welcome | partial | review |
| *Other shipped:* Ukrainian | uk | 351 (10.0%) | menus only | Cyrillic (bundled) | not recorded | menus only | 5–9 h |

UI strings are catalog entries (the non-comment lines of `src/i18n/<code>.tsv`; English counts the
source strings in the code), so the rows were measured at different times: at this change the
Spanish and German catalogs both have 3,590 entries, German every Spanish one. A string a catalog
lacks shows in English; no test or build requires a translation. `cargo xtask i18n-report` (also
printed by `cargo xtask ci`) lists each language's missing strings.

Premiere also ships Italian, which we cover like Spanish, and Russian, which now covers the whole
interface (native review welcome).

**Localization dimension:** 10 of the 12 key languages near-complete (English, Spanish, Japanese,
Simplified Chinese, French, Portuguese (Brazil), Indonesian, Korean, German, Hindi), 2 none (Arabic,
Vietnamese); against Premiere's 10 languages we cover 10 at catalog level, Russian pending native
review. **~35%, 150–230 h** for the twelve key languages to `full` plus Russian review, of which the
script work (RTL and complex shaping in the egui interface) is the largest and least parallel part.
Every language needs native-speaker review (human).

## Czech catalog quality

The Czech rows were rewritten as complete phrases in batches from the English meanings,
with French/German entries and Rust call sites consulted for ambiguous labels. This is an
AI-assisted translation with a binding video-editing glossary, **not yet proofread by a native
speaker**. Coverage measures lookup keys, not linguistic approval or a complete UI walkthrough.
In particular, Bin is **Přihrádka**, Trash is **Koš**, Lift is **Zvednout**, Extract is
**Vyjmout s posunem**, and Timeline is **Časová osa**. Delete is **Odstranit** and Remove is
**Odebrat**; image- and audio-processing names such as Remove Fringe or Flicker Removal keep
**Odstranit**. The original catalog header comments were preserved; their older glossary
shorthand is superseded by these terms and the catalog rows.

The current catalog parser and formatter have no plural-variant selection, and none of the
other catalogs provide plural rows. The UI's existing singular branches are retained; other
counts use neutral wording such as “Počet klipů: {n}”, valid for 0, 1, 2–4 and larger counts
without a new runtime API.
Native review should concentrate on audio automation terms, Slip/Slide/Roll operations,
creative effect names, and the shared `Subtitle` key (caption format and graphics subtitle).

## Mongolian editing terminology

The Mongolian catalog uses **эвлүүлэг** for a sequence, **хугацааны шугам** for the timeline,
**зам** for a track and **залгаас** for the cut between clips. The command labels describe what
changes in the edit. These distinctions follow the [trim operations](../crates/edit/src/lib.rs)
and [multi-camera commands](../crates/engine/src/multicam.rs).

| Command | Mongolian label | What to check in review |
|---|---|---|
| Ripple Edit Tool | Зай үлдээлгүй тайрах хэрэгсэл | Following clips move with the trimmed edge. |
| Rolling Edit Tool | Залгаас шилжүүлэх хэрэгсэл | Moving the cut changes the lengths of both adjacent clips. |
| Slip Tool | Клипийн агуулга шилжүүлэх хэрэгсэл | The source range changes while the clip stays in place. |
| Slide Tool | Клипийн байрлал шилжүүлэх хэрэгсэл | The clip moves with its content intact. Its neighbours are trimmed. |
| Lift | Завсар үлдээж хасах | Removing the marked range leaves a gap. |
| Extract | Зай үлдээлгүй хасах | Removing the marked range closes the gap. |
| Flatten | Сонгосон камерын эх клипээр солих | Each multi-camera segment is replaced by the source clip for its selected angle. |

Drop-frame timecode skips **numbers** (дугаар алгасах). A playback warning about dropped frames
refers to **frames** (кадр алгасах). The `dock` context gives tabs shorter names while menus keep
the full labels. On narrow layouts, the `tab`, `keycap` and `keydetail` contexts supply shorter
labels for the dock, keyboard diagram and shortcut links. The command catalog, search and
accessible names retain the original localized wording. Dynamic status and job messages use
`@msg` templates. Only nested errors and reasons are translated recursively, so names and paths
stay intact. The `export` context distinguishes the H.264 Baseline profile from a text baseline.

On macOS, the 2026-12-24 visual check used the demo project at 1280×800, with additional checks
at 1024×720 and 1440×900. It paired screenshots with accessible labels across 29 panels,
11 workspace layouts, 16 preference pages and the AI integrations page. It also covered Home,
New Project, Import, H.264 export and editing dialogs. A temporary WAV file and an offline clip
exercised file properties, the XMP confirmation and Link Media. The check did not overwrite
any media or sidecars.

At 1024×720, switch between the workspaces and back to Editing to check cached tab titles.
In Keyboard Shortcuts, check Q and W, the arrow keys, the modifier combinations and the
right-hand command links. Toggle Audio During Scrubbing twice and check both status messages.

When rechecking Audio Gain, confirm that **all four radio labels** are visible. In Synchronize,
Merge Clips and Create Multi-Camera Source Sequence, check **Timecode** above Ignore Hours.
These labels could be present in the accessibility tree but absent from the image. At 1024×720
check that all five Link Media actions fit in one row. Crowded tab strips and shortcut keycaps
can still shorten labels with an ellipsis. The string report does not cover all dynamic messages
or system dialogs. Native-speaker review is pending.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-24 | minor | Mongolian (mn) available under Edit ▸ Language ▸ Монгол and in Settings. The interface report found no missing Mongolian strings after the desktop checks. New or unlisted text falls back to English. |
| 2026-12-13 | minor | Native Traditional Chinese (Taiwan) with locale detection, saved preferences and English fallback when fonts lack coverage |
| 2026-12-09 | minor | Hindi (hi): catalog of 3,784 rows (#5745), its wording shared with craft-i18n `locales/hi/`; System Language picks it for `hi` tags; 10 of the 12 key languages near-complete |
| 2026-10-31 | minor | Bosnian (bs): 41 strings added since it landed translated (markers, clip mismatch, updates, work area bar, track names), 3,651 entries |
| 2026-10-30 | minor | Bosnian (bs, Latin, Ijekavian) covers the whole interface: 3,610 entries, Edit ▸ Language ▸ Bosanski, every `bs-*` locale; AI-assisted, not native-reviewed |
| 2026-10-26 | minor | Swedish (sv) covers the whole interface (all 3,581 strings); System Language picks it for `sv-*` locales |
| 2026-10-23 | minor | Missing translations never fail a test or build (they show in English); `cargo xtask i18n-report`, also run by `cargo xtask ci`, lists them per language |
| 2026-10-19 | minor | Added Czech (`cs`) interface catalog and locale detection; rewrote all catalog rows with a binding glossary; AI-assisted, not yet proofread by a native speaker |
| 2026-10-19 | major | Russian (ru) covers the whole interface: 3,592 entries (100% of the Spanish catalog), `ru.tsv` translated from the English sources with Premiere-style Russian vocabulary; a font test covers the Russian alphabet including «ё», System Language maps `ru-*`; native review welcome |
| 2026-10-13 | minor | German (de) covers the whole interface: every entry of the Spanish catalog (3,590); the tests require the core menus and the macOS app menu and reject entries without a Spanish one |
| 2026-10-11 | minor | German (de) ships the menus (#630): 371 of 3,498 strings (10.6%), native-reviewed; dimension now 2 menus-only, 5 none |
| 2026-10-10 | major | Created from ROADMAP.md's "Interface localization" section; catalog coverage measured (es 3,496, ja 3,487, zh-cn 3,485, pt-br 348, uk 351 of 3,498); the 12-language table and script-support gaps added |
