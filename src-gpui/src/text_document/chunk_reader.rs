use super::{piece_tree::PieceSource, TextDocumentError, TextDocumentResult};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Debug)]
pub(super) struct OriginalFile {
    file: File,
    body_offset: u64,
    physical_len: u64,
    modified: std::time::SystemTime,
}

impl OriginalFile {
    pub(super) fn open(path: &Path, body_offset: u64) -> TextDocumentResult<Self> {
        let file = File::open(path).map_err(|error| {
            TextDocumentError::new("open-failed", format!("打开分段文档失败：{error}"))
        })?;
        Self::from_file(file, body_offset)
    }

    /// 接管已完成身份绑定的句柄，避免 probe 校验后再次按路径打开产生 TOCTOU。
    pub(super) fn from_file(file: File, body_offset: u64) -> TextDocumentResult<Self> {
        let metadata = file.metadata()?;
        let physical_len = metadata.len();
        let modified = metadata.modified()?;
        Ok(Self {
            file,
            body_offset,
            physical_len,
            modified,
        })
    }

    fn read_range(&self, offset: u64, output: &mut [u8]) -> std::io::Result<usize> {
        self.ensure_unchanged()?;
        let read = read_at(&self.file, output, self.body_offset + offset)?;
        self.ensure_unchanged()?;
        Ok(read)
    }

    fn ensure_unchanged(&self) -> std::io::Result<()> {
        let metadata = self.file.metadata()?;
        if metadata.len() != self.physical_len || metadata.modified()? != self.modified {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "original file changed while reading immutable session snapshot",
            ));
        }
        Ok(())
    }
}

#[derive(Debug)]
struct AddedInner {
    file: Option<File>,
    len: u64,
}

#[derive(Debug)]
pub(super) struct AddedStore {
    path: PathBuf,
    inner: Mutex<AddedInner>,
    persistent: bool,
}

impl AddedStore {
    #[cfg(test)]
    pub(super) fn create(path: PathBuf) -> TextDocumentResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)?;
        Ok(Self {
            path,
            persistent: false,
            inner: Mutex::new(AddedInner {
                file: Some(file),
                len: 0,
            }),
        })
    }

    /// Markdown 恢复日志持有 Added 区间；进程退出不能删除已确认输入。
    pub(super) fn open_persistent(path: PathBuf) -> TextDocumentResult<Self> {
        let file = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&path)?;
        let len = file.metadata()?.len();
        Ok(Self { path, persistent: true, inner: Mutex::new(AddedInner { file: Some(file), len }) })
    }

    /// 恢复发现阶段只读校验，不创建或修改追加文件。
    pub(super) fn open_read_only(path: PathBuf) -> TextDocumentResult<Self> {
        let file = File::open(&path)?;
        let len = file.metadata()?.len();
        Ok(Self { path, persistent: true, inner: Mutex::new(AddedInner { file: Some(file), len }) })
    }

    pub(super) fn append(&self, bytes: &[u8]) -> TextDocumentResult<u64> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| TextDocumentError::new("lock-poisoned", "Added 文件锁已损坏"))?;
        let offset = inner.len;
        let file = inner
            .file
            .as_mut()
            .ok_or_else(|| TextDocumentError::new("added-store-closed", "Added 文件已经关闭"))?;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(bytes)?;
        inner.len += bytes.len() as u64;
        Ok(offset)
    }

    pub(super) fn sync(&self) -> TextDocumentResult<()> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| TextDocumentError::new("lock-poisoned", "Added 文件锁已损坏"))?;
        inner
            .file
            .as_ref()
            .ok_or_else(|| TextDocumentError::new("added-store-closed", "Added 文件已经关闭"))?
            .sync_all()?;
        Ok(())
    }

    pub(super) fn remove(&self) -> TextDocumentResult<()> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| TextDocumentError::new("lock-poisoned", "Added 文件锁已损坏"))?;
        inner.file.take();
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => {
                // 删除失败时恢复句柄，让 close 返回错误后会话仍可继续使用或重试。
                inner.file = Some(OpenOptions::new().read(true).write(true).open(&self.path)?);
                Err(error.into())
            }
        }
    }

    fn read_range(&self, offset: u64, output: &mut [u8]) -> TextDocumentResult<usize> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| TextDocumentError::new("lock-poisoned", "Added 文件锁已损坏"))?;
        let file = inner
            .file
            .as_ref()
            .ok_or_else(|| TextDocumentError::new("added-store-closed", "Added 文件已经关闭"))?;
        Ok(read_at(file, output, offset)?)
    }
}

