mod archive;
mod modern_menu;
mod platform;
mod scan;
mod updater;

use archive::create::{CreateOptions, OutFormat};
use archive::modify::ModifyOptions;
use archive::util::Progress;
use archive::{ArcError, ExtractOptions, Listing, Overwrite, Selection};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

#[derive(Default)]
struct AppState {
    cancel: Arc<AtomicBool>,
    /// Cancels the in-flight preview when a newer one starts.
    preview_cancel: Mutex<Arc<AtomicBool>>,
    scan_cancel: Arc<AtomicBool>,
    scanning: Arc<AtomicBool>,
}

#[derive(Clone, Serialize)]
struct ProgressEvent<'a> {
    done: u64,
    total: u64,
    name: &'a str,
}

fn progress(app: &AppHandle, state: &AppState, total_hint: Option<u64>) -> Progress {
    state.cancel.store(false, Ordering::Relaxed);
    let app = app.clone();
    let p = Progress::new(
        state.cancel.clone(),
        Box::new(move |done, total, name| {
            let _ = app.emit("progress", ProgressEvent { done, total, name });
        }),
    );
    if let Some(t) = total_hint {
        p.set_total(t);
    }
    p
}

/// Run blocking archive work off the main thread.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ArcError> + Send + 'static,
) -> Result<T, ArcError> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| ArcError::new("INTERNAL", e.to_string()))?
}

#[tauri::command]
async fn list_archive(path: String, password: Option<String>) -> Result<Listing, ArcError> {
    blocking(move || archive::list(&PathBuf::from(path), password.as_deref())).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExtractArgs {
    path: String,
    dest: String,
    selection: Option<Vec<String>>,
    strip_prefix: Option<String>,
    password: Option<String>,
    #[serde(default)]
    overwrite: Overwrite,
    #[serde(default)]
    flatten: bool,
    total_hint: Option<u64>,
}

#[tauri::command]
async fn extract_archive(app: AppHandle, state: State<'_, AppState>, args: ExtractArgs) -> Result<u64, ArcError> {
    let p = progress(&app, &state, args.total_hint);
    blocking(move || {
        let mut opts = ExtractOptions::new(PathBuf::from(&args.dest), &p);
        opts.selection = Selection::new(args.selection);
        opts.password = args.password;
        opts.strip_prefix = args.strip_prefix;
        opts.overwrite = args.overwrite;
        opts.flatten = args.flatten;
        let n = archive::extract(&PathBuf::from(args.path), &opts)?;
        p.finish();
        Ok(n)
    })
    .await
}

#[tauri::command]
async fn test_archive(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    password: Option<String>,
    total_hint: Option<u64>,
) -> Result<u64, ArcError> {
    let p = progress(&app, &state, total_hint);
    blocking(move || {
        let n = archive::test(&PathBuf::from(path), password, &p)?;
        p.finish();
        Ok(n)
    })
    .await
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct CreateArgs {
    sources: Vec<String>,
    dest: String,
    format: OutFormat,
    level: u8,
    password: Option<String>,
    #[serde(default = "yes")]
    solid: bool,
    #[serde(default = "yes")]
    encrypt_names: bool,
    comment: Option<String>,
    split_size: Option<u64>,
    #[serde(default)]
    delete_after: bool,
}

fn yes() -> bool {
    true
}

impl CreateArgs {
    fn options<'a>(&self, p: &'a Progress) -> CreateOptions<'a> {
        let mut c = CreateOptions::new(
            self.sources.iter().map(PathBuf::from).collect(),
            PathBuf::from(&self.dest),
            self.format,
            p,
        );
        c.level = self.level;
        c.password = self.password.clone().filter(|s| !s.is_empty());
        c.solid = self.solid;
        c.encrypt_names = self.encrypt_names;
        c.comment = self.comment.clone();
        c.split_size = self.split_size;
        c
    }

    /// Where the result actually lands (split → .001 / .part1.rar).
    fn output_path(&self) -> String {
        let dest = PathBuf::from(&self.dest);
        let split = self.split_size.filter(|s| *s > 0).is_some();
        if !split {
            return dest.to_string_lossy().into_owned();
        }
        if self.format == OutFormat::Rar {
            let stem = dest.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let ext = dest.extension().map(|s| s.to_string_lossy().into_owned()).unwrap_or("rar".into());
            let dir = dest.parent().map(|p| p.to_path_buf()).unwrap_or_default();
            // Volumes are named name.part1.rar, or part01 when there are 10+.
            for w in 1..=4 {
                let p = dir.join(format!("{stem}.part{:0w$}.{ext}", 1, w = w));
                if p.exists() {
                    return p.to_string_lossy().into_owned();
                }
            }
            return dest.to_string_lossy().into_owned();
        }
        format!("{}.001", dest.to_string_lossy())
    }
}

