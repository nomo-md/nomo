use super::*;
use crate::nomo_mark::protocol::{DocumentWindow, WindowContext};

fn parse(text: &str) -> ParsedWindow {
    ParsedWindow::parse(DocumentWindow {
        document_id: "clipboard-test".into(), revision: 0, from_byte: 0,
        to_byte: text.len() as u64, text: text.into(), inline_templates: Vec::new(),
    }, "clipboard-test", 0, WindowContext::Complete).unwrap()
}

#[test]
fn clipboard_preflight_uses_source_size_only_when_the_range_cannot_shrink() {
    let limit = super::super::clipboard_fragment::MAX_BYTES as u64;
    assert!(!exceeds_budget_before_read(0..limit, true, limit));
    assert!(exceeds_budget_before_read(0..limit + 1, true, limit + 1));
    assert!(exceeds_budget_before_read(7..limit + 8, false, limit + 9));
    assert!(!exceeds_budget_before_read(7..limit + 8, true, limit + 9));
}

#[test]
fn clipboard_partial_nested_code_separates_text_and_formatting() {
    let parsed = parse("before **`hello`** after");
    let start = parsed.source.find("ell").unwrap();
    let payload = selected(&parsed, start..start + 3, CopyFormat::Readable).unwrap();
    assert_eq!(payload.text, "ell");
    assert_eq!(payload.source, "**`ell`**");
    assert_eq!(payload.html, "<p><strong><code>ell</code></strong></p>");
    assert_eq!(selected(&parsed, start..start + 3, CopyFormat::MarkdownOnly).unwrap().text, "**`ell`**");
    let rich = super::super::clipboard_fragment::encode(&payload.text, &payload.html, &payload.source).unwrap();
    assert_eq!(from_rich_clipboard(&payload.text, &rich), "**`ell`**");
}

#[test]
fn clipboard_partial_selection_omits_adjacent_hidden_markers() {
    for (source, end_marker, expected, expected_html) in [
        ("<strong>a</strong><strong>b*c</strong><strong>d*ef</strong>", "c", "<strong>b*c*</strong>", "<p><strong>b<em>c</em></strong></p>"),
        ("<strong>a</strong><em>bc</em><u>d</u>", "<u>", "<em>bc</em>", "<p><em>bc</em></p>"),
    ] {
        let parsed = parse(source);
        let start = source.find("</strong>").unwrap();
        let end = source.find(end_marker).unwrap() + end_marker.len();
        for format in [CopyFormat::Readable, CopyFormat::Markdown, CopyFormat::MarkdownOnly] {
            let payload = selected(&parsed, start..end, format).unwrap();
            assert_eq!(payload.text, if format == CopyFormat::Readable { "bc" } else { expected });
            if format != CopyFormat::MarkdownOnly {
                assert_eq!(payload.source, expected);
                assert_eq!(payload.html, expected_html);
                let rich = super::super::clipboard_fragment::encode(&payload.text, &payload.html, &payload.source).unwrap();
                assert_eq!(from_rich_clipboard(&payload.text, &rich), expected);
            }
        }
    }
}

#[test]
fn clipboard_default_format_retains_rich_data_and_explicit_copy_is_fixed() {
    let parsed = parse("before **`hello`** after");
    let start = parsed.source.find("ell").unwrap();
    for default_markdown in [false, true] {
        let format = CopyFormat::for_command(false, default_markdown);
        let ordinary = selected(&parsed, start..start + 3, format).unwrap();
        assert_eq!(ordinary.text, if default_markdown { "**`ell`**" } else { "ell" });
        assert_eq!(ordinary.html, "<p><strong><code>ell</code></strong></p>");
        assert_eq!(ordinary.source, "**`ell`**");
        let rich = super::super::clipboard_fragment::encode(&ordinary.text, &ordinary.html, &ordinary.source).unwrap();
        assert_eq!(from_rich_clipboard(&ordinary.text, &rich), "**`ell`**");

        let explicit = selected(&parsed, start..start + 3, CopyFormat::for_command(true, default_markdown)).unwrap();
        assert_eq!(explicit.text, "**`ell`**");
        assert!(explicit.html.is_empty());
        assert!(explicit.source.is_empty());
    }
}

