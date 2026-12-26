//! Build script for the MetaDataSDK bindings.
//!
//! When `INSTA360_METADATASDK_DIR` points at an extracted package (a directory
//! with `include/metaData.h` and `lib/InsMetaDataSDK.lib`), this script compiles
//! the C++ shim in `shim/` against it and links the library, and the crate sets
//! `metadatasdk_linked`. Without the package the crate compiles its stub instead
//! (`metadatasdk_absent`).

use std::{env, path::Path};

fn main() {
    println!("cargo:rerun-if-env-changed=INSTA360_METADATASDK_DIR");
    println!("cargo:rerun-if-changed=shim");
    println!("cargo::rustc-check-cfg=cfg(metadatasdk_linked)");
    println!("cargo::rustc-check-cfg=cfg(metadatasdk_absent)");

    let dir = env::var("INSTA360_METADATASDK_DIR").unwrap_or_default();
    let root = Path::new(&dir);
    let headers = root.join("include").join("metaData.h");
    let library = root.join("lib").join("InsMetaDataSDK.lib");

    if !dir.is_empty() && headers.is_file() && library.is_file() {
        println!("cargo:rustc-cfg=metadatasdk_linked");

        let mut build = cc::Build::new();
        build.cpp(true).include(root.join("include")).file("shim/meta_data_shim.cc").flag_if_supported("/std:c++17").flag_if_supported("-std=c++17");
        #[cfg(windows)]
        build.flag("/EHsc").flag("/D_CRT_SECURE_NO_WARNINGS");
        build.compile("meta_data_shim");

        println!("cargo:rustc-link-search=native={}", root.join("lib").display());
        println!("cargo:rustc-link-lib=dylib=InsMetaDataSDK");
        println!("cargo:rerun-if-changed={}", headers.display());
    } else {
        println!("cargo:rustc-cfg=metadatasdk_absent");
    }
}
