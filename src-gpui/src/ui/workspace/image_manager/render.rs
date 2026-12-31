//! 图片资源管理器极简原生渲染：单行顶栏、全宽纯净画廊、底栏轻操作条、右键菜单与空格大图预览。
use super::*;
use crate::images::ImageStore;
use crate::ui::components::{ButtonKind, IconName, button, icon, small_icon_button, tooltip};
#[cfg(any(target_os = "windows", target_os = "linux"))]
use crate::ui::window_chrome::{self, CaptionAction};
use gpui::{ClickEvent, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, point, px};

/// 等比适配缩略图尺寸；极小像素图（如 1×1 Base64）居中呈现清晰小色块而非拉伸糊图。
fn fit_dimensions(dims: Option<(u32, u32)>, max_w: f32, max_h: f32, allow_upscale: bool) -> (f32, f32, bool) {
    let Some((w, h)) = dims.filter(|&(w, h)| w > 0 && h > 0) else {
        let side = max_w.min(max_h);
        return (side, side, false);
    };
    let (iw, ih) = (w as f32, h as f32);
    if iw <= 16.0 && ih <= 16.0 {
        let target = (if allow_upscale { 36.0_f32 } else { 22.0_f32 }).min(max_w).min(max_h);
        let scale = target / iw.max(ih);
        return ((iw * scale).max(6.0), (ih * scale).max(6.0), true);
    }
    let scale = if allow_upscale {
        (max_w / iw).min(max_h / ih).min(2.0)
    } else {
        (max_w / iw).min(max_h / ih).min(1.0)
    };
    ((iw * scale).max(1.0), (ih * scale).max(1.0), false)
}

fn thumbnail_element(
    asset: &ImageAsset,
    bitmap: Option<Arc<gpui::RenderImage>>,
    dims: Option<(u32, u32)>,
    max_w: f32,
    max_h: f32,
    allow_upscale: bool,
    theme: &Theme,
) -> AnyElement {
    let icon_size = (max_h * 0.28).clamp(14.0, 26.0);
    if asset.is_missing() {
        return div()
            .size_full()
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .child(icon(IconName::AlertTriangle, icon_size, theme.danger.opacity(0.75)))
            .into_any_element();
    }
    if let Some(bitmap) = bitmap {
        let (fit_w, fit_h, tiny_swatch) = fit_dimensions(dims, max_w, max_h, allow_upscale);
        let image = gpui::img(bitmap).w(px(fit_w)).h(px(fit_h)).rounded(px(4.0));
        return div()
            .size_full()
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .child(if tiny_swatch {
                div()
                    .p(px(2.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(theme.border.opacity(0.65))
                    .child(image)
                    .into_any_element()
            } else {
                image.into_any_element()
            })
            .into_any_element();
    }
    div()
        .size_full()
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .child(icon(
            if asset.kind == ImageKind::Remote {
                IconName::Cloud
            } else {
                IconName::FileImage
            },
            icon_size,
            theme.muted.opacity(0.5),
        ))
        .into_any_element()
}

fn popup_shadow(theme: &Theme) -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow {
        inset: false,
        color: gpui::rgba(if theme.dark { 0x0000005c } else { 0x16202c1c }).into(),
        offset: point(px(0.0), px(10.0)),
        blur_radius: px(28.0),
        spread_radius: px(0.0),
    }]
}

