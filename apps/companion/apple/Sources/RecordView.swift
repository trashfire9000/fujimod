import CompanionTypes
import SwiftUI

#if os(iOS)
import MetalKit
import MonitorPresentation
import MonitorUI
import OpenCineApple
import OpenCineMedia
import UIKit

/// Push-model Metal picture host driven by OpenCine's MonitorMetalPicturePresenter.
private struct MonitorMetalPictureView: UIViewRepresentable {
  let frameBuffer: LiveFrameBuffer

  func makeUIView(context: Context) -> MTKView {
    let view = MTKView()
    view.isPaused = true
    view.enableSetNeedsDisplay = true
    view.framebufferOnly = false
    view.isOpaque = true
    view.clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 1)
    view.contentMode = .scaleAspectFit
    view.autoResizeDrawable = true
    frameBuffer.attachMetalView(view)
    return view
  }

  func updateUIView(_ uiView: MTKView, context: Context) {
    frameBuffer.attachMetalView(uiView)
    uiView.setNeedsDisplay()
  }
}

/// The OpenCine field monitor: the shipped status row, system rail, View Assist palette,
/// camera values and floating scopes, placed by `FieldMonitorLayout` around the live picture.
struct RecordView: View {
  @EnvironmentObject private var session: Session
  @ObservedObject var frameBuffer: LiveFrameBuffer

  @State private var clean = false
  @State private var locked = false
  @State private var photoMode = false
  @State private var assistsExpanded = false
  @State private var toolUsage = MonitorToolUsage()
  @State private var gridEnabled = false
  @State private var guidesEnabled = false
  @State private var selectedControlCode: UInt16?
  @State private var scopeCenters: [ScopeID: CGPoint] = [:]
  @State private var scopeScales: [ScopeID: Double] = [:]
  @State private var orientationObserver = InterfaceOrientationObserver()

  @Environment(\.recordTabsVisible) private var tabsVisible

  private var screen: RecordScreen { session.view.record }

  var body: some View {
    GeometryReader { proxy in
      let safeArea = proxy.safeAreaInsets
      let canvasSize = LiveMonitorLayout.canvasSize(
        layoutSize: proxy.size, safeArea: safeArea, screenSize: nil)
      let layout = LiveMonitorLayout.fieldMonitor(
        size: canvasSize,
        safeArea: safeArea,
        sourceAspect: frameBuffer.sourceAspect,
        fill: false,
        showsValues: !clean && !screen.controls.isEmpty,
        showsBottomBars: !clean,
        valueCount: max(screen.controls.count, 3)
      )
      if let field = layout.presentation {
        monitor(layout: layout, field: field, canvasSize: canvasSize, safeArea: safeArea)
          .offset(x: -safeArea.leading, y: -safeArea.top)
      }
    }
    // Edge to edge, except above the tab bar while it shows.
    .ignoresSafeArea(edges: tabsVisible ? [.top, .horizontal] : .all)
    .background { MonitorTheme.canvas.ignoresSafeArea() }
    .statusBarHidden(true)
    .persistentSystemOverlays(.hidden)
    .onAppear {
      MonitorTheme.prepareResources()
      orientationObserver.start()
      loadStudioSampleIfNeeded(phase: screen.phase)
    }
    .onDisappear { orientationObserver.stop() }
    .onChange(of: screen.phase) { _, phase in loadStudioSampleIfNeeded(phase: phase) }
  }

  private func loadStudioSampleIfNeeded(phase: RecordPhase) {
    #if DEBUG
    if session.studio && phase != .idle { frameBuffer.loadStudioSampleIfNeeded() }
    #endif
  }

