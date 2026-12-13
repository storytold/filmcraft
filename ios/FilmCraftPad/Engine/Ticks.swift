import Foundation

/// FilmCraft's time base: 254 016 000 000 ticks per second, exact for every common frame and
/// sample rate.
enum Ticks {
    static let perSecond: Int64 = 254_016_000_000

    static func seconds(_ t: Int64) -> Double { Double(t) / Double(perSecond) }
    static func from(seconds s: Double) -> Int64 { Int64((s * Double(perSecond)).rounded()) }

    /// SMPTE-style timecode (non-drop) at `fps`.
    static func timecode(_ t: Int64, fps: Double) -> String {
        let fps = fps > 0 ? fps : 30
        let base = Int(fps.rounded())
        let frames = Int((seconds(max(0, t)) * fps).rounded(.down))
        let f = frames % max(base, 1)
        let totalSeconds = frames / max(base, 1)
        let s = totalSeconds % 60
        let m = (totalSeconds / 60) % 60
        let h = totalSeconds / 3600
        return String(format: "%02d:%02d:%02d:%02d", h, m, s, f)
    }

    /// A short duration label: "4.5s", "1:02".
    static func short(_ t: Int64) -> String {
        let s = seconds(t)
        if s < 60 { return String(format: "%.1fs", s) }
        return String(format: "%d:%02d", Int(s) / 60, Int(s) % 60)
    }
}
