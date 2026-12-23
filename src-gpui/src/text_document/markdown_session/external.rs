//! 轮询文件身份；弱身份卷在观察到变更时记录摘要，覆盖前重新校验。
use super::*;
use std::path::Path;

/// 首次读取遇到同步或替换时，重新按路径打开并截断私有副本，绝不拼接两版正文。
pub(super) fn read_stable_source(path: &Path, raw_path: &Path) -> TextDocumentResult<BaselineIdentity> {
    for _ in 0..2 {
        let mut source = (if crate::webdav::is_remote(path) {
            let mirror = crate::webdav::offline::Offline::for_path(path)?;
            let _location = crate::webdav::offline::LOCATION.read().unwrap();
            mirror.read_file(path)
        } else { File::open(path) })
            .map_err(|cause| error("open-source", format!("打开源文件失败：{cause}")))?;
        let before = BaselineIdentity::read_file(path, &source)
            .map_err(|cause| error("file-identity-failed", format!("读取源文件状态失败：{cause}")))?;
        let mut output = File::create(raw_path)?;
        let length = std::io::copy(&mut source, &mut output)
            .map_err(|cause| error("open-source", format!("读取正文到会话副本失败：{cause}")))?;
        output.sync_all()?;
        if length == before.physical_len && before == BaselineIdentity::read_file(path, &source)?
            && before == BaselineIdentity::read(path)?
            && (!before.needs_content_check() || digest_file(raw_path)? == digest_file(path)?)
        {
            return Ok(before);
        }
    }
    Err(error("source-changed", "文件在读取期间发生变化，请重新打开"))
}

// 首次保存前使用未经转码或批注拆分的原件。恢复过的保存点按原编码和批注还原。
// 只在取快照时锁住会话，磁盘复核期间允许继续输入。
fn saved_digest(handle: &Mutex<Session>) -> TextDocumentResult<[u8; 32]> {
    let saved = {
        let session = lock(handle)?;
        if let Some(digest) = session.saved_digest { return Ok(digest); }
        if session.manifest.saved_tree.is_none() {
            let raw = session.root.join("raw");
            drop(session);
            return digest_file(&raw);
        }
        CapturedSnapshot {
            reviews: session.saved_reviews.clone(),
            review_refs: session.manifest.review_index.saved,
            document_id: session.manifest.document_id.clone(),
            content: session.saved.clone(),
            root: session.root.clone(),
            source_map: session.manifest.source_map.clone(),
        }
    };
    let mut hash = DigestWriter(Sha256::new(), std::io::sink());
    write_snapshot(&saved, &mut hash)?;
    Ok(hash.0.finalize().into())
}

fn matches_saved(handle: &Mutex<Session>, path: &Path, current: &BaselineIdentity) -> TextDocumentResult<bool> {
    let expected = saved_digest(handle)?;
    let disk = if crate::webdav::is_remote(path) { crate::webdav::offline::local_path(path)? } else { path.to_owned() };
    let mut source = File::open(disk)?;
    if BaselineIdentity::read_file(path, &source)? != *current { return Ok(false); }
    let mut hash = DigestWriter(Sha256::new(), std::io::sink());
    let length = std::io::copy(&mut source, &mut hash)?;
    Ok(length == current.physical_len
        && <[u8; 32]>::from(hash.0.finalize()) == expected
        && BaselineIdentity::read_file(path, &source)? == *current
        && identity(path)?.as_ref() == Some(current))
}

fn can_recheck(manager: &MarkdownDocumentSessionManager, path: &Path, expected: &BaselineIdentity, current: &BaselineIdentity) -> TextDocumentResult<bool> {
    // WebDAV 离线镜像的身份本身已包含内容摘要。不得跟随外部新增的符号链接更换保存目标。
    Ok(expected.physical_len == current.physical_len && !crate::webdav::is_remote(path)
        && manager.resolve_document_path(path)? == path)
}

