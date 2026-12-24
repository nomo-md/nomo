use super::*;

fn render(folder: &Folder, snapshot: Arc<Snapshot>, name: &str, theme: Theme) -> image::RgbImage {
    let target = folder.0.join(name);
    let style = Appearance { theme, line_height: 1.75, ..appearance() };
    let report = export(Format::Png, snapshot, &target, "环湖骑行", style, WindowRequest::default()).unwrap();
    assert_eq!(report.pdf_reviews, 0);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let bytes = std::fs::read(target).unwrap();
    artifact(name, &bytes);
    let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).unwrap().into_rgb8();
    assert_eq!(image.width(), 1080);
    image
}

#[test]
fn png_draws_text_embedded_image_quote_and_table_in_the_current_theme() {
    // 纯色图层用于检测漏图和通道顺序，不依赖系统字体的逐像素结果。
    let lake = crate::embedded_images::encode(br##"<svg xmlns="http://www.w3.org/2000/svg" width="624" height="200">
        <path fill="#f5e7c4" d="M0 0H624V200H0Z"/>
        <circle fill="#f59859" cx="429" cy="66" r="35"/>
        <path fill="#9ac3b5" d="M0 54L94 30 215 84 305 56 398 97 470 82 600 30 624 34V134H0Z"/>
        <path fill="#498d83" d="M0 61Q106 36 314 126Q555 92 624 48V149H0Z"/>
        <path fill="#72afa9" d="M0 124H624V200H0Z"/>
        <path fill="#225955" d="M0 85Q77 87 191 132H0ZM624 96Q521 101 464 127H624ZM282 158H340L331 165H291Z"/>
        <path fill="#fff7e0" d="M312 101L283 153H312ZM317 119L336 153H317Z"/>
        <path stroke="#fff7e0" stroke-width="2" d="M366 132h90m-65 7h74m-95 9h43m11 0h18m-54 10h64m-34 11h38m-154 2h31m-238-12h90m28-11h33"/>
    </svg>"##).unwrap();
    let source = format!("# 周六，去湖边骑车\n\n早上在北门集合，沿湖骑一圈。全程约 **18 公里**，中途留半小时，在水杉林边吃早餐。\n\n\
        ![清晨的湖面]({lake})\n\n> 过桥后靠左走，右边的小路通往停车场。\n\n\
        ## 沿途停靠点\n\n| 时间 | 地点 | 安排 |\n| --- | --- | --- |\n| 07:30 | 公园北门 | 检查车况 |\n\
        | 08:15 | 水杉林 | 吃早餐，拍照 |\n| 09:30 | 公园北门 | 还车，返程 |\n\n\
        ## 出发前\n\n带上头盔和水，提前下载 `环湖路线.gpx`。如果早上还在下雨，就改到周日。\n");
    artifact("ride.md", source.as_bytes());
    let folder = Folder::new();
    let port = NativeWindowPort::open(folder.0.join("session"), "ride".into(), None, Some(source)).unwrap();
    for (name, theme) in [("ride-light.png", Theme::light()), ("ride-dark.png", Theme::dark())] {
        let bg = layout::rgb_bytes(theme.document_bg);
        let heading = layout::rgb_bytes(theme.heading);
        let quote = layout::rgb_bytes(theme.quote_border);
        let snapshot = Snapshot::capture(port.clone(), 0, None).unwrap();
        let image = render(&folder, snapshot, name, theme);
        assert!(image.height() > 1000 && image.height() < 2500);
        assert!(image.rows().take(72).flatten().all(|p| p.0 == bg));
        assert!(image.rows().skip(72).take(130).flatten().any(|p| p.0 == heading));
        assert!(image.pixels().any(|p| p.0 == [245, 152, 89]), "missing sun in {name}");
        // 满宽插图左右各留 72 像素，检查实际色块边界。
        let y = (0..image.height()).find(|&y| image.get_pixel(540, y).0 == [114, 175, 169]).unwrap();
        assert_eq!(image.get_pixel(71, y).0, bg);
        assert_eq!(image.get_pixel(1008, y).0, bg);
        assert!(image.get_pixel(73, y).0 != bg && image.get_pixel(1006, y).0 != bg);
        // 湖面下方的引用竖线与表格横线均应完整保留。
        let below = (y..image.height()).rfind(|&r| image.get_pixel(540, r).0 == [114, 175, 169]).unwrap() + 5;
        assert!((below..image.height()).filter(|&r| image.get_pixel(74, r).0 == quote).count() > 40, "missing quote bar in {name}");
        let widths = image.rows().skip(below as usize).map(|row| row.filter(|p| p.0 != bg).count());
        assert!(widths.filter(|&width| width > 900).count() >= 5, "missing table grid in {name}");
        assert!(image.rows().skip((image.height() - 72) as usize).flatten().all(|p| p.0 == bg));
    }
    port.close(true).unwrap();
}

#[test]
fn png_uses_the_captured_revision_and_omits_private_notes() {
    let folder = Folder::new();
    let source = "周六去湖边。\n";
    let private = "周六去湖边。<!-- 内部备注 -->\n";
    let mut book = crate::reviews::Book { body_len: private.len() as u64, ..Default::default() };
    book.attach(None, 0.."周六".len() as u64, false, "待确认", |from, len| {
        Ok(private.as_bytes()[from as usize..][..len].to_vec())
    }).unwrap();
    let path = folder.0.join("notes.md");
    std::fs::write(&path, format!("{private}{}", book.encode(true).unwrap())).unwrap();
    let port = NativeWindowPort::open(folder.0.join("session"), "notes".into(), Some(path.clone()), None).unwrap();
    let revision = port.status().unwrap().revision;
    let snapshot = Snapshot::capture(port.clone(), revision, Some(path)).unwrap();
    assert!(snapshot.has_pdf_reviews());
    port.submit(DocumentTransaction {
        base_revision: revision, operation_id: "append".into(), history_group_id: "append".into(),
        edits: vec![SourceEdit { from_byte: 0, to_byte: 0, inserted_text: "新增一段。\n\n".into() }],
        selection_before: DocumentSelection::default(), selection_after: DocumentSelection::default(), template_update: None,
    }).unwrap();
    let before = port.status().unwrap();
    let actual = render(&folder, snapshot, "notes.png", Theme::light());
    let after = port.status().unwrap();
    assert_eq!((after.revision, after.can_undo), (before.revision, before.can_undo));
    port.close(true).unwrap();

    let clean = NativeWindowPort::open(folder.0.join("plain"), "plain".into(), None, Some(source.into())).unwrap();
    let expected = render(&folder, Snapshot::capture(clean.clone(), 0, None).unwrap(), "plain.png", Theme::light());
    assert!(actual == expected, "private notes or later edits changed exported pixels");
    clean.close(true).unwrap();
}

#[test]
fn png_keeps_all_code_lines_and_the_end_marker_without_page_gaps() {
    let folder = Folder::new();
    let mut source = String::from("```rust\n");
    for i in 1..=64 { source.push_str(&format!("let point_{i} = ({i}, {});\n", i * 2)); }
    source.push_str("```\n\n<span style=\"color:#b85622\">终点</span>\n");
    let port = NativeWindowPort::open(folder.0.join("session"), "long".into(), None, Some(source)).unwrap();
    let image = render(&folder, Snapshot::capture(port.clone(), 0, None).unwrap(), "continuous.png", Theme::light());
    assert!(image.height() > 3000);
    let mut tail = image.rows().skip((image.height() - 220) as usize).flatten();
    assert!(tail.any(|p| p.0 == [184, 86, 34]), "lost last paragraph");
    // 每行仅有一个 let，按高亮色统计可见代码行，同时检查不会在 A4 页边界留白。
    let keyword = layout::rgb_bytes(Theme::light().code_keyword);
    let mut last = None;
    let mut lines = 0;
    for (y, mut row) in image.rows().enumerate() {
        if row.any(|p| p.0 == keyword) {
            if last.is_none_or(|prev| y - prev > 10) { lines += 1; }
            assert!(last.is_none_or(|prev| y - prev < 144), "unexpected page break in continuous document");
            last = Some(y);
        }
    }
    assert_eq!(lines, 64);
    port.close(true).unwrap();
}

fn png_page_text(source: &str) -> Vec<String> {
    let request = WindowRequest::default();
    let job = Job::new(&request, Format::Png);
    let mut report = ExportReport::default();
    let model = model::parse(source, &job, &mut report).unwrap();
    // 保留实际图宽和上下边距，缩短到 100 pt 的正文区域以稳定触发分图。
    let sheet = layout::Sheet { height: 148.0, ..png::SHEET };
    let pages = layout::paginate(&model, &Default::default(), &appearance(), sheet, &job, &mut report).unwrap();
    pages.pages.iter().map(|page| {
        let mut text = String::new();
        for draw in page {
            let layout::Draw::Item { item, y, .. } = draw else { continue };
            let layout::ItemKind::Text { text: part, .. } = &item.kind else { continue };
            if text.is_empty() { assert_eq!(*y, sheet.margin, "分图后首行应回到上边距"); }
            assert!(y + item.height <= sheet.height - sheet.margin);
            text.push_str(part);
        }
        text
    }).collect()
}

#[test]
fn png_keeps_heading_with_the_entire_first_paragraph_when_it_fits() {
    // 前段占 22.8 pt，标题含间距占 36.6 pt，正文每行 18 pt。
    assert_eq!(png_page_text("F\n\n## H\n\nA  \nB"), ["FHAB"]);
    assert_eq!(png_page_text("F\n\n## H\n\nA  \nB  \nC"), ["F", "HABC"]);
    assert_eq!(png_page_text("F\n\n## H\n\n### S\n\nA"), ["F", "HSA"]);
}

#[test]
fn png_keeps_heading_with_the_start_of_an_oversized_paragraph() {
    // 首段本身能放下，但加上标题已超过整张图的可用高度。
    assert_eq!(png_page_text("## H\n\nA  \nB  \nC  \nD"), ["HABC", "D"]);
}

#[test]
fn png_splits_by_paragraph_without_overwriting_an_existing_numbered_file() {
    let folder = Folder::new();
    let target = folder.0.join("周记.png");
    let second = folder.0.join("周记-02.png");
    let last = folder.0.join("周记-03.png");
    // 400 个短段落在默认字号、1.5 倍行距下超过两张，结尾标志必须出现在第三张。
    let source = "本周记录\n\n".repeat(400) + "<span style=\"color:#b85622\">到此结束</span>";
    let port = NativeWindowPort::open(folder.0.join("session"), "split".into(), None, Some(source)).unwrap();
    let run = || export(Format::Png, Snapshot::capture(port.clone(), 0, None).unwrap(), &target,
        "周记", appearance(), WindowRequest::default());
    std::fs::write(&target, b"first").unwrap();
    std::fs::write(&last, b"third").unwrap();
    assert!(run().is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"first");
    assert_eq!(std::fs::read(&last).unwrap(), b"third");
    assert!(!second.exists(), "an earlier page leaked after a later conflict");
    std::fs::remove_file(&last).unwrap();
    assert_eq!(run().unwrap().png_count, 3);
    for (index, path) in [&target, &second, &last].into_iter().enumerate() {
        let image = image::open(path).unwrap().into_rgb8();
        assert_eq!(image.width(), 1080);
        assert!((145..=12_000).contains(&image.height()));
        assert_eq!(image.pixels().any(|p| p.0 == [184, 86, 34]), index == 2);
    }
    port.close(true).unwrap();
}
