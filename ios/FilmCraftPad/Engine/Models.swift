import Foundation
import SwiftUI

// Views of the engine's JSON. Each is built from a `JSON` value and never fails: what the engine
// leaves out reads as empty.

extension Color {
    /// `#rrggbb`.
    init(hex: String, fallback: Color = .gray) {
        var s = hex
        if s.hasPrefix("#") { s.removeFirst() }
        guard s.count == 6, let v = UInt32(s, radix: 16) else { self = fallback; return }
        self.init(red: Double((v >> 16) & 0xff) / 255, green: Double((v >> 8) & 0xff) / 255, blue: Double(v & 0xff) / 255)
    }
}

struct Job: Identifiable, Hashable {
    let id: Int
    let label: String
    let kind: String
    let progress: Double
    let status: String
    let finished: Bool
    let error: String?
    let eta: Double?

    init(_ j: JSON) {
        id = j["id"].int ?? 0
        label = j["label"].string ?? "Job"
        kind = j["kind"].string ?? "other"
        progress = j["progress"].double ?? 0
        status = j["status"].string ?? ""
        finished = j["finished"].bool ?? false
        error = j["result"]["error"].string
        eta = j["etaSeconds"].double
    }
}

/// What `poll` reports a few times a second.
struct PollState: Equatable {
    var revision = -1
    var epoch = -1
    var dirty = false
    var path: String?
    var name = ""
    var activeSequence: Int?
    var sourceItem: Int?
    var playhead: Int64 = 0
    var sourcePlayhead: Int64 = 0
    var selection: [Int] = []
    var projectSelection: [Int] = []
    var canUndo = false
    var canRedo = false
    var useProxies = false
    var jobs: [Job] = []
    var playingSequence: Int?
    var playingItem: Int?
    /// Projects auto-save can bring back after a crash.
    var recovery = 0

    init() {}

    init(_ j: JSON) {
        revision = j["revision"].int ?? 0
        epoch = j["epoch"].int ?? 0
        dirty = j["dirty"].bool ?? false
        path = j["path"].string
        name = j["name"].string ?? ""
        activeSequence = j["activeSequence"].int
        sourceItem = j["sourceItem"].int
        playhead = j["playhead"].int64 ?? 0
        sourcePlayhead = j["sourcePlayhead"].int64 ?? 0
        selection = j["selection"].array.compactMap(\.int)
        projectSelection = j["projectSelection"].array.compactMap(\.int)
        canUndo = j["canUndo"].bool ?? false
        canRedo = j["canRedo"].bool ?? false
        useProxies = j["useProxies"].bool ?? false
        jobs = j["jobs"].array.map(Job.init)
        playingSequence = j["playing"]["sequence"].int
        playingItem = j["playing"]["item"].int
        recovery = j["recovery"].int ?? 0
    }

    var playing: Bool { playingSequence != nil || playingItem != nil }
}

struct MediaInfo: Hashable {
    let width: Int?
    let height: Int?
    let fps: Double?
    let codec: String?
    let hasVideo: Bool
    let hasAudio: Bool
    let path: String?
    let status: String?
    let proxyPath: String?
    let proxyOnline: Bool
    let proxyStale: Bool

    init(_ j: JSON) {
        width = j["width"].int
        height = j["height"].int
        fps = j["fps"].double
        codec = j["codec"].string
        hasVideo = j["hasVideo"].bool ?? false
        hasAudio = j["hasAudio"].bool ?? false
        path = j["path"].string
        status = j["status"].string
        proxyPath = j["proxy"]["path"].string
        proxyOnline = j["proxy"]["online"].bool ?? false
        proxyStale = j["proxy"]["stale"].bool ?? false
    }

    var hasProxy: Bool { proxyPath != nil }
    var resolution: String {
        guard let w = width, let h = height else { return "" }
        return "\(w)×\(h)"
    }
}

struct ProjectItem: Identifiable, Hashable {
    let id: Int
    let name: String
    let kind: String
    let type: String
    let duration: Int64
    let labelColor: String
    let media: MediaInfo?
    let sequenceWidth: Int?
    let sequenceHeight: Int?
    let sequenceFps: Double?

