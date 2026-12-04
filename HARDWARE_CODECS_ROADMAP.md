# Hardware Codecs Roadmap — FilmCraft Cross-Platform Encoding & Decoding

> **Created:** 2026-12-04 · **Last updated:** 2026-12-04 · **Target:** Adobe Premiere Pro 2026 (26.5.2) parity

This roadmap tracks the complete implementation of hardware video encoding and decoding across all major codecs (`H.264/AVC`, `H.265/HEVC`, `AV1`, `VP9`) on Windows, Linux, and macOS.  
Each sub-task is linked to exact file paths in this codebase. After completing a task, mark `[x]`, record PR/branch name, and note any hardware/CI caveats.

---

## Current State Summary (from `main` branch audit)

| Backend | Platform | Decode | Encode | Notes |
|---------|----------|--------|--------|-------|
| **VideoToolbox** | macOS | H.264, HEVC (8/10-bit, 4:2:0/4:2:2) | H.264 (opt-in), HEVC (8/10-bit) | `crates/platform/src/videotoolbox.rs`, `videotoolbox_encode.rs` |
| **Media Foundation / DXVA** | Windows | H.264, HEVC, VP9, AV1 (8/10-bit) | NVENC H.264 (Win/Linux), NVENC HEVC Main 10 HDR (Win) | `crates/platform/src/media_foundation.rs`, `nvenc.rs` |
| **NVDEC** | Linux (64-bit) | H.264, HEVC | — | `crates/platform/src/nvdec.rs` |
| **VA-API** | Linux | H.264, HEVC | — | `crates/platform/src/vaapi.rs` (decode only) |
| **AMD AMF** | Windows | — | H.264, HEVC (AV1 deferred) | `crates/platform/src/amf/` |
| **Intel QSV** | Windows, Linux | — | H.264, HEVC, AV1 (WIP) | `feat/intel-qsv-encoder` branch |
| **Software (craft-libs)** | All | H.264, HEVC, VP9, AV1 | H.264, HEVC, AV1 (baseline) | `crates/codecs`, `crates/export` |

---

## Phase 1: Repository Hygiene & Pending PR Finalization

### 1.1 Separate AMF AV1 fallback commit
- **Branch:** `fix/amf-av1-fallback`
- **File:** `crates/platform/src/amf/export.rs` (lines 78-147)
- **Action:** Ensure `config()` explicitly matches `Format::Av1` and returns `Ok(None)` for software fallback with clean comments noting RDNA 3/4 verification. Separate from any `CONTRIBUTORS.md` changes.
- **Status:** `[x]` PR/branch: `fix/amf-av1-fallback` (pushed to origin)  Caveats: None

### 1.2 Sync & finalize Intel QSV (`feat/intel-qsv-encoder`)
- **Branch:** `feat/intel-qsv-encoder`
- **Files:**
  - `crates/platform/src/qsv/export.rs` — factory, config, encoder
  - `crates/platform/src/qsv/session.rs` — session management
  - `crates/platform/src/qsv/device.rs` — Intel GPU device discovery
  - `crates/platform/src/qsv/mod.rs` — module exports
  - `crates/platform/src/lib.rs` — registration
- **Action:** Merged upstream/main into branch (resolved QSV registration conflicts). Ensured H.264, HEVC, AV1 (Main 8-bit & Main 10 10-bit) work with rate control (CQP/VBR) on Windows and Linux 64-bit. Run `cargo xtask ci`.
- **Status:** `[x]` PR/branch: `feat/intel-qsv-encoder` (merged with upstream/main, pushed to origin)  PR: #1128  Caveats: None - all quality gates pass

### 1.3 Sync & finalize Pure-Rust Software AV1 (`feat/av1enc-software`)
- **Branch:** `feat/av1enc-software`
- **Files:**
  - `crates/av1enc/` (removed - was duplicate DC-only encoder)
  - `crates/export/src/encoders.rs` — `av1_factory` using `craft_video::av1::Encoder` from craft-libs
  - `crates/export/src/registry.rs` — registered `av1_factory` in `video_factories()`
  - `crates/export/src/format.rs` — AV1 format handling
  - `crates/export/src/settings.rs` — AV1 export settings
  - `crates/export/src/settings_tests.rs` — AV1 test cases
  - `crates/export/Cargo.toml` — dependency on `craft_video` AV1 encoder
  - `crates/export/src/settings_tests.rs` — `av1_is_an_mp4_format_with_builtin_encoder` test
  - `xtask/src/main.rs` — layer checks
