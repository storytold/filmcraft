import SwiftUI

/// A slider bound to an effect parameter. A drag is one undo step: the first change begins it and
/// the rest merge into it.
struct ParamSlider: View {
    @Environment(AppModel.self) private var model
    let clip: Int
    let effect: Int
    let param: EffectParam
    @State private var value: Double = 0
    @State private var editing = false
    @State private var began = false

    var body: some View {
        HStack(spacing: 8) {
            Slider(value: $value, in: param.softMin...max(param.softMax, param.softMin + 0.0001)) { isEditing in
                editing = isEditing
                if !isEditing { began = false }
            }
            .onChange(of: value) { _, v in
                guard editing else { return }
                model.setParam(clip: clip, effect: effect, param: param.id, value: v, begin: !began, merge: began)
                began = true
            }
            TextField("", value: Binding(get: { value }, set: { v in
                value = min(max(v, param.min), param.max)
                model.setParam(clip: clip, effect: effect, param: param.id, value: value)
            }), format: .number.precision(.fractionLength(param.decimals)))
            .font(.caption.monospacedDigit())
            .multilineTextAlignment(.trailing)
            .frame(width: 64)
            .textFieldStyle(.roundedBorder)
        }
        .onAppear { value = param.value.double ?? 0 }
        .onChange(of: param.value) { _, v in if !editing { value = v.double ?? value } }
    }
}

/// One parameter row of Effect Controls.
struct ParamRow: View {
    @Environment(AppModel.self) private var model
    let clip: Int
    let effect: EffectInstance
    let param: EffectParam

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                if param.animatable {
                    Button {
                        model.run("effects.toggleAnimation", ["clip": clip, "effect": effect.index, "param": param.id])
                    } label: {
                        Image(systemName: param.animated ? "stopwatch.fill" : "stopwatch")
                            .foregroundStyle(param.animated ? Color.accentColor : .secondary)
                    }
                    .buttonStyle(.plain)
                    .help("Toggle Animation")
                }
                Text(param.label).font(.callout)
                Spacer()
                if param.animated {
                    Button {
                        model.run("effects.addKeyframe", ["clip": clip, "effect": effect.index, "param": param.id])
                    } label: {
                        Image(systemName: "diamond").foregroundStyle(.yellow)
                    }
                    .buttonStyle(.plain)
                    .help("Add/Remove Keyframe")
                    Text("\(param.keyframes.count)").font(.caption2).foregroundStyle(.secondary)
                }
                Button {
                    model.run("effects.resetParam", ["clip": clip, "effect": effect.index, "param": param.id])
                } label: {
                    Image(systemName: "arrow.counterclockwise").font(.caption)
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
            }
            editor
        }
        .padding(.vertical, 2)
    }

    @ViewBuilder
    private var editor: some View {
        switch param.type {
        case "float", "angle":
            ParamSlider(clip: clip, effect: effect.index, param: param)
        case "bool":
            Toggle(param.label, isOn: Binding(get: { param.value.bool ?? false }, set: { model.setParam(clip: clip, effect: effect.index, param: param.id, value: $0) }))
                .labelsHidden()
        case "choice":
            Picker(param.label, selection: Binding(get: { param.value.int ?? 0 }, set: { model.setParam(clip: clip, effect: effect.index, param: param.id, value: $0) })) {
                ForEach(Array(param.options.enumerated()), id: \.offset) { i, name in Text(name).tag(i) }
            }
            .pickerStyle(.menu)
        case "point":
            PointEditor(clip: clip, effect: effect.index, param: param)
        case "color":
            ColorPicker(param.label, selection: Binding(get: {
                let c = param.value.array.compactMap(\.double)
                return c.count >= 3 ? Color(red: c[0], green: c[1], blue: c[2], opacity: c.count > 3 ? c[3] : 1) : .white
            }, set: { color in
                let u = UIColor(color)
                var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
                u.getRed(&r, green: &g, blue: &b, alpha: &a)
                model.setParam(clip: clip, effect: effect.index, param: param.id, value: [Double(r), Double(g), Double(b), Double(a)])
            }))
            .labelsHidden()
        case "text":
            TextField(param.label, text: Binding(get: { param.value.string ?? "" }, set: { model.setParam(clip: clip, effect: effect.index, param: param.id, value: $0) }))
                .textFieldStyle(.roundedBorder)
        case "wheel", "curve":
            Text("Edit in the Color workspace").font(.caption).foregroundStyle(.secondary)
        default:
            EmptyView()
        }
    }
}

/// An x / y pair (Position, Anchor Point).
struct PointEditor: View {
    @Environment(AppModel.self) private var model
    let clip: Int
    let effect: Int
    let param: EffectParam

    var body: some View {
        let v = param.value.array
        HStack {
            coordinate("X", v.first?.double ?? 0) { model.setParam(clip: clip, effect: effect, param: param.id, value: [$0, v.count > 1 ? (v[1].double ?? 0) : 0]) }
            coordinate("Y", v.count > 1 ? (v[1].double ?? 0) : 0) { model.setParam(clip: clip, effect: effect, param: param.id, value: [v.first?.double ?? 0, $0]) }
        }
    }

