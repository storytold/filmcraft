//! Search bins store ordinary text. Build a small, deterministic vocabulary of
//! generated metadata values so every reader (including the CLI) matches the
//! same spellings without loading UI catalogs or changing the project format.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::Path;

fn main() -> io::Result<()> {
    let catalogs = Path::new("../ui-egui/src/i18n");
    println!("cargo:rerun-if-changed={}", catalogs.display());
    let mut aliases = BTreeMap::<String, BTreeSet<String>>::new();
    for file in std::fs::read_dir(catalogs)? {
        let path = file?.path();
        if path.extension().is_none_or(|ext| ext != "tsv") {
            continue;
        }
        let locale = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        let (entries, _) = craft::i18n::catalog::parse(&std::fs::read_to_string(&path)?, craft::i18n::plural_forms(locale));
        for entry in entries {
            // ProjectItem::type_label plus the Metadata panel's two numeric fields.
            let searchable = match entry.context.as_str() {
                "" => matches!(
                    entry.source.as_str(),
                    "Movie"
                        | "Audio"
                        | "Still Image"
                        | "Image Sequence"
                        | "Synthetic"
                        | "Multi-Camera Source Sequence"
                        | "Merged Clip"
                        | "Sequence"
                        | "Subclip"
                        | "Adjustment Layer"
                        | "Script"
                ),
                "@msg" => matches!(entry.source.as_str(), "{rate} fps" | "{rate} Hz - {channels} ch"),
                _ => false,
            };
            if searchable && entry.translation != entry.source && !entry.translation.is_empty() {
                aliases.entry(entry.source).or_default().insert(entry.translation);
            }
        }
    }
    let out = std::env::var_os("OUT_DIR").ok_or_else(|| io::Error::other("missing Cargo output directory"))?;
    let mut file = std::fs::File::create(Path::new(&out).join("find_aliases.rs"))?;
    writeln!(file, "fn aliases(source: &str) -> &'static [&'static str] {{ match source {{")?;
    for (source, values) in aliases {
        let values: Vec<_> = values.into_iter().collect();
        writeln!(file, "{source:?} => &{values:?},")?;
    }
    writeln!(file, "_ => &[], }} }}")
}
