//! Host media registration and the byte ranges a remote file may return.

pub const MAX_SIZE: u64 = (1 << 53) - 1;

/// An explicit media path must not alias saved projects, OPFS or a different file.
pub fn valid_path(path: &str) -> bool {
    path.len() <= 4096
        && !path.contains('\\')
        && !path.contains('\0')
        && path.strip_prefix("/files/").is_some_and(|p| p.split('/').all(|part| !matches!(part, "" | "." | "..")))
}

pub fn file_size(n: f64) -> Option<u64> {
    if !(1.0..=MAX_SIZE as f64).contains(&n) || n.fract() != 0.0 {
        return None;
    }
    Some(n as u64)
}

/// The last chunk may be short, but no other chunk may be. A server ignoring
/// Range must be rejected before reading a potentially multi-gigabyte body.
pub fn check_range(status: u16, header: &str, start: u64, end: u64, size: u64) -> bool {
    status == 206 && start < end && end <= size && header.trim().eq_ignore_ascii_case(&format!("bytes {start}-{}/{size}", end - 1))
}

/// Browser fetch failures have no HTTP status. Never retry a bad range or
/// a permanent refusal, and give up after two retries even on a busy server.
pub fn retry_delay(status: Option<u16>, attempt: usize) -> Option<i32> {
    if matches!(status, None | Some(408 | 429 | 500 | 502..=504)) { [250, 1000].get(attempt).copied() } else { None }
}
