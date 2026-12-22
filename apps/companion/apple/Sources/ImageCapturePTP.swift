import Foundation
import ImageCaptureCore

/// One OS-opened camera. The serial worker owns transaction numbering. The lock
/// protects only the current callback and disconnect state, never a framework call.
final class ImageCapturePTP: @unchecked Sendable {
  struct Device: Decodable {
    let manufacturer, model, firmware: String
  }

  struct FileInfo: Decodable {
    let name: String
    let size, storage: UInt32
    let format: UInt16
  }

  struct Conversion: Decodable {
    let format: String
    let bytes: Int
  }

  struct Event: Decodable, Sendable {
    let code: UInt16
    let transaction: UInt32
    let params: [UInt32]
  }

  enum Failure: Error, Equatable {
    case unavailable, disconnected, timeout, invalidReply
    case camera(String)
  }

  typealias Completion = @Sendable (Data, Data, Error?) -> Void
  typealias Submit = @MainActor @Sendable (Data, Data?, @escaping Completion) -> Void

  private final class Pending: @unchecked Sendable {
    let ready = DispatchSemaphore(value: 0)
    var reply: Result<(Data, Data), Error>?
  }

  private let worker = DispatchQueue(label: "com.fujimod.companion.image-capture")
  private let lock = NSLock()
  private var pending: Pending?
  private var closed = false
  private var nextID: UInt32
  private let timeout: TimeInterval
  private let submit: Submit
  private let stream = AsyncStream.makeStream(of: Event.self, bufferingPolicy: .bufferingNewest(256))
  var events: AsyncStream<Event> { stream.stream }

  @MainActor convenience init(camera: ICCameraDevice, nextID: UInt32) throws {
    guard camera.hasOpenSession,
          camera.capabilities.contains(ICDeviceCapability.cameraDeviceCanAcceptPTPCommands.rawValue)
    else { throw Failure.unavailable }
    self.init(nextID: nextID) { [weak camera] command, payload, complete in
      guard let camera, camera.hasOpenSession else {
        complete(Data(), Data(), Failure.disconnected)
        return
      }
      camera.requestSendPTPCommand(command, outData: payload, completion: complete)
    }
  }

  init(nextID: UInt32, timeout: TimeInterval = 30, submit: @escaping Submit) {
    self.nextID = nextID
    self.timeout = timeout
    self.submit = submit
  }

  deinit { disconnect() }

  func disconnect() {
    lock.withLock {
      closed = true
      pending?.ready.signal()
      pending = nil
    }
    stream.continuation.finish()
  }

  func receive(event: Data) {
    let bytes = event.withUnsafeBytes {
      fm_ic_event($0.bindMemory(to: UInt8.self).baseAddress, $0.count)
    }
    guard let event = try? JSONDecoder().decode(Event.self, from: Self.take(bytes)) else { return }
    stream.continuation.yield(event)
  }

  func identify() async throws -> Device { try await decoded("identify") }
  func storage() async throws -> [UInt32] { try await decoded("storage") }
  func handles(storage: UInt32) async throws -> [UInt32] {
    try await decoded("handles", ["storage": storage])
  }
  func info(handle: UInt32) async throws -> FileInfo {
    try await decoded("info", ["handle": handle])
  }
  func thumbnail(handle: UInt32) async throws -> Data {
    try await run("thumbnail", ["handle": handle])
  }
  func read(handle: UInt32, offset: UInt32, length: UInt32) async throws -> Data {
    try await run("partial", ["handle": handle, "offset": offset, "length": length])
  }
  func tetherPreview() async throws -> Data { try await run("tetherPreview") }

  /// The caller chooses a new file in app storage. Rust syncs it before releasing
  /// the temporary camera object and reports the format the camera actually sent.
  func develop(raf: Data, settingsJSON: Data, destination: URL) async throws -> Conversion {
    guard destination.isFileURL else { throw Failure.unavailable }
    let settings = try JSONSerialization.jsonObject(with: settingsJSON)
    let data = try await run("develop", ["settings": settings, "destination": destination.path], raf: raf)
    return try JSONDecoder().decode(Conversion.self, from: data)
  }

