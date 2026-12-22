import CompanionTypes
import SwiftUI

#if os(iOS)
struct CojexRecordView: View {
  @ObservedObject var frameBuffer: LiveFrameBuffer
  @EnvironmentObject private var session: Session

  var body: some View {
    GeometryReader { proxy in
      let safe = proxy.safeAreaInsets
      TwinShutter(
        screen: session.view.record, aspect: frameBuffer.sourceAspect, safe: safe,
        live: frameBuffer.hasFrame, fps: frameBuffer.frameRate,
        peaking: $frameBuffer.policy.image.peaking, zebra: $frameBuffer.policy.image.zebra,
        falseColor: $frameBuffer.policy.image.falseColor,
        send: session.send, adjust: session.stepRecordControl
      ) {
        RecordLivePicture(frameBuffer: frameBuffer)
      }
      .frame(width: proxy.size.width + safe.leading + safe.trailing,
             height: proxy.size.height + safe.top + safe.bottom)
      .offset(x: -safe.leading, y: -safe.top)
    }
    .statusBarHidden()
    .persistentSystemOverlays(.hidden)
  }
}
#endif

/// One finder with fixed positions for both releases. Keep the frame intact when recording.
private struct TwinShutter<Picture: View>: View {
  let screen: RecordScreen
  let aspect: CGFloat
  let safe: EdgeInsets
  let live: Bool
  let fps: Double?
  @Binding var peaking: Bool
  @Binding var zebra: Bool
  @Binding var falseColor: Bool
  let send: (CompanionTypes.Event) -> Void
  let adjust: (UInt16, Bool) -> Void
  @ViewBuilder let picture: () -> Picture

  @State private var grid = false
  // Remember AF cells, never lens distances or a claim that focus locked.
  @State private var targets: [String: FocusPoint] = [:]
  @State private var placing: String?
  @State private var selected: UInt16?
  @State private var detent = 0
  @GestureState private var travel: CGFloat = 0
  @State private var shutterPress = 0
  private let gold = Color(red: 1, green: 0.79, blue: 0.29)
  private let red = Color(red: 1, green: 0.25, blue: 0.22)
  private let ink = Color(white: 0.055)
  private var current: RecordControl? {
    screen.controls.first { $0.code == (selected ?? 0x5010) } ?? screen.controls.first
  }

  var body: some View {
    GeometryReader { proxy in
      // Fit the source against the entire display. Only controls observe the safe area.
      let size = proxy.size
      let wide = size.width > size.height
      let ratio = aspect > 0 ? aspect : 1
      let width = min(size.width, size.height * ratio)
      let height = width / ratio
      let top = wide ? (size.height - height) / 2 : min(safe.top + 48, size.height - height)
      let remaining = size.height - safe.bottom - top - height

      ZStack {
        // Keep the same Metal surface mounted as the controls move around it.
        finder
          .frame(width: width, height: height)
          .position(x: size.width / 2, y: top + height / 2)

        if wide {
          landscape(size: size, margin: (size.width - width) / 2)
        } else {
          VStack(spacing: 0) {
            header.background(ink.opacity(0.8))
            Spacer(minLength: 0)
            VStack(spacing: 0) {
              tools
              Spacer(minLength: 0)
              settings(vertical: false)
              if let current { wheel(current).padding(.horizontal, 14) }
              Spacer(minLength: 0)
              releases(vertical: false, compact: remaining < 320)
              Spacer(minLength: 0)
            }
            .frame(height: max(264, remaining))
            .background(ink.opacity(0.8))
          }
          .padding(safe)
        }
      }
      .frame(width: size.width, height: size.height)
      .overlay(alignment: .top) {
        if let error = screen.error {
          Text(error).font(.callout).padding(10)
            .background(ink.opacity(0.94), in: RoundedRectangle(cornerRadius: 10))
            .padding(.top, safe.top + 44).allowsHitTesting(false)
        }
      }
    }
    .background(ink.ignoresSafeArea())
    .foregroundStyle(.white)
    .buttonStyle(.plain)
    .onChange(of: screen.phase) { _, phase in
      if phase == .idle || phase == .recording { selected = nil }
      if phase == .idle || phase == .connecting { resetTargets() }
    }
    .onChange(of: screen.camera) { resetTargets() }
    .onChange(of: screen.focusColumns) { resetTargets() }
    .onChange(of: screen.focusRows) { resetTargets() }
  }

