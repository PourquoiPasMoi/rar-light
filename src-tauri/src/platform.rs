//! Windows integration: Recycle Bin, DPAPI-protected password storage and
//! the Explorer right-click menu.

use std::path::{Path, PathBuf};

/// Send files/folders to the Recycle Bin (undoable), not a hard delete.
#[cfg(windows)]
pub fn recycle(paths: &[PathBuf]) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::*;
    if paths.is_empty() {
        return Ok(());
    }
    // Double-NUL-terminated list.
    let mut from: Vec<u16> = Vec::new();
    for p in paths {
        from.extend(p.as_os_str().encode_wide());
        from.push(0);
    }
    from.push(0);
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI) as u16;
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 || op.fAnyOperationsAborted != 0 {
        return Err(format!("Could not move the source files to the Recycle Bin (code {r})."));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn recycle(paths: &[PathBuf]) -> Result<(), String> {
    for p in paths {
        if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) }.map_err(|e| e.to_string())?;
    }
    Ok(())
}

// ---------- password vault (DPAPI: only this Windows user can decrypt) ----------

#[cfg(windows)]
fn dpapi(data: &[u8], protect: bool) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::*;
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    const UI_FORBIDDEN: u32 = 0x1;
    let ok = unsafe {
        if protect {
            CryptProtectData(&input, std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), UI_FORBIDDEN, &mut out)
        }
    };
    if ok == 0 {
        return None;
    }
    let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
    unsafe { LocalFree(out.pbData as _) };
    Some(v)
}

#[cfg(not(windows))]
fn dpapi(data: &[u8], _protect: bool) -> Option<Vec<u8>> {
    Some(data.to_vec())
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct SavedPassword {
    pub label: String,
    pub password: String,
}

pub fn load_passwords(file: &Path) -> Vec<SavedPassword> {
    std::fs::read(file)
        .ok()
        .and_then(|b| dpapi(&b, false))
        .and_then(|plain| serde_json::from_slice(&plain).ok())
        .unwrap_or_default()
}

pub fn save_passwords(file: &Path, list: &[SavedPassword]) -> Result<(), String> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    if list.is_empty() {
        let _ = std::fs::remove_file(file);
        return Ok(());
    }
    let plain = serde_json::to_vec(list).map_err(|e| e.to_string())?;
    let enc = dpapi(&plain, true).ok_or("Windows could not encrypt the password list.")?;
    std::fs::write(file, enc).map_err(|e| e.to_string())
}

// ---------- Explorer context menu (per-user, HKCU, no admin needed) ----------
//
// Classic static verbs under HKCU\Software\Classes. They work on Windows 7,
// 8, 10 and 11 for the current user without admin rights. On Windows 11
// they appear under "Show more options" (or Shift+F10). The top-level
// Windows 11 menu only accepts packaged COM extensions (IExplorerCommand +
// a signed MSIX), which is a separate, heavier project.
//
// We write with the Registry API directly instead of reg.exe: the
// "Prevent access to registry editing tools" policy blocks reg.exe on
// managed PCs, but not an app writing its own HKCU keys.

pub const ARCHIVE_EXTS: &[&str] = &[
    "rar", "zip", "7z", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst", "cab", "001", "jar", "cbz", "cbr",
];

/// (key, label, args) for the "RAR Light" submenu on archives.
const ARCHIVE_ITEMS: &[(&str, &str, &str)] = &[
    ("1open", "Open with RAR Light", ""),
    ("2here", "Extract here", "--extract-here"),
    ("3folder", "Extract to its own folder", "--extract-to-folder"),
    ("4choose", "Extract to…", "--extract-choose"),
];

/// (key, label, args) for the "RAR Light" submenu on files and folders.
const PACK_ITEMS: &[(&str, &str, &str)] = &[
    ("1dialog", "Compress…", "--compress"),
    ("27z", "Compress to .7z", "--compress-7z"),
    ("3zip", "Compress to .zip", "--compress-zip"),
];

const ROOTS: &[&str] = &[
    r"Software\Classes\*\shell\RarLight.Archive",
    r"Software\Classes\*\shell\RarLight.Pack",
    r"Software\Classes\Directory\shell\RarLight.Pack",
    // keys from the first version of this feature
    r"Software\Classes\*\shell\RarLight.Open",
    r"Software\Classes\*\shell\RarLight.ExtractHere",
    r"Software\Classes\*\shell\RarLight.ExtractTo",
    r"Software\Classes\*\shell\RarLight.Compress",
    r"Software\Classes\Directory\shell\RarLight.Compress",
];

