//! 编辑、剪贴板及导出共用的受限行内 HTML 样式；不加载字体、不保留正文。
use super::nomo_syntax::HtmlTag;
use crate::layout::{ColorRole, InlineStyle};

#[derive(Clone, Default)]
pub(crate) struct HtmlStyle {
    pub foreground: Option<ColorRole>,
    pub background: Option<ColorRole>,
    pub font_family: Option<gpui::SharedString>,
    pub font_scale: u16,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strike: Option<bool>,
    pub shift: Option<i8>,
    pub mono: bool,
    mark: bool,
    link: bool,
    relative: bool,
}

impl HtmlStyle {
    pub fn parse(tag: &HtmlTag) -> Self {
        let attr = |name: &str| tag.attrs.get(name).map(String::as_str);
        let mut style = Self::default();
        match tag.name.as_str() {
            "b" | "strong" => style.bold = Some(true),
            "em" | "i" => style.italic = Some(true),
            "u" | "ins" => style.underline = Some(true),
            "s" | "strike" | "del" => style.strike = Some(true),
            "sub" => style.shift = Some(-1),
            "sup" => style.shift = Some(1),
            "mark" => style.mark = true,
            "kbd" | "code" => style.mono = true,
            "a" if attr("href").is_some() => style.link = true,
            "small" | "big" => {
                style.font_scale = if tag.name == "small" { 833 } else { 1200 };
                style.relative = true;
            }
            "font" => style.font_scale = attr("size").and_then(font_scale).unwrap_or(0),
            _ => {}
        }
        if tag.attrs.is_empty() { return style; }
        style.foreground = attr("color").and_then(css_color).map(ColorRole::Rgba);
        style.font_family = attr("face").and_then(font_family).map(Into::into);
        // 只遍历一次当前标签的声明。不支持的值不覆盖之前生效的声明。
        for (key, value) in declarations(attr("style").unwrap_or_default()) {
            if key.eq_ignore_ascii_case("color") {
                if let Some(color) = css_color(value) { style.foreground = Some(ColorRole::Rgba(color)); }
            } else if key.eq_ignore_ascii_case("background-color") || key.eq_ignore_ascii_case("background") {
                if let Some(color) = css_color(value) { style.background = Some(ColorRole::Rgba(color)); }
            } else if key.eq_ignore_ascii_case("font-family") {
                if let Some(name) = font_family(value) { style.font_family = Some(name.into()); }
            } else if key.eq_ignore_ascii_case("font-size") {
                if let Some((scale, relative)) = css_size(value) {
                    style.font_scale = scale;
                    style.relative = relative;
                }
            } else if key.eq_ignore_ascii_case("font-weight") {
                if let Some(bold) = css_bold(value) { style.bold = Some(bold); }
            } else if key.eq_ignore_ascii_case("font-style") {
                if let Some(italic) = css_italic(value) { style.italic = Some(italic); }
            } else if key.eq_ignore_ascii_case("text-decoration") || key.eq_ignore_ascii_case("text-decoration-line") {
                if let Some((underline, strike)) = decoration(value) {
                    style.underline = Some(underline);
                    style.strike = Some(strike);
                }
            } else if key.eq_ignore_ascii_case("vertical-align") {
                if let Some(shift) = css_shift(value) { style.shift = Some(shift); }
            }
        }
        if let Some(class) = attr("class") {
            let palette = |prefix: &str| class.split_whitespace()
                .find_map(|class| class.strip_prefix(prefix)).and_then(palette_index).map(ColorRole::Palette);
            style.foreground = palette("nomo-fg-").or(style.foreground);
            style.background = palette("nomo-bg-").or(style.background);
        }
        style
    }

    pub fn resolved_scale(&self, parent: u16) -> u16 {
        if self.font_scale == 0 { return parent; }
        if !self.relative || parent == 0 { return self.font_scale; }
        ((u32::from(parent) * u32::from(self.font_scale) + 500) / 1000).clamp(500, 3000) as u16
    }

