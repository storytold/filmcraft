//! Device performance profiles.
//!
//! FilmCraft on iPadOS targets M1 and newer iPad Pro models. They share an architecture but not a
//! memory size: 8 GB (M1 / M2 / M4 at 128–512 GB storage), 12 GB (M5 at 256 / 512 GB) and 16 GB
//! (the 1 TB and 2 TB models). An 8 GB iPad has to stay well inside its memory limit or iPadOS ends
//! the app, so it gets smaller caches, half-resolution playback of anything above HD and proxies made
//! on import; the larger models get more of everything.
//!
//! The tier comes from the physical memory, then is lowered when the memory the process may actually
//! use (`os_proc_available_memory`, which reflects whether the increased-memory-limit entitlement is in
//! effect) is smaller than the tier expects. Heat and Low Power Mode trim playback further while they
//! last ([`Profile::under_conditions`]).

use serde::{Deserialize, Serialize};

const GIB: u64 = 1 << 30;

/// What Swift tells the engine about the device at launch.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeviceInfo {
    /// `ProcessInfo.physicalMemory`, in bytes.
    pub physical_memory: u64,
    /// `os_proc_available_memory()` at launch, in bytes (0 = unknown).
    pub available_memory: u64,
    /// Performance and efficiency cores (`hw.perflevel0.physicalcpu`, `hw.perflevel1.physicalcpu`).
    pub performance_cores: u32,
    pub efficiency_cores: u32,
    /// `utsname.machine`, e.g. `iPad13,8`.
    pub model: String,
    pub low_power_mode: bool,
    /// `ProcessInfo.ThermalState`: 0 nominal, 1 fair, 2 serious, 3 critical.
    pub thermal_state: u8,
    /// Codecs VideoToolbox decodes in hardware (`VTIsHardwareDecodeSupported`).
    pub hardware_decode: HardwareCodecs,
    /// Largest Metal texture side (0 = unknown).
    pub max_texture_side: u32,
    /// The display's highest refresh rate (120 on ProMotion iPads).
    pub display_max_fps: u32,
}

/// Which codecs the device decodes in hardware.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct HardwareCodecs {
    pub h264: bool,
    pub hevc: bool,
    pub prores: bool,
    pub av1: bool,
    pub vp9: bool,
}

/// The memory tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tier {
    /// 8 GB models.
    Standard,
    /// 12 GB models.
    Plus,
    /// 16 GB models.
    Max,
}

impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Tier::Standard => "8 GB tuning",
            Tier::Plus => "12 GB tuning",
            Tier::Max => "16 GB tuning",
        }
    }

    fn of_physical(bytes: u64) -> Tier {
        // Physical memory reads a little under the marketed size.
        if bytes >= 14 * GIB {
            Tier::Max
        } else if bytes >= 10 * GIB {
            Tier::Plus
        } else {
            Tier::Standard
        }
    }

    /// The highest tier the memory this process may use supports (unknown = no limit).
    fn of_available(bytes: u64) -> Tier {
        if bytes == 0 || bytes >= 8 * GIB {
            Tier::Max
        } else if bytes >= 9 * GIB / 2 {
            Tier::Plus
        } else {
            Tier::Standard
        }
    }
}

/// How the engine is tuned on this device.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub tier: Tier,
    pub tier_label: &'static str,
    /// The chip, from the model identifier where it is known ("M1", "M2", "M4", "M5"), else empty.
    pub chip: String,
    /// The tier the physical memory alone would give: higher than `tier` when the process may use
    /// less (the increased memory limit is not in effect).
    pub hardware_tier: Tier,
    /// Rendered monitor frames kept (MB).
    pub frame_cache_mb: u32,
    /// Decoded source pictures the decoders keep for seeking and playback (MB).
    pub decoder_cache_mb: u32,
    /// Background threads rendering monitor frames.
    pub frame_workers: u32,
    /// Frames rendered ahead of the playhead while playing.
    pub prefetch_frames: u32,
    /// How far ahead of the speaker audio is mixed (ms).
    pub audio_lead_ms: u32,
    /// Largest sequence frame (pixels) played at full resolution; larger ones play at ½.
    pub full_res_playback_pixels: u64,
    /// Draft decoding while playing at ½ resolution or lower.
    pub draft_playback: bool,
    /// Composite on the GPU (Metal), with the CPU renderer as the fallback.
    pub gpu_compositing: bool,
    pub hardware_decoding: bool,
    /// Proxy preset for proxies made on import and by default.
    pub proxy_preset: &'static str,
    /// H.264 proxies go through the hardware encoder.
    pub hardware_proxy_encoding: bool,
    /// Make proxies on import for video with more pixels per frame than this (0 = never).
    pub auto_proxy_over_pixels: u64,
    /// Thumbnail width in the bins (px).
    pub thumbnail_width: u32,
    /// Undo steps kept.
    pub undo_levels: usize,
    /// Multi-camera angles shown at once in the grid.
    pub multicam_cells: u32,
}

