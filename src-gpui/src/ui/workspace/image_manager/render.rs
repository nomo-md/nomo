//! 图片资源管理器界面渲染：对齐 Nomo 原生辅助窗口（global_search / settings）的表面层次与克制交互。
use super::*;
use crate::images::ImageStore;
use crate::ui::components::{ButtonKind, IconName, button, icon, small_icon_button, tooltip};
#[cfg(any(target_os = "windows", target_os = "linux"))]
use crate::ui::window_chrome::{self, CaptionAction};
use gpui::{ClickEvent, FontWeight, KeyDownEvent, px};
#[cfg(target_os = "macos")]
use gpui::MouseButton;

fn kind_label(kind: ImageKind, locale: ToolbarLocale) -> &'static str {
    match kind {
        ImageKind::Local => locale.app_text("imageManager.filter.local"),
        ImageKind::Remote => locale.app_text("imageManager.filter.remote"),
        ImageKind::Base64 => "Base64",
    }
}

/// 计算等比适配尺寸：普通图片按容器约束等比缩放；极小像素图（如 1×1 Base64）居中呈现清晰色块而不拉伸糊掉。
fn fit_dimensions(dims: Option<(u32, u32)>, max_w: f32, max_h: f32) -> (f32, f32, bool) {
    let Some((w, h)) = dims.filter(|&(w, h)| w > 0 && h > 0) else {
        let side = max_w.min(max_h);
        return (side, side, false);
    };
    let (iw, ih) = (w as f32, h as f32);
    if iw <= 16.0 && ih <= 16.0 {
        let target = 20.0_f32.min(max_w).min(max_h);
        let scale = target / iw.max(ih);
        return ((iw * scale).max(6.0), (ih * scale).max(6.0), true);
    }
    let scale = (max_w / iw).min(max_h / ih).min(1.0);
    ((iw * scale).max(1.0), (ih * scale).max(1.0), false)
}

fn thumbnail_element(
    asset: &ImageAsset,
    bitmap: Option<Arc<gpui::RenderImage>>,
    dims: Option<(u32, u32)>,
    max_w: f32,
    max_h: f32,
    theme: &Theme,
) -> AnyElement {
    let icon_size = (max_h * 0.30).clamp(14.0, 22.0);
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
        let (fit_w, fit_h, tiny_swatch) = fit_dimensions(dims, max_w, max_h);
        let image = gpui::img(bitmap).w(px(fit_w)).h(px(fit_h)).rounded(px(3.0));
        return div()
            .size_full()
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .child(if tiny_swatch {
                div()
                    .p(px(1.0))
                    .rounded(px(4.0))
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
            theme.muted.opacity(0.55),
        ))
        .into_any_element()
}

