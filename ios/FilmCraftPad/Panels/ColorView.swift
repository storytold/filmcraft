import SwiftUI

/// The Color workspace: the focus clip's Color Grading effect, section by section, beside scopes.
struct ColorView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if let fx = model.effects {
            if let grade = fx.effect("lumetri") {
                List {
                    GradeSection(title: "Basic Correction", toggle: "basic_on", clip: fx.clip, grade: grade,
                                 sliders: ["temperature", "tint", "exposure", "contrast", "highlights", "shadows", "whites", "blacks", "saturation"])
                    GradeSection(title: "Creative", toggle: "creative_on", clip: fx.clip, grade: grade,
                                 sliders: ["look", "look_intensity", "faded_film", "sharpen", "vibrance", "creative_sat"])
                    Section {
                        sectionToggle("Curves", "curves_on", fx.clip, grade)
                        CurvesEditor(clip: fx.clip, grade: grade)
                    }
                    Section {
                        sectionToggle("Color Wheels", "wheels_on", fx.clip, grade)
                        HStack(alignment: .top) {
                            ForEach(["shadows", "midtones", "highlights"], id: \.self) { w in
                                VStack {
                                    ColorWheel(clip: fx.clip, effect: grade.index, param: grade.param("wheel_\(w)"))
                                        .frame(width: 120, height: 120)
                                    Text(w.capitalized).font(.caption)
                                    if let l = grade.param("wheel_\(w)_l") {
                                        ParamSlider(clip: fx.clip, effect: grade.index, param: l)
                                    }
                                }
                                .frame(maxWidth: .infinity)
                            }
                        }
                    }
                    GradeSection(title: "Color Range Secondary", toggle: "hsl_on", clip: fx.clip, grade: grade,
                                 sliders: ["hsl_hue", "hsl_hue_range", "hsl_sat_min", "hsl_soft", "hsl_show_mask", "hsl_temp", "hsl_tint", "hsl_sat", "hsl_hue_shift"])
                    GradeSection(title: "Vignette", toggle: "vignette_on", clip: fx.clip, grade: grade,
                                 sliders: ["vignette_amount", "vignette_midpoint", "vignette_roundness", "vignette_feather"])
                }
                .listStyle(.insetGrouped)
            } else {
                ContentUnavailableView {
                    Label("No Color Grade", systemImage: "circle.lefthalf.filled")
                } description: {
                    Text(fx.name)
                } actions: {
                    Button("Add Color Grading") { model.applyEffect("lumetri") }.buttonStyle(.glassProminent)
                }
            }
        } else {
            ContentUnavailableView("No Clip", systemImage: "circle.lefthalf.filled", description: Text("Park the playhead over a clip or select one."))
        }
    }

    private func sectionToggle(_ title: String, _ id: String, _ clip: Int, _ grade: EffectInstance) -> some View {
        Toggle(title, isOn: Binding(get: { grade.param(id)?.value.bool ?? true },
                                    set: { model.setParam(clip: clip, effect: grade.index, param: id, value: $0) }))
            .font(.headline)
    }
}

/// A titled group of Color Grading controls with its on/off switch.
struct GradeSection: View {
    @Environment(AppModel.self) private var model
    let title: String
    let toggle: String
    let clip: Int
    let grade: EffectInstance
    let sliders: [String]

    var body: some View {
        Section {
            Toggle(title, isOn: Binding(get: { grade.param(toggle)?.value.bool ?? true },
                                        set: { model.setParam(clip: clip, effect: grade.index, param: toggle, value: $0) }))
                .font(.headline)
            ForEach(sliders, id: \.self) { id in
                if let p = grade.param(id) { ParamRow(clip: clip, effect: grade, param: p) }
            }
        }
    }
}

/// Drag the puck to push a tonal range toward a hue; double tap to reset.
struct ColorWheel: View {
    @Environment(AppModel.self) private var model
    let clip: Int
    let effect: Int
    let param: EffectParam?
    @State private var dragging = false

    private var value: CGPoint {
        let a = param?.value.array.compactMap(\.double) ?? []
        return CGPoint(x: a.first ?? 0, y: a.count > 1 ? a[1] : 0)
    }

    var body: some View {
        GeometryReader { g in
            let r = min(g.size.width, g.size.height) / 2
            let c = CGPoint(x: g.size.width / 2, y: g.size.height / 2)
            ZStack {
                Circle().fill(AngularGradient(colors: [.red, .yellow, .green, .cyan, .blue, .purple, .red], center: .center))
                Circle().fill(RadialGradient(colors: [.gray, .gray.opacity(0)], center: .center, startRadius: 0, endRadius: r))
                Circle().strokeBorder(.white.opacity(0.4))
                Circle().fill(.white).frame(width: 14, height: 14).shadow(radius: 2)
                    .position(x: c.x + value.x * r, y: c.y - value.y * r)
            }
            .contentShape(Circle())
            .gesture(DragGesture(minimumDistance: 0).onChanged { d in
                var x = (d.location.x - c.x) / r, y = -(d.location.y - c.y) / r
                let len = (x * x + y * y).squareRoot()
                if len > 1 { x /= len; y /= len }
                set([Double(x), Double(y)], begin: !dragging)
                dragging = true
            }.onEnded { _ in dragging = false })
            .onTapGesture(count: 2) { set([0, 0], begin: false) }
        }
        .accessibilityLabel(param?.label ?? "Wheel")
    }

