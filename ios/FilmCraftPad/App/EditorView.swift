import SwiftUI

extension AppModel {
    /// Bring back the newest auto-saved project after a crash.
    func recover() {
        Task {
            if await background("Recovering…", { try $0.execute("file.recover") }) != nil {
                showHome = false
            }
        }
    }
}

/// The editor: bins beside the monitors over the timeline, an inspector for the workspace, and the
/// glass toolbar.
struct EditorView: View {
    @Environment(AppModel.self) private var model
    @State private var columns = NavigationSplitViewVisibility.all

    var body: some View {
        @Bindable var model = model
        NavigationSplitView(columnVisibility: $columns) {
            BinsView()
                .navigationSplitViewColumnWidth(min: 260, ideal: 320, max: 420)
        } detail: {
            VStack(spacing: 6) {
                HStack(spacing: 6) {
                    if model.workspace == .multicam {
                        MulticamView()
                    } else if model.showSourceMonitor {
                        MonitorView(source: true)
                    }
                    MonitorView()
                    if model.showInspector { inspector.frame(width: 360) }
                }
                .frame(minHeight: 240)
                TimelinePanel()
                    .dropDestination(for: String.self) { values, _ in
                        let ids = values.compactMap { $0.hasPrefix("filmcraft-item:") ? Int($0.dropFirst(15)) : nil }
                        for id in ids { model.addToTimeline(id) }
                        return !ids.isEmpty
                    }
            }
            .padding(6)
            .toolbar { toolbar }
            .navigationTitle(model.poll.name.isEmpty ? "SlopCraft" : model.poll.name + (model.poll.dirty ? " •" : ""))
            .navigationBarTitleDisplayMode(.inline)
        }
        .overlay(alignment: .top) { banner }
        .overlay { busy }
        .sheet(isPresented: $model.exportSheet) { ExportView() }
        .sheet(isPresented: $model.newSequenceSheet) { NewSequenceSheet() }
        .sheet(isPresented: $model.multicamSheet) { CreateMulticamSheet() }
        .sheet(isPresented: $model.settingsSheet) { SettingsView() }
    }

    @ViewBuilder
    private var inspector: some View {
        Group {
            switch model.workspace {
            case .edit: TabView { EffectControlsView().tabItem { Label("Controls", systemImage: "slider.horizontal.3") }; ProxiesView().tabItem { Label("Proxies", systemImage: "p.square") } }
            case .effects: TabView { EffectsBrowserView().tabItem { Label("Effects", systemImage: "sparkles") }; EffectControlsView().tabItem { Label("Controls", systemImage: "slider.horizontal.3") } }
            case .color: VStack(spacing: 0) { ScopesView().frame(height: 220); ColorView() }
            case .audio: AudioMixerView()
            case .captions: TitlesView()
            case .multicam: EffectControlsView()
            }
        }
        .clipShape(RoundedRectangle(cornerRadius: 16))
    }

    @ToolbarContentBuilder
    private var toolbar: some ToolbarContent {
        ToolbarItem(placement: .topBarLeading) {
            Button { model.closeProject() } label: { Label("Projects", systemImage: "chevron.backward") }
        }
        ToolbarItem(placement: .principal) {
            Picker("Workspace", selection: Binding(get: { model.workspace }, set: { model.workspace = $0 })) {
                ForEach(Workspace.allCases) { Label($0.title, systemImage: $0.symbol).tag($0) }
            }
            .pickerStyle(.segmented)
            .frame(width: 560)
        }
        ToolbarItemGroup(placement: .topBarTrailing) {
            Button { model.undo() } label: { Label("Undo", systemImage: "arrow.uturn.backward") }.disabled(!model.poll.canUndo)
            Button { model.redo() } label: { Label("Redo", systemImage: "arrow.uturn.forward") }.disabled(!model.poll.canRedo)
            MusicVideoMenu()
            Menu {
                Toggle("Source Monitor", isOn: Binding(get: { model.showSourceMonitor }, set: { model.showSourceMonitor = $0 }))
                Toggle("Inspector", isOn: Binding(get: { model.showInspector }, set: { model.showInspector = $0 }))
                Toggle("Edit with Proxies", isOn: Binding(get: { model.poll.useProxies }, set: { _ in model.toggleProxies() }))
                Button("New Sequence…") { model.newSequenceSheet = true }
                Button("Settings…") { model.settingsSheet = true }
            } label: { Label("View", systemImage: "rectangle.3.group") }
            Button { model.save() } label: { Label("Save", systemImage: "square.and.arrow.down") }
            Button { model.exportSheet = true } label: { Label("Export", systemImage: "square.and.arrow.up") }
                .buttonStyle(.glassProminent)
        }
    }

    @ViewBuilder
    private var banner: some View {
        if let b = model.banner {
            Label(b.text, systemImage: b.isError ? "exclamationmark.triangle.fill" : "checkmark.circle")
                .padding(.horizontal, 16).padding(.vertical, 10)
                .glassEffect(.regular.tint(b.isError ? Color.red.opacity(0.4) : nil), in: .capsule)
                .padding(.top, 8)
                .transition(.move(edge: .top).combined(with: .opacity))
                .onTapGesture { model.banner = nil }
                .accessibilityAddTraits(.updatesFrequently)
        }
    }

    @ViewBuilder
    private var busy: some View {
        if let label = model.busy {
            ZStack {
                Color.black.opacity(0.15).ignoresSafeArea()
                HStack(spacing: 12) {
                    ProgressView()
                    Text(label)
                }
                .padding(20)
                .glassEffect(.regular, in: .rect(cornerRadius: 20))
            }
            .accessibilityElement(children: .combine)
        }
    }
}