  private func monitor(
    layout: LiveMonitorLayout, field: FieldMonitorLayout, canvasSize: CGSize, safeArea: EdgeInsets
  ) -> some View {
    let canvas = CGRect(origin: .zero, size: canvasSize)
    let hud = !clean && screen.phase != .idle
    let pictureRect = resolvedPictureRect(
      layout: layout, field: field, canvas: canvas, clean: clean)
    return ZStack(alignment: .topLeading) {
      MonitorTheme.canvas

      // In portrait, keep the glowing recording border behind the full-bleed
      // picture so its inward shadow stays on the bezel and never tints the photo.
      if screen.isRecording && field.portrait {
        MonitorRecordingBorder()
          .frame(width: canvasSize.width, height: canvasSize.height)
          .allowsHitTesting(false)
      }

      pictureWell(rect: pictureRect)
        .liveModuleFrame(pictureRect)

      if hud && frameBuffer.policy.image.falseColor {
        falseColorReference(picture: pictureRect, field: field)
      }

      if hud && !activeScopes.isEmpty {
        scopes(field: field, pictureRect: pictureRect, canvas: canvas, safeArea: safeArea)
      }

      if !clean {
        statusRow(field: field)
          .frame(width: layout.topDeck.width, height: layout.topDeck.height, alignment: .topLeading)
          .position(x: layout.topDeck.midX, y: layout.topDeck.midY)
      }

      if hud && !screen.controls.isEmpty {
        cameraValues
          .liveModuleFrame(layout.capture)
          .disabled(locked)
      }

      if hud && selectedControlCode == nil {
        assistPalette(field: field, safeTop: safeArea.top)
      }

      if hud, let code = selectedControlCode,
        let control = screen.controls.first(where: { $0.code == code })
      {
        captureDrawer(control: control, above: layout.capture, canvas: canvas)
      }

      systemRail(field: field, layout: layout)

      if let error = screen.error, !clean {
        Text(error)
          .font(MonitorTheme.font(11, weight: .medium))
          .foregroundStyle(MonitorTheme.recording)
          .padding(.horizontal, 12)
          .padding(.vertical, 6)
          .monitorGlass(in: Capsule(), density: .compact)
          .position(x: pictureRect.midX, y: pictureRect.minY + 22)
          .accessibilityIdentifier("record.error")
      }

      if screen.isRecording {
        if field.portrait {
          RoundedRectangle(cornerRadius: 52)
            .stroke(MonitorTheme.recording, lineWidth: 3)
            .frame(width: canvasSize.width, height: canvasSize.height)
            .allowsHitTesting(false)
        } else {
          MonitorRecordingBorder()
            .frame(width: canvasSize.width, height: canvasSize.height)
            .allowsHitTesting(false)
        }
      }
    }
    .frame(width: canvasSize.width, height: canvasSize.height, alignment: .topLeading)
    .environment(\.interfaceLocked, locked)
  }

  private func resolvedPictureRect(
    layout: LiveMonitorLayout, field: FieldMonitorLayout, canvas: CGRect, clean: Bool
  ) -> CGRect {
    let aspect = max(0.25, frameBuffer.sourceAspect)
    if clean {
      // Enlarge the picture to use the full canvas freed by hiding HUD chrome.
      let fitW = canvas.width
      let fitH = fitW / aspect
      if fitH <= canvas.height {
        return CGRect(
          x: (canvas.width - fitW) / 2,
          y: (canvas.height - fitH) / 2,
          width: fitW,
          height: fitH)
      } else {
        let h = canvas.height
        let w = h * aspect
        return CGRect(
          x: (canvas.width - w) / 2,
          y: 0,
          width: w,
          height: h)
      }
    }
    if field.portrait {
      // Sit directly beneath the status row so there is no dead black band above
      // the picture and the scope band gets clean, uniform space below.
      return CGRect(
        x: layout.picture.minX,
        y: layout.topDeck.maxY + 10,
        width: layout.picture.width,
        height: layout.picture.height)
    }
    return layout.picture
  }

  // MARK: - Picture

  private func pictureWell(rect: CGRect) -> some View {
    ZStack {
      Color.black
      if frameBuffer.hasFrame {
        MonitorMetalPictureView(frameBuffer: frameBuffer)
      } else {
        idlePlaceholder
      }
      if frameBuffer.hasFrame && !clean {
        if gridEnabled { thirdsGrid.allowsHitTesting(false) }
        if guidesEnabled { frameGuides(in: rect.size).allowsHitTesting(false) }
        if let point = screen.focusPoint, screen.canShoot {
          focusFrame(point: point, in: rect.size).allowsHitTesting(false)
        }
      }
    }
    .frame(width: rect.width, height: rect.height)
    .clipped()
    .contentShape(Rectangle())
    .gesture(
      SpatialTapGesture().onEnded { value in
        if selectedControlCode != nil || assistsExpanded {
          selectedControlCode = nil
          assistsExpanded = false
          return
        }
        guard !locked, screen.canShoot, rect.width > 1, rect.height > 1 else { return }
        let cols = max(Int(screen.focusColumns), 1)
        let rows = max(Int(screen.focusRows), 1)
        let col = min(cols, Int(value.location.x / rect.width * CGFloat(cols)) + 1)
        let row = min(rows, Int(value.location.y / rect.height * CGFloat(rows)) + 1)
        session.record(.command(.focus(column: UInt8(max(col, 1)), row: UInt8(max(row, 1)))))
      }
    )
    .accessibilityIdentifier("record.viewfinder")
  }

