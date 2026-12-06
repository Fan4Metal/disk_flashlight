pub mod about;
pub mod chart;
pub mod errors;
pub mod files;
pub mod icons;
pub mod licenses;
pub mod path_field;
pub mod search;
pub mod toolbar;
pub mod tree;
pub mod types;

use egui::{Button, Color32, Response, RichText, TextureHandle, TextureOptions, ThemePreference, Ui};
use icons::Icon;

/// The app icon as a texture for `points` wide, from the smallest embedded
/// size (64, 128, 256 px) that covers it at the display's pixel density;
/// kept in `cache` and replaced when that density changes.
pub fn app_icon(ctx: &egui::Context, points: f32, cache: &mut Option<TextureHandle>) -> TextureHandle {
    let px = (points * ctx.pixels_per_point()).round() as u32;
    let size = [64u32, 128, 256].into_iter().find(|&s| s >= px).unwrap_or(256);
    let n = size as usize;
    if cache.as_ref().is_none_or(|t| t.size() != [n, n]) {
        let image = egui::ColorImage::from_rgba_unmultiplied([n, n], crate::embedded_icon(size));
        let options = TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));
        *cache = Some(ctx.load_texture(format!("app_icon_{size}"), image, options));
    }
    cache.clone().expect("set above")
}

/// A toolbar button with `icon` (`icons::SIZE` points) in the button's
/// text colour; `selected` gives it the look of a toggle that is on.
pub fn icon_button(ui: &mut Ui, icon: Icon, selected: bool, tip: &str) -> Response {
    let id = ui.id().with(("icon", icon));
    let resp = egui::Button::new(egui::Atom::custom(id, egui::Vec2::splat(icons::SIZE)))
        .selected(selected)
        .atom_ui(ui);
    let response = resp.response.clone().on_hover_text(tip);
    if let Some(rect) = resp.rect(id) {
        let visuals = ui.style().interact_selectable(&response, selected);
        icons::paint(ui.painter(), icon, rect.center(), icons::SIZE, visuals.text_color(), visuals.weak_bg_fill);
    }
    response
}

/// Opens the About window: an "i" in a circle.
pub fn about_button(ui: &mut Ui) -> Response {
    let tip = tr!(format!("About {} (F1)", crate::APP_NAME), format!("О программе {} (F1)", crate::APP_NAME));
    icon_button(ui, Icon::Info, false, &tip)
}

/// The theme after `theme` in the switch's cycle: as in Windows, light, dark.
pub fn next_theme(theme: ThemePreference) -> ThemePreference {
    match theme {
        ThemePreference::System => ThemePreference::Light,
        ThemePreference::Light => ThemePreference::Dark,
        ThemePreference::Dark => ThemePreference::System,
    }
}

/// The theme switch: a half-filled circle while following Windows, a sun
/// for the light theme, a moon for the dark one; a click moves on to the
/// next of the three (`next_theme`).
pub fn theme_button(ui: &mut Ui, theme: ThemePreference) -> Response {
    let tip = match theme {
        ThemePreference::System => {
            tr!("Theme: as in Windows (click: light)", "Тема: как в Windows (щелчок: светлая)")
        }
        ThemePreference::Light => tr!("Theme: light (click: dark)", "Тема: светлая (щелчок: тёмная)"),
        ThemePreference::Dark => {
            tr!("Theme: dark (click: as in Windows)", "Тема: тёмная (щелчок: как в Windows)")
        }
    };
    let icon = match theme {
        ThemePreference::System => Icon::ThemeSystem,
        ThemePreference::Light => Icon::ThemeLight,
        ThemePreference::Dark => Icon::ThemeDark,
    };
    icon_button(ui, icon, false, tip)
}

/// A cross that closes a dialog; true when clicked.
pub fn close_cross(ui: &mut Ui) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::click());
    let visuals = ui.style().interact(&response);
    if response.hovered() {
        ui.painter().rect_filled(rect, 3.0, visuals.bg_fill);
    }
    icons::paint(ui.painter(), Icon::Close, rect.center(), icons::SIZE, visuals.fg_stroke.color, visuals.bg_fill);
    response.on_hover_text(tr!("Close", "Закрыть")).clicked()
}

