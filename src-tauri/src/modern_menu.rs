//! RAR Light in the Windows 11 context menu (the first menu, not "Show more
//! options").
//!
//! Windows 11 only puts packaged apps in that menu, and only signed packages
//! install. Instead of shipping one certificate that every PC would have to
//! trust, each PC makes its own: RAR Light creates a key and a self-signed
//! code-signing certificate, signs its own copy of RarLight.msix, and deletes
//! the key straight away. Only the public certificate stays, in the
//! machine's "Trusted People" store (one admin prompt), so nothing exists
//! that could sign another package this PC would trust.
//!
//! The package has no files of its own; it points at the install folder,
//! where rar_light_shell.dll (the menu) and rar-light.exe live.

/// Must match Publisher in shell-ext/package/AppxManifest.xml.
pub const SUBJECT: &str = "CN=RAR Light (this PC only)";
const SUBJECT_CN: &str = "RAR Light (this PC only)";
const PACKAGE: &str = "RarLight.ShellExtension";
const DLL: &str = "rar_light_shell.dll";
const MSIX: &str = "RarLight.msix";

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::Security::Cryptography::*;
    use windows_sys::Win32::System::SystemInformation::GetSystemTime;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    // ---------- where things are ----------

    fn install_dir() -> Option<PathBuf> {
        std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
    }

    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }
    #[link(name = "ntdll", kind = "raw-dylib")]
    extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
    }

    fn windows_build() -> u32 {
        let mut v: OsVersionInfo = unsafe { std::mem::zeroed() };
        v.size = std::mem::size_of::<OsVersionInfo>() as u32;
        if unsafe { RtlGetVersion(&mut v) } == 0 {
            v.build
        } else {
            0
        }
    }

    /// Windows 11, and the installed app (the portable exe has no menu files).
    pub fn available() -> bool {
        if windows_build() < 22000 {
            return false;
        }
        let Some(dir) = install_dir() else { return false };
        let ok = |f: &str| std::fs::metadata(dir.join(f)).map(|m| m.len() > 0).unwrap_or(false);
        ok(DLL) && ok(MSIX)
    }

    /// The package is registered for this Windows account.
    pub fn enabled() -> bool {
        use windows_sys::Win32::Foundation::ERROR_SUCCESS;
        use windows_sys::Win32::System::Registry::*;
        let path = w(r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages");
        let mut h: HKEY = null_mut();
        if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_READ, &mut h) } != ERROR_SUCCESS {
            return false;
        }
        let prefix = format!("{PACKAGE}_");
        let mut found = false;
        let mut i = 0;
        loop {
            let mut name = [0u16; 512];
            let mut len = name.len() as u32;
            let r = unsafe { RegEnumKeyExW(h, i, name.as_mut_ptr(), &mut len, null(), null_mut(), null_mut(), null_mut()) };
            if r != ERROR_SUCCESS {
                break;
            }
            if String::from_utf16_lossy(&name[..len as usize]).starts_with(&prefix) {
                found = true;
                break;
            }
            i += 1;
        }
        unsafe { RegCloseKey(h) };
        found
    }

    // ---------- signing with a key that only lives for a moment ----------

    #[repr(C)]
    struct SignerFileInfo {
        cb: u32,
        name: *const u16,
        file: *mut c_void,
    }
    #[repr(C)]
    struct SignerSubjectInfo {
        cb: u32,
        index: *mut u32,
        choice: u32,
        file: *const SignerFileInfo,
    }
    #[repr(C)]
    struct SignerCertStoreInfo {
        cb: u32,
        cert: *const CERT_CONTEXT,
        policy: u32,
        store: HCERTSTORE,
    }
    #[repr(C)]
    struct SignerCert {
        cb: u32,
        choice: u32,
        store_info: *const SignerCertStoreInfo,
        hwnd: *mut c_void,
    }
    #[repr(C)]
    struct SignerSignatureInfo {
        cb: u32,
        alg: u32,
        attr_choice: u32,
        attr: *const c_void,
        auth: *const c_void,
        unauth: *const c_void,
    }
    #[repr(C)]
    struct SignerSignEx2Params {
        flags: u32,
        subject: *const SignerSubjectInfo,
        cert: *const SignerCert,
        sig: *const SignerSignatureInfo,
        provider: *const c_void,
        ts_flags: u32,
        ts_oid: *const u8,
        ts_url: *const u16,
        attrs: *const c_void,
        sip_data: *const c_void,
        context: *mut *mut c_void,
        policy: *const c_void,
        reserved: *const c_void,
    }
    /// APPX_SIP_CLIENT_DATA: tells mssign32 to use the package signer.
    #[repr(C)]
    struct AppxSipClientData {
        params: *const SignerSignEx2Params,
        state: *mut c_void,
    }

    #[link(name = "mssign32", kind = "raw-dylib")]
    extern "system" {
        fn SignerSignEx2(
            flags: u32,
            subject: *const SignerSubjectInfo,
            cert: *const SignerCert,
            sig: *const SignerSignatureInfo,
            provider: *const c_void,
            ts_flags: u32,
            ts_oid: *const u8,
            ts_url: *const u16,
            attrs: *const c_void,
            sip_data: *const c_void,
            context: *mut *mut c_void,
            policy: *const c_void,
            reserved: *const c_void,
        ) -> i32;
        fn SignerFreeSignerContext(ctx: *mut c_void) -> i32;
    }

    const KSP: &str = "Microsoft Software Key Storage Provider";

    fn hr(code: i32, what: &str) -> Result<(), String> {
        if code == 0 {
            Ok(())
        } else {
            Err(format!("{what} failed (0x{:08X}).", code as u32))
        }
    }

    unsafe fn encode(kind: *const u8, info: *const c_void) -> Result<Vec<u8>, String> {
        let mut n = 0u32;
        if CryptEncodeObjectEx(X509_ASN_ENCODING, kind, info, 0, null(), null_mut(), &mut n) == 0 {
            return Err("Could not build the certificate.".into());
        }
        let mut v = vec![0u8; n as usize];
        if CryptEncodeObjectEx(X509_ASN_ENCODING, kind, info, 0, null(), v.as_mut_ptr() as _, &mut n) == 0 {
            return Err("Could not build the certificate.".into());
        }
        v.truncate(n as usize);
        Ok(v)
    }

    /// The key is deleted from Windows' key store when this is dropped,
    /// whatever happened in between.
    struct TempKey {
        prov: NCRYPT_PROV_HANDLE,
        key: NCRYPT_KEY_HANDLE,
    }
    impl Drop for TempKey {
        fn drop(&mut self) {
            unsafe {
                if self.key != 0 {
                    NCryptDeleteKey(self.key, 0); // also frees the handle
                }
                if self.prov != 0 {
                    NCryptFreeObject(self.prov);
                }
            }
        }
    }

    /// Sign `msix` in place. Returns the public certificate (DER).
    pub fn sign_package(msix: &Path) -> Result<Vec<u8>, String> {
        unsafe {
            // 1. A fresh RSA key under a random name. It has to be a named key
            //    because the package signer looks it up by name.
            let mut tk = TempKey { prov: 0, key: 0 };
            hr(NCryptOpenStorageProvider(&mut tk.prov, w(KSP).as_ptr(), 0), "Opening the key store")?;
            let mut rnd = [0u8; 16];
            getrandom::fill(&mut rnd).map_err(|e| e.to_string())?;
            let kname = w(&format!("RarLight-menu-{}", rnd.iter().map(|b| format!("{b:02x}")).collect::<String>()));
            hr(NCryptCreatePersistedKey(tk.prov, &mut tk.key, w("RSA").as_ptr(), kname.as_ptr(), 0, 0), "Creating a key")?;
            let bits: u32 = 2048;
            hr(NCryptSetProperty(tk.key, w("Length").as_ptr(), &bits as *const u32 as _, 4, 0), "Setting the key size")?;
            hr(NCryptFinalizeKey(tk.key, 0), "Creating a key")?;

            // 2. Self-signed code-signing certificate for that key.
            let subj = w(SUBJECT);
            let mut n = 0u32;
            if CertStrToNameW(X509_ASN_ENCODING, subj.as_ptr(), CERT_X500_NAME_STR, null(), null_mut(), &mut n, null_mut()) == 0 {
                return Err("Could not build the certificate name.".into());
            }
            let mut name = vec![0u8; n as usize];
            if CertStrToNameW(X509_ASN_ENCODING, subj.as_ptr(), CERT_X500_NAME_STR, null(), name.as_mut_ptr(), &mut n, null_mut()) == 0 {
                return Err("Could not build the certificate name.".into());
            }
            let name_blob = CRYPT_INTEGER_BLOB { cbData: n, pbData: name.as_mut_ptr() };

            let mut eku_oid = *b"1.3.6.1.5.5.7.3.3\0"; // code signing only
            let mut eku_list = [eku_oid.as_mut_ptr()];
            let eku = CTL_USAGE { cUsageIdentifier: 1, rgpszUsageIdentifier: eku_list.as_mut_ptr() };
            let mut eku_der = encode(szOID_ENHANCED_KEY_USAGE, &eku as *const _ as _)?;
            let bc = CERT_BASIC_CONSTRAINTS2_INFO { fCA: 0, fPathLenConstraint: 0, dwPathLenConstraint: 0 };
            let mut bc_der = encode(szOID_BASIC_CONSTRAINTS2, &bc as *const _ as _)?;
            let mut ku_bits = [0x80u8]; // digital signature
            let ku = CRYPT_BIT_BLOB { cbData: 1, pbData: ku_bits.as_mut_ptr(), cUnusedBits: 7 };
            let mut ku_der = encode(szOID_KEY_USAGE, &ku as *const _ as _)?;
            let mut pn = 0u32;
            if CryptExportPublicKeyInfo(tk.key, 0, X509_ASN_ENCODING, null_mut(), &mut pn) == 0 {
                return Err("Could not read the new key.".into());
            }
            let mut pki_buf = vec![0u64; (pn as usize).div_ceil(8)];
            let pki = pki_buf.as_mut_ptr() as *mut CERT_PUBLIC_KEY_INFO;
            if CryptExportPublicKeyInfo(tk.key, 0, X509_ASN_ENCODING, pki, &mut pn) == 0 {
                return Err("Could not read the new key.".into());
            }
            let mut ski = [0u8; 20];
            let mut sn = 20u32;
            if CryptHashCertificate2(w("SHA1").as_ptr(), 0, null(), (*pki).PublicKey.pbData, (*pki).PublicKey.cbData, ski.as_mut_ptr(), &mut sn) == 0 {
                return Err("Could not read the new key.".into());
            }
            let ski_blob = CRYPT_INTEGER_BLOB { cbData: 20, pbData: ski.as_mut_ptr() };
            let mut ski_der = encode(szOID_SUBJECT_KEY_IDENTIFIER, &ski_blob as *const _ as _)?;
            let blob = |v: &mut Vec<u8>| CRYPT_INTEGER_BLOB { cbData: v.len() as u32, pbData: v.as_mut_ptr() };
            let mut ext = [
                CERT_EXTENSION { pszObjId: szOID_ENHANCED_KEY_USAGE as _, fCritical: 0, Value: blob(&mut eku_der) },
                CERT_EXTENSION { pszObjId: szOID_BASIC_CONSTRAINTS2 as _, fCritical: 1, Value: blob(&mut bc_der) },
                CERT_EXTENSION { pszObjId: szOID_KEY_USAGE as _, fCritical: 1, Value: blob(&mut ku_der) },
                CERT_EXTENSION { pszObjId: szOID_SUBJECT_KEY_IDENTIFIER as _, fCritical: 0, Value: blob(&mut ski_der) },
            ];
            let exts = CERT_EXTENSIONS { cExtension: ext.len() as u32, rgExtension: ext.as_mut_ptr() };
            let alg = CRYPT_ALGORITHM_IDENTIFIER { pszObjId: szOID_RSA_SHA256RSA as _, Parameters: CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() } };
            let mut start: SYSTEMTIME = std::mem::zeroed();
            GetSystemTime(&mut start);
            start.wYear -= 1; // tolerate a clock that is a little off
            start.wDay = start.wDay.min(28);
            let mut end = start;
            end.wYear += 31; // the key is gone, so a long life costs nothing
            let provname = w(KSP);
            let kpi = CRYPT_KEY_PROV_INFO {
                pwszContainerName: kname.as_ptr() as _,
                pwszProvName: provname.as_ptr() as _,
                dwProvType: 0,
                dwFlags: 0,
                cProvParam: 0,
                rgProvParam: null_mut(),
                dwKeySpec: 0,
            };
            let created = CertCreateSelfSignCertificate(tk.key, &name_blob, 0, &kpi, &alg, &start, &end, &exts);
            if created.is_null() {
                return Err(format!("Could not create the certificate: {}", std::io::Error::last_os_error()));
            }
            // The package signer only finds the key when the certificate sits in a store.
            let store = CertOpenStore(CERT_STORE_PROV_MEMORY, 0, 0, 0, null());
            let mut ctx: *mut CERT_CONTEXT = null_mut();
            let added = !store.is_null() && CertAddCertificateContextToStore(store, created, CERT_STORE_ADD_ALWAYS, &mut ctx) != 0;
            CertFreeCertificateContext(created);
            if !added {
                if !store.is_null() {
                    CertCloseStore(store, 0);
                }
                return Err("Could not prepare the certificate.".into());
            }

            // 3. Sign the package.
            let file = w(&msix.to_string_lossy());
            let finfo = SignerFileInfo { cb: std::mem::size_of::<SignerFileInfo>() as u32, name: file.as_ptr(), file: null_mut() };
            let mut index = 0u32;
            let subject = SignerSubjectInfo { cb: std::mem::size_of::<SignerSubjectInfo>() as u32, index: &mut index, choice: 1, file: &finfo };
            let store_info = SignerCertStoreInfo { cb: std::mem::size_of::<SignerCertStoreInfo>() as u32, cert: ctx, policy: 8, store };
            let cert = SignerCert { cb: std::mem::size_of::<SignerCert>() as u32, choice: 2, store_info: &store_info, hwnd: null_mut() };
            let sig = SignerSignatureInfo { cb: std::mem::size_of::<SignerSignatureInfo>() as u32, alg: 0x800c, attr_choice: 0, attr: null(), auth: null(), unauth: null() };
            let mut context: *mut c_void = null_mut();
            let mut sip = AppxSipClientData { params: null(), state: null_mut() };
            let params = SignerSignEx2Params {
                flags: 0,
                subject: &subject,
                cert: &cert,
                sig: &sig,
                provider: null(),
                ts_flags: 0,
                ts_oid: null(),
                ts_url: null(),
                attrs: null(),
                sip_data: &sip as *const _ as _,
                context: &mut context,
                policy: null(),
                reserved: null(),
            };
            sip.params = &params;
            let res = SignerSignEx2(
                params.flags, params.subject, params.cert, params.sig, params.provider, params.ts_flags,
                params.ts_oid, params.ts_url, params.attrs, params.sip_data, params.context, params.policy, params.reserved,
            );
            if !sip.state.is_null() {
                // IUnknown::Release (vtable slot 2)
                let vtbl = *(sip.state as *const *const usize);
                let release: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vtbl.add(2));
                release(sip.state);
            }
            if !context.is_null() {
                SignerFreeSignerContext(context);
            }
            let der = std::slice::from_raw_parts((*ctx).pbCertEncoded, (*ctx).cbCertEncoded as usize).to_vec();
            CertFreeCertificateContext(ctx);
            CertCloseStore(store, 0);
            hr(res, "Signing the menu package")?;
            Ok(der)
            // `tk` drops here: the private key is deleted.
        }
    }

    // ---------- the machine's Trusted People store ----------

    unsafe fn open_trusted(write: bool) -> HCERTSTORE {
        let flags = CERT_SYSTEM_STORE_LOCAL_MACHINE | if write { 0 } else { CERT_STORE_READONLY_FLAG };
        CertOpenStore(CERT_STORE_PROV_SYSTEM_W, 0, 0, flags, w("TrustedPeople").as_ptr() as _)
    }

    /// Our certificates in the store (exact subject match).
    unsafe fn find_ours(store: HCERTSTORE, prev: *const CERT_CONTEXT) -> *mut CERT_CONTEXT {
        let cn = w(SUBJECT_CN);
        let mut cur = prev;
        loop {
            let c = CertFindCertificateInStore(store, X509_ASN_ENCODING, 0, CERT_FIND_SUBJECT_STR, cn.as_ptr() as _, cur);
            if c.is_null() {
                return c;
            }
            let mut buf = [0u16; 256];
            let len = CertNameToStrW(X509_ASN_ENCODING, &(*(*c).pCertInfo).Subject, CERT_X500_NAME_STR, buf.as_mut_ptr(), buf.len() as u32);
            if len > 0 && String::from_utf16_lossy(&buf[..len as usize - 1]) == SUBJECT {
                return c;
            }
            cur = c;
        }
    }

    pub fn cert_present() -> bool {
        unsafe {
            let store = open_trusted(false);
            if store.is_null() {
                return false;
            }
            let c = find_ours(store, null());
            let found = !c.is_null();
            if found {
                CertFreeCertificateContext(c);
            }
            CertCloseStore(store, 0);
            found
        }
    }

    unsafe fn remove_ours(store: HCERTSTORE) {
        loop {
            let c = find_ours(store, null());
            if c.is_null() {
                break;
            }
            CertDeleteCertificateFromStore(c); // frees c
        }
    }

    /// Elevated: replace our certificate in Trusted People with the one in `file`.
    pub fn trust(file: &Path) -> i32 {
        let Ok(der) = std::fs::read(file) else { return 2 };
        unsafe {
            let c = CertCreateCertificateContext(X509_ASN_ENCODING, der.as_ptr(), der.len() as u32);
            if c.is_null() {
                return 3;
            }
            // Only ever add a certificate that looks like ours: our name, not a CA.
            let mut buf = [0u16; 256];
            let len = CertNameToStrW(X509_ASN_ENCODING, &(*(*c).pCertInfo).Subject, CERT_X500_NAME_STR, buf.as_mut_ptr(), buf.len() as u32);
            let ok = len > 0 && String::from_utf16_lossy(&buf[..len as usize - 1]) == SUBJECT;
            if !ok {
                CertFreeCertificateContext(c);
                return 4;
            }
            let store = open_trusted(true);
            if store.is_null() {
                CertFreeCertificateContext(c);
                return 5;
            }
            remove_ours(store);
            let added = CertAddCertificateContextToStore(store, c, CERT_STORE_ADD_REPLACE_EXISTING, null_mut()) != 0;
            CertFreeCertificateContext(c);
            CertCloseStore(store, 0);
            if added {
                0
            } else {
                6
            }
        }
    }

    /// Elevated: remove our certificate(s) from Trusted People.
    pub fn untrust() -> i32 {
        unsafe {
            let store = open_trusted(true);
            if store.is_null() {
                return 5;
            }
            remove_ours(store);
            CertCloseStore(store, 0);
        }
        0
    }

    // ---------- registering the package ----------

    fn powershell(script: &str) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .output()
            .map_err(|e| format!("Could not start PowerShell: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("unknown error");
        Err(format!("Windows refused the menu package: {line}"))
    }

    fn quote(p: &Path) -> String {
        format!("'{}'", p.to_string_lossy().replace('\'', "''"))
    }

    fn work_dir() -> Result<PathBuf, String> {
        let base = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is not set")?;
        let dir = PathBuf::from(base).join("app.rarlight.desktop").join("shell");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(dir)
    }

    /// Ok(false) when the admin prompt was declined (nothing changed).
    pub fn enable() -> Result<bool, String> {
        if !available() {
            return Err("The Windows 11 menu needs Windows 11 and the installed version of RAR Light.".into());
        }
        let dir = install_dir().ok_or("Could not find the install folder.")?;
        let work = work_dir()?;
        let msix = work.join(MSIX);
        let cer = work.join("RarLight.cer");
        std::fs::copy(dir.join(MSIX), &msix).map_err(|e| e.to_string())?;
        let der = sign_package(&msix)?;
        std::fs::write(&cer, &der).map_err(|e| e.to_string())?;
        let arg = format!("--menu-trust \"{}\"", cer.display());
        if !crate::platform::run_elevated(&arg)? {
            let _ = std::fs::remove_file(&msix);
            return Ok(false);
        }
        let res = powershell(&format!(
            "$ErrorActionPreference='Stop'; Get-AppxPackage {PACKAGE} | Remove-AppxPackage; Add-AppxPackage -Path {} -ExternalLocation {}",
            quote(&msix),
            quote(&dir)
        ));
        let _ = std::fs::remove_file(&msix);
        let _ = std::fs::remove_file(&cer);
        res?;
        Ok(true)
    }

    /// Ok(false) when the admin prompt was declined (nothing changed).
    pub fn disable() -> Result<bool, String> {
        if cert_present() && !crate::platform::run_elevated("--menu-untrust")? {
            return Ok(false);
        }
        powershell(&format!("$ErrorActionPreference='Stop'; Get-AppxPackage {PACKAGE} | Remove-AppxPackage"))?;
        Ok(true)
    }
}

#[cfg(windows)]
pub use imp::{available, disable, enable, enabled};

/// Elevated helper modes and the uninstaller's cleanup. Returns an exit code
/// when the command line asked for one of them.
pub fn headless() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    let flag = args.get(1)?.as_str();
    #[cfg(windows)]
    {
        match flag {
            "--menu-trust" => Some(args.get(2).map(|p| imp::trust(std::path::Path::new(p))).unwrap_or(2)),
            "--menu-untrust" => Some(imp::untrust()),
            "--menu-uninstall" if !imp::enabled() && !imp::cert_present() => Some(0),
            "--menu-uninstall" => Some(match imp::disable() {
                Ok(true) => 0,
                Ok(false) => 1,
                Err(_) => 2,
            }),
            _ => None,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = flag;
        None
    }
}

#[cfg(not(windows))]
pub fn available() -> bool {
    false
}
#[cfg(not(windows))]
pub fn enabled() -> bool {
    false
}
#[cfg(not(windows))]
pub fn enable() -> Result<bool, String> {
    Err("Only available on Windows.".into())
}
#[cfg(not(windows))]
pub fn disable() -> Result<bool, String> {
    Err("Only available on Windows.".into())
}
