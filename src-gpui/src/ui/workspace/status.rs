//! 右下角缩放、统计、格式检查与编辑锁；仅保存交互状态，文档锁由会话持有。
use super::*;
use crate::ui::{
    components::{STATUS_SLIDER_THUMB_RADIUS, status_slider},
    popup::status_popup,
    toolbar_i18n::ToolbarLocale,
};
use gpui::{BoxShadow, Bounds, Div, EntityId, KeyDownEvent, Pixels, Stateful, point, relative, rgba};
#[path = "markdown_lint.rs"]
mod markdown_lint;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel { Zoom, Stats, Lint }
impl Panel {
    fn index(self) -> usize { match self { Self::Zoom => 0, Self::Stats => 1, Self::Lint => 2 } }
}

pub(super) struct StatusUi {
    open: Option<Panel>,
    opened: Instant,
    generation: usize,
    document: Option<EntityId>,
    locale: &'static str,
    anchors: [Rc<Cell<Option<Bounds<Pixels>>>>; 3],
    controls_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    triggers: [FocusHandle; 3],
    cloud: Option<(PathBuf,crate::webdav::offline::Progress)>,
    cloud_open:bool,
    cloud_focus:FocusHandle,
    edit_lock_focus: FocusHandle,
    focus: FocusHandle,
    hover: [bool; 3],
    motion: [ScalarMotion; 3],
    metric_hover: [bool; 4],
    metric_motion: [ScalarMotion; 4],
    step_hover: [bool; 2],
    step_motion: [ScalarMotion; 2],
    slider_motion: ScalarMotion,
    selected: usize,
    keyboard_selection: bool,
    dragging: bool,
    slider_hover: bool,
    last_zoom: Option<i64>,
    pulse: Option<Instant>,
    stats: StatsTransition,
    lint_hint: bool,
}

impl StatusUi {
    pub(super) fn new(cx: &mut Context<Workspace>) -> Self {
        Self {
            open: None, opened: Instant::now(), generation: 0, document: None, locale: "",
            anchors: std::array::from_fn(|_| Rc::new(Cell::new(None))),
            controls_bounds: Rc::new(Cell::new(None)),
            triggers: std::array::from_fn(|_| cx.focus_handle()), edit_lock_focus: cx.focus_handle(),
            cloud:None, cloud_open:false, cloud_focus:cx.focus_handle(),
            focus: cx.focus_handle(),
            hover: [false; 3], motion: [ScalarMotion::default(); 3],
            metric_hover: [false; 4], metric_motion: [ScalarMotion::default(); 4],
            step_hover: [false; 2], step_motion: [ScalarMotion::default(); 2],
            slider_motion: ScalarMotion::default(),
            selected: 0, keyboard_selection: false, dragging: false, slider_hover: false,
            last_zoom: None, pulse: None,
            stats: StatsTransition::default(),
            lint_hint: false,
        }
    }

    pub(super) fn suspend_for_focus(&mut self, window: &Window, cx: &App) -> bool {
        self.cloud_open = false;
        self.focus.contains_focused(window, cx) || self.cloud_focus.contains_focused(window, cx)
            || self.edit_lock_focus.is_focused(window) || self.triggers.iter().any(|trigger| trigger.is_focused(window))
    }

    pub(super) fn controls_bounds(&self, settings: &Settings) -> Option<Bounds<Pixels>> {
        if settings.compact_mode || settings.focus_mode {
            return None;
        }
        if settings.zoom_control_visible || settings.stats_visible || settings.lint_indicator_visible || settings.edit_lock_button_visible {
            self.controls_bounds.get()
        } else {
            None
        }
    }
}

#[derive(Default)]
struct StatsTransition {
    metric: Option<usize>,
    value: Option<u64>,
    selected: bool,
    outgoing: Option<(u64, Instant)>,
}

impl StatsTransition {
    fn update(&mut self, metric: usize, value: Option<u64>, selected: bool, reduced: bool) {
        if self.metric != Some(metric) {
            *self = Self { metric: Some(metric), ..Self::default() };
        }
        if reduced || value.is_none() || self.outgoing.is_some_and(|(_, started)| started.elapsed() >= Duration::from_millis(160)) {
            self.outgoing = None;
        }
        // 同一选区范围内的刷新只替换目标值，不重启动画；反向切换覆盖旧过渡，不排队。
        if self.selected != selected {
            self.outgoing = if reduced || self.value == value { None }
                else { self.value.zip(value).map(|(previous, _)| (previous, Instant::now())) };
        }
        self.value = value;
        self.selected = selected;
    }

    fn render(&self, label: String, unit: &'static str) -> Div {
        let (Some(value), Some((previous, started))) = (self.value, self.outgoing) else { return div().child(label); };
        let progress = (started.elapsed().as_secs_f32() / 0.16).min(1.0);
        let incoming = motion::ease(((progress - 0.15) / 0.85).clamp(0.0, 1.0));
        let outgoing = motion::ease((progress / 0.72).min(1.0));
        let distance = if self.selected { 3.0 } else { -3.0 };
        // 新数字参与布局，淡出的旧数字只在新数字的范围内绘制。
        let number = div().relative().overflow_hidden()
            .child(div().absolute().right_0().top(px(-distance * outgoing))
                .opacity(1.0 - outgoing).child(previous.to_string()))
            .child(div().relative().top(px(distance * (1.0 - incoming))).opacity(incoming).child(value.to_string()));
        div().flex().items_center()
            .child(number)
            .child(unit)
    }
}