#[cfg(windows)]
mod reg {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    pub struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe { RegCloseKey(self.0) };
        }
    }

    pub fn create(path: &str) -> Result<Key, String> {
        let mut h: HKEY = std::ptr::null_mut();
        let r = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                w(path).as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                std::ptr::null(),
                &mut h,
                std::ptr::null_mut(),
            )
        };
        if r != ERROR_SUCCESS {
            return Err(format!("Could not create registry key {path} (error {r})."));
        }
        Ok(Key(h))
    }

    impl Key {
        /// `name` None = the key's default value.
        pub fn set(&self, name: Option<&str>, value: &str) -> Result<(), String> {
            let data = w(value);
            let name_w = name.map(w);
            let r = unsafe {
                RegSetValueExW(
                    self.0,
                    name_w.as_ref().map(|n| n.as_ptr()).unwrap_or(std::ptr::null()),
                    0,
                    REG_SZ,
                    data.as_ptr() as *const u8,
                    (data.len() * 2) as u32,
                )
            };
            if r != ERROR_SUCCESS {
                return Err(format!("Could not write registry value (error {r})."));
            }
            Ok(())
        }
    }

    pub fn delete_tree(path: &str) {
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, w(path).as_ptr()) };
        // RegDeleteTreeW empties the key; remove the key itself too.
        unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, w(path).as_ptr()) };
    }

    /// Read a string value; None if missing.
    pub fn get(path: &str, name: Option<&str>) -> Option<String> {
        let mut h: HKEY = std::ptr::null_mut();
        if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, w(path).as_ptr(), 0, KEY_READ, &mut h) } != ERROR_SUCCESS {
            return None;
        }
        let key = Key(h);
        let name_w = name.map(w);
        let mut buf = vec![0u16; 2048];
        let mut size = (buf.len() * 2) as u32;
        let mut kind = 0u32;
        let r = unsafe {
            RegQueryValueExW(
                key.0,
                name_w.as_ref().map(|n| n.as_ptr()).unwrap_or(std::ptr::null()),
                std::ptr::null(),
                &mut kind,
                buf.as_mut_ptr() as *mut u8,
                &mut size,
            )
        };
        if r != ERROR_SUCCESS || kind != REG_SZ {
            return None;
        }
        let len = (size as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]);
        Some(s.trim_end_matches('\0').to_string())
    }
}

#[cfg(windows)]
fn notify_shell() {
    use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, std::ptr::null(), std::ptr::null()) };
}

/// Write one cascading "RAR Light" menu with its items.
#[cfg(windows)]
fn write_cascade(root: &str, exe: &str, applies_to: Option<&str>, items: &[(&str, &str, &str)]) -> Result<(), String> {
    let icon = format!("\"{exe}\",0");
    let k = reg::create(root)?;
    k.set(Some("MUIVerb"), "RAR Light")?;
    k.set(Some("Icon"), &icon)?;
    k.set(Some("SubCommands"), "")?; // empty = items come from the "shell" subkey
    if let Some(a) = applies_to {
        k.set(Some("AppliesTo"), a)?;
    }
    for (key, label, args) in items {
        let item = reg::create(&format!(r"{root}\shell\{key}"))?;
        item.set(Some("MUIVerb"), label)?;
        let cmd = reg::create(&format!(r"{root}\shell\{key}\command"))?;
        let line = if args.is_empty() { format!("\"{exe}\" \"%1\"") } else { format!("\"{exe}\" {args} \"%1\"") };
        cmd.set(None, &line)?;
    }
    Ok(())
}

#[cfg(windows)]
pub fn set_shell_integration(enable: bool) -> Result<(), String> {
    for r in ROOTS {
        reg::delete_tree(r);
    }
    if enable {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe = exe.to_string_lossy().into_owned();
        let archives = ARCHIVE_EXTS.iter().map(|e| format!("System.FileExtension:=.{e}")).collect::<Vec<_>>().join(" OR ");
        let res = write_cascade(ROOTS[0], &exe, Some(&archives), ARCHIVE_ITEMS)
            .and_then(|_| write_cascade(ROOTS[1], &exe, Some(&format!("NOT ({archives})")), PACK_ITEMS))
            .and_then(|_| write_cascade(ROOTS[2], &exe, None, PACK_ITEMS));
        if let Err(e) = res {
            for r in ROOTS {
                reg::delete_tree(r);
            }
            notify_shell();
            return Err(e);
        }
    }
    notify_shell();
    Ok(())
}

