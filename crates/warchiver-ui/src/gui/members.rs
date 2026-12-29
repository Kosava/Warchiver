use super::*;

pub(super) fn display(ui: &MainWindow, st: &mut State) {
    ui.set_nested(st.parent.is_some());
    ui.set_editable_zip(st.editable);
    ui.set_archive_title(st.title.clone());
    ui.set_filter_text(st.filter.as_str().into());
    ui.set_flat_view(st.flat);
    let n = st.entries.len();
    ui.set_status(
        if ui.get_serbian() {
            format!("Broj stavki: {n}")
        } else {
            format!("{n} entries")
        }
        .into(),
    );
    rebuild(ui, st);
}

pub(super) fn open(ui: &MainWindow, sh: &Shared, row: Row) {
    let st = lock(sh);
    let Some(archive) = st.archive.clone() else {
        return;
    };
    let sr = ui.get_serbian();
    if row.suspicious || row.kind != warchiver_core::EntryKind::File {
        ui.set_error_text(
            if sr {
                "Pregled je dostupan samo za obične datoteke sa bezbednom putanjom."
            } else {
                "Preview requires a regular file with a safe path."
            }
            .into(),
        );
        return;
    }
    let nested = files::archive_name(Path::new(&row.path));
    if nested
        && std::iter::successors(st.parent.as_deref(), |parent| parent.parent.as_deref()).count()
            >= 4
    {
        ui.set_error_text(
            if sr {
                "Najviše četiri nivoa arhiva."
            } else {
                "Up to four nested archives."
            }
            .into(),
        );
        return;
    }
    let password = st.password.clone();
    drop(st);
    spawn(
        ui,
        sh,
        if sr {
            "Otvaram stavku…"
        } else {
            "Opening member…"
        },
        move |cancel, sink| {
            if nested {
                let temp = warchiver_core::preview::open_nested(
                    &archive,
                    &row.path,
                    password.as_deref(),
                    sink,
                    cancel,
                )?;
                let entries = warchiver_core::list(&temp.path, &ListOptions::default(), cancel)?;
                Ok(Outcome::Nested(temp, entries))
            } else {
                let text = warchiver_core::preview::preview(
                    &archive,
                    &row.path,
                    password.as_deref(),
                    cancel,
                )?;
                Ok(Outcome::Preview(row.path, text))
            }
        },
    );
}

pub(super) fn connect(ui: &MainWindow, sh: &Shared) {
    ui.on_back_requested({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move || {
            let Some(ui) = w.upgrade() else { return };
            if ui.get_busy() {
                return;
            }
            let mut st = lock(&sh);
            if let Some(parent) = st.parent.take() {
                *st = *parent;
                ui.set_error_text(SharedString::new());
                display(&ui, &mut st);
            }
        }
    });
    ui.on_remove_requested({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move || {
            let Some(ui) = w.upgrade() else { return };
            let st = lock(&sh);
            if !st.editable || st.selected.is_empty() || ui.get_busy() {
                return;
            }
            ui.set_remove_names(
                st.selected
                    .iter()
                    .map(|p| p.escape_debug().to_string())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .into(),
            );
            ui.set_show_remove(true);
        }
    });
    ui.on_edit_confirmed({
        let (w, sh) = (ui.as_weak(), sh.clone());
        move |remove| {
            let Some(ui) = w.upgrade() else { return };
            let st = lock(&sh);
            if !st.editable || ui.get_busy() {
                return;
            }
            let Some(path) = st.archive.clone() else {
                return;
            };
            let mut add = Vec::new();
            let mut names = Vec::new();
            if remove {
                names.extend(st.selected.iter().cloned());
            } else {
                add.extend(
                    ui.get_zip_inputs()
                        .lines()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(expand),
                );
            }
            drop(st);
            spawn(
                &ui,
                &sh,
                if ui.get_serbian() {
                    "Menjam ZIP…"
                } else {
                    "Updating ZIP…"
                },
                move |cancel, sink| {
                    warchiver_core::create::edit_zip(&path, &add, &names, sink, cancel)?;
                    Ok(Outcome::Edited(path))
                },
            );
        }
    });
}
