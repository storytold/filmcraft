#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
mod composition;

#[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    composition::run()
}

#[cfg(any(target_arch = "wasm32", not(feature = "linked-preview")))]
fn main() -> eframe::Result {
    filmcraft::run()
}
