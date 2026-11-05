import AVFoundation
import SwiftUI

@main struct PlutoSATApp: App {
  @StateObject private var station = Station()
  @Environment(\.scenePhase) private var scenePhase
  @AppStorage("appearance") private var appearance = "dark"
  var body: some Scene {
    WindowGroup {
      RootView().environmentObject(station)
        .preferredColorScheme(
          ProcessInfo.processInfo.arguments.contains("--demo-light")
            ? .light : appearance == "system" ? nil : appearance == "light" ? .light : .dark
        )
        .tint(.stationAccent)
        .onChange(of: scenePhase) { _, phase in
          if phase == .active { station.resume() } else { station.suspend() }
        }
        .onReceive(
          NotificationCenter.default.publisher(for: AVAudioSession.interruptionNotification)
        ) { _ in station.suspend() }
        .onReceive(NotificationCenter.default.publisher(for: .AVCaptureSessionWasInterrupted)) {
          _ in station.suspend()
        }
        .task {
          if NSClassFromString("XCTestCase") != nil { return }
          if ProcessInfo.processInfo.arguments.contains("--demo") {
            station.loadDemo()
            if ProcessInfo.processInfo.arguments.contains("--demo-call") { station.tab = .call }
            if ProcessInfo.processInfo.arguments.contains("--demo-narrowband") {
              station.tab = .narrowband
            }
          } else if UserDefaults.standard.string(forKey: "stationURL") != nil {
            station.perform { try await station.connect() }
          }
        }
    }
  }
}
struct RootView: View {
  @EnvironmentObject var station: Station
  var body: some View {
    TabView(selection: $station.tab) {
      NavigationStack { ReceiveView() }.tabItem {
        Label("Receive", systemImage: "antenna.radiowaves.left.and.right")
      }.tag(StationTab.receive)
      NavigationStack { NarrowbandView() }.tabItem { Label("Narrowband", systemImage: "waveform") }
        .tag(StationTab.narrowband)
      NavigationStack { TransmitView() }.tabItem {
        Label("Transmit", systemImage: "arrow.up.right.video")
      }.tag(StationTab.transmit)
      NavigationStack { TransmitView(call: true) }.tabItem {
        Label("Video call", systemImage: "video.badge.waveform")
      }.tag(StationTab.call)
      NavigationStack { StationView() }.tabItem {
        Label("Station", systemImage: "slider.horizontal.3")
      }.tag(StationTab.station)
    }
    .safeAreaInset(edge: .top, spacing: 0) {
      if station.txState != "off" {
        HStack {
          Label(
            station.txState == "on_air" ? "ON AIR" : "TX ARMED", systemImage: "record.circle.fill"
          ).font(.caption.bold())
          Spacer()
          Text(station.tx["config"]["callsign"].string).font(.caption.monospaced())
          Button("TX OFF") { Task { await station.off() } }.font(.caption.bold()).buttonStyle(
            .bordered
          ).tint(.white)
        }.foregroundStyle(.white).padding(.horizontal, 20).padding(.vertical, 5).background(
          station.txState == "on_air" ? Color.red : Color.orange)
      }
    }
    .sheet(isPresented: $station.showConfirmation) { ArmConfirmation() }
    .alert(
      "Station message",
      isPresented: Binding(get: { station.error != nil }, set: { if !$0 { station.error = nil } })
    ) {
      Button("OK") { station.error = nil }
    } message: {
      Text(station.error ?? "")
    }
    .onChange(of: station.txState) { _, state in
      UIApplication.shared.isIdleTimerDisabled = state != "off"
    }
  }
}
