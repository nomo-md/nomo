//! 导出意图只持有弱文档引用和可取消快照；文档关闭、重载或窗口释放时取消。
use super::*;
use crate::ui::toolbar_i18n::{ToolbarLocale, UiMessage};
use crate::document_export::{self, Appearance, ExportPermit, Snapshot, Format};
use crate::nomo_mark::document_host::save_dialog::ExportOption;
use std::sync::Arc;

#[derive(Clone, Copy)]
enum OutputCommand { Export(Format), Print }

type Target = Option<(Format, PathBuf)>;

fn export_target(option: ExportOption, choice: Option<(PathBuf, bool)>) -> Target {
    let (path, include) = choice?;
    let format = match (option, include) {
        (ExportOption::PdfReviews, false) => Format::Pdf,
        (ExportOption::PdfReviews, true) => Format::AnnotatedPdf,
        (ExportOption::HtmlOutline, false) => Format::Html,
        (ExportOption::HtmlOutline, true) => Format::HtmlWithOutline,
    };
    Some((format, path))
}

// 只针对本次快照询问，不把勾选状态带到下一个文档或下次导出。
fn prompt_export(option: ExportOption, directory: PathBuf, filename: String, request: WindowRequest, window: &mut Window, cx: &mut App)
    -> Task<Result<Target, String>>
{
    #[cfg(windows)]
    {
        let response = match crate::nomo_mark::document_host::save_dialog::windows::prompt_export(
            window, option, directory, filename, ToolbarLocale::current(cx), request,
        ) {
            Ok(response) => response,
            Err(error) => return Task::ready(Err(error.to_string())),
        };
        cx.spawn(async move |_| {
            let choice = response.await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
            Ok(export_target(option, choice))
        })
    }
    #[cfg(not(windows))]
    {
        // GPUI 的通用系统保存框不提供自定义控件，沿用应用的勾选框和取消流程。
        let options = dialogs::choose(export_options(option, &filename), window, cx);
        cx.spawn(async move |cx| {
            let choice = options.await;
            if choice.index != 0 || request.is_cancelled() { return Ok(None); }
            let response = cx.update(|cx| cx.prompt_for_new_path(&directory, Some(&filename)));
            let path = response.await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
            Ok(export_target(option, path.map(|path| (path, choice.remember))))
        })
    }
}

#[cfg(any(not(windows), test))]
fn export_options(option: ExportOption, filename: &str) -> dialogs::SecondaryDialog {
    use dialogs::{SecondaryAction, SecondaryDialog, SecondaryKind, Tone};
    let title = match option {
        ExportOption::PdfReviews => "shortcuts.exportPdf",
        ExportOption::HtmlOutline => "shortcuts.exportHtml",
    };
    SecondaryDialog {
        kind: SecondaryKind::Export, title: UiMessage::new(title),
        message: UiMessage::raw(filename), detail: None, notes: None, leading: Vec::new(),
        remember: Some(UiMessage::new(option.label_key())),
        actions: vec![
            SecondaryAction::new(UiMessage::toolbar("confirm"), IconName::Check, Tone::Primary).with_mnemonic('o'),
            SecondaryAction::new(UiMessage::toolbar("cancel"), IconName::Close, Tone::Normal).with_mnemonic('c'),
        ],
        cancel: 1,
    }
}

fn export_complete(report: &document_export::ExportReport) -> UiMessage {
    if report.png_count > 1 {
        UiMessage::new("export.imagesComplete").arg("count", report.png_count)
    } else {
        UiMessage::new("export.complete")
    }
}

pub(super) struct ExportJob {
    document: gpui::WeakEntity<DocumentHost>,
    snapshot: Arc<Snapshot>,
    request: WindowRequest,
    _task: Task<()>,
}
impl Drop for ExportJob {
    fn drop(&mut self) {
        self.request.cancel();
        if let Err(error) = self.snapshot.release() { eprintln!("取消导出时释放快照失败：{error}"); }
    }
}

