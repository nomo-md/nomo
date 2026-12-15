//! 主页分类只改变本机索引。目录、同步配置和打开的会话不参与写入。
use super::*;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Default)]
pub(in crate::ui) struct Catalog {
    pub titles: HashMap<PathBuf, String>,
    pub groups: Vec<(i64, String)>,
    pub roots: HashSet<PathBuf>,
    pub members: HashMap<PathBuf, i64>,
    pub archives: HashMap<PathBuf, i64>,
    pub(super) hidden: HashSet<PathBuf>,
}

#[derive(Clone)]
pub(crate) enum Organize {
    Group { id: Option<i64>, name: String, assign: Option<PathBuf> },
    DeleteGroup(i64),
    ShiftGroup(i64, bool),
    Assign(PathBuf, Option<i64>),
    Archive(PathBuf, bool),
    Favorite { path: PathBuf, before: Option<PathBuf>, after: Option<PathBuf> },
}

impl Catalog {
    pub(super) fn read(db: &Connection) -> Result<Self, UiMessage> {
        let mut catalog = Self::default();
        let mut titles = db
            .prepare(
                "SELECT path,title FROM home_titles WHERE path IN
            (SELECT path FROM entries WHERE folder=0 ORDER BY opened DESC,path LIMIT ?1)",
            )
            .map_err(db_error)?;
        catalog.titles = titles
            .query_map([RECENT_LIMIT as i64], |row| {
                Ok((PathBuf::from(row.get::<_, String>(0)?), row.get::<_, String>(1)?))
            })
            .map_err(db_error)?
            .collect::<Result<_, _>>()
            .map_err(db_error)?;
        let mut query = db.prepare("SELECT id,name FROM home_groups ORDER BY rank,id").map_err(db_error)?;
        catalog.groups = query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_error)?;
        let mut query = db.prepare("SELECT path,group_id,archived,hidden FROM home_folders").map_err(db_error)?;
        let mut rows = query.query([]).map_err(db_error)?;
        while let Some(row) = rows.next().map_err(db_error)? {
            let path = PathBuf::from(row.get::<_, String>(0).map_err(db_error)?);
            if row.get::<_, bool>(3).map_err(db_error)? {
                catalog.hidden.insert(path);
                continue;
            }
            if let Some(group) = row.get(1).map_err(db_error)? {
                catalog.members.insert(path.clone(), group);
            }
            if let Some(time) = row.get(2).map_err(db_error)? {
                catalog.archives.insert(path, time);
            }
        }
        Ok(catalog)
    }

    /// 子工作区有自己的归档状态，父级归档不应该覆盖它。
    pub fn root<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        path.ancestors().find(|p| self.roots.contains(*p))
    }

    pub fn is_archived(&self, path: &Path) -> bool {
        self.root(path).is_some_and(|root| self.archives.contains_key(root))
    }

    pub fn group_name(&self, path: &Path) -> Option<&str> {
        let group = self.members.get(self.root(path)?)?;
        self.groups.iter().find(|(id, _)| id == group).map(|(_, name)| name.as_str())
    }
}

fn db_error(e: rusqlite::Error) -> UiMessage {
    e.to_string().into()
}

pub(super) fn next_favorite(db: &Connection) -> Result<i64, UiMessage> {
    let last: i64 =
        db.query_row("SELECT coalesce(max(added),0) FROM favorites", [], |row| row.get(0)).map_err(db_error)?;
    Ok((now() as i64).max(last.saturating_add(1)))
}

pub(super) fn archived(db: &Connection, key: &str) -> Result<bool, UiMessage> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM home_folders WHERE path=?1 AND archived IS NOT NULL)", [key], |row| {
        row.get(0)
    })
    .map_err(db_error)
}

pub(super) fn check_capacity(db: &Connection, key: &str) -> Result<(), UiMessage> {
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM entries WHERE folder=1 AND path<>?1 AND path NOT IN
        (SELECT path FROM home_folders WHERE archived IS NOT NULL)",
            [key],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    if count >= FOLDER_LIMIT as i64 {
        return Err(UiMessage::new("home.folderLimit").arg("count", FOLDER_LIMIT));
    }
    Ok(())
}