#[tauri::command]
async fn create_archive(app: AppHandle, state: State<'_, AppState>, args: CreateArgs) -> Result<String, ArcError> {
    let p = progress(&app, &state, None);
    blocking(move || {
        archive::create::create(&args.options(&p))?;
        if args.delete_after {
            let srcs: Vec<PathBuf> = args.sources.iter().map(PathBuf::from).collect();
            platform::recycle(&srcs).map_err(|e| ArcError::new("IO", e))?;
        }
        Ok(args.output_path())
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModifyArgs {
    path: String,
    password: Option<String>,
    #[serde(default)]
    add: Vec<String>,
    #[serde(default)]
    add_prefix: String,
    #[serde(default)]
    delete: Vec<String>,
    #[serde(default)]
    renames: Vec<(String, String)>,
}

#[tauri::command]
async fn modify_archive(app: AppHandle, state: State<'_, AppState>, args: ModifyArgs) -> Result<(), ArcError> {
    let p = progress(&app, &state, None);
    blocking(move || {
        archive::modify::modify(&ModifyOptions {
            path: PathBuf::from(args.path),
            password: args.password.filter(|s| !s.is_empty()),
            add: args.add.into_iter().map(PathBuf::from).collect(),
            add_prefix: args.add_prefix,
            delete: args.delete,
            renames: args.renames,
            progress: &p,
        })
    })
    .await
}

#[tauri::command]
async fn convert_archive(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    password: Option<String>,
    target: CreateArgs,
) -> Result<String, ArcError> {
    let p = progress(&app, &state, None);
    blocking(move || {
        archive::modify::convert(&PathBuf::from(path), password, &target.options(&p))?;
        Ok(target.output_path())
    })
    .await
}

/// Read the first `limit` bytes of one entry for the preview pane, as raw
/// bytes (an ArrayBuffer in JS, no JSON encoding).
#[tauri::command]
async fn read_entry(
    state: State<'_, AppState>,
    path: String,
    entry: String,
    password: Option<String>,
    limit: usize,
) -> Result<tauri::ipc::Response, ArcError> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut cur = state.preview_cancel.lock().unwrap();
        cur.store(true, Ordering::Relaxed);
        *cur = cancel.clone();
    }
    let data = blocking(move || {
        let p = Progress::new(cancel, Box::new(|_, _, _| {}));
        archive::read_entry(&PathBuf::from(path), &entry, password, limit.min(256 << 20), &p)
    })
    .await?;
    Ok(tauri::ipc::Response::new(data))
}

#[tauri::command]
async fn verify_password(path: String, password: String) -> Result<bool, ArcError> {
    blocking(move || archive::verify_password(&PathBuf::from(path), &password, &Progress::silent())).await
}

#[tauri::command]
fn cancel_operation(state: State<'_, AppState>) {
    state.cancel.store(true, Ordering::Relaxed);
}

/// Extract one entry to a temp folder and open it with its default app.
#[tauri::command]
async fn open_entry(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    entry: String,
    password: Option<String>,
    total_hint: Option<u64>,
) -> Result<(), ArcError> {
    let p = progress(&app, &state, total_hint);
    let target = blocking(move || {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join("rar-light").join(format!("open-{stamp}"));
        let mut opts = ExtractOptions::new(dir.clone(), &p);
        opts.selection = Selection::new(Some(vec![entry.clone()]));
        opts.password = password;
        opts.strip_prefix = entry.rsplit_once('/').map(|(a, _)| a.to_string());
        archive::extract(&PathBuf::from(path), &opts)?;
        let name = entry.rsplit('/').next().unwrap_or(&entry).to_string();
        archive::util::safe_join(&dir, &name).ok_or_else(|| ArcError::new("IO", "Bad entry name"))
    })
    .await?;
    app.opener()
        .open_path(target.to_string_lossy(), None::<&str>)
        .map_err(|e| ArcError::new("OPEN", e.to_string()))
}

#[tauri::command]
fn reveal(app: AppHandle, path: String) -> Result<(), ArcError> {
    app.opener().reveal_item_in_dir(path).map_err(|e| ArcError::new("OPEN", e.to_string()))
}

#[derive(Serialize, Clone)]
struct LaunchArgs {
    /// "open" | "extract-here" | "extract-to-folder" | "extract-choose" |
    /// "compress" | "compress-7z" | "compress-zip"
    mode: String,
    paths: Vec<String>,
}

static LAUNCH: std::sync::OnceLock<LaunchArgs> = std::sync::OnceLock::new();

fn parse_args() -> LaunchArgs {
    let mut mode = "open".to_string();
    let mut paths = Vec::new();
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "--extract-here" | "--extract-to-folder" | "--extract-choose" | "--compress" | "--compress-7z"
            | "--compress-zip" => mode = a.trim_start_matches("--").to_string(),
            s if s.starts_with("--") => {}
            _ => paths.push(a),
        }
    }
    LaunchArgs { mode, paths }
}

