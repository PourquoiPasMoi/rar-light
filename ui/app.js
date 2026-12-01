"use strict";

const T = window.__TAURI__;
const invoke = T.core.invoke;
const $ = (id) => document.getElementById(id);

const ARCHIVE_EXT = /\.(rar|zip|7z|tar|tgz|tbz2?|txz|tzst|gz|bz2|xz|zst|zstd|cab|jar|apk|cbz|cbr|exe|r\d\d|\d{3})$/i;
const PW_ERR = new Set(["PASSWORD_REQUIRED", "BAD_PASSWORD"]);

// ---------- persisted preferences (per-user conveniences only) ----------

const prefs = {
  get(k, d) { try { const v = localStorage.getItem(k); return v == null ? d : JSON.parse(v); } catch { return d; } },
  set(k, v) { try { localStorage.setItem(k, JSON.stringify(v)); } catch { /* storage unavailable */ } },
};

const state = {
  path: null,        // open archive
  password: null,
  listing: null,
  root: null,        // tree
  cwd: "",           // folder inside archive
  query: "",         // search filter
  sel: new Set(),    // selected entry paths
  anchor: null,
  sort: { key: "name", desc: false },
  rows: [],          // nodes currently shown, in order
  busy: false,
  savedPasswords: [],
};

// ---------- formatting ----------

function fmtSize(n) {
  if (n == null) return "";
  if (n < 1024) return `${n} B`;
  const u = ["KB", "MB", "GB", "TB"];
  let i = -1;
  do { n /= 1024; i++; } while (n >= 1024 && i < u.length - 1);
  return `${n < 10 ? n.toFixed(1) : Math.round(n)} ${u[i]}`;
}
const dateFmt = new Intl.DateTimeFormat(undefined, { dateStyle: "short", timeStyle: "short" });
const fmtDate = (t) => (t ? dateFmt.format(new Date(t * 1000)) : "");
const baseName = (p) => p.replace(/[\\/]+$/, "").split(/[\\/]/).pop();
const dirName = (p) => p.replace(/[\\/]+$/, "").replace(/[\\/][^\\/]*$/, "");
const sep = (p) => (p.includes("\\") ? "\\" : "/");
const dirOf = (p) => (p.includes("/") ? p.slice(0, p.lastIndexOf("/")) : "");
const extOf = (name) => (/\.([^./]{1,10})$/.exec(name)?.[1] || "").toLowerCase();
const plural = (n, w) => `${n} ${w}${n === 1 ? "" : "s"}`;

function typeOf(node) {
  if (node.isDir) return "Folder";
  const e = extOf(node.name);
  return e ? `${e.toUpperCase()} file` : "File";
}

/** Strip archive extensions: "photos.tar.gz" -> "photos" */
function stem(name) {
  return name
    .replace(/\.part0*1\.rar$/i, "")
    .replace(/\.(7z|zip|tar\.gz|tar\.xz|tar\.bz2|tar\.zst|tar)\.\d{3}$/i, "")
    .replace(/\.(tar\.(gz|bz2|xz|zst)|tgz|tbz2?|txz|tzst|rar|zip|7z|tar|gz|bz2|xz|zst|cab|exe)$/i, "") || name;
}

// ---------- file kinds (preview + icons) ----------

const KIND = {
  image: { exts: "png jpg jpeg jfif gif webp bmp ico svg avif", limit: 64 << 20 },
  audio: { exts: "mp3 wav ogg oga flac m4a aac opus weba", limit: 200 << 20 },
  video: { exts: "mp4 m4v webm ogv mov", limit: 256 << 20 },
  pdf: { exts: "pdf", limit: 64 << 20 },
  text: {
    exts: "txt md markdown log ini cfg conf config toml yaml yml json jsonc xml html htm xhtml css scss less js mjs cjs ts tsx jsx vue svelte " +
      "c h cc cpp cxx hpp hh cs java kt kts go rs py pyw rb php pl pm lua r swift m mm scala sh bash zsh fish ps1 psm1 bat cmd vbs " +
      "sql csv tsv srt vtt nfo diz gitignore gitattributes editorconfig env properties gradle cmake makefile mk dockerfile tex bib rst adoc " +
      "lst reg inf manifest plist sln csproj vcxproj props targets lock patch diff asm s",
    limit: 2 << 20,
  },
};
const MIME = {
  png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", jfif: "image/jpeg", gif: "image/gif", webp: "image/webp", bmp: "image/bmp",
  ico: "image/x-icon", svg: "image/svg+xml", avif: "image/avif", mp3: "audio/mpeg", wav: "audio/wav", ogg: "audio/ogg", oga: "audio/ogg",
  flac: "audio/flac", m4a: "audio/mp4", aac: "audio/aac", opus: "audio/ogg", weba: "audio/webm", mp4: "video/mp4", m4v: "video/mp4",
  webm: "video/webm", ogv: "video/ogg", mov: "video/quicktime", pdf: "application/pdf",
};
const kindIndex = {};
for (const [k, v] of Object.entries(KIND)) for (const e of v.exts.split(" ")) kindIndex[e] = k;
function kindOf(name) {
  const lower = name.toLowerCase();
  if (["makefile", "dockerfile", "license", "readme", "changelog", "authors", "copying"].includes(lower)) return "text";
  return kindIndex[extOf(name)] || null;
}
function iconFor(node) {
  if (node.isDir) return "i-folder";
  const k = kindOf(node.name);
  if (k === "image") return "i-image";
  if (k === "text" || k === "pdf") return "i-text";
  if (k === "audio" || k === "video") return "i-media";
  if (ARCHIVE_EXT.test(node.name)) return "i-archive";
  return "i-file";
}

// ---------- tree ----------

function buildTree(entries) {
  const mk = (name, path) => ({ name, path, isDir: true, children: new Map(), size: 0, packed: 0, modified: null });
  const root = mk("", "");
  const ensureDir = (path) => {
    let node = root;
    if (!path) return node;
    let acc = "";
    for (const part of path.split("/")) {
      acc = acc ? `${acc}/${part}` : part;
      let child = node.children.get(part);
      if (!child) {
        child = mk(part, acc);
        node.children.set(part, child);
      } else if (!child.isDir) {
        child.isDir = true;
        child.children = new Map();
      }
      node = child;
    }
    return node;
  };
  for (const e of entries) {
    const path = e.path.replace(/\/+$/, "");
    if (!path) continue;
    if (e.is_dir) {
      const d = ensureDir(path);
      d.modified = e.modified ?? d.modified;
      continue;
    }
    const i = path.lastIndexOf("/");
    const parent = ensureDir(i < 0 ? "" : path.slice(0, i));
    const name = path.slice(i + 1);
    parent.children.set(name, {
      name, path, isDir: false, size: e.size, packed: e.packed, modified: e.modified, encrypted: e.encrypted,
    });
  }
  const agg = (n) => {
    if (!n.isDir) return [n.size ?? 0, n.packed ?? 0, n.size == null, n.packed == null, 1];
    let s = 0, p = 0, su = false, pu = false, files = 0;
    for (const c of n.children.values()) {
      const [a, b, x, y, f] = agg(c);
      s += a; p += b; su ||= x; pu ||= y; files += f;
    }
    n.size = su ? null : s;
    n.packed = pu ? null : p;
    n.fileCount = files;
    return [s, p, su, pu, files];
  };
  agg(root);
  return root;
}

function nodeAt(path) {
  let n = state.root;
  if (!path) return n;
  for (const part of path.split("/")) {
    n = n?.children?.get(part);
    if (!n) return null;
  }
  return n;
}

function* walk(node) {
  for (const c of node.children.values()) {
    yield c;
    if (c.isDir) yield* walk(c);
  }
}

// ---------- rendering ----------

function render() {
  const has = !!state.listing;
  document.body.classList.toggle("has-archive", has);
  document.body.classList.toggle("editable", has && state.listing.editable);
  $("empty").hidden = has;
  $("workspace").hidden = !has;
  if (!has) {
    $("status-left").textContent = "Ready";
    $("status-right").textContent = "";
    setTitle("RAR Light");
    return;
  }
  renderCrumbs();
  renderRows();
  renderStatus();
  setTitle(`${baseName(state.path)} - RAR Light`);
  schedulePreview();
}

function setTitle(t) {
  document.title = t;
  $("tb-title").textContent = t;
  T.window.getCurrentWindow().setTitle(t).catch(() => {});
}

function renderCrumbs() {
  const ol = $("crumbs");
  ol.replaceChildren();
  const add = (label, path) => {
    const li = document.createElement("li");
    const a = document.createElement("a");
    a.href = "#";
    a.textContent = label;
    a.onclick = (ev) => { ev.preventDefault(); navigate(path); };
    li.append(a);
    ol.append(li);
  };
  add(baseName(state.path), "");
  let acc = "";
  for (const p of state.cwd ? state.cwd.split("/") : []) {
    acc = acc ? `${acc}/${p}` : p;
    add(p, acc);
  }
  if (state.query) {
    const li = document.createElement("li");
    li.textContent = `Search: “${state.query}”`;
    ol.append(li);
  }
  $("btn-up").disabled = !state.cwd && !state.query;
}

function sortNodes(list) {
  const { key, desc } = state.sort;
  const cmpName = (a, b) => a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: "base" });
  return list.sort((a, b) => {
    if (a.isDir !== b.isDir) return a.isDir ? -1 : 1;
    let r = 0;
    if (key === "size" || key === "packed" || key === "modified") r = (a[key] ?? -1) - (b[key] ?? -1);
    else if (key === "type") r = typeOf(a).localeCompare(typeOf(b));
    if (r === 0) r = cmpName(a, b);
    return desc ? -r : r;
  });
}

function visibleNodes() {
  if (state.query) {
    const q = state.query.toLowerCase();
    const out = [];
    for (const n of walk(state.root)) if (n.name.toLowerCase().includes(q)) out.push(n);
    return sortNodes(out);
  }
  return sortNodes([...(nodeAt(state.cwd) || state.root).children.values()]);
}

function svg(id, cls) {
  const s = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  if (cls) s.setAttribute("class", cls);
  const u = document.createElementNS("http://www.w3.org/2000/svg", "use");
  u.setAttribute("href", `#${id}`);
  s.append(u);
  return s;
}

