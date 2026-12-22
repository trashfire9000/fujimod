import CompanionTypes
import CoreGraphics
import SwiftUI

#if os(iOS)
import MetalKit
import MonitorPresentation
import MonitorUI
import OpenCineApple
import OpenCineMedia
import UIKit

/// Optical framing aspect ratios rendered cleanly over the 3:2 live viewfinder.
private enum OpticalFrameGuide: String, CaseIterable {
  case full = "3:2"
  case square = "1:1"
  case wide = "16:9"
  case scope = "2.39:1"

  var ratio: CGFloat {
    switch self {
    case .full: return 3.0 / 2.0
    case .square: return 1.0
    case .wide: return 16.0 / 9.0
    case .scope: return 2.39
    }
  }

  func next() -> OpticalFrameGuide {
    let all = Self.allCases
    guard let idx = all.firstIndex(of: self) else { return .full }
    return all[(idx + 1) % all.count]
  }
}

/// Javity's Machined Fujifilm Top-Plate & Optical Cine-Monitor proposal:
/// - Engraved Fujifilm analog exposure meter (`-3 .. 0 .. +3`) with live highlight/shadow traffic lights.
/// - Always-ready machined knurled command wheel in Portrait (zero dead black void, zero extra tap to dial).
/// - Optical Focus Check Loupe (`1×` / `2×` / `4×` punch-in centered on AF point) + selectable framing mattes.
/// - Machined threaded soft-release Fujifilm shutter button (STILL) and Director's Cine-Deck with phosphor
///   waveform, RGBL histogram, traffic lights, and 1-tap assist ribbon (MOVIE).
/// - Strictly truthful on live cameras: only camera-confirmed `screen.controls` and real phone-side assists.
/// - Reserves a clean 140×28 pt slot at top center below the safe area for the proposal switcher.
struct JavityRecordView: View {
  enum ShootMode: String, CaseIterable {
    case photo = "STILL"
    case video = "MOVIE"
  }

  @EnvironmentObject private var session: Session
  @ObservedObject var frameBuffer: LiveFrameBuffer

  @State private var mode: ShootMode = .photo
  @State private var clean = false
  @State private var showQMenu = false
  @State private var gridEnabled = true
  @State private var frameGuide: OpticalFrameGuide = .full
  @State private var loupeZoom: CGFloat = 1.0
  @State private var selectedControlCode: UInt16?
  @State private var landscapeDialOpen = false
  @State private var shutterFlash = false
  @State private var dialDragAccum: CGFloat = 0
  @State private var dialPhase: CGFloat = 0
  @State private var dialStepCount: Int = 0

  private var screen: RecordScreen { session.view.record }
  private let dialAccent = Color(red: 0.96, green: 0.68, blue: 0.18)
  private let gunmetalTop = Color(red: 0.11, green: 0.115, blue: 0.13)
  private let gunmetalBottom = Color(red: 0.065, green: 0.07, blue: 0.08)
  private let wellFill = Color(red: 0.045, green: 0.048, blue: 0.055)

  private func reportedControl(_ code: UInt16) -> RecordControl? {
    screen.settings.first(where: { $0.code == code })
      ?? screen.controls.first(where: { $0.code == code })
  }

  private var filmSimControl: RecordControl? { reportedControl(0xd001) }
  private var timerControl: RecordControl? { reportedControl(0x5012) }
  private var flashControl: RecordControl? { reportedControl(0x500c) }

  /// Primary exposure strip keeps SS/IRIS/EV/ISO/WB; Film Sim / Timer / Flash live in the ribbon & Q-Menu.
  private var exposureControls: [RecordControl] {
    screen.controls.filter { $0.code != 0xd001 && $0.code != 0x5012 && $0.code != 0x500c }
  }

  /// Active control engaged on the always-ready Portrait knurled command wheel / option picker.
  private var activeControl: RecordControl? {
    if let code = selectedControlCode,
       let match = reportedControl(code)
    {
      return match
    }
    return exposureControls.first(where: { $0.writable }) ?? exposureControls.first
  }

  /// Film-box color swatch for a camera-reported Film Simulation value.
  private func filmSimSwatch(for value: String) -> Color {
    let upper = value.uppercased()
    if upper.contains("VELVIA") || upper == "V" { return Color(red: 0.88, green: 0.24, blue: 0.32) }
    if upper.contains("ASTIA") || upper == "S" { return Color(red: 0.86, green: 0.44, blue: 0.68) }
    if upper.contains("CHROME") || upper == "CC" { return Color(red: 0.56, green: 0.64, blue: 0.72) }
    if upper.contains("ACROS") || upper.contains("MONOCHROME") { return Color(red: 0.82, green: 0.84, blue: 0.86) }
    if upper.contains("PROVIA") || upper.contains("STD") { return Color(red: 0.16, green: 0.72, blue: 0.44) }
    return dialAccent
  }

  private func filmSimDisplayName(for value: String) -> String {
    let upper = value.uppercased()
    if upper.contains("PROVIA") { return "PROVIA" }
    if upper.contains("VELVIA") { return "VELVIA" }
    if upper.contains("ASTIA") { return "ASTIA" }
    if upper.contains("CLASSIC CHROME") { return "CHROME" }
    if upper.contains("CLASSIC NEG") { return "CLASSIC NEG" }
    if upper.contains("ACROS") { return "ACROS" }
    if upper.contains("ETERNA") { return "ETERNA" }
    if let slash = value.firstIndex(of: "/") {
      return String(value[..<slash]).uppercased()
    }
    return upper
  }

  private func flashDisplayName(for value: String) -> (label: String, active: Bool) {
    let lower = value.lowercased()
    if lower.contains("suppressed") || lower == "off" || lower.contains("none") {
      return ("OFF", false)
    }
    if lower.contains("auto") { return ("AUTO", true) }
    if lower.contains("forced") || lower == "on" { return ("ON", true) }
    if lower.contains("slow") { return ("SLOW", true) }
    if lower.contains("commander") { return ("CMD", true) }
    return (value.uppercased(), true)
  }

  private func filmSimShortCode(for value: String) -> String {
    let upper = value.uppercased()
    if upper.contains("CLASSIC CHROME") { return "CC" }
    if upper.contains("CLASSIC NEG") { return "NC" }
    if upper.contains("PRO NEG. HI") { return "NH" }
    if upper.contains("PRO NEG") { return "NS" }
    if upper.contains("PROVIA") { return "STD" }
    if upper.contains("VELVIA") { return "V" }
    if upper.contains("ASTIA") { return "S" }
    if upper.contains("ACROS") { return "A" }
    if upper.contains("ETERNA") { return "E" }
    return String(upper.prefix(4))
  }

  /// Parsed EV value (-3.0...+3.0) from camera-reported `0x5010` for the analog Fujifilm meter scale.
  private var reportedEV: Double {
    guard let evCtrl = reportedControl(0x5010) else { return 0 }
    let cleaned = evCtrl.value
      .replacingOccurrences(of: "EV", with: "")
      .replacingOccurrences(of: "+", with: "")
      .trimmingCharacters(in: .whitespaces)
    return min(3.0, max(-3.0, Double(cleaned) ?? 0))
  }

  var body: some View {
    GeometryReader { proxy in
      let safe = proxy.safeAreaInsets
      let isPortrait = proxy.size.height >= proxy.size.width

      ZStack {
        Color(red: 0.035, green: 0.038, blue: 0.044).ignoresSafeArea()

        #if os(iOS)
        if screen.isRecording && isPortrait {
          MonitorRecordingBorder()
            .ignoresSafeArea()
            .allowsHitTesting(false)
        }
        #endif

        if isPortrait {
          portraitLayout(size: proxy.size, safe: safe)
        } else {
          landscapeLayout(size: proxy.size, safe: safe)
        }

        if screen.isRecording {
          #if os(iOS)
          if isPortrait {
            RoundedRectangle(cornerRadius: 52, style: .continuous)
              .stroke(MonitorTheme.recording.opacity(0.92), lineWidth: 3)
              .ignoresSafeArea()
              .allowsHitTesting(false)
          } else {
            MonitorRecordingBorder()
              .ignoresSafeArea()
              .allowsHitTesting(false)
          }
          #else
          RoundedRectangle(cornerRadius: 8)
            .stroke(MonitorTheme.recording.opacity(0.92), lineWidth: 3)
            .ignoresSafeArea()
            .allowsHitTesting(false)
          #endif
        }
      }
      .frame(width: proxy.size.width, height: proxy.size.height)
    }
    .statusBarHidden(true)
    .preferredColorScheme(.dark)
    .onAppear {
      MonitorTheme.prepareResources()
      applyModeDefaults(for: mode)
      if selectedControlCode == nil {
        selectedControlCode = (exposureControls.first(where: { $0.writable }) ?? exposureControls.first)?.code
      }
      #if DEBUG
        if session.studio && screen.phase != .idle {
          frameBuffer.loadStudioSampleIfNeeded()
        }
      #endif
      if screen.isRecording { mode = .video }
    }
    .onChange(of: screen.phase) { _, phase in
      #if DEBUG
        if session.studio && phase != .idle {
          frameBuffer.loadStudioSampleIfNeeded()
        }
      #endif
    }
    .onChange(of: mode) { _, newMode in
      applyModeDefaults(for: newMode)
    }
    .onChange(of: screen.isRecording) { _, recording in
      if recording && mode != .video {
        mode = .video
      }
    }
    #if os(iOS)
    .sensoryFeedback(.selection, trigger: dialStepCount)
    .sensoryFeedback(.impact(weight: .medium), trigger: shutterFlash)
    #endif
  }

