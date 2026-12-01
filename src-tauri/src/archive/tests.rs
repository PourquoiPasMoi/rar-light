//! Round-trip tests: build a small tree, compress it in every format,
//! list it, extract it and compare bytes. RAR is created with the installed
//! Rar.exe when present (skipped otherwise).

use super::create::{create, CreateOptions, OutFormat};

/// The app never needs WinRAR. Tests use an installed copy, when present,
/// only as an independent judge that our RAR output is valid.
fn winrar() -> Option<PathBuf> {
    let p = PathBuf::from(r"C:\Program Files\WinRAR\Rar.exe");
    p.is_file().then_some(p)
}

fn winrar_test(arc: &Path, password: Option<&str>) {
    let Some(rar) = winrar() else { return };
    let mut cmd = std::process::Command::new(rar);
    cmd.args(["t", "-y", "-idq"]);
    if let Some(pw) = password {
        cmd.arg(format!("-p{pw}"));
    }
    let out = cmd.arg(arc).stdin(std::process::Stdio::null()).output().unwrap();
    assert!(out.status.success(), "WinRAR rejects {}: {}{}", arc.display(),
        String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}
use super::util::Progress;
use super::*;
use std::fs;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join("rar-light-tests").join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn make_tree(root: &Path) -> PathBuf {
    let src = root.join("payload");
    fs::create_dir_all(src.join("sub/deeper")).unwrap();
    fs::create_dir_all(src.join("empty")).unwrap();
    fs::write(src.join("hello.txt"), b"hello world\n".repeat(1000)).unwrap();
    let mut x: u64 = 0x9E3779B97F4A7C15;
    let noise: Vec<u8> = (0..300_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8
        })
        .collect();
    fs::write(src.join("sub/noise.bin"), &noise).unwrap();
    fs::write(src.join("sub/deeper/ünïcode ✓.md"), "# hi\n").unwrap();
    fs::write(src.join("sub/zero.dat"), b"").unwrap();
    src
}

fn assert_same(a: &Path, b: &Path) {
    for e in walkdir::WalkDir::new(a) {
        let e = e.unwrap();
        let rel = e.path().strip_prefix(a).unwrap();
        let other = b.join(rel);
        if e.file_type().is_file() {
            assert_eq!(fs::read(e.path()).unwrap(), fs::read(&other).unwrap(), "content differs: {rel:?}");
        } else {
            assert!(other.is_dir(), "missing dir {rel:?}");
        }
    }
}

fn roundtrip(format: OutFormat, ext: &str, password: Option<&str>, expect: &str) {
    let root = tmp(&format!("{ext}-{}", password.is_some()));
    let src = make_tree(&root);
    let arc = root.join(format!("out.{ext}"));
    let p = Progress::silent();
    let mut co = CreateOptions::new(vec![src.clone()], arc.clone(), format, &p);
    co.password = password.map(String::from);
    create(&co)
    .unwrap_or_else(|e| panic!("create {ext}: {e:?}"));

    if password.is_some() && format != OutFormat::Zip {
        // Header-encrypted archives can't even be listed without a password.
        assert!(matches!(list(&arc, None), Err(ArcError { code: "PASSWORD_REQUIRED" | "BAD_PASSWORD", .. })));
    }
    let l = list(&arc, password).unwrap_or_else(|e| panic!("list {ext}: {e:?}"));
    assert_eq!(l.format, expect);
    let names: Vec<_> = l.entries.iter().map(|e| e.path.as_str()).collect();
    assert!(names.contains(&"payload/sub/noise.bin"), "{names:?}");
    assert!(names.contains(&"payload/sub/deeper/ünïcode ✓.md"), "{names:?}");

    if let Some(pw) = password {
        let out = root.join("bad");
        let r = extract(&arc, &ExtractOptions::new(out, &p));
        assert!(r.is_err(), "extract without password should fail");
        let _ = pw;
    }

    let out = root.join("x");
    let mut eo = ExtractOptions::new(out.clone(), &p);
    eo.password = password.map(String::from);
    let n = extract(&arc, &eo)
    .unwrap_or_else(|e| panic!("extract {ext}: {e:?}"));
    assert_eq!(n, 4, "{ext}: files written");
    assert_same(&src, &out.join("payload"));

    // Partial extraction of a subfolder, with prefix stripping.
    let part = root.join("part");
    let mut eo = ExtractOptions::new(part.clone(), &p);
    eo.selection = Selection::new(Some(vec!["payload/sub/deeper".into()]));
    eo.password = password.map(String::from);
    eo.strip_prefix = Some("payload/sub".into());
    extract(&arc, &eo)
    .unwrap();
    assert!(part.join("deeper/ünïcode ✓.md").is_file());
    assert!(!part.join("noise.bin").exists());

    test(&arc, password.map(String::from), &p).unwrap_or_else(|e| panic!("test {ext}: {e:?}"));
}

