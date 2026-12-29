use super::{MainWindow, Picker};
use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, Timer, TimerMode};
use std::{
    cell::RefCell,
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

fn choose(kind: Picker, sr: bool) -> Vec<PathBuf> {
    let dialog = rfd::FileDialog::new();
    match kind {
        Picker::Archive => dialog
            .set_title(if sr { "Otvori arhivu" } else { "Open archive" })
            .pick_file()
            .into_iter()
            .collect(),
        Picker::Files | Picker::ZipFiles => dialog
            .set_title(if sr { "Dodaj datoteke" } else { "Add files" })
            .pick_files()
            .unwrap_or_default(),
        Picker::Folders | Picker::ZipFolders => dialog
            .set_title(if sr { "Dodaj fascikle" } else { "Add folders" })
            .pick_folders()
            .unwrap_or_default(),
        Picker::Output => dialog
            .set_title(if sr { "Nova arhiva" } else { "New archive" })
            .save_file()
            .into_iter()
            .collect(),
        Picker::Destination => dialog
            .set_title(if sr { "Raspakuj u" } else { "Extract to" })
            .pick_folder()
            .into_iter()
            .collect(),
    }
}

// The editable list uses one path per line. Never silently redirect a selection
// through lossy UTF-8 conversion, whitespace trimming, or an embedded newline.
fn editable(path: &Path) -> Result<&str, &'static str> {
    path.to_str()
        .filter(|s| !s.is_empty() && s.trim() == *s && !s.contains(['\r', '\n']))
        .ok_or("Cannot represent this path in the editor. Rename the item or use the CLI.")
}

fn append(current: &str, paths: &[PathBuf]) -> Result<String, &'static str> {
    let mut seen: HashSet<&str> = current.lines().map(str::trim).collect();
    let mut result = current.to_owned();
    for path in paths {
        let name = editable(path)?;
        if seen.insert(name) {
            if !result.is_empty() && !result.ends_with('\n') {
                result.push('\n');
            }
            result.push_str(name);
        }
    }
    Ok(result)
}

pub(super) fn apply(ui: &MainWindow, kind: Picker, paths: &[PathBuf]) -> Result<(), &'static str> {
    let Some(first) = paths.first() else {
        return Ok(());
    };
    match kind {
        Picker::Archive => {
            let path = editable(first)?;
            ui.set_show_open(false);
            ui.invoke_open_requested(path.into());
        }
        Picker::ZipFiles | Picker::ZipFolders => {
            ui.set_zip_inputs(append(&ui.get_zip_inputs(), paths)?.into());
        }
        Picker::Files | Picker::Folders => {
            // A drop on the main window starts a new job, never include a previous draft.
            let text = if ui.get_show_create() {
                append(&ui.get_create_inputs(), paths)?
            } else {
                let text = append("", paths)?;
                ui.set_create_output(Default::default());
                text
            };
            ui.set_create_inputs(text.into());
            ui.set_show_create(true);
        }
        Picker::Output => ui.set_create_output(editable(first)?.into()),
        Picker::Destination => ui.set_extract_dest(editable(first)?.into()),
    }
    Ok(())
}

pub(super) fn archive_name(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "7z" | "zip"
            | "rar"
            | "tar"
            | "gz"
            | "tgz"
            | "xz"
            | "txz"
            | "zst"
            | "tzst"
            | "bz2"
            | "tbz2"
    ) || ext.len() >= 3 && ext.bytes().all(|b| b.is_ascii_digit())
        || ext
            .strip_prefix("part")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn dropped(ui: &MainWindow, paths: &[PathBuf]) -> Result<(), &'static str> {
    if ui.get_show_preview()
        || ui.get_show_remove()
        || ui.get_busy()
        || ui.get_picking()
        || ui.get_show_password()
        || ui.get_show_settings()
    {
        return Ok(());
    }
    let kind = if ui.get_show_add() {
        Picker::ZipFiles
    } else if ui.get_show_create() {
        Picker::Files
    } else if ui.get_show_extract() {
        if paths.len() != 1 || !paths[0].is_dir() {
            return Err("Drop one destination folder");
        }
        Picker::Destination
    } else if ui.get_show_open() {
        if paths.len() != 1 || !paths[0].is_file() {
            return Err("Drop one archive to open");
        }
        Picker::Archive
    } else if paths.len() == 1 && archive_name(&paths[0]) && paths[0].is_file() {
        Picker::Archive
    } else {
        Picker::Files
    };
    apply(ui, kind, paths)
}

