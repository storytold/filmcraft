import SwiftUI
import UIKit

/// The timeline, drawn with Core Graphics and driven by UIKit gestures: one finger edits with the
/// current tool (move, trim, roll, slip, slide, rate stretch, razor), drags in the ruler scrub,
/// two fingers (or a trackpad) scroll, a pinch zooms, a long press or a right click opens the
/// clip's menu. Every edit is one engine command when the gesture ends; while it runs, the timeline
/// draws the result ahead of the engine.
final class TimelineCanvas: UIView, UIGestureRecognizerDelegate, UIContextMenuInteractionDelegate {
    weak var model: AppModel?
    var engine: Engine?
    var state = TimelineState() {
        didSet {
            if oldValue.revision != state.revision || oldValue.id != state.id || oldValue.selection != state.selection {
                layoutRows()
                setNeedsDisplay()
            }
        }
    }
    var tool: Tool = .selection
    var playhead: Int64 = 0 {
        didSet { if oldValue != playhead { updatePlayhead() } }
    }
    /// Points per second.
    var pps: CGFloat = 60 {
        didSet { pps = min(max(pps, 0.5), 4000); setNeedsDisplay(); updatePlayhead() }
    }
    private var scrollX: CGFloat = 0
    private var scrollY: CGFloat = 0

    let headerWidth: CGFloat = 124
    let rulerHeight: CGFloat = 30
    let videoHeight: CGFloat = 62
    let audioHeight: CGFloat = 54
    let captionHeight: CGFloat = 30

    private struct Row {
        let kind: TrackKind
        let track: TimelineTrack?
        let captions: CaptionTrack?
        let y: CGFloat
        let h: CGFloat
    }
    private var rows: [Row] = []
    private var contentHeight: CGFloat = 0

    private enum Drag {
        case none
        case scrub
        case pan(CGFloat, CGFloat)
        case move(TimelineClip, TimelineTrack)
        case trim(TimelineClip, String, String)
        case roll(Int, Int)
        case rateStretch(TimelineClip, String)
        case slip(TimelineClip)
        case slide(TimelineClip)
    }
    private var drag: Drag = .none
    private var dragDelta: Int64 = 0
    private var dragRowY: CGFloat?

    private var thumbs: [String: CGImage] = [:]
    private var peaks: [String: [Float]] = [:]
    private var refreshScheduled = false
    private let playheadLayer = CAShapeLayer()
    private var link: CADisplayLink?

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = UIColor(white: 0.09, alpha: 1)
        isOpaque = true
        contentMode = .redraw
        playheadLayer.strokeColor = UIColor.systemRed.cgColor
        playheadLayer.fillColor = UIColor.systemRed.cgColor
        playheadLayer.lineWidth = 1.5
        layer.addSublayer(playheadLayer)