  private var idlePlaceholder: some View {
    VStack(spacing: 14) {
      MonitorIcon.wifi
        .frame(width: 30, height: 30)
        .foregroundStyle(MonitorTheme.muted)
        .symbolEffect(.pulse, isActive: screen.phase == .connecting)
      Text(screen.status.isEmpty ? "Connect to your camera" : screen.status)
        .font(MonitorTheme.font(13, weight: .medium))
        .foregroundStyle(MonitorTheme.text)
        .multilineTextAlignment(.center)
      if screen.canSelectTransport {
        HStack(spacing: 4) {
          transportChip("HOTSPOT", transport: .personalHotspot, id: "record.transport.hotspot")
          transportChip("CAMERA AP", transport: .cameraRemoteAp, id: "record.transport.ap")
        }
        .padding(3)
        .monitorGlass(in: Capsule(), density: .compact)
      }
      if screen.canStart {
        Button {
          session.record(.start)
        } label: {
          Text("CONNECT")
            .font(MonitorTheme.font(12, weight: .semibold))
            .tracking(1.2)
            .foregroundStyle(MonitorTheme.onAccent)
            .padding(.horizontal, 22)
            .padding(.vertical, 10)
            .background(MonitorTheme.accent, in: Capsule())
        }
        .buttonStyle(MonitorButtonStyle())
        .accessibilityIdentifier("record.start")
      }
    }
    .padding(16)
  }

  private func transportChip(_ title: String, transport: RecordTransport, id: String) -> some View {
    let selected = screen.transport == transport
    return Button {
      session.record(.selectTransport(transport))
    } label: {
      Text(title)
        .font(MonitorTheme.font(10, weight: .semibold))
        .tracking(0.8)
        .foregroundStyle(selected ? MonitorTheme.onAccent : MonitorTheme.text)
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .background(selected ? MonitorTheme.accent : Color.clear, in: Capsule())
    }
    .buttonStyle(MonitorButtonStyle())
    .accessibilityIdentifier(id)
  }

  private var thirdsGrid: some View {
    Canvas { context, size in
      var path = Path()
      for i in 1...2 {
        let x = size.width * CGFloat(i) / 3
        let y = size.height * CGFloat(i) / 3
        path.move(to: CGPoint(x: x, y: 0))
        path.addLine(to: CGPoint(x: x, y: size.height))
        path.move(to: CGPoint(x: 0, y: y))
        path.addLine(to: CGPoint(x: size.width, y: y))
      }
      context.stroke(path, with: .color(.white.opacity(0.45)), lineWidth: 0.75)
    }
  }

  private func frameGuides(in size: CGSize) -> some View {
    let ratio: CGFloat = 2.39
    let width = min(size.width, size.height * ratio)
    let height = min(size.height, size.width / ratio)
    let box = CGRect(
      x: (size.width - width) / 2, y: (size.height - height) / 2, width: width, height: height)
    return ZStack(alignment: .topLeading) {
      Path { path in
        path.addRect(CGRect(origin: .zero, size: size))
        path.addRect(box)
      }
      .fill(Color.black.opacity(0.45), style: FillStyle(eoFill: true))
      Rectangle()
        .stroke(MonitorTheme.accent.opacity(0.8), lineWidth: 1)
        .frame(width: box.width, height: box.height)
        .offset(x: box.minX, y: box.minY)
      Text("2.39:1")
        .font(MonitorTheme.font(10, weight: .semibold))
        .foregroundStyle(MonitorTheme.accent)
        .offset(x: box.minX + 6, y: box.minY + 4)
    }
  }

  private func focusFrame(point: FocusPoint, in size: CGSize) -> some View {
    let cols = CGFloat(max(Int(screen.focusColumns), 1))
    let rows = CGFloat(max(Int(screen.focusRows), 1))
    let side = max(56, min(size.width / cols, size.height / rows) * 1.6)
    return RoundedRectangle(cornerRadius: 8, style: .continuous)
      .stroke(Color.white.opacity(0.9), lineWidth: 1.5)
      .frame(width: side, height: side)
      .position(
        x: (CGFloat(point.column) - 0.5) / cols * size.width,
        y: (CGFloat(point.row) - 0.5) / rows * size.height)
      .accessibilityIdentifier("record.focusFrame")
  }

  // MARK: - Status row

  private func statusRow(field: FieldMonitorLayout) -> some View {
    let status = MonitorStatusPresentation(
      recording: screen.phase == .idle ? nil : screen.isRecording,
      elapsedSeconds: screen.isRecording ? Int(screen.recordingSeconds) : nil,
      timecode: screen.phase == .idle ? nil : timecode(screen.recordingSeconds))
    return MonitorStatusChrome(
      layout: field, status: status, showsCompactTelemetry: false,
      storage: { headerReadout("CAMERA", screen.camera ?? "—") },
      format: {
        if field.portrait {
          modeReadout(label: "\(screen.camera ?? "CAMERA") · \(linkName)")
        } else {
          headerReadout("LINK", linkName)
        }
      },
      color: { headerReadout("FPS", frameRate) },
      mode: { modeReadout(label: "MODE") },
      link: { EmptyView() }
    )
  }

