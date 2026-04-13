# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Build & Run

```bash
cargo build                  # debug build
cargo build --release        # release build
cargo run                    # launch interactive TUI
cargo run -- --help          # show all CLI flags
cargo run -- --list-devices  # enumerate connected WPD devices
cargo run -- --debug-tree    # dump raw WPD object tree (diagnostics)
cargo clippy                 # lint
```

There are no automated tests. The device-facing code requires a real iPhone connected via USB (unlocked, Trust tapped).

## Architecture

The binary has two modes selected in `main.rs`: if any action flag is set (`--count`, `--since`, `--list`, `--dry-run`, `--list-devices`, `--debug-tree`), it runs the non-interactive CLI path; otherwise it launches the ratatui TUI.

**Module responsibilities:**

- `wpd.rs` — raw Windows Portable Devices (WPD/MTP) COM calls. All `unsafe` lives here. Wraps `IPortableDevice`, `IPortableDeviceContent`, `IPortableDeviceProperties`, `IPortableDeviceResources`. COM must be initialized (via `CoInitializeEx`) on the calling thread before any call here — done once in `main`.

- `device.rs` — thin façade over `wpd::enumerate_devices`; exists to give callers a stable `DeviceInfo` type without importing WPD types directly.

- `importer.rs` — device-agnostic photo-collection logic. `find_dcim` does a BFS to locate the DCIM root (handles classic `100APPLE` layout and newer `201401_a` layout). `collect_photos_inner` walks DCIM subfolders newest-first, sorts files within each folder by capture time, and stops early when the count limit is reached. `run_import` drives the full CLI import loop with an `indicatif` progress bar.

- `tui.rs` — interactive ratatui UI. Screen flow: `DeviceSelect → Scanning → FolderSelect → PhotoScan → PhotoList → DestInput → Importing → Done`. Background scans are driven by `std::sync::mpsc` channels; the UI thread polls them on each tick without blocking. The heavy scan work runs on a dedicated thread spawned in `spawn_scan` / `spawn_photo_scan`.

- `cli.rs` — `clap` argument struct only; no logic.

## Key design constraints

- **COM thread affinity**: All WPD COM objects are created and used on the same thread (the main thread). The background scan threads open their own `IPortableDevice` + `IPortableDeviceContent` because COM interfaces cannot be shared across threads without marshalling.
- **Newest-first ordering**: DCIM subfolders are sorted descending by name (alphabetical inversion). Files within each folder are sorted by `date_taken` descending. The `--since` filter skips files but does not stop scanning a folder early (files in a folder are not guaranteed monotonically ordered).
- **`read_name` vs `read_properties`**: `read_name` fetches only two property keys and is used during tree walks for speed. `read_properties` fetches all fields (size, date, content type) and is used only once per photo item during the photo-metadata scan.
- **Windows-only**: The `windows` crate features are limited to WPD, COM, and Shell/StructuredStorage. No cross-platform abstraction exists or is planned.
