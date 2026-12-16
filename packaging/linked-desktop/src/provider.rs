use effectcraft_linked_render::{DeviceCache, ItemId};
use std::sync::Arc;

pub fn provider() -> Result<impl Fn(&std::path::Path, &wgpu::Adapter, &wgpu::Device, &wgpu::Queue) -> Result<craft_gpu_link::FrameSource, String>, String> {
    let selected = std::env::var_os("EC_LINK_COMP_ID")
        .map(|s| s.to_str().ok_or("invalid EC_LINK_COMP_ID")?.parse::<u64>().map(ItemId).map_err(|_| "invalid EC_LINK_COMP_ID"))
        .transpose()?;
    let paired = std::env::var("FILMCRAFT_LINK_RENDERERS").as_deref() == Ok("2");
    let cache = Arc::new(if paired { DeviceCache::for_parallel_pair() } else { DeviceCache::default() });
    Ok(move |path: &std::path::Path, adapter: &wgpu::Adapter, device: &wgpu::Device, queue: &wgpu::Queue| {
        cache.open_source(path, selected, adapter, device, queue)
    })
}
