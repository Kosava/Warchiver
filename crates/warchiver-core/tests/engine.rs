use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use warchiver_core::batch::{self, BatchMode};
use warchiver_core::create::{create, CreateOptions};
use warchiver_core::extract::{extract, verify};
use warchiver_core::*;

// ---- helpers: hand-craft hostile archives -------------------------------------------
fn raw_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let f = fs::File::create(path).unwrap();
    let mut zw = zip::ZipWriter::new(f);
    for (n, d) in entries {
        zw.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
        zw.write_all(d).unwrap();
    }
    zw.finish().unwrap();
}

fn tar_with(path: &Path, items: &[(&str, tar::EntryType, &str, &[u8])]) {
    let f = fs::File::create(path).unwrap();
    let mut b = tar::Builder::new(f);
    for (name, ty, link, data) in items {
        let mut h = tar::Header::new_gnu();
        {
            // write the name raw: `set_path` would (rightly) refuse `..`
            let g = h.as_gnu_mut().unwrap();
            g.name[..name.len()].copy_from_slice(name.as_bytes());
            if !link.is_empty() {
                g.linkname[..link.len()].copy_from_slice(link.as_bytes());
            }
        }
        h.set_entry_type(*ty);
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append(&h, *data).unwrap();
    }
    b.finish().unwrap();
}

fn run(a: &Path, dest: &Path, o: &ExtractOptions) -> Result<ExtractSummary> {
    extract(a, dest, &Selection::All, o, &NullSink, &CancelToken::new())
}
fn plain() -> ExtractOptions {
    ExtractOptions { subfolder: SubfolderMode::Never, ..Default::default() }
}
fn all_files(root: &Path) -> Vec<String> {
    fn walk(d: &Path, base: &Path, out: &mut Vec<String>) {
        for e in fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            out.push(p.strip_prefix(base).unwrap().to_string_lossy().into_owned());
            if p.is_dir() && !fs::symlink_metadata(&p).unwrap().file_type().is_symlink() {
                walk(&p, base, out);
            }
        }
    }
    let mut v = vec![];
    walk(root, root, &mut v);
    v.sort();
    v
}

// ---- zip slip -----------------------------------------------------------------------
#[test]
fn zip_slip_is_blocked_and_nothing_escapes() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().join("evil.zip");
    raw_zip(&a, &[("ok.txt", b"fine"), ("../escaped.txt", b"pwned")]);
    let dest = d.path().join("out");
    let err = run(&a, &dest, &plain()).unwrap_err();
    assert!(matches!(err, Error::UnsafePath { .. }), "{err}");
    assert!(!d.path().join("escaped.txt").exists());
    // rollback removed the half-extracted output as well
    assert!(!dest.exists() || all_files(&dest).is_empty());
}

#[test]
fn skip_mode_extracts_safe_members_and_reports_the_rest() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().join("evil.zip");
    raw_zip(&a, &[("/etc/cron.d/x", b"1"), ("C:\\Windows\\x", b"2"), ("..\\y", b"3"), ("good/a.txt", b"ok")]);
    let o = ExtractOptions { skip_unsafe_entries: true, ..plain() };
    let s = run(&a, &d.path().join("out"), &o).unwrap();
    assert_eq!(s.skipped.len(), 3);
    assert_eq!(all_files(&d.path().join("out")), ["good", "good/a.txt"]);
}

// ---- symlink / hardlink attacks -------------------------------------------------------
#[test]
fn symlinks_skipped_by_default_hardlinks_never_created() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().join("l.tar");
    tar_with(&a, &[
        ("link", tar::EntryType::Symlink, "/etc", b""),
        ("hard", tar::EntryType::Link, "/etc/passwd", b""),
        ("f.txt", tar::EntryType::Regular, "", b"hi"),
    ]);
    let s = run(&a, &d.path().join("out"), &plain()).unwrap();
    assert_eq!(all_files(&d.path().join("out")), ["f.txt"]);
    assert_eq!(s.skipped.len(), 2);
}

