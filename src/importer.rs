use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use indicatif::{ProgressBar, ProgressStyle};
use std::path::PathBuf;

use crate::wpd;

pub struct ImportArgs {
    pub dest: PathBuf,
    pub count: Option<usize>,
    pub since: Option<NaiveDate>,
    pub dry_run: bool,
    pub list_only: bool,
    pub rename: bool,
    pub skip_existing: bool,
}

#[derive(Debug, Clone)]
pub struct PhotoItem {
    pub object_id: String,
    pub filename: String,
    pub size: u64,
    pub taken: Option<DateTime<Utc>>,
}

pub fn run_import(device_id: &str, args: ImportArgs) -> Result<()> {
    let device = wpd::open_device(device_id)?;
    let content = wpd::get_content(&device)?;

    println!("Scanning DCIM folders (newest first)...");

    // Find the DCIM folder
    let dcim_id = find_dcim(&content)?;

    // Collect photo items, newest first, up to the limit
    let limit = args.count.unwrap_or(usize::MAX);
    let items = collect_photos(&content, &dcim_id, limit, args.since.as_ref())?;

    if items.is_empty() {
        println!("No photos found matching the criteria.");
        return Ok(());
    }

    println!("Found {} item(s) to import.", items.len());

    if args.list_only || args.dry_run {
        print_list(&items);
        if args.dry_run {
            println!("[dry-run] No files written.");
        }
        return Ok(());
    }

    // Create destination directory
    std::fs::create_dir_all(&args.dest)
        .with_context(|| format!("Cannot create destination: {}", args.dest.display()))?;

    let pb = ProgressBar::new(items.len() as u64);
    pb.set_style(
        ProgressStyle::with_template(
            "{spinner:.green} [{bar:40.cyan/blue}] {pos}/{len} {msg}",
        )
        .unwrap()
        .progress_chars("=>-"),
    );

    let mut imported = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;

    for item in &items {
        let dest_name = if args.rename {
            renamed_filename(&item.filename, item.taken)
        } else {
            item.filename.clone()
        };

        let dest_path = args.dest.join(&dest_name);

        pb.set_message(dest_name.clone());

        if args.skip_existing && dest_path.exists() {
            skipped += 1;
            pb.inc(1);
            continue;
        }

        match wpd::transfer_object(&content, &item.object_id, &dest_path) {
            Ok(bytes) => {
                imported += 1;
                pb.inc(1);
                // Print size for feedback
                let _ = bytes;
            }
            Err(e) => {
                pb.println(format!("  ERROR {}: {:#}", item.filename, e));
                failed += 1;
                pb.inc(1);
            }
        }
    }

    pb.finish_and_clear();

    println!(
        "\nDone. {} imported, {} skipped, {} failed.",
        imported, skipped, failed
    );

    Ok(())
}

// ── DCIM discovery ────────────────────────────────────────────────────────────

/// Walk the device object tree to find the DCIM folder.
///
/// The iPhone object tree looks like:
///   DEVICE
///     └─ <storage functional object>   (content type varies — do NOT gate on it)
///           └─ DCIM
///                └─ 100APPLE / 101APPLE / …
///
/// We do a breadth-first search up to a reasonable depth rather than
/// assuming a fixed two-level structure.
pub fn find_dcim(content: &wpd::IPortableDeviceContent) -> Result<String> {
    // Get a shared properties handle — much cheaper than creating one per object.
    let properties = wpd::get_properties(content)?;
    find_dcim_bfs(content, &properties, "DEVICE", 4)
        .ok_or_else(|| anyhow::anyhow!(
            "Could not find DCIM folder on device. \
             Make sure the iPhone is unlocked and you tapped 'Trust This Computer'."
        ))
}

fn find_dcim_bfs(
    content: &wpd::IPortableDeviceContent,
    properties: &wpd::IPortableDeviceProperties,
    root: &str,
    max_depth: usize,
) -> Option<String> {
    let mut queue: std::collections::VecDeque<(String, usize)> = std::collections::VecDeque::new();
    queue.push_back((root.to_string(), 0));

    while let Some((id, depth)) = queue.pop_front() {
        if depth > max_depth {
            continue;
        }
        let children = wpd::list_children(content, &id).unwrap_or_default();
        for child_id in children {
            let name = wpd::read_name(properties, &child_id)
                .unwrap_or_default();
            if name.eq_ignore_ascii_case("DCIM") {
                return Some(child_id);
            }
            queue.push_back((child_id, depth + 1));
        }
    }
    None
}

/// Dump the raw WPD object tree to stdout — useful for diagnosing device structure.
pub fn dump_tree(content: &wpd::IPortableDeviceContent) {
    dump_node(content, "DEVICE", 0);
}

fn dump_node(content: &wpd::IPortableDeviceContent, id: &str, depth: usize) {
    let indent = "  ".repeat(depth);
    let props = wpd::read_properties(content, id).unwrap_or_default();
    let name = props.name.as_deref()
        .or(props.original_filename.as_deref())
        .unwrap_or("(no name)");
    let ct = props.content_type
        .map(|g| format!("{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
            g.data1, g.data2, g.data3,
            g.data4[0], g.data4[1], g.data4[2], g.data4[3],
            g.data4[4], g.data4[5], g.data4[6], g.data4[7]))
        .unwrap_or_else(|| "(unknown type)".to_string());
    println!("{}{} [{}]  id={}", indent, name, ct, id);

    if depth < 3 {
        let children = wpd::list_children(content, id).unwrap_or_default();
        for child in children {
            dump_node(content, &child, depth + 1);
        }
    }
}

