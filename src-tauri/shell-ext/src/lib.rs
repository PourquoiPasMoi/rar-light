//! RAR Light in the Windows 11 File Explorer context menu.
//!
//! Windows 11 only shows packaged extensions in its new menu (under "App
//! extensions"). This DLL is that extension: an IExplorerCommand with a
//! "RAR Light" submenu. It is registered through a small package with
//! external content (see `package/AppxManifest.xml`); the classic registry
//! verbs still cover Windows 10 and the classic menu.
//!
//! Every command just starts `rar-light.exe` (next to this DLL) with a mode
//! switch and all selected paths, so one window handles the whole selection.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::core::{implement, Interface, Ref, BOOL, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOTIMPL, E_POINTER, HMODULE, S_FALSE, S_OK};
use windows::Win32::System::Com::{IBindCtx, IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::UI::Shell::{
    IEnumExplorerCommand, IEnumExplorerCommand_Impl, IExplorerCommand, IExplorerCommand_Impl, IShellItemArray, SHStrDupW,
    ECF_DEFAULT, ECF_HASSUBCOMMANDS, ECS_ENABLED, ECS_HIDDEN, SIGDN_FILESYSPATH,
};

/// Class id registered in the package manifest. Never change it.
pub const CLSID_RAR_LIGHT: GUID = GUID::from_u128(0x6f1a7e3c_2b9d_4c55_9a0e_5d3c8b7f41a2);

static LOCKS: AtomicUsize = AtomicUsize::new(0);

const ARCHIVE_EXTS: &[&str] = &[
    "rar", "zip", "7z", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst", "cab", "001", "jar", "cbz", "cbr",
];

#[derive(Clone, Copy, PartialEq)]
enum Shows {
    /// Only when every selected item is an archive.
    Archives,
    /// For any selection.
    Anything,
}

#[derive(Clone, Copy)]
struct Item {
    label: &'static str,
    args: &'static str,
    shows: Shows,
}

const ITEMS: &[Item] = &[
    Item { label: "Open with RAR Light", args: "", shows: Shows::Archives },
    Item { label: "Extract here", args: "--extract-here", shows: Shows::Archives },
    Item { label: "Extract to its own folder", args: "--extract-to-folder", shows: Shows::Archives },
    Item { label: "Extract to…", args: "--extract-choose", shows: Shows::Archives },
    Item { label: "Compress…", args: "--compress", shows: Shows::Anything },
    Item { label: "Compress to .7z", args: "--compress-7z", shows: Shows::Anything },
    Item { label: "Compress to .zip", args: "--compress-zip", shows: Shows::Anything },
];

// ---------- helpers ----------

fn module_dir() -> Option<PathBuf> {
    unsafe {
        let mut module = HMODULE::default();
        let addr = &LOCKS as *const _ as *const u16;
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(addr),
            &mut module,
        )
        .ok()?;
        let mut buf = vec![0u16; 1024];
        let n = GetModuleFileNameW(Some(module), &mut buf) as usize;
        if n == 0 {
            return None;
        }
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
        path.parent().map(|p| p.to_path_buf())
    }
}

fn exe_path() -> Option<PathBuf> {
    let p = module_dir()?.join("rar-light.exe");
    p.is_file().then_some(p)
}

fn dup(s: &str) -> windows::core::Result<PWSTR> {
    let wide: Vec<u16> = std::ffi::OsStr::new(s).encode_wide().chain(Some(0)).collect();
    unsafe { SHStrDupW(PCWSTR(wide.as_ptr())) }
}

fn selected_paths(items: Ref<IShellItemArray>) -> Vec<String> {
    let Some(array) = items.as_ref() else { return Vec::new() };
    let mut out = Vec::new();
    unsafe {
        let count = array.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(item) = array.GetItemAt(i) else { continue };
            let Ok(name) = item.GetDisplayName(SIGDN_FILESYSPATH) else { continue };
            if let Ok(s) = name.to_string() {
                out.push(s);
            }
            windows::Win32::System::Com::CoTaskMemFree(Some(name.0 as *const c_void));
        }
    }
    out
}

fn is_archive(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    ARCHIVE_EXTS.iter().any(|e| lower.ends_with(&format!(".{e}")))
}

fn all_archives(paths: &[String]) -> bool {
    !paths.is_empty() && paths.iter().all(|p| is_archive(p) && !std::path::Path::new(p).is_dir())
}

// ---------- the "RAR Light" submenu root ----------

#[implement(IExplorerCommand)]
struct Root;

