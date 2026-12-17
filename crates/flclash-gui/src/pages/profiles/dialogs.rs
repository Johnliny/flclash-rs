//! Modal dialogs for the profiles page: add (URL / file / custom), YAML editor
//! and delete confirmation.
//!
//! Dialog visibility lives in the page [`super::State`]; this module only draws
//! the modal while it is open and reconciles the state afterwards. The modal
//! component is responsible for scrim, centering and Esc/X dismissal
//! (`ModalState::close_requested`); confirm dialogs flip the caller's `open`
//! flag.

use std::path::Path;

use eframe::egui::{self, Align, Context, FontId, Layout, RichText, Ui};
use egui_phosphor::regular as ic;
use flclash_core::model::{Lang, Profile, ProfileType};
use flclash_core::paths::Paths;

use super::fmt;
use super::State;
use crate::app::AppAction;
use crate::components::{self, BadgeTone};
use crate::i18n::tr;
use crate::theme::{self, Palette};

// ---------------------------------------------------------------------------
// Add profile dialog
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AddTab {
    #[default]
    Url,
    File,
    Custom,
}

pub(super) struct AddDialog {
    tab: AddTab,
    label: String,
    url: String,
    path: String,
    yaml: String,
    error: Option<String>,
}

impl AddDialog {
    pub(super) fn new(tab: AddTab) -> Self {
        Self {
            tab,
            label: String::new(),
            url: String::new(),
            path: String::new(),
            yaml: String::new(),
            error: None,
        }
    }
}

fn validate_add(dlg: &AddDialog, lang: Lang) -> Result<AppAction, String> {
    let label = dlg.label.trim().to_string();
    match dlg.tab {
        AddTab::Url => {
            let url = dlg.url.trim().to_string();
            if url.is_empty() {
                return Err(tr(lang, "请输入订阅链接", "Please enter a subscription URL").to_string());
            }
            if !url.contains("://") {
                return Err(tr(
                    lang,
                    "链接格式不正确，应以 http://、https:// 或节点协议开头",
                    "Invalid link — it should start with http://, https://, or a node scheme",
                )
                .to_string());
            }
            Ok(AppAction::AddProfileUrl { label, url })
        }
        AddTab::File => {
            let path = dlg.path.trim().to_string();
            if path.is_empty() {
                return Err(tr(lang, "请输入配置文件路径", "Please enter the profile file path").to_string());
            }
            if !Path::new(&path).is_file() {
                return Err(tr(
                    lang,
                    "找不到该文件，请检查路径是否正确",
                    "File not found — please check the path",
                )
                .to_string());
            }
            Ok(AppAction::AddProfileFile { label, path })
        }
        AddTab::Custom => {
            if label.is_empty() {
                return Err(tr(lang, "请输入配置名称", "Please enter a profile name").to_string());
            }
            if dlg.yaml.trim().is_empty() {
                return Err(tr(lang, "请输入 YAML 配置内容", "Please enter YAML config content").to_string());
            }
            Ok(AppAction::AddProfileCustom {
                label,
                content: dlg.yaml.clone(),
            })
        }
    }
}