impl ImageManagerWindow {
    fn titlebar(&self, theme: &Theme, window: &Window, locale: ToolbarLocale) -> gpui::Div {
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
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(locale.app_text("imageManager.title")),
            );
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
            bar.on_mouse_down(MouseButton::Left, |event, window, _| {
                if event.click_count == 2 {
                    window.titlebar_double_click();
                } else {
                    window.start_window_move();
                }
            })
        }
    }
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
        let remote_count = self.assets.iter().filter(|a| a.kind == ImageKind::Remote).count();
        let base64_count = self.assets.iter().filter(|a| a.kind == ImageKind::Base64).count();

        let filtered = self.filtered_assets(cx);
        let search_raw = self.search.read(cx).content.clone();
        let search_focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let summary = if total_bytes > 0 {
            format!("{total_count} · {}", scan::format_bytes(total_bytes))
        } else {
            format!("{total_count}")
        };

        // 顶部统一工作区工具带（与 global_search 一致：单一 rail_bg 表面 + workspace_edge 底线）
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

        let scope_tabs = div()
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
                    .when(!self.has_root, |el| {
                        el.opacity(0.45)
                            .cursor_default()
                            .tooltip(tooltip(locale.app_text("imageManager.scope.noFolder")))
                    })
                    .when(self.has_root, |el| {
                        el.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.set_scope(Scope::Workspace, cx)))
                    }),
            );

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
                        if self.view_mode == ViewMode::Grid { theme.accent_strong } else { theme.muted },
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
                        if self.view_mode == ViewMode::List { theme.accent_strong } else { theme.muted },
                    ))
                    .tooltip(tooltip(locale.app_text("imageManager.view.list")))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.view_mode = ViewMode::List;
                        cx.notify();
                    })),
            )
            .child(
                tool_toggle("im-refresh", false)
                    .child(icon(IconName::RefreshCw, 14.0, theme.muted))
                    .tooltip(tooltip(locale.app_text("imageManager.refresh")))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh(cx))),
            );

        // 克制的文字筛选链接（无厚重胶囊框）
        let filter_tab = |filter: Filter, id: &'static str, label: String, alert: bool| {
            let active = self.filter == filter;
            div()
                .id(id)
                .h(px(22.0))
                .px(px(6.0))
                .flex()
                .items_center()
                .rounded(px(4.0))
                .text_size(px(12.0))
                .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                .cursor_pointer()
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
                    this.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
                    cx.notify();
                }))
        };

        let mut filters = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(filter_tab(
                Filter::All,
                "im-f-all",
                format!("{} {total_count}", locale.app_text("imageManager.filter.all")),
                false,
            ))
            .child(filter_tab(
                Filter::Local,
                "im-f-local",
                locale.app_text("imageManager.filter.local").to_owned(),
                false,
            ));
        if remote_count > 0 {
            filters = filters.child(filter_tab(
                Filter::Remote,
                "im-f-remote",
                format!("{} {remote_count}", locale.app_text("imageManager.filter.remote")),
                false,
            ));
        }
        if base64_count > 0 {
            filters = filters.child(filter_tab(
                Filter::Base64,
                "im-f-base64",
                format!("Base64 {base64_count}"),
                false,
            ));
        }
        if missing_count > 0 {
            filters = filters.child(filter_tab(
                Filter::Missing,
                "im-f-missing",
                format!("{} {missing_count}", locale.app_text("imageManager.filter.missing")),
                true,
            ));
        }
        if unused_count > 0 {
            filters = filters.child(filter_tab(
                Filter::Unused,
                "im-f-unused",
                format!("{} {unused_count}", locale.app_text("imageManager.filter.unused")),
                false,
            ));
        }

        let header_shelf = div()
            .flex_none()
            .bg(theme.rail_bg)
            .border_b_1()
            .border_color(theme.workspace_edge)
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(14.0))
                    .pt(px(10.0))
                    .pb(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(scope_tabs)
                    .child(search_box)
                    .child(view_actions),
            )
            .child(
                div()
                    .px(px(14.0))
                    .pb(px(8.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(filters)
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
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
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                div()
                                    .font_family(mono_font.clone())
                                    .text_size(px(11.5))
                                    .text_color(theme.muted)
                                    .child(summary),
                            ),
                    ),
            );

        // 批量清理二次确认条（仅移入回收站）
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

        let notice_banner = self.notice.clone().map(|(msg, is_err)| {
            div()
                .flex_none()
                .px(px(14.0))
                .py(px(6.0))
                .flex()
                .items_center()
                .justify_between()
                .bg(if is_err {
                    theme.danger.opacity(0.06)
                } else {
                    theme.accent.opacity(0.06)
                })
                .border_b_1()
                .border_color(theme.workspace_edge)
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(if is_err { theme.danger } else { theme.accent_strong })
                        .child(msg),
                )
                .child(
                    small_icon_button("im-notice-close", IconName::Close, false, &theme)
                        .size(px(18.0))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.notice = None;
                            cx.notify();
                        })),
                )
        });

        // 主内容区（surface 纸面背景；网格或列表）
        let show_inspector = self.selected_asset().is_some();
        let inspector_w = 264.0;
        let canvas_width = (f32::from(viewport.width) - if show_inspector { inspector_w } else { 0.0 }).max(240.0);
        let columns = ((canvas_width - 24.0) / 168.0).floor().clamp(1.0, 5.0) as usize;
        let card_gap = 8.0;
        let thumb_max_w = ((canvas_width - 24.0 - card_gap * (columns.saturating_sub(1)) as f32) / columns as f32 - 26.0)
            .clamp(72.0, 220.0);
        let thumb_stage_h = 96.0;
        let thumb_max_h = thumb_stage_h - 14.0;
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
                .child(icon(IconName::FileImage, 26.0, theme.muted.opacity(0.45)))
                .child(div().text_size(px(13.0)).text_color(theme.muted).child(locale.app_text("imageManager.empty")))
                .into_any_element()
        } else if self.view_mode == ViewMode::Grid {
            let rows = filtered.chunks(columns).enumerate().map(|(row_idx, chunk)| {
                let mut row = div().w_full().flex().gap(px(card_gap));
                for &idx in chunk {
                    let asset = &self.assets[idx];
                    let selected = self.selected_key.as_deref() == Some(asset.key.as_str());
                    let key = asset.key.clone();
                    let first_occ = asset.occurrences.first().cloned();
                    let (bitmap, dims) = {
                        let store = cx.global::<ImageStore>();
                        let bitmap = asset.resolved.as_ref().and_then(|p| store.image(p));
                        let dims = asset.resolved.as_ref().and_then(|p| store.size(p));
                        (bitmap, dims)
                    };
                    let mut meta_parts: Vec<String> = Vec::new();
                    if let Some(b) = asset.file_bytes {
                        meta_parts.push(scan::format_bytes(b));
                    }
                    meta_parts.push(locale.app_format(
                        "imageManager.refCount",
                        &[("count", &asset.occurrences.len().to_string())],
                    ));
                    let status_suffix = if asset.is_missing() {
                        Some((locale.app_text("imageManager.filter.missing"), theme.danger))
                    } else if asset.is_unused() {
                        Some((locale.app_text("imageManager.filter.unused"), theme.muted))
                    } else if asset.kind != ImageKind::Local {
                        Some((kind_label(asset.kind, locale), theme.muted))
                    } else {
                        None
                    };
                    let meta_base = meta_parts.join(" · ");

                    row = row.child(
                        div()
                            .id(("im-card", idx))
                            .flex_1()
                            .min_w(px(0.0))
                            .p(px(6.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .rounded(px(8.0))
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
                                    .rounded(px(6.0))
                                    .bg(if asset.is_missing() {
                                        theme.danger.opacity(0.05)
                                    } else {
                                        stage_bg
                                    })
                                    .border_1()
                                    .border_color(theme.border.opacity(0.45))
                                    .p(px(7.0))
                                    .child(thumbnail_element(asset, bitmap, dims, thumb_max_w, thumb_max_h, &theme)),
                            )
                            .child(
                                div()
                                    .px(px(2.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.5))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.heading)
                                            .child(asset.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .overflow_hidden()
                                            .text_size(px(11.0))
                                            .child(div().truncate().text_color(theme.muted).child(meta_base))
                                            .when_some(status_suffix, |el, (label, color)| {
                                                el.child(
                                                    div()
                                                        .flex_none()
                                                        .text_color(color)
                                                        .child(format!("· {label}")),
                                                )
                                            }),
                                    ),
                            )
                            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                                this.selected_key = Some(key.clone());
                                this.confirm_trash_single = false;
                                this.rename_field = None;
                                if event.click_count() >= 2
                                    && let Some(occ) = first_occ.clone()
                                {
                                    this.jump_to_occurrence(occ, cx);
                                }
                                cx.notify();
                            })),
                    );
                }
                for pad in chunk.len()..columns {
                    row = row.child(div().id(("im-pad", row_idx * 8 + pad)).flex_1().min_w(px(0.0)));
                }
                row
            });
            div()
                .id("im-grid")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .p(px(12.0))
                .child(div().w_full().flex().flex_col().gap(px(6.0)).children(rows))
                .into_any_element()
        } else {
            let rows = filtered.iter().map(|&idx| {
                let asset = &self.assets[idx];
                let selected = self.selected_key.as_deref() == Some(asset.key.as_str());
                let key = asset.key.clone();
                let first_occ = asset.occurrences.first().cloned();
                let (bitmap, dims) = {
                    let store = cx.global::<ImageStore>();
                    let bitmap = asset.resolved.as_ref().and_then(|p| store.image(p));
                    let dims = asset.resolved.as_ref().and_then(|p| store.size(p));
                    (bitmap, dims)
                };
                let size_str = asset.file_bytes.map(scan::format_bytes).unwrap_or_else(|| "—".into());
                let status_str = if asset.is_missing() {
                    (locale.app_text("imageManager.filter.missing"), theme.danger)
                } else if asset.is_unused() {
                    (locale.app_text("imageManager.filter.unused"), theme.muted)
                } else {
                    (kind_label(asset.kind, locale), theme.muted)
                };
                div()
                    .id(("im-row", idx))
                    .h(px(42.0))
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
                            .size(px(30.0))
                            .flex_none()
                            .overflow_hidden()
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(theme.border.opacity(0.5))
                            .bg(stage_bg)
                            .p(px(2.0))
                            .child(thumbnail_element(asset, bitmap, dims, 24.0, 24.0, &theme)),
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
                    .child(
                        div()
                            .w(px(62.0))
                            .text_right()
                            .font_family(mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(theme.muted)
                            .child(size_str),
                    )
                    .child(
                        div()
                            .w(px(50.0))
                            .text_right()
                            .text_size(px(11.5))
                            .text_color(status_str.1)
                            .child(status_str.0),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.selected_key = Some(key.clone());
                        this.confirm_trash_single = false;
                        this.rename_field = None;
                        if event.click_count() >= 2
                            && let Some(occ) = first_occ.clone()
                        {
                            this.jump_to_occurrence(occ, cx);
                        }
                        cx.notify();
                    }))
            });
            div()
                .id("im-list")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .p(px(8.0))
                .child(div().w_full().flex().flex_col().gap(px(2.0)).children(rows))
                .into_any_element()
        };

        // 右侧详情侧栏（rail_bg + workspace_edge，与 Nomo 侧栏/弹层一致的克制动作行）
        let inspector = self.selected_asset().cloned().map(|asset| {
            let (preview_bitmap, raw_dims) = {
                let store = cx.global::<ImageStore>();
                let bitmap = asset.resolved.as_ref().and_then(|p| store.image(p));
                let dims = asset.resolved.as_ref().and_then(|p| store.size(p));
                (bitmap, dims)
            };
            let dims = raw_dims.map(|(w, h)| format!("{w} × {h} px"));
            let copy_path = asset.display_path.clone();
            let copy_md = format!("![{}]({})", asset.name, asset.display_path.replace(' ', "%20"));
            let reveal_path = asset.local_path.clone().filter(|_| asset.exists);
            let can_rename = asset.kind == ImageKind::Local && asset.exists && !self.busy_action;
            let can_trash = asset.is_unused() && !self.busy_action;
            let can_insert = asset.kind != ImageKind::Base64 && !asset.is_missing() && !self.busy_action;

            let info_row = |label: &'static str, value: String| {
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .gap(px(8.0))
                    .text_size(px(12.0))
                    .child(div().flex_none().text_color(theme.muted).child(label))
                    .child(div().min_w(px(0.0)).truncate().text_color(theme.fg).child(value))
            };

            let action_row = |id: &'static str, icon_name: IconName, label: &'static str, danger: bool| {
                let fg = if danger { theme.danger } else { theme.fg };
                let icon_color = if danger { theme.danger } else { theme.muted };
                div()
                    .id(id)
                    .h(px(28.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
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
                    .child(icon(icon_name, 14.0, icon_color))
                    .child(label)
            };

            let mut panel = div()
                .id("im-inspector")
                .w(px(inspector_w))
                .h_full()
                .flex_none()
                .border_l_1()
                .border_color(theme.workspace_edge)
                .bg(theme.rail_bg)
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .p(px(12.0))
                .gap(px(10.0))
                .child(
                    div()
                        .w_full()
                        .h(px(138.0))
                        .flex_none()
                        .overflow_hidden()
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(theme.border.opacity(0.55))
                        .bg(if asset.is_missing() {
                            theme.danger.opacity(0.05)
                        } else {
                            theme.surface
                        })
                        .p(px(8.0))
                        .child(thumbnail_element(&asset, preview_bitmap, raw_dims, 222.0, 120.0, &theme)),
                );

            if let Some(field) = &self.rename_field {
                panel = panel.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(field.clone())
                        .child(
                            div()
                                .flex()
                                .gap(px(6.0))
                                .child(
                                    button("im-rename-ok", locale.app_text("shortcuts.apply"), None, ButtonKind::Primary, &theme)
                                        .flex_1()
                                        .justify_center()
                                        .h(px(26.0))
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.commit_rename(cx))),
                                )
                                .child(
                                    button("im-rename-cancel", locale.text("cancel"), None, ButtonKind::Ghost, &theme)
                                        .h(px(26.0))
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.rename_field = None;
                                            cx.notify();
                                        })),
                                ),
                        ),
                );
            } else {
                panel = panel.child(
                    div()
                        .px(px(2.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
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
                );
            }

            let mut meta = div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .px(px(2.0))
                .py(px(8.0))
                .border_t_1()
                .border_b_1()
                .border_color(theme.workspace_edge)
                .child(info_row(
                    locale.app_text("imageManager.meta.type"),
                    kind_label(asset.kind, locale).to_owned(),
                ));
            if let Some(b) = asset.file_bytes {
                meta = meta.child(info_row(
                    locale.app_text("imageManager.meta.size"),
                    scan::format_bytes(b),
                ));
            }
            if let Some(d) = dims {
                meta = meta.child(info_row(locale.app_text("imageManager.meta.dimensions"), d));
            }
            meta = meta.child(info_row(
                locale.app_text("imageManager.meta.refs"),
                asset.occurrences.len().to_string(),
            ));
            panel = panel.child(meta);

            // 克制原生操作列表
            let mut actions = div().flex().flex_col().gap(px(2.0));
            if can_insert {
                actions = actions.child(
                    div().pb(px(4.0)).child(
                        button(
                            "im-insert",
                            locale.app_text("imageManager.action.insert"),
                            Some(IconName::Plus),
                            ButtonKind::Primary,
                            &theme,
                        )
                        .w_full()
                        .h(px(28.0))
                        .justify_center()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.insert_selected(cx))),
                    ),
                );
            }
            actions = actions
                .child(
                    action_row("im-copy-path", IconName::Copy, locale.app_text("imageManager.action.copyPath"), false)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.copy_text(&copy_path, cx))),
                )
                .child(
                    action_row("im-copy-md", IconName::CodeXml, "Markdown", false)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.copy_text(&copy_md, cx))),
                );
            if can_rename {
                actions = actions.child(
                    action_row("im-rename", IconName::SquarePen, locale.app_text("imageManager.action.rename"), false)
                        .on_click(cx.listener(|this, _: &ClickEvent, win, cx| this.begin_rename(win, cx))),
                );
            }
            if let Some(path) = reveal_path {
                actions = actions.child(
                    action_row("im-reveal", IconName::FolderOpen, locale.app_text("imageManager.action.reveal"), false)
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            crate::ui::file_manager::reveal(path.clone(), cx, |view, msg, cx| {
                                view.notice = Some((msg, true));
                                cx.notify();
                            });
                        })),
                );
            }
            if can_trash {
                if self.confirm_trash_single {
                    actions = actions.child(
                        div()
                            .mt(px(4.0))
                            .p(px(8.0))
                            .rounded(px(6.0))
                            .bg(theme.danger.opacity(0.07))
                            .border_1()
                            .border_color(theme.danger.opacity(0.25))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(div().text_size(px(12.0)).text_color(theme.danger).child(locale.app_text("imageManager.confirmTrashOne")))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.0))
                                    .child(
                                        button("im-trash-ok", locale.app_text("imageManager.moveToTrash"), Some(IconName::Trash2), ButtonKind::Danger, &theme)
                                            .flex_1()
                                            .justify_center()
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
                            ),
                    );
                } else {
                    actions = actions.child(
                        action_row("im-trash", IconName::Trash2, locale.app_text("imageManager.moveToTrash"), true)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.confirm_trash_single = true;
                                cx.notify();
                            })),
                    );
                }
            }
            panel = panel.child(actions);

            // 引用位置列表
            if !asset.occurrences.is_empty() {
                let mut refs = div()
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(theme.workspace_edge)
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .px(px(4.0))
                            .pb(px(3.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted)
                            .child(locale.app_text("imageManager.references")),
                    );
                for (i, occ) in asset.occurrences.iter().take(20).enumerate() {
                    let jump = occ.clone();
                    refs = refs.child(
                        div()
                            .id(("im-ref", i))
                            .h(px(26.0))
                            .px(px(6.0))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.hover))
                            .child(
                                div()
                                    .min_w(px(0.0))
                                    .flex_1()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(theme.fg)
                                    .child(occ.doc_title.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .font_family(mono_font.clone())
                                    .text_size(px(11.0))
                                    .text_color(theme.muted)
                                    .child(format!("L{}", occ.line)),
                            )
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.jump_to_occurrence(jump.clone(), cx))),
                    );
                }
                panel = panel.child(refs);
            }
            panel
        });

        let root = div()
            .id("image-manager")
            .relative()
            .children(animate_theme.then(crate::ui::motion::theme_frame))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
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
                if event.keystroke.key == "escape" {
                    if this.rename_field.take().is_some() {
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
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.surface)
            .text_color(theme.fg)
            .font_family(ui_font);
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let root = root.child(self.titlebar(&theme, window, locale));
        #[cfg(target_os = "linux")]
        let root = root.when(window_chrome::uses_caption_controls(window), |el| {
            el.child(self.titlebar(&theme, window, locale))
        });
        let root = root
            .child(header_shelf)
            .children(confirm_banner)
            .children(notice_banner)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .child(main_list)
                    .children(inspector),
            );
        #[cfg(target_os = "linux")]
        let root = root.children(window_chrome::resize_edges(window));
        root
    }
}