  private func applyModeDefaults(for target: ShootMode) {
    #if os(iOS)
    var policy = frameBuffer.policy
    switch target {
    case .photo:
      policy.waveform = false
      policy.parade = false
      policy.vectorscope = false
      policy.histogram = true
      policy.trafficLights = true
    case .video:
      if !policy.waveform && !policy.parade && !policy.vectorscope {
        policy.waveform = true
      }
      policy.histogram = true
      policy.trafficLights = true
    }
    frameBuffer.policy = policy
    #endif
  }

  // MARK: - Portrait Layout (Zero Dead Space — Machined Top-Plate & Cine-Deck)

  private func portraitLayout(size: CGSize, safe: EdgeInsets) -> some View {
    let picW = size.width
    let picH = round(picW * 2.0 / 3.0)

    return VStack(spacing: 0) {
      topBar(portrait: true)
        .padding(.horizontal, 14)
        .padding(.top, 2)
        .padding(.bottom, 6)

      if clean {
        Spacer(minLength: 0)
        viewfinder(width: picW, height: picH)
          .frame(width: picW, height: picH)
        Spacer(minLength: 0)
        portraitTriggerDeck
          .padding(.horizontal, 26)
          .padding(.bottom, 12)
      } else {
        viewfinder(width: picW, height: picH)
          .frame(width: picW, height: picH)

        // Engraved Fujifilm Analog Exposure Meter (-3..0..+3) + live clipping dots
        analogExposureMeterBar
          .padding(.horizontal, 14)
          .padding(.top, 8)
          .padding(.bottom, 6)

        if mode == .video {
          // Director's Cine-Deck: Pro scopes + 1-tap cinema assists
          #if os(iOS)
          videoScopeRow
            .padding(.horizontal, 12)
            .padding(.bottom, 6)
          cinemaAssistRibbon
            .padding(.horizontal, 12)
            .padding(.bottom, 6)
          if frameBuffer.policy.image.falseColor {
            falseColorScaleBar
              .padding(.horizontal, 14)
              .padding(.bottom, 6)
          }
          #endif
        } else if filmSimControl != nil || timerControl != nil || flashControl != nil || screen.focusPoint != nil {
          photoQuickRibbon
            .padding(.horizontal, 14)
            .padding(.bottom, 6)
        }

        Spacer(minLength: 4)

        // Machined Top-Plate Console (or 2×4 Q-Menu when Q is engaged)
        if mode == .photo && showQMenu {
          qMenuGrid
            .padding(.horizontal, 12)
            .padding(.bottom, 8)
        } else if !exposureControls.isEmpty && screen.phase != .idle {
          machinedTopPlateConsole(compactWheel: mode == .video)
            .padding(.horizontal, 12)
            .padding(.bottom, 8)
        }

        // Physical STILL / MOVIE switch + Soft-Release Shutter / Record Lamp
        modeSegmentedPill
          .padding(.bottom, 10)

        portraitTriggerDeck
          .padding(.horizontal, 26)
          .padding(.bottom, 8)
      }
    }
    .frame(width: size.width, height: size.height)
  }

  // MARK: - Landscape Layout (Dedicated 3-Column Optical Monitor: Left Rail | 3:2 Finder | Right Rail)

  private func landscapeLayout(size: CGSize, safe: EdgeInsets) -> some View {
    let fullH = size.height + safe.top + safe.bottom
    let leftRailW: CGFloat = mode == .video ? 116 : 96
    let rightRailW: CGFloat = 82
    let railGap: CGFloat = 12

    if clean {
      let fullW = size.width + safe.leading + safe.trailing
      let fitH = fullH
      let fitW = min(fullW, round(fitH * 3.0 / 2.0))
      return AnyView(
        ZStack {
          viewfinder(width: fitW, height: fitH)
            .frame(width: fitW, height: fitH)
            .ignoresSafeArea()
          HStack {
            Spacer()
            VStack(spacing: 16) {
              dispPill
              primaryTriggerButton(diameter: 64)
            }
            .padding(.trailing, 8)
          }
        }
        .frame(width: size.width, height: size.height)
      )
    }

    let centerMaxW = max(200, size.width - leftRailW - rightRailW - railGap * 2)
    let fitH = min(fullH - 12, round(centerMaxW * 2.0 / 3.0))
    let fitW = min(centerMaxW, round(fitH * 3.0 / 2.0))

    return AnyView(
      HStack(spacing: railGap) {
        // Left Hardware Rail (guaranteed breathing space from 3:2 viewfinder)
        VStack(alignment: .leading, spacing: 8) {
          // Top-left: Back + Camera status
          HStack(spacing: 6) {
            Button {
              session.send(.navigate(.camera))
            } label: {
              Image(systemName: "chevron.left")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(.white)
                .frame(width: 26, height: 26)
                .background(.ultraThinMaterial, in: Circle())
            }
            .buttonStyle(MonitorButtonStyle())
            .accessibilityLabel("Back to Camera")

            HStack(spacing: 4) {
              Circle()
                .fill(screen.isRecording ? MonitorTheme.recording : (screen.canShoot ? Color.green : .gray))
                .frame(width: 6, height: 6)
              Text((screen.camera ?? "X70").uppercased())
                .font(MonitorTheme.font(9.5, weight: .semibold))
                .tracking(0.6)
                .foregroundStyle(.white)
                .lineLimit(1)
            }
            .padding(.horizontal, 7)
            .padding(.vertical, 5)
            .background(.ultraThinMaterial, in: Capsule())
          }

          Spacer(minLength: 4)

          if mode == .video {
            #if os(iOS)
            if frameBuffer.policy.waveform {
              waveformCard(height: 58)
                .frame(width: leftRailW)
            }
            if frameBuffer.policy.histogram {
              histogramCard(height: 58)
                .frame(width: leftRailW)
            }
            HStack(spacing: 4) {
              assistChip("FC", active: frameBuffer.policy.image.falseColor) {
                frameBuffer.policy.image.falseColor.toggle()
              }
              assistChip("PK", active: frameBuffer.policy.image.peaking) {
                frameBuffer.policy.image.peaking.toggle()
              }
              assistChip("ZB", active: frameBuffer.policy.image.zebra) {
                frameBuffer.policy.image.zebra.toggle()
              }
            }
            #endif
          } else {
            filmSimBadge(compact: true)
            #if os(iOS)
            if frameBuffer.policy.histogram {
              MonitorHistogramScopePlot(
                display: frameBuffer.scopeBundle.histogramDisplay,
                traffic: frameBuffer.scopeBundle.traffic,
                showTrafficLights: false,
                axis: frameBuffer.scopeBundle.levelAxis
              )
              .frame(width: leftRailW - 10, height: 44)
              .padding(5)
              .background(wellFill, in: RoundedRectangle(cornerRadius: 10))
              .overlay(
                RoundedRectangle(cornerRadius: 10)
                  .stroke(Color.white.opacity(0.12), lineWidth: 0.75)
              )
            }
            #endif
            HStack(spacing: 8) {
              qMenuToggleButton(diameter: 42)
              loupeQuickButton(diameter: 42)
            }
          }
        }
        .frame(width: leftRailW, height: size.height)
        .padding(.vertical, 6)

        // Center Optical Viewfinder + Bottom Exposure Strip
        ZStack {
          viewfinder(width: fitW, height: fitH)
            .frame(width: fitW, height: fitH)
            .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(
              RoundedRectangle(cornerRadius: 10, style: .continuous)
                .stroke(Color.white.opacity(0.1), lineWidth: 0.75)
            )

          VStack(spacing: 8) {
            Spacer()
            if mode == .photo && showQMenu {
              qMenuGrid
                .frame(maxWidth: min(360, fitW - 20))
            } else if landscapeDialOpen, let control = activeControl {
              machinedKnurledWheel(for: control, compact: true, showDismiss: true)
                .frame(maxWidth: min(340, fitW - 20))
                .padding(8)
                .background(
                  LinearGradient(colors: [gunmetalTop.opacity(0.94), gunmetalBottom.opacity(0.96)], startPoint: .top, endPoint: .bottom),
                  in: RoundedRectangle(cornerRadius: 16)
                )
                .overlay(
                  RoundedRectangle(cornerRadius: 16)
                    .stroke(dialAccent.opacity(0.4), lineWidth: 0.75)
                )
            }
            if !exposureControls.isEmpty && screen.phase != .idle {
              exposureStrip(toggleLandscapeDial: true)
                .frame(maxWidth: min(400, fitW - 16))
            }
          }
          .padding(.bottom, 8)
        }
        .frame(width: fitW, height: size.height)

        // Right Ergonomic Thumb Rail (guaranteed breathing space from 3:2 viewfinder)
        VStack(spacing: 12) {
          // Top-right: DISP / Recording Timer + Disconnect
          HStack(spacing: 5) {
            if screen.isRecording {
              Text(formattedTimecode(screen.recordingSeconds))
                .font(MonitorTheme.font(9, weight: .bold))
                .monospacedDigit()
                .foregroundStyle(MonitorTheme.recording)
                .lineLimit(1)
            } else {
              dispPill
            }
            if screen.canStop {
              Button {
                session.record(.stop)
              } label: {
                Image(systemName: "xmark")
                  .font(.system(size: 10, weight: .bold))
                  .foregroundStyle(.white.opacity(0.85))
                  .frame(width: 24, height: 24)
                  .background(.ultraThinMaterial, in: Circle())
              }
              .buttonStyle(MonitorButtonStyle())
              .accessibilityLabel("Disconnect Record")
            }
          }

          Spacer(minLength: 4)
          landscapeModeStack
          primaryTriggerButton(diameter: 64)
          peerQuickActionButton
          Spacer(minLength: 4)
        }
        .frame(width: rightRailW, height: size.height)
        .padding(.vertical, 6)
      }
      .frame(width: size.width, height: size.height)
    )
  }