#[test]
fn zip_roundtrip() { roundtrip(OutFormat::Zip, "zip", None, "ZIP"); }
#[test]
fn zip_aes_roundtrip() { roundtrip(OutFormat::Zip, "zip", Some("s3cret"), "ZIP"); }
#[test]
fn sevenz_roundtrip() { roundtrip(OutFormat::SevenZ, "7z", None, "7Z"); }
#[test]
fn sevenz_aes_roundtrip() { roundtrip(OutFormat::SevenZ, "7z", Some("s3cret"), "7Z"); }
#[test]
fn tar_roundtrip() { roundtrip(OutFormat::Tar, "tar", None, "TAR"); }
#[test]
fn targz_roundtrip() { roundtrip(OutFormat::TarGz, "tar.gz", None, "TAR.GZ"); }
#[test]
fn tarbz2_roundtrip() { roundtrip(OutFormat::TarBz2, "tar.bz2", None, "TAR.BZ2"); }
#[test]
fn tarxz_roundtrip() { roundtrip(OutFormat::TarXz, "tar.xz", None, "TAR.XZ"); }
#[test]
fn tarzst_roundtrip() { roundtrip(OutFormat::TarZst, "tar.zst", None, "TAR.ZST"); }

#[test]
fn rar_roundtrip() {
    roundtrip(OutFormat::Rar, "rar", None, "RAR");
    winrar_test(&std::env::temp_dir().join("rar-light-tests/rar-false/out.rar"), None);
}

#[test]
fn rar_encrypted_roundtrip() {
    roundtrip(OutFormat::Rar, "rar", Some("s3cret"), "RAR");
    winrar_test(&std::env::temp_dir().join("rar-light-tests/rar-true/out.rar"), Some("s3cret"));
}

#[test]
fn single_gz() {
    let root = tmp("single-gz");
    let data = b"just one file ".repeat(5000);
    let gz = root.join("notes.txt.gz");
    let mut enc = flate2::write::GzEncoder::new(fs::File::create(&gz).unwrap(), flate2::Compression::default());
    std::io::Write::write_all(&mut enc, &data).unwrap();
    enc.finish().unwrap();
    let l = list(&gz, None).unwrap();
    assert_eq!(l.format, "GZ");
    assert_eq!(l.entries[0].path, "notes.txt");
    assert_eq!(l.entries[0].size, Some(data.len() as u64));
    let p = Progress::silent();
    extract(&gz, &ExtractOptions::new(root.join("x"), &p)).unwrap();
    assert_eq!(fs::read(root.join("x/notes.txt")).unwrap(), data);
}

#[test]
fn zip_slip_is_blocked() {
    let root = tmp("slip");
    let arc = root.join("evil.zip");
    let mut w = zip::ZipWriter::new(fs::File::create(&arc).unwrap());
    w.start_file("../../escaped.txt", zip::write::SimpleFileOptions::default()).unwrap();
    std::io::Write::write_all(&mut w, b"pwned").unwrap();
    w.finish().unwrap();
    let p = Progress::silent();
    let out = root.join("out");
    extract(&arc, &ExtractOptions::new(out.clone(), &p)).unwrap();
    assert!(!root.join("escaped.txt").exists());
    assert!(!root.parent().unwrap().join("escaped.txt").exists());
}

