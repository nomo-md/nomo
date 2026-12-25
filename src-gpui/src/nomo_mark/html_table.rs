//! 当前窗口内的 HTML 片段与表格。只投影受支持的语义，未使用的属性留在原文。
use super::{
    commands::EditResult,
    nomo_syntax::html_tag,
    parse::{InlineFormat, InlineSpan},
    protocol::*,
};
use std::{collections::BTreeMap, ops::Range, sync::Arc};

// README.md@d65d64f，截图中使用的原始行。
#[cfg(test)]
pub(crate) const README_ATOMGIT_BADGE: &str = r#"<a href="https://atomgit.com/nomo-md/nomo"><img src="https://atomgit.com/nomo-md/nomo/star/new_badge.svg" height="32" alt="在 AtomGit 上为 Nomo 加星"></a>"#;

#[derive(Clone, Debug)]
pub struct InlineRun {
    pub atom: Option<InlineAtom>,
    pub text: String,
    pub source: Range<usize>,
    pub formats: Vec<InlineFormat>,
    pub link: Option<Arc<str>>,
}
#[derive(Clone, Debug)]
pub enum InlineAtom {
    Image {
        src: String,
        alt: String,
        width: Option<super::image_properties::ImageWidth>,
        height: Option<f32>,
        align: Option<String>,
    },
    Math(String),
    Comment(String),
    Footnote(String),
}
impl InlineAtom {
    pub(crate) fn display_text(&self) -> String {
        match self {
            Self::Image { alt, .. } => format!("[图片：{alt}]"),
            Self::Math(tex) => tex.clone(),
            Self::Comment(_) => "注释".into(),
            Self::Footnote(id) => format!("[{id}]"),
        }
    }
    pub fn estimated_bytes(&self) -> usize {
        match self {
            Self::Image { src, alt, align, .. } => src.capacity() + alt.capacity() + align.as_ref().map_or(0, String::capacity),
            Self::Math(s) | Self::Comment(s) | Self::Footnote(s) => s.capacity(),
        }
    }
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Image { .. } => None,
            Self::Math(s) | Self::Comment(s) | Self::Footnote(s) => Some(s),
        }
    }
    pub fn with_text(&self, text: &str) -> Option<String> {
        let attr = html_escape::encode_double_quoted_attribute(text);
        let body = html_escape::encode_text(text);
        match self {
            Self::Image { .. } => None,
            Self::Math(_) => Some(format!(
                "<span class=\"math-inline\" data-tex=\"{attr}\">${body}$</span>"
            )),
            Self::Comment(_) => Some(format!(
                "<span class=\"comment-inline\" data-comment=\"{attr}\"></span>"
            )),
            Self::Footnote(_) => Some(format!(
                "<sup class=\"footnote-ref\" data-footnote-id=\"{attr}\">{body}</sup>"
            )),
        }
    }
}
#[derive(Clone, Debug)]
pub struct Cell {
    pub source: Range<usize>,
    pub content: Range<usize>,
    pub row: usize,
    pub column: usize,
    pub rowspan: usize,
    pub colspan: usize,
    pub header: bool,
    pub(crate) valign: u8,
    pub widths: Vec<u32>,
    pub align: Option<String>,
    pub runs: Vec<InlineRun>,
    pub spans: Vec<InlineSpan>,
}
#[derive(Clone, Debug)]
pub struct HtmlTable {
    /// 仅原生表格格式可由网格编辑器重新序列化。
    pub(crate) editable_grid: bool,
    pub(crate) caption: Option<Range<usize>>,
    pub source: Range<usize>,
    pub rows: usize,
    pub columns: usize,
    pub cells: Vec<Cell>,
}

/// 安全 HTML 容器复用表格的文本节点和实体映射；仅存当前窗口的局部结构。
#[derive(Clone, Debug)]
pub struct HtmlFragment {
    pub(crate) blocks: Vec<BlockStyle>,
    pub source: Range<usize>,
    pub label: String,
    pub card: bool,
    pub heading_level: Option<u8>,
    pub cells: Vec<Cell>,
    /// 解析后移交 ParsedWindow 的共享表格集合，不保留第二份单元格模型。
    pub tables: Vec<HtmlTable>,
}
#[derive(Clone, Debug, Default)]
pub(crate) struct BlockStyle {
    pub heading: Option<u8>,
    pub pre: bool,
    pub quote: bool,
    pub list: Option<Option<u64>>,
    pub depth: usize,
    pub definition: bool,
    pub rule: bool,
}

impl HtmlFragment {
    pub fn parse_all(source: &str, range: Range<usize>) -> Option<Vec<Self>> {
        let source = source.get(..range.end)?;
        let mut at = range.start;
        let mut fragments = Vec::new();
        while at < range.end {
            at += source.get(at..range.end)?.len() - source[at..range.end].trim_start().len();
            if at == range.end { break; }
            let root = element(source, &mut at, 0)?;
            if at > range.end { return None; }
            fragments.push(Self::from_element(source, root)?);
        }
        (!fragments.is_empty()).then_some(fragments)
    }
    pub fn parse(source: &str, range: Range<usize>) -> Option<Self> {
        let source = source.get(..range.end)?;
        let mut at = range.start + source.get(range.clone())?.len() - source[range.clone()].trim_start().len();
        let root = element(source, &mut at, 0)?;
        if at > range.end || !source[at..range.end].trim().is_empty() { return None; }
        Self::from_element(source, root)
    }

    fn from_element(source: &str, root: Element) -> Option<Self> {
        let heading_level = match root.name.as_bytes() {
            [b'h', level @ b'1'..=b'6'] => Some(*level - b'0'),
            _ if is_block(&root.name) || root.name.contains('-') => None,
            _ => return None,
        };
        let mut cells = Vec::with_capacity(1);
        let mut tables = Vec::new();
        let mut blocks = Vec::with_capacity(1);
        fragment_cells(source, &root, &mut cells, &mut tables, &mut blocks, BlockStyle::default())?;
        let mut label = format!("<{}>", root.name);
        for (key, prefix) in [("class", "."), ("id", "#")] {
            if let Some(value) = root.attrs.get(key).filter(|value| !value.is_empty()) {
                label.push_str(&format!(" {prefix}{value}"));
            }
        }
        // div 仅组织内部内容的布局，语义区无需为它绘制标签或卡片。
        let card = root.name == "section";
        Some(Self { blocks, source: root.source, label, card, heading_level, cells, tables })
    }

    pub fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.blocks.capacity() * std::mem::size_of::<BlockStyle>()
            + self.label.capacity() + cells_bytes(&self.cells)
    }
}

fn cells_bytes(cells: &Vec<Cell>) -> usize {
    // 相邻文字、实体和图片共享同一个 href，避免在密集实体中按文字片段复制长链接。
    cells.capacity() * std::mem::size_of::<Cell>() + cells.iter().map(|cell| {
        let mut last = None;
        cell.widths.capacity() * std::mem::size_of::<u32>()
            + cell.spans.capacity() * std::mem::size_of::<InlineSpan>()
            + cell.align.as_ref().map_or(0, String::capacity)
            + cell.runs.capacity() * std::mem::size_of::<InlineRun>()
            + cell.runs.iter().map(|run| {
                let link = run.link.as_ref().filter(|url| !last.is_some_and(|old| Arc::ptr_eq(old, url)));
                last = run.link.as_ref();
                run.text.capacity() + run.formats.capacity() * std::mem::size_of::<InlineFormat>()
                    + link.map_or(0, |url| url.len() + 2 * std::mem::size_of::<usize>())
                    + run.atom.as_ref().map_or(0, InlineAtom::estimated_bytes)
            }).sum::<usize>()
    }).sum::<usize>()
}