    private func set(_ v: [Double], begin: Bool) {
        guard let param else { return }
        model.setParam(clip: clip, effect: effect, param: param.id, value: v, begin: begin, merge: !begin)
    }
}

/// Luma and RGB curves: drag a point, tap empty space to add one, double tap a point to remove it.
struct CurvesEditor: View {
    @Environment(AppModel.self) private var model
    let clip: Int
    let grade: EffectInstance
    @State private var channel = "curve_luma"
    @State private var points: [CGPoint] = []
    @State private var dragIndex: Int?

    private static let channels = [("curve_luma", "Luma", Color.white), ("curve_red", "Red", .red), ("curve_green", "Green", .green), ("curve_blue", "Blue", .blue)]

    var body: some View {
        VStack {
            Picker("Channel", selection: $channel) {
                ForEach(Self.channels, id: \.0) { Text($0.1).tag($0.0) }
            }
            .pickerStyle(.segmented)
            GeometryReader { g in
                let size = g.size
                ZStack {
                    Path { p in
                        for i in 1..<4 {
                            let f = CGFloat(i) / 4
                            p.move(to: CGPoint(x: f * size.width, y: 0)); p.addLine(to: CGPoint(x: f * size.width, y: size.height))
                            p.move(to: CGPoint(x: 0, y: f * size.height)); p.addLine(to: CGPoint(x: size.width, y: f * size.height))
                        }
                    }.stroke(.secondary.opacity(0.3))
                    Path { p in
                        let pts = ([CGPoint(x: 0, y: 0)] + sorted + [CGPoint(x: 1, y: 1)]).map { view($0, size) }
                        p.addLines(pts)
                    }.stroke(color, lineWidth: 2)
                    ForEach(Array(sorted.enumerated()), id: \.offset) { i, pt in
                        Circle().fill(color).frame(width: 14, height: 14).position(view(pt, size))
                            .onTapGesture(count: 2) { remove(pt) }
                    }
                }
                .contentShape(Rectangle())
                .gesture(DragGesture(minimumDistance: 0).onChanged { d in
                    let v = unit(d.location, size)
                    if dragIndex == nil {
                        dragIndex = points.firstIndex { hypot(($0.x - v.x) * size.width, ($0.y - v.y) * size.height) < 22 }
                        if dragIndex == nil { points.append(v); dragIndex = points.count - 1 }
                    }
                    if let i = dragIndex { points[i] = v }
                }.onEnded { _ in dragIndex = nil; commit() })
            }
            .aspectRatio(1, contentMode: .fit)
            .background(.black.opacity(0.35), in: RoundedRectangle(cornerRadius: 8))
            Button("Reset Curve") { points = []; commit() }.font(.caption)
        }
        .onAppear(perform: load)
        .onChange(of: channel) { _, _ in load() }
        .onChange(of: grade.param(channel)?.value) { _, _ in if dragIndex == nil { load() } }
    }

    private var color: Color { Self.channels.first { $0.0 == channel }?.2 ?? .white }
    private var sorted: [CGPoint] { points.sorted { $0.x < $1.x } }

    private func view(_ p: CGPoint, _ s: CGSize) -> CGPoint { CGPoint(x: p.x * s.width, y: (1 - p.y) * s.height) }
    private func unit(_ p: CGPoint, _ s: CGSize) -> CGPoint {
        CGPoint(x: min(max(p.x / s.width, 0), 1), y: min(max(1 - p.y / s.height, 0), 1))
    }

    private func load() {
        points = (grade.param(channel)?.value.array ?? []).compactMap { pt in
            let a = pt.array.compactMap(\.double)
            return a.count == 2 ? CGPoint(x: a[0], y: a[1]) : nil
        }.filter { !($0.x == 0 && $0.y == 0) && !($0.x == 1 && $0.y == 1) }
    }

    private func remove(_ pt: CGPoint) {
        points.removeAll { $0 == pt }
        commit()
    }

    private func commit() {
        let value: [[Double]] = ([CGPoint(x: 0, y: 0)] + sorted + [CGPoint(x: 1, y: 1)]).map { [Double($0.x), Double($0.y)] }
        model.setParam(clip: clip, effect: grade.index, param: channel, value: value)
    }
}

/// Waveform, parade, vectorscope or histogram of the Program frame, about ten times a second.
struct ScopesView: View {
    @Environment(AppModel.self) private var model
    @AppStorage("scope.kind") private var kind = "waveform"
    @AppStorage("scope.gain") private var gain = 1.0
    @State private var image: CGImage?

    var body: some View {
        VStack(spacing: 6) {
            Picker("Scope", selection: $kind) {
                Text("Waveform").tag("waveform")
                Text("Parade").tag("parade")
                Text("Vector").tag("vectorscopeYuv")
                Text("Histogram").tag("histogram")
            }
            .pickerStyle(.segmented)
            ZStack {
                Color.black
                if let image { Image(decorative: image, scale: 1).resizable().scaledToFit() }
            }
            .clipShape(RoundedRectangle(cornerRadius: 10))
            Slider(value: $gain, in: 0.25...4) { Text("Brightness") }
        }
        .padding(8)
        .task(id: kind) {
            while !Task.isCancelled {
                image = model.engine.scope(["kind": kind, "waveformType": "luma", "paradeType": "rgb", "gain": gain])
                try? await Task.sleep(nanoseconds: model.poll.playing ? 100_000_000 : 250_000_000)
            }
        }
    }
}
