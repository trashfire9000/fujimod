import CompanionTypes
import SwiftUI

@main struct Companion: App {
  @StateObject private var session = Session()
  var body: some Scene {
    WindowGroup {
      Root().environmentObject(session).preferredColorScheme(.dark)
        .task { session.start() }
        #if os(macOS)
          .frame(minWidth: 460, minHeight: 570)
        #endif
    }
  }
}

struct Root: View {
  @EnvironmentObject var session: Session
  var body: some View {
    TabView(selection: Binding(get: { session.view.tab }, set: { session.send(.navigate($0)) })) {
      ForEach(session.view.destinations, id: \.tab) { destination in
        content(destination).tabItem {
          Label(destination.title, systemImage: destination.symbol)
        }.tag(destination.tab)
      }
    }.reviewAccessory(session)
  }

  @ViewBuilder private func content(_ destination: Destination) -> some View {
    switch destination.tab {
    case .camera:
      NavigationStack {
        if let camera = session.view.preview {
          Dashboard(camera: camera)
        } else {
          CameraHome().navigationTitle(destination.title)
        }
      }
    case .record:
      NavigationStack {
        ContentUnavailableView(
          "Live View", systemImage: "camera.viewfinder",
          description: Text("Remote shooting isn’t available for this connection.")
        )
        .navigationTitle(destination.title)
      }
    case .review:
      NavigationStack {
        if let camera = session.view.preview {
          Gallery(camera: camera)
        } else {
          Review().navigationTitle(destination.title)
        }
      }
    case .settings: CameraSettings()
    }
  }
}

struct CameraPicker: View {
  @EnvironmentObject private var session: Session
  var body: some View {
    if let selected = session.view.selected {
      Menu {
        Picker(
          "Camera", selection: Binding(get: { selected }, set: { session.send(.selectCamera($0)) })
        ) {
          ForEach(session.view.cameras, id: \.self) { Text($0).tag($0) }
        }
      } label: {
        HStack(spacing: 6) {
          Text(selected).fontWeight(.semibold)
          Image(systemName: "chevron.down").font(.caption.bold())
        }
      }.foregroundStyle(.primary).accessibilityLabel("Camera, " + selected)
    }
  }
}

private struct CameraHome: View {
  @EnvironmentObject var session: Session
  var body: some View {
    let v = session.view.connection
    List { controls(v) }
      .scrollContentBackground(.hidden).background(.black)
      .navigationDestination(
        isPresented: Binding(
          get: { v.pairing }, set: { if !$0 { session.connect(.cancelPairing) } })
      ) {
        PairCamera(entry: session.entry)
      }
  }

