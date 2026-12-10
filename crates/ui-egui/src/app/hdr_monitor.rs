//! GPU HDR monitor presentation callback for `egui-wgpu`.
//!
//! Bridges [`filmcraft_gpu::hdr_present::HdrPresentPipeline`] into egui's render pass via
//! [`eframe::egui_wgpu::CallbackTrait`] so linear premultiplied `Rgba16Float` frames draw directly
//! into an HDR (`Rgba16Float`) render target without 8-bit quantization or sRGB double-conversion.

use std::collections::HashMap;

use eframe::egui_wgpu::{CallbackResources, CallbackTrait, ScreenDescriptor};
use eframe::wgpu;
use filmcraft_gpu::hdr_present::{HdrPresentParams, HdrPresentPipeline};

/// Slot index for the Program monitor primary picture (`2` reserved for Program comparison reference).
pub const SLOT_PROGRAM: u8 = 0;
/// Slot index for the Source monitor primary picture (`3` reserved for Source comparison reference).
pub const SLOT_SOURCE: u8 = 1;

/// Shared GPU resources registered once in `egui_wgpu::Renderer::callback_resources`.
///
/// `slots` is keyed by monitor slot (`0 = Program`, `1 = Source`, `2 = ProgramRef`, `3 = SourceRef`).
pub struct HdrPresentResources {
    pub pipeline: HdrPresentPipeline,
    pub slots: HashMap<u8, (wgpu::Buffer, Option<wgpu::BindGroup>)>,
}

impl HdrPresentResources {
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        Self { pipeline: HdrPresentPipeline::new(device, target_format), slots: HashMap::new() }
    }
}

/// Per-draw callback that presents one linear `Rgba16Float` frame in an egui render pass.
pub struct HdrMonitorCallback {
    slot: u8,
    source_view: wgpu::TextureView,
    rect: egui::Rect,
    params: HdrPresentParams,
}

impl HdrMonitorCallback {
    pub fn new(slot: u8, source_view: wgpu::TextureView, rect: egui::Rect, params: HdrPresentParams) -> Self {
        Self { slot, source_view, rect, params }
    }
}

impl CallbackTrait for HdrMonitorCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen_descriptor: &ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(res) = callback_resources.get_mut::<HdrPresentResources>() else {
            return Vec::new();
        };
        let pipeline = &res.pipeline;
        let (buf, bind_group) = res.slots.entry(self.slot).or_insert_with(|| (pipeline.create_uniform_buffer(device), None));
        let params = HdrPresentParams { rect_px: rect_to_physical_px(self.rect, screen_descriptor.pixels_per_point), ..self.params };
        pipeline.update_uniform_buffer(queue, buf, &params);
        *bind_group = Some(pipeline.create_bind_group(device, &self.source_view, buf));
        Vec::new()
    }

    fn paint(&self, _info: egui::PaintCallbackInfo, render_pass: &mut wgpu::RenderPass<'static>, callback_resources: &CallbackResources) {
        let Some(res) = callback_resources.get::<HdrPresentResources>() else {
            return;
        };
        let Some((_, Some(bg))) = res.slots.get(&self.slot) else {
            return;
        };
        res.pipeline.paint(render_pass, bg);
    }
}

/// Convert an unclipped logical egui `rect` to `[min_x, min_y, width, height]` in physical target
/// pixels for [`HdrPresentParams::rect_px`], preserving negative origins when zoomed or panned past
/// viewport edges so shader UV sampling remains exact.
pub fn rect_to_physical_px(rect: egui::Rect, pixels_per_point: f32) -> [f32; 4] {
    let ppp = if pixels_per_point.is_finite() && pixels_per_point > 0.0 { pixels_per_point } else { 1.0 };
    let x = if rect.min.x.is_finite() { rect.min.x * ppp } else { 0.0 };
    let y = if rect.min.y.is_finite() { rect.min.y * ppp } else { 0.0 };
    let w = if rect.width().is_finite() { (rect.width() * ppp).max(0.0) } else { 0.0 };
    let h = if rect.height().is_finite() { (rect.height() * ppp).max(0.0) } else { 0.0 };
    [x, y, w, h]
}

/// Convert an sRGB-encoded `egui::Color32` to linear premultiplied scRGB `[r, g, b, a]` for
/// clearing an `Rgba16Float` HDR render target.
pub fn clear_color_linear(color: egui::Color32) -> [f32; 4] {
    egui::Rgba::from(color).to_array()
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, Rect, pos2};

    #[test]
    fn rect_to_physical_px_scales_and_preserves_panned_origins() {
        let r = Rect::from_min_max(pos2(10.0, 20.0), pos2(110.0, 70.0));
        assert_eq!(rect_to_physical_px(r, 2.0), [20.0, 40.0, 200.0, 100.0]);

        let panned = Rect::from_min_max(pos2(-50.0, -25.0), pos2(150.0, 75.0));
        assert_eq!(rect_to_physical_px(panned, 1.5), [-75.0, -37.5, 300.0, 150.0]);

        // Invalid or non-positive scale falls back safely to 1.0; empty/non-finite rects stay finite.
        assert_eq!(rect_to_physical_px(r, 0.0), [10.0, 20.0, 100.0, 50.0]);
        assert_eq!(rect_to_physical_px(r, f32::NAN), [10.0, 20.0, 100.0, 50.0]);
        let bad = Rect::from_min_max(pos2(f32::NAN, f32::INFINITY), pos2(10.0, 20.0));
        assert!(rect_to_physical_px(bad, 2.0).iter().all(|v| v.is_finite()));
    }

    #[test]
    fn clear_color_linear_decodes_srgb_gamma_and_keeps_alpha() {
        assert_eq!(clear_color_linear(Color32::BLACK), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(clear_color_linear(Color32::WHITE), [1.0, 1.0, 1.0, 1.0]);

        let mid = clear_color_linear(Color32::from_rgb(128, 64, 16));
        let expected =
            [filmcraft_color::srgb_to_linear(128.0 / 255.0), filmcraft_color::srgb_to_linear(64.0 / 255.0), filmcraft_color::srgb_to_linear(16.0 / 255.0), 1.0];
        for (actual, exp) in mid.iter().zip(expected.iter()) {
            assert!((actual - exp).abs() < 1e-6, "actual={actual}, expected={exp}");
        }
        assert!(mid[0] < 0.25 && mid[0] > 0.20, "mid-gray sRGB 128 linearises near 0.216, got {}", mid[0]);

        let translucent = clear_color_linear(Color32::from_rgba_premultiplied(128, 128, 128, 128));
        let alpha = 128.0 / 255.0;
        assert!((translucent[3] - alpha).abs() < 1e-6);
        assert!(
            (translucent[0] - alpha).abs() < 1e-5,
            "50%-transparent white must unpremultiply before linearising (expected ~{alpha}, got {})",
            translucent[0]
        );
    }
}
