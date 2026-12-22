import CompanionTypes
import CoreGraphics
import Foundation
import ImageIO
#if os(iOS)
import CoreImage
import CoreVideo
import Metal
import MetalKit
import OpenCineApple
import OpenCineMedia
#endif

#if os(iOS)
private final class OpenCineFramePipeline: @unchecked Sendable {
  private let decodeQueue = DispatchQueue(label: "com.fujimod.companion.liveview.decode", qos: .userInteractive)
  private let lock = NSLock()
  private let decoder = JPEGPixelBufferDecoder(logSubsystem: "com.fujimod.companion")
  private let assistEngine = MonitorAssistEngine()

  let device: MTLDevice?
  let baker: MonitorFrameBaker?
  let presenter: MonitorMetalPicturePresenter?

  private weak var metalView: MTKView?
  private var drawableSize: CGSize = .zero
  private var pendingJPEG: Data?
  private var decoding = false
  private var latestBuffer: CVPixelBuffer?
  private var latestImage: CIImage?
  private var lastWaveformTime: CFTimeInterval = 0
  private var currentPolicy: MonitorAssistPolicy = {
    var policy = MonitorAssistPolicy()
    policy.waveform = true
    policy.trafficLights = true
    policy.histogram = true
    return policy
  }()

  init() {
    let mtlDevice = MTLCreateSystemDefaultDevice()
    self.device = mtlDevice
    if let mtlDevice {
      let frameBaker = MonitorFrameBaker(
        device: mtlDevice,
        workingSpace: .unmanagedEncodedCodes,
        scheduling: .overlapGPUWork,
        unavailableTarget: .retainLatest
      )
      self.baker = frameBaker
      self.presenter = MonitorMetalPicturePresenter(
        device: mtlDevice,
        baker: frameBaker,
        logSubsystem: "com.fujimod.companion"
      )
    } else {
      self.baker = nil
      self.presenter = nil
    }
    var warm = MonitorAssistPolicy()
    warm.image.falseColor = true
    assistEngine.updatePolicy(effects: warm, transfer: .rec709)
    assistEngine.updatePolicy(effects: currentPolicy, transfer: .rec709)

    presenter?.onDrawableSizeChanged = { [weak self] size in
      self?.updateDrawableSize(size)
    }
  }

  @MainActor func attach(_ view: MTKView) {
    lock.lock()
    metalView = view
    let size = view.drawableSize
    if size.width > 0, size.height > 0 {
      drawableSize = size
    }
    let image = latestImage
    lock.unlock()

    if let presenter {
      view.device = presenter.device
      presenter.attach(view)
      presenter.configureDisplay(view)
      if size.width > 0, size.height > 0 {
        presenter.noteDrawableSize(size)
      }
    }
    if let image, size.width > 0, size.height > 0 {
      bakeAndPresent(image: image, drawableSize: size)
    }
  }

  func updateDrawableSize(_ size: CGSize) {
    guard size.width > 0, size.height > 0 else { return }
    lock.lock()
    drawableSize = size
    let image = latestImage
    lock.unlock()
    if let image {
      bakeAndPresent(image: image, drawableSize: size)
    }
  }

  func updatePolicy(
    _ policy: MonitorAssistPolicy,
    deliver: @escaping @Sendable (CGFloat?, ScopeAssistBundle?, CGImage?) -> Void
  ) {
    lock.lock()
    currentPolicy = policy
    let buffer = latestBuffer
    lock.unlock()
    assistEngine.updatePolicy(effects: policy, transfer: .rec709)
    if let buffer {
      process(buffer, policy: policy, remainingWarmRetries: policy.image.falseColor ? 4 : 0, forceWaveform: true, deliver: deliver)
      if policy.image.falseColor {
        decodeQueue.asyncAfter(deadline: .now() + .milliseconds(600)) { [weak self] in
          guard let self else { return }
          self.lock.lock()
          let current = self.currentPolicy
          let latest = self.latestBuffer
          self.lock.unlock()
          if current.image.falseColor, let latest {
            self.process(latest, policy: current, remainingWarmRetries: 0, forceWaveform: false, deliver: deliver)
          }
        }
      }
    }
  }

