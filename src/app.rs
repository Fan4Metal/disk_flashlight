//! Application state and the eframe `App` implementation.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use egui::{Key, Modifiers};

use crate::format::human_size;
use crate::history::History;
use crate::layout;
use crate::model::{Metric, Model, NO_NODE};
use crate::scan::win::{DiskSpace, Drive};
use crate::scan::{self, Method, ScanHandle};
use crate::settings::Settings;
use crate::ui::about::AboutDialog;
use crate::ui::{DANGER, ItemCommand, SideView};
use crate::ui::chart::{ChartAction, ChartView};
use crate::ui::errors::ErrorsView;
use crate::ui::path_field::PathField;
use crate::ui::files::FilesView;
use crate::ui::search::SearchView;
use crate::ui::types::TypesView;
use crate::ui::tree::TreeView;
use crate::update::Updates;

pub struct App {
    /// The quit under way is for the update's installer, started by
    /// `on_exit` after eframe's save.
    installing_update: bool,
    /// Light, dark or as in Windows (the toolbar's theme button).
    pub theme: egui::ThemePreference,
    pub model: Option<Arc<Model>>,
    pub scan: Option<ScanHandle>,
    /// Drives for the picker, by letter; each is added once its (possibly
    /// slow, for a network drive) query on a background thread returns.
    pub drives: Vec<Drive>,
    drive_rx: crossbeam_channel::Receiver<Option<Drive>>,
    /// Root of the drive selected in the picker (`C:\`).
    pub drive: Option<String>,
    pub custom_path: String,
    pub nav: History,
    pub metric: Metric,
    pub chart: ChartView,
    pub tree: TreeView,
    pub files: FilesView,
    pub search: SearchView,
    pub types: TypesView,
    pub side: SideView,
    pub tree_hovered: Option<u32>,
    pub about: AboutDialog,
    /// Update check (off unless enabled in the About window).
    pub updates: Updates,
    /// Folders the last scan could not read.
    pub errors: ErrorsView,
    pub status: String,
    /// Process has administrator rights (enables the MFT scanner).
    pub elevated: bool,
    /// Capacity and free space when the scan covers a whole volume (or
    /// network share), for the free-space sector.
    pub disk: Option<DiskSpace>,
    /// Item waiting for the user to confirm its deletion, in that model.
    confirm_delete: Option<(Arc<Model>, u32)>,
    /// Deletion running on a background thread.
    deleting: Option<Deleting>,
    /// "Choose folder…" was picked: open the folder dialog.
    pub choose_folder: bool,
    /// The toolbar's path field.
    pub path_edit: PathField,
    /// Icon of the start screen, rasterised on first show.
    start_icon: Option<egui::TextureHandle>,
    /// Folders scanned recently, newest first, offered in the drive picker.
    pub recent: Vec<String>,
    /// Theme of the last frame, to notice a change.
    shown_theme: Option<egui::Theme>,
    /// Repaint the window caption on this frame (see `follow_theme`).
    refresh_caption: bool,
    /// Minimum window width last set from the toolbar (`fit_min_width`).
    pub min_width: f32,
    /// The main window, if it is a Win32 one.
    hwnd: Option<isize>,
    /// The window is cloaked until it has painted a few frames (see
    /// `uncloak`): the time it is shown anyway, the frame it was cloaked
    /// in, whether it is to be maximized first.
    cloak: Option<(Instant, u64, bool)>,
}

/// Smallest window size in points; the width grows to what the toolbar
/// needs (`App::fit_min_width`).
pub const MIN_WINDOW: [f32; 2] = [640.0, 420.0];

/// Frames the window paints, cloaked, before it is shown.
const PAINTED_TO_SHOW: u64 = 3;
/// How long the window stays cloaked at most.
const UNCLOAK_TIMEOUT: Duration = Duration::from_secs(1);

/// The handle of `window` if it is a Win32 window (`eframe::CreationContext`
/// and `eframe::Frame` both have one).
fn window_hwnd(window: &impl raw_window_handle::HasWindowHandle) -> Option<isize> {
    match window.window_handle().ok()?.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
        _ => None,
    }
}

/// Number of folders kept in [`App::recent`].
pub const MAX_RECENT: usize = 8;

/// Put `path` at the front of the recent folders `list`, dropping an older
/// entry for the same folder and anything past [`MAX_RECENT`]. Drive roots
/// are left out: the drive picker lists them anyway.
pub fn push_recent(list: &mut Vec<String>, path: &str) {
    if path.is_empty() || drive_root_of(path).is_some() {
        return;
    }
    list.retain(|p| !same_path(p, path));
    list.insert(0, path.to_string());
    list.truncate(MAX_RECENT);
}