    pub fn apply_to(&self, style: &mut InlineStyle) {
        if self.link {
            style.color = ColorRole::Link;
            style.underline = true;
            style.no_hyphenation = true;
        }
        if self.mono {
            style.mono = true;
            style.code_bg = true;
            style.color = ColorRole::InlineCode;
            style.no_hyphenation = true;
        }
        if self.mark { style.bg = 1; style.bg_color = None; }
        if let Some(color) = self.foreground { style.color = color; }
        match self.background {
            Some(ColorRole::Palette(index)) => { style.bg = index + 2; style.bg_color = None; }
            Some(ColorRole::Rgba(value)) => { style.bg = 0; style.bg_color = Some(value); }
            _ => {}
        }
        if let Some(family) = &self.font_family { style.font_family = Some(family.clone()); }
        style.font_scale = self.resolved_scale(style.font_scale);
        if let Some(bold) = self.bold { style.bold = bold; style.extra_bold &= bold; }
        if let Some(italic) = self.italic { style.italic = italic; }
        if let Some(underline) = self.underline { style.underline = underline; }
        if let Some(strike) = self.strike { style.strike = strike; }
        if let Some(shift) = self.shift { style.shift = shift; }
    }
}

fn declarations(input: &str) -> impl Iterator<Item = (&str, &str)> {
    input.split(';').filter_map(|entry| {
        let (key, value) = entry.split_once(':')?;
        let (key, value) = (key.trim(), value.trim());
        let value = value.strip_suffix("!important").unwrap_or(value).trim_end();
        (!value.is_empty() && key.len() <= 32 && value.len() <= 512).then_some((key, value))
    })
}

// 与 Metrics 的 16px 设计基准共用缩放。em/百分比在继承后再次限幅，嵌套不放大预算。
fn css_size(value: &str) -> Option<(u16, bool)> {
    let value = value.to_ascii_lowercase();
    let (number, divisor, relative) = if let Some(px) = value.strip_suffix("px") {
        (px, 16.0, false)
    } else if let Some(pt) = value.strip_suffix("pt") {
        (pt, 12.0, false)
    } else if let Some(em) = value.strip_suffix("em") {
        (em, 1.0, true)
    } else {
        (value.strip_suffix('%')?, 100.0, true)
    };
    let size = number.parse::<f32>().ok()?;
    (size.is_finite() && size > 0.0).then(|| ((size / divisor * 1000.0).round().clamp(500.0, 3000.0) as u16, relative))
}

fn css_bold(value: &str) -> Option<bool> {
    if value.eq_ignore_ascii_case("bold") { return Some(true); }
    if value.eq_ignore_ascii_case("normal") { return Some(false); }
    let weight = value.parse::<u16>().ok()?;
    (1..=1000).contains(&weight).then_some(weight >= 600)
}

fn css_italic(value: &str) -> Option<bool> {
    if value.eq_ignore_ascii_case("normal") { return Some(false); }
    (value.eq_ignore_ascii_case("italic") || value.eq_ignore_ascii_case("oblique")).then_some(true)
}

fn css_shift(value: &str) -> Option<i8> {
    if value.eq_ignore_ascii_case("super") { return Some(1); }
    if value.eq_ignore_ascii_case("sub") { return Some(-1); }
    value.eq_ignore_ascii_case("baseline").then_some(0)
}

fn decoration(value: &str) -> Option<(bool, bool)> {
    if value.eq_ignore_ascii_case("none") { return Some((false, false)); }
    let (mut underline, mut strike) = (false, false);
    for word in value.split_ascii_whitespace() {
        if word.eq_ignore_ascii_case("underline") { underline = true; }
        else if word.eq_ignore_ascii_case("line-through") { strike = true; }
        else { return None; }
    }
    (underline || strike).then_some((underline, strike))
}

