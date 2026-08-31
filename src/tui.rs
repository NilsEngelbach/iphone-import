/// Interactive TUI for iphone-import.
///
/// Flow:
///   DeviceSelect  →  Scanning  →  FolderSelect  →  PhotoScan  →  PhotoList  →  DestInput  →  Importing  →  Done
use anyhow::Result;
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Alignment, Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Cell, Clear, Gauge, List, ListItem, ListState, Paragraph, Row,
        Table, TableState, Wrap,
    },
};
use std::{
    io,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

use crate::{
    device::{self, DeviceInfo},
    importer::{self, FolderItem, MediaFilter, MediaKind, PhotoItem, renamed_filename},
    wpd,
};

// ── Palette ───────────────────────────────────────────────────────────────────

const ACCENT: Color = Color::Cyan;
const HIGHLIGHT_BG: Color = Color::DarkGray;
const OK: Color = Color::Green;
const ERR: Color = Color::Red;
const DIM: Color = Color::Gray;

// ── App state ─────────────────────────────────────────────────────────────────

enum Screen {
    DeviceSelect {
        devices: Vec<DeviceInfo>,
        list_state: ListState,
        error: Option<String>,
    },
    /// Fast scan: find DCIM and list roll folders (no photo metadata).
    Scanning {
        device_id: String,
        device_name: String,
        spinner_tick: u8,
        started: Instant,
        rx: mpsc::Receiver<ScanMsg>,
        status: String,
    },
    /// User picks which roll folders to import from.
    FolderSelect {
        device_id: String,
        device_name: String,
        folders: Vec<SelectableFolder>,
        list_state: ListState,
        rename: bool,
    },
    /// Second scan: read photo metadata only from the selected folders.
    PhotoScan {
        device_id: String,
        device_name: String,
        spinner_tick: u8,
        started: Instant,
        rx: mpsc::Receiver<ScanMsg>,
        status: String,
        folders_done: usize,
        folders_total: usize,
        photos_found: usize,
        rename: bool,
    },
    PhotoList {
        device_id: String,
        items: Vec<SelectableItem>,
        table_state: TableState,
        rename: bool,
        filter: MediaFilter,
    },
    DestInput {
        device_id: String,
        all_items: Vec<SelectableItem>,
        selected_items: Vec<PhotoItem>,
        rename: bool,
        filter: MediaFilter,
        input: String,
        cursor_pos: usize,
        error: Option<String>,
    },
    Importing {
        items: Vec<(PhotoItem, PathBuf)>,
        progress: usize,
        total: usize,
        log: Vec<String>,
        done: bool,
        imported: usize,
        skipped: usize,
        failed: usize,
    },
}

struct SelectableFolder {
    folder: FolderItem,
    selected: bool,
}

struct SelectableItem {
    photo: PhotoItem,
    selected: bool,
}

pub struct App {
    screen: Screen,
    should_quit: bool,
    last_device_poll: Instant,
}

// ── Entry point ───────────────────────────────────────────────────────────────

pub fn run(preselected_device: Option<usize>) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let devices = device::list_devices()?;
    let initial_screen = if devices.is_empty() {
        Screen::DeviceSelect {
            devices: vec![],
            list_state: ListState::default(),
            error: None,
        }
    } else if let Some(idx) = preselected_device {
        let d = &devices[idx.min(devices.len() - 1)];
        let rx = spawn_scan(d.device_id.clone());
        Screen::Scanning {
            device_id: d.device_id.clone(),
            device_name: d.friendly_name.clone(),
            spinner_tick: 0,
            started: Instant::now(),
            rx,
            status: String::new(),
        }
    } else if devices.len() == 1 {
        let d = &devices[0];
        let rx = spawn_scan(d.device_id.clone());
        Screen::Scanning {
            device_id: d.device_id.clone(),
            device_name: d.friendly_name.clone(),
            spinner_tick: 0,
            started: Instant::now(),
            rx,
            status: String::new(),
        }
    } else {
        let mut ls = ListState::default();
        ls.select(Some(0));
        Screen::DeviceSelect {
            devices,
            list_state: ls,
            error: None,
        }
    };

    let mut app = App {
        screen: initial_screen,
        should_quit: false,
        last_device_poll: Instant::now(),
    };

    // Draw at ~15 fps (66 ms). The spinner uses the same interval.
    let tick = Duration::from_millis(66);
    let mut last_tick = Instant::now();

    // Initial draw
    terminal.draw(|f| ui(f, &mut app))?;

    loop {
        // Block until either an event arrives or the tick deadline expires.
        let timeout = tick.saturating_sub(last_tick.elapsed());
        let mut needs_redraw = false;

        if event::poll(timeout)? {
            // Drain all pending events so fast key-repeats don't pile up.
            loop {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        handle_key(&mut app, key.code, key.modifiers)?;
                        needs_redraw = true;
                    }
                    Event::Resize(_, _) => {
                        needs_redraw = true;
                    }
                    _ => {}
                }
                // Stop draining once there's nothing left.
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }

        if last_tick.elapsed() >= tick {
            tick_update(&mut app)?;
            last_tick = Instant::now();
            needs_redraw = true;
        }

        if app.should_quit {
            break;
        }

        if needs_redraw {
            terminal.draw(|f| ui(f, &mut app))?;
        }
    }

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    Ok(())
}