/// A new generation for highlights on the chart (search matches, a file
/// type): the chart rebuilds its mesh when the number changes, so every
/// list that colours the chart takes its numbers from this one counter.
pub fn next_generation() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Colour of destructive actions: the fill of their buttons.
pub const DANGER: Color32 = Color32::from_rgb(200, 40, 40);

/// Text colour of a destructive action, readable on either theme.
pub fn danger_text(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode {
        Color32::from_rgb(240, 110, 110)
    } else {
        DANGER
    }
}

/// What an item's context menu asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemCommand {
    OpenInExplorer(u32),
    Properties(u32),
    /// Put the full path on the clipboard.
    CopyPath(u32),
    /// Scan the folder (the folder of a file) again.
    Rescan(u32),
    /// Ask, then move to the Recycle Bin.
    Delete(u32),
}

/// Context menu of item `id`, the same in the chart, the tree and the
/// lists. The scan root (id 0) cannot be deleted.
pub fn item_menu(ui: &mut Ui, id: u32) -> Option<ItemCommand> {
    let mut command = None;
    if ui
        .add(Button::new(tr!("Open in Explorer", "Открыть в Проводнике")).shortcut_text("Ctrl+E"))
        .clicked()
    {
        command = Some(ItemCommand::OpenInExplorer(id));
    }
    if ui.button(tr!("Properties", "Свойства")).clicked() {
        command = Some(ItemCommand::Properties(id));
    }
    if ui
        .add(Button::new(tr!("Copy path", "Копировать путь")).shortcut_text("Ctrl+C"))
        .clicked()
    {
        command = Some(ItemCommand::CopyPath(id));
    }
    if ui
        .button(tr!("Rescan", "Обновить"))
        .on_hover_text(tr!(
            "Scan this folder again (for a file, its folder)",
            "Просканировать эту папку заново (для файла — его папку)"
        ))
        .clicked()
    {
        command = Some(ItemCommand::Rescan(id));
    }
    ui.separator();
    let delete = Button::new(RichText::new(tr!("Delete…", "Удалить…")).color(danger_text(ui))).shortcut_text("Del");
    if ui
        .add_enabled(id != 0, delete)
        .on_hover_text(tr!("Move to the Recycle Bin", "Переместить в корзину"))
        .clicked()
    {
        command = Some(ItemCommand::Delete(id));
    }
    if command.is_some() {
        ui.close();
    }
    command
}

/// What the left panel shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SideView {
    #[default]
    Folders,
    LargestFiles,
    Search,
    Types,
}

/// Installing the newer release `version`, for the update button's menu
/// and About: install, the download's progress and its cancel, a failed
/// download and its retry. Nothing unless `Updates::can_install`.
pub fn update_actions(ui: &mut Ui, updates: &mut crate::update::Updates, version: &str) {
    if !updates.can_install() {
        return;
    }
    let ctx = ui.ctx().clone();
    if let Some(p) = updates.progress() {
        ui.add(egui::ProgressBar::new(p).desired_width(220.0).show_percentage());
        if ui.button(tr!("Cancel the download", "Отменить загрузку")).clicked() {
            updates.cancel_download();
        }
        return;
    }
    let label = if updates.ready() {
        tr!(format!("Install version {version} now"), format!("Установить версию {version} сейчас"))
    } else if updates.download_error().is_some() {
        tr!(format!("Try installing version {version} again"), format!("Повторить установку версии {version}"))
    } else {
        tr!(format!("Install version {version}"), format!("Установить версию {version}"))
    };
    let install = ui.button(label).on_hover_text(tr!(
        "Downloads the installer, closes Disk Flashlight, installs the update and starts Disk Flashlight again (not while a folder is scanned)",
        "Скачивает установщик, закрывает Disk Flashlight, устанавливает обновление и снова запускает Disk Flashlight (не во время сканирования)"
    ));
    if install.clicked() {
        updates.start_download(&ctx);
    }
    if let Some(e) = updates.download_error() {
        ui.colored_label(ui.visuals().error_fg_color, tr!("The download failed", "Не удалось загрузить")).on_hover_text(e);
    }
}
