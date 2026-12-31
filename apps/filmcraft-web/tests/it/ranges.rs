#[path = "../../src/ranges.rs"]
mod rules;
use rules::{check_range, file_size, valid_path};

#[test]
fn registration_uses_an_exact_path_and_safe_integer_length() {
    assert!(valid_path("/files/Card A/한글.mov"));
    assert!(valid_path("/files/take\n1.mov"));
    for path in ["/files/", "/files/a/../b", "/files//clip", "/files/./x", "/opfs/x", "clip", "/files/a\\b", "/files/a\0b"] {
        assert!(!valid_path(path), "{path:?}");
    }
    for n in [0.0, -1.0, 1.5, f64::NAN, f64::INFINITY, (1u64 << 53) as f64] {
        assert_eq!(file_size(n), None);
    }
    assert_eq!(file_size(5_000_000_000.0), Some(5_000_000_000));
}

#[test]
fn only_the_exact_requested_range_of_the_registered_file_is_accepted() {
    assert!(check_range(206, "bytes 0-3/5", 0, 4, 5));
    assert!(check_range(206, "BYTES 4-4/5", 4, 5, 5));
    for (status, header) in [(200, "bytes 0-3/5"), (416, "bytes */5"), (206, ""), (206, "bytes 0-3/6"), (206, "bytes 1-4/5"), (206, "bytes 0-2/5")] {
        assert!(!check_range(status, header, 0, 4, 5));
    }
    assert!(!check_range(206, "", 0, 0, 0));
}

#[test]
fn a_temporary_failure_can_recover_but_never_retries_forever() {
    for status in [None, Some(503), Some(429)] {
        assert_eq!(rules::retry_delay(status, 0), Some(250));
        assert_eq!(rules::retry_delay(status, 1), Some(1000));
        assert_eq!(rules::retry_delay(status, 2), None);
    }
    for status in [200, 206, 403, 404, 416] {
        assert_eq!(rules::retry_delay(Some(status), 0), None);
    }
}
