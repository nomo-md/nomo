//! The editor and its recovery records use stable logical paths. Only this boundary maps
//! them onto user-owned files. Synchronization metadata stays in the application directory.
pub(crate) use super::sync::{Progress, poll};
use super::{Config, Entry, connection, invalid};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{LazyLock, Mutex, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

type Mounts = BTreeMap<PathBuf, PathBuf>;
static MOUNTS: LazyLock<RwLock<Mounts>> = LazyLock::new(Default::default);
pub(crate) static LOCATION: RwLock<()> = RwLock::new(());
pub(crate) static DISK: Mutex<()> = Mutex::new(());
const MARKER: &str = ".nomo-workspace-id";
const TEMP_PREFIX: &str = ".nomo-sync-";

fn sql(e: rusqlite::Error) -> io::Error {
    io::Error::other(e)
}
// Windows normally forwards opens into one process. Other hosts can open the
// same profile twice, so relocating its files also needs a process-wide lease.
static PROFILE_LEASE: Mutex<Option<File>> = Mutex::new(None);
fn lock_file(name: &str) -> io::Result<File> {
    let path = db_file()?.with_file_name(name);
    fs::create_dir_all(path.parent().unwrap())?;
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}
fn use_location() -> io::Result<()> {
    let mut lease = PROFILE_LEASE.lock().unwrap();
    if lease.is_none() {
        let file = lock_file("webdav-location.lock")?;
        file.try_lock_shared()
            .map_err(|e| io::Error::other(format!("离线位置正由另一个进程迁移：{e}")))?;
        *lease = Some(file);
    }
    Ok(())
}
struct ExclusiveLocation(File);
impl ExclusiveLocation {
    fn acquire() -> io::Result<Self> {
        let file = lock_file("webdav-location.lock")?;
        let mut lease = PROFILE_LEASE.lock().unwrap();
        drop(lease.take());
        match file.try_lock() {
            Ok(()) => Ok(Self(file)),
            Err(e) => {
                drop(lease);
                use_location()?;
                Err(io::Error::other(format!(
                    "另一个 Nomo 进程正在使用离线文件夹：{e}"
                )))
            }
        }
    }
}
impl Drop for ExclusiveLocation {
    fn drop(&mut self) {
        if let Err(e) = self.0.unlock().and_then(|_| use_location()) {
            crate::app_logger::warn("WebDAV", &e.to_string());
        }
    }
}
pub(super) fn sync_lease(root: &Path) -> io::Result<File> {
    use sha2::{Digest, Sha256};
    let name = format!(
        "webdav-{:x}.lock",
        Sha256::digest(root.to_string_lossy().as_bytes())
    );
    let file = lock_file(&name)?;
    file.lock()?;
    Ok(file)
}

fn db_file() -> io::Result<PathBuf> {
    Ok(crate::settings::config_path()
        .and_then(|p| p.parent().map(|p| p.join("webdav-sync.sqlite3")))
        .ok_or_else(|| invalid("无法定位同步记录"))?)
}
pub(super) fn db() -> io::Result<Connection> {
    let path = db_file()?;
    fs::create_dir_all(path.parent().unwrap())?;
    let db = Connection::open(path).map_err(sql)?;
    db.busy_timeout(Duration::from_secs(10)).map_err(sql)?;
    init_schema(&db)?;
    Ok(db)
}
fn init_schema(db: &Connection) -> io::Result<()> {
    db.execute_batch("PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS mounts(root TEXT PRIMARY KEY, folder TEXT NOT NULL UNIQUE);
        CREATE TABLE IF NOT EXISTS baseline(root TEXT, rel TEXT, digest TEXT NOT NULL, etag TEXT, stamp TEXT NOT NULL, PRIMARY KEY(root,rel));
        CREATE TABLE IF NOT EXISTS case_moves(root TEXT, source TEXT, target TEXT NOT NULL, stage TEXT NOT NULL, directory INTEGER NOT NULL, PRIMARY KEY(root,source));
        CREATE TABLE IF NOT EXISTS remote_checks(root TEXT, rel TEXT, modified TEXT, length INTEGER, checked INTEGER NOT NULL, PRIMARY KEY(root,rel));
        CREATE TABLE IF NOT EXISTS listing(root TEXT, rel TEXT, parent TEXT NOT NULL, name TEXT NOT NULL, dir INTEGER NOT NULL, PRIMARY KEY(root,rel));
        CREATE INDEX IF NOT EXISTS listing_parent ON listing(root,parent);
        CREATE TABLE IF NOT EXISTS conflicts(root TEXT, rel TEXT, digest TEXT NOT NULL, copy TEXT NOT NULL, PRIMARY KEY(root,rel));
        CREATE TABLE IF NOT EXISTS dirty(root TEXT, rel TEXT, PRIMARY KEY(root,rel));").map_err(sql)
}
fn base_of(db: &Connection) -> io::Result<PathBuf> {
    db.query_row("SELECT value FROM settings WHERE key='base'", [], |r| {
        r.get::<_, String>(0)
    })
    .optional()
    .map_err(sql)?
    .map(PathBuf::from)
    .map(Ok)
    .unwrap_or_else(default_base)
}
fn default_base() -> io::Result<PathBuf> {
    std::env::home_dir()
        .map(|p| p.join("Nomo").join("云端文件"))
        .ok_or_else(|| invalid("无法定位用户目录"))
}
pub(crate) fn base() -> io::Result<PathBuf> {
    if !db_file()?.try_exists()? {
        return default_base();
    }
    base_of(&db()?)
}
fn mounts(db: &Connection) -> io::Result<Mounts> {
    let base = base_of(db)?;
    let mut stmt = db.prepare("SELECT root,folder FROM mounts").map_err(sql)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                PathBuf::from(r.get::<_, String>(0)?),
                base.join(r.get::<_, String>(1)?),
            ))
        })
        .map_err(sql)?;
    rows.collect::<Result<Mounts, _>>().map_err(sql)
}
pub(super) fn plain(path: &Path) -> io::Result<Option<fs::Metadata>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    #[cfg(windows)]
    let link = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let link = meta.is_symlink();
    if link || !(meta.is_file() || meta.is_dir()) {
        return Err(invalid(format!(
            "离线目录含不支持的链接或特殊文件：{}",
            path.display()
        )));
    }
    Ok(Some(meta))
}
pub(crate) fn segment(name: &str) -> io::Result<()> {
    if !super::valid_segment(name)
        || name.eq_ignore_ascii_case(MARKER)
        || name.to_ascii_lowercase().starts_with(TEMP_PREFIX)
        || name.to_ascii_lowercase().starts_with(".nomo-upload-")
    {
        return Err(invalid(format!("无法同步保留名称：{name}")));
    }
    #[cfg(windows)]
    {
        let stem = name
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_uppercase();
        if name.contains(['<', '>', ':', '"', '|', '?', '*'])
            || name.ends_with([' ', '.'])
            || matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || ["COM", "LPT"].iter().any(|p| {
                stem.strip_prefix(p).is_some_and(|n| {
                    matches!(
                        n,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
            })
        {
            return Err(invalid(format!("此电脑不能保存文件名：{name}")));
        }
    }
    Ok(())
}
fn verify_root(root: &Path, physical: &Path) -> io::Result<()> {
    if !plain(physical)?.is_some_and(|m| m.is_dir()) {
        return Err(invalid("离线文件夹不可用，请检查磁盘位置"));
    }
    let marker = physical.join(MARKER);
    if !plain(&marker)?.is_some_and(|m| m.is_file() && m.len() < 16384)
        || fs::read_to_string(marker)? != root.to_string_lossy()
    {
        return Err(invalid("离线文件夹身份不符，已暂停同步"));
    }
    Ok(())
}
pub(super) fn physical(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let mut result = MOUNTS
        .read()
        .unwrap()
        .get(root)
        .cloned()
        .ok_or_else(|| invalid("离线文件夹尚未初始化"))?;
    verify_root(root, &result)?;
    for part in path.strip_prefix(root).map_err(invalid_path)?.components() {
        let Component::Normal(name) = part else {
            return Err(invalid("路径超出工作区"));
        };
        segment(name.to_str().ok_or_else(|| invalid("文件名编码无效"))?)?;
        result.push(name);
        plain(&result)?;
    }
    Ok(result)
}
fn invalid_path(e: std::path::StripPrefixError) -> io::Error {
    invalid(e.to_string())
}
fn mounted_root(path: &Path) -> Option<PathBuf> {
    MOUNTS
        .read()
        .unwrap()
        .keys()
        .find(|root| path.starts_with(root))
        .cloned()
}
pub(crate) fn local_path(path: &Path) -> io::Result<PathBuf> {
    let root = mounted_root(path).ok_or_else(|| invalid("离线文件夹不可用"))?;
    physical(&root, path)
}
pub(crate) fn logical_path(path: &Path) -> Option<PathBuf> {
    MOUNTS.read().unwrap().iter().find_map(|(root, dir)| {
        let rel = path.strip_prefix(dir).ok()?;
        connection(root)?;
        Some(if rel.as_os_str().is_empty() {
            root.clone()
        } else {
            root.join(rel)
        })
    })
}
fn init(root: &Path, config: &Config) -> io::Result<()> {
    let _loc = LOCATION.read().unwrap();
    use_location()?;
    let _disk = DISK.lock().unwrap();
    if let Some(dir) = MOUNTS.read().unwrap().get(root) {
        return verify_root(root, dir);
    }
    let mut db = db()?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(sql)?;
    let base = base_of(&tx)?;
    fs::create_dir_all(&base)?;
    let base = base.canonicalize()?;
    tx.execute(
        "INSERT OR REPLACE INTO settings VALUES('base',?1)",
        [base.to_string_lossy()],
    )
    .map_err(sql)?;
    let key = root.to_string_lossy();
    let existing: Option<String> = tx
        .query_row("SELECT folder FROM mounts WHERE root=?1", [&key], |r| {
            r.get(0)
        })
        .optional()
        .map_err(sql)?;
    if let Some(name) = existing {
        verify_root(root, &base.join(name))?;
    } else {
        let label = config.name.trim();
        let label = if segment(label).is_ok() {
            label
        } else {
            "WebDAV"
        };
        for index in 1.. {
            let name = if index == 1 {
                label.to_owned()
            } else {
                format!("{label} ({index})")
            };
            let path = base.join(&name);
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.attributes(2);
            }
            let mut marker = options.open(path.join(MARKER))?;
            marker.write_all(key.as_bytes())?;
            marker.sync_all()?;
            tx.execute("INSERT INTO mounts VALUES(?1,?2)", params![key, name])
                .map_err(sql)?;
            break;
        }
    }
    tx.commit().map_err(sql)?;
    *MOUNTS.write().unwrap() = mounts(&db)?;
    Ok(())
}
pub(crate) fn resume() {
    if !db_file().is_ok_and(|p| p.is_file()) {
        return;
    }
    if let Err(e) = use_location() {
        crate::app_logger::warn("WebDAV", &e.to_string());
        return;
    }
    if journal_path().is_ok_and(|p| p.is_file()) {
        std::thread::spawn(|| {
            let _location = LOCATION.write().unwrap();
            if let Err(e) = ExclusiveLocation::acquire().and_then(|_lease| recover_move()) {
                crate::app_logger::warn("WebDAV", &e.to_string());
            }
        });
    }
    match db().and_then(|d| mounts(&d)) {
        Ok(mounts) => {
            let roots: Vec<_> = mounts
                .keys()
                .filter(|r| connection(r).is_some())
                .cloned()
                .collect();
            *MOUNTS.write().unwrap() = mounts;
            for root in roots {
                super::sync::request(&root, None);
            }
        }
        Err(e) => crate::app_logger::warn("WebDAV", &e.to_string()),
    }
}
pub(crate) fn request(path: &Path) {
    if let Some((root, _)) = connection(path) {
        super::sync::request(&root, None);
    }
}
pub(crate) fn sync_now(path: &Path) {
    if let Some((root, _)) = connection(path) {
        super::sync::sync_now(&root);
    }
}
pub(crate) fn reviewed(root: &Path, copy: &str) -> io::Result<()> {
    super::sync::reviewed(root, copy)
}
pub(crate) fn status(path: &Path) -> Option<super::sync::Progress> {
    super::sync::status(path)
}
pub(super) fn ensure(root: &Path) -> io::Result<()> {
    init(
        root,
        &connection(root).ok_or_else(|| invalid("连接已移除"))?.1,
    )
}
pub(super) fn relative(root: &Path, path: &Path) -> io::Result<String> {
    let p = path.strip_prefix(root).map_err(invalid_path)?;
    let mut names = Vec::new();
    for c in p.components() {
        let Component::Normal(n) = c else {
            return Err(invalid("无效的工作区路径"));
        };
        let s = n.to_str().ok_or_else(|| invalid("文件名编码无效"))?;
        segment(s)?;
        names.push(s);
    }
    Ok(names.join("/"))
}
pub(crate) fn mark(root: &Path, path: &Path) -> io::Result<()> {
    if connection(root).is_none() {
        return Ok(());
    }
    let rel = relative(root, path)?;
    db()?
        .execute(
            "INSERT OR REPLACE INTO dirty VALUES(?1,?2)",
            params![root.to_string_lossy(), rel],
        )
        .map_err(sql)?;
    super::sync::request(root, Some(rel));
    Ok(())
}
pub(crate) fn changed(root: &Path, path: &Path) -> Option<String> {
    let err = mark(root, path).err()?;
    let message = format!("文件已保存到本机，同步记录需要重试：{err}");
    crate::app_logger::warn("WebDAV", &message);
    super::sync::request(root, None);
    Some(message)
}
pub(super) fn temporary(dir: &Path) -> io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix(TEMP_PREFIX)
        .tempfile_in(dir)
}
pub(crate) fn publish(
    p: &Path,
    new: bool,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let mut t = temporary(p.parent().ok_or_else(|| invalid("无父目录"))?)?;
    write(t.as_file_mut())?;
    t.as_file().sync_all()?;
    if new {
        t.persist_noclobber(p)
    } else if cfg!(any(windows, target_os = "macos")) && plain(p)?.is_some() {
        // A tab may still refer to the spelling used before a remote rename.
        // Replacing that path verbatim can silently change the filename back.
        let actual = p.canonicalize()?;
        let name = actual
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| invalid("无法读取实际文件名"))?;
        let requested = p
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| invalid("无效文件名"))?;
        if super::sync::folded(name) != super::sync::folded(requested) {
            return Err(invalid("保存期间文件名已改变"));
        }
        t.persist(p.with_file_name(name))
    } else {
        t.persist(p)
    }
    .map_err(|e| e.error)?;
    Ok(())
}

