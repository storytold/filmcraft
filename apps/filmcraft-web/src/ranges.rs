//! Host media registration and the byte ranges a remote file may return.

pub const MAX_SIZE: u64 = (1 << 53) - 1;

/// An explicit media path must not alias saved projects, OPFS or a different file.
pub fn valid_path(path: &str) -> bool {
    path.len() <= 4096
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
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