#[test]
fn clipboard_code_symbols_and_unicode_remain_literal() {
    let parsed = parse("**`中😀 *x* #tag \\path`**");
    let start = parsed.source.find('😀').unwrap();
    let end = parsed.source.find("path").unwrap() + 4;
    let copied = selected(&parsed, start..end, CopyFormat::Readable).unwrap();
    assert_eq!(copied.text, "😀 *x* #tag \\path");
    assert!(copied.html.contains("<code>😀 *x* #tag \\path</code>"));
}

#[test]
fn clipboard_partial_code_with_literal_ticks_has_safe_delimiters() {
    let source = "**`` `x` tail ``**";
    let parsed = parse(source);
    let start = source.find("`x").unwrap();
    let copied = selected(&parsed, start..start + 3, CopyFormat::Readable).unwrap();
    assert_eq!(copied.text, "`x`");
    assert_eq!(copied.html, "<p><strong><code>`x`</code></strong></p>");
    let reparsed = parse(&copied.source);
    assert_eq!(selected(&reparsed, 0..copied.source.len(), CopyFormat::Readable).unwrap().text, copied.text);
}

#[test]
fn clipboard_inline_padding_is_not_visible_content() {
    for (source, expected) in [
        ("` hello `", "hello"),
        ("`  hello  `", " hello "),
        ("`   `", "   "),
        ("`中\r\n😀`", "中 😀"),
        ("`` `x` ``", "`x`"),
    ] {
        let parsed = parse(source);
        assert_eq!(selected(&parsed, 0..source.len(), CopyFormat::Readable).unwrap().text, expected, "{source:?}");
    }
}

#[test]
fn clipboard_repeated_rich_paste_does_not_accumulate_spaces() {
    let original = "**`hello`**";
    let mut source = original.to_string();
    for _ in 0..20 {
        let parsed = parse(&source);
        let payload = selected(&parsed, 0..source.len(), CopyFormat::Readable).unwrap();
        assert_eq!(payload.text, "hello");
        let html = super::super::clipboard_fragment::encode(&payload.text, &payload.html, &payload.source).unwrap();
        source = from_rich_clipboard(&payload.text, &html);
        assert_eq!(source, original);
    }
}

#[test]
fn clipboard_external_code_html_roundtrips_without_padding_growth() {
    for text in ["hello", " hello ", "   ", "`x`", "中😀", "a  b"] {
        let html_source = format!("<p><code>{}</code></p>", html_escape::encode_text(text));
        let mut source = from_html(&html_source);
        for _ in 0..10 {
            let parsed = parse(&source);
            let copied = selected(&parsed, 0..source.len(), CopyFormat::Readable).unwrap();
            assert_eq!(copied.text, text);
            let next = from_html(&copied.html);
            assert_eq!(next, source);
            source = next;
        }
    }
}

#[test]
fn clipboard_code_block_selection_preserves_indent_crlf_and_literals() {
    let source = "```rust\r\n  let x = \"*中*\";\r\n\tprint(x);\r\n```\r\n";
    let parsed = parse(source);
    let start = source.find("  let").unwrap();
    let end = source.find("\r\n```").unwrap();
    let payload = selected(&parsed, start..end, CopyFormat::Readable).unwrap();
    assert_eq!(payload.text, &source[start..end]);
    assert!(payload.html.starts_with("<pre><code>"));
    assert!(!payload.html.contains("<em>"));
}

#[test]
fn clipboard_nested_code_excludes_container_markers() {
    let source = "> ```text\r\n> alpha\r\n>   beta\r\n> ```";
    let parsed = parse(source);
    let start = source.find("alpha").unwrap();
    let end = source.find("beta").unwrap() + 4;
    let payload = selected(&parsed, start..end, CopyFormat::Readable).unwrap();
    assert_eq!(payload.text, "alpha\r\n  beta");
    assert!(!payload.source.contains("\r\n>"));
}

#[test]
fn clipboard_plain_projection_handles_headings_links_and_escapes() {
    let source = "# Title\n\n**bold** [site](https://example.com) \\*literal\\* &amp; `a*b`";
    let parsed = parse(source);
    let payload = selected(&parsed, 0..source.len(), CopyFormat::Readable).unwrap();
    assert_eq!(payload.text, "Title\nbold site *literal* & a*b");
    assert!(payload.html.contains("<a href=\"https://example.com\">site</a>"));
}

