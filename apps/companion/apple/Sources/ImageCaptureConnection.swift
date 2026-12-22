#if os(iOS)
import Foundation
import ImageCaptureCore

/// A one-shot connection. Keep the owner alive for the session and call close()
/// on exit. Do not start discovery or ask for permissions at app launch.
@MainActor final class ImageCaptureConnection: NSObject, ICDeviceBrowserDelegate, ICCameraDeviceDelegate {
  private let browser = ICDeviceBrowser()
  private var camera: ICCameraDevice?
  private var adapter: ImageCapturePTP?
  private var waiting: CheckedContinuation<ImageCapturePTP, Error>?
  private var deadline: Task<Void, Never>?
  private var started = false
  private var closed = false
  private var nextID: UInt32 = 1

  func open(nextID: UInt32) async throws -> ImageCapturePTP {
    guard !started, !closed else { throw ImageCapturePTP.Failure.unavailable }
    started = true
    self.nextID = nextID
    guard await browser.requestContentsAuthorization() == .authorized,
          await browser.requestControlAuthorization() == .authorized
    else { throw ImageCapturePTP.Failure.unavailable }
    try Task.checkCancellation()
    guard !closed else { throw ImageCapturePTP.Failure.disconnected }
    return try await withTaskCancellationHandler {
      try await withCheckedThrowingContinuation { continuation in
        waiting = continuation
        deadline = Task { [weak self] in
          do { try await Task.sleep(for: .seconds(30)) } catch { return }
          self?.finish(ImageCapturePTP.Failure.timeout)
        }
        browser.delegate = self
        browser.start()
      }
    } onCancel: {
      Task { @MainActor in self.finish(CancellationError()) }
    }
  }

  func close() { finish(ImageCapturePTP.Failure.disconnected) }

  private func finish(_ error: Error) {
    guard !closed else { return }
    closed = true
    deadline?.cancel()
    waiting?.resume(throwing: error)
    waiting = nil
    adapter?.disconnect()
    adapter = nil
    if let camera {
      self.camera = nil
      if camera.hasOpenSession { camera.requestCloseSession() }
    }
    browser.stop()
  }

  nonisolated func deviceBrowser(_ browser: ICDeviceBrowser, didAdd device: ICDevice, moreComing: Bool) {
    DispatchQueue.main.async { self.add(device) }
  }

  private func add(_ device: ICDevice) {
    guard waiting != nil, camera == nil, let candidate = device as? ICCameraDevice,
          candidate.usbVendorID == 0x04cb, candidate.usbProductID != 0xff80,
          !candidate.hasOpenSession else { return }
    camera = candidate
    candidate.delegate = self
    candidate.requestOpenSession()
  }

  nonisolated func device(_ device: ICDevice, didOpenSessionWithError error: Error?) {
    DispatchQueue.main.async { self.opened(device, error: error) }
  }

  private func opened(_ device: ICDevice, error: Error?) {
    guard camera === device, let camera, let waiting else {
      if closed && error == nil { device.requestCloseSession() }
      return
    }
    if let error { finish(error); return }
    do {
      let adapter = try ImageCapturePTP(camera: camera, nextID: nextID)
      deadline?.cancel()
      self.adapter = adapter
      self.waiting = nil
      waiting.resume(returning: adapter)
    } catch { finish(error) }
  }

  nonisolated func deviceBrowser(_ browser: ICDeviceBrowser, didRemove device: ICDevice, moreGoing: Bool) {
    didRemove(device)
  }
  nonisolated func didRemove(_ device: ICDevice) {
    self.device(device, didCloseSessionWithError: nil)
  }
  nonisolated func device(_ device: ICDevice, didCloseSessionWithError error: Error?) {
    DispatchQueue.main.async {
      guard device === self.camera else { return }
      self.camera = nil
      self.finish(error ?? ImageCapturePTP.Failure.disconnected)
    }
  }
  nonisolated func cameraDeviceDidEnableAccessRestriction(_ device: ICDevice) {
    DispatchQueue.main.async { if device === self.camera { self.close() } }
  }
  nonisolated func cameraDevice(_ camera: ICCameraDevice, didReceivePTPEvent eventData: Data) {
    DispatchQueue.main.async {
      if camera === self.camera { self.adapter?.receive(event: eventData) }
    }
  }

  // This transport consumes PTP packets, independent of the OS media catalog.
  nonisolated func cameraDeviceDidRemoveAccessRestriction(_ device: ICDevice) {}
  nonisolated func cameraDevice(_ camera: ICCameraDevice, didAdd items: [ICCameraItem]) {}
  nonisolated func cameraDevice(_ camera: ICCameraDevice, didRemove items: [ICCameraItem]) {}
  nonisolated func cameraDevice(_ camera: ICCameraDevice, didRenameItems items: [ICCameraItem]) {}
  nonisolated func cameraDeviceDidChangeCapability(_ camera: ICCameraDevice) {}
  nonisolated func deviceDidBecomeReady(withCompleteContentCatalog device: ICCameraDevice) {}
  nonisolated func cameraDevice(_ camera: ICCameraDevice, didReceiveThumbnail thumbnail: CGImage?,
                    for item: ICCameraItem, error: Error?) {}
  nonisolated func cameraDevice(_ camera: ICCameraDevice, didReceiveMetadata metadata: [AnyHashable: Any]?,
                    for item: ICCameraItem, error: Error?) {}
}
#endif
