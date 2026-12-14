# Astra + SAM 3.1

Rust Responses API orchestration, native client-executed video_read and SAM 3.1. No Python runtime dependency. FFmpeg/FFprobe decode media; Rust implements timestamp sampling, image transforms, audio alignment and hosted differential tests. Production video reads now return lossless RGB PNG via the hosted-calibrated FFmpeg bicubic path. libjpeg remains only for the original Python-reference profile. SAM uses Meta's Node.js parser.

## Build and use

Install Rust stable, Cargo, a C compiler, libjpeg-dev, pkg-config, libssl-dev, FFmpeg/FFprobe (reference: 7.1.5), and Node.js. Debian 13 is the CI reference platform.

    npm install openai @meta-sam/parser
    cargo test --all-targets -- --nocapture
    cargo build --release

Set OPENAI_API_KEY in your environment; set MODEL_API_KEY only if using SAM. Do not commit credentials.

    SAM_ENABLED=0 cargo run --release -- video.mp4 'Describe the ball trajectory.'
    SAM_ENABLED=1 cargo run --release -- video.mp4 'Describe the ball trajectory.'

## Media profiles

`Video::open`, the agent loop, `--media-read`, and `--hosted` default to the hosted-calibrated profile. Direct native-format-to-RGB bicubic scaling is used for uncropped square-pixel video. Display-coordinate crops use RGB first, with SAR correction and rotation before cropping. The production frame sampler now uses an exact rational requested-time grid and selects the latest eligible source frame at or before each grid point, clamping the initial sample to the first available frame if needed. Grid timestamps and source presentation timestamps are distinct. The PCM timeline logic is unchanged.

`Video::open_reference`, `--media-read-reference`, and `--reference-trace` retain the older JPEG quality 80 / Pillow-style Lanczos pipeline for the frozen Python-reference tests. Do not confuse that regression oracle with the hosted API.

## Differential validation

The repository includes all 24 frozen Python-reference cases as SHA-256 hashes of the exact JPEG and WAV bytes, together with expected source timestamps, metadata and diagnostic strings. The original archive contained full binary fixtures and base64 payloads. This Git import instead regenerates synthetic media deterministically with tests/generate-fixtures.mjs. All 24 recreated cases were cross-checked against the old Python backend locally before committing. The expected hashes originate from the old frozen oracle, not Rust. Byte-identical encodings imply identical decoded pixels and PCM. Hash checks are intentionally strict; dependency-version differences may fail them. No Python is required to run the suite.

The suite validates CFR/VFR, exact source frame selection, high FPS, display SAR/rotation, crop/resize, context compression independence, delayed/gapped audio, combined AV, absent audio, invalid crop, media budget, and H.264/AAC. It also tests comparator failures, missing payloads, raw PCM/WAV normalization, and the compiled CLI.

    cargo test --all-targets -- --nocapture
    node tests/generate-fixtures.mjs .

The separate `tests/hosted_calibration.json` freezes 29 decoded RGB outputs from an independent FFmpeg replay of the actual hosted trace (run 49217382318, attempt 2). 24 were exact hosted matches; five crop-only frames were within 51.13 dB or better. Tests check all 29 calibrated hashes and 24 exact hosted hashes, plus the unchanged timing/audio/diagnostic behavior on all original 24 cases, lossless source RGB, and odd-coordinate cropping.

## Live hosted parity

    cargo run --release -- --hosted hosted_fixture.mp4 hosted_trace.json 'Inspect frames and audio at multiple intervals, resolutions, rates and spatial crops.' > hosted-report.json

Pass requires exact frame count/dimensions, source-tick timestamp tolerance, image PSNR >= 40 dB, exact audio sample count and zero PCM RMS error. Missing reference payloads are inconclusive. Exit codes: 0 pass, 1 fail, 2 inconclusive. The generated test video is synthetic. A captured trace can be replayed without a key by omitting the question. The workflow attempts live comparison only on a non-PR run when OPENAI_API_KEY is configured as a repository secret; absent credentials are explicitly reported as not run.

## Boundaries

The official client implementation is a reference, not a guarantee of hosted preprocessing parity. The Rust backend does not handle changing coded frame sizes or arbitrary display rotations. SAM 15,000-frame limit and cross-chunk tracking limitations remain. Only use trusted local media. The GitHub Actions logs and TEST_RESULTS.txt distinguish actual tests from unverified live checks. Do not claim hosted equivalence from local tests alone.

