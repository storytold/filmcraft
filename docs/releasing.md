# Releasing FilmCraft

Every push to the `release` branch runs `.github/workflows/release.yml`. The workflow builds
installers for macOS, Windows, Linux (AppImage, deb, rpm, tarball, Flatpak) and FreeBSD, plus
the web build, and creates or updates a **draft**
GitHub Release named `FilmCraft v<version>`. Nobody sees a draft until a maintainer publishes it.

User-facing names say **FilmCraft**. Files, binaries and ids stay lowercase
(`filmcraft-<version>-<platform>-<arch>.<ext>`, `ai.storyteller.filmcraft`).

## Cutting a release

1. **Bump the version** on `main`. It lives in exactly one place, `[workspace.package] version`
   in the root `Cargo.toml`; every crate inherits it and the packaging scripts read it from there:

   ```sh
   cargo xtask version                 # prints the current version, e.g. 0.2.1
   cargo xtask version set 0.3.0       # or 0.3.0-rc.1; updates Cargo.toml and Cargo.lock
   ```

   Commit the change (`Cargo.toml` + `Cargo.lock`) through the normal review flow, as a
   `Release: FilmCraft v0.3.0` commit whose message says what changed for users.
2. **Review the release trust boundary, then merge `main` into `release`** (or fast-forward it)
   and push. The stable workflow starts by itself. Compare the proposed tree with the
   **previous trusted release**, not a manifest from main. Review and preserve:
   - every transitive reusable workflow/action pin. The nightly signer no longer rides this sync:
     it runs on the dedicated `nightly-signer` branch (see below), but the `release` environment
     trusts both branches, so this review still covers everything that can reach it;
   - the macOS nightly signing scripts (`packaging/macos/nightly-sign.sh`, `nightly-verify.sh`,
     `nightly-lib.sh`, `import-cert.sh`) and entitlements, and the Linux public key
     `.github/nightly-linux-signing-key.asc`;
   - **every other workflow that can reach the `release` environment**, including reusable
     callees, dynamic environment selection and changed executable dependencies. A new
     workflow outside the named nightly paths is not exempt.

   Stop the sync if that closure is unreviewed. Actual top-level repository/event/branch checks
   and the existing environment restrictions provide authority, not permanent branch divergence.
3. **Wait for the draft.** When every job is done (macOS notarization is the slow part), the
   Releases page has a draft `FilmCraft v0.3.0`, targeting the pushed commit, with every artifact
   and `SHA256SUMS.txt`. The notes are generated from the merged pull requests.
4. **Check it.** Download an installer or two and read the job summaries. A `::warning::` there
   means a signing secret was missing and that artifact is unsigned.
5. **Publish** the draft in the GitHub UI. Publishing creates the `v0.3.0` tag. A version with a
   pre-release suffix (`-rc.1`) is marked as a pre-release.

Pushing to `release` again before you publish rebuilds the same draft and replaces its assets.
Once the draft is published, the workflow refuses to touch that version again: bump it first.

**Test runs:** *Actions › Release › Run workflow* runs the whole pipeline by hand. The optional
`version` input (such as `0.3.0-rc.1`) overrides `Cargo.toml` for that run only; each build job
applies it with `cargo xtask version set` before building. The signing jobs (macOS, Windows)
and the draft-release job run in the `release` environment, which only the `release` branch can
use, so pick that branch for a full run. Run from any other branch, it is a dry run: the jobs that
sign nothing (Linux, Flatpak, FreeBSD, web) build and upload their artifacts to the run, the
signing jobs are refused, and the draft-release job, which needs them, is skipped.

## What gets built

