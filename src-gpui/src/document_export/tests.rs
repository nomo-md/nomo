//! 导出回归：固定修订、中文、分页、可编辑 OOXML 以及取消后的原子发布。
use super::*;
use super::model::{Block, Content};
use crate::nomo_mark::protocol::{DocumentTransaction, DocumentSelection, SourceEdit};
use std::{io::Read, sync::atomic::AtomicUsize};

mod png_export;

static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("nomo-export-{}-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(), SEQUENCE.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&root).unwrap(); Self(root)
    }
}
impl Drop for Folder { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }
fn appearance() -> Appearance { Appearance { print_sheet: None, theme: Theme::light(), font: "Microsoft YaHei".into(), mono: "Consolas".into(), size: 16.0,
    line_height: 1.5, width: 0.8, justify: false, line_numbers: true, outline_title: "文档大纲" } }
fn contents(bytes: &[u8], name: &str) -> String {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut text = String::new(); archive.by_name(name).unwrap().read_to_string(&mut text).unwrap(); text
}
fn artifact(name: &str, bytes: &[u8]) {
    if let Some(directory) = std::env::var_os("NOMO_EXPORT_TEST_ARTIFACTS") {
        let directory = PathBuf::from(directory); std::fs::create_dir_all(&directory).unwrap(); std::fs::write(directory.join(name), bytes).unwrap();
    }
}
const MERGED: &str = "<table data-nomo-table=\"semantic\"><tbody>\n<tr><th colspan=\"2\"><p>合并标题</p></th></tr>\n<tr><td rowspan=\"2\"><p>纵向合并</p></td><td><p><strong>加粗</strong></p></td></tr>\n<tr><td><p>末尾</p></td></tr></tbody></table>";

#[test]
fn preserves_details_tables_and_inline_semantics() {
    let request = WindowRequest::default(); let job = Job::new(&request, Format::Pdf); let mut report = ExportReport::default();
    let source = format!("---\nprivate: front-matter\n---\n# 中文标题\n\n3. 第三项\n4. 第四项\n\n<details><summary>摘要</summary>\n\n内部 **粗体** 和 <mark>高亮</mark>。\n\n</details>\n\n{MERGED}\n\n脚注[^n]\n\n[^n]: 注释内容\n");
    let model = model::parse(&source, &job, &mut report).unwrap();
    let text: String = model.blocks.iter().filter_map(|b| if let Block::Paragraph(p)=b { Some(p.runs.iter().map(model::Run::label).collect::<String>()) } else { None }).collect();
    assert!(text.contains("中文标题") && text.contains("摘要") && text.contains("内部")); assert!(!text.contains("front-matter"));
    assert_eq!(model.lists, vec![Some(3)]); assert!(model.footnotes.contains_key("n"));
    let table = model.blocks.iter().find_map(|b| if let Block::Table(t)=b { Some(t) } else { None }).unwrap();
    assert_eq!((table.rows, table.columns), (3,2));
    assert!(table.cells.iter().any(|c| c.colspan == 2)); assert!(table.cells.iter().any(|c| c.rowspan == 2));
    assert!(model.blocks.iter().any(|b| matches!(b, Block::Paragraph(p) if p.runs.iter().any(|r| r.style.highlight))));
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}

#[test]
fn word_is_editable_with_merged_cells_links_and_native_footnotes() {
    let folder = Folder::new(); let path = folder.0.join("sample.docx");
    let request = WindowRequest::default(); let job = Job::new(&request, Format::Word); let mut report = ExportReport::default();
    let source = format!("# 中文标题\n\n[目录跳转](#中文标题) [网站](https://example.com/a?b=1&c=2)\n\n3. 第三项\n4. 第四项\n\n正文 **加粗** <u>下划线</u> <mark>高亮</mark> H~2~O 与脚注[^n]。\n\n{MERGED}\n\n[^n]: 中文脚注。\n");
    let model = model::parse(&source, &job, &mut report).unwrap();
    let mut file = File::create(&path).unwrap(); word::write(&mut file, &model, Default::default(), "中文标题", None, &appearance(), &job, &mut report).unwrap(); drop(file);
    let bytes = std::fs::read(&path).unwrap();
    let xml = contents(&bytes, "word/document.xml");
    for expected in ["中文标题", "<w:tbl>", "<w:gridSpan w:val=\"2\"", "<w:vMerge w:val=\"restart\"", "<w:vMerge/>", "<w:numPr>", "<w:footnoteReference", "w:anchor=\"nomo_1\"", "<w:highlight", "subscript"] { assert!(xml.contains(expected), "missing {expected}"); }
    assert!(contents(&bytes, "word/footnotes.xml").contains("中文脚注"));
    assert!(contents(&bytes, "word/numbering.xml").contains("<w:start w:val=\"3\""));
    assert!(contents(&bytes, "word/_rels/document.xml.rels").contains("b=1&amp;c=2"));
    artifact("editable.docx", &bytes);
}