#[test]
fn escaping_symlink_refused_even_when_links_enabled() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().join("l.tar");
    tar_with(&a, &[
        ("abs", tar::EntryType::Symlink, "/etc", b""),
        ("up", tar::EntryType::Symlink, "../../..", b""),
        ("fine", tar::EntryType::Symlink, "target.txt", b""),
        ("target.txt", tar::EntryType::Regular, "", b"x"),
    ]);
    let o = ExtractOptions { symlinks: SymlinkPolicy::WithinRoot, ..plain() };
    let s = run(&a, &d.path().join("out"), &o).unwrap();
    assert_eq!(all_files(&d.path().join("out")), ["fine", "target.txt"]);
    assert_eq!(s.skipped.len(), 2);
}

#[test]
fn write_through_a_symlink_is_refused() {
    // classic two-step attack: safe-looking link to a directory, then a file "through" it
    let d = tempfile::tempdir().unwrap();
    let outside = d.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let a = d.path().join("l.tar");
    tar_with(&a, &[
        ("sub", tar::EntryType::Directory, "", b""),
        ("sub/ln", tar::EntryType::Symlink, "..", b""),
        ("sub/ln/x", tar::EntryType::Regular, "", b"pwned"),
    ]);
    let dest = d.path().join("out");
    let o = ExtractOptions { symlinks: SymlinkPolicy::WithinRoot, ..plain() };
    let err = run(&a, &dest, &o).unwrap_err();
    assert!(matches!(err, Error::UnsafePath { .. }), "{err}");
    assert!(fs::read_dir(&outside).unwrap().next().is_none());
    assert!(!dest.join("x").exists());
}

#[test]
fn preexisting_symlink_in_destination_is_not_followed() {
    let d = tempfile::tempdir().unwrap();
    let outside = d.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let dest = d.path().join("out");
    fs::create_dir(&dest).unwrap();
    std::os::unix::fs::symlink(&outside, dest.join("trap")).unwrap();
    let a = d.path().join("a.zip");
    raw_zip(&a, &[("trap/pwn.txt", b"x")]);
    assert!(run(&a, &dest, &plain()).is_err());
    assert!(fs::read_dir(&outside).unwrap().next().is_none());
}

// ---- bombs, cancel, corruption -------------------------------------------------------
#[test]
fn zip_bomb_hits_limits() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().join("bomb.zip");
    let f = fs::File::create(&a).unwrap();
    let mut zw = zip::ZipWriter::new(f);
    zw.start_file("zeros", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
    let chunk = vec![0u8; 1 << 20];
    for _ in 0..32 {
        zw.write_all(&chunk).unwrap();
    }
    zw.finish().unwrap();
    let dest = d.path().join("out");
    // 1) absolute size cap
    let o = ExtractOptions { limits: Limits { max_total_bytes: 4 << 20, ..Limits::default() }, ..plain() };
    assert!(matches!(run(&a, &dest, &o), Err(Error::LimitExceeded(_))));
    // 2) ratio cap (32 MiB of zeros deflate to ~32 KiB => ratio ~1000)
    let o = ExtractOptions { limits: Limits { ratio_min_bytes: 1 << 20, max_ratio: 50, ..Limits::default() }, ..plain() };
    assert!(matches!(run(&a, &dest, &o), Err(Error::LimitExceeded(_))));
    // 3) entry-count cap
    let many = d.path().join("many.zip");
    raw_zip(&many, &[("a", b""), ("b", b""), ("c", b"")]);
    let o = ExtractOptions { limits: Limits { max_entries: 2, ..Limits::default() }, ..plain() };
    assert!(matches!(run(&many, &dest, &o), Err(Error::LimitExceeded(_))));
    assert!(!dest.exists() || all_files(&dest).is_empty(), "no leftovers after limit abort");
}

#[test]
fn cancellation_leaves_nothing_behind() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().join("a.zip");
    raw_zip(&a, &[("x/1", b"1"), ("x/2", b"2")]);
    let c = CancelToken::new();
    c.cancel();
    let dest = d.path().join("out");
    let r = extract(&a, &dest, &Selection::All, &plain(), &NullSink, &c);
    assert!(matches!(r, Err(Error::Cancelled)));
    assert!(!dest.exists());
}

