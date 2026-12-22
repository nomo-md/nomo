//! 主页持久化目录入口、收藏、最近文件及其阅读位置和可再生缩略图。
use crate::ui::toolbar_i18n::UiMessage;
use gpui::{App, AppContext, Context, Entity, Global, Task};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use tokio::sync::oneshot;
use std::{collections::VecDeque, path::{Path, PathBuf}, sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};
#[path = "library_order.rs"]
mod order;
#[path = "catalog.rs"]
mod catalog;
pub(in crate::ui) use catalog::{Catalog, Organize};
pub(crate) use order::TreeOrder;

pub(super) const RECENT_LIMIT: usize = 200;
pub(super) const FAVORITE_LIMIT: usize = 200;
const FOLDER_LIMIT: usize = 64;
const PATH_LIMIT: usize = 8192;
const DISK_CACHE_BYTES: usize = 32 * 1024 * 1024;
pub(super) const MAX_PNG_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub(crate) struct Entry {
    pub path: PathBuf,
    pub opened: u64,
    /// 仅用于进程内保存失效通知，不改变“最近打开”的排序时间。
    pub revision: u64,
}

#[derive(Clone)]
pub(crate) struct FavoriteEntry {
    pub path: PathBuf,
    pub directory: bool,
    pub(in crate::ui) added: i64,
}

#[derive(Clone, Default)]
pub(crate) struct Snapshot {
    pub folders: Vec<Entry>,
    pub recent: Vec<Entry>,
    pub favorites: Vec<FavoriteEntry>,
    pub order: Arc<TreeOrder>,
    pub(in crate::ui) catalog: Catalog,
    home_order_opened: Option<u64>,
}

impl Snapshot {
    pub(in crate::ui) fn is_favorite(&self, path: &Path) -> bool {
        let path = record_path(path);
        self.favorites.iter().any(|entry| !entry.directory && entry.path == path.as_ref())
    }

    pub(in crate::ui) fn is_folder_favorite(&self, path: &Path) -> bool {
        let path = record_path(path);
        self.favorites.iter().any(|entry| entry.directory && entry.path == path.as_ref())
    }

    pub(in crate::ui) fn home_entries(&self) -> Vec<(&Entry, bool)> {
        let mut entries: Vec<_> = self.folders.iter().map(|entry| (entry, true))
            .chain(self.recent.iter().map(|entry| (entry, false))).collect();
        entries.sort_by(|(a, _), (b, _)| b.opened.cmp(&a.opened).then_with(|| a.path.cmp(&b.path)));
        // 拖拽后的打开记录先按时间排列，剩余项目沿用拖拽后的相对顺序。
        let manual_start = self.home_order_opened.map_or(0, |opened| {
            entries.partition_point(|(entry, _)| entry.opened > opened)
        });
        self.order.sort(Path::new(""), &mut entries[manual_start..], |(entry, _)| &entry.path);
        entries
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ReadingPosition {
    pub byte: u64,
    pub fraction: f32,
}

pub(crate) enum Change {
    Refresh,
    Opened(PathBuf, Option<String>),
    Saved(PathBuf, Option<String>),
    RememberPositions(Vec<(PathBuf, ReadingPosition)>),
    SetFavorite { path: PathBuf, favorite: bool },
    SetFolderFavorite { path: PathBuf, favorite: bool },
    AddFolder(PathBuf),
    Remove { path: PathBuf, folder: bool },
    ClearRecent,
    ClearFolders,
    Organize(Organize),
    Rename(Vec<(PathBuf, PathBuf)>),
    RemoveDeletedFavorites { target: PathBuf, complete: bool },
    Place { placement: crate::ui::tree_drag::Placement, path: PathBuf },
}

enum Request {
    Change(Change),
    ReadPosition(PathBuf, oneshot::Sender<Option<ReadingPosition>>),
}

pub(crate) struct Library {
    pub snapshot: Arc<Snapshot>,
    pub error: Option<UiMessage>,
    pub loaded: bool,
    pub generation: u64,
    pending: VecDeque<Request>,
    worker: Option<Task<()>>,
}

#[derive(Clone)]
struct SharedLibrary(Entity<Library>);
impl Global for SharedLibrary {}

pub(crate) fn shared(cx: &mut App) -> Entity<Library> {
    if let Some(shared) = cx.try_global::<SharedLibrary>() { return shared.0.clone(); }
    let library = cx.new(|cx| {
        let mut library = Library { snapshot: Arc::default(), error: None, loaded: false, generation: 0, pending: VecDeque::new(), worker: None };
        library.change(Change::Refresh, cx);
        library
    });
    cx.set_global(SharedLibrary(library.clone()));
    library
}

impl Library {
    pub(crate) fn is_busy(&self) -> bool { self.worker.is_some() || !self.pending.is_empty() }

    pub(crate) fn change(&mut self, change: Change, cx: &mut Context<Self>) {
        // 刷新是可合并的读请求；文件事件按发生顺序提交，避免晚到的读取覆盖新记录。
        if matches!(change, Change::Refresh) && self.pending.iter().any(|item| matches!(item, Request::Change(Change::Refresh))) { return; }
        self.enqueue(Request::Change(change), cx);
    }

    pub(crate) fn reading_position(&mut self, path: PathBuf, cx: &mut Context<Self>) -> oneshot::Receiver<Option<ReadingPosition>> {
        let (send, receive) = oneshot::channel();
        self.enqueue(Request::ReadPosition(path, send), cx);
        receive
    }

    fn enqueue(&mut self, request: Request, cx: &mut Context<Self>) {
        if self.pending.len() >= 256 {
            self.error = Some(UiMessage::new("home.queueFull"));
            cx.notify();
            return;
        }
        self.pending.push_back(request);
        if self.worker.is_some() { return; }
        self.worker = Some(cx.spawn(async move |this, cx| {
            loop {
                let request = this.update(cx, |library, _| library.pending.pop_front()).ok().flatten();
                let change = match request {
                    None => break,
                    Some(Request::Change(change)) => change,
                    Some(Request::ReadPosition(path, send)) => {
                        // 与关闭、清空和重命名共用队列。立即重开也能读到前一次提交。
                        let position = cx.background_executor().spawn(async move { read_position(&path) }).await
                            .unwrap_or_else(|error| {
                                crate::app_logger::warn("Home", &format!("读取文档阅读位置失败：{error}"));
                                None
                            });
                        let _ = send.send(position);
                        continue;
                    }
                };
                let saved = match &change { Change::Saved(path, _) => Some(record_path(path).into_owned()), _ => None };
                let result = cx.background_executor().spawn(async move { apply(change) }).await;
                if this.update(cx, |library, cx| {
                    library.loaded = true;
                    match result {
                        Ok((mut snapshot, warning)) => {
                            if snapshot.order == library.snapshot.order { snapshot.order = library.snapshot.order.clone(); }
                            for entry in &mut snapshot.recent {
                                entry.revision = if saved.as_ref() == Some(&entry.path) { library.generation.wrapping_add(1) }
                                    else { library.snapshot.recent.iter().find(|old| old.path == entry.path).map_or(0, |old| old.revision) };
                            }
                            library.snapshot = Arc::new(snapshot); library.error = warning;
                        }
                        Err(error) => {
                            crate::app_logger::warn("Home", &format!("主页记录保存或读取失败：{error}"));
                            library.error = Some(error.context("home.failed"));
                        },
                    }
                    library.generation = library.generation.wrapping_add(1);
                    cx.notify();
                }).is_err() { return; }
            }
            let _ = this.update(cx, |library, cx| { library.worker = None; cx.notify(); });
        }));
    }
}

fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis().min(i64::MAX as u128) as u64 }

pub(super) fn path_key(path: &Path) -> Result<String, String> { path_key_message(path).map_err(String::from) }

/// 文件会话使用 Windows 的扩展路径，历史导入和选择器也会给出普通绝对路径。
/// 这里只统一盘符和共享路径的前缀，不解析链接、不探测设备，WebDAV 仍使用虚拟根。
pub(in crate::ui) fn record_path(path: &Path) -> std::borrow::Cow<'_, Path> {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if path.is_absolute() && let Some(Component::Prefix(prefix)) = path.components().next()
            && matches!(prefix.kind(), Prefix::Disk(_) | Prefix::UNC(..))
            && !crate::webdav::is_remote(path)
            && !path.components().any(|part| part == Component::ParentDir)
            && let Some(text) = path.to_str()
        {
            let text = text.replace('/', r"\");
            return match prefix.kind() {
                Prefix::Disk(_) => PathBuf::from(format!(r"\\?\{text}")).into(),
                Prefix::UNC(..) => PathBuf::from(format!(r"\\?\UNC\{}", &text[2..])).into(),
                _ => unreachable!(),
            };
        }
    }
    path.into()
}

