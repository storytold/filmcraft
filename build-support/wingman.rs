pub fn main() {
    println!("cargo::rustc-check-cfg=cfg(craft_wingman)");
    if std::env::var_os("DEP_CRAFT_WINGMAN_EDITOR_ENABLED").is_some() && std::env::var_os("CARGO_FEATURE_WINGMAN").is_some() {
        println!("cargo::rustc-cfg=craft_wingman");
    } else if env!("CARGO_PKG_NAME").ends_with("-ui-egui") {
        println!("cargo::warning=Wingman skipped: requires the wingman feature and adjacent craft-ai-integrations checkout");
    }
}