pub(crate) fn css_color(value: &str) -> Option<u32> {
    if value.len() > 128 { return None; }
    let value = value.trim().to_ascii_lowercase();
    let value = value.trim_end_matches("!important").trim();
    // SVG 的兼容解析会把非法十六进制字符当作 0；这里只接受完整有效色值。
    if let Some(hex) = value.strip_prefix('#') {
        if !matches!(hex.len(), 3 | 4 | 6 | 8) || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) { return None; }
    }
    let color: svgtypes::Color = value.parse().ok()?;
    Some(u32::from_be_bytes([color.red, color.green, color.blue, color.alpha]))
}

pub(crate) fn font_family(value: &str) -> Option<String> {
    let family = value.split(',').next()?.trim().trim_matches(['\'', '"']).trim();
    (!family.is_empty() && family.len() <= 128 && !family.chars().any(char::is_control)).then(|| family.to_owned())
}

fn font_size(value: &str) -> Option<i16> {
    let value = value.trim();
    let number = value.parse::<i16>().ok()?;
    Some((if value.starts_with(['+', '-']) { number.saturating_add(3) } else { number }).clamp(1, 7))
}
pub(crate) fn font_scale(value: &str) -> Option<u16> {
    // HTML 的 1–7 档对应 x-small 到 xxx-large；3 继承段落基准字号。
    Some([625, 813, 1000, 1125, 1500, 2000, 3000][font_size(value)? as usize - 1])
}

fn palette_index(value: &str) -> Option<u8> {
    match value.to_ascii_lowercase().as_str() {
        "red" | "crimson" | "tomato" => Some(0),
        "orange" | "darkorange" | "coral" => Some(1),
        "yellow" | "gold" | "khaki" => Some(2),
        "green" | "lime" | "seagreen" | "limegreen" => Some(3),
        "blue" | "royalblue" | "dodgerblue" | "skyblue" | "lightblue" => Some(4),
        "purple" | "violet" | "magenta" | "orchid" => Some(5),
        "gray" | "grey" | "silver" | "darkgray" | "lightgray" => Some(6),
        _ => None,
    }
}

pub(crate) fn safe_style(input: &str) -> String {
    declarations(input).filter_map(|(key, value)| {
        let key = key.to_ascii_lowercase();
        let value = match key.as_str() {
            "color" | "background-color" | "background" => format!("#{:08x}", css_color(value)?),
            "font-family" => {
                let family = font_family(value)?;
                let mut escaped = String::from("\"");
                for ch in family.chars() {
                    if ch.is_alphanumeric() || matches!(ch, ' ' | '-') { escaped.push(ch); }
                    else { escaped.push_str(&format!("\\{:x} ", ch as u32)); }
                }
                escaped.push('"'); escaped
            },
            "font-size" => {
                let (scale, relative) = css_size(value)?;
                if relative { format!("{}em", f32::from(scale) / 1000.0) }
                else { format!("{}px", f32::from(scale) * 16.0 / 1000.0) }
            }
            "font-weight" => if css_bold(value)? { "bold" } else { "normal" }.to_owned(),
            "font-style" => if css_italic(value)? { "italic" } else { "normal" }.to_owned(),
            "text-decoration" | "text-decoration-line" => match decoration(value)? {
                (true, true) => "underline line-through",
                (true, false) => "underline",
                (false, true) => "line-through",
                _ => "none",
            }.to_owned(),
            "vertical-align" => match css_shift(value)? {
                1 => "super", -1 => "sub", _ => "baseline",
            }.to_owned(),
            "text-align" if matches!(value, "left" | "center" | "right" | "justify") => value.to_owned(),
            "width" | "max-width" | "height" => crate::image_import::normalize_width(value)?,
            _ => return None,
        };
        Some(format!("{key}:{value}"))
    }).collect::<Vec<_>>().join(";")
}

