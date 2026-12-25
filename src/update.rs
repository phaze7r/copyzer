use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const CHECK_INTERVAL_SECS: i64 = 24 * 60 * 60;
const LATEST_RELEASE_URL: &str = "https://github.com/phaze7r/copyzer/releases/latest";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct UpdateCache {
    checked_at: i64,
    latest_version: String,
    notified_version: Option<String>,
}

fn cache_file_path(dir: &Path) -> PathBuf {
    dir.join("update-check.json")
}

fn load_cache_from_dir(dir: &Path) -> Option<UpdateCache> {
    let bytes = fs::read(cache_file_path(dir)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn save_cache_to_dir(dir: &Path, cache: &UpdateCache) {
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }

    let final_path = cache_file_path(dir);
    let tmp_path = final_path.with_extension("json.tmp");
    if let Ok(bytes) = serde_json::to_vec(cache) {
        if fs::write(&tmp_path, bytes).is_ok() {
            let _ = fs::rename(&tmp_path, &final_path);
        }
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn update_check_disabled() -> bool {
    std::env::var("COPYZER_NO_UPDATE_CHECK")
        .map(|v| {
            let trimmed = v.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let mut parts = stripped.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next()?.parse().ok()?;
    let patch_raw = parts.next()?;
    let patch_num = patch_raw.split(['-', '+']).next()?;
    let patch: u64 = patch_num.parse().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

pub fn parse_latest_tag_from_headers(headers: &str) -> Option<String> {
    for line in headers.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("location") {
            continue;
        }
        let loc = value.trim().trim_end_matches('/');
        if let Some((_, tag)) = loc.rsplit_once("/releases/tag/") {
            if let Some((maj, min, pat)) = parse_semver(tag) {
                return Some(format!("{maj}.{min}.{pat}"));
            }
        }
    }
    None
}

pub fn recommended_update_command() -> String {
    #[cfg(target_os = "linux")]
    {
        let is_arch = Path::new("/etc/arch-release").exists();
        let is_pacman_bin = std::env::current_exe()
            .ok()
            .is_some_and(|p| p == Path::new("/usr/bin/copyzer"));
        if is_arch && is_pacman_bin {
            let is_omarchy = Path::new("/usr/share/omarchy").exists()
                || dirs::state_dir()
                    .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))
                    .is_some_and(|d| d.join("omarchy").exists());
            if is_omarchy {
                return "omarchy update (or: sudo pacman -Syy && sudo pacman -S copyzer)"
                    .to_string();
            }
            return "sudo pacman -Syu (or: sudo pacman -Syy && sudo pacman -S copyzer)"
                .to_string();
        }
    }

    #[cfg(target_os = "windows")]
    {
        return "Download latest ZIP from github.com/phaze7r/copyzer/releases/latest".to_string();
    }

    #[cfg(not(target_os = "windows"))]
    {
        "curl -fsSL https://raw.githubusercontent.com/phaze7r/copyzer/main/install.sh | bash"
            .to_string()
    }
}

fn fetch_latest_version() -> Option<String> {
    let out = Command::new("curl")
        .args(["-fsSI", "--max-time", "3", LATEST_RELEASE_URL])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_latest_tag_from_headers(&String::from_utf8_lossy(&out.stdout))
}

pub fn check_for_update(notify: bool) -> Option<UpdateInfo> {
    check_for_update_inner(false, notify)
}

pub fn check_for_update_fresh() -> Option<UpdateInfo> {
    check_for_update_inner(true, false)
}

fn check_for_update_inner(force: bool, notify: bool) -> Option<UpdateInfo> {
    if update_check_disabled() {
        return None;
    }

    let now = now_unix_secs();
    let dir = crate::cache::cache_dir();
    let mut cached = dir.as_deref().and_then(load_cache_from_dir);

    let latest = if !force {
        if let Some(ref c) = cached {
            if now.saturating_sub(c.checked_at) < CHECK_INTERVAL_SECS {
                Some(c.latest_version.clone())
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let latest = match latest {
        Some(v) => v,
        None => {
            let fetched = fetch_latest_version()?;
            let prev_notified = cached
                .as_ref()
                .filter(|c| c.latest_version == fetched)
                .and_then(|c| c.notified_version.clone());
            let new_cache = UpdateCache {
                checked_at: now,
                latest_version: fetched.clone(),
                notified_version: prev_notified,
            };
            if let Some(ref d) = dir {
                save_cache_to_dir(d, &new_cache);
            }
            cached = Some(new_cache);
            fetched
        }
    };

    let current = env!("CARGO_PKG_VERSION");
    if !is_newer(&latest, current) {
        return None;
    }

    let info = UpdateInfo {
        current_version: current.to_string(),
        latest_version: latest.clone(),
        update_command: recommended_update_command(),
    };

    if notify {
        let already_notified = cached
            .as_ref()
            .and_then(|c| c.notified_version.as_deref())
            == Some(latest.as_str());
        if !already_notified {
            crate::device::notify_desktop(
                &format!("Copyzer v{latest} Available"),
                &format!("Update: {}", info.update_command),
            );
            if let Some(ref d) = dir {
                let updated = UpdateCache {
                    checked_at: cached.as_ref().map(|c| c.checked_at).unwrap_or(now),
                    latest_version: latest,
                    notified_version: Some(info.latest_version.clone()),
                };
                save_cache_to_dir(d, &updated);
            }
        }
    }

    Some(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parse_semver_and_is_newer() {
        assert_eq!(parse_semver("v0.3.2"), Some((0, 3, 2)));
        assert_eq!(parse_semver("V1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_semver("0.3.2-rc.1"), Some((0, 3, 2)));
        assert_eq!(parse_semver("invalid"), None);
        assert_eq!(parse_semver("1.2"), None);

        assert!(is_newer("v0.3.2", "0.3.1"));
        assert!(is_newer("0.4.0", "0.3.9"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(!is_newer("0.3.1", "0.3.1"));
        assert!(!is_newer("0.3.0", "0.3.1"));
        assert!(!is_newer("bad", "0.3.1"));
    }

    #[test]
    fn parse_latest_tag_from_headers_extracts_version() {
        let headers = "\
HTTP/2 302 \r
content-type: text/html; charset=utf-8\r
location: https://github.com/phaze7r/copyzer/releases/tag/v0.3.2\r
content-length: 0\r
";
        assert_eq!(
            parse_latest_tag_from_headers(headers).as_deref(),
            Some("0.3.2")
        );
        assert_eq!(parse_latest_tag_from_headers("HTTP/2 200\r\n"), None);
        assert_eq!(
            parse_latest_tag_from_headers("Location: https://github.com/phaze7r/copyzer\r\n"),
            None
        );
    }

    #[test]
    fn cache_roundtrip_and_notified_tracking() {
        let tmp = TempDir::new().unwrap();
        let entry = UpdateCache {
            checked_at: 1_700_000_000,
            latest_version: "0.3.2".to_string(),
            notified_version: Some("0.3.2".to_string()),
        };
        save_cache_to_dir(tmp.path(), &entry);
        let loaded = load_cache_from_dir(tmp.path()).unwrap();
        assert_eq!(loaded, entry);
    }
}
