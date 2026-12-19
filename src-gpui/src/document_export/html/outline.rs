//! 从这一轮实际输出的标题收集导航，避免重复解析正文或再次生成锚点。
use super::{Arc, Output};

struct Entry {
    level: u8,
    id: Arc<str>,
    label: String,
}

#[derive(Default)]
pub(super) struct Outline {
    entries: Vec<Entry>,
    current: Option<Entry>,
}

impl Outline {
    pub(super) fn begin(&mut self, level: u8, id: &Arc<str>) {
        self.current = Some(Entry { level, id: id.clone(), label: String::new() });
    }

    pub(super) fn text(&mut self, text: &str) {
        let Some(entry) = &mut self.current else { return; };
        // 超长标题只缩短导航文案。正文和锚点不变，条目数受导出的标题上限约束。
        const LIMIT: usize = 1024;
        let remaining = LIMIT.saturating_sub(entry.label.len());
        if text.len() <= remaining {
            entry.label.push_str(text);
        } else if entry.label.len() <= LIMIT {
            entry.label.push_str(&text[..text.ceil_char_boundary(remaining)]);
            entry.label.push('…');
        }
    }

    pub(super) fn end(&mut self) {
        if let Some(entry) = self.current.take().filter(|entry| !entry.label.trim().is_empty()) {
            self.entries.push(entry);
        }
    }

    pub(super) fn write(self, output: &mut Output<'_>, title: &str) -> Result<(), String> {
        if self.entries.is_empty() { return Ok(()); }
        output.raw("<nav class=\"nomo-outline\" aria-label=\"")?;
        output.attr(title)?;
        output.raw("\"><input type=\"checkbox\" id=\"nomo_outline_toggle\"><label for=\"nomo_outline_toggle\">")?;
        output.text(title)?;
        output.raw("</label><div>")?;
        // 只为实际存在的父标题嵌套列表，跳级时不产生空的列表项。
        let mut levels = Vec::with_capacity(6);
        for entry in self.entries {
            let depth = levels.partition_point(|level| *level < entry.level);
            while levels.len() > depth + 1 {
                output.raw("</li></ol>")?;
                levels.pop();
            }
            if let Some(level) = levels.get_mut(depth) {
                output.raw("</li>")?;
                *level = entry.level;
            } else {
                output.raw("<ol>")?;
                levels.push(entry.level);
            }
            output.raw("<li><a href=\"#")?;
            // 原生 HTML 的 id 可以包含字面百分号，浏览器解析片段时会做 URL 解码。
            if entry.id.contains('%') { output.attr(&entry.id.replace('%', "%25"))?; }
            else { output.attr(&entry.id)?; }
            output.raw("\">")?;
            output.text(entry.label.trim())?;
            output.raw("</a>")?;
        }
        for _ in levels { output.raw("</li></ol>")?; }
        output.raw("</div></nav>")
    }
}