    init(_ j: JSON) {
        id = j["id"].int ?? 0
        name = j["name"].string ?? "Untitled"
        kind = j["kind"].string ?? "media"
        type = j["type"].string ?? ""
        duration = j["duration"].int64 ?? 0
        labelColor = j["labelColor"].string ?? "#888888"
        media = j["media"].isNull ? nil : MediaInfo(j["media"])
        sequenceWidth = j["sequence"]["width"].int
        sequenceHeight = j["sequence"]["height"].int
        sequenceFps = j["sequence"]["fps"].double
    }

    var isSequence: Bool { kind == "sequence" || kind == "multicam" }
    var symbol: String {
        switch kind {
        case "video": return "film"
        case "audio": return "waveform"
        case "still": return "photo"
        case "imageSequence": return "photo.stack"
        case "sequence": return "rectangle.stack"
        case "multicam": return "square.grid.2x2"
        case "adjustment": return "slider.horizontal.3"
        case "subclip": return "film.stack"
        case "synthetic": return "sparkles.tv"
        default: return "doc"
        }
    }
}

/// A bin and what is in it.
struct BinNode: Identifiable, Hashable {
    let id: Int
    let name: String
    let items: [Int]
    let bins: [BinNode]

    init(_ j: JSON) {
        id = j["id"].int ?? 0
        name = j["name"].string ?? "Bin"
        var items: [Int] = []
        var bins: [BinNode] = []
        for c in j["children"].array {
            if let i = c["item"].int {
                items.append(i)
            } else if c["id"].int != nil {
                bins.append(BinNode(c))
            }
        }
        self.items = items
        self.bins = bins
    }

    init() {
        id = 0
        name = "Project"
        items = []
        bins = []
    }

    func find(_ id: Int) -> BinNode? {
        if self.id == id { return self }
        for b in bins { if let f = b.find(id) { return f } }
        return nil
    }
}

struct ProjectState {
    var name = ""
    var root = BinNode()
    var items: [Int: ProjectItem] = [:]
    var activeSequence: Int?

    init() {}

    init(_ j: JSON) {
        name = j["name"].string ?? ""
        root = BinNode(j["root"])
        for (_, v) in j["items"].object {
            let it = ProjectItem(v)
            items[it.id] = it
        }
        activeSequence = j["activeSequence"].int
    }

    var sequences: [ProjectItem] { items.values.filter(\.isSequence).sorted { $0.name < $1.name } }
}

struct TimelineClip: Identifiable, Hashable {
    let id: Int
    let item: Int
    let name: String
    let start: Int64
    let duration: Int64
    let sourceIn: Int64
    let speed: Double
    let enabled: Bool
    let link: Int?
    let kind: String
    let labelColor: String
    let keyframed: Bool
    let multicamAngle: Int?
    let audioStream: Int
    let effectCount: Int

    init(_ j: JSON) {
        id = j["clip"].int ?? 0
        item = j["item"].int ?? 0
        name = j["name"].string ?? j["itemName"].string ?? ""
        start = j["start"].int64 ?? 0
        duration = j["duration"].int64 ?? 0
        sourceIn = j["sourceIn"].int64 ?? 0
        speed = j["speed"].double ?? 1
        enabled = j["enabled"].bool ?? true
        link = j["link"].int
        kind = j["kind"].string ?? "video"
        labelColor = j["labelColor"].string ?? "#6a5acd"
        keyframed = j["keyframed"].bool ?? false
        multicamAngle = j["multicamAngle"].int
        audioStream = j["audioStream"].int ?? 0
        effectCount = j["effects"].array.count
    }

    var end: Int64 { start + duration }
}

struct TimelineTransition: Identifiable, Hashable {
    let id: Int
    let effect: String
    let start: Int64
    let duration: Int64
    init(_ j: JSON) {
        id = j["id"].int ?? 0
        effect = j["effect"].string ?? ""
        start = j["start"].int64 ?? 0
        duration = j["duration"].int64 ?? 0
    }
}

enum TrackKind: String { case video, audio, caption }

struct TimelineTrack: Identifiable, Hashable {
    let id: Int
    let kind: TrackKind
    let index: Int
    let name: String
    let locked: Bool
    let enabled: Bool
    let muted: Bool
    let solo: Bool
    let targeted: Bool
    let clips: [TimelineClip]
    let transitions: [TimelineTransition]

