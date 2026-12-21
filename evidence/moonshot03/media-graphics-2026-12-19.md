# Media/graphics leaf crates — 2026-12-19

Lane: `crates/ae-audio/**`, `crates/ae-codec/**`, `crates/ae-pdf/**`,
`crates/ae-webgpu/**`, `crates/ae-webnn/**`, `crates/ae-webrtc/**`, and
`evidence/moonshot03/`.

Base commit: `37cdbae58` (`main`). The working tree already contained other
lanes' uncommitted changes outside this lane's scope; none were edited. No
commits were made.

## Verification

- Tests (isolated target dir to avoid the shared build lock held by other
  lanes): `CARGO_TARGET_DIR=/Volumes/1TB/aux-engine/target-media-graphics cargo test -p ae-audio -p ae-pdf -p ae-codec -p ae-webnn -p ae-webgpu -p ae-webrtc`
  — **100 passed, 0 failed, 0 ignored** (doc tests: 0).
- Formatting: `cargo fmt -p ae-audio -p ae-pdf -p ae-codec -p ae-webnn -p ae-webgpu -p ae-webrtc -- --check`
  — clean.
- Clippy: `CARGO_TARGET_DIR=/Volumes/1TB/aux-engine/target-media-graphics cargo clippy -p ae-audio -p ae-pdf -p ae-codec -p ae-webnn -p ae-webgpu -p ae-webrtc --all-targets -- -D warnings`
  — clean.

### Crate test totals (before → after)

| Crate | Before | After | Delta |
| --- | ---: | ---: | ---: |
| `ae-audio` | 2 | 20 | +18 |
| `ae-codec` | 25 unit + 10 integration = 35 | 34 unit + 13 integration = 47 | +12 |
| `ae-pdf` | 3 | 12 | +9 |
| `ae-webgpu` | 2 | 8 | +6 |
| `ae-webnn` | 2 | 6 | +4 |
| `ae-webrtc` | 2 | 7 | +5 |
| **Total** | **46** | **100** | **+54** |

## WPT and conformance measurement

**No WPT harness exists in this tree for `/webaudio`, `/webgpu`, `/webnn`,
`/webcodecs`, `/webrtc`, `/html/canvas/element`, `/html/canvas/offscreen`, or
image/video decoding.** The `ae-testing` bins are `wpt_dom_runner`,
`wpt_reftest_runner`, `wpt_idlharness_runner`, `wpt_wasm_runner`
(plus Test262/html5lib/`wast`/oracle/perf runners); none dispatch media or
graphics API tests. `ae-shell-headless/tests` has 16 engine-level canvas/image
test functions (`canvas_fill.rs` 6, `canvas_background.rs` 8,
`image_formats.rs` 2), not a WPT adapter. The pinned corpus contains
`webaudio` (439 files), `webrtc` (273), `webgpu` (4), `webnn` (211),
`webcodecs` (172), `html/canvas/element` (2,359), `html/canvas/offscreen`
(2,586), but no runner in scope exercises them. Therefore there are **no WPT
pass/total rows to report**; the crate totals above are the measured result.

No hardware video overlay, Vest proof, or 24 h decoder fuzzing was run or
added in these leaf crates; those gates remain unmeasured/open.

## Inventory vs SPEC §16 and top-gap implementation

### `ae-audio` — Web Audio offline rendering

Before: only a flat interleaved `AudioGraph` gain-and-sum mixer.

After: SPEC §16 in-process offline Web Audio graph (still no device open):
- `AudioParam` automation timeline (`param.rs`): `setValueAtTime`,
  `linearRampToValueAtTime`, `exponentialRampToValueAtTime` (same-sign
  validation), `setTargetAtTime`, `setValueCurveAtTime`,
  `cancelScheduledValues`, a-rate and k-rate block sampling, nominal range
  clamping, overlap/time/value errors (W3C Web Audio API §1.6).
- `OfflineAudioContext` (`offline.rs`): `AudioBuffer` (non-interleaved,
  bounds-checked), buffer-source resampling/playback rate/loop/offset/stop,
  `OscillatorNode` (sine/square/sawtooth/triangle), `ConstantSourceNode`,
  `GainNode`, `DelayNode` (fractional delay ring), `StereoPannerNode`
  (equal-power mono, stereo law), connections with cycle rejection, 128-frame
  render quanta, mono↔stereo up/down-mixing per §1.4.3, `MAX_NODES`/sample
  caps.
