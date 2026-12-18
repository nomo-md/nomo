//! 云端工作区的保存窗口。目录按需在后台读取，本机保存交给系统选择器。
use super::{
    components::{button, icon, tooltip, ButtonKind, IconName},
    dialogs::mnemonic_key,
    text_field::{FieldEvent, TextField},
    toolbar_i18n::ToolbarLocale,
};
use crate::{theme::Theme, webdav::{self, offline::Offline}, nomo_mark::session_window::WindowRequest};
use gpui::{prelude::*, *};
use std::path::{Path, PathBuf};
use tokio::sync::oneshot;

pub(crate) fn save_path(
    document_directory: Option<&Path>,
    workspace: Option<&Path>,
    filename: String,
    request: WindowRequest,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<Option<PathBuf>, String>> {
    let directory = document_directory
        .filter(|dir| workspace.is_none_or(|root| dir.starts_with(root)))
        .or(workspace);
    let directory = match directory.map(Path::to_owned).map(Ok).unwrap_or_else(std::env::current_dir) {
        Ok(directory) => directory,
        Err(error) => return Task::ready(Err(error.to_string())),
    };
    if !webdav::is_remote(&directory) {
        return local(&directory, Some(&filename), window, request, cx);
    }

    let root = workspace.or_else(|| directory.ancestors().find(|p| webdav::is_root(p)))
        .unwrap_or(&directory).to_owned();
    let display_id = window.display(cx).map(|display| display.id());
    let title = ToolbarLocale::current(cx).app_text("dav.saveDocument");
    let options = WindowOptions {
        display_id,
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display_id, size(px(560.), px(368.)), cx))),
        window_min_size: Some(size(px(360.), px(280.))),
        titlebar: Some(TitlebarOptions { title: Some(title.into()), ..Default::default() }),
        ..Default::default()
    };
    let (reply, result) = oneshot::channel();
    cx.spawn(async move |cx| {
        cx.update(|cx| cx.open_window(options, |window, cx| cx.new(|cx| {
            Picker::new(root, directory, filename, request, reply, window, cx)
        }))).map_err(|error| error.to_string())?;
        Ok(result.await.ok())
    })
}

fn local(directory: &Path, filename: Option<&str>, window: &Window, request: WindowRequest, cx: &mut App) -> Task<Result<Option<PathBuf>, String>> {
    #[cfg(windows)]
    {
        let response = match crate::nomo_mark::document_host::save_dialog::windows::prompt(
            window, directory.to_owned(), filename.unwrap_or_default().to_owned(), ToolbarLocale::current(cx), request,
        ) {
            Ok(response) => response,
            Err(error) => return Task::ready(Err(error.to_string())),
        };
        cx.spawn(async move |_| response.await.map_err(|error| error.to_string())?.map_err(|error| error.to_string()))
    }
    #[cfg(not(windows))]
    {
        let _ = (window, request);
        let response = cx.prompt_for_new_path(directory, filename);
        cx.spawn(async move |_| response.await.map_err(|error| error.to_string())?.map_err(|error| error.to_string()))
    }
}

struct Picker {
    request: WindowRequest,
    root: PathBuf,
    root_name: SharedString,
    directory: PathBuf,
    breadcrumb_scroll: ScrollHandle,
    listing: Option<Result<Vec<webdav::Entry>, String>>,
    list_task: Option<Task<()>>,
    field: Entity<TextField>,
    feedback: Option<String>,
    local_pending: bool,
    reply: Option<oneshot::Sender<PathBuf>>,
    _subscription: Subscription,
}

