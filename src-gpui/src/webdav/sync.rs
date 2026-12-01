//! Three-way reconciliation. A missing file is a deletion only after its first
//! successful transfer. Incomplete listings never authorize removing anything.
mod names;
use super::{Dav, Entry, connection, invalid, offline};
pub(super) use names::folded;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File},
    io::{self, Seek},
    path::{Path, PathBuf},
    sync::{Condvar, LazyLock, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Progress {
    pub busy: bool,
    pub offline: bool,
    pub done: usize,
    pub total: usize,
    pub error: Option<String>,
    pub conflict: Option<String>,
    pub pending: usize,
}
#[derive(Default)]
struct Work {
    running: bool,
    last_inventory: Option<Instant>,
    full: bool,
    verify: bool,
    changed: BTreeSet<String>,
    progress: Progress,
}
static JOBS: LazyLock<(Mutex<HashMap<PathBuf, Work>>, Condvar)> = LazyLock::new(Default::default);
fn report(root: &Path, update: impl FnOnce(&mut Progress)) {
    if let Some(w) = JOBS.0.lock().unwrap().get_mut(root) {
        update(&mut w.progress);
    }
}
pub(super) fn status(path: &Path) -> Option<Progress> {
    let (root, _) = connection(path)?;
    JOBS.0
        .lock()
        .unwrap()
        .get(&root)
        .map(|w| w.progress.clone())
}
/// Reuse the foreground window's existing heartbeat. Multiple windows share one scan.
pub(crate) fn poll(root: &Path) -> Option<Progress> {
    let mut jobs = JOBS.0.lock().unwrap();
    let work = jobs.get_mut(root)?;
    if !work.running
        && work
            .last_inventory
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
    {
        work.full = true;
        start(root, work);
    }
    Some(work.progress.clone())
}
pub(super) fn reviewed(root: &Path, copy: &str) -> io::Result<()> {
    offline::db()?
        .execute(
            "DELETE FROM settings WHERE key=?1 AND value=?2",
            params![format!("conflict:{}", root.display()), copy],
        )
        .map_err(sql)?;
    report(root, |p| {
        if p.conflict.as_deref() == Some(copy) {
            p.conflict = None;
        }
    });
    Ok(())
}
pub(super) fn sync_now(root: &Path) {
    let mut jobs = JOBS.0.lock().unwrap();
    let w = jobs.entry(root.to_owned()).or_default();
    w.full = true;
    w.verify = true;
    start(root, w);
}
pub(super) fn request(root: &Path, rel: Option<String>) {
    let mut jobs = JOBS.0.lock().unwrap();
    let w = jobs.entry(root.to_owned()).or_default();
    if let Some(rel) = rel {
        w.changed.insert(rel);
    } else {
        w.full = true;
    }
    start(root, w);
}
fn start(root: &Path, w: &mut Work) {
    JOBS.1.notify_all();
    if w.running {
        return;
    }
    w.running = true;
    w.progress.busy = true;
    let root = root.to_owned();
    std::thread::spawn(move || worker(&root));
}
// Large inventories are short-lived. At most two workspaces enumerate or transfer in
// bulk at once; an explicitly opened, missing note may still fetch immediately.
static ACTIVE: LazyLock<(Mutex<usize>, Condvar)> = LazyLock::new(Default::default);
struct TransferSlot;
impl TransferSlot {
    fn acquire() -> Self {
        let mut active = ACTIVE
            .1
            .wait_while(ACTIVE.0.lock().unwrap(), |n| *n >= 2)
            .unwrap();
        *active += 1;
        Self
    }
}
impl Drop for TransferSlot {
    fn drop(&mut self) {
        *ACTIVE.0.lock().unwrap() -= 1;
        ACTIVE.1.notify_one();
    }
}

fn worker(root: &Path) {
    let mut delay = 2;
    let mut races = 0;
    loop {
        if connection(root).is_none() {
            JOBS.0.lock().unwrap().remove(root);
            return;
        }
        let (full, verify, changed) = {
            let mut jobs = JOBS.0.lock().unwrap();
            let w = jobs.get_mut(root).unwrap();
            w.progress.busy = true;
            w.progress.offline = false;
            w.progress.error = None;
            w.progress.done = 0;
            w.progress.total = 0;
            (
                std::mem::take(&mut w.full),
                std::mem::take(&mut w.verify),
                std::mem::take(&mut w.changed),
            )
        };
        let result = {
            let _slot = TransferSlot::acquire();
            pass(root, full, verify, changed)
        };
        let pending = offline::db().and_then(|d| {
            d.query_row(
                "SELECT COUNT(*) FROM dirty WHERE root=?1",
                [root.to_string_lossy()],
                |r| r.get::<_, usize>(0),
            )
            .map_err(sql)
        });
        let mut jobs = JOBS.0.lock().unwrap();
        let w = jobs.get_mut(root).unwrap();
        if full {
            w.last_inventory = Some(Instant::now());
        }
        w.progress.busy = false;
        let result = result.and_then(|_| {
            pending
                .as_ref()
                .map(|_| ())
                .map_err(|e| io::Error::other(e.to_string()))
        });
        if let Ok(n) = pending {
            w.progress.pending = n;
        }
        if let Err(e) = result {
            if e.kind() == io::ErrorKind::Interrupted
                || (e.kind() == io::ErrorKind::WouldBlock && races < 3)
            {
                if e.kind() == io::ErrorKind::WouldBlock {
                    races += 1;
                }
                w.full = true;
                drop(jobs);
                std::thread::sleep(Duration::from_millis(150));
                continue;
            }
            w.progress.offline = matches!(
                e.kind(),
                io::ErrorKind::NotConnected
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::ConnectionReset
            );
            w.progress.error = Some(e.to_string());
            if !w.progress.offline
                && e.kind() != io::ErrorKind::ResourceBusy
                && w.changed.is_empty()
                && !w.full
            {
                w.running = false;
                return;
            }
            if !w.full && w.changed.is_empty() {
                let (next, _) = JOBS
                    .1
                    .wait_timeout_while(jobs, Duration::from_secs(delay), |jobs| {
                        jobs.get(root)
                            .is_some_and(|w| !w.full && w.changed.is_empty())
                    })
                    .unwrap();
                jobs = next;
                delay = (delay * 2).min(60);
            }
            jobs.get_mut(root).unwrap().full = true;
        } else if !w.full && w.changed.is_empty() {
            w.running = false;
            return;
        } else {
            delay = 2;
            races = 0;
        }
    }
}
fn sql(e: rusqlite::Error) -> io::Error {
    io::Error::other(e)
}
pub(super) fn scanned(root: &Path) -> io::Result<bool> {
    offline::db()?
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1)",
            [format!("scan:{}", root.display())],
            |r| r.get(0),
        )
        .map_err(sql)
}
pub(super) fn hash(p: &Path) -> io::Result<String> {
    let mut f = File::open(p)?;
    hash_file(&mut f)
}
fn hash_file(f: &mut File) -> io::Result<String> {
    let mut h = Sha256::new();
    io::copy(f, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}
fn stamp(p: &Path) -> io::Result<String> {
    crate::text_document::local_file_stamp(p)
}
struct Base {
    digest: String,
    etag: Option<String>,
    stamp: String,
    checked: Option<i64>,
    modified: Option<String>,
    length: Option<u64>,
}
const CONTENT_RECHECK: i64 = 15 * 60;
fn unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
struct Session<'a> {
    root: &'a Path,
    key: String,
    db: Connection,
    dav: Dav,
    verify: bool,
}
impl<'a> Session<'a> {
    fn new(root: &'a Path) -> io::Result<Self> {
        Ok(Self {
            root,
            key: root.to_string_lossy().into_owned(),
            db: offline::db()?,
            dav: Dav::for_path(root)?,
            verify: false,
        })
    }
    fn pin(&self) -> io::Result<()> {
        if offline::migrating() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "迁移离线文件夹"));
        }
        if connection(self.root).is_none() {
            return Err(invalid("工作区连接已移除"));
        }
        offline::physical(self.root, self.root)?;
        Ok(())
    }
    fn base(&self, rel: &str) -> io::Result<Option<Base>> {
        self.db
            .query_row(
                "SELECT digest,etag,stamp,checked,modified,length FROM baseline
                 LEFT JOIN remote_checks USING(root,rel) WHERE root=?1 AND rel=?2",
                params![self.key, rel],
                |r| {
                    Ok(Base {
                        digest: r.get(0)?,
                        etag: r.get(1)?,
                        stamp: r.get(2)?,
                        checked: r.get(3)?,
                        modified: r.get(4)?,
                        length: r.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(sql)
    }
    fn record(
        &self,
        rel: &str,
        digest: &str,
        remote: Option<&Entry>,
        stamp: &str,
    ) -> io::Result<()> {
        let tx = self.db.unchecked_transaction().map_err(sql)?;
        let etag = remote.and_then(|e| e.etag.as_deref());
        tx.execute(
            "INSERT OR REPLACE INTO baseline VALUES(?1,?2,?3,?4,?5)",
            params![self.key, rel, digest, etag, stamp],
        )
        .map_err(sql)?;
        tx.execute(
            "DELETE FROM conflicts WHERE root=?1 AND rel=?2",
            params![self.key, rel],
        )
        .map_err(sql)?;
        if let Some(entry) = remote.filter(|e| e.etag.is_none()) {
            tx.execute(
                "INSERT OR REPLACE INTO remote_checks VALUES(?1,?2,?3,?4,?5)",
                params![self.key, rel, entry.modified, entry.length, unix_seconds()],
            )
            .map_err(sql)?;
        } else {
            tx.execute(
                "DELETE FROM remote_checks WHERE root=?1 AND rel=?2",
                params![self.key, rel],
            )
            .map_err(sql)?;
        }
        tx.commit().map_err(sql)
    }
    fn forget(&self, rel: &str) -> io::Result<()> {
        self.db
            .execute(
                "DELETE FROM remote_checks WHERE root=?1 AND rel=?2",
                params![self.key, rel],
            )
            .map_err(sql)?;
        self.db
            .execute(
                "DELETE FROM listing WHERE root=?1 AND rel=?2",
                params![self.key, rel],
            )
            .map_err(sql)?;
        self.db
            .execute(
                "DELETE FROM baseline WHERE root=?1 AND rel=?2",
                params![self.key, rel],
            )
            .map_err(sql)?;
        self.db
            .execute(
                "DELETE FROM conflicts WHERE root=?1 AND rel=?2",
                params![self.key, rel],
            )
            .map_err(sql)?;
        Ok(())
    }
    fn scan(&mut self) -> io::Result<BTreeMap<String, Entry>> {
        let mut entries = BTreeMap::new();
        let mut dirs = vec![String::new()];
        while let Some(parent) = dirs.pop() {
            self.pin()?;
            let children = self.dav.list(&self.root.join(&parent), true)?;
            let mut spellings = HashMap::new();
            for entry in &children {
                *spellings
                    .entry(names::folded(&entry.name))
                    .or_insert(0usize) += 1;
            }
            let tx = self.db.transaction().map_err(sql)?;
            tx.execute(
                "DELETE FROM listing WHERE root=?1 AND parent=?2",
                params![self.key, parent],
            )
            .map_err(sql)?;
            for child in children {
                if child.name.starts_with(".nomo-upload-") {
                    continue;
                }
                offline::segment(&child.name)?;
                let rel = if parent.is_empty() {
                    child.name.clone()
                } else {
                    format!("{parent}/{}", child.name)
                };
                tx.execute(
                    "INSERT OR REPLACE INTO listing VALUES(?1,?2,?3,?4,?5)",
                    params![self.key, rel, parent, child.name, child.directory],
                )
                .map_err(sql)?;
                if child.directory && spellings.get(&names::folded(&child.name)) == Some(&1) {
                    dirs.push(rel.clone());
                }
                if entries.insert(rel, child).is_some() {
                    return Err(invalid("WebDAV 目录响应含重复路径"));
                }
            }
            tx.commit().map_err(sql)?;
        }
        self.db.execute(
            "WITH RECURSIVE reachable(rel) AS (SELECT rel FROM listing WHERE root=?1 AND parent='' UNION ALL SELECT l.rel FROM listing l JOIN reachable r ON l.parent=r.rel WHERE l.root=?1) DELETE FROM listing WHERE root=?1 AND rel NOT IN (SELECT rel FROM reachable)",
            [&self.key],
        ).map_err(sql)?;
        Ok(entries)
    }
    fn ensure_remote_parent(&self, path: &Path) -> io::Result<()> {
        let Some(parent) = path.parent().filter(|p| *p != self.root) else {
            return Ok(());
        };
        match self.dav.directory_entry(parent) {
            Ok(e) if e.directory => Ok(()),
            Ok(_) => Err(invalid("云端父路径已经是文件")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.ensure_remote_parent(parent)?;
                self.dav.mkdir(parent)
            }
            Err(e) => Err(e),
        }
    }
    fn acknowledge(&self, id: i64, rel: &str) -> io::Result<()> {
        self.db
            .execute(
                "DELETE FROM dirty WHERE root=?1 AND rel=?2 AND rowid=?3",
                params![self.key, rel, id],
            )
            .map_err(sql)?;
        Ok(())
    }
    fn remote_entry(&self, rel: &str) -> io::Result<Option<Entry>> {
        match self.dav.directory_entry(&self.root.join(rel)) {
            Ok(e) => Ok(Some(e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn keep_conflict(
        &self,
        path: &Path,
        rel: &str,
        local: &Path,
        source: &mut File,
        digest: &str,
    ) -> io::Result<()> {
        let previous = self
            .db
            .query_row(
                "SELECT copy FROM conflicts WHERE root=?1 AND rel=?2 AND digest=?3",
                params![self.key, rel, digest],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(sql)?;
        if let Some(copy) = previous
            && let Ok(copy) = offline::physical(self.root, &self.root.join(copy))
            && hash(&copy).is_ok_and(|existing| existing == digest)
        {
            return Ok(());
        }
        let saved = conflict_copy(local, source)?;
        let copy = path.with_file_name(saved.file_name().unwrap());
        let name = offline::relative(self.root, &copy)?;
        self.db
            .execute(
                "INSERT OR REPLACE INTO conflicts VALUES(?1,?2,?3,?4)",
                params![self.key, rel, digest, name],
            )
            .map_err(sql)?;
        self.db
            .execute(
                "INSERT OR REPLACE INTO settings VALUES(?1,?2)",
                params![format!("conflict:{}", self.key), name],
            )
            .map_err(sql)?;
        offline::mark(self.root, &copy)?;
        report(self.root, |p| p.conflict = Some(name));
        Ok(())
    }

    fn file(&mut self, rel: &str, remote: Option<&Entry>) -> io::Result<()> {
        self.pin()?;
        let path = self.root.join(rel);
        let local = offline::physical(self.root, &path)?;
        let base = self.base(rel)?;
        let has_local = offline::plain(&local)?.is_some();
        let local_stamp = if has_local {
            stamp(&local)?
        } else {
            String::new()
        };
        if let (Some(b), Some(r)) = (&base, remote)
            && has_local
            && b.stamp == local_stamp
            && b.etag == r.etag
        {
            // Only a clean local file can defer a GET. Every mutation still
            // verifies the remote content, even within the interval.
            let recently_verified = b.checked.is_some_and(|t| {
                (0..CONTENT_RECHECK).contains(&(unix_seconds().saturating_sub(t)))
            });
            if r.etag.is_some()
                || (!self.verify
                    && recently_verified
                    && b.modified == r.modified
                    && b.length == r.length)
            {
                return Ok(());
            }
        }
        let local_digest = if !has_local {
            None
        } else if let Some(b) = &base
            && b.stamp == local_stamp
        {
            Some(b.digest.clone())
        } else {
            Some(hash(&local)?)
        };
        let mut fetched = None;
        let remote_digest = if let Some(r) = remote {
            if let Some(b) = &base
                && r.etag.is_some()
                && r.etag == b.etag
            {
                Some(b.digest.clone())
            } else {
                let mut t = tempfile::tempfile()?;
                self.dav
                    .download_version(&path, r.etag.as_deref(), &mut t, u64::MAX)?;
                t.rewind()?;
                let digest = hash_file(&mut t)?;
                t.rewind()?;
                fetched = Some(t);
                Some(digest)
            }
        } else {
            None
        };
        let baseline_digest = base.as_ref().map(|b| b.digest.as_str());
        let local_version = local_digest.as_deref();
        let remote_version = remote_digest.as_deref();
        let etag = remote.and_then(|e| e.etag.as_deref());
        if local_version == remote_version {
            return if let Some(d) = local_version {
                self.record(rel, d, remote, &local_stamp)
            } else {
                self.forget(rel)
            };
        }
        if remote_version == baseline_digest && local_version.is_some() {
            let digest = local_version.unwrap();
            // Upload a private immutable snapshot. A concurrent local save gets its own pass.
            let mut body = tempfile::tempfile()?;
            io::copy(&mut File::open(&local)?, &mut body)?;
            body.rewind()?;
            if hash_file(&mut body)? != digest {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "本地文件正在变化，请重试",
                ));
            }
            body.rewind()?;
            self.pin()?;
            if let Some(expected) = remote_version {
                self.dav.checked_change(&path, etag, expected, Some(body))?;
            } else {
                self.ensure_remote_parent(&path)?;
                self.dav.put(&path, body, true)?;
            }
            // Do not bind the content we sent to an ETag obtained after a concurrent writer.
            return self.record(rel, digest, None, &local_stamp);
        }
        if local_version.is_none() && remote_version == baseline_digest {
            self.pin()?;
            self.dav
                .checked_change(&path, etag, remote_version.unwrap(), None)?;
            return self.forget(rel);
        }
        // Remote removed a locally-changed file, or both sides edited independently.
        let divergent = local_version != baseline_digest && remote_version != baseline_digest;
        if remote.is_some() && fetched.is_none() {
            let mut t = tempfile::tempfile()?;
            self.dav.download_version(&path, etag, &mut t, u64::MAX)?;
            t.rewind()?;
            fetched = Some(t);
        }
        // Prepare the complete replacement before taking the local commit lock. A
        // large download must not hold up a user's save in this or another notebook.
        let staged = if let Some(mut source) = fetched {
            let parent = local.parent().unwrap();
            fs::create_dir_all(parent)?;
            let mut temp = offline::temporary(parent)?;
            source.rewind()?;
            io::copy(&mut source, &mut temp)?;
            temp.as_file().sync_all()?;
            temp.as_file_mut().rewind()?;
            let digest = hash_file(temp.as_file_mut())?;
            if Some(digest.as_str()) != remote_version {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "云端文件在下载期间已变化",
                ));
            }
            Some((temp, digest))
        } else {
            None
        };
        let _disk = offline::DISK.lock().unwrap();
        self.pin()?;
        let current = offline::plain(&local)?.map(|_| stamp(&local)).transpose()?;
        if current.as_deref() != has_local.then_some(local_stamp.as_str()) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "本地文件在同步期间改变，修改已保留",
            ));
        }
        if divergent {
            fs::create_dir_all(local.parent().unwrap())?;
            let source = if has_local {
                Some(File::open(&local)?)
            } else {
                staged
                    .as_ref()
                    .map(|(temp, _)| temp.as_file().try_clone())
                    .transpose()?
            };
            if let Some(mut source) = source {
                source.rewind()?;
                self.keep_conflict(
                    &path,
                    rel,
                    &local,
                    &mut source,
                    local_version.or(remote_version).unwrap(),
                )?;
            }
            if local_version.is_none() && remote_version.is_some() {
                drop(_disk);
                self.dav
                    .checked_change(&path, etag, remote_version.unwrap(), None)?;
                return self.forget(rel);
            }
        }
        if let Some((temp, digest)) = staged {
            if has_local {
                if stamp(&local)? != local_stamp {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "本机文件已有新修改",
                    ));
                }
                temp.persist(&local)
            } else {
                temp.persist_noclobber(&local)
            }
            .map_err(|e| e.error)?;
            self.record(rel, &digest, remote, &stamp(&local)?)
        } else {
            if has_local {
                fs::remove_file(&local)?;
            }
            self.forget(rel)
        }
    }
}
fn conflict_copy(local: &Path, source: &mut File) -> io::Result<PathBuf> {
    let parent = local.parent().ok_or_else(|| invalid("无父目录"))?;
    let device = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "device".into());
    let device: String = device
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '-')
        .take(32)
        .collect();
    let stem = local.file_stem().unwrap_or_default().to_string_lossy();
    let ext = local
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut tmp = offline::temporary(parent)?;
    io::copy(source, &mut tmp)?;
    tmp.as_file().sync_all()?;
    for i in 0.. {
        let suffix = if i == 0 {
            String::new()
        } else {
            format!("-{i}")
        };
        let p = parent.join(format!("{stem} (conflict {device} {time}{suffix}){ext}"));
        match tmp.persist_noclobber(&p) {
            Ok(_) => return Ok(p),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => tmp = e.file,
            Err(e) => return Err(e.error),
        }
    }
    unreachable!()
}