  // MARK: - Top Bar (Guaranteed 148pt Clear Center for Proposal Switcher)

  private func topBar(portrait: Bool) -> some View {
    HStack(spacing: 8) {
      Button {
        session.send(.navigate(.camera))
      } label: {
        Image(systemName: "chevron.left")
          .font(.system(size: 13, weight: .semibold))
          .foregroundStyle(.white)
          .frame(width: 28, height: 28)
          .background(.ultraThinMaterial, in: Circle())
      }
      .buttonStyle(MonitorButtonStyle())
      .accessibilityLabel("Back to Camera")

      HStack(spacing: 6) {
        Circle()
          .fill(screen.isRecording ? MonitorTheme.recording : (screen.canShoot ? Color.green : .gray))
          .frame(width: 7, height: 7)
        Text((screen.camera ?? "X70").uppercased())
          .font(MonitorTheme.font(10.5, weight: .semibold))
          .tracking(0.8)
          .foregroundStyle(.white)
        if !portrait {
          Text(screen.transport == .personalHotspot ? "HOTSPOT" : "AP")
            .font(MonitorTheme.font(8.5, weight: .medium))
            .foregroundStyle(.white.opacity(0.65))
        }
      }
      .padding(.horizontal, 9)
      .padding(.vertical, 5)
      .background(.ultraThinMaterial, in: Capsule())

      // Guaranteed 148 pt center gap for the `javity ⌄` proposal switcher capsule.
      Spacer(minLength: 148)

      if screen.isRecording {
        HStack(spacing: 5) {
          Circle().fill(MonitorTheme.recording).frame(width: 6, height: 6)
          Text(formattedTimecode(screen.recordingSeconds))
            .font(MonitorTheme.font(10.5, weight: .semibold))
            .monospacedDigit()
            .foregroundStyle(MonitorTheme.recording)
        }
        .padding(.horizontal, 9)
        .padding(.vertical, 5)
        .background(.ultraThinMaterial, in: Capsule())
      } else {
        dispPill
      }

      if screen.canStop {
        Button {
          session.record(.stop)
        } label: {
          Image(systemName: "xmark")
            .font(.system(size: 11, weight: .bold))
            .foregroundStyle(.white.opacity(0.85))
            .frame(width: 28, height: 28)
            .background(.ultraThinMaterial, in: Circle())
        }
        .buttonStyle(MonitorButtonStyle())
        .accessibilityLabel("Disconnect Record")
      }
    }
  }

  private var dispPill: some View {
    Button {
      withAnimation(.easeInOut(duration: 0.18)) { clean.toggle() }
    } label: {
      Text("DISP")
        .font(MonitorTheme.font(9.5, weight: .semibold))
        .tracking(1.0)
        .foregroundStyle(clean ? .black : .white.opacity(0.88))
        .padding(.horizontal, 9)
        .padding(.vertical, 5)
        .background(clean ? AnyShapeStyle(dialAccent) : AnyShapeStyle(.ultraThinMaterial), in: Capsule())
    }
    .buttonStyle(MonitorButtonStyle())
    .accessibilityLabel(clean ? "Show controls" : "Hide controls")
  }

  // MARK: - Engraved Fujifilm Analog Exposure Meter Bar (-3 .. 0 .. +3)

  private var analogExposureMeterBar: some View {
    HStack(spacing: 10) {
      Text("EV")
        .font(MonitorTheme.font(8, weight: .bold))
        .tracking(0.8)
        .foregroundStyle(dialAccent.opacity(0.85))

      GeometryReader { geo in
        let w = geo.size.width
        let h = geo.size.height
        let normalized = CGFloat((reportedEV + 3.0) / 6.0)
        let needleX = max(4, min(w - 4, normalized * w))

        ZStack(alignment: .leading) {
          // 19 engraved ticks (-3 to +3 in 1/3 stops)
          HStack(spacing: 0) {
            ForEach(0..<19, id: \.self) { idx in
              let isMajor = idx % 3 == 0
              let isZero = idx == 9
              VStack(spacing: 1) {
                if isMajor {
                  let stop = (idx / 3) - 3
                  Text(stop == 0 ? "0" : (stop > 0 ? "+\(stop)" : "\(stop)"))
                    .font(MonitorTheme.font(7.5, weight: isZero ? .bold : .medium))
                    .monospacedDigit()
                    .foregroundStyle(isZero ? .white.opacity(0.9) : .white.opacity(0.45))
                } else {
                  Text(" ")
                    .font(MonitorTheme.font(7.5, weight: .medium))
                }
                Rectangle()
                  .fill(isZero ? dialAccent.opacity(0.85) : Color.white.opacity(isMajor ? 0.5 : 0.22))
                  .frame(width: isZero ? 1.5 : 1, height: isMajor ? 7 : 4)
              }
              if idx < 18 { Spacer(minLength: 0) }
            }
          }

          // Live amber exposure needle triangle
          Path { p in
            p.move(to: CGPoint(x: needleX, y: h - 9))
            p.addLine(to: CGPoint(x: needleX - 4, y: h - 2))
            p.addLine(to: CGPoint(x: needleX + 4, y: h - 2))
            p.closeSubpath()
          }
          .fill(dialAccent)
        }
      }
      .frame(height: 22)

      Text(reportedControl(0x5010)?.value ?? "0.0")
        .font(MonitorTheme.font(8.5, weight: .semibold))
        .monospacedDigit()
        .foregroundStyle(.white.opacity(0.75))
        .frame(minWidth: 24, alignment: .trailing)
    }
    .padding(.horizontal, 10)
    .padding(.vertical, 3)
    .background(wellFill, in: RoundedRectangle(cornerRadius: 8))
    .overlay(
      RoundedRectangle(cornerRadius: 8)
        .stroke(Color.white.opacity(0.08), lineWidth: 0.75)
    )
    .accessibilityIdentifier("javity.evMeter")
  }

  // MARK: - Fujifilm Photo Quick Ribbon & 2×4 Q-Menu

  @ViewBuilder
  private func filmSimBadge(compact: Bool = false) -> some View {
    if let live = filmSimControl {
      let swatch = filmSimSwatch(for: live.value)
      let code = filmSimShortCode(for: live.value)
      Button {
        withAnimation(.easeOut(duration: 0.16)) {
          selectedControlCode = live.code
          landscapeDialOpen = true
          showQMenu = false
        }
      } label: {
        HStack(spacing: 6) {
          Text(code)
            .font(MonitorTheme.font(8.5, weight: .bold))
            .foregroundStyle(.black)
            .padding(.horizontal, 5)
            .padding(.vertical, 2)
            .background(swatch, in: RoundedRectangle(cornerRadius: 4))
          Text(filmSimDisplayName(for: live.value))
            .font(MonitorTheme.font(compact ? 9.5 : 10, weight: .semibold))
            .tracking(0.6)
            .foregroundStyle(.white)
            .lineLimit(1)
        }
        .padding(.horizontal, compact ? 7 : 9)
        .padding(.vertical, 5)
        .frame(maxWidth: compact ? 96 : nil, alignment: .leading)
        .background(.ultraThinMaterial, in: Capsule())
        .overlay(Capsule().stroke(swatch.opacity(0.5), lineWidth: 0.75))
      }
      .buttonStyle(MonitorButtonStyle())
      .accessibilityIdentifier("javity.filmsim")
    }
  }

