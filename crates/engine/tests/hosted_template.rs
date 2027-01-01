//! Keep the process-wide optional font manifest private to this test.
use filmcraft_engine::graphic_templates::thumbnail_cached;
use std::sync::Arc;

#[test]
fn template_thumbnails_refresh_when_the_font_generation_changes() {
    let template = filmcraft_project::gtemplate::builtin_templates().remove(0);
    let before = thumbnail_cached(&template, 96);
    assert!(Arc::ptr_eq(&before, &thumbnail_cached(&template, 96)));
    let manifest = format!("Test | Regular | fonts/test.ttf | Latn | OFL-1.1 | LICENSE | {} | test", "ab".repeat(32));
    filmcraft_text::fonts::hosted::install(&manifest, |_, _| {}).unwrap();
    let after = thumbnail_cached(&template, 96);
    assert!(!Arc::ptr_eq(&before, &after));
    assert!(Arc::ptr_eq(&after, &thumbnail_cached(&template, 96)));
}
