#if os(iOS)
import SwiftUI
import UserNotifications

@MainActor protocol ContactAlertCenter: AnyObject {
  func authorized() async -> Bool
  func identifiers() async -> Set<String>
  func add(_ request: UNNotificationRequest) async throws
  func remove(_ identifiers: [String])
}

@MainActor private final class LocalContactAlertCenter: ContactAlertCenter {
  let center = UNUserNotificationCenter.current()
  func authorized() async -> Bool {
    switch await center.notificationSettings().authorizationStatus {
    case .authorized, .provisional, .ephemeral: return true
    default: return false
    }
  }
  func identifiers() async -> Set<String> {
    let pending = await center.pendingNotificationRequests().map(\.identifier)
    let delivered = await center.deliveredNotifications().map { $0.request.identifier }
    return Set(pending + delivered).filter { $0.hasPrefix(ContactExpectation.prefix) }
  }
  func add(_ request: UNNotificationRequest) async throws { try await center.add(request) }
  func remove(_ identifiers: [String]) {
    center.removePendingNotificationRequests(withIdentifiers: identifiers)
    center.removeDeliveredNotifications(withIdentifiers: identifiers)
  }
}

// A tap on a Hotspot Recovery notification. Times are Unix milliseconds.
struct BenchmarkIntervention: Equatable {
  let camera: String
  let expectAtMs: Int64
  let alertAtMs: Int64
  let notifiedMs: Int64
  let tapMs: Int64
  // The tapped notification still matches the camera's current expectation.
  let current: Bool

  enum Phase: Int { case launch = 1, returned, failed }

  func fields(_ phase: Phase, failed: Bool, at time: Int64) -> [String: Int] {
    ["expectAtMs": Int(expectAtMs), "alertAtMs": Int(alertAtMs), "notifiedMs": Int(notifiedMs),
     "tapMs": Int(tapMs), "current": current ? 1 : 0, "phase": phase.rawValue,
     "result": failed ? 1 : 0, "sinceTapMs": Int(time - tapMs)]
  }
}

@MainActor final class ContactAlerts: NSObject, ObservableObject, UNUserNotificationCenterDelegate {
  static let shared = ContactAlerts(center: LocalContactAlertCenter(), defaults: .standard)
  @Published private(set) var expectations: [String: ContactExpectation] = [:]
  @Published private(set) var cameraRequested = false
  @Published private(set) var recoveryRequested: BenchmarkIntervention?
  private var intervention: (run: UUID, value: BenchmarkIntervention)?
  private let record: (String, [String: Int], String?) -> Void
  @Published private var dismissed: [String: String] = [:]
  private let center: ContactAlertCenter
  private let now: () -> Date
  private var installed: [String: ContactExpectation] = [:]
  private var operation: Task<Void, Never>?
  private var generation = 0
  private static let recoveryKey = "ContactRecovery.v1"
  private let defaults: UserDefaults?
  private var remembered: [String: ContactExpectation]
  private var restorable: [String: ContactExpectation]
  private var lastContacts: [String: Int64]
  private var validated = false
  private var persisted: ContactRecoverySnapshot

  init(center: ContactAlertCenter, now: @escaping () -> Date = Date.init,
       defaults: UserDefaults? = nil,
       record: @escaping (String, [String: Int], String?) -> Void = { Diagnostics.shared.record($0, $1, message: $2) }) {
    self.center = center
    self.now = now
    self.record = record
    self.defaults = defaults
    let data = defaults?.data(forKey: Self.recoveryKey)
    let snapshot = data.flatMap { try? JSONDecoder().decode(ContactRecoverySnapshot.self, from: $0) }
      ?? ContactRecoverySnapshot()
    persisted = snapshot
    remembered = snapshot.expectations
    restorable = snapshot.expectations
    lastContacts = snapshot.lastContacts
    super.init()
    dismissed = snapshot.dismissed
    // Do not expose or schedule saved state until the restored pairing book confirms it.
  }

  // Install at App initialization so a notification that launches the app can
  // route to Camera after Root subscribes to cameraRequested.
  func install() { UNUserNotificationCenter.current().delegate = self }
  func consumedCameraRequest() { cameraRequested = false }
  func consumedRecoveryRequest() { recoveryRequested = nil }

  private var nowMs: Int64 { Int64((now().timeIntervalSince1970 * 1000).rounded()) }

