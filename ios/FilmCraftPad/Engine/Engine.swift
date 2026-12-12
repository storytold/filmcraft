import CoreGraphics
import Foundation

struct EngineError: LocalizedError {
    let message: String
    var errorDescription: String? { message }
}

/// FilmCraft's engine (Rust, `apps/filmcraft-ios`) behind its C ABI. Every method may be called
/// from any thread: the engine serialises access to the project itself.
final class Engine: @unchecked Sendable {
    private let host: OpaquePointer
    /// The handle the audio render callback uses.
    let audioHandle: OpaquePointer

    init(config: [String: Any]) throws {
        let text = Engine.encode(config)
        var error: UnsafeMutablePointer<CChar>?
        guard let h = fc_host_new(text, &error) else {
            let message = error.map { String(cString: $0) } ?? "The engine did not start."
            if let error { fc_string_free(error) }
            throw EngineError(message: message)
        }
        host = h
        guard let a = fc_audio_new(h) else {
            fc_host_free(h)
            throw EngineError(message: "No audio handle.")
        }
        audioHandle = a
    }

    deinit {
        fc_audio_free(audioHandle)
        fc_host_free(host)
    }

    static func encode(_ params: [String: Any]) -> String {
        guard JSONSerialization.isValidJSONObject(params), let data = try? JSONSerialization.data(withJSONObject: params) else { return "{}" }
        return String(decoding: data, as: UTF8.self)
    }

    private func answer(_ ptr: UnsafeMutablePointer<CChar>?) throws -> JSON {
        guard let ptr else { throw EngineError(message: "No answer from the engine.") }
        defer { fc_string_free(ptr) }
        let reply = JSON.parse(Data(bytes: ptr, count: strlen(ptr)))
        if reply["ok"].bool == true { return reply["result"] }
        throw EngineError(message: reply["error"].string ?? "The engine refused.")
    }

    /// Run an engine command (`timeline.razor`, `file.save`, …).
    @discardableResult
    func execute(_ command: String, _ params: [String: Any] = [:]) throws -> JSON {
        try answer(fc_execute(host, command, Engine.encode(params)))
    }

    /// Call a host method (`poll`, `timeline`, `play`, …).
    @discardableResult
    func call(_ method: String, _ params: [String: Any] = [:]) throws -> JSON {
        try answer(fc_call(host, method, Engine.encode(params)))
    }

    /// The playing time in ticks, nil while stopped.
    var playerTime: Int64? {
        let t = fc_player_time(host)
        return t == Int64.min ? nil : t
    }

    /// The frame a view shows now (nil while it has none).
    func frame(_ request: [String: Any]) -> EngineFrame? {
        guard let f = fc_frame_get(host, Engine.encode(request)) else { return nil }
        return EngineFrame(f)
    }

    /// A video scope of the Program monitor's frame.
    func scope(_ request: [String: Any]) -> CGImage? {
        var w: UInt32 = 0
        var h: UInt32 = 0
        guard let buf = fc_scope(host, Engine.encode(request), &w, &h) else { return nil }
        defer { fc_buffer_free(buf) }
        let len = fc_buffer_len(buf)
        guard w > 0, h > 0, len >= Int(w) * Int(h) * 4, let base = fc_buffer_data(buf) else { return nil }
        return makeImage(bytes: base, width: Int(w), height: Int(h), premultiplied: true)
    }

    /// Waveform peaks (min, max pairs) of an item's audio stream; nil while they are being made.
    func peaks(item: Int, stream: Int = 0) -> [Float]? {
        var count = 0
        guard let buf = fc_peaks(host, UInt64(item), UInt32(stream), &count) else { return nil }
        defer { fc_buffer_free(buf) }
        let len = fc_buffer_len(buf)
        guard let base = fc_buffer_data(buf), len >= count * 8 else { return [] }
        var out = [Float](repeating: 0, count: count * 2)
        out.withUnsafeMutableBytes { dst in
            if let d = dst.baseAddress { memcpy(d, base, count * 8) }
        }
        return out
    }
}

/// A rendered frame, released when this object goes away.
final class EngineFrame {
    let pointer: OpaquePointer
    init(_ p: OpaquePointer) { pointer = p }
    deinit { fc_frame_release(pointer) }

    var width: Int { Int(fc_frame_width(pointer)) }
    var height: Int { Int(fc_frame_height(pointer)) }
    var id: UInt64 { fc_frame_id(pointer) }
    var time: Int64 { fc_frame_time(pointer) }
    var onGPU: Bool { fc_frame_gpu(pointer) != 0 }
    var pixels: UnsafePointer<UInt8>? { fc_frame_pixels(pointer) }

    var image: CGImage? {
        guard let p = pixels, width > 0, height > 0 else { return nil }
        return makeImage(bytes: p, width: width, height: height, premultiplied: false)
    }
}

/// A CGImage copied from RGBA8 rows.
func makeImage(bytes: UnsafePointer<UInt8>, width: Int, height: Int, premultiplied: Bool) -> CGImage? {
    let data = Data(bytes: bytes, count: width * height * 4)
    guard let provider = CGDataProvider(data: data as CFData) else { return nil }
    let alpha: CGImageAlphaInfo = premultiplied ? .premultipliedLast : .noneSkipLast
    return CGImage(
        width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: width * 4,
        space: CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGBitmapInfo(rawValue: alpha.rawValue), provider: provider,
        decode: nil, shouldInterpolate: true, intent: .defaultIntent)
}
