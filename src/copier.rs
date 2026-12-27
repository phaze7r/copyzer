use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{bail, Context};
use filetime::FileTime;
use serde::Serialize;

use crate::device;
use crate::scanner::{self, MediaItem};
use crate::translog::{self, TransferLog};

const COPY_BUF_SIZE: usize = 1024 * 1024; // 1 MiB reusable buffer for USB-C / ifuse throughput

pub fn default_dest_dir() -> PathBuf {
    dirs::picture_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Pictures")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Copyzer")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestLayout {
    YearMonth,
    FlatBucket(String),
}

#[derive(Debug, Clone)]
pub struct CopyProgress {
    pub current_file: String,
    pub copied_files: usize,
    pub skipped_files: usize,
    pub total_files: usize,
    pub copied_bytes: u64,
    pub skipped_bytes: u64,
    pub total_bytes: u64,
    pub bytes_per_sec: u64,
    /// `None` until there is enough data to estimate.
    pub eta_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct CopySummary {
    pub copied_files: usize,
    pub skipped_files: usize,
    pub failed_files: Vec<(String, String)>,
    pub copied_bytes: u64,
    pub cancelled: bool,
}

enum SingleCopyOutcome {
    Copied(u64),
    Cancelled,
}

pub fn copy_items<F>(
    items: &[&MediaItem],
    dest_root: &Path,
    layout: &DestLayout,
    cancel: &AtomicBool,
    on_progress: F,
) -> anyhow::Result<CopySummary>
where
    F: FnMut(CopyProgress),
{
    let planned: Vec<(PathBuf, &MediaItem)> = items
        .iter()
        .map(|&item| (dest_path_for(dest_root, layout, item), item))
        .collect();
    copy_logged(&planned, dest_root, cancel, on_progress)
}

pub fn copy_bucketed_items<F>(
    batches: &[(String, Vec<MediaItem>)],
    dest_root: &Path,
    cancel: &AtomicBool,
    on_progress: F,
) -> anyhow::Result<CopySummary>
where
    F: FnMut(CopyProgress),
{
    let mut planned: Vec<(PathBuf, &MediaItem)> = Vec::new();
    for (bucket_name, items) in batches {
        let layout = DestLayout::FlatBucket(bucket_name.clone());
        for item in items {
            planned.push((dest_path_for(dest_root, &layout, item), item));
        }
    }
    copy_logged(&planned, dest_root, cancel, on_progress)
}

fn copy_logged<F>(
    planned: &[(PathBuf, &MediaItem)],
    dest_root: &Path,
    cancel: &AtomicBool,
    on_progress: F,
) -> anyhow::Result<CopySummary>
where
    F: FnMut(CopyProgress),
{
    let mut log = TransferLog::open(translog::default_path().as_deref());
    let bytes: u64 = planned.iter().map(|(_, item)| item.size).sum();
    log.line(&format!(
        "START copy {} files, {} -> {}",
        planned.len(),
        scanner::format_bytes(bytes),
        dest_root.display()
    ));
    let result = copy_planned_items(planned, cancel, on_progress, &mut log);
    log_end(&mut log, &result);
    result
}

const ETA_WARMUP_SECS: f64 = 3.0;

fn eta_secs(remaining_bytes: u64, bytes_per_sec: u64, elapsed_secs: f64) -> Option<u64> {
    (elapsed_secs >= ETA_WARMUP_SECS && bytes_per_sec > 0)
        .then(|| remaining_bytes.div_ceil(bytes_per_sec))
}

fn log_failure(log: &mut TransferLog, file: &str, position: usize, total: usize, error: &str) {
    log.fail(&format!("{file} at {position}/{total}: {error}"));
}

fn log_end(log: &mut TransferLog, result: &anyhow::Result<CopySummary>) {
    log.line(&match result {
        Ok(s) => {
            let state = if s.cancelled {
                "cancelled"
            } else if s.failed_files.is_empty() {
                "complete"
            } else {
                "incomplete"
            };
            format!(
                "END {state}: {} done, {} skipped, {} failed",
                s.copied_files,
                s.skipped_files,
                s.failed_files.len()
            )
        }
        Err(err) => format!("END aborted: {err:#}"),
    });
}

fn copy_planned_items<F>(
    planned: &[(PathBuf, &MediaItem)],
    cancel: &AtomicBool,
    mut on_progress: F,
    log: &mut TransferLog,
) -> anyhow::Result<CopySummary>
where
    F: FnMut(CopyProgress),
{
    let total_files = planned.len();
    let total_bytes: u64 = planned.iter().map(|(_, item)| item.size).sum();
    let mut summary = CopySummary::default();
    let mut skipped_bytes = 0u64;
    let mut failed_bytes = 0u64;
    let mut buf = vec![0u8; COPY_BUF_SIZE];
    let mut created_dirs: HashSet<PathBuf> = HashSet::new();
    let started_at = Instant::now();

    let calc_speed = |copied_bytes: u64, start: &Instant| -> u64 {
        let secs = start.elapsed().as_secs_f64();
        if secs > 0.001 {
            (copied_bytes as f64 / secs) as u64
        } else {
            copied_bytes
        }
    };

    for (base_dest, item) in planned {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }

        let dest_path = match resolve_safe_dest_path(base_dest, item) {
            DestResolution::SkipExisting => {
                summary.skipped_files += 1;
                skipped_bytes = skipped_bytes.saturating_add(item.size);
                on_progress(CopyProgress {
                    current_file: item.filename.clone(),
                    copied_files: summary.copied_files,
                    skipped_files: summary.skipped_files,
                    total_files,
                    copied_bytes: summary.copied_bytes,
                    skipped_bytes,
                    total_bytes,
                    bytes_per_sec: calc_speed(summary.copied_bytes, &started_at),
                    eta_secs: eta_secs(
                        total_bytes.saturating_sub(summary.copied_bytes + skipped_bytes + failed_bytes),
                        calc_speed(summary.copied_bytes, &started_at),
                        started_at.elapsed().as_secs_f64(),
                    ),
                });
                continue;
            }
            DestResolution::WriteTo(path) => path,
        };

        let base_copied = summary.copied_bytes;
        let copied_files_so_far = summary.copied_files;
        let skipped_files_so_far = summary.skipped_files;

        let res = copy_single_file(
            item,
            &dest_path,
            &mut buf,
            &mut created_dirs,
            cancel,
            |in_flight_bytes| {
                let current_total = base_copied.saturating_add(in_flight_bytes);
                on_progress(CopyProgress {
                    current_file: item.filename.clone(),
                    copied_files: copied_files_so_far,
                    skipped_files: skipped_files_so_far,
                    total_files,
                    copied_bytes: current_total,
                    skipped_bytes,
                    total_bytes,
                    bytes_per_sec: calc_speed(current_total, &started_at),
                    eta_secs: eta_secs(
                        total_bytes.saturating_sub(current_total + skipped_bytes + failed_bytes),
                        calc_speed(current_total, &started_at),
                        started_at.elapsed().as_secs_f64(),
                    ),
                });
            },
        );

        match res {
            Ok(SingleCopyOutcome::Copied(bytes)) => {
                summary.copied_files += 1;
                summary.copied_bytes += bytes;
            }
            Ok(SingleCopyOutcome::Cancelled) => {
                summary.cancelled = true;
                break;
            }
            Err(err) => {
                // `{:#}` keeps the OS error behind the context message.
                let error = format!("{err:#}");
                let position = summary.copied_files + summary.skipped_files + summary.failed_files.len() + 1;
                log_failure(log, &item.filename, position, total_files, &error);
                failed_bytes = failed_bytes.saturating_add(item.size);
                summary.failed_files.push((item.filename.clone(), error));
            }
        }

        on_progress(CopyProgress {
            current_file: item.filename.clone(),
            copied_files: summary.copied_files,
            skipped_files: summary.skipped_files,
            total_files,
            copied_bytes: summary.copied_bytes,
            skipped_bytes,
            total_bytes,
            bytes_per_sec: calc_speed(summary.copied_bytes, &started_at),
            eta_secs: eta_secs(
                total_bytes.saturating_sub(summary.copied_bytes + skipped_bytes + failed_bytes),
                calc_speed(summary.copied_bytes, &started_at),
                started_at.elapsed().as_secs_f64(),
            ),
        });
    }