  func submitJPEG(
    _ jpeg: Data,
    deliver: @escaping @Sendable (CGFloat?, ScopeAssistBundle?, CGImage?) -> Void
  ) {
    lock.lock()
    pendingJPEG = jpeg
    let shouldStart = !decoding
    if shouldStart { decoding = true }
    lock.unlock()
    guard shouldStart else { return }
    decodeQueue.async { [weak self] in
      self?.drain(deliver: deliver)
    }
  }

  func submitPixelBuffer(
    _ buffer: CVPixelBuffer,
    deliver: @escaping @Sendable (CGFloat?, ScopeAssistBundle?, CGImage?) -> Void
  ) {
    lock.lock()
    latestBuffer = buffer
    let policy = currentPolicy
    lock.unlock()
    process(buffer, policy: policy, remainingWarmRetries: policy.image.falseColor ? 4 : 0, forceWaveform: false, deliver: deliver)
  }

  func clear() {
    lock.lock()
    pendingJPEG = nil
    latestBuffer = nil
    latestImage = nil
    lock.unlock()
    baker?.reset()
  }

  private func drain(deliver: @escaping @Sendable (CGFloat?, ScopeAssistBundle?, CGImage?) -> Void) {
    while true {
      lock.lock()
      let next = pendingJPEG
      pendingJPEG = nil
      let policy = currentPolicy
      if next == nil {
        decoding = false
        lock.unlock()
        return
      }
      lock.unlock()

      guard let data = next else { continue }
      if let buffer = decoder.decode(data) {
        lock.lock()
        latestBuffer = buffer
        lock.unlock()
        process(buffer, policy: policy, remainingWarmRetries: 0, forceWaveform: false, deliver: deliver)
      } else if let source = CGImageSourceCreateWithData(data as CFData, nil),
                let cgImage = CGImageSourceCreateImageAtIndex(source, 0, nil),
                let buffer = Self.makePixelBuffer(from: cgImage)
      {
        lock.lock()
        latestBuffer = buffer
        lock.unlock()
        process(buffer, policy: policy, remainingWarmRetries: 0, forceWaveform: false, deliver: deliver)
      }
    }
  }

  private func process(
    _ buffer: CVPixelBuffer,
    policy: MonitorAssistPolicy,
    remainingWarmRetries: Int,
    forceWaveform: Bool,
    deliver: @escaping @Sendable (CGFloat?, ScopeAssistBundle?, CGImage?) -> Void
  ) {
    let waveformImage: CGImage?
    if policy.waveform {
      let now = CACurrentMediaTime()
      lock.lock()
      let shouldSample = forceWaveform || (now - lastWaveformTime) >= 0.08
      if shouldSample { lastWaveformTime = now }
      lock.unlock()
      waveformImage = shouldSample ? Self.renderWaveformImage(from: buffer) : nil
    } else {
      waveformImage = nil
    }
    assistEngine.updatePolicy(effects: policy, transfer: .rec709)
    assistEngine.submit(buffer, effects: nil, transfer: nil) { [weak self] result in
      guard let self else { return }
      guard result.shouldPresent else {
        deliver(nil, result.bundle, waveformImage)
        return
      }
      if policy.image.falseColor && result.overlayOnly && result.output.extent.isEmpty && remainingWarmRetries > 0 {
        self.decodeQueue.asyncAfter(deadline: .now() + .milliseconds(150)) { [weak self] in
          guard let self else { return }
          self.lock.lock()
          let current = self.currentPolicy
          let latest = self.latestBuffer
          self.lock.unlock()
          if current.image.falseColor, let latest {
            self.process(latest, policy: current, remainingWarmRetries: remainingWarmRetries - 1, forceWaveform: false, deliver: deliver)
          }
        }
        return
      }

      let base = CIImage(cvPixelBuffer: result.source, options: [.colorSpace: NSNull()])
      let aspect: CGFloat? = base.extent.height > 0 ? base.extent.width / base.extent.height : nil
      let imageToRender: CIImage
      if result.needsGPU && !result.output.extent.isEmpty {
        if result.overlayOnly {
          let overlay: CIImage
          if result.output.extent != base.extent, result.output.extent.width > 0, result.output.extent.height > 0 {
            let sx = base.extent.width / result.output.extent.width
            let sy = base.extent.height / result.output.extent.height
            overlay = result.output.transformed(by: CGAffineTransform(scaleX: sx, y: sy))
          } else {
            overlay = result.output
          }
          imageToRender = overlay.composited(over: base)
        } else {
          imageToRender = result.output
        }
      } else {
        imageToRender = base
      }

      self.lock.lock()
      self.latestImage = imageToRender
      let targetSize = self.drawableSize
      self.lock.unlock()

      if targetSize.width > 0, targetSize.height > 0 {
        self.bakeAndPresent(image: imageToRender, drawableSize: targetSize)
      }
      deliver(aspect, result.bundle, waveformImage)
    }
  }

