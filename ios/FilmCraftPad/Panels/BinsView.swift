import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

/// A clip's poster frame from the engine, fetched until it has been rendered.
struct ThumbnailView: View {
    @Environment(AppModel.self) private var model
    let item: ProjectItem
    var width: CGFloat = 240
    @State private var image: CGImage?

    var body: some View {
        ZStack {
            Rectangle().fill(Color(hex: item.labelColor).opacity(0.25))
            if let image {
                Image(decorative: image, scale: 1).resizable().scaledToFill()
            } else {
                Image(systemName: item.symbol).font(.title2).foregroundStyle(.secondary)
            }
        }
        .task(id: "\(item.id)-\(model.poll.epoch)") {
            guard item.media?.hasVideo == true || item.isSequence || item.kind == "still" else { return }
            for _ in 0..<60 {
                if let f = model.engine.frame(["view": "thumbnail", "item": item.id, "width": Double(width)]), let i = f.image {
                    image = i
                    return
                }
                try? await Task.sleep(nanoseconds: 250_000_000)
            }
        }
    }
}

/// The Project panel: bins of clips with poster frames, proxy and offline badges, and imports
/// from Files and Photos.
struct BinsView: View {
    @Environment(AppModel.self) private var model
    @State private var binPath: [Int] = []
    @State private var importMode: ImportMode?
    // separate from importMode: SwiftUI clears the presentation before it calls the completion
    @State private var importerShown = false
    @State private var photosShown = false
    @State private var photoItems: [PhotosPickerItem] = []
    @State private var selecting = false
    @State private var selected: Set<Int> = []
    @State private var search = ""
    @State private var newBinName = ""
    @State private var askBinName = false

    private var currentBin: BinNode {
        var b = model.project.root
        for id in binPath { if let next = b.bins.first(where: { $0.id == id }) { b = next } }
        return b
    }

    private var shownItems: [ProjectItem] {
        let ids = search.isEmpty ? currentBin.items : Array(model.project.items.keys)
        return ids.compactMap { model.project.items[$0] }
            .filter { search.isEmpty || $0.name.localizedCaseInsensitiveContains(search) }
            .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }

