import BackgroundTasks
import SwiftUI

/// Keeps an export running when FilmCraft leaves the screen: iPadOS 26 continued processing, with
/// the job's progress in the system's progress UI. Each export registers its own identifier just
/// before it is submitted, as the system requires.
@MainActor
enum BackgroundExport {
    static var prefix: String { (Bundle.main.bundleIdentifier ?? "ai.storyteller.filmcraftpad") + ".export." }

    static func begin(job: Int, title: String, model: AppModel) {
        let id = prefix + UUID().uuidString
        let engine = model.engine
        let registered = BGTaskScheduler.shared.register(forTaskWithIdentifier: id, using: .main) { task in
            guard let task = task as? BGContinuedProcessingTask else {
                task.setTaskCompleted(success: false)
                return
            }
            task.progress.totalUnitCount = 1000
            let cancelled = Flag()
            task.expirationHandler = {
                cancelled.on = true
                _ = try? engine.execute("jobs.cancel", ["job": job])
            }
            Task { @MainActor in
                while !cancelled.on {
                    let jobs = (try? engine.execute("jobs.list"))?.array.map(Job.init) ?? []
                    guard let j = jobs.first(where: { $0.id == job }) else {
                        task.setTaskCompleted(success: false)
                        return
                    }
                    task.progress.completedUnitCount = Int64(j.progress * 1000)
                    task.updateTitle(title, subtitle: j.status.isEmpty ? "\(Int(j.progress * 100))%" : j.status)
                    if j.finished {
                        task.setTaskCompleted(success: j.error == nil)
                        return
                    }
                    try? await Task.sleep(nanoseconds: 500_000_000)
                }
                task.setTaskCompleted(success: false)
            }
        }
        guard registered else { return }
        let request = BGContinuedProcessingTaskRequest(identifier: id, title: title, subtitle: "Exporting")
        request.strategy = .fail
        do {
            try BGTaskScheduler.shared.submit(request)
        } catch {
            NSLog("FilmCraft: background export not available: \(error.localizedDescription)")
        }
    }
}

/// Set once by the system's expiration handler, read by the progress loop.
private final class Flag: @unchecked Sendable {
    var on = false
}

/// Export the active sequence: preset, name, range and hardware encoding. Always full
/// resolution, whatever the monitors play (proxies are never exported).
struct ExportView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var presets: [JSON] = []
    @AppStorage("export.preset") private var preset = ""
    @State private var name = ""
    @State private var range = "entire"
    @AppStorage("export.hardware") private var hardware = true
    @State private var started: Int?

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("File name", text: $name, prompt: Text(model.timeline?.name ?? "Export"))
                    Picker("Preset", selection: $preset) {
                        ForEach(presets, id: \.self) { p in
                            Text("\(p["name"].string ?? "") (\(p["formatLabel"].string ?? ""))").tag(p["name"].string ?? "")
                        }
                    }
                    Picker("Range", selection: $range) {
                        Text("Entire Sequence").tag("entire")
                        Text("In to Out").tag("inOut")
                        Text("Work Area").tag("workArea")
                    }
                    Toggle("Hardware Encoding", isOn: $hardware)
                } footer: {
                    Text("Exports render from the original media at full quality, even while you edit with proxies. Files go to FilmCraft › Exports in the Files app.")
                }
                if let job = started, let j = model.poll.jobs.first(where: { $0.id == job }) {
                    Section("Progress") {
                        ProgressView(value: j.progress) { Text(j.label) } currentValueLabel: { Text(j.status) }
                        if let e = j.error { Text(e).foregroundStyle(.red) }
                        if j.finished, j.error == nil {
                            ShareLink(item: model.exportsFolder) { Label("Show in Exports", systemImage: "folder") }
                        } else {
                            Button("Cancel Export", role: .destructive) { model.run("jobs.cancel", ["job": job]) }
                        }
                    }
                }
            }
            .navigationTitle("Export")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Close") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Export") { start() }
                        .buttonStyle(.glassProminent)
                        .disabled(model.poll.activeSequence == nil || preset.isEmpty)
                }
            }
            .onAppear {
                let j = try? model.engine.execute("export.presets.list")
                presets = j?["presets"].array ?? []
                if preset.isEmpty || !presets.contains(where: { $0["name"].string == preset }) {
                    preset = j?["default"].string ?? presets.first?["name"].string ?? ""
                }
            }
        }
    }

    private func start() {
        let title = name.isEmpty ? (model.timeline?.name ?? "Export") : name
        Task {
            if let job = await model.export(preset: preset, name: name, range: range, hardware: hardware) {
                started = job
                BackgroundExport.begin(job: job, title: title, model: model)
            }
        }
    }
}

