//! 右下角更新提醒。仅显示期间持有发布元数据、焦点句柄和可取消的 12 秒计时。
use super::*;
use crate::{
    theme::Theme,
    ui::{
        components::{floating_card, icon, tooltip},
        dialogs::{compact::{dialog_px, scaled}, mnemonic_key, mnemonic_label},
        motion, popup::reduced_motion,
    },
};
use gpui::{Animation, AnimationExt, Context, FocusHandle, KeyDownEvent, Render, div, prelude::*, px};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use unicode_segmentation::UnicodeSegmentation;

enum Content {
    Available(Release),
    Result { version: String, message: UiMessage },
}

impl Content {
    fn title(&self, locale: ToolbarLocale) -> String {
        match self {
            Self::Available(release) => ToolbarLocale::format_template(
                locale.text("softwareUpdateReleaseTitle"),
                &[("version", release.tag_name.trim_start_matches('v'))],
            ),
            Self::Result { version, message } => {
                let message = message.render(locale);
                // 安装成功的文案已包含版本号，下载结果才需要补上。
                if message.contains(version.as_str()) { message } else { format!("{version}  ·  {message}") }
            }
        }
    }
}

// 只取首条发布亮点，详情仍使用原始 Markdown。保留代码和链接文字，去掉格式与链接地址。
pub(super) fn notice_summary(body: &str) -> String {
    let mut events = Parser::new(update_summary(body)).take(8192);
    if !events.any(|event| matches!(event, Event::Start(Tag::Item))) {
        return String::new();
    }
    let mut plain = String::new();
    for event in events {
        match event {
            Event::Text(text) | Event::Code(text) => plain.push_str(&text),
            Event::End(TagEnd::Item | TagEnd::Paragraph) | Event::Start(Tag::List(_))
            | Event::SoftBreak | Event::HardBreak => break,
            _ => {}
        }
    }
    let sentence = plain.unicode_sentences().next().unwrap_or_default().trim();
    // 新版发布说明采用「标题｜说明」，只摘取标题后的第一小句。
    let summary = if let Some((topic, detail)) = sentence.split_once('｜') {
        let detail = detail.trim();
        match detail.split_once('，') {
            Some((first, _)) => format!("{}：{}。", topic.trim(), first.trim()),
            None => format!("{}：{detail}", topic.trim()),
        }
    } else {
        sentence.to_owned()
    };
    match summary.char_indices().nth(85) {
        Some((end, _)) => format!("{}…", summary[..end].trim_end()),
        None => summary,
    }
}

pub(super) struct UpdateNotice {
    content: Option<Content>,
    summary: String,
    controls: [FocusHandle; 3],
    focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    hovered: bool,
    focused: bool,
    timer: Option<Task<()>>,
}

const CLOSE: usize = 0;
const SECONDARY: usize = 1;
const VIEW: usize = 2;

impl UpdateNotice {
    // 键盘顺序跟随视觉顺序。D 仍跳过当前版本，L 和 Esc 仅关闭本次提醒。
    fn mnemonics(&self) -> [char; 3] {
        match self.content {
            Some(Content::Available(_)) => ['l', 'd', 'v'],
            _ => ['d', 'l', 'v'],
        }
    }

    pub(super) fn new(release: Release, cx: &mut Context<Self>) -> Self {
        let summary = notice_summary(release.body.as_deref().unwrap_or_default());
        Self::with_content(Content::Available(release), summary, cx)
    }

    pub(super) fn result(version: String, message: UiMessage, cx: &mut Context<Self>) -> Self {
        Self::with_content(Content::Result { version, message }, String::new(), cx)
    }

    fn with_content(content: Content, summary: String, cx: &mut Context<Self>) -> Self {
        let mut notice = Self {
            content: Some(content), summary, controls: std::array::from_fn(|_| cx.focus_handle()),
            focus: cx.focus_handle(), return_focus: None, hovered: false, focused: false, timer: None,
        };
        notice.schedule(cx);
        notice
    }