function renderRows() {
  const tbody = $("rows");
  const frag = document.createDocumentFragment();
  state.rows = [];
  const cell = (text, cls) => Object.assign(document.createElement("td"), { textContent: text, className: cls || "" });

  if (state.cwd && !state.query) {
    const tr = document.createElement("tr");
    tr.dataset.up = "1";
    const td = document.createElement("td");
    td.className = "name";
    td.append(svg("i-up"), Object.assign(document.createElement("span"), { textContent: ".." }));
    tr.append(td, cell(""), cell(""), cell(""), cell(""));
    tr.ondblclick = () => navigate(dirOf(state.cwd));
    frag.append(tr);
  }

  for (const n of visibleNodes()) {
    const idx = state.rows.push(n) - 1;
    const tr = document.createElement("tr");
    tr.dataset.i = idx;
    if (state.sel.has(n.path)) tr.className = "sel";
    const name = document.createElement("td");
    name.className = "name";
    name.append(svg(iconFor(n), n.isDir ? "folder" : ""));
    const label = Object.assign(document.createElement("span"), { textContent: n.name, title: n.path });
    name.append(label);
    if (state.query && dirOf(n.path)) {
      name.append(Object.assign(document.createElement("span"), { className: "loc", textContent: dirOf(n.path) }));
    }
    if (n.encrypted) name.append(svg("i-lock", "lock"));
    tr.append(name, cell(fmtSize(n.size), "num"), cell(fmtSize(n.packed), "num muted"), cell(typeOf(n), "muted"), cell(fmtDate(n.modified), "muted"));
    frag.append(tr);
  }
  tbody.replaceChildren(frag);
  animateRows(tbody);
  $("no-results").hidden = !(state.query && state.rows.length === 0);

  document.querySelectorAll("thead th").forEach((th) => {
    th.classList.toggle("sorted", th.dataset.sort === state.sort.key);
    th.classList.toggle("desc", th.dataset.sort === state.sort.key && state.sort.desc);
  });
}

/** Play the pending list animation once: a short cascade when an archive
 * opens, a directional slide when moving between folders. */
function animateRows(tbody) {
  const anim = state.listAnim;
  state.listAnim = null;
  tbody.classList.remove("anim-in", "anim-fwd", "anim-back");
  if (!anim) return;
  if (anim === "in") {
    [...tbody.rows].slice(0, 14).forEach((tr, i) => tr.style.setProperty("--i", i));
  }
  void tbody.offsetWidth; // restart the animation
  tbody.classList.add(`anim-${anim}`);
  setTimeout(() => tbody.classList.remove(`anim-${anim}`), 900);
}

function renderStatus() {
  const l = state.listing;
  const files = l.entries.filter((e) => !e.is_dir);
  const total = files.reduce((s, e) => s + (e.size ?? 0), 0);
  const flags = [l.format];
  if (l.solid && !l.format.startsWith("TAR")) flags.push("solid");
  if (l.encrypted_headers) flags.push("encrypted names");
  else if (files.some((e) => e.encrypted)) flags.push("encrypted");
  if (l.volumes > 1) flags.push(plural(l.volumes, "volume"));
  if (l.recovery_record) flags.push("recovery record");
  if (l.comment) flags.push("comment");
  if (!l.editable) flags.push("read-only");
  $("status-left").textContent = `${flags.join(" · ")}  |  ${plural(files.length, "file")}, ${fmtSize(total)}`;
  if (state.sel.size) {
    const sel = state.rows.filter((n) => state.sel.has(n.path));
    const s = sel.reduce((a, n) => a + (n.size ?? 0), 0);
    $("status-right").textContent = `${sel.length} selected, ${fmtSize(s)}`;
  } else {
    $("status-right").textContent = state.path;
  }
  $("btn-rename").disabled = state.sel.size !== 1;
  $("btn-delete").disabled = state.sel.size === 0;
}

function updateSelectionClasses() {
  $("rows").querySelectorAll("tr[data-i]").forEach((tr) => {
    tr.classList.toggle("sel", state.sel.has(state.rows[+tr.dataset.i].path));
  });
  renderStatus();
  schedulePreview();
}

function navigate(path) {
  state.listAnim = path.length > state.cwd.length || (state.query && path === state.cwd) ? "fwd" : "back";
  state.cwd = path;
  state.query = "";
  $("search").value = "";
  state.sel.clear();
  state.anchor = null;
  render();
  $("browser").scrollTop = 0;
}

// ---------- passwords ----------

async function loadSavedPasswords() {
  try { state.savedPasswords = await invoke("get_passwords"); } catch { state.savedPasswords = []; }
}

async function rememberPassword(pw) {
  if (!pw || state.savedPasswords.some((p) => p.password === pw)) return;
  state.savedPasswords.push({ label: baseName(state.path || ""), password: pw });
  try { await invoke("set_passwords", { list: state.savedPasswords }); } catch (e) { toast(errText(e), { error: true }); }
}

function askPassword(message) {
  const dlg = $("dlg-password");
  $("pw-msg").textContent = message;
  $("pw-input").value = "";
  $("pw-input").type = "password";
  $("pw-toggle").textContent = "Show";
  $("pw-remember").checked = false;
  dlg.showModal();
  $("pw-input").focus();
  return new Promise((resolve) => {
    dlg.addEventListener("close", () => resolve(
      dlg.returnValue === "ok" ? { password: $("pw-input").value, remember: $("pw-remember").checked } : null,
    ), { once: true });
  });
}
$("pw-toggle").onclick = () => {
  const i = $("pw-input");
  i.type = i.type === "password" ? "text" : "password";
  $("pw-toggle").textContent = i.type === "password" ? "Show" : "Hide";
};

async function trySavedPasswords(path) {
  for (const { password } of state.savedPasswords) {
    try {
      if (await invoke("verify_password", { path, password })) return password;
    } catch { /* keep trying */ }
  }
  return null;
}

/** Run an op that may need a password: saved passwords first, then ask. */
async function withPassword(op, path = state.path) {
  let triedSaved = false;
  let remember = null;
  for (;;) {
    try {
      const r = await op(state.password);
      if (remember) await rememberPassword(remember);
      return r;
    } catch (e) {
      if (!PW_ERR.has(e?.code)) throw e;
      if (!triedSaved && state.savedPasswords.length) {
        triedSaved = true;
        $("status-left").textContent = "Trying saved passwords…";
        const pw = await trySavedPasswords(path);
        if (pw != null) { state.password = pw; continue; }
      }
      const msg = e.code === "BAD_PASSWORD" && state.password
        ? "That password didn't work. Try again."
        : `${baseName(path)} is encrypted.`;
      const res = await askPassword(msg);
      if (!res) throw { code: "CANCELLED", message: "Cancelled." };
      state.password = res.password;
      remember = res.remember ? res.password : null;
    }
  }
}

// ---------- archive ops ----------

function selectedPaths() {
  return state.sel.size ? [...state.sel] : null;
}

function sizeOf(paths) {
  if (!paths) return state.root?.size ?? 0;
  return paths.reduce((s, p) => s + (nodeAt(p)?.size ?? 0), 0);
}

function errText(e) {
  return e?.message || String(e);
}

async function openArchive(path, { keepCwd = false } = {}) {
  if (state.busy) return false;
  const same = path === state.path;
  const prev = { path: state.path, password: state.password };
  if (!same) state.password = null;
  state.path = path;
  $("status-left").textContent = `Opening ${baseName(path)}…`;
  try {
    const listing = await withPassword((password) => invoke("list_archive", { path, password }), path);
    if (!same) state.rebuildOk = false;
    state.listing = listing;
    state.root = buildTree(listing.entries);
    if (!(keepCwd && same && nodeAt(state.cwd)?.isDir)) state.cwd = "";
    if (!keepCwd) state.listAnim = "in";
    state.sel.clear();
    state.query = "";
    $("search").value = "";
    render();
    $("list").focus();
    return true;
  } catch (e) {
    Object.assign(state, prev);
    render();
    if (e?.code !== "CANCELLED") toast(errText(e), { error: true });
    return false;
  }
}

const reload = () => openArchive(state.path, { keepCwd: true });

let progressUnlisten = null;

async function runWithProgress(title, fn) {
  state.busy = true;
  const dlg = $("dlg-progress");
  $("prog-title").textContent = title;
  $("prog-file").textContent = " ";
  $("prog-pct").textContent = "";
  $("prog-bytes").textContent = "";
  $("prog-bar").style.setProperty("--p", "0%");
  $("prog-bar").parentElement.classList.add("indeterminate");
  $("prog-cancel").disabled = false;
  const showTimer = setTimeout(() => dlg.open || dlg.showModal(), 250);
  progressUnlisten = await T.event.listen("progress", ({ payload }) => {
    const { done, total, name } = payload;
    if (name) $("prog-file").textContent = name;
    const bar = $("prog-bar");
    if (total > 0) {
      const pct = Math.min(100, (done / total) * 100);
      bar.parentElement.classList.remove("indeterminate");
      bar.style.setProperty("--p", `${pct}%`);
      $("prog-pct").textContent = `${Math.floor(pct)}%`;
      $("prog-bytes").textContent = total === 100 && done <= 100 ? "" : `${fmtSize(done)} of ${fmtSize(total)}`;
    } else {
      $("prog-bytes").textContent = done ? fmtSize(done) : "";
    }
  });
  try {
    return await fn();
  } finally {
    clearTimeout(showTimer);
    progressUnlisten?.();
    progressUnlisten = null;
    if (dlg.open) dlg.close();
    state.busy = false;
  }
}

$("prog-cancel").onclick = () => {
  $("prog-cancel").disabled = true;
  $("prog-title").textContent = "Cancelling…";
  invoke("cancel_operation");
};
$("dlg-progress").addEventListener("cancel", (e) => { e.preventDefault(); $("prog-cancel").click(); });

function reportError(e, what) {
  if (e?.code === "CANCELLED") toast(`${what} cancelled.`);
  else toast(errText(e), { error: true });
}

async function extractTo(dest, { overwrite = prefs.get("overwrite", "replace"), flatten = false, reveal = true, path = state.path, selection, quiet = false } = {}) {
  const inArchive = path === state.path;
  if (selection === undefined) selection = inArchive ? selectedPaths() : null;
  const totalHint = inArchive ? sizeOf(selection) : null;
  try {
    const n = await runWithProgress(`Extracting ${baseName(path)}`, () =>
      withPassword((password) => invoke("extract_archive", {
        args: {
          path, dest, selection, stripPrefix: inArchive && !state.query ? state.cwd || null : null,
          password, overwrite, flatten, totalHint,
        },
      }), path));
    if (!quiet) {
      toast(`Extracted ${plural(n, "file")} to ${dest}`, { action: ["Open folder", () => invoke("reveal", { path: dest })] });
      if (reveal) invoke("reveal", { path: dest }).catch(() => {});
    }
    return true;
  } catch (e) {
    reportError(e, "Extraction");
    return false;
  }
}

function defaultExtractDir(path = state.path) {
  let name = stem(baseName(path));
  if (path === state.path && state.sel.size === 1) {
    const only = nodeAt([...state.sel][0]);
    if (only?.isDir) name = only.name;
  }
  return `${dirName(path)}${sep(path)}${name}`;
}

async function extractHere() {
  if (!state.path || state.busy) return;
  await extractTo(defaultExtractDir(), { reveal: false });
}