impl Workspace {
    pub(super) fn exporting_document(&self, document: &Entity<DocumentHost>) -> bool {
        self.export_job.as_ref().is_some_and(|job| job.document.upgrade().as_ref() == Some(document))
    }
    pub(super) fn cancel_export_for(&mut self, document: &Entity<DocumentHost>) {
        if self.exporting_document(document) { self.export_job = None; }
    }
    pub(super) fn export_document(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(document) = self.document() { self.start_output(document, OutputCommand::Export(format), window, cx); }
    }
    pub(super) fn print_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(document) = self.document() { self.start_output(document, OutputCommand::Print, window, cx); }
    }
    fn start_output(&mut self, document: Entity<DocumentHost>, command: OutputCommand, window: &mut Window, cx: &mut Context<Self>) {
        let reviews_enabled = cx.global::<Settings>().reviews_enabled;
        if !reviews_enabled && matches!(command, OutputCommand::Export(Format::CleanMarkdown | Format::AnnotatedPdf)) { return; }
        if window.has_active_prompt() || self.closing_window || self.application_dialogs.busy { return; }
        if self.export_job.is_some() { self.notice = Some(ToolbarLocale::current(cx).app_text("export.busy").into()); cx.notify(); return; }
        let weak = document.downgrade();
        if !self.prepare_document_transition(&document, false, window, cx, move |workspace, window, cx| {
            if let Some(document) = weak.upgrade().filter(|doc| workspace.tabs.iter().any(|tab| tab.document == *doc)) {
                workspace.start_output(document, command, window, cx);
            }
        }) { return; }
        if !self.leave_mini(window, cx) { return; }
        let prepared = (|| -> Result<_, String> {
            let host = document.read(cx);
            host.ready(cx).map_err(|e| e.to_string())?;
            let permit = ExportPermit::acquire()?;
            let snapshot = Snapshot::capture(host.port(), host.status().revision, host.path())?;
            Ok((permit, snapshot, host.title()))
        })();
        let (permit, snapshot, title) = match prepared {
            Ok(value) => value,
            Err(error) => { self.failure_notice = Some(error.into()); cx.notify(); return; }
        };
        let request = WindowRequest::default();
        let response = match command {
            OutputCommand::Export(format) => {
                let directory = snapshot.path.as_deref().and_then(Path::parent)
                    .or_else(|| self.tree.as_ref().map(|tree| tree.root.as_path())).unwrap_or(Path::new("."));
                let local=crate::webdav::is_remote(directory).then(||crate::webdav::offline::local_path(directory).ok()).flatten();
                let directory=local.as_deref().unwrap_or(directory);
                let suffix = if format == Format::CleanMarkdown { "-clean" } else { "" };
                let filename = format!("{}{suffix}.{}", Path::new(&title).file_stem().unwrap_or_else(|| std::ffi::OsStr::new("未命名")).to_string_lossy(), format.extension());
                let option = match format {
                    Format::Html => Some(ExportOption::HtmlOutline),
                    Format::Pdf if reviews_enabled && snapshot.has_pdf_reviews() => Some(ExportOption::PdfReviews),
                    _ => None,
                };
                if let Some(option) = option {
                    Some(prompt_export(option, directory.to_owned(), filename, request.clone(), window, cx))
                } else {
                    let response = cx.prompt_for_new_path(directory, Some(&filename));
                    Some(cx.spawn(async move |_, _| {
                        let path = response.await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
                        Ok(path.map(|path| (format, path)))
                    }))
                }
            }
            OutputCommand::Print => None,
        };
        let appearance = Appearance::capture(cx);
        let worker_request = request.clone();
        let worker_snapshot = snapshot.clone();
        let id = snapshot.id().to_owned();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let target = if let Some(response) = response {
                    let Some(target) = response.await? else { return Ok(None); };
                    Some(target)
                } else { None };
                worker_request.check().map_err(|e| e.to_string())?;
                let valid = this.update_in(cx, |workspace, _, cx| {
                    let valid = workspace.export_job.as_ref().is_some_and(|job| job.snapshot.id() == id
                        && job.document.upgrade().is_some_and(|doc| workspace.tabs.iter().any(|tab| tab.document == doc)
                            && doc.read(cx).path() == worker_snapshot.path));
                    if valid {
                        let locale = ToolbarLocale::current(cx);
                        workspace.notice = Some(match command {
                            OutputCommand::Export(format) => locale.app_format("export.running", &[("format", format.label())]).into(),
                            OutputCommand::Print => locale.app_text("print.preparing").into(),
                        });
                        cx.notify();
                    }
                    valid
                }).map_err(|e| e.to_string())?;
                if !valid { return Err(UiMessage::new("export.cancelled")); }
                if let Some((format, path)) = target {
                    cx.background_executor().spawn(async move {
                        let _permit = permit;
                        let report = document_export::export(format, worker_snapshot, &path, &title, appearance, worker_request).map_err(UiMessage::raw)?;
                        Ok(Some((export_complete(&report), report)))
                    }).await
                } else {
                    let report = super::print::document(worker_snapshot, title, appearance, worker_request, permit, cx).await?;
                    let message = if cfg!(target_os = "linux") { "print.handedOff" } else { "print.submitted" };
                    Ok(report.map(|report| (UiMessage::new(message), report)))
                }
            }.await;
            let _ = this.update_in(cx, |workspace, _, cx| {
                if workspace.export_job.as_ref().is_none_or(|job| job.snapshot.id() != id) { return; }
                workspace.export_job = None;
                match result {
                    Ok(Some((message, report))) => {
                        let message = message.render(ToolbarLocale::current(cx));
                        if report.warnings.is_empty() { workspace.notice = Some(message.into()); }
                        else { workspace.failure_notice = Some(format!("{message}\n{}", report.warnings.join("\n")).into()); }
                    }
                    Ok(None) if matches!(command, OutputCommand::Print) => workspace.notice = None,
                    Ok(None) => {},
                    Err(error) => {
                        let message = match command {
                            OutputCommand::Export(format) => error.context("export.failed").arg("format", format.label()),
                            OutputCommand::Print => error.context("print.failed"),
                        };
                        workspace.failure_notice = Some(message.render(ToolbarLocale::current(cx)).into());
                    }
                }
                cx.notify();
            });
        });
        self.export_job = Some(ExportJob { document: document.downgrade(), snapshot, request, _task: task });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_export_requires_explicit_opt_in_and_keeps_the_confirmed_filename() {
        let path = PathBuf::from("报告.pdf");
        assert_eq!(export_target(ExportOption::PdfReviews, None), None);
        for (include, expected) in [(false, Format::Pdf), (true, Format::AnnotatedPdf), (false, Format::Pdf)] {
            assert_eq!(export_target(ExportOption::PdfReviews, Some((path.clone(), include))), Some((expected, path.clone())));
        }
    }

    #[test]
    fn pdf_export_has_one_localized_option_and_a_short_success_message() {
        let options = export_options(ExportOption::PdfReviews, "walk.pdf");
        assert_eq!(options.cancel, 1);
        let locale = ToolbarLocale::fallback();
        assert_eq!(options.remember.unwrap().render(locale), "包含批注");
        assert_eq!(UiMessage::new("export.complete").render(locale), "导出成功");
    }

    #[test]
    fn png_export_reports_the_count_only_for_split_images() {
        let locale = ToolbarLocale::fallback();
        let mut report = document_export::ExportReport::default();
        report.png_count = 1;
        assert_eq!(export_complete(&report).render(locale), "导出成功");
        report.png_count = 3;
        assert_eq!(export_complete(&report).render(locale), "已导出 3 张图片");
    }

    #[test]
    fn html_export_outline_is_optional_per_document() {
        let option = ExportOption::HtmlOutline;
        let locale = ToolbarLocale::fallback();
        let options = export_options(option, "walk.htm");
        assert_eq!(options.title.render(locale), "导出 HTML");
        assert_eq!(options.remember.unwrap().render(locale), "包含文档大纲");
        assert_eq!(options.cancel, 1);
        assert_eq!(export_target(option, None), None);
        let path = PathBuf::from("walk.htm");
        for (include, expected) in [(false, Format::Html), (true, Format::HtmlWithOutline), (false, Format::Html)] {
            assert_eq!(export_target(option, Some((path.clone(), include))), Some((expected, path.clone())));
        }
    }
}