// ---------- round 2: preview, passwords, editing, convert, volumes ----------

fn build(format: OutFormat, ext: &str, tag: &str, password: Option<&str>) -> (PathBuf, PathBuf, PathBuf) {
    let root = tmp(&format!("{tag}-{ext}"));
    let src = make_tree(&root);
    let arc = root.join(format!("out.{ext}"));
    let p = Progress::silent();
    let mut co = CreateOptions::new(vec![src.clone()], arc.clone(), format, &p);
    co.password = password.map(String::from);
    create(&co).unwrap_or_else(|e| panic!("create {ext}: {e:?}"));
    (root, src, arc)
}

fn all_formats() -> Vec<(OutFormat, &'static str)> {
    let mut v = vec![
        (OutFormat::Zip, "zip"),
        (OutFormat::SevenZ, "7z"),
        (OutFormat::Tar, "tar"),
        (OutFormat::TarGz, "tar.gz"),
        (OutFormat::TarXz, "tar.xz"),
        (OutFormat::TarZst, "tar.zst"),
    ];
    v.push((OutFormat::Rar, "rar"));
    v
}

#[test]
fn preview_reads_one_entry_everywhere() {
    for (f, ext) in all_formats() {
        let (_root, src, arc) = build(f, ext, "preview", None);
        let p = Progress::silent();
        let full = read_entry(&arc, "payload/hello.txt", None, 1 << 20, &p).unwrap();
        assert_eq!(full, fs::read(src.join("hello.txt")).unwrap(), "{ext}");
        let head = read_entry(&arc, "payload/sub/noise.bin", None, 100, &p).unwrap();
        assert_eq!(head, fs::read(src.join("sub/noise.bin")).unwrap()[..100], "{ext} truncated");
        let empty = read_entry(&arc, "payload/sub/zero.dat", None, 100, &p).unwrap();
        assert!(empty.is_empty(), "{ext}");
    }
}

#[test]
fn verify_password_accepts_right_rejects_wrong() {
    let cases = vec![(OutFormat::Zip, "zip"), (OutFormat::SevenZ, "7z"), (OutFormat::Rar, "rar")];
    for (f, ext) in cases {
        let (_r, src, arc) = build(f, ext, "verify", Some("right"));
        let p = Progress::silent();
        assert!(verify_password(&arc, "right", &p).unwrap(), "{ext} right");
        assert!(!verify_password(&arc, "wrong", &p).unwrap(), "{ext} wrong");
        let data = read_entry(&arc, "payload/hello.txt", Some("right".into()), 1 << 20, &p).unwrap();
        assert_eq!(data, fs::read(src.join("hello.txt")).unwrap());
    }
}

#[test]
fn modify_add_delete_rename_everywhere() {
    use super::modify::{modify, ModifyOptions};
    for (f, ext) in all_formats() {
        let (root, _src, arc) = build(f, ext, "modify", None);
        let extra = root.join("extra.txt");
        fs::write(&extra, b"added later").unwrap();
        let p = Progress::silent();
        modify(&ModifyOptions {
            path: arc.clone(),
            password: None,
            add: vec![extra.clone()],
            add_prefix: "payload/sub".into(),
            delete: vec!["payload/sub/noise.bin".into()],
            renames: vec![("payload/sub/deeper".into(), "payload/sub/renamed".into())],
            progress: &p,
        })
        .unwrap_or_else(|e| panic!("modify {ext}: {e:?}"));
        let names: Vec<String> = list(&arc, None).unwrap().entries.into_iter().map(|e| e.path).collect();
        assert!(names.contains(&"payload/sub/extra.txt".to_string()), "{ext}: {names:?}");
        assert!(!names.iter().any(|n| n.ends_with("noise.bin")), "{ext}: {names:?}");
        assert!(names.contains(&"payload/sub/renamed/ünïcode ✓.md".to_string()), "{ext}: {names:?}");
        assert!(!names.iter().any(|n| n.contains("deeper")), "{ext}: {names:?}");
        assert!(names.contains(&"payload/hello.txt".to_string()), "{ext}: {names:?}");
        assert_eq!(read_entry(&arc, "payload/sub/extra.txt", None, 100, &p).unwrap(), b"added later");
        test(&arc, None, &p).unwrap_or_else(|e| panic!("test after modify {ext}: {e:?}"));
    }
}

