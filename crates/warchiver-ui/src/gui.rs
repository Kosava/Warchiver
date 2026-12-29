mod files;
mod members;
pub(crate) mod settings;
use crate::cli::format_from_name;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use warchiver_core::batch::{self, Job};
use warchiver_core::create::{create, CreateOptions, CreateSummary};
use warchiver_core::extract::{extract, verify, ExtractOptions, ExtractSummary, OverwritePolicy, Selection, SubfolderMode, SymlinkPolicy};
use warchiver_core::tree::{build_rows, Row};
use warchiver_core::util::{format_unix, human_size};
use warchiver_core::{multipart, ArchiveFormat, CancelToken, Entry, Error, Limits, ListOptions, Progress, ProgressSink};

slint::include_modules!();

pub enum Startup {
    Nothing,
    Open(PathBuf),
    Create(Vec<PathBuf>),
    Extract(Vec<Job>, Box<ExtractOptions>),
    Compress { output: PathBuf, inputs: Vec<PathBuf>, opts: Box<CreateOptions> },
}

#[derive(Default)]
struct State {
    archive: Option<PathBuf>,
    parent: Option<Box<State>>,
    nested: Option<warchiver_core::preview::NestedArchive>,
    title: SharedString,
    editable: bool,
    entries: Vec<Entry>,
    expanded: HashSet<String>,
    last_expansion: Option<(String, std::time::Instant)>,
    filter: String,
    flat: bool,
    rows: Vec<Row>,
    selected: BTreeSet<String>,
    anchor: Option<usize>,
    cursor: Option<usize>,
    cancel: Option<CancelToken>,
    password: Option<String>,
    pending_open: Option<PathBuf>,
}
type Shared = Arc<Mutex<State>>;

fn lock(s: &Shared) -> MutexGuard<'_, State> {
    s.lock().unwrap_or_else(|p| p.into_inner())
}

enum Outcome {
    Listed { archive: PathBuf, entries: Vec<Entry>, volumes: usize },
    Extracted(ExtractSummary),
    Batch(Vec<(Job, Result<ExtractSummary, Error>)>),
    Tested(ExtractSummary),
    Created(PathBuf, CreateSummary),
    Preview(String, String),
    Nested(warchiver_core::preview::NestedArchive, Vec<Entry>),
    Edited(PathBuf),
}

// ------------------------------------------------------------------ view plumbing
fn publish(ui: &MainWindow, st: &State) {
    let data: Vec<RowData> = st
        .rows
        .iter()
        .enumerate()
        .map(|(i, r)| RowData {
            name: r.name.as_str().into(),
            path: r.path.as_str().into(),
            depth: r.depth as i32,
            is_dir: r.is_dir,
            expanded: r.expanded,
            size: if r.is_dir { SharedString::new() } else { r.size.map(human_size).unwrap_or_default().into() },
            modified: r.modified.map(format_unix).unwrap_or_default().into(),
            selected: st.selected.contains(&r.path),
            cursor: st.cursor == Some(i),
            suspicious: r.suspicious,
        })
        .collect();
    ui.set_rows(ModelRc::new(VecModel::from(data)));
    ui.set_selection_count(st.selected.len() as i32);
}

// Keep each TouchArea alive across press, repaint and release. Replacing the
// ListView model on mouse-down loses the grab and Slint's double-click state.
fn publish_selection(ui: &MainWindow, st: &State) {
    let model = ui.get_rows();
    for (i, row) in st.rows.iter().enumerate() {
        let Some(mut data) = model.row_data(i) else { continue };
        let selected = st.selected.contains(&row.path);
        let cursor = st.cursor == Some(i);
        if data.selected != selected || data.cursor != cursor {
            data.selected = selected;
            data.cursor = cursor;
            model.set_row_data(i, data);
        }
    }
    ui.set_selection_count(st.selected.len() as i32);
}

fn rebuild(ui: &MainWindow, st: &mut State) {
    st.rows = build_rows(&st.entries, &st.expanded, &st.filter, st.flat);
    st.last_expansion = None;
    st.anchor = None;
    st.cursor = None;
    publish(ui, st);
}

// ------------------------------------------------------------------ background jobs
struct UiSink(slint::Weak<MainWindow>);
impl ProgressSink for UiSink {
    fn report(&self, p: &Progress) {
        let frac = p.fraction().unwrap_or(-1.0);
        let cur = p.current.clone();
        let speed = format!("{}/s", human_size(p.bytes_per_sec as u64));
        let _ = self.0.upgrade_in_event_loop(move |ui| {
            ui.set_progress(frac);
            ui.set_current_file(cur.into());
            ui.set_speed(speed.into());
        });
    }
}

