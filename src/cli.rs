use chrono::NaiveDate;
use clap::Parser;
use std::path::PathBuf;

/// Import photos from an iPhone connected via USB — newest first.
#[derive(Parser, Debug)]
#[command(name = "iphone-import", version, about)]
pub struct Args {
    /// Destination directory for imported photos
    #[arg(short, long, default_value = ".", value_name = "DIR")]
    pub dest: PathBuf,

    /// Import the latest N photos/videos (newest first)
    #[arg(short = 'n', long, value_name = "N")]
    pub count: Option<usize>,

    /// Only import items captured on or after this date (YYYY-MM-DD)
    #[arg(short, long, value_name = "DATE")]
    pub since: Option<NaiveDate>,

    /// Import only photos (exclude videos)
    #[arg(long, conflicts_with = "videos")]
    pub photos: bool,

    /// Import only videos (exclude photos)
    #[arg(long)]
    pub videos: bool,

    /// List what would be imported without copying any files
    #[arg(short, long)]
    pub list: bool,

    /// Rename files to YYYY-MM-DD_HH-MM-SS_<original> on import
    #[arg(short, long)]
    pub rename: bool,

    /// Do not skip files that already exist in the destination
    #[arg(long)]
    pub no_skip: bool,

    /// Simulate import without writing any files (implies --list)
    #[arg(long)]
    pub dry_run: bool,

    /// List all connected WPD devices and exit
    #[arg(long)]
    pub list_devices: bool,

    /// Select device by index (from --list-devices output)
    #[arg(long, value_name = "INDEX")]
    pub device: Option<usize>,

    /// Dump the raw WPD object tree of the device (for diagnostics)
    #[arg(long)]
    pub debug_tree: bool,
}
