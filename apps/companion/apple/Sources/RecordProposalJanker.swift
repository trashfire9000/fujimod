import CompanionTypes
import SwiftUI

#if os(iOS)
import MonitorPresentation
import MonitorUI
import OpenCineApple

/// Janker's Record proposal, built around the X70's control ring: the shutter sits inside a
/// ring you turn with your thumb, like the ring around the lens. Tap a camera value to choose
/// what the ring turns; tap either side of the ring for one step. With Q open, the ring turns
/// the selected Q setting instead, as the rear dial does in the camera's Q menu. PHOTO and
/// VIDEO share the picture, ring and Q menu; VIDEO adds OpenCine's assists, scopes, timecode
/// and a tally.
struct JankerRecordView: View {
  @EnvironmentObject private var session: Session
  @ObservedObject var frameBuffer: LiveFrameBuffer

  @AppStorage("JankerRecordMode") private var mode = Mode.photo
  @AppStorage("JankerGrid") private var grid = false
  @AppStorage("JankerPhotoHistogram") private var photoHistogram = true
  @AppStorage("JankerPhotoPeaking") private var photoPeaking = false
  @AppStorage("JankerVideoPeaking") private var videoPeaking = true
  @AppStorage("JankerVideoZebras") private var videoZebras = false
  @AppStorage("JankerVideoFalseColor") private var videoFalseColor = false
  @AppStorage("JankerVideoWaveform") private var videoWaveform = true
  @AppStorage("JankerVideoHistogram") private var videoHistogram = true

  @AppStorage("JankerRingCode") private var ringCode = 0x5010
  @State private var ringAngle: Double = 0
  @State private var ringLast: Double?
  @State private var ringTravel: Double = 0
  @State private var ringMoved: Double = 0
  @State private var jogSteps = 0
  @State private var blink = false
  @State private var quickMenuOpen = false
  @State private var quickCode: UInt16?

  enum Mode: String {
    case photo
    case video
  }

  private static let accent = Color(red: 1, green: 0.8, blue: 0.24)
  private static let tally = Color(red: 1, green: 0.23, blue: 0.19)
  /// Degrees of thumb travel per camera step.
  private static let ringDetent: Double = 22
  private static let ringOuter: CGFloat = 212
  private static let arcRadius: CGFloat = 142

  private var screen: RecordScreen { session.view.record }
  private var live: Bool { screen.phase != .idle && screen.phase != .connecting }
  /// The camera value the ring turns.
  private var ringControl: RecordControl? {
    screen.controls.first { Int($0.code) == ringCode } ?? screen.controls.first { $0.code == 0x5010 }
      ?? screen.controls.first
  }

  var body: some View {
    GeometryReader { proxy in
      if proxy.size.width > proxy.size.height {
        landscape(proxy.size, safe: proxy.safeAreaInsets)
      } else {
        portrait(proxy.size)
      }
    }
    .background(Color.black.ignoresSafeArea())
    .statusBarHidden(true)
    .persistentSystemOverlays(.hidden)
    .preferredColorScheme(.dark)
    .sensoryFeedback(.selection, trigger: jogSteps)
    .onAppear(perform: applyPolicy)
    .onChange(of: assistState) { _, _ in applyPolicy() }
  }

  // MARK: - Layouts

  private func portrait(_ size: CGSize) -> some View {
    let pictureHeight = size.width / max(frameBuffer.sourceAspect, 0.1)
    let deck = Self.arcRadius + 24 + Self.ringOuter / 2 + 6
    let fixed = 36 + 4 + pictureHeight + 52 + deck + 34
    let scopeStripFits = mode == .video && (videoWaveform || videoHistogram) && size.height - fixed >= 112
    return VStack(spacing: 0) {
      topBar
        .frame(height: 36)
        .padding(.horizontal, 16)
      Spacer(minLength: 4)
      picture(CGSize(width: size.width, height: pictureHeight), compactScopes: !scopeStripFits)
      if scopeStripFits {
        scopeStrip(width: size.width)
          .padding(.top, 10)
      }
      tray
        .frame(height: 44)
        .padding(.top, 8)
        .opacity(quickMenuOpen ? 0 : 1)
        .allowsHitTesting(!quickMenuOpen)
      Spacer(minLength: 0)
      ringDeck(width: size.width)
      modeSwitch(axis: .horizontal)
        .frame(height: 30)
        .padding(.bottom, 4)
    }
    .frame(width: size.width, height: size.height)
    .overlay(alignment: .bottom) {
      // Over the picture's lower edge, clear of the ring that turns the selected setting.
      if quickMenuOpen {
        quickMenu(width: size.width - 16)
          .padding(.bottom, 34 + 6 + Self.ringOuter + 8)
          .transition(.move(edge: .bottom).combined(with: .opacity))
      }
    }
  }

