import Foundation

typealias Object = [String: JSON]
indirect enum JSON: Codable, Equatable {
  case object(Object)
  case array([JSON])
  case string(String)
  case number(Double)
  case bool(Bool)
  case null
  init(from decoder: Decoder) throws {
    let c = try decoder.singleValueContainer()
    if c.decodeNil() {
      self = .null
    } else if let v = try? c.decode(Bool.self) {
      self = .bool(v)
    } else if let v = try? c.decode(Double.self) {
      self = .number(v)
    } else if let v = try? c.decode(String.self) {
      self = .string(v)
    } else if let v = try? c.decode(Object.self) {
      self = .object(v)
    } else {
      self = .array(try c.decode([JSON].self))
    }
  }
  func encode(to encoder: Encoder) throws {
    var c = encoder.singleValueContainer()
    switch self {
    case .object(let v): try c.encode(v)
    case .array(let v): try c.encode(v)
    case .string(let v): try c.encode(v)
    case .number(let v): try c.encode(v)
    case .bool(let v): try c.encode(v)
    case .null: try c.encodeNil()
    }
  }
  subscript(_ key: String) -> JSON { object[key] ?? .null }
  var object: Object {
    if case .object(let x) = self { return x }
    return [:]
  }
  var array: [JSON] {
    if case .array(let x) = self { return x }
    return []
  }
  var string: String {
    if case .string(let x) = self { return x }
    return ""
  }
  var double: Double {
    if case .number(let x) = self { return x }
    return 0
  }
  var int: Int { Int(double) }
  var bool: Bool {
    if case .bool(let x) = self { return x }
    return false
  }
  var display: String {
    switch self {
    case .string(let v): return v
    case .number(let v): return v.formatted(.number.precision(.fractionLength(0...3)))
    case .bool(let v): return v ? "Yes" : "No"
    case .null: return "—"
    default: return String(data: (try? JSONEncoder().encode(self)) ?? Data(), encoding: .utf8) ?? ""
    }
  }
  static func decode(_ data: Data) throws -> JSON {
    try JSONDecoder().decode(JSON.self, from: data)
  }
  var data: Data { (try? JSONEncoder().encode(self)) ?? Data() }
}
extension Dictionary where Key == String, Value == JSON {
  subscript(j key: String) -> JSON { self[key] ?? .null }
}
func mhz(_ hz: Double, digits: Int = 4) -> String { String(format: "%.*f", digits, hz / 1e6) }
func bitrate(_ value: Double) -> String {
  value >= 1e6 ? String(format: "%.2f Mb/s", value / 1e6) : String(format: "%.1f kb/s", value / 1e3)
}
let symbolRates = [33000, 66000, 125000, 250000, 333000, 500000, 1_000_000, 1_500_000, 2_000_000]
let modcods = [
  "qpsk1/4", "qpsk1/3", "qpsk2/5", "qpsk1/2", "qpsk3/5", "qpsk2/3", "qpsk3/4", "qpsk4/5", "qpsk5/6",
  "qpsk8/9", "qpsk9/10",
]
struct StationError: LocalizedError {
  let message: String
  var errorDescription: String? { message }
}