impl IExplorerCommand_Impl for Root_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> windows::core::Result<PWSTR> {
        dup("RAR Light")
    }
    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> windows::core::Result<PWSTR> {
        match exe_path() {
            Some(p) => dup(&format!("{},0", p.display())),
            None => Err(E_NOTIMPL.into()),
        }
    }
    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> windows::core::Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalName(&self) -> windows::core::Result<GUID> {
        Ok(CLSID_RAR_LIGHT)
    }
    fn GetState(&self, items: Ref<IShellItemArray>, _slow: BOOL) -> windows::core::Result<u32> {
        let has = items.as_ref().map(|a| unsafe { a.GetCount().unwrap_or(0) } > 0).unwrap_or(false);
        Ok(if has && exe_path().is_some() { ECS_ENABLED.0 as u32 } else { ECS_HIDDEN.0 as u32 })
    }
    fn Invoke(&self, _items: Ref<IShellItemArray>, _bc: Ref<IBindCtx>) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetFlags(&self) -> windows::core::Result<u32> {
        Ok(ECF_HASSUBCOMMANDS.0 as u32)
    }
    fn EnumSubCommands(&self) -> windows::core::Result<IEnumExplorerCommand> {
        let list: Vec<IExplorerCommand> = ITEMS.iter().map(|i| Sub { item: *i }.into()).collect();
        Ok(Enum { list, pos: AtomicUsize::new(0) }.into())
    }
}

// ---------- one submenu entry ----------

#[implement(IExplorerCommand)]
struct Sub {
    item: Item,
}

impl IExplorerCommand_Impl for Sub_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> windows::core::Result<PWSTR> {
        dup(self.item.label)
    }
    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> windows::core::Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> windows::core::Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalName(&self) -> windows::core::Result<GUID> {
        Ok(GUID::zeroed())
    }
    fn GetState(&self, items: Ref<IShellItemArray>, _slow: BOOL) -> windows::core::Result<u32> {
        let paths = selected_paths(items);
        let show = match self.item.shows {
            Shows::Archives => all_archives(&paths),
            Shows::Anything => !paths.is_empty(),
        };
        Ok(if show { ECS_ENABLED.0 as u32 } else { ECS_HIDDEN.0 as u32 })
    }
    fn Invoke(&self, items: Ref<IShellItemArray>, _bc: Ref<IBindCtx>) -> windows::core::Result<()> {
        let paths = selected_paths(items);
        let Some(exe) = exe_path() else { return Err(E_POINTER.into()) };
        let mut cmd = std::process::Command::new(exe);
        if !self.item.args.is_empty() {
            cmd.arg(self.item.args);
        }
        cmd.args(&paths);
        // DETACHED_PROCESS: the app outlives this menu call.
        cmd.creation_flags(0x0000_0008);
        cmd.spawn().map(|_| ()).map_err(|_| windows::core::Error::from(E_POINTER))
    }
    fn GetFlags(&self) -> windows::core::Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }
    fn EnumSubCommands(&self) -> windows::core::Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

// ---------- enumerator over the submenu entries ----------

#[implement(IEnumExplorerCommand)]
struct Enum {
    list: Vec<IExplorerCommand>,
    pos: AtomicUsize,
}

impl IEnumExplorerCommand_Impl for Enum_Impl {
    fn Next(&self, celt: u32, out: *mut Option<IExplorerCommand>, fetched: *mut u32) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        let mut n = 0u32;
        while n < celt {
            let i = self.pos.fetch_add(1, Ordering::SeqCst);
            let Some(cmd) = self.list.get(i) else {
                self.pos.fetch_sub(1, Ordering::SeqCst);
                break;
            };
            unsafe { out.add(n as usize).write(Some(cmd.clone())) };
            n += 1;
        }
        if !fetched.is_null() {
            unsafe { *fetched = n };
        }
        if n == celt { S_OK } else { S_FALSE }
    }
    fn Skip(&self, celt: u32) -> windows::core::Result<()> {
        self.pos.fetch_add(celt as usize, Ordering::SeqCst);
        Ok(())
    }
    fn Reset(&self) -> windows::core::Result<()> {
        self.pos.store(0, Ordering::SeqCst);
        Ok(())
    }
    fn Clone(&self) -> windows::core::Result<IEnumExplorerCommand> {
        Ok(Enum { list: self.list.clone(), pos: AtomicUsize::new(self.pos.load(Ordering::SeqCst)) }.into())
    }
}

// ---------- COM plumbing ----------

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<windows::core::IUnknown>, riid: *const GUID, ppv: *mut *mut c_void) -> windows::core::Result<()> {
        if ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppv = std::ptr::null_mut() };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let cmd: IExplorerCommand = Root.into();
        unsafe { cmd.query(riid, ppv).ok() }
    }
    fn LockServer(&self, lock: BOOL) -> windows::core::Result<()> {
        if lock.as_bool() {
            LOCKS.fetch_add(1, Ordering::SeqCst);
        } else {
            LOCKS.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if ppv.is_null() || clsid.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    if *clsid != CLSID_RAR_LIGHT {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let factory: IClassFactory = Factory.into();
    factory.query(riid, ppv)
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if LOCKS.load(Ordering::SeqCst) == 0 { S_OK } else { S_FALSE }
}
