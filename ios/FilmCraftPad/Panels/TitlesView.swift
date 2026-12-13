import SwiftUI
import UniformTypeIdentifiers

/// Titles and captions: add a title at the playhead, edit the selected title's text and look,
/// apply a graphic template, and write, import or export caption tracks.
struct TitlesView: View {
    @Environment(AppModel.self) private var model
    @State private var templates: [JSON] = []
    @State private var layers: JSON = .null
    @State private var titleText = ""
    @State private var importing = false
    @State private var exporting = false
    @State private var exportFormat = "srt"
    @State private var newCaption = ""

    private var selectedTitle: Int? {
        guard let c = model.focusClip, let found = model.timeline?.clip(c), found.1.kind == "graphic" else { return nil }
        return c
    }

    var body: some View {
        List {
            Section("Title") {
                Button { addTitle() } label: { Label("New Title at Playhead", systemImage: "textformat") }
                if let clip = selectedTitle, let layer = layers["layers"].array.first(where: { $0["kind"].string == "text" }) {
                    TextField("Text", text: $titleText, axis: .vertical)
                        .lineLimit(1...4)
                        .onSubmit { model.run("graphics.setText", ["clip": clip, "layer": layer["layer"].int ?? 0, "text": titleText]) }
                    Button("Apply Text") { model.run("graphics.setText", ["clip": clip, "layer": layer["layer"].int ?? 0, "text": titleText]) }
                    TitleStyle(clip: clip, layer: layer["layer"].int ?? 0)
                }
            }
            if !templates.isEmpty {
                Section("Templates") {
                    ForEach(templates, id: \.self) { t in
                        Button {
                            model.run("graphics.template.apply", ["template": t["id"].string ?? ""])
                        } label: {
                            VStack(alignment: .leading) {
                                Text(t["name"].string ?? "")
                                Text(t["category"].string ?? "").font(.caption).foregroundStyle(.secondary)
                            }
                        }
                    }
                }
            }
            captionsSection
        }
        .onAppear(perform: load)
        .onChange(of: model.poll.revision) { _, _ in loadLayers() }
        .onChange(of: model.focusClip) { _, _ in loadLayers() }
        .fileImporter(isPresented: $importing, allowedContentTypes: [UTType(filenameExtension: "srt") ?? .plainText, UTType(filenameExtension: "vtt") ?? .plainText, .plainText, .xml]) { r in
            guard case .success(let url) = r, let local = MediaCopier.copy(url, into: model.mediaFolder) else { return }
            model.run("captions.import", ["path": local.path])
        }
    }

    @ViewBuilder
    private var captionsSection: some View {
        let tracks = model.timeline?.captions ?? []
        Section("Captions") {
            if tracks.isEmpty {
                Button { model.run("captions.newTrack", ["format": "Subtitle"]) } label: { Label("New Caption Track", systemImage: "plus") }
            }
            HStack {
                TextField("Caption at playhead", text: $newCaption)
                Button("Add") {
                    guard !newCaption.isEmpty else { return }
                    model.run("captions.add", ["text": newCaption, "durationSeconds": 3])
                    newCaption = ""
                }
            }
            ForEach(tracks) { track in
                DisclosureGroup("\(track.name) (\(track.captions.count))") {
                    ForEach(track.captions) { c in
                        CaptionRow(caption: c, fps: model.timeline?.fps ?? 24)
                    }
                }
            }
            Button { importing = true } label: { Label("Import Captions…", systemImage: "square.and.arrow.down") }
            Menu {
                ForEach(["srt", "vtt", "ttml", "scc"], id: \.self) { f in
                    Button(f.uppercased()) { exportCaptions(f) }
                }
            } label: {
                Label("Export Captions", systemImage: "square.and.arrow.up")
            }
            .disabled(tracks.isEmpty)
        }
    }

    private func load() {
        templates = ((try? model.engine.execute("graphics.template.list"))?.array ?? [])
        loadLayers()
    }

    private func loadLayers() {
        guard let clip = selectedTitle, let j = try? model.engine.execute("graphics.list", ["clip": clip]) else {
            layers = .null
            return
        }
        layers = j
        titleText = j["layers"].array.first { $0["kind"].string == "text" }?["text"].string ?? ""
    }

    private func addTitle() {
        model.run("graphics.newText", ["text": "Title", "size": 120, "seconds": 5])
    }

    private func exportCaptions(_ format: String) {
        let name = (model.timeline?.name ?? "Captions").replacingOccurrences(of: "/", with: "-")
        let path = model.exportsFolder.appendingPathComponent("\(name).\(format)").path
        if model.run("captions.export", ["path": path, "format": format]) != nil {
            model.show("Captions saved to Exports.")
        }
    }
}

struct CaptionRow: View {
    @Environment(AppModel.self) private var model
    let caption: Caption
    let fps: Double
    @State private var text = ""

    var body: some View {
        VStack(alignment: .leading) {
            Button(Ticks.timecode(caption.start, fps: fps)) { model.setPlayhead(caption.start) }
                .font(.caption.monospacedDigit())
            TextField("Caption", text: $text, axis: .vertical)
                .onSubmit { model.run("captions.setText", ["caption": caption.id, "text": text]) }
        }
        .onAppear { text = caption.text }
        .onChange(of: caption.text) { _, t in text = t }
    }
}

/// Font, size, fill and the stroke, shadow and background switches of a text layer.
struct TitleStyle: View {
    @Environment(AppModel.self) private var model
    let clip: Int
    let layer: Int
    @State private var size = 120.0
    @State private var color = Color.white
    @State private var font = "Inter"
    @State private var fonts: [String] = []

    var body: some View {
        Picker("Font", selection: $font) {
            ForEach(fonts, id: \.self) { Text($0).tag($0) }
        }
        .onChange(of: font) { _, f in set(["font": f]) }
        HStack {
            Text("Size")
            Slider(value: $size, in: 12...400) { e in if !e { set(["size": size]) } }
            Text("\(Int(size))").monospacedDigit()
        }
        ColorPicker("Fill", selection: $color)
            .onChange(of: color) { _, c in set(["fill_color": c.hexString]) }
        HStack {
            Button("Stroke") { set(["stroke": true, "stroke_width": 6]) }
            Button("Shadow") { set(["shadow": true]) }
            Button("Background") { set(["background": true]) }
        }
        .buttonStyle(.glass)
        .task {
            let list = (try? model.engine.execute("fonts.list", ["system": true]))
            let names = (list?["fonts"].array ?? list?.array ?? []).compactMap { $0["family"].string ?? $0.string }
            fonts = Array(Set(names)).sorted()
            if !fonts.contains(font) { fonts.insert(font, at: 0) }
        }
    }

    private func set(_ props: [String: Any]) {
        model.run("graphics.set", ["clip": clip, "layer": layer, "props": props])
    }
}

extension Color {
    /// `#rrggbbaa` for engine colour parameters.
    var hexString: String {
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
        UIColor(self).getRed(&r, green: &g, blue: &b, alpha: &a)
        let c = { (x: CGFloat) in Int((min(max(x, 0), 1) * 255).rounded()) }
        return String(format: "#%02x%02x%02x%02x", c(r), c(g), c(b), c(a))
    }
}
