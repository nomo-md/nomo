//! 首次选择与通用设置共用的静态示意图。按 248 × 144 的设计坐标缩放，不创建主页或编辑器。
use super::{components::IconName, motion::color};
use crate::theme::Theme;
use gpui::{Bounds, Corners, Div, Hsla, canvas, div, fill, point, prelude::*, px, relative, size};

pub(super) fn illustration(compact: bool, theme: &Theme) -> Div {
    use IconName::*;
    let (paper, ink, muted, dark) = (theme.surface, theme.fg, theme.muted, theme.dark);
    let rail = color(paper, muted, 0.08);
    let line = color(paper, muted, 0.29);
    let blue: Hsla = gpui::rgb(if dark { 0x80a9ff } else { 0x4d86fd }).into();
    let drawing = canvas(|_, _, _| (), move |bounds, _, window, cx| {
        if !bounds.intersects(&window.content_mask().bounds) { return; }
        let sx = f32::from(bounds.size.width) / 248.0;
        let sy = f32::from(bounds.size.height) / 144.0;
        let rect = |x: f32, y: f32, w: f32, h: f32| {
            Bounds::new(bounds.origin + point(px(x * sx), px(y * sy)), size(px(w * sx), px(h * sy)))
        };
        let bar = |x, y, w, h: f32, tint: Hsla| {
            fill(rect(x, y - h / 2.0, w, h), tint).corner_radii(px(h * sy / 2.0))
        };
        let side = if compact { 0.0 } else { 70.0 };
        window.paint_quad(fill(bounds, rail).corner_radii(px(9.0)));
        window.paint_quad(fill(rect(side, 22.0, 248.0 - side, 122.0), paper).corner_radii(Corners {
            bottom_left: px(if compact { 9.0 } else { 0.0 }), bottom_right: px(9.0), ..Default::default()
        }));
        let icons: &[(IconName, f32, f32, f32)] = if compact {
            let radius = px(6.0 * sx.min(sy));
            window.paint_quad(fill(rect(63.0, 4.0, 62.0, 18.0), paper).corner_radii(Corners {
                top_left: radius, top_right: radius, ..Default::default()
            }));
            window.paint_quad(bar(72.0, 13.0, 27.0, 3.5, muted.opacity(0.62)));
            window.paint_quad(bar(44.5, 48.0, 61.0, 7.0, ink));
            for (y, width) in [(66.0, 158.0), (77.0, 142.0), (88.0, 98.0), (107.0, 152.0), (118.0, 65.0)] {
                window.paint_quad(bar(45.0, y, width, 4.0, line));
            }
            window.paint_quad(fill(rect(114.0, 112.0, 2.0, 12.0), blue).corner_radii(px(sx)));
            &[(PanelLeft, 8.0, 5.0, 12.0), (Grid, 26.0, 5.0, 12.0), (Menu, 44.0, 5.0, 12.0),
              (Close, 110.0, 8.0, 10.0), (Plus, 131.0, 6.0, 12.0), (Focus, 160.0, 5.0, 12.0),
              (PictureInPicture2, 178.0, 5.0, 12.0)]
        } else {
            for x in [29.0, 54.0, 79.0, 104.0] {
                window.paint_quad(bar(x, 11.0, 18.0, 3.5, muted.opacity(0.45)));
            }
            window.paint_quad(fill(rect(6.0, 29.0, 58.0, 19.0), blue.opacity(0.15)).corner_radii(px(5.0 * sy)));
            window.paint_quad(bar(29.0, 38.5, 22.0, 3.5, blue));
            for (y, width) in [(61.0, 26.0), (83.0, 28.0), (105.0, 20.0)] {
                window.paint_quad(bar(29.0, y, width, 3.5, muted.opacity(0.45)));
            }
            window.paint_quad(bar(86.0, 38.5, 32.0, 6.0, ink));
            // 两个档案套只用色块画出封底、纸页和前袋。
            for x in [85.0, 138.0] {
                let radius = px(3.0 * sy);
                window.paint_quad(fill(rect(x, 55.0, 17.0, 10.0), blue).corner_radii(radius));
                window.paint_quad(fill(rect(x, 59.0, 40.0, 17.0), blue).corner_radii(radius));
                window.paint_quad(fill(rect(x + 5.0, 57.0, 28.0, 13.0), gpui::white()).corner_radii(px(sy)));
                window.paint_quad(bar(x + 8.0, 60.0, 16.0, 1.0, line));
                let shade = |amount, offset| gpui::linear_color_stop(color(blue, paper, amount), offset);
                window.paint_quad(fill(rect(x, 63.0, 40.0, 18.0), gpui::linear_gradient(180.0,
                    shade(if dark { 0.1 } else { 0.62 }, 0.0), shade(if dark { 0.4 } else { 0.33 }, 1.0)
                )).corner_radii(radius));
            }
            window.paint_quad(fill(rect(85.0, 91.5, 147.0, 1.0), line.opacity(0.5)));
            for (y, width) in [(106.0, 62.0), (124.0, 83.0)] {
                window.paint_quad(bar(104.0, y, width, 4.0, line));
                window.paint_quad(bar(212.0, y, 20.0, 4.0, line));
            }
            &[(Home, 12.0, 32.5, 12.0), (Folder, 12.0, 55.0, 12.0), (Archive, 12.0, 77.0, 12.0),
              (Star, 12.0, 99.0, 12.0), (Search, 203.0, 33.0, 11.0), (Plus, 222.0, 32.0, 13.0),
              (FileText, 85.0, 100.0, 12.0), (FileText, 85.0, 118.0, 12.0)]
        };
        window.paint_quad(fill(rect(215.0, 8.3, 5.5, 5.5), rail).border_color(muted).border_widths(px(sx)));
        for &(name, x, y, edge) in icons.iter().chain(&[(Minus, 195.0, 5.5, 11.0), (Close, 230.0, 5.5, 11.0)]) {
            let tint = if name == Home { blue } else { muted };
            let _ = window.paint_svg(rect(x, y, edge, edge), name.path().into(), None, Default::default(), tint, cx);
        }
    }).size_full();
    div().relative().size_full().child(drawing).when(!compact, |el| {
        el.child(gpui::img("app/128x128.png").absolute().left(relative(8.0 / 248.0)).top(relative(4.0 / 144.0))
            .w(relative(14.0 / 248.0)).h(relative(14.0 / 144.0)))
    })
}