    var body: some View {
        ScrollView {
            if !binPath.isEmpty {
                Button {
                    binPath.removeLast()
                } label: {
                    Label("Back", systemImage: "chevron.left").frame(maxWidth: .infinity, alignment: .leading)
                }
                .padding(.horizontal)
            }
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 132), spacing: 12)], spacing: 12) {
                if search.isEmpty {
                    ForEach(currentBin.bins) { bin in
                        Button {
                            binPath.append(bin.id)
                        } label: {
                            VStack(spacing: 6) {
                                Image(systemName: "folder.fill").font(.system(size: 40)).foregroundStyle(.tint)
                                Text(bin.name).font(.caption).lineLimit(1)
                            }
                            .frame(maxWidth: .infinity, minHeight: 110)
                        }
                        .buttonStyle(.plain)
                        .glassEffect(.regular.interactive(), in: RoundedRectangle(cornerRadius: 14))
                    }
                }
                ForEach(shownItems) { item in
                    card(item)
                }
            }
            .padding(12)
        }
        .searchable(text: $search, placement: .sidebar, prompt: "Search media")
        .navigationTitle(binPath.isEmpty ? (model.project.name.isEmpty ? "Project" : model.project.name) : currentBin.name)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                Menu {
                    Button { present(.media) } label: { Label("From Files…", systemImage: "folder") }
                    Button { photosShown = true } label: { Label("From Photos…", systemImage: "photo.on.rectangle") }
                    // imported projects point at the Mac's paths; match offline clips by file name in Media
                    Button {
                        let folder = model.mediaFolder.path
                        Task {
                            if let r = await model.background("Relinking…", { try $0.execute("media.autoRelink", ["folder": folder]) }) {
                                model.show("Relinked \(r["relinked"].array.count); \(r["remaining"].array.count) still offline")
                            }
                        }
                    } label: { Label("Relink Offline Media", systemImage: "link") }
                } label: {
                    Label("Import", systemImage: "square.and.arrow.down")
                }
                Menu {
                    Button { model.newSequenceSheet = true } label: { Label("Sequence…", systemImage: "rectangle.stack.badge.plus") }
                    Button { askBinName = true } label: { Label("Bin", systemImage: "folder.badge.plus") }
                    Button { model.run("file.newAdjustmentLayer", ["seconds": 5]) } label: { Label("Adjustment Layer", systemImage: "slider.horizontal.3") }
                    Button { model.run("file.newColorMatte") } label: { Label("Color Matte", systemImage: "square.fill") }
                    Button { model.run("file.newBarsAndTone", ["seconds": 10]) } label: { Label("Bars and Tone", systemImage: "chart.bar") }
                    Button { model.run("file.newCountingLeader") } label: { Label("Counting Leader", systemImage: "timer") }
                } label: {
                    Label("New", systemImage: "plus")
                }
                Button(selecting ? "Done" : "Select") {
                    selecting.toggle()
                    if !selecting { selected.removeAll() }
                }
            }
            if selecting && !selected.isEmpty {
                ToolbarItemGroup(placement: .bottomBar) {
                    Button { model.multicamSelection = Array(selected); model.multicamSheet = true } label: { Label("Multicam", systemImage: "square.grid.2x2") }
                    Button { model.run("clip.automateToSequence", ["items": Array(selected), "placement": "unnumberedMarkers", "method": "overwrite", "ignoreAudio": true]) } label: {
                        Label("Cut to Markers", systemImage: "bookmark")
                    }
                    Button { model.createProxies(Array(selected)) } label: { Label("Proxies", systemImage: "p.square") }
                    Button(role: .destructive) { model.run("project.delete", ["items": Array(selected)]); selected.removeAll() } label: { Label("Delete", systemImage: "trash") }
                }
            }
        }
        .fileImporter(isPresented: $importerShown,
                      allowedContentTypes: importMode?.types ?? [.movie],
                      allowsMultipleSelection: importMode == .media) { result in
            guard case .success(let urls) = result else { return }
            switch importMode {
            case .media:
                model.importFiles(urls)
            case .proxy(let item):
                guard let url = urls.first, let copied = MediaCopier.copy(url, into: model.proxiesFolder) else { return }
                model.run("media.attachProxies", ["item": item, "path": copied.path])
            case .fullRes(let item):
                guard let url = urls.first, let copied = MediaCopier.copy(url, into: model.mediaFolder) else { return }
                model.run("media.reconnectFullRes", ["item": item, "path": copied.path])
            case nil:
                break
            }
        }
        .photosPicker(isPresented: $photosShown, selection: $photoItems, matching: .any(of: [.videos, .images]))
        .onChange(of: photoItems) { _, items in
            guard !items.isEmpty else { return }
            let picked = items
            photoItems = []
            Task { await importPhotos(picked) }
        }
        .alert("New Bin", isPresented: $askBinName) {
            TextField("Name", text: $newBinName)
            Button("Create") {
                var params: [String: Any] = ["name": newBinName.isEmpty ? "Bin" : newBinName]
                if let parent = binPath.last { params["parent"] = parent }
                model.run("file.newBin", params)
                newBinName = ""
            }
            Button("Cancel", role: .cancel) {}
        }
    }

    private func card(_ item: ProjectItem) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            ThumbnailView(item: item, width: CGFloat(model.profile.thumbnailWidth))
                .aspectRatio(16 / 9, contentMode: .fit)
                .clipShape(RoundedRectangle(cornerRadius: 10))
                .overlay(alignment: .topTrailing) { badges(item).padding(4) }
                .overlay(alignment: .bottomTrailing) {
                    Text(Ticks.short(item.duration)).font(.caption2.monospacedDigit()).padding(.horizontal, 5).padding(.vertical, 2)
                        .background(.black.opacity(0.6), in: Capsule()).foregroundStyle(.white).padding(4)
                }
                .overlay {
                    if selecting {
                        RoundedRectangle(cornerRadius: 10).stroke(selected.contains(item.id) ? Color.accentColor : .clear, lineWidth: 3)
                    }
                }
            HStack(spacing: 4) {
                Circle().fill(Color(hex: item.labelColor)).frame(width: 7, height: 7)
                Text(item.name).font(.caption).lineLimit(1)
            }
            if let m = item.media, !m.resolution.isEmpty {
                Text(m.resolution + (m.fps.map { String(format: " · %.3g fps", $0) } ?? "")).font(.caption2).foregroundStyle(.secondary)
            }
        }
        .contentShape(Rectangle())
        .onTapGesture(count: 2) {
            if item.isSequence { model.run("sequence.open", ["item": item.id]) } else { model.openInSource(item.id) }
        }
        .onTapGesture {
            if selecting {
                if selected.contains(item.id) { selected.remove(item.id) } else { selected.insert(item.id) }
            } else {
                model.run("project.select", ["items": [item.id]])
            }
        }
        .draggable("filmcraft-item:\(item.id)")
        .contextMenu { menu(item) }
    }

    @ViewBuilder
    private func badges(_ item: ProjectItem) -> some View {
        HStack(spacing: 3) {
            if let m = item.media {
                if m.status == "missing" || m.status == "offline" {
                    Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.red)
                }
                if m.hasProxy {
                    Text(m.proxyStale ? "P!" : "P")
                        .font(.caption2.weight(.heavy))
                        .padding(.horizontal, 4)
                        .background(m.proxyStale ? Color.orange : (m.proxyOnline ? Color.green : Color.red), in: RoundedRectangle(cornerRadius: 3))
                        .foregroundStyle(.black)
                }
            }
        }
    }

    @ViewBuilder
    private func menu(_ item: ProjectItem) -> some View {
        if item.isSequence {
            Button { model.run("sequence.open", ["item": item.id]) } label: { Label("Open in Timeline", systemImage: "film.stack") }
        }
        Button { model.openInSource(item.id) } label: { Label("Open in Source Monitor", systemImage: "play.rectangle") }
        Button { model.addToTimeline(item.id) } label: { Label("Overwrite at Playhead", systemImage: "arrow.down.square") }
        Button { model.addToTimeline(item.id, insert: true) } label: { Label("Insert at Playhead", systemImage: "arrow.down.to.line") }
        Button { model.run("file.newSequenceFromClip", ["items": [item.id]]) } label: { Label("New Sequence from Clip", systemImage: "rectangle.stack.badge.plus") }
        if let m = item.media, m.hasVideo {
            Divider()
            Menu {
                ForEach(proxyPresets, id: \.0) { preset in
                    Button(preset.1) { model.createProxies([item.id], preset: preset.0) }
                }
            } label: { Label("Create Proxy", systemImage: "p.square") }
            Button { present(.proxy(item.id)) } label: { Label("Attach Proxy…", systemImage: "link") }
            if m.hasProxy {
                Button { model.run("media.detachProxies", ["items": [item.id]]) } label: { Label("Detach Proxy", systemImage: "link.badge.plus") }
                Button { present(.fullRes(item.id)) } label: { Label("Reconnect Full Resolution…", systemImage: "arrow.triangle.2.circlepath") }
            }
        }
        Divider()
        Button(role: .destructive) { model.run("project.delete", ["items": [item.id]]) } label: { Label("Delete", systemImage: "trash") }
    }

    private func present(_ mode: ImportMode) {
        importMode = mode
        importerShown = true
    }

    private var proxyPresets: [(String, String)] {
        [("h264_half", "H.264, ½ size (hardware)"), ("h264_quarter", "H.264, ¼ size (hardware)"), ("prores_proxy_half", "ProRes 422 Proxy, ½ size"), ("prores_proxy_quarter", "ProRes 422 Proxy, ¼ size"), ("prores_lt_half", "ProRes 422 LT, ½ size")]
    }

    private func importPhotos(_ items: [PhotosPickerItem]) async {
        var urls: [URL] = []
        for item in items {
            if let movie = try? await item.loadTransferable(type: PickedMovie.self) {
                urls.append(movie.url)
            } else if let data = try? await item.loadTransferable(type: Data.self) {
                let ext = item.supportedContentTypes.first?.preferredFilenameExtension ?? "jpg"
                let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString).appendingPathExtension(ext)
                if (try? data.write(to: url)) != nil { urls.append(url) }
            }
        }
        if !urls.isEmpty { model.importFiles(urls) }
    }
}

enum ImportMode: Equatable {
    case media
    case proxy(Int)
    case fullRes(Int)

    var types: [UTType] {
        switch self {
        case .media: return [.movie, .audio, .image, .data]
        case .proxy, .fullRes: return [.movie]
        }
    }
}

/// A movie from the Photos picker, copied out of the picker's temporary file.
struct PickedMovie: Transferable {
    let url: URL
    static var transferRepresentation: some TransferRepresentation {
        FileRepresentation(contentType: .movie) { movie in
            SentTransferredFile(movie.url)
        } importing: { received in
            let dest = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString).appendingPathExtension(received.file.pathExtension)
            try FileManager.default.copyItem(at: received.file, to: dest)
            return PickedMovie(url: dest)
        }
    }
}