/// Files passed on the command line (file association / Explorer menu),
/// already merged across the processes Explorer started for one selection.
#[tauri::command]
fn launch_args() -> LaunchArgs {
    let l = LAUNCH.get().cloned().unwrap_or_else(parse_args);
    l
}

/// First free name like "photos (1).7z" if `path` exists.
#[tauri::command]
fn unique_path(path: String) -> String {
    let p = PathBuf::from(&path);
    if !p.exists() {
        return path;
    }
    archive::util::unique_name(&p).to_string_lossy().into_owned()
}

/// (exists, is_dir)
#[tauri::command]
fn path_info(path: String) -> (bool, bool) {
    let p = PathBuf::from(path);
    (p.exists(), p.is_dir())
}

// ---------- archives on this PC (start screen library) ----------

fn library_file(app: &AppHandle) -> Result<PathBuf, ArcError> {
    app.path()
        .app_data_dir()
        .map(|d| d.join("library.json"))
        .map_err(|e| ArcError::new("IO", e.to_string()))
}

#[tauri::command]
fn list_drives() -> Vec<scan::Drive> {
    scan::drives()
}

/// The last scan's results (minus files deleted since), instantly.
#[tauri::command]
async fn library_load(app: AppHandle) -> Result<Option<scan::Library>, ArcError> {
    let file = library_file(&app)?;
    blocking(move || Ok(scan::load(&file))).await
}

#[derive(Clone, Serialize)]
struct LibraryBatch {
    items: Vec<scan::Found>,
    files: u64,
    dirs: u64,
}

/// Scan `roots` (all drives when empty). Batches go out as "library-batch"
/// events while it runs; the finished list is saved and returned.
#[tauri::command]
async fn library_scan(app: AppHandle, state: State<'_, AppState>, roots: Vec<String>) -> Result<Option<scan::Library>, ArcError> {
    if state.scanning.swap(true, Ordering::SeqCst) {
        return Err(ArcError::new("BUSY", "A scan is already running."));
    }
    state.scan_cancel.store(false, Ordering::SeqCst);
    let cancel = state.scan_cancel.clone();
    let scanning = state.scanning.clone();
    let file = library_file(&app)?;
    let res = blocking(move || {
        let roots = if roots.is_empty() { scan::drives().into_iter().map(|d| d.root).collect() } else { roots };
        let lib = scan::scan(&roots, &cancel, |items, files, dirs| {
            let _ = app.emit("library-batch", LibraryBatch { items, files, dirs });
        });
        if let Some(l) = &lib {
            scan::save(&file, l);
        }
        Ok(lib)
    })
    .await;
    scanning.store(false, Ordering::SeqCst);
    res
}

/// The fast scan: a copy of the app runs with admin rights (one UAC prompt),
/// reads each NTFS drive's file table, saves the list and exits.
#[tauri::command]
async fn library_scan_fast(app: AppHandle, state: State<'_, AppState>) -> Result<Option<scan::Library>, ArcError> {
    if state.scanning.load(Ordering::SeqCst) {
        state.scan_cancel.store(true, Ordering::SeqCst);
    }
    let file = library_file(&app)?;
    blocking(move || {
        let started = std::time::SystemTime::now();
        match platform::run_elevated("--library-scan") {
            Ok(true) => {}
            Ok(false) => return Err(ArcError::cancelled()),
            Err(e) => return Err(ArcError::new("IO", e)),
        }
        let fresh = std::fs::metadata(&file).and_then(|m| m.modified()).map(|t| t >= started).unwrap_or(false);
        if !fresh {
            return Err(ArcError::new("IO", "The admin scan finished but saved no results."));
        }
        Ok(scan::load(&file))
    })
    .await
}