impl ImageManagerWindow {
    fn titlebar(
        &self,
        theme: &Theme,
        window: &Window,
        locale: ToolbarLocale,
        summary: String,
        mono_font: SharedString,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let pin_btn = supports_pin().then(|| {
            let pinned = self.pinned;
            div()
                .id("im-pin")
                .h(px(26.0))
                .w(px(26.0))
                .mr(px(4.0))
                .rounded(px(5.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(pinned, |el| el.bg(theme.sidebar_active))
                .when(!pinned, |el| el.hover(|s| s.bg(theme.hover)))
                .tooltip(tooltip(locale.app_text(if pinned {
                    "imageManager.unpin"
                } else {
                    "imageManager.pin"
                })))
                .child(icon(
                    if pinned { IconName::Pin } else { IconName::PinOff },
                    14.0,
                    if pinned { theme.accent_strong } else { theme.muted },
                ))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_pin(window, cx)))
        });

        let bar = div()
            .relative()
            .h(px(42.0))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.0))
            .pl(px(14.0))
            .bg(theme.titlebar_bg)
            .text_color(theme.titlebar_fg)
            .border_b_1()
            .border_color(theme.titlebar_border)
            .when(cfg!(target_os = "macos") && !window.is_fullscreen(), |el| {
                el.pl(px(88.0))
            })
            .child(gpui::img("app/128x128.png").size(px(20.0)).flex_none())
            .child(
                div()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(locale.app_text("imageManager.title")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono_font)
                    .text_size(px(11.5))
                    .text_color(theme.muted)
                    .child(summary),
            )
            .children(pin_btn);
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            #[cfg(target_os = "windows")]
            let bar = bar.child(window_chrome::drag_surface("image-manager-drag"));
            #[cfg(target_os = "linux")]
            let bar = window_chrome::titlebar_drag(bar, &self.caption_focus, true);
            let bar = bar.child(window_chrome::caption_controls(
                theme,
                window,
                &self.caption_focus,
                42.0,
                |action, window, _| match action {
                    CaptionAction::Minimize => window.minimize_window(),
                    CaptionAction::Maximize => window_chrome::toggle_maximize(window),
                    CaptionAction::Close => window.remove_window(),
                },
            ));
            #[cfg(target_os = "windows")]
            let bar = bar.when(!window.is_maximized() && !window.is_fullscreen(), |bar| {
                bar.child(window_chrome::top_resize_guard(window))
            });
            bar
        }
        #[cfg(target_os = "macos")]
        {
            bar.pr(px(10.0)).on_mouse_down(MouseButton::Left, |event, window, _| {
                if event.click_count == 2 {
                    window.titlebar_double_click();
                } else {
                    window.start_window_move();
                }
            })
        }
    }

    /// 构建动作菜单（供底栏 `···` 与卡片右键菜单共用）。
    fn render_action_menu(
        &self,
        asset: &ImageAsset,
        theme: &Theme,
        locale: ToolbarLocale,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let copy_path = asset.display_path.clone();
        let copy_md = format!("![{}]({})", asset.name, asset.display_path.replace(' ', "%20"));
        let reveal_path = asset.local_path.clone().filter(|_| asset.exists);
        let first_occ = asset.occurrences.first().cloned();
        let can_rename = asset.kind == ImageKind::Local && asset.exists && !self.busy_action;
        let can_trash = asset.is_unused() && !self.busy_action;
        let can_insert = asset.kind != ImageKind::Base64 && !asset.is_missing() && !self.busy_action;

        let item = |id: &'static str, ic: IconName, label: &'static str, hint: Option<&'static str>, danger: bool| {
            let fg = if danger { theme.danger } else { theme.fg };
            let ic_color = if danger { theme.danger } else { theme.muted };
            div()
                .id(id)
                .h(px(28.0))
                .px(px(8.0))
                .rounded(px(5.0))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(fg)
                .hover(move |s| {
                    s.bg(if danger {
                        theme.danger.opacity(0.08)
                    } else {
                        theme.hover
                    })
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(icon(ic, 13.5, ic_color))
                        .child(label),
                )
                .when_some(hint, |el, h| {
                    el.child(div().text_size(px(11.0)).text_color(theme.muted).child(h))
                })
        };

        let sep = || {
            div()
                .my(px(3.0))
                .h(px(1.0))
                .w_full()
                .bg(theme.workspace_edge)
        };

        let mut menu = div()
            .w(px(208.0))
            .p(px(5.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .shadow(popup_shadow(theme))
            .flex()
            .flex_col()
            .gap(px(1.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        menu = menu.child(
            item("im-m-preview", IconName::ZoomIn, locale.app_text("imageManager.action.preview"), Some("Space"), false)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.active_menu = None;
                    this.lightbox_open = true;
                    cx.notify();
                })),
        );
        if let Some(occ) = first_occ {
            menu = menu.child(
                item("im-m-locate", IconName::ArrowDownLeft, locale.app_text("imageManager.action.locate"), None, false)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.jump_to_occurrence(occ.clone(), cx))),
            );
        }
        if can_insert {
            menu = menu.child(
                item("im-m-insert", IconName::Plus, locale.app_text("imageManager.action.insert"), None, false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.insert_selected(cx))),
            );
        }
        menu = menu
            .child(sep())
            .child(
                item("im-m-copy-md", IconName::CodeXml, locale.app_text("imageManager.action.copyMarkdown"), None, false)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.copy_text(&copy_md, cx))),
            )
            .child(
                item("im-m-copy-path", IconName::Copy, locale.app_text("imageManager.action.copyPath"), None, false)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.copy_text(&copy_path, cx))),
            );
        if can_rename || reveal_path.is_some() || can_trash {
            menu = menu.child(sep());
        }
        if can_rename {
            menu = menu.child(
                item("im-m-rename", IconName::SquarePen, locale.app_text("imageManager.action.rename"), None, false)
                    .on_click(cx.listener(|this, _: &ClickEvent, win, cx| this.begin_rename(win, cx))),
            );
        }
        if let Some(path) = reveal_path {
            menu = menu.child(
                item("im-m-reveal", IconName::FolderOpen, locale.app_text("imageManager.action.reveal"), None, false)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.active_menu = None;
                        crate::ui::file_manager::reveal(path.clone(), cx, |view, msg, cx| {
                            view.show_toast(msg, Duration::from_millis(3200), cx);
                        });
                    })),
            );
        }
        if can_trash {
            menu = menu.child(
                item("im-m-trash", IconName::Trash2, locale.app_text("imageManager.moveToTrash"), None, true)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.active_menu = None;
                        this.confirm_trash_single = true;
                        cx.notify();
                    })),
            );
        }
        menu
    }
}

fn asset_viewport(mode: ViewMode, scroll: &ScrollHandle, rows: impl IntoIterator<Item = impl IntoElement>) -> AnyElement {
    let (id, padding, gap) = match mode {
        ViewMode::Grid => ("im-grid", 16.0, 8.0),
        ViewMode::List => ("im-list", 10.0, 2.0),
    };
    div()
        .id(id)
        .flex_1()
        // 只纵向滚动。允许画廊收窄到窗口宽度，避免长文件名或路径撑开整个滚动区域。
        .min_w_0()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .p(px(padding))
        .child(div().w_full().flex().flex_col().gap(px(gap)).children(rows))
        .into_any_element()
}