// ── Tick update (background work) ────────────────────────────────────────────

const DEVICE_POLL_INTERVAL: Duration = Duration::from_secs(2);

fn tick_update(app: &mut App) -> Result<()> {
    // Re-poll devices every 2 s while on the device-select screen so the user
    // can plug in the iPhone after launching the TUI.
    if matches!(&app.screen, Screen::DeviceSelect { .. })
        && app.last_device_poll.elapsed() >= DEVICE_POLL_INTERVAL
    {
        app.last_device_poll = Instant::now();
        if let Ok(fresh) = device::list_devices() {
            let prev_count = if let Screen::DeviceSelect { devices, .. } = &app.screen {
                devices.len()
            } else {
                0
            };

            if let Screen::DeviceSelect { devices, list_state, error } = &mut app.screen {
                // Preserve the selected index if it still makes sense.
                let prev_sel = list_state.selected().unwrap_or(0);
                *devices = fresh;
                if devices.is_empty() {
                    list_state.select(None);
                } else {
                    list_state.select(Some(prev_sel.min(devices.len() - 1)));
                    // Clear any scan error once a device is visible again.
                    *error = None;
                }
            }

            // Auto-advance only when the list transitions from empty → exactly 1 device.
            // If there were already devices shown, let the user make the choice.
            if prev_count == 0 {
                if let Screen::DeviceSelect { devices, .. } = &app.screen {
                    if devices.len() == 1 {
                        let device_id = devices[0].device_id.clone();
                        let device_name = devices[0].friendly_name.clone();
                        let rx = spawn_scan(device_id.clone());
                        app.screen = Screen::Scanning {
                            device_id,
                            device_name,
                            spinner_tick: 0,
                            started: Instant::now(),
                            rx,
                            status: String::new(),
                        };
                    }
                }
            }
        }
    }

    match &mut app.screen {
        Screen::Scanning {
            device_id,
            device_name,
            spinner_tick,
            rx,
            status,
            ..
        } => {
            *spinner_tick = spinner_tick.wrapping_add(1);
            loop {
                match rx.try_recv() {
                    Ok(ScanMsg::Status(s)) => { *status = s; }
                    Ok(ScanMsg::Folders(Ok(folders))) => {
                        let mut ls = ListState::default();
                        if !folders.is_empty() { ls.select(Some(0)); }
                        app.screen = Screen::FolderSelect {
                            device_id: device_id.clone(),
                            device_name: device_name.clone(),
                            folders: folders
                                .into_iter()
                                .map(|f| SelectableFolder { folder: f, selected: true })
                                .collect(),
                            list_state: ls,
                            rename: false,
                        };
                        break;
                    }
                    Ok(ScanMsg::Folders(Err(e))) | Ok(ScanMsg::Done(Err(e))) => {
                        let mut ls = ListState::default();
                        let devices = device::list_devices().unwrap_or_default();
                        if !devices.is_empty() { ls.select(Some(0)); }
                        app.screen = Screen::DeviceSelect {
                            devices,
                            list_state: ls,
                            error: Some(format!("{:#}", e)),
                        };
                        app.last_device_poll = Instant::now();
                        break;
                    }
                    Ok(ScanMsg::Progress(..)) | Ok(ScanMsg::Done(Ok(_))) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        let mut ls = ListState::default();
                        let devices = device::list_devices().unwrap_or_default();
                        if !devices.is_empty() { ls.select(Some(0)); }
                        app.screen = Screen::DeviceSelect {
                            devices,
                            list_state: ls,
                            error: Some("Scan thread crashed unexpectedly.".into()),
                        };
                        app.last_device_poll = Instant::now();
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
        }

        Screen::PhotoScan {
            device_id,
            device_name: _,
            spinner_tick,
            rx,
            status,
            folders_done,
            folders_total,
            photos_found,
            rename,
            ..
        } => {
            *spinner_tick = spinner_tick.wrapping_add(1);
            loop {
                match rx.try_recv() {
                    Ok(ScanMsg::Status(s)) => { *status = s; }
                    Ok(ScanMsg::Progress(done, total, found)) => {
                        *folders_done = done;
                        *folders_total = total;
                        *photos_found = found;
                    }
                    Ok(ScanMsg::Done(Ok(photos))) => {
                        let device_id = device_id.clone();
                        let rename = *rename;
                        let mut ts = TableState::default();
                        if !photos.is_empty() { ts.select(Some(0)); }
                        app.screen = Screen::PhotoList {
                            device_id,
                            items: photos
                                .into_iter()
                                .map(|p| SelectableItem { photo: p, selected: true })
                                .collect(),
                            table_state: ts,
                            rename,
                            filter: MediaFilter::All,
                        };
                        break;
                    }
                    Ok(ScanMsg::Done(Err(e))) | Ok(ScanMsg::Folders(Err(e))) => {
                        let mut ls = ListState::default();
                        let devices = device::list_devices().unwrap_or_default();
                        if !devices.is_empty() { ls.select(Some(0)); }
                        app.screen = Screen::DeviceSelect {
                            devices,
                            list_state: ls,
                            error: Some(format!("{:#}", e)),
                        };
                        app.last_device_poll = Instant::now();
                        break;
                    }
                    Ok(ScanMsg::Folders(Ok(_))) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        let mut ls = ListState::default();
                        let devices = device::list_devices().unwrap_or_default();
                        if !devices.is_empty() { ls.select(Some(0)); }
                        app.screen = Screen::DeviceSelect {
                            devices,
                            list_state: ls,
                            error: Some("Scan thread crashed unexpectedly.".into()),
                        };
                        app.last_device_poll = Instant::now();
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
        }

        Screen::Importing {
            items,
            progress,
            total,
            log,
            done,
            imported,
            skipped,
            failed,
        } => {
            if *done {
                return Ok(());
            }
            let idx = *progress;
            if idx >= *total {
                *done = true;
                return Ok(());
            }

            let (photo, dest_path) = &items[idx];

            if dest_path.exists() {
                log.push(format!("SKIP  {}", photo.filename));
                *skipped += 1;
            } else {
                // We need the device content handle — but we stored dest_path already.
                // Re-open the device for each file (simple but not optimal).
                // A better approach would store the content handle in the screen, but
                // COM interfaces aren't Send so we keep it simple.
                match do_transfer(photo, dest_path) {
                    Ok(_) => {
                        log.push(format!("OK    {}", photo.filename));
                        *imported += 1;
                    }
                    Err(e) => {
                        log.push(format!("ERR   {} — {}", photo.filename, e));
                        *failed += 1;
                    }
                }
            }

            *progress += 1;
            if *progress >= *total {
                *done = true;
            }
        }

        _ => {}
    }
    Ok(())
}

enum ScanMsg {
    Status(String),
    /// Folder-list scan complete: list of roll folders.
    Folders(Result<Vec<FolderItem>>),
    /// Photo scan progress: (folders_done, folders_total, photos_found)
    Progress(usize, usize, usize),
    /// Photo scan complete.
    Done(Result<Vec<PhotoItem>>),
}

/// Spawn a background thread that opens the device, finds DCIM, and lists roll folders.
/// Cheap: no photo metadata is read.
fn spawn_scan(device_id: String) -> mpsc::Receiver<ScanMsg> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
        let tx2 = tx.clone();
        let result: Result<Vec<FolderItem>> = (|| {
            let _ = tx2.send(ScanMsg::Status("Opening device…".into()));
            let device = wpd::open_device(&device_id)?;
            let content = wpd::get_content(&device)?;
            let _ = tx2.send(ScanMsg::Status("Finding DCIM folder…".into()));
            let dcim_id = importer::find_dcim(&content)?;
            let _ = tx2.send(ScanMsg::Status("Listing folders…".into()));
            importer::list_dcim_folders(&content, &dcim_id)
        })();
        unsafe { windows::Win32::System::Com::CoUninitialize() };
        let _ = tx.send(ScanMsg::Folders(result));
    });
    rx
}

/// Spawn a background thread that reads photo metadata from the given folders.
fn spawn_photo_scan(device_id: String, folders: Vec<FolderItem>) -> mpsc::Receiver<ScanMsg> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
        let tx2 = tx.clone();
        let result: Result<Vec<PhotoItem>> = (|| {
            let _ = tx2.send(ScanMsg::Status("Opening device…".into()));
            let device = wpd::open_device(&device_id)?;
            let content = wpd::get_content(&device)?;
            let _ = tx2.send(ScanMsg::Status("Reading items…".into()));
            importer::collect_photos_from_folders(
                &content,
                &folders,
                usize::MAX,
                None,
                MediaFilter::All,
                &mut |done, total, found| {
                    let _ = tx2.send(ScanMsg::Progress(done, total, found));
                },
            )
        })();
        unsafe { windows::Win32::System::Com::CoUninitialize() };
        let _ = tx.send(ScanMsg::Done(result));
    });
    rx
}