fn path_key_message(path: &Path) -> Result<String, UiMessage> {
    let normalized: PathBuf = path.components().collect();
    let identity = record_path(&normalized);
    checked_key(&identity)
}

fn order_key(path: &Path) -> Result<String, UiMessage> {
    // Path 的相等比较忽略尾分隔符；数据库键也必须使用相同形式，否则两条记录会共用 UI 标识。
    // 只做组件规范化，不访问磁盘，也不折叠可能跨符号链接的父目录。
    let normalized: PathBuf = path.components().collect();
    checked_key(&normalized)
}

fn checked_key(path: &Path) -> Result<String, UiMessage> {
    let path = path.to_str().ok_or(UiMessage::new("home.pathEncoding"))?;
    if path.len() > PATH_LIMIT { return Err(UiMessage::new("home.pathTooLong")); }
    Ok(path.to_owned())
}

fn move_entry(connection: &Connection, old: &str, new: &str, folder: bool) -> Result<(), UiMessage> {
    if old == new { return Ok(()); }
    connection.execute(
        "INSERT INTO entries(path,folder,opened,reading_byte,reading_fraction)
         SELECT ?2,folder,opened,reading_byte,reading_fraction FROM entries WHERE path=?1 AND folder=?3
         ON CONFLICT(path,folder) DO UPDATE SET opened=MAX(opened,excluded.opened),
             reading_byte=CASE WHEN reading_byte IS NULL OR (excluded.reading_byte IS NOT NULL AND excluded.opened>=opened)
                 THEN excluded.reading_byte ELSE reading_byte END,
             reading_fraction=CASE WHEN reading_fraction IS NULL OR (excluded.reading_fraction IS NOT NULL AND excluded.opened>=opened)
                 THEN excluded.reading_fraction ELSE reading_fraction END",
        params![old, new, folder],
    ).map_err(|e| e.to_string())?;
    if folder {
        connection.execute("INSERT INTO home_folders(path,group_id,archived,hidden)
            SELECT ?2,group_id,archived,hidden FROM home_folders WHERE path=?1
            ON CONFLICT(path) DO UPDATE SET group_id=COALESCE(excluded.group_id,group_id),
                archived=COALESCE(excluded.archived,archived)", params![old,new]).map_err(|e| e.to_string())?;
        connection.execute("DELETE FROM home_folders WHERE path=?1", [old]).map_err(|e| e.to_string())?;
    } else {
        connection.execute("INSERT OR REPLACE INTO home_titles(path,title) SELECT ?2,title FROM home_titles WHERE path=?1",
            params![old, new]).map_err(|e| e.to_string())?;
        connection.execute("DELETE FROM home_titles WHERE path=?1", [old]).map_err(|e| e.to_string())?;
    }
    connection.execute("DELETE FROM entries WHERE path=?1 AND folder=?2", params![old, folder]).map_err(|e| e.to_string())?;
    Ok(())
}

fn normalize_entries(connection: &Connection) -> Result<(), UiMessage> {
    let entries = {
        let mut query = connection.prepare("SELECT path,folder FROM entries").map_err(|e| e.to_string())?;
        query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)))
            .map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
    };
    for (old, folder) in entries {
        let key = path_key_message(Path::new(&old))?;
        move_entry(connection, &old, &key, folder)?;
    }
    // 收藏可能没有对应的最近记录，单独迁移并保留最近的排序位置。
    for entry in read_favorites(connection)? {
        let key = path_key_message(&entry.path)?;
        if entry.path == Path::new(&key) { continue; }
        let old = entry.path.to_string_lossy();
        connection.execute("INSERT INTO favorites(path,added,folder) VALUES(?1,?2,?3)
            ON CONFLICT(path) DO UPDATE SET added=excluded.added,folder=excluded.folder WHERE excluded.added>added",
            params![key,entry.added,entry.directory]).map_err(|e|e.to_string())?;
        connection.execute("DELETE FROM favorites WHERE path=?1",[old.as_ref()]).map_err(|e|e.to_string())?;
    }
    Ok(())
}