  private var photoQuickRibbon: some View {
    HStack(spacing: 8) {
      filmSimBadge()

      Spacer(minLength: 4)

      if let liveTimer = timerControl {
        let active = liveTimer.value.uppercased() != "OFF"
        Button {
          withAnimation(.easeOut(duration: 0.16)) {
            selectedControlCode = liveTimer.code
            landscapeDialOpen = true
            showQMenu = false
          }
        } label: {
          HStack(spacing: 4) {
            Image(systemName: "timer")
              .font(.system(size: 11, weight: .semibold))
            Text(liveTimer.value)
              .font(MonitorTheme.font(9.5, weight: .semibold))
          }
          .foregroundStyle(active ? dialAccent : .white.opacity(0.75))
          .padding(.horizontal, 9)
          .padding(.vertical, 5)
          .background(.ultraThinMaterial, in: Capsule())
        }
        .buttonStyle(MonitorButtonStyle())
        .accessibilityIdentifier("javity.timer")
      }

      if let liveFlash = flashControl {
        let flash = flashDisplayName(for: liveFlash.value)
        Button {
          withAnimation(.easeOut(duration: 0.16)) {
            selectedControlCode = liveFlash.code
            landscapeDialOpen = true
            showQMenu = false
          }
        } label: {
          HStack(spacing: 4) {
            Image(systemName: flash.active ? "bolt.fill" : "bolt.slash")
              .font(.system(size: 11, weight: .semibold))
            Text(flash.label)
              .font(MonitorTheme.font(9.5, weight: .semibold))
              .lineLimit(1)
          }
          .foregroundStyle(flash.active ? dialAccent : .white.opacity(0.75))
          .padding(.horizontal, 9)
          .padding(.vertical, 5)
          .background(.ultraThinMaterial, in: Capsule())
        }
        .buttonStyle(MonitorButtonStyle())
        .accessibilityIdentifier("javity.flash")
      }

      if screen.focusPoint != nil {
        Button {
          session.record(.command(.unlockFocus))
        } label: {
          Text("AF CLR")
            .font(MonitorTheme.font(9, weight: .semibold))
            .tracking(0.6)
            .foregroundStyle(dialAccent)
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .background(.ultraThinMaterial, in: Capsule())
        }
        .buttonStyle(MonitorButtonStyle())
        .accessibilityIdentifier("javity.afUnlock")
      }
    }
  }

  /// Authentic Fujifilm 2×4 Q-Menu tile grid in the lower deck (never obscures the picture).
  private var qMenuGrid: some View {
    let columns = Array(repeating: GridItem(.flexible(), spacing: 8), count: 4)
    return LazyVGrid(columns: columns, spacing: 8) {
      if let liveFilm = filmSimControl {
        qTile(
          title: "FILM",
          value: filmSimShortCode(for: liveFilm.value),
          active: true,
          tint: filmSimSwatch(for: liveFilm.value)
        ) {
          withAnimation(.easeOut(duration: 0.16)) {
            selectedControlCode = liveFilm.code
            landscapeDialOpen = true
            showQMenu = false
          }
        }
      }

      if let liveTimer = timerControl {
        qTile(title: "TIMER", value: liveTimer.value, active: liveTimer.value.uppercased() != "OFF") {
          withAnimation(.easeOut(duration: 0.16)) {
            selectedControlCode = liveTimer.code
            landscapeDialOpen = true
            showQMenu = false
          }
        }
      }

      if let liveFlash = flashControl {
        let flash = flashDisplayName(for: liveFlash.value)
        qTile(title: "FLASH", value: flash.label, active: flash.active) {
          withAnimation(.easeOut(duration: 0.16)) {
            selectedControlCode = liveFlash.code
            landscapeDialOpen = true
            showQMenu = false
          }
        }
      }

      qTile(title: "LOUPE", value: loupeLabel, active: loupeZoom > 1.0) {
        cycleLoupeZoom()
      }
      qTile(title: "FRAME", value: frameGuide.rawValue, active: frameGuide != .full) {
        withAnimation(.easeOut(duration: 0.16)) { frameGuide = frameGuide.next() }
      }
      qTile(title: "GRID", value: gridEnabled ? "3×3" : "OFF", active: gridEnabled) {
        gridEnabled.toggle()
      }
      #if os(iOS)
      qTile(title: "PEAK", value: frameBuffer.policy.image.peaking ? "ON" : "OFF", active: frameBuffer.policy.image.peaking) {
        frameBuffer.policy.image.peaking.toggle()
      }
      qTile(title: "ZEBRA", value: frameBuffer.policy.image.zebra ? "ON" : "OFF", active: frameBuffer.policy.image.zebra) {
        frameBuffer.policy.image.zebra.toggle()
      }
      #endif
    }
    .padding(10)
    .background(
      LinearGradient(colors: [gunmetalTop, gunmetalBottom], startPoint: .top, endPoint: .bottom),
      in: RoundedRectangle(cornerRadius: 16)
    )
    .overlay(
      RoundedRectangle(cornerRadius: 16)
        .stroke(Color.white.opacity(0.14), lineWidth: 0.75)
    )
    .accessibilityIdentifier("javity.qMenu")
  }

  private func qTile(
    title: String,
    value: String,
    active: Bool,
    tint: Color? = nil,
    action: @escaping () -> Void
  ) -> some View {
    let accent = tint ?? dialAccent
    return Button(action: action) {
      VStack(spacing: 4) {
        Text(title)
          .font(MonitorTheme.font(8.5, weight: .semibold))
          .tracking(0.8)
          .foregroundStyle(.white.opacity(0.55))
        Text(value)
          .font(MonitorTheme.font(11.5, weight: .bold))
          .foregroundStyle(active ? accent : .white.opacity(0.85))
          .lineLimit(1)
      }
      .frame(maxWidth: .infinity)
      .padding(.vertical, 10)
      .background(
        active ? accent.opacity(0.14) : wellFill,
        in: RoundedRectangle(cornerRadius: 10)
      )
      .overlay(
        RoundedRectangle(cornerRadius: 10)
          .stroke(active ? accent.opacity(0.45) : Color.white.opacity(0.08), lineWidth: 0.75)
      )
    }
    .buttonStyle(MonitorButtonStyle())
  }

  // MARK: - Viewfinder with Optical Focus Check Loupe & Aspect Frame Mattes

  private var loupeLabel: String {
    loupeZoom >= 3.5 ? "4×" : (loupeZoom >= 1.5 ? "2×" : "1×")
  }

  private func cycleLoupeZoom() {
    withAnimation(.easeOut(duration: 0.2)) {
      if loupeZoom < 1.5 {
        loupeZoom = 2.0
      } else if loupeZoom < 3.5 {
        loupeZoom = 4.0
      } else {
        loupeZoom = 1.0
      }
    }
  }

  private func viewfinder(width: CGFloat, height: CGFloat) -> some View {
    let cols = CGFloat(max(Int(screen.focusColumns), 1))
    let rows = CGFloat(max(Int(screen.focusRows), 1))
    let focusAnchor: UnitPoint = {
      if let pt = screen.focusPoint {
        let fx = (CGFloat(pt.column) - 0.5) / cols
        let fy = (CGFloat(pt.row) - 0.5) / rows
        return UnitPoint(x: min(max(fx, 0.1), 0.9), y: min(max(fy, 0.1), 0.9))
      }
      return .center
    }()

    return ZStack {
      Color.black

      if frameBuffer.hasFrame {
        JavityMetalPictureView(frameBuffer: frameBuffer)
          .frame(width: width, height: height)
          .scaleEffect(loupeZoom, anchor: focusAnchor)
          .clipped()
      } else {
        VStack(spacing: 8) {
          ProgressView().tint(.white.opacity(0.6))
          Text(screen.phase == .idle ? "Connecting…" : "Waiting for Live View")
            .font(MonitorTheme.font(12, weight: .medium))
            .foregroundStyle(.white.opacity(0.6))
        }
      }

      if gridEnabled && !clean && loupeZoom <= 1.05 {
        JavityRuleOfThirdsGrid()
          .stroke(Color.white.opacity(0.24), lineWidth: 0.75)
          .allowsHitTesting(false)
      }

      if frameGuide != .full && !clean && loupeZoom <= 1.05 {
        opticalAspectMatte(guide: frameGuide, width: width, height: height)
          .allowsHitTesting(false)
      }

      // Touch-AF reticle (only when unzoomed so coordinates map 1:1 to sensor)
      if let pt = screen.focusPoint, !clean, loupeZoom <= 1.05 {
        let x = (CGFloat(pt.column) - 0.5) / cols * width
        let y = (CGFloat(pt.row) - 0.5) / rows * height
        JavityFocusReticle(color: dialAccent)
          .frame(width: 48, height: 48)
          .position(x: x, y: y)
          .allowsHitTesting(false)
      }

      // Focus Check Loupe badge + tap-to-reset when punched in
      if loupeZoom > 1.05 && !clean {
        VStack {
          HStack {
            Spacer()
            Button {
              withAnimation(.easeOut(duration: 0.18)) { loupeZoom = 1.0 }
            } label: {
              HStack(spacing: 5) {
                Image(systemName: "magnifyingglass")
                  .font(.system(size: 10, weight: .bold))
                Text("\(loupeLabel) FOCUS CHECK")
                  .font(MonitorTheme.font(9.5, weight: .bold))
                  .tracking(0.7)
              }
              .foregroundStyle(.black)
              .padding(.horizontal, 9)
              .padding(.vertical, 4)
              .background(dialAccent, in: Capsule())
            }
            .buttonStyle(MonitorButtonStyle())
            .padding(10)
          }
          Spacer()
        }
      }

      // Photo mode mini EVF RGB Histogram tucked in bottom-right of portrait picture
      #if os(iOS)
      if mode == .photo && !clean && width < 500 && frameBuffer.policy.histogram && loupeZoom <= 1.05 {
        VStack {
          Spacer()
          HStack {
            Spacer()
            MonitorHistogramScopePlot(
              display: frameBuffer.scopeBundle.histogramDisplay,
              traffic: frameBuffer.scopeBundle.traffic,
              showTrafficLights: false,
              axis: frameBuffer.scopeBundle.levelAxis
            )
            .frame(width: 96, height: 44)
            .padding(5)
            .background(Color.black.opacity(0.58), in: RoundedRectangle(cornerRadius: 8))
            .overlay(
              RoundedRectangle(cornerRadius: 8)
                .stroke(Color.white.opacity(0.14), lineWidth: 0.5)
            )
            .padding(8)
          }
        }
        .allowsHitTesting(false)
      }
      #endif

      if shutterFlash {
        Color.white.opacity(0.55)
          .allowsHitTesting(false)
      }
    }
    .contentShape(Rectangle())
    .gesture(
      SpatialTapGesture()
        .onEnded { value in
          guard screen.canShoot, width > 1, height > 1, loupeZoom <= 1.05 else { return }
          let colsInt = max(Int(screen.focusColumns), 1)
          let rowsInt = max(Int(screen.focusRows), 1)
          let col = min(colsInt, Int(value.location.x / width * CGFloat(colsInt)) + 1)
          let row = min(rowsInt, Int(value.location.y / height * CGFloat(rowsInt)) + 1)
          session.record(.command(.focus(column: UInt8(max(col, 1)), row: UInt8(max(row, 1)))))
        }
    )
    .simultaneousGesture(
      MagnifyGesture()
        .onEnded { value in
          withAnimation(.easeOut(duration: 0.18)) {
            if value.magnification > 1.25 {
              loupeZoom = loupeZoom < 1.5 ? 2.0 : 4.0
            } else if value.magnification < 0.85 {
              loupeZoom = 1.0
            }
          }
        }
    )
  }

