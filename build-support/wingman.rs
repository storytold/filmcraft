pub fn main() {
    println!("cargo::rustc-check-cfg=cfg(craft_wingman)");
    if std::env::var_os("DEP_CRAFT_WINGMAN_EDITOR_ENABLED").is_some() {
        println!("cargo::rustc-cfg=craft_wingman");
    } else if env!("CARGO_PKG_NAME").ends_with("-ui-egui") {
        println!("cargo::warning=Wingman skipped: no adjacent craft-ai-integrations Wingman checkout");
    }
}
