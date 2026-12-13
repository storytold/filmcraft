import SwiftUI

/// The playhead's timecode, following playback on every refresh.
struct TimecodeLabel: View {
    @Environment(AppModel.self) private var model
    var source = false

    var body: some View {
        TimelineView(.animation(minimumInterval: 1.0 / 30.0, paused: !model.poll.playing)) { _ in
            let t = model.engine.playerTime ?? (source ? model.poll.sourcePlayhead : model.poll.playhead)
            Text(Ticks.timecode(t, fps: fps))
                .font(.system(.callout, design: .monospaced).weight(.semibold))
                .foregroundStyle(source ? Color.cyan : Color.yellow)
                .contentTransition(.numericText())
        }
    }

    private var fps: Double {
        if source, let item = model.poll.sourceItem, let m = model.project.items[item]?.media, let f = m.fps { return f }
        return model.timeline?.fps ?? 24
    }
}

/// A glass button for a transport bar.
struct TransportButton: View {
    let symbol: String
    let help: String
    var prominent = false
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: prominent ? 20 : 15, weight: .semibold))
                .frame(width: prominent ? 46 : 34, height: prominent ? 46 : 34)
        }
        .buttonStyle(.plain)
        .contentShape(Circle())
        .glassEffect(prominent ? .regular.tint(.accentColor).interactive() : .regular.interactive(), in: .circle)
        .accessibilityLabel(help)
        .help(help)
    }
}

/// The Program or Source monitor: the picture, its timecode and a floating glass transport.
struct MonitorView: View {
    @Environment(AppModel.self) private var model
    var source = false
    @Namespace private var glass

    var body: some View {
        ZStack {
            Color.black
            FrameView(engine: model.engine, request: ["view": source ? "source" : "program"], fps: model.poll.playing ? 60 : 30)
            if !source && model.timeline == nil {
                ContentUnavailableView("No Sequence", systemImage: "film.stack", description: Text("Add a clip from the bins, or make a new sequence."))
                    .foregroundStyle(.white)
            }
            if source && model.poll.sourceItem == nil {
                ContentUnavailableView("Source Monitor", systemImage: "play.rectangle", description: Text("Double-tap a clip in the bins to open it here."))
                    .foregroundStyle(.white)
            }
        }
        .overlay(alignment: .topLeading) {
            HStack(spacing: 8) {
                Text(source ? (model.poll.sourceItem.flatMap { model.project.items[$0]?.name } ?? "Source") : (model.timeline?.name ?? "Program"))
                    .font(.caption.weight(.semibold))
                    .lineLimit(1)
                TimecodeLabel(source: source)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
            .glassEffect(.regular, in: .capsule)
            .padding(10)
        }
        .overlay(alignment: .topTrailing) {
            if !source { monitorMenu.padding(10) }
        }
        .overlay(alignment: .bottom) {
            transport.padding(.bottom, 12)
        }
        .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
    }

    private var monitorMenu: some View {
        HStack(spacing: 6) {
            Button {
                model.toggleProxies()
            } label: {
                Label("Proxies", systemImage: model.poll.useProxies ? "p.square.fill" : "p.square")
                    .labelStyle(.iconOnly)
                    .frame(width: 30, height: 30)
            }
            .buttonStyle(.plain)
            .glassEffect(model.poll.useProxies ? .regular.tint(.orange).interactive() : .regular.interactive(), in: .circle)
            .help("Toggle Proxies")
            Menu {
                Picker("Playback Resolution", selection: Binding(get: { model.playbackResolution ?? 0 }, set: { model.setResolution(playback: $0 == 0 ? nil : $0) })) {
                    Text("Automatic").tag(0.0)
                    Text("Full").tag(1.0)
                    Text("1/2").tag(0.5)
                    Text("1/4").tag(0.25)
                }
                Picker("Paused Resolution", selection: Binding(get: { model.pausedResolution }, set: { model.setResolution(playback: model.playbackResolution, paused: $0) })) {
                    Text("Full").tag(1.0)
                    Text("1/2").tag(0.5)
                }
            } label: {
                Image(systemName: "slider.horizontal.below.rectangle")
                    .frame(width: 30, height: 30)
            }
            .glassEffect(.regular.interactive(), in: .circle)
        }
    }

    private var transport: some View {
        GlassEffectContainer(spacing: 10) {
            HStack(spacing: 8) {
                TransportButton(symbol: "arrow.right.to.line.compact", help: "Mark In (I)") { model.markIn(source: source) }
                TransportButton(symbol: "arrow.left.to.line.compact", help: "Mark Out (O)") { model.markOut(source: source) }
                TransportButton(symbol: "backward.frame.fill", help: "Step Back (←)") { model.step(-1) }
                TransportButton(symbol: model.poll.playing ? "pause.fill" : "play.fill", help: "Play/Stop (Space)", prominent: true) {
                    model.togglePlay(source: source)
                }
                TransportButton(symbol: "forward.frame.fill", help: "Step Forward (→)") { model.step(1) }
                if source {
                    TransportButton(symbol: "arrow.down.to.line", help: "Insert (,)") { model.run("source.insert") }
                    TransportButton(symbol: "arrow.down.square", help: "Overwrite (.)") { model.run("source.overwrite") }
                } else {
                    TransportButton(symbol: "bookmark", help: "Add Marker (M)") { model.addMarker() }
                    TransportButton(symbol: "arrow.up.to.line", help: "Lift (;)") { model.run("sequence.lift") }
                    TransportButton(symbol: "arrow.up.square", help: "Extract (')") { model.run("sequence.extract") }
                }
            }
        }
    }
}
