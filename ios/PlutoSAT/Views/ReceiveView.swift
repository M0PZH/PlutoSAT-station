import SwiftUI

struct ReceiveView: View {
  @EnvironmentObject var station: Station
  @State private var editor: EditorTarget?
  @State private var statusDetails = false
  @Environment(\.horizontalSizeClass) private var sizeClass
  var body: some View {
    StationScroll {
      StationHeader(eyebrow: "QO-100 · Wideband", title: "Receive")
      HStack {
        Picker("Receive slot", selection: $station.selectedRX) {
          ForEach(0..<2) { n in
            Text("RX \(n)").tag(n).disabled(
              !(station.documents["/api/rx/\(n)"]?["available"].bool ?? false))
          }
        }.pickerStyle(.segmented).frame(maxWidth: 200)
        Spacer()
        let status = station.statuses[station.selectedRX] ?? .null
        StatusPill(
          text: status["locked"].bool
            ? "Locked"
            : status["state"].string.isEmpty
              ? "Idle"
              : status["state"].string.replacingOccurrences(of: "_", with: " ").capitalized,
          color: status["locked"].bool ? .stationAccent : .orange)
      }
      if station.tab == .receive {
        PlayerPanel(player: station.player, label: "RX \(station.selectedRX) · DOWNLINK")
      }
      signalPanel
      spectrumPanel
      LazyVGrid(
        columns: Array(
          repeating: GridItem(.flexible(), alignment: .top), count: sizeClass == .regular ? 2 : 1),
        spacing: 18
      ) {
        receiverPanel
        constellationPanel
      }
      if !station.connected {
        Button("Connect to station", systemImage: "network") { station.tab = .station }.buttonStyle(
          .borderedProminent
        ).frame(maxWidth: .infinity)
      }
    }
    .sheet(item: $editor) { ConfigEditor(target: $0) }
    .sheet(isPresented: $statusDetails) {
      NavigationStack {
        Form { JSONDetails(value: station.statuses[station.selectedRX] ?? .null) }.navigationTitle(
          "Receiver telemetry"
        ).toolbar { Button("Done") { statusDetails = false } }
      }
    }
  }
  private var signalPanel: some View {
    Panel(
      title: "Signal", symbol: "waveform.path",
      detail: station.statuses[station.selectedRX]?["modcod"].string.uppercased() ?? ""
    ) {
      let status = station.statuses[station.selectedRX] ?? .null
      HStack {
        Metric(title: "MER", value: status["mer_db"].display, unit: "dB", color: .stationAccent)
        Metric(title: "Es/N₀", value: status["esn0_db"].display, unit: "dB")
        Metric(
          title: "Transport",
          value: status["ts_bitrate"] == .null ? "—" : bitrate(status["ts_bitrate"].double))
      }
      HStack {
        Text(
          status["service"]["name"].string.isEmpty
            ? "No service information" : status["service"]["name"].string
        ).font(.caption).foregroundStyle(.secondary)
        Spacer()
        Button("Details") { statusDetails = true }.font(.caption)
      }
    }
  }
  private var spectrumPanel: some View {
    Panel(title: "Wideband spectrum", symbol: "chart.xyaxis.line", detail: "12 MHz") {
      SpectrumView(
        snapshot: station.spectra[0] ?? SpectrumSnapshot(), lnb: station.lnb,
        marker: station.radio["rx_lo_hz"].double + station.rx["config"]["offset_hz"].double,
        onTune: { hz in if station.connected { station.tuneSpectrum(hz: hz) } })
    }
  }
  private var receiverPanel: some View {
    Panel(title: "Receiver", symbol: "slider.horizontal.3") {
      let c = station.rx["config"]
      Text(mhz(station.radio["rx_lo_hz"].double + station.lnb + c["offset_hz"].double)).font(
        .system(.title, design: .monospaced, weight: .medium)
      ).minimumScaleFactor(0.6).lineLimit(1)
      Text("MHz downlink").font(.caption).foregroundStyle(.secondary)
      HStack {
        Text("\(c["sym_rate"].display) S/s")
        Text("·")
        Text(c["modcod"].string.uppercased())
      }.font(.caption.monospaced()).foregroundStyle(.secondary)
      if !station.rx["available"].bool {
        Text("This slot needs a compatible receiver core. RX 1 requires core 2.0.").font(.caption)
          .foregroundStyle(.orange)
      }
      HStack {
        Button(
          station.rx["running"].bool ? "Stop receiver" : "Start receiver",
          systemImage: station.rx["running"].bool ? "stop.fill" : "play.fill"
        ) {
          station.perform {
            try await station.runRX(station.selectedRX, start: !station.rx["running"].bool)
          }
        }.buttonStyle(.borderedProminent)
        Spacer()
        Button("Configure", systemImage: "slider.horizontal.3") {
          editor = EditorTarget(
            title: "RX \(station.selectedRX)", path: "/api/rx/\(station.selectedRX)/config",
            value: c)
        }.labelStyle(.iconOnly).buttonStyle(.bordered)
      }.disabled(!station.connected || !station.rx["available"].bool)
    }
  }
  private var constellationPanel: some View {
    Panel(title: "Constellation", symbol: "circle.grid.cross", detail: "I / Q") {
      Canvas { context, size in
        var axes = Path()
        axes.move(to: CGPoint(x: size.width / 2, y: 0))
        axes.addLine(to: CGPoint(x: size.width / 2, y: size.height))
        axes.move(to: CGPoint(x: 0, y: size.height / 2))
        axes.addLine(to: CGPoint(x: size.width, y: size.height / 2))
        context.stroke(axes, with: .color(.white.opacity(0.1)), lineWidth: 1)
        for point in station.constellations[station.selectedRX] ?? [] {
          let x = size.width / 2 + point.x * size.width * 0.42
          let y = size.height / 2 - point.y * size.height * 0.42
          context.fill(
            Path(ellipseIn: CGRect(x: x, y: y, width: 2, height: 2)),
            with: .color(.stationAccent.opacity(0.55)))
        }
      }.frame(height: 180).accessibilityLabel("Received I/Q constellation")
    }
  }
}
