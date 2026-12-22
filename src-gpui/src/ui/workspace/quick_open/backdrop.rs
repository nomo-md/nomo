//! 仅对本窗口的工作区场景做一次离屏渲染。不会访问桌面、其他窗口或落盘。
use super::*;
use gpui::{RenderImage, StyledImage};

#[cfg(any(windows, target_os = "macos"))]
#[derive(Default, PartialEq)]
enum Capture {
    #[default]
    Initial,
    Pending,
    Complete,
}

#[derive(Default)]
pub(super) struct Backdrop {
    image: Option<Arc<RenderImage>>,
    #[cfg(any(windows, target_os = "macos"))]
    capture: Capture,
    #[cfg(any(windows, target_os = "macos"))]
    task: Option<Task<()>>,
}

impl Backdrop {
    pub(super) fn release(&mut self, cx: &mut App) {
        if let Some(image) = self.image.take() {
            cx.defer(move |cx| cx.drop_image(image, None));
        }
    }

    pub(super) fn layer(&self, theme: &Theme) -> impl IntoElement {
        let opacity = if theme.dark { 0.32 } else { 0.17 };
        div().absolute().inset_0()
            .children(self.image.as_ref().map(|image| gpui::img(image.clone()).absolute()
                .inset_0().size_full().object_fit(gpui::ObjectFit::Cover)))
            .child(div().absolute().inset_0().bg(gpui::Hsla::from(gpui::rgb(0x141921)).opacity(opacity)))
    }
}

impl Picker {
    // 首帧先画已收起菜单的工作区，避免捕获上一个弹层或启动时尚未绘制的窗口。
    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn prepare_backdrop(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // 取景回调之前，焦点或鼠标事件可能触发多次重绘。期间都不能画面板本身。
        match self.backdrop.capture {
            Capture::Complete => return true,
            Capture::Pending => return false,
            Capture::Initial => self.backdrop.capture = Capture::Pending,
        }
        let weak = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = weak.update(cx, |picker, cx| {
                let viewport = window.viewport_size();
                let scale = window.scale_factor();
                let pixels = f32::from(viewport.width) * f32::from(viewport.height) * scale * scale;
                picker.backdrop.capture = Capture::Complete;
                // 原始 RGBA 上限 40 MiB。超大窗口及设备重置期间保留遮罩。
                if (1.0..=10_485_760.0).contains(&pixels)
                    && let Ok(frame) = window.render_to_image()
                    && frame.width() > 0 && frame.height() > 0
                {
                    picker.backdrop.task = Some(cx.spawn(async move |this, cx| {
                        let blurred = cx.background_executor().spawn(async move { blur(frame, scale) }).await;
                        let _ = this.update(cx, |picker, cx| {
                            picker.backdrop.image = Some(Arc::new(RenderImage::new(vec![image::Frame::new(blurred)])));
                            cx.notify();
                        });
                    }));
                }
                cx.notify();
            });
        });
        false
    }

    // 当前 Linux 后端仅提供离屏测试窗口的读回，不从桌面采集图像。
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(super) fn prepare_backdrop(&mut self, _: &mut Window, _: &mut Context<Self>) -> bool { true }
}

#[cfg(any(windows, target_os = "macos", test))]
fn blur(frame: image::RgbaImage, scale: f32) -> image::RgbaImage {
    // 将工作区缩到约每两个逻辑像素一个采样点，单张纹理最长边 1536。
    let divisor = (2.0 * scale).max(frame.width().max(frame.height()) as f32 / 1536.).max(1.);
    let width = (frame.width() as f32 / divisor).round().max(1.) as u32;
    let height = (frame.height() as f32 / divisor).round().max(1.) as u32;
    let small = image::imageops::thumbnail(&frame, width, height);
    drop(frame);
    let mut image = image::imageops::fast_blur(&small, (2.6 * scale / divisor).max(0.8));
    // GPUI 离屏输出为 RGBA，RenderImage 的纹理输入为 BGRA。
    for pixel in image.pixels_mut() { pixel.0.swap(0, 2); }
    image
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backdrop_softens_edges_preserves_channels_and_bounds_texture() {
        let source = image::RgbaImage::from_fn(6400, 80, |x, _| {
            image::Rgba([if x < 3200 { 255 } else { 0 }, 64, 5, 255])
        });
        let result = blur(source, 2.);
        assert_eq!(result.width(), 1536);
        assert_eq!(result.get_pixel(0, 0).0, [5, 64, 255, 255]);
        assert!((1..255).contains(&result.get_pixel(768, 8).0[2]));
    }
}