  private func landscape(size: CGSize, margin: CGFloat) -> some View {
    let room = margin - max(safe.leading, safe.trailing)
    let rail = min(96, max(52, room))
    let available = size.height - safe.top - safe.bottom
    let compact = rail < 80 || available < 390
    let plate = room < rail ? ink.opacity(0.72) : Color.clear
    return ZStack(alignment: .bottom) {
      HStack(spacing: 0) {
        VStack(spacing: 0) {
          close
          camera
          settings(vertical: true)
          options
        }
        .frame(width: rail)
        .background(plate, in: RoundedRectangle(cornerRadius: 16))
        Spacer(minLength: 0)
        VStack(spacing: 0) {
          readout.frame(height: 40)
          // Reserve the readout, two targets, unlock button and release labels.
          releases(vertical: true, compact: compact,
                   limit: min(rail - 4, max(44, (available - 238) / 2)))
        }
        .frame(width: rail)
        .background(plate, in: RoundedRectangle(cornerRadius: 16))
      }
      if selected != nil, let current {
        wheel(current)
          .background(ink.opacity(0.92), in: Capsule())
          .padding(.horizontal, rail + 8)
          .padding(.bottom, 10)
      }
    }
    .font(.system(size: 13, weight: .semibold))
    .padding(safe)
  }

  private var header: some View {
    HStack(spacing: 4) {
      close
      camera
      Spacer(minLength: 140)
      readout
      options
    }
    .font(.system(size: 13, weight: .semibold))
    .padding(.horizontal, 4)
    .frame(height: 48)
  }

  private var close: some View {
    Button { send(.navigate(.camera)) } label: { icon("xmark") }
      .accessibilityLabel("Close monitor")
      .disabled(screen.isRecording)
  }

  private var camera: some View {
    HStack(spacing: 6) {
      Circle().fill(screen.canShoot ? Color.mint : .gray).frame(width: 7, height: 7)
      Text(placing.map { "Set \($0)" } ?? screen.camera ?? "Camera")
        .foregroundStyle(placing == nil ? .white : gold)
        .lineLimit(1).minimumScaleFactor(0.7)
    }
  }

  @ViewBuilder private var readout: some View {
    if screen.isRecording {
      Text(String(format: "%02d:%02d", screen.recordingSeconds / 60, screen.recordingSeconds % 60))
        .monospacedDigit().foregroundStyle(.white).minimumScaleFactor(0.7).lineLimit(1)
        .padding(.horizontal, 7).padding(.vertical, 4)
        .background(Color(red: 0.78, green: 0.09, blue: 0.12), in: Capsule())
    } else if let fps, live && screen.canShoot {
      Text("LV \(Int(fps.rounded()))").monospacedDigit().lineLimit(1).minimumScaleFactor(0.7)
        .foregroundStyle(.white.opacity(0.7))
        .accessibilityLabel("Live view, \(Int(fps.rounded())) frames per second")
    }
  }

  private var options: some View {
    Menu {
      Button("Review", systemImage: "photo.on.rectangle") { send(.navigate(.review)) }
        .disabled(screen.isRecording)
      if !targets.isEmpty {
        Button("Clear AF targets", systemImage: "scope") { resetTargets() }
      }
      if screen.controls.count > 5 {
        Section("Camera") {
          ForEach(screen.controls, id: \.code) { control in
            Button("\(control.label)  \(control.value)") { selected = control.code }
          }
        }
      }
      Toggle("Grid", isOn: $grid)
      Toggle("Focus peaking", isOn: $peaking)
      Toggle("Zebras", isOn: $zebra)
      Toggle("False color", isOn: $falseColor)
      if screen.canStop {
        Button("Disconnect", systemImage: "wifi.slash", role: .destructive) { send(.record(.stop)) }
          .disabled(screen.isRecording)
      }
    } label: { icon("ellipsis.circle") }
    .fixedSize()
    .accessibilityLabel("Monitor options")
  }

  private func icon(_ name: String) -> some View {
    Image(systemName: name).font(.system(size: 18, weight: .medium))
      .frame(width: 44, height: 44).contentShape(Rectangle())
  }