/// A move to the Recycle Bin in progress.
struct Deleting {
    /// Model the item belongs to; if another replaced it meanwhile (a
    /// rescan), it is not edited.
    model: Arc<Model>,
    id: u32,
    path: String,
    rx: crossbeam_channel::Receiver<Result<(), String>>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Option<PathBuf>) -> Self {
        // Solid scroll bars take their own width; the default floating ones
        // are drawn over the right edge of list rows (sizes).
        cc.egui_ctx
            .all_styles_mut(|s| s.spacing.scroll = egui::style::ScrollStyle::solid());
        let settings = cc.storage.map(Settings::load).unwrap_or_default();
        // Before any text is made.
        crate::i18n::set_lang(settings.language.resolve());
        cc.egui_ctx.set_theme(settings.theme);
        let (tx, drive_rx) = crossbeam_channel::unbounded();
        for root in scan::win::drive_roots() {
            let (tx, ctx) = (tx.clone(), cc.egui_ctx.clone());
            let spawned = std::thread::Builder::new()
                .name(format!("drive {root}"))
                .spawn(move || {
                    let _ = tx.send(scan::win::drive_info(&root));
                    ctx.request_repaint();
                });
            if let Err(e) = spawned {
                log::warn!("drive query thread: {e}");
            }
        }
        // The last scanned path is only offered in the path field: nothing is
        // selected in the drive picker and nothing is scanned (a slow or
        // network drive would start working unasked).
        let last_path = settings.last_path.unwrap_or_default();
        // eframe shows the window after its first frame, but Windows shows
        // it before that frame reaches DWM: white for a moment. So it is
        // cloaked while still hidden and shown by `uncloak`.
        let hwnd = window_hwnd(cc);
        // Dragging the window repaints nothing; DF_MOVE_REPAINT=1 brings
        // back egui's repaint at every step, for comparison.
        if let Some(hwnd) = hwnd
            && std::env::var("DF_MOVE_REPAINT").is_err()
        {
            scan::win::quiet_moves(hwnd);
        }
        let cloak = hwnd.map(|hwnd| {
            scan::win::cloak(hwnd, true);
            let frame = cc.egui_ctx.cumulative_frame_nr();
            let maximized = crate::MAXIMIZE_WHEN_SHOWN.load(Ordering::Relaxed);
            (Instant::now() + UNCLOAK_TIMEOUT, frame, maximized)
        });
        let mut app = Self {
            installing_update: false,
            theme: settings.theme,
            model: None,
            scan: None,
            drives: Vec::new(),
            drive_rx,
            drive: None,
            custom_path: last_path,
            nav: History::default(),
            metric: settings.metric,
            chart: ChartView::default(),
            tree: TreeView::default(),
            files: FilesView::default(),
            search: SearchView::default(),
            types: TypesView::default(),
            side: settings.side_view,
            tree_hovered: None,
            about: AboutDialog::default(),
            updates: Updates::new(settings.check_updates, settings.last_update_check),
            errors: ErrorsView::default(),
            status: tr!("Ready", "Готово").into(),
            elevated: scan::win::is_elevated(),
            disk: None,
            confirm_delete: None,
            deleting: None,
            choose_folder: false,
            path_edit: PathField::default(),
            start_icon: None,
            recent: settings.recent,
            shown_theme: None,
            refresh_caption: false,
            min_width: MIN_WINDOW[0],
            hwnd,
            cloak,
        };
        app.chart.palette.mode = settings.color_mode;
        app.chart.params.max_depth = settings.rings;
        app.about.lang = settings.language;
        app.tree.follow_hover = settings.follow_in_tree;
        app.search.whole_word = settings.search_whole_word;
        app.search.kind = settings.search_kind;
        app.search.sort = settings.search_sort;
        app.files.sort = settings.files_sort;
        app.files.older_than = settings.files_older_than;
        app.updates.start_if_due(&cc.egui_ctx);
        if let Some(p) = initial {
            app.start_scan(p);
        }
        app
    }

    pub fn start_scan(&mut self, path: PathBuf) {
        // `D:` typed or picked anywhere means the drive's root, not the
        // current directory on it.
        let path = crate::normalize(&path.to_string_lossy());
        // A mistyped path must not cost the results on screen. Network
        // paths are left to the scan thread: a server that is away can
        // take long to answer.
        if !is_remote(&self.drives, &path) {
            let problem = match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() => None,
                Ok(_) => Some(tr!("not a folder", "это не папка").to_string()),
                Err(e) => Some(e.to_string()),
            };
            if let Some(problem) = problem {
                self.status = tr!(
                    format!("Cannot scan {}: {problem}", path.display()),
                    format!("Не удаётся просканировать {}: {problem}", path.display())
                );
                return;
            }
        }
        if let Some(h) = &self.scan {
            h.cancel();
        }
        // Another drive or folder: its old results go at once, and the
        // spinner shows until the new ones arrive. A rescan of the same
        // path keeps them, and then the current folder and the history.
        let path_str = path.to_string_lossy();
        if self.model.as_ref().is_some_and(|m| !same_path(&m.root_path, &path_str)) {
            self.clear_model();
        }
        self.status = tr!(format!("Scanning {}", path.display()), format!("Сканирование {}", path.display()));
        self.scan = Some(scan::start(path));
    }

    /// The system's folder dialog, modal to the window, starting at the
    /// current scan; the chosen folder is scanned.
    fn pick_folder(&mut self, parent: &eframe::Frame) {
        let start = self
            .model
            .as_ref()
            .map(|m| m.root_path.clone())
            .or_else(|| self.drive.clone())
            .unwrap_or_else(|| self.custom_path.trim().to_string());
        let mut dialog = rfd::FileDialog::new()
            .set_title(tr!("Choose a folder to scan", "Выберите папку для сканирования"))
            .set_parent(parent);
        if !start.is_empty() {
            dialog = dialog.set_directory(&start);
        }
        if let Some(dir) = dialog.pick_folder() {
            let path = dir.to_string_lossy().into_owned();
            self.drive = drive_root_of(&path);
            self.custom_path = path;
            self.start_scan(dir);
        }
    }

    /// Save `rows` rows as CSV where the user picks in the system's
    /// dialog, offering `name`; `write` writes them. The outcome goes to
    /// the status bar.
    fn export_csv(
        &mut self,
        parent: &eframe::Frame,
        name: &str,
        rows: usize,
        write: impl FnOnce(&mut dyn std::io::Write, char, i64) -> std::io::Result<()>,
    ) {
        let Some(path) = rfd::FileDialog::new()
            .set_title(tr!("Save the list as CSV", "Сохранить список в CSV"))
            .add_filter("CSV", &["csv"])
            .set_file_name(name)
            .set_parent(parent)
            .save_file()
        else {
            return;
        };
        let file = path.display();
        let sep = scan::win::list_separator();
        self.status = match crate::export::save(&path, |w, offset| write(w, sep, offset)) {
            Ok(()) => {
                let rows = crate::i18n::count(rows as u64, ["row", "rows"], ["строка", "строки", "строк"]);
                tr!(format!("Saved {file} ({rows})"), format!("Файл {file} сохранён ({rows})"))
            }
            Err(e) => tr!(format!("Cannot save {file}: {e}"), format!("Не удалось сохранить {file}: {e}")),
        };
    }

    /// [`Self::export_csv`] for a list of files and folders.
    fn export_items(&mut self, parent: &eframe::Frame, model: &Model, ids: &[u32], name: &str) {
        self.export_csv(parent, name, ids.len(), |w, sep, offset| {
            crate::export::write_items(w, model, ids, sep, offset)
        });
    }

    /// Show no scan result: the chart, the tree and the lists go.
    fn clear_model(&mut self) {
        self.model = None;
        self.nav.reset();
        self.tree.reset();
        self.files.reset();
        self.search.reset();
        self.types.reset();
        self.chart.invalidate();
        self.tree_hovered = None;
        self.disk = None;
        self.errors = ErrorsView::default();
        self.confirm_delete = None;
    }

    pub fn rescan(&mut self) {
        let path = self
            .model
            .as_ref()
            .map(|m| PathBuf::from(&m.root_path))
            .or_else(|| self.drive.as_ref().map(PathBuf::from));
        if let Some(p) = path {
            self.start_scan(p);
        }
    }

    /// Scan folder `id` (for a file, its folder) of the current results
    /// again and put what is found in its place; the scanned folder itself
    /// is a whole rescan.
    pub fn rescan_folder(&mut self, id: u32) {
        let Some(model) = self.model.clone() else {
            return self.rescan();
        };
        if id as usize >= model.len() {
            return;
        }
        let n = model.node(id);
        let id = if n.is_dir { id } else { n.parent };
        if id == 0 {
            return self.rescan();
        }
        if self.scan.is_some() {
            self.status = tr!("Another scan is still running", "Предыдущее сканирование ещё не закончено").into();
            return;
        }
        let path = model.path(id);
        self.status = tr!(format!("Scanning {path}"), format!("Сканирование {path}"));
        self.scan = Some(scan::start_folder(model, id));
    }

    /// The folder in the centre of the chart scanned again (F5).
    pub fn rescan_centre(&mut self) {
        self.rescan_folder(self.nav.root);
    }

    /// Add drives whose background query has returned.
    fn poll_drives(&mut self) {
        while let Ok(info) = self.drive_rx.try_recv() {
            if let Some(d) = info {
                let at = self.drives.partition_point(|x| x.root < d.root);
                self.drives.insert(at, d);
            }
        }
    }

    fn poll_scan(&mut self, ctx: &egui::Context) {
        let Some(h) = &self.scan else { return };
        match h.try_result() {
            None => {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Some(Ok((model, info))) if h.base.is_some() => {
                let secs = h.started.elapsed().as_secs_f32();
                let (_, _, _, errors) = h.progress.snapshot();
                let failed = h.progress.take_failed();
                let path = h.path.display().to_string();
                let Some((base, id)) = h.base.clone() else { return };
                let unchanged = self.model.as_ref().is_some_and(|m| Arc::ptr_eq(m, &base));
                self.scan = None;
                if !unchanged {
                    // A deletion replaced the model meanwhile.
                    self.status = tr!(
                        format!("{path} was not updated: the results changed meanwhile; rescan it again"),
                        format!("{path} не обновлена: результаты за это время изменились; обновите её снова")
                    );
                    return;
                }
                if info.gone {
                    self.status = tr!(
                        format!("{path} no longer exists and was removed from the results"),
                        format!("Папки {path} больше нет, она убрана из результатов")
                    );
                    self.errors.replace_under(&path, 0, Vec::new());
                } else {
                    let (files, dirs) = model
                        .find_item(&base.rel_path(id))
                        .map_or((0, 0), |id| (model.node(id).files as u64, model.node(id).dirs as u64));
                    let method = match info.method {
                        Method::Mft => "MFT",
                        Method::Walk => tr!("directory walk", "обход папок"),
                    };
                    self.status = tr!(
                        format!(
                            "Rescanned {path}: {} / {} in {secs:.1} s via {method}",
                            crate::i18n::files(files),
                            crate::i18n::folders(dirs)
                        ),
                        format!(
                            "Папка {path} обновлена: {}, {} за {} с ({method})",
                            crate::i18n::files(files),
                            crate::i18n::folders(dirs),
                            format!("{secs:.1}").replace('.', ",")
                        )
                    );
                    self.errors.replace_under(&path, errors, failed);
                }
                self.set_model(model);
            }
            Some(Ok((model, info))) => {
                let secs = h.started.elapsed().as_secs_f32();
                let (_, _, _, errors) = h.progress.snapshot();
                let root = model.node(0);
                let method = match info.method {
                    Method::Mft => "MFT",
                    Method::Walk => tr!("directory walk", "обход папок"),
                };
                // Errors are shown by a link next to the status.
                let (files, dirs) = (root.files as u64, root.dirs as u64);
                self.status = tr!(
                    format!(
                        "Scanned {} / {} in {secs:.1} s via {method}",
                        crate::i18n::files(files),
                        crate::i18n::folders(dirs)
                    ),
                    format!(
                        "Просканировано: {}, {} за {} с ({method})",
                        crate::i18n::files(files),
                        crate::i18n::folders(dirs),
                        format!("{secs:.1}").replace('.', ",")
                    )
                );
                self.errors.set(errors, h.progress.take_failed());
                if let Some(reason) = info.fallback_reason {
                    log::info!("MFT fallback: {reason}");
                }
                // Reflect the scanned volume in the drive picker; a folder
                // scan shows no drive there, but joins the recent folders.
                self.drive = drive_root_of(&model.root_path);
                push_recent(&mut self.recent, &model.root_path);
                self.set_model(model);
                self.scan = None;
            }
            Some(Err(_)) if h.progress.cancel.load(std::sync::atomic::Ordering::Relaxed) => {
                self.status = tr!("Scan cancelled", "Сканирование отменено").into();
                self.scan = None;
            }
            Some(Err(e)) => {
                self.status = tr!(format!("Scan failed: {e}"), format!("Сканирование не удалось: {e}"));
                self.scan = None;
            }
        }
    }

    /// Show `model`, a new scan or an edited copy of the current one. The
    /// same path keeps the current folder (or its closest surviving
    /// ancestor), the history and what the views show, items matched by
    /// path; anything else starts at the root.
    fn set_model(&mut self, model: Model) {
        let model = Arc::new(model);
        match self.model.take() {
            Some(old) if same_path(&old.root_path, &model.root_path) => {
                self.nav.remap(|id| model.find_dir(&old.rel_path(id)));
                let map = |id: u32| model.find_item(&old.rel_path(id));
                self.tree.remap(map);
                self.files.remap(map);
                self.search.remap(map);
                self.types.remap(&old, &model, map);
                self.chart.remap(map);
                // An open confirmation stays with its item.
                self.confirm_delete = self
                    .confirm_delete
                    .take()
                    .filter(|(m, _)| Arc::ptr_eq(m, &old))
                    .and_then(|(_, id)| map(id))
                    .map(|id| (model.clone(), id));
            }
            _ => {
                self.nav.reset();
                self.tree.reset();
                self.files.reset();
                self.search.reset();
                self.types.reset();
                self.chart.invalidate();
                self.tree.reveal(&model, self.nav.root);
            }
        }
        self.tree_hovered = None;
        let root = std::path::Path::new(&model.root_path);
        self.disk = if root.parent().is_none() {
            scan::win::disk_space(root)
        } else {
            None
        };
        self.model = Some(model);
    }

    /// Carry out a context-menu command on an item of the current model.
    fn run_command(&mut self, command: ItemCommand, ctx: &egui::Context) {
        let Some(model) = self.model.clone() else { return };
        match command {
            ItemCommand::OpenInExplorer(id) => {
                scan::win::open_in_explorer(&model.path(id), model.node(id).is_dir);
            }
            ItemCommand::Properties(id) => {
                let path = model.path(id);
                if !scan::win::show_properties(&path) {
                    self.status = tr!(
                        format!("No properties available for {path}"),
                        format!("Свойства недоступны: {path}")
                    );
                }
            }
            ItemCommand::CopyPath(id) => {
                let path = model.path(id);
                ctx.copy_text(path.clone());
                self.status = tr!(format!("Copied {path}"), format!("Скопирован путь {path}"));
            }
            ItemCommand::Rescan(id) => self.rescan_folder(id),
            ItemCommand::Delete(id) if id != 0 => {
                if self.deleting.is_some() {
                    self.status = tr!("Another deletion is still running", "Предыдущее удаление ещё не закончено").into();
                } else {
                    self.confirm_delete = Some((model, id));
                }
            }
            ItemCommand::Delete(_) => {}
        }
    }

    /// The confirmation dialog for `confirm_delete`; on "Move to Recycle
    /// Bin" the deletion starts on a background thread.
    fn show_confirm_delete(&mut self, ctx: &egui::Context) {
        let Some((model, id)) = self.confirm_delete.clone() else { return };
        let n = model.node(id);
        let (mut confirm, mut cancel) = (false, false);
        let modal = egui::Modal::new(egui::Id::new("confirm_delete")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading(tr!("Move to the Recycle Bin?", "Переместить в корзину?"));
            ui.add_space(6.0);
            ui.strong(format!("{}{}", model.name(id), if n.is_dir { "\\" } else { "" }));
            ui.label(if n.is_dir {
                let (files, dirs) = (crate::i18n::files(n.files as u64), crate::i18n::folders(n.dirs as u64));
                tr!(
                    format!("{} in {files} and {dirs}", human_size(n.size)),
                    format!("{}: {files}, {dirs}", human_size(n.size))
                )
            } else {
                human_size(n.size)
            });
            ui.add(egui::Label::new(egui::RichText::new(model.path(id)).weak()).wrap());
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let text = |s: &str| egui::RichText::new(s).size(16.0);
                let delete = egui::Button::new(
                    text(tr!("Move to Recycle Bin", "В корзину")).color(egui::Color32::WHITE),
                )
                    .fill(DANGER)
                    .min_size(egui::vec2(180.0, 34.0));
                confirm = ui.add(delete).clicked();
                cancel = ui
                    .add(egui::Button::new(text(tr!("Cancel", "Отмена"))).min_size(egui::vec2(100.0, 34.0)))
                    .clicked();
            });
        });
        if cancel || modal.should_close() {
            self.confirm_delete = None;
        } else if confirm {
            self.confirm_delete = None;
            // A rescan may have replaced the model while the dialog was open.
            if self.model.as_ref().is_some_and(|m| Arc::ptr_eq(m, &model)) {
                self.start_delete(model, id, ctx);
            } else {
                self.status = tr!(
                    format!("{} was not deleted: the results changed meanwhile; choose it again", model.path(id)),
                    format!("{} не удалено: результаты за это время обновились; выберите заново", model.path(id))
                );
            }
        }
    }

    fn start_delete(&mut self, model: Arc<Model>, id: u32, ctx: &egui::Context) {
        let path = model.path(id);
        let (tx, rx) = crossbeam_channel::bounded(1);
        let (p, ctx) = (path.clone(), ctx.clone());
        let spawned = std::thread::Builder::new().name("recycle".into()).spawn(move || {
            let _ = tx.send(scan::win::recycle(&p));
            ctx.request_repaint();
        });
        if let Err(e) = spawned {
            self.status = tr!(format!("Could not start deleting: {e}"), format!("Не удалось начать удаление: {e}"));
            return;
        }
        self.status = tr!(
            format!("Moving {path} to the Recycle Bin…"),
            format!("Перемещение {path} в корзину…")
        );
        self.deleting = Some(Deleting { model, id, path, rx });
    }

    /// Finish a deletion: what is gone from disk leaves the model too.
    fn poll_delete(&mut self) {
        let Some(d) = &self.deleting else { return };
        let Ok(result) = d.rx.try_recv() else { return };
        let Some(d) = self.deleting.take() else { return };
        let gone = std::fs::symlink_metadata(&d.path).is_err();
        let size = human_size(d.model.node(d.id).metric(self.metric));
        self.status = match (gone, result) {
            (true, _) => tr!(
                format!("Moved {} ({size}) to the Recycle Bin", d.path),
                format!("Перемещено в корзину: {} ({size})", d.path)
            ),
            (false, Err(e)) => tr!(
                format!("{} was not deleted: {e}", d.path),
                format!("Не удалось удалить {}: {e}", d.path)
            ),
            (false, Ok(())) => tr!(
                format!("{} was not deleted completely; rescan to update", d.path),
                format!("Удалено не полностью: {}; для обновления просканируйте заново", d.path)
            ),
        };
        // A rescan of the same folder may have replaced the model meanwhile:
        // the item is then found by its path.
        let current = self.model.as_ref().and_then(|m| {
            let id = if Arc::ptr_eq(m, &d.model) {
                Some(d.id)
            } else if same_path(&m.root_path, &d.model.root_path) {
                m.find_item(&d.model.rel_path(d.id)).filter(|&id| id != 0)
            } else {
                None
            };
            id.map(|id| (m.clone(), id))
        });
        if gone && let Some((m, id)) = current {
            self.set_model(m.without(id));
        }
    }

    /// Path being scanned or last scanned: a running scan wins over the
    /// loaded result, which wins over the drive picker. A folder of the
    /// results being rescanned does not count: the target stays the same.
    pub fn scan_target(&self) -> Option<String> {
        self.scan
            .as_ref()
            .filter(|h| h.base.is_none())
            .map(|h| h.path.display().to_string())
            .or_else(|| self.model.as_ref().map(|m| m.root_path.clone()))
            .or_else(|| self.drive.clone())
    }

    /// Whether the current target would go through the MFT scanner after an
    /// elevated restart: it is on a local NTFS drive.
    pub fn target_on_ntfs(&self) -> bool {
        let Some(target) = self.scan_target() else {
            return false;
        };
        let Some(letter) = scan::mft::drive_letter(std::path::Path::new(&target)) else {
            return false;
        };
        self.drives.iter().any(|d| {
            d.root.starts_with(letter)
                && d.kind != scan::win::DriveKind::Remote
                && d.fs.eq_ignore_ascii_case("NTFS")
        })
    }

    /// Restart elevated (UAC prompt) so the MFT scanner can be used, keeping
    /// the current scan target unless it is on the network: an elevated
    /// process does not see mapped drives, and a network path is walked
    /// anyway. Closes this window on success.
    pub fn relaunch_as_admin(&mut self, ctx: &egui::Context) {
        let target = self
            .scan_target()
            .filter(|t| !is_remote(&self.drives, std::path::Path::new(t)))
            .unwrap_or_default();
        if scan::win::relaunch_elevated(&quote_arg(&target)) {
            if let Some(h) = &self.scan {
                h.cancel();
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            self.status = tr!("Elevation was cancelled", "Запуск с правами администратора отменён").into();
        }
    }

    pub fn navigate(&mut self, id: u32) {
        if self.nav.navigate(id) {
            self.after_root_change();
        } else if let Some(m) = &self.model {
            // Already the centre (a file of it was clicked): the tree may
            // have been collapsed meanwhile, so show the centre in it again.
            self.tree.expand_to(m, id);
        }
    }

    fn after_root_change(&mut self) {
        if let Some(m) = &self.model {
            self.tree.reveal(m, self.nav.root);
        }
    }

    pub fn go_back(&mut self) {
        if self.nav.back() {
            self.after_root_change();
        }
    }

    pub fn go_forward(&mut self) {
        if self.nav.forward() {
            self.after_root_change();
        }
    }

    pub fn go_up(&mut self) {
        let Some(m) = &self.model else { return };
        let parent = m.node(self.nav.root).parent;
        if parent != NO_NODE {
            self.navigate(parent);
        }
    }

    /// Scan what was dropped on the window (the first item, if several):
    /// a folder or a drive, or the folder of a file.
    fn handle_drop(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        let Some(path) = dropped else { return };
        let target = drop_target(&path);
        let text = target.to_string_lossy().into_owned();
        self.drive = drive_root_of(&text);
        self.custom_path = text;
        self.start_scan(target);
    }

    /// While something is dragged over the window: a veil over it saying
    /// what a drop would scan.
    fn drop_overlay(&self, ctx: &egui::Context) {
        let hovered = ctx.input(|i| i.raw.hovered_files.first().map(|f| f.path.clone()));
        let Some(path) = hovered else { return };
        let target = path.as_deref().map(drop_target);
        let rect = ctx.content_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop")));
        painter.rect_filled(rect, 0.0, egui::Color32::from_black_alpha(150));
        let c = rect.center();
        painter.text(
            c - egui::vec2(0.0, 16.0),
            egui::Align2::CENTER_CENTER,
            tr!("Drop to scan", "Отпустите, чтобы просканировать"),
            egui::FontId::proportional(28.0),
            egui::Color32::WHITE,
        );
        if let Some(target) = target {
            painter.text(
                c + egui::vec2(0.0, 20.0),
                egui::Align2::CENTER_CENTER,
                target.display().to_string(),
                egui::FontId::proportional(16.0),
                egui::Color32::from_gray(220),
            );
        }
    }

    /// Bring the window caption in line with the theme. egui passes a new
    /// theme to the window at the end of the frame it changed in, and
    /// Windows applies it to the caption only on the next repaint of the
    /// frame, so the frame after the change asks for one.
    fn follow_theme(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.refresh_caption)
            && let Some(hwnd) = self.hwnd
        {
            scan::win::refresh_caption(hwnd);
        }
        let theme = ctx.theme();
        if self.shown_theme.is_some_and(|t| t != theme) {
            self.refresh_caption = true;
            ctx.request_repaint();
        }
        self.shown_theme = Some(theme);
    }

    /// Show the window cloaked in `App::new` once it has painted a few
    /// frames and, when it is to be maximized, is maximized; after
    /// `UNCLOAK_TIMEOUT` in any case.
    fn uncloak(&mut self, ctx: &egui::Context) {
        let Some((until, frame, maximized)) = self.cloak else {
            return;
        };
        let ready = ctx.cumulative_frame_nr() >= frame + PAINTED_TO_SHOW
            && (!maximized || ctx.input(|i| i.viewport().maximized.unwrap_or(false)));
        if ready || Instant::now() >= until {
            if let Some(hwnd) = self.hwnd {
                scan::win::cloak(hwnd, false);
            }
            self.cloak = None;
        } else {
            ctx.request_repaint();
        }
    }

    /// Show `n` rings in the chart, kept within the allowed range.
    pub fn set_rings(&mut self, n: usize) {
        let n = n.clamp(layout::MIN_RINGS, layout::MAX_RINGS);
        if n != self.chart.params.max_depth {
            self.chart.params.max_depth = n;
            self.chart.invalidate();
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        // Do not steal keys from a focused text field.
        if ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        // Ctrl+C arrives as a Copy event rather than as a key press.
        let copy = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)));
        if copy && let Some(m) = &self.model {
            // The item under the mouse in the chart or a list, else the
            // centre of the chart.
            let id = self.chart.hovered.or(self.tree_hovered).unwrap_or(self.nav.root);
            if (id as usize) < m.len() {
                self.run_command(ItemCommand::CopyPath(id), ctx);
            }
        }
        let (back, fwd, up, (rescan, rescan_all), about, find, more, fewer) = ctx.input(|i| {
            // `+` needs Shift on many layouts, so Shift is allowed; Ctrl with
            // them is egui's interface zoom.
            let plain = !i.modifiers.command && !i.modifiers.alt;
            (
                i.modifiers.matches_exact(Modifiers::ALT) && i.key_pressed(Key::ArrowLeft),
                i.modifiers.matches_exact(Modifiers::ALT) && i.key_pressed(Key::ArrowRight),
                i.key_pressed(Key::Backspace),
                (
                    i.modifiers.is_none() && i.key_pressed(Key::F5),
                    i.modifiers.matches_exact(Modifiers::COMMAND) && i.key_pressed(Key::F5),
                ),
                i.key_pressed(Key::F1),
                i.modifiers.matches_exact(Modifiers::COMMAND) && i.key_pressed(Key::F),
                plain && (i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals)),
                plain && i.key_pressed(Key::Minus),
            )
        });
        if more {
            self.set_rings(self.chart.params.max_depth + 1);
        }
        if fewer {
            self.set_rings(self.chart.params.max_depth.saturating_sub(1));
        }
        if about {
            self.about.open = true;
        }
        if find {
            self.side = SideView::Search;
            self.search.focus = true;
        }
        if back {
            self.go_back();
        }
        if fwd {
            self.go_forward();
        }
        if up {
            // The folder left behind stays selected in the chart.
            let from = self.nav.root;
            self.go_up();
            if self.nav.root != from {
                self.chart.select(Some(from));
            }
        }
        self.chart_keys(ctx);
        if rescan {
            self.rescan_centre();
        }
        if rescan_all {
            self.rescan();
        }
    }

    /// Keys acting on the chart: arrows move through sectors and rings,
    /// Enter goes in, Delete and Ctrl+E act on the item under the mouse or
    /// the keyboard selection, Esc hands the chart back to the mouse.
    fn chart_keys(&mut self, ctx: &egui::Context) {
        let Some(model) = self.model.clone() else { return };
        let (step, enter, delete, explorer, escape) = ctx.input(|i| {
            let plain = i.modifiers.is_none();
            let step = [
                (Key::ArrowRight, layout::Step::Next),
                (Key::ArrowLeft, layout::Step::Prev),
                (Key::ArrowDown, layout::Step::Out),
                (Key::ArrowUp, layout::Step::In),
            ]
            .into_iter()
            .find(|&(key, _)| plain && i.key_pressed(key))
            .map(|(_, step)| step);
            (
                step,
                plain && i.key_pressed(Key::Enter),
                plain && i.key_pressed(Key::Delete),
                i.modifiers.matches_exact(Modifiers::COMMAND) && i.key_pressed(Key::E),
                i.key_pressed(Key::Escape),
            )
        });
        if let Some(step) = step {
            self.chart.step(&model, step);
        }
        if escape {
            self.chart.clear_selection();
        }
        // In keyboard mode the chart's hovered item is the selection.
        let target = self
            .chart
            .hovered
            .or(self.tree_hovered)
            .filter(|&id| (id as usize) < model.len());
        if enter && let Some(id) = self.chart.hovered.filter(|&id| (id as usize) < model.len()) {
            // As a click: a folder becomes the centre, a file takes the
            // chart to its folder.
            let n = model.node(id);
            if n.is_dir {
                self.navigate(id);
                self.chart.select(None);
            } else if n.parent != self.nav.root {
                self.navigate(n.parent);
                self.chart.select(Some(id));
            }
        }
        if delete && let Some(id) = target {
            self.run_command(ItemCommand::Delete(id), ctx);
        }
        if explorer {
            self.run_command(ItemCommand::OpenInExplorer(target.unwrap_or(self.nav.root)), ctx);
        }
    }
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        let last_path = match &self.model {
            Some(m) => Some(m.root_path.clone()),
            None => Some(self.custom_path.trim().to_string()),
        };
        Settings {
            theme: self.theme,
            language: self.about.lang,
            metric: self.metric,
            color_mode: self.chart.palette.mode,
            rings: self.chart.params.max_depth,
            follow_in_tree: self.tree.follow_hover,
            side_view: self.side,
            search_whole_word: self.search.whole_word,
            search_kind: self.search.kind,
            search_sort: self.search.sort,
            files_sort: self.files.sort,
            files_older_than: self.files.older_than,
            last_path,
            recent: self.recent.clone(),
            check_updates: self.updates.enabled,
            last_update_check: self.updates.last_check,
        }
        .save(storage);
    }

    /// After eframe's save: the update's installer, when the quit is for
    /// it, which starts the program again (`/relaunch=1`, tools/setup.iss).
    fn on_exit(&mut self) {
        if self.installing_update
            && let Err(e) = self.updates.launch_installer()
        {
            log::warn!("{e}");
            scan::win::error_box(
                "Disk Flashlight",
                &tr!(format!("The update could not be installed.\n\n{e}"), format!("Не удалось установить обновление.\n\n{e}")),
            );
        }
    }

    fn ui(&mut self, root_ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = root_ui.ctx().clone();
        // eframe shows the window after the first frame; maximize it from
        // the second one (see `main::MAXIMIZE_WHEN_SHOWN`).
        if ctx.cumulative_frame_nr() >= 1
            && crate::MAXIMIZE_WHEN_SHOWN.swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        }
        self.uncloak(&ctx);
        self.follow_theme(&ctx);
        self.handle_drop(&ctx);
        self.drop_overlay(&ctx);
        self.poll_drives();
        self.poll_scan(&ctx);
        self.poll_delete();
        self.updates.poll();
        // The installer downloaded: the window closes for it, not while a
        // folder is scanned (the request waits till then).
        if !self.installing_update && self.scan.is_none() && self.updates.take_install_request() {
            self.installing_update = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.show_confirm_delete(&ctx);
        // Not while a window is over the chart: its keys would change what
        // is behind it.
        if !self.about.open && !self.errors.open && self.confirm_delete.is_none() {
            self.handle_keys(&ctx);
        }
        self.about.show(&ctx, &mut self.updates);
        self.errors.show(&ctx, self.elevated);
        if std::mem::take(&mut self.errors.export) {
            let list = self.errors.list().to_vec();
            self.export_csv(frame, tr!("Access errors.csv", "Ошибки доступа.csv"), list.len(), |w, sep, _| {
                crate::export::write_errors(w, &list, sep)
            });
        }

        egui::Panel::top("toolbar").show(root_ui, |ui| {
            ui.add_space(2.0);
            self.toolbar(ui);
            ui.add_space(2.0);
        });
        egui::Panel::bottom("status").show(root_ui, |ui| {
            self.status_bar(ui);
        });
        if std::mem::take(&mut self.choose_folder) {
            self.pick_folder(frame);
        }

        let Some(model) = self.model.clone() else {
            egui::CentralPanel::default().show(root_ui, |ui| match &self.scan {
                Some(h) => {
                    let (files, dirs, _, _) = h.progress.snapshot();
                    ui.vertical_centered(|ui| {
                        ui.add_space((ui.available_height() * 0.5 - 60.0).max(0.0));
                        ui.add(egui::Spinner::new().size(48.0));
                        ui.add_space(12.0);
                        ui.heading(tr!(
                            format!("Scanning {}", h.path.display()),
                            format!("Сканирование {}", h.path.display())
                        ));
                        ui.weak(format!(
                            "{}, {}",
                            crate::i18n::files(files),
                            crate::i18n::folders(dirs)
                        ));
                    });
                }
                None => {
                    // Start screen: the icon, the name and what to do.
                    let icon = crate::ui::app_icon(ui.ctx(), START_ICON, &mut self.start_icon);
                    ui.vertical_centered(|ui| {
                        ui.add_space((ui.available_height() * 0.5 - START_ICON).max(0.0));
                        ui.image((icon.id(), egui::vec2(START_ICON, START_ICON)));
                        ui.add_space(14.0);
                        ui.label(egui::RichText::new("Disk Flashlight").size(30.0).strong());
                        ui.weak(tr!(
                            format!("Version {}", crate::VERSION),
                            format!("Версия {}", crate::VERSION)
                        ));
                        ui.add_space(18.0);
                        ui.label(tr!(
                            "Select a drive, choose a folder or enter a path to begin",
                            "Выберите диск или папку либо введите путь"
                        ));
                    });
                }
            });
            return;
        };

        let mut tree_action = None;
        let mut search_for = None;
        let min_side = crate::ui::files::min_panel_width(root_ui);
        egui::Panel::left("tree")
            .resizable(true)
            .default_size(300.0_f32.max(min_side))
            .min_size(min_side)
            .show(root_ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut self.side, SideView::Folders, tr!("Folders", "Папки"));
                    ui.selectable_value(
                        &mut self.side,
                        SideView::LargestFiles,
                        tr!("Largest files", "Крупные файлы"),
                    )
                    .on_hover_text(tr!(
                        "The 100 largest files under the centre of the chart",
                        "100 самых больших файлов в центре диаграммы"
                    ));
                    ui.selectable_value(&mut self.side, SideView::Search, tr!("Search", "Поиск"))
                        .on_hover_text(tr!(
                            "Find files and folders by name (Ctrl+F)",
                            "Поиск файлов и папок по имени (Ctrl+F)"
                        ));
                    ui.selectable_value(&mut self.side, SideView::Types, tr!("Types", "Типы"))
                        .on_hover_text(tr!(
                            "File types under the centre of the chart",
                            "Типы файлов в центре диаграммы"
                        ));
                });
                ui.separator();
                let (root, metric, hovered) = (self.nav.root, self.metric, self.chart.hovered);
                tree_action = Some(match self.side {
                    SideView::Folders => {
                        self.tree
                            .show(ui, &model, root, metric, hovered, self.chart.pointer_inside)
                    }
                    SideView::LargestFiles => self.files.show(ui, &model, root, metric, hovered),
                    SideView::Search => self.search.show(ui, &model, metric, hovered),
                    SideView::Types => {
                        let a = self.types.show(ui, &model, root, metric, &self.chart.palette, hovered);
                        search_for = a.search;
                        a.tree
                    }
                });
            });
        if std::mem::take(&mut self.tree.export) {
            let rows = self.tree.rows().to_vec();
            self.export_csv(frame, tr!("Folders.csv", "Папки.csv"), rows.len(), |w, sep, offset| {
                crate::export::write_tree(w, &model, &rows, sep, offset)
            });
        }
        if std::mem::take(&mut self.files.export) {
            let ids = self.files.ids();
            self.export_items(frame, &model, &ids, tr!("Largest files.csv", "Крупные файлы.csv"));
        }
        if std::mem::take(&mut self.search.export) {
            let ids = self.search.all_ids(&model);
            self.export_items(frame, &model, &ids, tr!("Search results.csv", "Результаты поиска.csv"));
        }
        // A double click on a type lists its files in the Search tab.
        if let Some(query) = search_for {
            self.search.query = query;
            self.side = SideView::Search;
        }
        if let Some(a) = tree_action {
            self.tree_hovered = a.hovered;
            if let Some(id) = a.selected {
                self.navigate(id);
            }
            if let Some(c) = a.command {
                self.run_command(c, &ctx);
            }
        }

        let mut chart_action = ChartAction::None;
        egui::CentralPanel::no_frame().show(root_ui, |ui| {
                chart_action = self
                .chart
                .show(
                    ui,
                    &model,
                    self.nav.root,
                    self.metric,
                    self.tree_hovered,
                    self.disk.filter(|_| self.nav.root == 0),
                    match self.side {
                        SideView::Search => self.search.highlight(),
                        SideView::Types => self.types.highlight(),
                        _ => None,
                    },
                );
        });
        match chart_action {
            ChartAction::None => {}
            ChartAction::Navigate(id) => self.navigate(id),
            ChartAction::Up => self.go_up(),
            ChartAction::Command(c) => self.run_command(c, &ctx),
        }
    }
}