    private func coordinate(_ label: String, _ value: Double, _ set: @escaping (Double) -> Void) -> some View {
        HStack(spacing: 4) {
            Text(label).font(.caption).foregroundStyle(.secondary)
            TextField(label, value: Binding(get: { value }, set: set), format: .number.precision(.fractionLength(1)))
                .textFieldStyle(.roundedBorder)
                .font(.caption.monospacedDigit())
        }
    }
}

/// Effect Controls: every effect of the selected clip (or the clip under the playhead).
struct EffectControlsView: View {
    @Environment(AppModel.self) private var model
    @State private var expanded: Set<String> = ["motion", "opacity", "volume"]

    var body: some View {
        if let fx = model.effects {
            List {
                Section {
                    LabeledContent("Clip", value: fx.name)
                    LabeledContent("Duration", value: Ticks.timecode(fx.duration, fps: model.timeline?.fps ?? 24))
                }
                ForEach(fx.effects) { e in
                    Section {
                        DisclosureGroup(isExpanded: Binding(get: { expanded.contains("\(e.effect)#\(e.index)") || expanded.contains(e.effect) }, set: { on in
                            if on { expanded.insert("\(e.effect)#\(e.index)") } else { expanded.remove("\(e.effect)#\(e.index)"); expanded.remove(e.effect) }
                        })) {
                            if e.effect == "warp_stabilizer" {
                                Button {
                                    model.call("stabilize", ["clips": [fx.clip]])
                                } label: {
                                    Label("Analyze", systemImage: "camera.metering.center.weighted")
                                }
                                .buttonStyle(.glass)
                            }
                            ForEach(groups(e), id: \.0) { group, params in
                                if let group { Text(group).font(.caption.weight(.semibold)).foregroundStyle(.secondary) }
                                ForEach(params) { p in ParamRow(clip: fx.clip, effect: e, param: p) }
                            }
                        } label: {
                            effectHeader(fx.clip, e)
                        }
                    }
                }
            }
            .listStyle(.insetGrouped)
        } else {
            ContentUnavailableView("No Clip Selected", systemImage: "slider.horizontal.3", description: Text("Select a clip in the timeline to see its effects."))
        }
    }

    private func groups(_ e: EffectInstance) -> [(String?, [EffectParam])] {
        var out: [(String?, [EffectParam])] = []
        for p in e.params {
            if let last = out.last, last.0 == p.group {
                out[out.count - 1].1.append(p)
            } else {
                out.append((p.group, [p]))
            }
        }
        return out
    }

    private func effectHeader(_ clip: Int, _ e: EffectInstance) -> some View {
        HStack {
            Button {
                model.run("effects.toggleEnabled", ["clip": clip, "index": e.index])
            } label: {
                Image(systemName: e.enabled ? "fx" : "circle.slash").foregroundStyle(e.enabled ? Color.accentColor : .secondary)
            }
            .buttonStyle(.plain)
            Text(e.name).font(.headline)
            Spacer()
            Menu {
                Button("Reset") { model.run("effects.reset", ["clip": clip, "index": e.index]) }
                if !e.intrinsic {
                    Button("Remove", role: .destructive) { model.run("effects.remove", ["clip": clip, "index": e.index]) }
                }
            } label: {
                Image(systemName: "ellipsis.circle")
            }
        }
    }
}

/// The effects and transitions FilmCraft has, by folder; a tap applies one to the selection.
struct EffectsBrowserView: View {
    @Environment(AppModel.self) private var model
    @State private var search = ""

    private var grouped: [(String, [JSON])] {
        let list = model.effectCatalog.filter { e in
            guard let name = e["name"].string else { return false }
            return search.isEmpty || name.localizedCaseInsensitiveContains(search)
        }
        let byPath = Dictionary(grouping: list) { $0["path"].string ?? "Other" }
        return byPath.keys.sorted().map { ($0, byPath[$0]!.sorted { ($0["name"].string ?? "") < ($1["name"].string ?? "") }) }
    }

    var body: some View {
        List {
            Section("Quick") {
                Button { model.addAdjustmentLayer() } label: { Label("Adjustment Layer over Selection", systemImage: "slider.horizontal.3") }
                Button { model.applyEffect("warp_stabilizer") } label: { Label("Stabilize Selection", systemImage: "camera.metering.center.weighted") }
                Button { model.applyEffect("lumetri") } label: { Label("Color Grading", systemImage: "circle.lefthalf.filled") }
            }
            ForEach(grouped, id: \.0) { path, effects in
                Section(path) {
                    ForEach(effects, id: \.self) { e in
                        Button {
                            apply(e)
                        } label: {
                            HStack {
                                Text(e["name"].string ?? "")
                                Spacer()
                                if e["badges"]["accelerated"].bool == true {
                                    Image(systemName: "bolt.fill").foregroundStyle(.yellow).help("GPU accelerated")
                                }
                            }
                        }
                    }
                }
            }
        }
        .searchable(text: $search, prompt: "Search effects")
    }

    private func apply(_ e: JSON) {
        guard let id = e["id"].string else { return }
        switch e["kind"].string {
        case "VideoTransition":
            model.run("sequence.applyVideoTransition", ["effect": id])
        case "AudioTransition":
            model.run("sequence.applyAudioTransition", ["effect": id])
        default:
            model.applyEffect(id)
        }
    }
}