fn is_block(name: &str) -> bool {
    matches!(name, "p" | "div" | "section" | "summary" | "center" | "article" | "header" | "footer"
        | "figure" | "figcaption" | "blockquote" | "pre" | "hr" | "ul" | "ol" | "li" | "dl" | "dt"
        | "dd" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

fn css<'a>(node: &'a Element, property: &str) -> Option<&'a str> {
    node.attrs.get("style")?.split(';').rev().find_map(|part| {
        let (key, value) = part.split_once(':')?;
        key.trim().eq_ignore_ascii_case(property).then(|| value.trim().trim_end_matches("!important").trim())
    })
}

fn alignment(node: &Element) -> Option<String> {
    [css(node, "text-align"), node.attrs.get("data-align").map(String::as_str),
        node.attrs.get("align").map(String::as_str), (node.name == "center").then_some("center")]
        .into_iter().flatten().find_map(|value| ["left", "center", "right"].into_iter()
            .find(|key| value.trim().eq_ignore_ascii_case(key)).map(str::to_owned))
}

fn fragment_cells(source: &str, node: &Element, cells: &mut Vec<Cell>, tables: &mut Vec<HtmlTable>,
    blocks: &mut Vec<BlockStyle>, mut style: BlockStyle) -> Option<()> {
    let name = node.name.as_str();
    let align = alignment(node);
    style.quote |= name == "blockquote";
    style.pre |= name == "pre" || matches!(css(node, "white-space"), Some("pre" | "pre-wrap"));
    style.definition = name == "dt";
    style.rule = name == "hr";
    if let [b'h', n @ b'1'..=b'6'] = name.as_bytes() { style.heading = Some(*n - b'0'); }
    let list = matches!(name, "ul" | "ol");
    let mut number = node.attrs.get("start").and_then(|s| s.parse::<u64>().ok()).unwrap_or(1);
    if node.children.iter().any(|child| is_block(&child.name) || child.name == "table") {
        if matches!(node.name.as_str(), "p" | "summary") && node.children.iter().any(|child| child.name == "table") { return None; }
        let mut pending: Vec<&Element> = Vec::new();
        let flush = |pending: &mut Vec<&Element>, cells: &mut Vec<Cell>, blocks: &mut Vec<BlockStyle>| -> Option<()> {
            let (first, last) = (pending.first()?, pending.last()?);
            let content = first.source.start..last.source.end;
            if source[content.clone()].bytes().any(|byte| !byte.is_ascii_whitespace()) {
                let mut runs = Vec::new(); let mut spans = Vec::new();
                for child in pending.iter() { inline(source, child, &[], None, &mut runs, &mut spans)?; }
                trim_image_padding(source, &mut runs);
                blocks.push(style.clone());
                cells.push(Cell { source: content.clone(), content, row: cells.len(), column: 0, rowspan: 1, colspan: 1,
                    header: false, valign: 0, widths: Vec::new(), align: align.clone(), runs, spans });
            }
            pending.clear(); Some(())
        };
        for child in &node.children {
            if is_block(&child.name) || child.name == "table" {
                if !pending.is_empty() { flush(&mut pending, cells, blocks)?; }
                if child.name == "table" {
                    tables.push(HtmlTable::parse(source, child.source.clone())?);
                    continue;
                }
                let from = cells.len();
                let mut nested = style.clone();
                if list && child.name == "li" {
                    nested.list = Some((name == "ol").then_some(number));
                    nested.depth += 1;
                    number = number.saturating_add(1);
                } else if child.name == "dd" { nested.depth += 1; }
                fragment_cells(source, child, cells, tables, blocks, nested)?;
                for cell in &mut cells[from..] { if cell.align.is_none() { cell.align = align.clone(); } }
            } else { pending.push(child); }
        }
        if !pending.is_empty() { flush(&mut pending, cells, blocks)?; }
        return Some(());
    }
    let mut runs = Vec::with_capacity(node.children.len().min(8));
    let mut spans = Vec::new();
    for child in &node.children { inline(source, child, &[], None, &mut runs, &mut spans)?; }
    trim_image_padding(source, &mut runs);
    blocks.push(style);
    cells.push(Cell { source: node.source.clone(), content: node.content.clone(), row: cells.len(), column: 0,
        rowspan: 1, colspan: 1, header: false, valign: 0, widths: Vec::new(), align, runs, spans });
    Some(())
}

/// HTML 段落拆成表格两侧的兄弟节点；div/section 保持包裹，summary 仍只接收行内内容。
pub(crate) fn insert_table(
    parsed: &super::parse::ParsedWindow,
    range: Range<usize>,
    rows: usize,
    columns: usize,
) -> Option<Result<EditResult, ControlError>> {
    let fragment = parsed.html_fragments.iter().find(|fragment|
        fragment.source.start <= range.start && range.start < fragment.source.end)?;
    Some((|| {
        let invalid = || ControlError::Unsupported("请在同一个 HTML 正文段落内插表；原文已保留".into());
        let cell = fragment.cells.iter().find(|cell| cell.content.start <= range.start && range.end <= cell.content.end)
            .ok_or_else(invalid)?;
        if !super::commands::html_text_boundary(parsed, cell, range.start)
            || !super::commands::html_text_boundary(parsed, cell, range.end) { return Err(invalid()); }
        let source = &parsed.source;
        let mut start = fragment.source.start;
        let root = element(source, &mut start, 0).ok_or_else(invalid)?;
        let mut node = &root;
        while let Some(child) = node.children.iter().find(|child|
            matches!(child.name.as_str(), "p" | "div" | "section" | "summary")
                && child.content.start <= range.start && range.end <= child.content.end) { node = child; }
        if root.name == "summary" || node.name == "summary" { return Err(invalid()); }
        let mut table = String::from("<table data-nomo-table=\"semantic\"><tbody>");
        for row in 0..=rows {
            let tag = if row == 0 { "th" } else { "td" };
            table.push_str("<tr>");
            for _ in 0..columns { table.push_str(&format!("<{tag}><p></p></{tag}>")); }
            table.push_str("</tr>");
        }
        table.push_str("</tbody></table>");
        let caret_in_table = table.find("<th><p>").ok_or_else(invalid)? + "<th><p>".len();
        let mut before = String::new();
        let mut after = String::new();
        if node.name == "p" {
            before.push_str(&source[node.content.end..node.source.end]);
            if root.name == "p" {
                let eol = super::commands::line_ending(source, range.start);
                let prefix = super::table_insert::continuation_prefix(parsed, range.start)?;
                let boundary = format!("{eol}{prefix}{eol}{prefix}");
                before.push_str(&boundary);
                after.push_str(&boundary);
            }
            // 新的右侧段落继承样式，id 只留在原段落，避免复制锚点。
            after.push_str("<p");
            for (name, value) in &node.attrs {
                if name != "id" {
                    after.push_str(&format!(" {name}=\"{}\"", html_escape::encode_double_quoted_attribute(value)));
                }
            }
            after.push('>');
        }
        let mut text = source[fragment.source.start..range.start].to_owned();
        text.push_str(&before);
        let caret = text.len() + caret_in_table;
        text.push_str(&table);
        text.push_str(&after);
        text.push_str(&source[range.end..fragment.source.end]);
        if root.name != "p" && HtmlFragment::parse(&text, 0..text.len()).is_none() { return Err(invalid()); }
        let base = parsed.identity.from_byte + fragment.source.start as u64;
        Ok(EditResult {
            edits: vec![SourceEdit { from_byte: base, to_byte: parsed.identity.from_byte + fragment.source.end as u64, inserted_text: text }],
            selection: DocumentSelection::caret(base + caret as u64),
            template_update: None,
        })
    })())
}
// 居中等图片属性写入会在 <p> 内加入换行和缩进。这些源码空白不占视觉行，
// 否则行内图片抬高段落行高时，前后的空行也会各占一张图片的高度。
// 仅忽略独立图片周围的原始空白；保留 <br>、空白实体和混排文字的源码映射。
fn trim_image_padding(source: &str, runs: &mut Vec<InlineRun>) {
    if runs.iter().filter(|run| matches!(run.atom, Some(InlineAtom::Image { .. }))).count() != 1 {
        return;
    }
    let image_only = runs.iter().all(|run| match &run.atom {
        Some(InlineAtom::Image { .. }) => true,
        Some(_) => false,
        None => run.formats.is_empty() && run.link.is_none()
            && source.get(run.source.clone()) == Some(run.text.as_str())
            && run.text.bytes().all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)),
    });
    if image_only {
        runs.retain(|run| run.atom.is_some());
    }
}

