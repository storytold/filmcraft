import SwiftUI

// MARK: music video actions

extension AppModel {
    /// Line up the selected timeline clips by their sound (the first selected clip stays put).
    func syncSelectionBySound() {
        guard poll.selection.count >= 2 else {
            show("Select two or more clips to sync.", error: true)
            return
        }
        let clips = poll.selection
        Task { await background("Syncing by sound…") { try $0.execute("clip.synchronize", ["method": "audio", "clips": clips]) } }
    }

    /// An unnamed sequence marker on every `every`-th beat of the selected music clip.
    func addBeatMarkers(every: Int, offset: Int = 0) {
        var p: [String: Any] = ["every": every, "offset": offset]
        if let c = poll.selection.first { p["clip"] = c }
        Task {
            guard let r = await background("Finding the beats…", { try $0.execute("markers.addBeats", p) }) else { return }
            let n = r["markers"].array.count
            let bpm = r["bpm"].double.map { String(format: "%.0f BPM", $0) } ?? ""
            show(n == 0 ? "Every beat already has a marker. \(bpm)" : "Added \(n) beat markers. \(bpm)")
        }
    }

    /// Cut bin clips to the sequence's unnamed markers, keeping the song.
    func cutToMarkers(_ items: [Int]) {
        run("clip.automateToSequence", ["items": items, "placement": "unnumberedMarkers", "method": "overwrite", "ignoreAudio": true])
    }

    /// Sync cameras (and the song) by sound and edit them as one multi-camera clip.
    func createMulticam(items: [Int], song: Int?, method: String, name: String) {
        var p: [String: Any] = ["items": items, "method": method]
        if let song { p["song"] = song }
        if !name.isEmpty { p["name"] = name }
        Task {
            if await background("Syncing cameras…", { try $0.call("createMulticam", p) }) != nil {
                workspace = .multicam
            }
        }
    }
}

// MARK: multicam monitor

/// The cameras of the multi-camera clip under the playhead. Tap a camera to cut to it while
/// playing (recorded as edits) or to switch the clip while stopped. Number keys 1–9 do the same.
struct MulticamView: View {
    @Environment(AppModel.self) private var model
    @State private var grid: JSON = .null

    var body: some View {
        VStack(spacing: 8) {
            if grid["clip"].isNull {
                ContentUnavailableView {
                    Label("No Multi-Camera Clip", systemImage: "square.grid.2x2")
                } description: {
                    Text("Select camera clips and a song in the bin, then choose Multicam to sync them by sound.")
                } actions: {
                    Button("Create Multi-Camera…") { model.multicamSheet = true }.buttonStyle(.glassProminent)
                }
            } else {
                GeometryReader { g in
                    let cols = max(grid["cols"].int ?? 2, 1), rows = max(grid["rows"].int ?? 2, 1)
                    ZStack {
                        FrameView(engine: model.engine, request: ["view": "multicam", "width": Double(g.size.width) / Double(cols)], fps: model.poll.playing ? 30 : 15)
                        VStack(spacing: 0) {
                            ForEach(0..<rows, id: \.self) { r in
                                HStack(spacing: 0) {
                                    ForEach(0..<cols, id: \.self) { c in cell(r * cols + c) }
                                }
                            }
                        }
                    }
                }
                .aspectRatio(16 / 9, contentMode: .fit)
                .clipShape(RoundedRectangle(cornerRadius: 12))
                controls
            }
        }
        .padding(8)
        .task {
            while !Task.isCancelled {
                if let j = try? model.engine.execute("multicam.grid") { grid = j }
                try? await Task.sleep(nanoseconds: 250_000_000)
            }
        }
    }

    @ViewBuilder
    private func cell(_ index: Int) -> some View {
        let info = grid["cells"].array.first { $0["cell"].int == index }
        let active = info?["active"].bool == true
        Rectangle()
            .fill(.clear)
            .contentShape(Rectangle())
            .overlay(alignment: .topLeading) {
                if let info {
                    Text("\(info["camera"].int ?? 0)  \(info["name"].string ?? "")")
                        .font(.caption.bold())
                        .padding(.horizontal, 8).padding(.vertical, 3)
                        .glassEffect(.regular.tint(active ? Color.red : nil), in: .capsule)
                        .padding(6)
                }
            }
            .overlay { if active { Rectangle().strokeBorder(model.multicamRecording ? .red : .yellow, lineWidth: 3) } }
            .onTapGesture { if let cam = info?["camera"].int { model.selectCamera(cam) } }
            .accessibilityElement()
            .accessibilityLabel(info.map { "Camera \($0["camera"].int ?? 0) \($0["name"].string ?? "")" } ?? "Empty")
            .accessibilityAddTraits(active ? [.isButton, .isSelected] : .isButton)
    }