    Ok(summary)
}

enum DestResolution {
    SkipExisting,
    WriteTo(PathBuf),
}

/// Ensures existing user files are never overwritten.
/// - Same filename + same byte size => skip (idempotent resume).
/// - Same filename + different byte size (e.g. IMG_9999 rollover across DCIM folders) =>
///   disambiguate with `<stem>_<dcim_folder>.<ext>` (or numeric suffix).
fn resolve_safe_dest_path(base_dest: &Path, item: &MediaItem) -> DestResolution {
    match fs::metadata(base_dest) {
        Ok(meta) if meta.is_file() => {
            if meta.len() == item.size {
                return DestResolution::SkipExisting;
            }
        }
        Err(_) => return DestResolution::WriteTo(base_dest.to_path_buf()),
        Ok(_) => {}
    }

    let parent = base_dest.parent().unwrap_or_else(|| Path::new("."));
    let safe_name = sanitize_name(&item.filename);
    let (stem, ext) = match safe_name.rfind('.') {
        Some(idx) if idx > 0 => (&safe_name[..idx], &safe_name[idx..]),
        _ => (safe_name.as_str(), ""),
    };
    let folder_tag = sanitize_name(&item.dcim_folder);

    let candidate = parent.join(format!("{stem}_{folder_tag}{ext}"));
    match fs::metadata(&candidate) {
        Ok(meta) if meta.is_file() && meta.len() == item.size => {
            return DestResolution::SkipExisting;
        }
        Err(_) => return DestResolution::WriteTo(candidate),
        Ok(_) => {}
    }

    for n in 2..=1000u32 {
        let numbered = parent.join(format!("{stem}_{folder_tag}_{n}{ext}"));
        match fs::metadata(&numbered) {
            Ok(meta) if meta.is_file() && meta.len() == item.size => {
                return DestResolution::SkipExisting;
            }
            Err(_) => return DestResolution::WriteTo(numbered),
            Ok(_) => {}
        }
    }

    DestResolution::WriteTo(candidate)
}