  @ViewBuilder private func controls(_ v: ConnectionScreen) -> some View {
    Section {
      VStack(spacing: 8) {
        if let image = v.illustration { CameraIllustration(name: image) }
        Text(v.displayName).font(.title2.bold())
        Text(v.status).foregroundStyle(.secondary)
        if v.queueLabel == nil && v.photoLabel == nil && v.progress > 0 && v.progress < 1 {
          ProgressView(value: v.progress)
        }
        if let issue = v.issue {
          Text(issue).foregroundStyle(.orange).multilineTextAlignment(.center)
        }
      }.frame(maxWidth: .infinity).padding(.vertical, 8).listRowBackground(Color.clear)
    }
    if v.queueLabel != nil || v.photoLabel != nil || v.lastContact != nil {
      Section {
        if v.queueLabel != nil || v.photoLabel != nil {
          VStack(alignment: .leading, spacing: 14) {
            if let queueLabel = v.queueLabel {
              VStack(alignment: .leading, spacing: 6) {
                HStack {
                  Text("Queue")
                  Spacer()
                  Text(queueLabel).foregroundStyle(.secondary).monospacedDigit()
                }
                TransferBar(value: v.queueProgress, tint: .green)
              }
            }
            if let photoLabel = v.photoLabel {
              VStack(alignment: .leading, spacing: 6) {
                HStack {
                  Text("Current Photo")
                  Spacer()
                  Text(photoLabel).foregroundStyle(.secondary).monospacedDigit()
                }
                TransferBar(value: v.photoProgress, tint: .blue)
                if v.etaLabel != nil || v.speedLabel != nil {
                  HStack {
                    Text(v.etaLabel ?? "")
                    Spacer()
                    Text(v.speedLabel ?? "")
                  }.font(.footnote).foregroundStyle(.secondary).monospacedDigit()
                }
              }
            }
          }.padding(.vertical, 4)
        }
        if let lastContact = v.lastContact {
          HStack {
            Text("Last Contact")
            Spacer()
            Text(lastContact).foregroundStyle(.secondary).monospacedDigit()
          }
        }
      }
    }
    if v.lastTcp != nil || !v.connectionEvents.isEmpty {
      Section {
        NavigationLink {
          ConnectionHistoryView(events: v.connectionEvents, lastTcp: v.lastTcp)
        } label: {
          VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
              Image(systemName: "waveform.path.ecg").foregroundStyle(.blue)
              Text("Connection History").font(.headline)
            }
            if let latest = v.connectionEvents.first {
              Text(latest.detail.isEmpty ? latest.title : "\(latest.title) · \(latest.detail)")
                .font(.subheadline).foregroundStyle(.secondary).lineLimit(1)
            }
            if let lastTcp = v.lastTcp {
              Text(lastTcp).font(.caption).foregroundStyle(.tertiary).monospacedDigit()
            }
          }.padding(.vertical, 2)
        }
      }
    }
    Section(v.paired ? "FujiMod · Wi-Fi" : "PC AUTO SAVE") {
      Button(v.primary) { session.connect(v.action) }.disabled(!v.enabled)
      if v.canChoose {
        Toggle(
          "Choose photos",
          isOn: Binding(get: { v.choose }, set: { session.connect(.browse(.choose(enabled: $0))) }))
      }
      ForEach(v.setup, id: \.title) { item in
        Button(role: item.destructive ? .destructive : nil) {
          session.connect(item.event)
        } label: {
          if case .pair = item.event {
            Label(item.title, systemImage: "qrcode")
          } else {
            Text(item.title)
          }
        }.disabled(!v.canSetup)
      }
    }
    Section {
      Toggle(
        "Geotag on Import",
        isOn: Binding(get: { v.tracking }, set: { _ in session.connect(.geotag) }))
    }
    if !v.recovery.isEmpty {
      Section("Interrupted Imports") {
        Button("Check Photos") { session.connect(.check) }
        ForEach(v.recovery, id: \.token) { row in
          Button("Allow Reimport of " + row.filename) { session.connect(.retry(row.token)) }
        }
      }
    }
  }
}

private struct CameraIllustration: View {
  let name: String
  var body: some View {
    if let url = Bundle.main.url(forResource: name, withExtension: "png"),
      let source = CGImageSourceCreateWithURL(url as CFURL, nil),
      let cgImage = CGImageSourceCreateImageAtIndex(source, 0, nil)
    {
      Image(decorative: cgImage, scale: 1).resizable().scaledToFit().frame(maxHeight: 160)
        .accessibilityHidden(true)
    } else {
      Image(name).resizable().scaledToFit().frame(maxHeight: 160)
        .accessibilityHidden(true)
    }
  }
}

private struct TransferBar: View {
  let value: Double
  let tint: Color
  var body: some View {
    let clamped = min(max(value, 0), 1)
    GeometryReader { geo in
      ZStack(alignment: .leading) {
        Capsule().fill(Color.white.opacity(0.18))
        Capsule().fill(tint).frame(width: geo.size.width * clamped)
      }
    }.frame(height: 4)
  }
}

private struct ConnectionHistoryView: View {
  let events: [ConnectionEvent]
  let lastTcp: String?
  var body: some View {
    List {
      if let lastTcp {
        Section {
          Text(lastTcp).font(.footnote).foregroundStyle(.secondary).monospacedDigit()
        }
      }
      if events.isEmpty {
        ContentUnavailableView(
          "No Connection Events", systemImage: "waveform.path.ecg",
          description: Text("Events appear here once the camera connects."))
      } else {
        Section {
          ForEach(events, id: \.id) { event in
            HStack(alignment: .firstTextBaseline, spacing: 12) {
              VStack(alignment: .leading, spacing: 2) {
                Text(event.title).font(.subheadline.weight(.medium))
                if !event.detail.isEmpty {
                  Text(event.detail).font(.footnote).foregroundStyle(.secondary)
                }
              }
              Spacer(minLength: 8)
              Text(event.ago).font(.caption).foregroundStyle(.tertiary).monospacedDigit()
            }
          }
        }
      }
    }.scrollContentBackground(.hidden).background(.black).navigationTitle("Connection History")
  }
}

