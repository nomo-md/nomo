//! 自动列宽由当前可见内容和容器决定。旧宽度仅用于组字和连续删除的短暂显示。
use std::{ops::Range, sync::Arc, time::{Duration, Instant}};

/// 同一栏最近 64 张大表保留横向位置。各页共享一个标量，换页无需保留离屏布局。
#[derive(Default)]
pub(super) struct TableScrolls(std::cell::RefCell<std::collections::VecDeque<(u64, std::rc::Rc<std::cell::Cell<f32>>)>>);
impl TableScrolls {
    pub(super) fn offset(&self, start: u64) -> std::rc::Rc<std::cell::Cell<f32>> {
        let mut offsets = self.0.borrow_mut();
        let value = offsets.iter().position(|(anchor, _)| *anchor == start)
            .and_then(|i| offsets.remove(i)).map(|(_, value)| value).unwrap_or_default();
        if offsets.len() == 64 { offsets.pop_front(); }
        offsets.push_back((start, value.clone()));
        value
    }
    pub(super) fn rebase(&self, edits: &[super::protocol::SourceEdit]) {
        self.0.borrow_mut().retain_mut(|(anchor, _)| {
            if edits.iter().any(|e| e.from_byte <= *anchor && *anchor < e.to_byte) { return false; }
            let delta = edits.iter().take_while(|e| e.to_byte <= *anchor && e.from_byte < *anchor)
                .map(|e| e.inserted_text.len() as i128 - (e.to_byte - e.from_byte) as i128).sum::<i128>();
            *anchor = (*anchor as i128 + delta) as u64;
            true
        });
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct LayoutKey {
    pub columns: usize,
    pub available: f32,
    pub font_size: f32,
    pub zoom: f32,
    pub scale: f32,
    pub font_generation: u64,
    pub html_grid: Option<u64>,
}

struct MeasuredColumns {
    anchor: u64,
    source: Range<u64>,
    revision: u64,
    key: LayoutKey,
    widths: Arc<[f32]>,
    hold_until: Option<Instant>,
    used: bool,
}

// 一个编辑视图只有一处正在组字。临时宽度与稳定列宽分离，退格时不反复伸缩。
struct PreeditWidths {
    base: Arc<[f32]>,
    column: usize,
    display: Arc<[f32]>,
    exhausted: bool,
}

#[derive(Default)]
pub(crate) struct TableWidths {
    preedit: Option<PreeditWidths>,
    tables: Vec<MeasuredColumns>,
    edited: Option<Range<u64>>,
    deletion: bool,
    // 只缓存排版键和一个宽度。固定槽位覆盖碰撞项，不持有文字、布局或视图。
    intrinsic: Vec<Option<(u64, f32)>>,
}

impl TableWidths {
    pub fn measure(&mut self, key: u64, measure: impl FnOnce() -> f32) -> f32 {
        const SLOTS: usize = 512;
        if self.intrinsic.is_empty() { self.intrinsic.resize(SLOTS, None); }
        let slot = &mut self.intrinsic[key as usize % SLOTS];
        if let Some((stored, width)) = *slot && stored == key { return width; }
        let width = measure();
        *slot = Some((key, width));
        width
    }

    pub fn cached(&mut self, anchor: u64, key: LayoutKey, revision: u64, source: &Range<u64>, composition: Option<u64>) -> Option<Arc<[f32]>> {
        let index = self.tables.binary_search_by_key(&anchor, |t| t.anchor).ok()?;
        let table = &mut self.tables[index];
        if table.key != key { return None; }
        table.source = source.clone();
        let now = Instant::now();
        let composing = composition.is_some_and(|at| source.contains(&at));
        if self.edited.as_ref().is_some_and(|e| e.start <= source.end && source.start <= e.end) {
            table.hold_until = (self.deletion && !composing).then(|| now + Duration::from_millis(180));
        }
        if composing || table.hold_until.is_some_and(|until| until > now)
            || (table.hold_until.is_none() && table.revision == revision) {
            table.used = true;
            return Some(table.widths.clone());
        }
        None
    }

    pub fn record(&mut self, anchor: u64, key: LayoutKey, revision: u64, source: Range<u64>, widths: Vec<f32>) -> Arc<[f32]> {
        let index = self.tables.binary_search_by_key(&anchor, |t| t.anchor);
        if let Ok(i) = index && self.tables[i].key == key && *self.tables[i].widths == widths {
            let table = &mut self.tables[i];
            table.used = true;
            table.hold_until = None;
            table.source = source;
            table.revision = revision;
            return table.widths.clone();
        }
        let widths: Arc<[f32]> = widths.into();
        let table = MeasuredColumns { anchor, key, source, revision, widths: widths.clone(), hold_until: None, used: true };
        match index {
            Ok(i) => self.tables[i] = table,
            Err(i) => self.tables.insert(i, table),
        }
        widths
    }

    /// 仅当预编辑文字放不下时，按 6em 一档借用表格右侧空白，不挤占其他列。
    pub(crate) fn for_preedit(
        &mut self, base: Arc<[f32]>, column: usize, required: f32, available: f32, em: f32,
    ) -> Arc<[f32]> {
        let Some(&width) = base.get(column) else { return base };
        if let Some(held) = &self.preedit
            && held.column == column && Arc::ptr_eq(&held.base, &base)
            && (held.exhausted || required <= held.display[column])
        {
            return held.display.clone();
        }
        if required <= width { return base; }
        let spare = available - base.iter().sum::<f32>();
        if spare <= 0.005 { return base; }
        let step = 6.0 * em;
        let extra = ((required - width) / step).ceil() * step;
        let mut display = base.clone();
        Arc::make_mut(&mut display)[column] += extra.min(spare);
        self.preedit = Some(PreeditWidths { base, column, display: display.clone(), exhausted: extra >= spare });
        display
    }

    pub(super) fn end_preedit(&mut self) {
        self.preedit = None;
        // 取消组字也是删除事务。窗口尺寸改变后可能已按拼音重测，不能再延迟收窄。
        self.deletion = false;
    }

    pub fn reset(&mut self, anchor: u64) {
        if let Ok(i) = self.tables.binary_search_by_key(&anchor, |table| table.anchor) {
            self.tables.remove(i);
        }
    }

    pub fn contains(&self, at: u64) -> bool {
        self.tables.iter().any(|t| t.source.start <= at && at <= t.source.end)
    }

    pub fn finish_layout(&mut self) -> Option<Duration> {
        self.edited = None;
        self.tables.retain_mut(|table| std::mem::take(&mut table.used));
        if self.tables.is_empty() { self.intrinsic = Vec::new(); }
        if self.tables.len() < self.tables.capacity() / 4 { self.tables.shrink_to_fit(); }
        self.tables.iter().filter_map(|table| table.hold_until).min()
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    }

    pub fn estimated_bytes(&self) -> usize {
        self.tables.capacity() * std::mem::size_of::<MeasuredColumns>()
            + self.intrinsic.capacity() * std::mem::size_of::<Option<(u64, f32)>>()
            + self.preedit.as_ref().map_or(0, |p| std::mem::size_of_val(&*p.display) + 2 * std::mem::size_of::<usize>())
            + self.tables.iter().map(|t| std::mem::size_of_val(&*t.widths) + 2 * std::mem::size_of::<usize>()).sum::<usize>()
    }

    /// 表和补丁均按原文位置排序，线性移动仍存在的结构锚点，无需查看单元格文字。
    pub fn rebase(&mut self, edits: impl Iterator<Item = (u64, u64, u64)> + Clone) {
        if self.tables.is_empty() { return; }
        self.deletion = edits.clone().count() == 1 && edits.clone().any(|(from, to, inserted)| to > from && inserted == 0);
        let mut shift = 0i128;
        for (from, to, inserted) in edits.clone() {
            let start = (i128::from(from) + shift) as u64;
            let end = start + inserted;
            self.edited = Some(match self.edited.take() {
                Some(dirty) => dirty.start.min(start)..dirty.end.saturating_sub(to - from).saturating_add(inserted).max(end),
                None => start..end,
            });
            shift += i128::from(inserted) - i128::from(to - from);
        }
        let mut edits = edits.peekable();
        let mut shift = 0i128;
        self.tables.retain_mut(|table| {
            while let Some(&(from, to, inserted)) = edits.peek() {
                if to > table.anchor { break; }
                shift += i128::from(inserted) - i128::from(to - from);
                edits.next();
            }
            if edits.peek().is_some_and(|&(from, _, _)| from <= table.anchor) { return false; }
            table.anchor = (i128::from(table.anchor) + shift) as u64;
            true
        });
    }

    pub fn replace_window(&mut self, old: &super::parse::ParsedWindow, new: &super::parse::ParsedWindow) {
        if self.tables.is_empty() { return; }
        let base = old.identity.from_byte;
        if base != new.identity.from_byte {
            if old.identity.revision != new.identity.revision { self.tables.clear(); }
            self.tables.retain(|t| (new.identity.from_byte..new.identity.to_byte).contains(&t.anchor));
        } else if old.source != new.source {
            // 宿主撤销/重做交付的是新窗口；保留相同前后缀中的锚点。
            let (a, b) = (old.source.as_bytes(), new.source.as_bytes());
            let prefix = a.iter().zip(b).take_while(|(a,b)| a == b).count();
            let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(a,b)| a == b).count();
            self.rebase(std::iter::once((base + prefix as u64, base + (a.len() - suffix) as u64, (b.len() - prefix - suffix) as u64)));
            self.deletion = false;
        }
    }
}


#[derive(Clone, Copy, Default)]
struct Column {
    minimum: f32,
    preferred: f32,
    fixed: bool,
}

#[derive(Default)]
struct MeasuredColumn {
    natural: Option<f32>,
    fixed: Option<f32>,
}

/// 普通单元格边测边归入列，只给合并格额外记录跨度。测量结果不持有正文。
pub(crate) struct ColumnMeasures {
    columns: Vec<MeasuredColumn>,
    spans: Vec<(Range<usize>, f32)>,
}

/// 同一表格的各窗口从相同的有限样本分配列宽。
pub(crate) fn html_sample(source: &str) -> (Arc<[u16]>, Arc<[u32]>) {
    let lower = source.to_ascii_lowercase();
    let Some(end) = lower.rfind("</tr>") else { return (Arc::from([]), Arc::from([])); };
    let sample = format!("{}</tbody></table>", &source[..end+5]);
    let Some(table) = super::html_table::HtmlTable::parse(&sample, 0..sample.len()) else { return (Arc::from([]), Arc::from([])); };
    let mut widths = vec![0u16; table.columns];
    let mut fixed = vec![0u32; table.columns];
    for cell in table.cells {
        if cell.colspan == 1 {
            let n = cell.runs.iter().flat_map(|r| r.text.chars()).fold(0u16, |n, ch| n.saturating_add(if ch.is_ascii() { 1 } else { 2 }));
            widths[cell.column] = widths[cell.column].max(n);
        }
        for (i, w) in cell.widths.into_iter().enumerate() { fixed[cell.column + i] = fixed[cell.column+i].max(w); }
    }
    (widths.into(), fixed.into())
}

pub(crate) fn sample_widths(source: &str) -> Arc<[u16]> {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
    let mut widths = Vec::new();
    let mut column = 0;
    let mut units = 0u16;
    for event in Parser::new_ext(source, Options::ENABLE_TABLES) {
        match event {
            Event::Start(Tag::Table(align)) => widths.resize(align.len(), 0),
            Event::Start(Tag::TableRow | Tag::TableHead) => column = 0,
            Event::Start(Tag::TableCell) => units = 0,
            Event::Text(text) | Event::Code(text) => {
                for ch in text.chars() {
                    units = units.saturating_add(if ch.is_ascii() { 1 } else { 2 });
                }
            }
            Event::End(TagEnd::TableCell) => {
                if let Some(width) = widths.get_mut(column) { *width = units.max(*width); }
                column += 1;
            }
            Event::End(TagEnd::Table) => break,
            _ => {}
        }
    }
    widths.into()
}

impl ColumnMeasures {
    pub fn new(count: usize) -> Self {
        Self { columns: (0..count).map(|_| MeasuredColumn::default()).collect(), spans: Vec::new() }
    }