/// 返回经过校验的属性值，调用方仍负责 HTML 属性转义。
pub(crate) fn safe_attribute(tag: &str, name: &str, value: &str) -> Option<String> {
    match name {
        "style" => Some(safe_style(value)),
        "color" if tag == "font" => css_color(value).map(|color| format!("#{:06x}", color >> 8)),
        "face" if tag == "font" => font_family(value),
        "size" if tag == "font" => font_size(value).map(|size| size.to_string()),
        "class" => {
            let classes = value.split_whitespace().filter(|class| ["nomo-fg-", "nomo-bg-"].iter()
                .any(|prefix| class.strip_prefix(prefix).and_then(palette_index).is_some())).collect::<Vec<_>>().join(" ");
            (!classes.is_empty()).then_some(classes)
        },
        _ => None,
    }
}

/// 输出只含白名单 CSS；legacy font 的透明色通过 CSS 保留，色板在导出时固定为当前主题。
pub(crate) fn safe_tag_style(tag: &HtmlTag, theme: Option<&crate::theme::Theme>) -> String {
    let safe = safe_style(tag.attrs.get("style").map(String::as_str).unwrap_or_default());
    // 颜色在下方按有效作用域输出一次，避免反复复制时追加重复声明。
    let mut css = safe.split(';').filter(|entry| !entry.split_once(':').is_some_and(|(key, _)|
        matches!(key, "color" | "background" | "background-color"))).collect::<Vec<_>>().join(";");
    let style = HtmlStyle::parse(tag);
    for (key, color) in [("color", style.foreground), ("background-color", style.background)] {
        let Some(color) = color else { continue; };
        let rgba = match color {
            ColorRole::Rgba(value) => value,
            ColorRole::Palette(index) => {
                let Some(theme) = theme else { continue; };
                let color = gpui::Rgba::from(if key == "color" { theme.palette_fg[usize::from(index).min(6)] } else { theme.palette_bg[usize::from(index).min(6)] });
                u32::from_be_bytes([color.r, color.g, color.b, color.a].map(|value| (value * 255.0).round() as u8))
            },
            _ => continue,
        };
        if !css.is_empty() { css.push(';'); }
        css.push_str(&format!("{key}:#{rgba:08x}"));
    }
    css
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &str) -> HtmlStyle {
        HtmlStyle::parse(&super::super::nomo_syntax::html_tag(input, 0).unwrap())
    }

    #[test]
    fn html_css_inherits_caps_and_ignores_invalid_declarations() {
        let mut style = InlineStyle::default();
        parse(r#"<span style="color:red;color:invalid;FONT-SIZE:24px; font-weight:700; font-style:italic; background-color:#f008">"#)
            .apply_to(&mut style);
        assert_eq!(style.font_scale, 1500);
        assert_eq!(style.color, ColorRole::Rgba(0xff0000ff));
        assert_eq!(style.bg_color, Some(0xff000088));
        assert!(style.bold && style.italic);
        parse(r#"<span style="font-size:120%;font-weight:normal;text-decoration:underline line-through;vertical-align:sub">"#)
            .apply_to(&mut style);
        assert_eq!(style.font_scale, 1800);
        assert!(!style.bold && style.italic && style.underline && style.strike);
        assert_eq!(style.shift, -1);
        parse(r#"<span style="font-size:2em">"#).apply_to(&mut style);
        assert_eq!(style.font_scale, 3000);
        parse(r#"<span style="font-size:12pt">"#).apply_to(&mut style);
        assert_eq!(style.font_scale, 1000);
    }

    #[test]
    fn html_css_output_contains_only_validated_properties() {
        assert_eq!(safe_style("font-size:120%;font-style:oblique;vertical-align:super;text-decoration:none;font-weight:700"),
            "font-size:1.2em;font-style:italic;vertical-align:super;text-decoration:none;font-weight:bold");
        assert!(safe_style("font-size:NaNpx;font-size:-1pt;font-style:url(x);text-decoration:underline expression(x);background:url(x);display:none;position:absolute").is_empty());
    }
}