#[test]
fn corrupt_and_garbage_input_errors_never_panic() {
    let d = tempfile::tempdir().unwrap();
    let dest = d.path().join("out");
    let junk = d.path().join("junk.zip");
    fs::write(&junk, b"definitely not an archive at all").unwrap();
    assert!(matches!(run(&junk, &dest, &plain()), Err(Error::Unsupported(_))));
    // truncated real archives, every format
    for (i, fmt) in [ArchiveFormat::Zip, ArchiveFormat::TarGz, ArchiveFormat::TarXz, ArchiveFormat::TarZst, ArchiveFormat::TarBz2].into_iter().enumerate() {
        let src = d.path().join(format!("in{i}.txt"));
        fs::write(&src, vec![b'a'; 200_000]).unwrap();
        let arc = d.path().join(format!("t{i}.{}", fmt.extension()));
        create(&arc, &[src], &CreateOptions { format: fmt, ..Default::default() }, &NullSink, &CancelToken::new()).unwrap();
        let bytes = fs::read(&arc).unwrap();
        fs::write(&arc, &bytes[..bytes.len() / 2]).unwrap();
        assert!(run(&arc, &d.path().join(format!("o{i}")), &plain()).is_err(), "{fmt:?}");
    }
}

// ---- roundtrip every creatable format ------------------------------------------------
#[test]
fn roundtrip_all_formats_with_list_verify_and_selection() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("proj");
    fs::create_dir_all(src.join("sub/deep")).unwrap();
    fs::write(src.join("a.txt"), b"alpha").unwrap();
    fs::write(src.join("sub/b.txt"), b"bravo").unwrap();
    fs::write(src.join("sub/deep/c.bin"), vec![7u8; 100_000]).unwrap();
    fs::write(src.join(".hidden"), b"h").unwrap();
    std::os::unix::fs::symlink("a.txt", src.join("lnk")).unwrap();
    for fmt in [ArchiveFormat::Zip, ArchiveFormat::Tar, ArchiveFormat::TarGz, ArchiveFormat::TarBz2, ArchiveFormat::TarXz, ArchiveFormat::TarZst] {
        let arc = d.path().join(format!("rt.{}", fmt.extension()));
        let sum = create(&arc, &[src.clone()], &CreateOptions { format: fmt, include_hidden: false, ..Default::default() }, &NullSink, &CancelToken::new()).unwrap();
        assert_eq!(sum.files, 3, "{fmt:?}");
        assert_eq!(list::detect_format(&arc).unwrap(), fmt);
        let entries = list(&arc, &ListOptions::default(), &CancelToken::new()).unwrap();
        assert!(entries.iter().any(|e| e.path.trim_end_matches('/') == "proj/sub/b.txt"), "{fmt:?}");
        assert!(!entries.iter().any(|e| e.path.contains(".hidden")));
        verify(&arc, None, &Limits::default(), &NullSink, &CancelToken::new()).unwrap();

        let out = d.path().join(format!("out-{}", fmt.extension()));
        let o = ExtractOptions { symlinks: SymlinkPolicy::WithinRoot, ..plain() };
        run(&arc, &out, &o).unwrap();
        assert_eq!(fs::read(out.join("proj/sub/b.txt")).unwrap(), b"bravo");
        assert_eq!(fs::read(out.join("proj/sub/deep/c.bin")).unwrap().len(), 100_000);
        assert_eq!(fs::read_link(out.join("proj/lnk")).unwrap(), PathBuf::from("a.txt"));
        assert!(fs::read_dir(out.join("proj")).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".warchiver")), "temp files cleaned");

        // partial extraction of one subtree
        let part = d.path().join(format!("part-{}", fmt.extension()));
        extract(&arc, &part, &Selection::paths(["proj/sub"]), &plain(), &NullSink, &CancelToken::new()).unwrap();
        assert_eq!(all_files(&part), ["proj", "proj/sub", "proj/sub/b.txt", "proj/sub/deep", "proj/sub/deep/c.bin"]);
    }
}