    fn schedule(&mut self, cx: &mut Context<Self>) {
        self.timer = None;
        if self.hovered || self.focused { return; }
        self.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(12)).await;
            let _ = this.update(cx, |notice, cx| {
                if notice.hovered || notice.focused { return; }
                if cx.try_global::<Updates>().and_then(|state| state.notice.as_ref())
                    .is_some_and(|(_, view)| *view == cx.entity())
                {
                    cx.global_mut::<Updates>().notice = None;
                    cx.refresh_windows();
                }
            });
        }));
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_prompt() { return; }
        let Some(content) = self.content.take() else { return; };
        self.timer = None;
        if let Some(focus) = self.return_focus.take() { window.focus(&focus, cx); }
        cx.global_mut::<Updates>().notice = None;
        match (content, index) {
            (Content::Available(release), SECONDARY) => {
                let version = release.tag_name.trim_start_matches('v');
                Settings::set(cx, "softwareUpdateDismissedVersion", serde_json::json!(version));
            }
            (Content::Available(release), VIEW) => show_release(release, false, window, cx),
            (Content::Result { .. }, VIEW) => action(window, cx),
            _ => {}
        }
        cx.refresh_windows();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.controls.iter().position(|focus| focus.is_focused(window));
        match (event.keystroke.key.as_str(), focused) {
            ("enter" | "space", Some(index)) => self.activate(index, window, cx),
            ("escape", _) => self.activate(CLOSE, window, cx),
            ("tab", index) => {
                let backwards = event.keystroke.modifiers.shift;
                let next = match index {
                    None => Some(if backwards { VIEW } else { CLOSE }),
                    Some(i) if backwards => i.checked_sub(1),
                    Some(i) => (i < VIEW).then_some(i + 1),
                };
                if let Some(i) = next {
                    window.focus(&self.controls[i], cx);
                } else if let Some(focus) = &self.return_focus {
                    window.focus(focus, cx);
                } else {
                    window.focus_next(cx);
                }
                cx.notify();
                window.refresh();
            }
            _ => {
                let Some(index) = mnemonic_key(event)
                    .and_then(|key| self.mnemonics().iter().position(|&mnemonic| mnemonic == key))
                else { return; };
                self.activate(index, window, cx);
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn button(
        &self, index: usize, label: &'static str, theme: &Theme, window: &Window, cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let primary = index == VIEW;
        let color = if primary { theme.accent } else { theme.muted };
        let hover = if primary { motion::color(theme.surface, theme.accent, 0.07) } else { theme.rail_bg };
        let id = if index == CLOSE { "update-notice-close".into() } else { gpui::ElementId::from(("update-notice-action", index)) };
        div().id(id).track_focus(&self.controls[index]).tab_index(0)
            .h(dialog_px(28.)).px(dialog_px(7.)).rounded(dialog_px(5.)).flex_none().flex().items_center().justify_center()
            .gap(dialog_px(4.)).cursor_pointer().text_color(color).text_size(dialog_px(if primary { 13. } else { 12. }))
            .hover(move |style| style.bg(hover))
            .when(self.controls[index].is_focused(window) && window.last_input_was_keyboard(), |el| {
                el.relative().child(div().absolute().inset(dialog_px(-2.)).rounded(dialog_px(7.)).border_2().border_color(theme.accent))
            })
            .tooltip(tooltip(mnemonic_label(label, Some(self.mnemonics()[index]))))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |notice, _, window, cx| {
                window.focus(&notice.controls[index], cx);
            }))
            .on_click(cx.listener(move |notice, _, window, cx| {
                notice.activate(index, window, cx);
                cx.stop_propagation();
            }))
            .when(index == CLOSE, |el| el.w(dialog_px(28.)).px_0().child(icon(IconName::Close, scaled(15.), color)))
            .when(index != CLOSE, |el| el.child(label))
            .when(primary, |el| el.font_weight(gpui::FontWeight::MEDIUM).child(
                icon(IconName::ArrowUp, scaled(14.), color)
                    .with_transformation(gpui::Transformation::rotate(gpui::radians(std::f32::consts::FRAC_PI_2))),
            ))
    }
}

