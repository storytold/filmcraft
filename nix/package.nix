# FilmCraft — the desktop app (`filmcraft`) and the CLI/MCP server (`filmcraft-cli`), built from this
# repository:
#
#   nix build          # → ./result/bin/filmcraft, ./result/bin/filmcraft-cli
#
# Kept in step with the release workflow (.github/workflows/release.yml) and packaging/:
#   * `Cargo.lock` drives the dependencies (`cargoLock`), so there is no vendorHash to bump. The git
#     sources (craft-libs, egui, winit, ...) are fetched at the revision it pins
#     (`allowBuiltinFetchGit`);
#   * the desktop file, hicolor icons, MIME types and AppStream metadata are the same files the
#     .deb/.rpm ship (packaging/linux/), so `apt` and NixOS users see one identical FilmCraft;
#   * `CRAFT_FONTS_DIR` embeds the fonts from storytold/craft-fonts (the `craft-fonts` flake input, pinned to
#     the revision the release workflow uses); without it everything builds and runs, but some
#     scripts (e.g. Japanese, Chinese) have no glyphs;
#   * `doCheck` is off: the test suite needs corpora and a GPU the Nix sandbox cannot provide
#     (`cargo xtask ci` is the gate). `pkgs.filmcraft.overrideAttrs { doCheck = true; }` runs it.
#
# Everything in the product is pure Rust, so this needs no build system beyond cargo plus the
# libraries winit/wgpu `dlopen` at run time (see `runtimeLibs`).
#
# Desktop sessions: the window opens natively on Wayland (GNOME/Mutter, Hyprland and other
# wlroots-style compositors) and falls back to X11/XWayland. File dialogs go through
# xdg-desktop-portal, so the session needs a portal backend: GNOME ships one
# (`xdg-desktop-portal-gnome`); on Hyprland enable
#   xdg.portal = { enable = true; extraPortals = [ pkgs.xdg-desktop-portal-gtk ]; };
# next to `programs.hyprland.enable = true;`.
{
  lib,
  stdenv,
  rustPlatform,
  pkg-config,
  makeWrapper,
  # Windowing/GPU libraries: needed at build time by the crates that link them, at run time by the
  # ones that open them with dlopen() (see `runtimeLibs`), and by the dev shell (flake.nix).
  wayland,
  wayland-scanner,
  libxkbcommon,
  libx11,
  libxcb,
  libxcursor,
  libxi,
  libxrandr,
  vulkan-loader,
  libglvnd,
  # Hardware video decoding: crates/platform/src/vaapi opens libva.so.2 and libva-drm.so.2 with dlopen().
  # (The VA-API drivers themselves come from the system: on NixOS `hardware.graphics` exports
  # LIBVA_DRIVERS_PATH.)
  libva,
  # rfd opens libdbus-1 at run time to reach the xdg-desktop-portal file chooser (Open/Save dialogs).
  dbus,
  # Audio: cpal links ALSA, which reaches PipeWire/PulseAudio through the ALSA plug-ins.
  alsa-lib,
  # Validates the desktop file and the AppStream metadata we install (as CI does).
  desktop-file-utils,
  appstream,
  # Adds the driver search path (/run/opengl-driver/lib) to the binaries' RPATH so wgpu finds the
  # installed Vulkan/GL driver on NixOS. Optional: harmless on nixpkgs without it.
  autoAddDriverRunpath ? null,
  # storytold/craft-fonts checkout (flake input). `null` builds without the embedded fonts.
  craft-fonts ? null,
  # Release date for the AppStream metadata (YYYY-MM-DD); the flake derives it from its own commit.
  buildDate ? "1970-01-01",
}:

let
  root = ../.;

  # The version lives in exactly one place: `[workspace.package] version` in the root Cargo.toml.
  version = (builtins.fromTOML (builtins.readFile (root + "/Cargo.toml"))).workspace.package.version;

  isLinux = stdenv.hostPlatform.isLinux;

  # AppStream id: also the desktop file name, and the icon name in share/icons/hicolor.
  appId = "ai.storyteller.filmcraft";

  # Libraries the binaries open at run time with dlopen(): nothing links them, so no RPATH points at
  # them. winit loads libwayland-client, libxkbcommon(-x11) and the X11 libraries; wgpu loads the
  # Vulkan loader or libEGL (libglvnd); rfd loads libdbus-1 for the file chooser portal; the VA-API decoder
  # loads libva and libva-drm. NixOS patches the loader to find the drivers in
  # /run/opengl-driver. The wrapper below points LD_LIBRARY_PATH here.
  runtimeLibs = lib.optionals isLinux [
    libxkbcommon
    wayland
    libx11
    libxcb
    libxcursor
    libxi
    libxrandr
    vulkan-loader
    libglvnd
    libva
    dbus
  ];

  # The two native binaries. The wasm app (apps/filmcraft-web) is built by `cargo xtask`, not here.
  binaries = [
    "filmcraft"
    "filmcraft-cli"
  ];

