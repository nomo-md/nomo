//! 只记录实际图片地址中的 Base64 正文。每段两个原文偏移，随统计索引一起淘汰。
use super::{ByteRange, TextDocumentResult, check, source::Source};
use std::{
    fs::File,
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::AtomicBool,
};

/// 调用处已经确认是 Markdown 图片、引用定义或 img 的 src。这里只读短头，
/// 跳过尖括号与标题，并验证编码段边界，不保存或解码图片。
pub(super) fn body(src: &mut Source, from: u64, to: u64) -> TextDocumentResult<Option<ByteRange>> {
    let (mut start, end) = src.trim(from, to)?;
    let angle = start < end && src.byte(start)? == b'<';
    if angle {
        start += 1;
    }
    if start >= end || !matches!(src.byte(start)?, b'd' | b'D') {
        return Ok(None);
    }
    let Some(comma) = src.find(start, end.min(start + 64), b",")? else {
        return Ok(None);
    };
    let from = comma + 1;
    if crate::embedded_images::parts(&src.small(start, from)?).is_none() {
        return Ok(None);
    }
    let mut to = from;
    while to < end {
        let b = src.byte(to)?;
        if !b.is_ascii_alphanumeric() && !matches!(b, b'+' | b'/' | b'=') {
            break;
        }
        to += 1;
    }
    let closed = if angle {
        to < end && src.byte(to)? == b'>'
    } else {
        to == end || src.byte(to)?.is_ascii_whitespace()
    };
    Ok((from < to && closed).then_some(ByteRange { from, to }))
}

#[derive(Default)]
pub(super) struct Images {
    output: Option<BufWriter<File>>,
    pub bytes: u64,
}
impl Images {
    pub fn add(&mut self, root: &Path, range: ByteRange) -> TextDocumentResult<()> {
        if self.output.is_none() {
            self.output = Some(BufWriter::new(File::create(root.join("images"))?));
        }
        let out = self.output.as_mut().unwrap();
        out.write_all(&range.from.to_le_bytes())?;
        out.write_all(&range.to.to_le_bytes())?;
        self.bytes += range.to - range.from;
        Ok(())
    }

    pub fn flush(&mut self) -> TextDocumentResult<()> {
        if let Some(out) = &mut self.output {
            out.flush()?;
        }
        Ok(())
    }
}

pub(super) struct Ranges {
    file: File,
    count: u64,
}
impl Ranges {
    pub fn open(root: &Path) -> TextDocumentResult<Self> {
        let file = File::open(root.join("images"))?;
        let count = file.metadata()?.len() / 16;
        Ok(Self { file, count })
    }

    fn read(&mut self) -> TextDocumentResult<ByteRange> {
        let mut bytes = [0; 16];
        self.file.read_exact(&mut bytes)?;
        Ok(ByteRange {
            from: u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            to: u64::from_le_bytes(bytes[8..].try_into().unwrap()),
        })
    }

    // 二分找到首个相交区间，选区端点可以落在编码内部。
    pub fn visit(
        &mut self,
        range: ByteRange,
        cancel: &AtomicBool,
        mut visit: impl FnMut(ByteRange) -> TextDocumentResult<()>,
    ) -> TextDocumentResult<()> {
        let (mut lo, mut hi) = (0, self.count);
        while lo < hi {
            let mid = (lo + hi) / 2;
            self.file.seek(SeekFrom::Start(mid * 16))?;
            if self.read()?.to <= range.from {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        self.file.seek(SeekFrom::Start(lo * 16))?;
        for _ in lo..self.count {
            check(cancel)?;
            let image = self.read()?;
            if image.from >= range.to {
                break;
            }
            visit(ByteRange { from: image.from.max(range.from), to: image.to.min(range.to) })?;
        }
        Ok(())
    }
}

/// 编码是单行 ASCII。选区只读取相邻的源码，不必遍历大图的每个字节。
pub(super) fn selected_counts(
    src: &mut Source,
    root: &Path,
    range: ByteRange,
    image_bytes: u64,
) -> TextDocumentResult<(u64, u64)> {
    if image_bytes == 0 {
        return src.raw_counts(range.from, range.to);
    }
    let (mut chars, mut lines, mut at) = (0, 0, range.from);
    Ranges::open(root)?.visit(range, &src.cancel.clone(), |image| {
        let (c, l) = src.raw_counts(at, image.from)?;
        chars += c;
        lines += l;
        at = image.to;
        Ok(())
    })?;
    let (c, l) = src.raw_counts(at, range.to)?;
    Ok((chars + c, lines + l))
}