fn do_transfer(photo: &PhotoItem, dest_path: &PathBuf) -> Result<u64> {
    // Re-open device — not ideal but keeps everything single-threaded/simple
    // The device_id isn't stored in PhotoItem; we stored it in dest context.
    // We work around this by storing it in a thread-local set during import.
    CURRENT_DEVICE_ID.with(|id| {
        let device_id = id.borrow().clone();
        let device = wpd::open_device(&device_id)?;
        let content = wpd::get_content(&device)?;
        wpd::transfer_object(&content, &photo.object_id, dest_path)
    })
}

thread_local! {
    static CURRENT_DEVICE_ID: std::cell::RefCell<String> = std::cell::RefCell::new(String::new());
}

// ── Key handling ──────────────────────────────────────────────────────────────

fn handle_key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Result<()> {
    // Global quit
    if code == KeyCode::Char('q') && modifiers == KeyModifiers::NONE {
        if !matches!(&app.screen, Screen::Importing { done: false, .. }) {
            app.should_quit = true;
            return Ok(());
        }
    }
    if code == KeyCode::Char('c') && modifiers == KeyModifiers::CONTROL {
        app.should_quit = true;
        return Ok(());
    }

    match &mut app.screen {
        // ── Device select ────────────────────────────────────────────────────
        Screen::DeviceSelect { devices, list_state, .. } => {
            let len = devices.len();
            if len == 0 {
                return Ok(());
            }
            match code {
                KeyCode::Down | KeyCode::Char('j') => {
                    let i = list_state.selected().unwrap_or(0);
                    list_state.select(Some((i + 1).min(len - 1)));
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    let i = list_state.selected().unwrap_or(0);
                    list_state.select(Some(i.saturating_sub(1)));
                }
                KeyCode::Enter => {
                    if let Some(idx) = list_state.selected() {
                        let device_id = devices[idx].device_id.clone();
                        let device_name = devices[idx].friendly_name.clone();
                        let rx = spawn_scan(device_id.clone());
                        app.screen = Screen::Scanning {
                            device_id,
                            device_name,
                            spinner_tick: 0,
                            started: Instant::now(),
                            rx,
                            status: String::new(),
                        };
                    }
                }
                _ => {}
            }
        }

        // ── Scanning / PhotoScan: no interaction ────────────────────────────
        Screen::Scanning { .. } | Screen::PhotoScan { .. } => {}

        // ── Folder select ─────────────────────────────────────────────────────
        Screen::FolderSelect {
            device_id,
            device_name,
            folders,
            list_state,
            rename,
        } => {
            let len = folders.len();
            match code {
                KeyCode::Down | KeyCode::Char('j') => {
                    let i = list_state.selected().unwrap_or(0);
                    list_state.select(Some((i + 1).min(len.saturating_sub(1))));
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    let i = list_state.selected().unwrap_or(0);
                    list_state.select(Some(i.saturating_sub(1)));
                }
                KeyCode::Char(' ') => {
                    if let Some(i) = list_state.selected() {
                        folders[i].selected = !folders[i].selected;
                    }
                }
                KeyCode::Char('a') => {
                    let all = folders.iter().all(|f| f.selected);
                    for f in folders.iter_mut() { f.selected = !all; }
                }
                KeyCode::Char('r') => {
                    *rename = !*rename;
                }
                KeyCode::Esc => {
                    // Back to device select
                    let mut ls = ListState::default();
                    let devices = device::list_devices().unwrap_or_default();
                    if !devices.is_empty() { ls.select(Some(0)); }
                    app.screen = Screen::DeviceSelect {
                        devices,
                        list_state: ls,
                        error: None,
                    };
                }
                KeyCode::Enter => {
                    let selected_folders: Vec<FolderItem> = folders
                        .iter()
                        .filter(|f| f.selected)
                        .map(|f| f.folder.clone())
                        .collect();
                    if selected_folders.is_empty() { return Ok(()); }
                    let rx = spawn_photo_scan(device_id.clone(), selected_folders);
                    app.screen = Screen::PhotoScan {
                        device_id: device_id.clone(),
                        device_name: device_name.clone(),
                        spinner_tick: 0,
                        started: Instant::now(),
                        rx,
                        status: String::new(),
                        folders_done: 0,
                        folders_total: 0,
                        photos_found: 0,
                        rename: *rename,
                    };
                }
                _ => {}
            }
        }

        // ── Photo list ────────────────────────────────────────────────────────
        Screen::PhotoList {
            device_id,
            items,
            table_state,
            rename,
            filter,
        } => {
            let visible: Vec<usize> = items
                .iter()
                .enumerate()
                .filter(|(_, it)| filter.allows(it.photo.kind))
                .map(|(i, _)| i)
                .collect();
            let len = visible.len();
            match code {
                KeyCode::Down | KeyCode::Char('j') => {
                    let i = table_state.selected().unwrap_or(0);
                    table_state.select(Some((i + 1).min(len.saturating_sub(1))));
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    let i = table_state.selected().unwrap_or(0);
                    table_state.select(Some(i.saturating_sub(1)));
                }
                KeyCode::Char(' ') => {
                    if let Some(&idx) = table_state.selected().and_then(|vi| visible.get(vi)) {
                        items[idx].selected = !items[idx].selected;
                    }
                }
                KeyCode::Char('a') => {
                    let all = visible.iter().all(|&i| items[i].selected);
                    for &i in &visible {
                        items[i].selected = !all;
                    }
                }
                KeyCode::Char('v') => {
                    *filter = if *filter == MediaFilter::Videos {
                        MediaFilter::All
                    } else {
                        MediaFilter::Videos
                    };
                    clamp_selection(table_state, len);
                }
                KeyCode::Char('p') => {
                    *filter = if *filter == MediaFilter::Photos {
                        MediaFilter::All
                    } else {
                        MediaFilter::Photos
                    };
                    clamp_selection(table_state, len);
                }
                KeyCode::Char('r') => {
                    *rename = !*rename;
                }
                // Deselect everything older than (below) the current row.
                // Items are sorted newest-first, so rows > cursor are older.
                KeyCode::Char('o') => {
                    if let Some(vi) = table_state.selected() {
                        for &idx in visible.iter().skip(vi + 1) {
                            items[idx].selected = false;
                        }
                    }
                }
                KeyCode::Enter => {
                    let selected: Vec<PhotoItem> = items
                        .iter()
                        .filter(|i| i.selected && filter.allows(i.photo.kind))
                        .map(|i| i.photo.clone())
                        .collect();
                    if selected.is_empty() {
                        return Ok(());
                    }
                    let device_id = device_id.clone();
                    let rename = *rename;
                    let filter = *filter;
                    let default_dest = dirs_next_dest();
                    // Move all items to DestInput for back-navigation
                    let all_items = std::mem::take(items);
                    app.screen = Screen::DestInput {
                        device_id,
                        all_items,
                        selected_items: selected,
                        rename,
                        filter,
                        input: default_dest,
                        cursor_pos: 0,
                        error: None,
                    };
                    if let Screen::DestInput { input, cursor_pos, .. } = &mut app.screen {
                        *cursor_pos = input.len();
                    }
                }
                _ => {}
            }
        }

        // ── Destination input ─────────────────────────────────────────────────
        Screen::DestInput {
            device_id,
            all_items,
            selected_items,
            rename,
            filter,
            input,
            cursor_pos,
            error,
        } => {
            match code {
                KeyCode::Char(c) => {
                    input.insert(*cursor_pos, c);
                    *cursor_pos += 1;
                    *error = None;
                }
                KeyCode::Backspace => {
                    if *cursor_pos > 0 {
                        *cursor_pos -= 1;
                        input.remove(*cursor_pos);
                        *error = None;
                    }
                }
                KeyCode::Delete => {
                    if *cursor_pos < input.len() {
                        input.remove(*cursor_pos);
                        *error = None;
                    }
                }
                KeyCode::Left => {
                    *cursor_pos = cursor_pos.saturating_sub(1);
                }
                KeyCode::Right => {
                    *cursor_pos = (*cursor_pos + 1).min(input.len());
                }
                KeyCode::Home => *cursor_pos = 0,
                KeyCode::End => *cursor_pos = input.len(),
                KeyCode::Esc => {
                    // Go back to photo list without re-scanning
                    let device_id = device_id.clone();
                    let rename = *rename;
                    let filter = *filter;
                    let items = std::mem::take(all_items);
                    let mut ts = TableState::default();
                    if !items.is_empty() { ts.select(Some(0)); }
                    app.screen = Screen::PhotoList {
                        device_id,
                        items,
                        table_state: ts,
                        rename,
                        filter,
                    };
                    return Ok(());
                }
                KeyCode::Enter => {
                    let dest = PathBuf::from(input.trim());
                    match std::fs::create_dir_all(&dest) {
                        Err(e) => {
                            *error = Some(format!("Cannot create directory: {}", e));
                        }
                        Ok(()) => {
                            let device_id = device_id.clone();
                            let rename = *rename;
                            let items_with_paths: Vec<(PhotoItem, PathBuf)> = selected_items
                                .iter()
                                .map(|p| {
                                    let fname = if rename {
                                        renamed_filename(&p.filename, p.taken)
                                    } else {
                                        p.filename.clone()
                                    };
                                    (p.clone(), dest.join(fname))
                                })
                                .collect();
                            let total = items_with_paths.len();

                            // Store device id for do_transfer
                            CURRENT_DEVICE_ID.with(|id| {
                                *id.borrow_mut() = device_id;
                            });

                            app.screen = Screen::Importing {
                                items: items_with_paths,
                                progress: 0,
                                total,
                                log: Vec::new(),
                                done: false,
                                imported: 0,
                                skipped: 0,
                                failed: 0,
                            };
                        }
                    }
                }
                _ => {}
            }
        }

        // ── Importing ─────────────────────────────────────────────────────────
        Screen::Importing { done, .. } => {
            if *done && (code == KeyCode::Enter || code == KeyCode::Char('q')) {
                app.should_quit = true;
            }
        }
    }

    Ok(())
}

