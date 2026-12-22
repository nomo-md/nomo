//! 仅“全部”无搜索词时显示分区。标题占一行，但不参与方向键选择。
use super::{Item, Scope};

pub(super) const MAX_LINES: usize = 10;

#[derive(Default)]
pub(super) struct Overview {
    headers: Vec<(usize, Scope)>,
}

#[derive(Debug, PartialEq)]
pub(super) enum Line {
    Header(Scope),
    Entry(usize),
}

impl Overview {
    pub(super) fn build(items: &[Item], rows: &mut Vec<usize>) -> Self {
        let sections: Vec<_> = rows.chunk_by(|a, b| items[*a].scope == items[*b].scope)
            .collect();
        // 给每个分区留出位置，剩余空间优先留给最近文档。
        let mut remaining = MAX_LINES.saturating_sub(sections.len());
        let mut limits = vec![0; sections.len()];
        while remaining > 0 {
            let before = remaining;
            for scope in [Scope::Recent, Scope::Favorites, Scope::Folders] {
                if remaining == 0 { break; }
                if let Some(i) = sections.iter().position(|s| items[s[0]].scope == scope)
                    && limits[i] < sections[i].len()
                {
                    limits[i] += 1;
                    remaining -= 1;
                }
            }
            if before == remaining { break; }
        }
        let mut overview = Self::default();
        let mut visible = Vec::with_capacity(MAX_LINES);
        for (section, count) in sections.into_iter().zip(limits) {
            if count == 0 { continue; }
            let line = visible.len() + overview.headers.len();
            overview.headers.push((line, items[section[0]].scope));
            visible.extend_from_slice(&section[..count]);
        }
        *rows = visible;
        overview
    }

    pub(super) fn len(&self, rows: usize) -> usize {
        rows + self.headers.len()
    }

    pub(super) fn line(&self, row: usize) -> usize {
        let mut line = row;
        for &(header, _) in &self.headers {
            if header > line { break; }
            line += 1;
        }
        line
    }

    pub(super) fn at(&self, line: usize) -> Line {
        let preceding = self.headers.partition_point(|&(header, _)| header < line);
        match self.headers.get(preceding) {
            Some(&(header, scope)) if header == line => Line::Header(scope),
            _ => Line::Entry(line - preceding),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{model, Target};

    #[test]
    fn many_favorites_leave_space_for_folders_and_recent_documents() {
        let mut items = Vec::new();
        for scope in [Scope::Favorites, Scope::Folders, Scope::Recent] {
            for id in 0..20 {
                let path = std::path::PathBuf::from(format!("{scope:?}/{id}.md"));
                items.push(Item::new(scope, id.to_string(), String::new(), Target::File(path.clone()), path));
            }
        }
        let mut rows = model::filter(&items, Scope::All, "");
        let overview = Overview::build(&items, &mut rows);
        assert_eq!(overview.len(rows.len()), MAX_LINES);
        assert_eq!(rows, [0, 1, 20, 21, 40, 41, 42]);
        assert_eq!(overview.at(0), Line::Header(Scope::Favorites));
        for i in 0..rows.len() {
            assert_eq!(overview.at(overview.line(i)), Line::Entry(i));
        }
    }
}