  private var finder: some View {
    GeometryReader { proxy in
      let size = proxy.size
      let width = size.width
      let height = size.height
      ZStack {
        if live && !screen.canStart && screen.phase != .connecting {
          picture()
            .overlay {
              Color.black
                .keyframeAnimator(initialValue: 0.0, trigger: shutterPress) { view, opacity in
                  view.opacity(opacity)
                } keyframes: { _ in
                  LinearKeyframe(0.6, duration: 0.055)
                  LinearKeyframe(0.0, duration: 0.13)
                }
                .allowsHitTesting(false)
              marks
                .allowsHitTesting(false)
            }
            .frame(width: width, height: height)
            .clipped()
            .contentShape(Rectangle())
            .onTapGesture { point in
              selected = nil
              guard screen.canShoot, width > 0, height > 0 else { return }
              func cell(_ value: CGFloat, _ count: UInt8) -> UInt8 {
                UInt8(max(1, min(Int(count), 1 + Int(value * CGFloat(count)))))
              }
              let target = FocusPoint(
                column: cell(point.x / width, screen.focusColumns),
                row: cell(point.y / height, screen.focusRows))
              if let placing {
                // A single grid cell gets one tag, even after moving a target.
                targets = targets.filter { $0.value != target }
                targets[placing] = target
              }
              focus(target)
            }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel("Viewfinder")
            .accessibilityValue(placing.map { "Place AF target \($0)" } ?? "")
            .accessibilityIdentifier("record.viewfinder")
        } else {
          VStack(spacing: 12) {
            if screen.canSelectTransport {
              Picker("Connection", selection: Binding(
                get: { screen.transport }, set: { send(.record(.selectTransport($0))) }
              )) {
                Text("Hotspot").tag(RecordTransport.personalHotspot)
                Text("Camera AP").tag(RecordTransport.cameraRemoteAp)
              }.pickerStyle(.segmented).frame(maxWidth: 260)
            }
            if screen.canStart {
              Button("Connect") { send(.record(.start)) }
                .buttonStyle(.borderedProminent).tint(gold).foregroundStyle(.black)
            } else {
              ProgressView()
              Text(screen.status).font(.callout).multilineTextAlignment(.center)
            }
          }
        }
      }
      .frame(width: size.width, height: size.height)
      .background(.black)
    }
  }

  private var marks: some View {
    Canvas { context, size in
      if grid {
        var thirds = Path()
        for i in 1...2 {
          let x = size.width * CGFloat(i) / 3
          let y = size.height * CGFloat(i) / 3
          thirds.move(to: .init(x: x, y: 0))
          thirds.addLine(to: .init(x: x, y: size.height))
          thirds.move(to: .init(x: 0, y: y))
          thirds.addLine(to: .init(x: size.width, y: y))
        }
        context.stroke(thirds, with: .color(.white.opacity(0.55)), lineWidth: 0.6)
      }
      let w = size.width / CGFloat(max(1, screen.focusColumns))
      let h = size.height / CGFloat(max(1, screen.focusRows))
      for name in ["A", "B"] {
        guard let target = targets[name] else { continue }
        let active = target == screen.focusPoint
        let x = (CGFloat(target.column) - 0.5) * w
        let y = (CGFloat(target.row) - 0.5) * h
        let offset = min(19, h * 0.46) + 12
        let center = CGPoint(x: x, y: y < offset + 10 ? y + offset : y - offset)
        let tag = CGRect(x: center.x - 9, y: center.y - 9, width: 18, height: 18)
        context.fill(Path(ellipseIn: tag), with: .color(active ? gold : .black.opacity(0.65)))
        context.draw(Text(name).font(.system(size: 11, weight: .bold))
          .foregroundColor(active ? .black : .white), at: center)
      }
      guard let focus = screen.focusPoint else { return }
      let x = w * (CGFloat(focus.column) - 0.5)
      let y = h * (CGFloat(focus.row) - 0.5)
      var corners = Path()
      for dx: CGFloat in [-1, 1] {
        for dy: CGFloat in [-1, 1] {
          let a = x + dx * min(22, w * 0.46)
          let b = y + dy * min(19, h * 0.46)
          corners.move(to: .init(x: a - dx * 8, y: b))
          corners.addLine(to: .init(x: a, y: b))
          corners.addLine(to: .init(x: a, y: b - dy * 8))
        }
      }
      context.stroke(corners, with: .color(.black.opacity(0.45)), lineWidth: 3)
      context.stroke(corners, with: .color(gold), lineWidth: 1.8)
    }
  }

  private func resetTargets() {
    placing = nil
    targets.removeAll()
  }

  private func focus(_ point: FocusPoint) {
    placing = nil
    send(.record(.command(.focus(column: point.column, row: point.row))))
  }

