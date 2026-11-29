//! Native Wingman UI and agent runtime, shared by the ArtCraft document editors.
pub mod commands;
mod wingman;
pub use wingman::{Host, Tool, Wingman, set_config_dir};

/// Idempotently enable decoding of embedded image assets in the host context.
pub fn install(ctx: &egui::Context) {
    egui_extras::install_image_loaders(ctx);
}

/// The approved Wingman ribbon artwork, embedded without a network or filesystem lookup.
pub fn icon() -> egui::ImageSource<'static> {
    egui::include_image!("../artcraft-ai-256.png")
}

mod i18n {
    #[derive(Clone, Copy)]
    pub(crate) struct Language;
    impl Language {
        pub(crate) fn tr<'a>(self, key: &'a str) -> &'a str {
            key
        }
    }
}
