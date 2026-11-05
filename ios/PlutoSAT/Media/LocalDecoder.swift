import Foundation

/// Owns the existing Rust decoder on a serial utility queue; never decodes on the UI thread.
final class LocalDecoder: @unchecked Sendable {
  private let queue = DispatchQueue(label: "org.plutosat.ft8", qos: .utility)
  private var mode = "off", call = ""
  private var handle: UnsafeMutableRawPointer?
  private var slot: Double?
  private var samples: [Float] = []
  private var filled = 0
  private var counterOrigin: (Int64, Double)?
  private var session: UInt32?
  var onDecodes: (([JSON]) -> Void)?
  deinit { if let handle { ft8_decoder_free(handle) } }
  func configure(mode: String, call: String) {
    queue.async { [self] in
      if self.mode != mode {
        if let handle { ft8_decoder_free(handle) }
        handle = nil
        slot = nil
        samples = []
        counterOrigin = nil
        self.mode = mode
        if mode != "off" {
          handle = ft8_decoder_new(mode == "FT4" ? 1 : 0)
          ft8_configure(handle, 100, 3100, 2, 0, -1)
        }
      }
      self.call = call
      if let handle {
        Data(call.utf8).withUnsafeBytes {
          ft8_add_call(handle, $0.bindMemory(to: UInt8.self).baseAddress, $0.count)
        }
      }
    }
  }
  func reset() {
    queue.async {
      self.slot = nil
      self.counterOrigin = nil
      self.samples = []
      self.filled = 0
      self.session = nil
    }
  }
  func consume(_ frame: Frame, receiveUTC: Double) {
    queue.async { [self] in
      guard mode != "off", let handle else { return }
      let id: UInt32 = frame.data.read(40)
      if session != id {
        session = id
        slot = nil
        counterOrigin = nil
        samples = []
        filled = 0
      }
      let count = Int(frame.data.read(12, as: UInt32.self))
      let seconds = mode == "FT4" ? 7.5 : 15
      let estimate = receiveUTC - Double(count) / 12000
      if counterOrigin == nil { counterOrigin = (frame.timestamp, estimate) }
      var origin = counterOrigin!
      let predicted = origin.1 + Double(frame.timestamp - origin.0) / 12000
      // Read stamps can only be late. Track the earliest estimate; follow clock steps.
      if abs(estimate - predicted) > 1 {
        origin = (frame.timestamp, estimate)
        slot = nil
      } else if estimate < predicted - 0.01 {
        origin.1 += max(-0.002, estimate - predicted)
      }
      counterOrigin = origin
      let start = origin.1 + Double(frame.timestamp - origin.0) / 12000
      for i in 0..<count {
        let t = start + Double(i) / 12000
        let s = floor(t / seconds) * seconds
        if slot != s {
          if let old = slot, filled > Int(seconds * 12000 * 0.4), !samples.isEmpty {
            let result = samples.withUnsafeBufferPointer {
              ft8_decode(handle, $0.baseAddress, $0.count, 12000, old)
            }
            if let result, let j = try? JSON.decode(Data(String(cString: result).utf8)) {
              onDecodes?(j.array)
            }
          }
          slot = s
          samples = Array(repeating: 0, count: Int(seconds * 12000))
          filled = 0
        }
        let position = Int((t - s) * 12000)
        if samples.indices.contains(position) {
          samples[position] = Float(frame.data.read(frame.header + i * 2, as: Int16.self)) / 32768
          filled += 1
        }
      }
    }
  }
}
