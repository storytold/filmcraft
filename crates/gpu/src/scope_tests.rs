use filmcraft_scopes::{self as sc, Matrix, ParadeType, Params, ScopeKind, Signal, WaveformType};

use crate::scope_signal::SignalTexture;
use crate::scopes::{GpuScopes, ScopeSettings, ScopeTexture};

fn pixels(device: &wgpu::Device, queue: &wgpu::Queue, output: &ScopeTexture) -> Vec<u8> {
    let t = &output.texture;
    let (width, height) = (t.width(), t.height());
    let pitch = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scope test readback"),
        size: u64::from(pitch) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        t.as_image_copy(),
        wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(pitch), rows_per_image: None } },
        t.size(),
    );
    queue.submit([encoder.finish()]);
    buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).expect("GPU readback completed");
    buffer.slice(..).get_mapped_range().expect("scope pixels").chunks_exact(pitch as usize).flat_map(|row| row[..width as usize * 4].iter().copied()).collect()
}

const R: [f32; 3] = [1.0, 0.16, 0.16];
const G: [f32; 3] = [0.16, 1.0, 0.16];
const B: [f32; 3] = [0.3, 0.38, 1.0];

fn cpu_image(signal: &Signal, settings: ScopeSettings) -> Vec<u8> {
    let mapped;
    let signal = if settings.sdr_to_pq && !matches!(settings.kind, ScopeKind::VectorscopeYuv | ScopeKind::VectorscopeHls) {
        mapped = signal.map(|rgb| rgb.map(sc::sdr_to_pq));
        &mapped
    } else {
        signal
    };
    let p = &settings.params;
    let gain = settings.gain;
    match settings.kind {
        ScopeKind::VectorscopeYuv | ScopeKind::VectorscopeHls => {
            let v = if settings.kind == ScopeKind::VectorscopeYuv { sc::vectorscope_yuv(signal, p) } else { sc::vectorscope_hls(signal, p) };
            sc::paint::vectorscope(&v, [0.85; 3], gain, true).2
        }
        ScopeKind::Histogram => {
            let h = sc::histogram(signal, p);
            let max = h.r.iter().chain(&h.g).chain(&h.b).copied().max().unwrap().max(1) as f32;
            let mut out = Vec::new();
            for row in (0..256).rev() {
                for x in 0..256 {
                    let mut rgb = [0f32; 3];
                    for (count, color) in [(h.r[row], R), (h.g[row], G), (h.b[row], B)] {
                        if x < ((count as f32 / max).sqrt() * 256.).round() as usize {
                            for k in 0..3 {
                                rgb[k] += color[k];
                            }
                        }
                    }
                    let rgb = rgb.map(|c| ((c * 0.75 * gain).min(1.) * 255.) as u8);
                    out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], *rgb.iter().max().unwrap()]);
                }
            }
            out
        }
        ScopeKind::Waveform | ScopeKind::Parade => {
            let w = if settings.kind == ScopeKind::Waveform { sc::waveform(signal, settings.waveform, p) } else { sc::parade(signal, settings.parade, p) };
            let reference = sc::paint::waveform_reference(w.per_column);
            let layers: Vec<_> = w
                .traces
                .iter()
                .map(|g| {
                    let color = match g.name {
                        "R" => R,
                        "G" => G,
                        "B" | "Cb" | "C" => B,
                        "Cr" => [1., 0.45, 0.45],
                        "Y" if settings.kind == ScopeKind::Waveform && settings.waveform != WaveformType::Luma => [0.55, 1., 0.7],
                        _ => [0.85; 3],
                    };
                    (g, color)
                })
                .collect();
            if settings.kind == ScopeKind::Waveform {
                return sc::paint::grids(&layers, reference, gain).2;
            }
            let gap = (signal.w / 24).max(2);
            let width = signal.w * layers.len() + gap * (layers.len() - 1);
            let mut out = vec![0; width * p.rows * 4];
            for (i, layer) in layers.iter().enumerate() {
                let (_, _, image) = sc::paint::grids(std::slice::from_ref(layer), reference, gain);
                for (row, src) in image.chunks_exact(signal.w * 4).enumerate() {
                    let offset = (row * width + i * (signal.w + gap)) * 4;
                    out[offset..offset + src.len()].copy_from_slice(src);
                }
            }
            out
        }
    }
}

#[test]
fn live_scope_textures_match_the_cpu_traces_when_frames_and_settings_change() {
    let Some((device, queue)) = crate::blend_tests::device() else {
        return;
    };
    let mut stage = GpuScopes::new(&device).expect("compute capable adapter");
    let mut upload = SignalTexture::default();
    let mut output = None;
    // Unequal dimensions, mixed levels, and out-of-range code values exercise orientation,
    // unclamped traces, histogram bar lengths, HDR mapping and clearing the previous frame.
    let colors = [[0.17, 0.71, 0.24], [0.04, 0.12, 0.81], [1.08, 0.58, 0.02], [-0.07, 0.34, 0.64]];
    for shifted in [false, true] {
        let signal = Signal::from_fn(49, 17, |x, y| colors[((x / 6) + y / 5 + usize::from(shifted)) % 4]);
        let view = upload.upload(&device, &queue, &signal).unwrap();
        let settings = ScopeSettings {
            kind: ScopeKind::Waveform,
            waveform: WaveformType::Rgb,
            parade: ParadeType::Rgb,
            params: Params { matrix: if shifted { Matrix::Bt601 } else { Matrix::Bt709 }, clamp: !shifted, rows: 96, vector_size: 129 },
            gain: if shifted { 0.55 } else { 1.0 },
            sdr_to_pq: shifted,
        };
        let cases = WaveformType::ALL
            .map(|waveform| ScopeSettings { waveform, ..settings })
            .into_iter()
            .chain(ParadeType::ALL.map(|parade| ScopeSettings { kind: ScopeKind::Parade, parade, ..settings }))
            .chain([ScopeKind::Histogram, ScopeKind::VectorscopeYuv, ScopeKind::VectorscopeHls].map(|kind| ScopeSettings { kind, ..settings }));
        for s in cases {
            assert!(stage.render(&device, &queue, view, (49, 17), s, &mut output));
            let actual = pixels(&device, &queue, output.as_ref().unwrap());
            let expected = cpu_image(&signal, s);
            assert_eq!(actual.len(), expected.len(), "{s:?}");
            let worst = actual.iter().zip(&expected).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(worst <= 1, "{s:?}, maximum channel difference {worst}");
        }
    }
}
