import AVFoundation
import CoreImage
import ReplayKit
import SwiftUI
import VideoToolbox

struct EncoderSettings {
  var width = 640, height = 360, fps = 25.0, keyint = 2.0, videoBps = 300000, audioBps = 32000
  var opusFrames = 960
  var rateScale = 1.0
  var videoCodec = "h265", audioCodec = "aac", source = "camera", sound = "microphone", front = true
  var audioRate: Int {
    audioCodec == "aac" ? (audioBps < 16000 ? 12000 : audioBps < 32000 ? 24000 : 48000) : 48000
  }
  init(
    plan: JSON = .null, video: String = "h265", audio: String = "aac", source: String = "camera",
    sound: String = "microphone", front: Bool = true, resolution: String = "auto", fps: Double = 0,
    keyint: Double = 0, scale: Double = 1
  ) {
    let r = plan["recommended"]
    let frameMs = r["opus_frame_ms"].double
    opusFrames =
      [120, 240, 480, 960, 1920, 2880].contains(Int(frameMs * 48)) ? Int(frameMs * 48) : 960
    self.rateScale = scale
    width = r["width"].int > 0 ? r["width"].int : 640
    height = r["height"].int > 0 ? r["height"].int : 360
    if resolution != "auto" {
      let v = resolution.split(separator: "x").compactMap { Int($0) }
      if v.count == 2 {
        width = v[0]
        height = v[1]
      }
    }
    self.fps = fps > 0 ? fps : max(5, r["fps"].double)
    self.keyint = keyint > 0 ? keyint : max(1, r["keyint_s"].double)
    videoBps = max(8000, Int(plan["video_bps"].double * scale))
    audioBps = max(8000, plan["audio_bps"].int)
    videoCodec = video
    audioCodec = audio
    self.source = source
    self.sound = sound
    self.front = front
  }
}
final class Transmitter: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate,
  AVCaptureAudioDataOutputSampleBufferDelegate, @unchecked Sendable
{
  let capture = AVCaptureSession()
  private let queue = DispatchQueue(label: "org.plutosat.capture", qos: .userInitiated)
  private let context = CIContext(options: [.cacheIntermediates: false])
  private var compression: VTCompressionSession?
  private var converter: AVAudioConverter?
  private var converterFormat: AVAudioFormat?
  private var timer: DispatchSourceTimer?
  private var settings = EncoderSettings()
  private var active = false, onAir = false, forceKey = true
  private var pacer = FramePacer()
  private var videoSequence: UInt32 = 0, audioSequence: UInt32 = 0
  private var captureOrigin = 0.0
  private var audioStart: Double?, audioFrames: Int64 = 0
  private var frameIndex = 0, thin = 1
  private var target = 0, currentRate = 0, lastDropped = 0.0, adjustmentTime = 0.0
  private var encodedWindow: [(Double, Int)] = []
  private var overSince: Double?
  private var videoInFlight = 0
  var onPacket: ((Data) -> Void)?
  var onError: ((String) -> Void)?
  var onStats: ((String) -> Void)?
  var onPreview: ((CGImage) -> Void)?
  func start(_ options: EncoderSettings) async throws {
    await stop()
    if options.source == "camera" {
      guard await AVCaptureDevice.requestAccess(for: .video) else {
        throw StationError(message: "Camera permission is required. Enable it in iOS Settings.")
      }
    }
    if options.sound == "microphone" {
      guard await AVCaptureDevice.requestAccess(for: .audio) else {
        throw StationError(message: "Microphone permission is required. Enable it in iOS Settings.")
      }
    }
    try AudioSession.activate()
    try await withCheckedThrowingContinuation { (c: CheckedContinuation<Void, Error>) in
      queue.async { [self] in
        do {
          settings = options
          captureOrigin = CMClockGetTime(CMClockGetHostTimeClock()).seconds
          active = true
          forceKey = true
          pacer = FramePacer()
          videoSequence = 0
          audioSequence = 0
          audioStart = nil
          audioFrames = 0
          thin = 1
          frameIndex = 0
          encodedWindow = []
          overSince = nil
          videoInFlight = 0
          target = options.videoBps
          currentRate = target
          adjustmentTime = 0
          try setupEncoder()
          try setupCapture()
          c.resume()
        } catch {
          active = false
          cleanup()
          c.resume(throwing: error)
        }
      }
    }
    if options.source == "screen" {
      do {
        try await RPScreenRecorder.shared().startCapture { [weak self] sample, type, error in
          guard let self else { return }
          if let error {
            self.onError?(error.localizedDescription)
            return
          }
          self.queue.async {
            if type == .video, let pixel = CMSampleBufferGetImageBuffer(sample) {
              self.encode(pixel, time: CMSampleBufferGetPresentationTimeStamp(sample))
            }
          }
        }
      } catch {
        await stop()
        throw error
      }
    }
  }
  func stop() async {
    if RPScreenRecorder.shared().isRecording {
      await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
        RPScreenRecorder.shared().stopCapture { _ in c.resume() }
      }
    }
    await withCheckedContinuation { c in
      queue.async {
        self.active = false
        self.onAir = false
        self.cleanup()
        c.resume()
      }
    }
  }
  private func cleanup() {
    timer?.cancel()
    timer = nil
    if capture.isRunning { capture.stopRunning() }
    capture.beginConfiguration()
    capture.inputs.forEach { capture.removeInput($0) }
    capture.outputs.forEach { capture.removeOutput($0) }
    capture.commitConfiguration()
    if let compression { VTCompressionSessionInvalidate(compression) }
    compression = nil
    converter = nil
    converterFormat = nil
  }
  func setOnAir(_ value: Bool) {
    queue.async {
      self.onAir = value
      self.forceKey = true
      self.audioStart = nil
      self.audioFrames = 0
    }
  }
  func keyframe() { queue.async { self.forceKey = true } }
  func updateRate(plan: JSON, status: JSON) {
    queue.async { [self] in
      if plan["video_bps"].int > 0 { target = Int(plan["video_bps"].double * settings.rateScale) }
      let now = ProcessInfo.processInfo.systemUptime
      guard now - adjustmentTime >= 1, let compression else { return }
      adjustmentTime = now
      let drops = status["uplink"]["video_dropped"].double + status["mux"]["video_dropped"].double
      let queued = status["mux"]["queue_ms"].double
      let maximum = max(100, status["mux"]["queue_max_ms"].double)
      if drops > lastDropped || queued > maximum * 0.5 {
        currentRate = max(Int(Double(target) * 0.6), Int(Double(currentRate) * 0.85))
      } else {
        currentRate = min(target, Int(Double(currentRate) * 1.02) + 1)
      }
      lastDropped = drops
      encodedWindow.removeAll { now - $0.0 > 3 }
      let actual = encodedWindow.reduce(0) { $0 + $1.1 } * 8 / 3
      if actual > Int(Double(target) * 1.25) {
        if overSince == nil { overSince = now }
        if now - (overSince ?? now) > 3 {
          thin = min(4, thin * 2)
          overSince = now
          forceKey = true
        }
      } else {
        overSince = nil
        if actual < target / 2 { thin = max(1, thin / 2) }
      }
      VTSessionSetProperty(
        compression, key: kVTCompressionPropertyKey_AverageBitRate, value: currentRate as CFNumber)
      onStats?(
        "\(bitrate(Double(actual))) · \(String(format: "%.1f", settings.fps / Double(thin))) fps · target \(bitrate(Double(currentRate)))"
      )
    }
  }
  private func setupEncoder() throws {
    let codec = settings.videoCodec == "h264" ? kCMVideoCodecType_H264 : kCMVideoCodecType_HEVC
    let status = VTCompressionSessionCreate(
      allocator: nil, width: Int32(settings.width), height: Int32(settings.height),
      codecType: codec, encoderSpecification: nil,
      imageBufferAttributes: [
        kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA,
        kCVPixelBufferWidthKey: settings.width, kCVPixelBufferHeightKey: settings.height,
        kCVPixelBufferIOSurfacePropertiesKey: [:],
      ] as CFDictionary, compressedDataAllocator: nil,
      outputCallback: { ref, _, status, _, sample in
        guard let ref else { return }
        let owner = Unmanaged<Transmitter>.fromOpaque(ref).takeUnretainedValue()
        owner.queue.async {
          owner.videoInFlight = max(0, owner.videoInFlight - 1)
          if status == noErr, let sample {
            owner.encodedVideo(sample)
          } else if status != noErr {
            owner.onError?("Video encoder failed (\(status))")
          }
        }
      }, refcon: Unmanaged.passUnretained(self).toOpaque(), compressionSessionOut: &compression)
    guard status == noErr, let compression else {
      throw StationError(
        message: "This device cannot encode \(settings.videoCodec) (\(status)). Try H.264.")
    }
    let properties: [CFString: Any] = [
      kVTCompressionPropertyKey_RealTime: true,
      kVTCompressionPropertyKey_AllowFrameReordering: false,
      kVTCompressionPropertyKey_MaxFrameDelayCount: 1,
      kVTCompressionPropertyKey_AverageBitRate: settings.videoBps,
      kVTCompressionPropertyKey_ExpectedFrameRate: settings.fps,
      kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration: settings.keyint,
      kVTCompressionPropertyKey_ProfileLevel: settings.videoCodec == "h264"
        ? kVTProfileLevel_H264_Main_AutoLevel : kVTProfileLevel_HEVC_Main_AutoLevel,
    ]
    var supported: CFDictionary?
    VTSessionCopySupportedPropertyDictionary(
      compression, supportedPropertyDictionaryOut: &supported)
    let keys = supported as? [String: Any]
    for (key, value) in properties where keys == nil || keys?[key as String] != nil {
      VTSessionSetProperty(compression, key: key, value: value as CFTypeRef)
    }
    guard VTCompressionSessionPrepareToEncodeFrames(compression) == noErr else {
      throw StationError(message: "Unable to prepare the video encoder")
    }
  }
  private func setupCapture() throws {
    capture.beginConfiguration()
    defer { capture.commitConfiguration() }
    capture.sessionPreset = .hd1280x720
    capture.automaticallyConfiguresApplicationAudioSession = false
    if settings.source == "camera" {
      guard
        let device = AVCaptureDevice.default(
          .builtInWideAngleCamera, for: .video, position: settings.front ? .front : .back)
      else {
        throw StationError(message: "No camera available; select Test pattern in the simulator.")
      }
      let input = try AVCaptureDeviceInput(device: device)
      guard capture.canAddInput(input) else { throw StationError(message: "Camera is busy") }
      capture.addInput(input)
      let video = AVCaptureVideoDataOutput()
      video.alwaysDiscardsLateVideoFrames = true
      video.videoSettings = [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA]
      video.setSampleBufferDelegate(self, queue: queue)
      guard capture.canAddOutput(video) else {
        throw StationError(message: "Camera output unavailable")
      }
      capture.addOutput(video)
      if let c = video.connection(with: .video), c.isVideoRotationAngleSupported(90) {
        c.videoRotationAngle = 90
      }
    }
    if settings.sound == "microphone", let device = AVCaptureDevice.default(for: .audio) {
      let input = try AVCaptureDeviceInput(device: device)
      guard capture.canAddInput(input) else { throw StationError(message: "Microphone is busy") }
      capture.addInput(input)
      let audio = AVCaptureAudioDataOutput()
      audio.setSampleBufferDelegate(self, queue: queue)
      guard capture.canAddOutput(audio) else {
        throw StationError(message: "Microphone output unavailable")
      }
      capture.addOutput(audio)
    }
    queue.async { if !self.capture.inputs.isEmpty { self.capture.startRunning() } }
    if settings.source == "pattern" || settings.sound == "tone" {
      let t = DispatchSource.makeTimerSource(queue: queue)
      t.schedule(deadline: .now(), repeating: .milliseconds(20))
      t.setEventHandler { [weak self] in self?.testTick() }
      timer = t
      t.resume()
    }
  }
  func captureOutput(
    _ output: AVCaptureOutput, didOutput sampleBuffer: CMSampleBuffer,
    from connection: AVCaptureConnection
  ) {
    guard active else { return }
    if let pixel = CMSampleBufferGetImageBuffer(sampleBuffer) {
      encode(pixel, time: CMSampleBufferGetPresentationTimeStamp(sampleBuffer))
    } else if settings.sound == "microphone" {
      encodeAudio(sampleBuffer)
    }
  }
  private func encode(_ pixel: CVPixelBuffer, time: CMTime) {
    guard active else { return }
    let seconds = time.seconds
    guard pacer.accept(time: seconds, fps: settings.fps) else { return }
    frameIndex += 1
    if frameIndex % 20 == 0 {
      onStats?(
        "\(settings.width) × \(settings.height) · \(String(format: "%.1f", settings.fps / Double(thin))) fps · \(bitrate(Double(currentRate)))"
      )
    }
    let image = CIImage(cvPixelBuffer: pixel)
    let rect = CGRect(x: 0, y: 0, width: settings.width, height: settings.height)
    let scale = min(rect.width / image.extent.width, rect.height / image.extent.height)
    let sized = image.transformed(by: CGAffineTransform(scaleX: scale, y: scale))
    let positioned = sized.transformed(
      by: CGAffineTransform(
        translationX: (rect.width - sized.extent.width) / 2,
        y: (rect.height - sized.extent.height) / 2))
    let frame = positioned.composited(over: CIImage(color: .black).cropped(to: rect))
    if frameIndex % max(1, Int(settings.fps / 10)) == 0 {
      let preview = settings.source == "camera" ? image : frame
      let scale = min(1, 480 / max(preview.extent.width, preview.extent.height))
      let small = preview.transformed(by: CGAffineTransform(scaleX: scale, y: scale))
      if let image = context.createCGImage(small, from: small.extent) { onPreview?(image) }
    }
    guard onAir, frameIndex % thin == 0, videoInFlight < 4, let compression else { return }
    var target: CVPixelBuffer?
    let result: CVReturn
    if let pool = VTCompressionSessionGetPixelBufferPool(compression) {
      result = CVPixelBufferPoolCreatePixelBuffer(nil, pool, &target)
    } else {
      result = CVPixelBufferCreate(
        nil, settings.width, settings.height, kCVPixelFormatType_32BGRA,
        [kCVPixelBufferIOSurfacePropertiesKey: [:]] as CFDictionary, &target)
    }
    guard result == kCVReturnSuccess, let target else {
      onError?("Cannot allocate a video frame (\(result))")
      return
    }
    context.render(frame, to: target)
    let props: CFDictionary? =
      forceKey ? [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary : nil
    forceKey = false
    videoInFlight += 1
    let status = VTCompressionSessionEncodeFrame(
      compression, imageBuffer: target, presentationTimeStamp: time,
      duration: CMTime(seconds: Double(thin) / settings.fps, preferredTimescale: 1_000_000),
      frameProperties: props, sourceFrameRefcon: nil, infoFlagsOut: nil)
    if status != noErr {
      videoInFlight -= 1
      onError?("Video encoding failed (\(status))")
    } else {  // A hardware implementation may retain frames despite real-time/no-reorder hints.
      // Drain through this timestamp so low-rate channels cannot stall the bounded queue.
      VTCompressionSessionCompleteFrames(compression, untilPresentationTimeStamp: time)
    }
  }
  private func encodedVideo(_ sample: CMSampleBuffer) {
    guard active, onAir else { return }
    guard let block = CMSampleBufferGetDataBuffer(sample),
      let format = CMSampleBufferGetFormatDescription(sample)
    else {
      onError?("Video encoder returned no encoded data")
      return
    }
    let attachments =
      CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false)
      as? [[CFString: Any]]
    let key = !(attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool ?? false)
    var payload = Data()
    if key {
      var count = 0
      var length: Int32 = 0
      if settings.videoCodec == "h264" {
        CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
          format, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil,
          parameterSetCountOut: &count, nalUnitHeaderLengthOut: &length)
      } else {
        CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
          format, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil,
          parameterSetCountOut: &count, nalUnitHeaderLengthOut: &length)
      }
      for index in 0..<count {
        var pointer: UnsafePointer<UInt8>?
        var size = 0
        if settings.videoCodec == "h264" {
          CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            format, parameterSetIndex: index, parameterSetPointerOut: &pointer,
            parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil)
        } else {
          CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
            format, parameterSetIndex: index, parameterSetPointerOut: &pointer,
            parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil)
        }
        if let pointer {
          payload.append(contentsOf: [0, 0, 0, 1])
          payload.append(pointer, count: size)
        }
      }
    }
    let size = CMBlockBufferGetDataLength(block)
    var bytes = Data(count: size)
    let result = bytes.withUnsafeMutableBytes {
      CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: size, destination: $0.baseAddress!)
    }
    guard result == noErr else { return }
    var offset = 0
    while offset + 4 <= bytes.count {
      let n = Int(
        UInt32(
          bigEndian: bytes.withUnsafeBytes {
            $0.loadUnaligned(fromByteOffset: offset, as: UInt32.self)
          }))
      offset += 4
      guard n > 0, offset + n <= bytes.count else { break }
      payload.append(contentsOf: [0, 0, 0, 1])
      payload.append(bytes.subdata(in: offset..<offset + n))
      offset += n
    }
    videoSequence &+= 1
    encodedWindow.append((ProcessInfo.processInfo.systemUptime, payload.count))
    let pts = Int64(max(0, sample.presentationTimeStamp.seconds - captureOrigin) * 1e6)
    onPacket?(
      Frame.uplink(
        kind: 16, codec: settings.videoCodec == "h264" ? 1 : 2, sequence: videoSequence, pts: pts,
        duration: UInt32(1e6 * Double(thin) / settings.fps), key: key, payload: payload))
  }
  private func encodeAudio(_ sample: CMSampleBuffer) {
    guard onAir, settings.audioCodec != "none", let desc = sample.formatDescription,
      let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(desc),
      let format = AVAudioFormat(streamDescription: asbd),
      let pcm = AVAudioPCMBuffer(
        pcmFormat: format, frameCapacity: AVAudioFrameCount(sample.numSamples))
    else { return }
    pcm.frameLength = AVAudioFrameCount(sample.numSamples)
    guard
      CMSampleBufferCopyPCMDataIntoAudioBufferList(
        sample, at: 0, frameCount: Int32(sample.numSamples), into: pcm.mutableAudioBufferList)
        == noErr
    else { return }
    compressAudio(pcm, time: sample.presentationTimeStamp.seconds)
  }
  private func compressAudio(_ pcm: AVAudioPCMBuffer, time: Double) {
    guard active, onAir, settings.audioCodec != "none" else { return }
    if converter == nil || converterFormat != pcm.format {
      let id = settings.audioCodec == "opus" ? kAudioFormatOpus : kAudioFormatMPEG4AAC
      var asbd = AudioStreamBasicDescription(
        mSampleRate: Double(settings.audioRate), mFormatID: id,
        mFormatFlags: settings.audioCodec == "opus" ? 0 : UInt32(MPEG4ObjectID.AAC_LC.rawValue),
        mBytesPerPacket: 0,
        mFramesPerPacket: settings.audioCodec == "opus" ? UInt32(settings.opusFrames) : 1024,
        mBytesPerFrame: 0, mChannelsPerFrame: 1, mBitsPerChannel: 0, mReserved: 0)
      guard let output = AVAudioFormat(streamDescription: &asbd),
        let c = AVAudioConverter(from: pcm.format, to: output)
      else {
        onError?("Audio encoder unavailable. Select AAC or silence.")
        return
      }
      c.bitRate = settings.audioBps
      converter = c
      converterFormat = pcm.format
    }
    guard let converter else { return }
    if audioStart == nil {
      audioStart = time
      audioFrames = 0
    }
    let output = AVAudioCompressedBuffer(
      format: converter.outputFormat, packetCapacity: 8,
      maximumPacketSize: max(4096, converter.maximumOutputPacketSize))
    var supplied = false
    var error: NSError?
    let status = converter.convert(to: output, error: &error) { _, state in
      if supplied {
        state.pointee = .noDataNow
        return nil
      }
      supplied = true
      state.pointee = .haveData
      return pcm
    }
    if status == .error {
      onError?(error?.localizedDescription ?? "Audio encoding failed")
      return
    }
    for i in 0..<Int(output.packetCount) {
      guard let p = output.packetDescriptions?[i] else { continue }
      let payload = Data(
        bytes: output.data.advanced(by: Int(p.mStartOffset)), count: Int(p.mDataByteSize))
      let frames: Int64 = settings.audioCodec == "opus" ? Int64(settings.opusFrames) : 1024
      let pts =
        Int64(max(0, (audioStart ?? time) - captureOrigin) * 1e6) + audioFrames * 1_000_000
        / Int64(settings.audioRate)
      audioFrames += frames
      audioSequence &+= 1
      var bytes = payload
      if settings.audioCodec == "aac" {  // ADTS: AAC-LC, 48 kHz, mono.
        let len = payload.count + 7
        let index: UInt8 = settings.audioRate == 48000 ? 3 : settings.audioRate == 24000 ? 6 : 9
        bytes = Data([
          0xff, 0xf1, 0x40 | (index << 2), 0x40 | UInt8((len >> 11) & 3), UInt8((len >> 3) & 255),
          UInt8((len & 7) << 5) | 0x1f, 0xfc,
        ])
        bytes.append(payload)
      }
      onPacket?(
        Frame.uplink(
          kind: 17, codec: settings.audioCodec == "opus" ? 19 : 16, sequence: audioSequence,
          pts: pts, duration: UInt32(frames * 1_000_000 / Int64(settings.audioRate)), key: true,
          payload: bytes))
    }
  }
  private func testTick() {
    guard active else { return }
    let t = CMClockGetTime(CMClockGetHostTimeClock())
    if settings.source == "pattern" {
      var pixel: CVPixelBuffer?
      let result = CVPixelBufferCreate(
        nil, settings.width, settings.height, kCVPixelFormatType_32BGRA,
        [kCVPixelBufferIOSurfacePropertiesKey: [:]] as CFDictionary, &pixel)
      if result != kCVReturnSuccess { onError?("Test pattern allocation failed (\(result))") }
      if let pixel {
        let colors: [CIColor] = [
          .white, CIColor(red: 1, green: 1, blue: 0), CIColor(red: 0, green: 1, blue: 1), .green,
          CIColor(red: 1, green: 0, blue: 1), .red, .blue,
        ]
        var image = CIImage(color: .black).cropped(
          to: CGRect(x: 0, y: 0, width: settings.width, height: settings.height))
        for (i, color) in colors.enumerated() {
          image = CIImage(color: color).cropped(
            to: CGRect(
              x: Double(i) * Double(settings.width) / 7, y: 0,
              width: Double(settings.width) / 7 + 1, height: Double(settings.height))
          ).composited(over: image)
        }
        let bar = CGRect(
          x: t.seconds.truncatingRemainder(dividingBy: 4) / 4 * Double(settings.width), y: 0,
          width: 6, height: Double(settings.height))
        image = CIImage(color: .black).cropped(to: bar).composited(over: image)
        context.render(image, to: pixel)
        encode(pixel, time: t)
      }
    }
    if settings.sound == "tone",
      let format = AVAudioFormat(standardFormatWithSampleRate: 48000, channels: 1),
      let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 960)
    {
      buffer.frameLength = 960
      for i in 0..<960 {
        let s = t.seconds + Double(i) / 48000
        buffer.floatChannelData![0][i] =
          s.truncatingRemainder(dividingBy: 1) < 0.1 ? Float(sin(2 * .pi * 1000 * s) * 0.2) : 0
      }
      compressAudio(buffer, time: t.seconds)
    }
  }
}
