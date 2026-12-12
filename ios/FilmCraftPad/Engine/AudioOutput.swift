import AVFoundation
import Foundation

/// Plays what the engine mixes. The engine mixes ahead of the device on its own thread; the render
/// block below only copies samples out of its ring (`fc_audio_render` is real-time safe), then
/// de-interleaves them for AVAudioEngine.
final class AudioOutput {
    private let engine = AVAudioEngine()
    private var source: AVAudioSourceNode?
    private let handle: OpaquePointer
    /// Interleaved scratch the render block fills (allocated once, never on the audio thread).
    private let scratch: UnsafeMutablePointer<Float>
    private let scratchFrames = 8192
    private var channels: AVAudioChannelCount = 2
    /// The rate the source node renders at (the engine mixes at it).
    private var nodeRate: Double = 48_000
    private var observers: [NSObjectProtocol] = []

    init(handle: OpaquePointer) {
        self.handle = handle
        scratch = UnsafeMutablePointer<Float>.allocate(capacity: 8192 * 8)
        scratch.initialize(repeating: 0, count: 8192 * 8)
        let session = AVAudioSession.sharedInstance()
        try? session.setCategory(.playback, mode: .moviePlayback, options: [])
        try? session.setActive(true)
        observers.append(NotificationCenter.default.addObserver(forName: .AVAudioEngineConfigurationChange, object: engine, queue: .main) { [weak self] _ in
            self?.restart()
        })
        observers.append(NotificationCenter.default.addObserver(forName: AVAudioSession.routeChangeNotification, object: nil, queue: .main) { [weak self] _ in
            self?.configureEngineFormat()
        })
        start()
    }

    deinit {
        observers.forEach(NotificationCenter.default.removeObserver)
        engine.stop()
        scratch.deallocate()
    }

    private func start() {
        let hw = engine.outputNode.inputFormat(forBus: 0)
        let rate = hw.sampleRate > 0 ? hw.sampleRate : 48_000
        channels = min(max(hw.channelCount, 1), 2)
        nodeRate = rate
        guard let format = AVAudioFormat(standardFormatWithSampleRate: rate, channels: channels) else { return }
        let handle = self.handle
        let scratch = self.scratch
        let scratchFrames = self.scratchFrames
        let ch = Int(channels)
        let node = AVAudioSourceNode(format: format) { _, _, frameCount, bufferList -> OSStatus in
            let abl = UnsafeMutableAudioBufferListPointer(bufferList)
            var done = 0
            let total = Int(frameCount)
            while done < total {
                let n = min(total - done, scratchFrames)
                fc_audio_render(handle, scratch, n, UInt32(ch))
                for c in 0..<min(ch, abl.count) {
                    guard let out = abl[c].mData?.assumingMemoryBound(to: Float.self) else { continue }
                    for i in 0..<n { out[done + i] = scratch[i * ch + c] }
                }
                done += n
            }
            return noErr
        }
        source = node
        engine.attach(node)
        engine.connect(node, to: engine.mainMixerNode, format: format)
        do {
            try engine.start()
        } catch {
            NSLog("FilmCraft audio did not start: \(error.localizedDescription)")
        }
        configureEngineFormat()
    }

    /// Tell the engine the device's rate, channels and latency (the picture follows the sound).
    private func configureEngineFormat() {
        let s = AVAudioSession.sharedInstance()
        fc_audio_configure(handle, UInt32(nodeRate), UInt32(channels), s.outputLatency + s.ioBufferDuration)
    }

    private func restart() {
        engine.stop()
        if let source { engine.detach(source) }
        source = nil
        start()
    }
}
