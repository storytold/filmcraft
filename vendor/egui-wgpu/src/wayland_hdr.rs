//! Wayland output luminance and Vulkan swapchain metadata.
//! Adapted from storytold/lightcraft#1700, copyright 2026 ArtCraft Team and the LightCraft contributors.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::mpsc;
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    protocol::{wl_output, wl_registry},
};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1::WpColorManagementOutputV1,
    wp_color_manager_v1::WpColorManagerV1,
    wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
    wp_image_description_v1::{self, WpImageDescriptionV1},
};
use winit::platform::wayland::MonitorHandleExtWayland as _;

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Luminance {
    pub white: u32,
    max: u32,
    target: Option<u32>,
}

impl Luminance {
    pub fn headroom(self) -> Option<f32> {
        let max = self.target.unwrap_or(self.max);
        (self.white > 0 && max > 0).then(|| max as f32 / self.white as f32)
    }
}

#[derive(Default)]
pub(super) struct OutputQuery {
    monitor: Option<u32>,
    pending: Option<mpsc::Receiver<(u32, Option<Luminance>)>>,
    pub levels: Option<Luminance>,
}

impl OutputQuery {
    pub fn read(&mut self, window: &winit::window::Window) -> Option<Luminance> {
        use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
        let current = window
            .window_handle()
            .ok()
            .filter(|h| matches!(h.as_raw(), RawWindowHandle::Wayland(_)))
            .and_then(|_| window.current_monitor())
            .map(|m| m.native_id());
        if current != self.monitor {
            self.monitor = current;
            self.levels = None;
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok((id, levels)) => {
                    if current == Some(id) {
                        self.levels = levels;
                    }
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => return self.levels,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.levels = None;
                }
            }
        }
        if let Some(id) = current {
            let (tx, rx) = mpsc::channel();
            if std::thread::Builder::new()
                .name("wayland-hdr-output".into())
                .spawn(move || {
                    let _ = tx.send((id, read_output(id)));
                })
                .is_ok()
            {
                self.pending = Some(rx);
            }
        }
        self.levels
    }
}

#[derive(Default)]
struct State {
    id: u32,
    output: Option<wl_output::WlOutput>,
    manager: Option<WpColorManagerV1>,
    luminance: Luminance,
    done: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        s: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_output" if name == s.id => {
                    s.output = Some(reg.bind(name, version.min(4), qh, ()))
                }
                "wp_color_manager_v1" => s.manager = Some(reg.bind(name, version.min(2), qh, ())),
                _ => {}
            }
        }
    }
}
delegate_noop!(State: ignore wl_output::WlOutput);
delegate_noop!(State: ignore WpColorManagerV1);
delegate_noop!(State: ignore WpColorManagementOutputV1);

impl Dispatch<WpImageDescriptionV1, ()> for State {
    fn event(
        _: &mut Self,
        desc: &WpImageDescriptionV1,
        ev: wp_image_description_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if matches!(
            ev,
            wp_image_description_v1::Event::Ready { .. }
                | wp_image_description_v1::Event::Ready2 { .. }
        ) {
            desc.get_information(qh, ());
        }
    }
}
impl Dispatch<WpImageDescriptionInfoV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &WpImageDescriptionInfoV1,
        ev: wp_image_description_info_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wp_image_description_info_v1::Event;
        match ev {
            Event::Luminances {
                max_lum,
                reference_lum,
                ..
            } => {
                s.luminance.max = max_lum;
                s.luminance.white = reference_lum;
            }
            Event::TargetLuminance { max_lum, .. } => s.luminance.target = Some(max_lum),
            Event::Done => s.done = true,
            _ => {}
        }
    }
}

fn read_output(id: u32) -> Option<Luminance> {
    let connection = Connection::connect_to_env().ok()?;
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    let _reg = connection.display().get_registry(&qh, ());
    let mut s = State {
        id,
        ..Default::default()
    };
    queue.roundtrip(&mut s).ok()?;
    let output = s.manager.as_ref()?.get_output(s.output.as_ref()?, &qh, ());
    let _description = output.get_image_description(&qh, ());
    for _ in 0..3 {
        queue.roundtrip(&mut s).ok()?;
        if s.done {
            return Some(s.luminance);
        }
    }
    None
}

/// Vulkan requires the device extension at device creation, before the first swapchain exists.
#[expect(
    unsafe_code,
    reason = "wgpu has no safe API for enabling a Vulkan device extension"
)]
pub(super) fn open_device(
    adapter: &wgpu::Adapter,
    desc: &wgpu::DeviceDescriptor<'_>,
) -> Option<(wgpu::Device, wgpu::Queue)> {
    // SAFETY: The HAL adapter comes from this adapter. Only the advertised extension is
    // added, and the imported device uses the same features, limits and memory hints.
    unsafe {
        let hal = adapter.as_hal::<wgpu_hal::vulkan::Api>()?;
        if !hal
            .physical_device_capabilities()
            .supports_extension(ash::ext::hdr_metadata::NAME)
        {
            return None;
        }
        let open = hal
            .open_with_callback(
                desc.required_features,
                &desc.required_limits,
                &desc.memory_hints,
                Some(Box::new(|args| {
                    args.extensions.push(ash::ext::hdr_metadata::NAME)
                })),
            )
            .ok()?;
        drop(hal);
        adapter.create_device_from_hal(open, desc).ok()
    }
}

#[expect(unsafe_code, reason = "wgpu has no safe API for VK_EXT_hdr_metadata")]
pub(super) fn set_metadata(
    device: &wgpu::Device,
    surface: &wgpu::Surface<'_>,
    levels: Luminance,
    space: wgpu::SurfaceColorSpace,
) {
    let Some(headroom) = levels.headroom() else {
        return;
    };
    let white = if space == wgpu::SurfaceColorSpace::Bt2100Pq {
        levels.white as f32
    } else {
        80.0
    };
    let peak = (headroom * white).clamp(1.0, 10_000.0);
    // SAFETY: The painter owns this configured surface and its device on this thread.
    // Keep both HAL guards alive across the extension call. Reconfiguration is serialized
    // with painting, and the swapchain belongs to this device.
    unsafe {
        let Some(dev) = device.as_hal::<wgpu_hal::vulkan::Api>() else {
            return;
        };
        if !dev
            .enabled_device_extensions()
            .contains(&ash::ext::hdr_metadata::NAME)
        {
            return;
        }
        let Some(surf) = surface.as_hal::<wgpu_hal::vulkan::Api>() else {
            return;
        };
        let Some(swap) = surf.raw_native_swapchain() else {
            return;
        };
        let ext = ash::ext::hdr_metadata::Device::new(
            dev.shared_instance().raw_instance(),
            dev.raw_device(),
        );
        let xy = |x, y| ash::vk::XYColorEXT { x, y };
        let metadata = ash::vk::HdrMetadataEXT::default()
            .display_primary_red(xy(0.64, 0.33))
            .display_primary_green(xy(0.30, 0.60))
            .display_primary_blue(xy(0.15, 0.06))
            .white_point(xy(0.3127, 0.3290))
            .min_luminance(0.0)
            .max_luminance(peak)
            .max_content_light_level(peak)
            .max_frame_average_light_level(peak);
        ext.set_hdr_metadata(&[swap], &[metadata]);
    }
}