#[test]
fn overwrite_policies() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().join("a.zip");
    raw_zip(&a, &[("f.txt", b"new")]);
    let dest = d.path().join("out");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("f.txt"), b"old").unwrap();
    run(&a, &dest, &ExtractOptions { overwrite: OverwritePolicy::Rename, ..plain() }).unwrap();
    assert_eq!(fs::read(dest.join("f.txt")).unwrap(), b"old");
    assert_eq!(fs::read(dest.join("f (1).txt")).unwrap(), b"new");
    let s = run(&a, &dest, &ExtractOptions { overwrite: OverwritePolicy::Skip, ..plain() }).unwrap();
    assert_eq!(s.skipped.len(), 1);
    assert!(run(&a, &dest, &ExtractOptions { overwrite: OverwritePolicy::Error, ..plain() }).is_err());
    run(&a, &dest, &ExtractOptions { overwrite: OverwritePolicy::Overwrite, ..plain() }).unwrap();
    assert_eq!(fs::read(dest.join("f.txt")).unwrap(), b"new");
}

#[test]
fn smart_subfolder_and_single_file_streams() {
    let d = tempfile::tempdir().unwrap();
    let multi = d.path().join("multi.zip");
    raw_zip(&multi, &[("a.txt", b"1"), ("b.txt", b"2")]);
    let one = d.path().join("one.zip");
    raw_zip(&one, &[("top/a.txt", b"1"), ("top/b.txt", b"2")]);
    let o = ExtractOptions::default(); // IfMultipleRoots
    run(&multi, &d.path().join("o1"), &o).unwrap();
    run(&one, &d.path().join("o2"), &o).unwrap();
    assert_eq!(all_files(&d.path().join("o1")), ["multi", "multi/a.txt", "multi/b.txt"]);
    assert_eq!(all_files(&d.path().join("o2")), ["top", "top/a.txt", "top/b.txt"]);
    // bare .gz → file named after the archive
    let gz = d.path().join("notes.txt.gz");
    let mut e = flate2::write::GzEncoder::new(fs::File::create(&gz).unwrap(), flate2::Compression::default());
    e.write_all(b"hello gz").unwrap();
    e.finish().unwrap();
    assert_eq!(list::detect_format(&gz).unwrap(), ArchiveFormat::Gz);
    run(&gz, &d.path().join("o3"), &plain()).unwrap();
    assert_eq!(fs::read(d.path().join("o3/notes.txt")).unwrap(), b"hello gz");
}

// ---- multipart + batch ---------------------------------------------------------------
fn split_file(src: &Path, dir: &Path, name: &str, n: usize, pat: impl Fn(&str, usize) -> String) -> Vec<PathBuf> {
    let bytes = fs::read(src).unwrap();
    let sz = bytes.len().div_ceil(n);
    bytes.chunks(sz).enumerate().map(|(i, c)| {
        let p = dir.join(pat(name, i + 1));
        fs::write(&p, c).unwrap();
        p
    }).collect()
}

#[test]
fn split_tar_gz_extracts_as_one_set_from_any_volume() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("data");
    fs::create_dir(&src).unwrap();
    let blob: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    fs::write(src.join("blob.bin"), &blob).unwrap();
    let whole = d.path().join("whole.tar.gz");
    create(&whole, &[src], &CreateOptions { format: ArchiveFormat::TarGz, ..Default::default() }, &NullSink, &CancelToken::new()).unwrap();
    let vol = d.path().join("vol");
    fs::create_dir(&vol).unwrap();
    let parts = split_file(&whole, &vol, "big.tar.gz", 3, |n, i| format!("{n}.part{i:02}"));
    assert_eq!(parts.len(), 3);

    // pass *the middle volume*: whole set is found, validated and extracted
    run(&parts[1], &d.path().join("ok"), &plain()).unwrap();
    assert_eq!(fs::read(d.path().join("ok/data/blob.bin")).unwrap(), blob);

    // a missing volume is a clear error, not corrupt output
    fs::remove_file(&parts[1]).unwrap();
    match run(&parts[0], &d.path().join("bad"), &plain()) {
        Err(Error::MissingPart(m)) => assert!(m.contains("part02"), "{m}"),
        other => panic!("expected MissingPart, got {other:?}"),
    }
}