const HD: u64 = 1920 * 1080;
const UHD: u64 = 3840 * 2160;

impl Profile {
    /// The profile for a device.
    pub fn for_device(d: &DeviceInfo) -> Profile {
        let hardware_tier = Tier::of_physical(d.physical_memory);
        let tier = hardware_tier.min(Tier::of_available(d.available_memory));
        let perf = d.performance_cores.max(2);
        let mut p = match tier {
            Tier::Standard => Profile {
                tier,
                tier_label: tier.label(),
                chip: chip(&d.model),
                hardware_tier,
                frame_cache_mb: 320,
                decoder_cache_mb: 512,
                frame_workers: perf.min(2),
                prefetch_frames: 6,
                audio_lead_ms: 250,
                full_res_playback_pixels: HD,
                draft_playback: true,
                gpu_compositing: true,
                hardware_decoding: true,
                proxy_preset: "h264_half",
                hardware_proxy_encoding: true,
                auto_proxy_over_pixels: HD,
                thumbnail_width: 240,
                undo_levels: 100,
                multicam_cells: 4,
            },
            Tier::Plus => Profile {
                tier,
                tier_label: tier.label(),
                chip: chip(&d.model),
                hardware_tier,
                frame_cache_mb: 640,
                decoder_cache_mb: 1024,
                frame_workers: perf.min(3),
                prefetch_frames: 12,
                audio_lead_ms: 200,
                full_res_playback_pixels: UHD,
                draft_playback: true,
                gpu_compositing: true,
                hardware_decoding: true,
                proxy_preset: "prores_proxy_half",
                hardware_proxy_encoding: true,
                auto_proxy_over_pixels: UHD,
                thumbnail_width: 280,
                undo_levels: 150,
                multicam_cells: 9,
            },
            Tier::Max => Profile {
                tier,
                tier_label: tier.label(),
                chip: chip(&d.model),
                hardware_tier,
                frame_cache_mb: 1280,
                decoder_cache_mb: 2048,
                frame_workers: perf.min(4),
                prefetch_frames: 24,
                audio_lead_ms: 200,
                full_res_playback_pixels: UHD,
                draft_playback: false,
                gpu_compositing: true,
                hardware_decoding: true,
                proxy_preset: "prores_proxy_half",
                hardware_proxy_encoding: true,
                // 6K, 8K and camera raw: anything past UHD
                auto_proxy_over_pixels: UHD + UHD / 4,
                thumbnail_width: 320,
                undo_levels: 200,
                multicam_cells: 16,
            },
        };
        // A Metal device that can't hold a UHD frame would fail every GPU composite.
        if d.max_texture_side != 0 && d.max_texture_side < 4096 {
            p.gpu_compositing = false;
        }
        p
    }

    /// This profile while the device is hot or in Low Power Mode: fewer frames ahead, fewer
    /// workers and nothing above HD at full resolution.
    pub fn under_conditions(&self, thermal_state: u8, low_power: bool) -> Profile {
        let mut p = self.clone();
        if thermal_state >= 2 || low_power {
            p.prefetch_frames = (p.prefetch_frames / 2).max(3);
            p.frame_workers = (p.frame_workers.saturating_sub(1)).max(1);
            p.full_res_playback_pixels = p.full_res_playback_pixels.min(HD);
            p.draft_playback = true;
        }
        if thermal_state >= 3 {
            p.prefetch_frames = 3;
            p.full_res_playback_pixels = 0;
        }
        p
    }

    /// The playback scale for a sequence frame of `w`×`h`: 1.0, or 0.5 when it has more pixels
    /// than this device plays at full resolution (0.25 past four times that).
    pub fn playback_scale(&self, w: u32, h: u32) -> f32 {
        let px = u64::from(w) * u64::from(h);
        if px <= self.full_res_playback_pixels {
            1.0
        } else if self.full_res_playback_pixels > 0 && px <= self.full_res_playback_pixels * 4 {
            0.5
        } else {
            0.25
        }
    }

    /// Whether video of `w`×`h` gets a proxy on import.
    pub fn wants_proxy(&self, w: u32, h: u32) -> bool {
        self.auto_proxy_over_pixels > 0 && u64::from(w) * u64::from(h) > self.auto_proxy_over_pixels
    }
}

/// The chip of an iPad Pro model identifier, where it is one this build knows.
pub fn chip(model: &str) -> String {
    let Some(rest) = model.strip_prefix("iPad") else { return String::new() };
    let Some((major, minor)) = rest.split_once(',') else { return String::new() };
    let (Ok(major), Ok(minor)) = (major.parse::<u32>(), minor.parse::<u32>()) else { return String::new() };
    match (major, minor) {
        (13, 4..=11) => "M1",
        (14, 3..=6) => "M2",
        (16, 3..=6) => "M4",
        (17, 1..=4) => "M5",
        _ => "",
    }
    .to_string()
}