/// Whether `path` is on a network share or on one of the network `drives`.
pub fn is_remote(drives: &[Drive], path: &std::path::Path) -> bool {
    if path.to_string_lossy().starts_with(r"\\") {
        return true;
    }
    // The drive picker is filled in the background; a drive not in it yet
    // (a path given at start-up) is asked for its type, which needs no
    // answer from the server.
    scan::mft::drive_letter(path).is_some_and(|letter| {
        let root = format!("{letter}:\\");
        let kind = match drives.iter().find(|d| d.root == root) {
            Some(d) => d.kind.clone(),
            None => scan::win::drive_kind(&root),
        };
        kind == scan::win::DriveKind::Remote
    })
}

/// Size of the icon on the start screen, in points.
const START_ICON: f32 = 112.0;

/// Whether two paths name the same folder, ignoring case and a trailing
/// backslash (`D:\` and `d:`).
fn same_path(a: &str, b: &str) -> bool {
    a.trim_end_matches('\\').eq_ignore_ascii_case(b.trim_end_matches('\\'))
}

/// What a `path` dropped on the window scans: itself when it is a folder
/// or a drive, else (a file) the folder it is in.
fn drop_target(path: &std::path::Path) -> PathBuf {
    match path.parent() {
        Some(folder) if !path.is_dir() => folder.to_path_buf(),
        _ => path.to_path_buf(),
    }
}