fn dest_path_for(dest_root: &Path, layout: &DestLayout, item: &MediaItem) -> PathBuf {
    let safe_filename = sanitize_name(&item.filename);
    match layout {
        DestLayout::YearMonth => dest_root
            .join(format!("{:04}", item.year))
            .join(format!("{:02}", item.month))
            .join(safe_filename),
        DestLayout::FlatBucket(name) => dest_root
            .join(sanitize_name(name))
            .join(safe_filename),
    }
}

fn sanitize_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();

    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "_".to_string()
    } else {
        cleaned
    }
}

fn part_path_for(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".copyzer.part");
    PathBuf::from(os)
}

fn resolve_safe_send_dest(dest_dir: &Path, safe_name: &str, size: u64) -> DestResolution {
    let base_dest = dest_dir.join(safe_name);
    match fs::metadata(&base_dest) {
        Ok(meta) if meta.is_file() => {
            if meta.len() == size {
                return DestResolution::SkipExisting;
            }
        }
        Err(_) => return DestResolution::WriteTo(base_dest),
        Ok(_) => {}
    }

    let (stem, ext) = match safe_name.rfind('.') {
        Some(idx) if idx > 0 => (&safe_name[..idx], &safe_name[idx..]),
        _ => (safe_name, ""),
    };

    for n in 2..=1000u32 {
        let numbered = dest_dir.join(format!("{stem}_{n}{ext}"));
        match fs::metadata(&numbered) {
            Ok(meta) if meta.is_file() && meta.len() == size => {
                return DestResolution::SkipExisting;
            }
            Err(_) => return DestResolution::WriteTo(numbered),
            Ok(_) => {}
        }
    }

    DestResolution::WriteTo(base_dest)
}

fn copy_single_file<P>(
    item: &MediaItem,
    dest: &Path,
    buf: &mut [u8],
    created_dirs: &mut HashSet<PathBuf>,
    cancel: &AtomicBool,
    on_chunk: P,
) -> anyhow::Result<SingleCopyOutcome>
where
    P: FnMut(u64),
{
    let mtime = Some(FileTime::from_unix_time(item.mtime, 0));
    copy_file_stream(
        &item.path,
        dest,
        item.size,
        mtime,
        buf,
        created_dirs,
        cancel,
        on_chunk,
    )
}

#[allow(clippy::too_many_arguments)]
fn copy_file_stream<P>(
    src: &Path,
    dest: &Path,
    expected_size: u64,
    mtime: Option<FileTime>,
    buf: &mut [u8],
    created_dirs: &mut HashSet<PathBuf>,
    cancel: &AtomicBool,
    mut on_chunk: P,
) -> anyhow::Result<SingleCopyOutcome>
where
    P: FnMut(u64),
{
    if let Some(parent) = dest.parent() {
        if !created_dirs.contains(parent) {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create destination directory {}", parent.display())
            })?;
            created_dirs.insert(parent.to_path_buf());
        }
    }

    let part_path = part_path_for(dest);

    let result = (|| -> anyhow::Result<SingleCopyOutcome> {
        let mut src_file = File::open(src)
            .with_context(|| format!("failed to open source {}", src.display()))?;
        let mut part_file = File::create(&part_path)
            .with_context(|| format!("failed to create temp file {}", part_path.display()))?;

        let mut total_written = 0u64;
        let mut chunks_since_report = 0usize;

        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(part_file);
                let _ = fs::remove_file(&part_path);
                return Ok(SingleCopyOutcome::Cancelled);
            }

            let read_len = src_file
                .read(buf)
                .with_context(|| format!("failed reading from {}", src.display()))?;
            if read_len == 0 {
                break;
            }

            part_file
                .write_all(&buf[..read_len])
                .with_context(|| format!("failed writing to {}", part_path.display()))?;
            total_written += read_len as u64;
            chunks_since_report += 1;

            if chunks_since_report >= 4 {
                chunks_since_report = 0;
                on_chunk(total_written);
            }
        }

        if total_written != expected_size {
            bail!(
                "size mismatch for {}: expected {expected_size} bytes, wrote {total_written} bytes",
                src.display()
            );
        }

        if let Err(err) = part_file.sync_data() {
            // FUSE/AFC/exFAT mounts may reject fsync with EOPNOTSUPP, EACCES, or EINVAL.
            if !matches!(
                err.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
            ) && err.raw_os_error() != Some(22)
            {
                return Err(err)
                    .with_context(|| format!("failed to sync {}", part_path.display()));
            }
        }
        drop(part_file);
        if let Some(mt) = mtime {
            // Best-effort mtime preservation (some FUSE/FAT/exFAT targets disallow utimensat).
            let _ = filetime::set_file_mtime(&part_path, mt);
        }
        fs::rename(&part_path, dest).with_context(|| {
            format!("failed to rename {} to {}", part_path.display(), dest.display())
        })?;
        if let Some(mt) = mtime {
            // Re-apply after rename in case FUSE/AFC updates mtime during rename.
            let _ = filetime::set_file_mtime(dest, mt);
        }
        Ok(SingleCopyOutcome::Copied(total_written))
    })();

    if result.is_err() {
        let _ = fs::remove_file(&part_path);
    }

    result
}

