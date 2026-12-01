//! Built-in updates from GitHub Releases.
//!
//! The app reads `latest.json` (about 1 KB) from the newest release on
//! github.com/PourquoiPasMoi/rar-light. An update is only installed if its
//! installer is signed with the project's private key, checked against the
//! public key in tauri.conf.json, so nobody else can push an update.

use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, State, Url};
use tauri_plugin_updater::{Update, UpdaterExt};

pub const REPO: &str = "PourquoiPasMoi/rar-light";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    version: String,
    current: String,
    notes: Option<String>,
    date: Option<String>,
}

/// What a check found: the update (if any) and the newest version on GitHub.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    update: Option<UpdateInfo>,
    newest: Option<String>,
    current: String,
}

/// Tag of the newest release, straight from the GitHub API ("v1.0.1").
async fn newest_tag() -> Option<String> {
    let response = reqwest::Client::new()
        .get(format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .header("User-Agent", "rar-light")
        .header("Accept", "application/vnd.github+json")
        .header("Cache-Control", "no-cache")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: serde_json::Value = response.json().await.ok()?;
    body.get("tag_name")?.as_str().map(str::to_string)
}

/// Where to read latest.json from, most reliable first: the newest release's
/// own copy (its address never changes, so no cache can serve an old one),
/// then the "latest release" link with a cache-busting query.
async fn endpoints() -> Vec<Url> {
    let mut list = Vec::new();
    if let Some(tag) = newest_tag().await {
        if let Ok(url) = Url::parse(&format!("https://github.com/{REPO}/releases/download/{tag}/latest.json")) {
            list.push(url);
        }
    }
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    if let Ok(url) = Url::parse(&format!("https://github.com/{REPO}/releases/latest/download/latest.json?t={stamp}")) {
        list.push(url);
    }
    list
}

/// The portable exe (RARLight.exe from the releases page) runs from wherever
/// it was saved, without an uninstaller next to it. It updates by replacing
/// itself with the new portable exe instead of running the installer, which
/// would install a second copy and leave this one old.
fn portable() -> bool {
    cfg!(windows)
        && std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| !d.join("uninstall.exe").exists()))
            .unwrap_or(false)
}

/// latest.json entry for the portable exe.
const PORTABLE_TARGET: &str = "windows-x86_64-portable";

/// Swap the running exe for `bytes` (already signature-checked) and start
/// the new one. A running exe can be renamed, just not overwritten.
fn replace_self(bytes: &[u8]) -> Result<std::path::PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let new = exe.with_extension("exe.new");
    let old = exe.with_extension("exe.old");
    let cant = |e: std::io::Error| format!("Could not replace {}: {e}. Download the new version from the releases page instead.", exe.display());
    std::fs::write(&new, bytes).map_err(cant)?;
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(&exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(cant(e));
    }
    if let Err(e) = std::fs::rename(&new, &exe) {
        let _ = std::fs::rename(&old, &exe);
        return Err(cant(e));
    }
    Ok(exe)
}

/// Delete the copy left behind by the last portable update.
pub fn cleanup_portable_update() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(exe.with_extension("exe.old"));
    }
}

/// Check every source and keep the newest update any of them offers.
async fn find_update(app: &AppHandle) -> Result<(Option<Update>, Option<String>), String> {
    let mut best: Option<Update> = None;
    let mut newest: Option<String> = None;
    let mut last_error = None;
    for url in endpoints().await {
        let updater = app
            .updater_builder()
            .endpoints(vec![url])
            .and_then(|b| b.header("Cache-Control", "no-cache"))
            .map(|b| b.timeout(Duration::from_secs(20)))
            .map(|b| if portable() { b.target(PORTABLE_TARGET) } else { b })
            .and_then(|b| b.build());
        let updater = match updater {
            Ok(u) => u,
            Err(e) => {
                last_error = Some(friendly(e));
                continue;
            }
        };
        match updater.check().await {
            Ok(Some(update)) => {
                if newest.as_ref().map(|n| newer_than(&update.version, n)).unwrap_or(true) {
                    newest = Some(update.version.clone());
                }
                if best.as_ref().map(|b| newer_than(&update.version, &b.version)).unwrap_or(true) {
                    best = Some(update);
                }
            }
            Ok(None) => {
                if newest.is_none() {
                    newest = Some(app.package_info().version.to_string());
                }
            }
            Err(e) => last_error = Some(friendly(e)),
        }
    }
    if best.is_none() && newest.is_none() {
        return Err(last_error.unwrap_or_else(|| "Could not reach GitHub. Check your connection and try again.".into()));
    }
    Ok((best, newest))
}