pub(super) fn internal(name: &str) -> bool {
    name == MARKER || name.starts_with(TEMP_PREFIX)
}
// 同步记录中的文件长度和修改时间只用于排序。外部编辑可能尚未进入 dirty 队列。
fn synced_modified(stamp: &str, modified: &str, len: u64, local: SystemTime) -> Option<SystemTime> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Stamp {
        physical_len: u64,
        modified_nanos: u64,
    }
    let stamp: Stamp = serde_json::from_str(stamp).ok()?;
    if stamp.physical_len != len
        || local.duration_since(UNIX_EPOCH).ok()?.as_nanos() != u128::from(stamp.modified_nanos)
    {
        return None;
    }
    let seconds = chrono::DateTime::parse_from_rfc2822(modified)
        .ok()?
        .timestamp();
    let span = Duration::from_secs(seconds.unsigned_abs());
    if seconds < 0 {
        UNIX_EPOCH.checked_sub(span)
    } else {
        UNIX_EPOCH.checked_add(span)
    }
}

pub(crate) struct Offline {
    pub root: PathBuf,
}
impl Offline {
    pub fn for_path(path: &Path) -> io::Result<Self> {
        let root = if let Some((root, config)) = connection(path) {
            init(&root, &config)?;
            root
        } else {
            mounted_root(path).ok_or_else(|| invalid("离线文件夹不可用"))?
        };
        Ok(Self { root })
    }
    pub fn list(&self, path: &Path, _children: bool) -> io::Result<Vec<Entry>> {
        let _loc = LOCATION.read().unwrap();
        let dir = physical(&self.root, path)?;
        let parent = relative(&self.root, path)?;
        let entries = self.list_directory(&db()?, &dir, &parent, |entry, _| entry)?;
        Ok(entries.into_values().collect())
    }

