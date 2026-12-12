import SwiftUI

@main
struct FilmCraftPadApp: App {
    @State private var model: AppModel?
    @State private var failure: String?
    @Environment(\.scenePhase) private var phase

    var body: some Scene {
        WindowGroup {
            Group {
                if let model {
                    RootView().environment(model)
                } else if let failure {
                    ContentUnavailableView("FilmCraft could not start", systemImage: "exclamationmark.triangle", description: Text(failure))
                } else {
                    ProgressView()
                }
            }
            .task {
                guard model == nil, failure == nil else { return }
                do { model = try AppModel() } catch { failure = error.localizedDescription }
            }
            .onChange(of: phase) { _, p in
                guard let model else { return }
                if p == .background {
                    if model.poll.dirty, model.poll.path != nil { model.save() }
                    model.stop()
                }
            }
        }
        .commands { EditorCommands(model: model) }
    }
}

struct RootView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var model = model
        Group {
            if model.showHome {
                HomeView()
                    .sheet(isPresented: $model.settingsSheet) { SettingsView() }
            } else {
                EditorView()
            }
        }
        .preferredColorScheme(.dark)
    }
}

/// Keyboard: the editing keys of desktop editors, for the Magic Keyboard.
struct EditorCommands: Commands {
    let model: AppModel?

    var body: some Commands {
        CommandGroup(replacing: .undoRedo) {
            Button("Undo") { model?.undo() }.keyboardShortcut("z")
            Button("Redo") { model?.redo() }.keyboardShortcut("z", modifiers: [.command, .shift])
        }
        CommandGroup(replacing: .saveItem) {
            Button("Save") { model?.save() }.keyboardShortcut("s")
            Button("Export…") { model?.exportSheet = true }.keyboardShortcut("m")
        }
        CommandMenu("Playback") {
            Button("Play / Stop") { model?.togglePlay() }.keyboardShortcut(.space, modifiers: [])
            Button("Shuttle Back") { model?.shuttle("j") }.keyboardShortcut("j", modifiers: [])
            Button("Stop") { model?.shuttle("k") }.keyboardShortcut("k", modifiers: [])
            Button("Shuttle Forward") { model?.shuttle("l") }.keyboardShortcut("l", modifiers: [])
            Button("Previous Frame") { model?.step(-1) }.keyboardShortcut(.leftArrow, modifiers: [])
            Button("Next Frame") { model?.step(1) }.keyboardShortcut(.rightArrow, modifiers: [])
        }
        CommandMenu("Marker") {
            Button("Mark In") { model?.markIn() }.keyboardShortcut("i", modifiers: [])
            Button("Mark Out") { model?.markOut() }.keyboardShortcut("o", modifiers: [])
            Button("Add Marker") { model?.addMarker() }.keyboardShortcut("m", modifiers: [])
            Divider()
            Button("Markers on Every Beat") { model?.addBeatMarkers(every: 1) }
            Button("Markers on Every Bar") { model?.addBeatMarkers(every: 4) }
        }
        CommandMenu("Clip") {
            Button("Add Edit") { model?.razorAtPlayhead(allTracks: false) }.keyboardShortcut("k")
            Button("Add Edit to All Tracks") { model?.razorAtPlayhead(allTracks: true) }.keyboardShortcut("k", modifiers: [.command, .shift])
            Button("Delete") { model?.deleteSelection(ripple: false) }.keyboardShortcut(.delete, modifiers: [])
            Button("Ripple Delete") { model?.deleteSelection(ripple: true) }.keyboardShortcut(.delete, modifiers: [.shift])
            Divider()
            Button("Sync Selected by Sound") { model?.syncSelectionBySound() }
            Button("Stabilize") { model?.applyEffect("warp_stabilizer") }
            Button("Adjustment Layer over Selection") { model?.addAdjustmentLayer() }
        }
        CommandMenu("Tools") {
            ForEach(Tool.allCases) { t in
                Button(t.title) { model?.tool = t }.keyboardShortcut(t.key, modifiers: [])
            }
        }
        CommandMenu("Multicam") {
            ForEach(1...9, id: \.self) { n in
                Button("Camera \(n)") { model?.selectCamera(n) }.keyboardShortcut(KeyEquivalent(Character("\(n)")), modifiers: [])
            }
        }
    }
}
