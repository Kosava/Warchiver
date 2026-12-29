use std::fs;
use warchiver_core::{
    create::{create, edit_zip, CreateOptions},
    preview::{open_nested, preview},
    *,
};

#[test]
fn zip_contains_arch_package_and_text() {
    let d = tempfile::tempdir().unwrap();
    let pkg = d.path().join("waveview-0.2.0-2-x86_64.pkg.tar.zst");
    let zip = d.path().join("waveview-arch-x86_64.zip");
    let info = d.path().join(".PKGINFO");
    fs::write(&info, "ime = čaj").unwrap();
    let token = CancelToken::new();
    create(&pkg, &[info], &CreateOptions::default(), &NullSink, &token).unwrap();
    let opts = CreateOptions {
        format: ArchiveFormat::Zip,
        ..Default::default()
    };
    create(&zip, std::slice::from_ref(&pkg), &opts, &NullSink, &token).unwrap();
    let nested = open_nested(
        &zip,
        pkg.file_name().unwrap().to_str().unwrap(),
        None,
        &NullSink,
        &token,
    )
    .unwrap();
    assert_eq!(
        list::detect_format(&nested.path).unwrap(),
        ArchiveFormat::TarZst
    );
    assert_eq!(
        preview(&nested.path, ".PKGINFO", None, &token).unwrap(),
        "ime = čaj"
    );
    let copy = nested.path.clone();
    drop(nested);
    assert!(!copy.exists());
    assert!(pkg.is_file());
    assert!(open_nested(&zip, "../bad", None, &NullSink, &token).is_err());
}

#[test]
fn zip_edit_and_rollback() {
    let d = tempfile::tempdir().unwrap();
    let zip = d.path().join("a.zip");
    let file = d.path().join("hello");
    let folder = d.path().join("sub");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("data"), "new").unwrap();
    fs::write(&file, "original").unwrap();
    let token = CancelToken::new();
    let opts = CreateOptions {
        format: ArchiveFormat::Zip,
        ..Default::default()
    };
    create(&zip, std::slice::from_ref(&file), &opts, &NullSink, &token).unwrap();
    edit_zip(&zip, &[folder], &[], &NullSink, &token).unwrap();
    assert_eq!(preview(&zip, "sub/data", None, &token).unwrap(), "new");
    let before = fs::read(&zip).unwrap();
    assert!(edit_zip(&zip, &[file], &[], &NullSink, &token).is_err());
    assert!(edit_zip(&zip, &[], &["absent".into()], &NullSink, &token).is_err());
    let stop = CancelToken::new();
    let cancel = |_: &Progress| stop.cancel();
    assert!(edit_zip(&zip, &[], &["sub".into()], &cancel, &stop).is_err());
    assert_eq!(fs::read(&zip).unwrap(), before);
    edit_zip(&zip, &[], &["sub".into()], &NullSink, &token).unwrap();
    assert_eq!(preview(&zip, "hello", None, &token).unwrap(), "original");
    assert_eq!(
        list(&zip, &ListOptions::default(), &token).unwrap().len(),
        1
    );
    edit_zip(&zip, &[], &["hello".into()], &NullSink, &token).unwrap();
    assert!(list(&zip, &ListOptions::default(), &token)
        .unwrap()
        .is_empty());
}

#[test]
fn bounded_text_preview_and_encrypted_zip_protection() {
    let d = tempfile::tempdir().unwrap();
    let arc = d.path().join("a.zip");
    let binary = d.path().join("binary");
    let big = d.path().join("big");
    fs::write(&binary, b"a\0b").unwrap();
    fs::write(&big, vec![65; 262145]).unwrap();
    let opts = CreateOptions {
        format: ArchiveFormat::Zip,
        password: Some("testing".into()),
        ..Default::default()
    };
    let token = CancelToken::new();
    create(&arc, &[binary, big], &opts, &NullSink, &token).unwrap();
    assert!(matches!(
        preview(&arc, "big", Some("testing"), &token),
        Err(Error::LimitExceeded(_))
    ));
    assert!(matches!(
        preview(&arc, "binary", Some("testing"), &token),
        Err(Error::Unsupported(_))
    ));
    let original = fs::read(&arc).unwrap();
    assert!(edit_zip(&arc, &[], &["big".into()], &NullSink, &token).is_err());
    assert_eq!(fs::read(arc).unwrap(), original);
}

#[test]
fn split_creation_roundtrip_and_collision() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("memo");
    fs::write(&src, "split text").unwrap();
    let token = CancelToken::new();
    for format in [
        ArchiveFormat::Zip,
        ArchiveFormat::SevenZ,
        ArchiveFormat::TarZst,
    ] {
        let arc = d.path().join(format!("a.{}", format.extension()));
        let opts = CreateOptions {
            format,
            volume_size: Some(32),
            ..Default::default()
        };
        let pack = || create(&arc, std::slice::from_ref(&src), &opts, &NullSink, &token);
        let last = pack().unwrap().volumes.unwrap();
        assert!(last > 1);
        let part = d.path().join(format!("a.{}.{last:03}", format.extension()));
        let data = fs::read(&part).unwrap();
        assert!(data.len() <= 32);
        assert!(!arc.exists());
        assert_eq!(preview(&part, "memo", None, &token).unwrap(), "split text");
        assert!(pack().is_err());
        assert_eq!(fs::read(&part).unwrap(), data);
    }
}
