# PlutoSAT for iPhone and iPad

A native SwiftUI client for plutosatd protocol 1.6. The web UI informed the radio workflow; the app uses SwiftUI, AVFoundation, VideoToolbox, CoreAudio and ReplayKit, with no embedded web UI or JavaScript runtime.

## Run

1. Install Xcode 15 or newer and Rust (`rustup`). Add the native targets once:

   ```sh
   rustup target add aarch64-apple-ios aarch64-apple-ios-sim
   # Intel Macs also need: rustup target add x86_64-apple-ios
   ```

2. Open `ios/PlutoSAT.xcodeproj`, select the **PlutoSAT** scheme and an iPhone/iPad destination, and run. For a physical device, select your development team under Signing & Capabilities. The build compiles the existing, dependency-free Rust FT8 crate directly into a static library; no Cargo workspace dependencies or third-party Swift packages are fetched.
3. In **Station**, enter the board URL, for example `http://plutosat.local:8080`. Receive access follows the daemon's authentication configuration; enter the admin password for transmit and station settings. Tokens are scoped to the station URL and stored in Keychain. Passwords are not saved.

The checked-in Xcode project is ready to open. After adding source files or changing target settings, regenerate it with `cd ios && xcodegen generate` using `project.yml`.

## Native features

| Tab | Features |
| --- | --- |
| Receive | Both hardware-dependent RX slots; start/stop; tuning; all RX settings including scan, watchdog and LDPC controls; spectrum and waterfall with tap tuning, pinch zoom and level controls; I/Q constellation; synchronized picture/sound, mute/volume; full receiver counters, PLS and shared-decoder diagnostics. |
| Narrowband | Per-connection USB/LSB/CW receiver; downlink VFO; 100 Hz steps; passband/AGC/manual gain/CW pitch; overview and zoom waterfalls; sample-counter-based audio buffering; calibrated signal meter; named listeners; FT8/FT4 decoding on device or station; CQ/callsign filters. |
| Transmit | Camera, test bars or ReplayKit app capture; microphone, test tone or silence; hardware H.264/HEVC; AAC or Opus; channel-plan defaults and resolution/fps/key interval/rate overrides; plan table; RF configuration; sent/downlink monitoring; full TX telemetry. |
| Video call | Simultaneous phone camera/microphone TX and independent RX video/audio, local picture-in-picture, camera switching, RX slot selection and configuration, optional tuning to the own downlink. |
| Station | URL/authentication, radio/LNB settings, spectrum settings, narrowband overview settings, background FT8/FT4 settings, both UDP transport-stream outputs, diagnostics, events, callsign and dark/light/system appearance. |

### Video call

Connect as admin, open **Video call**, and configure the RX slot for the station you want to see. Start RX. Preview the camera, choose source/encoding options if needed, and configure the TX RF settings. **Arm transmitter** opens the station's idle transmitter and presents its nonce-backed confirmation summary. Review and check the settings, then select **Go on air**. The selected RX stream continues independently. For a loopback test, **Tune RX to TX** supports automatic, satellite, digital loopback and cable RF paths.

Toggle PTT or enable **Hold to talk**. Release returns to armed; **TX OFF** closes the controller and also requests the REST emergency stop. The global armed/on-air indicator is visible across tabs. Controller heartbeats run every 750 ms. Leaving the TX/call workspace, losing foreground activity or receiving a capture/audio interruption stops this app's transmission. Another administrator's transmission is not stopped merely by changing tabs or backgrounding a passive client. Explicit **TX OFF** uses the daemon's global admin stop.

The daemon remains the authority for roles, frequency limits, nonce confirmation, heartbeat expiry, controller ownership, arm expiry and transmission time limits. Receive and transmit sockets are separate. Video buffering is bounded, queued video yields to audio, lost video waits for a new key frame, and the native rate controller follows the daemon's budget. Timelines respect MPEG PTS wrap, sequence gaps, discontinuity flags and per-slot epochs.

## Media support and platform limits

- RX: H.264 and HEVC. AV1 is enabled on devices where VideoToolbox reports AV1 hardware decode support; unsupported streams show an explanation. AAC/ADTS, Opus, MPEG audio and AC-3 use system codecs. Opus is decoded to PCM before entering the shared A/V synchronizer. MPEG-2 video and AAC LATM are not implemented; system codec availability can vary by device/OS.
- TX: Apple's native H.264 and HEVC encoders, AAC-LC and Opus. Native AV1 encoding is not offered. AAC sample rate follows the low-bitrate channel budget (12/24/48 kHz); Opus packet duration follows the channel plan.
- ReplayKit captures this app. Capturing other apps would require a separate broadcast upload extension and is not included.
- Local FT8/FT4 uses the existing Rust decoder through its C interface, with UTC slot collection on a utility queue. The device clock should be synchronized. Station decodes remain available separately. Local decode runs while the Narrowband tab is active.
- Install and fully trust the station certificate in iOS Settings before connecting to a self-signed HTTPS board. The Station tab links to `/cert.crt`; certificate validation is never bypassed. Plain HTTP is allowed for LAN stations.
- iOS foreground operation is required for transmission. This is a DATV station client, not an internet calling/signalling service.

## Verification

```sh
# Starts a local-only Python standard-library protocol fixture, then runs XCTest.
# No station connection, RF hardware or radio transmission is involved.
ios/scripts/test.sh

# Override the simulator when needed:
PLUTOSAT_TEST_DESTINATION='platform=iOS Simulator,name=iPad Pro 11-inch (M5)' ios/scripts/test.sh

# Unsigned device SDK build:
xcodebuild -project ios/PlutoSAT.xcodeproj -scheme PlutoSAT \
  -destination 'generic/platform=iOS' -derivedDataPath ios/DerivedDataDevice \
  CODE_SIGNING_ALLOWED=NO build
```

Tests cover binary layout/bounds/extended headers, spectrum scaling, MPEG timestamp wrap, unknown JSON fields, RF occupied-band validation, encoder plans, URL validation, the Rust FT8/FT4 bridge using synthesized messages, authenticated receive/configuration, narrowband lifecycle, full-duplex H.264/AAC and HEVC/Opus playback, and foreground-loss TX shutdown. The fixture echoes the app's actual encoded uplink into RX and TX-preview frames. It does not simulate the RF chain or validate physical camera/microphone quality; those need a device and station.

For offline visual inspection, launch with `--demo`; optionally add `--demo-call`, `--demo-narrowband` or `--demo-light`. Demo mode is explicitly labelled offline and starts no network connection or transmission.

API reference: [`../docs/api.md`](../docs/api.md). Native playback follows Apple's [sample-buffer synchronizer](https://developer.apple.com/documentation/avfoundation/avsamplebufferrendersynchronizer) and [audio converter](https://developer.apple.com/documentation/avfaudio/avaudioconverter) APIs. The CoreAudio Opus description follows the packet configuration documented in [WebKit's Cocoa audio utilities](https://github.com/WebKit/WebKit/blob/main/Source/WebCore/platform/graphics/cocoa/WebMAudioUtilitiesCocoa.mm).

## Preview

Offline simulator screenshots: [iPhone video call](screenshots/iphone-video-call.png) · [iPad narrowband in light mode](screenshots/ipad-narrowband-light.png).

TestFlight release setup and upload commands: [TESTFLIGHT.md](TESTFLIGHT.md).