    init(_ j: JSON, kind: TrackKind, index: Int) {
        id = j["id"].int ?? 0
        self.kind = kind
        self.index = index
        name = j["name"].string ?? ""
        locked = j["locked"].bool ?? false
        enabled = j["enabled"].bool ?? true
        muted = j["muted"].bool ?? false
        solo = j["solo"].bool ?? false
        targeted = j["targeted"].bool ?? false
        clips = j["items"].array.map(TimelineClip.init)
        transitions = j["transitions"].array.map(TimelineTransition.init)
    }

    var label: String {
        switch kind {
        case .video: return "V\(index + 1)"
        case .audio: return "A\(index + 1)"
        case .caption: return "C\(index + 1)"
        }
    }
}

struct Caption: Identifiable, Hashable {
    let id: Int
    let start: Int64
    let duration: Int64
    let text: String
    init(_ j: JSON) {
        id = j["id"].int ?? 0
        start = j["start"].int64 ?? 0
        duration = j["duration"].int64 ?? 0
        text = j["text"].string ?? ""
    }
}

struct CaptionTrack: Identifiable, Hashable {
    let id: Int
    let name: String
    let enabled: Bool
    let locked: Bool
    let captions: [Caption]
    init(_ j: JSON) {
        id = j["id"].int ?? 0
        name = j["name"].string ?? "Subtitle"
        enabled = j["enabled"].bool ?? true
        locked = j["locked"].bool ?? false
        captions = j["captions"].array.map(Caption.init)
    }
}

struct Marker: Identifiable, Hashable {
    let id: Int
    let start: Int64
    let duration: Int64
    let name: String
    let color: String
    init(_ j: JSON) {
        id = j["id"].int ?? 0
        start = j["start"].int64 ?? 0
        duration = j["duration"].int64 ?? 0
        name = j["name"].string ?? ""
        color = j["colorHex"].string ?? "#2ca02c"
    }
}

struct TimelineState {
    var id = 0
    var name = ""
    var width = 1920
    var height = 1080
    var fps = 24.0
    var frameTicks: Int64 = Ticks.perSecond / 24
    var duration: Int64 = 0
    var markIn: Int64?
    var markOut: Int64?
    var video: [TimelineTrack] = []
    var audio: [TimelineTrack] = []
    var captions: [CaptionTrack] = []
    var markers: [Marker] = []
    var selection: Set<Int> = []
    var snapping = true
    var linkedSelection = true
    var revision = 0

    init() {}

    init(_ j: JSON) {
        id = j["id"].int ?? 0
        name = j["name"].string ?? ""
        width = j["settings"]["width"].int ?? 1920
        height = j["settings"]["height"].int ?? 1080
        fps = j["fps"].double ?? 24
        frameTicks = j["frameTicks"].int64 ?? Ticks.perSecond / 24
        duration = j["duration"].int64 ?? 0
        markIn = j["in"].int64
        markOut = j["out"].int64
        video = j["video"].array.enumerated().map { TimelineTrack($1, kind: .video, index: $0) }
        audio = j["audio"].array.enumerated().map { TimelineTrack($1, kind: .audio, index: $0) }
        captions = j["captionTracks"].array.map(CaptionTrack.init)
        markers = j["markers"].array.map(Marker.init)
        selection = Set(j["selection"].array.compactMap(\.int))
        snapping = j["snapping"].bool ?? true
        linkedSelection = j["linkedSelection"].bool ?? true
        revision = j["revision"].int ?? 0
    }

    func clip(_ id: Int) -> (TimelineTrack, TimelineClip)? {
        for t in video + audio { if let c = t.clips.first(where: { $0.id == id }) { return (t, c) } }
        return nil
    }

    /// Snap points: clip edges, markers, the marks and the playhead.
    func snapPoints(playhead: Int64, excluding: Set<Int>) -> [Int64] {
        var p: [Int64] = [0, playhead, duration]
        for t in video + audio { for c in t.clips where !excluding.contains(c.id) { p.append(c.start); p.append(c.end) } }
        p.append(contentsOf: markers.map(\.start))
        if let i = markIn { p.append(i) }
        if let o = markOut { p.append(o) }
        return p
    }
}

