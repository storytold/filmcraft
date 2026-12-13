import Foundation
import Observation
import SwiftUI
import UIKit

enum Workspace: String, CaseIterable, Identifiable {
    case edit, effects, color, audio, captions, multicam
    var id: String { rawValue }
    var title: String {
        switch self {
        case .edit: return "Edit"
        case .effects: return "Effects"
        case .color: return "Color"
        case .audio: return "Audio"
        case .captions: return "Titles"
        case .multicam: return "Multicam"
        }
    }
    var symbol: String {
        switch self {
        case .edit: return "film.stack"
        case .effects: return "sparkles"
        case .color: return "circle.lefthalf.filled"
        case .audio: return "slider.vertical.3"
        case .captions: return "captions.bubble"
        case .multicam: return "square.grid.2x2"
        }
    }
}

enum Tool: String, CaseIterable, Identifiable {
    case selection, ripple, roll, rateStretch, razor, slip, slide
    var id: String { rawValue }
    var title: String {
        switch self {
        case .selection: return "Selection"
        case .ripple: return "Ripple Edit"
        case .roll: return "Rolling Edit"
        case .rateStretch: return "Rate Stretch"
        case .razor: return "Razor"
        case .slip: return "Slip"
        case .slide: return "Slide"
        }
    }
    var symbol: String {
        switch self {
        case .selection: return "cursorarrow"
        case .ripple: return "arrow.right.to.line"
        case .roll: return "arrow.left.and.right"
        case .rateStretch: return "arrow.left.and.right.square"
        case .razor: return "scissors"
        case .slip: return "arrow.left.arrow.right"
        case .slide: return "rectangle.and.arrow.up.right.and.arrow.down.left"
        }
    }
    var key: KeyEquivalent {
        switch self {
        case .selection: return "v"
        case .ripple: return "b"
        case .roll: return "n"
        case .rateStretch: return "r"
        case .razor: return "c"
        case .slip: return "y"
        case .slide: return "u"
        }
    }
}

struct Banner: Identifiable, Equatable {
    let id = UUID()
    let text: String
    let isError: Bool
}

/// The app's state and every action the views take. Edits are engine commands; this object keeps
/// the views' copies of the project, the timeline and Effect Controls up to date as the engine's
/// revision moves.
@Observable
@MainActor
final class AppModel {
    let engine: Engine
    private(set) var audio: AudioOutput?
    let documents: URL
    var info: JSON = .null
    var profile = DeviceProfile()
    var poll = PollState()
    var project = ProjectState()
    var timeline: TimelineState?
    var effects: ClipEffects?
    var effectCatalog: [JSON] = []
    var showHome = true
    var workspace: Workspace = .edit
    var tool: Tool = .selection
    var showInspector = true
    var showSourceMonitor = true
    var banner: Banner?
    var busy: String?
    var exportSheet = false
    var settingsSheet = false
    var newSequenceSheet = false
    var multicamSheet = false
    var titleSheet = false
    /// Nil = the device profile's automatic playback resolution.
    var playbackResolution: Double?
    var pausedResolution: Double = 1
    var shuttleSpeed: Double = 0
    var multicamRecording = false
    /// Bin items the Create Multi-Camera sheet starts with.
    var multicamSelection: [Int] = []

    private var pollTask: Task<Void, Never>?
    private var observers: [NSObjectProtocol] = []
    private var memorySource: DispatchSourceMemoryPressure?

    var projectsFolder: URL { documents.appendingPathComponent("Projects", isDirectory: true) }
    var mediaFolder: URL { documents.appendingPathComponent("Media", isDirectory: true) }
    var proxiesFolder: URL { documents.appendingPathComponent("Proxies", isDirectory: true) }
    var exportsFolder: URL { documents.appendingPathComponent("Exports", isDirectory: true) }

