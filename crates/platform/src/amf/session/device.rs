//! Same-adapter Vulkan → DX11 → AMF. No external texture is recycled or
//! handed to the encoder itself. AMF retains its own input surface.
use super::{AmfSurface, Packet, Session, plane};
use crate::amf::ffi::{AMF_MEMORY_DX11, AMF_SURFACE_NV12};
use crate::transfers;
use craft_video::h264::Nv12Frame;
use filmcraft_gpu::export_renderer::Nv12Pass;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_FENCE_FLAG_NONE, D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11Device5, ID3D11DeviceContext4, ID3D11Fence, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::core::Interface;

mod vulkan;
pub use vulkan::{select_export_adapter, vulkan_luid};

struct Frame {
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
    stride: u32,
    device: wgpu::Device,
    queue: wgpu::Queue,
    // Preserve this GPU allocation until DX11 accepts the image. Only the
    // pre-submit fallback copies it to a CPU-visible staging buffer.
    buffer: wgpu::Buffer,
    submitted: wgpu::SubmissionIndex,
}

fn message(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn declined(why: &str) {
    if transfers::AMF_DECLINED.fetch_add(1, Relaxed) == 0 {
        eprintln!("AMF device input unavailable, using mapped NV12: {why}");
    }
}

/// Returning None leaves the renderer free to produce a mapped frame.
pub fn device_frame(pass: Nv12Pass<'_>) -> Option<filmcraft_export::Yuv420Frame> {
    if !crate::amf::device_input_enabled() {
        return None;
    }
    let linked = pass.linked();
    match vulkan::export(pass) {
        Ok(frame) => {
            Some(filmcraft_export::Yuv420Frame::DeviceNv12 { width: frame.width as usize, height: frame.height as usize, linked, image: Box::new(frame) })
        }
        Err(why) => {
            declined(&why);
            None
        }
    }
}

impl Session {
    pub(in crate::amf) fn encode_device(&mut self, image: &(dyn std::any::Any + Send + Sync), pts: i64, duration: i64) -> Result<Vec<Packet>, String> {
        let frame = image.downcast_ref::<Frame>().ok_or("foreign AMF device image")?;
        if self.ten_bit || (self.width, self.height) != (frame.width, frame.height) {
            return Err("AMF input size or depth mismatch".into());
        }
        let started = Instant::now();
        // One Vulkan submission includes the external ownership release. No
        // DX11 access or fallback on a lost device or an incomplete transfer.
        wait(&frame.device, frame.submitted.clone())?;
        let waited = started.elapsed();
        let copy = Instant::now();
        let surface = match self.dx11_surface(frame) {
            Ok(surface) => surface,
            Err(why) => {
                declined(&why);
                return frame.host_fallback(self, pts, duration);
            }
        };
        let copied = copy.elapsed();
        // Never retry after SubmitInput, even if querying the output fails.
        let packets = self.submit_filled(surface, Ok(()), pts, duration)?;
        transfers::amf_device(self.width, self.height, waited, copied);
        Ok(packets)
    }

    fn dx11_surface(&mut self, frame: &Frame) -> Result<*mut AmfSurface, String> {
        let surface = self.alloc_surface_in(AMF_MEMORY_DX11, AMF_SURFACE_NV12)?;
        let filled = self.dx11.as_ref().ok_or_else(|| "no selected AMF device".to_owned()).and_then(|device| {
            let dst = native(surface)?;
            frame.copy(device, &dst)
        });
        if let Err(why) = filled {
            // SAFETY: this is our sole reference to an unsubmitted surface.
            unsafe { ((*(*surface).vtbl).release)(surface) };
            return Err(why);
        }
        Ok(surface)
    }

    pub(in crate::amf) fn encode_nv12(&mut self, frame: Nv12Frame<'_>, pts: i64, duration: i64) -> Result<Vec<Packet>, String> {
        let (w, h) = (self.width as usize, self.height as usize);
        let inputs = [(frame.y, frame.y_stride, h), (frame.uv, frame.uv_stride, h / 2)];
        if self.ten_bit || inputs.iter().any(|(bytes, pitch, rows)| *pitch < w || pitch.checked_mul(*rows).is_none_or(|n| bytes.len() < n)) {
            return Err("invalid AMF host NV12 picture".into());
        }
        let start = Instant::now();
        let surface = self.alloc_surface(AMF_SURFACE_NV12)?;
        let filled = inputs.into_iter().enumerate().try_for_each(|(i, (bytes, stride, rows))| {
            let (dst, pitch) = plane(surface, i, w, rows)?;
            for (r, row) in bytes.chunks_exact(stride).take(rows).enumerate() {
                // SAFETY: every source and destination row holds w bytes. The
                // freshly allocated AMF host surface cannot overlap the source.
                unsafe { std::ptr::copy_nonoverlapping(row.as_ptr(), dst.add(r * pitch), w) };
            }
            Ok::<_, String>(())
        });
        let elapsed = start.elapsed();
        let packets = self.submit_filled(surface, filled, pts, duration)?;
        transfers::amf_host_nv12(self.width, self.height, elapsed);
        Ok(packets)
    }
}

fn native(surface: *mut AmfSurface) -> Result<ID3D11Texture2D, String> {
    // SAFETY: this private helper receives only a live AllocSurface result.
    // AMFPlane::GetNative for AMF_MEMORY_DX11 borrows ID3D11Texture2D.
    // Acquire one COM reference before using it outside this block.
    unsafe {
        let v = &*(*surface).vtbl;
        if (v.get_memory_type)(surface) != AMF_MEMORY_DX11 {
            return Err("AMF did not allocate a DX11 surface".into());
        }
        let plane = (v.get_plane_at)(surface, 0);
        if plane.is_null() {
            return Err("AMF DX11 surface has no plane".into());
        }
        let ptr = ((*(*plane).vtbl).get_native)(plane).cast::<std::ffi::c_void>();
        ID3D11Texture2D::from_raw_borrowed(&ptr).cloned().ok_or_else(|| "AMF DX11 texture missing".into())
    }
}

fn wait(device: &wgpu::Device, submission: wgpu::SubmissionIndex) -> Result<(), String> {
    device.poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(Duration::from_secs(5)) }).map_err(message)?;
    Ok(())
}

