use std::sync::atomic::{AtomicUsize, Ordering};

use super::Services;

struct CountingHost {
    reads: AtomicUsize,
}

impl Services for CountingHost {
    fn read_file(&self, _path: &str) -> std::io::Result<Vec<u8>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(b"small".to_vec())
    }

    fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn default_bounded_read_reads_an_in_limit_host_file_once() {
    let host = CountingHost { reads: AtomicUsize::new(0) };
    let bytes = host.read_file_bounded("media.bin", 5).unwrap();

    assert_eq!(bytes, b"small");
    assert_eq!(host.reads.load(Ordering::Relaxed), 1, "a host without a size hint reads the file once");
}
