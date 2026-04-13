# iphone-import

A fast Rust CLI and TUI for importing photos and videos from an iPhone connected via USB on Windows — **newest first**.

Windows' built-in photo importer enumerates your entire library from oldest to newest before showing anything. With 5 000+ photos this takes several minutes just to load. `iphone-import` solves this by traversing the iPhone's DCIM folders in reverse order and stopping as soon as it has collected the photos you asked for.

## Features

- **TUI mode** — interactive checklist, launch with no flags
- **CLI mode** — scriptable, import latest N photos or everything since a date
- Newest-first traversal: skips old photos entirely
- Skip files already present in the destination
- Optional date-prefix rename (`YYYY-MM-DD_HH-MM-SS_IMG_1234.jpg`)
- Progress bar with per-file status (imported / skipped / failed)
- Auto-detects device; waits for it to be connected if launched first

## Requirements

- Windows 10 / 11
- iPhone connected via USB, **screen unlocked**, "Trust This Computer" accepted
- No iTunes required — uses the Windows Portable Devices (WPD/MTP) API directly

## Installation

### Pre-built binary

Download the latest `iphone-import.exe` from the [Releases](../../releases) page and place it anywhere on your `PATH`.

### Build from source

```
cargo build --release
```

The binary is at `target/release/iphone-import.exe`.

Requires Rust 1.75+ and the MSVC toolchain (`rustup target add x86_64-pc-windows-msvc`).

## Usage

### Interactive TUI (recommended)

```
iphone-import
iphone-import -d C:\Photos\iPhone
```

Launches the full-screen TUI if no action flags are given.

**TUI flow:**

```
Device select  →  Scanning  →  Folder select  →  Photo scan  →  Photo list  →  Destination  →  Import
```

After the initial device scan, you choose which DCIM roll folders to include (default: all selected). This lets you skip old folders entirely and keep the photo-metadata scan fast.

| Key | Action |
|-----|--------|
| `↑` / `↓` or `j` / `k` | Navigate |
| `Space` | Toggle selected / deselected |
| `a` | Select all / deselect all |
| `d` | Deselect all folders older than the newest selected one |
| `r` | Toggle rename mode |
| `Enter` | Confirm / advance |
| `Esc` | Go back |
| `q` / `Ctrl+C` | Quit |

The device list refreshes every 2 seconds — you can start the TUI before plugging in the iPhone and it will detect it automatically.

### CLI mode

CLI mode activates when any action flag is present.

```
# Import the 20 most recent photos to C:\Photos
iphone-import -d C:\Photos -n 20

# Import everything taken on or after 2026-04-01
iphone-import -d C:\Photos --since 2026-04-01

# Preview without copying (dry run)
iphone-import -n 50 --list
iphone-import -n 50 --dry-run

# Rename files to YYYY-MM-DD_HH-MM-SS_<original>
iphone-import -d C:\Photos -n 20 --rename

# List all connected WPD devices
iphone-import --list-devices

# Use a specific device by index
iphone-import --device 1 -n 10
```

### All options

```
Usage: iphone-import.exe [OPTIONS]

Options:
  -d, --dest <DIR>      Destination directory [default: .]
  -n, --count <N>       Import the latest N photos/videos (newest first)
  -s, --since <DATE>    Only import items on or after this date (YYYY-MM-DD)
  -l, --list            List what would be imported without copying
  -r, --rename          Rename files to YYYY-MM-DD_HH-MM-SS_<original>
      --no-skip         Copy even if the file already exists in destination
      --dry-run         Simulate import, write nothing
      --list-devices    List all connected WPD devices and exit
      --device <INDEX>  Select device by index
      --debug-tree      Dump the raw WPD object tree (for diagnostics)
  -h, --help            Print help
  -V, --version         Print version
```

## How it works

iPhones present their photo library through the **Windows Portable Devices (WPD)** COM API over MTP/USB. The DCIM folder contains numbered sub-folders (`100APPLE`, `101APPLE`, … or `201401_a`, `202312_b`, … on newer iOS versions) where higher names correspond to newer photos.

`iphone-import` locates the DCIM root with a breadth-first search that handles classic and newer iOS folder layouts automatically. It then sorts the roll folders in descending order and reads files newest-first within each folder, stopping as soon as the requested count or date cutoff is reached. Windows' own importer does the opposite — it enumerates everything before displaying anything.

## License

MIT