    pub fn cell(&mut self, column: usize, span: usize, natural: f32, fixed: impl Iterator<Item = f32>) {
        let end = column.saturating_add(span).min(self.columns.len());
        let Some(group) = self.columns.get_mut(column..end).filter(|g| !g.is_empty()) else { return };
        for (col, width) in group.iter_mut().zip(fixed) {
            if width.is_finite() && width > 0.0 {
                col.fixed = Some(col.fixed.unwrap_or(0.0).max(width));
            }
        }
        if group.len() == 1 {
            group[0].natural = Some(group[0].natural.unwrap_or(0.0).max(natural));
        } else {
            self.spans.push((column..end, natural));
        }
    }

    pub fn allocate(mut self, available: f32, em: f32, chrome: f32) -> Vec<f32> {
        let fit = |content: f32| ((content + chrome) * 100.0).ceil() / 100.0;
        let mut columns: Vec<_> = self.columns.into_iter().map(|col| {
            if let Some(width) = col.fixed {
                return Column { minimum: width, preferred: width, fixed: true };
            }
            let Some(natural) = col.natural else { return Column::default() };
            let content = if natural == 0.0 { em } else { natural };
            Column { minimum: fit(content.min(4.0 * em)), preferred: fit(content), fixed: false }
        }).collect();
        self.spans.sort_by_key(|(span, _)| (span.len(), span.start));
        for (span, natural) in &self.spans {
            let content = if *natural == 0.0 { em } else { *natural };
            let group = &mut columns[span.clone()];
            let missing = fit(content.min(4.0 * em)) - group.iter().map(|c| c.minimum).sum::<f32>();
            if missing > 0.0 && let Some(col) = group.iter_mut().rfind(|c| !c.fixed) {
                col.minimum += missing;
                col.preferred = col.preferred.max(col.minimum);
            }
        }
        // 合并标题用完整跨度排版。先满足独立单元格，只有整表有余量时才为标题扩宽。
        let mut widths = distribute(&columns, available);
        if widths.iter().sum::<f32>() >= available - 0.005 { return widths; }
        if !self.spans.is_empty() {
            for (col, &width) in columns.iter_mut().zip(&widths) {
                col.minimum = width;
                col.preferred = width;
            }
            for (span, natural) in self.spans {
                let group = &mut columns[span];
                let missing = fit(natural) - group.iter().map(|c| c.preferred).sum::<f32>();
                if missing > 0.0 && let Some(col) = group.iter_mut().rfind(|c| !c.fixed) {
                    col.preferred += missing;
                }
            }
            widths = distribute(&columns, available);
        }
        add_column_spacing(&columns, &mut widths, available, em);
        widths
    }
}

/// 先排内容与合并格，最后才分配留白，避免增加换行或横向滚动。
fn add_column_spacing(columns: &[Column], widths: &mut [f32], available: f32, em: f32) {
    let spare = available - widths.iter().sum::<f32>();
    if spare <= 0.0 { return; }

    // 短列期望达到 7em（含边框与内边距），其余列期望增加 2em。
    // 最多使用一半剩余空间。空间变小时按比例收回，不改变显式列宽。
    let extra = |col: &Column, width: f32| {
        if col.fixed || width <= 0.0 { 0.0 } else { (7.0 * em - width).max(2.0 * em) }
    };
    let wanted: f32 = columns.iter().zip(widths.iter()).map(|(col, &w)| extra(col, w)).sum();
    if wanted <= 0.0 { return; }
    let scale = (0.5 * spare / wanted).min(1.0);
    for (col, width) in columns.iter().zip(widths) {
        *width += extra(col, *width) * scale;
    }
}

/// 找到共同的长列宽度。已放得下的短列和显式定宽列只取自身需要的空间。
fn distribute(columns: &[Column], available: f32) -> Vec<f32> {
    let total = |preferred: bool| columns.iter().map(|c| if preferred { c.preferred } else { c.minimum }).sum::<f32>();
    if total(true) <= available { return columns.iter().map(|c| c.preferred).collect(); }
    if total(false) >= available { return columns.iter().map(|c| c.minimum).collect(); }

    // 所有弹性列在同一水位上增长。求解区间受正文宽度约束，不受超长内容长度影响。
    let mut low = 0.0_f64;
    let mut high = f64::from(available);
    for _ in 0..32 {
        let level = (low + high) * 0.5;
        let used: f64 = columns.iter().map(|c| level.clamp(c.minimum.into(), c.preferred.into())).sum();
        if used > f64::from(available) { high = level; } else { low = level; }
    }
    columns.iter().map(|c| (low as f32).clamp(c.minimum, c.preferred)).collect()
}


#[cfg(test)]
mod tests {
    use super::*;

