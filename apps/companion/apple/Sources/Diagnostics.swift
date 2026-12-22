import CompanionTypes
import Foundation
import MetricKit
import Network
import Photos
import UIKit

// Internal builds only. Keep the full error alongside the structured journal fields.
final class Diagnostics: NSObject, MXMetricManagerSubscriber, @unchecked Sendable {
  static let shared = Diagnostics()
  private static let endpoint: (URL, String)? = {
    guard let file = Bundle.main.url(forResource: "Diagnostics", withExtension: "plist"),
      let data = try? Data(contentsOf: file),
      let fields = try? PropertyListDecoder().decode([String: String].self, from: data),
      let value = fields["endpoint"], let url = URL(string: value),
      url.scheme == "https", url.host != nil,
      let key = fields["writeKey"], !key.isEmpty else { return nil }
    return (url, key)
  }()
  static var configured: Bool { endpoint != nil }
  struct Record: Codable {
    let id: String
    let t: Int
    let build: Int
    let source: String
    let event: String
    let fields: [String: Int]
    var message: String?
    var retryAfter: Int?

    var wire: [String: Any] {
      var payload: [String: Any] = fields
      payload["message"] = message
      return ["id": id, "t": t, "build": build, "source": source, "event": event, "fields": payload]
    }
  }

  // Leave a rejected record in the durable queue, but let newer events pass it.
  static func finish(_ pending: inout [Record], batch: [Record], status: Int?, now: Int) {
    if status == 204 {
      let ids = Set(batch.map(\.id))
      pending.removeAll { ids.contains($0.id) }
    } else if status == 400, batch.count == 1,
              let index = pending.firstIndex(where: { $0.id == batch[0].id }) {
      pending[index].retryAfter = now + 60_000
    }
  }

  static func failureMessage(status: Int?, data: Data?, error: Error?) -> String {
    if let error {
      let failure = error as NSError
      return "\(failure.localizedDescription) (\(failure.domain) · \(failure.code))"
    }
    let body = data.map { String(decoding: $0, as: UTF8.self) } ?? ""
    let reason = status.map { "HTTP \($0)" } ?? "No HTTP response"
    return body.isEmpty ? reason : reason + " · " + body
  }

  private var lastFailure: String?
  private var uploadFailure: (time: Int, code: Int, message: String)?
  private func failure(_ description: String, code: Int) {
    guard lastFailure != description else { return }
    lastFailure = description
    UserDefaults.standard.set(description, forKey: "DiagnosticsIssue")
    // Log directly so a failed diagnostics upload cannot recursively upload itself.
    let item = Signal(id: UUID().uuidString, timeMs: Int64(Self.now), session: Int64(sessionID),
                      event: "diagnostics.failure", fields: ["code": Int64(code)])
    DispatchQueue.main.async { ConnectionLog.shared.append(item) }
  }
  private let queue = DispatchQueue(label: "companion.diagnostics", qos: .utility)
  private let spool: URL = {
    var folder = URL.applicationSupportDirectory.appending(
      path: "RemoteDiagnostics", directoryHint: .isDirectory)
    try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    var attributes = URLResourceValues()
    attributes.isExcludedFromBackup = true
    try? folder.setResourceValues(attributes)
    return folder.appending(path: "diagnostics-v1.json")
  }()
  private let monitor = NWPathMonitor()
  private var pending = [Record]()
  private var task: URLSessionDataTask?
  private var timer: DispatchWorkItem?
  private var retry = 1
  private var batchSize = 32
  private var enabled = false
  private var lastScreen = [String: Int]()
  private let sessionID = Int.random(in: 1...Int(Int32.max))
  private var generation = 0
  private var sequence = 0
  @MainActor private var lastIdleBatterySampleMs: Int?
  @MainActor private var batteryMonitoringBeforeIdle: Bool?
  private let version = Int(Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "") ?? 0
  private let client = URLSession(configuration: .ephemeral)
  #if targetEnvironment(simulator)
    private let origin = "sim"
  #else
    private let origin = "phone"
  #endif