// ── Rendering ─────────────────────────────────────────────────────────────────

fn ui(f: &mut ratatui::Frame, app: &mut App) {
    let area = f.area();

    // Background
    f.render_widget(
        Block::default().style(Style::default().bg(Color::Black)),
        area,
    );

    match &mut app.screen {
        Screen::DeviceSelect { devices, list_state, error } => {
            render_device_select(f, area, devices, list_state, error.as_deref());
        }
        Screen::Scanning {
            device_name,
            spinner_tick,
            started,
            status,
            ..
        } => {
            render_scanning(f, area, device_name, *spinner_tick, started.elapsed(), status, 0, 0, 0);
        }
        Screen::PhotoScan {
            device_name,
            spinner_tick,
            started,
            status,
            folders_done,
            folders_total,
            photos_found,
            ..
        } => {
            render_scanning(f, area, device_name, *spinner_tick, started.elapsed(), status, *folders_done, *folders_total, *photos_found);
        }
        Screen::PhotoList {
            items,
            table_state,
            rename,
            filter,
            ..
        } => {
            render_photo_list(f, area, items, table_state, *rename, *filter);
        }
        Screen::DestInput {
            selected_items,
            rename,
            input,
            cursor_pos,
            error,
            ..
        } => {
            render_dest_input(f, area, selected_items.len(), *rename, input, *cursor_pos, error.as_deref());
        }
        Screen::FolderSelect { folders, list_state, rename, .. } => {
            render_folder_select(f, area, folders, list_state, *rename);
        }
        Screen::Importing {
            items: _,
            progress,
            total,
            log,
            done,
            imported,
            skipped,
            failed,
        } => {
            render_importing(f, area, *progress, *total, log, *done, *imported, *skipped, *failed);
        }
    }
}

