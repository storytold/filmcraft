# Hardware codec roadmap

Local (untracked) progress tracker. Items are cross-platform hardware
decode/encode support for FilmCraft.

## Decode

- [x] 1.1: AMF AV1 fallback (PR #5511)
- [x] 1.2: Intel QSV sync & finalize (PR #1128)
- [x] 1.3: Pure-Rust software AV1 (PR #1182)
- [x] 2.1: Linux NVDEC AV1/VP9 (PR #5512)
- [x] 2.2: Linux VA-API AV1/VP9 decode (PR #5513)
- [x] 2.3: Windows MF/D3D11VA H.264, HEVC 8/10-bit, AV1 8/10-bit,
         VP9 8/10-bit decode with HDR metadata passthrough (Rec.2100
         PQ/HLG); PR #5514
- [x] 2.4: macOS VideoToolbox AV1/VP9 decode — PR #5516,
          branch `feat/videotoolbox-decode-av1-vp9`.
          VP9 via `CMVideoFormatDescriptionCreate` + `kCMVideoCodecType_VP9`;
          AV1 via `CMVideoFormatDescriptionCreateFromAV1CodecConfigurationBox`
          resolved at run time through `dlsym` (macOS 12.3+; declined on
          macOS 11/12 to avoid dyld failures). `VTIsHardwareDecodeSupported`
          probed for `av01`/`vp09` with graceful software fallback.
          4:2:0 only, 8/10-bit, NV12/P010.

## Encode

- [ ] 3.1: ...