struct Element {
    name: String,
    attrs: BTreeMap<String, String>,
    source: Range<usize>,
    content: Range<usize>,
    children: Vec<Element>,
}
fn element(source: &str, at: &mut usize, depth: usize) -> Option<Element> {
    if depth > 128 {
        return None;
    }
    let start = *at;
    if source.get(start..)?.starts_with("<!--") {
        let end = start + 4 + source[start + 4..].find("-->")?;
        *at = end + 3;
        return Some(Element { name: "#comment".into(), attrs: BTreeMap::new(), source: start..*at, content: start + 4..end, children: Vec::new() });
    }
    let opening = html_tag(source, *at)?;
    if opening.closing {
        return None;
    }
    *at = opening.end;
    let mut children = Vec::new();
    if matches!(opening.name.as_str(), "br" | "img" | "hr" | "wbr" | "input" | "source" | "col") {
        return Some(Element {
            name: opening.name,
            attrs: opening.attrs,
            source: start..*at,
            content: *at..*at,
            children,
        });
    }
    if opening.self_closing {
        return None;
    }
    while *at < source.len() {
        if source.as_bytes()[*at] != b'<' {
            let end = *at + source[*at..].find('<')?;
            children.push(Element {
                name: String::new(),
                attrs: BTreeMap::new(),
                source: *at..end,
                content: *at..end,
                children: Vec::new(),
            });
            *at = end;
            continue;
        }
        if source[*at..].starts_with("<!--") { children.push(element(source, at, depth + 1)?); continue; }
        let tag = html_tag(source, *at)?;
        if tag.closing {
            if tag.name != opening.name {
                return None;
            }
            let end = *at;
            *at = tag.end;
            return Some(Element {
                name: opening.name,
                attrs: opening.attrs,
                source: start..*at,
                content: opening.end..end,
                children,
            });
        }
        children.push(element(source, at, depth + 1)?);
    }
    None
}
fn only_attrs(element: &Element, names: &[&str]) -> bool {
    element
        .attrs
        .keys()
        .all(|key| names.contains(&key.as_str()))
}
fn elements<'a>(element: &'a Element, source: &str) -> Option<Vec<&'a Element>> {
    if element
        .children
        .iter()
        .any(|child| child.name.is_empty() && !source[child.source.clone()].trim().is_empty())
    {
        return None;
    }
    Some(
        element
            .children
            .iter()
            .filter(|child| !child.name.is_empty() && child.name != "#comment")
            .collect(),
    )
}
fn format(name: &str) -> Option<InlineFormat> {
    Some(match name {
        "strong" | "b" => InlineFormat::Strong,
        "em" | "i" => InlineFormat::Emphasis,
        "code" => InlineFormat::Code,
        "s" | "del" | "strike" => InlineFormat::Strike,
        "u" | "ins" => InlineFormat::Underline,
        "mark" => InlineFormat::Highlight,
        "sup" => InlineFormat::Superscript,
        "sub" => InlineFormat::Subscript,
        _ => return None,
    })
}
fn text_runs(
    source: &str,
    range: Range<usize>,
    formats: &[InlineFormat],
    link: Option<&Arc<str>>,
    runs: &mut Vec<InlineRun>,
) {
    let mut at = range.start;
    while at < range.end {
        if source.as_bytes()[at] == b'&' {
            // 实体名长度有界，连续的裸 & 不反复扫描整段。
            if let Some(end) = source.as_bytes()[at + 1..range.end.min(at + 40)].iter()
                .position(|b| matches!(b, b';' | b'&')).map(|end| at + end + 2)
                .filter(|end| source.as_bytes()[*end - 1] == b';') {
                let decoded = html_escape::decode_html_entities(&source[at..end]);
                if decoded.as_ref() != &source[at..end] {
                    runs.push(InlineRun {
                        atom: None,
                        text: decoded.into_owned(),
                        source: at..end,
                        formats: formats.into(),
                        link: link.cloned(),
                    });
                    at = end;
                    continue;
                }
            }
        }
        let next = at + source[at..range.end].chars().next().unwrap().len_utf8();
        let end = source[next..range.end]
            .find('&')
            .map_or(range.end, |end| next + end);
        runs.push(InlineRun {
            atom: None,
            text: source[at..end].into(),
            source: at..end,
            formats: formats.into(),
            link: link.cloned(),
        });
        at = end;
    }
}
/// 这类块内部的标签只是原始内容。不能把其中的图片交给资源加载器。
pub(crate) fn raw_block(source: &str) -> bool {
    let Some(rest) = source.trim_start().strip_prefix('<') else { return false; };
    let name = rest.split(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '/')).next().unwrap_or("");
    ["script", "style", "textarea", "iframe", "object", "template", "svg", "xmp"]
        .iter().any(|tag| tag.eq_ignore_ascii_case(name))
}