// ── Device select screen ──────────────────────────────────────────────────────

fn render_device_select(
    f: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    devices: &[DeviceInfo],
    list_state: &mut ListState,
    error: Option<&str>,
) {
    let error_height = if error.is_some() { 3u16 } else { 0 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(error_height),
            Constraint::Min(0),
            Constraint::Length(2),
        ])
        .split(area);

    // Title
    f.render_widget(
        Paragraph::new("iPhone Import")
            .style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
            .alignment(Alignment::Center)
            .block(Block::default().borders(Borders::BOTTOM).border_style(Style::default().fg(ACCENT))),
        chunks[0],
    );

    // Error banner
    if let Some(err) = error {
        f.render_widget(
            Paragraph::new(format!(" ⚠  {}", err))
                .style(Style::default().fg(ERR))
                .block(Block::default().borders(Borders::BOTTOM).border_style(Style::default().fg(ERR))),
            chunks[1],
        );
    }

    if devices.is_empty() {
        f.render_widget(
            Paragraph::new(
                "\nNo devices found — waiting for a device to be connected…\n\nMake sure your iPhone is connected via USB,\nunlocked, and you have tapped 'Trust' on the device.",
            )
            .style(Style::default().fg(DIM))
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: false }),
            chunks[2],
        );
    } else {
        let items: Vec<ListItem> = devices
            .iter()
            .map(|d| {
                ListItem::new(format!("  {}  ", d.friendly_name))
                    .style(Style::default().fg(Color::White))
            })
            .collect();

        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(ACCENT))
                    .title(" Select Device "),
            )
            .highlight_style(
                Style::default()
                    .bg(HIGHLIGHT_BG)
                    .fg(ACCENT)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");

        f.render_stateful_widget(list, chunks[2], list_state);
    }

    // Help bar
    f.render_widget(
        Paragraph::new("  ↑/↓ navigate   Enter select   q quit")
            .style(Style::default().fg(DIM)),
        chunks[3],
    );
}

