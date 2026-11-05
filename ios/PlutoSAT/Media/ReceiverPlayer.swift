import AVFoundation
import SwiftUI
import VideoToolbox

/// One synchronizer per slot keeps compressed video and audio on the same MPEG timeline.
@MainActor final class ReceiverPlayer: ObservableObject {
  let layer = AVSampleBufferDisplayLayer()
  let audio = AVSampleBufferAudioRenderer()
  let sync = AVSampleBufferRenderSynchronizer()
  @Published var note = "Waiting for a video stream"
  @Published var hasVideo = false
  @Published var muted = true { didSet { audio.isMuted = muted } }
  @Published var volume: Float = 0.8 { didSet { audio.volume = volume } }
  private var format: CMVideoFormatDescription?
  private var audioFormat: CMAudioFormatDescription?
  private var parameterSets: [Int: Data] = [:]
  private var epoch: UInt32?
  private var origin: Int64?
  private var clock = PTSClock()
  private var waitingKey = true
  private var codec: UInt16 = 0
  private var lastSequence: [UInt8: UInt32] = [:]
  private var audioSignature = ""
  private var opusDecoder: AVAudioConverter?
  private var opusSignature = ""
  init() {
    layer.videoGravity = .resizeAspect
    sync.addRenderer(layer)
    sync.addRenderer(audio)
    audio.isMuted = true
  }
  func reset() {
    sync.setRate(0, time: .zero)
    layer.flushAndRemoveImage()
    audio.flush()
    format = nil
    audioFormat = nil
    parameterSets.removeAll()
    origin = nil
    epoch = nil
    clock = PTSClock()
    waitingKey = true
    hasVideo = false
    lastSequence.removeAll()
    audioSignature = ""
    note = "Waiting for a video stream"
    opusDecoder = nil
    opusSignature = ""
  }
  func consume(_ frame: Frame) {
    guard frame.kind == 1 || frame.kind == 2, frame.timestamp >= 0 else { return }
    if let e = frame.epoch, epoch != e {
      reset()
      epoch = e
    } else if frame.epoch == nil && frame.discontinuity {
      reset()
    }
    if let seq = lastSequence[frame.kind], frame.sequence != seq &+ 1, frame.kind == 1 {
      waitingKey = true
      layer.flush()
    }
    lastSequence[frame.kind] = frame.sequence
    if frame.kind == 1 && frame.discontinuity {
      waitingKey = true
      layer.flush()
    }
    let pts = clock.unwrap(frame.timestamp)
    if origin == nil {
      origin = pts
      sync.setRate(
        1, time: .zero,
        atHostTime: CMTimeAdd(
          CMClockGetTime(CMClockGetHostTimeClock()),
          CMTime(seconds: 0.12, preferredTimescale: 1_000_000)))
    }
    let time = CMTime(value: pts - (origin ?? pts), timescale: 90000)
    // Drop late data and reset excessive queueing after a delayed link.
    if CMTimeGetSeconds(time - sync.currentTime()) > 2.5 {
      reset()
      consume(frame)
      return
    }
    if frame.kind == 1 { video(frame, time: time) } else { sound(frame, time: time) }
    if let e = layer.error {
      note = "Video decoder: \(e.localizedDescription)"
      waitingKey = true
      layer.flush()
    }
    if let e = audio.error {
      note = "Audio decoder: \(e.localizedDescription)"
      audio.flush()
    }
  }
  private func video(_ f: Frame, time: CMTime) {
    if f.codec == 3 {
      av1(f, time: time)
      return
    }
    guard f.codec == 1 || f.codec == 2 else {
      note = "This native player supports H.264 and HEVC. Received codec \(f.codec)."
      return
    }
    if codec != f.codec {
      codec = f.codec
      format = nil
      parameterSets.removeAll()
      waitingKey = true
    }
    if waitingKey && !f.key { return }
    let nals = AnnexB.split(f.payload)
    for nal in nals where !nal.isEmpty {
      let type = f.codec == 1 ? Int(nal[0] & 31) : Int((nal[0] >> 1) & 63)
      let types = f.codec == 1 ? [7, 8] : [32, 33, 34]
      if types.contains(type), parameterSets[type] != nal {
        parameterSets[type] = nal
        format = nil
      }
    }
    if format == nil {
      let keys = f.codec == 1 ? [7, 8] : [32, 33, 34]
      guard keys.allSatisfy({ parameterSets[$0] != nil }) else {
        note = "Waiting for codec parameter sets"
        return
      }
      let sets = keys.map { parameterSets[$0]! as NSData }
      let pointers = sets.map { $0.bytes.assumingMemoryBound(to: UInt8.self) }
      let sizes = sets.map(\.length)
      let status = pointers.withUnsafeBufferPointer { p in
        sizes.withUnsafeBufferPointer { s in
          f.codec == 1
            ? CMVideoFormatDescriptionCreateFromH264ParameterSets(
              allocator: nil, parameterSetCount: sets.count, parameterSetPointers: p.baseAddress!,
              parameterSetSizes: s.baseAddress!, nalUnitHeaderLength: 4,
              formatDescriptionOut: &format)
            : CMVideoFormatDescriptionCreateFromHEVCParameterSets(
              allocator: nil, parameterSetCount: sets.count, parameterSetPointers: p.baseAddress!,
              parameterSetSizes: s.baseAddress!, nalUnitHeaderLength: 4, extensions: nil,
              formatDescriptionOut: &format)
        }
      }
      guard status == noErr else {
        note = "Cannot configure video decoder (\(status))"
        return
      }
    }
    guard let format else { return }
    var payload = Data()
    for nal in nals {
      var n = UInt32(nal.count).bigEndian
      withUnsafeBytes(of: &n) { payload.append(contentsOf: $0) }
      payload.append(nal)
    }
    guard let sample = MediaSamples.make(payload, format: format, time: time, duration: .invalid)
    else { return }
    if !f.key,
      let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true)
        as? [NSMutableDictionary]
    {
      attachments.first?[kCMSampleAttachmentKey_NotSync] = true
    }
    guard layer.isReadyForMoreMediaData else {
      waitingKey = true
      return
    }
    layer.enqueue(sample)
    waitingKey = false
    hasVideo = true
    note = ""
  }
  private func av1(_ f: Frame, time: CMTime) {
    guard VTIsHardwareDecodeSupported(kCMVideoCodecType_AV1) else {
      note =
        "AV1 reception needs a device with an AV1 decoder. H.264 and HEVC are supported on this device."
      return
    }
    if codec != f.codec {
      codec = f.codec
      format = nil
      waitingKey = true
    }
    if waitingKey && !f.key { return }
    if let config = AV1Configuration.parse(f.payload) {
      let extensions: [CFString: Any] = [
        kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: ["av1C": config.record]
      ]
      CMVideoFormatDescriptionCreate(
        allocator: nil, codecType: kCMVideoCodecType_AV1, width: config.width,
        height: config.height, extensions: extensions as CFDictionary, formatDescriptionOut: &format
      )
    }
    guard let format,
      let sample = MediaSamples.make(f.payload, format: format, time: time, duration: .invalid),
      layer.isReadyForMoreMediaData
    else { return }
    layer.enqueue(sample)
    waitingKey = false
    hasVideo = true
    note = ""
  }
  private func opus(_ f: Frame, time: CMTime) {
    let payload = f.payload
    let rate = Double(f.data.read(24, as: UInt32.self))
    let channels = UInt32(f.data.read(28, as: UInt16.self))
    let frames = MediaSamples.opusSamples(f.payload, rate: UInt32(rate))
    guard rate > 0, channels > 0, channels <= 2, frames > 0, !payload.isEmpty else { return }
    let cookie = MediaSamples.opusCookie(
      payload, sampleRate: UInt32(rate), frames: frames > 0 ? frames : 960, channels: channels)
    let signature = "\(rate)/\(channels)/\(cookie.base64EncodedString())"
    if signature != opusSignature {
      var asbd = AudioStreamBasicDescription(
        mSampleRate: rate, mFormatID: kAudioFormatOpus, mFormatFlags: 0, mBytesPerPacket: 0,
        mFramesPerPacket: frames, mBytesPerFrame: 0, mChannelsPerFrame: channels,
        mBitsPerChannel: 0, mReserved: 0)
      guard let input = AVAudioFormat(streamDescription: &asbd),
        let output = AVAudioFormat(standardFormatWithSampleRate: rate, channels: channels),
        let decoder = AVAudioConverter(from: input, to: output)
      else {
        note = "Opus decoder unavailable on this device"
        return
      }
      decoder.magicCookie = cookie
      opusDecoder = decoder
      opusSignature = signature
    }
    guard let decoder = opusDecoder,
      let pcm = AVAudioPCMBuffer(pcmFormat: decoder.outputFormat, frameCapacity: 5760)
    else { return }
    let compressed = AVAudioCompressedBuffer(
      format: decoder.inputFormat, packetCapacity: 1, maximumPacketSize: payload.count)
    _ = payload.withUnsafeBytes { memcpy(compressed.data, $0.baseAddress!, payload.count) }
    compressed.byteLength = UInt32(payload.count)
    compressed.packetCount = 1
    compressed.packetDescriptions?[0] = AudioStreamPacketDescription(
      mStartOffset: 0, mVariableFramesInPacket: frames, mDataByteSize: UInt32(payload.count))
    var supplied = false
    var error: NSError?
    let result = decoder.convert(to: pcm, error: &error) { _, status in
      if supplied {
        status.pointee = .noDataNow
        return nil
      }
      supplied = true
      status.pointee = .haveData
      return compressed
    }
    if result == .error {
      note = "Opus decoder: \(error?.localizedDescription ?? "unknown error")"
      return
    }
    if pcm.frameLength > 0, let sample = MediaSamples.pcm(pcm, time: time),
      audio.isReadyForMoreMediaData
    {
      audio.enqueue(sample)
    }
  }
  private func sound(_ f: Frame, time: CMTime) {
    // AudioQueue does not render raw Opus on every supported iOS release.
    // Decode through CoreAudio first, then keep PCM on the shared A/V synchronizer.
    if f.codec == 19 {
      opus(f, time: time)
      return
    }
    var payload = f.payload
    var rate = Double(f.data.read(24, as: UInt32.self))
    var channels = UInt32(f.data.read(28, as: UInt16.self))
    var samples = UInt32(f.data.read(30, as: UInt16.self))
    var formatID: AudioFormatID
    var cookie = Data()
    switch f.codec {
    case 16:
      guard payload.count >= 7, payload[0] == 0xff, payload[1] & 0xf6 == 0xf0 else { return }
      let index = Int((payload[2] >> 2) & 15)
      let rates: [Double] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
      ]
      guard index < rates.count else { return }
      rate = rates[index]
      channels = UInt32(payload[2] & 1) << 2 | UInt32(payload[3] >> 6)
      let profile = (payload[2] >> 6) + 1
      cookie = MediaSamples.aacCookie(
        Data([(profile << 3) | UInt8(index >> 1), UInt8(index & 1) << 7 | UInt8(channels) << 3]))
      let headerSize = payload[1] & 1 == 1 ? 7 : 9
      guard payload.count > headerSize else { return }
      payload.removeFirst(headerSize)
      samples = 1024
      formatID = kAudioFormatMPEG4AAC
    case 18:
      guard payload.count >= 4 else { return }
      let layer = (payload[1] >> 1) & 3
      formatID =
        layer == 3
        ? kAudioFormatMPEGLayer1 : layer == 2 ? kAudioFormatMPEGLayer2 : kAudioFormatMPEGLayer3
    case 19:
      formatID = kAudioFormatOpus
      if samples == 0 { samples = 960 }
      cookie = MediaSamples.opusCookie(
        payload, sampleRate: UInt32(rate), frames: samples, channels: channels)
    case 20: formatID = kAudioFormatAC3
    default:
      note = "Audio codec \(f.codec) is unavailable in the native player"
      return
    }
    guard rate > 0, channels > 0 else { return }
    let signature = "\(f.codec)/\(rate)/\(channels)/\(cookie.base64EncodedString())"
    if signature != audioSignature {
      var asbd = AudioStreamBasicDescription(
        mSampleRate: rate, mFormatID: formatID, mFormatFlags: 0, mBytesPerPacket: 0,
        mFramesPerPacket: samples, mBytesPerFrame: 0, mChannelsPerFrame: channels,
        mBitsPerChannel: 0, mReserved: 0)
      let status = cookie.withUnsafeBytes {
        CMAudioFormatDescriptionCreate(
          allocator: nil, asbd: &asbd, layoutSize: 0, layout: nil, magicCookieSize: cookie.count,
          magicCookie: $0.baseAddress, extensions: nil, formatDescriptionOut: &audioFormat)
      }
      guard status == noErr else {
        note = "Cannot configure audio decoder (\(status))"
        return
      }
      audioSignature = signature
    }
    guard let audioFormat, let block = MediaSamples.block(payload) else { return }
    var description = AudioStreamPacketDescription(
      mStartOffset: 0, mVariableFramesInPacket: samples, mDataByteSize: UInt32(payload.count))
    var sample: CMSampleBuffer?
    let result = CMAudioSampleBufferCreateReadyWithPacketDescriptions(
      allocator: nil, dataBuffer: block, formatDescription: audioFormat, sampleCount: 1,
      presentationTimeStamp: time, packetDescriptions: &description, sampleBufferOut: &sample)
    if result == noErr, let sample, audio.isReadyForMoreMediaData { audio.enqueue(sample) }
  }
}
enum AnnexB {
  static func split(_ data: Data) -> [Data] {
    let b = [UInt8](data)
    var starts: [(Int, Int)] = []
    var i = 0
    while i + 2 < b.count {
      if b[i] == 0, b[i + 1] == 0 {
        if b[i + 2] == 1 {
          starts.append((i, 3))
          i += 3
          continue
        }
        if i + 3 < b.count, b[i + 2] == 0, b[i + 3] == 1 {
          starts.append((i, 4))
          i += 4
          continue
        }
      }
      i += 1
    }
    return starts.enumerated().compactMap { index, start in
      let end = index + 1 < starts.count ? starts[index + 1].0 : b.count
      let from = start.0 + start.1
      return from < end ? Data(b[from..<end]) : nil
    }
  }
}
enum MediaSamples {
  static func pcm(_ pcm: AVAudioPCMBuffer, time: CMTime) -> CMSampleBuffer? {
    let channels = Int(pcm.format.channelCount)
    let count = Int(pcm.frameLength)
    guard let pointers = pcm.floatChannelData, count > 0 else { return nil }
    var interleaved = [Float](repeating: 0, count: count * channels)
    for i in 0..<count { for c in 0..<channels { interleaved[i * channels + c] = pointers[c][i] } }
    let bytes = interleaved.withUnsafeBufferPointer { Data(buffer: $0) }
    guard let block = block(bytes) else { return nil }
    var asbd = AudioStreamBasicDescription(
      mSampleRate: pcm.format.sampleRate, mFormatID: kAudioFormatLinearPCM,
      mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
      mBytesPerPacket: UInt32(channels * 4), mFramesPerPacket: 1,
      mBytesPerFrame: UInt32(channels * 4), mChannelsPerFrame: UInt32(channels),
      mBitsPerChannel: 32, mReserved: 0)
    var description: CMAudioFormatDescription?
    guard
      CMAudioFormatDescriptionCreate(
        allocator: nil, asbd: &asbd, layoutSize: 0, layout: nil, magicCookieSize: 0,
        magicCookie: nil, extensions: nil, formatDescriptionOut: &description) == noErr,
      let description
    else { return nil }
    var timing = CMSampleTimingInfo(
      duration: CMTime(value: 1, timescale: Int32(pcm.format.sampleRate)),
      presentationTimeStamp: time, decodeTimeStamp: .invalid)
    var size = channels * 4
    var sample: CMSampleBuffer?
    guard
      CMSampleBufferCreateReady(
        allocator: nil, dataBuffer: block, formatDescription: description, sampleCount: count,
        sampleTimingEntryCount: 1, sampleTimingArray: &timing, sampleSizeEntryCount: 1,
        sampleSizeArray: &size, sampleBufferOut: &sample) == noErr
    else { return nil }
    return sample
  }
  static func opusSamples(_ packet: Data, rate: UInt32) -> UInt32 {
    guard let toc = packet.first else { return 0 }
    let config = Int(toc >> 3)
    let code = toc & 3
    let perFrame =
      config >= 16
      ? [120, 240, 480, 960][config & 3]
      : config >= 12 ? [480, 960][config & 1] : [480, 960, 1920, 2880][config & 3]
    let count = code == 0 ? 1 : code == 3 ? (packet.count > 1 ? Int(packet[1] & 63) : 0) : 2
    let samples = UInt32(perFrame * count) * rate / 48000
    return samples <= rate * 120 / 1000 ? samples : 0
  }
  static func opusCookie(_ packet: Data, sampleRate: UInt32, frames: UInt32, channels: UInt32)
    -> Data
  {
    // CoreAudio's packet-based Opus description (the same wire layout used by WebKit).
    let config = Int((packet.first ?? 0) >> 3)
    let bandwidth: UInt32
    switch config {
    case 0...3, 16...19: bandwidth = 1101
    case 4...7: bandwidth = 1102
    case 8...11, 20...23: bandwidth = 1103
    case 12...13, 24...27: bandwidth = 1104
    default: bandwidth = 1105
    }
    var data = Data()
    for word: UInt32 in [2049, sampleRate, frames, bandwidth, channels, 1, 0] {
      var value = word.bigEndian
      withUnsafeBytes(of: &value) { data.append(contentsOf: $0) }
    }
    return data
  }
  static func aacCookie(_ config: Data) -> Data {
    // CoreAudio expects an MPEG-4 ES descriptor, rather than a bare AudioSpecificConfig.
    var decoder = Data([0x40, 0x15])
    decoder.append(Data(repeating: 0, count: 11))
    decoder.append(contentsOf: [5, UInt8(config.count)])
    decoder.append(config)
    var es = Data([0, 0, 0, 4, UInt8(decoder.count)])
    es.append(decoder)
    es.append(contentsOf: [6, 1, 2])
    var cookie = Data([3, UInt8(es.count)])
    cookie.append(es)
    return cookie
  }
  static func block(_ payload: Data) -> CMBlockBuffer? {
    guard !payload.isEmpty else { return nil }
    var block: CMBlockBuffer?
    guard
      CMBlockBufferCreateWithMemoryBlock(
        allocator: nil, memoryBlock: nil, blockLength: payload.count, blockAllocator: nil,
        customBlockSource: nil, offsetToData: 0, dataLength: payload.count, flags: 0,
        blockBufferOut: &block) == noErr, let block
    else { return nil }
    let status = payload.withUnsafeBytes {
      CMBlockBufferReplaceDataBytes(
        with: $0.baseAddress!, blockBuffer: block, offsetIntoDestination: 0,
        dataLength: payload.count)
    }
    return status == noErr ? block : nil
  }
  static func make(_ payload: Data, format: CMFormatDescription, time: CMTime, duration: CMTime)
    -> CMSampleBuffer?
  {
    guard let block = block(payload) else { return nil }
    var timing = CMSampleTimingInfo(
      duration: duration, presentationTimeStamp: time, decodeTimeStamp: .invalid)
    var size = payload.count
    var sample: CMSampleBuffer?
    guard
      CMSampleBufferCreateReady(
        allocator: nil, dataBuffer: block, formatDescription: format, sampleCount: 1,
        sampleTimingEntryCount: 1, sampleTimingArray: &timing, sampleSizeEntryCount: 1,
        sampleSizeArray: &size, sampleBufferOut: &sample) == noErr
    else { return nil }
    return sample
  }
}
struct VideoSurface: UIViewRepresentable {
  let player: ReceiverPlayer
  final class Surface: UIView {
    var video: AVSampleBufferDisplayLayer?
    override func layoutSubviews() {
      super.layoutSubviews()
      video?.frame = bounds
    }
  }
  func makeUIView(context: Context) -> Surface {
    let view = Surface()
    view.backgroundColor = .black
    view.video = player.layer
    view.layer.addSublayer(player.layer)
    return view
  }
  func updateUIView(_ view: Surface, context: Context) { view.setNeedsLayout() }
  static func dismantleUIView(_ view: Surface, coordinator: ()) {
    if view.video?.superlayer === view.layer { view.video?.removeFromSuperlayer() }
  }
}