#[test]
fn modify_encrypted_7z_keeps_password() {
    use super::modify::{modify, ModifyOptions};
    let (_root, _src, arc) = build(OutFormat::SevenZ, "7z", "modenc", Some("pw"));
    let p = Progress::silent();
    modify(&ModifyOptions {
        path: arc.clone(),
        password: Some("pw".into()),
        add: vec![],
        add_prefix: String::new(),
        delete: vec!["payload/hello.txt".into()],
        renames: vec![],
        progress: &p,
    })
    .unwrap();
    assert!(list(&arc, None).is_err(), "still header-encrypted");
    assert!(verify_password(&arc, "pw", &p).unwrap());
}

#[test]
fn convert_zip_to_encrypted_7z() {
    use super::modify::convert;
    let (root, src, zip) = build(OutFormat::Zip, "zip", "convert", None);
    let p = Progress::silent();
    let dest = root.join("converted.7z");
    let mut co = CreateOptions::new(vec![], dest.clone(), OutFormat::SevenZ, &p);
    co.password = Some("new".into());
    convert(&zip, None, &co).unwrap();
    assert!(matches!(list(&dest, None), Err(ArcError { code: "PASSWORD_REQUIRED" | "BAD_PASSWORD", .. })));
    let out = root.join("cx");
    let mut eo = ExtractOptions::new(out.clone(), &p);
    eo.password = Some("new".into());
    extract(&dest, &eo).unwrap();
    assert_same(&src, &out.join("payload"));
}

#[test]
fn split_volumes_roundtrip() {
    for (f, ext) in [(OutFormat::SevenZ, "7z"), (OutFormat::Zip, "zip"), (OutFormat::TarGz, "tar.gz")] {
        let root = tmp(&format!("split-{ext}"));
        let src = make_tree(&root);
        let dest = root.join(format!("vol.{ext}"));
        let p = Progress::silent();
        let mut co = CreateOptions::new(vec![src.clone()], dest.clone(), f, &p);
        co.level = 0;
        co.split_size = Some(40_000);
        create(&co).unwrap();
        let first = PathBuf::from(format!("{}.001", dest.display()));
        assert!(PathBuf::from(format!("{}.003", dest.display())).exists(), "{ext}: expected 3+ parts");
        let l = list(&first, None).unwrap_or_else(|e| panic!("list split {ext}: {e:?}"));
        assert!(l.volumes >= 3);
        let out = root.join("x");
        extract(&first, &ExtractOptions::new(out.clone(), &p)).unwrap();
        assert_same(&src, &out.join("payload"));
    }
}

