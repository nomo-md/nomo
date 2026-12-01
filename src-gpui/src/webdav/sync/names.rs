//! Align the spelling of paths on case-insensitive clients before matching file contents.
use super::*;
use unicode_normalization::UnicodeNormalization;

pub(in crate::webdav) fn folded(path: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        path.nfc().collect::<String>().to_lowercase()
    } else {
        path.to_owned()
    }
}

#[derive(Default)]
pub(super) struct Problems {
    paths: BTreeSet<String>,
    pub error: Option<io::Error>,
}
impl Problems {
    pub fn contains(&self, rel: &str) -> bool {
        if self.paths.is_empty() {
            return false;
        }
        let key = folded(rel);
        self.paths.contains(&key)
            || key
                .match_indices('/')
                .any(|(i, _)| self.paths.contains(&key[..i]))
    }
    pub fn affects_tree(&self, rel: &str) -> bool {
        if self.paths.is_empty() {
            return false;
        }
        let prefix = format!("{}/", folded(rel));
        self.contains(rel)
            || self
                .paths
                .range(prefix.clone()..)
                .next()
                .is_some_and(|p| p.starts_with(&prefix))
    }
    pub fn skip(&mut self, key: String, error: io::Error) {
        self.paths.insert(key);
        if self.error.is_none() || error.kind() == io::ErrorKind::ResourceBusy {
            self.error = Some(error);
        }
    }
    pub fn result(self) -> io::Result<()> {
        self.error.map_or(Ok(()), Err)
    }
}

#[derive(Default)]
struct Versions {
    local: Vec<String>,
    remote: Vec<String>,
    baseline: Vec<String>,
}