  /// Accumulate a continuous 256×128 luma waveform trace directly from the pixel buffer
  /// so both portrait and large landscape waveform panels read as a smooth trace with no gaps.
  private static func renderWaveformImage(from buffer: CVPixelBuffer) -> CGImage? {
    CVPixelBufferLockBaseAddress(buffer, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }

    let format = CVPixelBufferGetPixelFormatType(buffer)
    let cols = 256
    let bins = 128
    var grid = [UInt16](repeating: 0, count: cols * bins)

    if format == kCVPixelFormatType_32BGRA || format == kCVPixelFormatType_32ARGB {
      guard let base = CVPixelBufferGetBaseAddress(buffer) else { return nil }
      let w = CVPixelBufferGetWidth(buffer)
      let h = CVPixelBufferGetHeight(buffer)
      guard w > 0, h > 0 else { return nil }
      let bpr = CVPixelBufferGetBytesPerRow(buffer)
      let ptr = base.assumingMemoryBound(to: UInt8.self)
      let rowStep = max(1, h / 180)
      let xStep = max(1, w / (cols * 2))
      let isBGRA = (format == kCVPixelFormatType_32BGRA)
      var y = 0
      while y < h {
        let rowPtr = ptr.advanced(by: y * bpr)
        var x = 0
        while x < w {
          let px = x * 4
          let r: Int
          let g: Int
          let b: Int
          if isBGRA {
            b = Int(rowPtr[px])
            g = Int(rowPtr[px + 1])
            r = Int(rowPtr[px + 2])
          } else {
            r = Int(rowPtr[px + 1])
            g = Int(rowPtr[px + 2])
            b = Int(rowPtr[px + 3])
          }
          // Rec.709 luma (0..255)
          let luma = (54 * r + 183 * g + 19 * b) >> 8
          let bin = min(bins - 1, max(0, (luma * (bins - 1)) / 255))
          let col = min(cols - 1, (x * cols) / w)
          let idx = (bins - 1 - bin) * cols + col
          grid[idx] = grid[idx] &+ 1
          x += xStep
        }
        y += rowStep
      }
    } else if CVPixelBufferIsPlanar(buffer), CVPixelBufferGetPlaneCount(buffer) >= 1,
              let base = CVPixelBufferGetBaseAddressOfPlane(buffer, 0)
    {
      let w = CVPixelBufferGetWidthOfPlane(buffer, 0)
      let h = CVPixelBufferGetHeightOfPlane(buffer, 0)
      guard w > 0, h > 0 else { return nil }
      let bpr = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0)
      let ptr = base.assumingMemoryBound(to: UInt8.self)
      let rowStep = max(1, h / 180)
      let xStep = max(1, w / (cols * 2))
      var y = 0
      while y < h {
        let rowPtr = ptr.advanced(by: y * bpr)
        var x = 0
        while x < w {
          let luma = Int(rowPtr[x])
          let bin = min(bins - 1, max(0, (luma * (bins - 1)) / 255))
          let col = min(cols - 1, (x * cols) / w)
          let idx = (bins - 1 - bin) * cols + col
          grid[idx] = grid[idx] &+ 1
          x += xStep
        }
        y += rowStep
      }
    } else {
      return nil
    }

