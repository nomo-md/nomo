//! 设置窗口：左侧分区导航，右侧保留原版各分区的结构与控件。
//!
//! 已接通的修改立即生效；未接通项显示为禁用状态，不创建输入实体或写入配置。
use crate::settings::Settings;
use crate::theme::Theme;
use crate::ui::components::{IconName, button, ButtonKind, icon, select, select_option, settings_slider, small_icon_button, switch, text_segment, tooltip};
use crate::ui::motion::ScalarMotion;
use crate::ui::settings_schema::{ABOUT_ITEMS, CATEGORIES, Control, Item, Page, Support};
use crate::ui::text_field::{FieldEvent, TextField};
use crate::ui::toolbar_i18n::{ToolbarLocale, UiMessage};
#[cfg(any(target_os = "windows", target_os = "linux"))]
use crate::ui::window_chrome::{self, CaptionAction};
use gpui::{
    AnyElement, App, AppContext, Bounds, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, Global,
    IntoElement, ParentElement, Render, ScrollHandle, SharedString, Styled, Subscription, TitlebarOptions, Window,
    WindowBounds, WindowHandle, WindowOptions, div, point, prelude::*, px, size,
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
use pages::{card_divider, display_value, item_is_visible, readonly_input, section_heading, settings_card, unavailable_action};

const NAV_ROW: f32 = 34.0;
const NAV_GAP: f32 = 3.0;
const NAV_MARK: f32 = 16.0;

const COMPACT_WIDTH: f32 = 760.0;

fn content_width(viewport: gpui::Size<gpui::Pixels>) -> f32 {
    let compact = f32::from(viewport.width) <= COMPACT_WIDTH;
    let (sidebar, padding) = if compact { (64.0, 16.0) } else { (228.0, 28.0) };
    (f32::from(viewport.width) - sidebar - padding * 2.0).clamp(0.0, 720.0)
}

fn card_inner_width(viewport: gpui::Size<gpui::Pixels>) -> f32 {
    (content_width(viewport) - 32.0).max(0.0)
}

fn control_width(viewport: gpui::Size<gpui::Pixels>) -> f32 {
    let inner = card_inner_width(viewport);
    if f32::from(viewport.width) <= COMPACT_WIDTH {
        inner
    } else {
        (inner - 230.0 - 20.0).clamp(180.0, 280.0)
    }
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
    let bounds = Bounds::centered(None, size(px(900.0), px(640.0)), cx);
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
    search: Entity<TextField>,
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
            if self.search.read(cx).focus_handle(cx).is_focused(window) && self.search.read(cx).is_composing() {
                cx.propagate();
                return;
            }
            if !self.search.read(cx).content.trim().is_empty() {
                self.search.update(cx, |field, cx| field.set_text("", cx));
                window.focus(&self.focus, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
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
        let search = cx.new(|cx| {
            let mut field = TextField::new(ToolbarLocale::current(cx).app_text("settings.search"), cx);
            field.set_settings_search_style();
            field
        });
        let search_sub = cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, FieldEvent::Changed) {
                this.open_select = None;
                this.font_picker = None;
                this.scroll.set_offset(point(px(0.0), px(0.0)));
                cx.notify();
            }
        });
        Self {
            focus: cx.focus_handle(),
            search,
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            caption_focus: window_chrome::CaptionFocus::new(cx, false),
            title_locale: ToolbarLocale::current(cx),
            cloud_cards: None,
            cloud_location:None, cloud_location_error:None, cloud_migrating:false,
            category: 0, category_transition: None, open_select: None, font_picker: None, dragging: None,
            tray_unavailable: crate::ui::tray::unavailable_reason_key(window),
            toggles: HashMap::new(), fields: HashMap::new(), field_errors: HashMap::new(), shortcut_errors: HashMap::new(),
            shortcut_recording: None, shortcut_popup: None, shortcut_return_focus: None, shortcut_popup_focus: cx.focus_handle(), shortcut_filter: 0, shortcut_reset_confirm: false,
            scroll: ScrollHandle::new(), _subscriptions: vec![search_sub],
            image_test: None, image_test_message: None,
            #[cfg(windows)]
            shell: ShellControls::default(),
        }
    }

    fn select_category(&mut self, index: usize, clear_search: bool, cx: &mut Context<Self>) {
        if clear_search && !self.search.read(cx).content.is_empty() {
            self.search.update(cx, |field, cx| field.set_text("", cx));
        }
        if self.category != index {
            let now = Instant::now();
            self.category_transition = (!super::popup::reduced_motion(cx)).then(|| (now, self.category_frame(now).0));
            self.category = index;
        }
        self.shortcut_recording = None;
        self.shortcut_popup = None;
        self.shortcut_return_focus = None;
        self.shortcut_errors.clear();
        self.shortcut_reset_confirm = false;
        self.open_select = None;
        self.font_picker = None;
        self.toggles.clear();
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        cx.notify();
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
        let compact_row = f32::from(viewport.width) <= COMPACT_WIDTH || key == "documentNavigationLayout";
        let width = if key == "documentNavigationLayout" { card_inner_width(viewport) } else { control_width(viewport) };
        let enabled = !matches!(item.support, Support::None(_))
            && (key != "quickInsertTrigger" || settings.bool("quickInsertEnabled"))
            && (!matches!(key, "markdownLintRuleSet" | "markdownLintInlineEnabled" | "markdownLintDisabledRules")
                || settings.bool("markdownLintEnabled"))
            && (!matches!(key, "spellCheckLanguage" | "spellCheckIgnoreCamelCase" | "spellCheckIgnoreUppercase" | "spellCheckUserDictionary")
                || settings.bool("spellCheckEnabled"));
        let value = display_value(&settings, key);
        let well_bg = if theme.dark {
            crate::ui::motion::color(theme.app_bg, theme.surface, 0.35)
        } else {
            crate::ui::motion::color(theme.app_bg, theme.border, 0.28)
        };
        let segment_well = |w: Option<f32>| {
            div()
                .when_some(w, |el, w| el.w(px(w)))
                .when(w.is_none(), |el| el.w_full())
                .h(px(32.0))
                .p(px(2.5))
                .flex()
                .items_center()
                .gap(px(2.0))
                .rounded(px(8.0))
                .bg(well_bg)
                .border_1()
                .border_color(theme.border.opacity(0.75))
                .when(!enabled, |el| el.opacity(0.55))
        };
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
                    .when(!enabled, |el| el.opacity(0.5).cursor(gpui::CursorStyle::OperationNotAllowed))
                    .into_any_element()
            }
            Control::BoolSegments(options) => {
                let current = value.as_bool().unwrap_or(false);
                let needed: f32 = options.iter().map(|&(choice, label)| {
                    let caption = if key == "restoreSessionOnStartup" && !choice && settings.compact_mode { "home.newFile" } else { label };
                    locale.app_text(caption).chars().map(|ch| if ch.is_ascii() { 7.0 } else { 12.5 }).sum::<f32>() + 24.0
                }).sum::<f32>() + 8.0;
                let well_w = (!compact_row).then(|| needed.clamp(160.0, width));
                segment_well(well_w).children(options.iter().map(|&(choice, label)| {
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
            Control::Choice(options) => {
                let current = value.as_str().unwrap_or_default();
                let needed: f32 = options.iter().map(|(_, label)| {
                    locale.app_text(label).chars().map(|ch| if ch.is_ascii() { 7.0 } else { 12.5 }).sum::<f32>() + 22.0
                }).sum::<f32>() + 8.0;
                // 仅在单行排得下时展示分段胶囊；更长或多选项统一切为下拉，避免 2×2 笨重堆叠。
                let use_segments = options.len() <= 4 && needed <= width;
                if use_segments {
                    let well_w = (!compact_row).then(|| needed.clamp(168.0, width));
                    return segment_well(well_w).children(options.iter().map(|(value, label)| {
                        let value = *value;
                        let active = current == value;
                        let option_enabled = enabled && !(key == "closeWindowBehavior" && value == "close-to-tray" && self.tray_unavailable.is_some());
                        text_segment(eid(key, value), locale.app_text(label), active, option_enabled, theme)
                            .when(option_enabled, |el| el.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| Settings::set(cx, key, json!(value)))))
                            .when(enabled && !option_enabled, |el| el.opacity(0.5).tooltip(tooltip(locale.app_text(self.tray_unavailable.unwrap_or("settings.trayUnavailable")))))
                    })).into_any_element();
                }
                let select_w = if compact_row { width } else { width.min(232.0) };
                let label = options.iter().find(|(value, _)| *value == current).map_or(current, |(_, label)| locale.app_text(label)).to_string();
                if !enabled {
                    return readonly_input(label, select_w, theme).justify_between()
                        .child(icon(IconName::ChevronDown, 13.0, theme.muted)).into_any_element();
                }
                let open = self.open_select == Some(key);
                let rows = options.iter().map(|(value, label)| {
                    let value = *value;
                    let option_enabled = !(key == "closeWindowBehavior" && value == "close-to-tray" && self.tray_unavailable.is_some());
                    select_option(eid(key, value), locale.app_text(label), current == value, theme)
                        .when(option_enabled, |el| el.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_select = None;
                            Settings::set(cx, key, json!(value));
                            cx.notify();
                        })))
                        .when(!option_enabled, |el| {
                            el.opacity(0.5)
                                .cursor(gpui::CursorStyle::OperationNotAllowed)
                                .tooltip(tooltip(locale.app_text(self.tray_unavailable.unwrap_or("settings.trayUnavailable"))))
                        })
                        .into_any_element()
                }).collect();
                let entity = cx.entity().downgrade();
                let trigger = select(eid("select", key), label, open, select_w, viewport, crate::ui::popup::reduced_motion(cx), theme, rows, move |_, cx| {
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
                if !enabled { return readonly_input(display, width.min(180.0), theme).into_any_element(); }
                let default_val = crate::settings::default_value(key);
                let modified = default_val.as_f64().is_some_and(|def| (value - def).abs() > step * 0.25);
                let entity = cx.entity().downgrade();
                let on_change = Rc::new(move |fraction: f32, dragging: bool, _: &mut Window, cx: &mut App| {
                    let raw = min + (max - min) * fraction as f64;
                    let snapped = ((raw - min) / step).round() * step + min;
                    let value: Value = if step < 1.0 { json!((snapped * 100.0).round() / 100.0) } else { json!(snapped.round() as i64) };
                    Settings::set_with(cx, key, value, !dragging);
                    entity.update(cx, |this, cx| { this.dragging = dragging.then_some(key); cx.notify(); }).ok();
                });
                let total_w = if compact_row { width } else { width.min(256.0) };
                let reset_w = if modified { 28.0 } else { 0.0 };
                let slider_w = (total_w - 64.0 - 10.0 - reset_w).max(48.0);
                div().flex().items_center().gap(px(8.0))
                    .when(modified, |el| {
                        el.child(
                            small_icon_button(eid("reset", key), IconName::RotateCcw, false, theme)
                                .tooltip(tooltip(locale.app_text("settings.resetDefault")))
                                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                    Settings::set(cx, key, default_val.clone());
                                })),
                        )
                    })
                    .child(settings_slider(eid("slider", key), fraction, self.dragging == Some(key), slider_w, theme, on_change))
                    .child(
                        div()
                            .min_w(px(62.0))
                            .h(px(26.0))
                            .px(px(8.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.0))
                            .bg(theme.app_bg)
                            .border_1()
                            .border_color(theme.border.opacity(0.75))
                            .text_size(px(12.0))
                            .font_family(crate::theme::font_for(crate::theme::Family::Mono, false, false).family)
                            .text_color(theme.fg)
                            .child(display),
                    )
                    .into_any_element()
            }
            Control::Text { placeholder, compact } if key == "codeBlockPreviewLines" && enabled => {
                let placeholder = locale.app_text(placeholder);
                let field = self.field(item, placeholder, cx);
                let current = settings.code_preview_lines;
                let dec_field = field.clone();
                let inc_field = field.clone();
                let step_btn = |id: gpui::ElementId, glyph: IconName, active: bool| {
                    div()
                        .id(id)
                        .size(px(30.0))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.surface)
                        .shadow(vec![theme.raised_shadow.clone()])
                        .when(active, |el| el.cursor_pointer().hover(|style| style.bg(theme.hover)))
                        .when(!active, |el| el.opacity(0.45).cursor(gpui::CursorStyle::OperationNotAllowed))
                        .child(icon(glyph, 13.0, theme.fg))
                };
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        step_btn(eid("step-dec", key), IconName::Minus, current > 0).when(current > 0, |el| {
                            el.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                let cur = cx.global::<Settings>().code_preview_lines;
                                let next = if cur <= 3 { 0 } else { cur - 1 };
                                dec_field.update(cx, |f, cx| f.set_text(&next.to_string(), cx));
                            }))
                        }),
                    )
                    .child(div().w(px(if *compact { 76.0 } else { 96.0 })).flex().child(field))
                    .child(
                        step_btn(eid("step-inc", key), IconName::Plus, current < 999).when(current < 999, |el| {
                            el.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                let cur = cx.global::<Settings>().code_preview_lines;
                                let next = if cur == 0 { 3 } else { cur.saturating_add(1).min(999) };
                                inc_field.update(cx, |f, cx| f.set_text(&next.to_string(), cx));
                            }))
                        }),
                    )
                    .into_any_element()
            }
            Control::Text { placeholder, compact } => {
                let placeholder = locale.app_text(placeholder);
                let field_w = if key == "quickInsertTrigger" {
                    width.min(64.0)
                } else if *compact {
                    width.min(168.0)
                } else if compact_row {
                    width
                } else {
                    width.min(256.0)
                };
                if enabled { div().w(px(field_w)).flex().child(self.field(item, placeholder, cx)).into_any_element() }
                else {
                    let text = value.as_str().filter(|value| !value.is_empty()).unwrap_or(placeholder);
                    readonly_input(text.to_string(), field_w, theme).into_any_element()
                }
            }
            Control::FontFamily => self.render_font_control(item, theme, if compact_row { width } else { width.min(232.0) }, viewport, cx),
            Control::Action(label) if matches!(key, "clearAppData" | "resetSettings") => {
                let scope = if key == "resetSettings" { crate::app_data::Scope::Settings } else { crate::app_data::Scope::Usage };
                let icon = if key == "resetSettings" { IconName::RefreshCw } else { IconName::Trash2 };
                let kind = if key == "clearAppData" { ButtonKind::Danger } else { ButtonKind::Secondary };
                button(eid("data-action", key), locale.app_text(label), Some(icon), kind, theme)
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
                div().flex().flex_col().items_end().gap(px(6.0)).child(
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
            Control::LintDisabledRules => {
                let rules = settings.disabled_lint_rules();
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(6.0))
                    .when(!enabled, |el| el.opacity(0.5))
                    .children(rules.into_iter().map(|rule| {
                        let code = format!("MD{rule:03}");
                        div()
                            .id(eid("lint-disabled", &code))
                            .h(px(24.0))
                            .px(px(8.0))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .rounded_full()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.app_bg)
                            .text_size(px(11.5))
                            .font_family(crate::theme::font_for(crate::theme::Family::Mono, false, false).family)
                            .text_color(theme.fg)
                            .when(enabled, |el| {
                                el.cursor_pointer()
                                    .hover(|style| style.border_color(theme.accent).bg(theme.hover))
                                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                        Settings::enable_lint_rule(cx, rule);
                                    }))
                            })
                            .child(code)
                            .child(icon(IconName::Close, 11.0, theme.muted))
                    }))
                    .into_any_element()
            }
            Control::SpellDictionary => {
                let words = crate::spell_check::user_words();
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(6.0))
                    .when(!enabled, |el| el.opacity(0.5))
                    .children(words.into_iter().take(48).map(|word| {
                        let remove_word = word.clone();
                        div()
                            .id(eid("spell-word", &word))
                            .h(px(24.0))
                            .px(px(8.0))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .rounded_full()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.app_bg)
                            .text_size(px(12.0))
                            .text_color(theme.fg)
                            .when(enabled, |el| {
                                el.cursor_pointer()
                                    .hover(|style| style.border_color(theme.accent).bg(theme.hover))
                                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                        crate::spell_check::remove_user_word(&remove_word);
                                        cx.refresh_windows();
                                        cx.notify();
                                    }))
                            })
                            .child(word)
                            .child(icon(IconName::Close, 11.0, theme.muted))
                    }))
                    .into_any_element()
            }
            Control::ThemePicker => div().into_any_element(),
        }
    }

    fn render_item(&mut self, item: &'static Item, theme: &Theme, viewport: gpui::Size<gpui::Pixels>, cx: &mut Context<Self>) -> AnyElement {
        if matches!(item.control, Control::ThemePicker) { return self.render_theme_picker(theme, viewport, cx); }
        if item.key == "compactMode" {
            let available = (card_inner_width(viewport) - 2.0).max(0.0);
            let current = cx.global::<Settings>().compact_mode;
            let choices = super::interface_layout::choices(current, available, theme, cx, move |compact, _, cx| {
                Settings::set(cx, item.key, Value::Bool(compact));
            });
            return div().flex_none().flex().justify_center().p(px(16.0)).child(choices).into_any_element();
        }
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
        div()
            .flex_none()
            .min_h(px(54.0))
            .px(px(16.0))
            .py(px(13.0))
            .flex()
            .justify_between()
            .when(compact, |el| el.flex_col().items_start().gap(px(10.0)))
            .when(!compact, |el| el.items_center().gap(px(20.0)))
            .child(
                div()
                    .when(!compact, |el| el.flex_1())
                    .when(compact, |el| el.w_full())
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .id(eid("setting-label", item.key))
                            .text_size(px(13.5))
                            .line_height(gpui::relative(1.35))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.heading)
                            .child(label)
                            .when_some(note, |el, reason| {
                                el.tooltip(tooltip(locale.app_format("settings.supportScope", &[("reason", reason)])))
                            }),
                    )
                    .when(!description.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(12.0))
                                .line_height(gpui::relative(1.45))
                                .text_color(theme.muted)
                                .child(description),
                        )
                    })
                    .children(error.map(|error| {
                        div()
                            .text_size(px(12.0))
                            .line_height(gpui::relative(1.4))
                            .text_color(theme.danger)
                            .child(error)
                    })),
            )
            .child(
                div()
                    .when(compact, |el| el.w_full())
                    .flex_none()
                    .flex()
                    .justify_end()
                    .child(control),
            )
            .into_any_element()
    }

    fn render_card_rows(&mut self, items: &[&'static Item], theme: &Theme, viewport: gpui::Size<gpui::Pixels>, cx: &mut Context<Self>) -> gpui::Div {
        let mut card = settings_card(theme);
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                card = card.child(card_divider(theme));
            }
            card = card.child(self.render_item(item, theme, viewport, cx));
        }
        card
    }

    fn render_groups(&mut self, groups: &'static [crate::ui::settings_schema::Group], theme: &Theme, viewport: gpui::Size<gpui::Pixels>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let settings = cx.global::<Settings>().clone();
        let locale = ToolbarLocale::current(cx);
        groups.iter().filter_map(|group| {
            let visible: Vec<&'static Item> = group.items.iter().filter(|item| item_is_visible(item, &settings)).collect();
            if visible.is_empty() { return None; }
            let card = self.render_card_rows(&visible, theme, viewport, cx);
            Some(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(720.0))
                    .child(section_heading(locale.app_text(group.title), group.badge, theme))
                    .child(card)
                    .into_any_element(),
            )
        }).collect()
    }

    fn item_matches(item: &Item, group_title: &str, category_title: &str, query: &str, locale: ToolbarLocale) -> bool {
        if category_title.to_lowercase().contains(query)
            || group_title.to_lowercase().contains(query)
            || item.key.to_lowercase().contains(query)
            || locale.app_text(item.label).to_lowercase().contains(query)
            || (item.key == "compactMode" && locale.app_text("menu.compactMode").to_lowercase().contains(query))
            || (!item.description.is_empty() && locale.app_text(item.description).to_lowercase().contains(query))
        {
            return true;
        }
        match &item.control {
            Control::BoolSegments(options) => options.iter().any(|(_, label)| locale.app_text(label).to_lowercase().contains(query)),
            Control::Choice(options) => options.iter().any(|(val, label)| {
                val.to_lowercase().contains(query) || locale.app_text(label).to_lowercase().contains(query)
            }),
            _ => false,
        }
    }

    fn render_search_results(&mut self, query: &str, theme: &Theme, viewport: gpui::Size<gpui::Pixels>, cx: &mut Context<Self>) -> (Vec<AnyElement>, usize) {
        let settings = cx.global::<Settings>().clone();
        let locale = ToolbarLocale::current(cx);
        let mut sections = Vec::new();
        let mut matched_count = 0usize;
        let jump_button = |cat_index: usize, suffix: &str, cx: &mut Context<Self>| {
            div()
                .id(eid("search-jump", suffix))
                .px(px(8.0))
                .py(px(2.0))
                .rounded(px(5.0))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.accent)
                .cursor_pointer()
                .hover(|style| style.bg(theme.accent.opacity(0.1)))
                .child(locale.app_text("settings.searchJump"))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.select_category(cat_index, true, cx);
                }))
        };
        for (cat_index, category) in CATEGORIES.iter().enumerate() {
            let cat_title = locale.app_text(category.title);
            match &category.page {
                Page::Groups(groups) => {
                    for (group_index, group) in groups.iter().enumerate() {
                        let group_title = locale.app_text(group.title);
                        let matched: Vec<&'static Item> = group
                            .items
                            .iter()
                            .filter(|item| item_is_visible(item, &settings) && Self::item_matches(item, group_title, cat_title, query, locale))
                            .collect();
                        if matched.is_empty() { continue; }
                        matched_count += matched.len();
                        let card = self.render_card_rows(&matched, theme, viewport, cx);
                        let heading_text = if group_title == cat_title {
                            cat_title.to_string()
                        } else {
                            format!("{cat_title} · {group_title}")
                        };
                        let jump = jump_button(cat_index, &format!("{cat_index}-{group_index}"), cx);
                        sections.push(
                            div()
                                .flex_none()
                                .flex()
                                .flex_col()
                                .w_full()
                                .max_w(px(720.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(section_heading(heading_text, group.badge, theme))
                                        .child(jump),
                                )
                                .child(card)
                                .into_any_element(),
                        );
                    }
                }
                Page::About => {
                    let about_title = locale.app_text("settings.aboutTitle");
                    let matched: Vec<&'static Item> = ABOUT_ITEMS
                        .iter()
                        .filter(|item| Self::item_matches(item, about_title, cat_title, query, locale))
                        .collect();
                    if !matched.is_empty() {
                        matched_count += matched.len();
                        let card = self.render_card_rows(&matched, theme, viewport, cx);
                        let jump = jump_button(cat_index, "about", cx);
                        sections.push(
                            div()
                                .flex_none()
                                .flex()
                                .flex_col()
                                .w_full()
                                .max_w(px(720.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(section_heading(cat_title, "", theme))
                                        .child(jump),
                                )
                                .child(card)
                                .into_any_element(),
                        );
                    }
                }
                Page::Shortcuts | Page::WebDav => {
                    let extra = match category.page {
                        Page::Shortcuts => "shortcuts keyboard keybind 快捷键",
                        Page::WebDav => "webdav cloud sync dav 云端 同步 坚果云 nextcloud",
                        _ => "",
                    };
                    if cat_title.to_lowercase().contains(query) || extra.contains(query) {
                        matched_count += 1;
                        let jump = jump_button(cat_index, &format!("special-{cat_index}"), cx);
                        sections.push(
                            settings_card(theme)
                                .max_w(px(720.0))
                                .px(px(16.0))
                                .py(px(14.0))
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(10.0))
                                        .child(icon(category.icon, 16.0, theme.accent))
                                        .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(theme.heading).child(cat_title)),
                                )
                                .child(jump)
                                .into_any_element(),
                        );
                    }
                }
            }
        }
        if sections.is_empty() {
            sections.push(
                settings_card(theme)
                    .max_w(px(720.0))
                    .py(px(40.0))
                    .px(px(20.0))
                    .items_center()
                    .justify_center()
                    .gap(px(10.0))
                    .child(icon(IconName::Search, 24.0, theme.muted.opacity(0.65)))
                    .child(div().text_size(px(13.5)).text_color(theme.muted).child(locale.app_text("settings.searchEmpty")))
                    .child(
                        button("settings-search-clear", locale.app_text("settings.searchClear"), None, ButtonKind::Secondary, theme)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.search.update(cx, |field, cx| field.set_text("", cx));
                                window.focus(&this.focus, cx);
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        (sections, matched_count)
    }
}


impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = ToolbarLocale::current(cx);
        if self.title_locale != locale {
            self.title_locale = locale;
            window.set_window_title(locale.app_text("settings.windowTitle"));
        }
        self.search.update(cx, |field, cx| field.set_placeholder(locale.app_text("settings.search"), cx));
        super::updates::defer_pending(window,cx);
        let animate_theme = Theme::ui_transition_active(cx);
        let theme = Theme::ui(cx);
        let viewport = window.viewport_size();
        let compact = f32::from(viewport.width) <= COMPACT_WIDTH;
        let ui_font = cx.global::<Settings>().string("uiFontFamily");
        let ui_font = if ui_font.trim().is_empty() { crate::theme::ui_font_family().to_string() } else { ui_font };
        let search_raw = self.search.read(cx).content.clone();
        let search_query = search_raw.trim().to_lowercase();
        let searching = !search_query.is_empty();
        let category = &CATEGORIES[self.category];
        if super::popup::reduced_motion(cx) || !window.is_window_active() { self.category_transition = None; }
        let (mark, reveal) = self.category_frame(Instant::now());
        if reveal < 1.0 { window.request_animation_frame(); } else { self.category_transition = None; }
        let nav: Vec<AnyElement> = CATEGORIES
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let active = !searching && index == self.category;
                div()
                    .id(("category", index))
                    .h(px(NAV_ROW))
                    .flex_none()
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .rounded(px(7.0))
                    .text_size(px(13.0))
                    .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                    .cursor_pointer()
                    .text_color(if active { theme.accent_strong } else { theme.fg.opacity(0.82) })
                    .when(active, |el| el.bg(theme.sidebar_active))
                    .when(!active, |el| el.hover(|style| style.bg(theme.hover).text_color(theme.heading)))
                    .when(compact, |el| el.justify_center().tooltip(tooltip(locale.app_text(entry.title))))
                    .child(icon(entry.icon, 15.0, if active { theme.accent } else { theme.muted }))
                    .when(!compact, |el| el.child(div().min_w(px(0.0)).truncate().child(locale.app_text(entry.title))))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.select_category(index, true, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        let (body, header_title, header_badge): (AnyElement, SharedString, Option<&'static str>) = if searching {
            let (results, matched_count) = self.render_search_results(&search_query, &theme, viewport, cx);
            let title: SharedString = if matched_count > 0 {
                format!("{} ({matched_count})", locale.app_text("settings.search")).into()
            } else {
                locale.app_text("settings.search").into()
            };
            let list = div()
                .id("settings-content")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .p(px(if compact { 16.0 } else { 28.0 }))
                .child(div().w_full().max_w(px(720.0)).flex().flex_col().gap(px(22.0)).children(results))
                .into_any_element();
            (list, title, None)
        } else {
            let category_title: SharedString = if matches!(category.page, Page::About) {
                locale.app_text("settings.aboutTitle").into()
            } else {
                locale.app_text(category.title).into()
            };
            let badge = matches!(category.page, Page::WebDav).then_some("Beta");
            let body = if matches!(category.page, Page::Shortcuts) {
                self.render_shortcuts(&theme, viewport, cx)
            } else {
                let content: Vec<AnyElement> = match &category.page {
                    Page::Groups(groups) => self.render_groups(groups, &theme, viewport, cx),
                    Page::About => self.render_about(&theme, viewport, cx),
                    Page::Shortcuts => Vec::new(),
                    Page::WebDav => self.render_webdav(&theme, window, cx),
                };
                div()
                    .id("settings-content")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p(px(if compact { 16.0 } else { 28.0 }))
                    .child(div().w_full().max_w(px(720.0)).flex().flex_col().gap(px(22.0)).children(content))
                    .into_any_element()
            };
            (body, category_title, badge)
        };
        // 原生按钮位于透明标题栏内。窄侧栏同样将图标放到按钮下方。
        let has_traffic_lights = cfg!(target_os = "macos") && !window.is_fullscreen();
        let mut nav_drag = div().id("settings-nav-drag-area").relative().h(px(44.0)).flex_none()
            .flex().items_center().gap(px(10.0)).px(px(if compact { 0.0 } else { 14.0 }))
            .when(has_traffic_lights, |el| el.h(px(76.0)).pt(px(34.0)))
            .when(compact, |el| el.justify_center())
            .child(gpui::img("app/128x128.png").size(px(20.0)).flex_none())
            .when(!compact, |el| el.child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme.heading).child(locale.app_text("settings.title"))));
        #[cfg(target_os = "windows")]
        { nav_drag = nav_drag.child(window_chrome::drag_surface("settings-nav-drag")); }
        #[cfg(target_os = "linux")]
        { nav_drag = window_chrome::titlebar_drag(nav_drag, &self.caption_focus, false); }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        { nav_drag = nav_drag.on_mouse_down(gpui::MouseButton::Left, |_, window, _| window.start_window_move()); }

        let search_focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let search_box = (!compact).then(|| {
            let box_bg = if search_focused {
                theme.surface
            } else {
                crate::ui::motion::color(theme.app_bg, theme.surface, 0.72)
            };
            div()
                .px(px(10.0))
                .pt(px(2.0))
                .pb(px(8.0))
                .flex_none()
                .child(
                    div()
                        .h(px(30.0))
                        .px(px(8.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .rounded(px(7.0))
                        .bg(box_bg)
                        .border_1()
                        .border_color(if search_focused { theme.accent } else { theme.border.opacity(0.85) })
                        .when(search_focused, |el| {
                            el.shadow(vec![gpui::BoxShadow {
                                inset: false,
                                color: theme.accent.opacity(0.18),
                                offset: point(px(0.0), px(0.0)),
                                blur_radius: px(0.0),
                                spread_radius: px(2.0),
                            }])
                        })
                        .child(icon(IconName::Search, 13.5, if search_focused { theme.accent } else { theme.muted }))
                        .child(self.search.clone())
                        .when(!search_raw.is_empty(), |el| {
                            el.child(
                                small_icon_button("settings-search-x", IconName::Close, false, &theme)
                                    .size(px(18.0))
                                    .tooltip(tooltip(locale.app_text("settings.searchClear")))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.search.update(cx, |field, cx| field.set_text("", cx));
                                        window.focus(&this.focus, cx);
                                        cx.notify();
                                    })),
                            )
                        }),
                )
        });

        let heading = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(header_title)
            .when_some(header_badge, |el, badge| el.child(pages::settings_badge(badge, &theme)));
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let header = div().id("settings-header").relative().h(px(44.0)).flex_none().flex().items_center()
            .pl(px(if compact { 16.0 } else { 28.0 })).border_b_1().border_color(theme.border.opacity(0.8)).bg(theme.app_bg);
        #[cfg(target_os = "windows")]
        let header = header.child(window_chrome::drag_surface("settings-header-drag"));
        #[cfg(target_os = "linux")]
        let header = window_chrome::titlebar_drag(header, &self.caption_focus, false);
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let header = header.child(div().flex_1().min_w(px(0.0)).text_size(px(15.0)).font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.heading).child(heading))
            .when(window_chrome::uses_caption_controls(window), |bar| bar.child(window_chrome::caption_controls(&theme, window, &self.caption_focus, 46.0, |action, window, _| match action {
                CaptionAction::Minimize => window.minimize_window(),
                CaptionAction::Maximize => {}
                CaptionAction::Close => window.remove_window(),
            })));
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        let header = div().h(px(if has_traffic_lights { 76.0 } else { 54.0 }))
            .flex_none().flex().items_end().px(px(28.0)).pb(px(10.0))
            .border_b_1().border_color(theme.border.opacity(0.8))
            .text_size(px(16.0)).font_weight(FontWeight::SEMIBOLD).text_color(theme.heading)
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
                let modifiers = event.keystroke.modifiers;
                let accel = if cfg!(target_os = "macos") { modifiers.platform } else { modifiers.control };
                if accel && !modifiers.alt && !modifiers.shift && event.keystroke.key == "f" {
                    this.search.update(cx, |field, cx| field.select_all_text(cx));
                    window.focus(&this.search.focus_handle(cx), cx);
                    window.prevent_default();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if event.keystroke.key == "escape" { this.escape(window, cx); }
            }))
            .size_full()
            .flex()
            .bg(theme.app_bg)
            .text_color(theme.fg)
            .font_family(ui_font)
            .child(
                div()
                    .w(px(if compact { 64.0 } else { 228.0 }))
                    .h_full()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .bg(crate::ui::motion::color(theme.app_bg, theme.rail_bg, 0.85))
                    .border_r_1()
                    .border_color(theme.border.opacity(0.85))
                    .child(nav_drag)
                    .children(search_box)
                    .child(div().id("settings-nav-list").flex_1().min_h(px(0.0)).overflow_y_scroll()
                        .py(px(6.0)).px(px(10.0))
                        .child(div().relative().flex().flex_col().gap(px(NAV_GAP)).children(nav)
                            .when(!searching, |el| {
                                el.child(div().absolute().left_0().top(px((NAV_ROW - NAV_MARK) * 0.5 + mark * (NAV_ROW + NAV_GAP)))
                                    .w(px(3.0)).h(px(NAV_MARK)).rounded_full().bg(theme.accent))
                            }))),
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
                        .when(reveal < 1.0 && !searching, |el| el.opacity(0.84 + 0.16 * reveal)).child(body)),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_layout_search_finds_both_choices_and_the_menu_name() {
        let locale = ToolbarLocale::fallback();
        let Page::Groups(general) = CATEGORIES[0].page else { panic!("expected general settings") };
        assert_eq!(general[0].title, "settings.interfaceLayout.label");
        assert_eq!(general[0].items.len(), 1);
        assert_eq!(general[1].title, "settings.group.basics");
        assert_eq!(general[1].items[0].key, "restoreSessionOnStartup");
        let layout = &general[0].items[0];
        assert_eq!(layout.key, "compactMode");
        for query in ["界面布局", "经典界面", "精简界面", "精简模式"] {
            assert!(SettingsWindow::item_matches(layout, locale.app_text(general[0].title), "", query, locale), "{query}");
        }

        let Page::Groups(editor) = CATEGORIES[1].page else { panic!("expected editor settings") };
        let writing = editor.iter().find(|group| group.title == "settings.group.writingModes").unwrap();
        assert!(writing.items.iter().any(|item| item.key == "focusMode"));
        assert!(!editor.iter().flat_map(|group| group.items).any(|item| item.key == "compactMode"));
    }
}