const METRICS: [(StatsMetric, &str, &str, &str); 4] = [
    (StatsMetric::Lines, "lines", "status_lines", "status_line_unit"),
    (StatsMetric::Words, "words", "status_words", "status_word_unit"),
    (StatsMetric::VisibleChars, "visibleChars", "status_visible_chars", "status_visible_char_unit"),
    (StatsMetric::Chars, "chars", "status_chars", "status_char_unit"),
];

fn shadow(theme: &Theme, hover: f32, dialog: bool) -> BoxShadow {
    BoxShadow {
        inset: false,
        color: if dialog { rgba(if theme.dark { 0x0000006b } else { 0x00000038 }).into() }
            else { rgba(if theme.dark { 0x0000002e } else { 0x16202c14 }).into() },
        offset: point(px(0.0), px(if dialog { 20.0 } else { 1.0 + hover * if theme.dark { 15.0 } else { 13.0 } })),
        blur_radius: px(if dialog { 60.0 } else { 4.0 + hover * if theme.dark { 40.0 } else { 30.0 } }),
        spread_radius: px(0.0),
    }
}

impl Workspace {
    pub(super) fn close_status(&mut self, cx: &mut Context<Self>) {
        // Esc、切换标签或关闭统计也必须提交最后一次滑杆值。
        if self.status_ui.dragging {
            let percent = (cx.global::<Settings>().zoom * 100.0).round() as i64;
            Settings::set_with(cx, "zoomPercent", serde_json::json!(percent), true);
        }
        self.status_ui.open = None;
        self.status_ui.lint_hint = false;
        self.status_ui.dragging = false;
        self.status_ui.slider_hover = false;
        self.status_ui.metric_hover = [false; 4];
        self.status_ui.metric_motion = [ScalarMotion::default(); 4];
        self.status_ui.step_hover = [false; 2];
        self.status_ui.step_motion = [ScalarMotion::default(); 2];
        self.status_ui.slider_motion.reset();
    }

    fn toggle_status(&mut self, panel: Panel, window: &mut Window, cx: &mut Context<Self>) {
        let close = self.status_ui.open == Some(panel);
        self.close_status(cx);
        if close {
            window.focus(&self.status_ui.triggers[panel.index()], cx);
        } else {
            if panel == Panel::Stats {
                if let Some(document) = self.document() { document.update(cx, |host, cx| host.retry_stats(cx)); }
            }
            self.status_ui.open = Some(panel);
            self.status_ui.opened = Instant::now();
            self.status_ui.generation = self.status_ui.generation.wrapping_add(1);
            self.status_ui.selected = if panel == Panel::Lint { 0 } else { METRICS.iter().position(|m| m.0 == cx.global::<Settings>().stats_metric).unwrap_or(1) };
            self.status_ui.keyboard_selection = false;
            window.focus(&self.status_ui.focus, cx);
        }
        cx.notify();
    }

    pub(super) fn set_status_zoom(&mut self, percent: i64, persist: bool, cx: &mut Context<Self>) {
        let percent = percent.clamp(80, 160);
        let current = (cx.global::<Settings>().zoom * 100.0).round() as i64;
        if percent != current {
            if let Some(document) = self.document() {
                document.update(cx, |host, cx| host.prepare_zoom(None, cx));
            }
        }
        Settings::set_with(cx, "zoomPercent", serde_json::json!(percent), persist);
        cx.notify();
    }

    fn choose_status_metric(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        Settings::set(cx, "writingStatsMetric", serde_json::json!(METRICS[index].1));
        self.close_status(cx);
        window.focus(&self.status_ui.triggers[Panel::Stats.index()], cx);
        cx.notify();
    }