#[test]
fn pdf_embeds_chinese_and_paginates_tables_without_losing_tail() {
    let request = WindowRequest::default(); let job = Job::new(&request, Format::Pdf); let mut report = ExportReport::default();
    let mut source = "# 中文分页验证\n\n[内部跳转](#尾页标题) [网站](https://example.com/)\n\n粗体 **中文粗体** 与 English 及 العربية。\n\n| 编号 | 内容 |\n| --- | --- |\n".to_owned();
    for n in 0..120 { source.push_str(&format!("| {n} | 分页中文行内容 |\n")); }
    source.push_str("\n# 尾页标题\n\n结束标记。\n");
    let model = model::parse(&source, &job, &mut report).unwrap();
    let bytes = pdf::render(&model, Default::default(), "中文分页验证", &appearance(), None, &job, &mut report, &[]).unwrap();
    assert!(bytes.starts_with(b"%PDF-"));
    let raw = String::from_utf8_lossy(&bytes);
    assert!(raw.contains("/ToUnicode")); assert!(raw.contains("/FontFile"));
    assert!(regex::Regex::new(r"/Type\s*/Page\b").unwrap().find_iter(&raw).count() > 1, "PDF must paginate");
    assert!(raw.contains("/Outlines") && raw.contains("/Annots")); artifact("paginated.pdf", &bytes);
}