#[test]
fn clipboard_plain_paste_escapes_markdown_without_erasing_characters() {
    let text = "**bold** [a] `code`\nx";
    let source = literal_paragraphs(text);
    let parsed = parse(&source);
    assert_eq!(selected(&parsed, 0..source.len(), CopyFormat::Readable).unwrap().text, text);
}

#[test]
fn clipboard_invalid_internal_fragment_falls_back_to_html() {
    let html = "<p><code>hello</code></p><!--Nomo-Clipboard:2:unknown-->";
    assert_eq!(from_rich_clipboard("hello", html), "`hello`");
}

#[test]
fn clipboard_internal_math_keeps_original_delimiters() {
    for source in [r"\(x^2\)", "$x^2$", "\\[\nx^2\n\\]"] {
        let parsed = parse(source);
        let copied = selected(&parsed, 0..source.len(), CopyFormat::Readable).unwrap();
        let html = super::super::clipboard_fragment::encode(&copied.text, &copied.html, &copied.source).unwrap();
        assert_eq!(from_rich_clipboard(&copied.text, &html), source);
    }
}

#[test]
fn clipboard_semantic_selection_spans_loaded_groups() {
    use crate::nomo_mark::{native_port::NativeWindowPort, session_window::WindowRequest};
    let root = std::env::temp_dir().join(format!("nomo-semantic-clipboard-{}", std::process::id()));
    let source = (0..180).map(|i| format!("**段落{i}😀**\r\n\r\n")).collect::<String>();
    let port = NativeWindowPort::open(root.clone(), "semantic-clipboard".into(), None, Some(source.clone())).unwrap();
    let request = WindowRequest::default();
    let groups = port.window_groups(0, &[], &request).unwrap();
    assert!(groups.len() > 1);
    let ordinary = from_session(&port, 0, 0..source.len() as u64, CopyFormat::Readable, &request).unwrap();
    assert!(!ordinary.text.contains("**"));
    assert!(ordinary.text.contains("段落179😀"));
    assert_eq!(ordinary.source, source);
    let default_markdown = from_session(&port, 0, 0..source.len() as u64, CopyFormat::Markdown, &request).unwrap();
    assert_eq!(default_markdown.text, source);
    assert_eq!(default_markdown.source, source);
    assert_eq!(default_markdown.html, ordinary.html);
    let markdown = from_session(&port, 0, 0..source.len() as u64, CopyFormat::MarkdownOnly, &request).unwrap();
    assert_eq!(markdown.text, source);
    assert!(markdown.html.is_empty());
    let cancelled = WindowRequest::default();
    cancelled.cancel();
    assert!(from_session(&port, 0, 0..source.len() as u64, CopyFormat::Readable, &cancelled).is_err());
    port.close(true).unwrap();
    drop(port);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn base64_only_allowed_in_valid_image_sources() {
    use image::ImageEncoder;
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(&[255,23,25,255],1,1,image::ExtendedColorType::Rgba8).unwrap();
    let url = crate::embedded_images::encode(&png).unwrap();
    let html = html(&format!("![红]({url})"));
    assert!(html.contains(&url));
    assert!(from_html(&html).contains(&url));
    assert!(!sanitize_html(&format!("<a href=\"{url}\">a</a>")).contains("data:"));
    assert!(!sanitize_html("<img src=\"data:image/png;base64,SGVsbG8=\">").contains("data:"));
}

#[test]
fn html_output_filters_raw_text_across_markdown_events_and_keeps_safe_children() {
    let source = "<script>\n<img src=\"hidden.png\">\nsecret\n</script>\n\n<foo><kbd>Ctrl</kbd> <ins>留下</ins></foo>\n";
    for rich in [html(source), sanitize_html(source)] {
        for forbidden in ["<script", "hidden.png", "secret", "<foo"] {
            assert!(!rich.contains(forbidden), "{rich}");
        }
        assert!(rich.contains("<kbd>Ctrl</kbd>") && rich.contains("<ins>留下</ins>"), "{rich}");
    }
    let unsafe_link = r#"<a href="jav&#97;script:noop()" onclick="run()">文字</a>"#;
    assert_eq!(from_html(unsafe_link), "文字");
    let markup = sanitize_html(r#"<svg><svg></svg><img src="hidden.png"></svg><img src="badge.svg" width="50000" height="26" align="absmiddle" loading="lazy" onerror="run()">"#);
    for expected in ["badge.svg", "width=\"2400\"", "height=\"26\"", "align=\"absmiddle\""] {
        assert!(markup.contains(expected), "{markup}");
    }
    assert!(!markup.contains("hidden.png") && !markup.contains("onerror") && !markup.contains("loading"));
}

#[test]
fn html_external_paste_prunes_only_redundant_spans_and_keeps_internal_source() {
    let source = r#"<span data-id="123"><span style="padding:1px">文字</span><span style="color:red"></span></span>"#;
    assert_eq!(from_html(source), "文字");
    let rich = super::super::clipboard_fragment::encode("文字", &html(source), source).unwrap();
    assert_eq!(from_rich_clipboard("文字", &rich), source);
    let nested = from_html(r#"<span><span style="color:red;font-weight:700">红</span>黑</span>"#);
    assert_eq!(nested.matches("<span").count(), 1, "{nested}");
    assert!(nested.contains("font-weight:bold") && nested.contains("color:#ff0000ff") && nested.ends_with("红</span>黑"));
    let aligned = from_html(r#"<p align="center" class="Word"><a href="https://example.org/" style="text-decoration:none;" onclick="x">链接</a></p>"#);
    assert!(aligned.contains("align=\"center\"") && aligned.contains("text-decoration:none") && !aligned.contains("onclick"));
}

#[test]
fn html_partial_copy_orders_hidden_tags_and_markdown_by_source() {
    for (source, expected) in [
        ("**<span style='color:red'><kbd>ABC</kbd></span>**", "**<span style='color:red'><kbd>B</kbd></span>**"),
        ("<span style='color:red'>**ABC**</span>", "<span style='color:red'>**B**</span>"),
        ("<code>ABC</code>", "<code>B</code>"),
    ] {
        let parsed = parse(source);
        let start = source.find('B').unwrap();
        let copied = selected(&parsed, start..start + 1, CopyFormat::Readable).unwrap();
        assert_eq!(copied.text, "B");
        assert_eq!(copied.source, expected);
    }
}

#[test]
fn html_list_paste_keeps_bullet_inline_with_paragraph_and_preserves_nesting() {
    let chatgpt = concat!(
        "<ul>\n",
        "  <li>\n    <p data-start=\"1\" data-end=\"12\"><strong>要点</strong>：第一项</p>\n  </li>\n",
        "  <li>\n    <p>第二项</p>\n",
        "    <ul>\n      <li><p>子项一</p></li>\n      <li><p>子项二</p></li>\n    </ul>\n",
        "  </li>\n",
        "</ul>"
    );
    assert_eq!(
        from_html(chatgpt),
        "- **要点**：第一项\n- 第二项\n  - 子项一\n  - 子项二"
    );
    let ordered = "<ol>\n<li><p>第一步</p></li>\n<li><p>第二步</p><p>补充说明</p></li>\n</ol>";
    assert_eq!(from_html(ordered), "1. 第一步\n2. 第二步\n\n   补充说明");
}

#[test]
fn html_list_paste_aligns_children_and_paragraphs_with_each_ordered_marker() {
    let original = concat!(
        r#"<ol start="9"><li><p>甲</p><p>补充</p></li>"#,
        "<li><p>乙</p><ul><li>子项</li></ul><p>尾注</p></li></ol>"
    );
    let markdown = from_html(original);
    assert_eq!(markdown, "9. 甲\n\n   补充\n10. 乙\n    - 子项\n\n    尾注");
    assert_eq!(html(&markdown), original);
    assert_eq!(from_html("<ul><li>甲<ol><li>乙<ul><li>丙</li></ul>丁</li></ol></li></ul>"),
        "- 甲\n  1. 乙\n     - 丙\n\n     丁");
}

#[test]
fn paste_autolink_recognizes_bare_urls_in_share_text_without_breaking_markdown() {
    let bilibili = "【【4K】Rust 教程-哔哩哔哩】 https://b23.tv/AbCdEfG";
    assert_eq!(
        autolink_urls(bilibili),
        "【【4K】Rust 教程-哔哩哔哩】 [https://b23.tv/AbCdEfG](https://b23.tv/AbCdEfG)"
    );
    let with_punct = "参考 https://en.wikipedia.org/wiki/Rust_(programming_language)，和 https://example.com/a.";
    assert_eq!(
        autolink_urls(with_punct),
        "参考 [https://en.wikipedia.org/wiki/Rust_(programming_language)](https://en.wikipedia.org/wiki/Rust_%28programming_language%29)，和 [https://example.com/a](https://example.com/a)."
    );
    let existing = "[Nomo](https://github.com/nomo-md/nomo) `<https://a.com>` `https://b.com` <https://c.com>\n```txt\nhttps://d.com\n```\n[ref]: https://e.com\n<a href=\"https://f.com\">f</a>";
    assert_eq!(autolink_urls(existing), existing);
    assert_eq!(single_url("  https://b23.tv/AbCdEfG  "), Some("https://b23.tv/AbCdEfG"));
    assert_eq!(single_url(bilibili), None);
}

#[test]
fn web_paste_code_keeps_literal_html_but_removes_highlighting() {
    let highlighted = r#"<pre><code><span style="color:red">if</span> a &lt; b:<br>    print("&lt;span&gt;&amp;&lt;/span&gt;")</code></pre>"#;
    let plain = "if a < b:\n    print(\"<span>&</span>\")";
    assert_eq!(from_rich_clipboard(plain, highlighted), format!("```\n{plain}\n```"));
    assert_eq!(from_html("<p>执行 <code><span>git</span> status</code></p>"), "执行 `git status`");
    assert_eq!(from_html("<pre><code>```\n</code></pre>"), "````\n```\n````");
}

#[test]
fn web_paste_list_code_stays_in_the_same_step() {
    let input = concat!(
        r#"<ol start="10"><li><p>安装依赖</p><pre><code><span>pip</span> install requests"#,
        "\n    # test\n</code></pre><p>确认版本</p></li><li>运行示例</li></ol>"
    );
    let md = from_html(input);
    assert_eq!(md, "10. 安装依赖\n\n    ```\n    pip install requests\n        # test\n    ```\n\n    确认版本\n11. 运行示例");
    assert_eq!(html(&md), input.replace("<span>pip</span>", "pip").replace("<li>运行示例", "<li><p>运行示例</p>"));
    assert_eq!(from_html("<ul><li><pre>one<br>two</pre></li><li>end</li></ul>"),
        "- ```\n  one\n  two\n  ```\n- end");
}

#[test]
fn web_paste_autolink_preserves_list_and_following_code_blocks() {
    let input = concat!(
        "<ul><li><pre>one<br>two</pre></li></ul>",
        "<pre>curl https://example.com<br>echo done</pre>",
        "<p>文档 http://localhost:8080/docs</p>"
    );
    let plain = "one\ntwo\ncurl https://example.com\necho done\n文档 http://localhost:8080/docs";
    let inserted = autolink_urls(&from_rich_clipboard(plain, input));
    assert_eq!(inserted, concat!(
        "- ```\n  one\n  two\n  ```\n\n",
        "```\ncurl https://example.com\necho done\n```\n\n",
        "文档 [http://localhost:8080/docs](http://localhost:8080/docs)"
    ));

    let nested = r#"<ol start="10"><li>步骤<ul><li><pre>curl https://example.com</pre></li></ul></li></ol>"#;
    let md = from_rich_clipboard("步骤\ncurl https://example.com", nested);
    assert_eq!(autolink_urls(&md), "10. 步骤\n    - ```\n      curl https://example.com\n      ```");
}

#[test]
fn web_paste_inline_code_folds_each_line_break_without_splitting_the_paragraph() {
    let input = "<p>执行 <code><span>echo 1</span><br><br>echo 2\r\n# 注释</code> 完成</p>";
    let md = from_rich_clipboard("执行 echo 1\n\necho 2\r\n# 注释 完成", input);
    assert_eq!(md, "执行 `echo 1  echo 2 # 注释` 完成");
    assert_eq!(html(&md), "<p>执行 <code>echo 1  echo 2 # 注释</code> 完成</p>");
}
