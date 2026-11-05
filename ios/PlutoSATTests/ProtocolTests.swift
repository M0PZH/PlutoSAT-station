import XCTest

@testable import PlutoSAT

final class ProtocolTests: XCTestCase {
  func testCaptureCadencePreservesRequestedFrameRate() {
    for source in [30.0, 50.0, 60.0] {
      var pacer = FramePacer()
      let accepted = (0..<Int(source * 20)).filter {
        pacer.accept(time: Double($0) / source, fps: 25)
      }.count
      XCTAssertEqual(accepted, 500, accuracy: 1)
    }
    var pacer = FramePacer()
    XCTAssertTrue(pacer.accept(time: 500, fps: 25))
    XCTAssertFalse(pacer.accept(time: .nan, fps: 25))
    XCTAssertTrue(pacer.accept(time: 10, fps: 25))
  }
  func testOpusPacketDurationComesFromTOC() {
    XCTAssertEqual(MediaSamples.opusSamples(Data([0xf8]), rate: 48000), 960)
    XCTAssertEqual(MediaSamples.opusSamples(Data([0x18]), rate: 48000), 2880)
    XCTAssertEqual(MediaSamples.opusSamples(Data([0xfb, 2]), rate: 48000), 1920)
    XCTAssertEqual(MediaSamples.opusSamples(Data([0xfb, 63]), rate: 48000), 0)
  }
  func testUplinkHeaderHasExactWireLayout() throws {
    let data = Frame.uplink(
      kind: 16, codec: 2, sequence: 0xfedc_ba98, pts: 123_456_789, duration: 40000, key: true,
      payload: Data([0, 0, 0, 1, 0x26]))
    XCTAssertEqual(Array(data.prefix(8)), [1, 16, 0, 1, 32, 0, 2, 0])
    XCTAssertEqual(data.read(8, as: UInt32.self), 0xfedc_ba98)
    XCTAssertEqual(data.read(16, as: Int64.self), 123_456_789)
    XCTAssertEqual(data.read(24, as: UInt32.self), 40000)
    XCTAssertEqual(data.subdata(in: 32..<data.count), Data([0, 0, 0, 1, 0x26]))
  }
  func testExtendedHeadersAreRespected() throws {
    var data = Data([1, 1, 0, 3])
    data.appendLE(UInt16(64))
    data.appendLE(UInt16(1))
    data.appendLE(UInt32(12))
    data.appendLE(UInt32(256))
    data.appendLE(Int64(90000))
    data.append(Data(repeating: 0, count: 40))
    data.append(contentsOf: [0, 0, 1, 0x65])
    let frame = try XCTUnwrap(Frame(data))
    XCTAssertEqual(frame.header, 64)
    XCTAssertEqual(frame.payload, Data([0, 0, 1, 0x65]))
    XCTAssertTrue(frame.key)
  }
  func testMalformedFramesAreRejected() {
    XCTAssertNil(Frame(Data()))
    XCTAssertNil(Frame(Data(repeating: 0, count: 56)))
    var data = Data([1, 4, 0, 0])
    data.appendLE(UInt16(56))
    data.appendLE(UInt16(2))
    data.appendLE(UInt32(0))
    data.appendLE(UInt32.max)
    data.append(Data(repeating: 0, count: 40))
    XCTAssertNil(Frame(data))
    data[4] = 255
    XCTAssertNil(Frame(data))
  }
  func testSpectrumScalingAndCentre() throws {
    var data = Data([1, 4, 20, 0])
    data.appendLE(UInt16(56))
    data.appendLE(UInt16(2))
    data.appendLE(UInt32(1))
    data.appendLE(UInt32(3))
    data.appendLE(Int64(0))
    data.appendLE(739750000.0.bitPattern)
    data.appendLE(146.484375.bitPattern)
    data.appendLE(Float(-140).bitPattern)
    data.appendLE(Float(0.5).bitPattern)
    data.append(Data(repeating: 0, count: 8))
    data.append(contentsOf: [0, 80, 200])
    let frame = try XCTUnwrap(Frame(data))
    XCTAssertEqual(frame.spectrum, [-140, -100, -40])
    XCTAssertEqual(frame.data.f64(24), 739_750_000)
  }
  func testUnalignedIntegersAndSignedTimestamps() {
    var d = Data([0])
    d.appendLE(Int64(-1))
    XCTAssertEqual(d.read(1, as: Int64.self), -1)
    XCTAssertEqual(d.read(9, as: UInt32.self), 0)
  }
  func testPTSWrapAndReorderedVideo() {
    var clock = PTSClock()
    let wrap: Int64 = 1 << 33
    XCTAssertEqual(clock.unwrap(wrap - 100), wrap - 100)
    XCTAssertEqual(clock.unwrap(40), wrap + 40)
    XCTAssertEqual(clock.unwrap(20), wrap + 20)
    XCTAssertEqual(clock.unwrap(90), wrap + 90)
  }
  func testAnnexBSplitsBothStartCodes() {
    XCTAssertEqual(
      AnnexB.split(Data([0, 0, 0, 1, 0x67, 2, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 4])),
      [Data([0x67, 2]), Data([0x68, 3]), Data([0x65, 4])])
  }
  func testUnknownJSONFieldsSurviveRoundtrip() throws {
    let j = try JSON.decode(Data("{\"future\":{\"x\":[1,true,null]},\"state\":\"off\"}".utf8))
    XCTAssertEqual(try JSON.decode(j.data), j)
    XCTAssertEqual(j["absent"], .null)
  }
  func testBandCheckIncludesWholeSignal() {
    let limits: JSON = .object(["band_min_hz": .number(2401.5e6), "band_max_hz": .number(2409.5e6)])
    var config: Object = [
      "freq_hz": .number(2405.5e6), "sym_rate": .number(1e6), "rolloff": .number(0.35),
      "offset_hz": .number(1e6),
    ]
    XCTAssertNil(TxValidation.validate(.object(config), limits: limits))
    config["freq_hz"] = .number(2401.6e6)
    XCTAssertNotNil(TxValidation.validate(.object(config), limits: limits))
    config["freq_hz"] = .number(2405.5e6)
    config["offset_hz"] = .number(5e6)
    XCTAssertNotNil(TxValidation.validate(.object(config), limits: limits))
    XCTAssertNotNil(TxValidation.validate(.object(config), limits: .null))
  }
  func testPlanDrivesEncoderAndOverrides() throws {
    let plan = try JSON.decode(
      Data(
        "{\"video_bps\":100000,\"audio_bps\":24000,\"recommended\":{\"width\":426,\"height\":240,\"fps\":15,\"keyint_s\":3}}"
          .utf8))
    let automatic = EncoderSettings(plan: plan)
    XCTAssertEqual(automatic.width, 426)
    XCTAssertEqual(automatic.fps, 15)
    XCTAssertEqual(automatic.keyint, 3)
    let custom = EncoderSettings(plan: plan, resolution: "640x360", fps: 20, scale: 0.8)
    XCTAssertEqual(custom.width, 640)
    XCTAssertEqual(custom.videoBps, 80000)
  }
  @MainActor func testOnlyValidStationOriginsAreAccepted() {
    XCTAssertThrowsError(try API(address: "file:///tmp/data"))
    XCTAssertThrowsError(try API(address: "https://user:password@station.local"))
    XCTAssertThrowsError(try API(address: "garbage"))
    XCTAssertNoThrow(try API(address: "http://127.0.0.1:8080"))
  }
}
