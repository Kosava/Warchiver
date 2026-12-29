use super::{MainWindow, Theme};
use slint::ComponentHandle;
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq)]
struct Settings {
    serbian: bool,
    dark: bool,
    compact: bool,
}

fn path() -> Option<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .map(|dir| dir.join("warchiver/settings.conf"))
}

impl Settings {
    fn read(data: &str) -> Self {
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .filter_map(|key| env::var(key).ok())
            .find(|v| !v.is_empty())
            .unwrap_or_default();
        let mut settings = Self {
            serbian: locale.starts_with("sr"),
            dark: true,
            compact: false,
        };
        for line in data.lines() {
            match line.trim() {
                "language=sr" => settings.serbian = true,
                "language=en" => settings.serbian = false,
                "theme=light" => settings.dark = false,
                "theme=dark" => settings.dark = true,
                "density=compact" => settings.compact = true,
                "density=comfortable" => settings.compact = false,
                _ => (),
            }
        }
        settings
    }

    fn save(&self, file: &Path) -> io::Result<()> {
        let dir = file.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(tmp, "language={}", if self.serbian { "sr" } else { "en" })?;
        writeln!(tmp, "theme={}", if self.dark { "dark" } else { "light" })?;
        writeln!(
            tmp,
            "density={}",
            if self.compact {
                "compact"
            } else {
                "comfortable"
            }
        )?;
        tmp.persist(file)?;
        Ok(())
    }

    fn apply(&self, ui: &MainWindow) {
        if let Err(e) = slint::select_bundled_translation(if self.serbian { "sr" } else { "en" }) {
            ui.set_error_text(e.to_string().into());
            return;
        }
        ui.set_serbian(self.serbian);
        ui.set_dark(self.dark);
        ui.global::<Theme>().set_dark(self.dark);
        ui.set_compact(self.compact);
    }
}

fn load() -> Settings {
    let text = path()
        .and_then(|p| fs::read_to_string(p).ok())
        .unwrap_or_default();
    Settings::read(&text)
}

pub(crate) fn extract_title() -> &'static str {
    if load().serbian {
        "Raspakuj arhive u"
    } else {
        "Extract archives to"
    }
}

pub(super) fn connect(ui: &MainWindow) {
    load().apply(ui);
    let w = ui.as_weak();
    ui.on_save_settings(move |serbian, dark, compact| {
        let Some(ui) = w.upgrade() else { return };
        let settings = Settings {
            serbian,
            dark,
            compact,
        };
        settings.apply(&ui);
        let result = path()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
            .and_then(|file| settings.save(&file));
        match result {
            Ok(()) => ui.set_status(
                if serbian {
                    "Podešavanja su sačuvana"
                } else {
                    "Settings saved"
                }
                .into(),
            ),
            Err(e) => {
                let msg = if serbian {
                    "Podešavanja nisu sačuvana"
                } else {
                    "Settings not saved"
                };
                ui.set_error_text(format!("{msg} — {e}").into());
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_roundtrip_and_replace() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("warchiver/settings.conf");
        for data in [
            "language=sr\ntheme=light\ndensity=compact",
            "language=en\ntheme=dark\ndensity=comfortable",
        ] {
            let settings = Settings::read(data);
            settings.save(&path).unwrap();
            let text = fs::read_to_string(&path).unwrap();
            assert_eq!(text.trim(), data);
            assert_eq!(Settings::read(&text), settings);
        }
    }
}
