//! 坐标转换只针对宿主给出的局部原文。严格拒绝越界和字符中间的写入。
use super::protocol::ControlError;
use std::ops::Range;

pub use crate::text_boundary::{utf16_to_utf8, utf8_to_utf16};

pub fn local_range(
    text: &str,
    from_byte: u64,
    global: Range<u64>,
) -> Result<Range<usize>, ControlError> {
    if global.start > global.end
        || global.start < from_byte
        || global.end > from_byte.saturating_add(text.len() as u64)
    {
        return Err(ControlError::InvalidRange);
    }
    let range = (global.start - from_byte) as usize..(global.end - from_byte) as usize;
    if !text.is_char_boundary(range.start) || !text.is_char_boundary(range.end) {
        return Err(ControlError::InvalidUtf8Boundary);
    }
    if !edit_boundary(text, range.start) || !edit_boundary(text, range.end) {
        return Err(ControlError::InvalidRange);
    }
    Ok(range)
}

/// 与文档会话一致：UTF-8 字符及 CRLF 都不能被事务端点切开。
pub(super) fn edit_boundary(text: &str, at: usize) -> bool {
    text.is_char_boundary(at)
        && !(at > 0 && text.as_bytes().get(at - 1) == Some(&b'\r')
            && text.as_bytes().get(at) == Some(&b'\n'))
}

/// 一个可见片段对应的真实源码区间。实体、转义、原子对象不是线性字节映射。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceSegment {
    pub display: Range<usize>,
    pub source: Range<usize>,
    pub exact: bool,
}
impl SourceSegment {
    pub fn to_source(&self, offset: usize, trailing: bool) -> usize {
        if self.exact {
            self.source.start + offset.clamp(self.display.start, self.display.end)
                - self.display.start
        } else if trailing || offset >= self.display.end {
            self.source.end
        } else {
            self.source.start
        }
    }
    pub fn to_display(&self, offset: usize, trailing: bool) -> usize {
        if self.exact {
            self.display.start + offset.clamp(self.source.start, self.source.end)
                - self.source.start
        } else if trailing || offset >= self.source.end {
            self.display.end
        } else {
            self.display.start
        }
    }
}

/// GFM 表格在行内代码中也把 \| 解码成 |。只让这两个字节共用一个显示字符，
/// 前后文字保留逐字映射。raw 不含反引号，解析结果必须与原文逐段吻合。
pub(crate) fn table_code_segments(display: &str, raw: &str, start: usize) -> Option<Vec<SourceSegment>> {
    if raw.len() <= display.len() || !raw.contains(r"\|") { return None; }
    // 含管道的代码不是全空格，CommonMark 会剥去两端各一个配对的填充空格。
    let pad = usize::from(raw.starts_with(' ') && raw.ends_with(' '));
    let raw = &raw[pad..raw.len() - pad];
    let start = start + pad;
    let mut segments = Vec::new();
    let mut from = 0;
    let mut shown = 0;
    for (at, _) in raw.match_indices(r"\|") {
        let next = shown + (at - from);
        if display.get(shown..next)? != &raw[from..at] || display.as_bytes().get(next) != Some(&b'|') {
            return None;
        }
        if from < at {
            segments.push(SourceSegment { display: shown..next, source: start + from..start + at, exact: true });
        }
        segments.push(SourceSegment { display: next..next + 1, source: start + at..start + at + 2, exact: false });
        from = at + 2;
        shown = next + 1;
    }
    if display.get(shown..)? != &raw[from..] { return None; }
    if from < raw.len() {
        segments.push(SourceSegment { display: shown..display.len(), source: start + from..start + raw.len(), exact: true });
    }
    Some(segments)
}

/// 解析器规范化 CRLF 和表格内转义管道时逐段保留原始位置；其他转换保留完整 token 范围。
/// 不通过累加规范化后的长度推算源码（那会把第二行之后的光标移到 CR 中）。
pub fn text_segments(display: &str, raw: &str, source_start: usize) -> Vec<SourceSegment> {
    if display == raw {
        return vec![SourceSegment {
            display: 0..display.len(),
            source: source_start..source_start + raw.len(),
            exact: true,
        }];
    }
    if let Some(segments) = table_code_segments(display, raw, source_start) { return segments; }
    if raw.contains("\r\n") && raw.replace("\r\n", "\n") == display {
        let mut result = Vec::new();
        let mut from = 0;
        let mut shown = 0;
        for part in raw.split_inclusive("\r\n") {
            let text = part.strip_suffix("\r\n").unwrap_or(part);
            if !text.is_empty() {
                result.push(SourceSegment {
                    display: shown..shown + text.len(),
                    source: source_start + from..source_start + from + text.len(),
                    exact: true,
                });
            }
            shown += text.len();
            from += text.len();
            if part.ends_with("\r\n") {
                result.push(SourceSegment {
                    display: shown..shown + 1,
                    source: source_start + from..source_start + from + 2,
                    exact: false,
                });
                shown += 1;
                from += 2;
            }
        }
        return result;
    }
    vec![SourceSegment {
        display: 0..display.len(),
        source: source_start..source_start + raw.len(),
        exact: false,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_and_window_origins_are_not_interchangeable() {
        let text = "中😀e\u{301}\r\n";
        assert_eq!(utf16_to_utf8(text, 2), 3);
        assert_eq!(utf16_to_utf8(text, 3), 7);
        assert_eq!(utf8_to_utf16(text, 7), 3);
        assert_eq!(local_range(text, 100, 103..107).unwrap(), 3..7);
        assert_eq!(
            local_range(text, 100, 104..107),
            Err(ControlError::InvalidUtf8Boundary)
        );
        assert_eq!(
            local_range(text, 100, 0..3),
            Err(ControlError::InvalidRange)
        );
    }
    #[test]
    fn transformed_text_maps_to_whole_source_token() {
        let entity = SourceSegment {
            display: 0..1,
            source: 10..15,
            exact: false,
        };
        assert_eq!(entity.to_source(0, false), 10);
        assert_eq!(entity.to_source(1, false), 15);
        assert_eq!(entity.to_display(12, true), 1);
    }
    #[test]
    fn code_normalization_keeps_unicode_and_mixed_line_positions() {
        let raw = "中😀\r\nx\ny\r\n";
        let display = raw.replace("\r\n", "\n");
        for segment in text_segments(&display, raw, 100) {
            assert!(raw.is_char_boundary(segment.source.start - 100));
            assert!(raw.is_char_boundary(segment.source.end - 100));
            if segment.exact {
                assert_eq!(
                    &display[segment.display.clone()],
                    &raw[segment.source.start - 100..segment.source.end - 100]
                );
            }
        }
        let at = display.find('y').unwrap();
        let segment = text_segments(&display, raw, 100)
            .into_iter()
            .find(|segment| segment.display.contains(&at))
            .unwrap();
        assert_eq!(segment.to_source(at, false), 100 + raw.find('y').unwrap());
    }
}