  private func targetButton(_ name: String) -> some View {
    let point = targets[name]
    let armed = placing == name
    let active = armed || (point != nil && point == screen.focusPoint)
    return Button {
      selected = nil
      if armed { placing = nil }
      else if let point { focus(point) }
      else { placing = name }
    } label: {
      HStack(spacing: 3) {
        Text(name).font(.system(size: 15, weight: .bold))
        if point == nil || armed {
          Image(systemName: armed ? "scope" : "plus").font(.system(size: 10, weight: .bold))
        }
      }
      .foregroundStyle(active ? ink : .white)
      .frame(width: 42, height: 30)
      .background(active ? gold : Color.white.opacity(0.12), in: Capsule())
      .frame(width: 44, height: 44).contentShape(Rectangle())
    }
    .accessibilityLabel("AF target \(name)")
    .accessibilityIdentifier("record.target.\(name)")
    .accessibilityValue(armed ? "Placing" : point.map { "\($0.column), \($0.row)" } ?? "Empty")
    .accessibilityAddTraits(active ? .isSelected : [])
    .contextMenu {
      if point != nil {
        Button("Move \(name)", systemImage: "scope") { placing = name }
        Button("Clear \(name)", systemImage: "trash") {
          placing = nil
          targets[name] = nil
        }
      }
    }
    .disabled(!live || !screen.canShoot)
  }

  private var tools: some View {
    HStack(spacing: 4) {
      targetButton("A")
      targetButton("B")
      Spacer(minLength: 0)
      Button { falseColor.toggle() } label: { icon("paintpalette") }
        .foregroundStyle(falseColor ? gold : .white).accessibilityLabel("False color")
        .accessibilityIdentifier("record.cojex.falseColor")
        .accessibilityAddTraits(falseColor ? .isSelected : [])
      Button { grid.toggle() } label: { icon("grid") }
        .foregroundStyle(grid ? gold : .white).accessibilityLabel("Grid")
      Button { peaking.toggle() } label: { icon("viewfinder") }
        .foregroundStyle(peaking ? gold : .white).accessibilityLabel("Focus peaking")
      Button { zebra.toggle() } label: { icon("circle.lefthalf.striped.horizontal") }
        .foregroundStyle(zebra ? gold : .white).accessibilityLabel("Zebras")
    }
    .font(.system(size: 13))
    .padding(.horizontal, 12)
    .frame(height: 48)
  }

  private func settings(vertical: Bool) -> some View {
    let stack = vertical ? AnyLayout(VStackLayout(spacing: 0)) : AnyLayout(HStackLayout(spacing: 0))
    // Keep targets finger-sized when the camera reports additional settings.
    var visible = Array(screen.controls.prefix(5))
    if let current, visible.count == 5, !visible.contains(where: { $0.code == current.code }) {
      visible[4] = current
    }
    return stack {
      ForEach(visible, id: \.code) { control in
        let active = (selected != nil || !vertical) && current?.code == control.code
        Button {
          placing = nil
          selected = selected == control.code && vertical ? nil : control.code
        } label: {
          VStack(spacing: 5) {
            Text(control.label.uppercased())
              .font(.system(size: 10, weight: .semibold)).tracking(0.6)
              .foregroundStyle(active ? gold : .white.opacity(0.62))
            Text(control.value)
              .font(.system(size: 17, weight: .semibold, design: .rounded)).monospacedDigit()
              .foregroundStyle(active ? gold : .white)
          }
          .lineLimit(1).minimumScaleFactor(0.62)
          .frame(maxWidth: .infinity, maxHeight: .infinity)
          .background(active ? gold.opacity(0.1) : Color.clear, in: RoundedRectangle(cornerRadius: 10))
          .contentShape(Rectangle())
        }
        .accessibilityIdentifier("record.control.\(control.label.lowercased())")
        .accessibilityAddTraits(active ? .isSelected : [])
      }
    }
    .frame(height: vertical ? nil : 62)
    .padding(vertical ? .vertical : .horizontal, 8)
    .disabled(!screen.canShoot)
  }

  private func step(_ control: RecordControl, up: Bool) {
    guard screen.canShoot, control.writable else { return }
    adjust(control.code, up)
  }