  @ViewBuilder
  private func opticalAspectMatte(guide: OpticalFrameGuide, width: CGFloat, height: CGFloat) -> some View {
    let targetRatio = guide.ratio
    let currentRatio = width / max(height, 1)
    if targetRatio > currentRatio {
      // Letterbox (16:9, 2.39:1)
      let innerH = width / targetRatio
      let barH = max(0, (height - innerH) / 2)
      VStack(spacing: 0) {
        Color.black.opacity(0.62).frame(height: barH)
        Rectangle()
          .stroke(Color.white.opacity(0.35), lineWidth: 0.75)
          .frame(height: innerH)
        Color.black.opacity(0.62).frame(height: barH)
      }
    } else {
      // Pillarbox (1:1)
      let innerW = height * targetRatio
      let barW = max(0, (width - innerW) / 2)
      HStack(spacing: 0) {
        Color.black.opacity(0.62).frame(width: barW)
        Rectangle()
          .stroke(Color.white.opacity(0.35), lineWidth: 0.75)
          .frame(width: innerW)
        Color.black.opacity(0.62).frame(width: barW)
      }
    }
  }

  // MARK: - Video Mode Scopes & 1-Tap Cinema Assist Ribbon

  #if os(iOS)
  private var videoScopeRow: some View {
    let scopeH: CGFloat = 78
    let showWave = frameBuffer.policy.waveform
    let showParade = frameBuffer.policy.parade
    let showVector = frameBuffer.policy.vectorscope
    let showHisto = frameBuffer.policy.histogram
    let showTraffic = frameBuffer.policy.trafficLights

    return HStack(spacing: 8) {
      if showWave {
        waveformCard(height: scopeH)
      } else if showParade {
        paradeCard(height: scopeH)
      } else if showVector {
        vectorscopeCard(height: scopeH)
      }
      if showHisto {
        histogramCard(height: scopeH)
      }
      if showTraffic {
        trafficCard(height: scopeH)
      }
    }
  }

  private var cinemaAssistRibbon: some View {
    ScrollView(.horizontal, showsIndicators: false) {
      HStack(spacing: 6) {
        assistChip("FALSE", active: frameBuffer.policy.image.falseColor) {
          frameBuffer.policy.image.falseColor.toggle()
        }
        assistChip("PEAK", active: frameBuffer.policy.image.peaking) {
          frameBuffer.policy.image.peaking.toggle()
        }
        assistChip("ZEBRA", active: frameBuffer.policy.image.zebra) {
          frameBuffer.policy.image.zebra.toggle()
        }
        assistChip("2.39:1", active: frameGuide == .scope) {
          withAnimation(.easeOut(duration: 0.16)) {
            frameGuide = frameGuide == .scope ? .full : .scope
          }
        }
        assistChip(loupeLabel == "1×" ? "2×" : loupeLabel, active: loupeZoom > 1.05) {
          cycleLoupeZoom()
        }
        assistChip("WAVE", active: frameBuffer.policy.waveform) {
          frameBuffer.policy.waveform = true
          frameBuffer.policy.parade = false
          frameBuffer.policy.vectorscope = false
        }
        assistChip("PARADE", active: frameBuffer.policy.parade) {
          frameBuffer.policy.waveform = false
          frameBuffer.policy.parade = true
          frameBuffer.policy.vectorscope = false
        }
        assistChip("VECT", active: frameBuffer.policy.vectorscope) {
          frameBuffer.policy.waveform = false
          frameBuffer.policy.parade = false
          frameBuffer.policy.vectorscope = true
        }
        assistChip("TL", active: frameBuffer.policy.trafficLights) {
          frameBuffer.policy.trafficLights.toggle()
        }
      }
    }
  }

  private func assistChip(_ title: String, active: Bool, action: @escaping () -> Void) -> some View {
    Button(action: action) {
      Text(title)
        .font(MonitorTheme.font(9.5, weight: .semibold))
        .tracking(0.7)
        .foregroundStyle(active ? .black : .white.opacity(0.8))
        .padding(.horizontal, 9)
        .padding(.vertical, 5)
        .background(active ? dialAccent : Color.white.opacity(0.08), in: Capsule())
        .overlay(
          Capsule().stroke(active ? dialAccent : Color.white.opacity(0.12), lineWidth: 0.75)
        )
    }
    .buttonStyle(MonitorButtonStyle())
    .accessibilityIdentifier("javity.assist.\(title.lowercased())")
  }

  private func waveformCard(height: CGFloat) -> some View {
    scopeCard(title: "WAVE", subtitle: "LUMA", height: height) {
      if let img = frameBuffer.waveformImage {
        Image(decorative: img, scale: 1)
          .interpolation(.high)
          .resizable()
          .frame(maxWidth: .infinity, maxHeight: .infinity)
          .overlay {
            JavityWaveformGraticule()
              .allowsHitTesting(false)
          }
      } else {
        GeometryReader { g in
          MonitorWaveformScopePlot(
            samples: frameBuffer.scopeBundle.samples,
            trail: frameBuffer.scopeBundle.trailSamples,
            mode: .waveform(.luma),
            axis: frameBuffer.scopeBundle.levelAxis
              ?? ScopeLevelAxis(transfer: frameBuffer.scopeBundle.transfer, clipByte: frameBuffer.scopeBundle.clipByte),
            revision: frameBuffer.scopeRevision,
            intensity: 1,
            size: g.size
          )
        }
      }
    }
  }

  private func paradeCard(height: CGFloat) -> some View {
    scopeCard(title: "PARADE", subtitle: "RGB", height: height) {
      GeometryReader { g in
        MonitorWaveformScopePlot(
          samples: frameBuffer.scopeBundle.samples,
          trail: frameBuffer.scopeBundle.trailSamples,
          mode: .parade(.rgb),
          axis: frameBuffer.scopeBundle.levelAxis
            ?? ScopeLevelAxis(transfer: frameBuffer.scopeBundle.transfer, clipByte: frameBuffer.scopeBundle.clipByte),
          revision: frameBuffer.scopeRevision,
          intensity: 1,
          size: g.size
        )
      }
    }
  }

  private func vectorscopeCard(height: CGFloat) -> some View {
    scopeCard(title: "VECTOR", subtitle: "709", height: height) {
      MonitorVectorscopeScopePlot(
        points: frameBuffer.scopeBundle.vectorscopePoints,
        trail: frameBuffer.scopeBundle.trailVectorscopePoints,
        revision: frameBuffer.scopeRevision
      )
    }
  }

