pub mod ui;

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::widgets::TableState;
use ratatui::Terminal;

use crate::{albums, copier, device, scanner, theme, translog};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tab {
    YearsMonths,
    Albums,
    DcimFolders,
    SendToIphone,
}

impl Tab {
    pub fn next(self) -> Self {
        match self {
            Self::YearsMonths => Self::Albums,
            Self::Albums => Self::DcimFolders,
            Self::DcimFolders => Self::SendToIphone,
            Self::SendToIphone => Self::YearsMonths,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::YearsMonths => Self::SendToIphone,
            Self::Albums => Self::YearsMonths,
            Self::DcimFolders => Self::Albums,
            Self::SendToIphone => Self::DcimFolders,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    CopyFromIphone,
    SendToIphone,
}

pub enum CopyEvent {
    Progress(copier::CopyProgress),
    Done(anyhow::Result<copier::CopySummary>),
}

pub struct RefreshOutcome {
    pub device_status: device::DeviceStatus,
    pub mount_guard: Option<device::MountGuard>,
    pub scan_index: Option<scanner::ScanIndex>,
    pub albums: Vec<scanner::Bucket>,
    pub album_warning: Option<String>,
    pub shared_apps: Vec<device::SharedApp>,
    pub status_msg: String,
}

pub enum RefreshEvent {
    Status(String),
    DeviceStatus(device::DeviceStatus),
    ScanReady(Box<scanner::ScanIndex>),
    AlbumsReady(Vec<scanner::Bucket>, Option<String>),
    Done(Box<RefreshOutcome>),
}

/// A bucket row displayed in the TUI list, with optional visual indentation.
#[derive(Debug, Clone)]
pub struct DisplayBucket<'a> {
    pub bucket: &'a scanner::Bucket,
    pub indented: bool,
}

pub struct AppState {
    pub theme: theme::Theme,
    pub device_status: device::DeviceStatus,
    pub mount_guard: Option<device::MountGuard>,
    pub mount_dir_override: Option<PathBuf>,
    pub scan_index: Option<scanner::ScanIndex>,
    pub albums: Vec<scanner::Bucket>,
    pub album_warning: Option<String>,
    pub shared_apps: Vec<device::SharedApp>,
    pub selected_app_idx: usize,
    pub tab: Tab,
    pub cursor: usize,
    pub table_state: TableState,
    pub selected_keys: HashSet<(Tab, String)>,
    pub send_dir: PathBuf,
    pub send_entries: Vec<scanner::LocalEntry>,
    pub send_selected: HashSet<PathBuf>,
    pub dest_dir: PathBuf,
    pub editing_dest: bool,
    pub dest_input: String,
    pub show_help: bool,
    pub copy_rx: Option<mpsc::Receiver<CopyEvent>>,
    pub refresh_rx: Option<mpsc::Receiver<RefreshEvent>>,
    update_rx: Option<mpsc::Receiver<Option<crate::update::UpdateInfo>>>,
    pub update_available: Option<crate::update::UpdateInfo>,
    pub cancel_flag: Arc<AtomicBool>,
    pub transfer_direction: Option<TransferDirection>,
    pub copy_progress: Option<copier::CopyProgress>,
    pub copy_summary: Option<copier::CopySummary>,
    pub status_msg: String,
    pub anim_tick: usize,
    had_connected_device: bool,
}

impl AppState {
    pub fn new(mount_dir: Option<PathBuf>, dest: Option<PathBuf>) -> Self {
        let dest_dir = dest.unwrap_or_else(copier::default_dest_dir);
        let send_dir = if dest_dir.is_dir() {
            dest_dir.clone()
        } else {
            dirs::picture_dir()
                .or_else(dirs::home_dir)
                .unwrap_or_else(|| PathBuf::from("."))
        };
        let mut app = Self {
            theme: theme::Theme::load_default(),
            device_status: device::DeviceStatus::NoDevice,
            mount_guard: None,
            mount_dir_override: mount_dir,
            scan_index: None,
            albums: Vec::new(),
            album_warning: None,
            shared_apps: Vec::new(),
            selected_app_idx: 0,
            tab: Tab::YearsMonths,
            cursor: 0,
            table_state: TableState::default(),
            selected_keys: HashSet::new(),
            send_dir,
            send_entries: Vec::new(),
            send_selected: HashSet::new(),
            dest_dir,
            editing_dest: false,
            dest_input: String::new(),
            show_help: false,
            copy_rx: None,
            refresh_rx: None,
            update_rx: None,
            update_available: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            transfer_direction: None,
            copy_progress: None,
            copy_summary: None,
            status_msg: "Initializing...".to_string(),
            anim_tick: 0,
            had_connected_device: false,
        };
        app.refresh_send_entries();
        app
    }

    pub fn is_copying(&self) -> bool {
        self.copy_rx.is_some()
    }

    pub fn is_refreshing(&self) -> bool {
        self.refresh_rx.is_some()
    }