pub(super) fn verify_save(
    manager: &MarkdownDocumentSessionManager, handle: &Mutex<Session>, path: &Path, expected: &mut BaselineIdentity, before_replace: bool,
) -> TextDocumentResult<()> {
    let conflict = || error("external-change", "文件已被外部修改，当前编辑仍然保留");
    let current = identity(path)?.ok_or_else(conflict)?;
    if current != *expected {
        let same_target = lock(handle)?.manifest.path.as_deref() == Some(path);
        if !same_target || !can_recheck(manager, path, expected, &current)?
            || !matches_saved(handle, path, &current)?
        {
            return Err(conflict());
        }
        // 只更新这次保存的基准。替换前若又变化，必须重新验证磁盘正文。
        *expected = current;
    } else if before_replace && expected.needs_content_check() && !matches_saved(handle, path, &current)? {
        return Err(conflict());
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct ExternalChange {
    pub path: PathBuf,
    pub revision: u64,
    pub deleted: bool,
    pub token: String,
    content_digest: Option<[u8; 32]>,
}
pub(super) fn identity(path: &std::path::Path) -> TextDocumentResult<Option<BaselineIdentity>> {
    let disk = if crate::webdav::is_remote(path) { crate::webdav::offline::local_path(path)? } else { path.to_owned() };
    match File::open(disk) {
        Ok(file) => BaselineIdentity::read_file(path, &file).map(Some),
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(cause) => Err(cause.into()),
    }
}
fn token(value: &Option<BaselineIdentity>) -> String { format!("{:x}", Sha256::digest(serde_json::to_vec(value).expect("file identity"))) }
impl ExternalChange {
    pub(super) fn capture(path: &std::path::Path, revision: u64, current: &Option<BaselineIdentity>) -> TextDocumentResult<Self> {
        let content_digest = current.as_ref().is_some_and(BaselineIdentity::needs_content_check)
            .then(|| digest_file(path)).transpose()?;
        Ok(Self { path: path.into(), revision, deleted: current.is_none(), token: token(current), content_digest })
    }

    pub(super) fn verify(&self, path: &std::path::Path) -> TextDocumentResult<()> {
        if path != self.path || token(&identity(path)?) != self.token
            || matches!(self.content_digest, Some(expected) if digest_file(path)? != expected) {
            return Err(error("external-change", "文件再次发生变化，请重新选择处理方式；当前编辑仍然保留"));
        }
        Ok(())
    }
}
impl MarkdownDocumentSessionManager {
    pub(crate) fn external_change(
        &self, owner: &str, document_id: &str, previous: Option<ExternalChange>, save_conflict: bool,
    ) -> TextDocumentResult<Option<ExternalChange>> {
        let session = self.session(document_id)?;
        let (path, expected, revision, legacy, saved_tree) = {
            let session = lock(&session)?;
            session.owner(owner)?;
            let manifest = &session.manifest;
            (manifest.path.clone(), manifest.identity.clone(), manifest.revision, manifest.legacy_unconfirmed, manifest.saved_tree.clone())
        };
        let Some(path) = path else { return Ok(None); };

        let current = identity(&path)?;
        // 弱身份卷可能在时间和大小不变时被改写。仅保存已发现冲突时打破轮询的快速路径。
        let check_weak = save_conflict && current.as_ref().is_some_and(BaselineIdentity::needs_content_check);
        if current == expected && !legacy && !check_weak { return Ok(None); }
        // 已提示的同一磁盘状态继续使用当时的摘要；实际覆盖前才再次读取。
        if let Some(mut previous) = previous.filter(|old| old.path == path && old.token == token(&current)) {
            previous.revision = revision;
            return Ok(Some(previous));
        }
        if !legacy && let (Some(old), Some(now)) = (&expected, &current)
            && (old == now || can_recheck(self, &path, old, now)?) && matches_saved(&session, &path, now)?
        {
            let mut session = lock(&session)?;
            session.owner(owner)?;
            // 复核期间输入可以变化，但不得回写到已保存或已改名的另一份基准上。
            if session.manifest.path.as_ref() == Some(&path) && session.manifest.identity == expected
                && session.manifest.saved_tree == saved_tree
            {
                session.manifest.identity = current;
            }
            return Ok(None);
        }
        ExternalChange::capture(&path, revision, &current).map(Some)
    }
    pub(crate) fn save_after_external(&self, owner: &str, snapshot_id: &str, change: &ExternalChange, snapshot_before_save: bool) -> TextDocumentResult<MarkdownStatus> {
        self.save_impl(owner, snapshot_id, Some(change.path.clone()), true, snapshot_before_save, Some(change))
    }
}