pub(super) fn show_add(ctx: &Context, state: &mut State, lang: Lang, actions: &mut Vec<AppAction>) {
    let Some(mut dlg) = state.add.take() else {
        return;
    };
    let pal = theme::palette(ctx);
    let mut close = false;

    let title = tr(lang, "添加配置", "Add profile");
    let width = (ctx.content_rect().width() - 120.0).clamp(440.0, 620.0);

    let m = components::modal(ctx, "profiles-add", title, width, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        let field_w = ui.available_width().max(280.0);

        ui.label(
            RichText::new(tr(
                lang,
                "选择一种方式添加配置；保存前会自动校验 YAML。",
                "Choose how to add a profile. YAML is validated before saving.",
            ))
            .size(12.0)
            .color(pal.on_surface_variant),
        );
        ui.add_space(6.0);

        let tabs = [
            (AddTab::Url, tr(lang, "从 URL 添加", "From URL")),
            (AddTab::File, tr(lang, "从文件添加", "From file")),
            (AddTab::Custom, tr(lang, "自定义", "Custom")),
        ];
        if let Some(tab) = components::segmented(ui, "profiles-add-tab", &tabs, dlg.tab) {
            dlg.tab = tab;
            dlg.error = None;
        }
        ui.add_space(6.0);

        match dlg.tab {
            AddTab::Url => {
                field_label(
                    ui,
                    tr(lang, "配置名称", "Profile name"),
                    Some(tr(lang, "可留空，自动命名", "Optional, auto-named")),
                    &pal,
                );
                if components::text_input(
                    ui,
                    "profiles-add-label",
                    &mut dlg.label,
                    tr(lang, "例如：我的订阅", "e.g. My subscription"),
                    field_w,
                )
                .changed()
                {
                    dlg.error = None;
                }
                ui.add_space(4.0);
                field_label(ui, tr(lang, "订阅链接", "Subscription URL"), None, &pal);
                if components::text_input(
                    ui,
                    "profiles-add-url",
                    &mut dlg.url,
                    "https://example.com/subscription",
                    field_w,
                )
                .changed()
                {
                    dlg.error = None;
                }
                field_hint(
                    ui,
                    tr(
                        lang,
                        "支持订阅链接、单节点链接或 Clash / Mihomo YAML 链接。",
                        "Supports subscription links, single-node links, or Clash / Mihomo YAML URLs.",
                    ),
                    &pal,
                );
            }
            AddTab::File => {
                field_label(
                    ui,
                    tr(lang, "配置名称", "Profile name"),
                    Some(tr(lang, "可留空，使用文件名", "Optional, defaults to the file name")),
                    &pal,
                );
                if components::text_input(
                    ui,
                    "profiles-add-label",
                    &mut dlg.label,
                    tr(lang, "例如：本地配置", "e.g. Local config"),
                    field_w,
                )
                .changed()
                {
                    dlg.error = None;
                }
                ui.add_space(4.0);
                field_label(ui, tr(lang, "文件路径", "File path"), None, &pal);
                if components::text_input(
                    ui,
                    "profiles-add-path",
                    &mut dlg.path,
                    "/path/to/config.yaml",
                    field_w,
                )
                .changed()
                {
                    dlg.error = None;
                }
                field_hint(
                    ui,
                    tr(
                        lang,
                        "将读取该 YAML 文件并保存为配置；请填写本机上的绝对路径。",
                        "The YAML file is read and saved as a profile. Use an absolute path on this machine.",
                    ),
                    &pal,
                );
            }
            AddTab::Custom => {
                field_label(ui, tr(lang, "配置名称", "Profile name"), None, &pal);
                if components::text_input(
                    ui,
                    "profiles-add-label",
                    &mut dlg.label,
                    tr(lang, "例如：我的自定义配置", "e.g. My custom config"),
                    field_w,
                )
                .changed()
                {
                    dlg.error = None;
                }
                ui.add_space(4.0);
                field_label(ui, tr(lang, "YAML 内容", "YAML content"), None, &pal);
                let h = (ui.ctx().content_rect().height() * 0.32).clamp(140.0, 240.0);
                let rows = ((h - 20.0) / 17.0).max(6.0) as usize;
                let frame = egui::Frame::new()
                    .fill(pal.inset)
                    .corner_radius(12.0)
                    .inner_margin(egui::Margin::same(10))
                    .stroke(egui::Stroke::new(1.0, pal.outline_variant));
                let editor_id = egui::Id::unique("profiles-add-yaml");
                let edited = frame
                    .show(ui, |ui| {
                        ui.set_width((field_w - 20.0).max(120.0));
                        // Fixed-height child UI: inside a self-sizing modal the
                        // parent's available height can be smaller than the dialog.
                        ui.allocate_ui_with_layout(
                            egui::vec2(ui.available_width(), h - 20.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt("profiles-add-yaml-scroll")
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        let resp = ui.add(
                                            egui::TextEdit::multiline(&mut dlg.yaml)
                                                .id(editor_id)
                                                .code_editor()
                                                .font(FontId::monospace(12.5))
                                                .desired_width(f32::INFINITY)
                                                .desired_rows(rows)
                                                .frame(egui::Frame::NONE)
                                                .hint_text(tr(
                                                    lang,
                                                    "在此粘贴 Clash / Mihomo YAML 配置…",
                                                    "Paste a Clash / Mihomo YAML config here…",
                                                )),
                                        );
                                        resp.changed()
                                    })
                                    .inner
                            },
                        )
                        .inner
                    })
                    .inner;
                if edited {
                    dlg.error = None;
                }
                field_hint(
                    ui,
                    tr(
                        lang,
                        "内容会原样保存；保存前由核心校验 YAML 是否合法。",
                        "Saved as-is; the core validates the YAML before saving.",
                    ),
                    &pal,
                );
            }
        }

        if let Some(err) = &dlg.error {
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!("{} {err}", ic::WARNING_CIRCLE))
                    .size(12.0)
                    .color(pal.error),
            );
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if components::primary_button(ui, tr(lang, "添加", "Add"), Some(ic::PLUS)).clicked() {
                    match validate_add(&dlg, lang) {
                        Ok(action) => {
                            actions.push(action);
                            close = true;
                        }
                        Err(err) => dlg.error = Some(err),
                    }
                }
                if components::text_button(ui, tr(lang, "取消", "Cancel"), None).clicked() {
                    close = true;
                }
            });
        });
    });

    if close || m.close_requested || !m.open {
        state.add = None;
    } else {
        state.add = Some(dlg);
    }
}

