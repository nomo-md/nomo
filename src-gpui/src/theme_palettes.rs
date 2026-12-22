//! 从 vscode-office 移植的内置配色：资源文件只保存基础色，启动时以默认主题为底展开成完整令牌。
use super::catalog::{ColorTheme, Mermaid, Variant};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Source { themes: Vec<Entry>, palettes: BTreeMap<String, BTreeMap<String, String>> }

#[derive(Deserialize)]
struct Entry { id: String, name: String, light: Option<String>, dark: Option<String> }

type Rgb = [f32; 3];

/// `template` 提供排版令牌和未被配色覆盖的颜色。只有单一明暗的配色只生成对应变体。
pub(super) fn themes(template: &ColorTheme) -> Vec<ColorTheme> {
    let source: Source = serde_json::from_str(include_str!("../resources/palette-themes.json")).expect("内置配色定义");
    source.themes.iter().map(|entry| {
        let variants = [("light", &entry.light, false), ("dark", &entry.dark, true)].into_iter()
            .filter_map(|(scheme, key, dark)| key.as_ref()
                .map(|key| (scheme.to_string(), variant(template.variant(dark), &source.palettes[key], dark))))
            .collect();
        ColorTheme {
            schema_version: 1, id: entry.id.clone(), version: "1.0.0".into(), author: "Nomo".into(),
            localized_names: BTreeMap::from([("en-US".into(), entry.name.clone())]),
            style_profile: template.style_profile.clone(), base_theme_id: None, variants,
        }
    }).collect()
}

fn variant(template: &Variant, palette: &BTreeMap<String, String>, dark: bool) -> Variant {
    let color = |key: &str| parse(&palette[key]);
    let (bg, fg, rail, accent, pre) = (color("bg"), color("fg"), color("rail"), color("accent"), color("preBg"));
    // 部分配色的次要文字很淡，而界面大量使用它：对比度不足时向正文色靠拢。
    let muted = readable(color("muted"), bg, fg, 3.6);
    let mut result = template.clone();
    result.name = Some(palette["name"].clone());
    result.shiki_theme = "tokens".into();
    result.mermaid = Mermaid { theme: "base".into() };
    let mut set = |key: &str, value: String| { result.tokens.insert(key.into(), value); };
    for key in ["background", "rail", "chrome", "titlebarBackground"] { set(key, hex(rail)); }
    for key in ["surface", "documentBackground"] { set(key, hex(bg)); }
    for key in ["foreground", "titlebarForeground", "codeForeground"] { set(key, hex(fg)); }
    for key in ["border", "titlebarBorder", "tableBorder"] { set(key, hex(color("border"))); }
    for key in ["mutedForeground", "codePunctuation", "scrollbarThumb"] { set(key, hex(muted)); }
    for (key, source) in [("heading", "heading"), ("link", "link"), ("blockquoteBorder", "quoteBorder"),
        ("tableHeaderBackground", "tableHeadBg"), ("dropdownBorder", "uiBorder"), ("codeBorder", "preBorder"),
        ("codeKeyword", "keyword"), ("codeOperator", "keyword"), ("codeString", "string"), ("codeNumber", "number"),
        ("codeBoolean", "number"), ("codeComment", "comment"), ("codeFunction", "function"), ("codeTag", "class"),
        ("codeParameter", "attr"), ("codeInserted", "green"), ("codeDeleted", "red"),
        ("inlineCodeBackground", "codeBg"), ("inlineCodeForeground", "codeFg")] {
        set(key, hex(color(source)));
    }
    set("accent", hex(accent));
    set("accentFill", hex(accent));
    set("accentStrong", hex(mix(accent, fg, 0.35)));
    set("onAccent", hex(if dark { rail } else { [1.0; 3] }));
    set("sidebarActive", hex(mix(rail, accent, 0.18)));
    set("hoverBackground", hex(mix(rail, fg, 0.07)));
    set("selection", alpha(accent, if dark { 0.3 } else { 0.2 }));
    set("blockquoteForeground", hex(readable(color("quoteFg"), bg, fg, 4.5)));
    set("blockquoteClassicBackground", hex(pre));
    set("codeBackground", hex(pre));
    for (key, source) in [("success", "green"), ("warning", "yellow"), ("danger", "red")] {
        set(key, hex(readable(color(source), bg, fg, 3.6)));
    }
    for (kind, source) in [("Note", "blue"), ("Tip", "green"), ("Important", "purple"), ("Warning", "yellow"), ("Caution", "red")] {
        set(&format!("callout{kind}Border"), hex(color(source)));
        set(&format!("callout{kind}Foreground"), hex(readable(color(source), bg, fg, 4.5)));
        set(&format!("callout{kind}ClassicBackground"), hex(pre));
    }
    set("dropdownBackground", alpha(if dark { mix(bg, fg, 0.05) } else { bg }, 0.97));
    set("scrollbarTrack", alpha(fg, 0.04));
    set("scrollbarThumbIdle", alpha(muted, 0.6));
    set("scrollbarThumbHover", hex(mix(muted, fg, 0.3)));
    set("scrollbarThumbActive", hex(mix(muted, fg, 0.6)));
    result
}

fn parse(value: &str) -> Rgb {
    let number = u32::from_str_radix(value.trim_start_matches('#'), 16).expect("内置配色使用 #rrggbb");
    [16, 8, 0].map(|shift| ((number >> shift) & 0xff) as f32 / 255.0)
}

fn bytes(color: Rgb) -> [u8; 3] { color.map(|channel| (channel.clamp(0.0, 1.0) * 255.0).round() as u8) }

fn hex(color: Rgb) -> String {
    let [r, g, b] = bytes(color);
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn alpha(color: Rgb, alpha: f32) -> String {
    let [r, g, b] = bytes(color);
    format!("rgba({r}, {g}, {b}, {alpha})")
}

fn mix(from: Rgb, to: Rgb, amount: f32) -> Rgb {
    std::array::from_fn(|index| from[index] + (to[index] - from[index]) * amount)
}

fn contrast(left: Rgb, right: Rgb) -> f32 {
    let luminance = |color: Rgb| {
        let [r, g, b] = color.map(|channel| if channel <= 0.04045 { channel / 12.92 } else { ((channel + 0.055) / 1.055).powf(2.4) });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (left, right) = (luminance(left), luminance(right));
    (left.max(right) + 0.05) / (left.min(right) + 0.05)
}

fn readable(color: Rgb, background: Rgb, toward: Rgb, ratio: f32) -> Rgb {
    (0..=10).map(|step| mix(color, toward, step as f32 / 10.0))
        .find(|candidate| contrast(*candidate, background) >= ratio)
        .unwrap_or(toward)
}