  private func wheel(_ control: RecordControl) -> some View {
    HStack(spacing: 8) {
      if control.writable {
        Button { step(control, up: false) } label: { icon("minus") }
          .accessibilityLabel("Decrease \(control.label)").accessibilityIdentifier("record.step.minus")
        Canvas { context, size in
          let offset = travel.truncatingRemainder(dividingBy: 18) * 8 / 18
          for i in -24...24 {
            let x = size.width / 2 + CGFloat(i) * 8 + offset
            let height: CGFloat = i == 0 ? 32 : (i.isMultiple(of: 4) ? 21 : 12)
            let tick = CGRect(x: x - 1, y: (size.height - height) / 2, width: 2, height: height)
            context.fill(Path(roundedRect: tick, cornerRadius: 1),
                         with: .color(i == 0 ? gold : .white.opacity(0.54)))
          }
        }
        .frame(height: 48)
        .mask(LinearGradient(colors: [.clear, .white, .white, .clear],
                             startPoint: .leading, endPoint: .trailing))
        .contentShape(Rectangle())
        .gesture(DragGesture(minimumDistance: 5)
          .updating($travel) { value, position, _ in position = value.translation.width }
          .onChanged { drag in
            let next = Int(drag.translation.width / 18)
            guard next != detent else { return }
            step(control, up: next > detent)
            detent = next
          }
          .onEnded { _ in detent = 0 })
        .accessibilityElement()
        .accessibilityLabel(control.label).accessibilityValue(control.value)
        .accessibilityAdjustableAction { direction in step(control, up: direction == .increment) }
        Button { step(control, up: true) } label: { icon("plus") }
          .accessibilityLabel("Increase \(control.label)").accessibilityIdentifier("record.step.plus")
      } else {
        Label("Set on camera", systemImage: "lock").font(.subheadline)
      }
    }
    .frame(maxWidth: 360, minHeight: 52)
    .disabled(!screen.canShoot)
    .sensoryFeedback(.selection, trigger: control.value)
  }

  private func releases(vertical: Bool, compact: Bool, limit: CGFloat = 76) -> some View {
    let diameter = min(limit, compact ? 60 : 76)
    let stack = vertical ? AnyLayout(VStackLayout(spacing: 4)) : AnyLayout(HStackLayout(spacing: 4))
    return stack {
      if vertical {
        VStack(spacing: 0) {
          targetButton("A")
          targetButton("B")
        }
      } else {
        Button { send(.navigate(.review)) } label: { icon("photo.on.rectangle") }
          .disabled(screen.isRecording).accessibilityLabel("Review")
      }
      Spacer(minLength: 0)
      Button {
        shutterPress += 1
        send(.record(.command(.shutter)))
      } label: {
        release(diameter, movie: false)
      }
      .sensoryFeedback(.impact(weight: .medium), trigger: shutterPress)
      .accessibilityLabel("Take photo").accessibilityIdentifier("record.shutter")
      .disabled(!screen.canShoot || screen.isRecording)
      .opacity(screen.isRecording ? 0.58 : 1)
      Spacer(minLength: 0)
      Button { send(.record(.command(.toggleMovie))) } label: {
        release(diameter, movie: true)
      }
      .accessibilityLabel(screen.isRecording ? "Stop recording" : "Record video")
      .accessibilityIdentifier("record.movie")
      .disabled(!screen.canShoot)
      Spacer(minLength: 0)
      Button { send(.record(.command(.unlockFocus))) } label: {
        icon(screen.focusPoint == nil ? "scope" : "lock.fill")
      }
      .accessibilityLabel("Unlock focus")
      .accessibilityIdentifier("record.cojex.unlock")
      .disabled(!screen.canShoot || screen.focusPoint == nil)
    }
    .padding(vertical ? .vertical : .horizontal, compact ? 4 : 16)
    .sensoryFeedback(.impact(weight: .heavy), trigger: screen.isRecording)
  }

  private func release(_ diameter: CGFloat, movie: Bool) -> some View {
    let stop = movie && screen.isRecording
    let size = stop ? diameter * 0.4 : diameter - 13
    return VStack(spacing: 7) {
      ZStack {
        Circle().strokeBorder(stop ? red : .white.opacity(0.9), lineWidth: 2.5)
        RoundedRectangle(cornerRadius: stop ? 5 : size / 2)
          .fill(movie ? red : .white)
          .frame(width: size, height: size)
      }
      .frame(width: diameter, height: diameter)
      Text(movie ? (stop ? "STOP" : "VIDEO") : "PHOTO")
        .font(.system(size: 10, weight: .bold)).tracking(1.6)
        .foregroundStyle(stop ? red : .white)
    }
    .contentShape(Rectangle())
  }
}
