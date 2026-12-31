mod awake;
mod hlg_sdr;
mod pool_trim;
mod renderer_reentrancy;

/// The frame pool (`filmcraft_frame::pool`) is one per process, and the tests of this binary run
/// as threads of one process. A test that renders in this process holds this for its whole run, so
/// `pool_trim`'s pool numbers count only its own export.
static FRAME_POOL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Hold the frame pool for the rest of the calling test; a test that failed holding it does not
/// fail the others.
fn hold_frame_pool() -> std::sync::MutexGuard<'static, ()> {
    FRAME_POOL.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
