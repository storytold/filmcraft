# ADR 0003: Finder document dispatch on macOS

**Status** — Proposed for #7217. Project owner approval is pending.

## Context

Finder can deliver a project to AppKit at launch or while FilmCraft is running.
The pinned winit owns the application delegate and offers no safe hook for
`application:openURLs:`. If AppKit handles the request instead of the existing
Apple event handler, a valid project can trigger a format error (#7035).

## Proposed decision

Extend [ADR 0001](0001-platform-ffi.md) only for the macOS
`filmcraft_platform::finder` module. Keep the crate-wide denial of unsafe code.
The exception covers observing application launch and installing the missing
document callback through the Objective-C runtime.

- Register on the main thread only for `WinitApplicationDelegate`. Preserve
  the delegate and any existing open method. Keep the Apple event handler
  and File → Open available if registration is skipped or fails.
- Keep Objective-C objects inside the module. The safe API delivers owned
  local paths through the existing intake, which retains the editor's
  unsaved-change checks.
- Document each unsafe block. Keep an installed method alive for the class
  lifetime and release the implementation if registration fails.
- Contain Rust unwinding in both AppKit callbacks, including URL conversion
  and delivery. Log a failure without retrying a partially delivered request.

Recheck the class name and open methods when updating winit. Retire this
exception when the event loop exposes native document requests safely.