#[test]
fn sevenz_roundtrip_and_numeric_split() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("s");
    fs::create_dir_all(src.join("d")).unwrap();
    fs::write(src.join("d/x.txt"), b"seven").unwrap();
    fs::write(src.join("y.txt"), vec![9u8; 50_000]).unwrap();
    let arc = d.path().join("t.7z");
    sevenz_rust2::compress_to_path(&src, &arc).unwrap();
    assert_eq!(list::detect_format(&arc).unwrap(), ArchiveFormat::SevenZ);
    let names: Vec<_> = list(&arc, &ListOptions::default(), &CancelToken::new()).unwrap().into_iter().map(|e| e.path).collect();
    assert!(names.iter().any(|n| n.ends_with("x.txt")), "{names:?}");
    run(&arc, &d.path().join("o"), &plain()).unwrap();
    let found = all_files(&d.path().join("o"));
    assert!(found.iter().any(|f| f.ends_with("x.txt")), "{found:?}");

    let vol = d.path().join("vol");
    fs::create_dir(&vol).unwrap();
    let parts = split_file(&arc, &vol, "t.7z", 2, |n, i| format!("{n}.{i:03}"));
    let s = run(&parts[1], &d.path().join("o2"), &plain()).unwrap();
    assert_eq!(s.files, 2);
}

#[test]
fn batch_run_continues_after_a_failing_job() {
    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("good.zip"), d.path().join("bad.zip"));
    raw_zip(&a, &[("f", b"1")]);
    raw_zip(&b, &[("../x", b"1")]);
    let dest = d.path().join("out");
    let jobs = batch::plan(&[b.clone(), a.clone()], &dest, BatchMode::SeparateFolders).unwrap();
    let res = batch::run(&jobs, &ExtractOptions::default(), &NullSink, &CancelToken::new());
    assert!(res[0].1.is_err() && res[1].1.is_ok());
    assert!(dest.join("good/f").exists());
}

#[test]
fn create_7z_preserves_empty_entries_and_rejects_links() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src");
    fs::create_dir_all(src.join("empty")).unwrap();
    fs::write(src.join("zero"), b"").unwrap();
    fs::write(src.join("čaj.txt"), b"tea").unwrap();
    let arc = d.path().join("test.7z");
    let opts = CreateOptions { format: ArchiveFormat::SevenZ, level: Some(1), ..Default::default() };
    let pack = || create(&arc, std::slice::from_ref(&src), &opts, &NullSink, &CancelToken::new());
    std::os::unix::fs::symlink("zero", src.join("link")).unwrap();
    assert!(matches!(pack(), Err(Error::Unsupported(_))));
    assert!(!arc.exists());
    fs::remove_file(src.join("link")).unwrap();
    pack().unwrap();
    let out = d.path().join("out");
    run(&arc, &out, &plain()).unwrap();
    assert!(out.join("src/empty").is_dir());
    assert_eq!(fs::read(out.join("src/zero")).unwrap(), b"");
    assert_eq!(fs::read(out.join("src/čaj.txt")).unwrap(), b"tea");
}