// ---------------------------------------------------------------------------
// YAML editor dialog
// ---------------------------------------------------------------------------

pub(super) struct Editor {
    profile_id: i64,
    label: String,
    kind: ProfileType,
    last_update: i64,
    content: String,
    error: Option<String>,
    load_error: Option<String>,
    focus_done: bool,
}

pub(super) fn load_editor(paths: &Paths, profile: &Profile) -> Editor {
    let path = paths.profile_file(profile.id);
    let (content, load_error) = match std::fs::read_to_string(&path) {
        Ok(content) => (content, None),
        Err(err) => (String::new(), Some(err.to_string())),
    };
    Editor {
        profile_id: profile.id,
        label: profile.label.clone(),
        kind: profile.kind,
        last_update: profile.last_update,
        content,
        error: None,
        load_error,
        focus_done: false,
    }
}

/// Build the editor for a retry after a failed save: the user's unsaved content
/// replaces whatever is on disk and `error` is shown inline. The stale
/// "could not read current content" warning is cleared because the content is
/// the user's edit, not the file's.
pub(super) fn load_editor_with(
    paths: &Paths,
    profile: &Profile,
    content: String,
    error: String,
) -> Editor {
    let mut ed = load_editor(paths, profile);
    ed.content = content;
    ed.error = (!error.trim().is_empty()).then_some(error);
    ed.load_error = None;
    ed.focus_done = false;
    ed
}