  // Run the shortcut's recovery action for a tapped benchmark notification.
  func recover(_ value: BenchmarkIntervention, shortcuts: SettingsShortcuts) async {
    let outcome = await shortcuts.run(.recovery)
    record("benchmark.Intervention", value.fields(.launch, failed: outcome.error != nil, at: nowMs),
           outcome.error)
    intervention = outcome.error == nil ? (outcome.run, value) : nil
  }

  // The recovery shortcut returns through the Camera URL when it finishes.
  func shortcutReturned() {
    guard let (_, value) = intervention else { return }
    intervention = nil
    record("benchmark.Intervention", value.fields(.returned, failed: false, at: nowMs), nil)
  }

  func shortcutFailed(_ outcome: SettingsShortcuts.Outcome) {
    guard let (run, value) = intervention, run == outcome.run else { return }
    intervention = nil
    record("benchmark.Intervention", value.fields(.failed, failed: true, at: nowMs), outcome.error)
  }

  // Call only after the pairing book has loaded. An empty startup projection is
  // not a clear; a newer authenticated contact, stop, dismissal or unpair is.
  func render(_ projections: [String: ContactExpectation],
              pairedEndpoints: [String: Set<String>], authenticatedContacts: [String: Int64]) {
    for (id, contact) in authenticatedContacts {
      lastContacts[id] = max(lastContacts[id] ?? contact, contact)
    }
    func eligible(_ value: ContactExpectation) -> Bool {
      guard pairedEndpoints[value.camera]?.contains(value.endpoint) == true else { return false }
      if let contact = lastContacts[value.camera] {
        guard let prior = value.lastContactMs, prior >= contact else { return false }
      }
      return true
    }
    restorable = restorable.filter { eligible($0.value) }
    var next = restorable
    for (id, projection) in projections where eligible(projection) {
      next[id] = projection
      restorable.removeValue(forKey: id)
    }
    update(next)
  }

  func update(_ next: [String: ContactExpectation], refresh: Bool = false) {
    let changed = !validated || expectations != next
    validated = true
    for (id, old) in remembered where next[id] == nil {
      dismissed[id] = old.contactToken
    }
    restorable = restorable.filter { next[$0.key] != nil }
    remembered = next
    if expectations != next { expectations = next }
    persist()
    if changed || refresh { reconcile(refresh: refresh) }
  }

  func refresh() {
    guard validated else { return }
    reconcile(refresh: true)
  }

  func stop() {
    restorable.removeAll()
    update([:], refresh: true)
  }

  private func persist() {
    guard let defaults else { return }
    let snapshot = ContactRecoverySnapshot(expectations: remembered, dismissed: dismissed,
      lastContacts: lastContacts)
    guard snapshot != persisted else { return }
    if let data = try? JSONEncoder().encode(snapshot) {
      defaults.set(data, forKey: Self.recoveryKey)
      persisted = snapshot
    }
  }

  func prompt(endpoint: String, at date: Date) -> ContactExpectation? {
    expectations.values.first {
      $0.endpoint == endpoint && $0.overdue(at: date) && dismissed[$0.camera] != $0.contactToken
    }
  }

  func dismiss(_ expectation: ContactExpectation) {
    guard remembered[expectation.camera]?.token == expectation.token else { return }
    dismissed[expectation.camera] = expectation.contactToken
    persist()
    if validated { reconcile(refresh: false) }
  }

  func isCurrent(_ request: UNNotificationRequest) -> Bool {
    guard let camera = request.content.userInfo["camera"] as? String,
      let expectation = expectations[camera], request.identifier == expectation.identifier,
      expectation.matches(request.content.userInfo), expectation.overdue(at: now()),
      dismissed[camera] != expectation.contactToken else { return false }
    return true
  }