    /// 只使用离线索引和本机元数据，未下载且没有时间记录的条目保留未知时间。
    pub fn list_with_modified(&self, path: &Path) -> io::Result<Vec<(Entry, Option<SystemTime>)>> {
        let _loc = LOCATION.read().unwrap();
        let dir = physical(&self.root, path)?;
        self.list_with_modified_at(&db()?, &dir, &relative(&self.root, path)?)
    }

    fn list_with_modified_at(
        &self,
        d: &Connection,
        dir: &Path,
        parent: &str,
    ) -> io::Result<Vec<(Entry, Option<SystemTime>)>> {
        let mut entries = self.list_directory(d, dir, parent, |entry, meta| {
            (entry, meta.and_then(|m| m.modified().ok()), meta.map_or(0, fs::Metadata::len))
        })?;

        // 仅无 ETag 的文件会缓存服务器时间。按当前目录一次查询，避免逐文件打开或读取正文。
        let mut stmt = d.prepare(
            "SELECT l.name,b.stamp,c.modified FROM listing l
             JOIN baseline b USING(root,rel) JOIN remote_checks c USING(root,rel)
             WHERE l.root=?1 AND l.parent=?2 AND l.dir=0 AND c.modified IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM dirty d WHERE d.root=l.root AND d.rel=l.rel)"
        ).map_err(sql)?;
        let mut rows = stmt
            .query(params![self.root.to_string_lossy(), parent])
            .map_err(sql)?;
        while let Some(row) = rows.next().map_err(sql)? {
            let name: String = row.get(0).map_err(sql)?;
            let Some((entry, Some(local), len)) = entries.get_mut(&name) else {
                continue;
            };
            if entry.directory {
                continue;
            }
            let stamp: String = row.get(1).map_err(sql)?;
            let modified: String = row.get(2).map_err(sql)?;
            if let Some(server) = synced_modified(&stamp, &modified, *len, *local) {
                *local = server;
            }
        }
        Ok(entries
            .into_values()
            .map(|(entry, modified, _)| (entry, modified))
            .collect())
    }

    fn list_directory<T>(
        &self,
        d: &Connection,
        dir: &Path,
        parent: &str,
        map: impl Fn(Entry, Option<&fs::Metadata>) -> T,
    ) -> io::Result<BTreeMap<String, T>> {
        let mut entries = BTreeMap::new();
        let mut insert = |name: String, directory, meta: Option<&fs::Metadata>| {
            let entry = Entry {
                name: name.clone(),
                directory,
                pending: meta.is_none(),
                etag: None,
                modified: None,
                length: None,
            };
            entries.insert(name, map(entry, meta));
        };
        let mut stmt=d.prepare("SELECT name,dir FROM listing WHERE root=?1 AND parent=?2 AND NOT EXISTS(SELECT 1 FROM baseline b WHERE b.root=listing.root AND b.rel=listing.rel)").map_err(sql)?;
        let rows = stmt
            .query_map(
                params![self.root.to_string_lossy(), parent],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
            )
            .map_err(sql)?;
        for row in rows {
            let (name, directory) = row.map_err(sql)?;
            insert(name, directory, None);
        }
        if dir.try_exists()? {
            for child in fs::read_dir(dir)? {
                let child = child?;
                let name = child
                    .file_name()
                    .into_string()
                    .map_err(|_| invalid("无效文件名"))?;
                if internal(&name) {
                    continue;
                }
                let Some(meta) = plain(&child.path())? else {
                    continue;
                };
                insert(name, meta.is_dir(), Some(&meta));
            }
        }
        Ok(entries)
    }
    pub fn directory_entry(&self, path: &Path) -> io::Result<Entry> {
        let name = path.file_name().ok_or_else(|| invalid("无文件名"))?;
        if path == self.root {
            // The root has no parent listing inside the workspace.
            let _loc = LOCATION.read().unwrap();
            fs::read_dir(physical(&self.root, path)?)?;
            return Ok(Entry {
                name: name.to_string_lossy().into_owned(),
                directory: true,
                pending: false,
                etag: None,
                modified: None,
                length: None,
            });
        }
        self.list(path.parent().ok_or_else(|| invalid("无父目录"))?, true)?
            .into_iter()
            .find(|e| name == e.name.as_str())
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }
    pub(crate) fn read_file(&self, path: &Path) -> io::Result<File> {
        let p = physical(&self.root, path)?;
        if !p.try_exists()? {
            if super::sync::status(path).is_some_and(|p| p.offline) {
                super::sync::request(&self.root, None);
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    crate::ui::toolbar_i18n::UiMessage::new("dav.pending"),
                ));
            }
            super::sync::fetch(&self.root, path)?;
        }
        File::open(p)
    }
    pub fn download(&self, path: &Path, output: &mut impl Write, limit: u64) -> io::Result<()> {
        let _loc = LOCATION.read().unwrap();
        let mut f = self.read_file(path)?;
        if f.metadata()?.len() > limit {
            return Err(invalid("文件超过读取上限"));
        }
        if io::copy(&mut (&mut f).take(limit.saturating_add(1)), output)? > limit {
            return Err(invalid("文件超过读取上限"));
        }
        Ok(())
    }
    pub fn prefix(&self, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
        let _loc = LOCATION.read().unwrap();
        let mut b = Vec::new();
        File::open(physical(&self.root, path)?)?
            .take(limit)
            .read_to_end(&mut b)?;
        Ok(b)
    }
    /// The caller holds the location lock. A listed but unfinished file owns its name
    /// even though there is no physical placeholder yet.
    pub(crate) fn require_new_name(&self, path: &Path) -> io::Result<()> {
        let local = physical(&self.root, path)?;
        let pending: bool = db()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM listing l WHERE root=?1 AND rel=?2 AND NOT EXISTS
             (SELECT 1 FROM baseline b WHERE b.root=l.root AND b.rel=l.rel))",
                params![self.root.to_string_lossy(), relative(&self.root, path)?],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if pending || local.try_exists()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        Ok(())
    }

    pub fn put(&self, path: &Path, mut source: File, new: bool) -> io::Result<()> {
        let _loc = LOCATION.read().unwrap();
        let _disk = DISK.lock().unwrap();
        let p = physical(&self.root, path)?;
        if new {
            self.require_new_name(path)?;
        }
        publish(&p, new, |f| io::copy(&mut source, f).map(|_| ()))?;
        changed(&self.root, path);
        Ok(())
    }
    pub fn mkdir(&self, path: &Path) -> io::Result<()> {
        let _loc = LOCATION.read().unwrap();
        let _disk = DISK.lock().unwrap();
        fs::create_dir(physical(&self.root, path)?)?;
        changed(&self.root, path);
        Ok(())
    }
    pub fn transfer(&self, from: &Path, to: &Path, _dir: bool, copy: bool) -> io::Result<()> {
        let _loc = LOCATION.read().unwrap();
        let _disk = DISK.lock().unwrap();
        if from == self.root || to.starts_with(from) {
            return Err(invalid("目标路径无效"));
        }
        self.complete_subtree(from)?;
        let src = physical(&self.root, from)?;
        let dst = physical(&self.root, to)?;
        if copy {
            let stage = tempfile::Builder::new()
                .prefix(TEMP_PREFIX)
                .tempdir_in(dst.parent().unwrap())?;
            let staged = stage.path().join("copy");
            copy_tree(&src, &staged)?;
            crate::file_system::rename_no_replace(&staged, &dst)?;
        } else {
            crate::file_system::rename_no_replace(&src, &dst)?;
        }
        changed(&self.root, &self.root);
        Ok(())
    }
    fn complete_subtree(&self, path: &Path) -> io::Result<()> {
        let rel = relative(&self.root, path)?;
        let d = db()?;
        let pending:bool=d.query_row("SELECT EXISTS(SELECT 1 FROM listing l WHERE root=?1 AND (rel=?2 OR substr(rel,1,length(?2)+1)=?2||'/') AND NOT EXISTS(SELECT 1 FROM baseline b WHERE b.root=l.root AND b.rel=l.rel))",params![self.root.to_string_lossy(),rel],|r|r.get(0)).map_err(sql)?;
        if pending || (physical(&self.root, path)?.is_dir() && !super::sync::scanned(&self.root)?) {
            return Err(invalid("此目录仍在下载，请在下载完成后操作"));
        }
        Ok(())
    }
    pub fn delete(&self, path: &Path, dir: bool) -> io::Result<()> {
        let _loc = LOCATION.read().unwrap();
        let _disk = DISK.lock().unwrap();
        if path == self.root {
            return Err(invalid("不能删除根目录"));
        }
        self.complete_subtree(path)?;
        let p = physical(&self.root, path)?;
        if dir {
            fs::remove_dir_all(p)?;
        } else {
            fs::remove_file(p)?;
        }
        changed(&self.root, path);
        Ok(())
    }
}

fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = plain(src)?.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    if meta.is_dir() {
        fs::create_dir(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        let mut copy = File::create_new(dst)?;
        io::copy(&mut File::open(src)?, &mut copy)?;
        copy.sync_all()?;
    }
    Ok(())
}
fn verify_copy(src: &Path, dst: &Path) -> io::Result<()> {
    if plain(src)?.is_some_and(|m| m.is_dir()) {
        let names = |p: &Path| {
            fs::read_dir(p)?
                .map(|e| e.map(|e| e.file_name()))
                .collect::<io::Result<std::collections::BTreeSet<_>>>()
        };
        let entries = names(src)?;
        if entries != names(dst)? {
            return Err(invalid("迁移期间文件夹内容发生变化"));
        }
        for n in entries {
            verify_copy(&src.join(&n), &dst.join(n))?;
        }
    } else if super::sync::hash(src)? != super::sync::hash(dst)? {
        return Err(invalid("迁移校验失败，原文件已保留"));
    }
    Ok(())
}
fn clean_copy(src: &Path, dst: &Path) -> io::Result<()> {
    if plain(src)?.is_some_and(|m| m.is_dir()) {
        for child in fs::read_dir(src)? {
            let child = child?;
            if child.file_name() != MARKER {
                clean_copy(&child.path(), &dst.join(child.file_name()))?;
            }
        }
        let marker = src.join(MARKER);
        if marker.try_exists()? {
            verify_copy(&marker, &dst.join(MARKER))?;
            fs::remove_file(marker)?;
        }
        fs::remove_dir(src)
    } else {
        verify_copy(src, dst)?;
        fs::remove_file(src)
    }
}
#[derive(serde::Serialize, serde::Deserialize)]
struct MoveJournal {
    source: PathBuf,
    destination: PathBuf,
    stage: PathBuf,
    folders: Vec<(PathBuf, String)>,
}
fn journal_path() -> io::Result<PathBuf> {
    Ok(db_file()?.with_file_name("webdav-migration.json"))
}
fn recover_move() -> io::Result<()> {
    let file = journal_path()?;
    if !file.try_exists()? {
        return Ok(());
    }
    let j: MoveJournal = serde_json::from_reader(File::open(&file)?).map_err(io::Error::other)?;
    let d = db()?;
    let current = base_of(&d)?;
    let committed = current == j.destination;
    if (!committed && current != j.source)
        || j.stage.parent() != Some(j.destination.as_path())
        || !j
            .stage
            .file_name()
            .and_then(|v| v.to_str())
            .is_some_and(|s| s.starts_with(TEMP_PREFIX))
    {
        return Err(invalid("迁移记录与当前离线位置不一致，已保留原文件"));
    }
    let owned = mounts(&d)?;
    for (root, name) in &j.folders {
        segment(name)?;
        if owned.get(root) != Some(&current.join(name)) {
            return Err(invalid("迁移记录与工作区不一致"));
        }
        let old = j.source.join(name);
        let new = j.destination.join(name);
        let staged = j.stage.join(name);
        if committed && old.try_exists()? {
            verify_root(root, &new)?;
            // The marker is removed last, including after an interrupted cleanup.
            verify_root(root, &old)?;
            clean_copy(&old, &new)?;
        } else if !committed && !staged.try_exists()? && new.try_exists()? {
            verify_root(root, &old)?;
            verify_root(root, &new)?;
            verify_copy(&old, &new)?;
            clean_copy(&new, &old)?;
        }
        if staged.try_exists()? {
            verify_root(root, &staged)?;
            let source = if committed { &new } else { &old };
            clean_copy(&staged, source)?;
        }
    }
    if j.stage.try_exists()? {
        fs::remove_dir(&j.stage)?;
    }
    fs::remove_file(file)
}