in
rustPlatform.buildRustPackage {
  pname = "filmcraft";
  inherit version;

  src = lib.cleanSourceWith {
    src = lib.cleanSource root;
    # The Nix files are not part of the build: editing them must not rebuild any Rust.
    filter =
      path: _type:
      let
        # Relative to the source root, so only the top-level Nix files are dropped (a future
        # `crates/…/nix/` directory stays in the build).
        rel = lib.removePrefix "${toString root}/" (toString path);
      in
      !(builtins.elem rel [
        "flake.nix"
        "flake.lock"
        "nix"
      ]);
  };

  cargoLock = {
    lockFile = root + "/Cargo.lock";
    # The git dependencies are pinned by revision in Cargo.lock.
    allowBuiltinFetchGit = true;
  };

  # Both binaries, as the .deb/.rpm install them (`packaging/linux/package.sh`).
  cargoBuildFlags = [
    "--locked"
    "-p"
    "filmcraft"
    "-p"
    "filmcraft-cli"
    # Natural voices, as the official packages have them (the model is downloaded on first use).
    "--features"
    "filmcraft/neural-voices"
  ];

  doCheck = false;

  # Cargo.toml `[patch]`es that nothing uses (listed as `[[patch.unused]]` in Cargo.lock, e.g. the
  # egui demo crates) are not vendored by `cargoLock`, so cargo would fail to resolve them offline.
  # Drop them from the build copy of Cargo.toml and Cargo.lock; the used packages are unchanged.
  preBuild = ''
    names=$(awk '/^\[\[patch.unused\]\]/ { u = 1; next } u && /^name = / { gsub(/"/, "", $3); print $3; u = 0 }' Cargo.lock)
    for n in $names; do
      sed -i "/^$n = { git = /d" Cargo.toml
    done
    awk 'BEGIN { RS = ""; ORS = "\n\n" } !/^\[\[patch.unused\]\]/' Cargo.lock > Cargo.lock.new
    mv Cargo.lock.new Cargo.lock
  '';

  strictDeps = true;

  nativeBuildInputs = [
    pkg-config
  ]
  ++ lib.optionals isLinux [
    makeWrapper
    wayland-scanner
    desktop-file-utils
    appstream
  ]
  ++ lib.optionals (isLinux && autoAddDriverRunpath != null) [ autoAddDriverRunpath ];

  buildInputs = lib.optionals isLinux [
    wayland
    libxkbcommon
    libx11
    libxcb
    libxcursor
    libxi
    libxrandr
    alsa-lib
  ];

  env = lib.optionalAttrs (craft-fonts != null) {
    CRAFT_FONTS_DIR = toString craft-fonts;
    # A malformed font input must fail the build rather than silently ship without glyphs.
    CRAFT_FONTS_REQUIRED = "1";
  };

  postInstall = ''
    # Desktop integration: byte-for-byte the files the .deb/.rpm/.AppImage install.
    install -Dm644 packaging/linux/${appId}.desktop $out/share/applications/${appId}.desktop
    install -Dm644 packaging/linux/${appId}.mime.xml $out/share/mime/packages/${appId}.xml
    mkdir -p $out/share/icons
    cp -r assets/app-icon/hicolor $out/share/icons/
    install -d $out/share/metainfo
    substitute packaging/linux/${appId}.metainfo.xml.in \
      $out/share/metainfo/${appId}.metainfo.xml \
      --subst-var-by VERSION ${version} \
      --subst-var-by DATE ${buildDate}

    # Licences for everything embedded in the binaries.
    doc=$out/share/doc/filmcraft
    for f in README.md LICENSE-MIT LICENSE-APACHE NOTICE ATTRIBUTION.md assets/*/OFL*.txt assets/*/LICENSE-*.txt; do
      if [ -f "$f" ]; then install -Dm644 "$f" "$doc/$(basename "$f")"; fi
    done
    if [ -d licenses ]; then cp -r licenses $doc/; fi
  ''
  + lib.optionalString (craft-fonts != null) ''
    for lic in ${toString craft-fonts}/fonts/*/OFL.txt; do
      install -Dm644 "$lic" "$doc/OFL-$(basename "$(dirname "$lic")").txt"
    done
  ''
  + lib.optionalString isLinux ''
    desktop-file-validate $out/share/applications/${appId}.desktop
    XDG_CACHE_HOME=$TMPDIR/.cache appstreamcli validate --no-net \
      $out/share/metainfo/${appId}.metainfo.xml

    # makeWrapper keeps the binaries working when the libs above are only dlopen'd.
    for bin in ${lib.concatStringsSep " " (map (b: "$out/bin/" + b) binaries)}; do
      wrapProgram "$bin" --prefix LD_LIBRARY_PATH : "${lib.makeLibraryPath runtimeLibs}"
    done
  '';

  passthru = {
    # Shared with the dev shell so `cargo run` inside `nix develop` finds the same dlopen'd libs.
    inherit runtimeLibs;
  };

  meta = {
    description = "Non-linear video editor";
    longDescription = ''
      FilmCraft is a non-linear video editor: multi-track timeline, titles, transitions, colour
      and audio mixing. It ships with filmcraft-cli, a headless renderer, command runner and MCP
      server for AI agents.
    '';
    homepage = "https://getartcraft.com/apps/filmcraft";
    license =
      with lib.licenses;
      [
        mit
        asl20
      ]
      ++ lib.optional (craft-fonts != null) ofl;
    sourceProvenance = with lib.sourceTypes; [ fromSource ];
    platforms = lib.platforms.linux;
    # `nix run` and the desktop entry both start the GUI.
    mainProgram = "filmcraft";
  };
}