    fn layout(natural: &[f32], available: f32) -> Vec<f32> {
        let mut table = ColumnMeasures::new(natural.len());
        for (i, &width) in natural.iter().enumerate() {
            table.cell(i, 1, width, std::iter::empty());
        }
        table.allocate(available, 14.0, 23.0)
    }

    #[test]
    fn preedit_only_grows_the_active_column_in_steps_and_never_forces_scroll() {
        let mut tables = TableWidths::default();
        let base: Arc<[f32]> = Arc::from([98.0; 3]);
        let mut preview = |needed| tables.for_preedit(base.clone(), 1, needed, 400.0, 14.0);
        assert!(Arc::ptr_eq(&preview(98.0), &base));
        let expanded = preview(99.0);
        assert_eq!(&*expanded, &[98.0, 182.0, 98.0]);
        assert!(Arc::ptr_eq(&expanded, &preview(170.0)));
        let capped = preview(190.0);
        assert_eq!(&*capped, &[98.0, 204.0, 98.0]);
        assert!(Arc::ptr_eq(&capped, &preview(500.0)));
        assert!(Arc::ptr_eq(&capped, &preview(60.0)));
        tables.end_preedit();
        assert!(Arc::ptr_eq(&base, &tables.for_preedit(base.clone(), 1, 130.0, 294.0, 14.0)));
        assert_eq!(&*base, &[98.0; 3]);
    }

