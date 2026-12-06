//! "Access errors" window: the folders the last scan could not read, opened
//! from the link in the status bar.

use egui::{Align, Layout, ScrollArea, Ui};

use crate::format::thousands;
use crate::i18n::{count, ru_plural};
use crate::scan::walk::{MAX_KEPT_ERRORS, ScanError};

const ROW_HEIGHT: f32 = 20.0;

#[derive(Default)]
pub struct ErrorsView {
    pub open: bool,
    /// All errors of the scan; `list` holds at most `MAX_KEPT_ERRORS`.
    count: u64,
    /// Sorted by path.
    list: Vec<ScanError>,
    /// The export button was clicked: `App` saves [`Self::list`].
    pub export: bool,
}

impl ErrorsView {
    /// Errors of a finished scan (a new scan closes the window).
    pub fn set(&mut self, count: u64, mut list: Vec<ScanError>) {
        list.sort_by(|a, b| a.path.cmp(&b.path));
        *self = Self {
            open: false,
            count,
            list,
            export: false,
        };
    }

    /// Errors of a rescan of `folder`: they replace those inside it. The
    /// count drops only by the errors kept in the list, so past
    /// `MAX_KEPT_ERRORS` it can stay too high until a whole rescan.
    pub fn replace_under(&mut self, folder: &str, count: u64, list: Vec<ScanError>) {
        let before = self.list.len();
        self.list.retain(|e| !is_under(&e.path, folder));
        let dropped = (before - self.list.len()) as u64;
        self.count = self.count.saturating_sub(dropped) + count;
        self.list.extend(list);
        self.list.sort_by(|a, b| a.path.cmp(&b.path));
        self.list.truncate(MAX_KEPT_ERRORS);
    }

    /// The unreadable folders kept, by path.
    pub fn list(&self) -> &[ScanError] {
        &self.list
    }

    /// Link in the status bar that opens the window, if there were errors.
    pub fn link(&mut self, ui: &mut Ui) {
        if self.count == 0 {
            return;
        }
        let text = count(
            self.count,
            ["access error", "access errors"],
            ["ошибка доступа", "ошибки доступа", "ошибок доступа"],
        );
        if ui
            .link(text)
            .on_hover_text(tr!("Folders that could not be read", "Папки, которые не удалось прочитать"))
            .clicked()
        {
            self.open = true;
        }
    }

    /// The window; `elevated` says whether a hint about Fast scan helps.
    pub fn show(&mut self, ctx: &egui::Context, elevated: bool) {
        if !self.open {
            return;
        }
        let mut open = self.open;
        // The title carries the count; a fixed id keeps it one window.
        let n = thousands(self.count);
        // Anchored to the middle of the app window: it stays there when
        // the app window is resized, and cannot be dragged away.
        egui::Window::new(tr!(format!("Access errors ({n})"), format!("Ошибки доступа ({n})")))
            .id(egui::Id::new("access_errors"))
            .open(&mut open)
            .default_size([640.0, 420.0])
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .collapsible(false)
            .show(ctx, |ui| {
                let n = self.count;
                ui.label(match n {
                    1 => tr!(
                        "1 folder could not be read, so its contents are missing from the chart.",
                        "Не удалось прочитать 1 папку, поэтому её содержимого нет на диаграмме."
                    )
                    .to_string(),
                    n => tr!(
                        format!(
                            "{} folders could not be read, so their contents are missing from the chart.",
                            thousands(n)
                        ),
                        format!(
                            "Не удалось прочитать {} {}, поэтому их содержимого нет на диаграмме.",
                            thousands(n),
                            ru_plural(n, "папку", "папки", "папок")
                        )
                    ),
                });
                if !elevated {
                    ui.weak(tr!(
                        "A Fast scan (as administrator, through the MFT) reads most of them.",
                        "Быстрый скан (от имени администратора, через MFT) прочитает большинство из них."
                    ));
                }
                ui.horizontal(|ui| {
                    if self.count > self.list.len() as u64 {
                        let kept = thousands(MAX_KEPT_ERRORS as u64);
                        ui.weak(tr!(
                            format!("Only the first {kept} are listed."),
                            format!("Показаны только первые {kept}.")
                        ));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .button(tr!("Export…", "Экспорт…"))
                            .on_hover_text(tr!(
                                "Save the list as a CSV file, which Excel opens",
                                "Сохранить список в файл CSV, который открывается в Excel"
                            ))
                            .clicked()
                        {
                            self.export = true;
                        }
                        if ui.button(tr!("Copy list", "Копировать список")).clicked() {
                            let text: String = self
                                .list
                                .iter()
                                .map(|e| format!("{}\t{}\n", e.path, e.message))
                                .collect();
                            ui.ctx().copy_text(text);
                        }
                    });
                });
                ui.separator();
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, ROW_HEIGHT, self.list.len(), |ui, range| {
                        for e in &self.list[range] {
                            row(ui, e);
                        }
                    });
            });
        self.open = open;
    }
}

/// Whether `path` is `folder` or inside it, ignoring case.
fn is_under(path: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches('\\');
    path.get(..folder.len()).is_some_and(|head| head.eq_ignore_ascii_case(folder))
        && matches!(path.as_bytes().get(folder.len()), None | Some(b'\\'))
}

/// One error: the folder's path, and the reason on the right.
fn row(ui: &mut Ui, e: &ScanError) {
    ui.horizontal(|ui| {
        ui.set_min_height(ROW_HEIGHT);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.weak(&e.message);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                // A truncated label shows the full path on hover by itself.
                let path = ui.add(egui::Label::new(&e.path).truncate().sense(egui::Sense::click()));
                path.context_menu(|ui| {
                    if ui.button(tr!("Show in Explorer", "Показать в Проводнике")).clicked() {
                        crate::scan::win::open_in_explorer(&e.path, false);
                        ui.close();
                    }
                    if ui.button(tr!("Copy path", "Копировать путь")).clicked() {
                        ui.ctx().copy_text(e.path.clone());
                        ui.close();
                    }
                });
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(path: &str) -> ScanError {
        ScanError {
            path: path.into(),
            message: "denied".into(),
        }
    }

    #[test]
    fn a_folder_rescan_replaces_its_errors() {
        assert!(is_under(r"C:\A\B", r"C:\a"));
        assert!(is_under(r"C:\A", r"c:\a\"));
        assert!(!is_under(r"C:\AB", r"C:\A"));
        assert!(is_under(r"C:\X", r"C:\"));

        let mut v = ErrorsView::default();
        v.set(5, vec![err(r"C:\A\x"), err(r"C:\B"), err(r"C:\A\y")]);
        v.replace_under(r"C:\A", 1, vec![err(r"C:\A\z")]);
        // Two kept errors under C:\A went, one came; the two not kept stay.
        assert_eq!(v.count, 4);
        let paths: Vec<_> = v.list().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, [r"C:\A\z", r"C:\B"]);
    }
}