  /// The picture fills the whole screen height, edge to edge; the rails sit in the
  /// space beside it and over its edges where the screen is too narrow.
  private func landscape(_ size: CGSize, safe: EdgeInsets) -> some View {
    let screenSize = CGSize(
      width: size.width + safe.leading + safe.trailing, height: size.height + safe.top + safe.bottom)
    let aspect = max(frameBuffer.sourceAspect, 0.1)
    let pictureSize =
      screenSize.width / aspect <= screenSize.height
      ? CGSize(width: screenSize.width, height: screenSize.width / aspect)
      : CGSize(width: screenSize.height * aspect, height: screenSize.height)
    let scrim = { (edge: UnitPoint, toward: UnitPoint) in
      LinearGradient(colors: [.black.opacity(0.65), .black.opacity(0)], startPoint: edge, endPoint: toward)
    }
    return ZStack {
      ZStack(alignment: .bottom) {
        picture(pictureSize, compactScopes: true)
        tray
          .padding(.horizontal, 10)
          .padding(.vertical, 8)
          .background(.black.opacity(0.55), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
          .padding(.bottom, 8 + safe.bottom)
          .opacity(quickMenuOpen ? 0 : 1)
          .allowsHitTesting(!quickMenuOpen)
      }
      .frame(width: pictureSize.width, height: pictureSize.height)
      .overlay(alignment: .bottom) {
        if quickMenuOpen {
          quickMenu(width: min(pictureSize.width - 40, 460))
            .padding(.bottom, 8 + safe.bottom)
            .transition(.move(edge: .bottom).combined(with: .opacity))
        }
      }
      .position(x: screenSize.width / 2 - safe.leading, y: screenSize.height / 2 - safe.top)

      HStack(spacing: 0) {
        VStack(alignment: .leading, spacing: 0) {
          linkStatus
            .frame(height: 30)
          statusReadouts(compact: true)
            .padding(.top, 4)
          Spacer(minLength: 6)
          valueStrip(axis: .vertical)
          Spacer(minLength: 6)
          if mode == .video { timecode } else { Color.clear.frame(height: 24) }
        }
        .padding(.vertical, 8)
        .frame(width: 80)
        .background(scrim(.leading, .trailing).padding(.leading, -safe.leading).ignoresSafeArea())

        Spacer(minLength: 0)

        VStack(spacing: 0) {
          reviewButton
          Spacer(minLength: 6)
          modeSwitch(axis: .vertical)
          controlRing(outer: 112, shutterSize: 60)
            .padding(.vertical, 10)
          Spacer(minLength: 6)
          quickButton
        }
        .padding(.vertical, 12)
        .frame(width: 112)
        .background(scrim(.trailing, .leading).padding(.trailing, -safe.trailing).ignoresSafeArea())
      }
      .frame(width: size.width, height: size.height)
    }
    .frame(width: size.width, height: size.height)
  }

  // MARK: - Status

  private var topBar: some View {
    HStack {
      linkStatus
      Spacer()
      if mode == .video {
        HStack(spacing: 8) {
          if let battery = readout(0xd242) { batteryIcon(battery) }
          timecode
        }
      } else {
        statusReadouts(compact: false)
      }
    }
  }

  private func readout(_ code: UInt16) -> String? {
    screen.readouts.first { $0.code == code }?.value
  }

  /// Exposure mode, focus mode, shots left and battery, as the camera reports them.
  @ViewBuilder private func statusReadouts(compact: Bool) -> some View {
    let layout = compact ? AnyLayout(VStackLayout(alignment: .leading, spacing: 3)) : AnyLayout(HStackLayout(spacing: 9))
    layout {
      HStack(spacing: 6) {
        if let mode = readout(0x500e) {
          Text(mode)
            .font(.system(size: 11, weight: .heavy))
            .foregroundStyle(.black)
            .frame(width: 17, height: 17)
            .background(.white, in: RoundedRectangle(cornerRadius: 3))
            .accessibilityLabel("Mode \(mode)")
        }
        if let focus = readout(0x500a) { Text(focus) }
      }
      HStack(spacing: 6) {
        if let shots = readout(0xd229) { Text(shots) }
        if let battery = readout(0xd242) { batteryIcon(battery) }
      }
    }
    .font(.system(size: 12, weight: .semibold).monospacedDigit())
    .foregroundStyle(.white.opacity(0.85))
    .accessibilityElement(children: .combine)
    .accessibilityIdentifier("janker.status")
  }

  /// Draws the camera's battery bars from a value such as "2/3".
  private func batteryIcon(_ value: String) -> some View {
    let parts = value.split(separator: "/").compactMap { Int($0) }
    let bars = parts.count == 2 ? parts[0] : 0
    let total = parts.count == 2 ? max(parts[1], 1) : 3
    return HStack(spacing: 1) {
      HStack(spacing: 1.5) {
        ForEach(0..<total, id: \.self) { index in
          RoundedRectangle(cornerRadius: 0.5)
            .fill(index < bars ? Color.white : Color.white.opacity(0.15))
            .frame(width: 4.5, height: 7)
        }
      }
      .padding(2)
      .overlay(RoundedRectangle(cornerRadius: 2.5).strokeBorder(.white.opacity(0.8), lineWidth: 1))
      RoundedRectangle(cornerRadius: 0.5)
        .fill(.white.opacity(0.8))
        .frame(width: 1.5, height: 4)
    }
    .foregroundStyle(bars <= 0 ? Self.tally : .white)
    .accessibilityLabel("Battery \(bars) of \(total)")
  }

  private var linkStatus: some View {
    Menu {
      Picker(
        "Connection",
        selection: Binding(
          get: { screen.transport },
          set: { session.record(.selectTransport($0)) })
      ) {
        Label("Personal Hotspot", systemImage: "personalhotspot").tag(RecordTransport.personalHotspot)
        Label("Camera Remote", systemImage: "wifi").tag(RecordTransport.cameraRemoteAp)
      }
      .disabled(!screen.canSelectTransport)
      if screen.canStop {
        Button("Disconnect", systemImage: "xmark.circle", role: .destructive) { session.record(.stop) }
      } else {
        Button("Connect", systemImage: "link") { session.record(.start) }
          .disabled(!screen.canStart)
      }
    } label: {
      HStack(spacing: 6) {
        Circle()
          .fill(linkColor)
          .frame(width: 7, height: 7)
        VStack(alignment: .leading, spacing: 0) {
          Text(screen.camera ?? "No camera")
            .font(.system(size: 13, weight: .semibold))
            .foregroundStyle(.white)
          Text(screen.transport == .personalHotspot ? "Hotspot" : "Camera Remote")
            .font(.system(size: 10, weight: .medium))
            .foregroundStyle(.white.opacity(0.55))
        }
      }
    }
    .accessibilityIdentifier("janker.link")
  }

  private var linkColor: Color {
    switch screen.phase {
    case .idle: .gray
    case .connecting, .stopping: .orange
    case .live, .capturing, .recording: .green
    }
  }

  private var timecode: some View {
    HStack(spacing: 5) {
      Circle()
        .fill(screen.isRecording ? .white : Self.tally)
        .frame(width: 6, height: 6)
      Text(screen.isRecording ? formatTimecode(screen.recordingSeconds) : "STBY")
        .font(.system(size: 13, weight: .semibold).monospacedDigit())
        .fixedSize()
    }
    .fixedSize()
    .foregroundStyle(.white)
    .padding(.horizontal, 9)
    .frame(height: 24)
    .background(screen.isRecording ? Self.tally : Color.white.opacity(0.12), in: Capsule())
    .accessibilityIdentifier("janker.timecode")
  }

  // MARK: - Picture

  private func picture(_ size: CGSize, compactScopes: Bool) -> some View {
    let shape = Rectangle()
    return ZStack(alignment: .topLeading) {
      Color(white: 0.06)
      if live || frameBuffer.hasFrame {
        RecordLivePicture(frameBuffer: frameBuffer)
      }
      if !live {
        idle
      }
      if grid {
        thirds(size)
      }
      if let point = screen.focusPoint, live, screen.focusColumns > 0, screen.focusRows > 0 {
        focusBox(point, in: size)
      }
      if live {
        pictureScopes(size, compact: compactScopes)
        pictureBadges
      }
      Color.black
        .opacity(blink ? 0.85 : 0)
        .allowsHitTesting(false)
    }
    .frame(width: size.width, height: size.height)
    .clipShape(shape)
    .overlay(
      shape
        .strokeBorder(Self.tally, lineWidth: 3)
        .opacity(screen.isRecording ? 1 : 0)
        .allowsHitTesting(false)
    )
    .contentShape(shape)
    .gesture(
      SpatialTapGesture().onEnded { focus(at: $0.location, in: size) }
        .simultaneously(with: DragGesture(minimumDistance: 36).onEnded(swipeMode))
    )
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier("janker.picture")
  }

  /// The film simulation (PHOTO) and focus lock, on the picture's lower corners.
  private var pictureBadges: some View {
    VStack {
      Spacer()
      HStack(alignment: .bottom) {
        if mode == .photo, let film = screen.settings.first(where: { $0.code == 0xd001 }) {
          Button {
            withAnimation(.snappy(duration: 0.25)) {
              quickCode = film.code
              quickMenuOpen = true
            }
          } label: {
            Text(film.value)
              .font(.system(size: 11, weight: .semibold))
              .tracking(0.4)
              .foregroundStyle(.white)
              .padding(.horizontal, 8)
              .frame(height: 22)
              .background(.black.opacity(0.5), in: Capsule())
          }
          .buttonStyle(.plain)
          .accessibilityLabel("Film Simulation \(film.value)")
          .accessibilityIdentifier("janker.film")
        }
        Spacer()
        if screen.focusPoint != nil {
          Button {
            session.record(.command(.unlockFocus))
          } label: {
            Text("AF-L")
              .font(.system(size: 11, weight: .bold))
              .foregroundStyle(.black)
              .padding(.horizontal, 8)
              .frame(height: 22)
              .background(Self.accent, in: Capsule())
          }
          .buttonStyle(.plain)
          .disabled(!screen.canShoot)
          .accessibilityLabel("Unlock Focus")
          .accessibilityIdentifier("janker.focusLock")
        }
      }
    }
    .padding(8)
  }

  private var idle: some View {
    VStack(spacing: 12) {
      Image(systemName: "camera.viewfinder")
        .font(.system(size: 36, weight: .light))
        .foregroundStyle(.white.opacity(0.5))
      Text(screen.phase == .connecting ? "Connecting…" : (screen.error ?? "Not connected"))
        .font(.system(size: 14, weight: .medium))
        .foregroundStyle(.white.opacity(0.75))
        .multilineTextAlignment(.center)
      if screen.canStart {
        Button("Connect") { session.record(.start) }
          .buttonStyle(.borderedProminent)
          .tint(Self.accent)
          .foregroundStyle(.black)
      }
    }
    .padding()
    .frame(maxWidth: .infinity, maxHeight: .infinity)
  }

  private func thirds(_ size: CGSize) -> some View {
    Canvas { context, canvas in
      var path = Path()
      for i in 1...2 {
        let x = canvas.width * CGFloat(i) / 3
        let y = canvas.height * CGFloat(i) / 3
        path.move(to: CGPoint(x: x, y: 0))
        path.addLine(to: CGPoint(x: x, y: canvas.height))
        path.move(to: CGPoint(x: 0, y: y))
        path.addLine(to: CGPoint(x: canvas.width, y: y))
      }
      context.stroke(path, with: .color(.white.opacity(0.35)), lineWidth: 0.75)
    }
    .frame(width: size.width, height: size.height)
    .allowsHitTesting(false)
  }

  private func focusBox(_ point: FocusPoint, in size: CGSize) -> some View {
    let x = (CGFloat(point.column) - 0.5) / CGFloat(screen.focusColumns) * size.width
    let y = (CGFloat(point.row) - 0.5) / CGFloat(screen.focusRows) * size.height
    return RoundedRectangle(cornerRadius: 3)
      .stroke(Self.accent, lineWidth: 1.5)
      .frame(width: 54, height: 54)
      .position(x: x, y: y)
      .allowsHitTesting(false)
      .accessibilityIdentifier("janker.focusBox")
  }

  @ViewBuilder private func pictureScopes(_ size: CGSize, compact: Bool) -> some View {
    let bundle = frameBuffer.scopeBundle
    if mode == .photo && photoHistogram {
      histogramPlate(bundle, size: CGSize(width: 104, height: 60))
        .padding(8)
    } else if mode == .video && compact && (videoWaveform || videoHistogram) {
      let plate = CGSize(width: min(176, size.width * 0.3), height: min(100, size.height * 0.3))
      HStack(alignment: .top) {
        if videoWaveform { waveformPlate(bundle, size: plate) }
        Spacer(minLength: 0)
        if videoHistogram { histogramPlate(bundle, size: plate) }
      }
      .padding(8)
    }
  }

  private func scopeStrip(width: CGFloat) -> some View {
    let bundle = frameBuffer.scopeBundle
    let count = CGFloat((videoWaveform ? 1 : 0) + (videoHistogram ? 1 : 0))
    let plate = CGSize(width: (width - 8 * (count - 1)) / count, height: 96)
    return HStack(spacing: 8) {
      if videoWaveform { waveformPlate(bundle, size: plate) }
      if videoHistogram { histogramPlate(bundle, size: plate) }
    }
    .frame(width: width)
  }

  private func waveformPlate(_ bundle: ScopeAssistBundle, size: CGSize) -> some View {
    let plot = MonitorWaveformAxis.plotRect(in: size)
    return ZStack(alignment: .topLeading) {
      if let image = frameBuffer.waveformImage {
        Image(decorative: image, scale: 1, orientation: .up)
          .interpolation(.high)
          .resizable()
          .frame(width: plot.width, height: plot.height)
          .offset(x: plot.minX, y: plot.minY)
      }
      Canvas { context, canvas in
        let rect = MonitorWaveformAxis.plotRect(in: canvas)
        for (ire, color, dashed) in [
          (100.0, MonitorScopePalette.clip, true), (41.0, MonitorScopePalette.middle, false),
          (0.0, MonitorScopePalette.clip, true),
        ] {
          let y = MonitorWaveformAxis.scaleLineY(ire, rect)
          var path = Path()
          path.move(to: CGPoint(x: rect.minX, y: y))
          path.addLine(to: CGPoint(x: rect.maxX, y: y))
          context.stroke(
            path, with: .color(color.opacity(0.6)),
            style: StrokeStyle(lineWidth: 1, dash: dashed ? [4, 3] : []))
        }
      }
    }
    .frame(width: size.width, height: size.height)
    .background(.black.opacity(0.55))
    .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
    .allowsHitTesting(false)
    .accessibilityIdentifier("janker.scope.waveform")
  }

  private func histogramPlate(_ bundle: ScopeAssistBundle, size: CGSize) -> some View {
    MonitorHistogramScopePlot(
      display: bundle.histogramDisplay, traffic: bundle.traffic, showTrafficLights: false,
      axis: bundle.levelAxis
    )
    .padding(4)
    .frame(width: size.width, height: size.height)
    .background(.black.opacity(0.55))
    .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
    .allowsHitTesting(false)
    .accessibilityIdentifier("janker.scope.histogram")
  }

  // MARK: - Camera values

  private func valueStrip(axis: Axis) -> some View {
    let layout = axis == .horizontal ? AnyLayout(HStackLayout(spacing: 2)) : AnyLayout(VStackLayout(spacing: 2))
    return layout {
      ForEach(screen.controls, id: \.code) { control in
        valueCell(control, axis: axis)
      }
    }
    .disabled(!live)
  }

  private func valueCell(_ control: RecordControl, axis: Axis) -> some View {
    let selected = ringControl?.code == control.code
    return Button {
      withAnimation(.snappy(duration: 0.2)) { ringCode = Int(control.code) }
    } label: {
      VStack(alignment: axis == .horizontal ? .center : .leading, spacing: 1) {
        Text(shortLabel(control))
          .font(.system(size: 9, weight: .bold))
          .tracking(0.8)
          .foregroundStyle(selected ? Self.accent : .white.opacity(0.5))
        Text(displayValue(control))
          .font(.system(size: 17, weight: .semibold).monospacedDigit())
          .foregroundStyle(selected ? Self.accent : .white.opacity(control.writable ? 1 : 0.6))
          .lineLimit(1)
          .minimumScaleFactor(0.7)
      }
      .frame(maxWidth: .infinity, alignment: axis == .horizontal ? .center : .leading)
      .padding(.vertical, 6)
      .padding(.horizontal, axis == .horizontal ? 0 : 10)
      .background(
        RoundedRectangle(cornerRadius: 10, style: .continuous)
          .fill(selected ? Self.accent.opacity(0.14) : .clear)
      )
      .contentShape(Rectangle())
    }
    .buttonStyle(.plain)
    .accessibilityLabel("\(control.label) \(control.value)")
    .accessibilityAddTraits(selected ? .isSelected : [])
    .accessibilityIdentifier("janker.value.\(control.label.lowercased())")
  }

  private var tray: some View { assistToggles }

  // MARK: - Control ring

  /// The camera values on an arc over the ring, the shutter inside it, and Review and Q
  /// at its lower corners.
  private func ringDeck(width: CGFloat) -> some View {
    let top = Self.arcRadius + 24
    let height = top + Self.ringOuter / 2 + 6
    let controls = screen.controls
    return ZStack {
      controlRing(outer: Self.ringOuter, shutterSize: 76)
        .position(x: width / 2, y: top)
      ringChips(controls: controls, width: width, top: top)
      reviewButton
        .position(x: 46, y: height - 30)
      quickButton
        .position(x: width - 46, y: height - 30)
    }
    .frame(width: width, height: height)
  }

  private func ringChips(controls: [RecordControl], width: CGFloat, top: CGFloat) -> some View {
    ForEach(Array(controls.enumerated()), id: \.element.code) { index, control in
      ringChip(control)
        .position(ringChipPosition(index: index, count: controls.count, width: width, top: top))
        .opacity(quickMenuOpen ? 0 : 1)
        .allowsHitTesting(!quickMenuOpen)
    }
  }

  private func ringChipPosition(index: Int, count: Int, width: CGFloat, top: CGFloat) -> CGPoint {
    let last = max(count - 1, 1)
    let degrees: Double = count > 1 ? -160.0 + 140.0 * Double(index) / Double(last) : -90.0
    let angle = degrees * Double.pi / 180.0
    return CGPoint(
      x: width / 2.0 + Self.arcRadius * CGFloat(cos(angle)),
      y: top + Self.arcRadius * CGFloat(sin(angle))
    )
  }

  private func ringChip(_ control: RecordControl) -> some View {
    let selected = ringControl?.code == control.code
    return Button {
      withAnimation(.snappy(duration: 0.2)) { ringCode = Int(control.code) }
    } label: {
      VStack(spacing: 0) {
        Text(shortLabel(control))
          .font(.system(size: 9, weight: .bold))
          .tracking(0.8)
          .foregroundStyle(selected ? .black.opacity(0.6) : .white.opacity(0.5))
        Text(displayValue(control))
          .font(.system(size: 16, weight: .semibold).monospacedDigit())
          .foregroundStyle(selected ? .black : .white.opacity(control.writable ? 1 : 0.55))
          .lineLimit(1)
          .minimumScaleFactor(0.6)
      }
      .padding(.horizontal, 4)
      .frame(width: 70, height: 42)
      .background(
        selected ? Self.accent : Color.white.opacity(0.08),
        in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }
    .buttonStyle(.plain)
    .disabled(!live)
    .accessibilityLabel("\(control.label) \(control.value)")
    .accessibilityAddTraits(selected ? .isSelected : [])
    .accessibilityIdentifier("janker.value.\(control.label.lowercased())")
  }

  /// What the ring turns: the selected Q setting while Q is open, otherwise the chosen
  /// camera value.
  private var ringTarget: RecordControl? {
    if quickMenuOpen, let control = quickControls.first(where: { $0.code == quickCode }) {
      return control
    }
    return ringControl
  }

  private func turnable(_ control: RecordControl?) -> Bool {
    guard let control, control.writable else { return false }
    return !isSetting(control) || !control.options.isEmpty
  }

  private func isSetting(_ control: RecordControl) -> Bool {
    screen.settings.contains { $0.code == control.code }
  }

  /// A knurled ring around the shutter. Turning it steps the ring's target one detent at a
  /// time; a tap on its left or right half steps once down or up.
  private func controlRing(outer: CGFloat, shutterSize: CGFloat) -> some View {
    let inner = shutterSize + 16
    let ratio = inner / outer
    let control = ringTarget
    let enabled = live && screen.canShoot && turnable(control)
    return ZStack {
      RingShape(innerRatio: ratio)
        .fill(Color.white.opacity(0.08), style: FillStyle(eoFill: true))
      Canvas { context, canvas in
        let center = CGPoint(x: canvas.width / 2, y: canvas.height / 2)
        let r1 = outer / 2 - 5
        let r0 = max(inner / 2 + 4, r1 - outer * 0.09)
        for index in 0..<60 {
          let angle = (Double(index) * 6 + ringAngle) * .pi / 180
          let major = index % 5 == 0
          var tick = Path()
          tick.move(to: CGPoint(x: center.x + r0 * CGFloat(cos(angle)), y: center.y + r0 * CGFloat(sin(angle))))
          tick.addLine(to: CGPoint(x: center.x + r1 * CGFloat(cos(angle)), y: center.y + r1 * CGFloat(sin(angle))))
          context.stroke(tick, with: .color(.white.opacity(major ? 0.3 : 0.12)), lineWidth: major ? 1.5 : 1)
        }
      }
      HStack {
        ringGlyph("minus")
        Spacer(minLength: 0)
        ringGlyph("plus")
      }
      .frame(width: (outer + inner) / 2 + 22)
      Capsule()
        .fill(Self.accent)
        .frame(width: 4, height: 11)
        .offset(y: -outer / 2 + 9)
    }
    .frame(width: outer, height: outer)
    .opacity(enabled ? 1 : 0.4)
    .contentShape(RingShape(innerRatio: ratio), eoFill: true)
    .gesture(ringGesture(outer: outer), including: enabled ? .all : .none)
    .accessibilityElement()
    .accessibilityLabel(control.map { "Control Ring, \(quickLabel($0))" } ?? "Control Ring")
    .accessibilityValue(control.map(displayValue) ?? "")
    .accessibilityAdjustableAction { direction in
      guard enabled, let control else { return }
      turnRing(control, increment: direction == .increment)
    }
    .accessibilityIdentifier("janker.ring")
    .overlay { shutter(size: shutterSize) }
  }

  private func ringGlyph(_ symbol: String) -> some View {
    Image(systemName: symbol)
      .font(.system(size: 11, weight: .heavy))
      .foregroundStyle(.white.opacity(0.75))
      .frame(width: 22, height: 22)
      .background(Color(white: 0.16), in: Circle())
  }

  private func ringGesture(outer: CGFloat) -> some Gesture {
    DragGesture(minimumDistance: 0)
      .onChanged { value in
        guard let control = ringTarget else { return }
        let degrees = atan2(value.location.y - outer / 2, value.location.x - outer / 2) * 180 / .pi
        if let last = ringLast {
          var delta = degrees - last
          if delta > 180 { delta -= 360 }
          if delta < -180 { delta += 360 }
          ringAngle += delta
          ringTravel += delta
          ringMoved += abs(delta)
          // Clockwise raises the value, as on the lens ring.
          while ringTravel >= Self.ringDetent {
            ringTravel -= Self.ringDetent
            ringStep(control, increment: true)
          }
          while ringTravel <= -Self.ringDetent {
            ringTravel += Self.ringDetent
            ringStep(control, increment: false)
          }
        }
        ringLast = degrees
      }
      .onEnded { value in
        if ringMoved < 6, let control = ringTarget {
          turnRing(control, increment: value.location.x > outer / 2)
        }
        ringLast = nil
        ringTravel = 0
        ringMoved = 0
      }
  }

  /// One step, with the knurling turning a detent so the ring visibly moves.
  private func turnRing(_ control: RecordControl, increment: Bool) {
    withAnimation(.snappy(duration: 0.2)) { ringAngle += increment ? Self.ringDetent : -Self.ringDetent }
    ringStep(control, increment: increment)
  }

  /// Steps a camera value, or moves a setting to the neighboring value the camera offers.
  private func ringStep(_ control: RecordControl, increment: Bool) {
    guard isSetting(control) else {
      step(control, increment: increment)
      return
    }
    guard let index = control.options.firstIndex(where: { $0.label == control.value }) else { return }
    let next = index + (increment ? 1 : -1)
    guard control.options.indices.contains(next) else { return }
    session.record(.command(.setProperty(code: control.code, value: control.options[next].value)))
    jogSteps += 1
  }

  private struct RingShape: Shape {
    let innerRatio: CGFloat

    func path(in rect: CGRect) -> Path {
      var path = Path(ellipseIn: rect)
      path.addEllipse(in: rect.insetBy(dx: rect.width * (1 - innerRatio) / 2, dy: rect.height * (1 - innerRatio) / 2))
      return path
    }
  }

  private var assistToggles: some View {
    HStack(spacing: 6) {
        if mode == .photo {
          assistChip("GRID", id: "grid", isOn: $grid)
          assistChip("HISTO", id: "histogram", isOn: $photoHistogram)
          assistChip("PEAK", id: "peaking", isOn: $photoPeaking)
        } else {
          assistChip("PEAK", id: "peaking", isOn: $videoPeaking)
          assistChip("ZEBRA", id: "zebras", isOn: $videoZebras)
          assistChip("FALSE", id: "falseColor", isOn: $videoFalseColor)
          assistChip("WAVE", id: "waveform", isOn: $videoWaveform)
          assistChip("HISTO", id: "histogram", isOn: $videoHistogram)
          assistChip("GRID", id: "grid", isOn: $grid)
        }
    }
    .fixedSize()
  }

  private func assistChip(_ title: String, id: String, isOn: Binding<Bool>) -> some View {
    Button {
      isOn.wrappedValue.toggle()
    } label: {
      Text(title)
        .font(.system(size: 11, weight: .bold))
        .tracking(0.6)
        .foregroundStyle(isOn.wrappedValue ? .black : .white.opacity(0.8))
        .padding(.horizontal, 11)
        .frame(height: 28)
        .background(isOn.wrappedValue ? Self.accent : Color.white.opacity(0.12), in: Capsule())
    }
    .buttonStyle(.plain)
    .accessibilityAddTraits(isOn.wrappedValue ? .isSelected : [])
    .accessibilityIdentifier("janker.assist.\(id)")
  }

  // MARK: - Mode switch and shutter

  private func modeSwitch(axis: Axis) -> some View {
    let layout = axis == .horizontal ? AnyLayout(HStackLayout(spacing: 26)) : AnyLayout(VStackLayout(spacing: 12))
    return layout {
      modeLabel("PHOTO", .photo)
      modeLabel("VIDEO", .video)
    }
    .disabled(screen.isRecording)
  }

  private func modeLabel(_ title: String, _ value: Mode) -> some View {
    Button {
      withAnimation(.snappy(duration: 0.25)) { mode = value }
    } label: {
      Text(title)
        .font(.system(size: 13, weight: .semibold))
        .tracking(1.4)
        .foregroundStyle(mode == value ? Self.accent : .white.opacity(0.55))
        .fixedSize()
    }
    .buttonStyle(.plain)
    .accessibilityAddTraits(mode == value ? .isSelected : [])
    .accessibilityIdentifier("janker.mode.\(value.rawValue)")
  }

  private var reviewButton: some View {
    Button {
      session.send(.navigate(.review))
    } label: {
      Image(systemName: "photo.on.rectangle")
        .font(.system(size: 18, weight: .medium))
        .foregroundStyle(.white)
        .frame(width: 46, height: 46)
        .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }
    .buttonStyle(.plain)
    .accessibilityLabel("Review")
    .accessibilityIdentifier("janker.review")
  }

  private var quickButton: some View {
    Button {
      withAnimation(.snappy(duration: 0.25)) {
        quickMenuOpen.toggle()
        if quickMenuOpen && quickCode == nil { quickCode = quickControls.first?.code }
      }
    } label: {
      Text("Q")
        .font(.system(size: 19, weight: .heavy))
        .foregroundStyle(quickMenuOpen ? .black : .white)
        .frame(width: 46, height: 46)
        .background(quickMenuOpen ? Self.accent : Color.white.opacity(0.12), in: Circle())
    }
    .buttonStyle(.plain)
    .disabled(!live || quickControls.isEmpty)
    .accessibilityLabel("Quick Menu")
    .accessibilityIdentifier("janker.quick")
  }

  // MARK: - Quick menu

  /// Film simulation, flash and self-timer, then white balance, ISO and EV.
  private var quickControls: [RecordControl] {
    let exposure = [[UInt16(0x5005)], [0x500f, 0xd02a], [0x5010]].compactMap { codes in
      screen.controls.first { codes.contains($0.code) }
    }
    return screen.settings + exposure
  }

  /// Fujifilm's Q menu: a grid of the camera's settings; the selected one lists
  /// every value the camera offers.
  private func quickMenu(width: CGFloat) -> some View {
    let controls = quickControls
    let selected = controls.first { $0.code == quickCode }
    return VStack(spacing: 10) {
      LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 6), count: 3), spacing: 6) {
        ForEach(controls, id: \.code) { quickTile($0, selected: $0.code == quickCode) }
      }
      if let selected {
        quickOptions(selected)
      }
    }
    .padding(10)
    .frame(width: width)
    .background(Color(white: 0.09), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
    .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(.white.opacity(0.1), lineWidth: 0.5))
    .accessibilityIdentifier("janker.quickMenu")
  }

  private func quickTile(_ control: RecordControl, selected: Bool) -> some View {
    Button {
      withAnimation(.snappy(duration: 0.2)) { quickCode = control.code }
    } label: {
      VStack(spacing: 3) {
        Text(quickLabel(control))
          .font(.system(size: 9, weight: .bold))
          .tracking(0.8)
          .foregroundStyle(selected ? Self.accent : .white.opacity(0.5))
        Text(displayValue(control))
          .font(.system(size: 14, weight: .semibold))
          .foregroundStyle(.white.opacity(control.writable ? 1 : 0.6))
          .lineLimit(1)
          .minimumScaleFactor(0.55)
      }
      .padding(.horizontal, 6)
      .frame(maxWidth: .infinity)
      .frame(height: 50)
      .background(
        selected ? Self.accent.opacity(0.16) : Color.white.opacity(0.07),
        in: RoundedRectangle(cornerRadius: 11, style: .continuous)
      )
      .overlay(
        RoundedRectangle(cornerRadius: 11, style: .continuous)
          .strokeBorder(selected ? Self.accent : .clear, lineWidth: 1)
      )
    }
    .buttonStyle(.plain)
    .accessibilityLabel("\(quickLabel(control)) \(control.value)")
    .accessibilityIdentifier("janker.quick.\(control.label.lowercased())")
  }

  @ViewBuilder private func quickOptions(_ control: RecordControl) -> some View {
    if !control.writable || control.options.isEmpty {
      Text("Set on the camera")
        .font(.system(size: 13, weight: .medium))
        .foregroundStyle(.white.opacity(0.6))
        .frame(height: 34)
    } else {
      ScrollViewReader { reader in
        ScrollView(.horizontal, showsIndicators: false) {
          HStack(spacing: 6) {
            ForEach(control.options, id: \.value) { option in
              let current = option.label == control.value
              Button {
                session.record(.command(.setProperty(code: control.code, value: option.value)))
                jogSteps += 1
              } label: {
                Text(optionLabel(control, option))
                  .font(.system(size: 12, weight: .semibold))
                  .foregroundStyle(current ? .black : .white.opacity(0.85))
                  .padding(.horizontal, 11)
                  .frame(height: 32)
                  .background(current ? Self.accent : Color.white.opacity(0.1), in: Capsule())
              }
              .buttonStyle(.plain)
              .disabled(!screen.canShoot)
              .id(option.value)
              .accessibilityAddTraits(current ? .isSelected : [])
              .accessibilityIdentifier("janker.option.\(option.label)")
            }
          }
          .padding(.horizontal, 2)
        }
        .onAppear { scrollToCurrent(control, reader) }
        .onChange(of: control.code) { _, _ in scrollToCurrent(control, reader) }
      }
    }
  }

  private func scrollToCurrent(_ control: RecordControl, _ reader: ScrollViewProxy) {
    if let current = control.options.first(where: { $0.label == control.value }) {
      reader.scrollTo(current.value, anchor: .center)
    }
  }

  private func quickLabel(_ control: RecordControl) -> String {
    switch control.code {
    case 0xd001: "FILM SIMULATION"
    case 0x500c: "FLASH"
    case 0x5012: "SELF-TIMER"
    default: shortLabel(control)
    }
  }

  private func optionLabel(_ control: RecordControl, _ option: RecordOption) -> String {
    displayValue(RecordControl(
      code: control.code, label: control.label, value: option.label, writable: control.writable, options: []))
  }

  private func shutter(size: CGFloat) -> some View {
    let face = size * 0.815
    return Button(action: shoot) {
      ZStack {
        Circle()
          .strokeBorder(.white, lineWidth: size > 70 ? 4 : 3)
          .frame(width: size, height: size)
        if mode == .photo {
          Circle()
            .fill(.white)
            .frame(width: face, height: face)
          if let timer = selfTimerSeconds {
            Text(timer)
              .font(.system(size: size * 0.26, weight: .bold).monospacedDigit())
              .foregroundStyle(.black)
          }
        } else {
          RoundedRectangle(cornerRadius: screen.isRecording ? 7 : face / 2, style: .continuous)
            .fill(Self.tally)
            .frame(width: screen.isRecording ? face * 0.48 : face, height: screen.isRecording ? face * 0.48 : face)
        }
      }
      .animation(.snappy(duration: 0.2), value: screen.isRecording)
      .contentShape(Circle())
    }
    .buttonStyle(ShutterPress())
    .disabled(!screen.canShoot || (mode == .photo && screen.isRecording))
    .opacity(screen.canShoot ? 1 : 0.4)
    .accessibilityLabel(mode == .photo ? "Take Photo" : (screen.isRecording ? "Stop Recording" : "Record"))
    .accessibilityValue(mode == .photo ? selfTimerSeconds.map { "Self-timer \($0) sec" } ?? "" : "")
    .accessibilityIdentifier("janker.shutter")
  }

  /// "2" or "10" while the camera's self-timer is set to one of its known durations; any
  /// other value stays in the Q menu rather than being shown as seconds.
  private var selfTimerSeconds: String? {
    switch screen.settings.first(where: { $0.code == 0x5012 })?.value {
    case "2 Sec": "2"
    case "10 Sec": "10"
    default: nil
    }
  }

  private struct ShutterPress: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
      configuration.label
        .scaleEffect(configuration.isPressed ? 0.9 : 1)
        .animation(.snappy(duration: 0.15), value: configuration.isPressed)
    }
  }

  // MARK: - Actions

  private func shoot() {
    if mode == .photo {
      session.record(.command(.shutter))
      blink = true
      withAnimation(.easeOut(duration: 0.25).delay(0.06)) { blink = false }
    } else {
      session.record(.command(.toggleMovie))
    }
  }

  private func step(_ control: RecordControl, increment: Bool) {
    session.stepRecordControl(control.code, increment: increment)
    jogSteps += 1
  }

  private func focus(at location: CGPoint, in size: CGSize) {
    guard screen.canShoot, size.width > 0, size.height > 0, screen.focusColumns > 0, screen.focusRows > 0
    else { return }
    let column = min(max(Int(location.x / size.width * CGFloat(screen.focusColumns)) + 1, 1), Int(screen.focusColumns))
    let row = min(max(Int(location.y / size.height * CGFloat(screen.focusRows)) + 1, 1), Int(screen.focusRows))
    session.record(.command(.focus(column: UInt8(column), row: UInt8(row))))
  }

  private func swipeMode(_ value: DragGesture.Value) {
    guard !screen.isRecording, abs(value.translation.width) > abs(value.translation.height) * 2 else { return }
    withAnimation(.snappy(duration: 0.25)) {
      mode = value.translation.width < 0 ? .video : .photo
    }
  }

  // MARK: - Assists

  private var assistState: [Bool] {
    [
      mode == .video, photoHistogram, photoPeaking, videoPeaking, videoZebras, videoFalseColor,
      videoWaveform, videoHistogram,
    ]
  }

  private func applyPolicy() {
    var policy = frameBuffer.policy
    let video = mode == .video
    policy.waveform = video && videoWaveform
    policy.histogram = video ? videoHistogram : photoHistogram
    policy.parade = false
    policy.vectorscope = false
    policy.trafficLights = false
    policy.image.peaking = video ? videoPeaking : photoPeaking
    policy.image.zebra = video && videoZebras
    policy.image.falseColor = video && videoFalseColor
    frameBuffer.policy = policy
  }

  // MARK: - Formatting

  private func shortLabel(_ control: RecordControl) -> String {
    switch control.code {
    case 0x500d, 0xd219: "SS"
    case 0x5007, 0xd218: "F"
    case 0x5010: "EV"
    case 0x500f, 0xd02a: "ISO"
    case 0x5005: "WB"
    default: control.label.uppercased()
    }
  }

  private func displayValue(_ control: RecordControl) -> String {
    switch control.code {
    case 0x5007, 0xd218:
      control.value.replacingOccurrences(of: "f/", with: "F")
    case 0x5010:
      if let value = Double(control.value) {
        value == 0 ? "±0" : String(format: "%+.1f", value)
      } else {
        control.value
      }
    default: control.value
    }
  }

  private func formatTimecode(_ seconds: UInt32) -> String {
    String(format: "%02d:%02d:%02d", seconds / 3600, (seconds % 3600) / 60, seconds % 60)
  }
}
#endif