async function extractChoose() {
  if (!state.path || state.busy) return;
  const dlg = $("dlg-extract");
  const sel = selectedPaths();
  $("ex-what").textContent = sel ? `${plural(sel.length, "selected item")} from ${baseName(state.path)}` : `Everything in ${baseName(state.path)}`;
  $("ex-dest").value = defaultExtractDir();
  $("ex-overwrite").value = prefs.get("overwrite", "replace");
  $("ex-flatten").checked = false;
  dlg.showModal();
  dlg.addEventListener("close", async () => {
    if (dlg.returnValue !== "ok") return;
    await extractTo($("ex-dest").value.trim(), {
      overwrite: $("ex-overwrite").value, flatten: $("ex-flatten").checked, reveal: $("ex-open").checked,
    });
  }, { once: true });
}
$("ex-browse").onclick = async () => {
  const d = await T.dialog.open({ directory: true, title: "Extract to", defaultPath: dirName($("ex-dest").value) || undefined });
  if (d) $("ex-dest").value = d;
};

async function extractMany(paths, intoSubfolders = true) {
  let ok = 0;
  for (const p of paths) {
    const dest = intoSubfolders ? `${dirName(p)}${sep(p)}${stem(baseName(p))}` : dirName(p);
    state.password = null;
    if (await extractTo(dest, { path: p, reveal: false, quiet: paths.length > 1 })) ok++;
  }
  if (paths.length > 1) toast(`Extracted ${ok} of ${plural(paths.length, "archive")}.`);
  return ok === paths.length;
}

async function testArchive() {
  if (!state.path || state.busy) return;
  try {
    const n = await runWithProgress("Testing", () =>
      withPassword((password) => invoke("test_archive", { path: state.path, password, totalHint: sizeOf(null) })));
    toast(`No errors found. ${plural(n, "file")} verified.`);
  } catch (e) {
    if (e?.code !== "CANCELLED") toast(`Test failed: ${errText(e)}`, { error: true });
  }
}

async function openEntry(node) {
  if (state.busy) return;
  try {
    await runWithProgress("Opening", () =>
      withPassword((password) => invoke("open_entry", { path: state.path, entry: node.path, password, totalHint: node.size ?? 0 })));
  } catch (e) {
    if (e?.code !== "CANCELLED") toast(errText(e), { error: true });
  }
}

// ---------- editing ----------

async function modify(args, what) {
  if (state.listing?.edit_rebuilds && !state.rebuildOk) {
    const ok = await T.dialog.ask(
      `${baseName(state.path)} is a solid or older-format RAR. To change it, RAR Light has to rewrite the whole archive, and the new copy is stored without compression, so it will be larger. Continue?`,
      { title: "Rewrite archive", kind: "warning", okLabel: "Rewrite", cancelLabel: "Cancel" });
    if (!ok) return false;
    state.rebuildOk = true;
  }
  try {
    await runWithProgress(what, () =>
      withPassword((password) => invoke("modify_archive", { args: { path: state.path, password, ...args } })));
    await reload();
    return true;
  } catch (e) {
    reportError(e, what);
    return false;
  }
}

async function addToArchive(paths) {
  if (!paths?.length || state.busy || !state.listing?.editable) return;
  const prefix = state.query ? "" : state.cwd;
  if (await modify({ add: paths, addPrefix: prefix }, "Adding")) {
    toast(`Added ${plural(paths.length, "item")}${prefix ? ` to ${prefix}` : ""}.`);
  }
}

async function deleteSelected() {
  if (!state.sel.size || state.busy || !state.listing?.editable) return;
  const items = [...state.sel];
  const label = items.length === 1 ? `“${baseName(items[0])}”` : plural(items.length, "item");
  const ok = await T.dialog.ask(`Delete ${label} from ${baseName(state.path)}? This can't be undone.`, {
    title: "Delete from archive", kind: "warning", okLabel: "Delete", cancelLabel: "Cancel",
  });
  if (!ok) return;
  if (await modify({ delete: items }, "Deleting")) toast(`Deleted ${label}.`);
}

function askText(title, label, value, okLabel = "OK") {
  const dlg = $("dlg-input");
  $("in-title").textContent = title;
  $("in-label").textContent = label;
  $("in-value").value = value;
  $("in-ok").textContent = okLabel;
  dlg.showModal();
  const dot = value.lastIndexOf(".");
  $("in-value").setSelectionRange(0, dot > 0 ? dot : value.length);
  return new Promise((resolve) => {
    dlg.addEventListener("close", () => resolve(dlg.returnValue === "ok" ? $("in-value").value.trim() : null), { once: true });
  });
}