impl Frame {
    fn copy(&self, device: &ID3D11Device, dst: &ID3D11Texture2D) -> Result<(), String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        let mut fence: Option<ID3D11Fence> = None;
        // SAFETY: only live textures and a multithread-protected D3D11 device
        // created by our video backend. Query both identities before the copy.
        let context: ID3D11DeviceContext4 = unsafe {
            if dst.GetDevice().map_err(message)? != *device || self.texture.GetDevice().map_err(message)? != *device {
                return Err("AMF DX11 device changed".into());
            }
            dst.GetDesc(&mut desc);
            device.cast::<ID3D11Device5>().map_err(message)?.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence).map_err(message)?;
            device.GetImmediateContext().map_err(message)?.cast().map_err(message)?
        };
        if desc.Format != DXGI_FORMAT_NV12
            || desc.Width < self.width
            || desc.Height < self.height
            || desc.SampleDesc.Count != 1
            || desc.ArraySize != 1
            || desc.MipLevels != 1
        {
            return Err("unsupported AMF DX11 destination".into());
        }
        let fence = fence.ok_or("no DX11 copy fence")?;
        let region = D3D11_BOX { left: 0, top: 0, front: 0, right: self.width, bottom: self.height, back: 1 };
        // SAFETY: distinct NV12 textures, same device, even rectangle inside
        // both. The producer fence has completed and the entire copy is
        // ordered before this signal on the same immediate context.
        unsafe {
            context.CopySubresourceRegion(dst, 0, 0, 0, 0, &self.texture, 0, Some(&region));
            context.Signal(&fence, 1).map_err(message)?;
            context.Flush();
        }
        let start = Instant::now();
        loop {
            // SAFETY: the live fence was signalled once and is not reset.
            match unsafe { fence.GetCompletedValue() } {
                1 => return Ok(()),
                0 if start.elapsed() < Duration::from_secs(2) => std::thread::yield_now(),
                _ => return Err("AMF DX11 copy did not complete".into()),
            }
        }
    }

    fn host_fallback(&self, session: &mut Session, pts: i64, duration: i64) -> Result<Vec<Packet>, String> {
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("AMF fallback readback"),
            size: self.buffer.size(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut commands = self.device.create_command_encoder(&Default::default());
        commands.copy_buffer_to_buffer(&self.buffer, 0, &staging, 0, self.buffer.size());
        let index = self.queue.submit([commands.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        staging.slice(..).map_async(wgpu::MapMode::Read, move |status| {
            let _ = tx.send(status);
        });
        wait(&self.device, index)?;
        rx.recv_timeout(Duration::from_secs(2)).map_err(message)?.map_err(message)?;
        let data = staging.slice(..).get_mapped_range().map_err(message)?;
        transfers::AMF_LATE_MAP.fetch_add(staging.size(), Relaxed);
        let stride = self.stride as usize;
        let (y, uv) = data.split_at_checked(stride.saturating_mul(self.height as usize)).ok_or("incomplete NV12 fallback")?;
        let result = session.encode_nv12(Nv12Frame { y, uv, y_stride: stride, uv_stride: stride }, pts, duration);
        drop(data);
        staging.unmap();
        result
    }
}