        let tap = UITapGestureRecognizer(target: self, action: #selector(onTap(_:)))
        addGestureRecognizer(tap)
        let doubleTap = UITapGestureRecognizer(target: self, action: #selector(onDoubleTap(_:)))
        doubleTap.numberOfTapsRequired = 2
        addGestureRecognizer(doubleTap)
        tap.require(toFail: doubleTap)

        let pan = UIPanGestureRecognizer(target: self, action: #selector(onPan(_:)))
        pan.maximumNumberOfTouches = 1
        pan.delegate = self
        addGestureRecognizer(pan)

        let scroll = UIPanGestureRecognizer(target: self, action: #selector(onScroll(_:)))
        scroll.minimumNumberOfTouches = 2
        scroll.allowedScrollTypesMask = .all
        addGestureRecognizer(scroll)

        addGestureRecognizer(UIPinchGestureRecognizer(target: self, action: #selector(onPinch(_:))))
        addInteraction(UIContextMenuInteraction(delegate: self))
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not used") }

    override func layoutSubviews() {
        super.layoutSubviews()
        updatePlayhead()
    }

    // MARK: geometry

    private func x(_ t: Int64) -> CGFloat { headerWidth + CGFloat(Ticks.seconds(t)) * pps - scrollX }
    private func time(_ x: CGFloat) -> Int64 { max(0, Ticks.from(seconds: Double((x - headerWidth + scrollX) / pps))) }
    private func frameSnap(_ t: Int64) -> Int64 {
        let f = max(state.frameTicks, 1)
        return ((t + f / 2) / f) * f
    }
    private func ticks(points: CGFloat) -> Int64 { Ticks.from(seconds: Double(points / pps)) }

    private func layoutRows() {
        var r: [Row] = []
        var y = rulerHeight
        for c in state.captions {
            r.append(Row(kind: .caption, track: nil, captions: c, y: y, h: captionHeight))
            y += captionHeight
        }
        for t in state.video.reversed() {
            r.append(Row(kind: .video, track: t, captions: nil, y: y, h: videoHeight))
            y += videoHeight
        }
        y += 6
        for t in state.audio {
            r.append(Row(kind: .audio, track: t, captions: nil, y: y, h: audioHeight))
            y += audioHeight
        }
        rows = r
        contentHeight = y + 40
        clampScroll()
    }

    private func clampScroll() {
        let maxY = max(0, contentHeight - bounds.height)
        scrollY = min(max(0, scrollY), maxY)
        let total = CGFloat(Ticks.seconds(state.duration)) * pps
        scrollX = min(max(0, scrollX), max(0, total - (bounds.width - headerWidth) * 0.5))
    }

    private func rowAt(_ y: CGFloat) -> Row? {
        rows.first { y >= $0.y - scrollY && y < $0.y - scrollY + $0.h }
    }

    /// Scroll so the playhead stays on screen while playing.
    func follow(_ t: Int64) {
        let px = x(t)
        if px > bounds.width - 40 || px < headerWidth {
            scrollX = max(0, CGFloat(Ticks.seconds(t)) * pps - 40)
            setNeedsDisplay()
        }
        playhead = t
    }

    func zoom(by factor: CGFloat, around px: CGFloat? = nil) {
        let anchor = px ?? x(playhead)
        let t = time(anchor)
        pps *= factor
        scrollX = max(0, CGFloat(Ticks.seconds(t)) * pps - (anchor - headerWidth))
        setNeedsDisplay()
        updatePlayhead()
    }

    func zoomToFit() {
        let secs = max(Ticks.seconds(state.duration), 1)
        pps = (bounds.width - headerWidth - 30) / CGFloat(secs)
        scrollX = 0
        setNeedsDisplay()
        updatePlayhead()
    }

    private func updatePlayhead() {
        let px = x(playhead)
        let path = UIBezierPath()
        path.move(to: CGPoint(x: px, y: 6))
        path.addLine(to: CGPoint(x: px, y: bounds.height))
        let handle = UIBezierPath(roundedRect: CGRect(x: px - 6, y: 2, width: 12, height: 14), cornerRadius: 3)
        path.append(handle)
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        playheadLayer.path = path.cgPath
        playheadLayer.isHidden = px < headerWidth - 1 || px > bounds.width + 1
        CATransaction.commit()
    }

    // MARK: hit testing

    private enum Hit {
        case ruler
        case header(Row, String)
        case clip(Row, TimelineClip, String?)
        case caption(Caption)
        case empty(Row?)
    }

    private func hit(_ p: CGPoint) -> Hit {
        if p.y < rulerHeight { return .ruler }
        guard let row = rowAt(p.y) else { return .empty(nil) }
        if p.x < headerWidth {
            let buttons = headerButtons(row)
            if let b = buttons.first(where: { $0.1.insetBy(dx: -6, dy: -6).contains(p) }) { return .header(row, b.0) }
            return .header(row, "")
        }
        if row.kind == .caption, let c = row.captions?.captions.first(where: { x($0.start) <= p.x && p.x <= x($0.start + $0.duration) }) {
            return .caption(c)
        }
        guard let track = row.track else { return .empty(row) }
        for c in track.clips {
            let x0 = x(c.start), x1 = x(c.end)
            guard p.x >= x0 - 8, p.x <= x1 + 8 else { continue }
            let edgeZone = min(12, (x1 - x0) / 3)
            if abs(p.x - x0) <= edgeZone { return .clip(row, c, "in") }
            if abs(p.x - x1) <= edgeZone { return .clip(row, c, "out") }
            if p.x > x0, p.x < x1 { return .clip(row, c, nil) }
        }
        return .empty(row)
    }

    private func headerButtons(_ row: Row) -> [(String, CGRect)] {
        let y = row.y - scrollY + (row.h - 22) / 2
        var b: [(String, CGRect)] = [("target", CGRect(x: 6, y: y, width: 22, height: 22))]
        b.append(("lock", CGRect(x: 56, y: y, width: 20, height: 22)))
        switch row.kind {
        case .video: b.append(("output", CGRect(x: 80, y: y, width: 20, height: 22)))
        case .audio:
            b.append(("mute", CGRect(x: 80, y: y, width: 18, height: 22)))
            b.append(("solo", CGRect(x: 100, y: y, width: 18, height: 22)))
        case .caption: b.append(("output", CGRect(x: 80, y: y, width: 20, height: 22)))
        }
        return b
    }

    // MARK: drawing

    override func draw(_ rect: CGRect) {
        guard let ctx = UIGraphicsGetCurrentContext() else { return }
        ctx.setFillColor(UIColor(white: 0.09, alpha: 1).cgColor)
        ctx.fill(bounds)
        ctx.saveGState()
        ctx.clip(to: CGRect(x: 0, y: rulerHeight, width: bounds.width, height: bounds.height - rulerHeight))
        for (i, row) in rows.enumerated() { drawRow(ctx, row, alternate: i % 2 == 1) }
        if case .none = drag {} else { drawDragGuide(ctx) }
        ctx.restoreGState()
        drawRuler(ctx)
    }

    private func drawRow(_ ctx: CGContext, _ row: Row, alternate: Bool) {
        let y = row.y - scrollY
        guard y + row.h >= rulerHeight, y <= bounds.height else { return }
        let lane = CGRect(x: headerWidth, y: y, width: bounds.width - headerWidth, height: row.h)
        ctx.setFillColor(UIColor(white: alternate ? 0.12 : 0.105, alpha: 1).cgColor)
        ctx.fill(lane)
        ctx.saveGState()
        ctx.clip(to: lane)
        if let track = row.track {
            for c in track.clips { drawClip(ctx, c, track: track, row: row, y: y) }
            for tr in track.transitions { drawTransition(ctx, tr, y: y, h: row.h) }
        } else if let ct = row.captions {
            for c in ct.captions { drawCaption(ctx, c, y: y, h: row.h) }
        }
        ctx.restoreGState()
        drawHeader(ctx, row, y: y)
    }

    private func previewRange(_ c: TimelineClip, track: TimelineTrack) -> (Int64, Int64, CGFloat?) {
        var start = c.start, end = c.end
        var rowY: CGFloat? = nil
        let selected = state.selection.contains(c.id)
        switch drag {
        case .move(let dc, let dt):
            if dc.id == c.id || (selected && state.selection.contains(dc.id)) {
                start += dragDelta
                end += dragDelta
                if dc.id == c.id, dt.id == track.id { rowY = dragRowY }
            }
        case .trim(let dc, let edge, _):
            if dc.id == c.id {
                if edge == "in" { start = min(start + dragDelta, end - state.frameTicks) } else { end = max(end + dragDelta, start + state.frameTicks) }
            }
        case .rateStretch(let dc, let edge):
            if dc.id == c.id {
                if edge == "in" { start = min(start + dragDelta, end - state.frameTicks) } else { end = max(end + dragDelta, start + state.frameTicks) }
            }
        case .roll(let left, let right):
            if c.id == left { end += dragDelta }
            if c.id == right { start += dragDelta }
        case .slide(let dc):
            if dc.id == c.id {
                start += dragDelta
                end += dragDelta
            }
        default:
            break
        }
        return (start, end, rowY)
    }

    private func drawClip(_ ctx: CGContext, _ c: TimelineClip, track: TimelineTrack, row: Row, y: CGFloat) {
        let (start, end, movedY) = previewRange(c, track: track)
        let x0 = x(start), x1 = x(end)
        guard x1 >= headerWidth, x0 <= bounds.width else { return }
        let top = (movedY ?? y) + 3
        let r = CGRect(x: x0 + 0.5, y: top, width: max(2, x1 - x0 - 1), height: row.h - 6)
        let selected = state.selection.contains(c.id)
        let color = UIColor(Color(hex: c.labelColor))
        let path = UIBezierPath(roundedRect: r, cornerRadius: 5)
        ctx.saveGState()
        ctx.setAlpha(c.enabled ? 1 : 0.4)
        ctx.addPath(path.cgPath)
        ctx.setFillColor(color.withAlphaComponent(row.kind == .audio ? 0.55 : 0.7).cgColor)
        ctx.fillPath()
        ctx.addPath(path.cgPath)
        ctx.clip()
        if row.kind == .video, r.width > 44 { drawThumbnail(ctx, c, in: r) }
        if row.kind == .audio { drawWaveform(ctx, c, in: r) }
        if r.width > 30 {
            let name = (c.kind == "adjustment" ? "◐ " : c.kind == "multicam" ? "▦ " : "") + c.name + (c.speed != 1 ? String(format: " (%.0f%%)", c.speed * 100) : "")
            (name as NSString).draw(at: CGPoint(x: r.minX + (row.kind == .video && r.width > 44 ? 60 : 6), y: r.minY + 3), withAttributes: [
                .font: UIFont.systemFont(ofSize: 11, weight: .semibold),
                .foregroundColor: UIColor.white,
            ])
        }
        if c.keyframed || c.effectCount > 3 {
            ("fx" as NSString).draw(at: CGPoint(x: r.maxX - 18, y: r.maxY - 15), withAttributes: [.font: UIFont.systemFont(ofSize: 9, weight: .bold), .foregroundColor: UIColor.yellow])
        }
        ctx.restoreGState()
        ctx.addPath(path.cgPath)
        ctx.setStrokeColor(selected ? UIColor.white.cgColor : UIColor(white: 0, alpha: 0.5).cgColor)
        ctx.setLineWidth(selected ? 2 : 1)
        ctx.strokePath()
    }

    private func drawThumbnail(_ ctx: CGContext, _ c: TimelineClip, in r: CGRect) {
        let key = "\(c.item)-\(c.sourceIn / Ticks.perSecond)"
        var img = thumbs[key]
        if img == nil, let f = engine?.frame(["view": "thumbnail", "item": c.item, "time": c.sourceIn, "width": 112]), let i = f.image {
            thumbs[key] = i
            img = i
        }
        guard let img else {
            scheduleRefresh()
            return
        }
        let h = r.height
        let w = min(r.width, h * CGFloat(img.width) / CGFloat(max(img.height, 1)))
        ctx.saveGState()
        ctx.translateBy(x: r.minX, y: r.minY + h)
        ctx.scaleBy(x: 1, y: -1)
        ctx.draw(img, in: CGRect(x: 0, y: 0, width: w, height: h))
        ctx.restoreGState()
    }

    private func drawWaveform(_ ctx: CGContext, _ c: TimelineClip, in r: CGRect) {
        let key = "\(c.item)-\(c.audioStream)"
        var list = peaks[key]
        if list == nil, c.kind != "sequence", c.kind != "multicam", let p = engine?.peaks(item: c.item, stream: c.audioStream) {
            peaks[key] = p
            list = p
        }
        guard let list, list.count >= 2 else {
            if c.kind != "sequence", c.kind != "multicam" { scheduleRefresh() }
            return
        }
        // one peak per 256 samples at 48 kHz
        let perSecond = 48_000.0 / 256.0
        let n = list.count / 2
        let mid = r.midY + 6
        let half = (r.height - 16) / 2
        ctx.setStrokeColor(UIColor(white: 1, alpha: 0.55).cgColor)
        ctx.setLineWidth(1)
        let firstX = max(r.minX, headerWidth)
        let lastX = min(r.maxX, bounds.width)
        var px = firstX
        while px < lastX {
            let t0 = Double(time(px) - c.start) / Double(Ticks.perSecond) * c.speed + Ticks.seconds(c.sourceIn)
            let t1 = Double(time(px + 1) - c.start) / Double(Ticks.perSecond) * c.speed + Ticks.seconds(c.sourceIn)
            let i0 = max(0, min(n - 1, Int(t0 * perSecond)))
            let i1 = max(i0, min(n - 1, Int(t1 * perSecond)))
            var lo: Float = 0, hi: Float = 0
            for i in i0...i1 {
                lo = min(lo, list[i * 2])
                hi = max(hi, list[i * 2 + 1])
            }
            ctx.move(to: CGPoint(x: px, y: mid - CGFloat(hi) * half))
            ctx.addLine(to: CGPoint(x: px, y: mid - CGFloat(lo) * half))
            px += 1
        }
        ctx.strokePath()
    }

    private func drawTransition(_ ctx: CGContext, _ tr: TimelineTransition, y: CGFloat, h: CGFloat) {
        let x0 = x(tr.start), x1 = x(tr.start + tr.duration)
        guard x1 > headerWidth, x0 < bounds.width else { return }
        let r = CGRect(x: x0, y: y + 3, width: max(4, x1 - x0), height: h - 6)
        ctx.setFillColor(UIColor(white: 1, alpha: 0.22).cgColor)
        ctx.fill(r)
        ctx.setStrokeColor(UIColor(white: 1, alpha: 0.6).cgColor)
        ctx.setLineWidth(1)
        ctx.move(to: CGPoint(x: r.minX, y: r.maxY))
        ctx.addLine(to: CGPoint(x: r.maxX, y: r.minY))
        ctx.strokePath()
    }

    private func drawCaption(_ ctx: CGContext, _ c: Caption, y: CGFloat, h: CGFloat) {
        let x0 = x(c.start), x1 = x(c.start + c.duration)
        guard x1 > headerWidth, x0 < bounds.width else { return }
        let r = CGRect(x: x0, y: y + 3, width: max(3, x1 - x0 - 1), height: h - 6)
        ctx.setFillColor(UIColor.systemTeal.withAlphaComponent(0.6).cgColor)
        ctx.addPath(UIBezierPath(roundedRect: r, cornerRadius: 4).cgPath)
        ctx.fillPath()
        if r.width > 24 {
            (c.text as NSString).draw(in: r.insetBy(dx: 4, dy: 3), withAttributes: [.font: UIFont.systemFont(ofSize: 10, weight: .medium), .foregroundColor: UIColor.white])
        }
    }

    private func drawHeader(_ ctx: CGContext, _ row: Row, y: CGFloat) {
        let r = CGRect(x: 0, y: y, width: headerWidth, height: row.h)
        ctx.setFillColor(UIColor(white: 0.16, alpha: 1).cgColor)
        ctx.fill(r)
        ctx.setFillColor(UIColor(white: 0, alpha: 0.4).cgColor)
        ctx.fill(CGRect(x: 0, y: r.maxY - 0.5, width: headerWidth, height: 0.5))
        let name: String
        var targeted = false, locked = false, muted = false, solo = false, enabled = true
        if let t = row.track {
            name = t.label
            targeted = t.targeted
            locked = t.locked
            muted = t.muted
            solo = t.solo
            enabled = t.enabled
        } else if let c = row.captions {
            name = "C"
            locked = c.locked
            enabled = c.enabled
        } else {
            name = ""
        }
        for (id, rect) in headerButtons(row) {
            let symbol: String
            var tint = UIColor(white: 0.75, alpha: 1)
            switch id {
            case "target":
                symbol = targeted ? "\(row.kind == .audio ? "speaker" : "rectangle").fill" : (row.kind == .audio ? "speaker" : "rectangle")
                if targeted { tint = .systemBlue }
            case "lock":
                symbol = locked ? "lock.fill" : "lock.open"
                if locked { tint = .systemOrange }
            case "output":
                symbol = enabled ? "eye" : "eye.slash"
            case "mute":
                symbol = muted ? "m.square.fill" : "m.square"
                if muted { tint = .systemGreen }
            case "solo":
                symbol = solo ? "s.square.fill" : "s.square"
                if solo { tint = .systemYellow }
            default:
                continue
            }
            if let img = UIImage(systemName: symbol, withConfiguration: UIImage.SymbolConfiguration(pointSize: 13, weight: .medium))?.withTintColor(tint, renderingMode: .alwaysOriginal) {
                img.draw(in: CGRect(x: rect.midX - img.size.width / 2, y: rect.midY - img.size.height / 2, width: img.size.width, height: img.size.height))
            }
        }
        (name as NSString).draw(at: CGPoint(x: 32, y: y + row.h / 2 - 8), withAttributes: [.font: UIFont.monospacedSystemFont(ofSize: 12, weight: .bold), .foregroundColor: UIColor.white])
    }

    private func drawRuler(_ ctx: CGContext) {
        let r = CGRect(x: 0, y: 0, width: bounds.width, height: rulerHeight)
        ctx.setFillColor(UIColor(white: 0.14, alpha: 1).cgColor)
        ctx.fill(r)
        if let i = state.markIn ?? (state.markOut != nil ? 0 : nil) {
            let o = state.markOut ?? state.duration
            ctx.setFillColor(UIColor.systemBlue.withAlphaComponent(0.3).cgColor)
            ctx.fill(CGRect(x: max(headerWidth, x(i)), y: rulerHeight - 8, width: max(0, x(o) - max(headerWidth, x(i))), height: 8))
        }
        let steps: [Double] = [1.0 / 30, 0.2, 0.5, 1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 1800]
        let step = steps.first { CGFloat($0) * pps >= 70 } ?? 3600
        let first = (Double((headerWidth - headerWidth + scrollX) / pps) / step).rounded(.down) * step
        var s = first
        let attrs: [NSAttributedString.Key: Any] = [.font: UIFont.monospacedDigitSystemFont(ofSize: 10, weight: .regular), .foregroundColor: UIColor(white: 0.7, alpha: 1)]
        ctx.setStrokeColor(UIColor(white: 0.45, alpha: 1).cgColor)
        ctx.setLineWidth(1)
        while true {
            let px = x(Ticks.from(seconds: s))
            if px > bounds.width { break }
            if px >= headerWidth {
                ctx.move(to: CGPoint(x: px, y: rulerHeight - 10))
                ctx.addLine(to: CGPoint(x: px, y: rulerHeight))
                (Ticks.timecode(Ticks.from(seconds: s), fps: state.fps) as NSString).draw(at: CGPoint(x: px + 3, y: 3), withAttributes: attrs)
            }
            s += step
        }
        ctx.strokePath()
        for m in state.markers {
            let px = x(m.start)
            guard px >= headerWidth, px <= bounds.width else { continue }
            ctx.setFillColor(UIColor(Color(hex: m.color, fallback: .green)).cgColor)
            ctx.move(to: CGPoint(x: px - 5, y: rulerHeight - 12))
            ctx.addLine(to: CGPoint(x: px + 5, y: rulerHeight - 12))
            ctx.addLine(to: CGPoint(x: px, y: rulerHeight - 4))
            ctx.fillPath()
        }
        ctx.setFillColor(UIColor(white: 0.16, alpha: 1).cgColor)
        ctx.fill(CGRect(x: 0, y: 0, width: headerWidth, height: rulerHeight))
        (Ticks.timecode(playhead, fps: state.fps) as NSString).draw(at: CGPoint(x: 8, y: 8), withAttributes: [.font: UIFont.monospacedDigitSystemFont(ofSize: 11, weight: .semibold), .foregroundColor: UIColor.systemYellow])
    }

    private func drawDragGuide(_ ctx: CGContext) {
        guard dragDelta != 0 else { return }
        let label = (dragDelta > 0 ? "+" : "−") + Ticks.timecode(abs(dragDelta), fps: state.fps)
        let attrs: [NSAttributedString.Key: Any] = [.font: UIFont.monospacedDigitSystemFont(ofSize: 12, weight: .bold), .foregroundColor: UIColor.white, .backgroundColor: UIColor(white: 0, alpha: 0.7)]
        (label as NSString).draw(at: CGPoint(x: headerWidth + 8, y: rulerHeight + 4), withAttributes: attrs)
    }

    private func scheduleRefresh() {
        guard !refreshScheduled else { return }
        refreshScheduled = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { [weak self] in
            self?.refreshScheduled = false
            self?.setNeedsDisplay()
        }
    }

    /// Forget drawn thumbnails and waveforms (another project opened).
    func clearCaches() {
        thumbs.removeAll()
        peaks.removeAll()
        setNeedsDisplay()
    }

    // MARK: gestures

    @objc private func onTap(_ g: UITapGestureRecognizer) {
        guard let model else { return }
        let p = g.location(in: self)
        let add = g.modifierFlags.contains(.shift) || g.modifierFlags.contains(.command)
        switch hit(p) {
        case .ruler:
            model.setPlayhead(frameSnap(time(p.x)))
            playhead = model.poll.playhead
        case .header(let row, let button):
            headerAction(row, button)
        case .clip(_, let c, _):
            if tool == .razor {
                model.run("timeline.razor", ["time": frameSnap(time(p.x)), "clip": c.id])
            } else {
                model.run("timeline.select", ["clips": [c.id], "add": add, "toggle": add])
            }
        case .caption(let c):
            model.run("captions.select", ["captions": [c.id], "add": add])
        case .empty(let row):
            if tool == .razor, row?.track != nil {
                model.run("sequence.addEditAllTracks", ["time": frameSnap(time(p.x))])
            } else {
                model.run("edit.deselectAll")
            }
        }
    }

    @objc private func onDoubleTap(_ g: UITapGestureRecognizer) {
        guard let model else { return }
        if case .clip(_, let c, _) = hit(g.location(in: self)) {
            model.run("source.open", ["clip": c.id])
        }
    }

    private func headerAction(_ row: Row, _ button: String) {
        guard let model else { return }
        if let t = row.track {
            switch button {
            case "target": model.run("timeline.setTargeting", ["track": t.id, "targeted": !t.targeted])
            case "lock": model.run("timeline.setTrack", ["track": t.id, "locked": !t.locked])
            case "output": model.run("timeline.setTrack", ["track": t.id, "enabled": !t.enabled])
            case "mute": model.run("timeline.setTrack", ["track": t.id, "muted": !t.muted])
            case "solo": model.run("timeline.setTrack", ["track": t.id, "solo": !t.solo])
            default: break
            }
        } else if let c = row.captions {
            switch button {
            case "lock": model.run("captions.setTrack", ["track": c.id, "locked": !c.locked])
            case "output": model.run("captions.setTrack", ["track": c.id, "enabled": !c.enabled])
            default: break
            }
        }
    }

    override func gestureRecognizerShouldBegin(_ g: UIGestureRecognizer) -> Bool { true }

    @objc private func onPan(_ g: UIPanGestureRecognizer) {
        guard let model else { return }
        let p = g.location(in: self)
        let tr = g.translation(in: self)
        switch g.state {
        case .began:
            let start = CGPoint(x: p.x - tr.x, y: p.y - tr.y)
            dragDelta = 0
            dragRowY = nil
            switch hit(start) {
            case .ruler:
                drag = .scrub
            case .clip(let row, let c, let edge):
                guard let track = row.track, !track.locked else {
                    drag = .pan(scrollX, scrollY)
                    break
                }
                drag = beginClipDrag(c, track: track, edge: edge)
                if case .move = drag, !state.selection.contains(c.id) {
                    model.run("timeline.select", ["clips": [c.id], "add": false, "toggle": false])
                }
            default:
                drag = .pan(scrollX, scrollY)
            }
            fallthrough
        case .changed:
            switch drag {
            case .scrub:
                let t = frameSnap(time(p.x))
                model.setPlayhead(t)
                playhead = t
            case .pan(let sx, let sy):
                scrollX = max(0, sx - tr.x)
                scrollY = sy - tr.y
                clampScroll()
                setNeedsDisplay()
                updatePlayhead()
            case .none:
                break
            default:
                dragDelta = snapped(frameSnap(ticks(points: tr.x)))
                if case .move = drag { dragRowY = p.y - 20 }
                setNeedsDisplay()
            }
        case .ended:
            commitDrag(at: p)
            drag = .none
            dragDelta = 0
            dragRowY = nil
            setNeedsDisplay()
        case .cancelled, .failed:
            drag = .none
            dragDelta = 0
            setNeedsDisplay()
        default:
            break
        }
    }

    private func beginClipDrag(_ c: TimelineClip, track: TimelineTrack, edge: String?) -> Drag {
        switch (tool, edge) {
        case (.slip, _): return .slip(c)
        case (.slide, _): return .slide(c)
        case (.rateStretch, let e?): return .rateStretch(c, e)
        case (.roll, let e?):
            // the neighbour on the other side of this edit point
            if e == "out", let right = track.clips.first(where: { $0.start == c.end }) { return .roll(c.id, right.id) }
            if e == "in", let left = track.clips.first(where: { $0.end == c.start }) { return .roll(left.id, c.id) }
            return .trim(c, e, "regular")
        case (.ripple, let e?): return .trim(c, e, "ripple")
        case (_, let e?): return .trim(c, e, "regular")
        default: return .move(c, track)
        }
    }

    /// Snap the moving edge to clip edges, markers, the marks and the playhead within 10 points.
    private func snapped(_ delta: Int64) -> Int64 {
        guard state.snapping else { return delta }
        let threshold = ticks(points: 10)
        var edges: [Int64] = []
        var exclude: Set<Int> = []
        switch drag {
        case .move(let c, _):
            edges = [c.start + delta, c.end + delta]
            exclude = state.selection.union([c.id])
        case .trim(let c, let e, _), .rateStretch(let c, let e):
            edges = [e == "in" ? c.start + delta : c.end + delta]
            exclude = [c.id]
        case .slide(let c):
            edges = [c.start + delta, c.end + delta]
            exclude = [c.id]
        default:
            return delta
        }
        let points = state.snapPoints(playhead: playhead, excluding: exclude)
        var best: Int64?
        for e in edges {
            for p in points where abs(p - e) <= threshold {
                let adjust = p - e
                if best == nil || abs(adjust) < abs(best!) { best = adjust }
            }
        }
        return delta + (best ?? 0)
    }

    private func commitDrag(at p: CGPoint) {
        guard let model, dragDelta != 0 || isMove else { return }
        switch drag {
        case .move(let c, let track):
            var targetTrack = track.id
            if let row = rowAt(p.y), let t = row.track, t.kind == track.kind, !t.locked { targetTrack = t.id }
            guard dragDelta != 0 || targetTrack != track.id else { return }
            var moves: [[String: Any]] = [["clip": c.id, "track": targetTrack, "time": max(0, c.start + dragDelta)]]
            for id in state.selection where id != c.id {
                if let (t, other) = state.clip(id) { moves.append(["clip": other.id, "track": t.id, "time": max(0, other.start + dragDelta)]) }
            }
            model.run("timeline.move", ["moves": moves, "insert": false])
        case .trim(let c, let edge, let mode):
            model.run("timeline.trim", ["clip": c.id, "edge": edge, "mode": mode, "delta": dragDelta])
        case .rateStretch(let c, let edge):
            model.run("timeline.rateStretch", ["clip": c.id, "edge": edge, "delta": dragDelta])
        case .roll(let left, let right):
            model.run("timeline.roll", ["left": left, "right": right, "delta": dragDelta])
        case .slip(let c):
            // dragging right shows earlier media, as a slip does
            model.run("timeline.slip", ["clip": c.id, "delta": -dragDelta])
        case .slide(let c):
            model.run("timeline.slide", ["clip": c.id, "delta": dragDelta])
        default:
            break
        }
    }

    private var isMove: Bool {
        if case .move = drag { return true }
        return false
    }

    @objc private func onScroll(_ g: UIPanGestureRecognizer) {
        let d = g.translation(in: self)
        g.setTranslation(.zero, in: self)
        scrollX = max(0, scrollX - d.x)
        scrollY -= d.y
        clampScroll()
        setNeedsDisplay()
        updatePlayhead()
    }

    @objc private func onPinch(_ g: UIPinchGestureRecognizer) {
        guard g.state == .changed || g.state == .ended else { return }
        zoom(by: g.scale, around: g.location(in: self).x)
        g.scale = 1
    }

    // MARK: context menu

    func contextMenuInteraction(_ interaction: UIContextMenuInteraction, configurationForMenuAtLocation location: CGPoint) -> UIContextMenuConfiguration? {
        guard let model else { return nil }
        let at = frameSnap(time(location.x))
        switch hit(location) {
        case .clip(_, let c, _):
            if !state.selection.contains(c.id) { model.run("timeline.select", ["clips": [c.id], "add": false, "toggle": false]) }
            return UIContextMenuConfiguration(actionProvider: { _ in self.clipMenu(c, at: at) })
        case .empty(let row) where row?.track != nil:
            return UIContextMenuConfiguration(actionProvider: { _ in
                UIMenu(children: [
                    UIAction(title: "Paste", image: UIImage(systemName: "doc.on.clipboard")) { _ in model.run("edit.paste") },
                    UIAction(title: "Close Gap", image: UIImage(systemName: "arrow.right.and.line.vertical.and.arrow.left")) { _ in model.run("sequence.closeGap", ["track": row!.track!.id, "time": at]) },
                    UIAction(title: "Add Marker Here", image: UIImage(systemName: "bookmark")) { _ in model.run("markers.add", ["target": "program", "time": at]) },
                    UIAction(title: "Adjustment Layer Here", image: UIImage(systemName: "slider.horizontal.3")) { _ in
                        model.setPlayhead(at)
                        model.addAdjustmentLayer()
                    },
                ])
            })
        default:
            return nil
        }
    }

    private func clipMenu(_ c: TimelineClip, at: Int64) -> UIMenu {
        guard let model else { return UIMenu() }
        let edit = UIMenu(options: .displayInline, children: [
            UIAction(title: "Cut", image: UIImage(systemName: "scissors")) { _ in model.run("edit.cut") },
            UIAction(title: "Copy", image: UIImage(systemName: "doc.on.doc")) { _ in model.run("edit.copy") },
            UIAction(title: "Delete", image: UIImage(systemName: "trash")) { _ in model.run("edit.clear") },
            UIAction(title: "Ripple Delete", image: UIImage(systemName: "delete.left"), attributes: .destructive) { _ in model.run("edit.rippleDelete") },
        ])
        let clip = UIMenu(title: "Clip", children: [
            UIAction(title: c.enabled ? "Disable" : "Enable", image: UIImage(systemName: c.enabled ? "eye.slash" : "eye")) { _ in model.run("clip.enable") },
            UIAction(title: c.link != nil ? "Unlink" : "Link", image: UIImage(systemName: "link")) { _ in model.run("clip.link") },
            UIAction(title: "Split Here", image: UIImage(systemName: "scissors")) { _ in model.run("timeline.razor", ["time": at, "clip": c.id]) },
            UIAction(title: "Add Frame Hold", image: UIImage(systemName: "pause.rectangle")) { _ in model.run("clip.frameHold", ["time": at]) },
            UIAction(title: "Nest…", image: UIImage(systemName: "square.stack.3d.up")) { _ in model.run("clip.nest", ["name": "Nested \(c.name)"]) },
            UIAction(title: "Reveal in Project", image: UIImage(systemName: "folder")) { _ in model.run("clip.revealInProject", ["clip": c.id]) },
        ])
        let speed = UIMenu(title: "Speed", image: UIImage(systemName: "speedometer"), children: [50, 75, 100, 150, 200, 400].map { pct in
            UIAction(title: "\(pct)%", state: Int(c.speed * 100) == pct ? .on : .off) { _ in model.run("clip.speedDuration", ["speed": pct, "ripple": true]) }
        } + [
            UIAction(title: "Reverse") { _ in model.run("clip.speedDuration", ["speed": Int(c.speed * 100), "reverse": true, "ripple": false]) },
            UIAction(title: "Optical Flow") { _ in model.run("clip.timeInterpolation.opticalFlow") },
            UIAction(title: "Frame Blending") { _ in model.run("clip.timeInterpolation.frameBlending") },
        ])
        let fx = UIMenu(title: "Effects", image: UIImage(systemName: "sparkles"), children: [
            UIAction(title: "Stabilize", image: UIImage(systemName: "camera.metering.center.weighted")) { _ in model.call("stabilize") },
            UIAction(title: "Add Color Grading", image: UIImage(systemName: "circle.lefthalf.filled")) { _ in model.run("effects.apply", ["effect": "lumetri"]) },
            UIAction(title: "Default Transitions", image: UIImage(systemName: "square.on.square")) { _ in model.run("sequence.applyDefaultTransitionsToSelection") },
            UIAction(title: "Scene Edit Detection", image: UIImage(systemName: "rectangle.split.3x1")) { _ in model.run("clip.sceneEditDetection", ["applyCuts": true]) },
            UIAction(title: "Remove Effects", image: UIImage(systemName: "xmark.circle")) { _ in model.run("edit.removeAttributes", ["motion": false, "opacity": false, "volume": false]) },
        ])
        let sync = UIMenu(title: "Sync", image: UIImage(systemName: "waveform.path.ecg"), children: [
            UIAction(title: "Synchronize by Audio") { _ in model.run("clip.synchronize", ["method": "audio", "reference": c.id]) },
            UIAction(title: "Synchronize by Timecode") { _ in model.run("clip.synchronize", ["method": "timecode", "reference": c.id]) },
            UIAction(title: "Synchronize by In Points") { _ in model.run("clip.synchronize", ["method": "in", "reference": c.id]) },
        ])
        var media: [UIMenuElement] = []
        if c.kind == "video" || c.kind == "audio" {
            media.append(UIAction(title: "Create Proxy", image: UIImage(systemName: "p.square")) { _ in model.createProxies([c.item]) })
        }
        if c.kind == "multicam" {
            media.append(UIMenu(title: "Camera", image: UIImage(systemName: "video"), children: (1...9).map { cam in
                UIAction(title: "Camera \(cam)", state: (c.multicamAngle ?? -1) == cam - 1 ? .on : .off) { _ in model.run("multicam.switchAngle", ["camera": cam, "clips": [c.id]]) }
            }))
            media.append(UIAction(title: "Flatten Multi-Camera") { _ in model.run("clip.multicamFlatten") })
        }
        return UIMenu(children: [edit, clip, speed, fx, sync] + media)
    }
}

/// The timeline in SwiftUI: the canvas, with the playhead following playback.
struct TimelineHost: UIViewRepresentable {
    @Environment(AppModel.self) private var model
    var zoomCommand: ZoomCommand?

    enum ZoomCommand: Equatable {
        case zoomIn(Int), zoomOut(Int), fit(Int)
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    @MainActor final class Coordinator: NSObject {
        weak var canvas: TimelineCanvas?
        var link: CADisplayLink?
        weak var model: AppModel?
        var lastZoom: ZoomCommand?
        var lastEpoch = -1

        @objc func tick() {
            guard let canvas, let model else { return }
            if let t = model.engine.playerTime {
                canvas.follow(t)
            } else if canvas.playhead != model.poll.playhead {
                canvas.playhead = model.poll.playhead
            }
        }
    }

    func makeUIView(context: Context) -> TimelineCanvas {
        let v = TimelineCanvas(frame: .zero)
        v.model = model
        v.engine = model.engine
        context.coordinator.canvas = v
        context.coordinator.model = model
        let link = CADisplayLink(target: context.coordinator, selector: #selector(Coordinator.tick))
        link.preferredFrameRateRange = CAFrameRateRange(minimum: 30, maximum: 120, preferred: 60)
        link.add(to: .main, forMode: .common)
        context.coordinator.link = link
        return v
    }

    func updateUIView(_ v: TimelineCanvas, context: Context) {
        v.tool = model.tool
        if context.coordinator.lastEpoch != model.poll.epoch {
            context.coordinator.lastEpoch = model.poll.epoch
            v.clearCaches()
        }
        v.state = model.timeline ?? TimelineState()
        if model.engine.playerTime == nil { v.playhead = model.poll.playhead }
        if let z = zoomCommand, z != context.coordinator.lastZoom {
            context.coordinator.lastZoom = z
            switch z {
            case .zoomIn: v.zoom(by: 1.6)
            case .zoomOut: v.zoom(by: 1 / 1.6)
            case .fit: v.zoomToFit()
            }
        }
    }

    static func dismantleUIView(_ v: TimelineCanvas, coordinator: Coordinator) {
        coordinator.link?.invalidate()
    }
}