impl Render for UpdateNotice {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window) || self.controls.iter().any(|focus| focus.is_focused(window));
        if focused != self.focused {
            self.focused = focused;
            self.schedule(cx);
        }
        if !focused { self.return_focus = window.focused(cx); }
        let Some(content) = &self.content else { return div().into_any_element(); };
        let theme = Theme::ui(cx);
        let locale = ToolbarLocale::current(cx);
        let (close, secondary) = match content {
            Content::Available(_) => ("softwareUpdateNoticeClose", "softwareUpdateDismissVersion"),
            Content::Result { .. } => ("close", "softwareUpdateLater"),
        };
        let (right, bottom) = if window.viewport_size().width <= px(520.) { (14., 38.) } else { (22., 44.) };
        let notice = floating_card("software-update-notice", &theme)
            .track_focus(&self.focus).tab_index(0).tab_stop(false).occlude()
            .right(px(right)).bottom(px(bottom)).w(dialog_px(332.)).max_w((window.viewport_size().width - px(28.)).max(px(0.)))
            .px(dialog_px(9.)).pt(dialog_px(12.)).pb(dialog_px(10.))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|notice, _, window, cx| {
                if !notice.controls.iter().any(|control| control.is_focused(window)) {
                    if !notice.focus.is_focused(window) { notice.return_focus = window.focused(cx); }
                    window.focus(&notice.focus, cx);
                }
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(Self::key))
            .on_hover(cx.listener(|notice, hovered, _, cx| {
                notice.hovered = *hovered;
                notice.schedule(cx);
            }))
            .child(div().flex().items_center().gap(dialog_px(6.)).pl(dialog_px(7.))
                .child(div().flex_1().min_w_0().text_size(dialog_px(14.)).line_height(dialog_px(22.))
                    .font_weight(gpui::FontWeight::SEMIBOLD).text_color(theme.heading).child(content.title(locale)))
                .child(self.button(CLOSE, locale.text(close), &theme, window, cx)))
            .when(!self.summary.is_empty(), |el| el.child(
                div().mx(dialog_px(7.)).mt(dialog_px(3.)).text_size(dialog_px(13.)).line_height(dialog_px(21.)).text_color(theme.muted)
                    .line_clamp(2).text_ellipsis().child(self.summary.clone()),
            ))
            .child(div().mt(dialog_px(10.)).flex().flex_wrap().justify_between().gap(dialog_px(6.))
                .child(self.button(SECONDARY, locale.text(secondary), &theme, window, cx))
                .child(self.button(VIEW, locale.text("softwareUpdateViewDetails"), &theme, window, cx)));
        if reduced_motion(cx) { notice.into_any_element() } else {
            notice.with_animation("software-update-notice-enter", Animation::new(Duration::from_millis(220)).with_easing(motion::ease),
                move |el, delta| el.opacity(delta).bottom(px(bottom - 12. * (1. - delta)))).into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTES: &str = include_str!("../../../../.github/release-notes/v0.8.1.md");

    #[test]
    fn result_titles_keep_the_status_and_show_the_version_once() {
        let locale = ToolbarLocale::fallback();
        let title = |message| Content::Result { version: "v0.8.1".into(), message }.title(locale);
        assert_eq!(title(UiMessage::new("updates.readyNotice")), "v0.8.1  ·  更新已就绪，可以安装");
        assert_eq!(title(UiMessage::new("updates.downloadFailedNotice")), "v0.8.1  ·  更新下载失败");
        let installed = UiMessage::toolbar("softwareUpdateInstalledTitle").arg("version", "0.8.1");
        assert_eq!(title(installed), "Nomo 已更新至 v0.8.1");
    }

    #[test]
    fn release_highlight_is_short_and_keeps_the_full_notes_intact() {
        assert_eq!(notice_summary(NOTES), "精简模式：将标签页和顶栏按钮合并到一行。");
        assert!(update_summary(NOTES).contains("Ctrl+Alt+C"));
        let marked = "- 旧内容\n<!-- nomo-update-summary:start -->\n- **编辑**｜支持撤销。\n<!-- nomo-update-summary:end -->";
        assert_eq!(notice_summary(marked), "编辑：支持撤销。");
    }

    #[test]
    fn legacy_highlights_keep_inline_text_and_exclude_packages() {
        assert_eq!(notice_summary("- 支持 [C#](https://example.org) 和 `a_b`。下一句。\n- 第二项"), "支持 C# 和 a_b。");
        assert_eq!(notice_summary("## 安装包\n- setup.exe"), "");
        assert_eq!(notice_summary(&format!("* {}", "写".repeat(100))), format!("{}…", "写".repeat(85)));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn only_explicit_skip_suppresses_this_version() {
        // 跳过版本会写入设置，在隔离的子进程中验证，避免改动用户配置。
        if std::env::var_os("NOMO_NOTICE_TEST").is_none() {
            let dir = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env("NOMO_NOTICE_TEST", "1").env("NOMO_DATA_DIR", dir.path())
                .status().unwrap();
            assert!(status.success());
            return;
        }

        struct Host;
        impl Render for Host {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div().size_full().children(render_notice(window, cx))
            }
        }
        let mut app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(Theme::light());
            cx.set_global(Settings::default());
            Settings::set_with(cx, "interfaceLanguage", "zh-CN".into(), false);
            cx.set_global(motion::MotionPreference { reduced: true });
            cx.set_global(Updates::default());
            dialogs::init(cx);
        });
        let (_, cx) = app.add_window_view(|_, _| Host);
        for (input, dismissed) in [
            ("×", ""), ("escape", ""), ("tab enter", ""), ("l", ""),
            ("跳过", "0.8.1"), ("tab tab space", "0.8.1"), ("d", "0.8.1"), ("shift-tab enter", ""),
        ] {
            let size = cx.update(|window, cx| {
                Settings::set_with(cx, "softwareUpdateDismissedVersion", "".into(), false);
                let release = serde_json::from_value(serde_json::json!({
                    "tag_name": "v0.8.1", "html_url": "https://github.com/nomo-md/nomo/releases/tag/v0.8.1",
                    "body": NOTES,
                })).unwrap();
                let notice = cx.new(|cx| UpdateNotice::new(release, cx));
                let focus = notice.read(cx).focus.clone();
                window.focus(&focus, cx);
                cx.global_mut::<Updates>().notice = Some((window.window_handle(), notice));
                cx.refresh_windows();
                window.viewport_size()
            });
            cx.run_until_parked();
            match input {
                "×" => cx.simulate_click(gpui::point(size.width - px(22.) - dialog_px(24.), size.height - px(44.) - dialog_px(87.)), Default::default()),
                "跳过" => cx.simulate_click(gpui::point(size.width - px(22.) - dialog_px(288.), size.height - px(44.) - dialog_px(25.)), Default::default()),
                _ => cx.simulate_keystrokes(input),
            }
            cx.update(|window, cx| {
                assert!(cx.global::<Updates>().notice.is_none(), "{input}");
                assert_eq!(cx.global::<Settings>().string("softwareUpdateDismissedVersion"), dismissed, "{input}");
                assert_eq!(window.has_active_prompt(), input == "shift-tab enter", "{input}");
            });
        }
    }
}