// ── Folder select screen ──────────────────────────────────────────────────────

fn render_folder_select(
    f: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    folders: &[SelectableFolder],
    list_state: &mut ListState,
    rename: bool,
) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(0), Constraint::Length(2)])
        .split(area);

    let sel_count = folders.iter().filter(|f| f.selected).count();
    let rename_label = if rename { "ON" } else { "OFF" };
    f.render_widget(
        Paragraph::new(vec![Line::from(vec![
            Span::styled("  iPhone Import  ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("  {} / {} folders selected  ", sel_count, folders.len()),
                Style::default().fg(Color::White),
            ),
            Span::styled(
                format!("  rename: {}  ", rename_label),
                Style::default().fg(if rename { OK } else { DIM }),
            ),
        ])])
        .block(Block::default().borders(Borders::BOTTOM).border_style(Style::default().fg(ACCENT))),
        chunks[0],
    );

    let items: Vec<ListItem> = folders
        .iter()
        .map(|sf| {
            let check = if sf.selected { "☑" } else { "☐" };
            let check_style = if sf.selected {
                Style::default().fg(OK)
            } else {
                Style::default().fg(DIM)
            };
            ListItem::new(Line::from(vec![
                Span::styled(format!(" {} ", check), check_style),
                Span::styled(sf.folder.name.as_str(), Style::default().fg(Color::White)),
            ]))
        })
        .collect();

    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(ACCENT))
                .title(" Select Folders to Import "),
        )
        .highlight_style(
            Style::default()
                .bg(HIGHLIGHT_BG)
                .fg(ACCENT)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▶ ");

    f.render_stateful_widget(list, chunks[1], list_state);

    f.render_widget(
        Paragraph::new(
            "  ↑/↓ navigate   Space toggle   a select all/none   r toggle rename   Enter scan selected   Esc back   q quit",
        )
        .style(Style::default().fg(DIM)),
        chunks[2],
    );
}

// ── Scanning screen ───────────────────────────────────────────────────────────

const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn render_scanning(
    f: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    device_name: &str,
    tick: u8,
    elapsed: Duration,
    status: &str,
    folders_done: usize,
    folders_total: usize,
    photos_found: usize,
) {
    let spin = SPINNER[(tick as usize) % SPINNER.len()];
    let secs = elapsed.as_secs();

    let progress_line = if folders_total > 0 {
        Line::from(vec![
            Span::styled("  Folders: ", Style::default().fg(DIM)),
            Span::styled(
                format!("{}/{}", folders_done, folders_total),
                Style::default().fg(Color::White),
            ),
            Span::styled("   Items found: ", Style::default().fg(DIM)),
            Span::styled(
                format!("{}", photos_found),
                Style::default().fg(OK),
            ),
        ])
    } else {
        let label = if status.is_empty() { "Starting…" } else { status };
        Line::from(Span::styled(format!("  {}", label), Style::default().fg(DIM)))
    };

    let text = vec![
        Line::from(""),
        Line::from(""),
        Line::from(vec![
            Span::styled(spin, Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::raw("  Scanning "),
            Span::styled(device_name, Style::default().fg(Color::White).add_modifier(Modifier::BOLD)),
            Span::raw("…"),
        ]),
        Line::from(""),
        progress_line,
        Line::from(""),
        Line::from(Span::styled(
            format!("  elapsed: {}s", secs),
            Style::default().fg(DIM),
        )),
    ];
    f.render_widget(
        Paragraph::new(text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(ACCENT))
                    .title(" Scanning DCIM "),
            )
            .alignment(Alignment::Left),
        area,
    );
}