/// Runs `work` on a worker thread; the UI thread never blocks. Result comes back via the event loop.
fn spawn<F>(ui: &MainWindow, shared: &Shared, label: &str, work: F)
where
    F: FnOnce(&CancelToken, &dyn ProgressSink) -> Result<Outcome, Error> + Send + 'static,
{
    let token = CancelToken::new();
    {
        let mut st = lock(shared);
        if st.cancel.is_some() {
            return; // one job at a time
        }
        st.cancel = Some(token.clone());
    }
    ui.set_busy(true);
    ui.set_progress(-1.0);
    ui.set_status(label.into());
    ui.set_current_file(SharedString::new());
    ui.set_error_text(SharedString::new());
    let (weak, sh) = (ui.as_weak(), shared.clone());
    std::thread::spawn(move || {
        let sink = UiSink(weak.clone());
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&token, &sink)))
            .unwrap_or_else(|_| Err(Error::Corrupt("internal error while processing the archive".into())));
        let _ = weak.upgrade_in_event_loop(move |ui| finish(&ui, &sh, res));
    });
}

fn summary_text(s: &ExtractSummary, sr: bool) -> String {
    if sr { return format!("Raspakovano datoteka: {} ({}) — {}", s.files, human_size(s.bytes), s.dest.display()); }
    format!("Extracted {} files ({}) to {}", s.files, human_size(s.bytes), s.dest.display())
}

fn finish(ui: &MainWindow, sh: &Shared, res: Result<Outcome, Error>) {
    ui.set_busy(false);
    ui.set_progress(0.0);
    let mut st = lock(sh);
    st.cancel = None;
    let sr = ui.get_serbian();
    match res {
        Ok(Outcome::Preview(title, text)) => {
            ui.set_preview_title(title.into());
            ui.set_preview_text(text.into());
            ui.set_show_preview(true);
            ui.set_status(SharedString::new());
        }
        Ok(Outcome::Nested(temp, entries)) => {
            let title = temp.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let parent = Box::new(std::mem::take(&mut *st));
            st.archive = Some(temp.path.clone());
            st.nested = Some(temp);
            st.parent = Some(parent);
            st.title = title.into();
            st.entries = entries;
            members::display(ui, &mut st);
        }
        Ok(Outcome::Edited(path)) => {
            drop(st);
            start_open(ui, sh, path);
        }
        Ok(Outcome::Listed { archive, entries, volumes }) => {
            let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            st.title = if volumes <= 1 { name } else if sr { format!("{name} (delova: {volumes})") } else { format!("{name} ({volumes} volumes)") }.into();
            st.parent = None;
            st.nested = None;
            st.editable = volumes == 1 && archive.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"))
                && !entries.iter().any(|e| e.encrypted);
            st.filter.clear();
            let hostile = entries.iter().filter(|e| !warchiver_core::safety::is_path_safe(&e.path)).count();
            if hostile > 0 {
                ui.set_error_text((if sr { format!("Broj stavki sa nebezbednim putanjama: {hostile}. Njihovo raspakivanje je blokirano.") } else { format!("⚠ {hostile} entries have unsafe paths (../, absolute, drive letters). They will be blocked on extraction.") }).into());
            }
            st.pending_open = None;
            st.archive = Some(archive);
            st.entries = entries;
            st.expanded.clear();
            st.selected.clear();
            members::display(ui, &mut st);
        }
        Ok(Outcome::Extracted(s)) => {
            ui.set_status(summary_text(&s, sr).into());
            if let Some(first) = s.skipped.first() {
                ui.set_error_text((if sr { format!("Preskočeno stavki: {} — {:?} ({})", s.skipped.len(), first.entry, first.reason) } else { format!("{} entries skipped, e.g. {:?}: {}", s.skipped.len(), first.entry, first.reason) }).into());
            }
        }
        Ok(Outcome::Batch(results)) => {
            let ok = results.iter().filter(|(_, r)| r.is_ok()).count();
            ui.set_status((if sr { format!("Raspakovano arhiva: {ok} od {}", results.len()) } else { format!("{ok} of {} archives extracted", results.len()) }).into());
            if let Some((j, Err(e))) = results.iter().find(|(_, r)| r.is_err()) {
                ui.set_error_text(format!("{}: {e}", j.archive.display()).into());
            }
        }
        Ok(Outcome::Tested(s)) => ui.set_status((if sr { format!("Arhiva je ispravna — provereno datoteka: {} ({})", s.files, human_size(s.bytes)) } else { format!("Archive OK — {} files, {} verified", s.files, human_size(s.bytes)) }).into()),
        Ok(Outcome::Created(p, CreateSummary { volumes: Some(n), .. })) => {
            let label = if sr { "Broj delova" } else { "Volumes" };
            ui.set_status(format!("{label}: {n} — {}.001", p.display()).into());
        }
        Ok(Outcome::Created(p, s)) => ui.set_status((if sr { format!("Napravljena arhiva {} — datoteka: {} ({})", p.display(), s.files, human_size(s.bytes)) } else { format!("Created {} ({} files, {})", p.display(), s.files, human_size(s.bytes)) }).into()),
        Err(Error::Cancelled) => ui.set_status((if sr { "Otkazano" } else { "Cancelled" }).into()),
        Err(Error::Password) if st.pending_open.is_some() => {
            ui.set_status((if sr { "Potrebna je lozinka" } else { "Password required" }).into());
            ui.set_password_input(SharedString::new());
            ui.set_show_password(true);
        }
        Err(e) => {
            ui.set_status((if sr { "Operacija nije uspela" } else { "Failed" }).into());
            ui.set_error_text(e.to_string().into());
        }
    }
}