  @MainActor func start() {
    guard Self.configured else { return }
    UserDefaults.standard.register(defaults: ["RemoteDiagnostics": true])
    configure(UserDefaults.standard.bool(forKey: "RemoteDiagnostics"))
    MXMetricManager.shared.add(self)
    // Prove foreground liveness without keeping the background receiver awake.
    Task { @MainActor [weak self] in
      while let self {
        try? await Task.sleep(for: .seconds(30))
        if UIApplication.shared.applicationState == .active {
          self.record(
            "foregroundHeartbeat",
            ["lowPower": ProcessInfo.processInfo.isLowPowerModeEnabled ? 1 : 0])
        }
      }
    }
    let center = NotificationCenter.default
    for (name, label) in [
      (UIApplication.didBecomeActiveNotification, "active"),
      (UIApplication.willResignActiveNotification, "inactive"),
      (UIApplication.didEnterBackgroundNotification, "background"),
      (UIApplication.willEnterForegroundNotification, "foreground"),
      (UIApplication.protectedDataWillBecomeUnavailableNotification, "dataLocked"),
      (UIApplication.protectedDataDidBecomeAvailableNotification, "dataUnlocked"),
      (UIApplication.didReceiveMemoryWarningNotification, "memoryWarning"),
      (UIApplication.willTerminateNotification, "terminating"),
      (ProcessInfo.thermalStateDidChangeNotification, "thermal"),
    ] {
      center.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
        self?.record(label, ["thermal": ProcessInfo.processInfo.thermalState.rawValue])
      }
    }
    monitor.pathUpdateHandler = { [weak self] p in
      self?.record(
        "network",
        [
          "online": p.status == .satisfied ? 1 : 0,
          "cell": p.usesInterfaceType(.cellular) ? 1 : 0,
          "wifi": p.usesInterfaceType(.wifi) ? 1 : 0,
          "constrained": p.isConstrained ? 1 : 0, "expensive": p.isExpensive ? 1 : 0,
        ])
    }
    monitor.start(queue: queue)
    let os = ProcessInfo.processInfo.operatingSystemVersion
    record(
      "launch",
      [
        "major": os.majorVersion, "minor": os.minorVersion,
        "photosAdd": PHPhotoLibrary.authorizationStatus(for: .addOnly).rawValue,
        "photosRead": PHPhotoLibrary.authorizationStatus(for: .readWrite).rawValue,
      ])
  }
  func configure(_ on: Bool) {
    queue.async {
      self.generation += 1
      self.enabled = on && Self.configured
      if self.enabled {
        if let data = try? Data(contentsOf: self.spool),
          let saved = try? JSONDecoder().decode([Record].self, from: data)
        {
          self.pending = saved.filter { $0.t > Self.now - 604_800_000 }
        }
        self.record("enabled")
      } else {
        self.timer?.cancel()
        self.timer = nil
        self.task?.cancel()
        self.task = nil
        self.pending.removeAll()
        self.lastFailure = nil
        self.uploadFailure = nil
        UserDefaults.standard.removeObject(forKey: "DiagnosticsIssue")
        self.lastScreen.removeAll()
        try? FileManager.default.removeItem(at: self.spool)
      }
    }
  }
  private static var now: Int { Int(Date().timeIntervalSince1970 * 1000) }
  func record(_ event: String, _ fields: [String: Int] = [:], at timestamp: Int64? = nil, message: String? = nil) {
    if ["idle.Probe", "idle.Sample", "idle.End", "receiver.idle.Probe", "receiver.idle.Sample",
        "receiver.idle.End"].contains(event)
    {
      Task { @MainActor in
        let device = UIDevice.current
        if self.batteryMonitoringBeforeIdle == nil {
          self.batteryMonitoringBeforeIdle = device.isBatteryMonitoringEnabled
        }
        if !device.isBatteryMonitoringEnabled { device.isBatteryMonitoringEnabled = true }
        let level = device.batteryLevel
        let time = timestamp.map(Int.init) ?? Self.now
        var localFields = fields
        localFields["phoneBatteryPermille"] = level < 0 ? -1 : Int((level * 1000).rounded())
        localFields["phoneChargeState"] = device.batteryState == .unknown ? -1 : device.batteryState.rawValue
        localFields["phoneBatteryElapsedMs"] = self.lastIdleBatterySampleMs.map { time - $0 } ?? -1
        let localEvent = event.hasPrefix("receiver.") ? event : "receiver." + event
        if event.hasSuffix("End") {
          self.lastIdleBatterySampleMs = nil
          if let wasMonitoring = self.batteryMonitoringBeforeIdle {
            device.isBatteryMonitoringEnabled = wasMonitoring
          }
          self.batteryMonitoringBeforeIdle = nil
        } else {
          self.lastIdleBatterySampleMs = time
        }
        let item = Signal(id: UUID().uuidString, timeMs: Int64(time), session: Int64(self.sessionID),
                          event: localEvent, fields: localFields.mapValues(Int64.init))
        ConnectionLog.shared.append(item)
        self.recordRemote(event, localFields, time: time, message: message)
      }
      return
    }
    let time = timestamp.map(Int.init) ?? Self.now
    let item = Signal(id: UUID().uuidString, timeMs: Int64(time), session: Int64(sessionID),
                      event: event, fields: fields.mapValues(Int64.init))
    DispatchQueue.main.async { ConnectionLog.shared.append(item) }
    recordRemote(event, fields, time: time, message: message)
  }
  private func recordRemote(_ event: String, _ fields: [String: Int], time: Int, message: String?) {
    queue.async {
      guard self.enabled else { return }
      if event == "screen" {
        guard self.lastScreen != fields else { return }
        self.lastScreen = fields
      }
      var values = fields
      self.sequence += 1
      values["seq"] = self.sequence
      values["session"] = self.sessionID
      self.pending.append(
        Record(
          id: UUID().uuidString, t: time, build: self.version, source: self.origin, event: event,
          fields: values, message: message))
      if self.pending.count < 64 || self.pending.count % 16 == 0 || event == "background"
        || event == "terminating" || event == "receiver.Benchmark" || event == "receiver.Replied" || event == "photosSaved"
      {
        self.persist()
      }
      self.schedule()
    }
  }
  private func persist() {
    if pending.isEmpty {
      try? FileManager.default.removeItem(at: spool)
      return
    }
    do {
      try JSONEncoder().encode(pending).write(
        to: spool, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
    } catch {
      failure("Save diagnostics · " + error.localizedDescription, code: (error as NSError).code)
    }
  }
  private func schedule() {
    guard enabled, task == nil, timer == nil, !pending.isEmpty else { return }
    let epoch = generation
    let item = DispatchWorkItem { [weak self] in
      guard let self, self.generation == epoch else { return }
      self.flush()
    }
    timer = item
    queue.asyncAfter(deadline: .now() + (retry == 1 ? 0.35 : Double(retry)), execute: item)
  }
  private func flush() {
    timer = nil
    guard enabled, task == nil else { return }
    pending.removeAll { $0.t < Self.now - 604_800_000 }
    persist()
    let now = Self.now
    let batch = Array(pending.lazy.filter { ($0.retryAfter ?? 0) <= now }.prefix(batchSize))
    guard !batch.isEmpty else {
      retry = 10
      schedule()
      return
    }
    guard let (url, key) = Self.endpoint else { return }
    var request = URLRequest(url: url)
    request.httpMethod = "POST"
    request.timeoutInterval = 8
    request.setValue("application/json", forHTTPHeaderField: "Content-Type")
    request.setValue("Bearer " + key, forHTTPHeaderField: "Authorization")
    do {
      request.httpBody = try JSONSerialization.data(withJSONObject: batch.map(\.wire))
    } catch {
      failure("Encode diagnostics · " + error.localizedDescription, code: (error as NSError).code)
      retry = 60
      schedule()
      return
    }
    let epoch = generation
    task = client.dataTask(with: request) { [self] data, response, error in
      let status = (response as? HTTPURLResponse)?.statusCode
      queue.async { [self] in
        guard epoch == generation else { return }
        task = nil
        guard enabled else { return }
        let result = error == nil ? status : nil
        Self.finish(&pending, batch: batch, status: result, now: Self.now)
        if result == 204 {
          batchSize = 32
          retry = 1
          if let issue = uploadFailure {
            uploadFailure = nil
            recordRemote("diagnostics.failure", ["code": issue.code], time: issue.time, message: issue.message)
          }
          if !pending.contains(where: { $0.retryAfter != nil }) {
            lastFailure = nil
            UserDefaults.standard.removeObject(forKey: "DiagnosticsIssue")
          }
        } else {
          let reason = Self.failureMessage(status: status, data: data, error: error)
          let code = status ?? (error as NSError?)?.code ?? 0
          let description = batch.count == 1 ? "\(batch[0].event) · \(reason)" : reason
          failure(description, code: code)
          if uploadFailure == nil && batch.contains(where: { $0.event != "diagnostics.failure" }) {
            uploadFailure = (Self.now, code, description)
          }
          batchSize = result == 400 && batch.count > 1 ? batch.count / 2 : 32
          retry = result == 400 ? 1 : min(60, retry * 2)
        }
        persist()
        schedule()
      }
    }
    task?.resume()
  }
  func didReceive(_ payloads: [MXDiagnosticPayload]) {
    for p in payloads {
      record(
        "metricKit",
        [
          "crash": p.crashDiagnostics?.count ?? 0, "hang": p.hangDiagnostics?.count ?? 0,
          "cpu": p.cpuExceptionDiagnostics?.count ?? 0,
          "disk": p.diskWriteExceptionDiagnostics?.count ?? 0,
        ])
    }
  }
  func didReceive(_ payloads: [MXMetricPayload]) {
    for p in payloads {
      record(
        "metrics",
        [
          "peakMB": Int(p.memoryMetrics?.peakMemoryUsage.converted(to: .megabytes).value ?? 0),
          "cpuSeconds": Int(p.cpuMetrics?.cumulativeCPUTime.converted(to: .seconds).value ?? 0),
        ])
    }
  }
}

extension CompanionTypes.Device {
  var diagnosticName: String {
    switch self {
    case .receive: return "Device.receive"
    case .stop: return "Device.stop"
    case .restore: return "Device.restore"
    case .check: return "Device.check"
    case .rememberPeer: return "Device.rememberPeer"
    case .rememberAddress: return "Connect.editAddress"
    case .remember: return "Device.remember"
    case .resume: return "Device.resume"
    case .code: return "Device.code"
    case .saveKey: return "Device.saveKey"
    case .forget: return "Device.forget"
    case .clear: return "Device.clear"
    case .requestLocation: return "Device.requestLocation"
    case .track: return "Device.track"
    case .beginTransfer: return "Device.beginTransfer"
    case .endTransfer: return "Device.endTransfer"
    case .gallery: return "Device.gallery"
    }
  }
}

extension CompanionTypes.Effect {
  var diagnosticName: String {
    switch self {
    case .render: return "Effect.render"
    case .write: return "Effect.write"
    case .read: return "Effect.read"
    case .authorize: return "Effect.authorize"
    case .device(let x): return x.diagnosticName
    case .record: return "Effect.record"
    case .file: return "Effect.file"
    case .asset: return "Effect.asset"
    }
  }
}
