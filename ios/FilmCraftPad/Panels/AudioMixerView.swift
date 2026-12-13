import SwiftUI

/// One mixer strip as `mixer.inspect` reports it.
struct MixerStrip: Identifiable {
    let id: Int
    let ref: String
    let name: String
    let kind: String
    let volumeDb: Double
    let pan: Double
    let muted: Bool
    let solo: Bool

    init(_ j: JSON) {
        id = j["id"].int ?? 0
        ref = j["ref"].string ?? ""
        name = j["name"].string ?? ref
        kind = j["kind"].string ?? "audio"
        volumeDb = j["volumeDb"].double ?? 0
        pan = j["pan"].double ?? 0
        muted = j["muted"].bool ?? false
        solo = j["solo"].bool ?? false
    }
}

/// Peak and loudness readings, refreshed while the mixer is on screen.
struct MeterReading {
    var left: Double = -120
    var right: Double = -120
    var momentary: Double?
    var shortTerm: Double?
    var integrated: Double?
    var truePeak: Double?
    var strips: [String: (Double, Double)] = [:]

    init() {}

    init(_ j: JSON) {
        let peaks = j["peakDb"].array.compactMap(\.double)
        left = peaks.first ?? -120
        right = peaks.count > 1 ? peaks[1] : left
        momentary = j["momentary"].double
        shortTerm = j["shortTerm"].double
        integrated = j["integrated"].double
        truePeak = j["truePeak"].double
        for (k, v) in j["strips"].object {
            let p = v.array.compactMap(\.double)
            strips[k] = (p.first ?? -120, p.count > 1 ? p[1] : (p.first ?? -120))
        }
    }
}

/// The track mixer: a fader, pan, mute and solo per audio track and the Mix, with live meters.
struct AudioMixerView: View {
    @Environment(AppModel.self) private var model
    @State private var strips: [MixerStrip] = []
    @State private var meters = MeterReading()

    var body: some View {
        VStack(spacing: 0) {
            ScrollView(.horizontal) {
                HStack(alignment: .top, spacing: 10) {
                    ForEach(strips) { s in
                        StripView(strip: s, meter: meter(for: s)) { reload() }
                    }
                }
                .padding()
            }
            Divider()
            HStack(spacing: 18) {
                loudness("Momentary", meters.momentary)
                loudness("Short-term", meters.shortTerm)
                loudness("Integrated", meters.integrated)
                loudness("True peak", meters.truePeak, unit: "dBTP")
            }
            .padding()
            .glassEffect(.regular, in: .capsule)
            .padding(.bottom, 8)
        }
        .onAppear(perform: reload)
        .onChange(of: model.poll.revision) { _, _ in reload() }
        .task {
            while !Task.isCancelled {
                if let j = try? model.engine.call("meters") { meters = MeterReading(j) }
                try? await Task.sleep(nanoseconds: 50_000_000)
            }
        }
    }

    private func meter(for s: MixerStrip) -> (Double, Double) {
        if s.kind == "mix" { return (meters.left, meters.right) }
        return meters.strips[s.ref] ?? meters.strips["\(s.id)"] ?? (-120, -120)
    }

    private func reload() {
        strips = ((try? model.engine.execute("mixer.inspect"))?["strips"].array ?? []).map(MixerStrip.init)
    }

    private func loudness(_ label: String, _ v: Double?, unit: String = "LUFS") -> some View {
        VStack {
            Text(v.map { String(format: "%.1f", $0) } ?? "–").font(.title3.monospacedDigit())
            Text("\(label) \(unit)").font(.caption2).foregroundStyle(.secondary)
        }
    }
}

struct StripView: View {
    @Environment(AppModel.self) private var model
    let strip: MixerStrip
    let meter: (Double, Double)
    let changed: () -> Void
    @State private var volume = 0.0
    @State private var pan = 0.0
    @State private var editing = false

    var body: some View {
        VStack(spacing: 8) {
            Text(strip.ref).font(.headline)
            Text(strip.name).font(.caption).lineLimit(1).foregroundStyle(.secondary)
            Knob(value: $pan) { set(["pan": pan]) }
            HStack(alignment: .bottom, spacing: 6) {
                MeterBar(db: meter.0)
                MeterBar(db: meter.1)
                Slider(value: $volume, in: -60...12) { e in
                    editing = e
                    if !e { set(["volumeDb": volume]) }
                }
                .rotationEffect(.degrees(-90))
                .frame(width: 220, height: 30)
                .frame(width: 30, height: 220)
            }
            Text(String(format: "%+.1f dB", volume)).font(.caption.monospacedDigit())
            if strip.kind != "mix" {
                HStack {
                    toggle("M", strip.muted, .orange) { set(["muted": !strip.muted]) }
                    toggle("S", strip.solo, .yellow) { set(["solo": !strip.solo]) }
                }
            }
        }
        .padding(10)
        .frame(width: 96)
        .glassEffect(.regular, in: .rect(cornerRadius: 18))
        .onAppear { volume = strip.volumeDb; pan = strip.pan }
        .onChange(of: strip.volumeDb) { _, v in if !editing { volume = v } }
        .onChange(of: strip.pan) { _, v in pan = v }
    }

    private func toggle(_ t: String, _ on: Bool, _ tint: Color, _ action: @escaping () -> Void) -> some View {
        Button(t, action: action)
            .font(.caption.bold())
            .buttonStyle(.glass)
            .tint(on ? tint : nil)
            .accessibilityValue(on ? "On" : "Off")
    }

    private func set(_ p: [String: Any]) {
        var params = p
        params["strip"] = strip.kind == "mix" ? "Mix" : strip.ref
        model.run("mixer.setStrip", params)
        changed()
    }
}

/// Pan, -100 (left) to 100 (right): drag up or right to turn, double tap to center.
struct Knob: View {
    @Binding var value: Double
    let commit: () -> Void
    @State private var start: Double?

    var body: some View {
        ZStack {
            Circle().fill(.quaternary)
            Rectangle().fill(.primary).frame(width: 2, height: 14).offset(y: -9)
                .rotationEffect(.degrees(value / 100 * 135))
        }
        .frame(width: 36, height: 36)
        .gesture(DragGesture().onChanged { d in
            if start == nil { start = value }
            value = min(max((start ?? 0) + Double(d.translation.width - d.translation.height), -100), 100)
        }.onEnded { _ in start = nil; commit() })
        .onTapGesture(count: 2) { value = 0; commit() }
        .accessibilityLabel("Pan")
        .accessibilityValue(value == 0 ? "Center" : String(format: "%.0f %@", abs(value), value < 0 ? "left" : "right"))
    }
}

struct MeterBar: View {
    let db: Double

    var body: some View {
        GeometryReader { g in
            let f = CGFloat(min(max((db + 60) / 66, 0), 1))
            ZStack(alignment: .bottom) {
                Capsule().fill(.black.opacity(0.4))
                Capsule()
                    .fill(LinearGradient(colors: [.green, .yellow, .red], startPoint: .bottom, endPoint: .top))
                    .frame(height: g.size.height * f)
            }
        }
        .frame(width: 6, height: 220)
        .accessibilityHidden(true)
    }
}