fn start_test(ui: &MainWindow, sh: &Shared, archive: PathBuf, password: Option<String>) {
    spawn(ui, sh, if ui.get_serbian() { "Proveravam arhivu…" } else { "Testing archive…" }, move |cancel, sink| {
        verify(&archive, password.as_deref(), &Limits::default(), sink, cancel).map(Outcome::Tested)
    });
}

fn start_open(ui: &MainWindow, sh: &Shared, path: PathBuf) {
    let pw = {
        let mut st = lock(sh);
        st.pending_open = Some(path.clone());
        st.password.clone()
    };
    let action = if ui.get_serbian() { "Otvaram" } else { "Opening" };
    let label = format!("{action} {}…", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    spawn(ui, sh, &label, move |cancel, _| {
        let opts = ListOptions { password: pw, limits: Limits::default() };
        let entries = warchiver_core::list(&path, &opts, cancel)?;
        let volumes = multipart::detect(&path)?.map(|s| s.parts.len()).unwrap_or(1);
        Ok(Outcome::Listed { archive: path, entries, volumes })
    });
}

fn expand(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(h) = std::env::var_os("HOME") {
            return Path::new(&h).join(rest);
        }
    }
    PathBuf::from(p.trim())
}

// ------------------------------------------------------------------ wiring
pub fn run(startup: Startup) -> i32 {
    match build(startup) {
        Ok(ui) => match ui.run() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("warchiver: UI error: {e}");
                1
            }
        },
        Err(e) => {
            eprintln!("warchiver: cannot start UI: {e}");
            1
        }
    }
}