pub fn send_local_files_to_dir<F>(
    files: &[PathBuf],
    dest_dir: &Path,
    cancel: &AtomicBool,
    on_progress: F,
) -> anyhow::Result<CopySummary>
where
    F: FnMut(CopyProgress),
{
    send_to_dir(files, dest_dir, cancel, on_progress, &mut TransferLog::open(None))
}

fn send_to_dir<F>(
    files: &[PathBuf],
    dest_dir: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
    log: &mut TransferLog,
) -> anyhow::Result<CopySummary>
where
    F: FnMut(CopyProgress),
{
    let mut entries: Vec<(PathBuf, String, u64, Option<FileTime>)> = Vec::with_capacity(files.len());
    let mut total_bytes = 0u64;
    for path in files {
        let meta = fs::metadata(path)
            .with_context(|| format!("failed to stat {}", path.display()))?;
        let raw_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_string());
        let safe_name = sanitize_name(&raw_name);
        let size = meta.len();
        let mtime = Some(FileTime::from_last_modification_time(&meta));
        total_bytes = total_bytes.saturating_add(size);
        entries.push((path.clone(), safe_name, size, mtime));
    }

    let total_files = entries.len();
    let mut summary = CopySummary::default();
    let mut skipped_bytes = 0u64;
    let mut failed_bytes = 0u64;
    let mut buf = vec![0u8; COPY_BUF_SIZE];
    let mut created_dirs: HashSet<PathBuf> = HashSet::new();
    let started_at = Instant::now();

    let calc_speed = |copied_bytes: u64, start: &Instant| -> u64 {
        let secs = start.elapsed().as_secs_f64();
        if secs > 0.001 {
            (copied_bytes as f64 / secs) as u64
        } else {
            copied_bytes
        }
    };

    for (src, safe_name, size, mtime) in &entries {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }

        let dest_path = match resolve_safe_send_dest(dest_dir, safe_name, *size) {
            DestResolution::SkipExisting => {
                summary.skipped_files += 1;
                skipped_bytes = skipped_bytes.saturating_add(*size);
                on_progress(CopyProgress {
                    current_file: safe_name.clone(),
                    copied_files: summary.copied_files,
                    skipped_files: summary.skipped_files,
                    total_files,
                    copied_bytes: summary.copied_bytes,
                    skipped_bytes,
                    total_bytes,
                    bytes_per_sec: calc_speed(summary.copied_bytes, &started_at),
                    eta_secs: eta_secs(
                        total_bytes.saturating_sub(summary.copied_bytes + skipped_bytes + failed_bytes),
                        calc_speed(summary.copied_bytes, &started_at),
                        started_at.elapsed().as_secs_f64(),
                    ),
                });
                continue;
            }
            DestResolution::WriteTo(path) => path,
        };

        let base_copied = summary.copied_bytes;
        let copied_files_so_far = summary.copied_files;
        let skipped_files_so_far = summary.skipped_files;

        let res = copy_file_stream(
            src,
            &dest_path,
            *size,
            *mtime,
            &mut buf,
            &mut created_dirs,
            cancel,
            |in_flight_bytes| {
                let current_total = base_copied.saturating_add(in_flight_bytes);
                on_progress(CopyProgress {
                    current_file: safe_name.clone(),
                    copied_files: copied_files_so_far,
                    skipped_files: skipped_files_so_far,
                    total_files,
                    copied_bytes: current_total,
                    skipped_bytes,
                    total_bytes,
                    bytes_per_sec: calc_speed(current_total, &started_at),
                    eta_secs: eta_secs(
                        total_bytes.saturating_sub(current_total + skipped_bytes + failed_bytes),
                        calc_speed(current_total, &started_at),
                        started_at.elapsed().as_secs_f64(),
                    ),
                });
            },
        );

        match res {
            Ok(SingleCopyOutcome::Copied(bytes)) => {
                summary.copied_files += 1;
                summary.copied_bytes += bytes;
            }
            Ok(SingleCopyOutcome::Cancelled) => {
                summary.cancelled = true;
                break;
            }
            Err(err) => {
                let error = format!("{err:#}");
                let position = summary.copied_files + summary.skipped_files + summary.failed_files.len() + 1;
                log_failure(log, safe_name, position, total_files, &error);
                failed_bytes = failed_bytes.saturating_add(*size);
                summary.failed_files.push((safe_name.clone(), error));
            }
        }

        on_progress(CopyProgress {
            current_file: safe_name.clone(),
            copied_files: summary.copied_files,
            skipped_files: summary.skipped_files,
            total_files,
            copied_bytes: summary.copied_bytes,
            skipped_bytes,
            total_bytes,
            bytes_per_sec: calc_speed(summary.copied_bytes, &started_at),
            eta_secs: eta_secs(
                total_bytes.saturating_sub(summary.copied_bytes + skipped_bytes + failed_bytes),
                calc_speed(summary.copied_bytes, &started_at),
                started_at.elapsed().as_secs_f64(),
            ),
        });
    }

    Ok(summary)
}