#[test]
fn image_manager_long_names_fit_the_viewport() {
    struct Gallery { mode: ViewMode, scroll: ScrollHandle }
    impl Render for Gallery {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let width = f32::from(window.viewport_size().width);
            let (columns, name) = match self.mode {
                ViewMode::Grid => (grid_columns(width), "01234567-89ab-cdef-0123-456789abcdef.png"),
                ViewMode::List => (1, "https://example.org/very/long/path/to/an/image/01234567-89ab-cdef-0123-456789abcdef.png"),
            };
            let rows = (0..4).map(|_| {
                let cells = (0..columns).map(|_| div().flex_1().min_w_0().p(px(6.)).flex().flex_col()
                    .child(div().truncate().text_size(px(12.5)).child(name)));
                div().w_full().flex().gap(px(10.)).h(px(118.)).children(cells)
            });
            div().size_full().flex().child(asset_viewport(self.mode, &self.scroll, rows))
        }
    }
    for mode in [ViewMode::Grid, ViewMode::List] {
        let mut app = gpui::TestAppContext::single();
        let scroll = ScrollHandle::new();
        let (_view, cx) = app.add_window_view(|_, _| Gallery { mode, scroll: scroll.clone() });
        for width in [560., 946., 750., 1202.] {
            cx.simulate_resize(size(px(width), px(240.)));
            cx.run_until_parked();
            assert_eq!(scroll.bounds().size.width, px(width));
            assert_eq!(scroll.max_offset().x, px(0.));
            assert!(scroll.max_offset().y > px(0.));
        }
    }
}

fn grid_columns(width: f32) -> usize {
    ((width - 32.0) / 184.0).floor().clamp(1.0, 6.0) as usize
}

