//! The pure naming rule of the virtual file table ([`crate::fs::register_blob`]), testable without a
//! browser. Pure, so it is tested natively in `tests/it/names.rs`.

/// The virtual path for a browser file named `name`: `/files/<name>` with path separators replaced,
/// or the first free numbered name (`<stem> (2).<ext>`, …) when `taken` says that path is in use.
/// The user's file name is kept as it is: relink matching, saved project paths and the media kept
/// for recovery all go by it.
pub fn virtual_path(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let clean: String = name.chars().map(|c| if c == '/' || c == '\\' { '_' } else { c }).collect();
    let (stem, ext) = match clean.rfind('.') {
        Some(i) if i > 0 => (&clean[..i], &clean[i..]),
        _ => (clean.as_str(), ""),
    };
    let mut n = 1u64;
    loop {
        let p = if n == 1 { format!("/files/{clean}") } else { format!("/files/{stem} ({n}){ext}") };
        if !taken(&p) {
            return p;
        }
        n += 1;
    }
}