#[cfg(feature = "rar")]
#[test]
fn rar_read_verify_extract_and_reject_traversal() {
    // Stored RAR4 and RAR5 members with a CRC, followed by a RAR4 traversal case.
    let legacy = b"\x52\x61\x72\x21\x1a\x07\x00\xcf\x90\x73\x00\x00\x0d\x00\x00\x00\x00\x00\x00\x00\x80\x3c\x74\x00\x80\x2f\x00\x0f\x00\x00\x00\x0f\x00\x00\x00\x03\x0f\xbb\x6a\x0b\x00\x00\x21\x58\x14\x30\x0f\x00\xa4\x81\x00\x00\x66\x6f\x6c\x64\x65\x72\x2f\x74\x65\x73\x74\x2e\x74\x78\x74\x57\x61\x72\x63\x68\x69\x76\x65\x72\x20\x74\x65\x73\x74\x0a\x04\xb0\x7b\x00\x00\x07\x00";
    let modern = b"\x52\x61\x72\x21\x1a\x07\x01\x00\xc5\x1a\x33\x32\x03\x01\x00\x00\x5a\x84\x1c\x7c\x1e\x02\x02\x0f\x04\x0f\xa4\x83\x02\x0f\xbb\x6a\x0b\x00\x01\x0f\x66\x6f\x6c\x64\x65\x72\x2f\x74\x65\x73\x74\x2e\x74\x78\x74\x57\x61\x72\x63\x68\x69\x76\x65\x72\x20\x74\x65\x73\x74\x0a\x19\xb2\x3a\x35\x03\x05\x00\x00";
    let unsafe_path = b"\x52\x61\x72\x21\x1a\x07\x00\xcf\x90\x73\x00\x00\x0d\x00\x00\x00\x00\x00\x00\x00\x8b\x04\x74\x00\x80\x2e\x00\x0f\x00\x00\x00\x0f\x00\x00\x00\x03\x0f\xbb\x6a\x0b\x00\x00\x21\x58\x14\x30\x0e\x00\xa4\x81\x00\x00\x2e\x2e\x2f\x6f\x75\x74\x73\x69\x64\x65\x2e\x74\x78\x74\x57\x61\x72\x63\x68\x69\x76\x65\x72\x20\x74\x65\x73\x74\x0a\x04\xb0\x7b\x00\x00\x07\x00";
    let d = tempfile::tempdir().unwrap();
    let arc = d.path().join("input.rar");
    for (i, bytes) in [legacy.as_slice(), modern.as_slice()].into_iter().enumerate() {
        fs::write(&arc, bytes).unwrap();
        let entries = list(&arc, &ListOptions::default(), &CancelToken::new()).unwrap();
        assert_eq!(entries[0].path, "folder/test.txt");
        let checked = verify(&arc, None, &Limits::default(), &NullSink, &CancelToken::new());
        if let Err(Error::Unsupported(message)) = checked {
            assert!(message.contains("install unrar"));
        } else {
            checked.unwrap();
        }
        let out = d.path().join(i.to_string());
        run(&arc, &out, &plain()).unwrap();
        assert_eq!(fs::read(out.join("folder/test.txt")).unwrap(), b"Warchiver test\n");
        let mut broken = bytes.to_vec();
        let pos = broken.iter().position(|&b| b == b'W').unwrap();
        broken[pos] ^= 1;
        fs::write(&arc, broken).unwrap();
        assert!(verify(&arc, None, &Limits::default(), &NullSink, &CancelToken::new()).is_err());
    }
    fs::write(&arc, unsafe_path).unwrap();
    assert!(matches!(run(&arc, &d.path().join("out"), &plain()), Err(Error::UnsafePath { .. })));
    assert!(!d.path().join("outside.txt").exists());
}

#[test]
fn encrypted_zip_and_7z_roundtrip() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("private");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("čaj.txt"), b"tea").unwrap();
    fs::write(src.join("empty"), b"").unwrap();
    let pw = "test šifra 123";
    let token = CancelToken::new();
    for fmt in [ArchiveFormat::Zip, ArchiveFormat::SevenZ] {
        let arc = d.path().join(format!("protected.{}", fmt.extension()));
        let opts = CreateOptions { format: fmt, password: Some(pw.into()), level: Some(1), ..Default::default() };
        create(&arc, std::slice::from_ref(&src), &opts, &NullSink, &token).unwrap();
        let names = list(&arc, &ListOptions::default(), &token);
        if fmt == ArchiveFormat::SevenZ {
            assert!(matches!(names, Err(Error::Password)));
        } else {
            let entries = names.unwrap();
            assert_eq!(entries.iter().filter(|e| e.encrypted).count(), 2);
        }
        for password in [None, Some("wrong")] {
            assert!(verify(&arc, password, &Limits::default(), &NullSink, &token).is_err());
        }
        verify(&arc, Some(pw), &Limits::default(), &NullSink, &token).unwrap();
        let out = d.path().join(fmt.extension());
        run(&arc, &out, &ExtractOptions { password: Some(pw.into()), ..plain() }).unwrap();
        assert_eq!(fs::read(out.join("private/čaj.txt")).unwrap(), b"tea");
        assert_eq!(fs::read(out.join("private/empty")).unwrap(), b"");
    }
}

#[test]
fn invalid_encryption_options_never_write_plaintext() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("file");
    fs::write(&src, b"data").unwrap();
    let arc = d.path().join("output");
    for (format, password) in [(ArchiveFormat::Tar, "pw"), (ArchiveFormat::Zip, ""), (ArchiveFormat::SevenZ, "")] {
        let opts = CreateOptions { format, password: Some(password.into()), ..Default::default() };
        assert!(create(&arc, std::slice::from_ref(&src), &opts, &NullSink, &CancelToken::new()).is_err());
        assert!(!arc.exists());
    }
}