    private var controls: some View {
        GlassEffectContainer {
            HStack(spacing: 12) {
                Button {
                    if model.multicamRecording {
                        model.run("multicam.recordStop")
                        model.multicamRecording = false
                    } else {
                        model.startMulticamRecordingIfNeeded()
                    }
                } label: {
                    Label(model.multicamRecording ? "Stop Recording" : "Record Cuts", systemImage: model.multicamRecording ? "stop.circle.fill" : "record.circle")
                }
                .buttonStyle(.glass)
                .tint(model.multicamRecording ? .red : nil)
                Button { model.togglePlay() } label: { Image(systemName: model.poll.playing ? "pause.fill" : "play.fill") }
                    .buttonStyle(.glassProminent)
                Menu {
                    ForEach(["auto", "2x2", "3x3", "4x4"], id: \.self) { l in
                        Button(l == "auto" ? "Automatic" : l) { model.run("multicam.gridLayout", ["layout": l]) }
                    }
                } label: { Label("Layout", systemImage: "square.grid.3x3") }
                .buttonStyle(.glass)
                if (grid["pages"].int ?? 1) > 1 {
                    Button { model.run("multicam.page", ["page": "prev"]) } label: { Image(systemName: "chevron.left") }.buttonStyle(.glass)
                    Text("\((grid["page"].int ?? 0) + 1)/\(grid["pages"].int ?? 1)").monospacedDigit()
                    Button { model.run("multicam.page", ["page": "next"]) } label: { Image(systemName: "chevron.right") }.buttonStyle(.glass)
                }
                Button { model.run("multicam.audioFollowsVideo", [:]) } label: { Label("Audio Follows Video", systemImage: "speaker.wave.2") }
                    .buttonStyle(.glass)
                Button { model.run("clip.multicamFlatten") } label: { Label("Flatten", systemImage: "square.stack.3d.down.right") }
                    .buttonStyle(.glass)
            }
        }
    }
}

// MARK: create multicam

/// Pick the camera clips and the song; FilmCraft lines them up by sound and opens a sequence with
/// one multi-camera clip, the song as its soundtrack.
struct CreateMulticamSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var chosen: Set<Int> = []
    @State private var song: Int?
    @State private var method = "audio"
    @State private var name = ""

    private var clips: [ProjectItem] {
        model.project.items.values.filter { $0.kind == "video" || $0.kind == "audio" }.sorted { $0.name < $1.name }
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("Name", text: $name, prompt: Text("Music Video Multicam"))
                    Picker("Sync by", selection: $method) {
                        Text("Sound").tag("audio")
                        Text("Timecode").tag("timecode")
                        Text("In points").tag("in")
                        Text("Clip markers").tag("marker")
                    }
                    Picker("Song (soundtrack)", selection: $song) {
                        Text("None: use camera sound").tag(Int?.none)
                        ForEach(clips.filter { $0.media?.hasAudio == true }) { Text($0.name).tag(Int?.some($0.id)) }
                    }
                } footer: {
                    Text("With a song, every camera is synced to it and the cameras' own sound is muted, so cuts never jump the music.")
                }
                Section("Cameras") {
                    ForEach(clips.filter { $0.media?.hasVideo == true }) { item in
                        Toggle(isOn: Binding(get: { chosen.contains(item.id) }, set: { on in
                            if on { chosen.insert(item.id) } else { chosen.remove(item.id) }
                        })) {
                            VStack(alignment: .leading) {
                                Text(item.name)
                                Text(item.media?.resolution ?? "").font(.caption).foregroundStyle(.secondary)
                            }
                        }
                    }
                }
            }
            .navigationTitle("Create Multi-Camera")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Sync") {
                        model.createMulticam(items: Array(chosen.subtracting(song.map { [$0] } ?? [])), song: song, method: method, name: name)
                        dismiss()
                    }
                    .disabled(chosen.subtracting(song.map { [$0] } ?? []).count < (song == nil ? 2 : 1))
                }
            }
            .onAppear {
                chosen = Set(model.multicamSelection.filter { model.project.items[$0]?.media?.hasVideo == true })
                song = model.multicamSelection.first { model.project.items[$0]?.kind == "audio" }
            }
        }
    }
}

/// Music video tools for the timeline: sync, beat markers, cutting to them, stabilizing.
struct MusicVideoMenu: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        Menu {
            Button { model.multicamSheet = true } label: { Label("Create Multi-Camera…", systemImage: "square.grid.2x2") }
            Button { model.syncSelectionBySound() } label: { Label("Sync Selected Clips by Sound", systemImage: "waveform") }
            Section("Beat markers on the selected song") {
                Button("Every Beat") { model.addBeatMarkers(every: 1) }
                Button("Every Other Beat") { model.addBeatMarkers(every: 2) }
                Button("Every Bar (4 beats)") { model.addBeatMarkers(every: 4) }
            }
            Button { model.cutToMarkers(model.poll.projectSelection) } label: { Label("Cut Bin Selection to Markers", systemImage: "bookmark") }
                .disabled(model.poll.projectSelection.isEmpty)
            Button { model.applyEffect("warp_stabilizer") } label: { Label("Stabilize Selection", systemImage: "camera.metering.center.weighted") }
            Button { model.addAdjustmentLayer() } label: { Label("Adjustment Layer over Selection", systemImage: "slider.horizontal.3") }
        } label: {
            Label("Music Video", systemImage: "music.note.tv")
        }
    }
}
