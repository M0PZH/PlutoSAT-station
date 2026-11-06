# MP2 synthesis core

`mp2-core.js` is adapted from `src/mp2.js` in
[JSMpeg](https://github.com/phoboslab/jsmpeg), commit
`924acfbd96fdf15e6748d1368a36d79d8f4cecf6` (MIT, copyright 2017 Dominic
Szablewski), itself based on kjmp2 by Martin J. Fiedler. The complete upstream
license is in `JSMPEG-LICENSE.txt`; the web build also ships it at
`/licenses/jsmpeg-MIT.txt` via `web/public`.

Local modifications:

- Export the synthesis core as an ES module, without the JSMpeg player,
  networking, bit buffer or output components; use `TypedArray.fill`.
- Enable the existing MPEG-2 Layer II low-sampling-rate branch and tables.
- Reject invalid/free-format bitrate indices and use the bounded whole-frame
  reader in `../mp2.js` rather than reading beyond an input frame.
- Use floating-point requantisation with the quantizer's actual level count,
  rather than the upstream integer approximation based on levels + 1. Keep
  the window accumulator in floating point. Normalise PCM using -2^30 to
  match FFmpeg's decoded polarity and level. Regression tests compare each
  PCM sample with FFmpeg, without gain fitting or time realignment.

The decoder handles MPEG-1/2 Layer II (16, 22.05, 24, 32, 44.1 and 48 kHz,
mono/stereo). Layer I, Layer III, MPEG-2.5, and free-format frames are not
software decoded. The existing frame parser bounds messages; the decoder
skips optional CRC fields but does not verify their checksum. Synthesis
state resets on a new timeline, explicit reset, format change or bad frame.
No runtime download, npm dependency or WebAssembly toolchain is required.
