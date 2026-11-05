import Foundation

/// Reads the AV1 sequence header OBU into the av1C record used by CoreMedia.
/// Mirrors the daemon's sequence-header reader; every bit read is bounds checked.
struct AV1Configuration {
  let width: Int32, height: Int32, record: Data
  struct Bits {
    let bytes: [UInt8]
    var position = 0
    mutating func read(_ count: Int) throws -> Int {
      guard count >= 0, count <= 32, position + count <= bytes.count * 8 else {
        throw StationError(message: "Truncated AV1 sequence header")
      }
      var value = 0
      for _ in 0..<count {
        value = (value << 1) | Int((bytes[position / 8] >> (7 - position % 8)) & 1)
        position += 1
      }
      return value
    }
    mutating func uvlc() throws {
      var zeros = 0
      while try read(1) == 0 {
        zeros += 1
        if zeros >= 32 { throw StationError(message: "Invalid AV1 UVLC") }
      }
      _ = try read(zeros)
    }
  }
  static func parse(_ data: Data) -> AV1Configuration? {
    let bytes = [UInt8](data)
    var offset = 0
    while offset < bytes.count {
      let start = offset
      let header = bytes[offset]
      offset += 1
      if header & 4 != 0 { offset += 1 }
      var size = bytes.count - offset
      if header & 2 != 0 {
        size = 0
        var shift = 0
        while offset < bytes.count && shift < 56 {
          let b = bytes[offset]
          offset += 1
          size |= Int(b & 127) << shift
          shift += 7
          if b & 128 == 0 { break }
        }
      }
      guard size > 0, offset <= bytes.count, size <= bytes.count - offset else { return nil }
      if (header >> 3) & 15 == 1 {
        let body = Array(bytes[offset..<offset + size])
        return try? readSequence(body, obu: Data(bytes[start..<offset + size]))
      }
      offset += size
    }
    return nil
  }
  private static func readSequence(_ body: [UInt8], obu: Data) throws -> AV1Configuration {
    var r = Bits(bytes: body)
    let profile = try r.read(3)
    _ = try r.read(1)
    let reduced = try r.read(1)
    var level = 0
    var tier = 0
    if reduced == 1 {
      level = try r.read(5)
    } else {
      var model = 0
      var delayLength = 0
      if try r.read(1) == 1 {
        _ = try r.read(32)
        _ = try r.read(32)
        if try r.read(1) == 1 { try r.uvlc() }
        model = try r.read(1)
        if model == 1 {
          delayLength = try r.read(5) + 1
          _ = try r.read(32)
          _ = try r.read(5)
          _ = try r.read(5)
        }
      }
      let initialDelay = try r.read(1)
      let ops = try r.read(5) + 1
      for i in 0..<ops {
        _ = try r.read(12)
        let l = try r.read(5)
        let t = l > 7 ? try r.read(1) : 0
        if model == 1, try r.read(1) == 1 {
          _ = try r.read(delayLength)
          _ = try r.read(delayLength)
          _ = try r.read(1)
        }
        if initialDelay == 1, try r.read(1) == 1 { _ = try r.read(4) }
        if i == 0 {
          level = l
          tier = t
        }
      }
    }
    let wb = try r.read(4) + 1
    let hb = try r.read(4) + 1
    let width = try r.read(wb) + 1
    let height = try r.read(hb) + 1
    if reduced == 0, try r.read(1) == 1 {
      _ = try r.read(4)
      _ = try r.read(3)
    }
    _ = try r.read(3)
    if reduced == 0 {
      _ = try r.read(4)
      let order = try r.read(1)
      if order == 1 { _ = try r.read(2) }
      let sct = try r.read(1) == 1 ? 2 : try r.read(1)
      if sct > 0, try r.read(1) == 0 { _ = try r.read(1) }
      if order == 1 { _ = try r.read(3) }
    }
    _ = try r.read(3)
    let high = try r.read(1)
    let twelve = profile == 2 && high == 1 ? try r.read(1) : 0
    let mono = profile == 1 ? 0 : try r.read(1)
    var primaries = 2
    var transfer = 2
    var matrix = 2
    if try r.read(1) == 1 {
      primaries = try r.read(8)
      transfer = try r.read(8)
      matrix = try r.read(8)
    }
    var x = 0
    var y = 0
    var chroma = 0
    if mono == 1 {
      _ = try r.read(1)
      x = 1
      y = 1
    } else if !(primaries == 1 && transfer == 13 && matrix == 0) {
      _ = try r.read(1)
      if profile == 0 {
        x = 1
        y = 1
      } else if profile == 2 {
        if twelve == 1 {
          x = try r.read(1)
          y = x == 1 ? try r.read(1) : 0
        } else {
          x = 1
        }
      }
      if x == 1 && y == 1 { chroma = try r.read(2) }
    }
    var record = Data([
      0x81, UInt8(profile << 5 | level),
      UInt8(tier << 7 | high << 6 | twelve << 5 | mono << 4 | x << 3 | y << 2 | chroma), 0,
    ])
    record.append(obu)
    return AV1Configuration(width: Int32(width), height: Int32(height), record: record)
  }
}