    pub fn start_update_check(&mut self) {
        if self.update_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.update_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(crate::update::check_for_update(true));
        });
    }

    pub fn poll_update_events(&mut self) {
        let Some(rx) = &self.update_rx else {
            return;
        };
        if let Ok(info) = rx.try_recv() {
            self.update_available = info;
            self.update_rx = None;
        }
    }

    /// Formats a path with `~` in place of the user's home directory so local usernames aren't shown on screen.
    pub fn display_path(path: &Path) -> String {
        if let Some(home) = dirs::home_dir() {
            if let Ok(rel) = path.strip_prefix(&home) {
                if rel.as_os_str().is_empty() {
                    return "~".to_string();
                }
                return format!("~/{}", rel.display().to_string().replace('\\', "/"));
            }
        }
        path.display().to_string()
    }

    pub fn display_dest(&self) -> String {
        Self::display_path(&self.dest_dir)
    }

    pub fn display_send_dir(&self) -> String {
        Self::display_path(&self.send_dir)
    }

    pub fn active_shared_app(&self) -> Option<&device::SharedApp> {
        self.shared_apps.get(self.selected_app_idx)
    }

    pub fn refresh_send_entries(&mut self) {
        self.send_entries = scanner::scan_local_dir(&self.send_dir).unwrap_or_default();
        self.clamp_cursor();
    }

    pub fn selection_summary(&self) -> Option<(usize, usize, u64)> {
        if self.tab == Tab::SendToIphone {
            if self.send_selected.is_empty() {
                return None;
            }
            let total_bytes: u64 = self
                .send_entries
                .iter()
                .filter(|e| self.send_selected.contains(&e.path))
                .map(|e| e.size)
                .sum();
            return Some((self.send_selected.len(), self.send_selected.len(), total_bytes));
        }

        let index = self.scan_index.as_ref()?;
        let buckets = self.current_buckets();
        let chosen: Vec<&scanner::Bucket> = buckets
            .iter()
            .filter(|row| self.is_selected(self.tab, &row.bucket.key))
            .map(|row| row.bucket)
            .collect();
        if chosen.is_empty() {
            return None;
        }
        let mut seen = HashSet::new();
        let mut total_bytes = 0u64;
        for bucket in &chosen {
            for &idx in &bucket.item_indices {
                if seen.insert(idx) {
                    if let Some(item) = index.items.get(idx) {
                        total_bytes = total_bytes.saturating_add(item.size);
                    }
                }
            }
        }
        Some((chosen.len(), seen.len(), total_bytes))
    }

    pub fn refresh(&mut self) {
        self.scan_index = None;
        self.albums.clear();
        self.album_warning = None;
        let prev_guard = self.mount_guard.take();
        let outcome = execute_refresh(
            self.mount_dir_override.clone(),
            prev_guard,
            false,
            false,
            |_| {},
            |_| {},
            |_| {},
            |_, _| {},
        );
        self.apply_refresh_outcome(outcome);
    }

    pub fn start_refresh(&mut self, force_rescan: bool) {
        if self.is_refreshing() || self.is_copying() {
            return;
        }
        self.status_msg = "Detecting iPhone...".to_string();
        let prev_guard = self.mount_guard.take();
        let mount_dir_override = self.mount_dir_override.clone();
        let notify_connect = !self.had_connected_device;

        let (tx, rx) = mpsc::channel();
        self.refresh_rx = Some(rx);

        std::thread::spawn(move || {
            let outcome = execute_refresh(
                mount_dir_override,
                prev_guard,
                force_rescan,
                notify_connect,
                |msg| {
                    let _ = tx.send(RefreshEvent::Status(msg));
                },
                |status| {
                    let _ = tx.send(RefreshEvent::DeviceStatus(status));
                },
                |index| {
                    let _ = tx.send(RefreshEvent::ScanReady(Box::new(index)));
                },
                |albums, warn| {
                    let _ = tx.send(RefreshEvent::AlbumsReady(albums, warn));
                },
            );
            let _ = tx.send(RefreshEvent::Done(Box::new(outcome)));
        });
    }

    pub fn poll_refresh_events(&mut self) {
        let Some(rx) = &self.refresh_rx else {
            return;
        };

        let mut finished = None;
        let mut scan_updated = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                RefreshEvent::Status(msg) => {
                    self.status_msg = msg;
                }
                RefreshEvent::DeviceStatus(status) => {
                    self.device_status = status;
                }
                RefreshEvent::ScanReady(index) => {
                    self.scan_index = Some(*index);
                    scan_updated = true;
                }
                RefreshEvent::AlbumsReady(albums, warn) => {
                    self.albums = albums;
                    self.album_warning = warn;
                    scan_updated = true;
                }
                RefreshEvent::Done(outcome) => {
                    finished = Some(*outcome);
                }
            }
        }

        if let Some(done) = finished {
            self.refresh_rx = None;
            self.apply_refresh_outcome(done);
        } else if scan_updated {
            self.clamp_cursor();
        }
    }

    fn apply_refresh_outcome(&mut self, outcome: RefreshOutcome) {
        self.had_connected_device = matches!(outcome.device_status, device::DeviceStatus::Connected(_));
        self.device_status = outcome.device_status;
        self.mount_guard = outcome.mount_guard;
        self.scan_index = outcome.scan_index;
        self.albums = outcome.albums;
        self.album_warning = outcome.album_warning;
        self.shared_apps = outcome.shared_apps;
        if self.selected_app_idx >= self.shared_apps.len() {
            self.selected_app_idx = 0;
        }
        self.status_msg = outcome.status_msg;
        self.clamp_cursor();
    }

    pub fn current_buckets(&self) -> Vec<DisplayBucket<'_>> {
        match self.tab {
            Tab::YearsMonths => {
                let Some(index) = &self.scan_index else {
                    return Vec::new();
                };
                let mut rows = Vec::with_capacity(index.years.len() + index.months.len());
                for year in &index.years {
                    rows.push(DisplayBucket {
                        bucket: year,
                        indented: false,
                    });
                    let prefix = format!("{}-", year.key);
                    for month in &index.months {
                        if month.key.starts_with(&prefix) {
                            rows.push(DisplayBucket {
                                bucket: month,
                                indented: true,
                            });
                        }
                    }
                }
                rows
            }
            Tab::Albums => self
                .albums
                .iter()
                .map(|b| DisplayBucket {
                    bucket: b,
                    indented: false,
                })
                .collect(),
            Tab::DcimFolders => self
                .scan_index
                .as_ref()
                .map(|idx| {
                    idx.dcim_folders
                        .iter()
                        .map(|b| DisplayBucket {
                            bucket: b,
                            indented: false,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            Tab::SendToIphone => Vec::new(),
        }
    }

    pub fn current_list_len(&self) -> usize {
        if self.tab == Tab::SendToIphone {
            self.send_entries.len()
        } else {
            self.current_buckets().len()
        }
    }

    pub fn is_selected(&self, tab: Tab, key: &str) -> bool {
        self.selected_keys.contains(&(tab, key.to_string()))
    }

    fn clamp_cursor(&mut self) {
        let len = self.current_list_len();
        if len == 0 {
            self.cursor = 0;
            self.table_state.select(None);
        } else {
            if self.cursor >= len {
                self.cursor = len - 1;
            }
            self.table_state.select(Some(self.cursor));
        }
    }

    fn move_cursor_to(&mut self, target: usize) {
        let len = self.current_list_len();
        if len == 0 {
            self.cursor = 0;
            self.table_state.select(None);
        } else {
            self.cursor = target.min(len - 1);
            self.table_state.select(Some(self.cursor));
        }
    }

    fn toggle_current_selection(&mut self) {
        if self.tab == Tab::SendToIphone {
            let Some(entry) = self.send_entries.get(self.cursor) else {
                return;
            };
            let path = entry.path.clone();
            if !self.send_selected.remove(&path) {
                self.send_selected.insert(path);
            }
            return;
        }
        let key = self
            .current_buckets()
            .get(self.cursor)
            .map(|row| row.bucket.key.clone());
        let Some(key) = key else {
            return;
        };
        let entry = (self.tab, key);
        if !self.selected_keys.remove(&entry) {
            self.selected_keys.insert(entry);
        }
    }

    fn toggle_select_all(&mut self) {
        if self.tab == Tab::SendToIphone {
            if self.send_entries.is_empty() {
                return;
            }
            let all_selected = self
                .send_entries
                .iter()
                .all(|e| self.send_selected.contains(&e.path));
            if all_selected {
                self.send_selected.clear();
            } else {
                for e in &self.send_entries {
                    self.send_selected.insert(e.path.clone());
                }
            }
            return;
        }
        let keys: Vec<String> = self
            .current_buckets()
            .into_iter()
            .map(|row| row.bucket.key.clone())
            .collect();
        if keys.is_empty() {
            return;
        }

        let all_selected = keys
            .iter()
            .all(|k| self.selected_keys.contains(&(self.tab, k.clone())));
        if all_selected {
            for k in keys {
                self.selected_keys.remove(&(self.tab, k));
            }
        } else {
            for k in keys {
                self.selected_keys.insert((self.tab, k));
            }
        }
    }

    fn enter_send_dir(&mut self) {
        let Some(entry) = self.send_entries.get(self.cursor) else {
            return;
        };
        if !entry.is_dir {
            return;
        }
        self.send_dir = entry.path.clone();
        self.send_selected.clear();
        self.cursor = 0;
        self.refresh_send_entries();
        self.status_msg = format!("Browsing {}", self.display_send_dir());
    }

    fn leave_send_dir(&mut self) {
        if let Some(parent) = self.send_dir.parent().map(Path::to_path_buf) {
            self.send_dir = parent;
            self.send_selected.clear();
            self.cursor = 0;
            self.refresh_send_entries();
            self.status_msg = format!("Browsing {}", self.display_send_dir());
        }
    }

    fn cycle_shared_app(&mut self) {
        if self.shared_apps.is_empty() {
            self.status_msg = "No Files-visible apps found on iPhone".to_string();
            return;
        }
        self.selected_app_idx = (self.selected_app_idx + 1) % self.shared_apps.len();
        if let Some(app) = self.active_shared_app() {
            self.status_msg = format!("Send target: {} ({})", app.display_name, app.bundle_id);
        }
    }

    fn collect_selected_batches(&self) -> Vec<(String, Vec<scanner::MediaItem>)> {
        let Some(index) = &self.scan_index else {
            return Vec::new();
        };
        let buckets = self.current_buckets();
        if buckets.is_empty() {
            return Vec::new();
        }

        let mut chosen: Vec<&scanner::Bucket> = buckets
            .iter()
            .filter(|row| self.is_selected(self.tab, &row.bucket.key))
            .map(|row| row.bucket)
            .collect();

        if chosen.is_empty() {
            if let Some(row) = buckets.get(self.cursor) {
                chosen.push(row.bucket);
            }
        }

        let dedup_across_buckets = self.tab == Tab::YearsMonths;
        let mut global_seen = HashSet::new();
        let mut batches = Vec::new();

        for bucket in chosen {
            let mut bucket_seen = HashSet::new();
            let mut items = Vec::new();
            for &idx in &bucket.item_indices {
                let is_new = if dedup_across_buckets {
                    global_seen.insert(idx)
                } else {
                    bucket_seen.insert(idx)
                };
                if is_new {
                    if let Some(item) = index.items.get(idx) {
                        items.push(item.clone());
                    }
                }
            }
            if !items.is_empty() {
                batches.push((bucket.label.clone(), items));
            }
        }
        batches
    }

    #[cfg(test)]
    fn collect_selected_items(&self) -> Vec<scanner::MediaItem> {
        self.collect_selected_batches()
            .into_iter()
            .flat_map(|(_, items)| items)
            .collect()
    }

    fn start_copy(&mut self) {
        if self.is_copying() {
            return;
        }
        if self.is_refreshing() {
            self.status_msg = "Wait for device refresh to finish".to_string();
            return;
        }
        let batches = self.collect_selected_batches();
        let total_files: usize = batches.iter().map(|(_, items)| items.len()).sum();
        if total_files == 0 {
            self.status_msg = "No media items selected to copy".to_string();
            return;
        }

        let total_bytes: u64 = batches
            .iter()
            .flat_map(|(_, items)| items.iter())
            .map(|i| i.size)
            .sum();
        let dest_dir = self.dest_dir.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_thread = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();

        self.cancel_flag = cancel;
        self.transfer_direction = Some(TransferDirection::CopyFromIphone);
        self.copy_summary = None;
        self.copy_progress = Some(copier::CopyProgress {
            current_file: String::new(),
            copied_files: 0,
            skipped_files: 0,
            total_files,
            copied_bytes: 0,
            skipped_bytes: 0,
            total_bytes,
            bytes_per_sec: 0,
            eta_secs: None,
        });
        self.copy_rx = Some(rx);
        self.status_msg = format!(
            "Copying {total_files} files ({}) to {}...",
            scanner::format_bytes(total_bytes),
            self.display_dest()
        );

        std::thread::spawn(move || {
            let res = copier::copy_bucketed_items(&batches, &dest_dir, &cancel_thread, |progress| {
                let _ = tx.send(CopyEvent::Progress(progress));
            });
            let _ = tx.send(CopyEvent::Done(res));
        });
    }

    fn start_send(&mut self) {
        if self.is_copying() {
            return;
        }
        if self.is_refreshing() {
            self.status_msg = "Wait for device refresh to finish".to_string();
            return;
        }

        let (udid, mount_override) = match &self.device_status {
            device::DeviceStatus::Connected(info) => {
                if self.mount_dir_override.is_some() {
                    (None, self.mount_dir_override.clone())
                } else {
                    (Some(info.udid.clone()), None)
                }
            }
            _ => {
                self.status_msg = "Connect & trust an iPhone before sending".to_string();
                return;
            }
        };

        let Some(target_app) = self.active_shared_app().cloned() else {
            self.status_msg =
                "No Files-visible apps found (install VLC, Chrome, or Documents on iPhone)"
                    .to_string();
            return;
        };

        let sources: Vec<PathBuf> = if !self.send_selected.is_empty() {
            self.send_entries
                .iter()
                .filter(|e| self.send_selected.contains(&e.path))
                .map(|e| e.path.clone())
                .collect()
        } else if let Some(entry) = self.send_entries.get(self.cursor) {
            vec![entry.path.clone()]
        } else {
            Vec::new()
        };

        if sources.is_empty() {
            self.status_msg = "No files or folders selected to send".to_string();
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_thread = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();

        self.cancel_flag = cancel;
        self.transfer_direction = Some(TransferDirection::SendToIphone);
        self.copy_summary = None;
        self.copy_progress = Some(copier::CopyProgress {
            current_file: String::new(),
            copied_files: 0,
            skipped_files: 0,
            total_files: sources.len(),
            copied_bytes: 0,
            skipped_bytes: 0,
            total_bytes: 0,
            bytes_per_sec: 0,
            eta_secs: None,
        });
        self.copy_rx = Some(rx);
        self.status_msg = format!(
            "Sending to {} → Copyzer...",
            target_app.display_name
        );

        std::thread::spawn(move || {
            let res = copier::send_files_to_iphone(
                udid.as_deref(),
                mount_override.as_deref(),
                Some(&target_app.bundle_id),
                "Copyzer",
                &sources,
                &cancel_thread,
                |progress| {
                    let _ = tx.send(CopyEvent::Progress(progress));
                },
            );
            let _ = tx.send(CopyEvent::Done(res));
        });
    }

    fn poll_copy_events(&mut self) {
        let mut done_result = None;
        if let Some(rx) = &self.copy_rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    CopyEvent::Progress(progress) => {
                        self.copy_progress = Some(progress);
                    }
                    CopyEvent::Done(res) => {
                        done_result = Some(res);
                        break;
                    }
                }
            }
        }

        if let Some(res) = done_result {
            let direction = self
                .transfer_direction
                .take()
                .unwrap_or(TransferDirection::CopyFromIphone);
            self.copy_rx = None;
            self.copy_progress = None;
            match res {
                Ok(summary) => {
                    let is_send = direction == TransferDirection::SendToIphone;
                    let mut status = format_copy_summary(&summary, is_send);
                    if !summary.failed_files.is_empty() {
                        status.push_str(&log_hint());
                    }
                    if is_send && !summary.cancelled {
                        if let Some(app) = self.active_shared_app() {
                            status.push_str(&format!(
                                " — iPhone: Files → On My iPhone → {} → Copyzer",
                                app.display_name
                            ));
                        }
                    }
                    self.status_msg = status;
                    if !summary.cancelled {
                        let phone_label = match &self.device_status {
                            device::DeviceStatus::Connected(info) => info.display_label(),
                            _ => "iPhone".to_string(),
                        };
                        let failed = summary.failed_files.len();
                        if failed > 0 {
                            let verb = if is_send { "Send" } else { "Copy" };
                            device::notify_desktop(
                                &format!("{verb} Incomplete — {phone_label}"),
                                &format!(
                                    "{failed} files failed, {} done{}",
                                    summary.copied_files,
                                    log_hint()
                                ),
                            );
                        } else if is_send {
                            let app_name = self
                                .active_shared_app()
                                .map(|a| a.display_name.as_str())
                                .unwrap_or("Files");
                            device::notify_desktop(
                                &format!("Send Complete — {phone_label}"),
                                &format!(
                                    "Sent {} files ({}) to {app_name}/Copyzer",
                                    summary.copied_files,
                                    scanner::format_bytes(summary.copied_bytes),
                                ),
                            );
                        } else {
                            device::notify_desktop(
                                &format!("Copy Complete — {phone_label}"),
                                &format!(
                                    "Copied {} files ({}) to {}",
                                    summary.copied_files,
                                    scanner::format_bytes(summary.copied_bytes),
                                    self.display_dest()
                                ),
                            );
                        }
                    }
                    self.copy_summary = Some(summary);
                }
                Err(err) => {
                    let verb = if direction == TransferDirection::SendToIphone {
                        "Send"
                    } else {
                        "Copy"
                    };
                    self.status_msg = format!("{verb} failed: {err}{}", log_hint());
                }
            }
        }
    }

    /// Processes a key event. Returns `true` when the application should exit.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            if self.is_copying() {
                self.cancel_flag.store(true, Ordering::Relaxed);
                self.status_msg = "Cancelling transfer...".to_string();
                return false;
            }
            return true;
        }

        if self.editing_dest {
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('u') {
                self.dest_input.clear();
                return false;
            }
            match key.code {
                KeyCode::Enter => {
                    let trimmed = self.dest_input.trim();
                    if !trimmed.is_empty() {
                        let expanded = expand_tilde(trimmed);
                        if self.tab == Tab::SendToIphone {
                            if expanded.is_dir() {
                                self.send_dir = expanded;
                                self.send_selected.clear();
                                self.cursor = 0;
                                self.refresh_send_entries();
                                self.status_msg =
                                    format!("Source folder set to {}", self.display_send_dir());
                            } else {
                                self.status_msg =
                                    format!("Folder not found: {}", Self::display_path(&expanded));
                            }
                        } else {
                            self.dest_dir = expanded;
                            self.status_msg =
                                format!("Destination set to {}", self.display_dest());
                        }
                    }
                    self.editing_dest = false;
                }
                KeyCode::Esc => {
                    self.editing_dest = false;
                    self.dest_input.clear();
                }
                KeyCode::Backspace => {
                    self.dest_input.pop();
                }
                KeyCode::Char(c) => {
                    self.dest_input.push(c);
                }
                _ => {}
            }
            return false;
        }

        if self.show_help {
            if matches!(
                key.code,
                KeyCode::Char('?') | KeyCode::Esc | KeyCode::Char('q')
            ) {
                self.show_help = false;
            }
            return false;
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                if self.is_copying() {
                    self.cancel_flag.store(true, Ordering::Relaxed);
                    self.status_msg = "Cancelling transfer...".to_string();
                    return false;
                }
                return true;
            }
            KeyCode::Char('?') => {
                self.show_help = true;
            }
            KeyCode::Tab => {
                self.tab = self.tab.next();
                self.clamp_cursor();
            }
            KeyCode::BackTab => {
                self.tab = self.tab.prev();
                self.clamp_cursor();
            }
            KeyCode::Char('1') => {
                self.tab = Tab::YearsMonths;
                self.clamp_cursor();
            }
            KeyCode::Char('2') => {
                self.tab = Tab::Albums;
                self.clamp_cursor();
            }
            KeyCode::Char('3') => {
                self.tab = Tab::DcimFolders;
                self.clamp_cursor();
            }
            KeyCode::Char('4') => {
                self.tab = Tab::SendToIphone;
                self.clamp_cursor();
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_cursor_to(self.cursor.saturating_sub(1));
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_cursor_to(self.cursor.saturating_add(1));
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.move_cursor_to(0);
            }
            KeyCode::End | KeyCode::Char('G') => {
                let last = self.current_list_len().saturating_sub(1);
                self.move_cursor_to(last);
            }
            KeyCode::PageUp => {
                self.move_cursor_to(self.cursor.saturating_sub(10));
            }
            KeyCode::PageDown => {
                self.move_cursor_to(self.cursor.saturating_add(10));
            }
            KeyCode::Right | KeyCode::Char('l') if self.tab == Tab::SendToIphone => {
                self.enter_send_dir();
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Backspace
                if self.tab == Tab::SendToIphone =>
            {
                self.leave_send_dir();
            }
            KeyCode::Char('t') if self.tab == Tab::SendToIphone => {
                self.cycle_shared_app();
            }
            KeyCode::Char(' ') => {
                self.toggle_current_selection();
            }
            KeyCode::Char('a') => {
                self.toggle_select_all();
            }
            KeyCode::Char('d') => {
                if !self.is_copying() {
                    self.dest_input = if self.tab == Tab::SendToIphone {
                        self.display_send_dir()
                    } else {
                        self.display_dest()
                    };
                    self.editing_dest = true;
                }
            }
            KeyCode::Char('r') => {
                if !self.is_copying() && !self.is_refreshing() {
                    self.start_refresh(true);
                }
            }
            KeyCode::Enter => {
                if self.tab == Tab::SendToIphone {
                    if !self.send_selected.is_empty() {
                        self.start_send();
                    } else if self
                        .send_entries
                        .get(self.cursor)
                        .is_some_and(|e| e.is_dir)
                    {
                        self.enter_send_dir();
                    } else {
                        self.start_send();
                    }
                } else {
                    self.start_copy();
                }
            }
            KeyCode::Char('c') => {
                if self.tab == Tab::SendToIphone {
                    self.start_send();
                } else {
                    self.start_copy();
                }
            }
            KeyCode::Char('s') if self.tab == Tab::SendToIphone => {
                self.start_send();
            }
            _ => {}
        }

        false
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_refresh(
    mount_dir_override: Option<PathBuf>,
    prev_guard: Option<device::MountGuard>,
    force_rescan: bool,
    notify_connect: bool,
    on_status: impl Fn(String),
    on_device: impl Fn(device::DeviceStatus),
    on_scan: impl Fn(scanner::ScanIndex),
    on_albums: impl Fn(Vec<scanner::Bucket>, Option<String>),
) -> RefreshOutcome {
    drop(prev_guard);

    let mut preloaded_cache = None;
    let mut shared_apps = Vec::new();

    let (device_status, guard) = if let Some(dir) = mount_dir_override {
        let status = device::DeviceStatus::Connected(device::DeviceInfo {
            udid: "local".to_string(),
            name: dir.display().to_string(),
            product_type: "MountDir".to_string(),
            ios_version: "-".to_string(),
        });
        shared_apps.push(device::SharedApp {
            bundle_id: "local.inbox".to_string(),
            display_name: "Local Mount Inbox".to_string(),
        });
        on_device(status.clone());
        (status, device::MountGuard::from_existing(dir))
    } else {
        on_status("Detecting iPhone...".to_string());
        let status = device::detect_device();
        on_device(status.clone());
        match &status {
            device::DeviceStatus::Connected(info) => {
                if notify_connect {
                    device::notify_desktop(
                        "iPhone Detected",
                        &format!("{} (iOS {}) connected", info.display_label(), info.ios_version),
                    );
                }
                // Load cache once: show immediately while mounting and reuse for post-mount check.
                preloaded_cache = crate::cache::load_device_cache(&info.udid);
                if let Some(cached) = &preloaded_cache {
                    on_scan(cached.index.clone());
                    on_albums(cached.albums.clone(), cached.album_warning.clone());
                }
                on_status(format!("Mounting {}...", info.display_label()));
                let guard = match device::mount_iphone(&info.udid) {
                    Ok(guard) => guard,
                    Err(err) => {
                        return RefreshOutcome {
                            device_status: status,
                            mount_guard: None,
                            scan_index: None,
                            albums: Vec::new(),
                            album_warning: None,
                            shared_apps: Vec::new(),
                            status_msg: format!("Mount failed: {err}"),
                        };
                    }
                };
                shared_apps = device::list_file_sharing_apps(&info.udid);
                (status, guard)
            }
            device::DeviceStatus::Untrusted { message, .. } => {
                let msg = format!("{message} — press r to retry");
                return RefreshOutcome {
                    device_status: status,
                    mount_guard: None,
                    scan_index: None,
                    albums: Vec::new(),
                    album_warning: None,
                    shared_apps: Vec::new(),
                    status_msg: msg,
                };
            }
            device::DeviceStatus::NoDevice => {
                return RefreshOutcome {
                    device_status: status,
                    mount_guard: None,
                    scan_index: None,
                    albums: Vec::new(),
                    album_warning: None,
                    shared_apps: Vec::new(),
                    status_msg: "Plug in iPhone via USB — press r to retry".to_string(),
                };
            }
            device::DeviceStatus::MissingTools(tools) => {
                let msg = format!(
                    "Missing tools: {} — install libimobiledevice & ifuse",
                    tools.join(", ")
                );
                return RefreshOutcome {
                    device_status: status,
                    mount_guard: None,
                    scan_index: None,
                    albums: Vec::new(),
                    album_warning: None,
                    shared_apps: Vec::new(),
                    status_msg: msg,
                };
            }
        }
    };

    // Fast path: reuse cached index when DCIM/ is unchanged and albums loaded cleanly.
    if !force_rescan {
        if let device::DeviceStatus::Connected(info) = &device_status {
            if info.udid != "local" {
                if let Some(mut cached) = preloaded_cache {
                    if cached.album_warning.is_none() {
                        on_status("Verifying cached media library...".to_string());
                        if crate::cache::is_dcim_unchanged(guard.path(), &cached.index) {
                            crate::cache::rebase_scan_index(&mut cached.index, guard.path());
                            let status_msg = format!(
                                "Ready: {} items ({}) [cached]",
                                cached.index.items.len(),
                                scanner::format_bytes(cached.index.total_bytes)
                            );
                            return RefreshOutcome {
                                device_status,
                                mount_guard: Some(guard),
                                scan_index: Some(cached.index),
                                albums: cached.albums,
                                album_warning: cached.album_warning,
                                shared_apps,
                                status_msg,
                            };
                        }
                    }
                }
            }
        }
    }

    on_status("Scanning DCIM/...".to_string());
    match scanner::scan_dcim_with_progress(guard.path(), |count| {
        on_status(format!("Scanning DCIM/ ({count} files)..."));
    }) {
        Ok(index) => {
            on_scan(index.clone());
            on_status(format!("Loading albums ({} files)...", index.items.len()));
            let album_res = albums::load_albums_with_udid(guard.path(), &index, guard.udid());
            if let device::DeviceStatus::Connected(info) = &device_status {
                if info.udid != "local" {
                    crate::cache::save_device_cache(&crate::cache::DeviceCache {
                        udid: info.udid.clone(),
                        index: index.clone(),
                        albums: album_res.albums.clone(),
                        album_warning: album_res.warning.clone(),
                    });
                }
            }
            let status_msg = format!(
                "Ready: {} items ({})",
                index.items.len(),
                scanner::format_bytes(index.total_bytes)
            );
            RefreshOutcome {
                device_status,
                mount_guard: Some(guard),
                scan_index: Some(index),
                albums: album_res.albums,
                album_warning: album_res.warning,
                shared_apps,
                status_msg,
            }
        }
        Err(err) => RefreshOutcome {
            device_status,
            mount_guard: Some(guard),
            scan_index: None,
            albums: Vec::new(),
            album_warning: None,
            shared_apps,
            status_msg: format!("Scan failed: {err}"),
        },
    }
}