private struct PairCamera: View {
  @EnvironmentObject var session: Session
  @ObservedObject var entry: PairingEntry
  var body: some View {
    Form {
      if let image = entry.image {
        Image(decorative: image, scale: 1).interpolation(.none).resizable().scaledToFit()
        Button("Save Pairing") { session.connect(.savePairing) }
      } else {
        TextField("Hotspot name", text: $entry.name)
        SecureField("Password", text: $entry.password)
        Button("Show QR Code") { session.connect(.showCode) }
      }
      if let issue = session.view.connection.issue { Text(issue).foregroundStyle(.orange) }
    }.formStyle(.grouped).navigationTitle("Pair Camera")
      .onAppear { entry.restoreHotspot() }
  }
}

private struct CameraSettings: View {
  @EnvironmentObject var session: Session
  @Environment(\.dynamicTypeSize) private var typeSize
  private var path: [SettingsRoute] { session.view.settingsPath }
  var body: some View {
    NavigationStack(
      path: Binding(
        get: { path },
        set: { next in
          for _ in next.count..<max(next.count, path.count) { session.send(.back) }
        })
    ) {
      List {
        Section {
          Button {
            session.send(.openLibrary)
          } label: {
            HStack {
              Label("Library", systemImage: "books.vertical")
              Spacer()
              Text(session.view.settings.total.formatted()).foregroundStyle(.secondary)
              Image(systemName: "chevron.forward").font(.caption.bold()).foregroundStyle(.tertiary)
            }.foregroundStyle(.primary).contentShape(Rectangle())
          }.buttonStyle(.plain).accessibilityLabel("Library")
            .accessibilityValue(session.view.settings.total.formatted())
        }
        if !session.view.favorites.isEmpty {
          Section("Custom Settings") {
            LazyVGrid(
              columns: [
                GridItem(.adaptive(minimum: typeSize.isAccessibilitySize ? 300 : 158), spacing: 8)
              ], spacing: 8
            ) {
              ForEach(session.view.favorites, id: \.slot) { favorite in
                Button {
                  if let id = favorite.id { session.recipe(.open(id: id)) }
                } label: {
                  HStack(spacing: 8) {
                    SettingThumbnail(photo: favorite.photo, size: 42)
                    VStack(alignment: .leading, spacing: 3) {
                      Text(favorite.slot).font(.caption.bold().monospacedDigit())
                        .foregroundStyle(
                          favorite.id != nil && session.view.current == favorite.id
                            ? Color.yellow : .secondary)
                      Text(favorite.value).font(.subheadline.weight(.medium)).minimumScaleFactor(
                        0.87)
                    }
                    Spacer(minLength: 0)
                  }.padding(8).frame(maxWidth: .infinity, minHeight: 64)
                    .background(Color(white: 0.105), in: .rect(cornerRadius: 16))
                }.buttonStyle(.plain).disabled(favorite.id == nil)
                  .accessibilityIdentifier(favorite.slot)
              }
            }.listRowInsets(EdgeInsets()).listRowBackground(Color.clear)
          }
        }
      }.scrollContentBackground(.hidden).background(.black)
        .navigationTitle("Settings")
        .toolbar {
          if session.view.selected != nil {
            #if os(iOS)
              ToolbarItem(placement: .topBarLeading) { CameraPicker() }
            #else
              ToolbarItem(placement: .navigation) { CameraPicker() }
            #endif
          }
        }
        .navigationDestination(for: SettingsRoute.self) { page in
          switch page {
          case .library: Recipes(browser: session.view.settings)
          case .detail: SettingDetail()
          }
        }
    }
  }
}