impl Drop for AddedStore {
    fn drop(&mut self) {
        if self.persistent { return; }
        if let Err(error) = self.remove() {
            crate::app_logger::warn(
                "SegmentedDocument",
                &format!("清理 Added 临时文件失败：{error}"),
            );
        }
    }
}

#[derive(Clone)]
pub(super) struct DocumentSnapshot {
    pub(super) revision: u64,
    pub(super) tree: PieceTree,
    pub(super) original: Arc<OriginalFile>,
    pub(super) added: Arc<AddedStore>,
}

impl DocumentSnapshot {
    pub(super) fn len(&self) -> u64 {
        self.tree.len()
    }

    pub(super) fn read_range(&self, start: u64, length: usize) -> TextDocumentResult<Vec<u8>> {
        if start > self.len() {
            return Err(TextDocumentError::new(
                "invalid-read-range",
                format!("读取位置越界：{start} > {}", self.len()),
            ));
        }
        let wanted = std::cmp::min(length as u64, self.len() - start) as usize;
        let mut output = vec![0_u8; wanted];
        let mut output_offset = 0_usize;
        let wanted_end = start + wanted as u64;
        for (piece, piece_relative, segment_len) in self.tree.segments(start, wanted_end)? {
            let count = segment_len as usize;
            let target = &mut output[output_offset..output_offset + count];
            let read = match piece.source {
                PieceSource::Original { offset, .. } => {
                    self.original.read_range(offset + piece_relative, target)?
                }
                PieceSource::Added { offset, .. } => {
                    self.added.read_range(offset + piece_relative, target)?
                }
            };
            if read != count {
                return Err(TextDocumentError::new(
                    "unexpected-eof",
                    "分段正文在 Piece 区间内提前结束",
                ));
            }
            output_offset += count;
        }
        Ok(output)
    }

    pub(super) fn byte_at(&self, offset: u64) -> TextDocumentResult<Option<u8>> {
        if offset >= self.len() {
            return Ok(None);
        }
        Ok(self.read_range(offset, 1)?.first().copied())
    }

    pub(super) fn reader(&self) -> SnapshotReader {
        SnapshotReader {
            snapshot: self.clone(),
            position: 0,
        }
    }
}

pub(super) struct SnapshotReader {
    snapshot: DocumentSnapshot,
    position: u64,
}

impl Read for SnapshotReader {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        let bytes = self
            .snapshot
            .read_range(self.position, output.len())
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        output[..bytes.len()].copy_from_slice(&bytes);
        self.position += bytes.len() as u64;
        Ok(bytes.len())
    }
}

#[cfg(unix)]
fn read_at(file: &File, output: &mut [u8], offset: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, output, offset)
}

#[cfg(windows)]
fn read_at(file: &File, output: &mut [u8], offset: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, output, offset)
}

#[cfg(not(any(unix, windows)))]
fn read_at(file: &File, output: &mut [u8], offset: u64) -> std::io::Result<usize> {
    let mut cloned = file.try_clone()?;
    cloned.seek(SeekFrom::Start(offset))?;
    cloned.read(output)
}

// 避免 piece_tree 的内部类型泄露到父模块接口。
use super::piece_tree::PieceTree;