#[cfg(windows)]
pub fn shell_integration_enabled() -> bool {
    reg::get(ROOTS[0], Some("MUIVerb")).is_some()
}

/// If the menu is on but points at an old exe path (app moved or updated
/// to a new folder), rewrite it for the current exe.
#[cfg(windows)]
pub fn refresh_shell_integration() {
    if !shell_integration_enabled() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let current = reg::get(&format!(r"{}\shell\1open\command", ROOTS[0]), None).unwrap_or_default();
    if !current.contains(&*exe.to_string_lossy()) {
        let _ = set_shell_integration(true);
    }
}

#[cfg(not(windows))]
pub fn set_shell_integration(_enable: bool) -> Result<(), String> {
    Err("The Explorer menu is only available on Windows.".into())
}

#[cfg(not(windows))]
pub fn shell_integration_enabled() -> bool {
    false
}

#[cfg(not(windows))]
pub fn refresh_shell_integration() {}

// ---------- batching Explorer launches ----------
//
// Explorer starts one process per selected file for static verbs. The first
// process becomes the leader, waits a moment for the others to hand over
// their paths, then handles all of them in one window. The others exit
// before any window is created.

pub fn batch_launch(mode: &str, paths: Vec<String>) -> Option<Vec<String>> {
    use std::time::{Duration, Instant, SystemTime};
    if paths.len() != 1 {
        return Some(paths);
    }
    let dir = std::env::temp_dir().join("rar-light").join(format!("batch-{mode}"));
    if std::fs::create_dir_all(&dir).is_err() {
        return Some(paths);
    }
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mine = dir.join(format!("{stamp:032}-{}.path", std::process::id()));
    if std::fs::write(&mine, &paths[0]).is_err() {
        return Some(paths);
    }
    let lock = dir.join("leader.lock");
    let try_lead = || std::fs::OpenOptions::new().write(true).create_new(true).open(&lock).is_ok();
    let mut leader = try_lead();
    if !leader {
        // A crashed leader leaves a stale lock; take over if it's old.
        let stale = std::fs::metadata(&lock)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map(|a| a > Duration::from_secs(10))
            .unwrap_or(false);
        if stale {
            let _ = std::fs::remove_file(&lock);
            leader = try_lead();
        }
    }
    if !leader {
        return None; // the leader will pick up our path
    }
    let count = || std::fs::read_dir(&dir).map(|r| r.filter(|e| e.as_ref().map(|e| e.path().extension().map(|x| x == "path").unwrap_or(false)).unwrap_or(false)).count()).unwrap_or(0);
    let start = Instant::now();
    let mut last = count();
    let mut quiet = 0;
    while start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(120));
        let n = count();
        if n == last {
            quiet += 1;
            if quiet >= 3 && start.elapsed() > Duration::from_millis(350) {
                break;
            }
        } else {
            quiet = 0;
            last = n;
        }
    }
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .map(|r| r.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().map(|x| x == "path").unwrap_or(false)).collect())
        .unwrap_or_default();
    files.sort();
    let mut all = Vec::new();
    for f in &files {
        if let Ok(p) = std::fs::read_to_string(f) {
            if !p.is_empty() && !all.contains(&p) {
                all.push(p);
            }
        }
        let _ = std::fs::remove_file(f);
    }
    let _ = std::fs::remove_file(&lock);
    if all.is_empty() {
        all = paths;
    }
    Some(all)
}

// ---------- run a copy of the app with admin rights ----------

/// Start this exe elevated (UAC prompt) with `args` and wait for it to end.
/// Ok(false) when the user declined the prompt.
#[cfg(windows)]
pub fn run_elevated(args: &str) -> Result<bool, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let w = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let file = w(exe.as_os_str());
    let verb = w(std::ffi::OsStr::new("runas"));
    let params = w(std::ffi::OsStr::new(args));
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.nShow = 0; // SW_HIDE
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let err = unsafe { GetLastError() };
        if err == 1223 {
            return Ok(false); // ERROR_CANCELLED: the user said no
        }
        return Err(format!("Could not start the scan with admin rights (error {err})."));
    }
    if info.hProcess.is_null() {
        return Ok(true);
    }
    let mut code = 0u32;
    unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
    }
    if code != 0 {
        return Err(format!("The scan ended with code {code}."));
    }
    Ok(true)
}

#[cfg(not(windows))]
pub fn run_elevated(_args: &str) -> Result<bool, String> {
    Err("Only available on Windows.".into())
}