pub(crate) fn safe_target(value: &str, image: bool) -> bool {
    let value = value.trim();
    if value.is_empty() || value.chars().any(char::is_control) { return false; }
    let Some((prefix, rest)) = value.split_once(':') else { return true; };
    if prefix.contains(['/', '?', '#', '\\']) || (prefix.len() == 1 && rest.starts_with(['/', '\\'])) { return true; }
    matches!(prefix.to_ascii_lowercase().as_str(), "http" | "https" | "file")
        || (!image && prefix.eq_ignore_ascii_case("mailto"))
        || (image && prefix.eq_ignore_ascii_case("data") && rest.get(..6).is_some_and(|s| s.eq_ignore_ascii_case("image/")))
}
fn inline(
    source: &str,
    element: &Element,
    formats: &[InlineFormat],
    link: Option<&Arc<str>>,
    runs: &mut Vec<InlineRun>,
    spans: &mut Vec<InlineSpan>,
) -> Option<()> {
    if element.name == "#comment" {
        if super::comments::is_lint_directive(&source[element.source.clone()]) { return Some(()); }
        let atom = InlineAtom::Comment(source[element.content.clone()].trim().into());
        runs.push(InlineRun { text: atom.display_text(), atom: Some(atom), source: element.source.clone(), formats: formats.into(), link: link.cloned() });
        return Some(());
    }
    if element.name.is_empty() {
        text_runs(source, element.source.clone(), formats, link, runs);
        return Some(());
    }
    if element.name == "wbr" { return Some(()); }
    if element.name == "input" && element.attrs.get("type").is_some_and(|v| v.eq_ignore_ascii_case("checkbox")) {
        runs.push(InlineRun { atom: None, text: if element.attrs.contains_key("checked") { "☑" } else { "☐" }.into(),
            source: element.source.clone(), formats: formats.into(), link: None });
        return Some(());
    }
    if element.name == "br"
        && element
            .attrs
            .get("data-nomo-break")
            .is_none_or(|s| matches!(s.as_str(), "soft" | "hard" | ""))
    {
        runs.push(InlineRun {
            atom: None,
            text: "\n".into(),
            source: element.source.clone(),
            formats: formats.into(),
            link: link.cloned(),
        });
        return Some(());
    }
    let attr = |name: &str| element.attrs.get(name).cloned();
    let atom = if element.name == "img"
        && !element.attrs.keys().any(|key| key.starts_with("on"))
    {
        let src = attr("src")?;
        if !safe_target(&src, true) { return None; }
        let size = |key: &str| css(element, key).or_else(|| element.attrs.get(key).map(String::as_str))
            .and_then(super::image_properties::ImageWidth::parse);
        Some(InlineAtom::Image {
            src,
            alt: attr("alt").unwrap_or_default(),
            width: size("width").or_else(|| size("max-width")),
            height: size("height").and_then(|value| match value {
                super::image_properties::ImageWidth::Pixels(height) => Some(height),
                _ => None,
            }),
            align: css(element, "vertical-align").or_else(|| element.attrs.get("align").map(String::as_str))
                .and_then(|v| ["middle", "absmiddle", "top", "texttop", "bottom", "baseline"]
                    .into_iter().find(|key| key.eq_ignore_ascii_case(v)))
                .map(str::to_owned).or_else(|| alignment(element)),
        })
    } else if element.name == "span"
        && attr("class").as_deref() == Some("math-inline")
        && only_attrs(element, &["class", "data-tex"])
    {
        Some(InlineAtom::Math(attr("data-tex")?))
    } else if element.name == "span"
        && attr("class").as_deref() == Some("comment-inline")
        && only_attrs(element, &["class", "data-comment"])
    {
        Some(InlineAtom::Comment(attr("data-comment")?))
    } else if element.name == "sup"
        && attr("class").as_deref() == Some("footnote-ref")
        && only_attrs(element, &["class", "data-footnote-id"])
    {
        Some(InlineAtom::Footnote(attr("data-footnote-id")?))
    } else {
        None
    };
    if let Some(atom) = atom {
        if element.children.iter().any(|child| !child.name.is_empty()) {
            return None;
        }
        let text = atom.display_text();
        runs.push(InlineRun {
            atom: Some(atom),
            text,
            source: element.source.clone(),
            formats: formats.into(),
            link: link.cloned(),
        });
        return Some(());
    }
    if element.name == "source" && element.children.is_empty() { return Some(()); }
    if matches!(element.name.as_str(), "script" | "style" | "iframe" | "object" | "svg" | "textarea") {
        // 不把不可执行区域内的标记当作图片或链接；保留原文与覆盖范围。
        runs.push(InlineRun { atom: None, text: source[element.source.clone()].into(),
            source: element.source.clone(), formats: vec![InlineFormat::Code], link: None });
        return Some(());
    }
    if matches!(element.name.as_str(), "font" | "span" | "kbd" | "small" | "big" | "picture"
        | "abbr" | "cite" | "time" | "q" | "samp" | "var" | "bdi" | "bdo" | "label" | "ruby" | "rt" | "rp")
        || element.name.contains('-') || (format(&element.name).is_none()
            && !matches!(element.name.as_str(), "img" | "a" | "input" | "table" | "br")
            && !element.children.is_empty() && element.children.iter().all(|child| child.name.is_empty())) {
        for child in &element.children { inline(source, child, formats, link, runs, spans)?; }
        return Some(());
    }
    let mut formats = formats.to_vec();
    let mut link = link.cloned();
    let mark = if element.name == "a" {
        link = attr("href").filter(|v| safe_target(v, false)).map(Arc::from);
        if link.is_none() {
            for child in &element.children { inline(source, child, &formats, None, runs, spans)?; }
            return Some(());
        }
        InlineFormat::Link
    } else {
        format(&element.name)?
    };
    formats.push(mark);
    if spans.is_empty() { spans.reserve_exact(1); }
    spans.push(InlineSpan {
        format: mark,
        open: element.source.start..element.content.start,
        content: element.content.clone(),
        close: element.content.end..element.source.end,
    });
    for child in &element.children {
        inline(source, child, &formats, link.as_ref(), runs, spans)?;
    }
    Some(())
}

/// Markdown 表格内的 HTML 行内对象与 HTML 表格共用同一套属性校验。
pub(crate) fn atom_at(source: &str, start: usize) -> Option<InlineRun> {
    if source.get(start..)?.starts_with("<!--") {
        let end = start + 4 + source[start + 4..].find("-->")? + 3;
        let atom = InlineAtom::Comment(source[start + 4..end - 3].trim().into());
        return Some(InlineRun { text: atom.display_text(), atom: Some(atom), source: start..end, formats: Vec::new(), link: None });
    }
    let tag = html_tag(source, start)?;
    if tag.closing || !match tag.name.as_str() {
        "img" => true,
        "span" => tag.attrs.get("class").is_some_and(|class| matches!(class.as_str(), "math-inline" | "comment-inline")),
        "sup" => tag.attrs.get("class").is_some_and(|class| class == "footnote-ref"),
        _ => false,
    } { return None; }
    let mut end = start;
    let element = element(source, &mut end, 0)?;
    let mut runs = Vec::new();
    inline(source, &element, &[], None, &mut runs, &mut Vec::new())?;
    if runs.len() != 1 || runs[0].atom.is_none() || runs[0].source != element.source { return None; }
    runs.pop()
}