impl Picker {
    fn new(
        root: PathBuf, directory: PathBuf, filename: String, request: WindowRequest, reply: oneshot::Sender<PathBuf>,
        window: &mut Window, cx: &mut Context<Self>,
    ) -> Self {
        let root_name = webdav::root_name(&root)
            .unwrap_or_else(|| root.file_name().unwrap_or(root.as_os_str()).to_string_lossy().into_owned());
        let field = cx.new(|cx| {
            let mut field = TextField::new("", cx);
            field.content = filename;
            field.set_settings_style();
            field.select_file_stem(cx);
            field
        });
        window.focus(&field.read(cx).focus_handle(cx), cx);
        let subscription = cx.subscribe_in(&field, window, |picker: &mut Picker, _, event, window, cx| {
            match event {
                FieldEvent::Submit { .. } => picker.choose(window, cx),
                FieldEvent::Cancel => window.remove_window(),
                FieldEvent::Changed => {
                    if picker.feedback.take().is_some() { cx.notify(); }
                }
            }
        });
        let mut picker = Self {
            request, root, root_name: root_name.into(), directory, breadcrumb_scroll: ScrollHandle::new(),
            listing: None, list_task: None, field, feedback: None, local_pending: false,
            reply: Some(reply), _subscription: subscription,
        };
        picker.load(cx);
        picker
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.listing = None;
        self.feedback = None;
        let directory = self.directory.clone();
        let depth = directory.strip_prefix(&self.root).expect("workspace directory").components().count();
        self.breadcrumb_scroll.scroll_to_item(depth);
        let fetch = cx.background_executor().spawn(async move {
            let mut entries = Offline::for_path(&directory)?.list(&directory, true)?;
            entries.sort_by(|a, b| b.directory.cmp(&a.directory).then_with(|| a.name.cmp(&b.name)));
            Ok::<_, std::io::Error>(entries)
        });
        // 替换任务后，先前目录的请求结果无法再更新窗口。
        self.list_task = Some(cx.spawn(async move |this, cx| {
            let result = fetch.await.map_err(|error| error.to_string());
            let _ = this.update(cx, |picker, cx| {
                picker.listing = Some(result);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(entries)) = &self.listing else { return };
        if self.local_pending { return; }
        let value = self.field.read(cx).content.trim();
        if !webdav::valid_segment(value) {
            self.feedback = Some(ToolbarLocale::current(cx).app_text("tree.invalidName").into());
            cx.notify();
            return;
        }
        let name = if Path::new(value).extension().is_none() { format!("{value}.md") } else { value.to_owned() };
        if entries.iter().any(|entry| entry.name == name) {
            self.feedback = Some(ToolbarLocale::current(cx).app_text("dav.targetExists").into());
            cx.notify();
            return;
        }
        self.finish(self.directory.join(name), window);
    }

    fn choose_local(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.local_pending { return; }
        let value = self.field.read(cx).content.trim().to_owned();
        let directory = std::env::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let picker = local(&directory, webdav::valid_segment(&value).then_some(value.as_str()), window, self.request.clone(), cx);
        self.local_pending = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = picker.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.local_pending = false;
                match result {
                    Ok(Some(path)) => { view.finish(path, window); return; }
                    Ok(None) => {}
                    Err(error) => view.feedback = Some(error),
                }
                window.focus(&view.field.read(cx).focus_handle(cx), cx);
                cx.notify();
            });
        }).detach();
    }