fn build(startup: Startup) -> Result<MainWindow, slint::PlatformError> {
    let ui = MainWindow::new()?;
    settings::connect(&ui);
    files::connect(&ui);
    let sh: Shared = Arc::new(Mutex::new(State::default()));
    members::connect(&ui, &sh);

    ui.on_open_requested({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move |p| {
            if let Some(ui) = w.upgrade() {
                lock(&sh).password = None;
                start_open(&ui, &sh, expand(&p));
            }
        }
    });
    ui.on_password_submitted({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move |pw| {
            if let Some(ui) = w.upgrade() {
                ui.set_password_input(SharedString::new());
                let mut st = lock(&sh);
                if let Some(p) = st.pending_open.clone() {
                    st.password = Some(pw.to_string());
                    drop(st);
                    start_open(&ui, &sh, p);
                } else if let Some(archive) = st.archive.clone() {
                    drop(st);
                    start_test(&ui, &sh, archive, Some(pw.to_string()));
                }
            }
        }
    });
    ui.on_cancel_requested({
        let sh = sh.clone();
        move || {
            if let Some(c) = &lock(&sh).cancel {
                c.cancel();
            }
        }
    });
    ui.on_filter_edited({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move |t| {
            if let Some(ui) = w.upgrade() {
                let mut st = lock(&sh);
                st.filter = t.to_string();
                rebuild(&ui, &mut st);
            }
        }
    });
    ui.on_view_toggled({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                let mut st = lock(&sh);
                st.flat = !st.flat;
                ui.set_flat_view(st.flat);
                rebuild(&ui, &mut st);
            }
        }
    });
    ui.on_row_clicked({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move |i, ctrl, shift| {
            let Some(ui) = w.upgrade() else { return };
            let mut st = lock(&sh);
            let i = i as usize;
            let Some(path) = st.rows.get(i).map(|r| r.path.clone()) else { return };
            if shift && st.anchor.is_some() {
                let a = st.anchor.unwrap_or(i);
                let (lo, hi) = (a.min(i), a.max(i));
                if !ctrl {
                    st.selected.clear();
                }
                let range: Vec<String> = st.rows[lo..=hi].iter().map(|r| r.path.clone()).collect();
                st.selected.extend(range);
            } else if ctrl {
                if !st.selected.remove(&path) {
                    st.selected.insert(path);
                }
                st.anchor = Some(i);
            } else {
                st.selected.clear();
                st.selected.insert(path);
                st.anchor = Some(i);
            }
            st.cursor = Some(i);
            publish_selection(&ui, &st);
        }
    });
    let activate = {
        let (w, sh) = (ui.as_weak(), sh.clone());
        move |i: i32| {
            let Some(ui) = w.upgrade() else { return };
            let mut st = lock(&sh);
            let idx = match i {
                -3 => st.rows.iter().position(|r| st.selected.contains(&r.path)),
                i if i >= 0 => Some(i as usize),
                _ => st.cursor,
            };
            let Some(row) = idx.and_then(|i| st.rows.get(i)).cloned() else { return };
            if !row.is_dir {
                if i == -2 || ui.get_busy() { return; }
                drop(st);
                members::open(&ui, &sh, row);
                return;
            }
            // Expansion rebuilds the tree between clicks. Ignore the second
            // click on the same folder instead of immediately collapsing it.
            if let Some((path, when)) = st.last_expansion.take() {
                if i >= 0 && path == row.path && when.elapsed() < std::time::Duration::from_millis(400) {
                    return;
                }
            }
            if st.flat || !st.filter.is_empty() {
                // A search result can be several directories deep. Reveal the whole path.
                st.filter.clear();
                st.flat = false;
                ui.set_filter_text(SharedString::new());
                ui.set_flat_view(false);
                for ancestor in Path::new(&row.path).ancestors().filter(|p| !p.as_os_str().is_empty()) {
                    st.expanded.insert(ancestor.to_string_lossy().into_owned());
                }
            } else if !st.expanded.remove(&row.path) {
                st.expanded.insert(row.path.clone());
            }
            if i >= 0 && st.expanded.contains(&row.path) {
                st.last_expansion = Some((row.path.clone(), std::time::Instant::now()));
            }
            st.rows = build_rows(&st.entries, &st.expanded, &st.filter, st.flat);
            st.cursor = st.rows.iter().position(|r| r.path == row.path);
            st.anchor = st.cursor;
            publish(&ui, &st);
        }
    };
    ui.on_row_activated(activate);
    ui.on_nav({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move |delta, shift| {
            let Some(ui) = w.upgrade() else { return };
            let mut st = lock(&sh);
            if st.rows.is_empty() {
                return;
            }
            let last = st.rows.len() as i32 - 1;
            let cur = st.cursor.map(|c| c as i32).unwrap_or(if delta > 0 { -1 } else { last + 1 });
            let new = (cur + delta).clamp(0, last) as usize;
            if shift {
                let a = st.anchor.unwrap_or(new);
                let (lo, hi) = (a.min(new), a.max(new));
                st.selected = st.rows[lo..=hi].iter().map(|r| r.path.clone()).collect();
                st.anchor = Some(a);
            } else {
                st.selected.clear();
                let p = st.rows[new].path.clone();
                st.selected.insert(p);
                st.anchor = Some(new);
            }
            st.cursor = Some(new);
            publish_selection(&ui, &st);
        }
    });
    ui.on_select_all({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                let mut st = lock(&sh);
                st.selected = st.rows.iter().map(|r| r.path.clone()).collect();
                publish_selection(&ui, &st);
            }
        }
    });

    ui.on_extract_requested({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move || {
            let Some(ui) = w.upgrade() else { return };
            let st = lock(&sh);
            let mut outer = &*st;
            while let Some(parent) = outer.parent.as_deref() { outer = parent; }
            let Some(a) = &outer.archive else { return };
            let dir = a.parent().filter(|p| !p.as_os_str().is_empty()).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| ".".into());
            ui.set_extract_password(SharedString::new());
            ui.set_extract_dest(dir.into());
            ui.set_extract_selected_only(!st.selected.is_empty());
            ui.set_show_extract(true);
        }
    });
    ui.on_extract_confirmed({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move || {
            let Some(ui) = w.upgrade() else { return };
            let (archive, selection) = {
                let st = lock(&sh);
                let Some(a) = st.archive.clone() else { return };
                let sel = if ui.get_extract_selected_only() && !st.selected.is_empty() {
                    Selection::paths(st.selected.iter().map(String::as_str))
                } else {
                    Selection::All
                };
                (a, sel)
            };
            let opts = ExtractOptions {
                overwrite: match ui.get_extract_overwrite() {
                    1 => OverwritePolicy::Overwrite,
                    2 => OverwritePolicy::Skip,
                    3 => OverwritePolicy::Error,
                    _ => OverwritePolicy::Rename,
                },
                subfolder: match ui.get_extract_subfolder() {
                    1 => SubfolderMode::Always,
                    2 => SubfolderMode::Never,
                    _ => SubfolderMode::IfMultipleRoots,
                },
                symlinks: if ui.get_extract_symlinks() { SymlinkPolicy::WithinRoot } else { SymlinkPolicy::Skip },
                password: Some(ui.get_extract_password().to_string())
                    .filter(|p| !p.is_empty())
                    .or_else(|| lock(&sh).password.clone()),
                ..ExtractOptions::default()
            };
            let dest = expand(&ui.get_extract_dest());
            spawn(&ui, &sh, if ui.get_serbian() { "Raspakujem…" } else { "Extracting…" }, move |cancel, sink| {
                extract(&archive, &dest, &selection, &opts, sink, cancel).map(Outcome::Extracted)
            });
        }
    });
    ui.on_test_requested({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move || {
            let Some(ui) = w.upgrade() else { return };
            let mut st = lock(&sh);
            let Some(archive) = st.archive.clone() else { return };
            st.pending_open = None;
            if st.entries.iter().any(|e| e.encrypted) {
                ui.set_password_input(SharedString::new());
                ui.set_show_password(true);
                return;
            }
            let pw = st.password.clone();
            drop(st);
            start_test(&ui, &sh, archive, pw);
        }
    });
    ui.on_create_requested({
        let w = ui.as_weak();
        move || {
            if let Some(ui) = w.upgrade() {
                ui.set_show_create(true);
            }
        }
    });
    ui.on_create_confirmed({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move || {
            let Some(ui) = w.upgrade() else { return };
            let inputs: Vec<PathBuf> = ui.get_create_inputs().lines().map(str::trim).filter(|l| !l.is_empty()).map(expand).collect();
            let (fmt, ext) = match ui.get_create_format() {
                1 => (ArchiveFormat::TarGz, ".tar.gz"),
                2 => (ArchiveFormat::TarXz, ".tar.xz"),
                3 => (ArchiveFormat::TarBz2, ".tar.bz2"),
                4 => (ArchiveFormat::Zip, ".zip"),
                5 => (ArchiveFormat::Tar, ".tar"),
                6 => (ArchiveFormat::SevenZ, ".7z"),
                _ => (ArchiveFormat::TarZst, ".tar.zst"),
            };
            let mut out = ui.get_create_output().to_string();
            if format_from_name(&out) != Some(fmt) {
                out.push_str(ext);
            }
            let password = ui.get_create_password();
            let opts = CreateOptions {
                password: (!password.is_empty()).then(|| password.to_string()),
                format: fmt,
                volume_size: [0u64, 1, 10, 100, 500, 1024].get(ui.get_split_index() as usize)
                    .filter(|&&v| v != 0).map(|&v| v << 20),
                level: Some(ui.get_create_level().round() as u32),
                include_hidden: ui.get_create_hidden(),
                store_symlinks: ui.get_create_symlinks(),
                ..CreateOptions::default()
            };
            let out = expand(&out);
            spawn(&ui, &sh, if ui.get_serbian() { "Pravim arhivu…" } else { "Creating archive…" }, move |cancel, sink| {
                create(&out, &inputs, &opts, sink, cancel).map(|s| Outcome::Created(out, s))
            });
        }
    });

    // ---- startup action requested on the command line ----
    match startup {
        Startup::Nothing => {}
        Startup::Open(p) => start_open(&ui, &sh, p),
        Startup::Create(paths) => {
            if let Err(msg) = files::apply(&ui, Picker::Files, &paths) {
                ui.set_error_text(msg.into());
            }
        }
        Startup::Extract(jobs, opts) => {
            spawn(&ui, &sh, if ui.get_serbian() { "Raspakujem…" } else { "Extracting…" }, move |cancel, sink| Ok(Outcome::Batch(batch::run(&jobs, &opts, sink, cancel))));
        }
        Startup::Compress { output, inputs, opts } => {
            spawn(&ui, &sh, if ui.get_serbian() { "Pravim arhivu…" } else { "Creating archive…" }, move |cancel, sink| {
                create(&output, &inputs, &opts, sink, cancel).map(|s| Outcome::Created(output, s))
            });
        }
    }
    Ok(ui)
}
