//! 设置窗口：左侧分区导航，右侧保留原版各分区的结构与控件。
//!
//! 已接通的修改立即生效；未接通项显示为禁用状态，不创建输入实体或写入配置。
use crate::settings::Settings;
use crate::theme::Theme;
use crate::ui::components::{IconName, button, ButtonKind, icon, select, select_option, settings_slider, switch, text_segment, tooltip};
use crate::ui::motion::ScalarMotion;
use crate::ui::settings_schema::{CATEGORIES, Control, Item, Page, Support};
use crate::ui::text_field::{FieldEvent, TextField};
use crate::ui::toolbar_i18n::{ToolbarLocale, UiMessage};
#[cfg(any(target_os = "windows", target_os = "linux"))]
use crate::ui::window_chrome::{self, CaptionAction};
use gpui::{
    AnyElement, App, AppContext, Bounds, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, Global,
    IntoElement, ParentElement, Render, ScrollHandle, Styled, Subscription, TitlebarOptions, Window, WindowBounds,
    WindowHandle, WindowOptions, div, point, prelude::*, px, size,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[path = "settings_pages.rs"]
mod pages;
#[path = "settings_webdav.rs"]
mod webdav;
#[path = "settings_fonts.rs"]
mod fonts;
#[path = "settings_shortcuts.rs"]
mod shortcut_fields;
use pages::{display_value, item_is_visible, readonly_input, section_heading, unavailable_action};

const NAV_ROW: f32 = 38.0;
const NAV_GAP: f32 = 4.0;
const NAV_MARK: f32 = 16.0;

const COMPACT_WIDTH: f32 = 760.0;

fn content_width(viewport: gpui::Size<gpui::Pixels>) -> f32 {
    let compact = f32::from(viewport.width) <= COMPACT_WIDTH;
    let (sidebar, padding) = if compact { (64.0, 16.0) } else { (212.0, 24.0) };
    (f32::from(viewport.width) - sidebar - padding * 2.0).clamp(0.0, 740.0)
}

fn control_width(viewport: gpui::Size<gpui::Pixels>) -> f32 {
    let width = content_width(viewport);
    if f32::from(viewport.width) <= COMPACT_WIDTH { width } else { (width - 220.0 - 24.0).clamp(0.0, 300.0) }
}

fn eid(prefix: &str, key: &str) -> gpui::ElementId {
    gpui::ElementId::Name(format!("{prefix}:{key}").into())
}

#[derive(Clone, Copy)]
enum SettingsWindowHandle {
    Opening,
    Ready(WindowHandle<SettingsWindow>),
}
impl Global for SettingsWindowHandle {}

pub(crate) fn close_if_orphaned(cx: &mut App) {
    let Some(SettingsWindowHandle::Ready(handle)) = cx.try_global::<SettingsWindowHandle>().copied() else { return; };
    let windows = cx.windows();
    if !windows.contains(&handle.into()) {
        cx.remove_global::<SettingsWindowHandle>();
        return;
    }
    // 设置由所有主窗口共享；正式工作区和开发窗口全部关闭后才释放设置。
    if windows.len() > 1 { return; }
    match handle.update(cx, |_, window, _| window.remove_window()) {
        Ok(()) => { cx.remove_global::<SettingsWindowHandle>(); }
        Err(error) => eprintln!("关闭设置窗口失败：{error}"),
    }
}

fn confirm_clear_data(scope: crate::app_data::Scope, window: &mut Window, cx: &mut App) {
    if window.has_active_prompt() { return; }
    let locale = ToolbarLocale::current(cx);
    if let Err(error) = crate::app_data::validate(scope) {
        let _ = super::dialogs::message(locale.app_text("settings.clearData.failed"), &error,
            [(gpui::PromptButton::cancel(locale.text("close")), 'c')], window, cx);
        return;
    }
    let (title, message, action, key) = if scope == crate::app_data::Scope::Settings {
        ("settings.resetSettings.label", "settings.resetSettings.confirm", "settings.resetSettings.action", 'r')
    } else { ("settings.clearData.label", "settings.clearData.confirm", "settings.clearData.action", 'd') };
    let response = super::dialogs::message(locale.app_text(title), locale.app_text(message), [
        (gpui::PromptButton::cancel(locale.text("cancel")), 'c'),
        (gpui::PromptButton::new(locale.app_text(action)), key),
    ], window, cx);
    window.to_async(cx).spawn(async move |context| {
        if response.await == Some(1) {
            let _ = context.update(|_, cx| cx.defer(move |cx| crate::quit_to_reset(scope, cx)));
        }
    }).detach();
}

pub fn open(cx: &mut App) {
    match cx.try_global::<SettingsWindowHandle>().copied() {
        Some(SettingsWindowHandle::Opening) => return,
        Some(SettingsWindowHandle::Ready(handle)) => {
            // 在设置窗口内再次触发快捷键时，GPUI 可能正借用这个窗口。
            if cx.windows().contains(&handle.into()) {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
                return;
            }
        }
        None => {}
    }
    let bounds = Bounds::centered(None, size(px(860.0), px(620.0)), cx);
    let options = WindowOptions {
        app_id: Some("com.nomo.desktop".into()),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions { title: Some(ToolbarLocale::current(cx).app_text("settings.windowTitle").into()), appears_transparent: true, traffic_light_position: Some(point(px(14.0), px(14.0))) }),
        window_min_size: Some(size(px(760.0), px(520.0))),
        #[cfg(target_os = "linux")]
        window_decorations: Some(gpui::WindowDecorations::Client),
        ..Default::default()
    };
    let had_owner = !cx.windows().is_empty();
    cx.set_global(SettingsWindowHandle::Opening);
    let opening = cx.open_window(options, |window, cx| {
        #[cfg(target_os = "windows")]
        if let Err(error) = window_chrome::disable_maximize(window) {
            eprintln!("禁用设置窗口最大化失败：{error}");
        }
        let view = cx.new(|cx| SettingsWindow::new(window,cx));
        window.focus(&view.read(cx).focus.clone(), cx);
        view
    });
    cx.spawn(async move |cx| {
        let result = opening.await;
        cx.update(|cx| match result {
            Ok(handle) => {
                cx.set_global(SettingsWindowHandle::Ready(handle));
                // 打开期间最后一个主窗口可能已关闭。
                if had_owner { close_if_orphaned(cx); }
            }
            Err(error) => {
                cx.remove_global::<SettingsWindowHandle>();
                eprintln!("打开设置窗口失败：{error}");
            }
        });
    }).detach();
}

