import SwiftUI

/// The timeline with its floating glass tool palette and zoom controls.
struct TimelinePanel: View {
    @Environment(AppModel.self) private var model
    @State private var zoom: TimelineHost.ZoomCommand?
    @State private var zoomCount = 0
    @Namespace private var toolGlass

    var body: some View {
        TimelineHost(zoomCommand: zoom)
            .overlay(alignment: .bottom) {
                HStack(spacing: 12) {
                    toolPalette
                    Spacer(minLength: 0)
                    zoomControls
                }
                .padding(.horizontal, 14)
                .padding(.bottom, 10)
            }
            .overlay {
                if model.timeline == nil {
                    ContentUnavailableView {
                        Label("No Sequence Open", systemImage: "film.stack")
                    } description: {
                        Text("Make a sequence, or add a clip from the bins to start one that matches it.")
                    } actions: {
                        Button("New Sequence…") { model.newSequenceSheet = true }
                            .buttonStyle(.glassProminent)
                    }
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
    }

    private var toolPalette: some View {
        GlassEffectContainer(spacing: 6) {
            HStack(spacing: 4) {
                ForEach(Tool.allCases) { t in
                    Button {
                        model.tool = t
                    } label: {
                        Image(systemName: t.symbol)
                            .font(.system(size: 15, weight: .semibold))
                            .frame(width: 36, height: 36)
                    }
                    .buttonStyle(.plain)
                    .glassEffect(model.tool == t ? .regular.tint(.accentColor).interactive() : .regular.interactive(), in: .circle)
                    .glassEffectID(t.rawValue, in: toolGlass)
                    .help("\(t.title) (\(String(t.key.character).uppercased()))")
                    .accessibilityLabel(t.title)
                    .accessibilityAddTraits(model.tool == t ? .isSelected : [])
                }
            }
        }
    }

    private var zoomControls: some View {
        GlassEffectContainer(spacing: 6) {
            HStack(spacing: 4) {
                Button { bump(.zoomOut(zoomCount)) } label: { Image(systemName: "minus.magnifyingglass").frame(width: 34, height: 34) }
                    .buttonStyle(.plain).glassEffect(.regular.interactive(), in: .circle).help("Zoom Out (-)")
                Button { bump(.fit(zoomCount)) } label: { Image(systemName: "arrow.left.and.right.square").frame(width: 34, height: 34) }
                    .buttonStyle(.plain).glassEffect(.regular.interactive(), in: .circle).help("Zoom to Sequence (\\)")
                Button { bump(.zoomIn(zoomCount)) } label: { Image(systemName: "plus.magnifyingglass").frame(width: 34, height: 34) }
                    .buttonStyle(.plain).glassEffect(.regular.interactive(), in: .circle).help("Zoom In (=)")
                Menu {
                    Button("Add Video Track") { model.run("sequence.addTracks", ["video": 1, "audio": 0]) }
                    Button("Add Audio Track") { model.run("sequence.addTracks", ["video": 0, "audio": 1]) }
                    Button("Add Caption Track") { model.run("captions.newTrack", ["format": "Subtitle"]) }
                    Divider()
                    Toggle("Snap", isOn: Binding(get: { model.timeline?.snapping ?? true }, set: { model.run("sequence.snap", ["on": $0]) }))
                    Toggle("Linked Selection", isOn: Binding(get: { model.timeline?.linkedSelection ?? true }, set: { model.run("sequence.linkedSelection", ["on": $0]) }))
                } label: {
                    Image(systemName: "ellipsis").frame(width: 34, height: 34)
                }
                .glassEffect(.regular.interactive(), in: .circle)
            }
        }
    }

    private func bump(_ z: TimelineHost.ZoomCommand) {
        zoomCount += 1
        switch z {
        case .zoomIn: zoom = .zoomIn(zoomCount)
        case .zoomOut: zoom = .zoomOut(zoomCount)
        case .fit: zoom = .fit(zoomCount)
        }
    }

    /// Keyboard zoom (menu commands).
    static func zoomNotification(_ name: String) -> Notification.Name { Notification.Name("FilmCraftZoom.\(name)") }
}
