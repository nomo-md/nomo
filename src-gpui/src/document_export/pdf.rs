//! A4 原生分页；正文以嵌入字体输出，增强图形按有界位图输出。
use super::{Appearance, ExportReport, Job, layout::{self, Draw, Item, ItemKind, Pages, Sheet, rgb_bytes}, media::{self, PreparedMedia}, model::Model};
use krilla::{Document, color::rgb, geom::{Point, Rect, Size, Transform, PathBuilder}, image::Image,
    metadata::Metadata, outline::{Outline, OutlineNode}, annotation::{Annotation, LinkAnnotation, Target}, action::LinkAction, destination::XyzDestination,
    num::NormalizedF32, page::PageSettings, paint::Fill};
use std::path::Path;

#[path = "pdf_reviews.rs"]
mod reviews;

const PAGE_W: f32 = 595.28;
const PAGE_H: f32 = 841.89;
const MARGIN: f32 = 56.69;
const A4: Sheet = Sheet { width: PAGE_W, height: PAGE_H, margin: MARGIN };

pub(super) fn render(model: &Model, mut media: PreparedMedia, title: &str, appearance: &Appearance, path: Option<&Path>, job: &Job, report: &mut ExportReport, reviews: &[crate::reviews::Review]) -> Result<Vec<u8>, String> {
    let Pages { fonts, mut pages, destinations, headings, mut image_uses } = layout::paginate(model, &media, appearance, A4, job, report)?;
    job.check()?;
    let mut images = vec![None; media.image_count()];
    let mut doc = Document::new(); doc.set_metadata(Metadata::new().title(title.into()));
    let mut outline = Outline::new();
    // 递归建立真正的标题层级，层级跳跃也允许（例如 H1 后直接 H3）。
    fn nodes(items: &[(u8, String, usize, f32)], at: &mut usize, parent: u8) -> Vec<OutlineNode> {
        let mut result = Vec::new();
        while let Some((level, text, page, y)) = items.get(*at) {
            if *level <= parent { break; }
            let level = *level;
            let mut node = OutlineNode::new(text.clone(), XyzDestination::new(*page, Point::from_xy(MARGIN, *y)));
            *at += 1;
            for child in nodes(items, at, level) { node.push_child(child); }
            result.push(node);
        }
        result
    }
    let mut paper = (PAGE_W, PAGE_H);
    let mut sheet_transform = None;
    if let Some(sheet) = &appearance.print_sheet {
        // Keep source pagination stable. Omit excluded text, links and outline titles from the file.
        let mut index = 0;
        pages.retain(|draws| {
            let selected = (sheet.ranges.is_empty() || sheet.ranges.iter().any(|r| r.contains(&index)))
                && sheet.even_pages.is_none_or(|even| even == (index % 2 == 1));
            index += 1;
            if !selected {
                for draw in draws {
                    if let Draw::Item { item: Item { kind: ItemKind::Image(id), .. }, .. } = draw {
                        image_uses[*id] -= 1;
                    }
                }
            }
            selected
        });
        if pages.is_empty() { return Err("选定的页码范围内没有可打印的页面。".into()); }
        if sheet.reverse_order { pages.reverse(); }
        paper = (sheet.width, sheet.height);
        let scale = (paper.0 / PAGE_W).min(paper.1 / PAGE_H);
        let scale = if sheet.upside_down { -scale } else { scale };
        sheet_transform = Some(Transform::from_row(scale, 0.0, 0.0, scale,
            (paper.0 - PAGE_W * scale) / 2.0, (paper.1 - PAGE_H * scale) / 2.0));
    } else {
        for node in nodes(&headings, &mut 0, 0) { outline.push_child(node); }
        doc.set_outline(outline);
    }
    let mut review_layout = reviews::ReviewLayout::new(reviews, report);
    for draws in pages {
        job.check()?;
        let mut page = doc.start_page_with(PageSettings::from_wh(paper.0, paper.1).ok_or("PDF 页面尺寸无效")?);
        let mut annotations = Vec::new();
        {
            let mut surface = page.surface();
            if let Some(transform) = &sheet_transform { surface.push_transform(transform); }
            rectangle(&mut surface, 0.0, 0.0, PAGE_W, PAGE_H, rgb_bytes(appearance.theme.document_bg));
            for draw in draws {
                job.check()?;
                review_layout.record(&draw)?;
                match draw {
                    Draw::Rect { x, y, w, h, color } => rectangle(&mut surface, x, y, w, h, color),
                    Draw::Item { item, x, y } => match item.kind {
                        ItemKind::Image(id) => {
                            let image = match images[id].take() {
                                Some(image) => image,
                                None => {
                                    let mut png = Vec::with_capacity(media.png_len(id));
                                    media.copy_png(id, &mut png, job)?;
                                    Image::from_png(png.into(), false).map_err(|e| format!("PDF 图片编码失败：{e}"))?
                                }
                            };
                            // 表头可能被分页器重复绘制，按实际绘制次数释放已编码的句柄。
                            image_uses[id] -= 1;
                            if image_uses[id] > 0 { images[id] = Some(image.clone()); }
                            surface.push_transform(&Transform::from_translate(x, y));
                            surface.draw_image(image, Size::from_wh(item.width, item.height).ok_or("图片尺寸无效")?); surface.pop();
                        },
                        ItemKind::Text { text, glyphs, font, size, style } => {
                            let color = style.foreground_rgb(&appearance.theme).or(style.color).unwrap_or_else(|| if style.link.is_some() { rgb_bytes(appearance.theme.accent) } else { rgb_bytes(appearance.theme.fg) });
                            let baseline = y + item.height * 0.78 - f32::from(style.shift) * size * 0.28;
                            if let Some(background) = style.background_rgb(&appearance.theme) { rectangle(&mut surface, x, y, item.width, item.height, background); }
                            else if style.highlight { rectangle(&mut surface, x, y, item.width, item.height, [255, 232, 122]); }
                            else if style.mono { rectangle(&mut surface, x, y, item.width, item.height, rgb_bytes(appearance.theme.inline_code_bg)); }
                            surface.set_fill(Some(fill(color)));
                            surface.draw_glyphs(Point::from_xy(x, baseline), &glyphs, fonts.faces[font].font.clone(), &text, size, false);
                            if style.underline || style.link.is_some() { rectangle(&mut surface, x, baseline + size * 0.12, item.width, 0.55, color); }
                            if style.strike { rectangle(&mut surface, x, baseline - size * 0.28, item.width, 0.55, color); }
                            if sheet_transform.is_none() && let Some(url) = style.link.as_deref().and_then(|url| media::link(url, path)) {
                                let target = if let Some(id) = url.strip_prefix('#') {
                                    let id = percent_decode(id);
                                    destinations.get(&id).map(|(p, y)| Target::Destination(XyzDestination::new(*p, Point::from_xy(MARGIN, *y)).into()))
                                } else { Some(Target::Action(LinkAction::new(url).into())) };
                                if let (Some(target), Some(rect)) = (target, Rect::from_xywh(x, y, item.width.max(0.1), item.height)) {
                                    annotations.push(Annotation::new_link(LinkAnnotation::new(rect, target), Some(text)));
                                }
                            }
                        },
                    }
                }
            }
            if sheet_transform.is_some() { surface.pop(); }
            surface.finish();
        }
        review_layout.finish_page(&mut annotations)?;
        for annotation in annotations { page.add_annotation(annotation); } page.finish();
    }
    job.check()?;
    drop(media);
    let mut output = doc.finish().map_err(|e| format!("PDF 封装失败：{e:?}"))?;
    review_layout.finish(&mut output, job, report)?;
    job.check()?; Ok(output)
}
pub(super) fn percent_decode(id: &str) -> String {
    // 借助 URL 解析器处理片段中的百分号字节，不将 + 当成空格。
    let mut bytes = Vec::new(); let mut chars = id.as_bytes().iter().copied();
    while let Some(c) = chars.next() {
        if c == b'%' { let a = chars.next(); let b = chars.next();
            if let (Some(a), Some(b)) = (a, b) { if let (Some(a), Some(b)) = ((a as char).to_digit(16), (b as char).to_digit(16)) { bytes.push((a * 16 + b) as u8); continue; } }
            return id.into();
        }
        bytes.push(c);
    }
    String::from_utf8(bytes).unwrap_or_else(|_| id.into())
}
fn fill(c: [u8; 3]) -> Fill { Fill { paint: rgb::Color::new(c[0],c[1],c[2]).into(), opacity: NormalizedF32::ONE, rule: Default::default() } }
fn rectangle(surface: &mut krilla::surface::Surface<'_>, x: f32, y: f32, w: f32, h: f32, color: [u8;3]) {
    if let Some(rect) = Rect::from_xywh(x,y,w,h) { let mut path = PathBuilder::new(); path.push_rect(rect); if let Some(path) = path.finish() { surface.set_fill(Some(fill(color))); surface.draw_path(&path); } }
}