  private func headerReadout(_ label: String, _ value: String) -> some View {
    VStack(alignment: .leading, spacing: 2) {
      Text(label)
        .font(MonitorTheme.font(9, weight: .semibold))
        .tracking(0.9)
        .foregroundStyle(MonitorTheme.muted)
      Text(value)
        .font(MonitorTheme.font(13, weight: .medium))
        .foregroundStyle(MonitorTheme.text)
        .lineLimit(1)
    }
  }

  private func modeReadout(label: String) -> some View {
    Button {
      photoMode.toggle()
    } label: {
      VStack(alignment: .leading, spacing: 2) {
        Text(label)
          .font(MonitorTheme.font(9, weight: .semibold))
          .tracking(0.9)
          .foregroundStyle(MonitorTheme.muted)
        Text(photoMode ? "PHOTO" : "VIDEO")
          .font(MonitorTheme.font(13, weight: .medium))
          .foregroundStyle(MonitorTheme.accent)
      }
    }
    .buttonStyle(MonitorButtonStyle())
    .disabled(locked || screen.isRecording)
    .accessibilityLabel(photoMode ? "Photo mode" : "Video mode")
    .accessibilityIdentifier("record.mode")
  }

  private var linkName: String {
    screen.transport == .personalHotspot ? "HOTSPOT" : "CAMERA AP"
  }

  private var frameRate: String {
    frameBuffer.frameRate.map { String(format: "%.1f", $0) } ?? "—"
  }

  // MARK: - Camera values

  private var cameraValues: some View {
    MonitorControlGrid(columns: max(screen.controls.count, 1), spacing: 2, equalColumns: true) {
      ForEach(screen.controls, id: \.code) { control in
        let selected = selectedControlCode == control.code
        Button {
          withAnimation(.easeOut(duration: 0.16)) {
            selectedControlCode = selected ? nil : control.code
            assistsExpanded = false
          }
        } label: {
          MonitorReadout(valueLabel(control), active: selected) {
            Text(control.value)
          }
          .opacity(control.writable ? 1 : 0.55)
        }
        .buttonStyle(MonitorButtonStyle())
        .accessibilityLabel("\(control.label) \(control.value)")
        .accessibilityIdentifier("record.control.\(control.label.lowercased())")
      }
    }
    .padding(.horizontal, 6)
    .padding(.vertical, 6)
    .monitorGlass(in: RoundedRectangle(cornerRadius: 16, style: .continuous), density: .compact)
  }

  private func valueLabel(_ control: RecordControl) -> String {
    switch control.code {
    case 0x500d, 0xd219: "SHUTTER"
    case 0x5007, 0xd218: "IRIS"
    case 0x5010: "EV"
    case 0x500f, 0xd02a: "ISO"
    case 0x5005: "WB"
    default: control.label.uppercased()
    }
  }

  private func captureDrawer(control: RecordControl, above values: CGRect, canvas: CGRect) -> some View {
    let width = min(values.width, 360)
    return MonitorCapturePanel(
      title: valueLabel(control),
      subtitle: control.writable ? "" : "READ-ONLY",
      maximumHeight: 120,
      topCornerRadius: 16,
      bottomCornerRadius: 16,
      kind: .details,
      edge: .bottom,
      close: { selectedControlCode = nil }
    ) {
      if control.writable {
        HStack(spacing: 16) {
          stepButton("minus", label: "Decrease \(control.label)", id: "record.step.minus") {
            step(control.code, increment: false)
          }
          Text(control.value)
            .font(MonitorTheme.font(19, weight: .semibold))
            .monospacedDigit()
            .foregroundStyle(MonitorTheme.text)
            .frame(minWidth: 96)
            .accessibilityIdentifier("record.drawer.value")
          stepButton("plus", label: "Increase \(control.label)", id: "record.step.plus") {
            step(control.code, increment: true)
          }
        }
        .padding(.vertical, 6)
      } else {
        Text("Set on the camera")
          .font(MonitorTheme.font(12, weight: .medium))
          .foregroundStyle(MonitorTheme.muted)
          .padding(.vertical, 10)
      }
    }
    .frame(width: width)
    .position(x: values.midX, y: max(canvas.minY + 70, values.minY - 62))
    .accessibilityIdentifier("record.captureDrawer")
  }