    init() throws {
        let fm = FileManager.default
        documents = fm.urls(for: .documentDirectory, in: .userDomainMask)[0]
        let support = fm.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("FilmCraft", isDirectory: true)
        let caches = fm.urls(for: .cachesDirectory, in: .userDomainMask)[0].appendingPathComponent("FilmCraft", isDirectory: true)
        engine = try Engine(config: [
            "dataDir": support.path,
            "cacheDir": caches.path,
            "documentsDir": documents.path,
            "device": DeviceProbe.info(),
        ])
        audio = AudioOutput(handle: engine.audioHandle)
        info = (try? engine.call("info")) ?? .null
        profile = DeviceProfile(info)
        effectCatalog = (try? engine.execute("effects.list", ["detail": false]).array) ?? []
        watchDevice()
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                self?.tick()
                try? await Task.sleep(nanoseconds: 100_000_000)
            }
        }
    }

    // MARK: engine calls

    /// Run an engine command now; an error shows in the banner.
    @discardableResult
    func run(_ command: String, _ params: [String: Any] = [:]) -> JSON? {
        do {
            let r = try engine.execute(command, params)
            tick()
            return r
        } catch {
            show(error.localizedDescription, error: true)
            return nil
        }
    }

    /// Call a host method now; an error shows in the banner.
    @discardableResult
    func call(_ method: String, _ params: [String: Any] = [:]) -> JSON? {
        do {
            let r = try engine.call(method, params)
            tick()
            return r
        } catch {
            show(error.localizedDescription, error: true)
            return nil
        }
    }

    /// Work that may take a while (opening, importing, syncing): off the main thread, with a
    /// busy indicator.
    func background(_ label: String, _ work: @escaping @Sendable (Engine) throws -> JSON) async -> JSON? {
        busy = label
        defer { busy = nil }
        let engine = self.engine
        let result = await Task.detached(priority: .userInitiated) { () -> Result<JSON, Error> in
            Result { try work(engine) }
        }.value
        switch result {
        case .success(let v):
            refresh(force: true)
            return v
        case .failure(let e):
            show(e.localizedDescription, error: true)
            return nil
        }
    }

    func show(_ text: String, error: Bool = false) {
        banner = Banner(text: text, isError: error)
        let id = banner?.id
        Task { @MainActor in
            try? await Task.sleep(nanoseconds: 4_000_000_000)
            if self.banner?.id == id { self.banner = nil }
        }
    }

    // MARK: polling

    func tick() {
        guard let j = try? engine.call("poll"), j["busy"].bool != true else { return }
        let p = PollState(j)
        let changed = p.revision != poll.revision || p.epoch != poll.epoch
        let focusMoved = p.selection != poll.selection || (!p.playing && p.playhead != poll.playhead)
        poll = p
        if changed { refresh(force: true) } else if focusMoved { refreshEffects() }
        for e in j["events"].array {
            if let message = e["Toast"]["message"].string {
                show(message, error: e["Toast"]["error"].bool ?? false)
            }
        }
    }

    func refresh(force: Bool = false) {
        if let j = try? engine.call("project") { project = ProjectState(j) }
        if let j = try? engine.call("timeline"), !j.isNull { timeline = TimelineState(j) } else { timeline = nil }
        refreshEffects()
    }

    /// The clip Effect Controls and the Color panel show: the first selected clip, else the
    /// topmost video clip under the playhead.
    var focusClip: Int? {
        if let first = poll.selection.first { return first }
        guard let t = timeline else { return nil }
        for track in t.video.reversed() {
            if let c = track.clips.first(where: { $0.start <= poll.playhead && poll.playhead < $0.end && $0.kind != "adjustment" }) { return c.id }
        }
        return nil
    }

    func refreshEffects() {
        guard let clip = focusClip, let j = try? engine.call("clipEffects", ["clip": clip]), !j.isNull else {
            effects = nil
            return
        }
        effects = ClipEffects(j)
    }

    // MARK: device conditions

    private func watchDevice() {
        let nc = NotificationCenter.default
        let conditions: @Sendable (Notification) -> Void = { [weak self] _ in
            Task { @MainActor in
                self?.call("conditions", ["thermalState": DeviceProbe.thermalState(), "lowPower": ProcessInfo.processInfo.isLowPowerModeEnabled])
            }
        }
        observers.append(nc.addObserver(forName: ProcessInfo.thermalStateDidChangeNotification, object: nil, queue: .main, using: conditions))
        observers.append(nc.addObserver(forName: Notification.Name.NSProcessInfoPowerStateDidChange, object: nil, queue: .main, using: conditions))
        observers.append(nc.addObserver(forName: UIApplication.didReceiveMemoryWarningNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in self?.memoryWarning(level: 1) }
        })
        let source = DispatchSource.makeMemoryPressureSource(eventMask: [.warning, .critical, .normal], queue: .main)
        source.setEventHandler { [weak self] in
            let event = source.data
            Task { @MainActor in
                if event.contains(.critical) {
                    self?.memoryWarning(level: 2)
                } else if event.contains(.warning) {
                    self?.memoryWarning(level: 1)
                } else {
                    _ = try? self?.engine.call("memoryNormal")
                }
            }
        }
        source.resume()
        memorySource = source
    }

    private func memoryWarning(level: Int) {
        _ = try? engine.call("memoryWarning", ["level": level, "available": DeviceProbe.availableMemory()])
    }

    // MARK: projects

    var projectFiles: [URL] {
        let fm = FileManager.default
        let files = (try? fm.contentsOfDirectory(at: projectsFolder, includingPropertiesForKeys: [.contentModificationDateKey])) ?? []
        return files.filter { $0.pathExtension == "fcproj" && !$0.lastPathComponent.contains("schema v") }
            .sorted { (a, b) in
                let da = (try? a.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
                let db = (try? b.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
                return da > db
            }
    }

    func newProject(named name: String) {
        let clean = name.trimmingCharacters(in: .whitespacesAndNewlines).replacingOccurrences(of: "/", with: "-")
        let base = clean.isEmpty ? "Untitled" : clean
        var url = projectsFolder.appendingPathComponent("\(base).fcproj")
        var n = 2
        while FileManager.default.fileExists(atPath: url.path) {
            url = projectsFolder.appendingPathComponent("\(base) \(n).fcproj")
            n += 1
        }
        guard run("file.newProject", ["path": url.path, "force": true]) != nil else { return }
        showHome = false
        newSequenceSheet = true
    }

    func open(_ url: URL) {
        let path = url.path
        Task {
            if await background("Opening…", { try $0.execute("file.open", ["path": path, "force": true]) }) != nil {
                showHome = false
            }
        }
    }

    func openDemo() {
        if run("file.openDemoProject", ["force": true]) != nil {
            showHome = false
            refresh(force: true)
        }
    }

    func save() {
        if poll.path == nil {
            let name = project.name.isEmpty ? "Untitled" : project.name
            run("file.saveAs", ["path": projectsFolder.appendingPathComponent("\(name).fcproj").path])
        } else {
            run("file.save")
        }
    }

    /// Leave the editor for Home (saving first).
    func closeProject() {
        stop()
        if poll.dirty { save() }
        showHome = true
    }

    func newSequence(name: String, width: Int, height: Int, fps: Double) {
        run("file.newSequence", ["name": name, "width": width, "height": height, "fps": fps])
    }

    // MARK: media

    /// Copy files the person picked into the app's Media folder, import them, and make proxies
    /// for what this iPad should not edit at full resolution.
    func importFiles(_ urls: [URL], proxies: String = "auto") {
        let media = mediaFolder
        Task {
            let copied: [String] = await Task.detached(priority: .userInitiated) {
                urls.compactMap { MediaCopier.copy($0, into: media)?.path }
            }.value
            guard !copied.isEmpty else {
                show("Nothing could be imported.", error: true)
                return
            }
            if let r = await background("Importing \(copied.count) file\(copied.count == 1 ? "" : "s")…", { try $0.call("import", ["paths": copied, "proxies": proxies]) }) {
                let made = r["proxies"]["job"].int != nil || !r["proxies"].isNull
                show("Imported \(r["items"].array.count) item\(r["items"].array.count == 1 ? "" : "s")" + (made && r["proxies"]["error"].isNull ? "; making proxies" : ""))
            }
        }
    }

    /// Put a bin item on the timeline at the playhead (a new sequence from it when none is open).
    func addToTimeline(_ item: Int, insert: Bool = false) {
        if poll.activeSequence == nil {
            run("file.newSequenceFromClip", ["items": [item]])
            return
        }
        run("timeline.place", ["item": item, "time": poll.playhead, "insert": insert])
    }

    func openInSource(_ item: Int) {
        run("source.open", ["item": item])
        showSourceMonitor = true
    }

    func createProxies(_ items: [Int], preset: String? = nil) {
        run("media.createProxies", ["items": items, "preset": preset ?? profile.proxyPreset, "destination": proxiesFolder.path])
    }

    func toggleProxies() {
        run("media.toggleProxies", ["enabled": !poll.useProxies])
    }

    // MARK: playback

    func togglePlay(source: Bool = false) {
        if poll.playing || engine.playerTime != nil {
            stop()
        } else {
            call("play", ["target": source ? "source" : "program", "speed": 1])
            startMulticamRecordingIfNeeded()
        }
    }

    func play(speed: Double, source: Bool = false) {
        call("play", ["target": source ? "source" : "program", "speed": speed])
    }

    func stop() {
        shuttleSpeed = 0
        call("stop")
        if multicamRecording {
            run("multicam.recordStop")
            multicamRecording = false
        }
    }

    /// J / K / L shuttle: each press of L or J goes faster in its direction.
    func shuttle(_ key: Character) {
        switch key {
        case "k":
            stop()
        case "l":
            shuttleSpeed = shuttleSpeed <= 0 ? 1 : min(shuttleSpeed * 2, 8)
            play(speed: shuttleSpeed)
        case "j":
            shuttleSpeed = shuttleSpeed >= 0 ? -1 : max(shuttleSpeed * 2, -8)
            play(speed: shuttleSpeed)
        default:
            break
        }
    }

    func step(_ frames: Int) {
        run("playhead.step", ["frames": frames])
    }

    func setPlayhead(_ t: Int64) {
        _ = try? engine.execute("playhead.set", ["time": max(0, t)])
        poll.playhead = max(0, t)
    }

    func setResolution(playback: Double?, paused: Double? = nil) {
        playbackResolution = playback
        if let paused { pausedResolution = paused }
        call("resolution", ["playback": playback.map { $0 as Any } ?? NSNull(), "paused": pausedResolution])
    }

    // MARK: editing

    func undo() { run("edit.undo") }
    func redo() { run("edit.redo") }
    func razorAtPlayhead(allTracks: Bool) { run(allTracks ? "sequence.addEditAllTracks" : "sequence.addEdit") }
    func markIn(source: Bool = false) { run("markers.markIn", ["target": source ? "source" : "program"]) }
    func markOut(source: Bool = false) { run("markers.markOut", ["target": source ? "source" : "program"]) }
    func addMarker() { run("markers.add", ["target": "program"]) }
    func deleteSelection(ripple: Bool) { run(ripple ? "edit.rippleDelete" : "edit.clear") }

    func applyEffect(_ id: String) {
        guard !poll.selection.isEmpty || focusClip != nil else {
            show("Select a clip first.", error: true)
            return
        }
        let clips = poll.selection.isEmpty ? [focusClip!] : poll.selection
        if id == "warp_stabilizer" {
            call("stabilize", ["clips": clips])
        } else {
            run("effects.apply", ["clips": clips, "effect": id])
        }
    }

    func setParam(clip: Int, effect: Int, param: String, value: Any, begin: Bool = false, merge: Bool = false) {
        do {
            var p: [String: Any] = ["clip": clip, "effect": effect, "param": param, "value": value]
            if begin { p["begin"] = true }
            if merge { p["merge"] = true }
            try engine.execute("effects.setParam", p)
        } catch {
            show(error.localizedDescription, error: true)
        }
    }

    func addAdjustmentLayer() { call("adjustmentLayer") }

    // MARK: multicam

    func startMulticamRecordingIfNeeded() {
        guard workspace == .multicam, !multicamRecording else { return }
        if run("multicam.recordStart") != nil { multicamRecording = true }
    }

    /// Tap on a camera in the grid: cut to it while playing, switch the clip under the playhead
    /// while stopped.
    func selectCamera(_ camera: Int) {
        if poll.playing || engine.playerTime != nil {
            if !multicamRecording { startMulticamRecordingIfNeeded() }
            _ = try? engine.execute("multicam.cut", ["camera": camera])
        } else {
            run("multicam.switchAngle", ["camera": camera])
        }
    }

    // MARK: export

    /// Start an export of the active sequence at full resolution; returns the job id.
    func export(preset: String, name: String, range: String, hardware: Bool) async -> Int? {
        let clean = (name.isEmpty ? (project.name.isEmpty ? "Export" : project.name) : name).replacingOccurrences(of: "/", with: "-")
        let base = exportsFolder.appendingPathComponent(clean).path
        let params: [String: Any] = ["path": base, "preset": preset, "range": range, "hardwareEncoding": hardware ? "auto" : "off"]
        guard let r = await background("Starting export…", { try $0.execute("file.exportMedia", params) }) else { return nil }
        return r["job"].int
    }
}

/// Copies picked files into the app's Media folder (iCloud files download first).
enum MediaCopier {
    static func copy(_ url: URL, into folder: URL) -> URL? {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let fm = FileManager.default
        try? fm.createDirectory(at: folder, withIntermediateDirectories: true)
        if url.path.hasPrefix(folder.path) { return url }
        var dest = folder.appendingPathComponent(url.lastPathComponent)
        var n = 2
        while fm.fileExists(atPath: dest.path) {
            let stem = url.deletingPathExtension().lastPathComponent
            dest = folder.appendingPathComponent("\(stem) \(n)").appendingPathExtension(url.pathExtension)
            n += 1
        }
        var result: URL?
        var coordError: NSError?
        NSFileCoordinator().coordinate(readingItemAt: url, options: [.withoutChanges], error: &coordError) { readable in
            do {
                try fm.copyItem(at: readable, to: dest)
                result = dest
            } catch {
                NSLog("FilmCraft could not copy \(url.lastPathComponent): \(error.localizedDescription)")
            }
        }
        return result
    }
}