async function renameSelected() {
  if (state.sel.size !== 1 || state.busy || !state.listing?.editable) return;
  const from = [...state.sel][0];
  const name = await askText("Rename", "New name", baseName(from), "Rename");
  if (!name || name === baseName(from)) return;
  if (/[\\/:*?"<>|]/.test(name)) return toast('A name can\'t contain \\ / : * ? " < > |', { error: true });
  const parent = dirOf(from);
  const to = parent ? `${parent}/${name}` : name;
  if (nodeAt(to)) return toast(`“${name}” already exists here.`, { error: true });
  if (await modify({ renames: [[from, to]] }, "Renaming")) {
    state.sel = new Set([to]);
    updateSelectionClasses();
  }
}

async function addFilesPicker(directory) {
  const r = await T.dialog.open({ multiple: !directory, directory, title: directory ? "Add a folder" : "Add files" });
  if (!r) return;
  addToArchive(Array.isArray(r) ? r : [r]);
}

// ---------- tools ----------

function showInfo() {
  const l = state.listing;
  if (!l) return;
  const files = l.entries.filter((e) => !e.is_dir);
  const folders = [...walk(state.root)].filter((n) => n.isDir).length;
  const total = files.reduce((s, e) => s + (e.size ?? 0), 0);
  const ratio = total ? Math.round((l.archive_size / total) * 1000) / 10 : null;
  const encrypted = l.encrypted_headers ? "Yes, including file names" : files.some((e) => e.encrypted) ? "Yes (file names visible)" : "No";
  const rows = [
    ["Archive", state.path],
    ["Format", l.format],
    ["Size on disk", `${fmtSize(l.archive_size)}${l.volumes > 1 ? ` in ${plural(l.volumes, "volume")}` : ""}`],
    ["Contents", `${plural(files.length, "file")}, ${plural(folders, "folder")}`],
    ["Unpacked size", fmtSize(total)],
    ["Ratio", ratio != null ? `${ratio}%` : "—"],
    ["Solid", l.solid ? "Yes" : "No"],
    ["Encrypted", encrypted],
    ["Recovery record", l.recovery_record ? "Yes" : "No"],
    ["Locked", l.locked ? "Yes" : "No"],
    ["Can be edited", l.editable ? (l.edit_rebuilds ? "Yes (rewritten without compression)" : "Yes") : "No"],
  ];
  const dl = $("info-list");
  dl.replaceChildren();
  for (const [k, v] of rows) {
    dl.append(Object.assign(document.createElement("dt"), { textContent: k }), Object.assign(document.createElement("dd"), { textContent: v }));
  }
  $("info-comment-wrap").hidden = !l.comment;
  $("info-comment").textContent = l.comment || "";
  $("info-title").textContent = baseName(state.path);
  $("dlg-info").showModal();
}

// ---------- compress / convert dialog ----------

const FORMAT_EXT = { "7z": ".7z", zip: ".zip", rar: ".rar", tar: ".tar", "tar.gz": ".tar.gz", "tar.bz2": ".tar.bz2", "tar.xz": ".tar.xz", "tar.zst": ".tar.zst" };
const cmp = { mode: "create", sources: [], convertFrom: null };

function withExt(path, fmt) {
  const s = sep(path);
  const dir = path.includes(s) ? path.slice(0, path.lastIndexOf(s) + 1) : "";
  return dir + stem(baseName(path)) + FORMAT_EXT[fmt];
}

function setCheckEnabled(id, enabled) {
  const input = $(id);
  input.disabled = !enabled;
  input.closest(".check").classList.toggle("disabled", !enabled);
}

function updateCompressForm() {
  const fmt = $("cmp-format").value;
  const isRar = fmt === "rar";
  const pwOk = fmt === "7z" || fmt === "zip" || isRar;
  $("cmp-password").disabled = !pwOk;
  $("cmp-pw-toggle").disabled = !pwOk;
  const hasPw = pwOk && $("cmp-password").value.length > 0;
  $("cmp-pw-note").textContent = !pwOk
    ? "TAR formats can't be encrypted. Choose 7Z, ZIP or RAR."
    : fmt === "zip" ? "AES-256. ZIP can't hide file names." : "AES-256.";
  $("cmp-encnames-field").hidden = !(fmt === "7z" || isRar);
  setCheckEnabled("cmp-encnames", hasPw);
  $("cmp-solid-field").hidden = fmt !== "7z";
  $("cmp-level").disabled = fmt === "tar" || isRar;
  $("cmp-level-note").hidden = !isRar;
  $("cmp-comment-field").hidden = !(fmt === "zip" || isRar);
  $("cmp-split-custom-field").hidden = $("cmp-split").value !== "custom";
  $("cmp-separate-field").hidden = cmp.mode !== "create" || cmp.sources.length < 2;
  document.querySelectorAll("#dlg-compress .create-only").forEach((el) => { if (el.id !== "cmp-separate-field") el.hidden = cmp.mode !== "create"; });
  $("cmp-dest").value = withExt($("cmp-dest").value, fmt);
}

function openCompressDialog({ mode, sources, convertFrom }) {
  if (state.busy) return;
  Object.assign(cmp, { mode, sources: sources || [], convertFrom: convertFrom || null });
  const first = convertFrom || sources[0];
  const s = sep(first);
  const parent = dirName(first);
  let name = mode === "convert" || sources.length === 1 ? stem(baseName(first)) : baseName(parent) || "archive";
  const fmt = prefs.get("fmt", "7z");
  $("cmp-format").value = fmt;
  $("cmp-level").value = String(prefs.get("level", 3));
  let dest = `${parent}${s}${name}${FORMAT_EXT[$("cmp-format").value]}`;
  if (mode === "convert" && dest.toLowerCase() === convertFrom.toLowerCase()) {
    name += " (converted)";
    dest = `${parent}${s}${name}${FORMAT_EXT[$("cmp-format").value]}`;
  }
  $("cmp-dest").value = dest;
  $("cmp-password").value = "";
  $("cmp-password").type = "password";
  $("cmp-pw-toggle").textContent = "Show";
  $("cmp-encnames").checked = true;
  $("cmp-comment").value = mode === "convert" ? state.listing?.comment || "" : "";
  $("cmp-split").value = "0";
  for (const id of ["cmp-separate", "cmp-delete"]) $(id).checked = false;
  $("cmp-more").open = false;
  $("cmp-title").textContent = mode === "convert" ? "Convert or change password" : "Compress";
  $("cmp-ok").textContent = mode === "convert" ? "Convert" : "Compress";
  $("cmp-sources").textContent = mode === "convert"
    ? `From ${baseName(convertFrom)}. Leave the password empty to remove encryption.`
    : sources.length === 1 ? baseName(first) : `${plural(sources.length, "item")} from ${baseName(parent) || parent}`;
  updateCompressForm();
  $("dlg-compress").showModal();
  $("cmp-dest").focus();
  const v = $("cmp-dest").value;
  const start = v.length - baseName(v).length;
  $("cmp-dest").setSelectionRange(start, start + stem(baseName(v)).length);
}

const showCompress = (sources) => sources?.length && openCompressDialog({ mode: "create", sources });

$("cmp-format").onchange = updateCompressForm;
$("cmp-password").oninput = updateCompressForm;
$("cmp-split").onchange = updateCompressForm;
$("cmp-pw-toggle").onclick = () => {
  const i = $("cmp-password");
  i.type = i.type === "password" ? "text" : "password";
  $("cmp-pw-toggle").textContent = i.type === "password" ? "Show" : "Hide";
};
$("cmp-browse").onclick = async () => {
  const fmt = $("cmp-format").value;
  const p = await T.dialog.save({
    defaultPath: $("cmp-dest").value,
    filters: [{ name: fmt.toUpperCase(), extensions: [FORMAT_EXT[fmt].slice(1).split(".").pop()] }],
  });
  if (p) $("cmp-dest").value = withExt(p, fmt);
};

function splitSize() {
  const v = $("cmp-split").value;
  if (v === "custom") {
    const mb = parseFloat($("cmp-split-custom").value.replace(",", "."));
    return mb > 0 ? Math.round(mb * 1048576) : null;
  }
  return +v || null;
}

$("dlg-compress").addEventListener("close", async () => {
  if ($("dlg-compress").returnValue !== "ok") return;
  const format = $("cmp-format").value;
  const dest = $("cmp-dest").value.trim();
  const level = +$("cmp-level").value;
  const password = $("cmp-password").disabled ? null : $("cmp-password").value || null;
  prefs.set("fmt", format);
  prefs.set("level", level);
  const base = {
    format, level, password,
    solid: $("cmp-solid").checked,
    encryptNames: !!password && $("cmp-encnames").checked,
    comment: $("cmp-comment-field").hidden ? null : $("cmp-comment").value || null,
    splitSize: splitSize(),
    deleteAfter: cmp.mode === "create" && $("cmp-delete").checked,
  };

  if (cmp.mode === "convert") {
    if (!(await confirmReplace(dest))) return;
    try {
      const out = await runWithProgress("Converting", () =>
        withPassword((pw) => invoke("convert_archive", { path: cmp.convertFrom, password: pw, target: { ...base, sources: [], dest } }), cmp.convertFrom));
      doneToast(out, "Converted to");
    } catch (e) { reportError(e, "Conversion"); }
    return;
  }

  // One archive per item, or one archive for everything.
  const jobs = $("cmp-separate").checked && cmp.sources.length > 1
    ? cmp.sources.map((src) => ({ sources: [src], dest: `${dirName(dest)}${sep(dest)}${baseName(src).replace(/(.)\.[^.]+$/, "$1")}${FORMAT_EXT[format]}` }))
    : [{ sources: cmp.sources, dest }];
  for (const j of jobs) if (!(await confirmReplace(j.dest))) return;
  const done = [];
  for (const j of jobs) {
    try {
      done.push(await runWithProgress(jobs.length > 1 ? `Compressing ${baseName(j.dest)}` : "Compressing", () =>
        invoke("create_archive", { args: { ...base, ...j } })));
    } catch (e) { reportError(e, "Compression"); break; }
  }
  if (done.length === 1) doneToast(done[0], "Created");
  else if (done.length > 1) toast(`Created ${plural(done.length, "archive")}.`, { action: ["Show in folder", () => invoke("reveal", { path: done[0] })] });
});

async function confirmReplace(dest) {
  const [exists] = await invoke("path_info", { path: dest });
  return !exists || T.dialog.ask(`${baseName(dest)} already exists. Replace it?`, { title: "Replace archive", kind: "warning" });
}

function doneToast(out, verb) {
  toast(`${verb} ${baseName(out)}`, {
    action: ARCHIVE_EXT.test(out) ? ["Open", () => openArchive(out)] : null,
    action2: ["Show in folder", () => invoke("reveal", { path: out })],
  });
}

/** One-click "Compress to .7z/.zip" from the Explorer menu: no dialog,
 * named after the file (or the folder holding a multi-selection). */
async function quickCompress(paths, format) {
  const first = paths[0];
  const s = sep(first);
  const base = paths.length === 1 ? baseName(first).replace(/(.)\.[^.]+$/, "$1") : baseName(dirName(first)) || "archive";
  const dest = await invoke("unique_path", { path: `${dirName(first)}${s}${base}${FORMAT_EXT[format]}` });
  try {
    const out = await runWithProgress(`Compressing to ${baseName(dest)}`, () => invoke("create_archive", {
      args: { sources: paths, dest, format, level: prefs.get("level", 3), password: null, solid: true, encryptNames: false },
    }));
    doneToast(out, "Created");
    return true;
  } catch (e) {
    reportError(e, "Compression");
    return false;
  }
}

async function pickAndCompress() {
  const files = await T.dialog.open({ multiple: true, title: "Choose files to compress" });
  if (files?.length) showCompress(files);
}

async function pickAndOpen() {
  const p = await T.dialog.open({
    title: "Open archive",
    filters: [
      { name: "Archives", extensions: ["rar", "zip", "7z", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst", "cab", "jar", "apk", "cbz", "cbr", "exe", "001"] },
      { name: "All files", extensions: ["*"] },
    ],
  });
  if (p) openArchive(p);
}

// ---------- preview ----------

const pv = { timer: null, token: 0, url: null, wrap: prefs.get("wrap", true) };

function previewOpen() { return document.body.classList.contains("preview-open"); }

function togglePreview(force) {
  const on = force ?? !previewOpen();
  document.body.classList.toggle("preview-open", on);
  $("btn-preview").classList.toggle("on", on);
  prefs.set("preview", on);
  if (on) schedulePreview(0);
  else clearPreviewMedia();
}

function clearPreviewMedia() {
  if (pv.url) { URL.revokeObjectURL(pv.url); pv.url = null; }
  $("pv-body").replaceChildren();
}

function schedulePreview(delay = 120) {
  if (!previewOpen() || !state.listing) return;
  clearTimeout(pv.timer);
  pv.timer = setTimeout(renderPreview, delay);
}

function pvHead(title, meta, tools = []) {
  const h = $("pv-head");
  h.replaceChildren();
  h.append(Object.assign(document.createElement("div"), { className: "title", textContent: title }));
  if (meta) h.append(Object.assign(document.createElement("div"), { className: "meta", textContent: meta }));
  if (tools.length) {
    const t = document.createElement("div");
    t.className = "tools";
    for (const [label, fn] of tools) {
      const b = document.createElement("button");
      b.type = "button";
      b.textContent = label;
      b.onclick = fn;
      t.append(b);
    }
    h.append(t);
  }
}

function pvMessage(text, button) {
  clearPreviewMedia();
  const d = Object.assign(document.createElement("div"), { className: "pv-msg" });
  d.append(Object.assign(document.createElement("div"), { textContent: text }));
  if (button) {
    const b = document.createElement("button");
    b.textContent = button[0];
    b.onclick = button[1];
    d.append(b);
  }
  $("pv-body").append(d);
}

function pvStats(rows) {
  clearPreviewMedia();
  const dl = Object.assign(document.createElement("dl"), { className: "pv-stats" });
  for (const [k, v, pre] of rows) {
    if (v == null || v === "") continue;
    const dd = document.createElement("dd");
    if (pre) dd.append(Object.assign(document.createElement("pre"), { textContent: v }));
    else dd.textContent = v;
    dl.append(Object.assign(document.createElement("dt"), { textContent: k }), dd);
  }
  $("pv-body").append(dl);
}

async function renderPreview() {
  const token = ++pv.token;
  const sel = [...state.sel];
  const l = state.listing;

  if (sel.length === 0) {
    const files = l.entries.filter((e) => !e.is_dir);
    const total = files.reduce((s, e) => s + (e.size ?? 0), 0);
    pvHead(baseName(state.path), `${l.format} archive`, [["Info", showInfo]]);
    pvStats([
      ["Files", String(files.length)],
      ["Unpacked", fmtSize(total)],
      ["On disk", fmtSize(l.archive_size)],
      ["Ratio", total ? `${Math.round((l.archive_size / total) * 1000) / 10}%` : ""],
      ["Comment", l.comment, true],
    ]);
    return;
  }
  if (sel.length > 1) {
    const s = sel.reduce((a, p) => a + (nodeAt(p)?.size ?? 0), 0);
    pvHead(`${sel.length} items selected`, fmtSize(s));
    pvMessage("Select a single file to preview it.");
    return;
  }
  const node = nodeAt(sel[0]);
  if (!node) return;
  if (node.isDir) {
    pvHead(node.name, "Folder");
    pvStats([["Files", String(node.fileCount ?? 0)], ["Size", fmtSize(node.size)], ["Packed", fmtSize(node.packed)], ["Modified", fmtDate(node.modified)]]);
    return;
  }

  const kind = kindOf(node.name);
  const meta = [fmtSize(node.size), fmtDate(node.modified), node.encrypted ? "encrypted" : ""].filter(Boolean).join(" · ");
  const openBtn = ["Open", () => openEntry(node)];
  const extractBtn = ["Extract…", () => extractChoose()];
  pvHead(node.name, meta, [openBtn, extractBtn]);

  if (node.encrypted && !state.password) {
    pvMessage("This file is encrypted.", ["Enter password", async () => {
      const r = await askPassword(`${baseName(state.path)} is encrypted.`);
      if (r) {
        state.password = r.password;
        if (r.remember) rememberPassword(r.password);
        schedulePreview(0);
      }
    }]);
    return;
  }

  const limit = kind ? KIND[kind].limit : 64 << 10;
  if (kind && kind !== "text" && node.size != null && node.size > limit) {
    pvMessage(`Too large to preview (${fmtSize(node.size)}).`, openBtn);
    return;
  }

  clearPreviewMedia();
  const spin = Object.assign(document.createElement("div"), { className: "pv-msg" });
  spin.append(Object.assign(document.createElement("div"), { className: "spin" }), document.createTextNode(state.listing.solid && node.size > 0 ? "Decoding…" : "Loading…"));
  $("pv-body").append(spin);

  let buf;
  try {
    buf = await invoke("read_entry", { path: state.path, entry: node.path, password: state.password, limit });
  } catch (e) {
    if (token !== pv.token) return;
    if (PW_ERR.has(e?.code)) {
      state.password = null;
      return renderPreview();
    }
    if (e?.code === "CANCELLED") return;
    pvMessage(`Can't preview: ${errText(e)}`);
    return;
  }
  if (token !== pv.token) return;
  const bytes = new Uint8Array(buf);
  const truncated = node.size != null && bytes.length < node.size;

  if (kind === "image" || kind === "audio" || kind === "video" || kind === "pdf") {
    clearPreviewMedia();
    pv.url = URL.createObjectURL(new Blob([bytes], { type: MIME[extOf(node.name)] || "application/octet-stream" }));
    const body = $("pv-body");
    if (kind === "image") {
      const wrap = Object.assign(document.createElement("div"), { className: "pv-img" });
      const img = new Image();
      img.alt = node.name;
      img.onload = () => {
        if (token === pv.token) pvHead(node.name, `${img.naturalWidth} × ${img.naturalHeight} · ${meta}`, [openBtn, extractBtn]);
      };
      img.onerror = () => { if (token === pv.token) pvMessage("This image format can't be shown here.", openBtn); };
      img.onclick = () => wrap.classList.toggle("actual");
      img.title = "Click to toggle actual size";
      img.src = pv.url;
      wrap.append(img);
      body.append(wrap);
    } else if (kind === "pdf") {
      body.append(Object.assign(document.createElement("iframe"), { className: "pv-frame", src: pv.url, title: node.name }));
    } else {
      const wrap = Object.assign(document.createElement("div"), { className: "pv-media" });
      const el = document.createElement(kind);
      el.controls = true;
      el.src = pv.url;
      el.onerror = () => { if (token === pv.token) pvMessage("This media format can't be played here.", openBtn); };
      wrap.append(el);
      body.append(wrap);
    }
    return;
  }

  // Text, or unknown: sniff.
  const looksText = kind === "text" || isProbablyText(bytes);
  if (!looksText) {
    showHex(bytes, node, meta, [openBtn, extractBtn], truncated);
    return;
  }
  if (!kind && truncated && bytes.length >= (64 << 10)) {
    // Unknown type that looks like text: fetch a bigger chunk.
    try {
      const more = await invoke("read_entry", { path: state.path, entry: node.path, password: state.password, limit: KIND.text.limit });
      if (token !== pv.token) return;
      return showText(new Uint8Array(more), node, meta, [openBtn, extractBtn]);
    } catch { /* show what we have */ }
  }
  showText(bytes, node, meta, [openBtn, extractBtn]);
}

function isProbablyText(b) {
  const n = Math.min(b.length, 8192);
  if (n === 0) return true;
  if ((b[0] === 0xff && b[1] === 0xfe) || (b[0] === 0xfe && b[1] === 0xff)) return true;
  let bad = 0;
  for (let i = 0; i < n; i++) {
    const c = b[i];
    if (c === 0) return false;
    if (c < 9 || (c > 13 && c < 32)) bad++;
  }
  return bad / n < 0.02;
}

function decodeText(b) {
  if (b[0] === 0xff && b[1] === 0xfe) return [new TextDecoder("utf-16le").decode(b.subarray(2)), "UTF-16 LE"];
  if (b[0] === 0xfe && b[1] === 0xff) return [new TextDecoder("utf-16be").decode(b.subarray(2)), "UTF-16 BE"];
  try {
    return [new TextDecoder("utf-8", { fatal: true }).decode(b), "UTF-8"];
  } catch {
    // A multi-byte sequence may be cut at the truncation point; retry
    // leniently before giving up on UTF-8.
    const lenient = new TextDecoder("utf-8").decode(b);
    const bad = (lenient.match(/�/g) || []).length;
    if (bad <= 2) return [lenient, "UTF-8"];
    return [new TextDecoder("windows-1252").decode(b), "Windows-1252"];
  }
}

function showText(bytes, node, meta, tools) {
  clearPreviewMedia();
  let [text, enc] = decodeText(bytes);
  const truncated = node.size != null && bytes.length < node.size;
  if (extOf(node.name) === "json" && !truncated && text.length < 2_000_000) {
    try { text = JSON.stringify(JSON.parse(text), null, 2); } catch { /* show as-is */ }
  }
  const lines = text.split("\n").length;
  const info = `${meta} · ${enc} · ${plural(lines, "line")}${truncated ? ` · first ${fmtSize(bytes.length)} shown` : ""}`;
  pvHead(node.name, info, [...tools, [pv.wrap ? "No wrap" : "Wrap", () => {
    pv.wrap = !pv.wrap;
    prefs.set("wrap", pv.wrap);
    showText(bytes, node, meta, tools);
  }]]);
  const pre = Object.assign(document.createElement("pre"), { className: `pv-text${pv.wrap ? " wrap" : ""}`, textContent: text });
  $("pv-body").append(pre);
}

function showHex(bytes, node, meta, tools, truncated) {
  clearPreviewMedia();
  const n = Math.min(bytes.length, 16 * 1024);
  const out = [];
  for (let off = 0; off < n; off += 16) {
    const row = bytes.subarray(off, Math.min(off + 16, n));
    const hex = Array.from(row, (x) => x.toString(16).padStart(2, "0")).join(" ").padEnd(47, " ");
    const asc = Array.from(row, (x) => (x >= 32 && x < 127 ? String.fromCharCode(x) : ".")).join("");
    out.push(`${off.toString(16).padStart(8, "0")}  ${hex}  ${asc}`);
  }
  pvHead(node.name, `${meta} · binary${truncated || bytes.length > n ? `, first ${fmtSize(n)} shown` : ""}`, tools);
  $("pv-body").append(Object.assign(document.createElement("pre"), { className: "pv-text pv-hex", textContent: out.join("\n") || "(empty file)" }));
}

// splitter drag
(() => {
  const sp = $("splitter");
  let startX = 0, startW = 0;
  const move = (e) => {
    const w = Math.max(220, Math.min(window.innerWidth * 0.7, startW - (e.clientX - startX)));
    document.documentElement.style.setProperty("--pv-width", `${w}px`);
  };
  const up = () => {
    sp.classList.remove("drag");
    window.removeEventListener("pointermove", move);
    prefs.set("pvWidth", parseInt(getComputedStyle(document.documentElement).getPropertyValue("--pv-width"), 10) || 380);
  };
  sp.addEventListener("pointerdown", (e) => {
    startX = e.clientX;
    startW = $("preview").getBoundingClientRect().width;
    sp.classList.add("drag");
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up, { once: true });
  });
  document.documentElement.style.setProperty("--pv-width", `${prefs.get("pvWidth", 380)}px`);
})();

// ---------- menus ----------

function showMenu(items, x, y) {
  const m = $("menu");
  m.replaceChildren();
  for (const it of items) {
    if (!it) continue;
    if (it === "-") { m.append(document.createElement("hr")); continue; }
    const b = document.createElement("button");
    b.type = "button";
    b.disabled = !!it.disabled;
    if (it.danger) b.className = "danger";
    b.append(Object.assign(document.createElement("span"), { textContent: it.label }));
    if (it.kbd) b.append(Object.assign(document.createElement("span"), { className: "kbd", textContent: it.kbd }));
    b.onclick = () => { hideMenu(); it.run(); };
    m.append(b);
  }
  m.classList.remove("leaving");
  clearTimeout(menuTimer);
  m.hidden = false;
  const r = m.getBoundingClientRect();
  const left = Math.min(x, window.innerWidth - r.width - 8);
  const top = Math.min(y, window.innerHeight - r.height - 8);
  m.style.left = `${left}px`;
  m.style.top = `${top}px`;
  m.style.setProperty("--origin", `${x - left}px ${y - top}px`);
  m.querySelector("button:not(:disabled)")?.focus();
}
let menuTimer = null;
function hideMenu() {
  const m = $("menu");
  if (m.hidden || m.classList.contains("leaving")) return;
  m.classList.add("leaving");
  menuTimer = setTimeout(() => { m.hidden = true; m.classList.remove("leaving"); }, 120);
}
window.addEventListener("mousedown", (e) => { if (!e.target.closest("#menu") && !e.target.closest(".has-menu")) hideMenu(); });
window.addEventListener("blur", hideMenu);

function menuBelow(btn, items) {
  if (!$("menu").hidden && !$("menu").classList.contains("leaving")) return hideMenu();
  const r = btn.getBoundingClientRect();
  showMenu(items, r.left, r.bottom + 4);
}

function toolsMenu() {
  const l = state.listing;
  return [
    { label: "Archive info", kbd: "Ctrl+I", run: showInfo },
    { label: "Find files", kbd: "Ctrl+F", run: () => $("search").focus() },
    "-",
    { label: "Convert or change password…", run: () => openCompressDialog({ mode: "convert", convertFrom: state.path }) },
    { label: "Test archive", kbd: "Ctrl+T", run: testArchive },
    "-",
    { label: "Show in folder", run: () => invoke("reveal", { path: state.path }) },
    { label: "Close archive", kbd: "Ctrl+W", run: closeArchive },
  ];
}

function rowMenu(x, y) {
  const one = state.sel.size === 1 ? nodeAt([...state.sel][0]) : null;
  const ed = state.listing?.editable;
  showMenu([
    one && { label: one.isDir ? "Open folder" : "Open", kbd: "Enter", run: () => activate(one) },
    one && !one.isDir && { label: previewOpen() ? "Hide preview" : "Preview", kbd: "Space", run: () => togglePreview() },
    { label: "Extract here", run: extractHere },
    { label: "Extract to…", kbd: "Ctrl+E", run: extractChoose },
    "-",
    ed && { label: "Rename", kbd: "F2", disabled: !one, run: renameSelected },
    ed && { label: "Delete", kbd: "Del", danger: true, run: deleteSelected },
    ed && "-",
    { label: "Copy name", run: () => navigator.clipboard.writeText([...state.sel].map(baseName).join("\n")) },
    { label: "Copy path in archive", run: () => navigator.clipboard.writeText([...state.sel].join("\n")) },
  ], x, y);
}

function closeArchive() {
  Object.assign(state, { path: null, listing: null, root: null, password: null, cwd: "", query: "" });
  state.sel.clear();
  clearPreviewMedia();
  render();
  renderHome();
}

// ---------- settings ----------

function renderPwList() {
  const ul = $("pw-list");
  ul.replaceChildren();
  if (!state.savedPasswords.length) {
    ul.append(Object.assign(document.createElement("li"), { className: "empty-note", textContent: "No saved passwords." }));
    return;
  }
  state.savedPasswords.forEach((p, i) => {
    const li = document.createElement("li");
    li.append(Object.assign(document.createElement("span"), { textContent: p.label || "(no label)" }));
    const code = Object.assign(document.createElement("code"), { textContent: "•".repeat(Math.min(12, p.password.length)) });
    const show = Object.assign(document.createElement("button"), { type: "button", textContent: "Show" });
    show.onclick = () => {
      const hidden = show.textContent === "Show";
      code.textContent = hidden ? p.password : "•".repeat(Math.min(12, p.password.length));
      show.textContent = hidden ? "Hide" : "Show";
    };
    const del = Object.assign(document.createElement("button"), { type: "button", textContent: "Remove" });
    del.onclick = async () => {
      state.savedPasswords.splice(i, 1);
      await invoke("set_passwords", { list: state.savedPasswords }).catch((e) => toast(errText(e), { error: true }));
      renderPwList();
    };
    li.append(code, show, del);
    ul.append(li);
  });
}

// ---------- updates (GitHub releases, signed) ----------

const upd = { found: null, checking: false, installing: false };

function setUpdStatus(text, kind = "") {
  $("upd-status").textContent = text;
  $("upd-status").className = `upd-status${kind ? ` ${kind}` : ""}`;
}

async function checkForUpdates({ quiet = false } = {}) {
  if (upd.checking || upd.installing) return;
  upd.checking = true;
  $("upd-check").disabled = true;
  setUpdStatus("Checking GitHub…");
  try {
    const r = await invoke("update_check");
    upd.found = r.update;
    const when = new Intl.DateTimeFormat(undefined, { timeStyle: "short" }).format(new Date());
    if (r.update) {
      setUpdStatus(`Version ${r.update.version} is available`, "ok");
      $("upd-install").hidden = false;
      $("upd-dot").hidden = false;
      if (quiet) {
        toast(`RAR Light ${r.update.version} is available`, {
          action: ["Update", () => installUpdate()],
          action2: ["Later", () => {}],
          timeout: 20000,
        });
      }
    } else {
      setUpdStatus(`Up to date (newest is ${r.newest || r.current}), checked at ${when}`);
      $("upd-install").hidden = true;
      $("upd-dot").hidden = true;
    }
  } catch (e) {
    setUpdStatus(errText(e), "err");
  } finally {
    upd.checking = false;
    $("upd-check").disabled = false;
  }
}

async function installUpdate() {
  if (upd.installing || state.busy) return;
  upd.installing = true;
  $("upd-install").disabled = true;
  $("upd-check").disabled = true;
  const channel = new T.core.Channel();
  channel.onmessage = (m) => {
    if (m.stage === "installing") return setUpdStatus("Installing, RAR Light will restart…");
    const pct = m.total ? ` ${Math.floor((m.received / m.total) * 100)}%` : "";
    setUpdStatus(`Downloading${pct} (${fmtSize(m.received)}${m.total ? ` of ${fmtSize(m.total)}` : ""})`);
  };
  setUpdStatus("Downloading…");
  try {
    await invoke("update_install", { onProgress: channel });
  } catch (e) {
    setUpdStatus(errText(e), "err");
    toast(errText(e), { error: true, action: ["Open releases page", () => invoke("open_releases")] });
    upd.installing = false;
    $("upd-install").disabled = false;
    $("upd-check").disabled = false;
  }
}

$("upd-check").onclick = () => checkForUpdates();
$("upd-install").onclick = () => installUpdate();

async function openSettings() {
  $("set-overwrite").value = prefs.get("overwrite", "replace");
  checkForUpdates();
  $("set-autoscan").checked = prefs.get("autoScan", true);
  $("set-shell").checked = await invoke("shell_integration_status").catch(() => false);
  const modern = await invoke("modern_menu_status").catch(() => ({ available: false, enabled: false }));
  $("modern-menu").hidden = !modern.available && !modern.enabled;
  $("set-modern").checked = modern.enabled;
  await loadSavedPasswords();
  renderPwList();
  $("dlg-settings").showModal();
}
$("set-overwrite").onchange = () => prefs.set("overwrite", $("set-overwrite").value);
$("set-autoscan").onchange = () => prefs.set("autoScan", $("set-autoscan").checked);
$("set-shell").onchange = async () => {
  try {
    await invoke("set_shell_integration", { enable: $("set-shell").checked });
    toast($("set-shell").checked ? "Added to the Explorer menu. On Windows 11 it's under “Show more options”." : "Removed from the Explorer menu.");
  } catch (e) {
    $("set-shell").checked = !$("set-shell").checked;
    toast(errText(e), { error: true });
  }
};
$("set-modern").onchange = async () => {
  const box = $("set-modern");
  const enable = box.checked;
  box.disabled = true;
  toast(enable ? "Adding RAR Light to the Windows 11 menu…" : "Removing RAR Light from the Windows 11 menu…");
  try {
    const done = await invoke("set_modern_menu", { enable });
    if (!done) {
      box.checked = !enable;
      toast("Nothing changed: admin rights are needed for this.");
    } else {
      toast(enable ? "Added. Right-click any file to see RAR Light in the first menu." : "Removed from the Windows 11 menu.");
    }
  } catch (e) {
    box.checked = !enable;
    toast(errText(e), { error: true });
  } finally {
    box.disabled = false;
  }
};
$("pw-add").onclick = async () => {
  const password = $("pw-new-value").value;
  if (!password) return $("pw-new-value").focus();
  state.savedPasswords.push({ label: $("pw-new-label").value.trim(), password });
  try {
    await invoke("set_passwords", { list: state.savedPasswords });
    $("pw-new-label").value = "";
    $("pw-new-value").value = "";
  } catch (e) {
    state.savedPasswords.pop();
    toast(errText(e), { error: true });
  }
  renderPwList();
};

// ---------- toasts ----------

function toast(message, { error = false, action, action2, timeout } = {}) {
  const el = document.createElement("div");
  el.className = `toast${error ? " error" : ""}`;
  el.setAttribute("role", error ? "alert" : "status");
  el.append(svg(error ? "i-err" : "i-ok"));
  el.append(Object.assign(document.createElement("div"), { className: "msg", textContent: message }));
  const dismiss = () => {
    if (el.classList.contains("leaving")) return;
    el.classList.add("leaving");
    setTimeout(() => el.remove(), 180);
  };
  for (const a of [action, action2]) {
    if (!a) continue;
    const b = document.createElement("button");
    b.textContent = a[0];
    b.onclick = () => { a[1](); dismiss(); };
    el.append(b);
  }
  const x = document.createElement("button");
  x.className = "ghost";
  x.append(svg("i-x"));
  x.title = "Dismiss";
  x.setAttribute("aria-label", "Dismiss");
  x.onclick = dismiss;
  el.append(x);
  $("toasts").append(el);
  setTimeout(dismiss, timeout ?? (error ? 12000 : 7000));
}

// ---------- input ----------

$("rows").addEventListener("mousedown", (e) => {
  const tr = e.target.closest("tr[data-i]");
  if (!tr) return;
  const i = +tr.dataset.i;
  const path = state.rows[i].path;
  if (e.shiftKey && state.anchor != null) {
    const [a, b] = [Math.min(state.anchor, i), Math.max(state.anchor, i)];
    if (!e.ctrlKey) state.sel.clear();
    for (let k = a; k <= b; k++) state.sel.add(state.rows[k].path);
  } else if (e.ctrlKey) {
    state.sel.has(path) ? state.sel.delete(path) : state.sel.add(path);
    state.anchor = i;
  } else {
    if (!(e.button === 2 && state.sel.has(path))) state.sel = new Set([path]);
    state.anchor = i;
  }
  updateSelectionClasses();
});

$("rows").addEventListener("dblclick", (e) => {
  const tr = e.target.closest("tr[data-i]");
  if (tr) activate(state.rows[+tr.dataset.i]);
});

$("browser").addEventListener("contextmenu", (e) => {
  if (!state.listing) return;
  e.preventDefault();
  if (!e.target.closest("tr[data-i]")) { state.sel.clear(); updateSelectionClasses(); }
  rowMenu(e.clientX, e.clientY);
});

$("browser").addEventListener("mousedown", (e) => {
  if (e.target === $("browser")) { state.sel.clear(); updateSelectionClasses(); }
});

function activate(node) {
  if (!node) return;
  if (node.isDir) navigate(node.path);
  else openEntry(node);
}

document.querySelectorAll("thead th").forEach((th) => {
  th.onclick = () => {
    const key = th.dataset.sort;
    state.sort = { key, desc: state.sort.key === key ? !state.sort.desc : key !== "name" && key !== "type" };
    renderRows();
  };
});

function moveCursor(delta, extend) {
  if (!state.rows.length) return;
  let i = state.anchor ?? -1;
  i = Math.max(0, Math.min(state.rows.length - 1, i + delta));
  if (!extend) state.sel = new Set();
  state.sel.add(state.rows[i].path);
  state.anchor = i;
  updateSelectionClasses();
  $("rows").querySelector(`tr[data-i="${i}"]`)?.scrollIntoView({ block: "nearest" });
}

let searchTimer = null;
$("search").addEventListener("input", () => {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(() => {
    state.query = $("search").value.trim();
    state.sel.clear();
    state.anchor = null;
    renderCrumbs();
    renderRows();
    renderStatus();
    schedulePreview();
  }, 120);
});
$("search").addEventListener("keydown", (e) => {
  if (e.key === "Escape") { $("search").value = ""; $("search").dispatchEvent(new Event("input")); $("list").focus(); }
  if (e.key === "ArrowDown" || e.key === "Enter") { e.preventDefault(); $("list").focus(); moveCursor(0, false); }
});

document.addEventListener("keydown", (e) => {
  if (document.querySelector("dialog[open]")) return;
  if (!$("menu").hidden && e.key === "Escape") return hideMenu();
  const typing = e.target.matches("input, textarea, select");
  const k = e.key;
  const ctrl = e.ctrlKey || e.metaKey;
  const lk = k.toLowerCase();
  if (ctrl && lk === "o") { e.preventDefault(); return pickAndOpen(); }
  if (ctrl && lk === "n") { e.preventDefault(); return pickAndCompress(); }
  if (!state.listing) return;
  if (ctrl && lk === "f") { e.preventDefault(); $("search").focus(); $("search").select(); return; }
  if (typing) return;
  if (ctrl && lk === "e") { e.preventDefault(); extractChoose(); }
  else if (ctrl && lk === "t") { e.preventDefault(); testArchive(); }
  else if (ctrl && lk === "i") { e.preventDefault(); showInfo(); }
  else if (ctrl && lk === "w") { e.preventDefault(); closeArchive(); }
  else if (ctrl && lk === "a") { e.preventDefault(); state.sel = new Set(state.rows.map((n) => n.path)); updateSelectionClasses(); }
  else if (k === " ") { e.preventDefault(); togglePreview(); }
  else if (k === "F2") { e.preventDefault(); renameSelected(); }
  else if (k === "Delete") { e.preventDefault(); deleteSelected(); }
  else if (k === "ArrowDown") { e.preventDefault(); moveCursor(1, e.shiftKey); }
  else if (k === "ArrowUp") { e.preventDefault(); moveCursor(-1, e.shiftKey); }
  else if (k === "Home") { e.preventDefault(); state.anchor = null; moveCursor(0, false); }
  else if (k === "End") { e.preventDefault(); state.anchor = state.rows.length; moveCursor(-1, false); }
  else if (k === "Enter") { if (state.sel.size === 1) activate(nodeAt([...state.sel][0])); }
  else if (k === "Backspace") { if (state.query) navigate(state.cwd); else if (state.cwd) navigate(dirOf(state.cwd)); }
  else if (k === "Escape") { state.sel.clear(); updateSelectionClasses(); }
});

$("btn-open").onclick = pickAndOpen;
$("empty-open").onclick = pickAndOpen;
$("btn-compress").onclick = pickAndCompress;
$("empty-compress").onclick = pickAndCompress;
$("btn-extract-here").onclick = extractHere;
$("btn-extract-to").onclick = extractChoose;
$("btn-test").onclick = testArchive;
$("btn-delete").onclick = deleteSelected;
$("btn-rename").onclick = renameSelected;
$("btn-add").onclick = () => menuBelow($("btn-add"), [
  { label: "Add files…", run: () => addFilesPicker(false) },
  { label: "Add folder…", run: () => addFilesPicker(true) },
]);
$("btn-more").onclick = () => menuBelow($("btn-more"), toolsMenu());
$("btn-preview").onclick = () => togglePreview();
$("btn-settings").onclick = openSettings;
$("btn-up").onclick = () => (state.query ? navigate(state.cwd) : state.cwd && navigate(dirOf(state.cwd)));

// Drag & drop from Explorer.
T.webview.getCurrentWebview().onDragDropEvent(async ({ payload }) => {
  const veil = $("dropveil");
  if (payload.type === "enter" || payload.type === "over") {
    if (!state.busy && !document.querySelector("dialog[open]")) {
      setZipper(ZIP_DRAG);
      document.body.classList.add("dragging");
      $("dropveil-text").textContent = state.listing?.editable ? "Drop to add to this archive, or open an archive" : "Drop to open or compress";
      veil.hidden = false;
    }
    return;
  }
  veil.hidden = true;
  document.body.classList.remove("dragging");
  setZipper(ZIP_REST);
  if (payload.type !== "drop" || state.busy || document.querySelector("dialog[open]") || !payload.paths?.length) return;
  const paths = payload.paths;
  const archives = paths.filter((p) => ARCHIVE_EXT.test(p));

  if (paths.length === 1 && archives.length === 1) {
    const [, isDir] = await invoke("path_info", { path: paths[0] });
    if (!isDir) {
      try {
        await invoke("list_archive", { path: paths[0], password: null });
        return openArchive(paths[0]);
      } catch (e) {
        if (PW_ERR.has(e?.code)) return openArchive(paths[0]);
        if (e?.code !== "UNSUPPORTED") return toast(errText(e), { error: true });
      }
    }
  }
  if (paths.length > 1 && archives.length === paths.length && !state.listing?.editable) {
    const ok = await T.dialog.ask(`Extract ${paths.length} archives, each into its own folder?`, { title: "Extract archives", okLabel: "Extract all", cancelLabel: "Compress instead" });
    return ok ? extractMany(paths) : showCompress(paths);
  }
  if (state.listing?.editable) {
    const add = await T.dialog.ask(`Add ${plural(paths.length, "item")} to ${baseName(state.path)}${state.cwd ? ` / ${state.cwd}` : ""}?`, {
      title: "Add to archive", okLabel: "Add", cancelLabel: "New archive",
    });
    return add ? addToArchive(paths) : showCompress(paths);
  }
  showCompress(paths);
});

window.addEventListener("dragover", (e) => e.preventDefault());
window.addEventListener("drop", (e) => e.preventDefault());
window.addEventListener("contextmenu", (e) => { if (!e.target.closest("input, textarea, .pv-text, .pv-stats, .info, .comment")) e.preventDefault(); });

// ---------- window chrome (custom title bar) ----------

function initWindowChrome() {
  const win = T.window.getCurrentWindow();
  if (/Mac/i.test(navigator.platform)) document.body.classList.add("mac");
  $("tb-min").onclick = () => win.minimize();
  $("tb-max").onclick = () => win.toggleMaximize();
  $("tb-close").onclick = () => win.close();
  const sync = async () => {
    const max = await win.isMaximized().catch(() => false);
    $("tb-max").querySelector("use").setAttribute("href", max ? "#w-restore" : "#w-max");
    $("tb-max").title = max ? "Restore" : "Maximize";
  };
  win.onResized(sync);
  sync();
}

// ---------- dialogs: animate closing too ----------
// <dialog> closes instantly; route every close through a short exit animation.

const nativeClose = HTMLDialogElement.prototype.close;
HTMLDialogElement.prototype.close = function (value) {
  if (!this.open || this.classList.contains("closing") || matchMedia("(prefers-reduced-motion: reduce)").matches) {
    return nativeClose.call(this, value);
  }
  this.classList.add("closing");
  setTimeout(() => {
    this.classList.remove("closing");
    nativeClose.call(this, value);
  }, 150);
};
document.querySelectorAll("dialog").forEach((dlg) => {
  dlg.addEventListener("submit", (e) => {
    if (e.target.method !== "dialog") return;
    e.preventDefault();
    dlg.close(e.submitter?.value ?? "");
  });
  dlg.addEventListener("cancel", (e) => {
    if (dlg.id === "dlg-progress") return; // handled by its own Cancel
    e.preventDefault();
    dlg.close("cancel");
  });
});

// ---------- start screen zipper ----------

const ZIP_ROWS = 14;
const ZIP_REST = 6;
const ZIP_DRAG = 13;

function buildZipper() {
  const box = $("teeth");
  const frag = document.createDocumentFragment();
  const pitch = 14.5;
  for (let row = 0; row < ZIP_ROWS; row++) {
    for (const side of ["l", "r"]) {
      const t = document.createElement("div");
      t.className = `tooth ${side}`;
      t.style.top = `${row * pitch + (side === "r" ? pitch / 2 : 0)}px`;
      t.style.setProperty("--row", row);
      t.style.setProperty("--i", row);
      frag.append(t);
    }
  }
  box.replaceChildren(frag);
}

function setZipper(open) {
  const pouch = $("pouch");
  if (!pouch) return;
  pouch.style.setProperty("--o", open);
  pouch.querySelectorAll(".tooth").forEach((t) => t.classList.toggle("open", +t.style.getPropertyValue("--row") < open));
}

// ---------- start screen: archives on this PC ----------

const ROW_H = 48;
const HEAD_H = 36;
const lib = {
  items: [],          // { path, size, modified, name, dir, ext, kind, root, fresh }
  view: [],           // filtered + sorted
  drives: [],
  drive: null,        // selected drive root, null = all
  type: "all",
  sort: "size",
  query: "",
  sel: null,          // selected path
  scanning: false,
  scannedAt: 0,
  seconds: 0,
  fast: false,
  files: 0,
  shown: { files: 0, found: 0 },
};

function libKind(name) {
  const n = name.toLowerCase();
  if (/\.(rar|cbr)$/.test(n)) return "rar";
  if (/\.(zip|cbz)$/.test(n)) return "zip";
  if (/\.7z(\.001)?$/.test(n)) return "7z";
  return "other";
}

function libItem(f) {
  const name = baseName(f.path);
  const root = /^[A-Za-z]:\\/.test(f.path) ? f.path.slice(0, 3).toUpperCase() : "/";
  const ext = (/\.((tar\.)?[a-z0-9]{1,4})$/i.exec(name)?.[1] || "").toUpperCase();
  const dir = dirName(f.path);
  return { ...f, name, dir: /^[A-Za-z]:$/.test(dir) ? `${dir}\\` : dir, ext, kind: libKind(name), root };
}

function timeAgo(t) {
  if (!t) return "never";
  const s = Math.max(0, Date.now() / 1000 - t);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.round(s / 60)} min ago`;
  if (s < 86400) return `${Math.round(s / 3600)} h ago`;
  return `${Math.round(s / 86400)} days ago`;
}

const numFmt = new Intl.NumberFormat();

function libSummary() {
  const total = lib.items.reduce((a, f) => a + f.size, 0);
  if (lib.scanning) return `${numFmt.format(lib.items.length)} archives found so far`;
  if (!lib.scannedAt) return "Not scanned yet";
  const how = lib.seconds ? ` in ${lib.seconds < 10 ? lib.seconds.toFixed(1) : Math.round(lib.seconds)} s${lib.fast ? " (fast scan)" : ""}` : "";
  return `${numFmt.format(lib.items.length)} archives, ${fmtSize(total)} · scanned ${timeAgo(lib.scannedAt)}${how}`;
}

function libFilter() {
  const q = lib.query.toLowerCase();
  let v = lib.items.filter((f) =>
    (!lib.drive || f.root === lib.drive) &&
    (lib.type === "all" || f.kind === lib.type) &&
    (!q || f.path.toLowerCase().includes(q)));
  const cmp = {
    size: (a, b) => b.size - a.size,
    modified: (a, b) => b.modified - a.modified,
    name: (a, b) => a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: "base" }),
  }[lib.sort];
  lib.view = v.sort(cmp);
}

function renderHome() {
  const home = $("home");
  home.classList.toggle("has-items", lib.items.length > 0);
  home.classList.toggle("has-drives", lib.drives.length > 0);
  home.classList.toggle("scanning", lib.scanning);
  $("lib-summary").textContent = libSummary();
  $("lib-scan").hidden = !lib.scanning;
  $("lib-rescan").disabled = lib.scanning;
  if (!lib.items.length) {
    $("lib-empty-title").textContent = lib.scanning ? "Looking for archives…" : lib.scannedAt ? "No archives found on your drives" : "Open an archive or pack files";
    $("lib-empty-text").textContent = lib.scanning
      ? "Every drive is being searched for RAR, ZIP, 7Z and TAR files. They appear here as they are found."
      : "Drop a RAR, ZIP or 7Z here to look inside it. Drop files or folders to compress them.";
  }
  renderDrives();
  libFilter();
  renderLibList(true);
}

function renderDrives() {
  const row = $("drive-row");
  const counts = {};
  for (const f of lib.items) {
    const c = (counts[f.root] ||= { n: 0, size: 0 });
    c.n++;
    c.size += f.size;
  }
  const chips = [];
  lib.drives.forEach((d, i) => {
    const c = counts[d.root] || { n: 0, size: 0 };
    const b = document.createElement("button");
    b.className = `drive${lib.drive === d.root ? " on" : ""}${lib.scanning ? " busy" : ""}`;
    b.style.setProperty("--i", i);
    b.title = lib.drive === d.root ? "Show all drives" : `Show only ${d.root}`;
    b.append(svg(d.kind === "removable" ? "i-usb" : "i-drive"));
    b.append(Object.assign(document.createElement("span"), { className: "d-name", textContent: `${d.label || (d.kind === "removable" ? "USB drive" : "Local disk")} (${d.root.slice(0, 2)})` }));
    b.append(Object.assign(document.createElement("span"), { className: "d-meta", textContent: `${numFmt.format(c.n)} archives · ${fmtSize(c.size)}` }));
    const use = document.createElement("span");
    use.className = "d-use";
    const fill = document.createElement("i");
    fill.style.setProperty("--u", d.total ? ((d.total - d.free) / d.total).toFixed(3) : 0);
    use.append(fill);
    b.append(use);
    b.onclick = () => {
      lib.drive = lib.drive === d.root ? null : d.root;
      renderDrives();
      libFilter();
      renderLibList(true);
    };
    chips.push(b);
  });
  // Update in place when the set of drives is unchanged, so chips don't re-animate.
  if (row.children.length === chips.length) {
    chips.forEach((c, i) => {
      const old = row.children[i];
      old.className = c.className;
      old.title = c.title;
      old.querySelector(".d-meta").textContent = c.querySelector(".d-meta").textContent;
      old.onclick = c.onclick;
    });
  } else {
    row.replaceChildren(...chips);
  }
}

const KIND_ICON = { rar: "i-archive", zip: "i-archive", "7z": "i-archive", other: "i-archive" };

function renderLibList(reset = false) {
  const list = $("lib-list");
  if (!list.querySelector(".lib-head")) {
    const head = document.createElement("div");
    head.className = "lib-head";
    for (const t of ["", "Name", "Type", "Size", "Modified"]) head.append(Object.assign(document.createElement("span"), { textContent: t }));
    list.prepend(head);
  }
  $("lib-spacer").style.height = `${lib.view.length * ROW_H}px`;
  if (reset) list.querySelectorAll(".lib-row").forEach((r) => r.remove());
  const top = Math.max(0, list.scrollTop - HEAD_H);
  const first = Math.max(0, Math.floor(top / ROW_H) - 6);
  const last = Math.min(lib.view.length, Math.ceil((top + list.clientHeight) / ROW_H) + 6);
  const keep = new Map();
  list.querySelectorAll(".lib-row").forEach((r) => {
    const i = +r.dataset.i;
    if (i < first || i >= last || lib.view[i]?.path !== r.dataset.path) r.remove();
    else keep.set(i, r);
  });
  const frag = document.createDocumentFragment();
  for (let i = first; i < last; i++) {
    const f = lib.view[i];
    let r = keep.get(i);
    if (!r) {
      r = document.createElement("div");
      r.className = "lib-row";
      r.dataset.i = i;
      r.dataset.path = f.path;
      r.style.top = `${HEAD_H + i * ROW_H}px`;
      const ic = document.createElement("span");
      ic.className = "r-icon";
      ic.append(svg(KIND_ICON[f.kind]));
      const main = document.createElement("span");
      main.className = "r-main";
      main.append(
        Object.assign(document.createElement("div"), { className: "r-name", textContent: f.name }),
        Object.assign(document.createElement("div"), { className: "r-dir", textContent: `‎${f.dir}‎`, title: f.dir }),
      );
      r.append(
        ic, main,
        Object.assign(document.createElement("span"), { className: "r-type", textContent: f.ext }),
        Object.assign(document.createElement("span"), { className: "r-size", textContent: fmtSize(f.size) }),
        Object.assign(document.createElement("span"), { className: "r-date", textContent: fmtDate(f.modified) }),
      );
      if (f.fresh) {
        r.classList.add("fresh");
        r.style.animationDelay = `${Math.min(8, i - first) * 30}ms`;
      }
      frag.append(r);
    }
    r.classList.toggle("sel", f.path === lib.sel);
  }
  list.append(frag);
  for (const f of lib.view) f.fresh = false;
}

$("lib-list").addEventListener("scroll", () => requestAnimationFrame(() => renderLibList()));
window.addEventListener("resize", () => { if (!state.listing) renderLibList(); });

function libRowAt(e) {
  const r = e.target.closest(".lib-row");
  return r ? lib.view[+r.dataset.i] : null;
}
$("lib-list").addEventListener("mousedown", (e) => {
  const f = libRowAt(e);
  if (!f) return;
  lib.sel = f.path;
  $("lib-list").querySelectorAll(".lib-row").forEach((r) => r.classList.toggle("sel", r.dataset.path === lib.sel));
});
$("lib-list").addEventListener("dblclick", (e) => {
  const f = libRowAt(e);
  if (f) openArchive(f.path);
});
$("lib-list").addEventListener("keydown", (e) => {
  const i = lib.view.findIndex((f) => f.path === lib.sel);
  if (e.key === "Enter" && i >= 0) return openArchive(lib.view[i].path);
  if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
  e.preventDefault();
  const n = Math.max(0, Math.min(lib.view.length - 1, i + (e.key === "ArrowDown" ? 1 : -1)));
  lib.sel = lib.view[n]?.path ?? null;
  const list = $("lib-list");
  const y = HEAD_H + n * ROW_H;
  if (y < list.scrollTop + HEAD_H) list.scrollTop = y - HEAD_H;
  else if (y + ROW_H > list.scrollTop + list.clientHeight) list.scrollTop = y + ROW_H - list.clientHeight;
  renderLibList();
});
$("lib-list").addEventListener("contextmenu", (e) => {
  const f = libRowAt(e);
  if (!f) return;
  e.preventDefault();
  lib.sel = f.path;
  renderLibList();
  showMenu([
    { label: "Open", kbd: "Enter", run: () => openArchive(f.path) },
    { label: "Extract here", run: () => extractMany([f.path], true) },
    { label: "Show in folder", run: () => invoke("reveal", { path: f.path }) },
    "-",
    { label: "Copy path", run: () => navigator.clipboard.writeText(f.path) },
  ], e.clientX, e.clientY);
});

let libSearchTimer = null;
$("lib-search").addEventListener("input", () => {
  clearTimeout(libSearchTimer);
  libSearchTimer = setTimeout(() => { lib.query = $("lib-search").value.trim(); libFilter(); $("lib-list").scrollTop = 0; renderLibList(true); }, 100);
});
$("lib-type").addEventListener("click", (e) => {
  const b = e.target.closest("button[data-type]");
  if (!b) return;
  lib.type = b.dataset.type;
  $("lib-type").querySelectorAll("button").forEach((x) => x.classList.toggle("on", x === b));
  libFilter();
  $("lib-list").scrollTop = 0;
  renderLibList(true);
});
$("lib-sort").onchange = () => {
  lib.sort = $("lib-sort").value;
  prefs.set("libSort", lib.sort);
  libFilter();
  renderLibList(true);
};

/** Count up smoothly instead of jumping. */
function tweenScanText() {
  if (!lib.scanning) return;
  const s = lib.shown;
  s.files += Math.ceil((lib.files - s.files) / 6);
  s.found += Math.ceil((lib.items.length - s.found) / 6);
  $("lib-scan-text").textContent = `${numFmt.format(s.files)} files checked · ${numFmt.format(s.found)} archives found`;
  requestAnimationFrame(tweenScanText);
}

let libUnlisten = null;
let libRenderTimer = null;

async function startLibraryScan({ fast = false } = {}) {
  if (lib.scanning) return;
  lib.scanning = true;
  lib.drives = await invoke("list_drives").catch(() => lib.drives);
  const previous = lib.items;
  lib.items = [];
  lib.files = 0;
  lib.shown = { files: 0, found: 0 };
  renderHome();
  tweenScanText();
  if (!libUnlisten) {
    libUnlisten = await T.event.listen("library-batch", ({ payload }) => {
      if (!lib.scanning) return;
      lib.files = payload.files;
      if (payload.items.length) {
        for (const f of payload.items) lib.items.push({ ...libItem(f), fresh: true });
        // Re-sort at most every 400 ms while results pour in.
        if (!libRenderTimer) {
          libRenderTimer = setTimeout(() => {
            libRenderTimer = null;
            if (!state.listing) renderHome();
          }, 400);
        }
      }
    });
  }
  try {
    const result = fast ? await invoke("library_scan_fast") : await invoke("library_scan", { roots: [] });
    if (result) applyLibrary(result, true);
    else lib.items = previous;
  } catch (e) {
    lib.items = previous;
    if (e?.code === "CANCELLED") toast(fast ? "Fast scan cancelled. Windows needs admin rights to read the drives directly." : "Scan stopped.");
    else if (e?.code !== "BUSY") toast(errText(e), { error: true });
  } finally {
    lib.scanning = false;
    renderHome();
  }
}

function applyLibrary(l, fresh = false) {
  const seen = new Set(lib.items.map((f) => f.path));
  lib.items = l.items.map((f) => ({ ...libItem(f), fresh: fresh && !seen.has(f.path) }));
  lib.scannedAt = l.scanned_at;
  lib.seconds = l.seconds;
  lib.fast = !!l.fast;
}

$("lib-rescan").onclick = () => startLibraryScan();
$("lib-fast").onclick = () => startLibraryScan({ fast: true });
$("lib-stop").onclick = () => invoke("library_cancel");

async function initLibrary() {
  lib.sort = prefs.get("libSort", "size");
  $("lib-sort").value = lib.sort;
  lib.drives = await invoke("list_drives").catch(() => []);
  const cached = await invoke("library_load").catch(() => null);
  if (cached) applyLibrary(cached);
  renderHome();
  const stale = !cached || Date.now() / 1000 - cached.scanned_at > 24 * 3600;
  if (prefs.get("autoScan", true) && stale) startLibraryScan();
}

// ---------- startup ----------

(async () => {
  initWindowChrome();
  invoke("app_version").then((v) => { $("upd-version").textContent = `RAR Light ${v}`; }).catch(() => {});
  // Look for a new release a few seconds after start, then every 6 hours.
  setTimeout(() => checkForUpdates({ quiet: true }), 4000);
  setInterval(() => checkForUpdates({ quiet: true }), 6 * 60 * 60 * 1000);
  buildZipper();
  requestAnimationFrame(() => requestAnimationFrame(() => setZipper(ZIP_REST)));
  setTimeout(() => document.body.classList.remove("booting"), 900);
  togglePreview(prefs.get("preview", true));
  initLibrary();
  await loadSavedPasswords();
  render();

  const { mode, paths } = await invoke("launch_args");
  if (!paths.length) return;
  if (mode === "extract-here" || mode === "extract-to-folder") {
    const ok = await extractMany(paths, mode === "extract-to-folder");
    if (ok) T.window.getCurrentWindow().close();
    return;
  }
  if (mode === "extract-choose") {
    if (paths.length === 1) {
      if (await openArchive(paths[0])) extractChoose();
      return;
    }
    const dest = await T.dialog.open({ directory: true, title: `Extract ${paths.length} archives to`, defaultPath: dirName(paths[0]) });
    if (!dest) return;
    let ok = 0;
    for (const p of paths) {
      state.password = null;
      if (await extractTo(`${dest}${sep(dest)}${stem(baseName(p))}`, { path: p, reveal: false, quiet: true })) ok++;
    }
    toast(`Extracted ${ok} of ${plural(paths.length, "archive")} to ${dest}`, { action: ["Open folder", () => invoke("reveal", { path: dest })] });
    return;
  }
  if (mode === "compress") return showCompress(paths);
  if (mode === "compress-7z" || mode === "compress-zip") {
    const ok = await quickCompress(paths, mode === "compress-7z" ? "7z" : "zip");
    if (ok) setTimeout(() => T.window.getCurrentWindow().close(), 600);
    return;
  }
  if (paths.length === 1) {
    const [exists, isDir] = await invoke("path_info", { path: paths[0] });
    if (exists && !isDir) return openArchive(paths[0]);
  }
  showCompress(paths);
})();
