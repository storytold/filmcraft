#include <metal_stdlib>
using namespace metal;

// The monitors draw the engine's RGBA8 frame as one textured quad, fitted inside the view.

struct FrameOut {
    float4 position [[position]];
    float2 uv;
};

vertex FrameOut frame_vertex(uint vid [[vertex_id]], constant float2 &scale [[buffer(0)]]) {
    const float2 corners[4] = { float2(-1.0, -1.0), float2(1.0, -1.0), float2(-1.0, 1.0), float2(1.0, 1.0) };
    const float2 uvs[4] = { float2(0.0, 1.0), float2(1.0, 1.0), float2(0.0, 0.0), float2(1.0, 0.0) };
    FrameOut o;
    o.position = float4(corners[vid] * scale, 0.0, 1.0);
    o.uv = uvs[vid];
    return o;
}

fragment float4 frame_fragment(FrameOut in [[stage_in]], texture2d<float> frame [[texture(0)]], sampler s [[sampler(0)]]) {
    float4 c = frame.sample(s, in.uv);
    return float4(c.rgb, 1.0);
}
