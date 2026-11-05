# Verification — 5 November 2026

- Xcode 27.1; deployment target iOS 17.0.
- iPhone 17 Pro simulator, iOS 26.5: **18 XCTest tests passed, zero failures**. The local Python fixture has no RF or hardware access.
- Real native H.264/AAC and HEVC/Opus access units travelled through the TX WebSocket, were echoed as protocol RX frames, and entered rendering state in both native video and audio renderers for sustained playback.
- Native Rust decoding recovered a synthesized CQ message in both FT8 and FT4 modes.
- Protocol framing, extended-header handling, malformed messages, spectrum scaling, 33-bit MPEG PTS wrap, occupied-band checks, capture cadence, Opus TOC durations, authentication, RX configuration, narrowband lifecycle and foreground-loss TX shutdown passed.
- Unsigned ARM64 iOS-device SDK build succeeded.
- Native iPhone call and iPad narrowband/light-mode layouts were captured and visually inspected. Screenshots use labelled offline demo data.
- Physical camera/microphone capture, actual RF transmission, station latency, signed installation and hardware AV1 reception require a device/station and have not been validated here.

The test script disables Xcode's verbose simulator diagnostic collection because the host's `simctl diagnose` stalled after completed tests. XCTest results and normal result bundles remain enabled. The native encoder can trigger Apple's runtime QoS diagnostic while draining a frame; encoding runs on a dedicated queue, and no RF or physical-device performance claims follow from the simulator tests.