  private func stepButton(
    _ symbol: String, label: String, id: String, action: @escaping () -> Void
  ) -> some View {
    Button(action: action) {
      Image(systemName: symbol)
        .font(.system(size: 16, weight: .semibold))
        .foregroundStyle(MonitorTheme.text)
        .frame(width: 52, height: 38)
        .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 10))
    }
    .buttonStyle(MonitorButtonStyle())
    .disabled(!screen.canShoot)
    .accessibilityLabel(label)
    .accessibilityIdentifier(id)
  }

  private func step(_ code: UInt16, increment: Bool) {
    switch code {
    case 0x500d, 0xd219: session.record(.command(.stepShutter(increment)))
    case 0x5007, 0xd218: session.record(.command(.stepAperture(increment)))
    case 0x5010: session.record(.command(.stepCompensation(increment)))
    default: session.record(.command(.stepProperty(code: code, increment: increment)))
    }
  }

  // MARK: - System rail

  private func systemRail(field: FieldMonitorLayout, layout: LiveMonitorLayout) -> some View {
    MonitorSystemControls(
      layout: field,
      visibility: .init(lock: !clean, settings: !clean, media: !clean, record: true, display: true)
    ) {
      MonitorLockButton(locked: $locked, side: layout.lock.width)
        .accessibilityIdentifier("record.lock")
    } settings: {
      settingsMenu(size: layout.settings.size)
    } media: {
      MonitorChromeButton("Review", size: layout.media.size) {
        session.send(.navigate(.review))
      } label: {
        MonitorIcon.film.frame(width: layout.media.width * 29 / 54, height: layout.media.height * 29 / 54)
      }
      .disabled(locked)
      .accessibilityIdentifier("record.media")
    } record: {
      recordButton(diameter: layout.record.width)
    } display: {
      MonitorDisplayButton(clean: clean, size: layout.disp.size, enabled: !locked) {
        withAnimation(.easeOut(duration: 0.16)) {
          clean.toggle()
          assistsExpanded = false
          selectedControlCode = nil
        }
      }
      .accessibilityIdentifier("record.disp")
    }
  }

  private func settingsMenu(size: CGSize) -> some View {
    Menu {
      if screen.canSelectTransport {
        Picker("Connection", selection: Binding(
          get: { screen.transport },
          set: { session.record(.selectTransport($0)) }
        )) {
          Text("Personal Hotspot").tag(RecordTransport.personalHotspot)
          Text("Camera Remote AP").tag(RecordTransport.cameraRemoteAp)
        }
      }
      if screen.canStart {
        Button("Connect", systemImage: "wifi") { session.record(.start) }
      }
      if screen.canStop {
        Button("Disconnect", systemImage: "wifi.slash", role: .destructive) { session.record(.stop) }
      }
      Divider()
      Button("Close Monitor", systemImage: "xmark") { session.send(.navigate(.camera)) }
    } label: {
      MonitorIcon.settings
        .frame(width: size.width * 29 / 54, height: size.height * 29 / 54)
        .foregroundStyle(MonitorTheme.text.opacity(0.86))
        .frame(width: size.width, height: size.height)
        .monitorGlass(in: RoundedRectangle(cornerRadius: 14, style: .continuous))
    }
    .disabled(locked)
    .opacity(locked ? 0.4 : 1)
    .accessibilityLabel("Monitor settings")
    .accessibilityIdentifier("record.settings")
  }

  private func recordButton(diameter: CGFloat) -> some View {
    Button {
      session.record(.command(photoMode ? .shutter : .toggleMovie))
    } label: {
      MonitorRecordLamp(diameter: diameter, recording: screen.isRecording, photo: photoMode)
        .frame(width: diameter, height: diameter)
        .contentShape(Circle())
    }
    .buttonStyle(MonitorButtonStyle())
    .disabled(!screen.canShoot)
    .opacity(screen.canShoot ? 1 : 0.4)
    .sensoryFeedback(.impact(weight: .heavy), trigger: screen.isRecording)
    .accessibilityLabel(photoMode ? "Take photo" : screen.isRecording ? "Stop recording" : "Start recording")
    .accessibilityIdentifier("record.movie")
  }

  // MARK: - View Assist palette

  private var assistTools: [MonitorToolItem] {
    let p = frameBuffer.policy
    func item(_ id: String, _ title: String, _ on: Bool, _ label: String, badge: String? = nil) -> MonitorToolItem {
      MonitorToolItem(
        id: id, title: title, enabled: on, hasOptions: false, accessibilityLabel: label,
        accessibilityIdentifier: "record.assist.\(id)", badge: badge)
    }
    return [
      item("peaking", "PEAK", p.image.peaking, "Focus Peaking"),
      item("falseColor", "FALSE", p.image.falseColor, "False Color"),
      item("zebras", "ZEBRA", p.image.zebra, "Zebras"),
      item("waveform", "WAVE", p.waveform, "Waveform"),
      item("parade", "PARADE", p.parade, "RGB Parade"),
      item("histogram", "HISTO", p.histogram, "Histogram"),
      item("vectorscope", "VECTOR", p.vectorscope, "Vectorscope"),
      item("traffic", "LIGHTS", p.trafficLights, "Traffic Lights"),
      item("grid", "GRID", gridEnabled, "Grid"),
      item("guides", "GUIDES", guidesEnabled, "Frame Guides", badge: "2.39"),
    ]
  }

  private func assistPalette(field: FieldMonitorLayout, safeTop: CGFloat) -> some View {
    let tools = assistTools
    let (metrics, frame) = MonitorAssistPaletteLayout.fieldMonitor(
      field, toolCount: tools.count, safeTop: Double(safeTop))
    return MonitorAssistPalette(
      tools: tools,
      layout: metrics,
      usage: $toolUsage,
      expanded: $assistsExpanded,
      onToggle: toggleAssist,
      onOptions: toggleAssist,
      accessibilityPrefix: "record.assist"
    ) { id in
      assistIcon(id)
    }
    .opacity(locked ? 0.4 : 1)
    .allowsHitTesting(!locked)
    .position(x: frame.midX, y: frame.midY)
    .zIndex(6)
  }

  private func assistIcon(_ id: String) -> MonitorAssistIcon {
    switch id {
    case "waveform": .waveform
    case "parade": .rgbParade
    case "histogram": .histogram
    case "vectorscope": .vectorscope
    case "traffic": .trafficLights
    case "falseColor": .falseColor
    case "zebras": .zebra
    case "peaking": .peaking
    case "grid": .grid
    default: .frameGuide
    }
  }

  private func toggleAssist(_ id: String) {
    var next = frameBuffer.policy
    switch id {
    case "waveform": next.waveform.toggle()
    case "parade": next.parade.toggle()
    case "histogram": next.histogram.toggle()
    case "vectorscope": next.vectorscope.toggle()
    case "traffic": next.trafficLights.toggle()
    case "falseColor": next.image.falseColor.toggle()
    case "zebras": next.image.zebra.toggle()
    case "peaking": next.image.peaking.toggle()
    case "grid": gridEnabled.toggle()
    case "guides": guidesEnabled.toggle()
    default: break
    }
    if next != frameBuffer.policy { frameBuffer.policy = next }
  }

  // MARK: - False color reference

  private func falseColorReference(picture: CGRect, field: FieldMonitorLayout) -> some View {
    let plan = MonitorFalseColorReferencePlan(
      scale: frameBuffer.policy.falseColorScale,
      transfer: frameBuffer.scopeBundle.transfer,
      clipByte: max(1, min(255, frameBuffer.scopeBundle.clipByte)))
    let values = MonitorFalseColorReferenceValues(
      subtitle: "STOPS · REC.709",
      segments: plan.segments.enumerated().map { index, segment in
        MonitorFalseColorReferenceSegment(
          id: index, lowerFraction: segment.lowerFraction, upperFraction: segment.upperFraction,
          red: Double(segment.band.red), green: Double(segment.band.green),
          blue: Double(segment.band.blue))
      },
      markers: plan.markers.enumerated().map { index, marker in
        MonitorFalseColorReferenceMarker(id: index, label: marker.label, fraction: marker.fraction)
      })
    let width = min(picture.width - 24, 340)
    return MonitorFalseColorReference(values: values, inspector: false)
      .frame(width: width)
      .position(x: picture.midX, y: picture.minY + 40)
      .allowsHitTesting(false)
      .accessibilityIdentifier("record.falseColorLegend")
  }

  // MARK: - Floating scopes

  private enum ScopeID: String, CaseIterable {
    case waveform, parade, histogram, vectorscope, traffic

    var baseSize: CGSize {
      switch self {
      case .waveform: MonitorScopePanelSize.waveform
      case .parade: MonitorScopePanelSize.parade
      case .histogram: MonitorScopePanelSize.histogram
      case .vectorscope: MonitorScopePanelSize.vectorscope
      case .traffic: MonitorScopePanelSize.trafficLights
      }
    }
  }

  private var activeScopes: [ScopeID] {
    let p = frameBuffer.policy
    return ScopeID.allCases.filter {
      switch $0 {
      case .waveform: p.waveform
      case .parade: p.parade
      case .histogram: p.histogram
      case .vectorscope: p.vectorscope
      case .traffic: p.trafficLights
      }
    }
  }

  private func scopes(
    field: FieldMonitorLayout, pictureRect: CGRect, canvas: CGRect, safeArea: EdgeInsets
  ) -> some View {
    let clearance = field.scopeClearance(safeArea: MonitorSafeArea(
      top: safeArea.top, leading: safeArea.leading, bottom: safeArea.bottom,
      trailing: safeArea.trailing))
    let bounds = MonitorScopePanelPlacement.bounds(in: canvas, clearance: EdgeInsets(
      top: clearance.top, leading: clearance.leading, bottom: clearance.bottom,
      trailing: clearance.trailing))
    let obstacles = field.scopeObstacles(
      [.status, .telemetry, .lock, .settings, .media, .record, .display, .values, .tools]
    ).map(\.cgRect)
    let picture = pictureRect
    let bundle = frameBuffer.scopeBundle
    let revision = frameBuffer.scopeRevision
    let sideMargin: CGFloat = 12
    let portraitTop = pictureRect.maxY + (frameBuffer.policy.image.falseColor ? 54 : 12)
    let portraitBottom = min(field.values.cgRect.minY, field.assists.cgRect.minY) - 10
    let portraitBand = CGRect(
      x: sideMargin,
      y: portraitTop,
      width: max(120, canvas.width - sideMargin * 2),
      height: max(84, portraitBottom - portraitTop))
    let seats = field.portrait ? portraitSeats(activeScopes, band: portraitBand) : [:]
    return ZStack(alignment: .topLeading) {
      ForEach(activeScopes, id: \.self) { scope in
        let seat = seats[scope]
        let scale = scopeScales[scope] ?? 1
        let base = seat?.size ?? scope.baseSize
        let preferred = CGSize(
          width: (base.width * scale).rounded(),
          height: (base.height * scale).rounded())
        let layout = MonitorScopePanelLayout(
          baseSize: seat?.size ?? scope.baseSize,
          preferredSize: preferred,
          center: scopeCenters[scope] ?? seat?.center
            ?? defaultCenter(
              scope, size: preferred, picture: picture, statusBottom: field.status.cgRect.maxY),
          scale: scale,
          canvas: canvas,
          movementBounds: field.portrait ? portraitBand : bounds,
          obstacles: field.portrait ? [] : obstacles)
        MonitorMovableScopePanel(
          layout: layout,
          enabled: !locked,
          resizeLabel: scope.rawValue,
          onMove: { move in
            if case .changed(let point) = move { scopeCenters[scope] = point }
          },
          onResize: { scopeScales[scope] = min(1.6, max(0.6, $0)) },
          onResetSize: {
            scopeScales[scope] = nil
            scopeCenters[scope] = nil
          }
        ) {
          scopePlate(scope, bundle: bundle, revision: revision, size: layout.size)
        }
      }
    }
  }

  /// Portrait seats all active scopes directly below the picture with a shared
  /// height, equal widths, even 10pt gutters, and clean 12pt side margins.
  private func portraitSeats(_ scopes: [ScopeID], band: CGRect) -> [ScopeID: (center: CGPoint, size: CGSize)] {
    guard !scopes.isEmpty, band.width > 40, band.height > 40 else { return [:] }
    let gap: CGFloat = 10
    let maxPerRow = min(scopes.count, 3)
    let rowCount = Int((Double(scopes.count) / Double(maxPerRow)).rounded(.up))
    let panelW = floor((band.width - gap * CGFloat(max(maxPerRow - 1, 0))) / CGFloat(max(maxPerRow, 1)))
    let maxRowH = floor((band.height - gap * CGFloat(max(rowCount - 1, 0))) / CGFloat(max(rowCount, 1)))
    let panelH = min(maxRowH, max(76, floor(panelW * 0.72)))

    var seats: [ScopeID: (center: CGPoint, size: CGSize)] = [:]
    for (index, scope) in scopes.enumerated() {
      let row = index / maxPerRow
      let col = index % maxPerRow
      let itemsInRow = min(maxPerRow, scopes.count - row * maxPerRow)
      let rowW = CGFloat(itemsInRow) * panelW + CGFloat(max(itemsInRow - 1, 0)) * gap
      let startX = band.midX - rowW / 2
      let cx = startX + CGFloat(col) * (panelW + gap) + panelW / 2
      let cy = band.minY + CGFloat(row) * (panelH + gap) + panelH / 2
      seats[scope] = (CGPoint(x: cx, y: cy), CGSize(width: panelW, height: panelH))
    }
    return seats
  }

  /// Unmoved landscape scopes start at the picture's corners, as the shipped monitor seats them.
  /// Traffic lights sit at the left edge, between the status row and the histogram.
  private func defaultCenter(
    _ scope: ScopeID, size: CGSize, picture: CGRect, statusBottom: CGFloat
  ) -> CGPoint {
    let inset: CGFloat = 10
    let left = picture.minX + inset + size.width / 2
    let right = picture.maxX - inset - size.width / 2
    let top = picture.minY + inset + size.height / 2
    let bottom = picture.maxY - inset - size.height / 2
    return switch scope {
    case .histogram: CGPoint(x: left, y: bottom)
    case .waveform: CGPoint(x: right, y: bottom)
    case .parade: CGPoint(x: right, y: top)
    case .vectorscope: CGPoint(x: left, y: top)
    case .traffic:
      CGPoint(
        x: left,
        y: (max(picture.minY, statusBottom) + inset + picture.maxY - 2 * inset
          - ScopeID.histogram.baseSize.height) / 2)
    }
  }

  @ViewBuilder
  private func scopePlate(_ scope: ScopeID, bundle: ScopeAssistBundle, revision: UInt64, size: CGSize)
    -> some View
  {
    switch scope {
    case .waveform:
      MonitorScopePanelPlate(title: "WAVE", chip: "LUMA", size: size) {
        continuousWaveformView(image: frameBuffer.waveformImage, size: size)
      }
      .accessibilityIdentifier("record.scope.waveform")
    case .parade:
      MonitorScopePanelPlate(title: "PARADE", chip: "RGB", size: size) {
        MonitorWaveformScopePlot(
          samples: bundle.samples, trail: bundle.trailSamples, mode: .parade(.rgb),
          axis: bundle.levelAxis ?? ScopeLevelAxis(transfer: bundle.transfer, clipByte: bundle.clipByte),
          revision: revision, intensity: 1, size: size)
      }
      .accessibilityIdentifier("record.scope.parade")
    case .histogram:
      MonitorScopePanelPlate(title: "HISTO", chip: "RGBL", size: size) {
        MonitorHistogramScopePlot(
          display: bundle.histogramDisplay, traffic: bundle.traffic, showTrafficLights: false,
          axis: bundle.levelAxis)
      }
      .accessibilityIdentifier("record.scope.histogram")
    case .vectorscope:
      MonitorScopePanelPlate(title: "VECTOR", chip: "709", size: size) {
        MonitorVectorscopeScopePlot(
          points: bundle.vectorscopePoints, trail: bundle.trailVectorscopePoints, revision: revision)
      }
      .accessibilityIdentifier("record.scope.vectorscope")
    case .traffic:
      MonitorScopePanelPlate(title: "TL", chip: "", size: size) {
        MonitorTrafficLightsMeter(reading: bundle.traffic)
          .padding(.top, 18)
          .padding(.horizontal, 6)
          .padding(.bottom, 6)
      }
      .accessibilityIdentifier("record.scope.traffic")
    }
  }

  /// Renders the 256×128 accumulated luma phosphor trace stretched across the
  /// full waveform plot rect with calibrated 0 / 18% / 100 IRE guide lines.
  private func continuousWaveformView(image: CGImage?, size: CGSize) -> some View {
    let plot = MonitorWaveformAxis.plotRect(in: size)
    return ZStack(alignment: .topLeading) {
      if let image {
        Image(decorative: image, scale: 1, orientation: .up)
          .interpolation(.high)
          .resizable()
          .frame(width: plot.width, height: plot.height)
          .offset(x: plot.minX, y: plot.minY)
      }
      Canvas { context, canvasSize in
        let rect = MonitorWaveformAxis.plotRect(in: canvasSize)
        func guide(_ ire: Double, color: Color, dashed: Bool) {
          let y = MonitorWaveformAxis.scaleLineY(ire, rect)
          var path = Path()
          path.move(to: CGPoint(x: rect.minX, y: y))
          path.addLine(to: CGPoint(x: rect.maxX, y: y))
          let style = dashed ? StrokeStyle(lineWidth: 1, dash: [4, 3]) : StrokeStyle(lineWidth: 1)
          context.stroke(path, with: .color(color), style: style)
        }
        guide(100, color: MonitorScopePalette.clip.opacity(0.75), dashed: true)
        guide(41, color: MonitorScopePalette.middle.opacity(0.65), dashed: false)
        guide(0, color: MonitorScopePalette.clip.opacity(0.75), dashed: true)
      }
      .frame(width: size.width, height: size.height)
      .allowsHitTesting(false)
    }
  }

  private func timecode(_ seconds: UInt32) -> String {
    String(format: "%02d:%02d:%02d", seconds / 3600, (seconds % 3600) / 60, seconds % 60)
  }
}
#else
struct RecordView: View {
  @EnvironmentObject private var session: Session
  @ObservedObject var frameBuffer: LiveFrameBuffer

  private var screen: RecordScreen { session.view.record }

  var body: some View {
    VStack(spacing: 12) {
      ZStack {
        Color.black
        if let cgImage = frameBuffer.image {
          Image(decorative: cgImage, scale: 1, orientation: .up)
            .resizable()
            .scaledToFit()
        } else {
          Text(screen.status.isEmpty ? "Ready to monitor" : screen.status)
            .foregroundStyle(.secondary)
        }
      }
      .frame(maxWidth: .infinity, maxHeight: .infinity)
      .clipShape(RoundedRectangle(cornerRadius: 10))

      HStack(spacing: 12) {
        if screen.canStart {
          Button("Connect Live View") { session.record(.start) }
            .buttonStyle(.borderedProminent)
        }
        if screen.canStop {
          Button("Stop") { session.record(.stop) }
            .buttonStyle(.bordered)
        }
        if screen.canShoot {
          Button("Shutter") { session.record(.command(.shutter)) }
          Button(screen.isRecording ? "Stop Rec" : "Record") {
            session.record(.command(.toggleMovie))
          }
        }
      }
    }
    .padding()
  }
}
#endif