fn collect_local(dir: &Path, parent: &str, entries: &mut BTreeMap<String, bool>) -> io::Result<()> {
    for child in fs::read_dir(dir)? {
        let child = child?;
        let name = child
            .file_name()
            .into_string()
            .map_err(|_| invalid("无效文件名"))?;
        if offline::internal(&name) {
            continue;
        }
        offline::segment(&name)?;
        let Some(meta) = offline::plain(&child.path())? else {
            continue;
        };
        let rel = if parent.is_empty() {
            name
        } else {
            format!("{parent}/{name}")
        };
        entries.insert(rel.clone(), meta.is_dir());
        if meta.is_dir() {
            collect_local(&child.path(), &rel, entries)?;
        }
    }
    Ok(())
}
fn pass(root: &Path, full: bool, verify: bool, mut changed: BTreeSet<String>) -> io::Result<()> {
    offline::ensure(root)?;
    let _location = offline::LOCATION.read().unwrap();
    let _lease = offline::sync_lease(root)?;
    let mut s = Session::new(root)?;
    s.verify = verify;
    let conflict =
        s.db.query_row(
            "SELECT value FROM settings WHERE key=?1",
            [format!("conflict:{}", s.key)],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(sql)?;
    report(root, |p| p.conflict = conflict);
    // Capture the queue generation before touching the filesystem. A save during
    // this pass replaces its row and can only be acknowledged by a later pass.
    let dirty = {
        let mut stmt =
            s.db.prepare("SELECT rel,rowid FROM dirty WHERE root=?1")
                .map_err(sql)?;
        stmt.query_map([&s.key], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })
        .map_err(sql)?
        .collect::<Result<BTreeMap<_, _>, _>>()
        .map_err(sql)?
    };
    changed.extend(dirty.keys().cloned());
    let case_issue_key = format!("name-issue:{}", s.key);
    let full = full
        || s.db.query_row("SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1) OR EXISTS(SELECT 1 FROM case_moves WHERE root=?2)",params![case_issue_key,s.key],|r|r.get::<_,bool>(0)).map_err(sql)?
        || !scanned(root)?
        || changed.iter().any(|rel| {
            let path = root.join(rel);
            offline::physical(root, &path).is_ok_and(|p| p.is_dir())
                || s.base(rel)
                    .ok()
                    .flatten()
                    .is_some_and(|b| b.digest == "dir")
        });
    if !full {
        let mut problems = names::Problems::default();
        for rel in changed {
            let result = (|| -> io::Result<()> {
                if cfg!(any(windows, target_os = "macos")) && s.base(&rel)?.is_none() {
                    request(root, None);
                    return Ok(());
                }
                let remote = s.remote_entry(&rel)?;
                if remote.as_ref().is_none_or(|e| e.directory) {
                    request(root, None);
                    return Ok(());
                }
                s.file(&rel, remote.as_ref())?;
                if let Some(id) = dirty.get(&rel) {
                    s.acknowledge(*id, &rel)?;
                }
                Ok(())
            })();
            if let Err(e) = result {
                problems.skip(names::folded(&rel), e);
            }
        }
        return problems.result();
    }
    let moves = names::resume_moves(&s)?;
    let mut remote = s.scan()?;
    let physical = offline::physical(root, root)?;
    let mut local = BTreeMap::new();
    collect_local(&physical, "", &mut local)?;
    let mut known = {
        let mut stmt =
            s.db.prepare("SELECT rel,digest='dir' FROM baseline WHERE root=?1")
                .map_err(sql)?;
        stmt.query_map([&s.key], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?))
        })
        .map_err(sql)?
        .collect::<Result<BTreeMap<_, _>, _>>()
        .map_err(sql)?
    };
    let mut problems = names::align(&s, &mut local, &mut remote, &mut known, moves);
    if problems.error.is_some() {
        s.db.execute(
            "INSERT OR REPLACE INTO settings VALUES(?1,'1')",
            [&case_issue_key],
        )
        .map_err(sql)?;
    } else {
        s.db.execute("DELETE FROM settings WHERE key=?1", [&case_issue_key])
            .map_err(sql)?;
    }
    let keys: BTreeSet<_> = remote
        .keys()
        .chain(local.keys())
        .chain(known.keys())
        .cloned()
        .collect();
    report(root, |p| p.total = keys.len());
    let mut files = Vec::new();
    let mut removed_dirs = Vec::new();
    for rel in &keys {
        if problems.contains(rel) {
            continue;
        }
        let r = remote.get(rel).map(|e| e.directory);
        let l = local.get(rel).copied();
        let b = known.get(rel).copied();
        if ![l, r, b].contains(&Some(true)) {
            files.push(rel);
            continue;
        }
        s.pin()?;
        let path = root.join(rel);
        let actual = offline::physical(root, &path)?;
        if b.is_some() && (l.is_none() || r.is_none()) {
            removed_dirs.push(rel);
            continue;
        }
        let create = (|| -> io::Result<()> {
            if r.is_none() {
                s.ensure_remote_parent(&path)?;
                s.dav.mkdir(&path)?;
            }
            if l.is_none() {
                let _disk = offline::DISK.lock().unwrap();
                fs::create_dir_all(&actual)?;
            }
            if b.is_none() {
                s.record(rel, "dir", None, "")?;
            }
            Ok(())
        })();
        match create {
            Ok(()) => report(root, |p| p.done += 1),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotConnected | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(e);
            }
            Err(e) => problems.skip(names::folded(rel), e),
        }
    }
    for rel in files {
        if problems.contains(rel) {
            continue;
        }
        if let Err(e) = s.file(rel, remote.get(rel)) {
            if matches!(
                e.kind(),
                io::ErrorKind::NotConnected | io::ErrorKind::TimedOut
            ) {
                return Err(e);
            }
            problems.skip(names::folded(rel), e);
        } else {
            report(root, |p| p.done += 1);
        }
    }
    // Never issue recursive DELETE for an incompletely reconciled collection.
    for rel in removed_dirs.into_iter().rev() {
        if problems.affects_tree(rel) {
            continue;
        }
        s.pin()?;
        let path = root.join(rel);
        let actual = offline::physical(root, &path)?;
        let local_exists = actual.try_exists()?;
        let remote_exists = remote.contains_key(rel);
        if local_exists && !remote_exists {
            if fs::read_dir(&actual)?.next().is_none() {
                fs::remove_dir(&actual)?;
            } else {
                s.dav.mkdir(&path)?;
                s.record(rel, "dir", None, "")?;
                request(root, None);
                continue;
            }
        } else if remote_exists && !local_exists {
            if s.dav.list(&path, true)?.is_empty() {
                s.dav.remove_empty_collection(&path)?;
            } else {
                fs::create_dir_all(&actual)?;
                s.record(rel, "dir", None, "")?;
                request(root, None);
                continue;
            }
        }
        s.forget(rel)?;
        report(root, |p| p.done += 1);
    }
    for (rel, id) in dirty {
        if (rel.is_empty() && problems.error.is_some()) || problems.affects_tree(&rel) {
            continue;
        }
        s.acknowledge(id, &rel)?;
    }
    problems.result()?;
    s.db.execute(
        "INSERT OR REPLACE INTO settings VALUES(?1,'1')",
        [format!("scan:{}", root.display())],
    )
    .map_err(sql)?;
    Ok(())
}
// A clicked note can download concurrently with the bulk listing. Publish only if
// still missing and never recreate a locally deleted, previously synchronized file.
pub(super) fn fetch(root: &Path, path: &Path) -> io::Result<()> {
    let s = Session::new(root)?;
    let rel = offline::relative(root, path)?;
    names::check_pending(&s, &rel)?;
    if s.base(&rel)?.is_some() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let e = s
        .remote_entry(&rel)
        .map_err(|e| {
            if matches!(
                e.kind(),
                io::ErrorKind::NotConnected | io::ErrorKind::TimedOut
            ) {
                io::Error::new(e.kind(), "联网后可打开")
            } else {
                e
            }
        })?
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    let mut body = tempfile::tempfile()?;
    s.dav
        .download_version(path, e.etag.as_deref(), &mut body, u64::MAX)?;
    body.rewind()?;
    let _disk = offline::DISK.lock().unwrap();
    let local = offline::physical(root, path)?;
    if local.try_exists()? {
        return Ok(());
    }
    let parent = local.parent().unwrap();
    fs::create_dir_all(parent)?;
    let mut t = offline::temporary(parent)?;
    io::copy(&mut body, &mut t)?;
    t.as_file().sync_all()?;
    t.as_file_mut().rewind()?;
    let digest = hash_file(t.as_file_mut())?;
    t.persist_noclobber(&local).map_err(|e| e.error)?;
    s.record(&rel, &digest, Some(&e), &stamp(&local)?)
}