pub(super) fn show_editor(
    ctx: &Context,
    state: &mut State,
    paths: &Paths,
    lang: Lang,
    now_ms: i64,
    actions: &mut Vec<AppAction>,
) {
    let Some(mut ed) = state.editor.take() else {
        return;
    };
    let pal = theme::palette(ctx);
    let now_secs = now_ms / 1000;
    let mut close = false;
    let mut submit = ctx.input(|i| i.key_pressed(egui::Key::S) && i.modifiers.command);

    let title = format!(
        "{} · {}",
        tr(lang, "编辑配置", "Edit profile"),
        if ed.label.trim().is_empty() {
            tr(lang, "未命名配置", "Untitled profile")
        } else {
            ed.label.as_str()
        }
    );
    let width = (ctx.content_rect().width() - 96.0).clamp(560.0, 880.0);
    let editor_id = egui::Id::unique(("profiles-editor-yaml", ed.profile_id));
    let focused = ctx.memory(|m| m.has_focus(editor_id));
    let path_text = display_path(&paths.profile_file(ed.profile_id));

    let m = components::modal(ctx, "profiles-edit", &title, width, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        let w = ui.available_width().max(280.0);

        // Meta row: type badge + storage location + last update.
        ui.horizontal(|ui| {
            components::badge(ui, fmt::type_label(ed.kind, lang), type_tone(ed.kind));
            ui.label(
                RichText::new(format!("{} {}", ic::FILE, path_text))
                    .size(11.0)
                    .color(pal.on_surface_variant),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!(
                        "{} {}",
                        ic::CLOCK,
                        fmt::format_updated_short(ed.last_update, now_secs, lang)
                    ))
                    .size(11.0)
                    .color(pal.on_surface_variant),
                );
            });
        });

        if let Some(err) = &ed.load_error {
            ui.label(
                RichText::new(format!(
                    "{} {}{}",
                    ic::WARNING_CIRCLE,
                    tr(lang, "无法读取当前内容：", "Could not read the current content: "),
                    err
                ))
                .size(11.5)
                .color(pal.warning),
            );
        }

        let editor_h = (ui.ctx().content_rect().height() * 0.55).clamp(220.0, 540.0);
        let rows = ((editor_h - 24.0) / 17.0).max(8.0) as usize;
        let frame = egui::Frame::new()
            .fill(pal.inset)
            .corner_radius(12.0)
            .inner_margin(egui::Margin::same(12))
            .stroke(if focused {
                egui::Stroke::new(1.5, pal.primary)
            } else {
                egui::Stroke::new(1.0, pal.outline_variant)
            });
        frame.show(ui, |ui| {
            ui.set_width((w - 24.0).max(120.0));
            // Fixed-height child UI: inside a self-sizing modal the parent's
            // available height can be smaller than the dialog.
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), editor_h - 24.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("profiles-editor-scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let resp = ui.add(
                                egui::TextEdit::multiline(&mut ed.content)
                                    .id(editor_id)
                                    .code_editor()
                                    .font(FontId::monospace(12.5))
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(rows)
                                    .frame(egui::Frame::NONE)
                                    .hint_text(tr(
                                        lang,
                                        "在此输入 YAML 配置…",
                                        "Enter YAML config here…",
                                    )),
                            );
                            // The inline error describes the previous save; once
                            // the user edits the content it is stale.
                            if resp.changed() {
                                ed.error = None;
                            }
                        });
                },
            );
        });
        if !ed.focus_done {
            ui.memory_mut(|m| m.request_focus(editor_id));
            ed.focus_done = true;
        }

        if let Some(err) = &ed.error {
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!("{} {err}", ic::WARNING_CIRCLE))
                    .size(12.0)
                    .color(pal.error),
            );
        }

        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(tr(
                    lang,
                    "Ctrl+S 保存 · 保存后自动校验并写入，当前配置会重新应用。",
                    "Ctrl+S to save · validated and written on save; the active profile is reapplied.",
                ))
                .size(11.0)
                .color(pal.on_surface_variant),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if components::primary_button(ui, tr(lang, "保存", "Save"), Some(ic::CHECK)).clicked() {
                    submit = true;
                }
                if components::text_button(ui, tr(lang, "取消", "Cancel"), None).clicked() {
                    close = true;
                }
            });
        });

        if submit {
            if ed.content.trim().is_empty() {
                ed.error = Some(tr(lang, "YAML 内容不能为空", "YAML content cannot be empty").to_string());
            } else {
                actions.push(AppAction::SaveProfileContent {
                    id: ed.profile_id,
                    content: ed.content.clone(),
                });
                close = true;
            }
        }
    });

    if close || m.close_requested || !m.open {
        state.editor = None;
    } else {
        state.editor = Some(ed);
    }
}

