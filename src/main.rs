mod cli;
mod device;
mod importer;
mod wpd;

use anyhow::Result;
use clap::Parser;
use cli::Args;

fn main() -> Result<()> {
    let args = Args::parse();

    // Initialize COM for this thread (required for WPD)
    unsafe {
        windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        )
        .ok()?;
    }

    let result = run(args);

    unsafe {
        windows::Win32::System::Com::CoUninitialize();
    }

    result
}

fn run(args: Args) -> Result<()> {
    // Discover connected iPhone
    let devices = device::list_devices()?;

    if devices.is_empty() {
        anyhow::bail!(
            "No iPhone found. Make sure your iPhone is connected via USB, unlocked, and you have tapped 'Trust' on the device."
        );
    }

    if args.list_devices {
        println!("Connected devices:");
        for (i, d) in devices.iter().enumerate() {
            println!("  [{}] {}", i, d.friendly_name);
        }
        return Ok(());
    }

    // Pick device (first iPhone, or by index)
    let device_info = if let Some(idx) = args.device {
        devices
            .into_iter()
            .nth(idx)
            .ok_or_else(|| anyhow::anyhow!("Device index out of range"))?
    } else {
        // Prefer a device whose name contains "iPhone" or "Apple"
        let preferred = devices
            .iter()
            .position(|d| {
                let n = d.friendly_name.to_lowercase();
                n.contains("iphone") || n.contains("apple")
            })
            .unwrap_or(0);
        devices.into_iter().nth(preferred).unwrap()
    };

    println!("Using device: {}", device_info.friendly_name);

    let import_args = importer::ImportArgs {
        dest: args.dest,
        count: args.count,
        since: args.since,
        dry_run: args.dry_run,
        list_only: args.list,
        rename: args.rename,
        skip_existing: !args.no_skip,
    };

    importer::run_import(&device_info.device_id, import_args)
}
