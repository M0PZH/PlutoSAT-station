import XCTest

@testable import PlutoSAT

final class FT8Tests: XCTestCase {
  func testNativeRustDecoderRecoversFT8AndFT4() throws {
    for mode: UInt32 in [0, 1] {
      let handle = try XCTUnwrap(ft8_decoder_new(mode))
      defer { ft8_decoder_free(handle) }
      ft8_configure(handle, 100, 3100, 2, 0, -1)
      let message = Data("CQ DL1SIM JO62".utf8)
      var count = 0
      let wave = try XCTUnwrap(
        message.withUnsafeBytes {
          ft8_encode(handle, $0.bindMemory(to: UInt8.self).baseAddress, $0.count, 1000, &count)
        })
      XCTAssertGreaterThan(count, 0)
      var samples = [Float](repeating: 0, count: mode == 0 ? 180000 : 90000)
      let start = 6000
      for i in 0..<min(count, samples.count - start) { samples[start + i] = wave[i] * 0.3 }
      let pointer = try XCTUnwrap(
        samples.withUnsafeBufferPointer {
          ft8_decode(handle, $0.baseAddress, $0.count, 12000, 1_793_808_000)
        })
      let rows = try JSON.decode(Data(String(cString: pointer).utf8)).array
      XCTAssertTrue(
        rows.contains { $0["text"].string == "CQ DL1SIM JO62" },
        "Native decoder did not recover the synthesized message")
    }
  }
}
