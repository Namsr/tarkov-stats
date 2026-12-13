# AXIS native OCR prototype

The opt-in backend feature `axis-ocr-onnx` builds the same Paddle recognition
path with a native CPU ONNX Runtime. It does not expose a route, fetch a runtime,
or change how screenshots are uploaded. An ordinary backend build does not
load an ONNX shared library or look at model files.

Build with `cargo build --locked --manifest-path rust/backend/Cargo.toml --features axis-ocr-onnx`.
The explicit operator command is
`tarkov-backend recognize-axis-ocr <absolute-shared-library-path> <trusted-assets-dir>`.
Provide the official native CPU library for the host, not a WASM bundle.
A same-version 1.30.0 CPU release was tested against the existing WebAssembly
1.30.0 implementation; the installed Debian 1.21 library is not a verified
substitute. The command consumes a JSON object with width, height and
base64-encoded RGBA pixels on stdin; the pinned assets are kept in
`assets/axis-ocr`. The assets and the runtime are never selected by a visitor.

To exercise the parity fixture, set
`RUST_AXIS_TEST_ONNX_LIBRARY` to an absolute path for the verified library,
`RUST_BACKEND_BIN` to the feature-enabled binary,
and run `node --experimental-strip-types --test tests/axis-ocr-onnx-native.test.mjs`.
Without the explicit library setting the external-engine test is skipped.
Results compare exact text/values and tolerate small CPU-vs-WASM confidence
differences. Before cutover run real screenshot replay and verify cold/warm
resource use, model receipts, encoded-image normalization and the writable
moderation/receipt paths; the CLI only accepts decoded buffers.

The separate `axis-ocr-vips` feature exposes
`tarkov-backend normalize-axis-photo <absolute-libvips-8.18.7-path>`. It
accepts one canonical base64-encoded PNG, JPEG or WebP on stdin and returns
PNG bytes, dimensions and the SHA-256 revision. Use a matching libvips
8.18.7 library with the same codecs as the current implementation; version
equality alone does not establish parity across independently packaged
codec builds. Tests require `RUST_AXIS_TEST_VIPS_LIBRARY` and compare
PNG bytes before switching any mixed-ingest workflow. The feature makes
no library downloads and leaves the default backend untouched.


With both features, `tarkov-backend recognize-axis-upload <absolute-libvips>
<absolute-ONNX-library> <trusted-assets-dir>` accepts the same encoded photo on
stdin and returns the normalized photo and complete recognition result.
It does not save the photo or change match statistics. This path was replayed
with PNG, JPEG and WebP; photo revisions, decoded pixels and recognized text
and counts matched, while CPU-vs-WASM confidence differences of up to
0.000207 were seen on one counter. Real screenshot replay remains required
before wiring writes or routing this as a replacement.

The browser submission handler `POST /api/axis-league/match-submission` is
mounted only in a build with both native features and explicit
`RUST_AXIS_SUBMISSION_API_ENABLED=true`. Set `AXIS_NATIVE_VIPS_LIBRARY`,
`AXIS_NATIVE_ONNX_LIBRARY` and `AXIS_NATIVE_OCR_ASSETS` to the verified local
library/asset locations. The public route is not switched by this feature.
When the native handler is selected, missing libraries or model failures
return a service-unavailable response instead of invoking Node.
The endpoint limits concurrent input and uses one cached native OCR model.
Before switching Caddy, replay real screenshots and verify the configured
origin, runtime codec versions and the target memory/latency limits.

The photo-only operation `tarkov-backend capture-axis-upload <prepared-db>
(--dry-run|--apply) <now-ms> <absolute-libvips-path>` runs with `axis-ocr-vips`
alone. It detects a scoreboard on a non-enlarged 1600×1000 preview but stores
the full normalized PNG. It reads a JSON packet with matchNumber, a trusted
local actor and photoData, and rejects actor/roster changes before saving.
It deliberately does not run ONNX, credit stats, or change existing forecasts.

The existing Discord bot can retain its current protocol and configuration.
The native server handler mounts only with both OCR features and the separate
explicit `RUST_AXIS_DISCORD_SUBMISSION_API_ENABLED=true`. It shares the browser
handler's single OCR engine and uses a separate capture admission limit.
The existing `AXIS_DISCORD_SECRET`, `AXIS_DISCORD_GUILD_ID` and
`AXIS_DISCORD_CHANNEL_IDS` settings still define the allowed intake scope.
Never place the bearer value into repository files or example logs.
Shared proxy and bot code are not changed by this option.

The separate `RUST_AXIS_MATCH_STATS_API_ENABLED=true` flag mounts
`POST /api/admin/axis-league/match-stats` on a build with both native OCR
features. This handler requires a league moderator; OCR evidence is retained
when requested and does not override the manual match statistics. Replacing
a photo checks the current photo revision and the roster again in the same
SQLite transaction that saves the reviewed photo, statistics and audit.