    var rgba = [UInt8](repeating: 0, count: cols * bins * 4)
    for c in 0..<cols {
      var colPeak: UInt16 = 1
      for r in 0..<bins {
        let v = grid[r * cols + c]
        if v > colPeak { colPeak = v }
      }
      let norm = max(6.0, Double(colPeak) * 0.65)
      for r in 0..<bins {
        let count = grid[r * cols + c]
        guard count > 0 else { continue }
        let t = min(1.0, pow(Double(count) / norm, 0.55))
        let px = (r * cols + c) * 4
        // Broadcast phosphor green-white trace
        let alpha = UInt8(min(255.0, max(42.0, t * 255.0)))
        rgba[px] = UInt8(min(255.0, 150.0 + t * 105.0))     // R
        rgba[px + 1] = UInt8(min(255.0, 225.0 + t * 30.0))  // G
        rgba[px + 2] = UInt8(min(255.0, 175.0 + t * 80.0))  // B
        rgba[px + 3] = alpha
      }
    }

    let data = Data(rgba)
    guard let provider = CGDataProvider(data: data as CFData) else { return nil }
    return CGImage(
      width: cols,
      height: bins,
      bitsPerComponent: 8,
      bitsPerPixel: 32,
      bytesPerRow: cols * 4,
      space: CGColorSpaceCreateDeviceRGB(),
      bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.last.rawValue),
      provider: provider,
      decode: nil,
      shouldInterpolate: true,
      intent: .defaultIntent
    )
  }

  private func bakeAndPresent(image: CIImage, drawableSize: CGSize) {
    guard let baker, drawableSize.width > 0, drawableSize.height > 0 else { return }
    baker.scheduleBake(
      image: image,
      drawableSize: drawableSize,
      pixelFormat: MonitorPresentationOptions.bakePixelFormat,
      unmanaged: true,
      overlay: false
    ) { [weak self] in
      DispatchQueue.main.async {
        guard let self else { return }
        self.lock.lock()
        let view = self.metalView
        self.lock.unlock()
        view?.setNeedsDisplay()
      }
    }
  }

  static func makePixelBuffer(from cgImage: CGImage) -> CVPixelBuffer? {
    let width = cgImage.width
    let height = cgImage.height
    let attrs: [CFString: Any] = [
      kCVPixelBufferCGImageCompatibilityKey: true,
      kCVPixelBufferCGBitmapContextCompatibilityKey: true,
      kCVPixelBufferMetalCompatibilityKey: true,
    ]
    var pixelBuffer: CVPixelBuffer?
    let status = CVPixelBufferCreate(
      kCFAllocatorDefault,
      width,
      height,
      kCVPixelFormatType_32BGRA,
      attrs as CFDictionary,
      &pixelBuffer
    )
    guard status == kCVReturnSuccess, let buffer = pixelBuffer else { return nil }
    CVPixelBufferLockBaseAddress(buffer, [])
    defer { CVPixelBufferUnlockBaseAddress(buffer, []) }
    guard let base = CVPixelBufferGetBaseAddress(buffer),
          let context = CGContext(
            data: base,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: CVPixelBufferGetBytesPerRow(buffer),
            space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
          )
    else { return nil }
    context.draw(cgImage, in: CGRect(x: 0, y: 0, width: width, height: height))
    return buffer
  }
}

