// One-command release:   node scripts/release.mjs notes/v<version>.md [--no-publish] [--draft]
//
// 1. Checks the version matches in package.json, Cargo.toml and tauri.conf.json,
//    the git tree is committed and pushed, and the release does not exist yet.
// 2. Builds in its own folder (target-build), so a running copy of the app
//    can't lock the build, and signs the installer with the updater key.
// 3. Copies the files to releases/v<version>/ and writes latest.json, the file
//    the built-in updater reads.
// 4. Publishes the GitHub release. latest.json goes up last, so installed
//    copies never see a half-finished release.

import { execSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const REPO = "PourquoiPasMoi/rar-light";
const root = path.resolve(import.meta.dirname, "..");
const args = process.argv.slice(2);
const notesFile = args.find((a) => !a.startsWith("--"));
const publish = !args.includes("--no-publish");
const keepDraft = args.includes("--draft");
const gh = (list, opts = {}) => spawnSync("gh", list, { encoding: "utf8", ...opts });

const fail = (msg) => {
  console.error(`\n  release: ${msg}\n`);
  process.exit(1);
};
const read = (p) => fs.readFileSync(path.join(root, p), "utf8").replace(/^﻿/, "");

if (!notesFile || !fs.existsSync(notesFile)) fail("pass a release notes file: node scripts/release.mjs notes/v1.2.3.md");

const version = JSON.parse(read("src-tauri/tauri.conf.json")).version;
const pkg = JSON.parse(read("package.json")).version;
const cargo = /^version\s*=\s*"([^"]+)"/m.exec(read("src-tauri/Cargo.toml"))?.[1];
if (pkg !== version || cargo !== version) {
  fail(`versions differ: tauri.conf ${version}, package.json ${pkg}, Cargo.toml ${cargo}`);
}

const tag = `v${version}`;
if (publish) {
  const dirty = execSync("git status --porcelain", { cwd: root, encoding: "utf8" }).trim();
  if (dirty) fail(`commit your changes first:\n${dirty}`);
  execSync("git fetch -q origin main", { cwd: root });
  const head = execSync("git rev-parse HEAD", { cwd: root, encoding: "utf8" }).trim();
  const remote = execSync("git rev-parse origin/main", { cwd: root, encoding: "utf8" }).trim();
  if (head !== remote) fail("push your commits first (the release is tagged on origin/main)");
  const existing = gh(["release", "view", tag, "--repo", REPO, "--json", "isDraft"]);
  const isDraft = existing.status === 0 && JSON.parse(existing.stdout || "{}").isDraft === true;
  if (existing.status === 0 && !isDraft) fail(`${tag} is already released. Bump the version first.`);
}

const keyPath = process.env.UPDATER_KEY ?? path.join(os.homedir(), ".tauri", "rar-light.key");
if (!fs.existsSync(keyPath)) fail(`updater key missing at ${keyPath} (without it, installed copies can't update)`);

console.log(`\n  Building RAR Light ${version}...\n`);
const target = path.join(root, "target-build");
const build = spawnSync("npx", ["tauri", "build"], {
  cwd: root,
  stdio: "inherit",
  shell: true,
  env: {
    ...process.env,
    CARGO_TARGET_DIR: target,
    TAURI_SIGNING_PRIVATE_KEY: fs.readFileSync(keyPath, "utf8"),
    TAURI_SIGNING_PRIVATE_KEY_PASSWORD: process.env.UPDATER_KEY_PASSWORD ?? "",
  },
});
if (build.status !== 0) fail("build failed");

// GitHub turns spaces in asset names into dots, so publish without spaces.
const setupName = `RARLight_${version}_x64-setup.exe`;
const exeName = "RARLight.exe";
const bundle = path.join(target, "release", "bundle", "nsis");
const setup = path.join(bundle, `RAR Light_${version}_x64-setup.exe`);
const sig = `${setup}.sig`;
const exe = path.join(target, "release", "rar-light.exe");
for (const f of [setup, sig, exe]) if (!fs.existsSync(f)) fail(`missing build output ${f}`);

const out = path.join(root, "releases", tag);
fs.mkdirSync(out, { recursive: true });
fs.copyFileSync(setup, path.join(out, setupName));
fs.copyFileSync(exe, path.join(out, exeName));

// The portable exe updates itself (it replaces its own file), so it gets its
// own signed entry in latest.json.
const portable = path.join(out, exeName);
const signPortable = spawnSync("npx", ["tauri", "signer", "sign", `"${portable}"`], {
  cwd: root,
  stdio: "inherit",
  shell: true,
  env: {
    ...process.env,
    TAURI_SIGNING_PRIVATE_KEY: fs.readFileSync(keyPath, "utf8"),
    TAURI_SIGNING_PRIVATE_KEY_PASSWORD: process.env.UPDATER_KEY_PASSWORD ?? "",
  },
});
if (signPortable.status !== 0 || !fs.existsSync(`${portable}.sig`)) fail("signing the portable exe failed");

const notes = fs.readFileSync(notesFile, "utf8").replace(/^﻿/, "");
const latest = {
  version,
  notes: notes.trim(),
  pub_date: new Date().toISOString(),
  platforms: {
    "windows-x86_64": {
      signature: fs.readFileSync(sig, "utf8").trim(),
      url: `https://github.com/${REPO}/releases/download/${tag}/${setupName}`,
    },
    "windows-x86_64-portable": {
      signature: fs.readFileSync(`${portable}.sig`, "utf8").trim(),
      url: `https://github.com/${REPO}/releases/download/${tag}/${exeName}`,
    },
  },
};
fs.writeFileSync(path.join(out, "latest.json"), JSON.stringify(latest, null, 2));
console.log(`\n  Files ready in ${out}`);
if (!publish) process.exit(0);

if (gh(["release", "view", tag, "--repo", REPO], { stdio: "ignore" }).status !== 0) {
  const create = gh(["release", "create", tag, "--repo", REPO, "--title", `RAR Light ${version}`, "--notes-file", notesFile, "--target", "main", "--draft"], {
    stdio: "inherit",
  });
  if (create.status !== 0) fail("gh release create failed");
}
const files = [path.join(out, setupName), path.join(out, exeName), path.join(out, "latest.json")];
for (const file of files) {
  let ok = false;
  for (let attempt = 1; attempt <= 4 && !ok; attempt++) {
    ok = gh(["release", "upload", tag, file, "--repo", REPO, "--clobber"], { stdio: "ignore", timeout: 30 * 60_000 }).status === 0;
    if (!ok) console.log(`  upload of ${path.basename(file)} failed (attempt ${attempt}), retrying...`);
  }
  if (!ok) fail(`could not upload ${path.basename(file)}; the draft ${tag} is still on GitHub, run the release again to carry on`);
  console.log(`  uploaded ${path.basename(file)}`);
}
const assets = gh(["release", "view", tag, "--repo", REPO, "--json", "assets", "-q", ".assets[].name"]).stdout?.split("\n") ?? [];
const missing = [setupName, exeName, "latest.json"].filter((n) => !assets.includes(n));
if (missing.length) fail(`the draft release is missing ${missing.join(", ")}; it was not published`);
if (keepDraft) {
  console.log(`\n  Draft ready, not published: gh release edit ${tag} --repo ${REPO} --draft=false --latest\n`);
  process.exit(0);
}
const live = gh(["release", "edit", tag, "--repo", REPO, "--draft=false", "--latest"], { stdio: "inherit" });
if (live.status !== 0) fail("could not publish the draft release");
console.log(`\n  Released: https://github.com/${REPO}/releases/tag/${tag}\n`);
