//! Build script for the MediaSDK bindings.
//!
//! The SDK is proprietary C++ and is never vendored. When `INSTA360_MEDIASDK_DIR`
//! points at an extracted package (a directory with `include/stitcher/` headers and
//! `lib/MediaSDK.lib`), this script compiles the C++ shim in `shim/` against it and
//! links the library, and the crate sets `mediasdk_linked`. Without the package the
//! crate compiles its stub instead (`mediasdk_absent`).
//!
//! The package root is also baked into `FILMCRAFT_MEDIASDK_DIR` so the runtime can
//! find `bin/models` (the AI stitching models) without the environment variable.

use std::{env, path::Path};

fn main() {
    println!("cargo:rerun-if-env-changed=INSTA360_MEDIASDK_DIR");
    println!("cargo:rerun-if-changed=shim");
    println!("cargo::rustc-check-cfg=cfg(mediasdk_linked)");
    println!("cargo::rustc-check-cfg=cfg(mediasdk_absent)");

    let dir = env::var("INSTA360_MEDIASDK_DIR").unwrap_or_default();
    let root = Path::new(&dir);
    let headers = root.join("include").join("stitcher").join("ins_stitcher.h");
    let library = root.join("lib").join("MediaSDK.lib");

    if !dir.is_empty() && headers.is_file() && library.is_file() {
        println!("cargo:rustc-cfg=mediasdk_linked");
        println!("cargo:rustc-env=FILMCRAFT_MEDIASDK_DIR={}", root.display());

        let mut build = cc::Build::new();
        build.cpp(true).include(root.join("include")).file("shim/insta360_shim.cc").flag_if_supported("/std:c++17").flag_if_supported("-std=c++17");
        // The SDK headers use Microsoft's dllimport/declspec; only MSVC builds them.
        #[cfg(windows)]
        build.flag("/EHsc").flag("/D_CRT_SECURE_NO_WARNINGS");
        build.compile("insta360_shim");

        println!("cargo:rustc-link-search=native={}", root.join("lib").display());
        println!("cargo:rustc-link-lib=dylib=MediaSDK");
        // Load the DLL on the first SDK call, not at process start: a process that never reads
        // a recording or stitches (the CLI's children, the app before its first 360 import)
        // should not pay for loading it — and a freshly spawned process that loads it eagerly
        // can fail before its first line of work on a loaded machine.
        println!("cargo::rustc-link-arg=/DELAYLOAD:MediaSDK.dll");
        println!("cargo::rustc-link-lib=delayimp");
        println!("cargo:rerun-if-changed={}", headers.display());
    } else {
        println!("cargo:rustc-cfg=mediasdk_absent");
    }
}
