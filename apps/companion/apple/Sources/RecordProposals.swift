#if os(iOS)
import CompanionTypes
import MetalKit
import SwiftUI

/// The competing Record screen designs. Each agent owns one view; the capsule at the
/// top of the screen switches between them so they can be compared on the same feed.
enum RecordProposal: String, CaseIterable, Identifiable {
  case monitor
  case javity
  case janker
  case cojex

  var id: String { rawValue }

  var title: String {
    switch self {
    case .monitor: "Monitor"
    case .javity: "javity"
    case .janker: "Janker"
    case .cojex: "Cojex"
    }
  }
}

/// Shows the selected Record proposal with the switcher capsule over it.
/// `-RecordProposal <id>` on the command line picks one at launch.
///
/// The tabs stay in portrait, where there is room for them, and step aside in landscape.
/// The button beside the switcher hides them in portrait (full screen) and brings them
/// back in landscape; rotating back to portrait restores the portrait choice.
struct RecordProposalSwitcher: View {
  #if DEBUG
  @EnvironmentObject private var session: Session
  #endif
  @ObservedObject var frameBuffer: LiveFrameBuffer
  @AppStorage("RecordProposal") private var selection = RecordProposal.monitor.rawValue
  @AppStorage("RecordFullScreen") private var portraitFullScreen = false
  @Environment(\.verticalSizeClass) private var verticalSizeClass
  @State private var landscapeTabs = false

  private var landscape: Bool { verticalSizeClass == .compact }
  private var tabsHidden: Bool { landscape ? !landscapeTabs : portraitFullScreen }

  private var proposal: RecordProposal { RecordProposal(rawValue: selection) ?? .monitor }

  var body: some View {
    proposalView
      .id(proposal)
      .overlay(alignment: .top) {
        HStack(spacing: 6) {
          switcher
          fullScreenButton
        }
        .padding(.top, 2)
      }
      .toolbar(tabsHidden ? .hidden : .visible, for: .tabBar)
      .environment(\.recordTabsVisible, !tabsHidden)
      .animation(.snappy(duration: 0.25), value: tabsHidden)
      .onChange(of: landscape) { _, _ in landscapeTabs = false }
      #if DEBUG
      .onChange(of: session.view.record.phase, initial: true) { _, phase in
        if session.studio && phase != .idle { frameBuffer.loadStudioSampleIfNeeded() }
      }
      #endif
  }

  @ViewBuilder private var proposalView: some View {
    switch proposal {
    case .monitor: RecordView(frameBuffer: frameBuffer)
    case .javity: JavityRecordView(frameBuffer: frameBuffer)
    case .janker: JankerRecordView(frameBuffer: frameBuffer)
    case .cojex: CojexRecordView(frameBuffer: frameBuffer)
    }
  }

  private var switcher: some View {
    Menu {
      Picker("Design", selection: $selection) {
        ForEach(RecordProposal.allCases) { Text($0.title).tag($0.rawValue) }
      }
    } label: {
      HStack(spacing: 3) {
        Text(proposal.title)
        Image(systemName: "chevron.down").font(.system(size: 8, weight: .bold))
      }
      .font(.system(size: 11, weight: .semibold))
      .foregroundStyle(.white.opacity(0.85))
      .padding(.horizontal, 9)
      .frame(height: 22)
      .background(.black.opacity(0.45), in: Capsule())
      .overlay(Capsule().strokeBorder(.white.opacity(0.18), lineWidth: 0.5))
    }
    .accessibilityIdentifier("record.proposal")
  }

  private var fullScreenButton: some View {
    Button {
      if landscape { landscapeTabs.toggle() } else { portraitFullScreen.toggle() }
    } label: {
      Image(systemName: tabsHidden ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right")
        .font(.system(size: 10, weight: .bold))
        .foregroundStyle(.white.opacity(0.85))
        .frame(width: 22, height: 22)
        .background(.black.opacity(0.45), in: Circle())
        .overlay(Circle().strokeBorder(.white.opacity(0.18), lineWidth: 0.5))
    }
    .accessibilityLabel(tabsHidden ? "Show Tabs" : "Full Screen")
    .accessibilityIdentifier("record.fullScreen")
  }
}

extension EnvironmentValues {
  /// Whether the tab bar shows under the Record screen, so a design that draws edge to edge
  /// can stop above it.
  @Entry var recordTabsVisible = false
}

/// The live picture, drawn by OpenCine's Metal presenter with the frame buffer's assists.
struct RecordLivePicture: UIViewRepresentable {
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

extension Session {
  /// Steps a Record camera value one notch through the command the camera accepts for it.
  func stepRecordControl(_ code: UInt16, increment: Bool) {
    switch code {
    case 0x500d, 0xd219: record(.command(.stepShutter(increment)))
    case 0x5007, 0xd218: record(.command(.stepAperture(increment)))
    case 0x5010: record(.command(.stepCompensation(increment)))
    default: record(.command(.stepProperty(code: code, increment: increment)))
    }
  }
}
#endif