/// Coalesces live MJPEG frames through OpenCineApple's VideoToolbox decoder,
/// Metal assist/scope engine, and MonitorMetalPicturePresenter.
@MainActor final class LiveFrameBuffer: ObservableObject {
  @Published private(set) var hasFrame = false
  @Published private(set) var sourceAspect: CGFloat = 3.0 / 2.0
  @Published private(set) var scopeBundle = ScopeAssistBundle.empty
  @Published private(set) var scopeRevision: UInt64 = 0
  @Published private(set) var waveformImage: CGImage?
  /// Live frames per second, smoothed over recent frames; nil until two frames arrive.
  @Published private(set) var frameRate: Double?
  private var lastFrameTime: CFTimeInterval?
  @Published var policy: MonitorAssistPolicy = {
    var p = MonitorAssistPolicy()
    p.waveform = true
    p.trafficLights = true
    p.histogram = true
    return p
  }() {
    didSet {
      guard oldValue != policy else { return }
      pipeline.updatePolicy(policy) { [weak self] aspect, bundle, waveform in
        Task { @MainActor [weak self] in
          self?.apply(aspect: aspect, bundle: bundle, waveform: waveform)
        }
      }
    }
  }

  private let pipeline = OpenCineFramePipeline()

  func attachMetalView(_ view: MTKView) {
    pipeline.attach(view)
  }

  nonisolated func submit(_ jpeg: Data) {
    let arrival = CACurrentMediaTime()
    Task { @MainActor [weak self] in self?.measureFrame(at: arrival) }
    pipeline.submitJPEG(jpeg) { [weak self] aspect, bundle, waveform in
      Task { @MainActor [weak self] in
        self?.apply(aspect: aspect, bundle: bundle, waveform: waveform)
      }
    }
  }

  #if DEBUG
  private var loadedStudioSample = false
  private var studioFeed: Timer?

  func loadStudioSampleIfNeeded() {
    guard !hasFrame, !loadedStudioSample else { return }
    loadedStudioSample = true
    let customPath = Self.studioSampleArgument()
    let url: URL? =
      customPath.map { URL(fileURLWithPath: $0) }
      ?? Bundle.main.url(forResource: "default-scene", withExtension: "png", subdirectory: "Studio")
      ?? Bundle.main.url(forResource: "15", withExtension: "webp", subdirectory: "Studio")
    guard let url,
          let source = CGImageSourceCreateWithURL(url as CFURL, nil),
          let cgImage = CGImageSourceCreateImageAtIndex(source, 0, nil),
          let buffer = OpenCineFramePipeline.makePixelBuffer(from: cgImage)
    else { return }
    let aspect = CGFloat(cgImage.width) / max(CGFloat(cgImage.height), 1)
    // Design Studio repeats the sample as a 24 fps feed, so scopes, trails and the frame
    // rate behave as they do with a camera.
    studioFeed = Timer.scheduledTimer(withTimeInterval: 1.0 / 24.0, repeats: true) { [weak self] _ in
      Task { @MainActor [weak self] in
        guard let self else { return }
        self.measureFrame(at: CACurrentMediaTime())
        self.pipeline.submitPixelBuffer(buffer) { [weak self] decoded, bundle, waveform in
          Task { @MainActor [weak self] in
            self?.apply(aspect: decoded ?? aspect, bundle: bundle, waveform: waveform)
          }
        }
      }
    }
    studioFeed?.fire()
  }

  private static func studioSampleArgument() -> String? {
    let args = ProcessInfo.processInfo.arguments
    guard let index = args.firstIndex(of: "-StudioSample"), args.indices.contains(index + 1) else {
      return nil
    }
    return args[index + 1]
  }
  #endif

  private func measureFrame(at time: CFTimeInterval) {
    defer { lastFrameTime = time }
    guard let last = lastFrameTime, time > last, time - last < 2 else { return }
    let instant = 1 / (time - last)
    frameRate = frameRate.map { $0 * 0.9 + instant * 0.1 } ?? instant
  }

  func clear() {
    #if DEBUG
    studioFeed?.invalidate()
    studioFeed = nil
    loadedStudioSample = false
    #endif
    pipeline.clear()
    frameRate = nil
    lastFrameTime = nil
    hasFrame = false
    waveformImage = nil
    scopeBundle = .empty
    scopeRevision = 0
  }

