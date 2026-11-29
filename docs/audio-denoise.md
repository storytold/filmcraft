# Remove noise from audio

`audio.denoise` (Local AI panel ▸ Remove noise from audio) cleans the audio of the selected clips
with the [RNNoise](https://jmvalin.ca/demo/rnnoise/) neural network, run by FFmpeg's `arnndn`
filter on this computer. Nothing is uploaded. The cleaned audio is added as a new clip on a new
audio track at the clip's place and the original audio clip is switched off (not deleted).

## What it needs

- **FFmpeg** on the `PATH` (`ffmpeg -filters` lists `arnndn`).
- **The model file** `sh.rnnn` in `<data folder>/models/rnnoise/` (on Windows
  `%APPDATA%\FilmCraft\models\rnnoise\`). It is **not** shipped with FilmCraft or kept in this
  repository. The one used in testing is `sh.rnnn` (297,646 bytes) from
  `https://github.com/GregorR/rnnoise-models` (`somnolent-hogwash-2018-09-01`, trained for
  recording noise over speech); the repository's README says the models are not subject to
  copyright. Check the terms yourself before redistributing one.

Without either the command fails with a message that says which is missing and changes nothing.

## Limits

- It runs as a job on a clip, not live on the timeline; cleaned files are cached in
  `<data folder>/cache/denoise/` (the cache is not cleaned up automatically).
- Clips with a speed change and clips of generated media are refused.
- Built for speech: music and tones are reduced too.
- It starts FFmpeg as a separate program, which `crates/engine` otherwise does not do; a model
  that runs inside FilmCraft would remove that dependency.