pub struct SettingsWindow {
    focus: FocusHandle,
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    caption_focus: window_chrome::CaptionFocus,
    category: usize,
    category_transition: Option<(Instant, f32)>,
    title_locale: ToolbarLocale,
    cloud_location: Option<std::path::PathBuf>,
    cloud_location_error: Option<String>,
    cloud_migrating: bool,
    cloud_cards: Option<Vec<(Entity<webdav::CloudCard>, Subscription)>>,
    // 原生窗口后端在窗口生命周期内不变；仅保存静态翻译键，不保留平台句柄。
    tray_unavailable: Option<&'static str>,
    open_select: Option<&'static str>,
    font_picker: Option<(Entity<fonts::FontPicker>, Subscription)>,
    dragging: Option<&'static str>,
    /// 上限为当前分区开关数，切换分区即清空；窗口关闭时一并释放。
    toggles: HashMap<&'static str, ScalarMotion>,
    fields: HashMap<&'static str, Entity<TextField>>,
    /// 每个快捷键最多一个稳定错误键；切换语言时不替换草稿、焦点或校验结果。
    shortcut_errors: HashMap<&'static str, UiMessage>,
    shortcut_recording: Option<shortcut_fields::Recording>,
    shortcut_popup: Option<shortcut_fields::ShortcutPopup>,
    shortcut_return_focus: Option<FocusHandle>,
    shortcut_popup_focus: FocusHandle,
    shortcut_filter: usize,
    shortcut_reset_confirm: bool,
    /// 文本设置校验错误的稳定翻译键。
    field_errors: HashMap<&'static str, &'static str>,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
    image_test: Option<crate::image_import::ImportCancellation>,
    image_test_message: Option<UiMessage>,
    #[cfg(windows)]
    shell: ShellControls,
}
#[cfg(windows)]
#[derive(Default)]
struct ShellControls {
    running: Option<(&'static str, gpui::Task<()>)>,
    message: Option<(&'static str, Result<&'static str, String>)>,
}
impl Drop for SettingsWindow {
    fn drop(&mut self) { if let Some(cancel) = &self.image_test { cancel.cancel(); } }
}

impl Focusable for SettingsWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle { self.focus.clone() }
}