impl HtmlTable {
    pub fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + cells_bytes(&self.cells)
    }

    /// 分页只补齐解析所需的外壳；单元格和行内编辑范围全部映射回真实窗口。
    pub(super) fn parse_page(source: &str, header: &str, slice: &crate::text_document::TableSlice) -> Option<Self> {
        let prefix = if slice.preceding_bytes == 0 { "" } else { header };
        let suffix = if !slice.continues { "" } else if header.to_ascii_lowercase().contains("<tbody") {
            "</tbody></table>"
        } else { "</table>" };
        let projected = format!("{prefix}{source}{suffix}");
        let mut table = Self::parse(&projected, 0..projected.len())?;
        table.source = 0..source.len();
        table.editable_grid = false;
        let local = |range: &mut Range<usize>| {
            range.start = range.start.saturating_sub(prefix.len()).min(source.len());
            range.end = range.end.saturating_sub(prefix.len()).min(source.len());
        };
        if let Some(range) = &mut table.caption { local(range); }
        for cell in &mut table.cells {
            local(&mut cell.source);
            local(&mut cell.content);
            for run in &mut cell.runs { local(&mut run.source); }
            for span in &mut cell.spans { local(&mut span.open); local(&mut span.content); local(&mut span.close); }
        }
        Some(table)
    }

    pub fn parse(source: &str, range: Range<usize>) -> Option<Self> {
        let text = source.get(range.clone())?;
        let start = range.start + text.len() - text.trim_start().len();
        if !source.as_bytes().get(start..start+6)?.eq_ignore_ascii_case(b"<table") { return None; }
        let source = &source[..range.end];
        let mut at = start;
        let table = element(source, &mut at, 0)?;
        if !source.get(at..range.end)?.trim().is_empty()
            || table.name != "table"
        { return None; }
        let bodies = elements(&table, source)?;
        let mut editable_grid = table.attrs.get("data-nomo-table").is_some_and(|s| s == "semantic")
            && only_attrs(&table, &["data-nomo-table"]) && bodies.len() == 1
            && bodies[0].name == "tbody" && bodies[0].attrs.is_empty();
        let mut rows = Vec::new();
        let mut caption = None;
        let mut columns_spec = Vec::new();
        let col_width = |col: &Element| css(col, "width").or_else(|| col.attrs.get("width").map(String::as_str))
            .and_then(|w| w.trim_end_matches("px").parse::<u32>().ok()).filter(|w| (1..=16384).contains(w));
        for body in bodies {
            match body.name.as_str() {
                "thead" | "tbody" | "tfoot" => rows.extend(elements(body, source)?),
                "tr" => rows.push(body),
                "caption" if caption.is_none() => caption = Some(body.content.clone()),
                "colgroup" | "col" => {
                    let cols = if body.name == "col" { vec![body] } else { elements(body, source)? };
                    for col in cols {
                        if col.name != "col" { return None; }
                        let count = col.attrs.get("span").map_or(Some(1), |v| v.parse::<usize>().ok())?;
                        if count == 0 || count > 1024 || columns_spec.len() + count > 1024 { return None; }
                        columns_spec.extend(std::iter::repeat_n(col_width(col), count));
                    }
                }
                _ => return None,
            }
        }
        if rows.is_empty() {
            return None;
        }
        let mut cells: Vec<Cell> = Vec::new();
        let mut columns = 0;
        let mut active: Vec<(usize, usize, usize)> = Vec::new();
        for (row_index, row) in rows.iter().enumerate() {
            editable_grid &= row.attrs.is_empty();
            if row.name != "tr" {
                return None;
            }
            active.retain(|(_, _, end_row)| *end_row > row_index);
            let mut column = 0;
            for cell in elements(row, source)? {
                while let Some((_, end, _)) = active
                    .iter()
                    .find(|(start, end, _)| *start <= column && column < *end)
                {
                    column = *end;
                }
                editable_grid &= only_attrs(cell, &["rowspan", "colspan", "data-colwidth", "data-align"]);
                if !matches!(cell.name.as_str(), "td" | "th")
                {
                    return None;
                }
                let number = |name: &str| {
                    cell.attrs
                        .get(name)
                        .map_or(Some(1), |value| value.parse::<usize>().ok())
                        .filter(|value| *value > 0)
                };
                let rowspan = number("rowspan")?;
                let colspan = number("colspan")?;
                if row_index.checked_add(rowspan)? > rows.len()
                    || column.checked_add(colspan)? > source.len().max(1)
                {
                    return None;
                }
                if active
                    .iter()
                    .any(|(start, end, _)| column < *end && *start < column + colspan)
                {
                    return None;
                }
                let mut widths = cell
                    .attrs
                    .get("data-colwidth")
                    .map(|value| {
                        value
                            .split(',')
                            .map(str::parse::<u32>)
                            .collect::<Result<Vec<_>, _>>()
                    })
                    .transpose()
                    .ok()?
                    .unwrap_or_default();
                if !widths.is_empty() && widths.len() != colspan {
                    return None;
                }
                if widths.is_empty() && colspan == 1 {
                    widths.extend(col_width(cell).or_else(|| columns_spec.get(column).copied().flatten()));
                }
                let align = alignment(cell).or_else(|| alignment(row));
                if cell.attrs.contains_key("data-align") && align.is_none() { editable_grid = false; }
                let mut runs = Vec::new();
                let mut spans = Vec::new();
                let paragraphs = elements(cell, source).filter(|items| !items.is_empty() && items.iter().all(|p| p.name == "p"));
                if let Some(paragraphs) = paragraphs {
                    for (index, paragraph) in paragraphs.into_iter().enumerate() {
                        editable_grid &= paragraph.attrs.is_empty();
                        if index > 0 {
                            runs.push(InlineRun { atom: None, text: "\n".into(),
                                source: paragraph.source.start..paragraph.content.start, formats: Vec::new(), link: None });
                        }
                        if paragraph.children.is_empty() {
                            runs.push(InlineRun { atom: None, text: String::new(),
                                source: paragraph.content.clone(), formats: Vec::new(), link: None });
                        }
                        for child in &paragraph.children { inline(source, child, &[], None, &mut runs, &mut spans)?; }
                    }
                } else {
                    editable_grid = false;
                    for child in &cell.children {
                        if matches!(child.name.as_str(), "div" | "p") {
                            if !runs.is_empty() {
                                runs.push(InlineRun { atom: None, text: "\n".into(), source: child.source.start..child.content.start,
                                    formats: Vec::new(), link: None });
                            }
                            for item in &child.children { inline(source, item, &[], None, &mut runs, &mut spans)?; }
                        } else { inline(source, child, &[], None, &mut runs, &mut spans)?; }
                    }
                    if runs.is_empty() {
                        runs.push(InlineRun { atom: None, text: String::new(), source: cell.content.start..cell.content.start,
                            formats: Vec::new(), link: None });
                    }
                }
                cells.push(Cell {
                    source: cell.source.clone(),
                    content: cell.content.clone(),
                    row: row_index,
                    column,
                    rowspan,
                    colspan,
                    header: cell.name == "th",
                    valign: match css(cell, "vertical-align").or_else(|| cell.attrs.get("valign").map(String::as_str)) {
                        Some("middle" | "center") => 1, Some("bottom") => 2, _ => 0,
                    },
                    widths,
                    align,
                    runs,
                    spans,
                });
                if rowspan > 1 {
                    active.push((column, column + colspan, row_index + rowspan));
                }
                column += colspan;
                columns = columns.max(column);
            }
        }
        // 每行用区间校验完整网格，不为跨格分配 rows × columns 的第二份矩阵。
        let mut active = Vec::new();
        let mut next = 0;
        for row in 0..rows.len() {
            active.retain(|index: &usize| row < cells[*index].row + cells[*index].rowspan);
            while next < cells.len() && cells[next].row == row {
                active.push(next);
                next += 1;
            }
            let mut intervals: Vec<_> = active
                .iter()
                .map(|index| cells[*index].column..cells[*index].column + cells[*index].colspan)
                .collect();
            intervals.sort_by_key(|range| range.start);
            let mut end = 0;
            for range in intervals {
                if range.start != end {
                    return None;
                }
                end = range.end;
            }
            if end != columns {
                return None;
            }
        }
        Some(Self {
            editable_grid, caption,
            source: table.source.clone(),
            rows: rows.len(),
            columns,
            cells,
        })
    }
    pub fn cell_at(&self, at: usize) -> Option<&Cell> {
        self.cells
            .iter()
            .find(|cell| cell.content.start <= at && at <= cell.content.end)
    }
    pub fn next_cell(&self, at: usize, backwards: bool) -> Option<Range<usize>> {
        let index = self
            .cells
            .iter()
            .position(|cell| cell.content.start <= at && at <= cell.content.end)?;
        let next = if backwards {
            index.checked_sub(1)?
        } else {
            index + 1
        };
        self.cells
            .get(next)?
            .runs
            .first()
            .map(|run| run.source.clone())
    }

    /// 解析时已校验各行完整覆盖且不重叠，格数相等即没有跨行或跨列。
    pub(super) fn can_reorder(&self) -> bool {
        self.editable_grid && self.rows > 0 && self.columns > 0
            && self.rows.checked_mul(self.columns) == Some(self.cells.len())
    }

    fn reorder(
        &self, source: &str, base: u64, by_row: bool, from: usize, to: usize,
    ) -> Result<EditResult, ControlError> {
        if !self.can_reorder() {
            return Err(ControlError::Unsupported("含合并单元格的表格无法拖动行列".into()));
        }
        let (first, last) = (from.min(to), from.max(to));
        let count = if by_row { self.rows } else { self.columns };
        if first == last || last >= count
            || by_row && first == 0 && self.cells[..self.columns].iter().all(|c| c.header)
        {
            return Err(ControlError::InvalidRange);
        }

        // 移行按整行的单元格片段轮换，移列则逐行轮换。直接搬运原始标签和内容，
        // 保留引号、属性、实体以及片段之间的注释和缩进，不重建整张表。
        let stride = if by_row { self.columns } else { 1 };
        let mut edits = Vec::new();
        let mut caret = None;
        for group in self.cells.chunks_exact(count * stride) {
            let slot = |i: usize| group[i * stride].source.start..group[(i + 1) * stride - 1].source.end;
            let range = slot(first).start..slot(last).end;
            let mut text = String::with_capacity(range.len());
            let mut cursor = range.start;
            for i in first..=last {
                let old = slot(i);
                text.push_str(&source[cursor..old.start]);
                let origin = super::table::moved_source(i, from, to);
                let moved = slot(origin);
                if i == to && caret.is_none() {
                    let cell = &group[origin * stride];
                    let at = cell.runs.first().map_or(cell.content.start, |run| run.source.start);
                    caret = Some(base + (range.start + text.len() + (at - moved.start)) as u64);
                }
                text.push_str(&source[moved]);
                cursor = old.end;
            }
            edits.push(SourceEdit {
                from_byte: base + range.start as u64,
                to_byte: base + range.end as u64,
                inserted_text: text,
            });
        }
        Ok(EditResult {
            edits,
            selection: DocumentSelection::caret(caret.ok_or(ControlError::InvalidRange)?),
            template_update: None,
        })
    }

    pub fn edit(
        &self,
        source: &str,
        base: u64,
        intent: HtmlTableIntent,
    ) -> Result<EditResult, ControlError> {
        if !self.editable_grid {
            return Err(ControlError::Unsupported("此表格包含分页或外部 HTML 结构，请在源码模式调整行列。".into()));
        }
        let mut rows = self.rows;
        let mut columns = self.columns;
        let mut cells = Vec::new();
        if !matches!(intent, HtmlTableIntent::MoveRow { .. } | HtmlTableIntent::MoveColumn { .. }) {
            cells.extend(self.cells.iter().map(|cell| (cell.clone(), source[cell.content.clone()].to_string())));
        }
        let empty = |row, column, header| {
            (
                Cell {
                    source: 0..0,
                    content: 0..0,
                    row,
                    column,
                    rowspan: 1,
                    colspan: 1,
                    header,
                    valign: 0,
                    widths: Vec::new(),
                    align: None,
                    runs: Vec::new(),
                    spans: Vec::new(),
                },
                "<p></p>".into(),
            )
        };
        match intent {
            HtmlTableIntent::MoveRow { from, to } => return self.reorder(source, base, true, from, to),
            HtmlTableIntent::MoveColumn { from, to } => return self.reorder(source, base, false, from, to),
            HtmlTableIntent::InsertRow { at } => {
                if at > rows {
                    return Err(ControlError::InvalidRange);
                }
                for (cell, _) in &mut cells {
                    if cell.row < at && at < cell.row + cell.rowspan {
                        cell.rowspan += 1;
                    } else if cell.row >= at {
                        cell.row += 1;
                    }
                }
                for column in 0..columns {
                    if !cells.iter().any(|(cell, _)| {
                        cell.row <= at
                            && at < cell.row + cell.rowspan
                            && cell.column <= column
                            && column < cell.column + cell.colspan
                    }) {
                        cells.push(empty(at, column, false));
                    }
                }
                rows += 1;
            }
            HtmlTableIntent::DeleteRow { row } => {
                if row >= rows || rows == 1 {
                    return Err(ControlError::InvalidRange);
                }
                cells.retain(|(cell, _)| cell.row != row || cell.rowspan > 1);
                for (cell, _) in &mut cells {
                    if cell.row <= row && row < cell.row + cell.rowspan {
                        cell.rowspan -= 1;
                    }
                    if cell.row > row {
                        cell.row -= 1;
                    }
                }
                rows -= 1;
            }
            HtmlTableIntent::InsertColumn { at } => {
                if at > columns {
                    return Err(ControlError::InvalidRange);
                }
                for (cell, _) in &mut cells {
                    if cell.column < at && at < cell.column + cell.colspan {
                        let local = at - cell.column;
                        cell.colspan += 1;
                        if !cell.widths.is_empty() {
                            cell.widths.insert(local, 0);
                        }
                    } else if cell.column >= at {
                        cell.column += 1;
                    }
                }
                for row in 0..rows {
                    if !cells.iter().any(|(cell, _)| {
                        cell.row <= row
                            && row < cell.row + cell.rowspan
                            && cell.column <= at
                            && at < cell.column + cell.colspan
                    }) {
                        cells.push(empty(
                            row,
                            at,
                            row == 0 && self.cells.iter().any(|cell| cell.row == 0 && cell.header),
                        ));
                    }
                }
                columns += 1;
            }
            HtmlTableIntent::DeleteColumn { column } => {
                if column >= columns || columns == 1 {
                    return Err(ControlError::InvalidRange);
                }
                cells.retain(|(cell, _)| !(cell.column == column && cell.colspan == 1));
                for (cell, _) in &mut cells {
                    if cell.column <= column && column < cell.column + cell.colspan {
                        cell.colspan -= 1;
                        if !cell.widths.is_empty() {
                            cell.widths.remove(column - cell.column);
                        }
                    }
                    if cell.column > column {
                        cell.column -= 1;
                    }
                }
                columns -= 1;
            }
            HtmlTableIntent::Resize {
                rows: new_rows,
                columns: new_columns,
            } => {
                if new_rows == 0 || new_columns == 0 {
                    return Err(ControlError::InvalidRange);
                }
                new_rows
                    .checked_mul(new_columns)
                    .ok_or(ControlError::InvalidRange)?;
                cells.retain(|(cell, _)| cell.row < new_rows && cell.column < new_columns);
                for (cell, _) in &mut cells {
                    cell.rowspan = cell.rowspan.min(new_rows - cell.row);
                    cell.colspan = cell.colspan.min(new_columns - cell.column);
                    cell.widths.truncate(cell.colspan);
                }
                for row in 0..new_rows {
                    for column in if row < rows {
                        columns.min(new_columns)..new_columns
                    } else {
                        0..new_columns
                    } {
                        cells.push(empty(
                            row,
                            column,
                            row == 0 && self.cells.iter().any(|cell| cell.row == 0 && cell.header),
                        ));
                    }
                }
                rows = new_rows;
                columns = new_columns;
            }
            HtmlTableIntent::Header { enabled } => {
                for (cell, _) in &mut cells {
                    if cell.row == 0 {
                        cell.header = enabled;
                    }
                }
            }
            HtmlTableIntent::Align { column, alignment } => {
                if column >= columns {
                    return Err(ControlError::InvalidRange);
                }
                for (cell, _) in &mut cells {
                    if cell.column <= column && column < cell.column + cell.colspan {
                        cell.align = match alignment {
                            super::table::Alignment::Left => Some("left"),
                            super::table::Alignment::Center => Some("center"),
                            super::table::Alignment::Right => Some("right"),
                            super::table::Alignment::None => None,
                        }
                        .map(str::to_owned);
                    }
                }
            }
        }
        cells.sort_by_key(|(cell, _)| (cell.row, cell.column));
        let mut output = String::from("<table data-nomo-table=\"semantic\"><tbody>");
        let mut index = 0;
        for row in 0..rows {
            output.push_str("<tr>");
            while let Some((cell, content)) = cells.get(index).filter(|(cell, _)| cell.row == row) {
                let tag = if cell.header { "th" } else { "td" };
                output.push('<');
                output.push_str(tag);
                if cell.rowspan > 1 {
                    output.push_str(&format!(" rowspan=\"{}\"", cell.rowspan));
                }
                if cell.colspan > 1 {
                    output.push_str(&format!(" colspan=\"{}\"", cell.colspan));
                }
                if !cell.widths.is_empty() {
                    output.push_str(&format!(
                        " data-colwidth=\"{}\"",
                        cell.widths
                            .iter()
                            .map(u32::to_string)
                            .collect::<Vec<_>>()
                            .join(",")
                    ));
                }
                if let Some(align) = &cell.align {
                    output.push_str(&format!(" data-align=\"{align}\""));
                }
                output.push('>');
                output.push_str(content);
                output.push_str(&format!("</{tag}>"));
                index += 1;
            }
            output.push_str("</tr>");
        }
        output.push_str("</tbody></table>");
        let _ = columns;
        let validated = Self::parse(&output, 0..output.len())
            .ok_or_else(|| ControlError::HostFailure("表格操作产生无效网格".into()))?;
        let caret = base
            + self.source.start as u64
            + validated
                .cells
                .first()
                .and_then(|cell| cell.runs.first())
                .map_or(0, |run| run.source.start) as u64;
        Ok(EditResult {
            template_update: None,
            edits: vec![SourceEdit {
                from_byte: base + self.source.start as u64,
                to_byte: base + self.source.end as u64,
                inserted_text: output,
            }],
            selection: DocumentSelection::caret(caret),
        })
    }
}
#[derive(Clone, Copy)]
pub enum HtmlTableIntent {
    MoveRow { from: usize, to: usize },
    MoveColumn { from: usize, to: usize },
    InsertRow {
        at: usize,
    },
    DeleteRow {
        row: usize,
    },
    InsertColumn {
        at: usize,
    },
    DeleteColumn {
        column: usize,
    },
    Resize {
        rows: usize,
        columns: usize,
    },
    Header {
        enabled: bool,
    },
    Align {
        column: usize,
        alignment: super::table::Alignment,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &str = "<table data-nomo-table=\"semantic\"><tbody><tr><th rowspan=\"2\" data-colwidth=\"80\"><p>中&amp;😀</p></th><th colspan=\"2\"><p><strong>BC</strong></p></th></tr><tr><td><p>b</p></td><td><p>c</p></td></tr></tbody></table>";
    #[test]
    fn html_readme_mixed_attributes_keep_content_and_source_ranges() {
        let source = r#"<div style="text-align:center" data-name="title"><h1><img loading="lazy" align="absmiddle" height="24" src="icon.png"> Nomo</h1><p><a href="doc?a=1&amp;amp;b=2" style="text-decoration:none"><kbd>Ctrl</kbd> &amp; S</a></p></div>"#;
        let fragment = HtmlFragment::parse(source, 0..source.len()).unwrap();
        assert_eq!(fragment.cells.len(), 2);
        assert_eq!(fragment.blocks[0].heading, Some(1));
        assert!(fragment.cells.iter().all(|c| c.align.as_deref() == Some("center")));
        assert!(matches!(fragment.cells[0].runs[0].atom, Some(InlineAtom::Image { height: Some(24.0), .. })));
        let runs = &fragment.cells[1].runs;
        assert_eq!(runs.iter().map(|run| run.text.as_str()).collect::<String>(), "Ctrl & S");
        assert!(runs.iter().all(|run| run.link.as_deref() == Some("doc?a=1&amp;b=2")));
        assert!(Arc::ptr_eq(runs[0].link.as_ref().unwrap(), runs[2].link.as_ref().unwrap()));
        assert_eq!(&source[runs[2].source.clone()], "&amp;");
        assert!(HtmlFragment::parse_all(source, 0..source.len() - 1).is_none());
    }

    #[test]
    fn html_block_lists_pre_and_code_keep_per_paragraph_semantics() {
        let source = "<article><ol start=3><li>a</li><li>b<ul><li>c</li></ul></li></ol><pre>  x\r\n  y</pre><hr></article>";
        let fragment = HtmlFragment::parse(source, 0..source.len()).unwrap();
        assert_eq!(fragment.blocks.len(), fragment.cells.len());
        assert_eq!(fragment.blocks[0].list, Some(Some(3)));
        assert_eq!(fragment.blocks[1].list, Some(Some(4)));
        assert_eq!(fragment.blocks[2].list, Some(None));
        assert_eq!(fragment.blocks[2].depth, 2);
        assert!(fragment.blocks[3].pre);
        assert_eq!(fragment.cells[3].runs[0].text, "  x\r\n  y");
        assert!(fragment.blocks[4].rule);
    }

    #[test]
    fn html_foreign_table_preserves_grid_without_rewriting_external_metadata() {
        let source = r#"<table class="data"><caption>Example</caption><colgroup><col width="90"><col></colgroup><thead><tr><th>One</th><th>Two</th></tr></thead><tbody><tr><td rowspan="2" valign="middle">A<br>B</td><td style="text-align:right">C</td></tr><tr><td></td></tr></tbody></table>"#;
        let table = HtmlTable::parse(source, 0..source.len()).unwrap();
        assert_eq!((table.rows, table.columns), (3, 2));
        assert_eq!(&source[table.caption.clone().unwrap()], "Example");
        assert_eq!(table.cells[0].widths, vec![90]);
        assert_eq!(table.cells[2].valign, 1);
        assert_eq!(table.cells[3].align.as_deref(), Some("right"));
        assert_eq!(table.cells[2].runs[1].text, "\n");
        assert!(table.edit(source, 0, HtmlTableIntent::DeleteRow { row: 1 }).is_err());
        let styled = SAMPLE.replace("data-colwidth=\"80\"", "style=\"color:red\"");
        let table = HtmlTable::parse(&styled, 0..styled.len()).unwrap();
        assert!(!table.editable_grid);
        assert!(table.edit(&styled, 0, HtmlTableIntent::InsertColumn { at: 1 }).is_err());
    }

    #[test]
    fn html_plain_table_pages_map_only_real_rows() {
        for header in ["<table>", "<table class='sheet'><tbody>"] {
            let source = "<tr><td>中文&amp;A</td></tr>";
            let slice = crate::text_document::TableSlice { html: true, nested: false, header_bytes: header.len(),
                preceding_bytes: 32768, first_body_row: 42, continues: true, column_offset: None,
                header_hash: 0, sample_hash: 0 };
            let page = HtmlTable::parse_page(source, header, &slice).unwrap();
            assert_eq!(page.source, 0..source.len());
            assert_eq!(&source[page.cells[0].runs[1].source.clone()], "&amp;");
            assert!(!page.editable_grid);
        }
    }

    #[test]
    fn html_disallowed_actions_do_not_become_links_or_images() {
        let source = r#"<p><a href="java&#x73;cript:bad()">文字</a><script><img src="bad.png"></script> tail</p>"#;
        let fragment = HtmlFragment::parse(source, 0..source.len()).unwrap();
        assert!(fragment.cells[0].runs.iter().all(|r| r.link.is_none() && r.atom.is_none()));
        assert_eq!(fragment.cells[0].runs.last().unwrap().text, " tail");
        let image = r#"<img loading="lazy" src=" jAvAsCrIpT:bad()">"#;
        assert!(atom_at(image, 0).is_none());
        assert!(raw_block("  <ScRiPt type='text/javascript'>\n<img src='x'>\n</script>"));
        assert!(!raw_block("<script-example>"));
        let raw = "<script>\n<p><img src='bad.png'></p>\n</script>";
        assert!(super::super::parse::fixture(raw).html_fragments.is_empty());
    }

    #[test]
    fn div_renders_without_container_card() {
        for align in ["left", "center", "right"] {
            let source = format!("<div align=\"{align}\"><img src=\"doc/logo.webp\" alt=\"OncePower\"></div>");
            let fragment = HtmlFragment::parse(&source, 0..source.len()).unwrap();
            assert!(!fragment.card);
            assert_eq!(fragment.source, 0..source.len());
            assert_eq!(fragment.cells[0].align.as_deref(), Some(align));
            assert!(matches!(fragment.cells[0].runs[0].atom, Some(InlineAtom::Image { .. })));
        }
        for source in [r#"<div class="note" id="example" align="center">正文</div>"#, "<div>正文</div>", "<div><p>正文</p></div>"] {
            let fragment = HtmlFragment::parse(source, 0..source.len()).unwrap();
            assert!(!fragment.card);
            assert_eq!(fragment.cells[0].runs[0].text, "正文");
        }
        let section = "<section align=\"center\">正文</section>";
        assert!(HtmlFragment::parse(section, 0..section.len()).unwrap().card);
    }
    #[test]
    fn original_html_contract_preserves_spans_entities_and_attributes() {
        let table = HtmlTable::parse(SAMPLE, 0..SAMPLE.len()).unwrap();
        assert_eq!((table.rows, table.columns, table.cells.len()), (2, 3, 4));
        let cell = &table.cells[0];
        assert_eq!(cell.rowspan, 2);
        assert_eq!(cell.widths, vec![80]);
        assert_eq!(
            cell.runs
                .iter()
                .map(|run| run.text.as_str())
                .collect::<String>(),
            "中&😀"
        );
        assert_eq!(&SAMPLE[cell.runs[1].source.clone()], "&amp;");
        assert!(
            HtmlTable::parse(
                &SAMPLE.replace("data-colwidth=\"80\"", "style=\"color:red\""),
                0..SAMPLE.len()
            )
            .is_none()
        );
    }
    #[test]
    fn structural_edits_keep_merged_content_and_valid_grid() {
        let table = HtmlTable::parse(SAMPLE, 0..SAMPLE.len()).unwrap();
        for (intent, expected) in [
            (HtmlTableIntent::InsertRow { at: 1 }, (3, 3)),
            (HtmlTableIntent::DeleteRow { row: 0 }, (1, 3)),
            (HtmlTableIntent::InsertColumn { at: 2 }, (2, 4)),
            (HtmlTableIntent::DeleteColumn { column: 1 }, (2, 2)),
            (
                HtmlTableIntent::Resize {
                    rows: 4,
                    columns: 5,
                },
                (4, 5),
            ),
        ] {
            let result = table.edit(SAMPLE, 100, intent).unwrap();
            let changed = &result.edits[0].inserted_text;
            let parsed = HtmlTable::parse(changed, 0..changed.len()).unwrap();
            assert_eq!((parsed.rows, parsed.columns), expected);
            assert!(changed.contains("中&amp;😀"));
        }
    }

    fn reorder(source: &str, intent: HtmlTableIntent) -> (String, usize) {
        let range = source.find("<table").unwrap()..source.find("</table>").unwrap() + "</table>".len();
        let table = HtmlTable::parse(source, range.clone()).unwrap();
        let base = 100;
        let result = table.edit(source, base, intent).unwrap();
        let mut text = source.to_owned();
        for edit in result.edits.iter().rev() {
            assert_eq!(edit.to_byte - edit.from_byte, edit.inserted_text.len() as u64);
            text.replace_range((edit.from_byte - base) as usize..(edit.to_byte - base) as usize, &edit.inserted_text);
        }
        let moved = HtmlTable::parse(&text, range).unwrap();
        let caret = (result.selection.head_byte - base) as usize;
        let cell = moved.cell_at(caret).unwrap();
        assert_eq!(cell.runs[0].source.start, caret);
        (text, caret)
    }

    #[test]
    fn html_reorder_rows_preserves_surroundings_and_header() {
        use HtmlTableIntent::MoveRow;
        let render = |rows: [&str; 3]| format!(
            "开头\r\n<table data-nomo-table='semantic'><tbody><tr><th><p>标题</p></th></tr>\r\n  {}\r\n</tbody></table>\r\n结尾",
            rows.join("\r\n  <!-- gap -->\r\n  ")
        );
        let a = "<tr><td><p><strong>中文&amp;😀</strong></p></td></tr>";
        let b = "<tr><td><p>短</p></td></tr>";
        let c = "<tr><td><p></p></td></tr>";
        let source = render([a, b, c]);
        let (moved, caret) = reorder(&source, MoveRow { from: 1, to: 3 });
        assert_eq!(moved, render([b, c, a]));
        assert!(moved[caret..].starts_with("中文&amp;😀"));
        assert_eq!(reorder(&moved, MoveRow { from: 3, to: 1 }).0, source);
    }

    #[test]
    fn html_reorder_columns_moves_width_alignment_and_raw_markup() {
        use HtmlTableIntent::MoveColumn;
        let headers = ["<th><p>一</p></th>", "<th><p>二</p></th>", "<th data-colwidth='170'><p>位置</p></th>"];
        let cells = ["<td><p>A</p></td>", "<td><p>B</p></td>", "<td data-align='right'><p>东&amp;西</p></td>"];
        let render = |order: [usize; 3]| format!(
            "<table data-nomo-table='semantic'><tbody><tr>{}</tr><tr>{}</tr></tbody></table>",
            order.map(|i| headers[i]).join("  "), order.map(|i| cells[i]).join("<!-- gap -->")
        );
        let source = render([0, 1, 2]);
        let (moved, caret) = reorder(&source, MoveColumn { from: 2, to: 0 });
        assert_eq!(moved, render([2, 0, 1]));
        assert!(moved[caret..].starts_with("位置"));
        assert_eq!(reorder(&moved, MoveColumn { from: 0, to: 2 }).0, source);
    }

    #[test]
    fn html_reorder_rejects_spans_external_grids_and_invalid_targets() {
        use HtmlTableIntent::{MoveColumn, MoveRow};
        let plain = "<table data-nomo-table='semantic'><tbody><tr><th><p>A</p></th></tr><tr><td><p>B</p></td></tr></tbody></table>";
        let table = HtmlTable::parse(plain, 0..plain.len()).unwrap();
        assert!(table.can_reorder());
        for intent in [MoveRow { from: 0, to: 1 }, MoveRow { from: 1, to: 0 }, MoveRow { from: 1, to: 1 },
            MoveColumn { from: 0, to: usize::MAX }] {
            assert!(table.edit(plain, 0, intent).is_err());
        }
        let no_header = plain.replace("th>", "td>");
        let reversed = "<table data-nomo-table='semantic'><tbody><tr><td><p>B</p></td></tr><tr><td><p>A</p></td></tr></tbody></table>";
        assert_eq!(reorder(&no_header, MoveRow { from: 0, to: 1 }).0, reversed);
        let external = plain.replace("data-nomo-table='semantic'", "class='legacy'");
        for source in [SAMPLE, external.as_str()] {
            let table = HtmlTable::parse(source, 0..source.len()).unwrap();
            assert!(!table.can_reorder());
            assert!(table.edit(source, 0, MoveColumn { from: 0, to: 1 }).is_err());
            assert!(table.edit(source, 0, MoveRow { from: 0, to: 1 }).is_err());
        }
    }
    #[test]
    fn resizing_headerless_tables_does_not_create_header_cells() {
        let text = SAMPLE.replace("<th ", "<td ").replace("</th>", "</td>");
        let table = HtmlTable::parse(&text, 0..text.len()).unwrap();
        let result = table
            .edit(
                &text,
                0,
                HtmlTableIntent::Resize {
                    rows: 3,
                    columns: 20,
                },
            )
            .unwrap();
        let next = &result.edits[0].inserted_text;
        let table = HtmlTable::parse(next, 0..next.len()).unwrap();
        assert!(table.cells.iter().all(|cell| !cell.header));
        assert_eq!((table.rows, table.columns), (3, 20));
    }
}
#[cfg(test)]
mod atom_tests {
    use super::*;
    #[test]
    fn cell_atoms_roundtrip_and_delete_as_whole_source_tokens() {
        let source = "<table data-nomo-table=\"semantic\"><tbody><tr><td><p>a<img src=\"a.png\" alt=\"中&amp;文\" width=\"80\"><br data-nomo-break=\"soft\"><span class=\"math-inline\" data-tex=\"x^2\">$x^2$</span><span class=\"comment-inline\" data-comment=\"注释\"></span><sup class=\"footnote-ref\" data-footnote-id=\"n\">n</sup>b</p></td></tr></tbody></table>";
        let table = HtmlTable::parse(source, 0..source.len()).unwrap();
        let atoms: Vec<_> = table.cells[0]
            .runs
            .iter()
            .filter(|r| r.atom.is_some())
            .collect();
        assert_eq!(atoms.len(), 4);
        let parsed = super::super::parse::fixture(source);
        let image = atoms[0];
        let result = super::super::commands::apply_semantic(
            &parsed,
            DocumentSelection::caret(parsed.identity.from_byte + image.source.end as u64),
            super::super::commands::EditIntent::Backspace,
        )
        .unwrap();
        assert_eq!(result.edits.len(), 1);
        assert_eq!(
            result.edits[0].from_byte,
            parsed.identity.from_byte + image.source.start as u64
        );
        assert_eq!(
            result.edits[0].to_byte,
            parsed.identity.from_byte + image.source.end as u64
        );
        let atom = atoms[1].atom.as_ref().unwrap();
        let replacement = atom.with_text("a < b & c").unwrap();
        let changed = source.replace(&source[atoms[1].source.clone()], &replacement);
        let table = HtmlTable::parse(&changed, 0..changed.len()).unwrap();
        assert!(
            table.cells[0]
                .runs
                .iter()
                .any(|r| matches!(&r.atom, Some(InlineAtom::Math(tex)) if tex == "a < b & c"))
        );
        assert!(
            HtmlTable::parse(
                &source.replace("width=\"80\"", "onclick=\"x()\""),
                0..source.replace("width=\"80\"", "onclick=\"x()\"").len()
            )
            .is_none()
        );
    }
}
