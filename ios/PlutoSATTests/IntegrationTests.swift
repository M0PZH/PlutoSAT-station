import AVFoundation
import XCTest

@testable import PlutoSAT

@MainActor final class IntegrationTests: XCTestCase {
  private func waitFor(_ condition: @escaping () -> Bool, seconds: Double = 8) async throws {
    let deadline = Date().addingTimeInterval(seconds)
    while !condition(), Date() < deadline { try await Task.sleep(for: .milliseconds(50)) }
    XCTAssertTrue(condition(), "Condition did not become true within \(seconds) seconds")
  }
  private func fixture() async throws -> Station {
    let api = try API(address: "http://127.0.0.1:18480")
    do { _ = try await api.request("/test/health") } catch {
      throw XCTSkip("Run ios/scripts/test.sh to start the local protocol fixture")
    }
    let station = Station()
    station.address = "http://127.0.0.1:18480"
    try await station.connect(password: "test-admin")
    try await waitFor { station.connected }
    return station
  }
  func testReceiveAndNarrowbandLifecycle() async throws {
    let station = try await fixture()
    addTeardownBlock { @MainActor in
      await station.off()
      station.disconnect()
    }
    XCTAssertTrue(station.admin)
    try await station.runRX(0, start: true)
    try await station.save("/api/rx/0/config", value: .object(["offset_hz": .number(1_500_000)]))
    XCTAssertEqual(station.rx["config"]["offset_hz"].int, 1_500_000)
    try await waitFor { !(station.spectra[0]?.bins.isEmpty ?? true) }
    station.tab = .narrowband
    try await waitFor { station.nbSession != .null }
    station.localMode = "FT8"
    try await waitFor { station.nbSession["filter_hz"].int == 3000 }
    let before = station.messageCount
    try await Task.sleep(for: .milliseconds(350))
    XCTAssertLessThan(
      station.messageCount - before, 25,
      "Local decoder settings must not create a nb.set reply loop")
    station.tab = .receive
    XCTAssertEqual(station.nbSession, .null)
  }
  func testFullDuplexEncodingUplinkAndReceive() async throws {
    let station = try await fixture()
    addTeardownBlock { @MainActor in
      await station.off()
      station.disconnect()
    }
    station.source = "pattern"
    station.sound = "tone"
    station.videoCodec = "h264"
    station.audioCodec = "aac"
    station.tab = .call
    try await station.arm()
    XCTAssertTrue(station.showConfirmation)
    XCTAssertEqual(station.txState, "armed")
    XCTAssertFalse(station.confirmed)
    do {
      try await station.goOnAir()
      XCTFail("Unconfirmed transmission must be rejected")
    } catch {}
    station.confirmed = true
    try await station.goOnAir()
    try await waitFor { station.txState == "on_air" }
    try await waitFor({ station.player.hasVideo }, seconds: 12)
    XCTAssertGreaterThan(
      station.sentVideo, 0,
      "No encoded video sent; audio=\(station.sentAudio), state=\(station.txState), ready=\(station.cameraReady), note=\(station.encoderStats), error=\(station.error ?? "none")"
    )
    XCTAssertGreaterThan(station.sentAudio, 0)
    XCTAssertNil(station.error, station.error ?? "")
    try await Task.sleep(for: .seconds(2))
    XCTAssertNil(station.player.layer.error)
    XCTAssertNil(station.player.audio.error)
    XCTAssertEqual(station.player.layer.status, .rendering)
    XCTAssertEqual(station.player.audio.status, .rendering)
    XCTAssertEqual(station.player.note, "")
    try await station.release()
    try await waitFor { station.txState == "armed" }
    await station.off()
    XCTAssertEqual(station.txState, "off")
    XCTAssertFalse(station.cameraReady)
  }
  func testHEVCAndOpusTXAndRXRendering() async throws {
    let station = try await fixture()
    addTeardownBlock { @MainActor in
      await station.off()
      station.disconnect()
    }
    station.source = "pattern"
    station.sound = "tone"
    station.videoCodec = "h265"
    station.audioCodec = "opus"
    station.tab = .call
    try await station.arm()
    station.confirmed = true
    try await station.goOnAir()
    try await waitFor { station.player.hasVideo }
    try await Task.sleep(for: .seconds(2))
    XCTAssertGreaterThan(station.sentVideo, 5)
    XCTAssertGreaterThan(station.sentAudio, 5)
    XCTAssertEqual(station.player.layer.status, .rendering)
    XCTAssertEqual(station.player.audio.status, .rendering)
    XCTAssertNil(station.player.audio.error)
    XCTAssertNil(station.error)
    await station.off()
  }
  func testBackgroundClosesControllerAndStopsTX() async throws {
    let station = try await fixture()
    addTeardownBlock { @MainActor in
      await station.off()
      station.disconnect()
    }
    station.source = "pattern"
    station.sound = "none"
    station.videoCodec = "h264"
    station.tab = .call
    try await station.arm()
    station.confirmed = true
    try await station.goOnAir()
    station.suspend()
    try await waitFor { station.txState == "off" && !station.cameraReady }
    XCTAssertFalse(station.confirmed)
    XCTAssertFalse(station.showConfirmation)
  }
}