  private func decoded<T: Decodable>(_ operation: String, _ fields: [String: UInt32] = [:]) async throws -> T {
    try JSONDecoder().decode(T.self, from: await run(operation, fields))
  }

  private func run(_ operation: String, _ fields: [String: Any] = [:], raf: Data = Data()) async throws -> Data {
    var request = fields
    request["operation"] = operation
    let bytes = try JSONSerialization.data(withJSONObject: request)
    try Task.checkCancellation()
    return try await withTaskCancellationHandler {
      try await withCheckedThrowingContinuation { continuation in
        worker.async { [self] in
          do { continuation.resume(returning: try execute(bytes, raf: raf)) }
          catch {
            // An interrupted command or ambiguous conversion must never be replayed.
            disconnect()
            continuation.resume(throwing: error)
          }
        }
      }
    } onCancel: { self.disconnect() }
  }

  private static func take(_ bytes: FMBytes) -> Data {
    defer { fm_release(bytes) }
    guard bytes.length > 0, let pointer = bytes.data else { return Data() }
    return Data(bytes: pointer, count: bytes.length)
  }

  private final class Call {
    let adapter: ImageCapturePTP
    var failure: Error?
    init(_ adapter: ImageCapturePTP) { self.adapter = adapter }
  }

  private func execute(_ bytes: Data, raf: Data) throws -> Data {
    guard !lock.withLock({ closed }) else { throw Failure.disconnected }
    let call = Call(self)
    var result = FMBytes()
    let ok = bytes.withUnsafeBytes { request in
      raf.withUnsafeBytes { input in
        fm_ic_run(
          Unmanaged.passUnretained(call).toOpaque(), { context, command, count, out, length, limit, exchange in
            guard let context, let command else { return }
            let call = Unmanaged<Call>.fromOpaque(context).takeUnretainedValue()
            guard call.failure == nil else { return }
            do {
              let (data, response) = try call.adapter.exchange(
                Data(bytes: command, count: count), payload: out.map { Data(bytes: $0, count: length) })
              guard data.count <= limit, (12...32).contains(response.count) else { throw Failure.invalidReply }
              data.withUnsafeBytes { value in
                response.withUnsafeBytes { packet in
                  fm_ic_reply(exchange, value.bindMemory(to: UInt8.self).baseAddress, value.count,
                              packet.bindMemory(to: UInt8.self).baseAddress, packet.count)
                }
              }
            } catch { call.failure = error }
          }, &nextID,
          request.bindMemory(to: UInt8.self).baseAddress, request.count,
          input.bindMemory(to: UInt8.self).baseAddress, input.count, &result)
      }
    }
    let data = Self.take(result)
    if let error = call.failure { throw error }
    guard ok else { throw Failure.camera(String(decoding: data, as: UTF8.self)) }
    return data
  }

  private func exchange(_ command: Data, payload: Data?) throws -> (Data, Data) {
    let ticket = Pending()
    try lock.withLock {
      guard !closed else { throw Failure.disconnected }
      pending = ticket
    }
    DispatchQueue.main.async { [weak self, weak ticket] in
      guard let self, let ticket, self.lock.withLock({ self.pending === ticket }) else { return }
      self.submit(command, payload) { [weak self, weak ticket] data, response, error in
        guard let self, let ticket else { return }
        self.lock.withLock {
          guard self.pending === ticket, ticket.reply == nil else { return }
          ticket.reply = error.map { .failure($0) } ?? .success((data, response))
          ticket.ready.signal()
        }
      }
    }
    let status = ticket.ready.wait(timeout: .now() + timeout)
    return try lock.withLock {
      pending = nil
      guard !closed else { throw Failure.disconnected }
      guard status == .success, let reply = ticket.reply else { throw Failure.timeout }
      return try reply.get()
    }
  }
}