// ── Photo list screen ─────────────────────────────────────────────────────────

fn render_photo_list(
    f: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    items: &[SelectableItem],
    table_state: &mut TableState,
    rename: bool,
    filter: MediaFilter,
) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(0), Constraint::Length(3)])
        .split(area);

    let visible: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| filter.allows(it.photo.kind))
        .map(|(i, _)| i)
        .collect();

    let photo_count = items.iter().filter(|i| i.photo.kind == MediaKind::Image).count();
    let video_count = items.iter().filter(|i| i.photo.kind == MediaKind::Video).count();

    // Header bar with counts
    let sel_count = visible.iter().filter(|&&i| items[i].selected).count();
    let total_size: u64 = visible
        .iter()
        .filter(|&&i| items[i].selected)
        .map(|&i| items[i].photo.size)
        .sum();
    let rename_label = if rename { "ON" } else { "OFF" };
    f.render_widget(
        Paragraph::new(vec![Line::from(vec![
            Span::styled("  iPhone Import  ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("  {} / {} selected  ", sel_count, visible.len()),
                Style::default().fg(Color::White),
            ),
            Span::styled(
                format!("  {} photos  {} videos  ", photo_count, video_count),
                Style::default().fg(DIM),
            ),
            Span::styled(
                format!("  {} MB  ", total_size / 1_048_576),
                Style::default().fg(DIM),
            ),
            Span::styled(
                format!("  filter: {}  ", filter.label()),
                Style::default().fg(if filter == MediaFilter::All { DIM } else { ACCENT }),
            ),
            Span::styled(
                format!("  rename: {}  ", rename_label),
                Style::default().fg(if rename { OK } else { DIM }),
            ),
        ])])
        .block(Block::default().borders(Borders::BOTTOM).border_style(Style::default().fg(ACCENT))),
        chunks[0],
    );

    if visible.is_empty() {
        let msg = match filter {
            MediaFilter::Videos => "No videos found in the selected folders.",
            MediaFilter::Photos => "No photos found in the selected folders.",
            MediaFilter::All => "No items found.",
        };
        f.render_widget(
            Paragraph::new(format!("\n\n  {}", msg))
                .style(Style::default().fg(DIM))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded)
                        .border_style(Style::default().fg(ACCENT)),
                ),
            chunks[1],
        );
    } else {
        // Table
        let header = Row::new(vec![
            Cell::from(" ").style(Style::default().fg(ACCENT)),
            Cell::from("Filename").style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Cell::from("Type").style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Cell::from("Size").style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Cell::from("Date taken").style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
        ])
        .height(1)
        .bottom_margin(0);

        let rows: Vec<Row> = visible
            .iter()
            .map(|&idx| {
                let item = &items[idx];
                let check = if item.selected { "☑" } else { "☐" };
                let check_style = if item.selected {
                    Style::default().fg(OK)
                } else {
                    Style::default().fg(DIM)
                };
                let date_str = item
                    .photo
                    .taken
                    .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
                    .unwrap_or_else(|| "—".to_string());
                let size_kb = item.photo.size / 1024;
                let (kind_str, kind_style) = match item.photo.kind {
                    MediaKind::Image => ("IMG", Style::default().fg(DIM)),
                    MediaKind::Video => ("VID", Style::default().fg(Color::Yellow)),
                };
                Row::new(vec![
                    Cell::from(check).style(check_style),
                    Cell::from(item.photo.filename.as_str()).style(Style::default().fg(Color::White)),
                    Cell::from(kind_str).style(kind_style),
                    Cell::from(format!("{} KB", size_kb)).style(Style::default().fg(DIM)),
                    Cell::from(date_str).style(Style::default().fg(DIM)),
                ])
            })
            .collect();

        let table = Table::new(
            rows,
            [
                Constraint::Length(3),
                Constraint::Min(20),
                Constraint::Length(5),
                Constraint::Length(12),
                Constraint::Length(18),
            ],
        )
        .header(header)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(ACCENT)),
        )
        .row_highlight_style(Style::default().bg(HIGHLIGHT_BG).add_modifier(Modifier::BOLD))
        .highlight_symbol("▶ ");

        f.render_stateful_widget(table, chunks[1], table_state);
    }

    // Help bar
    let filter_hint = match filter {
        MediaFilter::All => "v videos only   p photos only",
        MediaFilter::Photos => "v videos only   p all items",
        MediaFilter::Videos => "v all items   p photos only",
    };
    f.render_widget(
        Paragraph::new(format!(
            "  ↑/↓ navigate   Space toggle   a select all/none   {}   o deselect older   r rename   Enter confirm   q quit",
            filter_hint,
        ))
        .style(Style::default().fg(DIM)),
        chunks[2],
    );
}

/// Keep a table/list selection inside `len` after the visible row set changed.
fn clamp_selection(state: &mut TableState, len: usize) {
    if len == 0 {
        state.select(None);
    } else {
        let i = state.selected().unwrap_or(0).min(len - 1);
        state.select(Some(i));
    }
}

// ── Destination input screen ──────────────────────────────────────────────────

