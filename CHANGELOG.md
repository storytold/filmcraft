# Changelog

## Unreleased

### Added

- Timeline view changes are included in dirty-project recovery snapshots and restored after an interruption.
- Timeline sliders now have project-scoped settings for zoom limits, playhead centering, alternate positions, minimap display and colours, drag speed, and shortcut bindings.

### Changed

- Clean view-only changes remain pending for the save or close prompt; bounded journal updates do not create auto-save versions or offer clean projects as crash recovery.
- Recovery candidate scans leave files untouched; stale clean sessions are removed during the explicit startup cleanup pass.
- Track-header controls remain clipped to the visible header while continuous track-height resizing stays available.