#[test]
fn reviews_stay_private_except_in_explicit_annotated_pdf() {
    use crate::reviews::{Book, Review};
    let folder = Folder::new();
    let source = "---\r\nkey: value\r\n---\r\n# 讨论\r\n\r\nalpha **标记** [site](https://example.com/)\r\n\r\n尾段 <!--ordinary-->\r\n";
    let review = |id: &str, quote: &str, body: &str| {
        let from = source.find(quote).unwrap() as u64;
        Review { id: id.into(), body: body.into(), quote: quote.into(), from, to: from + quote.len() as u64, ..Default::default() }
    };
    let book = Book { body_len: source.len() as u64, items: vec![
        review("a", "标记", "中文"),
        Review { paragraph: true, ..review("b", "尾段", "PARAGRAPH-NOTE") },
        Review { resolved: true, ..review("c", "alpha", "RESOLVED-NOTE") },
        Review { detached: true, ..review("d", "site", "DETACHED-NOTE") },
    ] };
    let path = folder.0.join("reviews.md");
    let original = format!("{source}{}", book.encode(true).unwrap());
    std::fs::write(&path, &original).unwrap();
    let port = NativeWindowPort::open(folder.0.join("sessions"), "reviews-export".into(), Some(path.clone()), None).unwrap();
    let revision = port.status().unwrap().revision;
    let capture = || Snapshot::capture(port.clone(), revision, Some(path.clone())).unwrap();
    assert!(export(Format::CleanMarkdown, capture(), &path, "原文", appearance(), WindowRequest::default()).is_err());

    for format in [Format::CleanMarkdown, Format::Html, Format::Word, Format::Pdf, Format::AnnotatedPdf] {
        let target = folder.0.join(format!("copy-{format:?}.{}", format.extension()));
        let snapshot = capture();
        assert_eq!(snapshot.handle.reviews.items.len(), 4);
        assert!(snapshot.has_pdf_reviews());
        let report = export(format, snapshot, &target, "讨论", appearance(), WindowRequest::default()).unwrap();
        assert_eq!(report.pdf_reviews, if format == Format::AnnotatedPdf { 2 } else { 0 });
        let data = std::fs::read(&target).unwrap();
        let text = if format == Format::Word { contents(&data, "word/document.xml") } else { String::from_utf8_lossy(&data).into_owned() };
        assert!(!text.contains("[nomo-") && !text.contains("nomo-reviews:"));
        assert!(!text.contains("DETACHED-NOTE") && !text.contains("RESOLVED-NOTE"));
        if format == Format::AnnotatedPdf {
            assert!(text.contains("PARAGRAPH-NOTE") && text.contains("<FEFF4E2D6587>"));
            for kind in ["Text", "Highlight", "Link"] {
                assert!(regex::Regex::new(&format!(r"/Subtype\s*/{kind}\b")).unwrap().is_match(&text), "{kind}");
            }
            assert!(text.contains("/QuadPoints") && text.contains("https://example.com/"));
            assert!(!text.contains("nomo-review:"));
            assert!(report.warnings.iter().any(|warning| warning.contains("批注")));
            artifact("annotated.pdf", &data);
        } else {
            assert!(!text.contains("PARAGRAPH-NOTE") && !text.contains("中文") && !text.contains("<FEFF4E2D6587>"));
            if format == Format::CleanMarkdown { assert_eq!(text, source); }
            if matches!(format, Format::Word | Format::Html) { assert!(text.contains("ordinary") && text.contains("标记")); }
            if format == Format::Pdf { assert!(!text.contains("/QuadPoints") && text.contains("https://example.com/")); }
        }
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    assert_eq!(port.status().unwrap().revision, revision);
    port.close(true).unwrap();
}

#[test]
fn reviews_export_text_and_caret_notes_from_a_saved_document() {
    let folder = Folder::new();
    let source = concat!(
        "# 周末城市漫步\r\n\r\n",
        "周六上午九点在图书馆南门集合。全程约四公里，预计十一点半到达老街。\r\n\r\n",
        "## 沿河步道\r\n\r\n",
        "从图书馆出发，沿河向东走。第二座桥下有一段石阶，推婴儿车的朋友可以走旁边的缓坡。\r\n\r\n",
        "十点左右在河边咖啡馆休息二十分钟。天气好的话，可以把咖啡带到桥边的小广场。\r\n\r\n",
        "## 老街午餐\r\n\r\n",
        "过桥后沿石板路走到旧书店，午餐安排在对面的面馆。周四晚上八点前确认人数，方便提前订座。\r\n",
    );
    let mut book = crate::reviews::Book { body_len: source.len() as u64, ..Default::default() };
    for (quote, paragraph, body) in [
        ("图书馆南门", false, "补一下地铁出口编号，方便大家找到集合点。"),
        ("河边咖啡馆", false, "周末人多，提前问问有没有座位。"),
        ("面馆", true, "报名时记得问一下有没有人需要素食。"),
    ] {
        let at = source.find(quote).unwrap() as u64;
        let end = if paragraph { at } else { at + quote.len() as u64 };
        book.attach(None, at..end, paragraph, body, |pos, len| Ok(source.as_bytes()[pos as usize..][..len].to_vec())).unwrap();
    }
    let path = folder.0.join("walk.md");
    let original = format!("{source}{}", book.encode(true).unwrap());
    std::fs::write(&path, &original).unwrap();
    artifact("walk.md", original.as_bytes());
    let port = NativeWindowPort::open(folder.0.join("sessions"), "walk".into(), Some(path.clone()), None).unwrap();
    for (format, name, count) in [(Format::AnnotatedPdf, "walk-review.pdf", 3), (Format::Pdf, "walk.pdf", 0)] {
        let target = folder.0.join(name);
        let snapshot = Snapshot::capture(port.clone(), port.status().unwrap().revision, Some(path.clone())).unwrap();
        let report = export(format, snapshot, &target, "周末城市漫步", appearance(), WindowRequest::default()).unwrap();
        assert_eq!(report.pdf_reviews, count);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        let bytes = std::fs::read(&target).unwrap();
        let raw = String::from_utf8_lossy(&bytes);
        let annotations = |kind| regex::Regex::new(&format!(r"/Subtype\s*/{kind}\b")).unwrap().find_iter(&raw).count();
        assert_eq!(annotations("Highlight"), if count == 0 { 0 } else { 2 });
        assert_eq!(annotations("Text"), if count == 0 { 0 } else { 1 });
        assert_eq!(regex::Regex::new(r"/Type\s*/Page\b").unwrap().find_iter(&raw).count(), 1);
        assert_eq!(annotations("FreeText") + annotations("Link"), 0);
        assert_eq!(raw.contains("/Annots"), count > 0);
        artifact(name, &bytes);
    }
    port.close(true).unwrap();
}

#[test]
fn reviews_keep_paragraph_notes_separate_near_the_page_bottom() {
    let request = WindowRequest::default();
    let job = Job::new(&request, Format::Pdf);
    let mut report = ExportReport::default();
    let source = format!("{}集合地点", "沿河向东走。\n\n".repeat(31));
    let model = model::parse(&source, &job, &mut report).unwrap();
    let notes: Vec<_> = (1..=6).map(|i| crate::reviews::Review {
        id: i.to_string(), body: format!("NOTE-{i}"), paragraph: true, quote: "集合地点".into(),
        from: source.find("集合地点").unwrap() as u64, to: source.len() as u64, ..Default::default()
    }).collect();
    let data = pdf::render(&model, Default::default(), "页末便签", &appearance(), None, &job, &mut report, &notes).unwrap();
    artifact("margin-notes.pdf", &data);
    let raw = String::from_utf8_lossy(&data);
    assert_eq!(raw.matches("/Annots").count(), 1);
    let rects = regex::Regex::new(r"/Subtype\s*/Text\s*/Rect\s*\[([^\]]+)\]").unwrap();
    let mut origins: Vec<(f32, f32)> = Vec::new();
    for values in rects.captures_iter(&raw) {
        let rect: Vec<f32> = values[1].split_whitespace().map(|v| v.parse().unwrap()).collect();
        let (x, top) = (rect[0], rect[3]);
        // 阅读器可能用固定的 22pt 便签图标，不能只比较字典中的矩形。
        assert!(x >= 538.59 && x + 22.0 <= 595.28 && top >= 22.0 && top < 300.0, "{rect:?}");
        for &(left, y) in &origins {
            assert!((x - left).abs() >= 22.0 || (top - y).abs() >= 22.0, "{rect:?} overlaps {origins:?}");
        }
        origins.push((x, top));
    }
    assert_eq!(origins.len(), notes.len());
}

#[test]
fn reviews_follow_pages_and_merge_adjacent_glyphs() {
    let request = WindowRequest::default();
    let job = Job::new(&request, Format::Pdf);
    let mut report = ExportReport::default();
    let source = "跨页文字 12345\n\n".repeat(90);
    let model = model::parse(&source, &job, &mut report).unwrap();
    let review = crate::reviews::Review {
        id: "spanning".into(), body: "ACROSS-PAGES".into(), quote: source.clone(), to: source.len() as u64, ..Default::default()
    };
    let data = pdf::render(&model, Default::default(), "跨页", &appearance(), None, &job, &mut report, &[review]).unwrap();
    assert_eq!(report.pdf_reviews, 1);
    let raw = String::from_utf8_lossy(&data);
    let pages = regex::Regex::new(r"/Type\s*/Page\b").unwrap().find_iter(&raw).count();
    assert!(pages > 1);
    assert_eq!(raw.matches("/Annots").count(), pages);
    assert_eq!(raw.matches("/Highlight").count(), pages);
    assert_eq!(raw.matches("ACROSS-PAGES").count(), pages);
    let quads = regex::Regex::new(r"/QuadPoints\s*\[([^\]]+)\]").unwrap();
    let mut lines = 0;
    for points in quads.captures_iter(&raw) {
        let coordinates: Vec<f32> = points[1].split_whitespace().map(|v| v.parse().unwrap()).collect();
        assert_eq!(coordinates.len() % 8, 0);
        for row in coordinates.chunks_exact(8) {
            assert!(row[0] < row[2] && row[1] > row[5]);
            assert!(row[0] >= 50.0 && row[2] < 545.0 && row[5] > 0.0 && row[1] < 842.0);
            lines += 1;
        }
    }
    assert_eq!(lines, 90);
}

#[test]
fn reviews_use_source_occurrence_and_partial_word_glyphs_without_reflow() {
    let request = WindowRequest::default();
    let job = Job::new(&request, Format::Pdf);
    let mut report = ExportReport::default();
    let source = "---\ntitle: ignored\n---\n\n[abcdef](https://example.com/)\n\n**abcdef**";
    let model = model::parse(source, &job, &mut report).unwrap();
    let from = source.rfind("abcdef").unwrap() as u64;
    let whole = crate::reviews::Review {
        id: "whole".into(), body: "WHOLE".into(), quote: "abcdef".into(), from, to: from + 6, ..Default::default()
    };
    let part = crate::reviews::Review {
        id: "part".into(), body: "PART".into(), quote: "cd".into(), from: from + 2, to: from + 4, ..Default::default()
    };
    let data = pdf::render(&model, Default::default(), "部分单词", &appearance(), None, &job, &mut report, &[whole, part]).unwrap();
    let raw = String::from_utf8_lossy(&data);
    let link = regex::Regex::new(r"/Subtype\s*/Link\s*/Rect\s*\[([^\]]+)\]").unwrap();
    let quads = regex::Regex::new(r"/QuadPoints\s*\[([^\]]+)\]").unwrap();
    let coords = |s: &str| s.split_whitespace().map(|v| v.parse::<f32>().unwrap()).collect::<Vec<_>>();
    let hyperlink = coords(&link.captures(&raw).unwrap()[1]);
    let mut positions: Vec<_> = quads.captures_iter(&raw).map(|values| coords(&values[1])).collect();
    assert_eq!(positions.len(), 2);
    positions.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let (full, inner) = (&positions[0], &positions[1]);
    assert!(full[0] < inner[0] && full[2] > inner[2] && full[1] == inner[1]);
    assert!(full[1] < hyperlink[1], "the second occurrence is below the linked one");
    let ordinary = pdf::render(&model, Default::default(), "部分单词", &appearance(), None, &job, &mut report, &[]).unwrap();
    let clean = String::from_utf8_lossy(&ordinary);
    assert_eq!(coords(&link.captures(&clean).unwrap()[1]), hyperlink);
}

#[test]
fn reviews_keep_long_chinese_text_in_one_native_highlight() {
    let request = WindowRequest::default();
    let job = Job::new(&request, Format::Pdf);
    let mut report = ExportReport::default();
    let source = "沿河步道";
    let model = model::parse(source, &job, &mut report).unwrap();
    let body = (1..=100).map(|i| format!("路线第{i}段，沿河向东，在桥下等候。")).collect::<String>();
    assert!(body.len() <= crate::reviews::MAX_BODY_BYTES);
    let review = crate::reviews::Review {
        id: "long".into(), body: body.clone(), quote: source.into(), to: source.len() as u64, ..Default::default()
    };
    let data = pdf::render(&model, Default::default(), "长批注", &appearance(), None, &job, &mut report, &[review]).unwrap();
    artifact("long-reviews.pdf", &data);
    assert_eq!(report.pdf_reviews, 1);
    let raw = String::from_utf8_lossy(&data);
    assert_eq!(regex::Regex::new(r"/Type\s*/Page\b").unwrap().find_iter(&raw).count(), 1);
    assert_eq!(raw.matches("/Highlight").count(), 1);
    let encoded = body.encode_utf16().map(|unit| format!("{unit:04X}")).collect::<String>();
    assert!(raw.contains(&format!("<FEFF{encoded}>")));
}

#[test]
fn reviews_identical_quotes_and_comments_stay_on_their_own_pages() {
    let request = WindowRequest::default();
    let job = Job::new(&request, Format::Pdf);
    let mut report = ExportReport::default();
    let source = format!("集合地点\n\n{}集合地点", "沿河向东走。\n\n".repeat(40));
    let model = model::parse(&source, &job, &mut report).unwrap();
    let notes = [0, source.rfind("集合地点").unwrap()].map(|start| crate::reviews::Review {
        id: start.to_string(), body: "确认时间".into(), quote: "集合地点".into(),
        from: start as u64, to: (start + "集合地点".len()) as u64, ..Default::default()
    });
    let data = pdf::render(&model, Default::default(), "重复批注", &appearance(), None, &job, &mut report, &notes).unwrap();
    assert_eq!(report.pdf_reviews, 2);
    let raw = String::from_utf8_lossy(&data);
    assert_eq!(regex::Regex::new(r"/Type\s*/Page\b").unwrap().find_iter(&raw).count(), 2);
    assert_eq!(raw.matches("/Annots").count(), 2);
    assert_eq!(raw.matches("/Highlight").count(), 2);
    assert_eq!(raw.matches("<FEFF786E8BA465F695F4>").count(), 2);
    let quads = regex::Regex::new(r"/QuadPoints\s*\[\S+\s+([0-9.]+)").unwrap();
    let tops: Vec<f32> = quads.captures_iter(&raw).map(|c| c[1].parse().unwrap()).collect();
    assert_eq!(tops.len(), 2);
    assert!(tops[0] > tops[1]);
}

#[test]
fn embeds_formula_diagram_and_local_media_in_native_formats() {
    use image::ImageEncoder;
    use base64::Engine;
    let pixels = [255,0,0,255,0,255,0,255,0,0,255,255,255,255,255,255]; let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(&pixels, 2,2,image::ExtendedColorType::Rgba8).unwrap();
    let source = format!("# 媒体验证\n\n![本地色块](data:image/png;base64,{}){{width=64px}}\n\n公式 $x_{{中文}}^2 + \\frac{{分子}}{{分母}}$。\n\n```mermaid\nflowchart LR\n A[开始] --> B[完成]\n```\n", base64::engine::general_purpose::STANDARD.encode(png));
    for format in [Format::Pdf, Format::Word, Format::Png] {
        let request = WindowRequest::default(); let job = Job::new(&request, format); let mut report = ExportReport::default();
        let mut model = model::parse(&source, &job, &mut report).unwrap();
        let appearance = appearance(); let assets = media::prepare(&mut model, None, &appearance, &job, &mut report).unwrap();
        assert_eq!(assets.image_count(), 3, "{:?}", report.warnings);
        let bytes = if format == Format::Pdf { pdf::render(&model, assets, "媒体验证", &appearance, None, &job, &mut report, &[]).unwrap() }
        else if format == Format::Png {
            let folder = Folder::new();
            let path = folder.0.join("media.png");
            png::write(&path, model, assets, &appearance, &job, &mut report).unwrap();
            assert_eq!(report.png_count, 1);
            let data = std::fs::read(path).unwrap();
            assert_eq!(image::load_from_memory(&data).unwrap().width(), 1080);
            data
        }
        else { let folder = Folder::new(); let path = folder.0.join("media.docx"); let mut file = File::create(&path).unwrap(); word::write(&mut file, &model, assets, "媒体验证", None, &appearance, &job, &mut report).unwrap(); drop(file); std::fs::read(path).unwrap() };
        artifact(&format!("media.{}", format.extension()), &bytes);
        if format == Format::Word { assert!(contents(&bytes, "word/document.xml").contains("<w:drawing>")); }
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    }
}

#[test]
fn export_uses_captured_revision_and_preserves_history() {
    let folder = Folder::new(); let source = "# 捕获时的内容\n";
    let port = NativeWindowPort::open(folder.0.join("sessions"), "export-test".into(), None, Some(source.into())).unwrap();
    let first = port.status().unwrap(); let snapshot = Snapshot::capture(port.clone(), first.revision, None).unwrap();
    assert!(!snapshot.has_pdf_reviews());
    port.submit(DocumentTransaction { base_revision: first.revision, operation_id: "append".into(), history_group_id: "append".into(),
        edits: vec![SourceEdit { from_byte: source.len() as u64, to_byte: source.len() as u64, inserted_text: "后来输入".into() }],
        selection_before: DocumentSelection::default(), selection_after: DocumentSelection::default(), template_update: None }).unwrap();
    let before = port.status().unwrap(); let target = folder.0.join("revision.docx");
    export(Format::Word, snapshot.clone(), &target, "快照", appearance(), WindowRequest::default()).unwrap();
    let after = port.status().unwrap(); assert_eq!(before.revision, after.revision); assert_eq!(before.can_undo, after.can_undo);
    assert!(snapshot.released.load(Ordering::Acquire));
    let xml = contents(&std::fs::read(target).unwrap(), "word/document.xml"); assert!(xml.contains("捕获时的内容") && !xml.contains("后来输入"));
    drop(snapshot); port.close(true).unwrap();
}

#[test]
fn exports_all_five_1080p_placements_and_embeds_each_picture_once() {
    let folder = Folder::new();
    let colors = [[35, 100, 175], [170, 65, 50], [35, 135, 95], [140, 85, 160], [185, 120, 35]];
    for (index, color) in colors.into_iter().enumerate() {
        // 有色图面便于核对顺序，纹理区让五个不同的 PNG 也覆盖磁盘暂存路径。
        let mut state = index as u32 + 1;
        let pixels = image::RgbImage::from_fn(1920, 1080, |x, y| {
            if y < 800 { return image::Rgb(if x < 32 { [240, 240, 240] } else { color }); }
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let [_, r, g, b] = state.to_le_bytes();
            image::Rgb([r, g, b])
        });
        pixels.save(folder.0.join(format!("picture-{index}.png"))).unwrap();
    }

    let mut failures = Vec::new();
    for (case, unique) in [("distinct", 5), ("repeated", 1)] {
        let mut source = format!("# {case} 1080p\n\n");
        for (index, align) in ["left", "center", "right", "left", "center"].iter().enumerate() {
            let picture = if unique == 1 { 0 } else { index };
            let width = 200 + index * 80;
            source.push_str(&format!(
                "Figure {}\n\n![View {}](picture-{picture}.png){{width={width} align={align}}}\n\n", index + 1, index + 1
            ));
        }
        source.push_str("END-OF-DOCUMENT\n");
        let markdown = folder.0.join(format!("{case}.md"));
        std::fs::write(&markdown, &source).unwrap();
        let port = NativeWindowPort::open(folder.0.join(format!("sessions-{case}")), case.into(), Some(markdown.clone()), None).unwrap();
        for format in [Format::Pdf, Format::Word] {
            let snapshot = Snapshot::capture(port.clone(), port.status().unwrap().revision, Some(markdown.clone())).unwrap();
            let name = format!("{case}.{}", format.extension());
            let target = folder.0.join(&name);
            let result = export(format, snapshot, &target, case, appearance(), WindowRequest::default());
            let report = match result {
                Ok(report) => report,
                Err(error) => { failures.push(format!("{name}: {error}")); continue; }
            };
            assert!(report.warnings.is_empty(), "{name}: {:?}", report.warnings);
            let bytes = std::fs::read(target).unwrap();
            if format == Format::Word {
                let archive = zip::ZipArchive::new(std::io::Cursor::new(&bytes)).unwrap();
                assert_eq!(archive.file_names().map(Result::unwrap).filter(|path| path.starts_with("word/media/")).count(), unique, "{name}");
                let xml = contents(&bytes, "word/document.xml");
                assert_eq!(xml.matches("<w:drawing>").count(), 5, "{name}");
                assert!(xml.contains("END-OF-DOCUMENT"));
                for index in 0..5 {
                    assert!(xml.contains(&format!("descr=\"View {}\"", index + 1)));
                    assert!(xml.contains(&format!("cx=\"{}\"", (200 + index * 80) * 9525)));
                }
            } else {
                let images = regex::bytes::Regex::new(r"/Subtype\s*/Image\b").unwrap();
                assert_eq!(images.find_iter(&bytes).count(), unique, "{name}");
            }
            artifact(&name, &bytes);
        }
        port.close(true).unwrap();
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn cancellation_and_invalid_extension_never_replace_existing_file() {
    let folder = Folder::new(); let old = b"existing output";
    for format in [Format::Pdf, Format::Word, Format::Png, Format::HtmlWithOutline] {
        let path = folder.0.join(format!("old.{}", format.extension())); std::fs::write(&path, old).unwrap();
        let port = NativeWindowPort::open(folder.0.join(format!("session-{}", format.extension())), "cancel-test".into(), None, Some("原文".into())).unwrap();
        let revision = port.status().unwrap().revision; let snapshot = Snapshot::capture(port.clone(), revision, None).unwrap();
        let request = WindowRequest::default(); request.cancel();
        assert!(export(format, snapshot.clone(), &path, "取消", appearance(), request).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), old);
        let request = WindowRequest::default(); let job = Job::new(&request, format);
        let result = crate::file_system::write_file_atomically_checked(&path, |file| {
            file.write_all(b"new complete data").unwrap(); request.cancel(); Ok(())
        }, || job.check());
        assert!(result.is_err()); assert_eq!(std::fs::read(&path).unwrap(), old);
        let wrong = folder.0.join("wrong.md"); std::fs::write(&wrong, old).unwrap();
        assert!(export(format, snapshot.clone(), &wrong, "扩展名", appearance(), WindowRequest::default()).is_err());
        assert_eq!(std::fs::read(wrong).unwrap(), old); drop(snapshot); port.close(true).unwrap();
    }
    assert!(!std::fs::read_dir(&folder.0).unwrap().filter_map(Result::ok).any(|e| e.file_name().to_string_lossy().contains(".tmp")));
}

#[test]
fn nested_images_use_the_inner_url_without_changing_source() {
    let target = "https://example.invalid/folder/a_(b).jpg?x=2&y=3";
    let original = format!("![古籍]([{target}]({target}))");
    let request = WindowRequest::default();
    let job = Job::new(&request, Format::Pdf);
    let mut report = ExportReport::default();
    let model = model::parse(&original, &job, &mut report).unwrap();
    let Block::Paragraph(p) = &model.blocks[0] else { panic!("expected image paragraph") };
    let Content::Image(props) = &p.runs[0].content else { panic!("expected image") };
    assert_eq!(props.src, format!("[{target}]({target})"));
    assert_eq!(remote::url(&props.src).unwrap().as_str(), target);
}

#[test]
fn long_images_share_the_editor_decode_byte_checks() {
    let request = WindowRequest::default();
    let job = Job::new(&request, Format::Pdf);
    let mut report = ExportReport::default();
    let folder = Folder::new();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode(&vec![82; 1146 * 16380 * 3], 1146, 16380, image::ExtendedColorType::Rgb8).unwrap();
    std::fs::write(folder.0.join("tall.jpg"), jpeg).unwrap();
    let mut model = model::parse("![长图](tall.jpg)", &job, &mut report).unwrap();
    let media = media::prepare(&mut model, Some(&folder.0.join("n.md")), &appearance(), &job, &mut report).unwrap();
    assert_eq!(media.image_count(), 1, "{:?}", report.warnings);
}

#[test]
fn network_media_is_explicit_and_canceled_preparation_stops() {
    let request = WindowRequest::default(); let job = Job::new(&request, Format::Pdf); let mut report = ExportReport::default();
    let mut model = model::parse("![远程图片](https://example.invalid/image.png)\n", &job, &mut report).unwrap();
    assert_eq!(media::prepare(&mut model, None, &appearance(), &job, &mut report).unwrap().image_count(), 0);
    assert!(!report.warnings.is_empty());
    assert!(matches!(&model.blocks[0], Block::Paragraph(p) if matches!(&p.runs[0].content, Content::Text(s) if s.contains("远程图片")) && p.runs[0].style.link.is_some()));
    request.cancel(); assert!(media::prepare(&mut model, None, &appearance(), &job, &mut report).is_err());
}

#[test]
fn base64_html_pdf_word_and_png_preserve_real_images() {
    use image::ImageEncoder;
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(&[55,23,25,255],1,1,image::ExtendedColorType::Rgba8).unwrap();
    let url = crate::embedded_images::encode(&png).unwrap();
    let source = format!("![单图]({url}){{width=24px}}\r\n\r\n![引用][id]\r\n\r\n[id]: {url}\r\n\r\n<img src=\"{url}\" width=\"42\">");
    let folder = Folder::new();
    let port = NativeWindowPort::open(folder.0.join("session"),"images".into(),None,Some(source)).unwrap();
    for format in [Format::Html,Format::Pdf,Format::Word,Format::Png] {
        let path = folder.0.join(format!("export.{}", format.extension()));
        let snapshot = Snapshot::capture(port.clone(),0,None).unwrap();
        let report = export(format,snapshot,&path,"内嵌图片",appearance(),WindowRequest::default()).unwrap();
        let data = std::fs::read(&path).unwrap();
        match format {
            Format::Html => assert_eq!(String::from_utf8(data).unwrap().matches(&url).count(),3,"{:?}", report.warnings),
            Format::Pdf => assert!(String::from_utf8_lossy(&data).contains("/Image"),"{:?}",report.warnings),
            Format::Word => assert_eq!(contents(&data,"word/document.xml").matches("<w:drawing>").count(),3,"{:?}",report.warnings),
            Format::Png => assert!(image::load_from_memory(&data).unwrap().into_rgb8().pixels().any(|p| p.0 == [55, 23, 25])),
            Format::CleanMarkdown | Format::AnnotatedPdf | Format::HtmlWithOutline => unreachable!(),
        }
    }
    port.close(true).unwrap();
}

#[test]
fn custom_image_paths_export_from_shared_folder() {
    use crate::image_import::{self, ImageInput, ImageSettings};
    use image::ImageEncoder;
    let folder = Folder::new();
    let notes = folder.0.join("notes");
    std::fs::create_dir(&notes).unwrap();
    let document = notes.join("旅行.md");
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(&[55,23,25,255],1,1,image::ExtendedColorType::Rgba8).unwrap();
    let settings = ImageSettings::read(&serde_json::json!({
        "imageInsertStrategy": image_import::CUSTOM_STRATEGY,
        "customImagePath": "../共享 图片/${filename}",
    }));
    let input = ImageInput::Bytes { name: "photo.png".into(), bytes: png.clone().into() };
    let mut imported = image_import::import_inputs(vec![input], &document, &settings, &Default::default()).unwrap();
    let src = imported.images.pop().unwrap().src;
    assert!(src.starts_with("../"));
    let source = format!("![图片](<{src}>)");
    let port = NativeWindowPort::open(folder.0.join("session"), "custom-image-export".into(), None, Some(source)).unwrap();
    for format in [Format::Html, Format::Pdf, Format::Word, Format::Png] {
        let path = folder.0.join(format!("export.{}", format.extension()));
        let snapshot = Snapshot::capture(port.clone(), 0, Some(document.clone())).unwrap();
        let report = export(format, snapshot, &path, "自定义图片路径", appearance(), WindowRequest::default()).unwrap();
        let data = std::fs::read(&path).unwrap();
        match format {
            Format::Html => assert!(String::from_utf8(data).unwrap().contains(&crate::embedded_images::encode(&png).unwrap())),
            Format::Pdf => assert!(String::from_utf8_lossy(&data).contains("/Image")),
            Format::Word => assert!(contents(&data, "word/document.xml").contains("<w:drawing>")),
            Format::Png => assert!(image::load_from_memory(&data).unwrap().into_rgb8().pixels().any(|p| p.0 == [55, 23, 25])),
            Format::CleanMarkdown | Format::AnnotatedPdf | Format::HtmlWithOutline => unreachable!(),
        }
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    }
    port.close(true).unwrap();
}

fn export_html_sample(source: &str, format: Format, name: &str) -> String {
    let folder = Folder::new();
    let port = NativeWindowPort::open(folder.0.join("session"), "html-outline".into(), None, Some(source.into())).unwrap();
    let path = folder.0.join(name);
    export(format, Snapshot::capture(port.clone(), 0, None).unwrap(), &path, "离线阅读指南", appearance(), WindowRequest::default()).unwrap();
    let markup = std::fs::read_to_string(path).unwrap();
    artifact(name, markup.as_bytes());
    port.close(true).unwrap();
    markup
}

#[test]
fn html_export_outline_links_to_rendered_headings_only_when_requested() {
    let source = r#"---
title: 示例元数据
---
# 离线阅读指南

这份文档可以保存到本地。点击文档大纲中的标题，直接跳到相应章节。

## 阅读

宽屏上，大纲在正文右侧。缩小窗口后，可以点击顶部的「文档大纲」展开目录。

#### **示例** 与 `a < b`

下面的代码块里也有井号，它属于脚本注释。

```bash
# 脚本注释
echo "Hello"
```

## 阅读

同名标题也有独立链接。点击大纲中第二个「阅读」，会定位到这里。

### 打印

打印时隐藏大纲，保留正文。

## 分享

把这一个 HTML 文件发给读者，就可以在离线时使用目录。
"#;
    let plain = export_html_sample(source, Format::Html, "plain.htm");
    assert!(!plain.contains("nomo-outline") && !plain.contains("<nav"));
    let markup = export_html_sample(source, Format::HtmlWithOutline, "outline.html");
    fn body(s: &str) -> &str { s.split_once("<main").unwrap().1.split_once("</main>").unwrap().0 }
    assert_eq!(body(&plain), body(&markup));
    let (_, nav) = markup.split_once("<nav class=\"nomo-outline\" aria-label=\"文档大纲\">").unwrap();
    assert!(nav.contains("<ol><li><a href=\"#离线阅读指南\">离线阅读指南</a><ol><li><a href=\"#阅读\">阅读</a><ol>"));
    assert!(nav.contains(">示例 与 a &lt; b</a></li></ol></li><li><a href=\"#阅读-2\">阅读</a>"));
    assert_eq!(nav.matches("<a href=").count(), 6);
    assert_eq!(nav.matches("<ol>").count(), nav.matches("</ol>").count());
    for link in nav.split("href=\"#").skip(1) {
        let id = link.split_once('"').unwrap().0;
        assert_eq!(markup.matches(&format!(" id=\"{id}\"")).count(), 1, "{id}");
    }
    assert!(!nav.contains("脚本注释") && !markup.contains("示例元数据") && !markup.contains("<script"));
    assert!(markup.contains("@media print") && markup.contains("input:not(:checked) ~ div"));
}

#[test]
fn html_export_outline_preserves_safe_html_anchors_and_skips_hidden_content() {
    let source = r##"<h2 id="notes"><em>笔记</em> &amp; 资料</h2>

# Notes

<script><h2>隐藏标题</h2></script>

<h3 id="a%20b">字面百分号</h3>

<h3>附录</h3>
"##;
    let markup = export_html_sample(source, Format::HtmlWithOutline, "raw-headings.html");
    let (main, nav) = markup.split_once("<nav ").unwrap();
    assert!(main.contains("<h2 id=\"notes\">") && nav.contains("href=\"#notes\">笔记 &amp; 资料</a>"));
    assert!(main.contains("<h1 id=\"notes-2\">") && nav.contains("href=\"#notes-2\">Notes</a>"));
    assert!(main.contains("id=\"a%20b\"") && nav.contains("href=\"#a%2520b\""));
    assert!(main.contains("id=\"nomo_html_4\"") && nav.contains("href=\"#nomo_html_4\">附录</a>"));
    assert!(!markup.contains("隐藏标题") && !nav.contains("<em>"));
    assert!(!nav.contains("</ol><ol>"), "跳回一级标题时应复用根列表");
}

#[test]
fn html_export_outline_bounds_multibyte_labels_without_truncating_the_heading() {
    let title = format!("{}🌱 **结尾**", "树".repeat(341));
    let markup = export_html_sample(&format!("# {title}\n"), Format::HtmlWithOutline, "long-title.html");
    let (main, nav) = markup.split_once("<nav ").unwrap();
    assert!(main.contains("🌱 <strong>结尾</strong>"));
    assert!(nav.contains("🌱…</a>"));
    assert_eq!(nav.matches('…').count(), 1);
}

#[test]
fn html_export_outline_omits_empty_navigation() {
    let markup = export_html_sample("#\n\n正文\n\n```md\n# 代码\n```\n", Format::HtmlWithOutline, "no-headings.html");
    assert!(markup.contains("正文") && markup.contains("代码"));
    assert!(!markup.contains("<nav ") && !markup.contains("nomo_outline_toggle"));
}

#[test]
fn html_output_nested_styles_and_suppressed_content_are_shared_by_exports() {
    let request = WindowRequest::default();
    let job = Job::new(&request, Format::Pdf);
    let mut report = ExportReport::default();
    let source = r#"<script>
secret
<img src="hidden.png">
</script>

<!-- markdownlint-disable MD033 -->

<h2 align="center"><span style="font-size:150%;font-weight:700"><span style="font-style:italic;text-decoration:underline">标题</span>外层</span>原文</h2>

<foo><kbd>Ctrl</kbd> <ins>插入</ins></foo>

<a href="jav&#97;script:noop()" onclick="run()">保留文字</a>
"#;
    let model = model::parse(source, &job, &mut report).unwrap();
    let paragraphs = model.blocks.iter().filter_map(|b| if let Block::Paragraph(p) = b { Some(p) } else { None }).collect::<Vec<_>>();
    let heading = paragraphs.iter().find(|p| p.heading == 2).unwrap();
    assert_eq!(heading.align, pulldown_cmark::Alignment::Center);
    let find = |label: &str| heading.runs.iter().find(|r| r.label() == label).unwrap().style.clone();
    let style = find("标题");
    assert!(style.bold && style.italic && style.underline && style.font_scale == 1500);
    let outer = find("外层");
    assert!(outer.bold && !outer.italic && !outer.underline && outer.font_scale == 1500);
    assert!(!find("原文").bold);
    let text = paragraphs.iter().flat_map(|p| &p.runs).map(model::Run::label).collect::<String>();
    assert!(text.contains("Ctrl") && text.contains("保留文字") && !text.contains("secret") && !text.contains("markdownlint"), "{text}");

    let folder = Folder::new();
    let port = NativeWindowPort::open(folder.0.join("session"), "html-output".into(), None, Some(source.to_owned())).unwrap();
    let path = folder.0.join("output.html");
    export(Format::Html, Snapshot::capture(port.clone(), 0, None).unwrap(), &path, "测试", appearance(), WindowRequest::default()).unwrap();
    let markup = std::fs::read_to_string(path).unwrap();
    for expected in ["<kbd>Ctrl</kbd>", "<ins>插入</ins>", "font-weight:bold", "font-style:italic", "保留文字"] {
        assert!(markup.contains(expected), "missing {expected}");
    }
    for forbidden in ["<foo", "markdownlint", "secret", "hidden.png", "onclick", "javascript:", "<script"] {
        assert!(!markup.contains(forbidden), "found {forbidden}");
    }
    port.close(true).unwrap();
}
