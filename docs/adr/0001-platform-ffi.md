# ADR 0001: `unsafe` OS media FFI in `crates/platform`, and nowhere else

- **Status:** accepted (2026-10-05, approved by the project owner; recorded in
  [AGENTS.md](../../AGENTS.md) (rule 13, `unsafe` in `## This repository`))
- **Issue:** #30 (hardware acceleration)

## Context

FilmCraft is pure Rust and the workspace sets `unsafe_code = "forbid"`. Every codec has a
clean-room software decoder, and those remain the reference. But decoding 4K H.264 / HEVC in
software costs 85â€“120 ms of CPU per frame on an M4 Pro, so 4K playback drops frames under load,
while every current computer has a hardware video decoder the operating system exposes
(VideoToolbox on macOS; Media Foundation / D3D11 on Windows and VA-API on Linux later).

Using it needs FFI into C / Objective-C APIs, which is `unsafe` Rust. The bindings we use (the
`objc2-*` crates, MIT / Apache-2.0 / Zlib) are generated declarations; nothing GPL/LGPL is linked.

## Decision

Allow `unsafe` in exactly one crate, `crates/platform` (`filmcraft-platform`, layer L5), for one
job: OS media FFI (hardware decoding, and hardware encoding through NVENC). Audio output, dialogs, menus
and other OS integration do not go in it. The exception is one small window-system call that
needs `unsafe` and that no safe binding offers: `display_color` (tagging the macOS window's Metal
layer with its colour space, #2115). It follows the same containment rules below. [ADR 0002](0002-background-thread-priority.md) adds one more
use under the same rules: lowering the scheduling priority of background job threads.

Containment rules:

1. The crate does not use `lints.workspace = true`. Its own `[lints]` table copies the workspace
   lints except `unsafe_code = "deny"` (not `forbid`), and adds
   `clippy::undocumented_unsafe_blocks = "deny"`. Only FFI modules may opt in with
   `#[allow(unsafe_code)]`; the current allowances and deviations are recorded below. The fallback
   logic in `hybrid`, the decoder logic in `media_foundation`, `annexb`, `biplanar`, and the encoder
   logic in `nvenc` (H.264 and H.265 alike) keep `unsafe` denied. NVENC's H.265 support
   added no `unsafe` module: it reuses `nvenc::ffi` and `nvenc::session` (new data declarations and
   a second codec-configuration member of an existing union).
2. Every `unsafe` block has a `// SAFETY:` comment saying why it is sound.
3. The public API is safe: no `pub unsafe fn`, no raw pointers or FFI types in public signatures;
   failures are `Result`s. The crate keeps the never-crash `deny(clippy::unwrap_used, â€¦)`
   attribute of every clean crate.
4. No panic crosses the FFI boundary. This applies to VideoToolbox's decoder and encoder output
   callbacks, NVDEC's parser callbacks, and VA-API's error-message callback; their current unwind
   guards are described below. Media Foundation drives a synchronous decoder MFT with
   `ProcessInput` / `ProcessOutput` and registers no Rust callbacks. NVENC loads the driver library
   at run time and registers no Rust callbacks either.
5. The crate compiles on every target. OS bindings are target-specific dependencies (the
   `objc2-*` crates on macOS, the official `windows` crate on Windows: MIT OR Apache-2.0, already
   in the lockfile through wgpu / winit, with only the Win32 features the backend uses); elsewhere
   `register()` reports `Unavailable` and does nothing. It is not part of the wasm check (L5).

## Current implementation (source audit, 2026-10-24)

Checked against `main` at
[`552f008d2757e307194256b3e672c9c1de4fa9b2`](https://github.com/storytold/filmcraft/commit/552f008d2757e307194256b3e672c9c1de4fa9b2)
for [#2814](https://github.com/storytold/filmcraft/issues/2814). This section records source
facts, not new architecture approvals or evidence that builds, hardware tests or a complete
soundness review passed. The accepted decision, its approval date and the containment rules above
remain in effect; implementation differences are not exceptions to those rules.

### Unsafe allowances and module boundaries

[`Cargo.toml`](../../crates/platform/Cargo.toml) still denies `unsafe_code` and
`clippy::undocumented_unsafe_blocks`. The following are the actual allowance scopes:

| Target | Scope carrying `#[allow(unsafe_code)]` | Work at the boundary |
|---|---|---|
| macOS | [`videotoolbox`](../../crates/platform/src/videotoolbox.rs) | VideoToolbox decoding, CoreMedia/CoreVideo buffers and its output callback. |
| macOS | [`videotoolbox_encode`](../../crates/platform/src/videotoolbox_encode.rs) | VideoToolbox H.264/HEVC encoding and its output callback; `dlsym` resolves an optional VideoToolbox property. |
| Windows | [`media_foundation::gpu`](../../crates/platform/src/media_foundation/gpu.rs), [`media_foundation::mft`](../../crates/platform/src/media_foundation/mft.rs) | COM, Media Foundation, D3D11 device setup and surface readback. |
| Windows / 64-bit Linux | [`nvenc::ffi`](../../crates/platform/src/nvenc/ffi.rs), [`nvenc::session`](../../crates/platform/src/nvenc/session.rs), [`nvenc::device`](../../crates/platform/src/nvenc/device.rs) | NVENC declarations and calls, driver loading, D3D11 or CUDA device/context operations. |
| Windows | [`amf::ffi`](../../crates/platform/src/amf/ffi.rs), [`amf::session`](../../crates/platform/src/amf/session.rs) | AMD AMF declarations, `amfrt64.dll` loading, encoder sessions and host-surface writes (see the AMF addendum). |
| 64-bit Linux | [`nvdec::cuvid`](../../crates/platform/src/nvdec/cuvid.rs) | NVDEC driver calls, parser callbacks and CUDA readback, using `nvenc::device`. |
| 64-bit Linux | [`nvdec::vulkan`](../../crates/platform/src/nvdec/vulkan.rs) | Match CUDA and Vulkan devices, share a decoder transfer buffer, and synchronize ownership before handing textures to the compositor. |
| Linux | [`vaapi::va`](../../crates/platform/src/vaapi/va.rs) | libva/libva-drm loading, displays, decoding, surface readback and logging. |
| 64-bit Linux | [`nvenc::gpu`](../../crates/platform/src/nvenc/gpu.rs) | Vulkan device creation with external memory and semaphores, and CUDA import of the exported buffer for NVENC's GPU input. |
| Linux | [`driver_order`](../../crates/platform/src/driver_order.rs) | Loads `libcuda.so.1` and calls `cuInit` once per process, after the VA-API driver, so NVIDIA's two drivers never start at the same time. |
| macOS | [`display_color::tag_windows_srgb`](../../crates/platform/src/display_color.rs) (function only) | Tags each window's Metal layer with its colour space (#2115); a non-media window-system call, like `cursor`. |

The media allowances are on module declarations in
[`lib.rs`](../../crates/platform/src/lib.rs) and the backend module files
([Media Foundation](../../crates/platform/src/media_foundation.rs),
[NVENC](../../crates/platform/src/nvenc.rs),
[NVDEC](../../crates/platform/src/nvdec.rs), [VA-API](../../crates/platform/src/vaapi.rs)).
They apply to the module's contents, rather than to individual blocks; the
`display_color` allowance is on that function itself. There is no crate-wide `allow(unsafe_code)`.
`vaapi::ffi` and `nvdec::ffi` contain public declarations but do not carry an unsafe allowance.

Added after this audit: [`thread_priority`](../../crates/platform/src/thread_priority.rs) (macOS;
[ADR 0002](0002-background-thread-priority.md)) carries `#[allow(unsafe_code)]` on its module
declaration in `lib.rs`. `pthread_set_qos_class_self_np` lowers a background job thread there.

### Callbacks into Rust and panic handling

The registered production callbacks are:

| Backend and entry point | Guard and outcome visible in the source |
|---|---|
| `videotoolbox::output_callback` (`extern "C-unwind"`) | `catch_unwind(AssertUnwindSafe(..))` guards decoded-picture processing. A caught panic becomes `Output::Failed`, queued through `Shared::push`. |
| `videotoolbox_encode::output_callback` (`extern "C-unwind"`) | The same guard covers compressed-packet processing; a caught panic becomes `Output::Failed`. |
| `nvdec::cuvid::{sequence, decode, display}` (`extern "C"`) | All three call the shared `callback` helper, whose processing closure runs under `catch_unwind(AssertUnwindSafe(..))`. The first error or caught panic is stored in `State::error` and returns `0`; `Session::parse` checks that error after the driver call. |
| `vaapi::va::on_error` (`extern "C"`) | `catch_unwind` surrounds message conversion and logging; a caught panic is ignored. `Display::init` registers this callback and disables libva's info callback. |

NVDEC installs its three callbacks in `Session::create_parser`; they run synchronously within
`cuvidParseVideoData`. The VideoToolbox callbacks deliver output asynchronously through their
shared queues. NVENC's function-table entries are driver functions called by Rust, not callbacks
registered with the driver. Media Foundation uses `Mft::input` / `Mft::poll` and rejects
asynchronous MFTs in `Mft::configure`.

These guards do not validate foreign pointers, prevent driver faults or prove state lifetimes
and aliasing sound. Error recording and queueing outside a guarded closure must also obey rule 4;
in particular, the VideoToolbox callbacks call `Shared::push` after `catch_unwind` returns.
An `extern "C-unwind"` signature does not relax the requirement that no panic reach foreign code.

### Known deviations and follow-up

- **Public FFI surface:** rule 3 is not fully satisfied. `vaapi` publicly exports `ffi`, Linux
  `va`, and the `Accel` trait. `vaapi::va::Session::new` takes `&[ffi::VAProfile]`, and
  `Accel::decode_h264` / `decode_hevc` expose VA picture, matrix and slice parameter structures.
  `nvdec` publicly exports `ffi` and `cuvid`; for example, `ffi::CUVIDPICPARAMS` exposes the raw
  `pBitstreamData` and `pSliceDataOffsets` fields, and `nvdec::ffi` callback types contain raw pointers.
  There is no production `pub unsafe fn`, but that alone does not meet the no-public-FFI-types
  rule. [#2800](https://github.com/storytold/filmcraft/issues/2800) tracks the VA-API visibility
  and driver-input validation problem: `Session::decode_into` forwards supplied parameter
  structures and slice data to libva. Restoring encapsulation and checking caller-controlled
  driver inputs are code follow-ups; this document does not waive rule 3 or fix #2800.
- **Separate FFI hardening:** [#2812](https://github.com/storytold/filmcraft/issues/2812) remains
  open. Callback guards are not a resolution of its lifetime, COM-apartment or cleanup concerns.
  For example, `media_foundation::mft::Mft` still has a `Send` implementation based on a
  free-threaded assumption, `gpu::init_com` accepts `RPC_E_CHANGED_MODE`, and
  `gpu::Readback::read` calls `Unmap` after its Rust closure rather than through an unwind guard.
  Conversely, NVDEC's callback state now uses `Box::into_raw`; `Session::drop` reclaims it with
  `Box::from_raw` after parser destruction, or leaks it if the parser cannot be destroyed.
  That part of the older issue description must not be treated as an unchanged snapshot.
  None of these observations changes the safety requirements.

## The fallback guarantee

Registering a hardware decoder never makes a file undecodable, and never changes a picture, apart from
the rounding a format leaves to its decoders, which reaches an export only when that export asks
for it ([addendum](#addendum-2026-12-14-formats-that-leave-rounding-to-the-decoder)):

- The factory declines (the software decoder is used) when Settings â–¸ Playback â–¸ Hardware
  decoding is Off, for formats the hardware path does not take (field-coded H.264, bit depths
  other than 8 / 10, 4:4:4, mismatched luma / chroma depth), and when the OS cannot create a
  hardware session for the stream (hardware decoding is *required*, so the OS's own software
  decoder is never used instead of ours). VideoToolbox VP9 is the exception: its session is
  made at the first key frame (see the addendum below), so a session VideoToolbox rejects is
  reported by that first decode and falls back there, rather than being declined up front. On Windows that means the decoder MFT must be
  Direct3D-aware, the GPU's DXVA decoder must list the stream, and every picture must come back as
  a Direct3D 11 texture: Microsoft's decoder MFTs quietly decode in software when DXVA is not
  available, and a system-memory picture is treated as a failure.
- A hardware decoder that fails mid-stream (decode error, session invalidated by a GPU change or
  sleep, in-band parameter sets that differ from the sample entry) becomes the software decoder
  for that stream without the caller noticing: `HybridDecoder` replays the samples since the last
  restart point through it and drops pictures already returned. It is logged and counted
  (`perf.stats` `decode.hardware.fallbacks`).
- Pictures are interchangeable with the software decoder's: same planes (bit-exact on the H.264
  High, HEVC Main and Main 10 parity fixtures, including after seeks and flushes), colour, pixel
  aspect, pts and presentation order. Where a format leaves rounding to the decoder, the planes
  match within the tolerance that decoder's addendum states, and everything else still matches
  exactly. Tests compare the two on every run on macOS, and the fallback logic is tested on every
  platform with a stand-in hardware decoder.

## Consequences

- 4K H.264 / HEVC decode costs ~4 ms of CPU per frame instead of 85â€“120 ms
  ([performance.md](../performance.md)).
- Better patent posture for the most encumbered formats: H.264 / HEVC decoding is done by the
  operating system, which carries the licences, wherever hardware decoding is used.
- A new review burden: changes to `crates/platform` need the same scrutiny as any FFI code.
  Anything else that wants `unsafe` needs a new decision, not an extension of this one.

## Addendum (2026-10-06): hardware H.264 encoding

The crate's second use of the FFI is the one this decision named, hardware encoding: a VideoToolbox
H.264 encoder behind `filmcraft_export::VideoEncoder` (`videotoolbox_encode`, with the same
containment rules; `hardware_encode` is safe code). It differs from decoding in two ways, both
deliberate:

- **It is opt-in per export** (`ExportSettings::hardware_encoding`, `Off` by default). Exports from
  the built-in encoder are byte-identical across machines; a hardware encoder's output depends on the
  machine, so it must be asked for.
- **There is no mid-stream fallback.** A decoder can replay samples through another decoder; an
  encoder cannot hand a half-written stream to another one. The factory declines up front (the
  built-in encoder is used) for everything the hardware path does not take, and for any machine
  where the OS cannot create a hardware session; a hardware encoder that fails during an export
  stops it with an error.

Everything else in this record applies unchanged: `unsafe` stays in `crates/platform`, every block
has a `// SAFETY:` comment, no panic crosses the FFI boundary, the public API is safe, and the crate
compiles everywhere (the VideoToolbox backend is macOS-only; `register()` also selects the other
backends described in this record).

## Addendum (2026-10-08): NVENC HEVC Main 10 (HDR)

HDR H.265 added no `unsafe` module either. `nvenc::ffi` gained data declarations (the HEVC picture
parameters, `NV_ENC_SEI_PAYLOAD`, the 10-bit buffer format) checked by the generated layout tests, and
`nvenc::session` gained the P010 pitch check and the SEI pointers it hands to the driver, which are
heap blocks owned by the session for its whole life (`// SAFETY:` comments say so). The conversion from
float pictures to 10-bit planes is safe code in the export crate.

## Addendum (2026-10-07): hardware H.265 (HEVC) encoding

The same VideoToolbox session wrapper also creates HEVC sessions (`VtProfile::HevcMain`). The rules
above hold; HEVC adds one difference. The crate has no software HEVC encoder to fall back to, and
there will not be one (pure Rust, clean-room: x265 is GPL), so `Format::Hevc` exists only where the
OS has a hardware encoder. Choosing the format is the opt-in, `filmcraft_export::available` asks a
probe the platform crate registers, and what the hardware path does not take (two-pass, odd sizes,
a machine without the encoder) is an error naming the reason instead of a different encoder.

## Addendum (2026-10-08): VA-API hardware decoding on Linux

The Linux backend this decision named: H.264 and HEVC decoding through VA-API (`vaapi/`). The rules above
hold; VA-API differs from the other two backends in three ways.

- **libva is loaded at run time** (`libva.so.2`, `libva-drm.so.2`, through `libloading`: ISC, already
  in the lockfile through wgpu). Building needs no libva headers, and a system without libva, a DRM
  render node or a working driver starts as before and decodes in software (`register()` reports
  `Unavailable`). The declarations (`vaapi/ffi.rs`) are transcribed from libva's MIT-licensed
  `va.h`, and `vaapi/abi_tests.rs` checks sizes, offsets, constants and bit-field positions against a
  C compiler's view of it, as for NVENC. Only `vaapi::va` carries `#[allow(unsafe_code)]`; the
  declarations, the H.264 front end (`vaapi::h264`) and the decoder (`VaDecoder`) are safe code.
- **Decoding is stateless:** the host parses the stream and keeps the decoded picture buffer; the GPU
  only decodes slice data. FilmCraft does that host side with the software decoders' own parsers and
  DPBs (`filmcraft_h264::dpb` and `filmcraft_hevc::dpb` are generic over what a picture is), so the two decoders decide alike by
  construction, and the front end is tested on every OS against a stand-in for the hardware. The
  one place they cannot agree is concealment: pictures predicted from frames that were never decoded
  (the leading pictures of an open H.264 GOP after a seek) are concealed by both but can differ;
  HEVC pictures with references that were never decoded go to the software decoder instead.
- **One callback into Rust:** libva's error messages go to our log through a callback that runs under
  `catch_unwind`; its info messages are turned off.

The fallback guarantee is unchanged: what the hardware path does not take is declined up front or,
mid-stream, handed to the software decoder by `HybridDecoder`.

## Addendum: Linux NVENC H.264 encoding

The existing NVENC session is shared with 64-bit Linux. Only device acquisition and driver loading
are platform-specific: Windows retains the Direct3D device; Linux retains the first CUDA device's
primary context through `libcuda.so.1`. `cuDevicePrimaryCtxRetain` does not push a context onto the
calling thread's stack. The retained reference is released after the NVENC session and its buffers;
other users' references are not reset. `libnvidia-encode.so.1` stays loaded with its function table.
Both libraries come from the installed NVIDIA driver, not this project. Export registration on
Linux does not claim that a hardware decoder is available. The same opt-in and fallback rules apply.

## Addendum (2026-10-09): NVDEC hardware decoding on Linux

NVIDIA's proprietary driver has no VA-API of its own (only through the separate
`libva-nvidia-driver`), so Linux gets a second decoder backend, `nvdec/`, registered in front of
VA-API's. The rules above hold: `libnvcuvid.so.1` and `libcuda.so.1` are loaded at run time,
`nvdec/ffi.rs` is transcribed from NVIDIA's MIT-licensed headers and checked by
`nvdec/abi_tests.rs`. The decoder calls are isolated in `nvdec::cuvid`, and the CUDA context is
the one `nvenc::device` already retains for encoding. Unlike VA-API, NVDEC parses the stream
itself; its callbacks run inside our parse call and never unwind into C (they record the first
error and return 0, and the decoder then fails over to software like any other backend).

## Addendum (2026-10-24): VA-API surface export as DMABUF (Linux)

The first half of zero-copy playback on Linux adds no `unsafe` module: `vaapi::va` gained
`Display::export_surface` (`vaExportSurfaceHandle`, DRM PRIME 2). The declarations are transcribed
from libva's MIT-licensed `va.h` / `va_drmcommon.h` and checked in `vaapi/abi_tests.rs`, as before.
The driver hands over file descriptors; every one is owned (`OwnedFd`) before anything else is
checked, so an error closes them all and none leaks. The driver's counts are clamped to the arrays
and every plane's object index is checked. The public result (`SurfaceDmabuf`) is plain data and
owned descriptors, no raw pointers. Nothing imports it yet, so the readback stays the only path and
the fallback guarantee is unchanged.
## Addendum (2026-11-17): AMD AMF hardware encoding on Windows

H.264 and H.265 (Main, Main 10) encoding on AMD GPUs through AMF (`amf/`, #880; AV1 export is
deferred to a follow-up PR). The rules
above hold:

- **Two allowance scopes**, both private modules: `amf::ffi` (the declarations and the run-time
  loading of `amfrt64.dll` from System32; no SDK is linked or bundled) and `amf::session` (the
  encoder session: properties, host surfaces, output buffers). `amf::export`, the export factory,
  is safe code. The public API is `amf::export::factory`, the availability probes and the safe
  `Session` / `Config` / `Packet` types; no AMF type or raw pointer is public.
- **The declarations are transcribed from AMD's MIT-licensed AMF SDK headers** (the notice is kept in
  `ffi.rs`, the version is named there and in `ATTRIBUTION.md`), and `amf/abi_tests.rs` checks their
  sizes, alignments, offsets and constants against a C compiler's view of those headers, as for NVENC.
- **Driver results are checked before they are used:** plane pointers, pitches and row counts
  before the host surface is written, buffer pointers before they become slices, and the size
  (nonzero, even, within `amf_int32`) before a session opens. Every AMF object has one owner that
  releases it on every path.
- **No callbacks:** AMF is driven synchronously (`SubmitInput` / `QueryOutput`), and registers no
  Rust code.
- **The same factory rules as NVENC:** an export AMF would encode differently from what was asked
  (CRF, all-intra H.264, two-pass, non-square pixels, interlacing, a colour other than BT.709 SDR or
  BT.2020 PQ / HLG) is declined before a session opens, and on a machine with both, H.264 and
  H.265 go to NVENC.

## Addendum (2026-11-19): Intel Quick Sync Video encoding on Windows

Intel Quick Sync Video (QSV) hardware encoding for H.264, H.265 (HEVC Main / Main 10), and AV1
(Main / Main 10) is implemented in `qsv/` under the same containment rules:

- **Unsafe allowances:** Only the two private sub-modules [`qsv::device`](../../crates/platform/src/qsv/device.rs)
  and [`qsv::session`](../../crates/platform/src/qsv/session.rs) carry `#![allow(unsafe_code)]`. They
  encapsulate DXGI Intel adapter discovery (`vendor_id == 0x8086`), Direct3D 11 device creation
  with `IMFDXGIDeviceManager`, and Media Foundation hardware encoder transforms (`IMFTransform`,
  `ICodecAPI`, and `IMFMediaEventGenerator`). [`qsv::export`](../../crates/platform/src/qsv/export.rs)
  and [`qsv`](../../crates/platform/src/qsv/mod.rs) remain safe code with `unsafe_code = "deny"`.
- **No callbacks into Rust:** Asynchronous hardware MFTs are unlocked via `MF_TRANSFORM_ASYNC_UNLOCK`
  and driven synchronously through `IMFMediaEventGenerator::GetEvent` / `ProcessInput` /
  `ProcessOutput`. No Rust function pointers or callbacks are registered with COM or the driver.
- **Public API:** `filmcraft_platform::qsv` exposes only safe Rust types (`Codec`, `Profile`,
  `IntelAdapterInfo`, `probe_adapter`, availability probes, and `export::factory`); COM interfaces
  and `GUID`s stay module-private (`pub(crate)`).
- **Platform compilation & opt-in:** On Windows `register()` checks for an Intel adapter and
  probes 640Ã—360 sessions on background probe threads. H.264 requires `HardwareEncoding::Auto`;
  unsupported configurations decline cleanly. Non-Windows builds compile without `windows` COM/MF
  dependencies (`probe_adapter` inspects Linux DRM sysfs, while `QsvSession` returns an error until a
  VA-API encode backend exists).

## Addendum (2026-12-07): VideoToolbox VP9 / AV1 decoding

`videotoolbox` also decodes VP9 and AV1 from `vpcC` / `av1C` sample entries. Two points of the
decision above need saying for these frame codecs:

- **The session is made from the first sample when the entry may be provisional.** A WebM may
  omit `CodecPrivate`, leaving Profile 0 / 8-bit / BT.709 defaults in the sample entry for a
  Profile 2 / 10-bit / BT.2020 stream. For VP9 the session is therefore created on the first
  sample, whose key frame header is authoritative (profile, size, bit depth, chroma format, colour
  and full range), and the `vpcC` handed to CoreMedia is the container's record with that picture
  format and range filled in. NAL and AV1 streams keep the eager session from `avcC` / `hvcC` / `av1C`.
- **Shown pictures of both codecs come out in presentation order**, so the reorder buffer adds no
  depth of its own beyond VideoToolbox's: it only holds a picture back while an earlier access
  unit is still in flight. H.264 / HEVC keep the reorder depth their SPS declares.

## Addendum (2026-12-14): formats that leave rounding to the decoder

The fallback guarantee was written for H.264 and HEVC. Their specifications define the decoded
picture exactly, so a hardware decoder that differs from ours is wrong. VP8, VP9 and AV1 are
defined the same way. Other formats qualify a decoder's inverse transform by its accuracy and leave
the rounding to the implementation: ProRes (SMPTE RDD 36, Annex A), and JPEG and Motion JPEG. Two
correct decoders for such a format can differ in the last bits of a sample, so a hardware decoder
for one need not be bit-exact with ours.

Maintainer decision on [#6046](https://github.com/storytold/filmcraft/pull/6046): such a decoder may
be registered, under these rules.

- **Exact formats stay exact.** For H.264, HEVC, VP8, VP9 and AV1, a hardware picture that differs
  from the software decoder's is a defect, and the parity tests stay bit-exact. The exceptions the
  addenda above already name (VA-API concealment after a seek) are unchanged.
- **A stated tolerance.** A hardware decoder for a format that leaves rounding to the decoder says
  so in its own addendum and gives the largest difference per sample it allows, at the decoded bit
  depth. Its parity test enforces the same figure wherever the hardware exists.
- **Only the samples.** Size, chroma format, bit depth, colour, pixel aspect, pts and presentation
  order match the software decoder exactly, as before. The tolerance is for transform rounding. It
  does not cover a decoder's own chroma resampling, range conversion or post-processing.
- **A decoder admitted with a tolerance stays out of an export unless that export asks.** This
  changes nothing for H.264, HEVC or any other exact format. Exports from the built-in encoder are
  byte-identical across machines (the 2026-10-06 addendum), which is why hardware encoding and GPU
  rendering are each opt-in per export. A decoder with a tolerance follows the same rule: an export
  decodes such a format with the software decoder. Proxies and render previews are written through
  `filmcraft_export::export` with settings of their own, so the same holds for them. An export
  can ask only through a per-export setting that is Off by default, and until that setting exists
  no export uses such a decoder. Nothing on `main` lets an export choose its decoders apart from
  playback yet, so that routing lands first, with the test below, and no such decoder is
  registered before it.
- **The export rule is tested by its routing, on every platform.** Equal bytes with Hardware
  decoding Auto and Off prove nothing on a machine where Auto never picks hardware. The routing
  test therefore uses a controlled pair of decoders and needs no GPU: a stand-in registered as a
  hardware decoder with a tolerance, whose samples differ from the software decoder's by a known
  amount inside it. It shows that the stand-in is available and is the decoder playback gets, and
  that a default export, a proxy and a render preview of that source carry the software decoder's
  samples, also when the source was already open and playing through the stand-in. The PR that
  adds the per-export setting adds the last case: an export that opted in carries the stand-in's
  samples.
- **The tolerance is still tested on real hardware.** The routing test does not replace the
  decoder's parity test, which decodes with the OS decoder and enforces the codec's figure wherever
  the hardware exists.
- **Off still means ours.** With Settings â–¸ Playback â–¸ Hardware decoding Off, every new decoder is
  the software decoder, as before. A decoder that already exists keeps running, so a source that is
  open picks the change up when it is reopened (`filmcraft_codecs::hw::set_hardware_decoding`).

The rest of the guarantee is unchanged: what the hardware path does not take is declined up front,
and a decoder that fails mid-stream becomes the software decoder. No decoder on `main` uses a
tolerance yet.

## Addendum (2026-12-19) — Vulkan memory for linked media on 64-bit Linux

[`gpu_budget::linux`](../../crates/platform/src/gpu_budget/linux.rs) reads the
current physical device's `VK_EXT_memory_budget` properties for linked media
admission. The HAL guard keeps the adapter alive during the read. The query
creates no device, exports no handles and retains no raw pointers. It requires
Vulkan 1.1 and a single identifiable device-local heap. Unsupported or ambiguous
devices keep the existing unmeasured allowance. A measured zero blocks admission.
The reservation and fallback policies remain in safe Rust.
