// Modified from upstream egui-wgpu (storytold/egui@c4550042) for FilmCraft HDR display support
// (storytold/egui#101 + Windows DirectComposition / HDR headroom / premultiplied linear sRGB fixes).

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
};

var<private> positions: array<vec2f, 3> = array<vec2f, 3>(
    vec2f(-1.0, -3.0),
    vec2f(-1.0, 1.0),
    vec2f(3.0, 1.0)
);

// meant to be called with 3 vertex indices: 0, 1, 2
// draws one large triangle over the clip space like this:
// (the asterisks represent the clip space bounds)
//-1,1           1,1
// ---------------------------------
// |              *              .
// |              *           .
// |              *        .
// |              *      .
// |              *    .
// |              * .
// |***************
// |            . 1,-1
// |          .
// |       .
// |     .
// |   .
// |.
@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOutput {
    var result: VertexOutput;
    result.position = vec4f(positions[vertex_index], 0.0, 1.0);
    return result;
}

@group(0)
@binding(0)
var r_color: texture_2d<f32>;

// x is SDR white in framebuffer units for scRGB, or in nits for PQ; y selects PQ;
// z forces opaque alpha (1.0) when presenting to a composed non-transparent swapchain.
@group(0) @binding(1) var<uniform> output_params: vec4f;

fn pq(nits: vec3f) -> vec3f {
    let p = pow(clamp(nits / 10000.0, vec3f(0.0), vec3f(1.0)), vec3f(2610.0 / 16384.0));
    return pow((3424.0 / 4096.0 + 2413.0 / 128.0 * p) / (1.0 + 2392.0 / 128.0 * p), vec3f(2523.0 / 32.0));
}

@fragment
fn fs_main(vertex: VertexOutput) -> @location(0) vec4<f32> {
    let rgba = textureLoad(r_color, vec2i(vertex.position.xy), 0);
    let rgb = rgba.rgb * output_params.x;
    let alpha = select(rgba.a, 1.0, output_params.z != 0.0);
    if output_params.y != 0.0 {
        // Linear sRGB to BT.2020, followed by SMPTE ST 2084 after all UI blending.
        let to_2020 = mat3x3f(vec3f(0.627404, 0.069097, 0.016391),
                              vec3f(0.329283, 0.919540, 0.088013),
                              vec3f(0.043313, 0.011362, 0.895595));
        return vec4f(pq(to_2020 * rgb), alpha);
    }
    return vec4f(rgb, alpha);
}