- **Action:** Replaced duplicate DC-only FilmCraft AV1 encoder (`crates/av1enc/`) with craft-libs `craft_video::av1::Encoder` (clean-room Rust AV1 from AOMedia spec). The software AV1 encoder is now registered in `video_factories()` and automatically used as fallback when hardware AV1 returns `Ok(None)`. Removed `crates/av1enc/` (5252 lines deleted) and updated all i18n catalogs (16 languages) with "Software (AV1 baseline, DC-only)" labels. Updated PR #1182.
- **Status:** `[x]` PR/branch: `feat/av1enc-software` (synced with origin, pushed)  PR: #1182  Caveats: None - all quality gates pass

---

## Phase 2: Complete Hardware Decoding (Zero-Copy Timeline Playback)

### 2.1 Linux NVDEC AV1 (and VP9)
- **Branch:** `feat/linux-nvdec-av1-vp9`
- **Files:**
  - `crates/platform/src/nvdec.rs` — decoder factory
  - `crates/platform/src/nvdec/cuvid.rs` — CUVID FFI
  - `crates/platform/src/nvdec/ffi.rs` — FFI constants
  - `crates/platform/src/media_foundation/stream.rs` — Windows D3D11VA planning
  - `crates/codecs/src/hw.rs` — codec enum & helpers
  - `crates/codecs/src/video.rs` — disposable checks
  - `crates/platform/src/nvdec/abi_tests.rs` — ABI layout tests