static MIGRATING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(super) fn migrating() -> bool {
    MIGRATING.load(std::sync::atomic::Ordering::Acquire)
}
struct Migration;
impl Drop for Migration {
    fn drop(&mut self) {
        MIGRATING.store(false, std::sync::atomic::Ordering::Release);
    }
}
pub(crate) fn migrate(destination: &Path) -> io::Result<()> {
    if MIGRATING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return Err(invalid("正在迁移离线目录"));
    }
    let _migration = Migration;
    let _loc = LOCATION.write().unwrap();
    let _exclusive = ExclusiveLocation::acquire()?;
    recover_move()?;
    let mut d = db()?;
    let tx = d
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(sql)?;
    let old = base_of(&tx)?;
    let dest = destination.canonicalize()?;
    if !dest.is_dir() {
        return Err(invalid("请选择文件夹"));
    }
    let state = db_file()?
        .parent()
        .ok_or_else(|| invalid("无法获取应用目录"))?
        .canonicalize()?;
    if dest.starts_with(&state) {
        return Err(invalid("请选择应用数据目录以外的位置"));
    }
    let old = old.canonicalize().unwrap_or(old);
    if dest == old {
        return Ok(());
    }
    if dest.starts_with(&old) || old.starts_with(&dest) {
        return Err(invalid("新旧离线位置不能相互包含"));
    }
    let all = mounts(&tx)?;
    let staging = tempfile::Builder::new()
        .prefix(TEMP_PREFIX)
        .tempdir_in(&dest)?;
    for (root, source) in &all {
        verify_root(root, source)?;
        let name = source.file_name().ok_or_else(|| invalid("无工作区名称"))?;
        if dest.join(name).try_exists()? {
            return Err(invalid(format!("目标已存在：{}", name.to_string_lossy())));
        }
        copy_tree(source, &staging.path().join(name))?;
    }
    let journal = MoveJournal {
        source: old,
        destination: dest.clone(),
        stage: staging.path().to_owned(),
        folders: all
            .iter()
            .map(|(root, source)| {
                (
                    root.clone(),
                    source.file_name().unwrap().to_string_lossy().into_owned(),
                )
            })
            .collect(),
    };
    crate::file_system::write_file_atomically(
        &journal_path()?,
        &serde_json::to_vec(&journal).map_err(io::Error::other)?,
    )
    .map_err(io::Error::other)?;
    let mut published = Vec::new();
    let switched = (|| -> io::Result<()> {
        for source in all.values() {
            let name = source.file_name().unwrap();
            verify_copy(source, &staging.path().join(name))?;
            let target = dest.join(name);
            crate::file_system::rename_no_replace(&staging.path().join(name), &target)?;
            published.push((source.clone(), target));
        }
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES('base',?1)",
            [dest.to_string_lossy()],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)
    })();
    if let Err(e) = switched {
        for (source, target) in published {
            clean_copy(&target, &source)?;
        }
        fs::remove_file(journal_path()?)?;
        return Err(e);
    }
    *MOUNTS.write().unwrap() = mounts(&d)?;
    for (source, target) in published {
        clean_copy(&source, &target)
            .map_err(|e| io::Error::other(format!("已切换到新位置，旧副本未完全清理：{e}")))?;
    }
    fs::remove_file(journal_path()?)?;
    Ok(())
}