    #[test]
    fn short_columns_get_a_soft_floor_and_longer_columns_keep_their_proportions() {
        assert_eq!(layout(&[0.0, 0.0], 800.0), vec![98.0; 2]);
        assert_eq!(layout(&[28.0; 3], 800.0), vec![98.0; 3]);
        assert_eq!(layout(&[28.0; 3], 1600.0), vec![98.0; 3]);
        assert_eq!(layout(&[180.0, 52.0], 1200.0), vec![231.0, 103.0]);
        assert_eq!(layout(&[28.0; 3], 300.0), vec![75.5; 3]);
        let mut table = ColumnMeasures::new(2);
        table.cell(0, 1, 56.0, std::iter::empty());
        table.cell(1, 1, 360.0, std::iter::empty());
        assert_eq!(table.allocate(1600.0, 28.0, 46.0), vec![196.0, 462.0]);
    }

    #[test]
    fn dense_tables_preserve_content_minima_and_current_wrapping() {
        assert!(layout(&[], 800.0).is_empty());
        for n in [2, 6] {
            assert_eq!(layout(&vec![28.0; n], 20.0), vec![51.0; n]);
        }
        assert_eq!(layout(&[14.0, 1600.0], 800.0), vec![37.0, 763.0]);
        assert_eq!(layout(&[10_000.0, 500.0, 28.0], 551.0), vec![250.0, 250.0, 51.0]);
        assert_eq!(layout(&[10_000.0, 500.0, 28.0], 180.0), vec![79.0, 79.0, 51.0]);
    }