- Missing/unsupported: real-time output and CoreAudio/WASAPI/PipeWire/ALSA,
  `AudioWorklet`/process callbacks, `BiquadFilter`/`Convolver`/compressor/
  analyser/waveshaper/Panner3D, `AudioParam.cancelAndHoldAtTime`, multi-channel
  speaker layouts above stereo (discrete fallback only), MediaStream sources,
  embedder PCM tap (`ae-embed`), Media Session.

### `ae-codec` — images and bounded compression

Before: PNG (non-interlaced 8-bit + 1/2/4-bit indexed), JPEG (baseline/
progressive 8-bit gray/YCbCr/RGB, Exif orientation, CMYK rejected), GIF first
frame, WebP stills/first animation frame, zlib/gzip/raw deflate/Brotli, ICC
profile extraction for PNG/JPEG.

After:
- PNG: 16-bit grayscale/RGB/gray-alpha/RGBA with `tRNS` 16-bit keying,
  Adam7 interlacing for non-indexed 16/8-bit and packed indexed rows, packed
  indexed 1/2/4/8-bit unpack per pass; 16→8 sample scaling.
- JPEG: CMYK 4-component frames converted to RGB (`(1-C)(1-K)` per channel);
  existing baseline/progressive/gray/YCbCr/RGB/Exif/ICC retained.
- WebP: RIFF chunk walker, `ICCP` profile extraction, `EXIF` orientation 1–8
  applied to pixels; still/first animation frame retained.
- Added BMP decoder (`bmp.rs`): BITMAPCOREHEADER and BITMAPINFOHEADER+
  (V3 masks), `BI_RGB` 1/4/8/24/32-bit, `BI_BITFIELDS` 32-bit, palette,
  top-down/bottom-up.
- Added ICO/CUR decoder (`ico.rs`): ICONDIR/entries, largest-entry selection,
  embedded PNG or DIB, 32-bit alpha, 1-bit AND mask transparency.
- Added fixtures: `cmyk.jpg`, `oriented.webp`, `tagged.webp`, `solid.bmp`,
  `solid.ico`.
- Missing/unsupported: APNG animation, animated WebP frame compositing/timing,
  JPEG 12-bit/arithmetic/lossless, CMYK ICC conversion, GIF later frames,
  BMP RLE/16-bit, ICO 16-bit DIB, AVIF/JXL/Ultra HDR gain maps, color-profile
  application for WebP, LUT ICC profiles, streaming decode.

### `ae-pdf` — parser, display lists, vector rasterizer

Before: classic xref only, single FlateDecode filter, literal/hex strings,
text showing operators (`Tj/TJ/'/"`), no predictors/xref streams/object
streams, no rendering.

After:
- Parser (`document.rs`): classic xref + trailer `/Prev` chains, cross-reference
  streams (`/Type /XRef`, `/W`, `/Index`, PNG/TIFF predictors), object streams
  (`ObjStm`), filter chains (`FlateDecode`, `ASCIIHexDecode`, `ASCII85Decode`,
  `RunLengthDecode`), PNG predictors 10–15 and TIFF predictor 2, real-number
  values, inherited page-tree `/MediaBox`/`/CropBox`/`/Rotate`/`/Resources`,
  multi-stream `/Contents`, bounds on xref chain/object/page counts.
- Display list + software rasterizer (`render.rs`): `page_count`,
  `page_display_list`, `render_page`; operator interpreter for `q/Q/cm`,
  `w`, `g/G/rg/RG/k/K`, `m/l/c/v/y/re/h`, `f/F/f*/S/s/B/B*/b/b*/n`, `Do`
  Form XObjects (with `/Matrix` and resources, recursion bound), text state
  (`BT/ET/Tf/Td/TD/Tm/T*/TL/Tc/Tw/Tz/Tj/TJ/'/"`) producing positioned
  `TextRun`s with approximate advances. Rasterizes filled paths with nonzero
  and even-odd rules and stroked polylines, honoring CropBox/MediaBox and
  `/Rotate` 0/90/180/270, with pixel/edge caps.
- Missing/unsupported: ToUnicode CMaps and font widths/glyph outlines, actual
  text rasterization, image XObjects/inline images (skipped/unsupported),
  shadings/patterns, ExtGState transparency/blend modes, real clipping paths
  (counted, not rasterized), annotations/forms/accessibility tree, PDF
  encryption/linearization, indirect xref-stream `/Length`, LZW/CCITT/DCT
  stream filters, vector PDF emitter/print from `ae-layout`.