/// "1.10.0" is newer than "1.9.2".
fn newer_than(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> { v.trim_start_matches('v').split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    parts(a) > parts(b)
}

/// Update found by the last check, kept so "install" does not ask GitHub again.
#[derive(Default)]
pub struct Pending(Mutex<Option<Update>>);

fn friendly(e: tauri_plugin_updater::Error) -> String {
    let text = e.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("signature") {
        "The update's signature did not match, so it was not installed.".into()
    } else if ["network", "connect", "dns", "request", "timed out"].iter().any(|w| lower.contains(w)) {
        "Could not reach GitHub. Check your connection and try again.".into()
    } else {
        format!("Update failed: {text}")
    }
}

#[tauri::command]
pub fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

/// Ask GitHub whether a newer version exists.
#[tauri::command]
pub async fn update_check(app: AppHandle, pending: State<'_, Pending>) -> Result<CheckResult, String> {
    let (update, newest) = find_update(&app).await?;
    let info = update.as_ref().map(|u| UpdateInfo {
        version: u.version.clone(),
        current: u.current_version.clone(),
        notes: u.body.clone(),
        date: u.date.map(|d| d.to_string()),
    });
    *pending.0.lock().map_err(|_| "poisoned")? = update;
    Ok(CheckResult { update: info, newest, current: app.package_info().version.to_string() })
}

/// Open the releases page in the browser, for installing by hand.
#[tauri::command]
pub fn open_releases() -> Result<(), String> {
    #[cfg(windows)]
    let program = "explorer";
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(not(any(windows, target_os = "macos")))]
    let program = "xdg-open";
    std::process::Command::new(program)
        .arg(format!("https://github.com/{REPO}/releases/latest"))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Download, verify and install the update, then restart. Progress goes to
/// `on_progress` as `{ received, total }` and finally `{ stage: "installing" }`.
#[tauri::command]
pub async fn update_install(
    app: AppHandle,
    pending: State<'_, Pending>,
    on_progress: Channel<serde_json::Value>,
) -> Result<(), String> {
    let stored = pending.0.lock().map_err(|_| "poisoned")?.take();
    let update = match stored {
        Some(update) => update,
        None => find_update(&app).await?.0.ok_or("You already have the latest version.")?,
    };
    let mut received = 0u64;
    let progress = on_progress.clone();
    let bytes = update
        .download(
            move |chunk, total| {
                received += chunk as u64;
                let _ = progress.send(serde_json::json!({ "received": received, "total": total }));
            },
            || {},
        )
        .await
        .map_err(friendly)?;
    let _ = on_progress.send(serde_json::json!({ "stage": "installing" }));
    if portable() {
        let exe = replace_self(&bytes)?;
        std::process::Command::new(&exe).spawn().map_err(|e| format!("Updated, but could not restart: {e}"))?;
        app.exit(0);
        return Ok(());
    }
    update.install(bytes).map_err(friendly)?;
    app.restart();
}

#[cfg(test)]
mod tests {
    use super::newer_than;

    #[test]
    fn versions() {
        assert!(newer_than("1.0.1", "1.0.0"));
        assert!(newer_than("1.10.0", "1.9.9"));
        assert!(!newer_than("1.0.0", "1.0.0"));
    }
}
