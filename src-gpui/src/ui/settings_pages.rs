//! 设置分区的专属呈现。预览只使用静态色块，不创建编辑器或后台任务。
use super::*;
use crate::ui::settings_schema::{ABOUT_ITEMS};
use gpui::{Div, SharedString};

/// 图片设置缺少单个字段时，显示默认值，不改写配置。
pub(super) fn display_value(settings: &Settings, key: &str) -> Value {
    let value = if let Some((root, field)) = key.split_once('.') {
        settings.value(root).get(field).cloned().unwrap_or(Value::Null)
    } else { settings.value(key) };
    if !value.is_null() { return value; }
    match key {
        "imageHandlingSettings.imageInsertStrategy" => json!("copy-assets"),
        "imageHandlingSettings.customImagePath" => json!(crate::image_import::DEFAULT_CUSTOM_PATH),
        "imageHandlingSettings.uploadProvider" => json!("picgo"),
        "imageHandlingSettings.picgoServerUrl" => json!("http://127.0.0.1:36677/upload"),
        "imageHandlingSettings.picgoCoreCommand" => json!("picgo"),
        "imageHandlingSettings.picgoCoreConfigPath" | "imageHandlingSettings.defaultImageWidth" => json!(""),
        "imageHandlingSettings.defaultImageAlign" => json!("none"),
        _ => Value::Null,
    }
}

pub(super) fn item_is_visible(item: &Item, settings: &Settings) -> bool {
    let upload = display_value(settings, "imageHandlingSettings.imageInsertStrategy") == json!("upload");
    let core = display_value(settings, "imageHandlingSettings.uploadProvider") == json!("picgo-core");
    match item.key {
        "imageHandlingSettings.customImagePath" => display_value(settings, "imageHandlingSettings.imageInsertStrategy") == json!(crate::image_import::CUSTOM_STRATEGY),
        "imageHandlingSettings.uploadProvider" | "imageConnectionTest" => upload,
        "imageHandlingSettings.picgoServerUrl" => upload && !core,
        "imageHandlingSettings.picgoCoreCommand" | "imageHandlingSettings.picgoCoreConfigPath" => upload && core,
        "markdownLintDisabledRules" => !settings.disabled_lint_rules().is_empty(),
        "spellCheckUserDictionary" => !crate::spell_check::user_words().is_empty(),
        _ => true,
    }
}

pub(super) fn settings_card(theme: &Theme) -> Div {
    div()
        .w_full()
        .flex_none()
        .flex()
        .flex_col()
        .rounded(px(10.0))
        .border_1()
        .border_color(theme.border.opacity(0.85))
        .bg(theme.surface)
        .shadow(vec![gpui::BoxShadow {
            inset: false,
            color: theme.workspace_shadow_near,
            offset: gpui::point(px(0.0), px(1.0)),
            blur_radius: px(2.0),
            spread_radius: px(0.0),
        }])
}

pub(super) fn card_divider(theme: &Theme) -> Div {
    div().mx(px(16.0)).h(px(1.0)).flex_none().bg(theme.border.opacity(0.55))
}

pub(super) fn section_heading(title: impl Into<SharedString>, badge: &'static str, theme: &Theme) -> Div {
    div()
        .px(px(4.0))
        .pb(px(8.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.muted)
        .child(title.into())
        .when(!badge.is_empty(), |el| el.child(settings_badge(badge, theme)))
}

pub(super) fn settings_badge(label: &'static str, theme: &Theme) -> Div {
    div()
        .flex_none()
        .px(px(6.0))
        .py(px(1.0))
        .rounded_full()
        .border_1()
        .border_color(theme.accent.opacity(0.35))
        .bg(theme.accent.opacity(0.08))
        .text_color(theme.accent)
        .text_size(px(10.0))
        .font_weight(FontWeight::SEMIBOLD)
        .child(label)
}

pub(super) fn readonly_input(value: impl Into<SharedString>, width: f32, theme: &Theme) -> Div {
    div()
        .w(px(width))
        .h(px(32.0))
        .px(px(10.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(theme.border.opacity(0.8))
        .bg(crate::ui::motion::color(theme.app_bg, theme.surface, 0.5))
        .text_size(px(13.0))
        .text_color(theme.muted)
        .opacity(0.75)
        .cursor(gpui::CursorStyle::OperationNotAllowed)
        .child(div().min_w(px(0.0)).flex_1().truncate().child(value.into()))
}

pub(super) fn unavailable_action(key: &str, label: &'static str, theme: &Theme, locale: ToolbarLocale) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .when(key != "imageConnectionTest", |el| {
            el.child(
                div()
                    .px(px(8.0))
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.app_bg)
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted)
                    .child(locale.app_text("settings.unsupported")),
            )
        })
        .child(button(eid("unavailable", key), label, None, ButtonKind::Disabled, theme))
}