pub(super) fn forget(db: &Connection, path: &Path) -> Result<(), UiMessage> {
    let key = path_key_message(path)?;
    if crate::webdav::is_root(path) {
        // 配置中的根会自动加入主页。移除入口不删除连接。
        db.execute("INSERT OR REPLACE INTO home_folders(path,hidden) VALUES(?1,1)", [key]).map_err(db_error)?;
    } else {
        db.execute("DELETE FROM home_folders WHERE path=?1", [key]).map_err(db_error)?;
    }
    Ok(())
}

pub(super) fn apply(db: &Connection, edit: Organize) -> Result<(), UiMessage> {
    match edit {
        Organize::Group { id, name, assign } => {
            let name = name.trim();
            if name.is_empty()
                || name.chars().count() > 48
                || name.chars().any(char::is_control)
                || Catalog::read(db)?
                    .groups
                    .iter()
                    .any(|(other, existing)| Some(*other) != id && existing.to_lowercase() == name.to_lowercase())
            {
                return Err(UiMessage::new("home.invalidGroup"));
            }
            if let Some(id) = id {
                db.execute("UPDATE home_groups SET name=?1 WHERE id=?2", params![name, id]).map_err(db_error)?;
            } else {
                db.execute(
                    "INSERT INTO home_groups(name,rank) SELECT ?1,coalesce(max(rank),0)+1 FROM home_groups",
                    [name],
                )
                .map_err(db_error)?;
                if let Some(path) = assign {
                    // 从“移至分组”创建时在同一事务内完成归类。
                    apply(db, Organize::Assign(path, Some(db.last_insert_rowid())))?;
                }
            }
        }
        Organize::DeleteGroup(id) => {
            db.execute("UPDATE home_folders SET group_id=NULL WHERE group_id=?1", [id]).map_err(db_error)?;
            db.execute("DELETE FROM home_groups WHERE id=?1", [id]).map_err(db_error)?;
        }
        Organize::ShiftGroup(id, up) => {
            let mut groups = Catalog::read(db)?.groups;
            if let Some(i) = groups.iter().position(|(key, _)| *key == id) {
                let j = if up { i.saturating_sub(1) } else { (i + 1).min(groups.len() - 1) };
                groups.swap(i, j);
                for (index, (key, _)) in groups.iter().enumerate() {
                    db.execute("UPDATE home_groups SET rank=?2 WHERE id=?1", params![key, index as i64])
                        .map_err(db_error)?;
                }
            }
        }
        Organize::Assign(path, group) => {
            let key = path_key_message(&path)?;
            if let Some(id) = group
                && !db
                    .query_row("SELECT EXISTS(SELECT 1 FROM home_groups WHERE id=?1)", [id], |r| r.get::<_, bool>(0))
                    .map_err(db_error)?
            {
                return Err(UiMessage::new("home.invalidGroup"));
            }
            db.execute(
                "INSERT INTO home_folders(path,group_id) VALUES(?1,?2)
                ON CONFLICT(path) DO UPDATE SET group_id=excluded.group_id",
                params![key, group],
            )
            .map_err(db_error)?;
        }
        Organize::Archive(path, archive) => {
            let key = path_key_message(&path)?;
            if !archive {
                check_capacity(db, &key)?;
            }
            let time = archive.then(|| now() as i64);
            db.execute(
                "INSERT INTO home_folders(path,archived) VALUES(?1,?2)
                ON CONFLICT(path) DO UPDATE SET archived=excluded.archived",
                params![key, time],
            )
            .map_err(db_error)?;
        }
        Organize::Favorite { path, before, after } => {
            let mut favorites = read_favorites(db)?;
            let Some(i) = favorites.iter().position(|item| item.path == path) else { return Ok(()) };
            let entry = favorites.remove(i);
            let pos = |path: &PathBuf| favorites.iter().position(|item| &item.path == path);
            let dest =
                before.as_ref().and_then(pos).or_else(|| after.as_ref().and_then(pos).map(|i| i + 1)).unwrap_or(0);
            favorites.insert(dest, entry);
            let top = next_favorite(db)?;
            let mut update = db.prepare("UPDATE favorites SET added=?2 WHERE path=?1").map_err(db_error)?;
            for (i, entry) in favorites.iter().enumerate() {
                update.execute(params![path_key_message(&entry.path)?, top - i as i64]).map_err(db_error)?;
            }
        }
    }
    Ok(())
}