  private func histogramCard(height: CGFloat) -> some View {
    scopeCard(title: "HISTO", subtitle: "RGBL", height: height) {
      MonitorHistogramScopePlot(
        display: frameBuffer.scopeBundle.histogramDisplay,
        traffic: frameBuffer.scopeBundle.traffic,
        showTrafficLights: false,
        axis: frameBuffer.scopeBundle.levelAxis
      )
    }
  }

  private func trafficCard(height: CGFloat) -> some View {
    scopeCard(title: "TL", subtitle: "", height: height) {
      MonitorTrafficLightsMeter(reading: frameBuffer.scopeBundle.traffic)
    }
  }

  private func scopeCard<Content: View>(
    title: String,
    subtitle: String,
    height: CGFloat,
    @ViewBuilder content: () -> Content
  ) -> some View {
    VStack(alignment: .leading, spacing: 3) {
      HStack {
        Text(title)
          .font(MonitorTheme.font(8.5, weight: .semibold))
          .tracking(0.8)
          .foregroundStyle(.white.opacity(0.65))
        Spacer(minLength: 4)
        if !subtitle.isEmpty {
          Text(subtitle)
            .font(MonitorTheme.font(8, weight: .semibold))
            .foregroundStyle(Color.cyan.opacity(0.8))
        }
      }
      content()
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .clipped()
    }
    .padding(6)
    .frame(maxWidth: .infinity)
    .frame(height: height)
    .background(wellFill, in: RoundedRectangle(cornerRadius: 10))
    .overlay(
      RoundedRectangle(cornerRadius: 10)
        .stroke(Color.white.opacity(0.1), lineWidth: 0.75)
    )
  }

  private var falseColorScaleBar: some View {
    let plan = MonitorFalseColorReferencePlan(
      scale: frameBuffer.policy.falseColorScale,
      transfer: frameBuffer.scopeBundle.transfer,
      clipByte: max(1, min(255, frameBuffer.scopeBundle.clipByte))
    )
    let values = MonitorFalseColorReferenceValues(
      subtitle: "STOPS · REC.709",
      segments: plan.segments.enumerated().map { index, seg in
        MonitorFalseColorReferenceSegment(
          id: index,
          lowerFraction: seg.lowerFraction,
          upperFraction: seg.upperFraction,
          red: Double(seg.band.red),
          green: Double(seg.band.green),
          blue: Double(seg.band.blue)
        )
      },
      markers: plan.markers.enumerated().map { index, m in
        MonitorFalseColorReferenceMarker(id: index, label: m.label, fraction: m.fraction)
      }
    )
    return MonitorFalseColorReference(values: values, inspector: false)
  }
  #endif

  // MARK: - Machined Fujifilm Top-Plate Console (Exposure Windows + Always-Ready Knurled Wheel)

  private func machinedTopPlateConsole(compactWheel: Bool) -> some View {
    VStack(spacing: compactWheel ? 8 : 10) {
      // 1. Engraved Exposure Windows
      exposureStrip(toggleLandscapeDial: false)

      // 2. Always-Ready Machined Knurled Command Wheel
      if let control = activeControl {
        machinedKnurledWheel(for: control, compact: compactWheel, showDismiss: false)
      }

      // 3. Optical Utility Strip (Photo mode only — Video has the Cinema Assist Ribbon above)
      if !compactWheel {
        HStack(spacing: 8) {
          utilityButton(icon: "magnifyingglass", label: loupeLabel, active: loupeZoom > 1.05) {
            cycleLoupeZoom()
          }
          .accessibilityIdentifier("javity.utility.loupe")

          utilityButton(icon: "aspectratio", label: frameGuide.rawValue, active: frameGuide != .full) {
            withAnimation(.easeOut(duration: 0.16)) { frameGuide = frameGuide.next() }
          }
          .accessibilityIdentifier("javity.utility.frame")

          utilityButton(icon: "grid", label: "GRID", active: gridEnabled) {
            gridEnabled.toggle()
          }
          .accessibilityIdentifier("javity.utility.grid")

          #if os(iOS)
          utilityButton(icon: "camera.metering.spot", label: "PEAK", active: frameBuffer.policy.image.peaking) {
            frameBuffer.policy.image.peaking.toggle()
          }
          .accessibilityIdentifier("javity.utility.peaking")
          #endif

          utilityButton(icon: "photo.on.rectangle", label: "REVIEW", active: false) {
            session.send(.navigate(.review))
          }
          .accessibilityIdentifier("javity.utility.review")
        }
      }
    }
    .padding(10)
    .background(
      LinearGradient(colors: [gunmetalTop, gunmetalBottom], startPoint: .top, endPoint: .bottom),
      in: RoundedRectangle(cornerRadius: 18)
    )
    .overlay(
      RoundedRectangle(cornerRadius: 18)
        .stroke(Color.white.opacity(0.13), lineWidth: 0.75)
    )
  }

  private func utilityButton(
    icon: String,
    label: String,
    active: Bool,
    action: @escaping () -> Void
  ) -> some View {
    Button(action: action) {
      HStack(spacing: 4) {
        Image(systemName: icon)
          .font(.system(size: 10, weight: .semibold))
        Text(label)
          .font(MonitorTheme.font(8.5, weight: .semibold))
          .tracking(0.5)
          .lineLimit(1)
      }
      .foregroundStyle(active ? .black : .white.opacity(0.75))
      .frame(maxWidth: .infinity)
      .padding(.vertical, 7)
      .background(active ? dialAccent : wellFill, in: RoundedRectangle(cornerRadius: 9))
      .overlay(
        RoundedRectangle(cornerRadius: 9)
          .stroke(active ? dialAccent : Color.white.opacity(0.08), lineWidth: 0.75)
      )
    }
    .buttonStyle(MonitorButtonStyle())
  }

  private func exposureStrip(toggleLandscapeDial: Bool) -> some View {
    HStack(spacing: 5) {
      ForEach(exposureControls, id: \.code) { control in
        let selected = activeControl?.code == control.code && (!toggleLandscapeDial || landscapeDialOpen)
        Button {
          withAnimation(.easeOut(duration: 0.16)) {
            if toggleLandscapeDial {
              if selectedControlCode == control.code && landscapeDialOpen {
                landscapeDialOpen = false
              } else {
                selectedControlCode = control.code
                landscapeDialOpen = true
              }
            } else {
              selectedControlCode = control.code
            }
            showQMenu = false
          }
        } label: {
          VStack(spacing: 2) {
            Text(control.value)
              .font(MonitorTheme.font(13, weight: .semibold))
              .monospacedDigit()
              .foregroundStyle(selected ? dialAccent : .white)
              .lineLimit(1)
            Text(shortLabel(for: control))
              .font(MonitorTheme.font(8.5, weight: .semibold))
              .tracking(0.8)
              .foregroundStyle(selected ? dialAccent.opacity(0.85) : .white.opacity(0.5))
          }
          .frame(maxWidth: .infinity)
          .padding(.vertical, 7)
          .background(
            selected ? dialAccent.opacity(0.14) : wellFill,
            in: RoundedRectangle(cornerRadius: 10)
          )
          .overlay(
            RoundedRectangle(cornerRadius: 10)
              .stroke(selected ? dialAccent.opacity(0.5) : Color.white.opacity(0.08), lineWidth: 0.75)
          )
        }
        .buttonStyle(MonitorButtonStyle())
        .accessibilityIdentifier("javity.control.\(control.label.lowercased())")
      }
    }
    .padding(toggleLandscapeDial ? 4 : 0)
    .background(
      toggleLandscapeDial ? AnyShapeStyle(.ultraThinMaterial) : AnyShapeStyle(Color.clear),
      in: RoundedRectangle(cornerRadius: 14)
    )
  }