#[test]
fn rar_comment_and_volumes() {
    let root = tmp("rar-extras");
    let src = make_tree(&root);
    let p = Progress::silent();

    for (tag, pw) in [("plain", None), ("enc", Some("pw"))] {
        let dest = root.join(format!("c-{tag}.rar"));
        let mut co = CreateOptions::new(vec![src.clone()], dest.clone(), OutFormat::Rar, &p);
        co.comment = Some("Hello comment ✓\nline 2".into());
        co.password = pw.map(String::from);
        create(&co).unwrap();
        let l = list(&dest, pw).unwrap();
        assert_eq!(l.comment.as_deref(), Some("Hello comment ✓\nline 2"), "{tag}");
        winrar_test(&dest, pw);

        let vdest = root.join(format!("v-{tag}.rar"));
        let mut co = CreateOptions::new(vec![src.clone()], vdest, OutFormat::Rar, &p);
        co.split_size = Some(70_000);
        co.password = pw.map(String::from);
        create(&co).unwrap();
        let first = root.join(format!("v-{tag}.part1.rar"));
        assert!(first.exists(), "{tag}: first volume");
        assert!(root.join(format!("v-{tag}.part4.rar")).exists(), "{tag}: 4+ volumes");
        let l = list(&first, pw).unwrap();
        assert!(l.volumes >= 4, "{tag}: {}", l.volumes);
        let out = root.join(format!("vx-{tag}"));
        let mut eo = ExtractOptions::new(out.clone(), &p);
        eo.password = pw.map(String::from);
        extract(&first, &eo).unwrap_or_else(|e| panic!("{tag}: {e:?}"));
        assert_same(&src, &out.join("payload"));
        winrar_test(&first, pw);
    }
}

#[test]
fn rar_data_only_encryption_keeps_names_visible() {
    let root = tmp("rar-dataenc");
    let src = make_tree(&root);
    let p = Progress::silent();
    let dest = root.join("d.rar");
    let mut co = CreateOptions::new(vec![src.clone()], dest.clone(), OutFormat::Rar, &p);
    co.password = Some("pw".into());
    co.encrypt_names = false;
    create(&co).unwrap();
    let l = list(&dest, None).unwrap();
    assert!(l.entries.iter().any(|e| e.path == "payload/hello.txt" && e.encrypted));
    assert!(verify_password(&dest, "pw", &p).unwrap());
    assert!(!verify_password(&dest, "nope", &p).unwrap());
    winrar_test(&dest, Some("pw"));
}

/// Archives made by real WinRAR (compressed) must survive our raw-copy edit
/// with their compressed data untouched.
#[test]
fn edit_winrar_made_archive_keeps_compression() {
    let Some(rar) = winrar() else { return };
    use super::modify::{modify, ModifyOptions};
    let root = tmp("rar-edit-winrar");
    let src = make_tree(&root);
    for (tag, args) in [("plain", vec![]), ("enc", vec!["-psecret"]), ("hdr", vec!["-hpsecret"])] {
        let arc = root.join(format!("w-{tag}.rar"));
        let st = std::process::Command::new(&rar)
            .args(["a", "-y", "-idq", "-ep1", "-m3", "-ma5"]).args(&args).arg(&arc).arg(&src)
            .status().unwrap();
        assert!(st.success());
        let pw = (tag != "plain").then(|| "secret".to_string());
        let before = fs::metadata(&arc).unwrap().len();
        let extra = root.join("extra.txt");
        fs::write(&extra, b"added later").unwrap();
        let p = Progress::silent();
        modify(&ModifyOptions {
            path: arc.clone(),
            password: pw.clone(),
            add: vec![extra],
            add_prefix: "payload".into(),
            delete: vec!["payload/sub/zero.dat".into()],
            renames: vec![("payload/hello.txt".into(), "payload/hi.txt".into())],
            progress: &p,
        })
        .unwrap_or_else(|e| panic!("{tag}: {e:?}"));
        let after = fs::metadata(&arc).unwrap().len();
        assert!(after < before + 4096, "{tag}: compression lost ({before} -> {after})");
        let names: Vec<String> = list(&arc, pw.as_deref()).unwrap().entries.into_iter().map(|e| e.path).collect();
        assert!(names.contains(&"payload/hi.txt".to_string()), "{tag}: {names:?}");
        assert!(names.contains(&"payload/extra.txt".to_string()), "{tag}: {names:?}");
        assert!(!names.iter().any(|n| n.ends_with("zero.dat")), "{tag}: {names:?}");
        assert_eq!(read_entry(&arc, "payload/hi.txt", pw.clone(), 1 << 20, &p).unwrap(), fs::read(src.join("hello.txt")).unwrap());
        assert_eq!(read_entry(&arc, "payload/extra.txt", pw.clone(), 100, &p).unwrap(), b"added later");
        if tag == "hdr" {
            assert!(list(&arc, None).is_err(), "names must stay encrypted");
        }
        test(&arc, pw.clone(), &p).unwrap_or_else(|e| panic!("{tag}: {e:?}"));
        winrar_test(&arc, pw.as_deref());
    }
}

