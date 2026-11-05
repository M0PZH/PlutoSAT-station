import SwiftUI

struct NarrowbandView: View {
  @EnvironmentObject var station: Station
  @State private var selectedDecode: Double?
  @State private var dial = ""
  @State private var decodeFilter = "All"
  @State private var showSettings = false
  private var session: JSON { station.nbSession }
  private var rows: [JSON] {
    (station.localMode == "off" ? station.decodes : station.localDecodes).reversed().filter {
      decodeFilter == "CQ"
        ? $0["to"].string == "CQ"
        : decodeFilter == "To me"
          ? !station.callsign.isEmpty && $0["to"].string == station.callsign.uppercased() : true
    }
  }
  var body: some View {
    StationScroll {
      StationHeader(eyebrow: "QO-100 · Narrowband", title: "Tune in")
      overviewPanel
      receiverPanel
      if session != .null {
        zoomPanel
      }
      decodesPanel
      listenersPanel
    }
    .onAppear { dial = mhz(session["freq_hz"].double + station.lnb) }
    .onChange(of: session["freq_hz"]) { _, _ in dial = mhz(session["freq_hz"].double + station.lnb)
    }
    .sheet(isPresented: $showSettings) { NarrowbandSettings() }
  }
  private var overviewPanel: some View {
    Panel(title: "Transponder", symbol: "waveform.path", detail: "600 kHz") {
      SpectrumView(
        snapshot: station.spectra[20] ?? SpectrumSnapshot(), lnb: station.lnb,
        marker: selectedDecode ?? session["freq_hz"].double,
        onTune: { hz in if station.connected { station.tuneSpectrum(hz: hz) } })
    }
  }
  private var receiverPanel: some View {
    Panel(
      title: "Your receiver", symbol: "headphones",
      detail: session == .null ? "CLOSED" : "CH \(session["channel"].int + 1)"
    ) {
      if session == .null {
        EmptyStream(
          title: "Choose your frequency",
          subtitle: "A private USB, LSB or CW receiver, with live audio.", symbol: "headphones")
        Button("Open receiver") { station.openNB() }.buttonStyle(.borderedProminent).disabled(
          !station.connected)
      } else {
        HStack(alignment: .firstTextBaseline) {
          TextField("Downlink MHz", text: $dial).keyboardType(.decimalPad).font(
            .system(.title, design: .monospaced, weight: .medium)
          ).minimumScaleFactor(0.5).onSubmit { tune() }
          Button("Tune", action: tune).buttonStyle(.bordered)
        }
        Text("MHz downlink · \(session["mode"].string.uppercased())").font(.caption)
          .foregroundStyle(.secondary)
        HStack {
          Button {
            station.tuneNB(["freq_hz": .number(session["freq_hz"].double - 100)])
          } label: {
            Image(systemName: "minus")
          }.accessibilityLabel("Tune down 100 Hz")
          Picker(
            "Mode",
            selection: Binding(
              get: { session["mode"].string }, set: { station.tuneNB(["mode": .string($0)]) })
          ) {
            Text("USB").tag("usb")
            Text("LSB").tag("lsb")
            Text("CW").tag("cw")
          }.pickerStyle(.segmented)
          Button {
            station.tuneNB(["freq_hz": .number(session["freq_hz"].double + 100)])
          } label: {
            Image(systemName: "plus")
          }.accessibilityLabel("Tune up 100 Hz")
        }.buttonStyle(.bordered)
        let calibration = station.documents["/api/nb"]?["smeter_cal_db"].double ?? -24
        VStack(alignment: .leading, spacing: 8) {
          HStack {
            Text("SIGNAL").tracking(1.5)
            Spacer()
            Text("\(Int(Double(station.nbLevel)+calibration)) dBm").monospacedDigit()
          }.font(.caption2).foregroundStyle(.secondary)
          GeometryReader { g in
            let amount = min(1.0, max(0, (Double(station.nbLevel) + calibration + 130) / 100))
            ZStack(alignment: .leading) {
              Capsule().fill(.white.opacity(0.06))
              Capsule().fill(
                LinearGradient(
                  colors: [.stationAccent, .yellow, .orange], startPoint: .leading,
                  endPoint: .trailing)
              ).frame(width: g.size.width * amount)
            }
          }.frame(height: 7)
          HStack {
            Text("S1")
            Spacer()
            Text("S5")
            Spacer()
            Text("S9")
            Spacer()
            Text("+20")
            Spacer()
            Text("+40")
          }.font(.system(size: 9, design: .monospaced)).foregroundStyle(.secondary)
        }
        HStack(spacing: 14) {
          Button {
            station.mutedNB.toggle()
          } label: {
            Image(systemName: station.mutedNB ? "speaker.slash.fill" : "speaker.wave.2.fill")
          }.accessibilityLabel("Toggle narrowband audio")
          Slider(value: $station.nbVolume, in: 0...1).accessibilityLabel("Narrowband volume")
          Button("Settings", systemImage: "slider.horizontal.3") { showSettings = true }.labelStyle(
            .iconOnly)
        }
      }
    }
  }
  private var zoomPanel: some View {
    Panel(title: "Fine tuning", symbol: "viewfinder", detail: "48 kHz") {
      SpectrumView(
        snapshot: station.spectra[16 + session["channel"].int] ?? SpectrumSnapshot(),
        lnb: station.lnb, marker: selectedDecode ?? session["freq_hz"].double,
        onTune: { station.tuneSpectrum(hz: $0) })
    }
  }
  private var decodesPanel: some View {
    Panel(
      title: "FT8 / FT4", symbol: "text.bubble",
      detail: station.localMode == "off" ? "STATION DECODER" : "ON DEVICE"
    ) {
      Picker("Decode on this iPhone", selection: $station.localMode) {
        Text("Station").tag("off")
        Text("Local FT8").tag("FT8")
        Text("Local FT4").tag("FT4")
      }.pickerStyle(.segmented).disabled(session == .null)
      let ft8 = station.documents["/api/ft8"] ?? .null
      Text(
        station.localMode == "off"
          ? "Background decoder · \(ft8["state"].string) · \(ft8["mode"].string)"
          : "Decoding your USB audio on this device. Keep the device clock synchronized."
      ).font(.caption).foregroundStyle(.secondary)
      Picker("Decode filter", selection: $decodeFilter) {
        Text("All").tag("All")
        Text("CQ").tag("CQ")
        Text("To me").tag("To me")
      }.pickerStyle(.segmented)
      if rows.isEmpty {
        Text("Decoded messages will appear here at the end of each slot.").font(.caption)
          .foregroundStyle(.secondary).padding(.vertical, 10)
      }
      ForEach(Array(rows.prefix(100).enumerated()), id: \.offset) { _, row in
        Button {
          let hz =
            row["rf_hz"].double > 0
            ? row["rf_hz"].double : session["freq_hz"].double + row["freq"].double
          selectedDecode = hz
        } label: {
          VStack(alignment: .leading, spacing: 5) {
            HStack {
              Text(row["text"].string).foregroundStyle(
                row["to"].string == "CQ" ? Color.stationAccent : .primary)
              Spacer()
              Text("\(row["snr"].display) dB").foregroundStyle(.secondary)
            }.font(.caption.monospaced())
            Text(
              "\(Date(timeIntervalSince1970: row["slot"].double).formatted(date: .omitted, time: .standard)) · \(row["freq"].display) Hz · DT \(row["dt"].display)"
            ).font(.system(size: 10, design: .monospaced)).foregroundStyle(.secondary)
          }.padding(.vertical, 5)
        }.buttonStyle(.plain)
        Divider()
      }
    }
  }
  private var listenersPanel: some View {
    Panel(
      title: "On the transponder", symbol: "person.2",
      detail: "\(station.nbSessions.count) listeners"
    ) {
      ForEach(Array(station.nbSessions.enumerated()), id: \.offset) { _, user in
        HStack {
          Text(user["name"].string.isEmpty ? "Receiver \(user["id"].int)" : user["name"].string)
          Spacer()
          Text("\(mhz(user["freq_hz"].double+station.lnb)) · \(user["mode"].string.uppercased())")
            .font(.caption.monospaced()).foregroundStyle(.secondary)
        }
      }
      if station.nbSessions.isEmpty {
        Text("No active receivers").font(.caption).foregroundStyle(.secondary)
      }
    }
  }
  private func tune() {
    if let value = Double(dial.replacingOccurrences(of: ",", with: ".")) {
      station.tuneNB(["freq_hz": .number((value * 1e6 - station.lnb).rounded())])
    }
  }
}
struct NarrowbandSettings: View {
  @EnvironmentObject var station: Station
  @Environment(\.dismiss) var dismiss
  var body: some View {
    NavigationStack {
      Form {
        let c = station.nbSession
        Picker(
          "Filter",
          selection: Binding(
            get: { c["filter_hz"].int }, set: { station.tuneNB(["filter_hz": .number(Double($0))]) }
          )
        ) {
          ForEach(c["mode"].string == "cw" ? [200, 500] : [2400, 2700, 3000], id: \.self) {
            Text("\($0) Hz").tag($0)
          }
        }
        Picker(
          "AGC",
          selection: Binding(
            get: { c["agc"].string }, set: { station.tuneNB(["agc": .string($0)]) })
        ) {
          ForEach(["fast", "medium", "slow", "off"], id: \.self) { Text($0.capitalized).tag($0) }
        }
        Stepper(
          "CW pitch: \(c["config"]["cw_pitch_hz"].int) Hz",
          value: Binding(
            get: { c["config"]["cw_pitch_hz"].int },
            set: { station.tuneNB(["cw_pitch_hz": .number(Double($0))]) }), in: 300...1200, step: 50
        )
        Stepper(
          "Manual gain: \(c["config"]["manual_gain_db"].int) dB",
          value: Binding(
            get: { c["config"]["manual_gain_db"].int },
            set: { station.tuneNB(["manual_gain_db": .number(Double($0))]) }), in: 0...70)
        TextField("Your callsign", text: $station.callsign).textInputAutocapitalization(.characters)
          .autocorrectionDisabled().onSubmit { station.tuneNB(["name": .string(station.callsign)]) }
        DisclosureGroup("Session diagnostics") { JSONDetails(value: c) }
        Button("Close receiver", role: .destructive) {
          station.tab = .receive
          dismiss()
        }
      }.navigationTitle("Narrowband settings").navigationBarTitleDisplayMode(.inline).toolbar {
        Button("Done") {
          station.tuneNB(["name": .string(station.callsign)])
          dismiss()
        }
      }
    }
  }
}