  private func reconcile(refresh: Bool) {
    generation += 1
    let version = generation
    let previous = operation
    // Serialize add/remove: an in-flight OS add must finish before a newer
    // authenticated contact cancels it, including stop or unpair.
    operation = Task {
      await previous?.value
      guard version == generation else { return }
      let identifiers = await center.identifiers()
      let allowed = await center.authorized()
      guard version == generation else { return }
      let desired = expectations.filter { dismissed[$0.key] != $0.value.contactToken }
      let keep = Set(desired.values.map(\.identifier))
      center.remove(Array(identifiers.subtracting(allowed ? keep : [])))
      for (id, old) in installed where refresh || !allowed || desired[id] != old {
        center.remove([old.identifier])
        installed.removeValue(forKey: id)
      }
      guard allowed else {
        // Never silent: a missed contact would otherwise raise nothing.
        for expectation in desired.values where expectation.alertDate > now() {
          record("contactAlert.failure", ["denied": 1, "benchmark": expectation.benchmark ? 1 : 0],
                 "\(expectation.title) · notifications are not allowed for Fujimod")
        }
        return
      }
      for (id, expectation) in desired where installed[id] != expectation {
        guard version == generation else { return }
        center.remove([expectation.identifier])
        // Do not replay overdue alerts after relaunch or a permission change.
        // The in-app prompt still reflects the current core expectation.
        guard expectation.alertDate > now() else { continue }
        let notice = UNMutableNotificationContent()
        notice.title = expectation.title
        notice.body = expectation.benchmark ? "Open Personal Hotspot and return to Fujimod."
          : "Open Fujimod to check the camera connection."
        notice.userInfo = ["camera": id, "contact": expectation.token,
                           "benchmark": expectation.benchmark, "expectAtMs": expectation.expectAtMs,
                           "alertAtMs": expectation.alertAtMs]
        let trigger = UNTimeIntervalNotificationTrigger(
          timeInterval: max(1, expectation.alertDate.timeIntervalSince(now())), repeats: false)
        do {
          try await center.add(UNNotificationRequest(identifier: expectation.identifier,
            content: notice, trigger: trigger))
          installed[id] = expectation
        } catch {
          // Retry on the next projection or foreground; never change permission.
          let failure = error as NSError
          record("contactAlert.failure", ["code": failure.code, "benchmark": expectation.benchmark ? 1 : 0],
                 "\(expectation.title) · \(failure.localizedDescription) (\(failure.domain) · \(failure.code))")
        }
      }
    }
  }

  func settled() async {
    var version: Int
    repeat {
      version = generation
      await operation?.value
    } while version != generation
  }

  nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
    willPresent notification: UNNotification,
    withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
    Task { @MainActor in
      let request = notification.request
      if request.identifier.hasPrefix(ContactExpectation.prefix) {
        // A late delivery for an older deadline must not cancel the new pending
        // request, which uses the same per-camera identifier.
        completionHandler(isCurrent(request) ? [.banner, .list] : [])
      } else {
        completionHandler([.banner, .list])
      }
    }
  }

  nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
    didReceive response: UNNotificationResponse, withCompletionHandler completionHandler: @escaping () -> Void) {
    Task { @MainActor in
      if response.actionIdentifier == UNNotificationDismissActionIdentifier,
         let camera = response.notification.request.content.userInfo["camera"] as? String,
         let expectation = expectations[camera] ?? remembered[camera],
         expectation.matches(response.notification.request.content.userInfo) {
        dismiss(expectation)
      } else if response.actionIdentifier == UNNotificationDefaultActionIdentifier {
        let notification = response.notification
        let info = notification.request.content.userInfo
        if notification.request.identifier.hasPrefix(ContactExpectation.prefix),
           info["benchmark"] as? Bool == true, let camera = info["camera"] as? String,
           let expectAtMs = info["expectAtMs"] as? Int64, let alertAtMs = info["alertAtMs"] as? Int64 {
          // The benchmark asked for this recovery when it scheduled the notification.
          recoveryRequested = BenchmarkIntervention(camera: camera, expectAtMs: expectAtMs,
            alertAtMs: alertAtMs, notifiedMs: Int64((notification.date.timeIntervalSince1970 * 1000).rounded()),
            tapMs: nowMs, current: isCurrent(notification.request))
        } else {
          // An ordinary contact tap only opens Camera. It never runs a settings shortcut.
          cameraRequested = true
        }
      }
      completionHandler()
    }
  }
}

struct MissedContactPrompt: View {
  let expectation: ContactExpectation
  @Environment(SettingsShortcuts.self) private var shortcuts

  var body: some View {
    VStack(alignment: .leading, spacing: 6) {
      Label(expectation.title, systemImage: "exclamationmark.triangle.fill")
        .font(.headline).foregroundStyle(.orange)
      Text("The camera may be off, Fujimod may have paused in the background, or Personal Hotspot may be unavailable.")
        .font(.subheadline).foregroundStyle(.secondary)
    }.padding(.vertical, 4)
    Button("Open Personal Hotspot") { Task { await shortcuts.request(.hotspot) } }
    Button("Open Hotspot and Return") { Task { await shortcuts.request(.recovery) } }
    Button("Dismiss", role: .cancel) { ContactAlerts.shared.dismiss(expectation) }
  }
}
#endif