// ── Photo collection ──────────────────────────────────────────────────────────

/// Enumerate DCIM subfolders in reverse-alphabetical order (101APPLE > 100APPLE),
/// collect photo/video items newest-first, stop when `limit` is reached or all
/// items before `since` are exhausted.
///
/// `progress_cb` is called after each folder is processed with
/// `(folders_done, folders_total, photos_found_so_far)`.
pub fn collect_photos(
    content: &wpd::IPortableDeviceContent,
    dcim_id: &str,
    limit: usize,
    since: Option<&NaiveDate>,
) -> Result<Vec<PhotoItem>> {
    collect_photos_with_progress(content, dcim_id, limit, since, &mut |_, _, _| {})
}

pub fn collect_photos_with_progress(
    content: &wpd::IPortableDeviceContent,
    dcim_id: &str,
    limit: usize,
    since: Option<&NaiveDate>,
    progress_cb: &mut dyn FnMut(usize, usize, usize),
) -> Result<Vec<PhotoItem>> {
    let mut folders = wpd::list_children(content, dcim_id)?;

    // Sort descending so highest-numbered folder (newest) comes first
    folders.sort_by(|a, b| {
        // Try to get folder names for sorting; fall back to object ID string sort
        b.cmp(a)
    });

    // But we want to sort by actual folder name, not object ID.
    // Fetch names and sort by name descending.
    let mut named_folders: Vec<(String, String)> = Vec::new(); // (name, id)
    for folder_id in &folders {
        let props = wpd::read_properties(content, folder_id).unwrap_or_default();
        let name = props
            .name
            .or(props.original_filename)
            .unwrap_or_else(|| folder_id.clone());
        named_folders.push((name, folder_id.clone()));
    }
    named_folders.sort_by(|a, b| b.0.cmp(&a.0)); // descending by name

    let mut results: Vec<PhotoItem> = Vec::new();
    let total_folders = named_folders.len();

    'outer: for (folder_idx, (_folder_name, folder_id)) in named_folders.iter().enumerate() {
        let mut file_items: Vec<PhotoItem> = Vec::new();

        let children = wpd::list_children(content, folder_id).unwrap_or_default();

        for child_id in &children {
            let props = wpd::read_properties(content, child_id).unwrap_or_default();

            let is_media = props
                .content_type
                .map(|ct| wpd::is_image_or_video(&ct))
                .unwrap_or(false);

            if !is_media {
                continue;
            }

            let filename = props
                .original_filename
                .or(props.name)
                .unwrap_or_else(|| child_id.clone());

            let taken = props.date_taken.map(filetime_to_datetime);

            // Filter by --since
            if let (Some(since_date), Some(dt)) = (since, taken) {
                let item_date = dt.date_naive();
                if item_date < *since_date {
                    // This item is too old; since folders are newest-first and files
                    // within a folder are roughly chronological, we skip the file
                    // but continue scanning (there may be newer files in same folder).
                    continue;
                }
            }

            file_items.push(PhotoItem {
                object_id: child_id.clone(),
                filename,
                size: props.size.unwrap_or(0),
                taken,
            });
        }

        // Sort files within folder newest-first
        file_items.sort_by(|a, b| b.taken.cmp(&a.taken));

        for item in file_items {
            results.push(item);
            if results.len() >= limit {
                break 'outer;
            }
        }

        progress_cb(folder_idx + 1, total_folders, results.len());
    }

    Ok(results)
}

// ── Utilities ─────────────────────────────────────────────────────────────────

pub fn filetime_to_datetime(filetime: i64) -> DateTime<Utc> {
    // FILETIME: 100-nanosecond intervals since 1601-01-01 00:00:00 UTC
    // Unix epoch: 1970-01-01 — offset is 116444736000000000 * 100ns intervals
    const EPOCH_DIFF: i64 = 116_444_736_000_000_000;
    let unix_nanos = (filetime - EPOCH_DIFF) * 100;
    let secs = unix_nanos / 1_000_000_000;
    let nsecs = (unix_nanos % 1_000_000_000) as u32;
    Utc.timestamp_opt(secs, nsecs)
        .single()
        .unwrap_or_else(Utc::now)
}

pub fn renamed_filename(original: &str, taken: Option<DateTime<Utc>>) -> String {
    if let Some(dt) = taken {
        let prefix = dt.format("%Y-%m-%d_%H-%M-%S");
        format!("{}_{}", prefix, original)
    } else {
        original.to_string()
    }
}

fn print_list(items: &[PhotoItem]) {
    println!("{:<40} {:>10}  {}", "Filename", "Size", "Date taken");
    println!("{}", "-".repeat(70));
    for item in items {
        let date_str = item
            .taken
            .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let size_kb = item.size / 1024;
        println!("{:<40} {:>8} KB  {}", item.filename, size_kb, date_str);
    }
}
