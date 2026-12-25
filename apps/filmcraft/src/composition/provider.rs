use effectcraft_linked_render::{DeviceCache, ItemId};
use eframe::wgpu;
use std::sync::{Arc, OnceLock, Weak};

/// Session-wide foregrounds and independent clips draw on one RAM account.
pub(super) static RENDERERS: std::sync::LazyLock<craft_gpu_link::budget::RendererMemory> = std::sync::LazyLock::new(Default::default);

pub(super) struct Provider {
    pub(super) cache: Arc<DeviceCache>,
    selected: Result<Option<ItemId>, &'static str>,
}

static PROVIDER: OnceLock<Weak<Provider>> = OnceLock::new();

pub(super) fn current() -> Result<Arc<Provider>, String> {
    PROVIDER.get().and_then(Weak::upgrade).ok_or_else(|| "composition provider unavailable".into())
}

pub(super) fn install() -> Result<Arc<Provider>, String> {
    // A malformed foreground selector must not prevent ordinary projects from opening.
    let selected = std::env::var_os("EC_LINK_COMP_ID")
        .map(|s| s.to_str().ok_or("invalid EC_LINK_COMP_ID")?.parse::<u64>().map(ItemId).map_err(|_| "invalid EC_LINK_COMP_ID"))
        .transpose();
    let paired = std::env::var("FILMCRAFT_LINK_RENDERERS").as_deref() == Ok("2");
    let cache = if paired { DeviceCache::for_parallel_pair() } else { DeviceCache::default() };
    let owner = Arc::new(Provider { cache: Arc::new(cache), selected });
    PROVIDER.set(Arc::downgrade(&owner)).map_err(|_| "frame source already registered")?;
    Ok(owner)
}

pub(super) fn open(
    path: &std::path::Path,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
) -> Result<Box<dyn craft_gpu_link::Renderer>, String> {
    let owner = PROVIDER.get().and_then(Weak::upgrade).ok_or("composition provider unavailable")?;
    Ok(Box::new(owner.cache.open_source(path, owner.selected?, adapter, device, queue)?))
}

pub(super) fn open_snapshot(
    path: &std::path::Path,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    expected: &[u8],
) -> Result<Box<dyn craft_gpu_link::Renderer>, String> {
    let owner = PROVIDER.get().and_then(Weak::upgrade).ok_or("composition provider unavailable")?;
    Ok(Box::new(owner.cache.open_verified_source(path, owner.selected?, adapter, device, queue, expected)?))
}