  private func apply(aspect: CGFloat?, bundle: ScopeAssistBundle?, waveform: CGImage?) {
    if let aspect, aspect.isFinite, aspect > 0 {
      self.sourceAspect = aspect
      self.hasFrame = true
    }
    if let waveform {
      self.waveformImage = waveform
    }
    if let bundle {
      self.scopeBundle = bundle
      self.scopeRevision &+= 1
    }
  }
}
#else
private final class FrameDecoder: @unchecked Sendable {
  private let queue = DispatchQueue(label: "com.fujimod.companion.liveview.decode", qos: .userInteractive)
  private let lock = NSLock()
  private var pending: Data?
  private var decoding = false

  func submit(_ jpeg: Data, deliver: @escaping @Sendable (CGImage) -> Void) {
    lock.lock()
    pending = jpeg
    let shouldStart = !decoding
    if shouldStart { decoding = true }
    lock.unlock()
    guard shouldStart else { return }
    queue.async { [weak self] in self?.drain(deliver: deliver) }
  }

  private func drain(deliver: @escaping @Sendable (CGImage) -> Void) {
    while true {
      lock.lock()
      let next = pending
      pending = nil
      if next == nil {
        decoding = false
        lock.unlock()
        return
      }
      lock.unlock()
      guard let data = next,
            let source = CGImageSourceCreateWithData(data as CFData, nil),
            let cgImage = CGImageSourceCreateImageAtIndex(source, 0, nil)
      else { continue }
      deliver(cgImage)
    }
  }

  func clear() {
    lock.lock()
    pending = nil
    lock.unlock()
  }
}

@MainActor final class LiveFrameBuffer: ObservableObject {
  @Published private(set) var image: CGImage?
  private let decoder = FrameDecoder()

  nonisolated func submit(_ jpeg: Data) {
    decoder.submit(jpeg) { [weak self] cgImage in
      Task { @MainActor [weak self] in
        self?.image = cgImage
      }
    }
  }

  func clear() {
    decoder.clear()
    image = nil
  }
}
#endif

final class RecordWorker: @unchecked Sendable {
  let token = fm_record_new()!
  let frameBuffer: LiveFrameBuffer
  let sendState: @Sendable (RecordInput) -> Void

  init(frameBuffer: LiveFrameBuffer, sendState: @escaping @Sendable (RecordInput) -> Void) {
    self.frameBuffer = frameBuffer
    self.sendState = sendState
  }

  deinit {
    fm_record_free(token)
  }

  func stop() {
    fm_record_stop(token)
  }

  func command(_ cmd: RecordCommand) -> Bool {
    guard let bytes = try? cmd.bincodeSerialize() else { return false }
    return fm_record_command(token, bytes, bytes.count)
  }

  func run(
    transport: RecordTransport,
    wifi: UInt32?,
    destination: String,
    camera: String?,
    address: String?,
    guid: UUID
  ) {
    let guidBytes = withUnsafeBytes(of: guid.uuid) { Array($0) }
    let transportCode: UInt8 = transport == .cameraRemoteAp ? 1 : 0
    fm_record_start(
      token,
      transportCode,
      wifi != nil,
      wifi ?? 0,
      destination,
      camera,
      address,
      guidBytes,
      Unmanaged.passUnretained(self).toOpaque(),
      { ptr, data, length in
        guard let ptr, let data, length > 0 else { return }
        let worker = Unmanaged<RecordWorker>.fromOpaque(ptr).takeUnretainedValue()
        let jpeg = Data(bytes: data, count: length)
        worker.frameBuffer.submit(jpeg)
      },
      { ptr, data, length in
        guard let ptr, let data, length > 0 else { return }
        let worker = Unmanaged<RecordWorker>.fromOpaque(ptr).takeUnretainedValue()
        let bytes = Array(UnsafeBufferPointer(start: data, count: length))
        guard let input = try? RecordInput.bincodeDeserialize(input: bytes) else { return }
        worker.sendState(input)
      }
    )
  }
}