// ---------------------------------------------------------------------------
// Delete confirmation
// ---------------------------------------------------------------------------

pub(super) fn show_delete(
    ctx: &Context,
    state: &mut State,
    profiles: &[Profile],
    lang: Lang,
    actions: &mut Vec<AppAction>,
) {
    let Some(id) = state.pending_delete else {
        return;
    };
    let label = profiles
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.label.clone())
        .filter(|l| !l.trim().is_empty())
        .unwrap_or_else(|| tr(lang, "未命名配置", "Untitled profile").to_string());
    let message = if crate::i18n::is_zh(lang) {
        format!("确定要删除配置「{label}」吗？\n该配置的本地文件也会一并删除，且无法恢复。")
    } else {
        format!("Delete profile “{label}”?\nIts local file will be removed as well. This cannot be undone.")
    };
    let mut open = true;
    let confirmed = components::confirm_dialog(
        ctx,
        "profiles-delete",
        &mut open,
        tr(lang, "删除配置", "Delete profile"),
        &message,
        tr(lang, "删除", "Delete"),
        true,
    );
    if confirmed {
        actions.push(AppAction::DeleteProfile(id));
    }
    if confirmed || !open {
        state.pending_delete = None;
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn type_tone(kind: ProfileType) -> BadgeTone {
    match kind {
        ProfileType::Url => BadgeTone::Primary,
        ProfileType::File | ProfileType::Custom => BadgeTone::Neutral,
    }
}

fn field_label(ui: &mut Ui, text: &str, hint: Option<&str>, pal: &Palette) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(RichText::new(text).size(12.5).strong().color(pal.on_surface));
        if let Some(hint) = hint {
            ui.label(RichText::new(hint).size(11.0).color(pal.on_surface_variant));
        }
    });
}

fn field_hint(ui: &mut Ui, text: &str, pal: &Palette) {
    ui.label(RichText::new(text).size(11.0).color(pal.on_surface_variant));
}