#[test]
fn overwrite_modes_and_flatten() {
    let (root, _src, arc) = build(OutFormat::Zip, "zip", "ovr", None);
    let p = Progress::silent();
    let out = root.join("o");
    fs::create_dir_all(out.join("payload")).unwrap();
    fs::write(out.join("payload/hello.txt"), b"mine").unwrap();
    let mut eo = ExtractOptions::new(out.clone(), &p);
    eo.overwrite = Overwrite::Skip;
    extract(&arc, &eo).unwrap();
    assert_eq!(fs::read(out.join("payload/hello.txt")).unwrap(), b"mine");
    eo.overwrite = Overwrite::Rename;
    extract(&arc, &eo).unwrap();
    assert!(out.join("payload/hello (1).txt").exists());
    let flat = root.join("flat");
    let mut eo = ExtractOptions::new(flat.clone(), &p);
    eo.flatten = true;
    extract(&arc, &eo).unwrap();
    assert!(flat.join("noise.bin").exists() && flat.join("ünïcode ✓.md").exists());
}

#[test]
fn rar_single_file_does_not_sweep_subfolders() {
    let root = tmp("rar-mask");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("note.txt"), b"top").unwrap();
    fs::write(root.join("sub/note.txt"), b"nested").unwrap();
    fs::write(root.join("other.txt"), b"other").unwrap();
    let p = Progress::silent();
    let arc = root.join("one.rar");
    create(&CreateOptions::new(vec![root.join("note.txt")], arc.clone(), OutFormat::Rar, &p)).unwrap();
    let names: Vec<String> = list(&arc, None).unwrap().entries.into_iter().map(|e| e.path).collect();
    assert_eq!(names, vec!["note.txt".to_string()]);

    use super::modify::{modify, ModifyOptions};
    modify(&ModifyOptions {
        path: arc.clone(), password: None, add: vec![root.join("other.txt")], add_prefix: String::new(),
        delete: vec![], renames: vec![], progress: &p,
    }).unwrap();
    let mut names: Vec<String> = list(&arc, None).unwrap().entries.into_iter().map(|e| e.path).collect();
    names.sort();
    assert_eq!(names, vec!["note.txt".to_string(), "other.txt".to_string()]);
}

#[test]
fn edit_solid_winrar_archive_rebuilds() {
    let Some(rar) = winrar() else { return };
    use super::modify::{modify, ModifyOptions};
    let root = tmp("rar-edit-solid");
    let src = make_tree(&root);
    let arc = root.join("s.rar");
    assert!(std::process::Command::new(&rar)
        .args(["a", "-y", "-idq", "-ep1", "-m3", "-s", "-hpsecret"]).arg(&arc).arg(&src)
        .status().unwrap().success());
    let p = Progress::silent();
    let l = list(&arc, Some("secret")).unwrap();
    assert!(l.edit_rebuilds && l.editable);
    modify(&ModifyOptions {
        path: arc.clone(), password: Some("secret".into()), add: vec![], add_prefix: String::new(),
        delete: vec!["payload/sub/noise.bin".into()], renames: vec![], progress: &p,
    }).unwrap();
    let l = list(&arc, Some("secret")).unwrap();
    assert!(!l.entries.iter().any(|e| e.path.ends_with("noise.bin")));
    assert!(list(&arc, None).is_err(), "names still encrypted after rebuild");
    winrar_test(&arc, Some("secret"));
}