fn move_key<T>(map: &mut BTreeMap<String, T>, old: Option<&str>, new: &str) {
    if let Some(old) = old
        && old != new
        && let Some(value) = map.remove(old)
    {
        map.insert(new.to_owned(), value);
    }
}
fn leaf(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
fn child(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

// On a case-insensitive DAV server the destination of a spelling change may
// resolve to the source. Never overwrite it. Persist the intermediate name
// before the first MOVE so a restart can finish with both moves conditional.
struct CaseMove {
    source: String,
    target: String,
    stage: String,
    directory: bool,
}
impl CaseMove {
    fn finish(&self, s: &Session<'_>) -> io::Result<()> {
        let from = s.root.join(&self.source);
        let to = s.root.join(&self.target);
        let parent = from.parent().ok_or_else(|| invalid("无效的重命名记录"))?;
        if offline::relative(s.root, &from)? != self.source
            || offline::relative(s.root, &to)? != self.target
            || to.parent() != Some(parent)
            || folded(&self.source) != folded(&self.target)
            || !self.stage.starts_with(".nomo-upload-case-")
            || !super::super::valid_segment(&self.stage)
        {
            return Err(invalid("无效的重命名记录"));
        }
        let temp = parent.join(&self.stage);
        let entries = s.dav.list(parent, true)?;
        let aliases: Vec<_> = entries
            .iter()
            .filter(|e| folded(&e.name) == folded(leaf(&self.source)))
            .collect();
        let staged = entries.iter().find(|e| e.name == self.stage);
        let source_exists = aliases.len() == 1
            && aliases[0].name == leaf(&self.source)
            && aliases[0].directory == self.directory;
        let target_exists = aliases.len() == 1
            && aliases[0].name == leaf(&self.target)
            && aliases[0].directory == self.directory;
        match staged {
            None if target_exists => (),
            None if source_exists => {
                s.dav.transfer(&from, &temp, self.directory, false)?;
                s.dav.transfer(&temp, &to, self.directory, false)?;
            }
            Some(entry) if entry.directory == self.directory && aliases.is_empty() => {
                s.dav.transfer(&temp, &to, self.directory, false)?;
            }
            _ => {
                return Err(invalid(format!(
                    "云端重命名遇到同名项目，文件已保留：{}",
                    self.target
                )));
            }
        }
        s.db.execute(
            "DELETE FROM case_moves WHERE root=?1 AND source=?2",
            params![s.key, self.source],
        )
        .map_err(sql)?;
        Ok(())
    }
}
pub(super) fn resume_moves(s: &Session<'_>) -> io::Result<Problems> {
    let mut stmt =
        s.db.prepare(
            "SELECT source,target,stage,directory FROM case_moves WHERE root=?1 ORDER BY source",
        )
        .map_err(sql)?;
    let moves = stmt
        .query_map([&s.key], |r| {
            Ok(CaseMove {
                source: r.get(0)?,
                target: r.get(1)?,
                stage: r.get(2)?,
                directory: r.get(3)?,
            })
        })
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    drop(stmt);
    let mut problems = Problems::default();
    for movement in moves {
        if !problems.contains(&movement.source)
            && let Err(e) = movement.finish(s)
        {
            problems.skip(folded(&movement.source), e);
        }
    }
    Ok(problems)
}
fn rename_remote(s: &Session<'_>, source: String, target: &str, directory: bool) -> io::Result<()> {
    match s.dav.transfer(
        &s.root.join(&source),
        &s.root.join(target),
        directory,
        false,
    ) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        other => return other,
    }
    let nonce = tempfile::Builder::new()
        .prefix(".nomo-upload-case-")
        .rand_bytes(24)
        .tempfile()?;
    let stage = nonce
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let movement = CaseMove {
        source,
        target: target.to_owned(),
        stage,
        directory,
    };
    s.db.execute(
        "INSERT INTO case_moves VALUES(?1,?2,?3,?4,?5)",
        params![
            s.key,
            movement.source,
            movement.target,
            movement.stage,
            directory
        ],
    )
    .map_err(sql)?;
    movement.finish(s)
}
fn align_one(
    s: &Session<'_>,
    versions: &Versions,
    parent: &str,
    directory: bool,
) -> io::Result<String> {
    let local = versions.local.first().map(|s| leaf(s));
    let remote = versions.remote.first().map(|s| leaf(s));
    let base = versions.baseline.first().map(|s| leaf(s));
    let chosen = match (local, remote) {
        (Some(l), Some(r)) if l != r => {
            if Some(l) == base {
                r
            } else if Some(r) == base {
                l
            } else {
                return Err(invalid(format!("两边的名称不同，已保留：{l} / {r}")));
            }
        }
        _ => remote.or(local).or(base).unwrap(),
    };
    let target = child(parent, chosen);
    if let Some(l) = local.filter(|l| *l != chosen) {
        let _disk = offline::DISK.lock().unwrap();
        s.pin()?;
        let source = offline::physical(s.root, &s.root.join(child(parent, l)))?;
        let dest = offline::physical(s.root, &s.root.join(&target))?;
        crate::file_system::rename_no_replace(&source, &dest)?;
    }
    if let Some(r) = remote.filter(|r| *r != chosen) {
        s.pin()?;
        rename_remote(s, child(parent, r), &target, directory)?;
        request(s.root, None); // Refresh the saved server listing after changing a remote name.
    }
    if let Some(old) = versions.baseline.first().filter(|p| **p != target) {
        // Rename on disk/server precedes this atomic rekey. A restarted scan
        // can finish the rekey when both sides already use the new spelling.
        let tx = s.db.unchecked_transaction().map_err(sql)?;
        for stmt in [
            "UPDATE baseline SET rel=?3 WHERE root=?1 AND rel=?2",
            "UPDATE remote_checks SET rel=?3 WHERE root=?1 AND rel=?2",
            "UPDATE conflicts SET rel=?3 WHERE root=?1 AND rel=?2",
            "UPDATE conflicts SET copy=?3 WHERE root=?1 AND copy=?2",
        ] {
            tx.execute(stmt, params![s.key, old, target]).map_err(sql)?;
        }
        tx.execute(
            "UPDATE settings SET value=?2 WHERE key=?1 AND value=?3",
            params![format!("conflict:{}", s.key), target, old],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)?;
    }
    Ok(target)
}

pub(super) fn align(
    s: &Session<'_>,
    local: &mut BTreeMap<String, bool>,
    remote: &mut BTreeMap<String, Entry>,
    known: &mut BTreeMap<String, bool>,
    mut problems: Problems,
) -> Problems {
    // Most inventories contain only one spelling per path. Avoid allocating
    // three copies of every filename on the steady-state, once-a-minute scan.
    let mut seen = HashMap::new();
    let aliases = cfg!(any(windows, target_os = "macos"))
        && local
            .keys()
            .chain(remote.keys())
            .chain(known.keys())
            .any(|p| {
                seen.insert(folded(p), p)
                    .is_some_and(|previous| previous != p)
            });
    drop(seen);
    if !aliases {
        for (p, &dir) in local.iter() {
            if remote.get(p).is_some_and(|e| e.directory != dir)
                || known.get(p).is_some_and(|b| *b != dir)
            {
                problems.skip(folded(p), invalid(format!("文件和文件夹同名，已保留：{p}")));
            }
        }
        for (p, r) in remote.iter() {
            if known.get(p).is_some_and(|b| *b != r.directory) {
                problems.skip(folded(p), invalid(format!("文件和文件夹同名，已保留：{p}")));
            }
        }
        return problems;
    }
    let mut groups: BTreeMap<String, Versions> = BTreeMap::new();
    for path in local.keys() {
        groups
            .entry(folded(path))
            .or_default()
            .local
            .push(path.clone());
    }
    for path in remote.keys() {
        groups
            .entry(folded(path))
            .or_default()
            .remote
            .push(path.clone());
    }
    for path in known.keys() {
        groups
            .entry(folded(path))
            .or_default()
            .baseline
            .push(path.clone());
    }
    let mut parents = HashMap::<String, String>::new();
    for (key, v) in groups {
        if problems.contains(&key) {
            continue;
        }
        let l = v.local.first().map(String::as_str);
        let r = v.remote.first().map(String::as_str);
        let b = v.baseline.first().map(String::as_str);
        let kinds = [
            l.and_then(|p| local.get(p).copied()),
            r.and_then(|p| remote.get(p).map(|e| e.directory)),
            b.and_then(|p| known.get(p).copied()),
        ];
        if v.local.len() > 1
            || v.remote.len() > 1
            || v.baseline.len() > 1
            || (kinds.contains(&Some(true)) && kinds.contains(&Some(false)))
        {
            let e = invalid(format!(
                "路径名称或类型冲突，已保留：{}",
                r.or(l).or(b).unwrap()
            ));
            problems.skip(key, e);
            continue;
        }
        let directory = kinds.contains(&Some(true));
        let parent = key
            .rsplit_once('/')
            .and_then(|(p, _)| parents.get(p))
            .map(String::as_str)
            .unwrap_or("");
        match align_one(s, &v, parent, directory) {
            Ok(target) => {
                move_key(local, l, &target);
                move_key(remote, r, &target);
                move_key(known, b, &target);
                if directory {
                    parents.insert(key, target);
                }
            }
            Err(e) => problems.skip(key, e),
        }
    }
    problems
}

pub(super) fn check_pending(s: &Session<'_>, rel: &str) -> io::Result<()> {
    if !cfg!(any(windows, target_os = "macos")) {
        return Ok(());
    }
    let mut parent = String::new();
    let mut stmt =
        s.db.prepare("SELECT name FROM listing WHERE root=?1 AND parent=?2")
            .map_err(sql)?;
    for name in rel.split('/') {
        let key = folded(name);
        let rows = stmt
            .query_map(params![s.key, parent], |r| r.get::<_, String>(0))
            .map_err(sql)?;
        for row in rows {
            let other = row.map_err(sql)?;
            if other != name && folded(&other) == key {
                return Err(invalid(format!("路径名称冲突，已保留：{name} / {other}")));
            }
        }
        parent = child(&parent, name);
    }
    Ok(())
}