  /// Machined Fujifilm anodized command wheel: drag horizontally for detented clicks, or tap − / +.
  private func machinedKnurledWheel(
    for control: RecordControl,
    compact: Bool,
    showDismiss: Bool
  ) -> some View {
    VStack(spacing: compact ? 5 : 7) {
      HStack {
        Text(control.label.uppercased())
          .font(MonitorTheme.font(9, weight: .semibold))
          .tracking(1.1)
          .foregroundStyle(.white.opacity(0.55))
        Spacer()
        Text(control.value)
          .font(MonitorTheme.font(compact ? 14 : 16, weight: .bold))
          .monospacedDigit()
          .foregroundStyle(dialAccent)
        Spacer()
        if showDismiss {
          Button {
            withAnimation(.easeOut(duration: 0.14)) { landscapeDialOpen = false }
          } label: {
            Image(systemName: "xmark")
              .font(.system(size: 11, weight: .semibold))
              .foregroundStyle(.white.opacity(0.65))
              .frame(width: 24, height: 24)
              .background(Color.white.opacity(0.08), in: Circle())
          }
          .buttonStyle(MonitorButtonStyle())
        } else {
          Text(control.writable ? "DIAL" : "BODY")
            .font(MonitorTheme.font(8, weight: .bold))
            .tracking(0.8)
            .foregroundStyle(control.writable ? dialAccent.opacity(0.75) : .white.opacity(0.35))
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(Color.white.opacity(0.06), in: Capsule())
        }
      }

      if control.writable && (control.code == 0xd001 || control.code == 0x5012 || control.code == 0x500c) && !control.options.isEmpty {
        // Direct 1-tap camera-offered choices for discrete Fujifilm settings (Film Sim, Timer, Flash)
        ScrollView(.horizontal, showsIndicators: false) {
          HStack(spacing: 6) {
            ForEach(control.options, id: \.value) { option in
              let current = option.label == control.value
              Button {
                dialStepCount += 1
                session.record(.command(.setProperty(code: control.code, value: option.value)))
              } label: {
                Text(option.label)
                  .font(MonitorTheme.font(10.5, weight: .semibold))
                  .foregroundStyle(current ? .black : .white.opacity(0.85))
                  .padding(.horizontal, 11)
                  .frame(height: compact ? 32 : 38)
                  .background(current ? dialAccent : wellFill, in: RoundedRectangle(cornerRadius: 9))
                  .overlay(
                    RoundedRectangle(cornerRadius: 9)
                      .stroke(current ? dialAccent : Color.white.opacity(0.12), lineWidth: 0.75)
                  )
              }
              .buttonStyle(MonitorButtonStyle())
              .disabled(!screen.canShoot)
            }
          }
        }
      } else if control.writable {
        HStack(spacing: 10) {
          Button {
            dialStepCount += 1
            dialPhase -= 1
            sendStep(for: control.code, increment: false)
          } label: {
            Image(systemName: "minus")
              .font(.system(size: 13, weight: .bold))
              .foregroundStyle(.white)
              .frame(width: 36, height: compact ? 32 : 38)
              .background(wellFill, in: RoundedRectangle(cornerRadius: 9))
              .overlay(RoundedRectangle(cornerRadius: 9).stroke(Color.white.opacity(0.12), lineWidth: 0.75))
          }
          .buttonStyle(MonitorButtonStyle())
          .accessibilityIdentifier("javity.dial.minus")

          // Recessed machined knurled metal roller
          GeometryReader { geo in
            let w = geo.size.width
            let h = geo.size.height
            let tickCount = 27
            let spacing = w / CGFloat(tickCount)

            ZStack {
              // Cylindrical metallic shading
              LinearGradient(
                colors: [
                  Color.black.opacity(0.75),
                  Color(red: 0.16, green: 0.17, blue: 0.19),
                  Color(red: 0.22, green: 0.23, blue: 0.26),
                  Color(red: 0.14, green: 0.15, blue: 0.17),
                  Color.black.opacity(0.8),
                ],
                startPoint: .leading,
                endPoint: .trailing
              )

              HStack(spacing: 0) {
                ForEach(0..<tickCount, id: \.self) { i in
                  let dist = abs(CGFloat(i) - CGFloat(tickCount - 1) / 2.0) / (CGFloat(tickCount) / 2.0)
                  let alpha = max(0.12, 1.0 - dist * 0.82)
                  let isMajor = (i + Int(dialPhase)) % 3 == 0
                  Rectangle()
                    .fill(Color.white.opacity(isMajor ? alpha * 0.65 : alpha * 0.28))
                    .frame(width: isMajor ? 1.5 : 1, height: isMajor ? h * 0.62 : h * 0.38)
                  if i < tickCount - 1 { Spacer(minLength: 0) }
                }
              }
              .padding(.horizontal, spacing * 0.4)

              // Center amber engraved index line
              Rectangle()
                .fill(dialAccent)
                .frame(width: 2.5, height: h * 0.86)
                .shadow(color: dialAccent.opacity(0.6), radius: 3)
            }
            .clipShape(RoundedRectangle(cornerRadius: 9))
            .overlay(
              RoundedRectangle(cornerRadius: 9)
                .stroke(Color.white.opacity(0.14), lineWidth: 0.75)
            )
            .contentShape(Rectangle())
            .gesture(
              DragGesture(minimumDistance: 4)
                .onChanged { value in
                  let delta = value.translation.width - dialDragAccum
                  let stepThreshold: CGFloat = 22
                  if abs(delta) >= stepThreshold {
                    let steps = Int(delta / stepThreshold)
                    dialDragAccum += CGFloat(steps) * stepThreshold
                    dialPhase += CGFloat(steps)
                    for _ in 0..<abs(steps) {
                      dialStepCount += 1
                      sendStep(for: control.code, increment: steps > 0)
                    }
                  }
                }
                .onEnded { _ in
                  dialDragAccum = 0
                }
            )
          }
          .frame(height: compact ? 32 : 38)

          Button {
            dialStepCount += 1
            dialPhase += 1
            sendStep(for: control.code, increment: true)
          } label: {
            Image(systemName: "plus")
              .font(.system(size: 13, weight: .bold))
              .foregroundStyle(.white)
              .frame(width: 36, height: compact ? 32 : 38)
              .background(wellFill, in: RoundedRectangle(cornerRadius: 9))
              .overlay(RoundedRectangle(cornerRadius: 9).stroke(Color.white.opacity(0.12), lineWidth: 0.75))
          }
          .buttonStyle(MonitorButtonStyle())
          .accessibilityIdentifier("javity.dial.plus")
        }
      } else {
        HStack(spacing: 6) {
          Image(systemName: "lock.fill")
            .font(.system(size: 10, weight: .semibold))
          Text("\(control.value) · Controlled on camera body dial")
            .font(MonitorTheme.font(11, weight: .medium))
        }
        .foregroundStyle(.white.opacity(0.55))
        .frame(maxWidth: .infinity)
        .frame(height: compact ? 32 : 38)
        .background(wellFill, in: RoundedRectangle(cornerRadius: 9))
      }
    }
    .accessibilityIdentifier("javity.knurledDial")
  }

  private func shortLabel(for control: RecordControl) -> String {
    switch control.code {
    case 0x500d, 0xd219: return "SS"
    case 0x5007, 0xd218: return "IRIS"
    case 0x5010: return "EV"
    case 0x500f, 0xd02a: return "ISO"
    case 0x5005: return "WB"
    case 0xd001: return "FILM"
    case 0x5012: return "TIMER"
    case 0x500c: return "FLASH"
    default: return control.label.uppercased()
    }
  }

  private func sendStep(for code: UInt16, increment: Bool) {
    switch code {
    case 0x500d, 0xd219: session.record(.command(.stepShutter(increment)))
    case 0x5007, 0xd218: session.record(.command(.stepAperture(increment)))
    case 0x5010: session.record(.command(.stepCompensation(increment)))
    default: session.record(.command(.stepProperty(code: code, increment: increment)))
    }
  }

  // MARK: - Mode Switcher, Q Button, Loupe & Threaded Soft-Release Trigger Deck

  private var modeSegmentedPill: some View {
    HStack(spacing: 2) {
      ForEach(ShootMode.allCases, id: \.self) { candidate in
        let active = mode == candidate
        let blocked = screen.isRecording && candidate == .photo
        Button {
          guard !blocked else { return }
          withAnimation(.easeOut(duration: 0.18)) {
            mode = candidate
            showQMenu = false
          }
        } label: {
          Text(candidate.rawValue)
            .font(MonitorTheme.font(10, weight: .semibold))
            .tracking(1.1)
            .foregroundStyle(active ? .black : .white.opacity(blocked ? 0.3 : 0.75))
            .padding(.horizontal, 16)
            .padding(.vertical, 6)
            .background(
              active ? (candidate == .video ? MonitorTheme.recording : dialAccent) : Color.clear,
              in: Capsule()
            )
        }
        .buttonStyle(MonitorButtonStyle())
        .disabled(blocked)
        .accessibilityIdentifier("javity.mode.\(candidate.rawValue.lowercased())")
      }
    }
    .padding(3)
    .background(gunmetalTop, in: Capsule())
    .overlay(Capsule().stroke(Color.white.opacity(0.14), lineWidth: 0.75))
  }

  private var landscapeModeStack: some View {
    VStack(spacing: 2) {
      ForEach(ShootMode.allCases, id: \.self) { candidate in
        let active = mode == candidate
        let blocked = screen.isRecording && candidate == .photo
        Button {
          guard !blocked else { return }
          withAnimation(.easeOut(duration: 0.18)) {
            mode = candidate
            showQMenu = false
          }
        } label: {
          Text(candidate.rawValue)
            .font(MonitorTheme.font(9.5, weight: .semibold))
            .tracking(1.0)
            .foregroundStyle(active ? .black : .white.opacity(blocked ? 0.3 : 0.75))
            .frame(width: 62)
            .padding(.vertical, 6)
            .background(
              active ? (candidate == .video ? MonitorTheme.recording : dialAccent) : Color.clear,
              in: Capsule()
            )
        }
        .buttonStyle(MonitorButtonStyle())
        .disabled(blocked)
        .accessibilityIdentifier("javity.mode.\(candidate.rawValue.lowercased())")
      }
    }
    .padding(3)
    .background(gunmetalTop, in: RoundedRectangle(cornerRadius: 16))
    .overlay(RoundedRectangle(cornerRadius: 16).stroke(Color.white.opacity(0.14), lineWidth: 0.75))
  }

