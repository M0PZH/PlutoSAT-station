import AVFoundation

@MainActor final class NarrowbandAudio {
  let engine = AVAudioEngine()
  let node = AVAudioPlayerNode()
  var muted = false { didSet { node.volume = muted ? 0 : volume } }
  var volume: Float = 0.7 { didSet { node.volume = muted ? 0 : volume } }
  private var nextCounter: Int64?
  private var queued = 0
  private var generation = 0
  private var session: UInt32?
  private let format = AVAudioFormat(standardFormatWithSampleRate: 12000, channels: 1)!
  init() {
    engine.attach(node)
    engine.connect(node, to: engine.mainMixerNode, format: format)
  }
  func stop() {
    node.stop()
    engine.stop()
    nextCounter = nil
    queued = 0
    generation += 1
    session = nil
  }
  func consume(_ f: Frame) {
    guard f.kind == 5 else { return }
    let id: UInt32 = f.data.read(40)
    if session != id {
      stop()
      session = id
    }
    let n = Int(f.data.read(12, as: UInt32.self))
    guard n > 0 else { return }
    if !engine.isRunning {
      do {
        try AudioSession.activate()
        try engine.start()
      } catch { return }
    }
    if queued > 3600 || (nextCounter != nil && f.timestamp < nextCounter! - 2400) {
      node.stop()
      queued = 0
      nextCounter = nil
      generation += 1
    }
    let previous = nextCounter ?? f.timestamp
    if f.timestamp > previous {
      let missing = min(Int(f.timestamp - previous), 1200)
      if let silence = AVAudioPCMBuffer(
        pcmFormat: format, frameCapacity: AVAudioFrameCount(missing))
      {
        silence.frameLength = AVAudioFrameCount(missing)
        memset(silence.floatChannelData![0], 0, missing * 4)
        schedule(silence)
      }
    }
    let skip = max(0, Int(previous - f.timestamp))
    guard skip < n else { return }
    guard
      let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(n - skip))
    else { return }
    buffer.frameLength = AVAudioFrameCount(n - skip)
    for i in skip..<n {
      buffer.floatChannelData![0][i - skip] =
        Float(f.data.read(f.header + i * 2, as: Int16.self)) / 32768
    }
    schedule(buffer)
    nextCounter = f.timestamp + Int64(n)
    if !node.isPlaying, queued >= 1080 { node.play() }
  }
  private func schedule(_ buffer: AVAudioPCMBuffer) {
    let n = Int(buffer.frameLength)
    let g = generation
    queued += n
    node.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { [weak self] _ in
      Task { @MainActor in
        guard let self, self.generation == g else { return }
        self.queued = max(0, self.queued - n)
      }
    }
  }
}
enum AudioSession {
  static func activate() throws {
    let s = AVAudioSession.sharedInstance()
    try s.setCategory(
      .playAndRecord, mode: .videoChat, options: [.defaultToSpeaker, .allowBluetoothHFP])
    try s.setPreferredSampleRate(48000)
    try s.setActive(true)
  }
}