#[cfg(test)]
mod sort_time_tests {
    use super::*;

    #[test]
    fn offline_sort_uses_cached_server_time_only_while_local_copy_is_unchanged() {
        let db = Connection::open_in_memory().unwrap();
        init_schema(&db).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let offline = Offline { root: "vault".into() };
        let file = dir.join("note.md");
        fs::write(&file, b"first").unwrap();
        fs::write(dir.join("local.md"), b"new").unwrap();
        fs::create_dir(dir.join("folder")).unwrap();
        let local = fs::metadata(&file).unwrap().modified().unwrap();
        let stamp = crate::text_document::local_file_stamp(&file).unwrap();
        db.execute_batch(
            "INSERT INTO listing VALUES
                ('vault','docs/note.md','docs','note.md',0),
                ('vault','docs/pending.md','docs','pending.md',0);
             INSERT INTO remote_checks VALUES
                ('vault','docs/note.md','Sun, 06 Nov 1994 08:49:37 GMT',5,0);"
        ).unwrap();
        db.execute(
            "INSERT INTO baseline VALUES('vault','docs/note.md','digest',NULL,?1)",
            [stamp],
        )
        .unwrap();

        let times = || offline.list_with_modified_at(&db, dir, "docs").unwrap();
        let entries = times();
        let plain = offline.list_directory(&db, dir, "docs", |e, _| e).unwrap();
        let details = |entry: &Entry| (entry.name.clone(), entry.directory, entry.pending);
        assert!(entries.iter().map(|(e, _)| details(e)).eq(plain.values().map(details)));
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].1, fs::metadata(dir.join("folder")).unwrap().modified().ok());
        assert_eq!(entries[1].1, fs::metadata(dir.join("local.md")).unwrap().modified().ok());
        assert_eq!(entries[2].1, Some(UNIX_EPOCH + Duration::from_secs(784_111_777)));
        assert!(entries[3].0.pending);
        assert_eq!(entries[3].1, None);

        db.execute("INSERT INTO dirty VALUES('vault','docs/note.md')", []).unwrap();
        assert_eq!(times()[2].1, Some(local));
        db.execute("DELETE FROM dirty WHERE root='vault' AND rel='docs/note.md'", []).unwrap();
        fs::write(&file, b"edited offline").unwrap();
        assert_eq!(times()[2].1, fs::metadata(&file).unwrap().modified().ok());
    }
}