impl SettingsWindow {
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(CATEGORIES[self.category].page, Page::WebDav)
            && let Some(cards) = &self.cloud_cards {
            for (card, _) in cards {
                if card.read(cx).provider_open {
                    card.update(cx, |card, cx| { card.provider_open = false; cx.notify(); });
                    cx.stop_propagation(); return;
                }
                if card.read(cx).composing(window, cx) { cx.propagate(); return; }
            }
        }
        if self.shortcut_recording.take().is_some() {
            self.shortcut_errors.clear(); window.focus(&self.shortcut_popup_focus, cx);
            cx.stop_propagation(); cx.notify(); return;
        }
        if self.shortcut_popup.is_some() {
            self.close_shortcut_popup(window, cx); cx.stop_propagation(); return;
        }
        if let Some((picker, _)) = &self.font_picker {
            if picker.read(cx).composing(cx) { cx.propagate(); return; }
            self.font_picker = None;
            window.focus(&self.focus, cx);
            cx.stop_propagation(); cx.notify(); return;
        }
        if self.open_select.take().is_some() {
            cx.notify();
        } else {
            // 输入法组字先由字段处理，再按 Esc 才关闭设置。
            let editing = self.fields.values().any(|field| {
                let field = field.read(cx);
                field.focus_handle(cx).is_focused(window) && field.is_composing()
            });
            if editing { cx.propagate(); return; }
            window.remove_window();
        }
        cx.stop_propagation();
    }

    fn new(window: &Window, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            caption_focus: window_chrome::CaptionFocus::new(cx, false),
            title_locale: ToolbarLocale::current(cx),
            cloud_cards: None,
            cloud_location:None, cloud_location_error:None, cloud_migrating:false,
            category: 0, category_transition: None, open_select: None, font_picker: None, dragging: None,
            tray_unavailable: crate::ui::tray::unavailable_reason_key(window),
            toggles: HashMap::new(), fields: HashMap::new(), field_errors: HashMap::new(), shortcut_errors: HashMap::new(),
            shortcut_recording: None, shortcut_popup: None, shortcut_return_focus: None, shortcut_popup_focus: cx.focus_handle(), shortcut_filter: 0, shortcut_reset_confirm: false,
            scroll: ScrollHandle::new(), _subscriptions: Vec::new(),
            image_test: None, image_test_message: None,
            #[cfg(windows)]
            shell: ShellControls::default(),
        }
    }

    // 快速连点时从标记当前位置接续，不保留旧页面或旧控件。
    fn category_frame(&self, now: Instant) -> (f32, f32) {
        let target = self.category as f32;
        let Some((start, from)) = self.category_transition else { return (target, 1.0) };
        let t = super::motion::ease(now.duration_since(start).as_secs_f32() / 0.16);
        (from + (target - from) * t, t)
    }

    fn field(&mut self, item: &'static Item, placeholder: &'static str, cx: &mut Context<Self>) -> Entity<TextField> {
        if let Some(field) = self.fields.get(item.key) {
            field.update(cx, |field, cx| field.set_placeholder(placeholder, cx));
            return field.clone();
        }
        let settings = cx.global::<Settings>();
        let current = if item.key == "codeBlockPreviewLines" { settings.code_preview_lines.to_string() } else { settings.string(item.key) };
        let field = cx.new(|cx| {
            let mut field = TextField::new(placeholder, cx);
            field.set_settings_style();
            if item.key == "quickInsertTrigger" { field.set_settings_monospace(); }
            field.content = current;
            field
        });
        let key = item.key;
        self._subscriptions.push(cx.subscribe(&field, move |this, field, event, cx| {
            if matches!(event, FieldEvent::Changed) {
                let value = field.read(cx).content.trim().to_string();
                if field.read(cx).is_composing() {return;}
                if key == "codeBlockPreviewLines" {
                    let lines = value.parse::<u32>().ok().filter(|&n| n == 0 || n >= 3);
                    field.update(cx, |field, cx| field.set_invalid(lines.is_none(), cx));
                    if let Some(lines) = lines {
                        this.field_errors.remove(key);
                        Settings::set(cx, key, json!(lines));
                    } else {
                        this.field_errors.insert(key, "settings.codeBlockPreviewLines.invalid");
                    }
                    cx.notify();
                    return;
                }
                if key=="quickInsertTrigger" || key=="imageHandlingSettings.defaultImageWidth" {
                    let invalid=if key=="quickInsertTrigger" {!crate::nomo_mark::quick_insert::valid_trigger(&value)}else{crate::image_import::normalize_width(&value).is_none()};
                    field.update(cx,|field,cx|field.set_invalid(invalid,cx));
                    if invalid {this.field_errors.insert(key,if key=="quickInsertTrigger" {"settings.invalidTrigger"}else{"settings.invalidWidth"});}
                    else {this.field_errors.remove(key);let value=if key=="imageHandlingSettings.defaultImageWidth" {crate::image_import::normalize_width(&value).unwrap()}else{value};Settings::set(cx,key,json!(value));}
                    cx.notify();return;
                }
                Settings::set(cx, key, json!(value));
                cx.notify();
            }
        }));
        self.fields.insert(item.key, field.clone());
        field
    }

    fn render_control(&mut self, item: &'static Item, theme: &Theme, viewport: gpui::Size<gpui::Pixels>, cx: &mut Context<Self>) -> AnyElement {
        let locale = ToolbarLocale::current(cx);
        let settings = cx.global::<Settings>().clone();
        let key = item.key;
        let width = if key == "documentNavigationLayout" { content_width(viewport) } else { control_width(viewport) };
        let enabled = !matches!(item.support, Support::None(_))
            && (key != "quickInsertTrigger" || settings.bool("quickInsertEnabled"))
            && (key != "markdownLintRuleSet" || settings.bool("markdownLintEnabled"));
        let value = display_value(&settings, key);
        let segment_group = || div().w(px(width)).flex().p(px(4.0)).gap(px(4.0)).rounded(px(8.0))
            .bg(crate::ui::motion::color(theme.app_bg, theme.surface, 0.82))
            .border_1().border_color(theme.border).when(!enabled, |el| el.opacity(0.55));
        match &item.control {
            Control::Toggle => {
                let on = value.as_bool().unwrap_or(false);
                let (progress, running) = if enabled {
                    let reduced = crate::ui::popup::reduced_motion(cx);
                    let motion = self.toggles.entry(key).or_insert_with(|| ScalarMotion::settled(on));
                    motion.set(on, reduced, Duration::from_millis(160));
                    (motion.value(), motion.running())
                } else { (if on { 1.0 } else { 0.0 }, false) };
                switch(eid("toggle", key), progress, theme)
                    .children(running.then(crate::ui::motion::theme_frame))
                    .when(enabled, |el| el.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| Settings::set(cx, key, json!(!on)))))
                    .when(!enabled, |el| el.opacity(0.55).cursor(gpui::CursorStyle::OperationNotAllowed))
                    .into_any_element()
            }
            Control::BoolSegments(options) => {
                let current = value.as_bool().unwrap_or(false);
                segment_group().children(options.iter().map(|&(choice, label)| {
                    let caption = if key == "restoreSessionOnStartup" && !choice && settings.compact_mode {
                        "home.newFile"
                    } else { label };
                    text_segment(eid(key, label), locale.app_text(caption), current == choice, enabled, theme)
                        .when(enabled, |el| el.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            Settings::set(cx, key, Value::Bool(choice));
                        })))
                })).into_any_element()
            }
            Control::Choice(options) if key == "documentNavigationLayout" => {
                self.render_navigation_layout(options, value.as_str().unwrap_or_default(), width, theme, cx)
            }
            Control::Choice(options) if options.len() <= 4 => {
                let current = value.as_str().unwrap_or_default();
                let buttons = |options: &[(&'static str, &'static str)]| -> Vec<AnyElement> {
                    options.iter().map(|(value, label)| {
                        let value = *value;
                        let active = current == value;
                        let option_enabled = enabled && !(key == "closeWindowBehavior" && value == "close-to-tray" && self.tray_unavailable.is_some());
                        text_segment(eid(key, value), locale.app_text(label), active, option_enabled, theme)
                            .when(option_enabled, |el| el.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| Settings::set(cx, key, json!(value)))))
                            .when(enabled && !option_enabled, |el| el.opacity(0.55).tooltip(tooltip(locale.app_text(self.tray_unavailable.unwrap_or("settings.trayUnavailable")))))
                            .into_any_element()
                    }).collect()
                };
                let widest = options.iter().map(|(_, label)| locale.app_text(label).chars()
                    .map(|ch| if ch.is_ascii() { 7.0 } else { 13.0 }).sum::<f32>() + 24.0).fold(1.0_f32, f32::max);
                let preferred = if options.len() == 4 { 2 } else { options.len() };
                let columns = ((width / widest).floor() as usize).clamp(1, preferred);
                segment_group().flex_col().children(options.chunks(columns).map(|row| div().flex().gap(px(4.0)).children(buttons(row)))).into_any_element()
            }
            Control::Choice(options) => {
                let current = value.as_str().unwrap_or_default();
                let label = options.iter().find(|(value, _)| *value == current).map_or(current, |(_, label)| locale.app_text(label)).to_string();
                if !enabled {
                    return readonly_input(label, width, theme).justify_between()
                        .child(icon(IconName::ChevronDown, 14.0, theme.muted)).into_any_element();
                }
                let open = self.open_select == Some(key);
                let rows = options.iter().map(|(value, label)| {
                    let value = *value;
                    select_option(eid(key, value), locale.app_text(label), current == value, theme)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_select = None;
                            Settings::set(cx, key, json!(value));
                            cx.notify();
                        })).into_any_element()
                }).collect();
                let entity = cx.entity().downgrade();
                let trigger = select(eid("select", key), label, open, width, viewport, crate::ui::popup::reduced_motion(cx), theme, rows, move |_, cx| {
                    entity.update(cx, |this, cx| { this.open_select = None; cx.notify(); }).ok();
                });
                div().id(eid("select-wrap", key)).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.open_select = Some(key); cx.notify();
                })).child(trigger).into_any_element()
            }
            Control::Range { min, max, step, unit } => {
                let (min, max, step) = (*min, *max, *step);
                let value = value.as_f64().unwrap_or(min).clamp(min, max);
                let fraction = ((value - min) / (max - min)) as f32;
                let display = if key == "outlineDefaultExpandLevel" { format!("H{}", value.round() as i64) }
                    else if step < 1.0 { format!("{value:.2}{unit}") } else { format!("{}{unit}", value.round() as i64) };
                if !enabled { return readonly_input(display, width, theme).into_any_element(); }
                let entity = cx.entity().downgrade();
                let on_change = Rc::new(move |fraction: f32, dragging: bool, _: &mut Window, cx: &mut App| {
                    let raw = min + (max - min) * fraction as f64;
                    let snapped = ((raw - min) / step).round() * step + min;
                    let value: Value = if step < 1.0 { json!((snapped * 100.0).round() / 100.0) } else { json!(snapped.round() as i64) };
                    Settings::set_with(cx, key, value, !dragging);
                    entity.update(cx, |this, cx| { this.dragging = dragging.then_some(key); cx.notify(); }).ok();
                });
                div().flex().items_center().gap(px(12.0))
                    .child(settings_slider(eid("slider", key), fraction, self.dragging == Some(key), (width - 86.0).max(16.0), theme, on_change))
                    .child(div().w(px(74.0)).text_right().text_size(px(13.0))
                        .font_family(crate::theme::font_for(crate::theme::Family::Mono, false, false).family)
                        .text_color(theme.muted).child(display)).into_any_element()
            }
            Control::Text { placeholder, compact } => {
                let placeholder = locale.app_text(placeholder);
                let width = if key == "quickInsertTrigger" { width.min(64.0) } else if *compact { width.min(180.0) } else { width };
                if enabled { div().w(px(width)).flex().child(self.field(item, placeholder, cx)).into_any_element() }
                else {
                    let text = value.as_str().filter(|value| !value.is_empty()).unwrap_or(placeholder);
                    readonly_input(text.to_string(), width, theme).into_any_element()
                }
            }
            Control::FontFamily => self.render_font_control(item, theme, width, viewport, cx),
            Control::Action(label) if matches!(key, "clearAppData" | "resetSettings") => {
                let scope = if key == "resetSettings" { crate::app_data::Scope::Settings } else { crate::app_data::Scope::Usage };
                let icon = if key == "resetSettings" { IconName::RefreshCw } else { IconName::Trash2 };
                button(eid("data-action", key), locale.app_text(label), Some(icon), ButtonKind::Secondary, theme)
                    .on_click(cx.listener(move |_, _, window, cx| super::settings_window::confirm_clear_data(scope, window, cx)))
                    .into_any_element()
            },
            Control::Action(label) if key=="updateCheck" => {
                let busy=super::updates::busy(cx);
                let state = super::updates::chrome_state(cx);
                let label = match state {
                    Some(super::chrome::ChromeUpdateState::Available) => locale.text("softwareUpdateViewDetails").into(),
                    Some(super::chrome::ChromeUpdateState::Downloading(0)) => locale.app_text("updates.connecting").into(),
                    Some(super::chrome::ChromeUpdateState::Downloading(p)) => locale.app_format("settings.downloading", &[("progress", &p.to_string())]),
                    Some(super::chrome::ChromeUpdateState::Verifying) => locale.app_text("updates.verifying").into(),
                    Some(super::chrome::ChromeUpdateState::Cancelling) => locale.app_text("updates.cancelling").into(),
                    Some(super::chrome::ChromeUpdateState::Failed) => locale.app_text("updates.downloadFailedNotice").into(),
                    Some(super::chrome::ChromeUpdateState::Downloaded) => locale.app_text(if cfg!(target_os="linux") { "updates.linuxInstall" } else { "settings.restartInstall" }).into(),
                    #[cfg(target_os = "linux")]
                    Some(super::chrome::ChromeUpdateState::Installing) => locale.app_text("updates.linuxInstalling").into(),
                    #[cfg(target_os = "linux")]
                    Some(super::chrome::ChromeUpdateState::RestartRequired) => locale.app_text("updates.linuxRestart").into(),
                    _ if busy => locale.app_text("settings.checking").into(), _ => locale.app_text(label).into(),
                };
                super::components::button_shell("update-check", ButtonKind::Secondary, theme)
                    .when(matches!(state, Some(super::chrome::ChromeUpdateState::Downloading(_) | super::chrome::ChromeUpdateState::Verifying | super::chrome::ChromeUpdateState::Cancelling)), |el| {
                        el.min_w(px(142.0)).justify_center().child(div().size(px(15.0)).flex_none().text_color(theme.accent_strong).child(super::components::DownloadingArrow))
                    }).child(label)
                    .when(!busy,|el|el.on_click(cx.listener(|_,_,window,cx|super::updates::action(window,cx))))
                    .when(busy,|el|el.opacity(0.55)).into_any_element()
            },
            Control::Action(label) if key == "imageConnectionTest" => {
                let busy = self.image_test.is_some();
                div().flex().flex_col().gap(px(6.0)).child(
                    button("image-connection-test", if busy { locale.app_text("settings.checking") } else { locale.app_text(label) }, None,
                        if busy { ButtonKind::Disabled } else { ButtonKind::Secondary }, theme)
                        .when(!busy, |el| el.on_click(cx.listener(|view, _, _, cx| {
                            let value = cx.global::<Settings>().value("imageHandlingSettings");
                            let settings = crate::image_import::ImageSettings::read(&value);
                            let cancel = crate::image_import::ImportCancellation::default();
                            view.image_test = Some(cancel.clone()); view.image_test_message = None;
                            let task = cx.background_executor().spawn(async move { crate::image_import::test_connection(settings, cancel) });
                            cx.spawn(async move |this, cx| {
                                let result = task.await;
                                let _ = this.update(cx, |view, cx| {
                                    view.image_test = None;
                                    if cx.global::<Settings>().value("imageHandlingSettings") == value {
                                        view.image_test_message = Some(result.map_or_else(|error| UiMessage::raw(error).context("settings.connectionFailed"), |_| UiMessage::new("settings.connectionSuccess")));
                                    }
                                    cx.notify();
                                });
                            }).detach(); cx.notify();
                        }))))
                    .children(self.image_test_message.as_ref().map(|message| div().text_size(px(12.0)).text_color(theme.muted).child(message.render(locale))))
                    .into_any_element()
            },
            #[cfg(windows)]
            Control::Action(label) if matches!(key, "markdownAssociation" | "contextMenuRegistration") => {
                self.render_shell_action(key, locale.app_text(label), theme, cx)
            }
            Control::Action(label) => unavailable_action(key, locale.app_text(label), theme, locale).into_any_element(),
            Control::ThemePicker => div().into_any_element(),
        }
    }

    fn render_item(&mut self, item: &'static Item, theme: &Theme, viewport: gpui::Size<gpui::Pixels>, cx: &mut Context<Self>) -> AnyElement {
        if matches!(item.control, Control::ThemePicker) { return self.render_theme_picker(theme, viewport, cx); }
        let locale = ToolbarLocale::current(cx);
        let compact = f32::from(viewport.width) <= COMPACT_WIDTH || item.key == "documentNavigationLayout";
        let note = match &item.support {
            Support::Full => None,
            Support::Partial(reason) | Support::None(reason) => Some(locale.app_text(reason)),
        };
        let control = self.render_control(item, theme, viewport, cx);
        let error = self.field_errors.get(item.key).map(|key| locale.app_text(key));
        let (label, description) = if item.key == "ctrlWheelZoomEnabled" && cfg!(target_os = "macos") {
            (locale.app_text("settings.commandZoom"), locale.app_text("settings.commandZoomDescription"))
        } else if item.key == "imageHandlingSettings.imageInsertStrategy"
            && display_value(cx.global::<Settings>(), item.key) == serde_json::json!(crate::embedded_images::STRATEGY) {
            (locale.app_text(item.label), locale.app_text("settings.imageHandlingSettings.imageInsertStrategy.embedded"))
        } else { (locale.app_text(item.label), locale.app_text(item.description)) };
        div().flex_none().min_h(px(64.0)).py(px(12.0)).border_t_1().border_color(theme.border.opacity(0.72))
            .flex().justify_between()
            .when(compact, |el| el.flex_col().items_start().gap(px(10.0)))
            .when(!compact, |el| el.items_center().gap(px(24.0)))
            .child(div().when(!compact, |el| el.flex_1()).when(compact, |el| el.w_full())
                .min_w(px(0.0)).flex().flex_col().gap(px(4.0))
                .child(div().id(eid("setting-label", item.key)).text_size(px(14.0))
                    .line_height(gpui::relative(1.35)).font_weight(FontWeight(650.0)).text_color(theme.fg).child(label)
                    .when_some(note, |el, reason| el.tooltip(tooltip(locale.app_format("settings.supportScope", &[("reason", reason)])))))
                .when(!description.is_empty(), |el| el.child(div().text_size(px(13.0))
                    .line_height(gpui::relative(1.45)).text_color(theme.muted).child(description)))
                .children(error.map(|error| div().text_size(px(13.0)).line_height(gpui::relative(1.45))
                    .text_color(gpui::rgb(0xd14343)).child(error))))
            .child(div().w(px(if compact { content_width(viewport) } else { control_width(viewport) })).flex_none().flex().justify_end().child(control)).into_any_element()
    }

    fn render_groups(&mut self, groups: &'static [crate::ui::settings_schema::Group], theme: &Theme, viewport: gpui::Size<gpui::Pixels>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let settings = cx.global::<Settings>().clone();
        groups.iter().map(|group| {
            let rows: Vec<AnyElement> = group.items.iter().filter(|item| item_is_visible(item, &settings))
                .map(|item| self.render_item(item, theme, viewport, cx)).collect();
            div().flex_none().flex().flex_col().w_full().max_w(px(740.0))
                .child(section_heading(ToolbarLocale::current(cx).app_text(group.title), group.badge, theme)).children(rows).into_any_element()
        }).collect()
    }
}


impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = ToolbarLocale::current(cx);
        if self.title_locale != locale {
            self.title_locale = locale;
            window.set_window_title(locale.app_text("settings.windowTitle"));
        }
        super::updates::defer_pending(window,cx);
        let animate_theme = Theme::ui_transition_active(cx);
        let theme = Theme::ui(cx);
        let viewport = window.viewport_size();
        let compact = f32::from(viewport.width) <= COMPACT_WIDTH;
        let ui_font = cx.global::<Settings>().string("uiFontFamily");
        let ui_font = if ui_font.trim().is_empty() { crate::theme::ui_font_family().to_string() } else { ui_font };
        let category = &CATEGORIES[self.category];
        let category_title = if matches!(category.page, Page::About) { locale.app_text("settings.aboutTitle") } else { locale.app_text(category.title) };
        if super::popup::reduced_motion(cx) || !window.is_window_active() { self.category_transition = None; }
        let (mark, reveal) = self.category_frame(Instant::now());
        if reveal < 1.0 { window.request_animation_frame(); } else { self.category_transition = None; }
        let nav: Vec<AnyElement> = CATEGORIES
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let active = index == self.category;
                div()
                    .id(("category", index))
                    .h(px(NAV_ROW)).flex_none()
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .rounded(px(4.0))
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .text_color(if active { theme.accent_strong } else { theme.muted })
                    .when(active, |el| el.bg(theme.sidebar_active))
                    .when(!active, |el| el.hover(|style| style.bg(theme.hover)))
                    .when(compact, |el| el.justify_center().tooltip(tooltip(locale.app_text(entry.title))))
                    .child(icon(entry.icon, 16.0, if active { theme.accent_strong } else { theme.muted }))
                    .when(!compact, |el| el.child(locale.app_text(entry.title)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if this.category != index {
                            let now = Instant::now();
                            this.category_transition = (!super::popup::reduced_motion(cx)).then(|| (now, this.category_frame(now).0));
                            this.category = index;
                        }
                        this.shortcut_recording = None;
                        this.shortcut_popup = None;
                        this.shortcut_return_focus = None;
                        this.shortcut_errors.clear();
                        this.shortcut_reset_confirm = false;
                        this.open_select = None;
                        this.font_picker = None;
                        this.toggles.clear();
                        this.scroll.set_offset(point(px(0.0), px(0.0)));
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let content: Vec<AnyElement> = match &category.page {
            Page::Groups(groups) => self.render_groups(groups, &theme, viewport, cx),
            Page::About => self.render_about(&theme, viewport, cx),
            Page::Shortcuts => Vec::new(),
            Page::WebDav => self.render_webdav(&theme, window, cx),
        };
        let body = if matches!(category.page, Page::Shortcuts) {
            self.render_shortcuts(&theme, viewport, cx)
        } else {
            div().id("settings-content").flex_1().min_h(px(0.0)).overflow_y_scroll()
                .track_scroll(&self.scroll).p(px(if compact { 16.0 } else { 24.0 }))
                .child(div().w_full().max_w(px(740.0)).flex().flex_col().gap(px(28.0)).children(content))
                .into_any_element()
        };
        // 原生按钮位于透明标题栏内。窄侧栏同样将图标放到按钮下方。
        let has_traffic_lights = cfg!(target_os = "macos") && !window.is_fullscreen();
        let mut nav_drag = div().id("settings-nav-drag-area").relative().h(px(42.0)).flex_none()
            .flex().items_center().gap(px(10.0)).px(px(if compact { 0.0 } else { 14.0 }))
            .when(has_traffic_lights, |el| el.h(px(76.0)).pt(px(34.0)))
            .when(compact, |el| el.justify_center())
            .border_b_1().border_color(theme.border)
            .child(gpui::img("app/128x128.png").size(px(22.0)).flex_none())
            .when(!compact, |el| el.child(div().text_size(px(14.0)).font_weight(FontWeight::BOLD).child(locale.app_text("settings.title"))));
        #[cfg(target_os = "windows")]
        { nav_drag = nav_drag.child(window_chrome::drag_surface("settings-nav-drag")); }
        #[cfg(target_os = "linux")]
        { nav_drag = window_chrome::titlebar_drag(nav_drag, &self.caption_focus, false); }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        { nav_drag = nav_drag.on_mouse_down(gpui::MouseButton::Left, |_, window, _| window.start_window_move()); }

        let heading = div().flex().items_center().gap(px(8.0)).child(category_title)
            .when(matches!(category.page, Page::WebDav), |el| el.child(pages::settings_badge("Beta", &theme)));
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let header = div().id("settings-header").relative().h(px(42.0)).flex_none().flex().items_center()
            .pl(px(16.0)).border_b_1().border_color(theme.border);
        #[cfg(target_os = "windows")]
        let header = header.child(window_chrome::drag_surface("settings-header-drag"));
        #[cfg(target_os = "linux")]
        let header = window_chrome::titlebar_drag(header, &self.caption_focus, false);
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let header = header.child(div().flex_1().min_w(px(0.0)).text_size(px(16.0)).font_weight(FontWeight::BOLD)
                .text_color(theme.heading).child(heading))
            .when(window_chrome::uses_caption_controls(window), |bar| bar.child(window_chrome::caption_controls(&theme, window, &self.caption_focus, 46.0, |action, window, _| match action {
                CaptionAction::Minimize => window.minimize_window(),
                CaptionAction::Maximize => {}
                CaptionAction::Close => window.remove_window(),
            })));
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        let header = div().h(px(if has_traffic_lights { 76.0 } else { 56.0 }))
            .flex_none().flex().items_end().px(px(24.0)).pb(px(10.0))
            .text_size(px(18.0)).font_weight(FontWeight::BOLD).text_color(theme.heading)
            .on_mouse_down(gpui::MouseButton::Left, |_, window, _| window.start_window_move())
            .child(heading);

        let mut root = div()
            .id("settings")
            .relative().children(animate_theme.then(crate::ui::motion::theme_frame))
            .track_focus(&self.focus)
            .key_context(if self.shortcut_popup.is_some() { "Settings ShortcutRecorder" } else { "Settings" })
            .capture_key_down(cx.listener(Self::record_shortcut))
            .capture_action(cx.listener(|this, _: &crate::ui::text_field::FieldCancel, window, cx| this.escape(window, cx)))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" { this.escape(window, cx); }
            }))
            .size_full()
            .flex()
            .bg(theme.app_bg)
            .text_color(theme.fg)
            .font_family(ui_font)
            .child(
                div()
                    .w(px(if compact { 64.0 } else { 212.0 }))
                    .h_full()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .bg(crate::ui::motion::color(theme.app_bg, theme.rail_bg, 0.78))
                    .border_r_1()
                    .border_color(theme.border)
                    .child(nav_drag)
                    .child(div().id("settings-nav-list").flex_1().min_h(px(0.0)).overflow_y_scroll()
                        .py(px(12.0)).px(px(10.0))
                        .child(div().relative().flex().flex_col().gap(px(NAV_GAP)).children(nav)
                            .child(div().absolute().left_0().top(px((NAV_ROW - NAV_MARK) * 0.5 + mark * (NAV_ROW + NAV_GAP)))
                                .w(px(2.0)).h(px(NAV_MARK)).rounded_full().bg(theme.accent_strong)))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(div().flex_1().min_h(px(0.0)).flex().flex_col()
                        .when(reveal < 1.0, |el| el.opacity(0.82 + 0.18 * reveal)).child(body)),
            )
            .children((!window.has_active_prompt()).then(||super::updates::render_notice(window,cx)).flatten().map(|notice|gpui::deferred(notice).with_priority(10)));
        #[cfg(target_os = "windows")]
        if !window.is_maximized() && !window.is_fullscreen() {
            root = root.child(window_chrome::top_resize_guard(window));
        }
        #[cfg(target_os = "linux")]
        { root = root.children(window_chrome::resize_edges(window)); }
        root
    }
}