fn preview_variant(variant: &crate::theme::catalog::Variant) -> Div {
    let [background, surface, accent, foreground] = ["background", "surface", "accent", "foreground"].map(|key| variant.color(key));
    let radius = variant.length("radiusMd").min(20.0);
    let spacing = variant.length("spaceMd").clamp(4.0, 22.0);
    div().relative().flex_1().h_full().bg(background)
        .child(div().absolute().top(px(spacing)).bottom(px(spacing)).left(px(spacing)).right(px(spacing))
            .border_1().border_color(foreground.opacity(0.15)).rounded(px(radius)).bg(surface)
            .shadow(vec![variant.shadow("shadowRaised")]))
        .child(div().absolute().left(px(spacing + 6.0)).right(px(spacing + 6.0)).bottom(px(33.0))
            .h(px(3.0)).rounded_full().bg(foreground))
        .child(div().absolute().left(px(spacing + 6.0)).right(px(spacing + 6.0)).bottom(px(20.0))
            .h(px(5.0)).rounded_full().bg(accent))
}

impl SettingsWindow {
    pub(super) fn render_navigation_layout(&self, options: &[(&'static str, &'static str)], current: &str, width: f32, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let locale = ToolbarLocale::current(cx);
        let options = options.iter().map(|&(value, label)| {
            let selected = value == current;
            let ink = if selected { theme.accent } else { theme.muted };
            let lines = || div().size_full().flex().flex_col().justify_center().gap(px(4.0)).px(px(5.0))
                .children([1.0, 0.7, 0.85].into_iter().map(|width| div().w(gpui::relative(width)).h(px(2.0)).rounded_full().bg(ink.opacity(0.5))));
            let rail = div().w(px(34.0)).h_full().flex_none().flex().flex_col().bg(ink.opacity(0.07)).border_r_1().border_color(theme.border)
                .when(value == "left-tabs", |el| el.child(div().h(px(10.0)).flex_none().flex().gap(px(2.0)).p(px(2.0))
                    .child(div().flex_1().h_full().rounded(px(1.0)).bg(ink.opacity(0.6)))
                    .child(div().flex_1().h_full().rounded(px(1.0)).bg(ink.opacity(0.15)))))
                .child(div().flex_1().min_h_0().child(lines()))
                .when(value == "left-split", |el| el.child(div().flex_1().min_h_0().border_t_1().border_color(theme.border).child(lines())));
            let preview = div().relative().w_full().h(px(62.0)).flex_none().flex().overflow_hidden().rounded(px(6.0)).border_1().border_color(theme.border.opacity(0.85)).bg(theme.app_bg)
                .child(rail)
                .child(div().flex_1().min_w_0().h_full().px(px(8.0)).py(px(14.0)).flex().flex_col().gap(px(5.0))
                    .children([0.65, 1.0, 0.85, 0.95].into_iter().map(|width| div().w(gpui::relative(width)).h(px(2.0)).rounded_full().bg(theme.muted.opacity(0.28)))))
                .when(value == "right-outline", |el| el.child(
                    div().absolute().right(px(7.0)).top(px(12.0)).w(px(32.0)).h(px(34.0))
                        .rounded(px(4.0)).border_1().border_color(theme.border).bg(theme.surface)
                        .shadow(vec![gpui::BoxShadow { inset: false, color: theme.workspace_shadow_near,
                            offset: gpui::point(px(0.0), px(2.0)), blur_radius: px(4.0), spread_radius: px(0.0),
                        }]).child(lines())));
            div().id(eid("documentNavigationLayout", value)).flex_1().min_w_0().p(px(9.0)).flex().flex_col().gap(px(8.0))
                .rounded(px(8.0)).border_1().border_color(if selected { theme.accent } else { theme.border.opacity(0.85) })
                .bg(if selected { theme.accent.opacity(0.06) } else { theme.app_bg.opacity(0.45) }).cursor_pointer()
                .when(selected, |el| el.shadow(vec![gpui::BoxShadow {
                    inset: false, color: theme.accent.opacity(0.14),
                    offset: gpui::point(px(0.0), px(0.0)), blur_radius: px(0.0), spread_radius: px(1.5),
                }]))
                .hover(|style| style.border_color(theme.accent.opacity(0.7)))
                .tooltip(tooltip(locale.app_text(label)))
                .child(preview)
                .child(div().w_full().flex().items_center().justify_center().gap(px(5.0)).text_size(px(12.0))
                    .text_color(if selected { theme.accent_strong } else { theme.fg }).font_weight(FontWeight::MEDIUM)
                    .when(selected, |el| el.child(div().flex_none().child(icon(IconName::Check, 12.0, theme.accent))))
                    .child(div().min_w_0().truncate().child(locale.app_text(label))))
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| Settings::set(cx, "documentNavigationLayout", json!(value))))
                .into_any_element()
        }).collect::<Vec<_>>();
        div().w(px(width)).flex().gap(px(10.0)).children(options).into_any_element()
    }

    #[cfg(windows)]
    pub(super) fn render_shell_action(&self, key: &'static str, label: &'static str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        use crate::windows_integration::{self, ShellAction};
        let locale = ToolbarLocale::current(cx);
        let busy = self.shell.running.is_some();
        let action_button = |action: ShellAction, label| {
            button(eid(key, label), label, None, if busy { ButtonKind::Disabled } else { ButtonKind::Secondary }, theme)
                .when(!busy, |el| el.on_click(cx.listener(move |view, _, window, cx| {
                    if view.shell.running.is_some() { return; }
                    view.shell.message = None;
                    let work = cx.background_executor().spawn(async move { action.apply() });
                    view.shell.running = Some((key, cx.spawn_in(window, async move |this, cx| {
                        let result = work.await;
                        let _ = this.update_in(cx, |view, _, cx| {
                            let result = result.and_then(|message| {
                                if action == ShellAction::BindMarkdown { windows_integration::open_default_apps()?; }
                                Ok(message)
                            });
                            view.shell.message = Some((key, result));
                            view.shell.running = None;
                            cx.notify();
                        });
                    })));
                    cx.notify();
                })))
        };
        let buttons = div().flex().gap(px(6.0));
        let buttons = if key == "markdownAssociation" {
            buttons.child(action_button(ShellAction::BindMarkdown, label))
        } else {
            buttons.child(action_button(ShellAction::RegisterMenu, label)).child(action_button(ShellAction::RemoveMenu, locale.app_text("settings.remove")))
        };
        let mut row = div().min_w(px(0.0)).flex().flex_col().items_end().gap(px(5.0)).child(buttons);
        if self.shell.running.as_ref().is_some_and(|(owner, _)| *owner == key) {
            row = row.child(div().text_size(px(12.0)).text_color(theme.muted).child(locale.app_text("settings.working")));
        } else if let Some((_, result)) = self.shell.message.as_ref().filter(|(owner, _)| *owner == key) {
            let (message, color) = match result {
                Ok(key) => (locale.app_text(key).to_owned(), theme.muted),
                Err(error) => (locale.app_format("shell.failed", &[("error", error)]), theme.danger),
            };
            row = row.child(div().text_size(px(12.0)).text_color(color).child(message));
        }
        row.into_any_element()
    }

    pub(super) fn render_theme_picker(&self, theme: &Theme, viewport: gpui::Size<gpui::Pixels>, cx: &Context<Self>) -> AnyElement {
        use crate::theme::catalog::{self, ThemeCatalog};
        let catalog = cx.global::<ThemeCatalog>();
        let settings = cx.global::<Settings>();
        let selected = catalog.selected(settings).id.clone();
        let locale = ToolbarLocale::current(cx);
        let language = locale.code();
        let columns = if content_width(viewport) <= 420.0 { 1 } else { 2 };
        let kind = if catalog.busy { ButtonKind::Disabled } else { ButtonKind::Secondary };
        div()
            .flex_none()
            .px(px(16.0))
            .py(px(14.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.heading)
                            .child(locale.app_text("settings.colorThemeId.label")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(
                                button("import-theme", locale.app_text("settings.themeImport"), None, kind, theme)
                                    .when(!catalog.busy, |el| el.on_click(cx.listener(|_, _, _, cx| catalog::import(cx)))),
                            )
                            .child(
                                button("export-theme", locale.app_text("settings.themeExport"), None, kind, theme)
                                    .when(!catalog.busy, |el| el.on_click(cx.listener(|_, _, _, cx| catalog::export(cx)))),
                            ),
                    ),
            )
            .child(div().flex().flex_col().gap(px(10.0)).children(catalog.themes.chunks(columns).map(|row| {
                div().flex().gap(px(10.0)).children(row.iter().map(|preview| {
                    let active = preview.id == selected;
                    let id = preview.id.clone();
                    div()
                        .id(eid("theme-card", &id))
                        .min_w(px(0.0))
                        .flex_1()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(if active { theme.accent } else { theme.border.opacity(0.85) })
                        .bg(theme.app_bg.opacity(0.4))
                        .text_color(theme.fg)
                        .when(active, |el| {
                            el.shadow(vec![gpui::BoxShadow {
                                inset: false,
                                color: theme.accent.opacity(0.15),
                                offset: gpui::point(px(0.0), px(0.0)),
                                blur_radius: px(0.0),
                                spread_radius: px(1.5),
                            }])
                        })
                        .cursor_pointer()
                        .hover(|style| style.border_color(theme.accent))
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| Settings::set(cx, "colorThemeId", json!(id))))
                        .child(
                            div()
                                .h(px(68.0))
                                .flex()
                                .border_b_1()
                                .border_color(theme.border.opacity(0.8))
                                .child(preview_variant(preview.variant(false)))
                                .child(preview_variant(preview.variant(true))),
                        )
                        .child(
                            div()
                                .min_h(px(36.0))
                                .px(px(11.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .bg(theme.surface)
                                .text_size(px(12.5))
                                .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                                .text_color(if active { theme.heading } else { theme.fg })
                                .child(div().min_w(px(0.0)).truncate().child(preview.name(language).to_string()))
                                .when(active, |el| {
                                    el.child(
                                        div()
                                            .size(px(17.0))
                                            .flex_none()
                                            .rounded_full()
                                            .bg(theme.accent_fill)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(icon(IconName::Check, 10.5, theme.on_accent)),
                                    )
                                }),
                        )
                }))
            })))
            .children(catalog.busy.then(|| div().text_size(px(12.0)).text_color(theme.muted).child(locale.app_text("settings.themeWorking"))))
            .children((!catalog.message.is_empty()).then(|| {
                div()
                    .text_size(px(12.0))
                    .text_color(theme.muted)
                    .child(catalog.message.iter().map(|message| message.render(locale)).collect::<Vec<_>>().join("\n"))
            }))
            .into_any_element()
    }

    pub(super) fn render_about(&mut self, theme: &Theme, viewport: gpui::Size<gpui::Pixels>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let locale = ToolbarLocale::current(cx);
        let hero = settings_card(theme)
            .child(
                div()
                    .p(px(18.0))
                    .flex()
                    .items_center()
                    .gap(px(14.0))
                    .child(gpui::img("app/128x128.png").size(px(52.0)).flex_none())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(div().text_size(px(18.0)).font_weight(FontWeight::BOLD).text_color(theme.heading).child("Nomo"))
                                    .child(
                                        div()
                                            .min_h(px(20.0))
                                            .px(px(8.0))
                                            .py(px(1.0))
                                            .flex()
                                            .items_center()
                                            .rounded_full()
                                            .border_1()
                                            .border_color(theme.accent.opacity(0.32))
                                            .bg(theme.accent.opacity(0.08))
                                            .text_color(theme.accent)
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .line_height(gpui::relative(1.45))
                                    .text_color(theme.muted)
                                    .child(locale.app_text("settings.aboutPurposeDescription")),
                            ),
                    ),
            )
            .child(card_divider(theme))
            .child(about_detail(locale.app_text("settings.aboutPlatforms"), locale.app_text("settings.aboutPlatformsDescription"), theme));
        let links = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .gap(px(10.0))
                    .when(f32::from(viewport.width) <= 520.0, |el| el.flex_col())
                    .child(project_link("repository", locale.app_text("settings.repository"), locale.app_text("settings.repositoryDescription"), IconName::Github, "https://github.com/nomo-md/nomo", theme))
                    .child(project_link("issue", locale.app_text("settings.issue"), locale.app_text("settings.issueDescription"), IconName::CircleDot, crate::ui::ISSUE_URL, theme)),
            )
            .child(project_link(
                "community",
                locale.app_text("settings.community"),
                locale.app_text("settings.communityDescription"),
                IconName::MessageSquare,
                crate::ui::community_url(locale),
                theme,
            ));
        let mut updates_card = settings_card(theme);
        for (index, item) in ABOUT_ITEMS.iter().enumerate() {
            if index > 0 {
                updates_card = updates_card.child(card_divider(theme));
            }
            updates_card = updates_card.child(self.render_item(item, theme, viewport, cx));
        }
        vec![
            div()
                .w_full()
                .max_w(px(700.0))
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(hero)
                .child(links)
                .child(updates_card)
                .into_any_element(),
        ]
    }
}