    pub(super) fn toggle_editing_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.document() else { return; };
        let locked = !document.read(cx).editing_locked();
        if locked {
            let target = document.downgrade();
            if !self.prepare_document_transition(&document, false, window, cx, move |workspace, window, cx| {
                if let Some(document) = target.upgrade() {
                    workspace.set_document_editing_locked(&document, true, window, cx);
                }
            }) {
                return;
            }
        }
        self.set_document_editing_locked(&document, locked, window, cx);
    }

    fn set_document_editing_locked(&mut self, document: &Entity<DocumentHost>, locked: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.document().as_ref() != Some(document) { return; }
        if let Err(error) = document.update(cx, |host, cx| host.set_editing_locked(locked, cx)) {
            self.failure_notice = Some(ToolbarLocale::current(cx).error(&error).into());
            cx.notify();
            return;
        }
        self.close_status(cx);
        if locked {
            self.popover = None;
            self.toolbar_popup = None;
            self.cancel_outline_drag(cx);
            if let Some(search) = &mut self.search {
                search.show_replace = false;
            }
        }
        window.focus(&document.focus_handle(cx), cx);
        cx.notify();
    }

    fn cloud_path(&self, cx: &App) -> Option<PathBuf> {
        self.document()
            .and_then(|doc| doc.read(cx).path())
            .and_then(|p| crate::webdav::workspace_for(&p))
            .or_else(|| {
                self.tree
                    .as_ref()
                    .and_then(|t| crate::webdav::workspace_for(&t.root))
            })
    }
    pub(super) fn update_sync_indicator(&mut self, foreground: bool, cx: &mut Context<Self>) {
        let current = self.cloud_path(cx).and_then(|path| {
            let state = if foreground {
                crate::webdav::offline::poll(&path)
            } else {
                crate::webdav::offline::status(&path)
            };
            state.map(|progress| (path, progress))
        });
        if self.status_ui.cloud != current {
            let finished = self.status_ui.cloud.as_ref().is_some_and(|(_, p)| p.busy)
                && current.as_ref().is_some_and(|(_, p)| !p.busy);
            self.status_ui.cloud = current;
            if finished {
                self.refresh_tree(cx);
            }
            cx.notify();
        }
    }
    fn toggle_cloud_details(&mut self, cx: &mut Context<Self>) {
        self.status_ui.cloud_open = !self.status_ui.cloud_open;
        if !self.status_ui.cloud_open
            && let Some((root, state)) = &self.status_ui.cloud
            && let Some(copy) = state.conflict.clone()
        {
            let root = root.clone();
            cx.background_executor()
                .spawn(async move {
                    if let Err(e) = crate::webdav::offline::reviewed(&root, &copy) {
                        crate::app_logger::warn("WebDAV", &e.to_string());
                    }
                })
                .detach();
        }
        cx.notify();
    }
    fn sync_control(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let path = self.cloud_path(cx)?;
        let state = crate::webdav::offline::status(&path).unwrap_or_else(|| {
            crate::webdav::offline::Progress {
                busy: true,
                ..Default::default()
            }
        });
        let locale = ToolbarLocale::current(cx);
        let title = locale.app_text(if state.busy {
            "dav.syncing"
        } else if state.offline {
            "dav.offline"
        } else if state.error.is_some() {
            "dav.syncError"
        } else if state.conflict.is_some() {
            "dav.conflicts"
        } else if state.pending > 0 {
            "dav.uploadPending"
        } else {
            "dav.synced"
        });
        let focus = self.status_ui.cloud_focus.clone();
        let mut control = div()
            .id("cloud-sync-control")
            .size(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .cursor_pointer()
            .hover(|s| s.bg(theme.hover))
            .role(gpui::Role::Button)
            .aria_label(title)
            .track_focus(&focus)
            .tab_index(0)
            .focus_visible(|style| style.border_color(theme.accent))
            .tooltip(tooltip(title))
            .on_click(cx.listener(|workspace, _, _, cx| {
                workspace.toggle_cloud_details(cx);
            }))
            .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    workspace.toggle_cloud_details(cx);
                    cx.stop_propagation();
                }
            }));
        if state.busy && state.total > 0 {
            let ratio = (state.done as f32 / state.total as f32).clamp(0., 1.);
            let color = theme.accent;
            let track = theme.border;
            control = control.child(
                gpui::canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        for (fraction, ink) in [(1., track), (ratio, color)] {
                            let mut ring = gpui::PathBuilder::stroke(px(1.7));
                            for i in 0..=32 {
                                let angle =
                                    (i as f32 / 32. * fraction - 0.25) * std::f32::consts::TAU;
                                let p = point(
                                    bounds.center().x + px(angle.cos() * 6.),
                                    bounds.center().y + px(angle.sin() * 6.),
                                );
                                if i == 0 {
                                    ring.move_to(p);
                                } else {
                                    ring.line_to(p);
                                }
                            }
                            if let Ok(path) = ring.build() {
                                window.paint_path(path, ink);
                            }
                        }
                    },
                )
                .size(px(16.)),
            );
        } else if state.busy {
            control = control.child(super::explorer_ui::tree_spinner(
                "cloud-loading",
                theme.accent,
                self.explorer.reduce_motion,
            ));
        } else {
            let badge = if state.offline {
                IconName::Minus
            } else if state.error.is_some() || state.conflict.is_some() {
                IconName::AlertTriangle
            } else if state.pending > 0 {
                IconName::Clock3
            } else {
                IconName::Check
            };
            control = control.child(
                div()
                    .relative()
                    .size(px(18.))
                    .child(icon(IconName::Cloud, 15., theme.muted))
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .right_0()
                            .rounded_full()
                            .bg(theme.surface)
                            .child(icon(
                                badge,
                                9.,
                                if state.error.is_some() && !state.offline {
                                    theme.warning
                                } else {
                                    theme.muted
                                },
                            )),
                    ),
            );
        }
        let pane = self.status_ui.cloud_open.then(|| {
            let description = state
                .error
                .clone()
                .or_else(|| {
                    state
                        .conflict
                        .as_ref()
                        .map(|p| format!("{} · {p}", locale.app_text("dav.conflicts")))
                })
                .unwrap_or_else(|| title.to_owned());
            let count = if state.total > 0 {
                format!("{} / {}", state.done, state.total)
            } else if state.pending > 0 {
                format!("{} · {}", locale.app_text("dav.syncing"), state.pending)
            } else {
                String::new()
            };
            div()
                .id("cloud-sync-details")
                .occlude()
                .absolute()
                .bottom(px(36.))
                .right_0()
                .w(px(238.))
                .p(px(10.))
                .flex()
                .flex_col()
                .gap(px(7.))
                .bg(theme.surface)
                .border_1()
                .border_color(theme.border)
                .rounded(px(8.))
                .shadow_lg()
                .text_sm()
                .child(description)
                .when(!count.is_empty(), |el| el.child(count))
                .child(
                    button(
                        "cloud-sync-now",
                        locale.app_text("dav.syncNow"),
                        Some(IconName::RefreshCw),
                        ButtonKind::Secondary,
                        theme,
                    )
                    .on_click(cx.listener(move |_, _, _, cx| {
                        crate::webdav::offline::sync_now(&path);
                        cx.notify();
                    })),
                )
                .on_mouse_down_out(cx.listener(|w, _, _, cx| {
                    w.status_ui.cloud_open = false;
                    cx.notify();
                }))
        });
        Some(
            div()
                .relative()
                .child(control)
                .children(pane)
                .into_any_element(),
        )
    }

    pub(super) fn render_status_controls(&mut self, opacity: f32, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let doc = self.document();
        if let Some(document) = &doc { document.update(cx, |host, cx| { host.sync_stats_visibility(cx); host.sync_lint(cx); }); }
        let document = doc.as_ref().map(|doc| doc.entity_id());
        let settings = cx.global::<Settings>();
        let zoom_visible = settings.zoom_control_visible;
        let stats_visible = settings.stats_visible;
        let lint_visible = settings.lint_indicator_visible;
        let edit_lock_visible = settings.edit_lock_button_visible;
        let panels = [zoom_visible, stats_visible, lint_visible];
        let locale = ToolbarLocale::current(cx);
        let language = locale.text("status_stats");
        let context_changed = document != self.status_ui.document || language != self.status_ui.locale;
        let panel_hidden = self.status_ui.open.is_some_and(|panel| !panels[panel.index()]);
        let dismiss_panel = context_changed || panel_hidden;
        let focus_lost = (dismiss_panel && self.status_ui.focus.contains_focused(window, cx))
            || self.status_ui.triggers.iter().zip(panels).any(|(focus, visible)| (context_changed || !visible) && focus.is_focused(window))
            || ((!edit_lock_visible || document.is_none()) && self.status_ui.edit_lock_focus.is_focused(window));
        if dismiss_panel {
            self.close_status(cx);
            self.status_ui.document = document;
            self.status_ui.locale = language;
            self.status_ui.hover = [false; 3];
            self.status_ui.motion = [ScalarMotion::default(); 3];
            self.status_ui.last_zoom = None;
            self.status_ui.pulse = None;
            self.status_ui.stats = StatsTransition::default();
            for anchor in &self.status_ui.anchors { anchor.set(None); }
        }
        if focus_lost {
            if let Some(document) = &doc { window.focus(&document.focus_handle(cx), cx); }
            else { window.focus(&self.focus, cx); }
        }
        // 浮标延迟到独立绘制层，透明度和退场期间的点击遮挡都要在这一层内生效。
        let hiding = cx.global::<Settings>().focus_mode;
        let draw = |controls: Div| gpui::deferred(controls.opacity(opacity)
            .when(hiding, |row| row.child(div().absolute().inset_0().occlude())))
            .with_priority(3).into_any_element();
        let cloud = self.sync_control(theme, cx);
        let has_cloud = cloud.is_some();
        let Some(doc) = doc else {
            self.status_ui.controls_bounds.set(None);
            return cloud.map(|cloud| draw(div().absolute().right(px(16.)).bottom(px(14.)).child(cloud)));
        };
        let reduced = self.explorer.reduce_motion;
        for (index, visible) in panels.into_iter().enumerate() {
            if visible {
                let active = self.status_ui.hover[index] || self.status_ui.open.is_some_and(|panel| panel.index() == index);
                self.status_ui.motion[index].set(active, reduced, Duration::from_millis(140));
            } else {
                self.status_ui.anchors[index].set(None);
                self.status_ui.hover[index] = false;
                self.status_ui.motion[index].reset();
            }
        }
        if !zoom_visible {
            self.status_ui.last_zoom = None;
            self.status_ui.pulse = None;
        }
        if !stats_visible { self.status_ui.stats = StatsTransition::default(); }
        let edit_lock = edit_lock_visible.then(|| self.edit_lock_button(doc.read(cx).editing_locked(), theme, cx));
        let settings = cx.global::<Settings>();
        let track_controls = self.search.is_some() || (settings.right_outline_open && settings.document_navigation_layout == DocumentNavigationLayout::RightOutline);
        let controls = div().absolute().right(px(16.0)).bottom(px(14.0)).flex().items_center().gap(px(8.0)).children(cloud)
            .when(track_controls, |controls| {
                let measured = self.status_ui.controls_bounds.clone();
                let workspace = cx.entity().downgrade();
                controls.on_children_prepainted(move |children, window, _| {
                    // 只报告常驻按钮的实际范围，供搜索和大纲浮层避让。
                    let bounds = children.iter().copied().filter(|bounds| !bounds.is_empty())
                        .reduce(|row, button| row.union(&button));
                    if measured.replace(bounds) != bounds {
                        let workspace = workspace.clone();
                        window.on_next_frame(move |_, cx| {
                            let _ = workspace.update(cx, |workspace, cx| {
                                if workspace.search.is_some() || workspace.outline_visible(cx) { cx.notify(); }
                            });
                        });
                    }
                })
            });
        if !track_controls || (!zoom_visible && !stats_visible && !lint_visible && !edit_lock_visible && !has_cloud) {
            self.status_ui.controls_bounds.set(None);
        }
        if !zoom_visible && !stats_visible && !lint_visible {
            return (has_cloud || edit_lock.is_some()).then(|| draw(controls.children(edit_lock)));
        }
        let settings = cx.global::<Settings>();
        let percent = (settings.zoom * 100.0).round() as i64;
        let metric = METRICS.iter().position(|m| m.0 == settings.stats_metric).unwrap_or(1);
        let stats_label = stats_visible.then(|| {
            let host = doc.read(cx);
            let metric_value = |stats: &crate::text_document::DocumentStats| [stats.lines, stats.words, stats.visible_chars, stats.chars][metric];
            let value = host.stats().map(metric_value);
            self.status_ui.stats.update(metric, value, host.stats_are_selected(), reduced);
            format!("{}{}", value.map(|value| value.to_string()).unwrap_or_else(|| "—".into()), locale.text(METRICS[metric].3))
        });
        if zoom_visible && self.status_ui.last_zoom.is_some_and(|previous| previous != percent) {
            self.status_ui.pulse = Some(Instant::now());
        }
        self.status_ui.last_zoom = zoom_visible.then_some(percent);
        let mut scale = 1.0;
        if let Some(started) = self.status_ui.pulse {
            let progress = (started.elapsed().as_secs_f32() / if reduced { 0.08 } else { 0.12 }).min(1.0);
            if progress >= 1.0 { self.status_ui.pulse = None; }
            else {
                let t = progress - 1.0;
                let eased = 1.0 + 2.70158 * t * t * t + 1.70158 * t * t;
                let amount = if reduced { 0.02 } else { 0.06 };
                scale = 1.0 - amount + amount * eased;
            }
        }
        for index in 0..2 {
            let enabled = zoom_visible && if index == 0 { percent > 80 } else { percent < 160 };
            self.status_ui.step_motion[index].set(enabled && self.status_ui.step_hover[index], reduced, Duration::from_millis(120));
        }
        for index in 0..4 {
            self.status_ui.metric_motion[index].set(self.status_ui.open == Some(Panel::Stats)
                && (metric == index || self.status_ui.metric_hover[index]), reduced, Duration::from_millis(140));
        }
        self.status_ui.slider_motion.set(self.status_ui.slider_hover, reduced, Duration::from_millis(120));
        let animate = self.status_ui.motion.iter().any(ScalarMotion::running)
            || self.status_ui.metric_motion.iter().any(ScalarMotion::running)
            || self.status_ui.step_motion.iter().any(ScalarMotion::running)
            || self.status_ui.slider_motion.running()
            || self.status_ui.pulse.is_some()
            || self.status_ui.stats.outgoing.is_some()
            || (!reduced && self.status_ui.open.is_some() && self.status_ui.opened.elapsed() < Duration::from_millis(140));
        let controls = controls.children(animate.then(motion::theme_frame))
            .when(zoom_visible, |controls| controls.child(self.status_trigger(Panel::Zoom, format!("{percent}%"), scale, theme, cx)))
            .children(stats_label.map(|label| self.status_trigger(Panel::Stats, label, 1.0, theme, cx)))
            .when(lint_visible, |controls| controls.child(self.status_trigger(Panel::Lint, self.lint_label(cx), 1.0, theme, cx)))
            .children(edit_lock);
        Some(draw(controls))
    }

    fn edit_lock_button(&self, locked: bool, theme: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let locale = ToolbarLocale::current(cx);
        let title = locale.app_text(if locked { "documentLock.unlock" } else { "documentLock.lock" });
        let shortcut = crate::ui::shortcuts::current("toggle-edit-lock", cx);
        let icon = if locked { IconName::Lock } else { IconName::LockOpen };
        small_icon_button("status-edit-lock", icon, locked, theme)
            .size(px(28.0)).rounded(px(8.0)).border_1().border_color(theme.border.opacity(0.82))
            .when(!locked, |button| button.bg(motion::color(theme.surface, theme.rail_bg, 0.06)))
            .shadow(vec![shadow(theme, 0.0, false)])
            .role(gpui::Role::Button).aria_label(title)
            .track_focus(&self.status_ui.edit_lock_focus).tab_index(0)
            .focus_visible(|style| style.border_color(theme.accent))
            .tooltip(tooltip(format!("{title} ({shortcut})")))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|workspace, _, window, cx| {
                workspace.toggle_editing_lock(window, cx);
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    if !event.is_held { workspace.toggle_editing_lock(window, cx); }
                    cx.stop_propagation();
                }
            }))
    }

    fn status_trigger(&self, panel: Panel, label: String, scale: f32, theme: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let index = panel.index();
        let hover = self.status_ui.motion[index].value();
        let locale = ToolbarLocale::current(cx);
        let title = if panel == Panel::Lint { markdown_lint::text(locale, "title") }
            else { locale.text(if index == 0 { "status_zoom" } else { "status_word_count" }) };
        let mono = crate::theme::font_for(crate::theme::Family::Mono, false, false).family;
        let bounds = self.status_ui.anchors[index].clone();
        let background = motion::color(motion::color(theme.surface, theme.rail_bg, 0.06), theme.surface, hover);
        let border = motion::color(theme.border.opacity(0.82), motion::color(theme.border, theme.accent, 0.3), hover);
        let unit = locale.text(METRICS[self.status_ui.stats.metric.unwrap_or(1)].3);
        let content = if panel == Panel::Stats { self.status_ui.stats.render(label.clone(), unit) }
            else { div().child(label.clone()) };
        // 外层保留稳定命中区域，内层缩放不会挤动相邻按钮或重新定位弹层。
        div().id(("status-trigger", index)).relative()
            .when(panel != Panel::Stats, |button| button.min_w(px(if panel == Panel::Zoom { 52.0 } else { 58.0 })))
            .role(gpui::Role::Button).aria_label(title)
            .aria_expanded(self.status_ui.open == Some(panel))
            .h(px(28.0)).px(px(10.0)).flex_none().rounded(px(8.0)).cursor_pointer()
            .font_family(mono).font_weight(FontWeight::MEDIUM).text_size(px(13.0))
            .track_focus(&self.status_ui.triggers[index]).tab_index(0)
            .focus_visible(|style| style.shadow(vec![BoxShadow { inset: false,
                color: theme.accent.opacity(0.45), offset: point(px(0.0), px(0.0)),
                blur_radius: px(0.0), spread_radius: px(3.0) }]))
            .tooltip(tooltip(title))
            .child(div().opacity(0.0).whitespace_nowrap().child(label))
            .child(div().absolute().top_0().left_0().size_full().flex().items_center().justify_center()
                .child(div().relative().top(px(if self.explorer.reduce_motion { 0.0 } else { -hover }))
                    .w(relative(scale)).h(px(28.0 * scale)).flex().items_center().justify_center()
                    .rounded(px(8.0 * scale)).border_1().border_color(border).bg(background)
                    .shadow(vec![shadow(theme, hover, false)]).text_size(px(13.0 * scale))
                    .text_color(motion::color(theme.heading, theme.fg, hover)).whitespace_nowrap().child(content)))
            .child(gpui::canvas(move |value, _, _| { bounds.set(Some(value)); }, |_, _, _, _| {})
                .absolute().top_0().left_0().size_full())
            .on_hover(cx.listener(move |workspace, hovered, _, cx| {
                workspace.status_ui.hover[index] = *hovered; cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |workspace, _, window, cx| {
                workspace.toggle_status(panel, window, cx); cx.stop_propagation();
            }))
            .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | "up" | "down") {
                    workspace.toggle_status(panel, window, cx); cx.stop_propagation();
                }
            }))
    }

    pub(super) fn render_status_popup(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let kind = self.status_ui.open?;
        if kind == Panel::Lint { return self.render_lint_popup(theme, cx); }
        let locale = ToolbarLocale::current(cx);
        let reduced = self.explorer.reduce_motion;
        let progress = if reduced { 1.0 } else { (self.status_ui.opened.elapsed().as_secs_f32() / 0.14).min(1.0) };
        let scale = 0.98 + 0.02 * (1.0 - (1.0 - progress).powi(3));
        let sp = |value| px(value * scale);
        let mut panel = div().id("status-popup").track_focus(&self.status_ui.focus)
            .role(gpui::Role::Dialog).aria_label(locale.text(if kind == Panel::Zoom { "status_zoom" } else { "status_stats" }))
            .w(sp(if kind == Panel::Zoom { 180.0 } else { 148.0 })).flex().flex_col()
            .rounded(sp(8.0)).border_1().border_color(theme.border.opacity(0.82))
            .bg(motion::color(theme.surface, theme.rail_bg, 0.03))
            .shadow(vec![shadow(theme, 0.0, true)]).text_color(theme.fg).text_size(sp(13.0)).occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|workspace, event: &gpui::MouseDownEvent, window, cx| {
                if !workspace.status_ui.dragging && !workspace.status_ui.anchors.iter()
                    .any(|anchor| anchor.get().is_some_and(|bounds| bounds.contains(&event.position))) {
                    let restore_focus = workspace.status_ui.focus.contains_focused(window, cx);
                    workspace.close_status(cx);
                    if restore_focus && let Some(document) = workspace.document() {
                        window.focus(&document.focus_handle(cx), cx);
                    }
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => {
                        workspace.close_status(cx);
                        window.focus(&workspace.status_ui.triggers[kind.index()], cx);
                    }
                    "up" | "down" if kind == Panel::Stats => {
                        workspace.status_ui.selected = (workspace.status_ui.selected + if event.keystroke.key == "up" { 3 } else { 1 }) % 4;
                        workspace.status_ui.keyboard_selection = true;
                    }
                    "enter" | "space" if kind == Panel::Stats => {
                        workspace.choose_status_metric(workspace.status_ui.selected, window, cx);
                    }
                    "left" | "right" | "up" | "down" | "home" | "end" if kind == Panel::Zoom => {
                        let current = (cx.global::<Settings>().zoom * 100.0).round() as i64;
                        let next = match event.keystroke.key.as_str() {
                            "left" | "down" => current - 5, "right" | "up" => current + 5,
                            "home" => 80, _ => 160,
                        };
                        workspace.set_status_zoom(next, true, cx);
                    }
                    _ => return,
                }
                cx.stop_propagation(); cx.notify();
            }));
        if kind == Panel::Zoom {
            let value = (cx.global::<Settings>().zoom * 100.0).round() as i64;
            let slider_width = 154.0 * scale;
            let slider_fraction = |percent: i64| (percent - 80) as f32 / 80.0;
            let track_width = (slider_width - 2.0 * STATUS_SLIDER_THUMB_RADIUS).max(1.0);
            let reset_center = STATUS_SLIDER_THUMB_RADIUS + track_width * slider_fraction(100);
            let reset_width = 44.0 * scale;
            let reset_title = format!("{} (100%)", locale.app_text("menu.zoomReset"));
            let reset_marker = div().id("status-zoom-reset")
                .ml(px(reset_center - reset_width / 2.0))
                .w(px(reset_width)).h(sp(22.0))
                .flex().items_center().justify_center()
                .rounded(sp(5.0)).border_1().border_color(theme.border.opacity(0.7))
                .text_size(sp(11.0)).font_weight(FontWeight::MEDIUM).text_color(theme.heading)
                .role(gpui::Role::Button).aria_label(reset_title.clone())
                .tab_index(0).cursor_pointer().tooltip(tooltip(reset_title))
                .hover(|style| style.bg(theme.accent.opacity(0.10)))
                .focus_visible(|style| style.border_color(theme.accent))
                .child("100%")
                .on_click(cx.listener(|workspace, _, _, cx| {
                    workspace.zoom(0.0, cx);
                    cx.stop_propagation();
                }));
            let weak = cx.entity().downgrade();
            let on_change = Rc::new(move |fraction: f32, dragging: bool, _: &mut Window, cx: &mut App| {
                let percent = 80 + (fraction * 16.0).round() as i64 * 5;
                let _ = weak.update(cx, |workspace, cx| {
                    // 关闭后到达的旧鼠标回调不重新创建拖动状态。
                    if workspace.status_ui.open != Some(Panel::Zoom) { return; }
                    workspace.status_ui.dragging = dragging;
                    workspace.set_status_zoom(percent, !dragging, cx);
                });
            });
            panel = panel.child(div().flex().flex_none().items_center().justify_between().px(sp(12.0)).py(sp(10.0))
                .border_b_1().border_color(theme.border)
                .child(self.status_zoom_step(-5, value > 80, scale, theme, cx))
                .child(div().text_size(sp(14.0)).font_weight(FontWeight::SEMIBOLD).text_color(theme.heading)
                    .font_family(crate::theme::font_for(crate::theme::Family::Mono, true, false).family).child(format!("{value}%")))
                .child(self.status_zoom_step(5, value < 160, scale, theme, cx)))
                .child(div().p(sp(12.0)).flex_none().flex().flex_col().items_start().gap(sp(2.0))
                    .child(status_slider("status-zoom-slider", slider_fraction(value),
                        self.status_ui.dragging, slider_width, theme, on_change, self.status_ui.slider_motion.value())
                        .role(gpui::Role::Slider).aria_label(locale.text("status_zoom"))
                        .aria_numeric_value(value as f64).aria_min_numeric_value(80.0).aria_max_numeric_value(160.0).aria_numeric_value_step(5.0)
                        .tab_index(0).tooltip(tooltip(locale.text("status_zoom")))
                        .focus_visible(|style| style.bg(theme.accent.opacity(0.07)))
                        .on_hover(cx.listener(|workspace, hovered, _, cx| {
                            workspace.status_ui.slider_hover = *hovered; cx.notify();
                        })))
                    .child(reset_marker));
        } else {
            let document = self.document()?;
            let stats = document.read(cx).stats().cloned();
            let active = cx.global::<Settings>().stats_metric;
            panel = panel.child(div().flex_none().pt(sp(11.0)).pb(sp(9.0)).px(sp(12.0))
                .border_b_1().border_color(theme.border).text_size(sp(14.0)).font_weight(FontWeight::SEMIBOLD)
                .child(locale.text("status_stats")));
            if cx.global::<Settings>().reading_time {
                if let Some(stats) = &stats {
                    panel = panel.child(div().flex_none().mx(sp(6.0)).mt(sp(6.0)).py(sp(7.0)).px(sp(8.0))
                        .border_1().border_color(theme.border).rounded(sp(4.0)).bg(theme.accent.opacity(0.07))
                        .text_color(theme.muted).child(locale.text("status_reading").replace("{minutes}", &stats.reading_minutes.to_string())));
                }
            }
            let mut options = div().flex().flex_col().gap(sp(2.0)).p(sp(6.0));
            for (index, (metric, _, label, _)) in METRICS.iter().enumerate() {
                let value = stats.as_ref().map(|s| [s.lines, s.words, s.visible_chars, s.chars][index].to_string()).unwrap_or_else(|| "—".into());
                options = options.child(div().id(("status-metric", index)).tab_index(0)
                    .role(gpui::Role::Button).aria_label(locale.text(label)).aria_selected(*metric == active)
                    .flex_none().min_h(sp(30.0)).px(sp(8.0)).flex().items_center().justify_between().gap(sp(10.0))
                    .rounded(sp(8.0)).cursor_pointer().text_color(theme.muted)
                    .bg(theme.accent.opacity(0.07 * self.status_ui.metric_motion[index].value()))
                    .when(self.status_ui.keyboard_selection && self.status_ui.selected == index,
                        |el| el.bg(theme.accent.opacity(0.12)))
                    .focus_visible(|style| style.bg(theme.accent.opacity(0.12)))
                    .child(div().min_w_0().text_ellipsis().child(locale.text(label)))
                    .child(div().text_size(sp(14.0)).font_weight(FontWeight::SEMIBOLD).text_color(theme.heading)
                        .font_family(crate::theme::font_for(crate::theme::Family::Mono, true, false).family).child(value))
                    .on_click(cx.listener(move |workspace, _, window, cx| workspace.choose_status_metric(index, window, cx)))
                    .on_hover(cx.listener(move |workspace, hovered, _, cx| {
                        workspace.status_ui.metric_hover[index] = *hovered; cx.notify();
                    }))
                    .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            workspace.choose_status_metric(index, window, cx); cx.stop_propagation();
                        }
                    })));
            }
            panel = panel.child(options);
        }
        let anchor = PopupAnchor::Tracked(self.status_ui.anchors[kind.index()].clone(), point(px(16.0), px(14.0)));
        Some(gpui::deferred(status_popup(("status-popup-open", self.status_ui.generation), anchor, panel, reduced))
            .with_priority(6).into_any_element())
    }

    fn status_zoom_step(&self, delta: i64, enabled: bool, scale: f32, theme: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let locale = ToolbarLocale::current(cx);
        let index = usize::from(delta > 0);
        let hover = self.status_ui.step_motion[index].value();
        div().id(if delta < 0 { "status-zoom-out" } else { "status-zoom-in" })
            .role(gpui::Role::Button).aria_label(locale.text(if delta < 0 { "status_zoom_out" } else { "status_zoom_in" }))
            .size(px(28.0 * scale)).flex_none().flex().items_center().justify_center()
            .rounded(px(8.0 * scale)).border_1()
            .border_color(motion::color(theme.border.opacity(0.7), motion::color(theme.border, theme.accent, 0.35), hover))
            .bg(motion::color(theme.surface, theme.rail_bg, 0.1 * (1.0 - hover)))
            .text_color(motion::color(theme.heading, theme.fg, hover))
            .text_size(px(16.0 * scale)).font_weight(FontWeight::MEDIUM)
            .when(enabled, |el| el.tab_index(0).cursor_pointer())
            .when(!enabled, |el| el.opacity(0.35).cursor(gpui::CursorStyle::OperationNotAllowed))
            .focus_visible(|style| style.border_color(theme.accent))
            .tooltip(tooltip(locale.text(if delta < 0 { "status_zoom_out" } else { "status_zoom_in" })))
            .child(if delta < 0 { "−" } else { "+" })
            .on_hover(cx.listener(move |workspace, hovered, _, cx| {
                workspace.status_ui.step_hover[index] = *hovered; cx.notify();
            }))
            .on_click(cx.listener(move |workspace, _, _, cx| {
                if enabled { workspace.zoom(delta as f32 / 100.0, cx); }
            }))
            .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, _, cx| {
                if enabled && matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    workspace.zoom(delta as f32 / 100.0, cx); cx.stop_propagation();
                }
            }))
    }
}