| Platform | Artifacts | Built on |
|---|---|---|
| macOS 11+ (Apple silicon, Intel, and universal) | `filmcraft-<v>-macos-<arch>.dmg`, `filmcraft-cli-<v>-macos-<arch>.zip` | `macos-15` |
| Windows x64 | `filmcraft-<v>-windows-x64.msi`, `filmcraft-<v>-windows-x64-portable.zip` | `windows-latest` |
| Windows x86 (32-bit) | `filmcraft-<v>-windows-x86.msi`, `filmcraft-<v>-windows-x86-portable.zip` | `windows-latest` |
| Windows on ARM64 | `filmcraft-<v>-windows-arm64.msi`, `filmcraft-<v>-windows-arm64-portable.zip` | `windows-latest` (cross-compiled) |
| Linux x86_64 | `filmcraft-<v>-linux-x86_64.{AppImage,deb,rpm,tar.gz}` | `ubuntu-22.04` |
| Linux aarch64 | `filmcraft-<v>-linux-aarch64.{AppImage,deb,rpm,tar.gz}` | `ubuntu-22.04-arm` |
| Linux riscv64 | `filmcraft-<v>-linux-riscv64.tar.gz` | `ubuntu-24.04`, cross-compiled (glibc 2.39+; CLI smoke-tested under QEMU) |
| AppImage updates | `filmcraft-<v>-linux-{x86_64,aarch64}.AppImage.zsync` | with the AppImage |
| Flatpak | `filmcraft-<v>-linux-x86_64.flatpak`, `filmcraft-<v>-linux-aarch64.flatpak` | `ubuntu-24.04`, `ubuntu-24.04-arm` (repackaged Linux tarball) |
| FreeBSD 15.1+ x86_64 | `filmcraft-<v>-freebsd-x86_64.tar.gz` | FreeBSD 15.1-STABLE VM on `ubuntu-latest` |
| Web | `filmcraft-web-<v>.zip`, a static site (see [`packaging/web/README.md`](../packaging/web/README.md)) | `ubuntu-latest` |

For macOS, `<arch>` is `aarch64` for Apple silicon, `x86_64` for Intel, or `universal` during the transition.

`filmcraft --version` and `filmcraft-cli --version` print the version from `Cargo.toml`.

