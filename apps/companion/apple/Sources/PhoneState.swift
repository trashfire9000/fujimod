#if os(iOS)
import Foundation
import UIKit

// Phone conditions that decide whether the camera can rejoin Personal Hotspot.
struct PhoneState: Equatable {
  var hosting: Int // 172.20.10.1/28 present; -1 when interfaces could not be read
  var bridges: Int // up bridge* interfaces; -1 when interfaces could not be read
  var protectedData: Bool
  var batteryPermille: Int // -1 unknown
  var batteryState: Int // UIDevice.BatteryState; -1 unknown
  var lowPower: Bool
  var thermal: Int // ProcessInfo.ThermalState: 0 nominal, 1 fair, 2 serious, 3 critical
  var appState: Int // UIApplication.State

  var fields: [String: Int] {
    ["hosting": hosting, "bridges": bridges, "protectedData": protectedData ? 1 : 0,
     "batteryPermille": batteryPermille, "batteryState": batteryState,
     "lowPower": lowPower ? 1 : 0, "thermal": thermal, "appState": appState]
  }

  struct Interfaces: Equatable {
    var hosting = false
    var bridges = 0
  }

  // Throws the getifaddrs errno so a failed read is recorded, never shown as absent.
  static func interfaces() throws -> Interfaces {
    var list: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&list) == 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
    var result = Interfaces()
    guard let first = list else { return result }
    defer { freeifaddrs(first) }
    var bridges = Set<String>()
    for item in sequence(first: first, next: { $0.pointee.ifa_next }) {
      let interface = item.pointee
      let name = String(cString: interface.ifa_name)
      let up = interface.ifa_flags & UInt32(IFF_UP) != 0
      if up && name.hasPrefix("bridge") { bridges.insert(name) }
      guard up, let address = interface.ifa_addr, address.pointee.sa_family == AF_INET,
            let netmask = interface.ifa_netmask else { continue }
      let ip = address.withMemoryRebound(to: sockaddr_in.self, capacity: 1) {
        $0.pointee.sin_addr.s_addr.bigEndian
      }
      let mask = netmask.withMemoryRebound(to: sockaddr_in.self, capacity: 1) {
        $0.pointee.sin_addr.s_addr.bigEndian
      }
      if ip == 0xac140a01 && mask == 0xfffffff0 { result.hosting = true }
    }
    result.bridges = bridges.count
    return result
  }
}

// Records phone.State whenever a field changes while Sync is receiving.
@MainActor final class PhoneStateMonitor {
  static let shared = PhoneStateMonitor()
  private var observers: [NSObjectProtocol] = []
  private var timer: Timer?
  private var interfaces = PhoneState.Interfaces()
  private var interfaceFailure: String?
  private var last: PhoneState?
  private var batteryMonitoringBefore: Bool?
  private let record: (String, [String: Int], String?) -> Void

  init(record: @escaping (String, [String: Int], String?) -> Void = { Diagnostics.shared.record($0, $1, message: $2) }) {
    self.record = record
  }

  func start() {
    guard timer == nil else { return }
    let device = UIDevice.current
    batteryMonitoringBefore = device.isBatteryMonitoringEnabled
    device.isBatteryMonitoringEnabled = true
    let center = NotificationCenter.default
    for name in [
      UIDevice.batteryLevelDidChangeNotification,
      UIDevice.batteryStateDidChangeNotification,
      Notification.Name.NSProcessInfoPowerStateDidChange,
      ProcessInfo.thermalStateDidChangeNotification,
      UIApplication.protectedDataDidBecomeAvailableNotification,
      UIApplication.protectedDataWillBecomeUnavailableNotification,
      UIApplication.didBecomeActiveNotification,
      UIApplication.willResignActiveNotification,
      UIApplication.didEnterBackgroundNotification,
      UIApplication.willEnterForegroundNotification,
    ] {
      observers.append(center.addObserver(forName: name, object: nil, queue: .main) { [weak self] note in
        // Protected data is still available when the will-become-unavailable notice arrives.
        let locking = note.name == UIApplication.protectedDataWillBecomeUnavailableNotification
        MainActor.assumeIsolated { self?.sample(locking: locking) }
      })
    }
    timer = Timer.scheduledTimer(withTimeInterval: 10, repeats: true) { [weak self] _ in
      MainActor.assumeIsolated { self?.sampleInterfaces() }
    }
    sampleInterfaces()
  }

  func stop() {
    guard timer != nil else { return }
    timer?.invalidate()
    timer = nil
    for observer in observers { NotificationCenter.default.removeObserver(observer) }
    observers.removeAll()
    if let before = batteryMonitoringBefore { UIDevice.current.isBatteryMonitoringEnabled = before }
    batteryMonitoringBefore = nil
    last = nil
    interfaceFailure = nil
  }

  private func sampleInterfaces() {
    // Idle diagnostics may restore battery monitoring; keep it on while receiving.
    if !UIDevice.current.isBatteryMonitoringEnabled { UIDevice.current.isBatteryMonitoringEnabled = true }
    do {
      interfaces = try PhoneState.interfaces()
      interfaceFailure = nil
    } catch {
      let failure = error as NSError
      interfaceFailure = "Read network interfaces · \(failure.localizedDescription) (\(failure.domain) · \(failure.code))"
    }
    sample(locking: false)
  }

  private func sample(locking: Bool) {
    let device = UIDevice.current
    let level = device.batteryLevel
    let failed = interfaceFailure != nil
    let state = PhoneState(
      hosting: failed ? -1 : (interfaces.hosting ? 1 : 0),
      bridges: failed ? -1 : interfaces.bridges,
      protectedData: !locking && UIApplication.shared.isProtectedDataAvailable,
      batteryPermille: level < 0 ? -1 : Int((level * 1000).rounded()),
      batteryState: device.batteryState == .unknown ? -1 : device.batteryState.rawValue,
      lowPower: ProcessInfo.processInfo.isLowPowerModeEnabled,
      thermal: ProcessInfo.processInfo.thermalState.rawValue,
      appState: UIApplication.shared.applicationState.rawValue)
    guard state != last else { return }
    last = state
    record("phone.State", state.fields, interfaceFailure)
  }
}
#endif
