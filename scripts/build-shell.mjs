// Builds the Windows 11 Explorer extension that ships next to rar-light.exe:
//   src-tauri/shell/rar_light_shell.dll   the IExplorerCommand COM server
//   src-tauri/shell/RarLight.msix         the unsigned package that registers it
//                                         (each PC signs its own copy, see
//                                         src-tauri/src/modern_menu.rs)
// Runs before every `tauri build` (build.beforeBuildCommand). Needs the Windows
// SDK's makeappx.exe, which comes with the Visual Studio C++ build tools.

import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const root = path.resolve(import.meta.dirname, "..");
const ext = path.join(root, "src-tauri", "shell-ext");
const out = path.join(root, "src-tauri", "shell");
const fail = (msg) => {
  console.error(`\n  build-shell: ${msg}\n`);
  process.exit(1);
};

if (process.platform !== "win32") {
  // Nothing to build elsewhere; keep the bundle's resource paths valid.
  fs.mkdirSync(out, { recursive: true });
  for (const f of ["rar_light_shell.dll", "RarLight.msix"]) {
    const p = path.join(out, f);
    if (!fs.existsSync(p)) fs.writeFileSync(p, "");
  }
  process.exit(0);
}

// 1. The DLL (own target folder, so it never fights the app build for locks).
const cargo = spawnSync("cargo", ["build", "--release", "--manifest-path", path.join(ext, "Cargo.toml")], {
  stdio: "inherit",
  env: { ...process.env, CARGO_TARGET_DIR: path.join(ext, "target") },
});
if (cargo.status !== 0) fail("cargo build of the shell extension failed");
fs.mkdirSync(out, { recursive: true });
fs.copyFileSync(path.join(ext, "target", "release", "rar_light_shell.dll"), path.join(out, "rar_light_shell.dll"));

// 2. The package. Its version stays fixed: the menu code lives in the install
// folder, so app updates never need the package registered (and signed) again.
// Bump it only when AppxManifest.xml changes.
const version = "1.0.0.0";
const stage = path.join(ext, "target", "package");
fs.rmSync(stage, { recursive: true, force: true });
fs.mkdirSync(stage, { recursive: true });
const manifest = fs.readFileSync(path.join(ext, "package", "AppxManifest.xml"), "utf8").replace("{VERSION}", version);
fs.writeFileSync(path.join(stage, "AppxManifest.xml"), manifest);
const icons = path.join(root, "src-tauri", "icons");
for (const name of ["StoreLogo.png", "Square150x150Logo.png", "Square44x44Logo.png"]) {
  fs.copyFileSync(path.join(icons, name), path.join(stage, name));
}

function findMakeAppx() {
  const kits = "C:\\Program Files (x86)\\Windows Kits\\10\\bin";
  if (!fs.existsSync(kits)) return null;
  const versions = fs
    .readdirSync(kits)
    .filter((d) => /^\d+\.\d+\.\d+\.\d+$/.test(d))
    .sort((a, b) => b.localeCompare(a, undefined, { numeric: true }));
  for (const v of versions) {
    const p = path.join(kits, v, "x64", "makeappx.exe");
    if (fs.existsSync(p)) return p;
  }
  return null;
}
const makeappx = findMakeAppx();
if (!makeappx) fail("makeappx.exe not found (install the Windows 10/11 SDK)");
const msix = path.join(out, "RarLight.msix");
const pack = spawnSync(makeappx, ["pack", "/o", "/nv", "/d", stage, "/p", msix], { encoding: "utf8" });
if (pack.status !== 0) fail(`makeappx failed:\n${pack.stdout}\n${pack.stderr}`);
console.log(`  shell extension ${version} ready in ${out}`);