- **Action:** Extended `cudaVideoCodec_AV1` (8-bit Main, 10-bit Main 10) and `cudaVideoCodec_VP9` support. Added runtime probe for GPU capability. Updated Windows D3D11VA planning for VP9/AV1.
- **Status:** `[x]` PR/branch: `feat/linux-nvdec-av1-vp9` (PR #5512)  Caveats: Need NVIDIA GPU with AV1/VP9 decode support

### 2.1a AV1 Encoder Development Branches (craft-libs integration)
- **Branch:** `feat/av1enc-partitioning` (666 commits ahead of main)
- **Branch:** `feat/av1enc-residuals` (665 commits ahead of main)
- **Files:** `crates/export/src/` — AV1 software encoder partitioning and residual coding
- **Action:** These implement recursive quad-tree partitioning, entropy coding, and residual coding for the pure-Rust AV1 encoder. Need rebase onto main and integration with `feat/av1enc-software`.
- **Status:** `[ ]` PR/branch: Local branches exist, need rebase and merge  Caveats: Large rebases required (666/665 commits)

### 2.2 Linux VA-API Decoding (H.264, HEVC, AV1, VP9)
- **Branch:** `feat/vaapi-decode-av1-vp9`
- **Files:**
  - `crates/platform/src/vaapi.rs` — factory, probe
  - `crates/platform/src/vaapi/h264.rs`, `hevc.rs` — existing parsers/DPB
  - **New:** `vaapi/av1.rs`, `vaapi/vp9.rs` — AV1/VP9 front ends
  - `crates/platform/src/vaapi/ffi.rs` — FFI constants
- **Action:** Add `VAProfileAV1Profile0` (8/10-bit), `VAProfileVP9Profile0`/`Profile2`. Implement stateless decode with existing parser/DPB architecture.
- **Status:** `[ ]` PR/branch: ________  Caveats: ________

### 2.3 Windows D3D11VA / Media Foundation Codec Completeness
- **Branch:** `feat/mf-decode-complete`
- **Files:**
  - `crates/platform/src/media_foundation.rs` — decoder factory, stream info
  - `crates/platform/src/media_foundation/stream.rs` — format planning, spec mapping
- **Action:** Verify H.264, HEVC (8/10-bit), AV1 (8/10-bit), VP9 decode. Ensure HDR metadata (Rec.2100 PQ/HLG) passthrough via `ColorSignal`.
- **Status:** `[ ]` PR/branch: ________  Caveats: ________

### 2.4 macOS VideoToolbox Decoding (AV1 & VP9)
- **Branch:** `feat/videotoolbox-decode-av1-vp9`
- **Files:**
  - `crates/platform/src/videotoolbox.rs` — VtDecoder, factory
- **Action:** Extend to `kCMVideoCodecType_AV1` (Apple Silicon M3/M4+), `kCMVideoCodecType_VP9`. Add runtime `VTIsHardwareDecodeSupported` probing, graceful fallback to software.
- **Status:** `[ ]` PR/branch: ________  Caveats: ________

---

## Phase 3: Linux Hardware Encoding via VA-API (Major Missing Gap)

### 3.0 Performance Branch Integration
- **Branch:** `feat/ram-scaled-gop-cache` (3095 commits ahead of main)
- **Files:** `crates/export/src/` — RAM-scaled GOP cache for export performance
- **Action:** This implements a RAM-aware GOP cache to optimize export performance. Needs rebase onto main and integration.
- **Status:** `[ ]` PR/branch: Local branch exists, needs rebase  Caveats: Large rebase required (3095 commits)

### 3.1 VA-API Hardware Encoder Core + H.264/AVC
- **Branch:** `feat/vaapi-encode-h264`
- **Files:**
  - **New:** `crates/platform/src/vaapi/encode.rs` — session management, surface upload, rate control
  - **New:** `crates/platform/src/vaapi/encode_h264.rs` — H.264 profile/level, parameter sets
  - `crates/platform/src/lib.rs` — registration on Linux
- **Action:** Implement `VAEntrypointEncSlice` / `VAEntrypointEncSliceLP`. Support NV12/P010 surfaces. Rate control: CBR, VBR, CQP. H.264 export on Linux.
- **Status:** `[ ]` PR/branch: ________  Caveats: Need Linux VA-API capable GPU (Intel/AMD)

### 3.2 VA-API HEVC (H.265) Export
- **Branch:** `feat/vaapi-encode-hevc`
- **Files:**
  - **New:** `crates/platform/src/vaapi/encode_hevc.rs` — HEVC Main / Main 10, HDR metadata
- **Action:** Add 8-bit (Main) and 10-bit (Main 10) HEVC encoding. HDR static metadata (SEI, VUI) support.
- **Status:** `[ ]` PR/branch: ________  Caveats: ________

### 3.3 VA-API AV1 Export
- **Branch:** `feat/vaapi-encode-av1`
- **Files:**
  - **New:** `crates/platform/src/vaapi/encode_av1.rs` — AV1 Profile 0 (8/10-bit), OBU generation
- **Action:** Add `VAProfileAV1Profile0` (8-bit & 10-bit) for AMD RDNA 3/4 and Intel Arc/Xe. Generate valid sequence headers/OBUs for MP4/MKV/WebM muxing.
- **Status:** `[ ]` PR/branch: ________  Caveats: ________

---

## Phase 4: Cross-Platform Encoder Parity & Container Expansion

### 4.1 NVENC AV1 Linux Enablement
- **Branch:** `feat/nvenc-av1-export` (existing branch with AV1 support, Windows-only)
- **Files:**
  - `crates/platform/src/nvenc/export.rs` — factory, config (already has AV1 support)
  - `crates/platform/src/nvenc.rs` — session, `av1_available()` probe
  - `crates/platform/src/lib.rs` — registration
- **Action:** Audit `Nvenc::open` on Linux; lift Windows-only restriction for AV1 where driver supports `NV_ENC_CODEC_AV1_GUID`. Verify runtime behavior. Branch is 3154 commits ahead of main — needs rebase.
- **Status:** `[ ]` PR/branch: `feat/nvenc-av1-export` (needs rebase onto main, then Linux enablement)  Caveats: Large rebase required

### 4.2 macOS VideoToolbox Encoder Enhancement
- **Branch:** `feat/videotoolbox-encode-enhance`
- **Files:**
  - `crates/platform/src/videotoolbox_encode.rs` — encoder, config, profiles
- **Action:** Verify H.264 and HEVC (8/10-bit) hardware export. Expose rate control (CQP/VBR) and quality settings consistently with Windows/Linux.
- **Status:** `[ ]` PR/branch: ________  Caveats: Need macOS with VideoToolbox HEVC encoder

### 4.3 Export Rate Control & GOP Cache (merged)
- **Branch:** `feat/export-rate-control-and-gop-cache` (merged with main at cee43620)
- **Files:** `crates/export/src/` — advanced rate control (CQP/VBR multipass) and adaptive GOP cache
- **Action:** Already merged; verify functionality in main.
- **Status:** `[x]` PR/branch: Merged to main (cee43620)  Caveats: None

### 4.4 Multi-Container Hardware Export (MKV / WebM)
- **Branch:** `feat/hw-export-mkv-webm`
- **Files:**
  - `crates/export/src/pipeline.rs` — muxer selection
  - `crates/export/src/container/` — MKV/WebM writers
  - Hardware encoder `sample_entry()` implementations (AV1 `av1C`, HEVC `hvcC`, H.264 `avcC`)
- **Action:** Extend hardware AV1, HEVC, H.264 export beyond MP4/MOV to Matroska (`.mkv`) and WebM (`.webm`, for AV1/VP9 + Opus). Reuse existing OBU/parameter-set extraction.
- **Status:** `[ ]` PR/branch: ________  Caveats: Need MKV/WebM container writers for hardware encoder output

### 4.5 Performance Branches
- **Branch:** `perf/av1-decoder-optimizations` (2439 commits ahead of main)
- **Files:** `crates/codecs/src/` — AV1 decoder performance improvements
- **Action:** This implements AV1 decoder optimizations (parallel row bands, etc.). Needs rebase onto main.
- **Status:** `[ ]` PR/branch: Local branch exists, needs rebase  Caveats: Large rebase required (2439 commits)

### 4.6 Codex Branches (AV1 related)
- **Branch:** `codex/av1-decoder-performance` — AV1 decoder performance
- **Branch:** `codex/av1-software-encoder` — AV1 software encoder
- **Branch:** `codex/av1-fixes` — AV1 fixes
- **Action:** Review and merge relevant AV1 improvements from codex branches.
- **Status:** `[ ]` PR/branch: Local branches exist  Caveats: Need to audit for clean-room compliance

### 4.7 AMD AMF AV1 Enablement (Post-Verification)
- **Branch:** `feat/amf-av1-enable`
- **Files:**
  - `crates/platform/src/amf/export.rs` — remove `Ok(None)` fallback
  - `crates/platform/src/amf/session.rs` — already has AV1 config
  - `crates/platform/src/amf/mod.rs` — `av1_available()`, `av1_hdr_available()` probes
- **Action:** Provide feature/probe flag or ready-to-enable path for `AMFVideoEncoderVCE_AV1` (Main & Main 10) once RDNA 3/4 hardware output is validated.
- **Status:** `[ ]` PR/branch: ________  Caveats: ________

---

## Quality Gate Checklist (run before finishing each task)

- [ ] `cargo fmt --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] `cargo xtask layers` (if crate structure changed)
- [ ] `cargo xtask wasm` (if L0-L4 crate changed)
- [ ] Update `README.md`, `docs/architecture.md`, `docs/gaps.md` in the PR
- [ ] Record attribution in `ATTRIBUTION.md` for any new FFI constants/structs

---

## Attribution Tracking

All FFI ABI structs/constants must be:
- Transcribed from permissively licensed headers only (MIT `nvEncodeAPI.h`, `ffnvcodec`, MIT `AMF`, `libva`, `vpl`/`mfx`, Apple `VideoToolbox`)
- Recorded in `ATTRIBUTION.md` with source URL and license
- Unit tested for ABI layout (hand-derived expected offsets/sizes in comments)

---

## Next Action

**Item 1.1 is complete.** The `fix/amf-av1-fallback` branch has been created and pushed (PR #5511).

**Item 1.2 is complete.** The `feat/intel-qsv-encoder` branch has been synced with upstream/main, all QSV registration conflicts resolved, and pushed to origin (PR #1128 updated).

**Item 1.3 is complete.** The `feat/av1enc-software` branch has been synced with upstream/main. The duplicate DC-only FilmCraft AV1 encoder (`crates/av1enc/`) was replaced with craft-libs `craft_video::av1::Encoder` from the pinned craft-libs revision. The software AV1 encoder is registered in `video_factories()` and automatically used as fallback when hardware AV1 returns `Ok(None)`. All i18n catalogs (16 languages) updated with "Software (AV1 baseline, DC-only)" labels. PR #1182 updated and all quality gates pass.

**Item 2.1 is complete.** The `feat/linux-nvdec-av1-vp9` branch has been created and pushed (PR #5512). Linux NVDEC now supports AV1 (8-bit Main & 10-bit Main 10) and VP9 (8-bit Profile 0 & 10-bit Profile 2) decoding via nvcuvid. All FFI constants transcribed from MIT-licensed `ffnvcodec` headers, ABI layout tests added.

Next up: **Phase 2** — Complete Hardware Decoding (Zero-Copy Timeline Playback)

**Item 2.2** — Linux VA-API Decoding (H.264, HEVC, AV1, VP9): Add `VAProfileAV1Profile0` (8/10-bit), `VAProfileVP9Profile0`/`Profile2` to VA-API decoder. Extend `crates/platform/src/vaapi.rs`, `vaapi/av1.rs`, `vaapi/vp9.rs`, `vaapi/ffi.rs`.

**Item 2.3** — Windows D3D11VA / Media Foundation Codec Completeness: Verify H.264, HEVC (8/10-bit), AV1 (8/10-bit), VP9 decode with HDR metadata (Rec.2100 PQ/HLG) passthrough via `ColorSignal`.

**Item 2.4** — macOS VideoToolbox Decoding (AV1 & VP9): Extend to `kCMVideoCodecType_AV1` (Apple Silicon M3/M4+) and `kCMVideoCodecType_VP9` with runtime `VTIsHardwareDecodeSupported` probing and graceful fallback.