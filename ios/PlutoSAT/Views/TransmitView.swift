import SwiftUI

struct TransmitView: View {
  @EnvironmentObject var station: Station
  @State private var editor: EditorTarget?
  @State private var sourceSettings = false
  @State private var telemetry = false
  @State private var hold = false
  @State private var holding = false
  @State private var working = false
  @State private var monitorMode = "auto"
  var call = false
  var body: some View {
    StationScroll {
      StationHeader(
        eyebrow: call ? "Full duplex · DATV" : "QO-100 · Uplink",
        title: call ? "Video call" : "Transmit")
      if !station.admin {
        Panel(title: "Admin access", symbol: "lock.shield") {
          EmptyStream(
            title: "Your station, face to face",
            subtitle:
              "Sign in as an administrator to send your camera and microphone while watching the downlink.",
            symbol: "video.badge.waveform")
          Button("Sign in to transmit") { station.tab = .station }.buttonStyle(.borderedProminent)
        }
      } else {
        if call {
          callPicture
        } else {
          Picker("Monitor", selection: $station.previewSource) {
            Text("Sent · TX 0").tag(128)
            Text("Downlink · RX 0").tag(0)
            Text("Downlink · RX 1").tag(1)
          }.pickerStyle(.segmented)
          if station.tab == .transmit {
            PlayerPanel(
              player: station.players[station.previewSource]!,
              label: station.previewSource == 128
                ? "TX 0 · SENT" : "RX \(station.previewSource) · DOWNLINK")
          }
          Panel(title: "Local preview", symbol: "video", detail: station.source.uppercased()) {
            preview.aspectRatio(16 / 9, contentMode: .fit).clipShape(
              RoundedRectangle(cornerRadius: 12))
          }
        }
        Panel(
          title: call ? "Call controls" : "Transmitter",
          symbol: "antenna.radiowaves.left.and.right",
          detail: station.txState.replacingOccurrences(of: "_", with: " ").uppercased()
        ) {
          HStack {
            Metric(
              title: "Uplink", value: mhz(station.tx["config"]["freq_hz"].double, digits: 3),
              unit: "MHz")
            Metric(
              title: "Attenuation", value: station.tx["config"]["atten_db"].display, unit: "dB")
          }
          Text(station.encoderStats).font(.caption.monospaced()).foregroundStyle(.secondary)
          if !station.txReason.isEmpty {
            Text(station.txReason).font(.caption).foregroundStyle(
              station.txState == "off" ? .secondary : Color.stationAccent)
          }
          HStack(spacing: 12) {
            Button {
              action()
            } label: {
              HStack {
                if working {
                  ProgressView()
                } else {
                  Image(systemName: station.txState == "on_air" ? "pause.fill" : "video.fill")
                }
                Text(
                  station.txState == "on_air"
                    ? "Release PTT"
                    : station.txState == "armed" && station.confirmed
                      ? "Go on air" : "Arm transmitter")
              }.frame(maxWidth: .infinity).padding(.vertical, 6)
            }.buttonStyle(.borderedProminent).tint(
              station.txState == "on_air" ? .orange : .stationAccent
            ).disabled(
              working || !station.connected || !station.tx["available"].bool
                || hold && station.confirmed)
            Button {
              Task { await station.off() }
            } label: {
              Image(systemName: "stop.fill").frame(width: 32, height: 32)
            }.buttonStyle(.bordered).tint(.red).accessibilityLabel("Switch transmitter off")
          }
          Toggle("Hold to talk", isOn: $hold).font(.caption).onChange(of: hold) { _, _ in
            if station.txState == "on_air" { station.perform { try await station.release() } }
          }
          if hold && station.confirmed {
            Text(holding ? "ON AIR · release to stop" : "Press and hold to transmit").font(
              .subheadline.bold()
            ).frame(maxWidth: .infinity).padding(20)
              .background(
                holding ? Color.red : Color.stationAccent.opacity(0.18),
                in: RoundedRectangle(cornerRadius: 16)
              )
              .contentShape(Rectangle())
              .onLongPressGesture(
                minimumDuration: 0.01,
                pressing: { pressed in
                  holding = pressed
                  if pressed {
                    station.perform {
                      try await station.goOnAir()
                      if !holding { try await station.release() }
                    }
                  } else {
                    station.perform { try await station.release() }
                  }
                }, perform: {}
              )
              .accessibilityAddTraits(.isButton).accessibilityLabel("Hold to transmit")
          }
          HStack {
            Button("Source", systemImage: "camera") { sourceSettings = true }
            Spacer()
            Button("RF settings", systemImage: "slider.horizontal.3") {
              editor = EditorTarget(
                title: "Transmit settings", path: "/api/tx/0/config", value: station.tx["config"])
            }
          }.font(.caption).disabled(working)
        }
        if call {
          Panel(title: "Receive channel", symbol: "arrow.down.left.video") {
            Picker("Receive slot", selection: $station.selectedRX) {
              ForEach(0..<2) {
                Text("RX \($0)").tag($0).disabled(
                  !(station.documents["/api/rx/\($0)"]?["available"].bool ?? false))
              }
            }.pickerStyle(.segmented)
            HStack {
              Button("Configure RX") {
                editor = EditorTarget(
                  title: "Call receive settings", path: "/api/rx/\(station.selectedRX)/config",
                  value: station.rx["config"])
              }
              Spacer()
              Button(station.rx["running"].bool ? "Stop RX" : "Start RX") {
                station.perform {
                  try await station.runRX(station.selectedRX, start: !station.rx["running"].bool)
                }
              }
            }.font(.caption).disabled(!station.connected)
          }
        }
        Panel(title: "Downlink monitor", symbol: "arrow.triangle.2.circlepath") {
          Picker("Signal path", selection: $monitorMode) {
            Text("Auto").tag("auto")
            Text("Satellite").tag("satellite")
            Text("Digital loopback").tag("digital")
            Text("Cable RF").tag("cable")
          }
          Button("Tune RX \(station.selectedRX) to TX", systemImage: "scope") {
            station.perform { try await station.tuneOwnSignal(mode: monitorMode) }
          }.buttonStyle(.bordered).disabled(!station.connected)
          Text(
            "Auto follows the station’s loopback setting. You can also receive another station by configuring RX separately."
          ).font(.caption).foregroundStyle(.secondary)
        }
        Panel(
          title: "Channel plan", symbol: "chart.bar.xaxis",
          detail: station.plan["modcod"].string.uppercased()
        ) {
          HStack {
            Metric(title: "Video", value: bitrate(station.plan["video_bps"].double))
            Metric(title: "Audio", value: bitrate(station.plan["audio_bps"].double))
            Metric(title: "Frame", value: station.plan["frame_ms"].display, unit: "ms")
          }
          Text(
            "Recommended: \(station.plan["recommended"]["width"].display) × \(station.plan["recommended"]["height"].display) · \(station.plan["recommended"]["fps"].display) fps"
          ).font(.caption).foregroundStyle(.secondary)
          DisclosureGroup("Rate comparison") {
            let table = station.documents["/api/tx/plan/table"] ?? .null
            let rows = table.array.isEmpty ? table["plans"].array : table.array
            ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
              HStack {
                Text("\(row["sym_rate_config"].display) S/s")
                Spacer()
                Text(bitrate(row["video_bps"].double)).monospacedDigit()
              }.font(.caption).padding(.vertical, 4)
            }
          }.font(.caption)
          Button("Full TX telemetry") { telemetry = true }.font(.caption)
        }
      }
    }
    .sheet(item: $editor) { ConfigEditor(target: $0) }
    .sheet(isPresented: $sourceSettings) { SourceSettings() }
    .sheet(isPresented: $telemetry) {
      NavigationStack {
        Form {
          JSONDetails(value: station.txStatus)
          DisclosureGroup("Plan") { JSONDetails(value: station.plan) }
        }.navigationTitle("TX telemetry").toolbar { Button("Done") { telemetry = false } }
      }
    }
    .onDisappear {
      if holding {
        station.perform { try await station.release() }
        holding = false
      }
    }
  }
  private var preview: some View {
    ZStack {
      Color.black
      if let image = station.preview {
        Image(decorative: image, scale: 1).resizable().scaledToFit()
      } else {
        EmptyStream(
          title: "Camera is off", subtitle: "Preview your source before going on air.",
          symbol: "video")
      }
    }
  }
  private var callPicture: some View {
    VStack(spacing: 10) {
      if station.tab == .call {
        ZStack(alignment: .bottomTrailing) {
          PlayerPanel(player: station.player, label: "RX \(station.selectedRX) · LIVE DOWNLINK")
          if station.preview != nil {
            preview.frame(width: 100, height: 144).clipShape(RoundedRectangle(cornerRadius: 16))
              .overlay {
                RoundedRectangle(cornerRadius: 16).stroke(.white.opacity(0.25), lineWidth: 1)
              }.shadow(color: .black.opacity(0.4), radius: 12).padding(.trailing, 12).padding(
                .bottom, 60)
          }
        }
      }
      HStack(spacing: 10) {
        Button {
          if station.cameraReady {
            Task { await station.off() }
          } else {
            station.perform { try await station.startCamera() }
          }
        } label: {
          Label(
            station.cameraReady ? "Camera on" : "Preview camera",
            systemImage: station.cameraReady ? "video.fill" : "video")
        }.buttonStyle(.bordered).disabled(station.txState != "off" || working || !station.connected)
        Button {
          station.front.toggle()
          if station.cameraReady { station.perform { try await station.startCamera() } }
        } label: {
          Image(systemName: "arrow.triangle.2.circlepath.camera")
        }.buttonStyle(.bordered).disabled(station.txState != "off" || station.source != "camera")
          .accessibilityLabel("Switch front and rear cameras")
        Spacer()
      }.font(.caption)
    }
  }
  private func action() {
    guard !working else { return }
    working = true
    Task {
      do {
        if station.txState == "on_air" {
          try await station.release()
        } else if station.txState == "armed" && station.confirmed {
          try await station.goOnAir()
        } else {
          try await station.arm()
        }
      } catch {
        station.error = error.localizedDescription
        await station.off()
      }
      working = false
    }
  }
}
struct SourceSettings: View {
  @EnvironmentObject var station: Station
  @Environment(\.dismiss) var dismiss
  @State private var working = false
  var body: some View {
    NavigationStack {
      Form {
        Section("Video source") {
          Picker("Source", selection: $station.source) {
            Text("Camera").tag("camera")
            Text("Test pattern").tag("pattern")
            Text("This app’s screen").tag("screen")
          }
          if station.source == "camera" { Toggle("Front camera", isOn: $station.front) }
          Picker("Codec", selection: $station.videoCodec) {
            Text("HEVC / H.265").tag("h265")
            Text("H.264").tag("h264")
          }
          Picker("Picture size", selection: $station.resolution) {
            Text("Follow channel plan").tag("auto")
            ForEach(
              ["1280x720", "960x540", "854x480", "640x360", "426x240", "320x180"], id: \.self
            ) { Text($0).tag($0) }
          }
          Picker("Frame rate", selection: $station.frameRate) {
            Text("Follow channel plan").tag(0.0)
            ForEach([5.0, 8, 10, 12.5, 15, 20, 25, 30], id: \.self) {
              Text("\($0.formatted()) fps").tag($0)
            }
          }
          Picker("Key frame interval", selection: $station.keyInterval) {
            Text("Follow channel plan").tag(0.0)
            ForEach([1.0, 2, 3, 4, 5], id: \.self) { Text("\(Int($0)) seconds").tag($0) }
          }
          LabeledContent("Video rate", value: "\(Int(station.rateScale*100))%")
          Slider(value: $station.rateScale, in: 0.5...1, step: 0.05).accessibilityLabel(
            "Video rate fraction")
        }
        Section("Sound") {
          Picker("Source", selection: $station.sound) {
            Text("Microphone").tag("microphone")
            Text("Test tone").tag("tone")
            Text("Silence").tag("none")
          }
          Picker("Codec", selection: $station.audioCodec) {
            Text("AAC-LC").tag("aac")
            Text("Opus").tag("opus")
          }
        }
        Section {
          Button {
            working = true
            station.perform {
              defer { working = false }
              try await station.startCamera()
              dismiss()
            }
          } label: {
            HStack {
              Text("Start preview")
              Spacer()
              if working { ProgressView() } else { Image(systemName: "play.fill") }
            }
          }.disabled(working || !station.connected)
        } footer: {
          Text(
            "Preview does not transmit. TX requires arming and confirmation. Apple hardware encodes H.264 and HEVC; availability depends on the device. Screen capture uses ReplayKit and captures this app."
          )
        }
      }
      .disabled(station.txState != "off")
      .navigationTitle("Source & encoding").navigationBarTitleDisplayMode(.inline)
      .toolbar { Button("Done") { dismiss() } }
    }
  }
}
struct ArmConfirmation: View {
  @EnvironmentObject var station: Station
  @State private var working = false
  var body: some View {
    NavigationStack {
      Form {
        Section {
          Label("Ready to go on air", systemImage: "antenna.radiowaves.left.and.right").font(
            .headline
          ).foregroundStyle(Color.stationAccent)
          Text(
            "Review the station’s confirmed RF settings. Your camera and microphone will be transmitted over DATV."
          ).font(.subheadline)
        }
        Section("Transmission") {
          let s = station.armSummary
          LabeledContent("Uplink", value: "\(mhz(s["freq_hz"].double)) MHz")
          LabeledContent("QO-100 downlink", value: "\(mhz(s["freq_hz"].double+8089.5e6)) MHz")
          LabeledContent("Callsign", value: s["callsign"].string)
          LabeledContent("Attenuation", value: "\(s["atten_db"].display) dB")
          LabeledContent("Symbol rate", value: "\(s["sym_rate"].display) S/s")
          LabeledContent("MODCOD", value: s["modcod"].string.uppercased())
          LabeledContent("Occupied bandwidth", value: "\(s["occupied_hz"].display) Hz")
          LabeledContent(
            "Allowed uplink",
            value:
              "\(mhz(s["band_min_hz"].double, digits: 3))–\(mhz(s["band_max_hz"].double, digits: 3)) MHz"
          )
          LabeledContent("TX LO", value: "\(mhz(s["tx_lo_hz"].double)) MHz")
          LabeledContent("Time limit", value: "\(s["timeout_s"].display) s")
          LabeledContent("Arm expires", value: "\(station.txStatus["arm_expires_in_s"].display) s")
          if let invalid = TxValidation.validate(s, limits: s) {
            Text(invalid).foregroundStyle(.red)
          }
        }
        Section {
          Toggle(
            "I have checked the frequency, power and station settings.", isOn: $station.confirmed)
        }
        Section {
          Button {
            working = true
            station.perform {
              defer { working = false }
              try await station.goOnAir()
            }
          } label: {
            HStack {
              Spacer()
              if working { ProgressView() } else { Label("Go on air", systemImage: "video.fill") }
              Spacer()
            }
          }.disabled(
            !station.confirmed || working
              || TxValidation.validate(station.armSummary, limits: station.armSummary) != nil
          ).foregroundStyle(.red)
        }
      }.navigationTitle("Confirm transmission").navigationBarTitleDisplayMode(.inline)
        .toolbar {
          ToolbarItem(placement: .cancellationAction) {
            Button("Cancel") { Task { await station.off() } }
          }
        }
        .interactiveDismissDisabled()
    }
  }
}