fn connect() -> Result<Connection, UiMessage> {
    let root = crate::settings::config_path().and_then(|p| p.parent().map(PathBuf::from)).ok_or(UiMessage::new("home.dataDirectory"))?;
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let path = root.join("document-library.sqlite3");
    let new = !path.exists();
    let connection = Connection::open(path).map_err(|e| e.to_string())?;
    connection.busy_timeout(Duration::from_secs(2)).map_err(|e| e.to_string())?;
    // 结构索引已经设置进程级 SQLite 堆上限；主页连接只使用很小的页缓存。
    connection.execute_batch("PRAGMA cache_size=-128; PRAGMA mmap_size=0; PRAGMA temp_store=FILE;").map_err(|e| e.to_string())?;
    if new { connection.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;").map_err(|e| e.to_string())?; }
    initialize(&connection)?;
    Ok(connection)
}

fn initialize(connection: &Connection) -> Result<(), UiMessage> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS entries (path TEXT NOT NULL, folder INTEGER NOT NULL, opened INTEGER NOT NULL, reading_byte INTEGER, reading_fraction REAL, PRIMARY KEY(path, folder));
         CREATE TABLE IF NOT EXISTS favorites (path TEXT PRIMARY KEY, added INTEGER NOT NULL, folder INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE IF NOT EXISTS thumbnails (path TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, png BLOB NOT NULL, touched INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS migrations (name TEXT PRIMARY KEY);
         CREATE TABLE IF NOT EXISTS tree_order (parent TEXT PRIMARY KEY, paths TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS home_titles (path TEXT PRIMARY KEY, title TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS home_groups (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE COLLATE NOCASE, rank INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS home_folders (path TEXT PRIMARY KEY, group_id INTEGER, archived INTEGER, hidden INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE IF NOT EXISTS home_order (id INTEGER PRIMARY KEY CHECK (id=1), opened INTEGER NOT NULL);"
    ).map_err(|e| e.to_string())?;
    Ok(())
}

fn upgrade_library(connection: &Connection) -> Result<(), UiMessage> {
    let missing_columns = |db: &Connection| -> Result<(bool, bool), UiMessage> {
        db.query_row("SELECT NOT EXISTS(SELECT 1 FROM pragma_table_info('favorites') WHERE name='folder'),
                             NOT EXISTS(SELECT 1 FROM pragma_table_info('entries') WHERE name='reading_byte')",
            [], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|error| error.to_string().into())
    };
    if missing_columns(connection)? != (false, false) {
        let transaction = Transaction::new_unchecked(connection, TransactionBehavior::Immediate).map_err(|error| error.to_string())?;
        let (favorite_kind, reading_position) = missing_columns(&transaction)?;
        if favorite_kind {
            transaction.execute("ALTER TABLE favorites ADD COLUMN folder INTEGER NOT NULL DEFAULT 0", [])
                .map_err(|error| error.to_string())?;
        }
        if reading_position {
            transaction.execute_batch("ALTER TABLE entries ADD COLUMN reading_byte INTEGER;
                                       ALTER TABLE entries ADD COLUMN reading_fraction REAL;")
                .map_err(|error| error.to_string())?;
        }
        transaction.commit().map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn read_position(path: &Path) -> Result<Option<ReadingPosition>, UiMessage> {
    connect()?.query_row(
        "SELECT reading_byte,reading_fraction FROM entries WHERE path=?1 AND folder=0
         AND reading_byte>=0 AND reading_fraction BETWEEN 0 AND 1",
        [path_key_message(path)?], |row| Ok(ReadingPosition { byte: row.get(0)?, fraction: row.get(1)? }),
    ).optional().map_err(|e| e.to_string().into())
}

fn read_entries(connection: &Connection, folder: bool) -> Result<Vec<Entry>, String> {
    // 归档仍保留在原记录中，不能被活跃文件夹的数量上限截断。
    let limit = if folder { -1 } else { RECENT_LIMIT as i64 };
    let mut query = connection.prepare("SELECT path, opened FROM entries WHERE folder=?1 ORDER BY opened DESC, path LIMIT ?2").map_err(|e| e.to_string())?;
    let entries = query.query_map(params![folder, limit], |row| {
        Ok(Entry { path: PathBuf::from(row.get::<_, String>(0)?), opened: row.get::<_, i64>(1)?.max(0) as u64, revision: 0 })
    }).map_err(|e| e.to_string())?;
    entries.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}

fn read_favorites(connection: &Connection) -> Result<Vec<FavoriteEntry>, UiMessage> {
    let mut query = connection.prepare("SELECT path, added, folder FROM favorites ORDER BY added DESC, path LIMIT ?1").map_err(|e| e.to_string())?;
    let entries = query.query_map([FAVORITE_LIMIT as i64], |row| {
        Ok(FavoriteEntry { path: PathBuf::from(row.get::<_, String>(0)?), added: row.get(1)?, directory: row.get(2)? })
    }).map_err(|e| e.to_string())?;
    Ok(entries.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?)
}

fn set_favorite(connection: &Connection, path: &Path, folder: bool, favorite: bool) -> Result<(), UiMessage> {
    let key = path_key_message(path)?;
    if favorite {
        let count: i64 = connection.query_row("SELECT count(*) FROM favorites WHERE path<>?1", [&key], |row| row.get(0))
            .map_err(|error| error.to_string())?;
        if count >= FAVORITE_LIMIT as i64 {
            return Err(UiMessage::new("home.favoriteLimit").arg("count", FAVORITE_LIMIT));
        }
        // 一个路径只指向一种项目。显式收藏可替换外部文件变化留下的同路径旧类型。
        connection.execute(
            "INSERT INTO favorites(path,added,folder) VALUES (?1,?2,?3)
             ON CONFLICT(path) DO UPDATE SET added=excluded.added,folder=excluded.folder WHERE folder<>excluded.folder",
            params![key, catalog::next_favorite(connection)?, folder],
        ).map_err(|error| error.to_string())?;
    } else {
        connection.execute("DELETE FROM favorites WHERE path=?1 AND folder=?2", params![key, folder])
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn read_snapshot(connection: &Connection) -> Result<Snapshot, UiMessage> {
    let home_order_opened: Option<i64> = connection.query_row("SELECT opened FROM home_order WHERE id=1", [], |row| row.get(0))
        .optional().map_err(|e| e.to_string())?;
    let remote = crate::webdav::workspaces();
    let visible = |p: &Path| !crate::webdav::is_remote(p) || remote.iter().any(|(root, _)| p.starts_with(root));
    let mut folders = read_entries(connection, true)?;
    folders.retain(|entry| visible(&entry.path));
    let mut catalog = Catalog::read(connection)?;
    let missing: Vec<_> = remote.iter().filter(|(root, _)| !catalog.hidden.contains(root) && !folders.iter().any(|e| e.path == *root))
        .map(|(root, _)| Entry { path: root.clone(), opened: 0, revision: 0 }).collect();
    folders.splice(..0, missing);
    catalog.roots.extend(folders.iter().map(|entry| entry.path.clone()));
    Ok(Snapshot {
        folders, catalog,
        recent: read_entries(connection, false)?.into_iter().filter(|e| visible(&e.path)).collect(),
        favorites: read_favorites(connection)?.into_iter().filter(|e| visible(&e.path)).collect(),
        order: Arc::new(order::read(connection)?),
        home_order_opened: home_order_opened.map(|opened| opened.max(0) as u64),
    })
}

fn next_opened(connection: &Connection) -> Result<i64, UiMessage> {
    let (latest, baseline): (i64, Option<i64>) = connection.query_row(
        "SELECT COALESCE(MAX(opened), 0), (SELECT opened FROM home_order WHERE id=1) FROM entries",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(|e| e.to_string())?;
    if baseline.is_none() {
        // 旧版手动顺序以本次打开之前的记录为基准。
        connection.execute(
            "INSERT INTO home_order(id,opened) SELECT 1,?1 WHERE EXISTS(SELECT 1 FROM tree_order WHERE parent='')",
            [latest],
        ).map_err(|e| e.to_string())?;
    }
    Ok((now() as i64).max(latest.max(baseline.unwrap_or(0)).saturating_add(1)))
}

fn import_legacy_recent(connection: &Connection) -> Result<(), String> {
    let imported = connection.query_row("SELECT 1 FROM migrations WHERE name='legacy-recent-v1'", [], |_| Ok(())).optional().map_err(|e|e.to_string())?.is_some();
    if imported { return Ok(()); }
    let root = crate::settings::config_path().and_then(|p|p.parent().map(PathBuf::from)).ok_or("无法确定旧记录目录")?;
    let config = match crate::legacy_records::read_config(&root) {
        Ok(config) => config,
        Err(error) => {
            // 与旧工作区共用一个配置；本次跳过并留待重试，主页仍可正常使用。
            crate::app_logger::warn("legacy-recent", &error);
            return Ok(());
        }
    };
    if let Some(entries) = config["recent"]["entries"].as_array() {
        let mut entries: Vec<_> = entries.iter().collect();
        entries.sort_by_key(|entry|std::cmp::Reverse(entry["opened_at"].as_u64().unwrap_or(0)));
        let mut counts = [0usize;2];
        let mut seen = std::collections::HashSet::new();
        for entry in entries {
            let folder = match entry["entry_type"].as_str() {Some("file")=>false,Some("folder")=>true,_=>continue};
            let index = usize::from(folder);
            if counts[index] >= if folder {FOLDER_LIMIT} else {RECENT_LIMIT} {continue;}
            let Some(path) = crate::legacy_records::absolute_path(&entry["path"]) else {continue;};
            if !seen.insert((path.clone(),folder)) {continue;}
            counts[index] += 1;
            // 原版 opened_at 是秒；主页使用毫秒。已有原生记录保留自己的顺序。
            let opened = entry["opened_at"].as_u64().unwrap_or(0).saturating_mul(1000).min(i64::MAX as u64) as i64;
            connection.execute("INSERT OR IGNORE INTO entries(path,folder,opened) VALUES (?1,?2,?3)",params![path_key(&path)?,folder,opened]).map_err(|e|e.to_string())?;
        }
        for (folder,limit) in [(false,RECENT_LIMIT),(true,FOLDER_LIMIT)] {
            connection.execute("DELETE FROM entries WHERE folder=?1 AND (folder=0 OR path NOT IN (SELECT path FROM home_folders WHERE archived IS NOT NULL)) AND path NOT IN (SELECT path FROM entries WHERE folder=?1 AND (folder=0 OR path NOT IN (SELECT path FROM home_folders WHERE archived IS NOT NULL)) ORDER BY opened DESC,path LIMIT ?2)",params![folder,limit as i64]).map_err(|e|e.to_string())?;
        }
    }
    connection.execute("INSERT INTO migrations(name) VALUES ('legacy-recent-v1')",[]).map_err(|e|e.to_string())?;
    Ok(())
}

fn apply(change: Change) -> Result<(Snapshot, Option<UiMessage>), UiMessage> {
    let mut connection = connect()?;
    apply_with_connection(&mut connection, change)
}

fn apply_with_connection(connection: &mut Connection, change: Change) -> Result<(Snapshot, Option<UiMessage>), UiMessage> {
    upgrade_library(connection)?;
    let mut transaction = connection.transaction().map_err(|e| e.to_string())?;
    // 升级兼容失败只回滚导入，不阻止正常打开、保存或清除原生记录。
    let warning = if matches!(&change, Change::Refresh) {
        let migration = (|| -> Result<(),String> {
            let savepoint = transaction.savepoint().map_err(|e|e.to_string())?;
            import_legacy_recent(&savepoint)?;
            savepoint.commit().map_err(|e|e.to_string())
        })();
        migration.err().map(|error| UiMessage::raw(error).context("home.legacyFailed"))
    } else {None};
    let result = (|| -> Result<(), UiMessage> {
        match change {
            Change::Refresh => normalize_entries(&transaction)?,
            Change::RememberPositions(positions) => {
                let mut update = transaction.prepare(
                    "UPDATE entries SET reading_byte=?2,reading_fraction=?3 WHERE path=?1 AND folder=0"
                ).map_err(|e| e.to_string())?;
                for (path, position) in positions {
                    let key = match path_key_message(&path) {
                        Ok(key) => key,
                        Err(error) => {
                            crate::app_logger::warn("Home", &format!("此路径无法保存阅读位置：{error}"));
                            continue;
                        }
                    };
                    update.execute(params![key, position.byte, position.fraction])
                        .map_err(|e| e.to_string())?;
                }
            },
            Change::Opened(path, heading) => {
                let key = path_key_message(&path)?;
                let opened = next_opened(&transaction)?;
                transaction.execute("INSERT INTO entries(path,folder,opened) VALUES (?1,0,?2) ON CONFLICT(path,folder) DO UPDATE SET opened=excluded.opened", params![key, opened]).map_err(|e| e.to_string())?;
                if let Some(title) = heading { write_title(&transaction, &key, &title)?; }
                transaction.execute("DELETE FROM entries WHERE folder=0 AND path NOT IN (SELECT path FROM entries WHERE folder=0 ORDER BY opened DESC,path LIMIT ?1)", params![RECENT_LIMIT as i64]).map_err(|e| e.to_string())?;
            },
            Change::Saved(path, heading) => {
                let key = path_key_message(&path)?;
                transaction.execute("INSERT OR IGNORE INTO entries(path,folder,opened) VALUES (?1,0,?2)", params![key, now() as i64]).map_err(|e| e.to_string())?;
                transaction.execute("DELETE FROM thumbnails WHERE path=?1", params![key]).map_err(|e| e.to_string())?;
                if let Some(title) = heading { write_title(&transaction, &key, &title)?; }
                transaction.execute("DELETE FROM entries WHERE folder=0 AND path NOT IN (SELECT path FROM entries WHERE folder=0 ORDER BY opened DESC,path LIMIT ?1)", params![RECENT_LIMIT as i64]).map_err(|e| e.to_string())?;
            },
            Change::SetFavorite { path, favorite } => set_favorite(&transaction, &path, false, favorite)?,
            Change::SetFolderFavorite { path, favorite } => set_favorite(&transaction, &path, true, favorite)?,
            Change::AddFolder(path) => {
                let key = path_key_message(&path)?;
                if catalog::archived(&transaction, &key)? { return Ok(()); }
                catalog::check_capacity(&transaction, &key)?;
                transaction.execute("UPDATE home_folders SET hidden=0 WHERE path=?1", [&key]).map_err(|e|e.to_string())?;
                let opened = next_opened(&transaction)?;
                transaction.execute("INSERT INTO entries(path,folder,opened) VALUES (?1,1,?2) ON CONFLICT(path,folder) DO UPDATE SET opened=excluded.opened", params![key, opened]).map_err(|e| e.to_string())?;
            },
            Change::Organize(edit) => catalog::apply(&transaction, edit)?,
            Change::Remove { path, folder } => {
                if folder { catalog::forget(&transaction,&path)?; }
                transaction.execute("DELETE FROM entries WHERE path=?1 AND folder=?2", params![path_key(&path)?, folder]).map_err(|e| e.to_string())?;
            },
            Change::ClearRecent => { transaction.execute("DELETE FROM entries WHERE folder=0", []).map_err(|e| e.to_string())?; },
            Change::ClearFolders => {
                let snapshot = read_snapshot(&transaction)?;
                for folder in &snapshot.folders {
                    if !snapshot.catalog.is_archived(&folder.path) { catalog::forget(&transaction, &folder.path)?; }
                }
                transaction.execute("DELETE FROM entries WHERE folder=1 AND path NOT IN (SELECT path FROM home_folders WHERE archived IS NOT NULL)", []).map_err(|e|e.to_string())?;
            },
            Change::Place { mut placement, path } => {
                if placement.parent.as_os_str().is_empty() {
                    let snapshot = read_snapshot(&transaction)?;
                    let entries = snapshot.home_entries();
                    if entries.iter().any(|(entry, _)| entry.path == path) {
                        let opened = entries.iter().map(|(entry, _)| entry.opened).max().unwrap_or(0);
                        placement.siblings = entries.into_iter().map(|(entry, _)| entry.path.clone()).collect();
                        order::place(&transaction, placement, path)?;
                        transaction.execute("INSERT INTO home_order(id,opened) VALUES (1,?1) ON CONFLICT(id) DO UPDATE SET opened=excluded.opened", [opened as i64])
                            .map_err(|e| e.to_string())?;
                    }
                } else {
                    order::place(&transaction, placement, path)?;
                }
            },
            Change::Rename(paths) => {
                order::rename(&transaction, &paths)?;
                let paths: Vec<_> = paths.iter().map(|(from, to)| (record_path(from), record_path(to))).collect();
                for folder in [false, true] {
                    let entries = read_entries(&transaction, folder)?;
                    for entry in entries {
                        if let Some(next) = paths.iter().find_map(|(old, new)| entry.path.strip_prefix(old).ok().map(|suffix| new.join(suffix))) {
                            let old = path_key(&entry.path)?;
                            let next = path_key(&next)?;
                            move_entry(&transaction, &old, &next, folder)?;
                        }
                    }
                }
                let mut moved_favorites = Vec::new();
                for entry in read_favorites(&transaction)? {
                    if let Some(next) = paths.iter().find_map(|(old, new)| entry.path.strip_prefix(old).ok().map(|suffix| new.join(suffix))) {
                        transaction.execute("DELETE FROM favorites WHERE path=?1", [path_key(&entry.path)?])
                            .map_err(|error| error.to_string())?;
                        moved_favorites.push((next, entry));
                    }
                }
                for (next, entry) in moved_favorites {
                    transaction.execute(
                        "INSERT INTO favorites(path,added,folder) VALUES (?1,?2,?3)
                         ON CONFLICT(path) DO UPDATE SET
                         added=CASE WHEN folder=excluded.folder THEN MAX(added,excluded.added) ELSE excluded.added END,
                         folder=excluded.folder",
                        params![path_key(&next)?, entry.added, entry.directory],
                    ).map_err(|error| error.to_string())?;
                }
            },
            Change::RemoveDeletedFavorites { target, complete } => {
                let target = record_path(&target);
                for entry in read_favorites(&transaction)? {
                    if entry.path.starts_with(&target) && (complete || std::fs::symlink_metadata(&entry.path)
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound))
                    {
                        transaction.execute("DELETE FROM favorites WHERE path=?1", [path_key(&entry.path)?])
                            .map_err(|error| error.to_string())?;
                    }
                }
            }
        }
        transaction.execute("DELETE FROM home_titles WHERE path NOT IN (SELECT path FROM entries WHERE folder=0)", []).map_err(|e| e.to_string())?;
        transaction.execute("DELETE FROM thumbnails WHERE path NOT IN (SELECT path FROM entries WHERE folder=0)", []).map_err(|e| e.to_string())?;
        Ok(())
    })();
    result?;
    let snapshot = read_snapshot(&transaction)?;
    transaction.commit().map_err(|e| e.to_string())?;
    connection.execute_batch("PRAGMA incremental_vacuum(64);").map_err(|e| e.to_string())?;
    Ok((snapshot, warning))
}

/// None 表示当前编辑窗口没有页首，保留旧标题。空字符串表示页首已没有标题。
pub(crate) fn heading(path: &Path, start: Option<&str>) -> Option<String> {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};
    let start = start?;
    if !path.extension().and_then(|s| s.to_str()).is_some_and(|s| s.eq_ignore_ascii_case("md") || s.eq_ignore_ascii_case("markdown")) {
        return Some(String::new());
    }
    let mut events = Parser::new(start.trim_start_matches('\u{feff}'));
    if !matches!(events.next(), Some(Event::Start(Tag::Heading { .. }))) { return Some(String::new()); }
    let mut title = String::new();
    for event in events {
        match event {
            Event::End(TagEnd::Heading(_)) => break,
            Event::Text(text) | Event::Code(text) => title.push_str(&text),
            Event::SoftBreak | Event::HardBreak => title.push(' '),
            _ => {}
        }
    }
    Some(title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(160).collect())
}

fn write_title(db: &Connection, key: &str, title: &str) -> Result<(), String> {
    if title.is_empty() {
        db.execute("DELETE FROM home_titles WHERE path=?1", [key])
    } else {
        db.execute("INSERT INTO home_titles(path,title) SELECT ?1,?2 WHERE EXISTS
            (SELECT 1 FROM entries WHERE path=?1 AND folder=0)
            ON CONFLICT(path) DO UPDATE SET title=excluded.title WHERE title<>excluded.title",
            params![key, title])
    }.map_err(|e| e.to_string())?;
    Ok(())
}

/// 只接受仍属于当前预览的标题，不能让旧任务在保存或清空后写回。
pub(super) fn remember_preview_title(path: &Path, fingerprint: &str, title: &str) -> Result<(), String> {
    let mut db = connect()?;
    let transaction = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let key = path_key(path)?;
    if transaction.query_row("SELECT EXISTS(SELECT 1 FROM thumbnails WHERE path=?1 AND fingerprint=?2)",
        params![key, fingerprint], |row| row.get::<_,bool>(0)).map_err(|e| e.to_string())? {
        write_title(&transaction, &key, title)?;
    }
    transaction.commit().map_err(|e| e.to_string())
}

pub(super) fn cached_thumbnail(path: &Path, fingerprint: &str) -> Result<Option<Vec<u8>>, String> {
    let connection = connect()?;
    let key = path_key(path)?;
    let png = connection.query_row("SELECT png FROM thumbnails WHERE path=?1 AND fingerprint=?2 AND length(png)<=?3", params![key, fingerprint, MAX_PNG_BYTES as i64], |row| row.get(0)).optional().map_err(|e| e.to_string())?;
    if png.is_some() { connection.execute("UPDATE thumbnails SET touched=?2 WHERE path=?1", params![key, now() as i64]).map_err(|e| e.to_string())?; }
    Ok(png)
}

pub(super) fn store_thumbnail(path: &Path, fingerprint: &str, png: &[u8]) -> Result<(), String> {
    if png.len() > MAX_PNG_BYTES { return Err(UiMessage::new("home.thumbnailBudget").to_string()); }
    let mut connection = connect()?;
    let transaction = connection.transaction().map_err(|e| e.to_string())?;
    let key = path_key(path)?;
    // 清除记录后，晚到的预览任务不得把对应内容重新写回缓存。
    transaction.execute("INSERT INTO thumbnails(path,fingerprint,png,touched) SELECT ?1,?2,?3,?4 WHERE EXISTS(SELECT 1 FROM entries WHERE path=?1 AND folder=0) ON CONFLICT(path) DO UPDATE SET fingerprint=excluded.fingerprint,png=excluded.png,touched=excluded.touched", params![key, fingerprint, png, now() as i64]).map_err(|e| e.to_string())?;
    let sizes = {
        let mut query = transaction.prepare("SELECT path,length(png) FROM thumbnails ORDER BY touched DESC,path").map_err(|e| e.to_string())?;
        query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))).map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
    };
    let mut total = 0usize;
    for (index, (path, bytes)) in sizes.into_iter().enumerate() {
        total = total.saturating_add(bytes.max(0) as usize);
        if total > DISK_CACHE_BYTES || index >= RECENT_LIMIT {
            transaction.execute("DELETE FROM thumbnails WHERE path=?1", params![path]).map_err(|e| e.to_string())?;
        }
    }
    transaction.commit().map_err(|e| e.to_string())?;
    connection.execute_batch("PRAGMA incremental_vacuum(64);").map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database() -> Connection {
        let connection = Connection::open_in_memory().expect("open test database");
        initialize(&connection).expect("initialize test database");
        connection
    }

    fn change(connection: &mut Connection, change: Change) -> Snapshot {
        apply_with_connection(connection, change).expect("apply library change").0
    }

    #[test]
    fn heading_cache_follows_loaded_text_rename_save_and_clear_without_reading_documents() {
        let mut db = database();
        let path = PathBuf::from("notes/a.md");
        let target = PathBuf::from("notes/b.md");
        let heading_text = heading(&path, Some("# A **different**  标题\n正文"));
        assert_eq!(heading_text.as_deref(), Some("A different 标题"));
        change(&mut db, Change::Opened(path.clone(), heading_text));
        let snapshot = change(&mut db, Change::Opened(path.clone(), None));
        assert_eq!(snapshot.catalog.titles[&path], "A different 标题");
        let moved = change(&mut db, Change::Rename(vec![(path.clone(), target.clone())]));
        assert_eq!(moved.catalog.titles[&target], "A different 标题");
        assert!(!moved.catalog.titles.contains_key(&path));
        let no_title = change(&mut db, Change::Saved(target.clone(), heading(&target, Some("现在是正文"))));
        assert!(no_title.catalog.titles.is_empty());
        change(&mut db, Change::Saved(target.clone(), heading(&target, Some("# 新标题"))));
        change(&mut db, Change::ClearRecent);
        write_title(&db, &path_key(&target).unwrap(), "过期数据").unwrap();
        assert_eq!(db.query_row("SELECT count(*) FROM home_titles", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
    }

    #[test]
    fn favorites_survive_recent_clear_and_can_be_removed() {
        let mut connection = database();
        let path = PathBuf::from("notes/a.md");
        change(&mut connection, Change::Opened(path.clone(), None));
        let snapshot = change(&mut connection, Change::SetFavorite { path: path.clone(), favorite: true });
        assert!(snapshot.is_favorite(&path));

        let snapshot = change(&mut connection, Change::ClearRecent);
        assert!(snapshot.recent.is_empty());
        assert!(snapshot.is_favorite(&path));

        let snapshot = change(&mut connection, Change::SetFavorite { path: path.clone(), favorite: false });
        assert!(!snapshot.is_favorite(&path));
        assert!(snapshot.favorites.is_empty());
    }

    #[test]
    fn renaming_a_document_updates_its_favorite_path() {
        let mut connection = database();
        let old = PathBuf::from("notes/a.md");
        let new = PathBuf::from("notes/b.md");
        change(&mut connection, Change::Opened(old.clone(), None));
        change(&mut connection, Change::SetFavorite { path: old.clone(), favorite: true });

        let snapshot = change(&mut connection, Change::Rename(vec![(old.clone(), new.clone())]));

        assert!(!snapshot.is_favorite(&old));
        assert!(snapshot.is_favorite(&new));
        assert_eq!(snapshot.favorites.len(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn opening_a_legacy_archive_cannot_create_an_unarchived_windows_alias() {
        let mut db = database();
        let plain = r"C:\Docs\notes";
        let extended = r"\\?\C:\Docs\notes";
        let path = Path::new(plain).join("README.md");
        let alias = Path::new(extended).join("README.md");
        db.execute("INSERT INTO entries VALUES(?1,1,1,NULL,NULL)", [plain]).unwrap();
        db.execute("INSERT INTO entries VALUES(?1,0,2,51,0.3)", [path.to_str().unwrap()]).unwrap();
        db.execute("INSERT INTO entries VALUES(?1,0,4,NULL,NULL)", [alias.to_str().unwrap()]).unwrap();
        db.execute("INSERT INTO home_folders(path,archived) VALUES(?1,123)", [plain]).unwrap();
        db.execute("INSERT INTO favorites VALUES(?1,4,0)", [path.to_str().unwrap()]).unwrap();
        normalize_entries(&db).unwrap();
        normalize_entries(&db).unwrap();
        let snapshot = change(&mut db, Change::Opened(alias.clone(), None));
        assert_eq!(snapshot.recent.len(), 1);
        assert!(snapshot.catalog.is_archived(&snapshot.recent[0].path));
        assert!(snapshot.is_favorite(&path));
        assert!(snapshot.is_favorite(&alias));
        assert_eq!(snapshot.folders[0].path, Path::new(extended));
        assert_eq!(db.query_row("SELECT reading_byte FROM entries WHERE folder=0", [], |r|r.get::<_,i64>(0)).unwrap(), 51);
        assert_eq!(path_key(Path::new(r"\\host\share\notes")).unwrap(),r"\\?\UNC\host\share\notes");
        assert_eq!(super::super::views::display_path(&alias), path.to_str().unwrap());
        let snapshot = change(&mut db, Change::Rename(vec![(PathBuf::from(plain), r"C:\Docs\books".into())]));
        assert!(snapshot.catalog.is_archived(&snapshot.recent[0].path));
        assert!(snapshot.is_favorite(Path::new(r"C:\Docs\books\README.md")));
    }

    #[test]
    fn upgrade_keeps_history_positions_and_old_favorites() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE entries(path TEXT NOT NULL, folder INTEGER NOT NULL, opened INTEGER NOT NULL, PRIMARY KEY(path,folder));
            CREATE TABLE favorites(path TEXT PRIMARY KEY, added INTEGER NOT NULL);
            INSERT INTO entries VALUES('notes',1,123);
            INSERT INTO entries VALUES('draft.md',0,234);
            INSERT INTO favorites VALUES('draft.md',12);").unwrap();
        initialize(&db).unwrap();
        let snapshot = change(&mut db, Change::RememberPositions(vec![("draft.md".into(), ReadingPosition { byte: 73, fraction: 0.4 })]));
        assert!(snapshot.is_favorite(Path::new("draft.md")));
        assert_eq!(snapshot.recent[0].opened, 234);
        assert_eq!(snapshot.folders[0].opened, 123);
        assert!(snapshot.catalog.archives.is_empty());
        let position: i64 = db.query_row("SELECT reading_byte FROM entries WHERE folder=0", [], |row| row.get(0)).unwrap();
        assert_eq!(position, 73);
    }

    #[test]
    fn archive_respects_nested_roots_rename_and_separate_clear_actions() {
        let mut db = database();
        let root = PathBuf::from("studio");
        let child = root.join("child");
        let note = root.join("draft.md");
        let nested = child.join("draft.md");
        for folder in [&root, &child] { change(&mut db, Change::AddFolder(folder.clone())); }
        for path in [&note, &nested] { change(&mut db, Change::Opened(path.clone(), None)); }
        change(&mut db, Change::SetFavorite { path: note.clone(), favorite: true });
        change(&mut db, Change::SetFolderFavorite { path: root.clone(), favorite: true });
        let snapshot = change(&mut db, Change::Organize(Organize::Group { id: None, name: "设计".into(), assign: Some(root.clone()) }));
        let id = snapshot.catalog.groups[0].0;
        assert_eq!(snapshot.catalog.members[&root], id);
        let snapshot = change(&mut db, Change::Organize(Organize::Archive(root.clone(), true)));
        assert!(snapshot.catalog.is_archived(&note));
        assert!(!snapshot.catalog.is_archived(&nested));
        let opened = snapshot.folders.iter().find(|e| e.path == root).unwrap().opened;
        let snapshot = change(&mut db, Change::AddFolder(root.clone()));
        assert!(snapshot.catalog.is_archived(&root));
        assert_eq!(opened, snapshot.folders.iter().find(|e| e.path == root).unwrap().opened);
        let moved = PathBuf::from("moved");
        change(&mut db, Change::Rename(vec![(root, moved.clone())]));
        let snapshot = change(&mut db, Change::ClearFolders);
        assert_eq!(snapshot.folders.len(), 1);
        assert_eq!(snapshot.recent.len(), 2);
        assert!(snapshot.catalog.is_archived(&moved));
        assert!(snapshot.is_folder_favorite(&moved));
        assert!(snapshot.is_favorite(&moved.join("draft.md")));
        assert_eq!(snapshot.catalog.group_name(&moved), Some("设计"));
        change(&mut db, Change::Organize(Organize::DeleteGroup(id)));
        let snapshot = change(&mut db, Change::Organize(Organize::Archive(moved.clone(), false)));
        assert_eq!(snapshot.catalog.group_name(&moved), None);
        assert!(!snapshot.catalog.is_archived(&moved));
        let snapshot = change(&mut db, Change::ClearRecent);
        assert_eq!(snapshot.folders.len(), 1);
        assert_eq!(snapshot.favorites.len(), 2);
        assert!(snapshot.recent.is_empty());
    }

    #[test]
    fn full_folder_list_never_evicts_archives_or_active_entries() {
        let mut db = database();
        let path = PathBuf::from("archived");
        change(&mut db, Change::AddFolder(path.clone()));
        change(&mut db, Change::Organize(Organize::Archive(path.clone(), true)));
        for i in 0..FOLDER_LIMIT { change(&mut db, Change::AddFolder(format!("folder-{i}").into())); }
        assert!(apply_with_connection(&mut db, Change::Organize(Organize::Archive(path.clone(), false))).is_err());
        let snapshot = read_snapshot(&db).unwrap();
        assert_eq!(snapshot.folders.len(), FOLDER_LIMIT + 1);
        assert!(snapshot.catalog.is_archived(&path));
        change(&mut db, Change::Remove { path: "folder-0".into(), folder: true });
        let snapshot = change(&mut db, Change::Organize(Organize::Archive(path.clone(), false)));
        assert_eq!(snapshot.folders.len(), FOLDER_LIMIT);
        assert!(!snapshot.catalog.is_archived(&path));
    }

    #[test]
    fn favorites_keep_their_own_order_after_drop_open_and_top() {
        use crate::ui::home::{Home, views::{Page, Projection}};
        let mut db = database();
        let a = PathBuf::from("file.md");
        let b = PathBuf::from("folder");
        change(&mut db, Change::SetFolderFavorite { path: b.clone(), favorite: true });
        let snapshot = change(&mut db, Change::SetFavorite { path: a.clone(), favorite: true });
        let mut projection = Projection::default();
        projection.section = Page::Favorites;
        let grid = projection.project(&snapshot);
        assert_eq!(grid[0].entry.path, a);
        let mut drag = crate::ui::tree_drag::TreeDrag::default();
        drag.begin(&grid[0].drag(), Home::drag_rows(&grid), 0, false);
        assert!(drag.reorder_at(1, true, false));
        let placement = drag.placement().unwrap();
        assert_eq!(placement.after, Some(b.clone()));
        change(&mut db, Change::Organize(Organize::Favorite { path: a.clone(), before: placement.before, after: placement.after }));
        let snapshot = change(&mut db, Change::Opened(a.clone(), None));
        assert_eq!(snapshot.favorites[0].path, b);
        let snapshot = change(&mut db, Change::Organize(Organize::Favorite { path: a.clone(), before: None, after: None }));
        assert_eq!(snapshot.favorites[0].path, a);
        assert_eq!(snapshot.recent[0].path, a);
    }

    #[test]
    fn folder_history_ignores_manual_order_and_favorites_but_tracks_reopening() {
        use super::super::history::recent_folders;
        let mut db = database();
        let old = PathBuf::from("old");
        let new = PathBuf::from("new");
        change(&mut db, Change::AddFolder(old.clone()));
        change(&mut db, Change::AddFolder(new.clone()));
        change(&mut db, Change::SetFolderFavorite { path: old.clone(), favorite: true });
        let placement = crate::ui::tree_drag::Placement {
            root: PathBuf::new(), parent: PathBuf::new(), before: Some(new.clone()), after: None, siblings: vec![],
        };
        let snapshot = change(&mut db, Change::Place { placement, path: old.clone() });
        assert_eq!(snapshot.home_entries()[0].0.path, old);
        assert_eq!(snapshot.favorites[0].path, old);
        assert_eq!(recent_folders(&snapshot)[0].path, new);
        let snapshot = change(&mut db, Change::AddFolder(old.clone()));
        assert_eq!(recent_folders(&snapshot)[0].path, old);
        let snapshot = change(&mut db, Change::Remove { path: old.clone(), folder: true });
        assert_eq!(recent_folders(&snapshot).len(), 1);
        assert!(snapshot.is_folder_favorite(&old));
    }

    #[test]
    fn groups_rename_reorder_and_reject_duplicates() {
        let mut db = database();
        let group = |id, name: &str| Change::Organize(Organize::Group { id, name: name.to_owned(), assign: None });
        change(&mut db, group(None, "Team"));
        let snapshot = change(&mut db, group(None, "Personal"));
        let id = snapshot.catalog.groups[1].0;
        assert!(apply_with_connection(&mut db, group(Some(id), " team ")).is_err());
        change(&mut db, group(Some(id), "Writing"));
        let snapshot = change(&mut db, Change::Organize(Organize::ShiftGroup(id, true)));
        assert_eq!(snapshot.catalog.groups, [(id, "Writing".into()), (1, "Team".into())]);
    }
}