fn about_detail(label: &'static str, description: &'static str, theme: &Theme) -> Div {
    div()
        .px(px(16.0))
        .py(px(12.0))
        .flex()
        .items_baseline()
        .gap(px(14.0))
        .child(div().w(px(84.0)).flex_none().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(theme.muted).child(label))
        .child(div().min_w(px(0.0)).flex_1().text_size(px(13.0)).line_height(gpui::relative(1.5)).text_color(theme.fg).child(description))
}

fn project_link(id: &'static str, title: &'static str, description: &'static str, glyph: IconName, url: &'static str, theme: &Theme) -> gpui::Stateful<Div> {
    div()
        .id(eid("project", id))
        .min_w(px(0.0))
        .flex_1()
        .min_h(px(72.0))
        .px(px(14.0))
        .py(px(12.0))
        .flex()
        .items_center()
        .gap(px(12.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(theme.border.opacity(0.85))
        .bg(theme.surface)
        .shadow(vec![gpui::BoxShadow {
            inset: false,
            color: theme.workspace_shadow_near,
            offset: gpui::point(px(0.0), px(1.0)),
            blur_radius: px(2.0),
            spread_radius: px(0.0),
        }])
        .cursor_pointer()
        .hover(|style| style.border_color(theme.accent.opacity(0.75)).bg(crate::ui::motion::color(theme.surface, theme.hover, 0.45)))
        .child(
            div()
                .size(px(34.0))
                .flex_none()
                .rounded(px(8.0))
                .border_1()
                .border_color(theme.border.opacity(0.75))
                .bg(theme.app_bg)
                .flex()
                .items_center()
                .justify_center()
                .child(icon(glyph, 18.0, if id == "issue" { theme.accent } else { theme.fg })),
        )
        .child(
            div()
                .min_w(px(0.0))
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme.heading).child(title))
                .child(div().text_size(px(12.0)).line_height(gpui::relative(1.4)).text_color(theme.muted).child(description)),
        )
        .child(div().flex_none().child(icon(IconName::ExternalLink, 14.0, theme.muted)))
        .on_click(move |_: &ClickEvent, _, cx| cx.open_url(url))
}
