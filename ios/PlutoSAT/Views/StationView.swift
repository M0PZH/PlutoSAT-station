import SwiftUI

struct StationView: View {
  @EnvironmentObject var station: Station
  @State private var password = ""
  @State private var editor: EditorTarget?
  @State private var showDiagnostics = false
  @State private var showEvents = false
  @State private var connecting = false
  @AppStorage("appearance") private var appearance = "dark"
  var body: some View {
    StationScroll {
      StationHeader(eyebrow: "PlutoSAT · Ground station", title: "Your station")
      Panel(title: "Connection", symbol: "network", detail: station.role.uppercased()) {
        HStack(spacing: 16) {
          ZStack {
            RoundedRectangle(cornerRadius: 18).fill(Color.stationAccent.opacity(0.1)).frame(
              width: 64, height: 64)
            Image(systemName: "antenna.radiowaves.left.and.right").font(
              .system(size: 29, weight: .light)
            ).foregroundStyle(Color.stationAccent)
          }
          VStack(alignment: .leading, spacing: 5) {
            Text("A little closer to orbit.").font(.headline)
            Text("Your PlutoSAT station, anywhere on your network.").font(.caption).foregroundStyle(
              .secondary)
          }
        }
        TextField("Station URL", text: $station.address).keyboardType(.URL)
          .textInputAutocapitalization(.never).autocorrectionDisabled().textFieldStyle(
            .roundedBorder
          ).accessibilityLabel("Station URL")
        SecureField(
          station.connected ? "Password to change role" : "Password (if required)", text: $password
        ).textFieldStyle(.roundedBorder).onSubmit { connect() }
        HStack {
          Button(action: connect) {
            HStack {
              if connecting { ProgressView() }
              Text(station.connected ? "Reconnect / sign in" : "Connect")
              Image(systemName: "arrow.right")
            }.frame(maxWidth: .infinity).padding(.vertical, 4)
          }.buttonStyle(.borderedProminent).disabled(connecting)
          if station.connected {
            Button("Log out") { Task { await station.logout() } }.buttonStyle(.bordered)
          }
        }
        Text(
          "Use HTTP on a trusted LAN, or HTTPS with a certificate trusted by iOS. Login tokens are stored in Keychain."
        ).font(.caption).foregroundStyle(.secondary)
        if let url = URL(string: station.address),
          let cert = URL(string: "/cert.crt", relativeTo: url)?.absoluteURL
        {
          Link("Install the station’s TLS certificate", destination: cert).font(.caption)
        }
      }
      if station.connected || station.info != .null {
        Panel(title: "Station overview", symbol: "cpu") {
          HStack {
            Metric(title: "Server", value: station.info["server"].string)
            Metric(title: "Round trip", value: String(format: "%.0f", station.rtt), unit: "ms")
          }
          LabeledContent("Hardware", value: station.info["hardware"].display).font(.caption)
          LabeledContent("RX core", value: station.info["rx_core"]["version"].display).font(
            .caption)
          HStack {
            Button("Diagnostics", systemImage: "stethoscope") {
              station.perform {
                try await station.refresh()
                showDiagnostics = true
              }
            }
            Spacer()
            Button("Events", systemImage: "list.bullet.rectangle") { showEvents = true }
          }.font(.caption)
        }
      }
      if station.admin {
        Panel(title: "Station controls", symbol: "switch.2") {
          settingsButton(
            "Radio & LNB", symbol: "antenna.radiowaves.left.and.right", path: "/api/radio",
            keys: ["rx_lo_hz", "rf_bandwidth_hz", "gain_mode", "gain_db", "lnb_lo_hz"])
          Divider()
          settingsButton(
            "Spectrum engine", symbol: "waveform.path", path: "/api/spectrum",
            keys: ["source", "fps", "fft_len"])
          Divider()
          settingsButton(
            "Narrowband overview", symbol: "headphones", path: "/api/nb",
            keys: ["centre_hz", "source", "fps", "fft_len", "zoom_fps", "smeter_cal_db"])
          Divider()
          Button {
            editor = EditorTarget(
              title: "Background FT8 / FT4", path: "/api/ft8",
              value: station.documents["/api/ft8"]?["config"] ?? .null)
          } label: {
            Label("Background FT8 / FT4", systemImage: "text.bubble").frame(
              maxWidth: .infinity, alignment: .leading)
          }
          Divider()
          ForEach(0..<2) { n in
            settingsButton(
              "RX \(n) transport stream UDP", symbol: "point.3.connected.trianglepath.dotted",
              path: "/api/rx/\(n)/udp")
          }
        }.font(.subheadline)
      }
      Panel(title: "Personal settings", symbol: "person.crop.circle") {
        TextField("Your callsign", text: $station.callsign).textInputAutocapitalization(.characters)
          .autocorrectionDisabled().textFieldStyle(.roundedBorder)
        Picker("Appearance", selection: $appearance) {
          Text("Dark").tag("dark")
          Text("Light").tag("light")
          Text("System").tag("system")
        }.pickerStyle(.segmented)
        Text(
          "Your callsign identifies your narrowband session and highlights FT8/FT4 messages addressed to you."
        ).font(.caption).foregroundStyle(.secondary)
      }
      Panel(title: "Native by design", symbol: "iphone.radiowaves.left.and.right") {
        Text(
          "Camera & microphone → VideoToolbox → PlutoSAT uplink\nPlutoSAT downlink → synchronized native picture & sound"
        ).font(.caption).foregroundStyle(.secondary).lineSpacing(6)
        Text("Protocol 1.6 · iPhone & iPad").font(.caption2.monospaced()).foregroundStyle(.tertiary)
      }
    }
    .sheet(item: $editor) { ConfigEditor(target: $0) }
    .sheet(isPresented: $showDiagnostics) {
      NavigationStack {
        Form {
          Section("Link") {
            LabeledContent("Messages", value: station.messageCount.formatted())
            LabeledContent(
              "Received",
              value: ByteCountFormatter.string(
                fromByteCount: Int64(station.bytesReceived), countStyle: .binary))
            LabeledContent("Sequence gaps", value: station.sequenceGaps.formatted())
          }
          Section("Daemon") { JSONDetails(value: station.documents["/api/stats"] ?? .null) }
          DisclosureGroup("Hardware & capabilities") { JSONDetails(value: station.info) }
          DisclosureGroup("Radio") { JSONDetails(value: station.radio) }
          DisclosureGroup("Narrowband") {
            JSONDetails(value: station.documents["/api/nb"] ?? .null)
          }
          DisclosureGroup("FT8 decoder") {
            JSONDetails(value: station.documents["/api/ft8"] ?? .null)
          }
        }.navigationTitle("Diagnostics").toolbar { Button("Done") { showDiagnostics = false } }
      }
    }
    .sheet(isPresented: $showEvents) {
      NavigationStack {
        List(station.logs) { entry in
          VStack(alignment: .leading, spacing: 6) {
            HStack {
              Text(entry.source).font(.caption.bold())
              Spacer()
              Text(entry.date, style: .time).font(.caption.monospaced()).foregroundStyle(.secondary)
            }
            Text(entry.message).font(.caption).foregroundStyle(
              entry.level == "error" ? .red : entry.level == "warn" ? .orange : .secondary
            ).textSelection(.enabled)
          }
        }.overlay {
          if station.logs.isEmpty {
            ContentUnavailableView("No events yet", systemImage: "list.bullet.rectangle")
          }
        }.navigationTitle("Station events").toolbar { Button("Done") { showEvents = false } }
      }
    }
  }
  private func connect() {
    connecting = true
    Task {
      do {
        try await station.connect(password: password)
        password = ""
      } catch { station.error = error.localizedDescription }
      connecting = false
    }
  }
  private func settingsButton(_ title: String, symbol: String, path: String, keys: [String]? = nil)
    -> some View
  {
    Button {
      editor = EditorTarget(
        title: title, path: path, value: station.documents[path] ?? .null, keys: keys)
    } label: {
      HStack {
        Label(title, systemImage: symbol)
        Spacer()
        Image(systemName: "chevron.right").font(.caption).foregroundStyle(.tertiary)
      }
    }.disabled(!station.connected)
  }
}
