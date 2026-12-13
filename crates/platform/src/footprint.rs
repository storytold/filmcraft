//! The process's own memory footprint on macOS: `phys_footprint`, the number the system's memory
//! accounting (and its out-of-memory decisions) use. The resident set undercounts compressed and
//! GPU-wired pages, so it is not what a budget can be held to.
//!
//! [`install`] hands the reader to [`filmcraft_frame::memory`], whose guard thread polls it.

/// `phys_footprint` of this process in bytes, `None` if the system refuses.
pub fn phys_footprint() -> Option<u64> {
    // SAFETY: `rusage_info_v2` is plain old data, so zeroed is a valid value; `proc_pid_rusage`
    // writes at most one `rusage_info_v2` through the pointer for flavor RUSAGE_INFO_V2, and the
    // pointer is to a live local of that size.
    unsafe {
        let mut info: libc::rusage_info_v2 = std::mem::zeroed();
        let status = libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V2, (&raw mut info).cast::<libc::rusage_info_t>());
        (status == 0).then_some(info.ri_phys_footprint)
    }
}

/// Make the memory guard read `phys_footprint`.
pub fn install() {
    filmcraft_frame::memory::set_footprint_reader(phys_footprint);
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_footprint_of_a_running_process_is_readable_and_grows_with_a_held_allocation() {
        let before = super::phys_footprint().expect("readable");
        let mut held = vec![1u8; 200 << 20];
        held.iter_mut().step_by(4096).for_each(|b| *b = 2);
        let after = super::phys_footprint().expect("readable");
        assert!(after >= before + (150 << 20), "{before} -> {after}");
        assert_eq!(held[0], 2);
    }
}
