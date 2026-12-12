import SwiftUI

/// Projects: recent ones, new, the demo, and this iPad's performance profile.
struct HomeView: View {
    @Environment(AppModel.self) private var model
    @State private var naming = false
    @State private var newName = ""
    @State private var files: [URL] = []

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 24) {
                    HStack(spacing: 12) {
                        Button { naming = true } label: { Label("New Project", systemImage: "plus") }
                            .buttonStyle(.glassProminent)
                        Button { model.openDemo() } label: { Label("Demo Project", systemImage: "film") }
                            .buttonStyle(.glass)
                        Spacer()
                        Text("\(model.profile.chip) · \(model.profile.tierLabel)")
                            .font(.callout).foregroundStyle(.secondary)
                    }
                    if model.poll.recovery > 0 {
                        HStack {
                            Label("FilmCraft closed with unsaved work.", systemImage: "lifepreserver").foregroundStyle(.orange)
                            Button("Recover") { model.recover() }.buttonStyle(.glass)
                            Button("Discard", role: .destructive) { model.run("file.discardRecovery", ["all": true]) }
                        }
                    }
                    Text("Projects").font(.title2.bold())
                    if files.isEmpty {
                        ContentUnavailableView("No Projects Yet", systemImage: "film.stack", description: Text("Projects live in FilmCraft › Projects in the Files app."))
                    } else {
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 220), spacing: 16)], spacing: 16) {
                            ForEach(files, id: \.self) { url in
                                Button { model.open(url) } label: {
                                    VStack(alignment: .leading, spacing: 6) {
                                        Image(systemName: "film.stack").font(.largeTitle).frame(maxWidth: .infinity, minHeight: 90)
                                        Text(url.deletingPathExtension().lastPathComponent).font(.headline).lineLimit(1)
                                        Text(modified(url)).font(.caption).foregroundStyle(.secondary)
                                    }
                                    .padding()
                                    .glassEffect(.regular.interactive(), in: .rect(cornerRadius: 20))
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }
                }
                .padding(24)
            }
            .navigationTitle("FilmCraft")
            .toolbar {
                ToolbarItem(placement: .primaryAction) {
                    Button { model.settingsSheet = true } label: { Label("Settings", systemImage: "gearshape") }
                }
            }
            .onAppear { files = model.projectFiles }
            .alert("New Project", isPresented: $naming) {
                TextField("Name", text: $newName)
                Button("Create") { model.newProject(named: newName); newName = "" }
                Button("Cancel", role: .cancel) {}
            }
        }
    }

    private func modified(_ url: URL) -> String {
        let d = (try? url.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .now
        return d.formatted(date: .abbreviated, time: .shortened)
    }
}

/// A new sequence: common sizes for landscape, vertical and square video.
struct NewSequenceSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var name = "Sequence 1"
    @State private var size = "1920x1080"
    @State private var fps = 23.976

    private let sizes = [("3840x2160", "4K UHD 16:9"), ("1920x1080", "HD 16:9"), ("1080x1920", "Vertical 9:16"), ("2160x3840", "Vertical 4K 9:16"), ("1080x1080", "Square"), ("1080x1350", "Portrait 4:5")]
    private let rates = [23.976, 24, 25, 29.97, 30, 50, 59.94, 60]

    var body: some View {
        NavigationStack {
            Form {
                TextField("Name", text: $name)
                Picker("Frame size", selection: $size) {
                    ForEach(sizes, id: \.0) { Text("\($0.1) (\($0.0.replacingOccurrences(of: "x", with: " × ")))").tag($0.0) }
                }
                Picker("Frame rate", selection: $fps) {
                    ForEach(rates, id: \.self) { Text(String(format: $0.rounded() == $0 ? "%.0f fps" : "%.3g fps", $0)).tag($0) }
                }
            }
            .navigationTitle("New Sequence")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Create") {
                        let p = size.split(separator: "x").compactMap { Int($0) }
                        model.newSequence(name: name, width: p.first ?? 1920, height: p.last ?? 1080, fps: fps)
                        dismiss()
                    }
                }
            }
        }
    }
}

/// Settings: this iPad's profile and the playback and proxy choices.
struct SettingsView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var perf: JSON = .null

    var body: some View {
        NavigationStack {
            Form {
                Section("This iPad") {
                    LabeledContent("Chip", value: model.profile.chip)
                    LabeledContent("Memory", value: ByteCountFormatter.string(fromByteCount: Int64(model.profile.physicalMemory), countStyle: .memory))
                    LabeledContent("Performance profile", value: model.profile.tierLabel)
                    LabeledContent("Frame cache", value: "\(model.profile.frameCacheMB) MB")
                    LabeledContent("Decoder cache", value: "\(model.profile.decoderCacheMB) MB")
                    LabeledContent("Render threads", value: "\(model.profile.frameWorkers)")
                    LabeledContent("Read-ahead", value: "\(model.profile.prefetchFrames) frames")
                    LabeledContent("Multi-camera cells", value: "\(model.profile.multicamCells)")
                    LabeledContent("GPU compositing", value: model.profile.gpu ? "On" : "Off")
                    LabeledContent("Hardware decoding", value: model.profile.hardwareDecoding)
                }
                Section {
                    Picker("Playback resolution", selection: Binding(get: { model.playbackResolution ?? 0 }, set: { model.setResolution(playback: $0 == 0 ? nil : $0) })) {
                        Text("Automatic").tag(0.0)
                        Text("Full").tag(1.0)
                        Text("1/2").tag(0.5)
                        Text("1/4").tag(0.25)
                    }
                    Picker("Paused resolution", selection: Binding(get: { model.pausedResolution }, set: { model.setResolution(playback: model.playbackResolution, paused: $0) })) {
                        Text("Full").tag(1.0)
                        Text("1/2").tag(0.5)
                    }
                } header: { Text("Playback") } footer: {
                    Text("Automatic lowers the playback resolution for footage larger than this iPad plays smoothly, and lowers it further when the iPad is hot or in Low Power Mode.")
                }
                Section("Performance") {
                    ForEach(perf.object.keys.sorted(), id: \.self) { k in
                        LabeledContent(k, value: perf[k].text)
                    }
                }
            }
            .navigationTitle("Settings")
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .task { perf = (try? model.engine.call("perf")) ?? .null }
        }
    }
}