**Fonts.** Every build job checks out [craft-fonts](https://github.com/storytold/craft-fonts) at a
pinned commit (`craft-fonts-ref` in `.github/workflows/release.yml` and `freebsd.yml`) and builds
with `CRAFT_FONTS_DIR` and `CRAFT_FONTS_REQUIRED=1`, so releases embed its fonts and fail
rather than ship without them (the web build embeds only the UI font, to stay small). The packages
carry each embedded font's licence (`copy_font_licences` in `packaging/env.sh`). Bump the pins
deliberately, in every job at once.

### macOS

`packaging/macos/package.sh` builds `aarch64-apple-darwin` and `x86_64-apple-darwin` with
`MACOSX_DEPLOYMENT_TARGET=11.0`, joins them with `lipo` and assembles `FilmCraft.app`:

- `Info.plist` is generated from `Info.plist.in` (bundle id `ai.storyteller.filmcraft`, the
  version and the build commit).
- **Signing** uses the hardened runtime and a secure timestamp, with the entitlements in
  `entitlements.plist`. The Developer ID certificate is imported into a temporary keychain by
  `packaging/macos/import-cert.sh`.
- **Notarization:** the app is sent with `xcrun notarytool submit`, then the ticket is stapled
  and checked with `stapler validate`. The app goes on a DMG (`hdiutil create`), which is
  signed and notarized too. Before notarizing it, the script mounts the DMG and checks the app in
  it, and a copy installed from it, with `codesign --verify --strict --deep` (an image made with
  `makehybrid` failed that, #882; `packaging/macos/dmg-test.sh` tests it on a Mac).
  The universal `filmcraft-cli` is signed the same way (without the app's
  entitlements) twice: inside the app at `Contents/MacOS/filmcraft-cli`, before the bundle is signed,
  and on its own, zipped, with the zip notarized.
  Its Finder window (background, icon size and positions) comes from
  [`packaging/macos/dmg/`](../packaging/macos/dmg/README.md), and its volume is named `FilmCraft`
  without the version, which the window's background needs; the DMG file name keeps the version.

Locally, without certificates, the script signs ad hoc and skips notarization, which is enough to
check the bundle and the DMG on your own Mac (`packaging/macos/package.sh`).

### Windows

`packaging/windows/package.ps1 -Arch x64|x86|arm64` builds with `+crt-static`, so neither the MSI
nor the portable zip needs the Visual C++ redistributable.

- `filmcraft.wxs` (WiX) is a dual-scope package: per-user by default into
  `%LOCALAPPDATA%\Programs\ArtCraft\FilmCraft`, per-machine into `Program Files\ArtCraft\FilmCraft` (`Program Files (x86)` for the 32-bit build)
  (see `packaging/windows/INSTALLATION.md`). It has a Start Menu shortcut and
  an App Paths entry (Win+R `filmcraft`). Same-version upgrades are allowed, so release candidates
  replace each other.
- The ARM64 build is cross-compiled on the x64 runner. `.github/workflows/windows-arm64.yml`
  installs that MSI on a Windows 11 ARM64 runner, runs `filmcraft-cli --version` natively and
  uninstalls.
- **Signing:** the shared craft-common-actions script (`actions/setup-windows-signing/sign.ps1`) signs the executables and then the `.msi` with
  `signtool`, using whichever material is present: a `.pfx` certificate (`WINDOWS_CERTIFICATE`,
  base64, and `WINDOWS_CERTIFICATE_PASSWORD`) or Azure Trusted Signing (the `AZURE_*` secrets). With
  neither, it warns and leaves the files unsigned, so test builds still produce installers.

### Linux

`packaging/linux/package.sh` builds the release binaries and packages them as an AppImage, a
`.deb` and an `.rpm` (with [nfpm](https://nfpm.goreleaser.com), from `nfpm.yaml`) and a plain
`.tar.gz` tree. The packages install both programs, the desktop entry, the AppStream metainfo, the
icons and the licence files.

The Linux tarball includes `install.sh`. Extract it, open a terminal in the extracted
directory and run `./install.sh` to install both programs and their desktop integration
under `~/.local` (no administrator permissions needed). The application-menu entry uses
the installed binary's absolute path; add `~/.local/bin` to `PATH` for terminal commands.
Run the installer again with `--replace-cli` to update a different CLI build. Without that flag
a conflicting CLI stops the install before either executable changes. A symlink or non-regular
file at the CLI path always requires a different prefix or moving the entry aside first.
For a system-wide installation, use
`sudo ./install.sh --prefix /usr/local`. A custom absolute `--prefix` is also supported;
its `share` directory must be in the desktop's data search path to appear in the menu.
Prefixes containing `=`, `%` or control characters are rejected for desktop-launcher compatibility.

The jobs run on `ubuntu-22.04`, the oldest GitHub-hosted image, so the binaries only need
glibc 2.35 or newer: Ubuntu 22.04+, Debian 12+, Fedora 36+ and RHEL 10. The deb (`libc6 (>= 2.35)`)
and the rpm (`glibc >= 2.35`) both declare that floor, so older systems refuse the install. Moving
the job to a newer image raises the floor, so do it deliberately and update `nfpm.yaml` with it.
After packaging, the job prints the `.deb`'s metadata and contents, runs `ldd` on the binary and
runs each AppImage with `--version`.

**AppImage updates.** Each AppImage embeds update information,
`gh-releases-zsync|storytold|filmcraft|latest|filmcraft-*-linux-<arch>.AppImage.zsync`, and
`appimagetool` writes the matching `.zsync` beside it (the job installs `zsync` for
`zsyncmake`). [AppImageUpdate](https://github.com/AppImageCommunity/AppImageUpdate) and
AppImageLauncher then fetch only the changed blocks from the newest published (non-pre-release)
release. The job checks both with `--appimage-updateinformation` and `test -s`.

**Flatpak.** The `flatpak` jobs (x86_64 on `ubuntu-24.04`, aarch64 on `ubuntu-24.04-arm`) run
`packaging/linux/flatpak-bundle.sh` on the Linux job's tarball: it installs the binaries with
`packaging/linux/flatpak/ai.storyteller.filmcraft.bundle.yml` into a single-file bundle,
`filmcraft-<v>-linux-<arch>.flatpak` (no Rust build, so it takes a minute), then installs it and
runs `filmcraft-cli --version` in the sandbox. Users install it with
`flatpak install --user <file>`; the freedesktop runtime comes from Flathub.
`packaging/linux/flatpak/ai.storyteller.filmcraft.yml` is the from-source manifest for a Flathub
submission (its header says how to build it). Both manifests must keep the same runtime and
`finish-args`, and install the same programs: the app and `filmcraft-cli`, which runs the
headless commands and the MCP server in the sandbox
(`flatpak run --command=filmcraft-cli ai.storyteller.filmcraft mcp`). packaging-lint checks this.

### FreeBSD

GitHub has no FreeBSD runners, so the `freebsd` job builds in a FreeBSD 15.1-STABLE VM
([vmactions/freebsd-vm](https://github.com/vmactions/freebsd-vm), pinned by commit) on
`ubuntu-latest`. `packaging/freebsd/package.sh` builds both programs and packs a
`/usr/local`-style tree as `filmcraft-<v>-freebsd-x86_64.tar.gz`; install it with
`tar -xzf filmcraft-<v>-freebsd-x86_64.tar.gz --strip-components 1 -C /usr/local`. The build needs
the packages listed in the job, including GTK 3 for the file dialogs and fontconfig. Playback and
recording use CPAL and require a running PulseAudio-compatible server. `.github/workflows/freebsd.yml` builds and packages the same
way nightly, so a FreeBSD break shows up before a release. `package.sh --dry-run` checks the
tree's layout with stub binaries on any OS (packaging-lint runs it).

### Web

The web job builds `apps/filmcraft-web` with `cargo xtask web` (the `wasm-bindgen` CLI must match
the crate's version exactly, `WASM_BINDGEN` in `xtask/src/main.rs`) and zips the static site with
`packaging/web/package.sh`. [`packaging/web/README.md`](../packaging/web/README.md) covers hosting.

## The draft release

The last job waits for every build, downloads their artifacts, writes `SHA256SUMS.txt` and creates
the draft `FilmCraft v<version>` with notes generated from the merged pull requests. If the draft
already exists, it replaces its assets and keeps it a draft. If that version is already published,
the job fails and asks for a version bump (`cargo xtask version set`).

## Secrets

The macOS, Windows and draft-release jobs run in the `release` environment, which only the
`release` branch can use and which holds the signing secrets. The other jobs sign nothing and get
no secrets. Every secret is optional: a missing one produces unsigned artifacts and a
warning, never a failed build.

| Secret | Used for |
|---|---|
| `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `KEYCHAIN_PASSWORD` | the Developer ID certificate (base64 `.p12`), imported into a temporary keychain |
| `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID` | notarization (`APPLE_PASSWORD` is an app-specific password) |
| `WINDOWS_CERTIFICATE`, `WINDOWS_CERTIFICATE_PASSWORD` | Windows signing with a `.pfx` |
| `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, `AZURE_SIGNING_ENDPOINT`, `AZURE_SIGNING_ACCOUNT`, `AZURE_CERT_PROFILE` | Windows signing with Azure Trusted Signing |

## Release-ref nightly preparation

The Windows, Linux and macOS source preparation is documented in
[`nightly-release-preparation.md`](nightly-release-preparation.md). It is not a qualified
signing or publication pipeline yet: `nightly.yml` and `nightly-sign.yml` are manual-dispatch only,
restricted to the five release managers by the installed `.github/nightly-signing-policy.json`,
with no schedule and no automatic signer; `nightly-dispatch.yml` only transports a completed
producer run. Stable `release.yml`, its schedule, tags, concurrency, environment values and rules
are unchanged.

`nightly-build.yml` is the secret-free hosted check (Windows and Linux always, macOS only behind
the `full-ci` label). The real Nightly is built by the shared producer and signed on `release` by
the shared signer, which calls this app's `packaging/macos/nightly-sign.sh` and
its own `actions/setup-windows-signing/sign.ps1 -Required`.

Activation (the policy, the `release` promotion, any signing or environment setup) is a separate
reviewed change and needs the project owner's ok.

## Flatpak OCI images

The release run builds and signs the Flatpak OCI images but pushes no registry tag
(`stage-flatpak-oci: true`, storytold/craft-common-actions#536). Publishing the draft starts the
Release workflow's `flatpak-oci` job, which pushes the staged images to
`ghcr.io/storytold/filmcraft` (`<version>-<arch>` and, for a stable version, `stable-<arch>`), so
nothing reaches Flatpak users while the release is a draft. Publish in the GitHub UI or with `gh`
as yourself: a release published with the workflow's `GITHUB_TOKEN` fires no `release` event. If
the job fails, rerun it, or run the Release workflow by hand on `release` with `flatpak-oci-tag`
set to the tag (`v1.2.3`). The staged images expire with the run's artifacts (90 days by default),
so publish before then, or push to `release` again to rebuild the draft.