### `ae-webgpu` — WebGPU limits/validation/state

Before: WGSL `cs_main` validation through `ae-shader` + optional Metal
increment dispatch via `ae-gpu`.

After: spec-cited pure-Rust WebGPU device surface:
- `Limits::DEFAULT` (§3.6.2 default table), limit validation, adapter
  capability checks, `with_defaults`, `Features` bitset + subset check,
  `Adapter::request_device`, `DeviceState` with lost status.
- Error scope stack (`push_error_scope`/`pop_error_scope`/`report_error`,
  topmost matching filter, uncaptured list) per §3.4.
- Buffer descriptor usage/size validation, queue write alignment/bounds,
  `copyBufferToBuffer` alignment/bounds/same-buffer overlap, compute dispatch
  workgroup/invocation/dimension limits, texture extent per 1D/2D/3D.
- WGSL entry validation now enforces `@workgroup_size` against WebGPU
  `maxComputeWorkgroupSizeX/Y/Z` and `maxComputeInvocationsPerWorkgroup`
  (default 256/256/64/256), catching shaders `ae-shader`'s wider bounds accept.
- Missing/unsupported: full W3C WebGPU object model, render pipelines/passes,
  buffer/texture/queue/command-encoder objects, bind group layouts, shader
  f16/subgroups, presentation, zero-copy external video textures and hardware
  video overlay; only the existing Metal compute dispatch is backed by a GPU.

### `ae-webnn` — CPU WebNN subset

Before: rank-1 `add`/`relu` only.

After: shape-aware rank ≤ 8 `f32` tensors with element count cap; general
execution graph with:
- element-wise binary `add/sub/mul/div/maximum/minimum/pow` with bidirectional
  broadcasting and incompatible-shape rejection;
- element-wise unary `abs/ceil/floor/neg/relu/sigmoid/tanh/softplus/softsign/
  hard_swish/clamp/softmax` (softmax numerically stable on last axis);
- `matmul` (rank-2), `reshape`, `transpose` with permutation validation;
- infinite/NaN rejection, node limit 32, element limit 4096.
- Missing/unsupported: quantization and int32/uint32/float16 tensors,
  conv2d/convTranspose/pooling/normalization/reduction/gather/scatter/argmax,
  batched matmul, dynamic shapes, CoreML/BNNS/MPS/DirectML/Vulkan/ONNX
  backends and GPU execution.

### `ae-webrtc` — in-process signaling/data state machine

Before: single deterministic offer/answer, one candidate, one loopback message.

After:
- `SignalingState` (Stable/HaveLocalOffer/HaveRemoteOffer/HaveLocalPranswer/
  HaveRemotePranswer/Closed), `IceGatheringState`, `ConnectionState`; rollback
  of pending local offers; `close()`; ICE gathering completion; renegotiation
  on a connected pair with session-version increments while keeping transport.
- Remote candidate queue before descriptions, multiple candidates, candidate
  foundation token validation, RFC 8839 `sdp_attribute`.
- SDP validation extended: `v=0`, `o=` fields/version, `s=`, `t=`, single
  `a=group:BUNDLE 0`, single `m=application` with valid port and
  `UDP/DTLS/SCTP webrtc-datachannel`, `c=`, `a=mid:0`, `a=sctp-port`,
  `a=setup` (`actpass` offer / `active` answer), unique ICE ufrag/pwd tokens,
  CRLF framing, rejection of malformed/duplicate lines.
- Still in-process only: no DTLS handshake/records, SRTP/SRTCP, SCTP/DCEP data
  channel state/backpressure, STUN/TURN/ICE connectivity checks, sockets,
  media tracks/codecs, simulcast/SVC, GCC/BBR congestion control, Encoded
  Transform, stats; `libwebrtc` differential harness absent.

## Files touched

- `crates/ae-audio/src/{lib,param,offline}.rs`
- `crates/ae-codec/src/{lib,image,png,jpeg,webp,bmp,ico,icc}.rs`,
  `crates/ae-codec/tests/decode_image.rs`,
  `crates/ae-codec/tests/fixtures/{cmyk.jpg,oriented.webp,tagged.webp,solid.bmp,solid.ico}`
- `crates/ae-pdf/src/{lib,document,render}.rs`
- `crates/ae-webgpu/src/lib.rs`
- `crates/ae-webnn/src/lib.rs`
- `crates/ae-webrtc/src/lib.rs`
- `evidence/moonshot03/media-graphics-2026-12-19.md`