  private var portraitTriggerDeck: some View {
    HStack {
      if mode == .photo {
        qMenuToggleButton(diameter: 48)
      } else {
        #if os(iOS)
        Button {
          frameBuffer.policy.image.falseColor.toggle()
        } label: {
          Text("FC")
            .font(MonitorTheme.font(12, weight: .bold))
            .foregroundStyle(frameBuffer.policy.image.falseColor ? .black : .white)
            .frame(width: 48, height: 48)
            .background(
              frameBuffer.policy.image.falseColor ? dialAccent : gunmetalTop,
              in: Circle()
            )
            .overlay(Circle().stroke(Color.white.opacity(0.16), lineWidth: 1))
        }
        .buttonStyle(MonitorButtonStyle())
        .accessibilityLabel("Toggle False Color")
        .accessibilityIdentifier("javity.quickFalseColor")
        #else
        Spacer().frame(width: 48, height: 48)
        #endif
      }
      Spacer()
      primaryTriggerButton(diameter: 74)
      Spacer()
      peerQuickActionButton
    }
  }

  private func qMenuToggleButton(diameter: CGFloat = 48) -> some View {
    Button {
      withAnimation(.easeOut(duration: 0.18)) {
        showQMenu.toggle()
        if showQMenu { landscapeDialOpen = false }
      }
    } label: {
      Text("Q")
        .font(MonitorTheme.font(diameter >= 46 ? 15 : 13, weight: .bold))
        .foregroundStyle(showQMenu ? .black : .white)
        .frame(width: diameter, height: diameter)
        .background(showQMenu ? dialAccent : gunmetalTop, in: Circle())
        .overlay(Circle().stroke(showQMenu ? dialAccent : Color.white.opacity(0.18), lineWidth: 1))
    }
    .buttonStyle(MonitorButtonStyle())
    .accessibilityLabel("Quick Menu")
    .accessibilityIdentifier("javity.qButton")
  }

  private func loupeQuickButton(diameter: CGFloat = 48) -> some View {
    Button {
      cycleLoupeZoom()
    } label: {
      Text(loupeLabel)
        .font(MonitorTheme.font(diameter >= 46 ? 12 : 11, weight: .bold))
        .foregroundStyle(loupeZoom > 1.05 ? .black : .white)
        .frame(width: diameter, height: diameter)
        .background(loupeZoom > 1.05 ? dialAccent : gunmetalTop, in: Circle())
        .overlay(Circle().stroke(Color.white.opacity(0.18), lineWidth: 1))
    }
    .buttonStyle(MonitorButtonStyle())
    .accessibilityLabel("Focus Check Loupe")
    .accessibilityIdentifier("javity.loupeButton")
  }

  private func primaryTriggerButton(diameter: CGFloat) -> some View {
    Button {
      guard screen.canShoot else { return }
      if mode == .photo {
        session.record(.command(.shutter))
        triggerShutterFlash()
      } else {
        session.record(.command(.toggleMovie))
      }
    } label: {
      if mode == .photo {
        // Machined Fujifilm anodized collar + concave threaded soft-release shutter button
        ZStack {
          Circle()
            .stroke(
              LinearGradient(
                colors: [Color.white.opacity(0.95), Color.white.opacity(0.45)],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
              ),
              lineWidth: 3.5
            )
            .frame(width: diameter, height: diameter)

          Circle()
            .fill(
              RadialGradient(
                colors: [Color(red: 0.96, green: 0.96, blue: 0.97), Color(red: 0.78, green: 0.79, blue: 0.82)],
                center: .center,
                startRadius: 2,
                endRadius: diameter * 0.45
              )
            )
            .frame(width: diameter - 11, height: diameter - 11)

          // Iconic threaded cable-release red accent collar dot
          Circle()
            .stroke(Color.black.opacity(0.22), lineWidth: 1)
            .frame(width: 14, height: 14)
          Circle()
            .fill(MonitorTheme.recording.opacity(0.9))
            .frame(width: 7, height: 7)
        }
      } else {
        #if os(iOS)
        MonitorRecordLamp(diameter: diameter, recording: screen.isRecording, photo: false)
        #else
        Circle()
          .fill(MonitorTheme.recording)
          .frame(width: diameter, height: diameter)
        #endif
      }
    }
    .buttonStyle(MonitorButtonStyle())
    .disabled(!screen.canShoot)
    .opacity(screen.canShoot ? 1 : 0.4)
    .accessibilityLabel(mode == .photo ? "Take Photo" : (screen.isRecording ? "Stop Recording" : "Start Recording"))
    .accessibilityIdentifier("javity.primaryTrigger")
  }

  private var peerQuickActionButton: some View {
    let disabled = !screen.canShoot || screen.isRecording
    return Button {
      guard !disabled else { return }
      if mode == .photo {
        withAnimation(.easeOut(duration: 0.16)) { mode = .video }
        session.record(.command(.toggleMovie))
      } else {
        session.record(.command(.shutter))
        triggerShutterFlash()
      }
    } label: {
      ZStack {
        Circle()
          .fill(gunmetalTop)
          .frame(width: 48, height: 48)
          .overlay(Circle().stroke(Color.white.opacity(0.16), lineWidth: 1))
        if mode == .photo {
          Circle()
            .fill(MonitorTheme.recording)
            .frame(width: 18, height: 18)
        } else {
          Image(systemName: "camera.aperture")
            .font(.system(size: 18, weight: .medium))
            .foregroundStyle(.white.opacity(disabled ? 0.35 : 0.9))
        }
      }
    }
    .buttonStyle(MonitorButtonStyle())
    .disabled(disabled)
    .opacity(disabled ? 0.35 : 1)
    .accessibilityLabel(mode == .photo ? "Quick Record Video" : "Capture Still")
    .accessibilityIdentifier("javity.peerTrigger")
  }

  private func triggerShutterFlash() {
    shutterFlash = true
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.12) {
      withAnimation(.easeOut(duration: 0.12)) { shutterFlash = false }
    }
  }

  private func formattedTimecode(_ seconds: UInt32) -> String {
    let h = seconds / 3600
    let m = (seconds % 3600) / 60
    let s = seconds % 60
    return String(format: "%02d:%02d:%02d", h, m, s)
  }
}

// MARK: - Supporting Drawing Primitives (Scoped to JavityRecordView)

private struct JavityMetalPictureView: UIViewRepresentable {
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
  }
}

private struct JavityRuleOfThirdsGrid: Shape {
  func path(in rect: CGRect) -> Path {
    var p = Path()
    for i in 1...2 {
      let x = rect.minX + rect.width * CGFloat(i) / 3
      p.move(to: CGPoint(x: x, y: rect.minY))
      p.addLine(to: CGPoint(x: x, y: rect.maxY))
      let y = rect.minY + rect.height * CGFloat(i) / 3
      p.move(to: CGPoint(x: rect.minX, y: y))
      p.addLine(to: CGPoint(x: rect.maxX, y: y))
    }
    return p
  }
}

private struct JavityFocusReticle: View {
  let color: Color
  var body: some View {
    GeometryReader { g in
      let w = g.size.width
      let h = g.size.height
      let arm: CGFloat = 10
      Path { p in
        p.move(to: CGPoint(x: 0, y: arm)); p.addLine(to: .zero); p.addLine(to: CGPoint(x: arm, y: 0))
        p.move(to: CGPoint(x: w - arm, y: 0)); p.addLine(to: CGPoint(x: w, y: 0)); p.addLine(to: CGPoint(x: w, y: arm))
        p.move(to: CGPoint(x: 0, y: h - arm)); p.addLine(to: CGPoint(x: 0, y: h)); p.addLine(to: CGPoint(x: arm, y: h))
        p.move(to: CGPoint(x: w - arm, y: h)); p.addLine(to: CGPoint(x: w, y: h)); p.addLine(to: CGPoint(x: w, y: h - arm))
      }
      .stroke(color, lineWidth: 1.5)
    }
  }
}

private struct JavityWaveformGraticule: View {
  var body: some View {
    GeometryReader { g in
      let w = g.size.width
      let h = g.size.height
      ZStack {
        Path { p in
          for frac in [CGFloat(0.25), 0.5, 0.75] {
            let y = h * frac
            p.move(to: CGPoint(x: 0, y: y))
            p.addLine(to: CGPoint(x: w, y: y))
          }
        }
        .stroke(Color.white.opacity(0.14), lineWidth: 0.5)

        Path { p in
          p.move(to: CGPoint(x: 0, y: 2)); p.addLine(to: CGPoint(x: w, y: 2))
          p.move(to: CGPoint(x: 0, y: h - 2)); p.addLine(to: CGPoint(x: w, y: h - 2))
        }
        .stroke(Color.red.opacity(0.45), style: StrokeStyle(lineWidth: 0.75, dash: [3, 3]))
      }
    }
  }
}
#else
struct JavityRecordView: View {
  @EnvironmentObject private var session: Session
  @ObservedObject var frameBuffer: LiveFrameBuffer

  var body: some View {
    RecordView(frameBuffer: frameBuffer)
  }
}
#endif