/// Proxies: what each clip edits with, making and attaching proxies, and the proxy switch.
struct ProxiesView: View {
    @Environment(AppModel.self) private var model
    @State private var preset = ""

    private var media: [ProjectItem] {
        model.project.items.values.filter { $0.media?.hasVideo == true }.sorted { $0.name < $1.name }
    }

    var body: some View {
        List {
            Section {
                Toggle("Edit with Proxies", isOn: Binding(get: { model.poll.useProxies }, set: { _ in model.toggleProxies() }))
                Picker("Proxy Format", selection: $preset) {
                    Text("ProRes Proxy, quarter size").tag("prores_proxy_quarter")
                    Text("ProRes Proxy, half size").tag("prores_proxy_half")
                    Text("ProRes LT, half size").tag("prores_lt_half")
                    Text("H.264, quarter size").tag("h264_quarter")
                    Text("H.264, half size").tag("h264_half")
                }
                Button("Make Proxies for Heavy Clips") {
                    let heavy = media.filter { ($0.media?.width ?? 0) * ($0.media?.height ?? 0) > model.profile.autoProxyOverPixels && !($0.media?.hasProxy ?? false) }
                    if heavy.isEmpty { model.show("Every heavy clip has a proxy.") } else { model.createProxies(heavy.map(\.id), preset: preset) }
                }
            } footer: {
                Text("This iPad (\(model.profile.tierLabel)) plays up to \(model.profile.autoProxyOverPixels > 2_073_600 ? "4K" : "HD") smoothly; larger clips get proxies when imported. Export always uses the originals.")
            }
            Section("Clips") {
                ForEach(media) { item in
                    HStack {
                        VStack(alignment: .leading) {
                            Text(item.name)
                            Text(item.media?.resolution ?? "").font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        if let m = item.media, m.hasProxy {
                            Label(m.proxyStale ? "Out of date" : (m.proxyOnline ? "Proxy" : "Proxy offline"), systemImage: m.proxyStale || !m.proxyOnline ? "exclamationmark.triangle" : "checkmark.circle")
                                .foregroundStyle(m.proxyStale || !m.proxyOnline ? .orange : .green)
                                .font(.caption)
                            Button("Detach") { model.run("media.detachProxies", ["items": [item.id]]) }.font(.caption)
                        } else {
                            Button("Make Proxy") { model.createProxies([item.id], preset: preset) }.font(.caption)
                        }
                    }
                }
            }
            JobsSection()
        }
        .onAppear { if preset.isEmpty { preset = model.profile.proxyPreset } }
    }
}

/// Background work: proxies, exports, analysis.
struct JobsSection: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if !model.poll.jobs.isEmpty {
            Section("Jobs") {
                ForEach(model.poll.jobs) { j in
                    VStack(alignment: .leading) {
                        HStack {
                            Text(j.label)
                            Spacer()
                            if !j.finished {
                                Button { model.run("jobs.cancel", ["job": j.id]) } label: { Image(systemName: "xmark.circle") }
                                    .buttonStyle(.plain)
                                    .accessibilityLabel("Cancel \(j.label)")
                            }
                        }
                        ProgressView(value: j.progress)
                        Text(j.error ?? j.status).font(.caption).foregroundStyle(j.error == nil ? Color.secondary : Color.red)
                    }
                }
            }
        }
    }
}
