import Foundation

extension Data {
  func read<T: FixedWidthInteger>(_ offset: Int, as: T.Type = T.self) -> T {
    guard offset >= 0, offset + MemoryLayout<T>.size <= count else { return 0 }
    return withUnsafeBytes { T(littleEndian: $0.loadUnaligned(fromByteOffset: offset, as: T.self)) }
  }
  func f32(_ offset: Int) -> Float { Float(bitPattern: read(offset, as: UInt32.self)) }
  func f64(_ offset: Int) -> Double { Double(bitPattern: read(offset, as: UInt64.self)) }
  mutating func appendLE<T: FixedWidthInteger>(_ value: T) {
    var v = value.littleEndian
    Swift.withUnsafeBytes(of: &v) { append(contentsOf: $0) }
  }
}
struct Frame {
  let data: Data
  let kind: UInt8, source: UInt8, flags: UInt8
  let header: Int, codec: UInt16, sequence: UInt32, timestamp: Int64
  var payload: Data { data.subdata(in: header..<data.count) }
  var key: Bool { flags & 1 != 0 }
  var discontinuity: Bool { flags & 2 != 0 }
  var epoch: UInt32? { header >= 56 && (kind == 1 || kind == 2) ? data.read(48) : nil }
  init?(_ data: Data) {
    guard data.count >= 24, data[0] == 1 else { return nil }
    let h = Int(data.read(4, as: UInt16.self))
    guard h >= 24, h <= data.count else { return nil }
    let k = data[1]
    let minimum = [1: 48, 2: 48, 3: 24, 4: 56, 5: 48, 6: 48][Int(k)] ?? 24
    guard h >= minimum else { return nil }
    let n = Int(data.read(12, as: UInt32.self))
    if k == 3 && (n > 65536 || data.count - h < n * 4) { return nil }
    if k == 4 {
      let format = data.read(6, as: UInt16.self)
      guard format == 1 || format == 2, n > 0, n <= 65536,
        data.count - h >= n * (format == 1 ? 4 : 1)
      else { return nil }
    }
    if k == 5 && (n > 120000 || data.count - h < n * 2) { return nil }
    self.data = data
    kind = k
    source = data[2]
    flags = data[3]
    header = h
    codec = data.read(6)
    sequence = data.read(8)
    timestamp = data.read(16)
  }
  var spectrum: [Float] {
    guard kind == 4 else { return [] }
    return (0..<Int(data.read(12, as: UInt32.self))).map { i in
      codec == 1 ? data.f32(header + i * 4) : data.f32(40) + Float(data[header + i]) * data.f32(44)
    }
  }
  static func uplink(
    kind: UInt8, codec: UInt16, sequence: UInt32, pts: Int64, duration: UInt32, key: Bool,
    payload: Data
  ) -> Data {
    var d = Data([1, kind, 0, key ? 1 : 0])
    d.appendLE(UInt16(32))
    d.appendLE(codec)
    d.appendLE(sequence)
    d.appendLE(UInt32(0))
    d.appendLE(pts)
    d.appendLE(duration)
    d.appendLE(UInt32(0))
    d.append(payload)
    return d
  }
}
/// Unwrap the 33-bit MPEG clock, preserving small out-of-order PTS values.
struct PTSClock {
  var previous: Int64?
  mutating func unwrap(_ pts: Int64) -> Int64 {
    guard pts >= 0 else { return pts }
    let wrap: Int64 = 1 << 33
    guard let p = previous else {
      previous = pts
      return pts
    }
    var v = (p & ~(wrap - 1)) | pts
    if v - p > wrap / 2 { v -= wrap }
    if p - v > wrap / 2 { v += wrap }
    previous = v
    return v
  }
}
struct TxValidation {
  static func validate(_ c: JSON, limits: JSON) -> String? {
    let hz = c["freq_hz"].double
    let half = c["sym_rate"].double * (1 + c["rolloff"].double) / 2
    let lo = limits["band_min_hz"].double
    let hi = limits["band_max_hz"].double
    guard hz.isFinite, half > 0, lo > 0, hi > lo, hz - half >= lo, hz + half <= hi else {
      return "The occupied signal must fit inside the station’s allowed band."
    }
    guard abs(c["offset_hz"].double) + half <= 5.4e6 else {
      return "TX offset plus half the signal exceeds 5.4 MHz."
    }
    return nil
  }
}

/// Samples an incoming capture clock at the requested cadence without rounding
/// a 25 fps target down to 15 fps when the camera supplies 30 fps.
struct FramePacer {
  private var deadline: Double?
  mutating func accept(time: Double, fps: Double) -> Bool {
    guard time.isFinite, fps.isFinite, fps > 0 else { return false }
    let period = 1 / fps
    if deadline == nil || time < deadline! - 1 || time > deadline! + period * 4 { deadline = time }
    guard time + 0.0001 >= deadline! else { return false }
    deadline! += period
    return true
  }
}