    fn finish(&mut self, path: PathBuf, window: &mut Window) {
        if let Some(reply) = self.reply.take() { let _ = reply.send(path); }
        window.remove_window();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !event.keystroke.modifiers.alt || self.local_pending || self.field.read(cx).is_composing() {
            return;
        }
        match mnemonic_key(event) {
            Some('s') => self.choose(window, cx),
            Some('l') => self.choose_local(window, cx),
            Some('c') => window.remove_window(),
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn breadcrumbs(&self, theme: &Theme, cx: &Context<Self>) -> impl IntoElement {
        let ancestors: Vec<_> = self.directory.ancestors().take_while(|p| p.starts_with(&self.root)).collect();
        let mut bar = div().id("dav-path").track_scroll(&self.breadcrumb_scroll).overflow_x_scroll()
            .h(px(48.)).flex_none().flex().items_center().gap(px(3.)).border_b_1().border_color(theme.border);
        for (index, path) in ancestors.into_iter().rev().enumerate() {
            let label = if index == 0 { self.root_name.clone() } else {
                SharedString::from(path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned())
            };
            let current = path == self.directory;
            let target = path.to_owned();
            let segment = div().id(("dav-crumb", index)).flex_none().max_w(px(220.)).px(px(5.)).py(px(4.))
                .rounded(px(4.)).text_color(if current { theme.heading } else { theme.muted })
                .tooltip(tooltip(label.clone()))
                .child(div().truncate().child(label))
                .when(current, |s| s.font_weight(FontWeight::SEMIBOLD))
                .when(!current, |s| s.cursor_pointer().hover(|s| s.bg(theme.hover))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.directory = target.clone();
                        view.load(cx);
                    })));
            bar = bar.child(div().flex_none().flex().items_center().gap(px(3.))
                .child(if index == 0 { icon(IconName::Cloud, 17., theme.accent) }
                       else { icon(IconName::ChevronRight, 13., theme.muted) })
                .child(segment));
        }
        bar
    }

    fn directory_list(&self, theme: &Theme, locale: ToolbarLocale, cx: &Context<Self>) -> AnyElement {
        let message = match &self.listing {
            Some(Ok(entries)) if !entries.is_empty() => {
                return uniform_list((ElementId::Path(self.directory.as_path().into()), "dav-entries"), entries.len(),
                    cx.processor(|view, range: std::ops::Range<usize>, _, cx| {
                        let theme = Theme::ui(cx);
                        let Some(Ok(entries)) = &view.listing else { return Vec::new() };
                        range.map(|i| {
                            let entry = &entries[i];
                            let name = SharedString::from(entry.name.clone());
                            div().id(("dav-item", i)).h(px(39.)).px(px(7.)).rounded(px(5.))
                                .flex().items_center().gap(px(9.)).tooltip(tooltip(name.clone()))
                                .child(if entry.directory { icon(IconName::Folder, 16., theme.accent) }
                                       else { icon(IconName::FileText, 16., theme.muted) })
                                .child(div().flex_1().min_w_0().truncate().child(name))
                                .when(entry.directory, |row| {
                                    let target = view.directory.join(&entry.name);
                                    row.cursor_pointer().hover(|r| r.bg(theme.hover))
                                        .child(icon(IconName::ChevronRight, 13., theme.muted))
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.directory = target.clone();
                                            view.load(cx);
                                        }))
                                })
                        }).collect()
                    })).flex_1().min_h_0().into_any_element();
            }
            Some(Ok(_)) => locale.app_text("home.emptyFolder"),
            None => locale.app_text("dav.working"),
            Some(Err(error)) => error.as_str(),
        };
        let failed = matches!(self.listing, Some(Err(_)));
        div().id("dav-directory-status").flex_1().min_h_0().overflow_y_scroll().py(px(15.))
            .text_color(if failed { theme.danger } else { theme.muted })
            .child(message.to_owned())
            .when(failed, |panel| panel.child(div().mt(px(8.)).flex().child(
                button("dav-retry", locale.app_text("outline.retry"), None, ButtonKind::Secondary, theme)
                    .on_click(cx.listener(|view, _, _, cx| view.load(cx))))))
            .into_any_element()
    }
}

impl Render for Picker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::ui(cx);
        let locale = ToolbarLocale::current(cx);
        let ready = matches!(self.listing, Some(Ok(_))) && !self.local_pending;
        div().size_full().flex().flex_col().font_family(crate::theme::ui_font_family())
            .text_size(px(14.)).text_color(theme.fg).bg(theme.surface)
            .capture_key_down(cx.listener(Self::on_key))
            .child(div().flex_1().min_h_0().px(px(16.)).flex().flex_col()
                .child(self.breadcrumbs(&theme, cx))
                .child(self.directory_list(&theme, locale, cx)))
            .child(div().flex_none().px(px(16.)).py(px(12.)).flex().flex_col().gap(px(10.))
                .border_t_1().border_color(theme.border).bg(theme.app_bg)
                .child(div().flex().items_center().gap(px(10.)).child(locale.app_text("dav.filename")).child(self.field.clone()))
                .when_some(self.feedback.clone(), |footer, message| footer.child(div().text_size(px(12.)).text_color(theme.danger).child(message)))
                .child(div().flex().flex_wrap().gap(px(8.)).items_center().justify_between()
                    .child(button("dav-local", format!("{} (Alt+L)", locale.app_text("dav.saveLocally")), Some(IconName::Monitor), ButtonKind::Ghost, &theme)
                        .when(!self.local_pending, |b| b.on_click(cx.listener(|view, _, window, cx| view.choose_local(window, cx)))))
                    .child(div().flex().gap(px(8.))
                        .child(button("dav-cancel", format!("{} (Alt+C)", locale.text("cancel")), None, ButtonKind::Secondary, &theme)
                            .on_click(|_, window, _| window.remove_window()))
                        .child(button("dav-confirm", format!("{} (Alt+S)", locale.app_text("menu.save")), None,
                            if ready { ButtonKind::Primary } else { ButtonKind::Disabled }, &theme)
                            .when(ready, |b| b.on_click(cx.listener(|view, _, window, cx| view.choose(window, cx))))))))
    }
}
