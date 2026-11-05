import AVFoundation
import Foundation
import SwiftUI

enum StationTab: String, CaseIterable { case receive, narrowband, transmit, call, station }
struct LogEntry: Identifiable {
  let id = UUID()
  let date = Date()
  let level: String
  let source: String
  let message: String
}
struct SpectrumSnapshot {
  var bins: [Float] = [], rows: [[Float]] = [], centre = 0.0, binHz = 0.0
  mutating func update(_ frame: Frame) {
    bins = frame.spectrum
    centre = frame.data.f64(24)
    binHz = frame.data.f64(32)
    let stride = max(1, bins.count / 256)
    rows.insert(
      Swift.stride(from: 0, to: bins.count, by: stride).map { i in
        bins[i..<min(bins.count, i + stride)].max() ?? -140
      }, at: 0)
    if rows.count > 80 { rows.removeLast(rows.count - 80) }
  }
}
@MainActor final class Station: ObservableObject {
  @Published var address =
    UserDefaults.standard.string(forKey: "stationURL") ?? "http://plutosat.local:8080"
  @Published var role = "none"
  @Published var connection = "Disconnected"
  @Published var connected = false
  @Published var busy = false
  @Published var error: String?
  @Published var documents: [String: JSON] = [:]
  @Published var statuses: [Int: JSON] = [:]
  @Published var spectra: [Int: SpectrumSnapshot] = [:]
  @Published var constellations: [Int: [CGPoint]] = [:]
  @Published var logs: [LogEntry] = []
  @Published var decodes: [JSON] = []
  @Published var localDecodes: [JSON] = []
  @Published var nbSession: JSON = .null
  @Published var nbSessions: [JSON] = []
  @Published var nbLevel: Float = -140
  @Published var nbPeak: Float = -140
  @Published var txState = "off"
  @Published var txReason = ""
  @Published var txStatus: JSON = .null
  @Published var armSummary: JSON = .null
  @Published var showConfirmation = false
  @Published var confirmed = false
  @Published var preview: CGImage?
  @Published var encoderStats = "Camera is off"
  @Published var cameraReady = false
  @Published var tab: StationTab = .receive { didSet { tabChanged(from: oldValue) } }
  @Published var selectedRX = 0 { didSet { updateSubscriptions() } }
  @Published var previewSource = 128 { didSet { updateSubscriptions() } }
  @Published var mutedNB = false { didSet { nbAudio.muted = mutedNB } }
  @Published var nbVolume: Float = 0.7 { didSet { nbAudio.volume = nbVolume } }
  @Published var localMode = "off" { didSet { configureDecoder() } }
  @Published var callsign = UserDefaults.standard.string(forKey: "callsign") ?? "" {
    didSet {
      UserDefaults.standard.set(callsign, forKey: "callsign")
      configureDecoder()
    }
  }
  @Published var source = "camera"
  @Published var sound = "microphone"
  @Published var videoCodec = "h265"
  @Published var audioCodec = "aac"
  @Published var front = true
  @Published var resolution = "auto"
  @Published var frameRate = 0.0
  @Published var keyInterval = 0.0
  @Published var rateScale = 1.0
  @Published var sentVideo = 0
  @Published var sentAudio = 0
  @Published var uplinkBytes = 0
  @Published var localDrops = 0
  @Published var rtt = 0.0
  @Published var messageCount = 0
  @Published var bytesReceived = 0
  @Published var sequenceGaps = 0
  let players = [0: ReceiverPlayer(), 1: ReceiverPlayer(), 128: ReceiverPlayer()]
  let transmitter = Transmitter()
  let nbAudio = NarrowbandAudio()
  let decoder = LocalDecoder()
  private(set) var api: API?
  private let downlink = Socket(), uplink = Socket()
  private var reconnect: Task<Void, Never>?, ping: Task<Void, Never>?, heartbeat: Task<Void, Never>?
  private var nonce: String?, txEpoch = UUID(), connectEpoch = UUID()
  private var attempt = 0, pingSent: [Int: Double] = [:], clockOffset: Double?,
    clockBestRTT = Double.infinity
  private var streams = Set<String>(), expected: [String: UInt32] = [:]
  private var shouldConnect = false, dropUntilKey = false
  var admin: Bool { role == "admin" }
  var info: JSON { documents["/api/info"] ?? .null }
  var radio: JSON { documents["/api/radio"] ?? .null }
  var tx: JSON { documents["/api/tx/0"] ?? .null }
  var lnb: Double { radio["lnb_lo_hz"].double > 0 ? radio["lnb_lo_hz"].double : 9750e6 }
  var rx: JSON { documents["/api/rx/\(selectedRX)"] ?? .null }
  var plan: JSON { tx["plan"] }
  var player: ReceiverPlayer { players[selectedRX]! }
  init() {
    downlink.onJSON = { [weak self] in self?.handle($0) }
    downlink.onBinary = { [weak self] in self?.binary($0) }
    downlink.onClose = { [weak self] e in self?.lost(e) }
    uplink.onJSON = { [weak self] in self?.handleTX($0) }
    uplink.onClose = { [weak self] e in
      guard let self else { return }
      self.txEpoch = UUID()
      self.nonce = nil
      self.confirmed = false
      self.cameraReady = false
      self.heartbeat?.cancel()
      self.transmitter.setOnAir(false)
      Task { await self.transmitter.stop() }
      self.error = "TX link closed: \(e.localizedDescription)"
    }
    transmitter.onPacket = { [weak self] data in
      Task { @MainActor in
        guard let self, self.txState == "on_air" else { return }
        let video = data[1] == 16
        let key = data[3] & 1 != 0
        if video && self.dropUntilKey && !key { return }
        if !self.uplink.sendMedia(data) {
          self.localDrops += 1
          if video {
            self.dropUntilKey = true
            self.transmitter.keyframe()
          }
        } else {
          self.uplinkBytes += data.count
          if video { self.sentVideo += 1 } else { self.sentAudio += 1 }
          if video && key { self.dropUntilKey = false }
        }
      }
    }
    transmitter.onPreview = { [weak self] image in Task { @MainActor in self?.preview = image } }
    transmitter.onStats = { [weak self] text in Task { @MainActor in self?.encoderStats = text } }
    transmitter.onError = { [weak self] text in
      Task { @MainActor in
        guard let self else { return }
        self.error = text
        if self.txState != "off" { await self.off() }
      }
    }
    decoder.onDecodes = { [weak self] rows in
      Task { @MainActor in
        self?.localDecodes.append(contentsOf: rows)
        if (self?.localDecodes.count ?? 0) > 1000 { self?.localDecodes.removeFirst(rows.count) }
      }
    }
  }
  func perform(_ operation: @escaping () async throws -> Void) {
    Task { do { try await operation() } catch { self.error = error.localizedDescription } }
  }
  func connect(password: String = "") async throws {
    disconnect()
    role = "none"
    documents = [:]
    statuses = [:]
    spectra = [:]
    constellations = [:]
    busy = true
    defer { busy = false }
    let id = UUID()
    connectEpoch = id
    let client = try API(address: address)
    api = client
    if !password.isEmpty {
      let login = try await client.request(
        "/api/login", method: "POST", body: .object(["password": .string(password)]))
      client.token = login["token"].string
      Credentials.save(client.token, host: client.base.absoluteString)
    }
    let session = try await client.request("/api/session")
    guard connectEpoch == id else { return }
    role = session["role"].string
    documents["/api/session"] = session
    guard role != "none" else { throw StationError(message: "This station requires a password.") }
    shouldConnect = true
    UserDefaults.standard.set(address, forKey: "stationURL")
    try await refresh()
    guard connectEpoch == id else { return }
    openDownlink()
  }
  func refresh() async throws {
    guard let api else { return }
    let epoch = connectEpoch
    let paths = [
      "/api/info", "/api/radio", "/api/rx/0", "/api/rx/1", "/api/spectrum", "/api/nb", "/api/ft8",
      "/api/tx/0", "/api/tx/plan/table", "/api/stats", "/api/rx/0/udp", "/api/rx/1/udp",
      "/api/ft8/decodes?limit=500",
    ]
    // Independent reads run concurrently; one unavailable subsystem does not hide the others.
    await withTaskGroup(of: (String, Result<JSON, Error>).self) { group in
      for path in paths {
        group.addTask {
          do { return (path, .success(try await api.request(path))) } catch {
            return (path, .failure(error))
          }
        }
      }
      for await (path, result) in group {
        guard epoch == connectEpoch else { continue }
        switch result {
        case .success(let value):
          documents[path] = value
          if path == "/api/tx/0" {
            txState = value["state"].string
            txStatus = value["status"]
          }
          if path == "/api/nb" { nbSessions = value["sessions"].array }
          if path.contains("ft8/decodes") { decodes = value["decodes"].array }
          if path == "/api/rx/0" || path == "/api/rx/1" {
            statuses[value["slot"].int] = value["status"]
          }
        case .failure(let error): log("warn", path, error.localizedDescription)
        }
      }
    }
    if !rx["available"].bool, documents["/api/rx/0"]?["available"].bool == true { selectedRX = 0 }
  }
  func disconnect() {
    connectEpoch = UUID()
    shouldConnect = false
    reconnect?.cancel()
    reconnect = nil
    ping?.cancel()
    heartbeat?.cancel()
    streams = []
    expected = [:]
    downlink.close()
    uplink.close()
    nonce = nil
    confirmed = false
    showConfirmation = false
    txEpoch = UUID()
    cameraReady = false
    transmitter.setOnAir(false)
    Task { await transmitter.stop() }
    nbAudio.stop()
    decoder.reset()
    players.values.forEach { $0.reset() }
    nbSession = .null
    connected = false
    connection = "Disconnected"
    clockOffset = nil
    clockBestRTT = .infinity
    pingSent = [:]
  }
  func logout() async {
    await off()
    if let api {
      _ = try? await api.request("/api/logout", method: "POST")
      Credentials.save(nil, host: api.base.absoluteString)
    }
    disconnect()
    role = "none"
    documents = [:]
  }
  private func openDownlink() {
    guard shouldConnect, let api else { return }
    connection = attempt == 0 ? "Connecting" : "Reconnecting"
    streams = []
    downlink.open(api: api, path: "/ws")
  }
  private func lost(_ error: Error) {
    connected = false
    ping?.cancel()
    nbSession = .null
    nbAudio.stop()
    decoder.reset()
    players.values.forEach { $0.reset() }
    guard shouldConnect else { return }
    connection = "Reconnecting"
    attempt += 1
    log("warn", "Link", error.localizedDescription)
    let delay = min(30.0, pow(2, Double(min(5, attempt - 1))))
    reconnect?.cancel()
    reconnect = Task { [weak self] in
      try? await Task.sleep(for: .seconds(delay))
      guard !Task.isCancelled else { return }
      self?.openDownlink()
    }
  }
  func updateSubscriptions() {
    guard downlink.ready else { return }
    var wanted: Set<String> = ["radio", "events", "tx0.status", "ft8"]
    for n in 0..<2 where documents["/api/rx/\(n)"]?["available"].bool == true {
      wanted.insert("rx\(n).status")
    }
    if tab == .narrowband {
      wanted.formUnion(["nb.spectrum", "nb.zoom"])
    } else {
      wanted.insert("spectrum")
      let source = tab == .transmit ? previewSource : selectedRX
      let prefix = source == 128 ? "tx0" : "rx\(source)"
      wanted.formUnion(["\(prefix).video", "\(prefix).audio"])
      if tab == .receive { wanted.insert("rx\(selectedRX).constellation") }
    }
    let removed = streams.subtracting(wanted)
    let added = wanted.subtracting(streams)
    if !removed.isEmpty {
      downlink.send([
        "type": .string("unsubscribe"), "streams": .array(removed.sorted().map(JSON.string)),
      ])
    }
    if !added.isEmpty {
      downlink.send([
        "type": .string("subscribe"), "streams": .array(added.sorted().map(JSON.string)),
        "spectrum": .object(["bins": .number(1024), "format": .string("u8")]),
      ])
    }
    streams = wanted
  }
  private func tabChanged(from previous: StationTab) {
    if previous == .narrowband && tab != .narrowband {
      downlink.send(["type": .string("nb.close")])
      nbAudio.stop()
      nbSession = .null
      decoder.reset()
    }
    configureDecoder()
    if tab == .narrowband, connected { openNB() }
    if (previous == .call || previous == .transmit) && tab != .call && tab != .transmit
      && (nonce != nil || cameraReady || uplink.ready)
    {
      Task { await off() }
    }
    updateSubscriptions()
  }
  func openNB() {
    var values = documents["/api/nb"]?["defaults"].object ?? [:]
    values["type"] = .string("nb.open")
    if !callsign.isEmpty { values["name"] = .string(callsign) }
    downlink.send(values)
  }
  func tuneNB(_ patch: Object) {
    var p = patch
    p["type"] = .string("nb.set")
    downlink.send(p)
  }
  private func configureDecoder() {
    decoder.configure(mode: tab == .narrowband ? localMode : "off", call: callsign)
    if localMode != "off", tab == .narrowband, nbSession != .null,
      nbSession["mode"].string != "usb" || nbSession["filter_hz"].int != 3000
        || nbSession["agc"].string != "slow"
    {
      tuneNB(["mode": .string("usb"), "filter_hz": .number(3000), "agc": .string("slow")])
    }
  }
  func save(_ path: String, value: JSON) async throws {
    guard let api else { throw StationError(message: "Connect to a station first") }
    let result = try await api.request(path, method: "PUT", body: value)
    if path.hasSuffix("/config") {
      documents[String(path.dropLast(7))] = result
    } else {
      documents[path] = result
    }
    if path == "/api/tx/0/config" {
      if txState != "off" { await off() }
      documents["/api/tx/plan/table"] = try await api.request("/api/tx/plan/table")
    }
    log("info", "Settings", "Updated \(path)")
  }
  func runRX(_ slot: Int, start: Bool) async throws {
    guard let api else { return }
    documents["/api/rx/\(slot)"] = try await api.request(
      "/api/rx/\(slot)/\(start ? "start" : "stop")", method: "POST")
  }
  func tuneSpectrum(hz: Double) {
    if tab == .narrowband {
      let mode = nbSession["mode"].string
      let pitch = mode == "cw" ? 0 : (mode == "lsb" ? -1500 : 1500)
      tuneNB(["freq_hz": .number((hz - Double(pitch)).rounded())])
    } else {
      perform {
        try await self.save(
          "/api/rx/\(self.selectedRX)/config",
          value: .object(["offset_hz": .number((hz - self.radio["rx_lo_hz"].double).rounded())]))
      }
    }
  }
  func tuneOwnSignal(mode: String) async throws {
    let c = tx["config"]
    let offset: Double
    if mode == "digital"
      || (mode == "auto"
        && (radio["loopback"].string == "digital" || info["hardware"].string == "sim"))
    {
      offset = c["offset_hz"].double
    } else if mode == "cable" {
      offset = c["freq_hz"].double - radio["rx_lo_hz"].double
    } else {
      offset = c["freq_hz"].double + 8089.5e6 - lnb - radio["rx_lo_hz"].double
    }
    guard abs(offset) < info["adc_rate_hz"].double / 2 else {
      throw StationError(
        message: "The TX signal is outside the RX span. Check the radio LO and the monitoring mode."
      )
    }
    var config: Object = ["offset_hz": .number(offset)]
    for key in ["sym_rate", "modcod", "pilots", "rolloff", "gold"] { config[key] = c[key] }
    try await save("/api/rx/\(selectedRX)/config", value: .object(config))
    try await runRX(selectedRX, start: true)
  }
  func startCamera() async throws {
    guard admin else { throw StationError(message: "Sign in as admin to transmit") }
    guard txState == "off" else {
      throw StationError(message: "Switch TX off before changing the source")
    }
    cameraReady = false
    let id = txEpoch
    let options = EncoderSettings(
      plan: plan, video: videoCodec, audio: sound == "none" ? "none" : audioCodec, source: source,
      sound: sound, front: front, resolution: resolution, fps: frameRate, keyint: keyInterval,
      scale: rateScale)
    try await transmitter.start(options)
    guard id == txEpoch else {
      await transmitter.stop()
      return
    }
    cameraReady = true
    encoderStats =
      "\(options.width) × \(options.height) · \(Int(options.fps)) fps · \(videoCodec.uppercased())"
  }
  func arm() async throws {
    do { try await armTransaction() } catch {
      await off()
      throw error
    }
  }
  private func armTransaction() async throws {
    guard admin, connected, let api else {
      throw StationError(message: "Connect as admin before arming TX")
    }
    let id = txEpoch
    if !cameraReady && !tx["config"]["carrier_only"].bool { try await startCamera() }
    guard id == txEpoch else { return }
    if !uplink.ready {
      uplink.open(api: api, path: "/ws/tx")
      for _ in 0..<60 {
        if uplink.ready { break }
        try await Task.sleep(for: .milliseconds(100))
        guard id == txEpoch else { return }
      }
    }
    guard id == txEpoch else { return }
    // Keep the daemon's capacity plan consistent with the actual native encoders.
    let audio = sound == "none" ? "aac" : audioCodec
    let slot = try await api.request(
      "/api/tx/0/config", method: "PUT",
      body: .object(["video_codec": .string(videoCodec), "audio_codec": .string(audio)]))
    documents["/api/tx/0"] = slot
    var declaration: Object = [
      "video": .object(["codec": .string(videoCodec), "description": .null]), "audio": .null,
    ]
    if sound != "none" {
      declaration["audio"] = .object([
        "codec": .string(audioCodec),
        "sample_rate": .number(Double(EncoderSettings(plan: plan, audio: audioCodec).audioRate)),
        "channels": .number(1), "description": .null,
      ])
    }
    _ = try await uplink.command("tx.stream", fields: declaration)
    let reply = try await uplink.command("tx.arm")
    guard id == txEpoch else { return }
    nonce = reply["nonce"].string
    armSummary = reply["summary"]
    confirmed = false
    showConfirmation = true
    heartbeat?.cancel()
    heartbeat = Task { [weak self] in
      while !Task.isCancelled {
        self?.uplink.send(["type": .string("tx.heartbeat")])
        try? await Task.sleep(for: .milliseconds(750))
      }
    }
  }
  func goOnAir() async throws {
    guard confirmed, let nonce else {
      throw StationError(message: "Review and confirm the transmission first")
    }
    if let invalid = TxValidation.validate(armSummary, limits: armSummary) {
      throw StationError(message: invalid)
    }
    _ = try await uplink.command("tx.on_air", fields: ["confirm": .string(nonce)])
    showConfirmation = false
  }
  func release() async throws {
    do { _ = try await uplink.command("tx.release") } catch {
      await off()
      throw error
    }
  }
  func off() async {
    txEpoch = UUID()
    nonce = nil
    confirmed = false
    showConfirmation = false
    heartbeat?.cancel()
    heartbeat = nil
    transmitter.setOnAir(false)
    cameraReady = false
    uplink.send(["type": .string("tx.off")])
    uplink.close()
    let client = api
    async let stop: Void = transmitter.stop()
    if admin, let client {
      do {
        let value = try await client.request("/api/tx/0/off", method: "POST")
        documents["/api/tx/0"] = value
        txState = value["state"].string
      } catch {
        self.error = "TX uplink closed; station OFF request failed: \(error.localizedDescription)"
      }
    }
    await stop
    preview = nil
  }
  func suspend() {
    let wasTX = cameraReady || nonce != nil || uplink.ready
    heartbeat?.cancel()
    transmitter.setOnAir(false)
    uplink.close()
    nonce = nil
    confirmed = false
    txEpoch = UUID()
    nbAudio.stop()
    decoder.reset()
    if wasTX { Task { await off() } }
  }
  func resume() { if shouldConnect && !connected { openDownlink() } }
  private func handle(_ j: JSON) {
    messageCount += 1
    switch j["type"].string {
    case "hello":
      guard j["protocol"].int == 1 else {
        disconnect()
        error = "Unsupported station protocol"
        return
      }
      role = j["role"].string
      connected = true
      connection = "Live"
      attempt = 0
      updateSubscriptions()
      if tab == .narrowband {
        openNB()
        configureDecoder()
      }
      ping?.cancel()
      ping = Task { [weak self] in
        var id = 0
        while !Task.isCancelled {
          id += 1
          self?.pingSent[id] = ProcessInfo.processInfo.systemUptime
          self?.downlink.send(["type": .string("ping"), "id": .number(Double(id))])
          try? await Task.sleep(for: .seconds(5))
        }
      }
    case "pong":
      if let sent = pingSent.removeValue(forKey: j["id"].int) {
        let now = ProcessInfo.processInfo.systemUptime
        rtt = (now - sent) * 1000
        if rtt < clockBestRTT, j["mono_us"].double > 0 {
          clockBestRTT = rtt
          clockOffset = (sent + now) / 2 - j["mono_us"].double / 1e6
        }
        pingSent = pingSent.filter { now - $0.value < 30 }
      }
    case "rx.status": statuses[j["slot"].int] = j
    case "rx.config":
      let path = "/api/rx/\(j["slot"].int)"
      var value = documents[path]?.object ?? [:]
      value["config"] = j["config"]
      value["running"] = j["running"]
      documents[path] = .object(value)
    case "radio": documents["/api/radio"] = j
    case "spectrum.config": documents["/api/spectrum"] = j
    case "nb.config": documents["/api/nb"] = j
    case "nb.session":
      nbSession = j
      configureDecoder()
    case "nb.closed":
      nbSession = .null
      nbAudio.stop()
      decoder.reset()
      log("warn", "Narrowband", j["reason"].string)
    case "nb.sessions": nbSessions = j["sessions"].array
    case "ft8.status": documents["/api/ft8"] = j
    case "ft8.decodes":
      decodes.append(contentsOf: j["decodes"].array)
      if decodes.count > 1000 { decodes.removeFirst(decodes.count - 1000) }
    case "tx.state", "tx.status", "tx.config": handleTX(j)
    case "event": log(j["level"].string, j["source"].string, j["message"].string)
    case "error": error = j["message"].string
    default: break
    }
  }
  private func handleTX(_ j: JSON) {
    switch j["type"].string {
    case "tx.hello": documents["/api/tx/0"] = j["slot"]
    case "tx.state":
      txState = j["state"].string
      txReason = j["reason"].string
      transmitter.setOnAir(txState == "on_air")
      if txState == "off" {
        if nonce != nil {
          error = "Transmitter stopped: \(txReason)"
          cameraReady = false
          Task { await transmitter.stop() }
        }
        nonce = nil
        confirmed = false
        showConfirmation = false
        heartbeat?.cancel()
      }
    case "tx.status":
      txStatus = j
      txState = j["state"].string
      transmitter.updateRate(plan: plan, status: j)
    case "tx.config":
      var t = tx.object
      t["config"] = j["config"]
      t["plan"] = j["plan"]
      documents["/api/tx/0"] = .object(t)
    case "tx.rate":
      var t = tx.object
      t["plan"] = j
      documents["/api/tx/0"] = .object(t)
      transmitter.updateRate(plan: j, status: txStatus)
    case "tx.keyframe": transmitter.keyframe()
    case "error": log("error", "TX", j["message"].string)
    default: break
    }
  }
  private func binary(_ data: Data) {
    bytesReceived += data.count
    guard let f = Frame(data) else { return }
    let key = "\(f.kind):\(f.source)"
    if let sequence = expected[key], f.sequence != sequence &+ 1 { sequenceGaps += 1 }
    expected[key] = f.sequence
    switch f.kind {
    case 1, 2: players[Int(f.source)]?.consume(f)
    case 3:
      constellations[Int(f.source)] = (0..<Int(data.read(12, as: UInt32.self))).map { i in
        CGPoint(
          x: Double(data.read(f.header + i * 4, as: Int16.self)) / 8192,
          y: Double(data.read(f.header + i * 4 + 2, as: Int16.self)) / 8192)
      }
    case 4:
      var spectrum = spectra[Int(f.source)] ?? SpectrumSnapshot()
      spectrum.update(f)
      spectra[Int(f.source)] = spectrum
    case 5:
      nbAudio.consume(f)
      let receive = Double(data.read(32, as: Int64.self)) / 1e6
      let local = clockOffset.map { receive + $0 } ?? ProcessInfo.processInfo.systemUptime
      let utc =
        Date().timeIntervalSince1970 + local - ProcessInfo.processInfo.systemUptime - nbSession[
          "audio_delay_ms"
        ].double / 1000
      decoder.consume(f, receiveUTC: utc)
    case 6:
      nbLevel = data.f32(24)
      nbPeak = data.f32(28)
    default: break
    }
  }
  private func log(_ level: String, _ source: String, _ text: String) {
    logs.insert(LogEntry(level: level, source: source, message: text), at: 0)
    if logs.count > 200 { logs.removeLast(logs.count - 200) }
  }
}
