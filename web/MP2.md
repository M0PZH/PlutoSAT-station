# MPEG Layer II playback

The browser player prefers WebCodecs for MPEG audio. When the native decoder
reports that MPEG-1/2 Layer II is unsupported, the bundled software decoder
produces PCM for the existing AudioStreamPlayer. It preserves each frame's
PTS, sample rate and channel count, so the same audio clock, jitter buffer,
volume, mute and A/V sync apply. Playback statistics expose
`audio.decoder` (`webcodecs` or `software`), and `probeSupport()` exposes the
per-codec `audioBackends` map.

The fallback also works when the browser has no AudioDecoder API, provided
AudioWorklet is available. Sound still needs HTTPS or localhost and a user
gesture to start the AudioContext. The decoder is bundled in the site;
there is no runtime CDN download, server transcode, new npm dependency or
additional build toolchain.

Supported software formats are MPEG-1/2 Layer II, mono/stereo, at 16, 22.05,
24, 32, 44.1 and 48 kHz. Layer I, Layer III (MP3), MPEG-2.5 and free-format
frames keep their existing native-only support. The optional CRC is skipped
rather than verified. Invalid/truncated frames are discarded and reset
synthesis state; the timestamp-aware output buffer covers gaps normally.
Format changes and timeline resets discard prior synthesis state and stale
native decoder callbacks.

The synthesis core is adapted from MIT-licensed JSMpeg; exact provenance,
modifications and licensing are in `src/media/vendor/README.md`. The build
ships the full notice at `/licenses/jsmpeg-MIT.txt`.

`test/unit/mp2.test.js` uses ffmpeg to create test frames and a reference PCM
stream for all supported rates and channel counts. Comparisons use the
original sample positions and gain (no alignment/gain fitting), requiring
at least 65 dB PCM SNR. It also covers bad frames, reset, format changes,
native preference, asynchronous native rejection and stale callbacks.

The browser regression takes an AV1+MP2 transport stream with the `AV01`
registration descriptor: `npm run make-test-ts` writes it as
`test-ts/av1_mp2.ts` (`tools/make-test-ts.mjs`):

```sh
node test/e2e/mp2.mjs /path/to/plutosatd /path/to/av1_mp2.ts
```

It runs three independent browser contexts: native MP2; native support
probing forced to return unsupported; and AudioDecoder removed. It checks
actual audio/video playback, nonzero output level, PCM timestamps and no
buffer underruns/drops over five seconds. The native case expects the test
Chromium build to support MP2, as the build on the development host does.
