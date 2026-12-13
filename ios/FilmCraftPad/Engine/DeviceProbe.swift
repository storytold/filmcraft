import CoreMedia
import Foundation
import Metal
import UIKit
import VideoToolbox
import os

/// What the engine needs to know about this iPad to choose its performance profile.
enum DeviceProbe {
    static func info() -> [String: Any] {
        let p = ProcessInfo.processInfo
        return [
            "physicalMemory": p.physicalMemory,
            "availableMemory": availableMemory(),
            "performanceCores": sysctlInt("hw.perflevel0.physicalcpu") ?? max(2, p.activeProcessorCount / 2),
            "efficiencyCores": sysctlInt("hw.perflevel1.physicalcpu") ?? 0,
            "model": modelIdentifier(),
            "lowPowerMode": p.isLowPowerModeEnabled,
            "thermalState": thermalState(),
            "hardwareDecode": [
                "h264": VTIsHardwareDecodeSupported(kCMVideoCodecType_H264),
                "hevc": VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC),
                "prores": VTIsHardwareDecodeSupported(kCMVideoCodecType_AppleProRes422),
                "av1": VTIsHardwareDecodeSupported(kCMVideoCodecType_AV1),
                "vp9": VTIsHardwareDecodeSupported(kCMVideoCodecType_VP9),
            ],
            "maxTextureSide": maxTextureSide(),
            "displayMaxFps": 120,
        ]
    }

    /// The memory this process may still allocate (reflects the increased-memory-limit entitlement).
    static func availableMemory() -> UInt64 {
        UInt64(os_proc_available_memory())
    }

    static func thermalState() -> Int {
        switch ProcessInfo.processInfo.thermalState {
        case .nominal: return 0
        case .fair: return 1
        case .serious: return 2
        case .critical: return 3
        @unknown default: return 1
        }
    }

    static func modelIdentifier() -> String {
        #if targetEnvironment(simulator)
        return ProcessInfo.processInfo.environment["SIMULATOR_MODEL_IDENTIFIER"] ?? "Simulator"
        #else
        var u = utsname()
        uname(&u)
        return withUnsafeBytes(of: &u.machine) { raw in
            String(decoding: raw.prefix { $0 != 0 }, as: UTF8.self)
        }
        #endif
    }

    static func sysctlInt(_ name: String) -> Int? {
        var value: Int32 = 0
        var size = MemoryLayout<Int32>.size
        guard sysctlbyname(name, &value, &size, nil, 0) == 0, value > 0 else { return nil }
        return Int(value)
    }

    static func maxTextureSide() -> Int {
        guard let d = MTLCreateSystemDefaultDevice() else { return 0 }
        // Apple GPU family 7 (M1) and later take 16384-pixel textures.
        return d.supportsFamily(.apple7) ? 16384 : 8192
    }

    /// A readable chip name for the model, where it is an M-series iPad Pro.
    static func chipName(_ model: String) -> String {
        let parts = model.replacingOccurrences(of: "iPad", with: "").split(separator: ",").compactMap { Int($0) }
        guard parts.count == 2 else { return "" }
        switch (parts[0], parts[1]) {
        case (13, 4...11): return "M1"
        case (14, 3...6): return "M2"
        case (16, 3...6): return "M4"
        case (17, 1...4): return "M5"
        default: return ""
        }
    }
}