pub fn send_files_to_iphone<F>(
    udid: Option<&str>,
    mount_dir_override: Option<&Path>,
    app_bundle_id: Option<&str>,
    folder_name: &str,
    sources: &[PathBuf],
    cancel: &AtomicBool,
    on_progress: F,
) -> anyhow::Result<CopySummary>
where
    F: FnMut(CopyProgress),
{
    let mut log = TransferLog::open(translog::default_path().as_deref());
    log.line(&format!(
        "START send {} selected -> {}/{folder_name}",
        sources.len(),
        app_bundle_id.unwrap_or("mount")
    ));
    let result = send_to_iphone(
        udid,
        mount_dir_override,
        app_bundle_id,
        folder_name,
        sources,
        cancel,
        on_progress,
        &mut log,
    );
    log_end(&mut log, &result);
    result
}

#[allow(clippy::too_many_arguments)]
fn send_to_iphone<F>(
    udid: Option<&str>,
    mount_dir_override: Option<&Path>,
    app_bundle_id: Option<&str>,
    folder_name: &str,
    sources: &[PathBuf],
    cancel: &AtomicBool,
    mut on_progress: F,
    log: &mut TransferLog,
) -> anyhow::Result<CopySummary>
where
    F: FnMut(CopyProgress),
{
    let files = scanner::collect_local_media_files(sources);
    if files.is_empty() {
        bail!("No supported media files found in the selected paths");
    }

    let safe_folder = {
        let trimmed = folder_name.trim();
        if trimmed.is_empty() {
            "Copyzer".to_string()
        } else {
            sanitize_name(trimmed)
        }
    };

    if let Some(dir) = mount_dir_override {
        let target_dir = dir.join("Copyzer-Inbox").join(&safe_folder);
        return send_to_dir(&files, &target_dir, cancel, on_progress, log);
    }

    let udid = udid
        .filter(|u| !u.is_empty() && *u != "local")
        .context("No connected iPhone UDID available for sending")?;
    let bundle_id = app_bundle_id
        .filter(|b| !b.is_empty())
        .context("No Files-visible iOS app selected. Install VLC, Chrome, or Documents on your iPhone.")?;

    if device::has_ifuse() {
        let guard = device::mount_app_documents(udid, bundle_id)?;
        let target_dir = guard.path().join(&safe_folder);
        let summary = send_to_dir(&files, &target_dir, cancel, on_progress, log);
        drop(guard);
        return summary;
    }

    if device::has_afcclient() {
        let _ = Command::new("afcclient")
            .args(["-u", udid, "--documents", bundle_id, "mkdir", &safe_folder])
            .output();

        let total_files = files.len();
        let sizes: Vec<u64> = files
            .iter()
            .map(|p| fs::metadata(p).map(|m| m.len()).unwrap_or(0))
            .collect();
        let total_bytes: u64 = sizes.iter().sum();
        let mut summary = CopySummary::default();
        let started_at = Instant::now();
        let mut failed_bytes = 0u64;

        for (src, &size) in files.iter().zip(sizes.iter()) {
            if cancel.load(Ordering::Relaxed) {
                summary.cancelled = true;
                break;
            }
            let raw_name = src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "file".to_string());
            let safe_name = sanitize_name(&raw_name);
            let remote = format!("{safe_folder}/{safe_name}");

            match Command::new("afcclient")
                .args(["-u", udid, "--documents", bundle_id, "put"])
                .arg(src)
                .arg(&remote)
                .output()
            {
                Ok(out) if out.status.success() => {
                    summary.copied_files += 1;
                    summary.copied_bytes = summary.copied_bytes.saturating_add(size);
                }
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    let detail = if stderr.is_empty() {
                        format!("exit status {}", out.status)
                    } else {
                        stderr
                    };
                    let position = summary.copied_files + summary.failed_files.len() + 1;
                    log_failure(log, &safe_name, position, total_files, &detail);
                    failed_bytes = failed_bytes.saturating_add(size);
                    summary.failed_files.push((safe_name.clone(), detail));
                }
                Err(err) => {
                    let position = summary.copied_files + summary.failed_files.len() + 1;
                    log_failure(log, &safe_name, position, total_files, &err.to_string());
                    failed_bytes = failed_bytes.saturating_add(size);
                    summary.failed_files.push((safe_name.clone(), err.to_string()));
                }
            }

            let secs = started_at.elapsed().as_secs_f64();
            let bytes_per_sec = if secs > 0.001 {
                (summary.copied_bytes as f64 / secs) as u64
            } else {
                summary.copied_bytes
            };
            on_progress(CopyProgress {
                current_file: safe_name,
                copied_files: summary.copied_files,
                skipped_files: summary.skipped_files,
                total_files,
                copied_bytes: summary.copied_bytes,
                skipped_bytes: 0,
                total_bytes,
                bytes_per_sec,
                eta_secs: eta_secs(
                    total_bytes.saturating_sub(summary.copied_bytes + failed_bytes),
                    bytes_per_sec,
                    secs,
                ),
            });
        }
        return Ok(summary);
    }

    bail!("Neither ifuse nor afcclient is available in PATH")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eta_waits_for_data_then_counts_down() {
        assert_eq!(eta_secs(1000, 100, 1.0), None);
        assert_eq!(eta_secs(1000, 0, 10.0), None);
        assert_eq!(eta_secs(1001, 100, 10.0), Some(11));
        assert_eq!(eta_secs(0, 100, 10.0), Some(0));
    }

    #[test]
    fn log_records_failure_cause_and_incomplete_end() {
        let tmp = TempDir::new().unwrap();
        let mut item = make_source_file(tmp.path(), "IMG_1.JPG", b"abc", 0, 2025, 1);
        item.path = tmp.path().join("unplugged.JPG");
        let path = tmp.path().join("t.log");
        let mut log = TransferLog::open(Some(&path));
        let planned = [(tmp.path().join("out/IMG_1.JPG"), &item)];
        let result = copy_planned_items(&planned, &AtomicBool::new(false), |_| {}, &mut log);
        log_end(&mut log, &result);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("FAIL IMG_1.JPG at 1/1:"), "{text}");
        assert!(text.contains("os error 2"), "{text}");
        assert!(text.contains("END incomplete: 0 done, 0 skipped, 1 failed"), "{text}");
    }
    use std::io::Write;
    use tempfile::TempDir;
    use walkdir::WalkDir;

    fn make_source_file(
        dir: &Path,
        filename: &str,
        contents: &[u8],
        mtime_secs: i64,
        year: i32,
        month: u32,
    ) -> MediaItem {
        let path = dir.join(filename);
        let mut file = File::create(&path).unwrap();
        file.write_all(contents).unwrap();
        file.sync_all().unwrap();
        drop(file);

        filetime::set_file_mtime(&path, FileTime::from_unix_time(mtime_secs, 0)).unwrap();

        MediaItem {
            path,
            rel_path: format!("DCIM/100APPLE/{filename}"),
            filename: filename.to_string(),
            size: contents.len() as u64,
            mtime: mtime_secs,
            year,
            month,
            dcim_folder: "100APPLE".to_string(),
        }
    }

    fn has_part_files(root: &Path) -> bool {
        WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .ends_with(".copyzer.part")
            })
    }

    #[test]
    fn copies_into_year_month_preserves_mtime_and_leaves_no_part_files() {
        let src_dir = TempDir::new().unwrap();
        let dest_dir = TempDir::new().unwrap();

        let expected_mtime = 1_700_000_000;
        let item = make_source_file(
            src_dir.path(),
            "IMG_0001.HEIC",
            b"hello-heic-bytes",
            expected_mtime,
            2025,
            3,
        );

        let cancel = AtomicBool::new(false);
        let mut progress_events = Vec::new();
        let summary = copy_items(
            &[&item],
            dest_dir.path(),
            &DestLayout::YearMonth,
            &cancel,
            |p| progress_events.push(p),
        )
        .unwrap();

        assert_eq!(summary.copied_files, 1);
        assert_eq!(summary.skipped_files, 0);
        assert!(summary.failed_files.is_empty());
        assert_eq!(summary.copied_bytes, 16);
        assert!(!summary.cancelled);
        assert_eq!(progress_events.len(), 1);
        assert_eq!(progress_events[0].copied_files, 1);
        assert_eq!(progress_events[0].total_files, 1);

        let dest_file = dest_dir.path().join("2025/03/IMG_0001.HEIC");
        assert_eq!(fs::read(&dest_file).unwrap(), b"hello-heic-bytes");

        let dest_mtime = FileTime::from_last_modification_time(&fs::metadata(&dest_file).unwrap());
        assert_eq!(dest_mtime.unix_seconds(), expected_mtime);
        assert!(!has_part_files(dest_dir.path()));
    }

    #[test]
    fn copies_into_flat_bucket_with_sanitized_name() {
        let src_dir = TempDir::new().unwrap();
        let dest_dir = TempDir::new().unwrap();

        let item = make_source_file(
            src_dir.path(),
            "CLIP_01.MOV",
            b"mov-data",
            1_700_000_123,
            2026,
            11,
        );

        let cancel = AtomicBool::new(false);
        let summary = copy_items(
            &[&item],
            dest_dir.path(),
            &DestLayout::FlatBucket("Road/Trip:2026".to_string()),
            &cancel,
            |_| {},
        )
        .unwrap();

        assert_eq!(summary.copied_files, 1);
        let dest_file = dest_dir.path().join("Road_Trip_2026/CLIP_01.MOV");
        assert_eq!(fs::read(&dest_file).unwrap(), b"mov-data");
        assert!(!has_part_files(dest_dir.path()));
    }

    #[test]
    fn skips_already_copied_files_with_matching_size() {
        let src_dir = TempDir::new().unwrap();
        let dest_dir = TempDir::new().unwrap();

        let item = make_source_file(
            src_dir.path(),
            "IMG_0002.JPG",
            b"1234567890",
            1_700_000_000,
            2026,
            1,
        );

        let existing_dir = dest_dir.path().join("2026/01");
        fs::create_dir_all(&existing_dir).unwrap();
        let existing_file = existing_dir.join("IMG_0002.JPG");
        fs::write(&existing_file, b"abcdefghij").unwrap();

        let cancel = AtomicBool::new(false);
        let mut progress_events = Vec::new();
        let summary = copy_items(
            &[&item],
            dest_dir.path(),
            &DestLayout::YearMonth,
            &cancel,
            |p| progress_events.push(p),
        )
        .unwrap();

        assert_eq!(summary.copied_files, 0);
        assert_eq!(summary.skipped_files, 1);
        assert_eq!(summary.copied_bytes, 0);
        assert!(!summary.cancelled);
        assert_eq!(progress_events.len(), 1);
        assert_eq!(progress_events[0].skipped_files, 1);
        assert_eq!(progress_events[0].skipped_bytes, 10);
        // Existing file was not overwritten
        assert_eq!(fs::read(&existing_file).unwrap(), b"abcdefghij");
    }

    #[test]
    fn disambiguates_filename_when_existing_file_has_different_size() {
        let src_dir = TempDir::new().unwrap();
        let dest_dir = TempDir::new().unwrap();

        let mut item = make_source_file(
            src_dir.path(),
            "IMG_0001.JPG",
            b"new-larger-photo-bytes",
            1_700_000_000,
            2026,
            1,
        );
        item.dcim_folder = "136APPLE".to_string();

        let existing_dir = dest_dir.path().join("2026/01");
        fs::create_dir_all(&existing_dir).unwrap();
        let existing_file = existing_dir.join("IMG_0001.JPG");
        fs::write(&existing_file, b"short").unwrap();

        let cancel = AtomicBool::new(false);
        let summary = copy_items(
            &[&item],
            dest_dir.path(),
            &DestLayout::YearMonth,
            &cancel,
            |_| {},
        )
        .unwrap();

        assert_eq!(summary.copied_files, 1);
        assert_eq!(fs::read(&existing_file).unwrap(), b"short");
        assert_eq!(
            fs::read(existing_dir.join("IMG_0001_136APPLE.JPG")).unwrap(),
            b"new-larger-photo-bytes"
        );
    }

    #[test]
    fn respects_cancel_flag() {
        let src_dir = TempDir::new().unwrap();
        let dest_dir = TempDir::new().unwrap();

        let item1 = make_source_file(
            src_dir.path(),
            "IMG_0001.JPG",
            b"first",
            1_700_000_000,
            2026,
            2,
        );
        let item2 = make_source_file(
            src_dir.path(),
            "IMG_0002.JPG",
            b"second",
            1_700_000_001,
            2026,
            2,
        );

        let cancel = AtomicBool::new(false);
        let summary = copy_items(
            &[&item1, &item2],
            dest_dir.path(),
            &DestLayout::YearMonth,
            &cancel,
            |_| {
                cancel.store(true, Ordering::Relaxed);
            },
        )
        .unwrap();

        assert!(summary.cancelled);
        assert_eq!(summary.copied_files, 1);
        assert!(dest_dir.path().join("2026/02/IMG_0001.JPG").exists());
        assert!(!dest_dir.path().join("2026/02/IMG_0002.JPG").exists());
        assert!(!has_part_files(dest_dir.path()));
    }

    #[test]
    fn copies_bucketed_batches_into_named_folders() {
        let src_dir = TempDir::new().unwrap();
        let dest_dir = TempDir::new().unwrap();

        let item1 = make_source_file(
            src_dir.path(),
            "IMG_0001.JPG",
            b"indigo-photo",
            1_650_000_000,
            2022,
            4,
        );
        let item2 = make_source_file(
            src_dir.path(),
            "IMG_0002.JPG",
            b"texodus-photo",
            1_700_000_000,
            2025,
            8,
        );

        let batches = vec![
            ("Project Indigo".to_string(), vec![item1]),
            ("Texodus Inc".to_string(), vec![item2]),
        ];
        let cancel = AtomicBool::new(false);
        let summary = copy_bucketed_items(&batches, dest_dir.path(), &cancel, |_| {}).unwrap();

        assert_eq!(summary.copied_files, 2);
        assert_eq!(
            fs::read(dest_dir.path().join("Project Indigo/IMG_0001.JPG")).unwrap(),
            b"indigo-photo"
        );
        assert_eq!(
            fs::read(dest_dir.path().join("Texodus Inc/IMG_0002.JPG")).unwrap(),
            b"texodus-photo"
        );
    }

    #[test]
    fn send_local_files_copies_skips_disambiguates_and_cancels() {
        let src = TempDir::new().unwrap();
        let dest = TempDir::new().unwrap();

        let p1 = src.path().join("IMG_01.JPG");
        let p2 = src.path().join("IMG_02.JPG");
        fs::write(&p1, b"12345").unwrap();
        fs::write(&p2, b"different-len").unwrap();

        // Pre-populate matching size for IMG_01.JPG and different size for IMG_02.JPG
        fs::write(dest.path().join("IMG_01.JPG"), b"abcde").unwrap();
        fs::write(dest.path().join("IMG_02.JPG"), b"old").unwrap();

        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();
        let summary =
            send_local_files_to_dir(&[p1.clone(), p2.clone()], dest.path(), &cancel, |p| {
                events.push(p)
            })
            .unwrap();

        assert_eq!(summary.skipped_files, 1);
        assert_eq!(summary.copied_files, 1);
        assert!(summary.failed_files.is_empty());
        assert_eq!(events[0].skipped_bytes, 5);
        assert_eq!(fs::read(dest.path().join("IMG_01.JPG")).unwrap(), b"abcde");
        assert_eq!(fs::read(dest.path().join("IMG_02.JPG")).unwrap(), b"old");
        assert_eq!(
            fs::read(dest.path().join("IMG_02_2.JPG")).unwrap(),
            b"different-len"
        );

        let dest2 = TempDir::new().unwrap();
        let cancel2 = AtomicBool::new(false);
        let cancelled = send_local_files_to_dir(&[p1, p2], dest2.path(), &cancel2, |_| {
            cancel2.store(true, Ordering::Relaxed);
        })
        .unwrap();
        assert!(cancelled.cancelled);
        assert_eq!(cancelled.copied_files, 1);
        assert!(!has_part_files(dest2.path()));
    }

    #[test]
    fn send_files_to_iphone_with_mount_override_copies_recursively() {
        let src = TempDir::new().unwrap();
        let mount = TempDir::new().unwrap();
        let album = src.path().join("Summer");
        fs::create_dir_all(&album).unwrap();
        fs::write(album.join("CLIP.MOV"), b"video-bytes").unwrap();
        fs::write(album.join("ignore.txt"), b"nope").unwrap();

        let cancel = AtomicBool::new(false);
        let summary = send_files_to_iphone(
            None,
            Some(mount.path()),
            None,
            "My Folder",
            &[album],
            &cancel,
            |_| {},
        )
        .unwrap();

        assert_eq!(summary.copied_files, 1);
        assert_eq!(
            fs::read(mount.path().join("Copyzer-Inbox/My Folder/CLIP.MOV")).unwrap(),
            b"video-bytes"
        );
    }

    #[test]
    fn send_local_files_preserves_exact_bytes_size_and_mtime() {
        let src = TempDir::new().unwrap();
        let dest = TempDir::new().unwrap();

        let original_bytes = b"exact-original-heic-payload-with-exif-bytes";
        let expected_mtime = 1_690_000_000;
        let p = src.path().join("IMG_9999.HEIC");
        fs::write(&p, original_bytes).unwrap();
        filetime::set_file_mtime(&p, FileTime::from_unix_time(expected_mtime, 0)).unwrap();

        let cancel = AtomicBool::new(false);
        let summary = send_local_files_to_dir(&[p], dest.path(), &cancel, |_| {}).unwrap();
        assert_eq!(summary.copied_files, 1);
        assert_eq!(summary.copied_bytes, original_bytes.len() as u64);
        assert!(summary.failed_files.is_empty());

        let sent = dest.path().join("IMG_9999.HEIC");
        let meta = fs::metadata(&sent).unwrap();
        assert_eq!(meta.len(), original_bytes.len() as u64);
        assert_eq!(fs::read(&sent).unwrap(), original_bytes);
        assert_eq!(
            FileTime::from_last_modification_time(&meta).unix_seconds(),
            expected_mtime
        );
    }
}