/// One parameter of an effect, as Effect Controls shows it.
struct EffectParam: Identifiable, Hashable {
    let id: String
    let label: String
    let group: String?
    let type: String
    let min: Double
    let max: Double
    let softMin: Double
    let softMax: Double
    let unit: String
    let decimals: Int
    let options: [String]
    let animatable: Bool
    let animated: Bool
    let keyframes: [Int64]
    let value: JSON
    let defaultValue: JSON

    init(_ j: JSON) {
        id = j["id"].string ?? ""
        label = j["label"].string ?? id
        group = j["group"].string
        type = j["kind"]["type"].string ?? "float"
        min = j["kind"]["min"].double ?? 0
        max = j["kind"]["max"].double ?? 100
        softMin = j["kind"]["softMin"].double ?? min
        softMax = j["kind"]["softMax"].double ?? max
        unit = j["kind"]["unit"].string ?? ""
        decimals = j["kind"]["decimals"].int ?? 1
        options = j["kind"]["options"].array.compactMap(\.string)
        animatable = j["animatable"].bool ?? false
        animated = j["animated"].bool ?? false
        keyframes = j["keyframes"].array.compactMap(\.int64)
        value = j["value"]
        defaultValue = j["default"]
    }
}

struct EffectInstance: Identifiable, Hashable {
    let index: Int
    let effect: String
    let name: String
    let kind: String
    let intrinsic: Bool
    let enabled: Bool
    let params: [EffectParam]
    var id: Int { index }

    init(_ j: JSON) {
        index = j["index"].int ?? 0
        effect = j["effect"].string ?? ""
        name = j["name"].string ?? effect
        kind = j["kind"].string ?? "video"
        intrinsic = j["intrinsic"].bool ?? false
        enabled = j["enabled"].bool ?? true
        params = j["params"].array.map(EffectParam.init)
    }

    func param(_ id: String) -> EffectParam? { params.first { $0.id == id } }
}

struct ClipEffects {
    var clip = 0
    var name = ""
    var start: Int64 = 0
    var duration: Int64 = 0
    var clipTime: Int64 = 0
    var effects: [EffectInstance] = []

    init() {}

    init(_ j: JSON) {
        clip = j["clip"].int ?? 0
        name = j["name"].string ?? ""
        start = j["start"].int64 ?? 0
        duration = j["duration"].int64 ?? 0
        clipTime = j["clipTime"].int64 ?? 0
        effects = j["effects"].array.map(EffectInstance.init)
    }

    func effect(_ id: String) -> EffectInstance? { effects.first { $0.effect == id } }
}

/// The performance profile the engine chose for this iPad.
struct DeviceProfile {
    var tier = "standard"
    var tierLabel = ""
    var chip = ""
    var hardwareTier = "standard"
    var frameCacheMB = 0
    var decoderCacheMB = 0
    var frameWorkers = 0
    var prefetchFrames = 0
    var proxyPreset = "h264_half"
    var autoProxyOverPixels = 0
    var thumbnailWidth = 240
    var multicamCells = 4
    var gpu = true
    var hardwareDecoding = ""
    var physicalMemory: UInt64 = 0
    var model = ""

    init() {}

    init(_ info: JSON) {
        let p = info["profile"]
        tier = p["tier"].string ?? "standard"
        tierLabel = p["tierLabel"].string ?? ""
        chip = p["chip"].string ?? ""
        hardwareTier = p["hardwareTier"].string ?? tier
        frameCacheMB = p["frameCacheMb"].int ?? 0
        decoderCacheMB = p["decoderCacheMb"].int ?? 0
        frameWorkers = p["frameWorkers"].int ?? 0
        prefetchFrames = p["prefetchFrames"].int ?? 0
        proxyPreset = p["proxyPreset"].string ?? "h264_half"
        autoProxyOverPixels = p["autoProxyOverPixels"].int ?? 0
        thumbnailWidth = p["thumbnailWidth"].int ?? 240
        multicamCells = p["multicamCells"].int ?? 4
        gpu = info["gpu"].bool ?? true
        hardwareDecoding = info["hardwareDecoding"].string ?? ""
        physicalMemory = UInt64(info["device"]["physicalMemory"].double ?? 0)
        model = info["device"]["model"].string ?? ""
    }
}