fn display_path(path: &Path) -> String {
    let raw = path.display().to_string();
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            if let Some(rest) = raw.strip_prefix(&home) {
                return format!("~{rest}");
            }
        }
    }
    raw
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialog(tab: AddTab) -> AddDialog {
        AddDialog::new(tab)
    }

    #[test]
    fn url_tab_requires_a_well_formed_link() {
        let mut d = dialog(AddTab::Url);
        assert!(validate_add(&d, Lang::Zh).is_err());
        d.url = "  not-a-link  ".to_string();
        assert!(validate_add(&d, Lang::En).is_err());
        d.url = "  https://example.com/sub  ".to_string();
        d.label = "  My sub  ".to_string();
        match validate_add(&d, Lang::En) {
            Ok(AppAction::AddProfileUrl { label, url }) => {
                assert_eq!(label, "My sub");
                assert_eq!(url, "https://example.com/sub");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn file_tab_checks_that_the_path_is_a_file() {
        let mut d = dialog(AddTab::File);
        assert!(validate_add(&d, Lang::Zh).is_err());
        d.path = "/definitely/not/here.yaml".to_string();
        assert!(validate_add(&d, Lang::Zh).is_err());
        // A directory exists but is not a file.
        d.path = std::env::temp_dir().display().to_string();
        assert!(validate_add(&d, Lang::Zh).is_err());
        // A real file is accepted.
        if let Ok(dir) = std::env::temp_dir().canonicalize() {
            let p = dir.join(format!("flclash-profiles-test-{}.yaml", std::process::id()));
            if std::fs::write(&p, "proxies: []\n").is_ok() {
                d.path = p.display().to_string();
                d.label = "Local".to_string();
                match validate_add(&d, Lang::Zh) {
                    Ok(AppAction::AddProfileFile { label, path }) => {
                        assert_eq!(label, "Local");
                        assert_eq!(path, p.display().to_string());
                    }
                    other => panic!("unexpected: {other:?}"),
                }
                let _ = std::fs::remove_file(&p);
            }
        }
    }

    #[test]
    fn custom_tab_requires_name_and_content() {
        let mut d = dialog(AddTab::Custom);
        assert!(validate_add(&d, Lang::Zh).is_err());
        d.label = "Mine".to_string();
        assert!(validate_add(&d, Lang::Zh).is_err());
        d.yaml = "  \n  ".to_string();
        assert!(validate_add(&d, Lang::Zh).is_err());
        d.yaml = "proxies:\n  - name: a\n".to_string();
        match validate_add(&d, Lang::En) {
            Ok(AppAction::AddProfileCustom { label, content }) => {
                assert_eq!(label, "Mine");
                assert_eq!(content, "proxies:\n  - name: a\n");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn load_editor_falls_back_to_an_error_for_missing_files() {
        let tmp = std::env::temp_dir().join(format!("flclash-editor-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let paths = Paths::discover().with_data_dir(&tmp);
        let mut profile = Profile {
            id: 7,
            label: "Test".to_string(),
            kind: ProfileType::Custom,
            ..Profile::default()
        };
        let ed = load_editor(&paths, &profile);
        assert!(ed.load_error.is_some());
        assert!(ed.content.is_empty());
        let _ = std::fs::create_dir_all(paths.profiles_dir.clone());
        let _ = std::fs::write(paths.profile_file(7), "proxies: []\n");
        profile.label = "Test 2".to_string();
        let ed = load_editor(&paths, &profile);
        assert!(ed.load_error.is_none());
        assert_eq!(ed.content, "proxies: []\n");
        assert_eq!(ed.label, "Test 2");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reopen_editor_with_error_keeps_content_and_shows_error() {
        let tmp = std::env::temp_dir().join(format!("flclash-reopen-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let paths = Paths::discover().with_data_dir(&tmp);
        let profile = Profile {
            id: 42,
            label: "Mine".to_string(),
            kind: ProfileType::Custom,
            ..Profile::default()
        };
        let mut state = State::default();
        state.add_tab = Some(AddTab::Url);
        state.edit_id = Some(42);
        state.ask_delete(42);
        state.reopen_editor_with_error(
            &paths,
            std::slice::from_ref(&profile),
            42,
            "proxies:\n  - name: bad\n".to_string(),
            "构建配置失败: invalid yaml".to_string(),
        );
        assert!(state.add_tab.is_none());
        assert!(state.edit_id.is_none());
        assert!(state.add.is_none());
        assert!(state.pending_delete.is_none());
        let ed = state.editor.as_ref().expect("editor should be re-opened");
        assert_eq!(ed.profile_id, 42);
        assert_eq!(ed.label, "Mine");
        assert_eq!(ed.content, "proxies:\n  - name: bad\n");
        assert_eq!(ed.error.as_deref(), Some("构建配置失败: invalid yaml"));
        assert!(ed.load_error.is_none());
        assert!(!ed.focus_done);

        // Unknown id: minimal fallback profile, content/error still preserved.
        state.reopen_editor_with_error(&paths, &[], 7, "x: 1\n".to_string(), "err".to_string());
        let ed = state.editor.as_ref().expect("editor should be re-opened");
        assert_eq!(ed.profile_id, 7);
        assert!(ed.label.is_empty());
        assert_eq!(ed.content, "x: 1\n");
        assert_eq!(ed.error.as_deref(), Some("err"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn display_path_shortens_home() {
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                let p = Path::new(&home).join("config.yaml");
                assert_eq!(display_path(&p), "~/config.yaml");
            }
        }
        assert_eq!(display_path(Path::new("/opt/x.yaml")), "/opt/x.yaml");
    }
}