pub(super) fn connect(ui: &MainWindow) {
    let weak = ui.as_weak();
    ui.on_browse(move |kind| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_picking() || ui.get_busy() {
            return;
        }
        ui.set_picking(true);
        let sr = ui.get_serbian();
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(|| choose(kind, sr));
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_picking(false);
                if let Err(msg) = result
                    .map_err(|_| "Cannot open system file dialog")
                    .and_then(|paths| apply(&ui, kind, &paths))
                {
                    ui.set_error_text(msg.into());
                }
            });
        });
    });

    // Winit emits one event per path, even for a single multi-file drop.
    let weak = ui.as_weak();
    let timer = Timer::default();
    let queue = Rc::new(RefCell::new(Vec::new()));
    ui.window().on_winit_window_event(move |_, event| {
        if let WindowEvent::DroppedFile(path) = event {
            queue.borrow_mut().push(path.clone());
            let pending = queue.clone();
            let weak = weak.clone();
            timer.start(
                TimerMode::SingleShot,
                Duration::from_millis(90),
                move || {
                    let paths = std::mem::take(&mut *pending.borrow_mut());
                    if let Some(ui) = weak.upgrade() {
                        if let Err(msg) = dropped(&ui, &paths) {
                            ui.set_error_text(msg.into());
                        }
                    }
                },
            );
            return EventResult::PreventDefault;
        }
        EventResult::Propagate
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_keeps_order_and_skips_duplicates() {
        let paths = ["/a", "/čaj 1", "/čaj 1", "/dir"].map(PathBuf::from);
        assert_eq!(append("/a\n", &paths).unwrap(), "/a\n/čaj 1\n/dir");
        assert!(append("", &["/a\n/b".into()]).is_err());
        assert!(append("", &["/a ".into()]).is_err());
    }

    #[test]
    fn archive_suffixes_and_volumes() {
        for name in ["a.7Z", "a.tar.zst", "a.7z.001", "a.tar.part02", "file.RAR"] {
            assert!(archive_name(Path::new(name)));
        }
        assert!(!archive_name(Path::new("a.part")));
        assert!(!archive_name(Path::new("photo.png")));
    }

    #[test]
    fn drop_and_picker_update_the_active_dialog() {
        use slint::platform::{
            self, software_renderer::MinimalSoftwareWindow, Platform, WindowAdapter,
        };

        type Event = Box<dyn FnOnce() + Send>;
        #[derive(Clone)]
        struct Headless(std::sync::mpsc::Sender<Event>);
        impl platform::EventLoopProxy for Headless {
            fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
                Ok(())
            }
            fn invoke_from_event_loop(&self, event: Event) -> Result<(), slint::EventLoopError> {
                self.0
                    .send(event)
                    .map_err(|_| slint::EventLoopError::EventLoopTerminated)
            }
        }
        impl Platform for Headless {
            fn new_event_loop_proxy(&self) -> Option<Box<dyn platform::EventLoopProxy>> {
                Some(Box::new(self.clone()))
            }
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(MinimalSoftwareWindow::new(Default::default()))
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        platform::set_platform(Box::new(Headless(tx))).unwrap();
        let ui = MainWindow::new().unwrap();
        slint::select_bundled_translation("sr").unwrap();
        ui.set_serbian(true);
        ui.window().set_size(slint::PhysicalSize::new(900, 640));
        ui.show().unwrap();
        let render = || {
            slint::platform::update_timers_and_animations();
            ui.window().take_snapshot().unwrap()
        };
        let dark = render();
        ui.set_show_settings(true);
        dropped(&ui, &["ignore".into()]).unwrap();
        assert!(!ui.get_show_create());
        assert_ne!(render().as_bytes(), dark.as_bytes());
        ui.set_show_settings(false);
        ui.set_compact(true);
        ui.set_dark(false);
        ui.global::<super::super::Theme>().set_dark(false);
        ui.window().set_size(slint::PhysicalSize::new(640, 510));
        let small = render();
        assert_eq!((small.width(), small.height()), (640, 510));
        slint::select_bundled_translation("en").unwrap();
        ui.set_serbian(false);
        assert_ne!(render().as_bytes(), small.as_bytes());
        ui.set_create_inputs("old".into());
        ui.set_create_output("old.zip".into());
        dropped(&ui, &["first".into(), "second".into()]).unwrap();
        assert!(ui.get_show_create());
        assert_eq!(ui.get_create_output(), "");
        dropped(&ui, &["extra.zip".into()]).unwrap();
        assert_eq!(ui.get_create_inputs(), "first\nsecond\nextra.zip");
        apply(&ui, Picker::Output, &["new.zip".into()]).unwrap();
        apply(&ui, Picker::Output, &[]).unwrap();
        assert_eq!(ui.get_create_output(), "new.zip");
        ui.set_show_create(false);
        ui.set_show_extract(true);
        dropped(&ui, &[".".into()]).unwrap();
        assert_eq!(ui.get_extract_dest(), ".");
        ui.set_show_extract(false);
        let opened = Rc::new(RefCell::new(String::new()));
        let result = opened.clone();
        ui.on_open_requested(move |s| *result.borrow_mut() = s.to_string());
        apply(&ui, Picker::Archive, &["sample.zip".into()]).unwrap();
        assert_eq!(&*opened.borrow(), "sample.zip");
        ui.hide().unwrap();
        nested_browser(&rx);
    }

    fn nested_browser(rx: &std::sync::mpsc::Receiver<Box<dyn FnOnce() + Send>>) {
        use super::super::{build, Startup};
        use slint::Model;
        use warchiver_core::{
            create::{create, CreateOptions},
            ArchiveFormat, CancelToken, NullSink,
        };
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("outer.zip");
        let pkg = dir.path().join("app.pkg.tar.zst");
        let meta = dir.path().join(".PKGINFO");
        std::fs::write(&meta, "pkgname = test").unwrap();
        let usr = dir.path().join("usr");
        std::fs::create_dir_all(usr.join("bin")).unwrap();
        std::fs::write(usr.join("bin/app"), "test").unwrap();
        create(
            &pkg,
            &[meta, usr],
            &CreateOptions::default(),
            &NullSink,
            &CancelToken::new(),
        )
        .unwrap();
        create(
            &zip,
            &[pkg],
            &CreateOptions {
                format: ArchiveFormat::Zip,
                ..Default::default()
            },
            &NullSink,
            &CancelToken::new(),
        )
        .unwrap();
        let zip = std::env::var_os("WARCHIVER_TEST_NESTED_ZIP")
            .map(PathBuf::from)
            .unwrap_or(zip);
        let ui = build(Startup::Open(zip.clone())).unwrap();
        ui.window().set_size(slint::PhysicalSize::new(900, 640));
        ui.set_compact(false);
        ui.show().unwrap();
        let wait = || {
            while ui.get_busy() {
                rx.recv_timeout(Duration::from_secs(10)).unwrap()();
            }
            assert_eq!(ui.get_error_text(), "");
        };
        let click = |suffix: &str, count: usize| {
            use slint::platform::{PointerEventButton, WindowEvent};
            let window = ui.window();
            let index = ui
                .get_rows()
                .iter()
                .position(|row| row.path.ends_with(suffix))
                .unwrap() as i32;
            // Hit the real ListView row, including a paint between press and release.
            let height = if ui.get_compact() { 26. } else { 38. };
            let position = slint::LogicalPosition::new(104., 138. + (index as f32 + 0.5) * height);
            let button = PointerEventButton::Left;
            window.take_snapshot().unwrap();
            window.dispatch_event(WindowEvent::PointerMoved { position });
            for _ in 0..count {
                window.dispatch_event(WindowEvent::PointerPressed { position, button });
                window.take_snapshot().unwrap();
                window.dispatch_event(WindowEvent::PointerReleased { position, button });
                window.take_snapshot().unwrap();
            }
            wait();
        };
        wait();
        assert!(ui.get_editable_zip());
        click(".pkg.tar.zst", 2);
        assert!(ui.get_nested());
        assert!(!ui.get_editable_zip());
        let visible = |path: &str| ui.get_rows().iter().any(|r| r.path == path);
        assert!(!visible("usr/bin"));
        click("usr", 1);
        assert!(visible("usr/bin"));
        click("usr/bin", 1);
        assert!(ui.get_rows().iter().any(|r| r.path.starts_with("usr/bin/")));
        click("usr", 1);
        assert!(!visible("usr/bin"));
        ui.set_compact(true);
        click("usr", 2);
        assert!(
            visible("usr/bin"),
            "double click must leave the folder open"
        );
        ui.invoke_view_toggled();
        assert!(ui.get_flat_view());
        click("usr/bin", 1);
        assert!(!ui.get_flat_view());
        assert!(ui.get_rows().iter().any(|r| r.path.starts_with("usr/bin/")));
        ui.invoke_extract_requested();
        assert_eq!(
            Path::new(ui.get_extract_dest().as_str()),
            zip.parent().unwrap()
        );
        ui.set_show_extract(false);
        click(".PKGINFO", 2);
        assert!(ui.get_show_preview());
        assert!(ui.get_preview_text().contains("pkgname"));
        ui.set_show_preview(false);
        ui.invoke_back_requested();
        assert!(!ui.get_nested());
        assert!(ui.get_editable_zip());
        assert_eq!(
            ui.get_archive_title().as_str(),
            zip.file_name().unwrap().to_str().unwrap()
        );
    }
}