### Known audio boundary

The original live trace had two PCM16 samples that differed by one LSB between OpenAI's own full-length and interval reads (RMS 0.011547 on 15,000 samples). Our deterministic audio matched the full-length read. Zero RMS remains the strict hosted acceptance criterion; no per-interval correction or tolerance change was introduced. The calibrated spatial path is empirical and not a guarantee of universal hosted parity, especially for untested codecs, HDR, display transforms or other intervals.

### Temporal calibration (second live trace)

Run 49220199082 exposed six incorrect source-frame selections (5 FPS and 6 FPS requests against a 24 FPS fixture). Exhaustive RGB matching against all source frames identified the floor/hold rule and requested-grid timestamps. The new `tests/hosted_temporal.json` contains all 21 timestamp and decoded RGB references from this trace, including the six previously failing frames. Of the independent FFmpeg replay comparisons, 11 were exact and the lowest finite PSNR was 49.767818 dB. Timestamp tolerance remains one source tick. The original 29-frame spatial and 24-case Python-reference tests are retained. Four calibrated-profile timing cases now test the inferred grid rather than the published client-style timestamps. Duplicate suppression for oversampling and VFR gaps remains an explicit unverified policy; the inferred sampler is not a claim about all hosted codecs or seek behavior. Strict audio equality is unchanged.

### Immutable compressed calibration input

Run 49221364007 passed all sampler unit tests but failed two RGB hashes for source frame 42. Local independent FFmpeg replay of the original source still matches both immutable hashes. Regenerating a lossy H.264/AAC input is not a reliable cross-runner test contract. The original compressed fixture is now committed under `tests/assets/hosted_fixture.mp4` (SHA-256 `8f83bc33bce52c472492756d3722af04eb4a9e6982cd4bc66b9e9d720d9ddd52`); its compressed packet streams match the previous local calibration input exactly. The generator copies and verifies these bytes rather than encoding a new file, for both offline and hosted comparisons. CI checks the compressed stream hashes and independently decodes source frame 42 at both tested sizes to distinguish media/decoder drift from Rust sampler errors. All previous RGB, JPEG, WAV and timestamp expectations remain unchanged. The root cause of the previous runner's differing frame bytes is not conclusively established until the pinned-input CI replay finishes.


## Broad validation matrix

The green calibration run covers one input only. The separate [broad validation
workflow](.github/workflows/broad-validation.yml) exercises 16 codec/timing/audio
variants, with three frame reads (including non-integer and oversampling requests,
odd crops and resize) and two overlapping audio reads for soundtracks. A second
local read checks deterministic output. It logs exact actual hosted checks using
the existing Rust comparator, with unchanged 40 dB image, one-tick timing, exact
audio alignment/count/PCM thresholds. Each planned hosted request must actually
appear in the returned tool trace with the requested media to count as coverage.
Unsupported uploads, absent keys, and missing coverage are not passes. Generated
files, their SHA-256 hashes, stream metadata, and raw hosted traces are saved as
short-lived CI artifacts. A failure is evidence to investigate, not a reason to
adjust thresholds.

The SAM group generates two 36-frame red-ball sequences with independent pixel
masks and boxes, including one occlusion sequence. It uses the real Rust
segment_video implementation via --sam-track, evaluates COCO mask/box IoU,
coverage, ID switches, extras and occlusion false positives, and runs the
actual Astra tool loop with and without SAM on identical endpoint-localization
questions. It records answer error in pixels, model token usage, wall-clock
latency and successful tool calls. Synthetic acceptance gates are recall >= 90%,
mean mask IoU >= .75, zero ID switches, and endpoint error <= 12 pixels with
correct direction. This is a small smoke benchmark, not a general-purpose model
accuracy benchmark. MODEL_API_KEY is a separate Meta credential; without it,
SAM tests are marked blocked and the workflow cannot be reported as fully green.

Run with:
    cargo build --bin astra-sam
    node tests/broad-validation.mjs codecs target/debug/astra-sam
    node tests/broad-validation.mjs timing target/debug/astra-sam
    node tests/broad-validation.mjs audio target/debug/astra-sam
    node tests/broad-validation.mjs sam target/debug/astra-sam

No finite corpus establishes universal equivalence. These results characterize
the tested media and tool calls only. Additional natural-video corpora, longer
videos, HDR, interlaced, arbitrary rotations and resolution changes remain
separate coverage targets. The original frozen regression suite is unchanged.