    #[test]
    fn spacing_is_bounded_and_continuous_as_the_viewport_grows() {
        let natural = [14.0, 28.0, 84.0, 168.0];
        let base = [37.0, 51.0, 107.0, 191.0];
        let used = base.iter().sum::<f32>();
        let mut last = base.to_vec();
        for delta in 0..=700 {
            let widths = layout(&natural, used + delta as f32);
            assert!(widths.iter().sum::<f32>() <= used + delta as f32 * 0.5 + 0.001);
            for (w, prev) in widths.iter().zip(&last) {
                assert!(*w >= *prev && w - prev <= 0.501);
            }
            last = widths;
        }
    }

    #[test]
    fn fixed_columns_and_merged_headers_take_priority_over_spacing() {
        let layout = |available| {
            let mut table = ColumnMeasures::new(3);
            table.cell(0, 1, 980.0, [120.0].into_iter());
            table.cell(1, 1, 28.0, std::iter::empty());
            table.cell(2, 1, 28.0, std::iter::empty());
            table.cell(1, 2, 280.0, std::iter::empty());
            table.allocate(available, 14.0, 23.0)
        };
        assert_eq!(layout(423.0), vec![120.0, 51.0, 252.0]);
        assert_eq!(layout(800.0), vec![120.0, 98.0, 280.0]);
        let mut fixed = ColumnMeasures::new(2);
        fixed.cell(0, 2, 90.0, [64.0, 120.0].into_iter());
        assert_eq!(fixed.allocate(800.0, 14.0, 23.0), vec![64.0, 120.0]);
    }
}