fn render_dest_input(
    f: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    count: usize,
    rename: bool,
    input: &str,
    cursor_pos: usize,
    error: Option<&str>,
) {
    let popup_height = if error.is_some() { 12 } else { 10 };
    let popup_area = centered_rect(60, popup_height, area);
    f.render_widget(Clear, popup_area);

    let rename_note = if rename { " (files will be renamed)" } else { "" };
    let title = format!(" Destination — {} file(s){} ", count, rename_note);

    let inner = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT))
        .title(title)
        .style(Style::default().bg(Color::Black));

    let inner_area = inner.inner(popup_area);
    f.render_widget(inner, popup_area);

    let mut lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            "  Destination folder:",
            Style::default().fg(Color::White),
        )),
        Line::from(""),
        // Input field rendered separately
    ];

    if let Some(err) = error {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            format!("  ⚠ {}", err),
            Style::default().fg(ERR),
        )));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  Enter to confirm   Esc to go back",
        Style::default().fg(DIM),
    )));

    f.render_widget(Paragraph::new(lines), inner_area);

    // Show text with cursor
    let before_cursor = &input[..cursor_pos];
    let cursor_char = input.chars().nth(cursor_pos).unwrap_or(' ');
    let after_cursor = if cursor_pos < input.len() {
        &input[cursor_pos + cursor_char.len_utf8()..]
    } else {
        ""
    };

    let input_line = Line::from(vec![
        Span::styled(before_cursor, Style::default().fg(Color::White)),
        Span::styled(
            cursor_char.to_string(),
            Style::default().bg(ACCENT).fg(Color::Black),
        ),
        Span::styled(after_cursor, Style::default().fg(Color::White)),
    ]);

    f.render_widget(
        Paragraph::new(input_line).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(ACCENT)),
        ),
        ratatui::layout::Rect {
            x: inner_area.x + 1,
            y: inner_area.y + 2,
            width: inner_area.width.saturating_sub(2),
            height: 3,
        },
    );
}

// ── Importing screen ──────────────────────────────────────────────────────────

fn render_importing(
    f: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    progress: usize,
    total: usize,
    log: &[String],
    done: bool,
    imported: usize,
    skipped: usize,
    failed: usize,
) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Length(3), Constraint::Min(0), Constraint::Length(2)])
        .split(area);

    // Title
    let title_text = if done {
        format!(
            "  Done — {} imported, {} skipped, {} failed",
            imported, skipped, failed
        )
    } else {
        format!("  Importing… {}/{}", progress, total)
    };
    f.render_widget(
        Paragraph::new(title_text)
            .style(Style::default().fg(if done { OK } else { ACCENT }).add_modifier(Modifier::BOLD))
            .block(Block::default().borders(Borders::BOTTOM).border_style(Style::default().fg(ACCENT))),
        chunks[0],
    );

    // Progress bar
    let ratio = if total == 0 { 0.0 } else { progress as f64 / total as f64 };
    let bar_color = if done { OK } else { ACCENT };
    f.render_widget(
        Gauge::default()
            .block(Block::default().padding(ratatui::widgets::Padding::horizontal(1)))
            .gauge_style(Style::default().fg(bar_color).bg(Color::DarkGray))
            .ratio(ratio),
        chunks[1],
    );

    // Log
    let log_lines: Vec<Line> = log
        .iter()
        .rev()
        .take(chunks[2].height as usize)
        .map(|l| {
            let style = if l.starts_with("ERR") {
                Style::default().fg(ERR)
            } else if l.starts_with("SKIP") {
                Style::default().fg(DIM)
            } else {
                Style::default().fg(Color::White)
            };
            Line::from(Span::styled(format!("  {}", l), style))
        })
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();

    f.render_widget(
        Paragraph::new(log_lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(DIM))
                .title(" Log "),
        ),
        chunks[2],
    );

    // Help
    let help = if done {
        "  Enter or q to exit"
    } else {
        "  Importing — please wait…"
    };
    f.render_widget(
        Paragraph::new(help).style(Style::default().fg(DIM)),
        chunks[3],
    );
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Centre a popup of given percentage width and fixed height.
fn centered_rect(
    percent_x: u16,
    height: u16,
    area: ratatui::layout::Rect,
) -> ratatui::layout::Rect {
    let popup_width = area.width * percent_x / 100;
    let x = (area.width.saturating_sub(popup_width)) / 2;
    let y = (area.height.saturating_sub(height)) / 2;
    ratatui::layout::Rect {
        x: area.x + x,
        y: area.y + y,
        width: popup_width,
        height: height.min(area.height),
    }
}

fn dirs_next_dest() -> String {
    // Try Pictures\iphone-import, fall back to current dir
    if let Some(pics) = dirs_sys::picture_dir() {
        pics.join("iphone-import")
            .to_string_lossy()
            .into_owned()
    } else {
        ".".to_string()
    }
}

// Minimal "dirs" — avoid pulling in the full dirs crate.
mod dirs_sys {
    use std::path::PathBuf;

    pub fn picture_dir() -> Option<PathBuf> {
        // On Windows, USERPROFILE\Pictures
        std::env::var("USERPROFILE")
            .ok()
            .map(|home| PathBuf::from(home).join("Pictures"))
    }
}