/// `C:\` (also `c:`) -> `Some("C:\\")`; any other path -> `None`.
fn drive_root_of(path: &str) -> Option<String> {
    let p = std::path::Path::new(path);
    let letter = scan::mft::drive_letter(p)?;
    p.parent().is_none().then(|| format!("{letter}:\\"))
}

/// Quote a single command-line argument for `CommandLineToArgvW`, which
/// treats backslashes before a closing quote as escapes: `"D:\My Dir\"`
/// would swallow its closing quote, so trailing backslashes are doubled.
pub fn quote_arg(s: &str) -> String {
    if !s.contains([' ', '\t', '"']) {
        return s.to_string();
    }
    let trailing = s.len() - s.trim_end_matches('\\').len();
    format!("\"{}{}\"", s.replace('"', "\\\""), "\\".repeat(trailing))
}

#[cfg(test)]
mod tests {
    use super::{MAX_RECENT, drive_root_of, drop_target, push_recent, quote_arg, same_path};

    #[test]
    fn dropped_items() {
        let dir = std::env::temp_dir().join(format!("df_drop_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("file.txt"), b"").unwrap();
        assert_eq!(drop_target(&dir.join("sub")), dir.join("sub"));
        assert_eq!(drop_target(&dir.join("file.txt")), dir);
        assert_eq!(drop_target(std::path::Path::new(r"C:\")), std::path::Path::new(r"C:\"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn recent_folders() {
        let mut list = Vec::new();
        push_recent(&mut list, r"D:\Projects");
        push_recent(&mut list, r"D:\Films");
        // A drive root is not kept, the same folder moves to the front.
        push_recent(&mut list, r"C:\");
        push_recent(&mut list, r"d:\projects\");
        assert_eq!(list, [r"d:\projects\", r"D:\Films"]);
        for i in 0..20 {
            push_recent(&mut list, &format!(r"E:\f{i}"));
        }
        assert_eq!(list.len(), MAX_RECENT);
        assert_eq!(list[0], r"E:\f19");
    }

    #[test]
    fn drive_roots() {
        assert_eq!(drive_root_of(r"C:\").as_deref(), Some(r"C:\"));
        assert_eq!(drive_root_of("d:").as_deref(), Some(r"D:\"));
        assert_eq!(drive_root_of(r"D:\Projects"), None);
        assert_eq!(drive_root_of(r"\\server\share"), None);
        assert_eq!(drive_root_of(""), None);
    }

    #[test]
    fn same_paths() {
        assert!(same_path(r"D:\", "d:"));
        assert!(same_path(r"D:\Projects", r"d:\projects\"));
        assert!(!same_path(r"D:\", r"C:\"));
        assert!(!same_path(r"D:\Projects", r"D:\"));
    }

    #[test]
    fn quoting() {
        assert_eq!(quote_arg(r"C:\"), r"C:\");
        assert_eq!(quote_arg(r"D:\My Files"), r#""D:\My Files""#);
        assert_eq!(quote_arg(r"D:\My Files\"), r#""D:\My Files\\""#);
    }
}
