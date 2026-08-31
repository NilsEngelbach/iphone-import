use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use indicatif::{ProgressBar, ProgressStyle};
use std::path::PathBuf;

use crate::wpd;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MediaFilter {
    #[default]
    All,
    Photos,
    Videos,
}

impl MediaFilter {
    pub fn allows(self, kind: MediaKind) -> bool {
        match self {
            MediaFilter::All => true,
            MediaFilter::Photos => kind == MediaKind::Image,
            MediaFilter::Videos => kind == MediaKind::Video,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MediaFilter::All => "all",
            MediaFilter::Photos => "photos only",
            MediaFilter::Videos => "videos only",
        }
    }
}

pub struct ImportArgs {
    pub dest: PathBuf,
    pub count: Option<usize>,
    pub since: Option<NaiveDate>,
    pub dry_run: bool,
    pub list_only: bool,
    pub rename: bool,
    pub skip_existing: bool,
    pub media: MediaFilter,
}

#[derive(Debug, Clone)]
pub struct PhotoItem {
    pub object_id: String,
    pub filename: String,
    pub size: u64,
    pub taken: Option<DateTime<Utc>>,
    pub kind: MediaKind,
}

pub fn run_import(device_id: &str, args: ImportArgs) -> Result<()> {
    let device = wpd::open_device(device_id)?;
    let content = wpd::get_content(&device)?;

    println!("Scanning DCIM folders (newest first)...");

    // Find the DCIM folder
    let dcim_id = find_dcim(&content)?;

    // Collect photo items, newest first, up to the limit
    let limit = args.count.unwrap_or(usize::MAX);
    let items = collect_photos(&content, &dcim_id, limit, args.since.as_ref(), args.media)?;

    if items.is_empty() {
        println!("No items found matching the criteria.");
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
    _max_depth: usize,
) -> Option<String> {
    // We do a strict 2-level walk (never touch photo files).
    // iPhone structures seen in the wild:
    //   A) DEVICE → <storage obj> → DCIM → 100APPLE/…     (classic)
    //   B) DEVICE → DCIM → 201401_a/…                      (flat, newer iOS)
    //   C) DEVICE → <storage obj> → 201401_a/…             (DCIM-less flat)
    //
    // Strategy:
    //   1. Check level-1 children for "DCIM" or photo-folder pattern.
    //   2. For each level-1 child check its children for same.
    //   3. If we find "DCIM" return it; if we find photo-folder pattern
    //      return the *parent* (it acts as the DCIM container).

    let level1 = wpd::list_children(content, root).unwrap_or_default();

    // Pass 1 — look for an explicit DCIM node at level 1
    for id1 in &level1 {
        let name1 = wpd::read_name(properties, id1).unwrap_or_default();
        if name1.eq_ignore_ascii_case("DCIM") {
            return Some(id1.clone());
        }
    }

    // Pass 2 — look inside each level-1 child
    for id1 in &level1 {
        let level2 = wpd::list_children(content, id1).unwrap_or_default();
        let mut photo_folder_count = 0usize;
        let mut dcim_found: Option<String> = None;

        for id2 in &level2 {
            let name2 = wpd::read_name(properties, id2).unwrap_or_default();
            if name2.eq_ignore_ascii_case("DCIM") {
                dcim_found = Some(id2.clone());
                break;
            }
            // Matches Apple roll-folder pattern: 6 digits + "_" + letter(s), e.g. 201401_a
            if looks_like_photo_folder(&name2) {
                photo_folder_count += 1;
            }
        }

        if let Some(dcim_id) = dcim_found {
            return Some(dcim_id);
        }
        // If most children look like photo roll folders, treat this node as the DCIM container
        if photo_folder_count >= 2 {
            return Some(id1.clone());
        }
    }

    // Pass 3 — level-1 itself contains photo-roll folders (structure B without explicit DCIM)
    {
        let mut photo_folder_count = 0usize;
        for id1 in &level1 {
            let name1 = wpd::read_name(properties, id1).unwrap_or_default();
            if looks_like_photo_folder(&name1) {
                photo_folder_count += 1;
            }
        }
        if photo_folder_count >= 2 {
            // root itself is the DCIM-equivalent container
            return Some(root.to_string());
        }
    }

    None
}

/// Returns true for Apple camera roll folder names like "201401_a", "100APPLE", "101APPLE".
fn looks_like_photo_folder(name: &str) -> bool {
    let b = name.as_bytes();
    // Classic: 100APPLE … 999APPLE (3 digits + letters)
    if b.len() >= 4 && b[..3].iter().all(|c| c.is_ascii_digit()) && b[3..].iter().all(|c| c.is_ascii_alphabetic()) {
        return true;
    }
    // Newer iOS: 201401_a, 202312_b, … (6 digits + "_" + letters)
    if b.len() >= 8 {
        let underscore_pos = b[6..].iter().position(|&c| c == b'_');
        if let Some(u) = underscore_pos {
            let u = u + 6;
            if b[..6].iter().all(|c| c.is_ascii_digit())
                && u + 1 < b.len()
                && b[u + 1..].iter().all(|c| c.is_ascii_alphabetic())
            {
                return true;
            }
        }
    }
    false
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

/// A DCIM roll folder (e.g. "201401_a" or "100APPLE").
#[derive(Debug, Clone)]
pub struct FolderItem {
    pub folder_id: String,
    pub name: String,
}

/// List DCIM roll folders sorted newest-first (descending name).
/// This is cheap: only one `list_children` call + one `read_name` per folder.
pub fn list_dcim_folders(
    content: &wpd::IPortableDeviceContent,
    dcim_id: &str,
) -> Result<Vec<FolderItem>> {
    let properties = wpd::get_properties(content)?;
    let folder_ids = wpd::list_children(content, dcim_id)?;
    let mut named: Vec<FolderItem> = folder_ids
        .into_iter()
        .map(|id| {
            let name = wpd::read_name(&properties, &id).unwrap_or_else(|| id.clone());
            FolderItem { folder_id: id, name }
        })
        .collect();
    named.sort_by(|a, b| b.name.cmp(&a.name)); // newest-first
    Ok(named)
}

/// Collect media items from a specific set of folder IDs (by index into a folder list).
/// `progress_cb(folders_done, folders_total, items_found)`
pub fn collect_photos_from_folders(
    content: &wpd::IPortableDeviceContent,
    folders: &[FolderItem],
    limit: usize,
    since: Option<&NaiveDate>,
    filter: MediaFilter,
    progress_cb: &mut dyn FnMut(usize, usize, usize),
) -> Result<Vec<PhotoItem>> {
    collect_photos_inner(content, folders, limit, since, filter, progress_cb)
}

/// Enumerate DCIM subfolders in reverse-alphabetical order (101APPLE > 100APPLE),
/// collect media items newest-first, stop when `limit` is reached or all
/// items before `since` are exhausted.
///
/// `progress_cb` is called after each folder is processed with
/// `(folders_done, folders_total, items_found_so_far)`.
pub fn collect_photos(
    content: &wpd::IPortableDeviceContent,
    dcim_id: &str,
    limit: usize,
    since: Option<&NaiveDate>,
    filter: MediaFilter,
) -> Result<Vec<PhotoItem>> {
    collect_photos_with_progress(content, dcim_id, limit, since, filter, &mut |_, _, _| {})
}

pub fn collect_photos_with_progress(
    content: &wpd::IPortableDeviceContent,
    dcim_id: &str,
    limit: usize,
    since: Option<&NaiveDate>,
    filter: MediaFilter,
    progress_cb: &mut dyn FnMut(usize, usize, usize),
) -> Result<Vec<PhotoItem>> {
    let folders = list_dcim_folders(content, dcim_id)?;
    collect_photos_inner(content, &folders, limit, since, filter, progress_cb)
}

fn collect_photos_inner(
    content: &wpd::IPortableDeviceContent,
    named_folders: &[FolderItem],
    limit: usize,
    since: Option<&NaiveDate>,
    filter: MediaFilter,
    progress_cb: &mut dyn FnMut(usize, usize, usize),
) -> Result<Vec<PhotoItem>> {

    let mut results: Vec<PhotoItem> = Vec::new();
    let total_folders = named_folders.len();

    'outer: for (folder_idx, folder) in named_folders.iter().enumerate() {
        let mut file_items: Vec<PhotoItem> = Vec::new();

        let children = wpd::list_children(content, &folder.folder_id).unwrap_or_default();

        for child_id in &children {
            let props = wpd::read_properties(content, child_id).unwrap_or_default();

            let filename = props
                .original_filename
                .or(props.name)
                .unwrap_or_else(|| child_id.clone());

            let Some(kind) = classify_media(props.content_type.as_ref(), &filename) else {
                continue;
            };

            if !filter.allows(kind) {
                continue;
            }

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
                kind,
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

// ── Media classification ──────────────────────────────────────────────────────

/// Classify an object as image or video. Trusts the WPD content type when it is
/// a known image/video type; falls back to the file extension otherwise (some
/// devices report unexpected content types for videos).
fn classify_media(content_type: Option<&windows::core::GUID>, filename: &str) -> Option<MediaKind> {
    if let Some(ct) = content_type {
        if wpd::is_image(ct) {
            return Some(MediaKind::Image);
        }
        if wpd::is_video(ct) {
            return Some(MediaKind::Video);
        }
    }
    kind_from_extension(filename)
}

fn kind_from_extension(filename: &str) -> Option<MediaKind> {
    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())?;
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "heic" | "heif" | "gif" | "tiff" | "tif" | "bmp" | "dng" => {
            Some(MediaKind::Image)
        }
        "mov" | "mp4" | "m4v" | "avi" | "3gp" => Some(MediaKind::Video),
        _ => None,
    }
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
    println!("{:<40} {:<5} {:>10}  Date taken", "Filename", "Type", "Size");
    println!("{}", "-".repeat(75));
    for item in items {
        let kind_str = match item.kind {
            MediaKind::Image => "IMG",
            MediaKind::Video => "VID",
        };
        let date_str = item
            .taken
            .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let size_kb = item.size / 1024;
        println!("{:<40} {:<5} {:>8} KB  {}", item.filename, kind_str, size_kb, date_str);
    }
}