/// `rar-light.exe --library-scan`: headless, run elevated by library_scan_fast.
fn headless_library_scan() -> i32 {
    let Some(appdata) = std::env::var_os("APPDATA") else { return 2 };
    let file = PathBuf::from(appdata).join("app.rarlight.desktop").join("library.json");
    let roots: Vec<String> = scan::drives().into_iter().map(|d| d.root).collect();
    let cancel = AtomicBool::new(false);
    match scan::scan(&roots, &cancel, |_, _, _| {}) {
        Some(lib) => {
            scan::save(&file, &lib);
            0
        }
        None => 3,
    }
}

#[tauri::command]
fn is_elevated() -> bool {
    scan::elevated()
}

#[tauri::command]
fn library_cancel(state: State<'_, AppState>) {
    state.scan_cancel.store(true, Ordering::SeqCst);
}

fn vault_file(app: &AppHandle) -> Result<PathBuf, ArcError> {
    app.path()
        .app_data_dir()
        .map(|d| d.join("passwords.bin"))
        .map_err(|e| ArcError::new("IO", e.to_string()))
}

#[tauri::command]
fn get_passwords(app: AppHandle) -> Result<Vec<platform::SavedPassword>, ArcError> {
    Ok(platform::load_passwords(&vault_file(&app)?))
}

#[tauri::command]
fn set_passwords(app: AppHandle, list: Vec<platform::SavedPassword>) -> Result<(), ArcError> {
    platform::save_passwords(&vault_file(&app)?, &list).map_err(|e| ArcError::new("IO", e))
}

#[tauri::command]
fn shell_integration_status() -> bool {
    platform::shell_integration_enabled()
}

#[tauri::command]
fn set_shell_integration(enable: bool) -> Result<(), ArcError> {
    platform::set_shell_integration(enable).map_err(|e| ArcError::new("IO", e))
}

#[derive(Serialize)]
struct ModernMenu {
    available: bool,
    enabled: bool,
}

#[tauri::command]
fn modern_menu_status() -> ModernMenu {
    ModernMenu { available: modern_menu::available(), enabled: modern_menu::enabled() }
}

/// false = the admin prompt was declined. Runs off the UI thread: it waits
/// for the prompt and for Windows to register the package.
#[tauri::command]
async fn set_modern_menu(enable: bool) -> Result<bool, ArcError> {
    tauri::async_runtime::spawn_blocking(move || if enable { modern_menu::enable() } else { modern_menu::disable() })
        .await
        .map_err(|e| ArcError::new("IO", e.to_string()))?
        .map_err(|e| ArcError::new("IO", e))
}

/// Remove leftovers from earlier runs (older than a day, so a second
/// running instance's work folders are left alone).
fn cleanup_temp() {
    updater::cleanup_portable_update();
    // A menu DLL that was in use during an update was renamed by the installer.
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
        let _ = std::fs::remove_file(dir.join("rar_light_shell.dll.old"));
    }
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir().join("rar-light")) else { return };
    let day = std::time::Duration::from_secs(86_400);
    for e in entries.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|a| a > day);
        if old == Some(true) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    if let Some(code) = modern_menu::headless() {
        std::process::exit(code);
    }
    if std::env::args().any(|a| a == "--library-scan") {
        std::process::exit(headless_library_scan());
    }
    // Explorer launches one process per selected file: merge them into one
    // window before anything else starts. Non-leaders hand off and exit.
    let args = parse_args();
    let launch = if args.mode == "open" {
        args
    } else {
        match platform::batch_launch(&args.mode, args.paths.clone()) {
            Some(paths) => LaunchArgs { mode: args.mode, paths },
            None => return,
        }
    };
    let _ = LAUNCH.set(launch);
    platform::refresh_shell_integration();
    cleanup_temp();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(AppState::default())
        .manage(updater::Pending::default())
        .invoke_handler(tauri::generate_handler![
            list_archive,
            extract_archive,
            test_archive,
            create_archive,
            modify_archive,
            convert_archive,
            read_entry,
            verify_password,
            cancel_operation,
            open_entry,
            reveal,
            launch_args,
            list_drives,
            library_load,
            library_scan,
            library_cancel,
            library_scan_fast,
            is_elevated,
            unique_path,
            path_info,
            get_passwords,
            set_passwords,
            shell_integration_status,
            set_shell_integration,
            modern_menu_status,
            set_modern_menu,
            updater::app_version,
            updater::update_check,
            updater::update_install,
            updater::open_releases
        ])
        .run(tauri::generate_context!())
        .expect("error while running RAR Light");
}
