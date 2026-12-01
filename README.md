# RAR Light

A small archive manager for Windows. Open, preview, extract and create RAR, ZIP, 7Z and TAR archives without WinRAR or any other program installed. The installer is about 2 MB.

## Download

Get the latest `RARLight_<version>_x64-setup.exe` from the [Releases page](https://github.com/PourquoiPasMoi/rar-light/releases/latest) and run it. `RARLight.exe` on the same page is a portable copy that needs no install.

The app checks GitHub for a new version when it starts and every few hours after. When one is out, a message offers to install it, or use **Settings → Updates**. Updates are signed, so the app only installs versions published here.

Requires Windows 10 or 11 (WebView2 is downloaded by the installer if it is missing).

## Features

**Formats**

| | Open / extract / preview | Create | Edit (add, delete, rename) |
|---|---|---|---|
| RAR (v1.5–v7, solid, volumes, encrypted, SFX) | ✓ via the official UnRAR library (built in) | ✓ RAR5, **stored (no compression)**, AES-256, encrypted names, comments, volumes | ✓ RAR5: blocks copied byte-for-byte, compression kept. Solid/RAR4: rewritten stored |
| ZIP / JAR / APK / CBZ (Deflate, BZip2, LZMA, XZ, Zstd, PPMd, AES, ZipCrypto) | ✓ | ✓ AES-256 | ✓ (entries copied without recompressing) |
| 7Z (LZMA/LZMA2/PPMd/BZip2/Zstd/Brotli/LZ4, BCJ, AES-256) | ✓ | ✓ multithreaded LZMA2, solid, encrypted names | ✓ (rebuilt) |
| TAR, TAR.GZ / .BZ2 / .XZ / .ZST | ✓ | ✓ | ✓ (rebuilt) |
| Split sets `name.7z.001`, `.002`, … | ✓ | ✓ (7z, zip, tar.*) | |
| GZ, BZ2, XZ, ZST (single file), CAB | ✓ | | |

**Preview pane** (Space): text and code (UTF-8/UTF-16/ANSI detection, pretty JSON, wrap toggle), images (PNG, JPEG, GIF, WebP, BMP, ICO, SVG, AVIF), audio, video, PDF, and a hex view for anything else. Works inside encrypted archives.

**Passwords**: encrypted archives prompt for a password, with an optional "remember". Saved passwords are encrypted with your Windows account (DPAPI) and tried automatically. Creating archives supports AES-256 passwords and encrypted file names (7z and RAR). *Convert or change password* re-packs an archive to add, change or remove a password, or to switch format.

**WinRAR-style tools**
- Extract here / Extract to…, with overwrite mode (replace, skip, keep both) and extract without folders
- Batch: drop several archives to extract each into its own folder
- Test archive, archive info (ratio, solid, encryption, recovery record, comment)
- Find files in the archive, sortable columns, keyboard navigation, right-click menu
- Add files or folders (button or drag-and-drop), delete, rename
- Compress options: level, solid, split into volumes, archive comment, delete files after compressing (to the Recycle Bin), one archive per item
- Optional Explorer right-click menu (Settings): Open, Extract here, Extract to folder, Compress…
- On Windows 11 it can also go in the first right-click menu, not only under "Show more options". Windows only lists signed packages there, so each PC signs its own copy of the menu package with a key it makes and deletes on the spot; only that PC's public certificate is added to its Trusted People store (one admin prompt). Turning it off, or uninstalling, removes the package and the certificate.

**About RAR output.** RAR writing is our own implementation of the public RAR 5.0 container format (rarlab.com/technote.htm). The RAR *compression* algorithm is proprietary, undocumented, and its license forbids recreating it, so RAR files made here use the "store" method: valid, encrypted if you like, readable by WinRAR and other RAR tools, but not smaller. Use 7Z for compression. Not available for RAR: recovery records, self-extracting .exe, repair.

`src-tauri/vendor/unrar` is the `unrar` crate 0.5.8 with one fix: an out-of-bounds read when switching volumes that crashed on multi-part RAR sets.

## Development

Requirements: Rust (MSVC toolchain), Visual Studio Build Tools (C++ is needed to compile UnRAR) with the Windows SDK (for makeappx), Node.js.

```
npm install
npm run dev        # run with hot reload
npm run build      # release exe + NSIS installer in src-tauri/target/release/bundle
node scripts/release.mjs notes/v1.2.3.md   # build, sign and publish a GitHub release
cd src-tauri && cargo test --lib   # 27 tests; if WinRAR happens to be installed, it is used only as an extra judge that our RAR files are valid
```

## Layout

```
ui/                    vanilla HTML/CSS/JS frontend (no framework, no bundler)
src-tauri/src/lib.rs   Tauri commands
src-tauri/src/platform.rs   Recycle Bin, DPAPI password vault, Explorer menu
src-tauri/src/modern_menu.rs   Windows 11 menu: signs and registers the menu package on this PC
src-tauri/shell-ext/   the Windows 11 menu itself (IExplorerCommand DLL + package manifest), built by scripts/build-shell.mjs
src-tauri/src/archive/
  mod.rs               format detection, list/extract/preview/verify dispatch
  rarf.rs zipf.rs sevenz.rs tarf.rs single.rs cabf.rs   one reader per format
  create.rs            archive creation, volume splitting
  modify.rs            add/delete/rename, convert
  rar5.rs              RAR 5.0 container writer/parser: store, AES-256, comments, volumes, raw-copy edit
  util.rs              progress/cancel, output modes, split-volume reader, safe paths
```

Extraction blocks path traversal (`..`, absolute paths, drive letters, alternate data streams) and skips symlinks in TAR archives.

## License

MIT, see [LICENSE](LICENSE). RAR extraction uses RARLAB's UnRAR source code, which has its own license (bundled with the `unrar_sys` crate): it may be used to extract RAR archives, not to recreate the RAR compression algorithm.