fn expand_tilde(input: &str) -> PathBuf {
    if input == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    } else if let Some(rest) = input.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(input)
}

fn log_hint() -> String {
    translog::default_path()
        .map(|p| format!(" · {}", AppState::display_path(&p)))
        .unwrap_or_default()
}

fn format_copy_summary(summary: &copier::CopySummary, is_send: bool) -> String {
    let prefix = if summary.cancelled {
        "Cancelled"
    } else if !summary.failed_files.is_empty() {
        "Incomplete"
    } else {
        "Done"
    };
    let verb = if is_send { "sent" } else { "copied" };
    // Short, so the log path after it still fits an 80-column footer.
    if !summary.failed_files.is_empty() {
        let failed = summary.failed_files.len();
        return format!("{prefix}: {failed} failed, {} {verb}", summary.copied_files);
    }
    let mut msg = format!(
        "{prefix}: {} {verb} ({})",
        summary.copied_files,
        scanner::format_bytes(summary.copied_bytes),
    );
    if summary.skipped_files > 0 {
        msg.push_str(&format!(", {} skipped", summary.skipped_files));
    }
    msg
}

/// RAII terminal wrapper ensuring raw mode and alternate screen are always restored.
struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
}

impl TerminalGuard {
    fn new() -> anyhow::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(err.into());
        }
        let backend = CrosstermBackend::new(stdout);
        match Terminal::new(backend) {
            Ok(terminal) => Ok(Self { terminal }),
            Err(err) => {
                let _ = disable_raw_mode();
                let mut out = io::stdout();
                let _ = execute!(out, LeaveAlternateScreen);
                Err(err.into())
            }
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

pub fn run(mount_dir: Option<PathBuf>, dest: Option<PathBuf>) -> anyhow::Result<()> {
    let mut guard = TerminalGuard::new()?;
    let mut app = AppState::new(mount_dir, dest);
    app.start_refresh(false);
    app.start_update_check();

    loop {
        app.poll_refresh_events();
        app.poll_copy_events();
        app.poll_update_events();
        if app.is_refreshing() || app.is_copying() {
            app.anim_tick = app.anim_tick.wrapping_add(1);
        }
        guard.terminal.draw(|frame| ui::render(frame, &mut app))?;

        if event::poll(Duration::from_millis(50))? {
            if let Event::Key(key) = event::read()? {
                if app.handle_key(key) {
                    break;
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use std::fs;
    use tempfile::TempDir;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn setup_mock_mount() -> TempDir {
        let tmp = TempDir::new().unwrap();
        let dcim = tmp.path().join("DCIM/100APPLE");
        fs::create_dir_all(&dcim).unwrap();
        fs::write(dcim.join("IMG_0001.JPG"), b"hello").unwrap();
        fs::write(dcim.join("IMG_0002.MOV"), b"world!!").unwrap();
        tmp
    }

    #[test]
    fn refresh_with_mount_dir_populates_scan_index_and_buckets() {
        let mount = setup_mock_mount();
        let dest = TempDir::new().unwrap();
        let mut app = AppState::new(
            Some(mount.path().to_path_buf()),
            Some(dest.path().to_path_buf()),
        );
        app.refresh();

        assert!(app.scan_index.is_some());
        assert!(!app.current_buckets().is_empty());
        assert!(app.album_warning.is_some());

        app.handle_key(key(KeyCode::Char('3')));
        assert_eq!(app.tab, Tab::DcimFolders);
        assert_eq!(app.current_buckets().len(), 1);
        assert_eq!(app.current_buckets()[0].bucket.label, "100APPLE");
    }

    #[test]
    fn selection_and_deduplication_across_year_and_month() {
        let mount = setup_mock_mount();
        let dest = TempDir::new().unwrap();
        let mut app = AppState::new(
            Some(mount.path().to_path_buf()),
            Some(dest.path().to_path_buf()),
        );
        app.refresh();

        // Select all in YearsMonths (both the year and the month bucket).
        app.handle_key(key(KeyCode::Char('a')));
        let items = app.collect_selected_items();
        // Should deduplicate to the 2 unique files, not 4.
        assert_eq!(items.len(), 2);

        // Toggle select all again -> deselects all.
        app.handle_key(key(KeyCode::Char('a')));
        assert!(app.selected_keys.is_empty());
    }

    #[test]
    fn dest_editor_saves_and_cancels() {
        let mut app = AppState::new(None, Some(PathBuf::from("/tmp/orig")));
        app.handle_key(key(KeyCode::Char('d')));
        assert!(app.editing_dest);

        app.handle_key(key(KeyCode::Esc));
        assert!(!app.editing_dest);
        assert_eq!(app.dest_dir, PathBuf::from("/tmp/orig"));

        app.handle_key(key(KeyCode::Char('d')));
        app.dest_input = "/tmp/new_dest".to_string();
        app.handle_key(key(KeyCode::Enter));
        assert!(!app.editing_dest);
        assert_eq!(app.dest_dir, PathBuf::from("/tmp/new_dest"));
    }

    #[test]
    fn help_overlay_and_quit_behavior() {
        let mut app = AppState::new(None, None);
        assert!(!app.show_help);

        assert!(!app.handle_key(key(KeyCode::Char('?'))));
        assert!(app.show_help);

        // Esc closes help instead of quitting.
        assert!(!app.handle_key(key(KeyCode::Esc)));
        assert!(!app.show_help);

        // q quits when idle.
        assert!(app.handle_key(key(KeyCode::Char('q'))));
    }

    #[test]
    fn ctrl_c_quits_idle_and_cancels_active_transfer() {
        let mut app = AppState::new(None, None);
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(app.handle_key(ctrl_c));

        let (_tx, rx) = mpsc::channel();
        app.copy_rx = Some(rx);
        app.cancel_flag.store(false, Ordering::Relaxed);
        assert!(!app.handle_key(ctrl_c));
        assert!(app.cancel_flag.load(Ordering::Relaxed));
    }

    #[test]
    fn start_copy_blocked_while_refreshing() {
        let mount = setup_mock_mount();
        let dest = TempDir::new().unwrap();
        let mut app = AppState::new(
            Some(mount.path().to_path_buf()),
            Some(dest.path().to_path_buf()),
        );
        app.refresh();
        let (_tx, rx) = mpsc::channel();
        app.refresh_rx = Some(rx);

        app.start_copy();
        assert!(!app.is_copying());
        assert!(app.status_msg.contains("Wait for device refresh"));
    }

    #[test]
    fn send_tab_browses_selects_cycles_apps_and_edits_folder() {
        let local = TempDir::new().unwrap();
        let sub = local.path().join("Trip");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("A.JPG"), b"123").unwrap();
        fs::write(local.path().join("B.HEIC"), b"12345").unwrap();

        let mut app = AppState::new(None, Some(local.path().to_path_buf()));
        app.shared_apps = vec![
            device::SharedApp {
                bundle_id: "com.one".to_string(),
                display_name: "App One".to_string(),
            },
            device::SharedApp {
                bundle_id: "com.two".to_string(),
                display_name: "App Two".to_string(),
            },
        ];

        app.handle_key(key(KeyCode::Char('4')));
        assert_eq!(app.tab, Tab::SendToIphone);
        assert_eq!(app.send_entries.len(), 2);

        // First entry is Trip/ folder — toggle select and select all
        app.handle_key(key(KeyCode::Char(' ')));
        assert_eq!(app.send_selected.len(), 1);
        app.handle_key(key(KeyCode::Char('a')));
        assert_eq!(app.send_selected.len(), 2);
        app.handle_key(key(KeyCode::Char('a')));
        assert!(app.send_selected.is_empty());

        // Enter opens folder when nothing checked
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.send_dir, sub);
        assert_eq!(app.send_entries.len(), 1);

        // Backspace navigates back to parent
        app.handle_key(key(KeyCode::Backspace));
        assert_eq!(app.send_dir, local.path());

        // Cycle target app with t
        assert_eq!(app.active_shared_app().unwrap().bundle_id, "com.one");
        app.handle_key(key(KeyCode::Char('t')));
        assert_eq!(app.active_shared_app().unwrap().bundle_id, "com.two");

        // d edits source folder on Tab 4
        app.handle_key(key(KeyCode::Char('d')));
        app.dest_input = sub.display().to_string();
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.send_dir, sub);
    }
}
