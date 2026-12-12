//! FilmCraft on iPadOS: the engine behind a C ABI for the native SwiftUI app in `ios/`.
//!
//! The app is SwiftUI (the iPadOS 26 glass design, touch, Apple Pencil, keyboard); everything a video editor
//! does underneath is FilmCraft's engine, unchanged: the project, every edit as a command, the
//! codecs, the GPU compositor, proxies, export. This crate adds what the desktop app's egui frontend
//! did for it on the desktop: a frame server for the monitors ([`frames`]), playback with sound
//! mixed ahead of the speaker ([`player`]), scopes, waveform peaks, and a performance profile per
//! device ([`profile`]) so an 8 GB iPad stays inside its memory and a 16 GB one uses what it has.
//!
//! [`ffi`] is the only module with `unsafe` code.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

#[allow(unsafe_code)]
pub mod ffi;
pub mod frames;
pub mod host;
pub mod inspect;
mod logging;
pub mod peaks;
pub mod player;
pub mod profile;
pub mod ring;
pub mod scopes;

pub use host::{Config, Host};
pub use profile::{DeviceInfo, Profile, Tier};