impl Render for ImageManagerWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = ToolbarLocale::current(cx);
        if self.locale != locale {
            self.locale = locale;
            window.set_window_title(locale.app_text("imageManager.title"));
        }
        self.search
            .update(cx, |f, cx| f.set_placeholder(locale.app_text("imageManager.search"), cx));
        let animate_theme = Theme::ui_transition_active(cx);
        let theme = Theme::ui(cx);
        let viewport = window.viewport_size();
        let ui_font = cx.global::<Settings>().string("uiFontFamily");
        let ui_font = if ui_font.trim().is_empty() {
            crate::theme::ui_font_family().to_string()
        } else {
            ui_font
        };
        let mono_font = crate::theme::font_for(crate::theme::Family::Mono, false, false).family;

        let total_count = self.assets.len();
        let total_bytes: u64 = self.assets.iter().filter_map(|a| a.file_bytes).sum();
        let missing_count = self.assets.iter().filter(|a| a.is_missing()).count();
        let unused_count = self.assets.iter().filter(|a| a.is_unused()).count();
        let unused_bytes: u64 = self
            .assets
            .iter()
            .filter(|a| a.is_unused())
            .filter_map(|a| a.file_bytes)
            .sum();

        let filtered = self.filtered_assets(cx);
        let search_raw = self.search.read(cx).content.clone();
        let search_focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let summary = if total_count == 0 {
            String::new()
        } else if total_bytes > 0 {
            format!("{total_count} · {}", scan::format_bytes(total_bytes))
        } else {
            format!("{total_count}")
        };

        let tool_toggle = |id: &'static str, active: bool| {
            div()
                .id(id)
                .h(px(28.0))
                .min_w(px(28.0))
                .px(px(6.0))
                .rounded(px(5.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(12.5))
                .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                .text_color(if active { theme.accent_strong } else { theme.muted })
                .when(active, |el| el.bg(theme.sidebar_active))
                .when(!active, |el| el.hover(|s| s.bg(theme.hover).text_color(theme.fg)))
        };

        // 单行极简顶栏（未打开文件夹时不展示无意义的灰显“工作区”按钮）
        let scope_tabs = self.has_root.then(|| {
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(2.0))
                .child(
                    tool_toggle("im-scope-doc", self.scope == Scope::Document)
                        .px(px(9.0))
                        .child(locale.app_text("imageManager.scope.document"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.set_scope(Scope::Document, cx))),
                )
                .child(
                    tool_toggle("im-scope-ws", self.scope == Scope::Workspace)
                        .px(px(9.0))
                        .child(locale.app_text("imageManager.scope.workspace"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.set_scope(Scope::Workspace, cx))),
                )
        });

        let search_box = div()
            .flex_1()
            .min_w(px(140.0))
            .h(px(28.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .rounded(px(6.0))
            .bg(theme.surface)
            .border_1()
            .border_color(if search_focused {
                theme.accent
            } else {
                theme.border.opacity(0.75)
            })
            .child(icon(
                IconName::Search,
                13.0,
                if search_focused { theme.accent } else { theme.muted },
            ))
            .child(self.search.clone())
            .when(!search_raw.is_empty(), |el| {
                el.child(
                    small_icon_button("im-search-clear", IconName::Close, false, &theme)
                        .size(px(18.0))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.search.update(cx, |f, cx| f.set_text("", cx));
                            window.focus(&this.focus, cx);
                            cx.notify();
                        })),
                )
            });

        let view_actions = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.0))
            .child(
                tool_toggle("im-view-grid", self.view_mode == ViewMode::Grid)
                    .child(icon(
                        IconName::Grid,
                        15.0,
                        if self.view_mode == ViewMode::Grid {
                            theme.accent_strong
                        } else {
                            theme.muted
                        },
                    ))
                    .tooltip(tooltip(locale.app_text("imageManager.view.grid")))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.view_mode = ViewMode::Grid;
                        cx.notify();
                    })),
            )
            .child(
                tool_toggle("im-view-list", self.view_mode == ViewMode::List)
                    .child(icon(
                        IconName::List,
                        15.0,
                        if self.view_mode == ViewMode::List {
                            theme.accent_strong
                        } else {
                            theme.muted
                        },
                    ))
                    .tooltip(tooltip(locale.app_text("imageManager.view.list")))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.view_mode = ViewMode::List;
                        cx.notify();
                    })),
            );

        let top_bar = div()
            .flex_none()
            .px(px(14.0))
            .py(px(8.0))
            .bg(theme.rail_bg)
            .border_b_1()
            .border_color(theme.workspace_edge)
            .flex()
            .items_center()
            .gap(px(10.0))
            .children(scope_tabs)
            .child(search_box)
            .child(view_actions);

        // 仅在存在断链或未引用图片时显示轻量提醒条；正常文档零干扰。
        let issue_strip = (missing_count > 0 || unused_count > 0).then(|| {
            let filter_link = |filter: Filter, id: &'static str, label: String, alert: bool| {
                let active = self.filter == filter;
                div()
                    .id(id)
                    .h(px(22.0))
                    .px(px(7.0))
                    .rounded(px(4.0))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                    .text_color(if active {
                        if alert { theme.danger } else { theme.accent_strong }
                    } else if alert {
                        theme.danger.opacity(0.85)
                    } else {
                        theme.muted
                    })
                    .when(active, |el| {
                        el.bg(if alert {
                            theme.danger.opacity(0.10)
                        } else {
                            theme.sidebar_active
                        })
                    })
                    .when(!active, |el| el.hover(|s| s.bg(theme.hover).text_color(theme.fg)))
                    .child(label)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.filter = filter;
                        this.active_menu = None;
                        this.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
                        cx.notify();
                    }))
            };
            let mut left = div().flex().items_center().gap(px(4.0)).child(filter_link(
                Filter::All,
                "im-f-all",
                format!("{} {total_count}", locale.app_text("imageManager.filter.all")),
                false,
            ));
            if missing_count > 0 {
                left = left.child(filter_link(
                    Filter::Missing,
                    "im-f-missing",
                    format!("{} {missing_count}", locale.app_text("imageManager.filter.missing")),
                    true,
                ));
            }
            if unused_count > 0 {
                left = left.child(filter_link(
                    Filter::Unused,
                    "im-f-unused",
                    format!("{} {unused_count}", locale.app_text("imageManager.filter.unused")),
                    false,
                ));
            }
            div()
                .flex_none()
                .px(px(14.0))
                .py(px(6.0))
                .bg(theme.rail_bg)
                .border_b_1()
                .border_color(theme.workspace_edge)
                .flex()
                .items_center()
                .justify_between()
                .child(left)
                .when(unused_count > 0 && !self.busy_action, |el| {
                    el.child(
                        div()
                            .id("im-clean-unused")
                            .h(px(22.0))
                            .px(px(7.0))
                            .rounded(px(4.0))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(theme.danger)
                            .hover(|s| s.bg(theme.danger.opacity(0.08)))
                            .child(icon(IconName::Trash2, 12.5, theme.danger))
                            .child(locale.app_format(
                                "imageManager.cleanUnused",
                                &[("count", &unused_count.to_string())],
                            ))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.confirm_trash_unused = !this.confirm_trash_unused;
                                this.confirm_trash_single = false;
                                this.active_menu = None;
                                cx.notify();
                            })),
                    )
                })
        });

        let confirm_banner = self.confirm_trash_unused.then(|| {
            div()
                .flex_none()
                .px(px(14.0))
                .py(px(8.0))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .bg(theme.danger.opacity(0.06))
                .border_b_1()
                .border_color(theme.danger.opacity(0.22))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.heading)
                        .child(locale.app_format(
                            "imageManager.confirmCleanUnused",
                            &[
                                ("count", &unused_count.to_string()),
                                ("size", &scan::format_bytes(unused_bytes)),
                            ],
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            button(
                                "im-confirm-trash-all",
                                locale.app_text("imageManager.moveToTrash"),
                                Some(IconName::Trash2),
                                ButtonKind::Danger,
                                &theme,
                            )
                            .h(px(26.0))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.trash_all_unused(cx))),
                        )
                        .child(
                            button("im-cancel-trash-all", locale.text("cancel"), None, ButtonKind::Ghost, &theme)
                                .h(px(26.0))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.confirm_trash_unused = false;
                                    cx.notify();
                                })),
                        ),
                )
        });

        // 全宽纯净画廊（无常驻侧栏）
        let canvas_width = f32::from(viewport.width).max(320.0);
        let columns = grid_columns(canvas_width);
        let card_gap = 10.0;
        let thumb_max_w = ((canvas_width - 32.0 - card_gap * (columns.saturating_sub(1)) as f32) / columns as f32
            - 28.0)
            .clamp(80.0, 260.0);
        let thumb_stage_h = 118.0;
        let thumb_max_h = thumb_stage_h - 16.0;
        let stage_bg = crate::ui::motion::color(theme.surface, theme.rail_bg, 0.72);

        let main_list: AnyElement = if self.loading {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .text_color(theme.muted)
                .child(locale.app_text("imageManager.scanning"))
                .into_any_element()
        } else if filtered.is_empty() {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .child(icon(IconName::FileImage, 28.0, theme.muted.opacity(0.45)))
                .child(div().text_size(px(13.0)).text_color(theme.muted).child(locale.app_text("imageManager.empty")))
                .into_any_element()
        } else if self.view_mode == ViewMode::Grid {
            let rows = filtered.chunks(columns).enumerate().map(|(row_idx, chunk)| {
                let mut row = div().w_full().flex().gap(px(card_gap));
                for &idx in chunk {
                    let asset = &self.assets[idx];
                    let selected = self.selected_key.as_deref() == Some(asset.key.as_str());
                    let key_l = asset.key.clone();
                    let key_r = asset.key.clone();
                    let (bitmap, dims) = {
                        let store = cx.global::<ImageStore>();
                        let bitmap = asset.resolved.as_ref().and_then(|p| store.image(p));
                        let dims = asset.resolved.as_ref().and_then(|p| store.size(p));
                        (bitmap, dims)
                    };
                    let status_note = if asset.is_missing() {
                        Some((locale.app_text("imageManager.filter.missing"), theme.danger))
                    } else if asset.is_unused() {
                        Some((locale.app_text("imageManager.filter.unused"), theme.muted))
                    } else {
                        None
                    };

                    row = row.child(
                        div()
                            .id(("im-card", idx))
                            .flex_1()
                            .min_w(px(0.0))
                            .p(px(6.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(if selected {
                                theme.accent.opacity(0.45)
                            } else {
                                gpui::transparent_black()
                            })
                            .when(selected, |el| el.bg(theme.sidebar_active))
                            .when(!selected, |el| el.hover(|s| s.bg(theme.hover)))
                            .cursor_pointer()
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .h(px(thumb_stage_h))
                                    .overflow_hidden()
                                    .rounded(px(7.0))
                                    .bg(if asset.is_missing() {
                                        theme.danger.opacity(0.05)
                                    } else {
                                        stage_bg
                                    })
                                    .border_1()
                                    .border_color(theme.border.opacity(0.4))
                                    .p(px(8.0))
                                    .child(thumbnail_element(
                                        asset,
                                        bitmap,
                                        dims,
                                        thumb_max_w,
                                        thumb_max_h,
                                        false,
                                        &theme,
                                    )),
                            )
                            .child(
                                div()
                                    .px(px(3.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .truncate()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.heading)
                                            .child(asset.name.clone()),
                                    )
                                    .when_some(status_note, |el, (label, color)| {
                                        el.child(div().flex_none().text_size(px(11.0)).text_color(color).child(label))
                                    }),
                            )
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                this.selected_key = Some(key_l.clone());
                                this.active_menu = None;
                                this.confirm_trash_single = false;
                                this.rename_field = None;
                                window.focus(&this.focus, cx);
                                if event.click_count() >= 2 {
                                    this.activate_selected(cx);
                                }
                                cx.notify();
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                    this.selected_key = Some(key_r.clone());
                                    this.confirm_trash_single = false;
                                    this.rename_field = None;
                                    this.active_menu = Some(ActiveMenu::Context(event.position));
                                    window.focus(&this.focus, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ),
                    );
                }
                for pad in chunk.len()..columns {
                    row = row.child(div().id(("im-pad", row_idx * 8 + pad)).flex_1().min_w(px(0.0)));
                }
                row
            });
            asset_viewport(ViewMode::Grid, &self.scroll, rows)
        } else {
            let rows = filtered.iter().map(|&idx| {
                let asset = &self.assets[idx];
                let selected = self.selected_key.as_deref() == Some(asset.key.as_str());
                let key_l = asset.key.clone();
                let key_r = asset.key.clone();
                let (bitmap, dims) = {
                    let store = cx.global::<ImageStore>();
                    let bitmap = asset.resolved.as_ref().and_then(|p| store.image(p));
                    let dims = asset.resolved.as_ref().and_then(|p| store.size(p));
                    (bitmap, dims)
                };
                let dims_str = dims.map(|(w, h)| format!("{w}×{h}")).unwrap_or_default();
                let size_str = asset.file_bytes.map(scan::format_bytes).unwrap_or_else(|| "—".into());
                let status_str = if asset.is_missing() {
                    (locale.app_text("imageManager.filter.missing").to_owned(), theme.danger)
                } else if asset.is_unused() {
                    (locale.app_text("imageManager.filter.unused").to_owned(), theme.muted)
                } else {
                    (
                        locale.app_format("imageManager.refCount", &[("count", &asset.occurrences.len().to_string())]),
                        theme.muted,
                    )
                };
                div()
                    .id(("im-row", idx))
                    .h(px(44.0))
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .when(selected, |el| el.bg(theme.sidebar_active))
                    .when(!selected, |el| el.hover(|s| s.bg(theme.hover)))
                    .child(
                        div()
                            .size(px(32.0))
                            .flex_none()
                            .overflow_hidden()
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(theme.border.opacity(0.45))
                            .bg(stage_bg)
                            .p(px(2.0))
                            .child(thumbnail_element(asset, bitmap, dims, 26.0, 26.0, false, &theme)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.heading)
                                    .child(asset.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(theme.muted)
                                    .child(asset.display_path.clone()),
                            ),
                    )
                    .when(!dims_str.is_empty(), |el| {
                        el.child(
                            div()
                                .w(px(74.0))
                                .text_right()
                                .font_family(mono_font.clone())
                                .text_size(px(11.5))
                                .text_color(theme.muted)
                                .child(dims_str),
                        )
                    })
                    .child(
                        div()
                            .w(px(64.0))
                            .text_right()
                            .font_family(mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(theme.muted)
                            .child(size_str),
                    )
                    .child(
                        div()
                            .w(px(60.0))
                            .text_right()
                            .text_size(px(11.5))
                            .text_color(status_str.1)
                            .child(status_str.0),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.selected_key = Some(key_l.clone());
                        this.active_menu = None;
                        this.confirm_trash_single = false;
                        this.rename_field = None;
                        window.focus(&this.focus, cx);
                        if event.click_count() >= 2 {
                            this.activate_selected(cx);
                        }
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.selected_key = Some(key_r.clone());
                            this.confirm_trash_single = false;
                            this.rename_field = None;
                            this.active_menu = Some(ActiveMenu::Context(event.position));
                            window.focus(&this.focus, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
            });
            asset_viewport(ViewMode::List, &self.scroll, rows)
        };

        // 底部轻量操作条（46px）：仅在选中图片、重命名或确认移入回收站时按需出现。
        let selected_clone = self.selected_asset().cloned();
        let bottom_bar = if self.rename_field.is_none() && !self.confirm_trash_single && selected_clone.is_none() {
            None
        } else {
            Some(
                div()
                    .flex_none()
                    .h(px(46.0))
                    .px(px(14.0))
                    .bg(theme.rail_bg)
                    .border_t_1()
                    .border_color(theme.workspace_edge)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(if let Some(field) = &self.rename_field {
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().flex_1().min_w_0().child(field.clone()))
                    .child(
                        button("im-rename-ok", locale.app_text("shortcuts.apply"), None, ButtonKind::Primary, &theme)
                            .h(px(28.0))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.commit_rename(cx))),
                    )
                    .child(
                        button("im-rename-cancel", locale.text("cancel"), None, ButtonKind::Ghost, &theme)
                            .h(px(28.0))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.rename_field = None;
                                window.focus(&this.focus, cx);
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            } else if self.confirm_trash_single {
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(theme.danger)
                            .child(locale.app_text("imageManager.confirmTrashOne")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                button(
                                    "im-trash-ok",
                                    locale.app_text("imageManager.moveToTrash"),
                                    Some(IconName::Trash2),
                                    ButtonKind::Danger,
                                    &theme,
                                )
                                .h(px(26.0))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.trash_selected(cx))),
                            )
                            .child(
                                button("im-trash-cancel", locale.text("cancel"), None, ButtonKind::Ghost, &theme)
                                    .h(px(26.0))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.confirm_trash_single = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .into_any_element()
            } else if let Some(asset) = selected_clone.clone() {
                let raw_dims = asset
                    .resolved
                    .as_ref()
                    .and_then(|p| cx.global::<ImageStore>().size(p));
                let mut info_parts = Vec::new();
                if let Some((w, h)) = raw_dims {
                    info_parts.push(format!("{w}×{h}"));
                }
                if let Some(b) = asset.file_bytes {
                    info_parts.push(scan::format_bytes(b));
                }
                let meta_line = info_parts.join(" · ");
                let first_occ = asset.occurrences.first().cloned();
                let ref_count = asset.occurrences.len();
                let copy_md = format!("![{}]({})", asset.name, asset.display_path.replace(' ', "%20"));
                let can_insert = asset.kind != ImageKind::Base64 && !asset.is_missing() && !self.busy_action;
                let can_trash = asset.is_unused() && !self.busy_action;

                let ref_link = if ref_count == 1 {
                    first_occ.clone().map(|occ| {
                        let label = format!("{} · L{}", occ.doc_title, occ.line);
                        div()
                            .id("im-bottom-ref")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(theme.accent_strong)
                            .hover(|s| s.bg(theme.hover))
                            .child(label)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.jump_to_occurrence(occ.clone(), cx);
                            }))
                            .into_any_element()
                    })
                } else if ref_count > 1 {
                    let active = matches!(self.active_menu, Some(ActiveMenu::Refs));
                    Some(
                        div()
                            .id("im-bottom-refs")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .flex()
                            .items_center()
                            .gap(px(3.0))
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(theme.accent_strong)
                            .when(active, |el| el.bg(theme.sidebar_active))
                            .when(!active, |el| el.hover(|s| s.bg(theme.hover)))
                            .child(locale.app_format("imageManager.refCount", &[("count", &ref_count.to_string())]))
                            .child(icon(IconName::ChevronDown, 12.0, theme.accent_strong))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.active_menu = if matches!(this.active_menu, Some(ActiveMenu::Refs)) {
                                    None
                                } else {
                                    Some(ActiveMenu::Refs)
                                };
                                cx.stop_propagation();
                                cx.notify();
                            }))
                            .into_any_element(),
                    )
                } else {
                    None
                };

                let mut right_btns = div().flex_none().flex().items_center().gap(px(6.0));
                if let Some(occ) = first_occ {
                    right_btns = right_btns.child(
                        button("im-b-locate", locale.app_text("imageManager.action.locate"), Some(IconName::ArrowDownLeft), ButtonKind::Primary, &theme)
                            .h(px(28.0))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.jump_to_occurrence(occ.clone(), cx))),
                    );
                } else if can_insert {
                    right_btns = right_btns.child(
                        button("im-b-insert", locale.app_text("imageManager.action.insert"), Some(IconName::Plus), ButtonKind::Primary, &theme)
                            .h(px(28.0))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.insert_selected(cx))),
                    );
                }
                if can_trash {
                    right_btns = right_btns.child(
                        button("im-b-trash", locale.app_text("imageManager.moveToTrash"), Some(IconName::Trash2), ButtonKind::Danger, &theme)
                            .h(px(28.0))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.confirm_trash_single = true;
                                this.active_menu = None;
                                cx.notify();
                            })),
                    );
                } else {
                    right_btns = right_btns.child(
                        button("im-b-copy", locale.app_text("imageManager.action.copy"), Some(IconName::Copy), ButtonKind::Secondary, &theme)
                            .h(px(28.0))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.copy_text(&copy_md, cx))),
                    );
                }
                let more_open = matches!(self.active_menu, Some(ActiveMenu::More));
                right_btns = right_btns.child(
                    tool_toggle("im-b-more", more_open)
                        .tooltip(tooltip(locale.app_text("imageManager.action.more")))
                        .child(icon(IconName::More, 15.0, if more_open { theme.accent_strong } else { theme.muted }))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.active_menu = if matches!(this.active_menu, Some(ActiveMenu::More)) {
                                None
                            } else {
                                Some(ActiveMenu::More)
                            };
                            cx.stop_propagation();
                            cx.notify();
                        })),
                );

                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .overflow_hidden()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.heading)
                                    .child(asset.name),
                            )
                            .when(!meta_line.is_empty(), |el| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .font_family(mono_font.clone())
                                        .text_size(px(11.5))
                                        .text_color(theme.muted)
                                        .child(meta_line),
                                )
                            })
                            .children(ref_link),
                    )
                    .child(right_btns)
                    .into_any_element()
            } else {
                div().into_any_element()
            }),
            )
        };

        // 浮层菜单（底栏更多 / 多引用跳转 / 卡片右键）
        let menu_overlay = match (self.active_menu, selected_clone.as_ref()) {
            (Some(ActiveMenu::More), Some(asset)) => Some(
                div()
                    .id("im-menu-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.active_menu = None;
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .right(px(14.0))
                            .bottom(px(52.0))
                            .child(self.render_action_menu(asset, &theme, locale, cx)),
                    )
                    .into_any_element(),
            ),
            (Some(ActiveMenu::Context(pos)), Some(asset)) => {
                let menu_w = 212.0;
                let menu_h = 240.0;
                let left = f32::from(pos.x).clamp(8.0, (f32::from(viewport.width) - menu_w - 8.0).max(8.0));
                let top = f32::from(pos.y).clamp(46.0, (f32::from(viewport.height) - menu_h - 8.0).max(46.0));
                Some(
                    div()
                        .id("im-ctx-backdrop")
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.active_menu = None;
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, _, _, cx| {
                                this.active_menu = None;
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .absolute()
                                .left(px(left))
                                .top(px(top))
                                .child(self.render_action_menu(asset, &theme, locale, cx)),
                        )
                        .into_any_element(),
                )
            }
            (Some(ActiveMenu::Refs), Some(asset)) if !asset.occurrences.is_empty() => {
                let mut list = div()
                    .id("im-refs-list")
                    .w(px(240.0))
                    .max_h(px(220.0))
                    .overflow_y_scroll()
                    .p(px(5.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .shadow(popup_shadow(&theme))
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
                for (i, occ) in asset.occurrences.iter().take(24).enumerate() {
                    let jump = occ.clone();
                    list = list.child(
                        div()
                            .id(("im-pop-ref", i))
                            .h(px(28.0))
                            .px(px(8.0))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.hover))
                            .child(div().flex_1().min_w_0().truncate().text_size(px(12.0)).text_color(theme.fg).child(occ.doc_title.clone()))
                            .child(div().flex_none().font_family(mono_font.clone()).text_size(px(11.0)).text_color(theme.muted).child(format!("L{}", occ.line)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.jump_to_occurrence(jump.clone(), cx))),
                    );
                }
                Some(
                    div()
                        .id("im-refs-backdrop")
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.active_menu = None;
                                cx.notify();
                            }),
                        )
                        .child(div().absolute().left(px(16.0)).bottom(px(52.0)).child(list))
                        .into_any_element(),
                )
            }
            _ => None,
        };

        // 空格键 Quick Look 大图预览浮层
        let lightbox = self.lightbox_open.then_some(selected_clone).flatten().map(|asset| {
            let (bitmap, raw_dims) = {
                let store = cx.global::<ImageStore>();
                let bitmap = asset.resolved.as_ref().and_then(|p| store.image(p));
                let dims = asset.resolved.as_ref().and_then(|p| store.size(p));
                (bitmap, dims)
            };
            let box_w = (f32::from(viewport.width) - 96.0).clamp(320.0, 680.0);
            let box_h = (f32::from(viewport.height) - 110.0).clamp(240.0, 480.0);
            let mut sub = vec![asset.display_path.clone()];
            if let Some((w, h)) = raw_dims {
                sub.push(format!("{w} × {h} px"));
            }
            if let Some(b) = asset.file_bytes {
                sub.push(scan::format_bytes(b));
            }
            div()
                .id("im-lightbox")
                .absolute()
                .inset_0()
                .bg(gpui::rgba(if theme.dark { 0x00000099 } else { 0x16202c66 }))
                .flex()
                .items_center()
                .justify_center()
                .p(px(28.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.lightbox_open = false;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .w(px(box_w))
                        .h(px(box_h))
                        .rounded(px(12.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.surface)
                        .shadow(popup_shadow(&theme))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex_1()
                                .min_h(px(0.0))
                                .overflow_hidden()
                                .bg(stage_bg)
                                .p(px(16.0))
                                .child(thumbnail_element(
                                    &asset,
                                    bitmap,
                                    raw_dims,
                                    box_w - 36.0,
                                    box_h - 92.0,
                                    true,
                                    &theme,
                                )),
                        )
                        .child(
                            div()
                                .flex_none()
                                .h(px(48.0))
                                .px(px(14.0))
                                .bg(theme.rail_bg)
                                .border_t_1()
                                .border_color(theme.workspace_edge)
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.heading)
                                                .child(asset.name),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(11.5))
                                                .text_color(theme.muted)
                                                .child(sub.join(" · ")),
                                        ),
                                )
                                .child(
                                    small_icon_button("im-lb-close", IconName::Close, false, &theme)
                                        .size(px(26.0))
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.lightbox_open = false;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
        });

        let grid_cols = columns as isize;
        let root = div()
            .id("image-manager")
            .relative()
            .children(animate_theme.then(crate::ui::motion::theme_frame))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let modifiers = event.keystroke.modifiers;
                let accel = if cfg!(target_os = "macos") {
                    modifiers.platform
                } else {
                    modifiers.control
                };
                if accel && !modifiers.alt && !modifiers.shift && event.keystroke.key == "f" {
                    this.search.update(cx, |f, cx| f.select_all_text(cx));
                    window.focus(&this.search.focus_handle(cx), cx);
                    window.prevent_default();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if (accel && !modifiers.alt && !modifiers.shift && event.keystroke.key == "r")
                    || event.keystroke.key == "f5"
                {
                    this.refresh(cx);
                    cx.stop_propagation();
                    return;
                }
                if event.keystroke.key == "escape" {
                    if this.lightbox_open {
                        this.lightbox_open = false;
                    } else if this.active_menu.take().is_some() {
                    } else if this.rename_field.take().is_some() {
                        window.focus(&this.focus, cx);
                    } else if this.confirm_trash_unused || this.confirm_trash_single {
                        this.confirm_trash_unused = false;
                        this.confirm_trash_single = false;
                    } else if !this.search.read(cx).content.trim().is_empty() {
                        this.search.update(cx, |f, cx| f.set_text("", cx));
                        window.focus(&this.focus, cx);
                    } else {
                        window.remove_window();
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                // 输入框聚焦时不拦截方向键、空格与回车
                let input_focused = this.search.read(cx).focus_handle(cx).is_focused(window)
                    || this
                        .rename_field
                        .as_ref()
                        .is_some_and(|f| f.read(cx).focus_handle(cx).is_focused(window));
                if input_focused || modifiers.modified() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "space" => {
                        if this.selected_key.is_some() {
                            this.lightbox_open = !this.lightbox_open;
                            this.active_menu = None;
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }
                    "enter" => {
                        this.activate_selected(cx);
                        cx.stop_propagation();
                    }
                    "left" => {
                        this.move_selection(-1, cx);
                        cx.stop_propagation();
                    }
                    "right" => {
                        this.move_selection(1, cx);
                        cx.stop_propagation();
                    }
                    "up" => {
                        let step = if this.view_mode == ViewMode::Grid && !this.lightbox_open {
                            -grid_cols
                        } else {
                            -1
                        };
                        this.move_selection(step, cx);
                        cx.stop_propagation();
                    }
                    "down" => {
                        let step = if this.view_mode == ViewMode::Grid && !this.lightbox_open {
                            grid_cols
                        } else {
                            1
                        };
                        this.move_selection(step, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.surface)
            .text_color(theme.fg)
            .font_family(ui_font);
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let root = root.child(self.titlebar(&theme, window, locale, summary, mono_font, cx));
        #[cfg(target_os = "linux")]
        let root = root.when(window_chrome::uses_caption_controls(window), |el| {
            el.child(self.titlebar(&theme, window, locale, summary, mono_font, cx))
        });
        let root = root
            .child(top_bar)
            .children(issue_strip)
            .children(confirm_banner)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .child(main_list)
                    .children(self.toast.clone()),
            )
            .children(bottom_bar)
            .children(menu_overlay)
            .children(lightbox);
        #[cfg(target_os = "linux")]
        let root = root.children(window_chrome::resize_edges(window));
        root
    }
}
