# Package Botanical for macOS

Run `packaging/macos/package.sh` from the repository root on a Mac with Xcode command-line tools
and the Rust targets for the architectures you want to package.

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
bash packaging/macos/package.sh                # Universal, for Apple silicon and Intel Macs
bash packaging/macos/package.sh --arch aarch64 # Apple silicon only
bash packaging/macos/package.sh --arch x86_64  # Intel only
```

The script writes a DMG containing `FilmCraft.app` and a ZIP containing `filmcraft-cli` to
`dist/release/` by default. The packaged app and executables still use the FilmCraft names.
Set `DIST` to choose an output directory. Pass `--skip-build` to package existing release
binaries for the selected architecture under `target/<target-triple>/release/`.

The default ad-hoc signature is suitable for testing on your Mac. For distribution to other Macs,
set `MACOS_SIGN_IDENTITY` to your Developer ID Application identity and provide `APPLE_ID`,
`APPLE_PASSWORD`, and `APPLE_TEAM_ID` for notarization. `MACOS_KEYCHAIN` can select the signing
keychain. To embed fonts from a local craft-fonts checkout, set `CRAFT_FONTS_DIR` before building.
The packager includes the embedded font licenses.

## Mac nightly bundle

The separate Apple silicon nightly tools build and verify a GUI-only archive. Use a clean checkout
and a prepared nightly identity. For a local build, the following derives that identity from the
checked-out commit and today's UTC date. Use fresh output directories if repeating the build.

```sh
export FILMCRAFT_BUILD_CHANNEL=nightly-v1
export FILMCRAFT_BUILD_SHA="$(git rev-parse HEAD)"
export FILMCRAFT_BUILD_DATE="$(date -u +%F)"
base_version=$(cargo xtask version | cut -d- -f1)
export FILMCRAFT_VERSION="$base_version-nightly.${FILMCRAFT_BUILD_DATE//-/}.1.1.g${FILMCRAFT_BUILD_SHA:0:12}"
export CARGO_TARGET_DIR="$PWD/target"
export DIST="$PWD/dist/nightly"
bash packaging/macos/nightly.sh --arch aarch64
bash packaging/macos/nightly-verify.sh --expect unsigned \
  --input "$DIST/filmcraft-$FILMCRAFT_VERSION-macos-aarch64-nightly.zip"
```

Run nightly compilation without signing credentials. The unsigned bundle is a build artifact.
`packaging/macos/nightly-sign.sh --help` describes the separate signing step.

Run `python3 -B packaging/nightly-tests.py` to check the Mac nightly bundle and signing tools.
For the local web editor, see the [browser build guide](web.md).
