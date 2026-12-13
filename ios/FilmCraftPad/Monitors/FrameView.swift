import MetalKit
import SwiftUI

/// Draws the frames a monitor view gets from the engine. The engine renders (on the GPU through
/// Metal, or on the CPU) into RGBA8; each new picture is copied into one of three textures in
/// turn, so the copy never touches a texture the GPU may still be drawing.
final class FrameRenderer: NSObject, MTKViewDelegate {
    let device: MTLDevice
    private let queue: MTLCommandQueue
    private let pipeline: MTLRenderPipelineState
    private let sampler: MTLSamplerState
    private var textures: [MTLTexture?] = [nil, nil, nil]
    private var current = -1
    private var lastID: UInt64 = 0
    private(set) var frameSize: CGSize = .zero
    /// Asks the engine for the frame to show now.
    var fetch: () -> EngineFrame? = { nil }
    /// Told the size and time of each new picture shown.
    var onFrame: ((CGSize, Int64) -> Void)?

    init?(view: MTKView) {
        guard let device = MTLCreateSystemDefaultDevice(),
              let queue = device.makeCommandQueue(),
              let library = device.makeDefaultLibrary(),
              let vf = library.makeFunction(name: "frame_vertex"),
              let ff = library.makeFunction(name: "frame_fragment")
        else { return nil }
        let desc = MTLRenderPipelineDescriptor()
        desc.vertexFunction = vf
        desc.fragmentFunction = ff
        desc.colorAttachments[0].pixelFormat = .bgra8Unorm
        guard let pipeline = try? device.makeRenderPipelineState(descriptor: desc) else { return nil }
        let sd = MTLSamplerDescriptor()
        sd.minFilter = .linear
        sd.magFilter = .linear
        guard let sampler = device.makeSamplerState(descriptor: sd) else { return nil }
        self.device = device
        self.queue = queue
        self.pipeline = pipeline
        self.sampler = sampler
        super.init()
        view.device = device
        view.colorPixelFormat = .bgra8Unorm
        view.clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 1)
        view.framebufferOnly = true
        view.delegate = self
    }

    private func upload(_ f: EngineFrame) {
        guard let pixels = f.pixels, f.width > 0, f.height > 0 else { return }
        let next = (current + 1) % 3
        if textures[next] == nil || textures[next]?.width != f.width || textures[next]?.height != f.height {
            let d = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .rgba8Unorm, width: f.width, height: f.height, mipmapped: false)
            d.usage = .shaderRead
            d.storageMode = .shared
            textures[next] = device.makeTexture(descriptor: d)
        }
        guard let texture = textures[next] else { return }
        texture.replace(region: MTLRegionMake2D(0, 0, f.width, f.height), mipmapLevel: 0, withBytes: pixels, bytesPerRow: f.width * 4)
        current = next
        frameSize = CGSize(width: f.width, height: f.height)
        onFrame?(frameSize, f.time)
    }

    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {}

    func draw(in view: MTKView) {
        if let f = fetch(), f.id != lastID {
            lastID = f.id
            upload(f)
        }
        guard let pass = view.currentRenderPassDescriptor, let drawable = view.currentDrawable,
              let cb = queue.makeCommandBuffer(), let enc = cb.makeRenderCommandEncoder(descriptor: pass)
        else { return }
        if current >= 0, let texture = textures[current], frameSize.width > 0, frameSize.height > 0 {
            let vw = max(view.drawableSize.width, 1)
            let vh = max(view.drawableSize.height, 1)
            let fa = frameSize.width / frameSize.height
            let va = vw / vh
            var scale = fa > va ? SIMD2<Float>(1, Float(va / fa)) : SIMD2<Float>(Float(fa / va), 1)
            enc.setRenderPipelineState(pipeline)
            enc.setVertexBytes(&scale, length: MemoryLayout<SIMD2<Float>>.stride, index: 0)
            enc.setFragmentTexture(texture, index: 0)
            enc.setFragmentSamplerState(sampler, index: 0)
            enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        }
        enc.endEncoding()
        cb.present(drawable)
        cb.commit()
    }
}

/// A Metal view showing one of the engine's monitor views (`program`, `source`, `multicam`).
struct FrameView: UIViewRepresentable {
    let engine: Engine
    let request: [String: Any]
    var fps: Int = 60
    var onFrame: ((CGSize, Int64) -> Void)? = nil

    func makeCoordinator() -> Coordinator { Coordinator() }

    final class Coordinator {
        var renderer: FrameRenderer?
    }

    func makeUIView(context: Context) -> MTKView {
        let view = MTKView()
        view.isPaused = false
        view.enableSetNeedsDisplay = false
        view.preferredFramesPerSecond = fps
        view.backgroundColor = .black
        let r = FrameRenderer(view: view)
        context.coordinator.renderer = r
        configure(r)
        return view
    }

    func updateUIView(_ view: MTKView, context: Context) {
        view.preferredFramesPerSecond = fps
        configure(context.coordinator.renderer)
    }

    private func configure(_ r: FrameRenderer?) {
        let engine = self.engine
        let request = self.request
        r?.fetch = { engine.frame(request) }
        r?.onFrame = onFrame
    }
}
