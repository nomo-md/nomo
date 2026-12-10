//! Geometry shared by the bounded source windows of one fenced code block.
use super::viewport_model::{Group, Heights};
use crate::markdown::render::code_layout::CodeCardMetrics;
use crate::text_document::markdown_session::CodeViewState;
use std::{collections::BTreeMap, ops::Range};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Config {
    pub lines: u32,
    pub metrics: CodeCardMetrics,
    pub window_height: f32,
    pub width: f32,
    pub semantic: bool,
    pub line_numbers: bool,
    pub revision: u64,
}

#[derive(Default)]
pub(super) struct CodeProjection {
    runs: BTreeMap<u64, Run>,
    pub dirty: bool,
    pub config: Option<Config>,
}

/// A source line exceeding the byte budget occupies one horizontal row. Offscreen parts
/// have widths, like offscreen paragraphs have heights, without owning any text or views.
struct SplitLine {
    end: usize,
    widths: Heights,
    gutter: f32,
}

pub(super) struct Run {
    pub first: usize,
    pub end: usize,
    natural: Heights,
    split: BTreeMap<usize, SplitLine>,
    visible: Range<usize>,
    header: f32,
    cap: f32,
    pad: f32,
    trailing: f32,
    expanded: bool,
    wrapped: bool,
    pub x: f32,
    pub y: f32,
    width: f32,
    ordinary_width: f32,
    line_width: f32,
}

#[derive(Clone, Copy, Default)]
pub(super) struct SliceClip {
    pub top: f32,
    pub body_skip: f32,
    pub x: f32,
    pub toggle: bool,
    pub horizontal_fragment: bool,
}

impl Run {
    pub fn folded(&self) -> bool {
        !self.expanded && self.cap.is_finite() && self.natural.total() > self.cap + self.trailing + 0.01
    }
    pub fn y_range(&self) -> f32 {
        if self.folded() { (self.natural.total() - self.trailing - self.cap).max(0.0) } else { 0.0 }
    }
    pub fn x_range(&self) -> f32 {
        (self.ordinary_width.max(self.line_width) - self.width).max(0.0)
    }
    fn split_line(&self, i: usize) -> Option<(usize, &SplitLine)> {
        self.split.range(..=i).next_back().filter(|(_, line)| i < line.end).map(|(&start, line)| (start, line))
    }
    pub fn fragment(&self, index: usize) -> Option<(usize, f32, f32)> {
        let (start, line) = self.split_line(index)?;
        Some((start, line.widths.top(index - start) - self.x, line.widths.height(index - start)))
    }
    pub fn visible_indices(&self, index: usize) -> Range<usize> {
        if let Some(line) = self.split.get(&index) {
            let from = line.widths.at(self.x);
            let to = line.widths.at(self.x + self.width);
            index + from..index + to + 1
        } else {
            index..index + 1
        }
    }
    pub fn width(&self) -> f32 {
        self.width
    }
    pub fn line_gutter(&self, row: usize) -> f32 {
        self.split[&row].gutter
    }
    pub fn header(&self) -> f32 {
        self.header
    }
    pub fn body_height(&self) -> f32 {
        (self.cap - self.header).max(1.0)
    }
    pub fn paragraph_gap(&self) -> f32 {
        (self.trailing - self.pad - self.pad / 12.0).max(0.0)
    }
    pub fn footer(&self) -> f32 {
        if self.folded() { self.pad + self.pad / 12.0 + self.paragraph_gap() } else { 0.0 }
    }
    pub fn last_visible(&self) -> usize {
        self.first + self.visible.end.saturating_sub(1)
    }
    pub fn clip(&self, index: usize) -> SliceClip {
        let local = index - self.first;
        let folded = self.folded();
        let fragment = self.split_line(index).is_some();
        SliceClip {
            top: if folded && local != 0 {
                (self.header + self.y - self.natural.top(local)).max(0.0)
            } else {
                0.0
            },
            body_skip: if folded && local == 0 { self.y } else { 0.0 },
            x: self.fragment(index).map_or(self.x, |(_, left, _)| (-left).max(0.0)),
            toggle: self.cap.is_finite() && (self.expanded || folded),
            horizontal_fragment: fragment,
        }
    }
    fn apply(&mut self, outer: &mut Heights) {
        let folded = self.folded();
        self.y = self.y.clamp(0.0, self.y_range());
        let next = if folded {
            self.natural.at(self.header + self.y)..self.natural.at(self.cap + self.y - 0.01) + 1
        } else {
            0..self.end - self.first
        };
        let update = |i: usize, outer: &mut Heights| {
            let start = self.natural.top(i);
            let end = self.natural.top(i + 1);
            let mut height = if folded {
                let body = end.min(self.cap + self.y) - start.max(self.header + self.y);
                body.max(0.0) + if i == 0 { self.header.min(end) } else { 0.0 }
            } else {
                self.natural.height(i)
            };
            if folded && i + 1 == next.end {
                height += self.footer();
            }
            outer.update(self.first + i, height);
        };
        for i in self.visible.clone().filter(|i| !next.contains(i)) {
            update(i, outer);
        }
        for i in next.clone() {
            update(i, outer);
        }
        if !next.contains(&0) {
            update(0, outer);
        }
        self.visible = next;
    }
    fn set_y(&mut self, y: f32, outer: &mut Heights) -> bool {
        let next = y.clamp(0.0, self.y_range());
        if (self.y - next).abs() < 0.01 {
            return false;
        }
        self.y = next;
        self.apply(outer);
        true
    }
    pub fn scroll(&mut self, dx: f32, dy: f32, outer: &mut Heights) -> bool {
        let next = (self.x + dx).clamp(0.0, self.x_range());
        let changed = (self.x - next).abs() > 0.01;
        self.x = next;
        self.set_y(self.y + dy, outer) || changed
    }
    pub fn reveal(
        &mut self,
        index: usize,
        bounds: (f32, f32, f32, f32),
        search: bool,
        outer: &mut Heights,
    ) -> bool {
        if !(self.first..self.end).contains(&index) {
            return false;
        }
        let (row, left) = self
            .split_line(index)
            .map_or((index, 0.0), |(row, line)| (row, line.widths.top(index - row) + line.gutter));
        let top = self.natural.top(row - self.first);
        let delta = |offset: f32, extent: f32, start: f32, end: f32| {
            if start >= offset && end <= offset + extent {
                0.0
            } else if search {
                (start + end - extent) * 0.5 - offset
            } else if start < offset {
                start - offset
            } else {
                end - extent - offset
            }
        };
        let dx = delta(self.x, self.width, left + bounds.0 - 4.0, left + bounds.2 + 4.0);
        let dy = if self.folded() {
            delta(self.y + self.header, self.body_height(), top + bounds.1, top + bounds.3)
        } else {
            0.0
        };
        self.scroll(dx, dy, outer)
    }
}

impl CodeProjection {
    pub fn run(&self, group: &Group) -> Option<&Run> {
        self.runs.get(&group.from.checked_sub(group.code_part?.preceding_bytes)?)
    }
    pub fn run_mut(&mut self, group: &Group) -> Option<&mut Run> {
        self.runs.get_mut(&group.from.checked_sub(group.code_part?.preceding_bytes)?)
    }
    pub fn clip(&self, group: &Group, index: usize) -> SliceClip {
        self.run(group)
            .filter(|r| (r.first..r.end).contains(&index))
            .map_or_else(SliceClip::default, |r| r.clip(index))
    }
    pub fn rebuild(
        &mut self,
        groups: &[Group],
        outer: &mut Heights,
        cfg: Config,
        states: &BTreeMap<u64, CodeViewState>,
    ) {
        let mut old = std::mem::take(&mut self.runs);
        let geometry_matches = self.config.is_some_and(|c| {
            c.semantic == cfg.semantic
                && c.metrics == cfg.metrics
                && c.width == cfg.width
                && c.revision == cfg.revision
                && c.line_numbers == cfg.line_numbers
        });
        self.config = Some(cfg);
        self.dirty = false;
        if !cfg.semantic {
            for run in old.values() {
                for i in run.first..run.end.min(groups.len()) {
                    outer.update(i, groups[i].estimate);
                }
            }
            return;
        }
        let metrics = cfg.metrics;
        let zoom = metrics.zoom;
        let estimated_char_width = 7.8 * metrics.text_scale;
        let mut i = 0;
        while i < groups.len() {
            let Some(part) = groups[i].code_part else {
                i += 1;
                continue;
            };
            let first = i;
            let start = groups[i].from - part.preceding_bytes;
            let state = states.get(&start).copied().unwrap_or_default();
            let prev = old.remove(&start);
            let reusable =
                prev.as_ref().filter(|r| geometry_matches && r.wrapped == state.wrapped && r.first == first);
            let mut natural = Vec::new();
            let mut split = BTreeMap::new();
            let mut rows = 0;
            let header = 39.0 * zoom;
            let mut line_width = 0.0f32;
            while let Some(part) = groups.get(i).and_then(|g| g.code_part) {
                if groups[i].from.checked_sub(part.preceding_bytes) != Some(start) {
                    break;
                }
                rows = rows.max(part.line_offset + part.rows);
                let projected_rows = if state.wrapped {
                    (part.body_bytes as f32 * estimated_char_width / cfg.width.max(1.0)).ceil().max(part.rows as f32)
                } else {
                    part.rows as f32
                };
                let extra = if i == first { header + 12.0 * zoom } else { 0.0 }
                    + if part.continues { 0.0 } else { 31.0 * zoom };
                let estimate = (projected_rows * metrics.line_height() + extra).max(1.0);
                natural.push(reusable.filter(|r| i < r.end).map_or(estimate, |r| r.natural.height(i - first)));
                let begin = i;
                i += 1;
                if !state.wrapped && part.body_bytes > 0 {
                    while groups.get(i).is_some_and(|g| {
                        g.code_part.is_some_and(|p| {
                            p.starts_mid_line && g.from.checked_sub(p.preceding_bytes) == Some(start)
                        })
                    }) {
                        natural.push(0.0);
                        i += 1;
                    }
                    if i > begin + 1 {
                        let prior = reusable.and_then(|r| r.split.get(&begin));
                        let widths = Heights::new((begin..i).map(|j| {
                            prior.filter(|line| j < line.end).map_or_else(
                                || groups[j].code_part.unwrap().body_bytes as f32 * estimated_char_width,
                                |line| line.widths.height(j - begin),
                            )
                        }));
                        let digits = (part.line_offset + 1).ilog10() + 1;
                        let gutter = 12.0 * zoom
                            + if cfg.line_numbers { 15.0 * zoom + 8.0 * metrics.text_scale * digits as f32 } else { 0.0 };
                        line_width = line_width.max(widths.total() + gutter);
                        split.insert(begin, SplitLine { end: i, widths, gutter });
                    }
                }
                if !groups[i - 1].code_part.unwrap().continues {
                    break;
                }
            }
            let limit = metrics.preview_height(cfg.lines, cfg.window_height);
            let pad = 12.0 * zoom;
            let cap = if cfg.lines == 0
                || (!state.wrapped && !state.expanded && metrics.padded_height(rows) <= limit + 0.01)
            {
                f32::INFINITY
            } else {
                header + limit - pad
            };
            let mut run = Run {
                first,
                end: i,
                natural: Heights::new(natural),
                split,
                visible: 0..i - first,
                header,
                cap,
                pad,
                trailing: if groups[i - 1].code_part.unwrap().continues {
                    0.0
                } else {
                    pad + zoom + if i < groups.len() { 18.0 * zoom } else { 0.0 }
                },
                expanded: state.expanded,
                wrapped: state.wrapped,
                x: prev.as_ref().filter(|r| r.wrapped == state.wrapped).map_or(0.0, |r| r.x),
                y: prev.as_ref().map_or(0.0, |r| r.y),
                width: reusable.map_or(cfg.width, |r| r.width),
                ordinary_width: reusable.map_or(0.0, |r| r.ordinary_width),
                line_width,
            };
            run.apply(outer);
            self.runs.insert(start, run);
        }
    }
    pub fn measure(
        &mut self,
        group: &Group,
        index: usize,
        height: f32,
        dimensions: Option<(f32, f32, bool)>,
        outer: &mut Heights,
    ) -> bool {
        let Some(run) = self.run_mut(group) else {
            return false;
        };
        if !(run.first..run.end).contains(&index) {
            return false;
        }
        let previous_range = run.x_range();
        let at_right = previous_range > 1.0 && (run.x - previous_range).abs() < 1.0;
        let fragment = run.split_line(index).map(|(start, _)| start);
        if let Some((content, width, as_fragment)) = dimensions {
            if let Some(start) = fragment {
                if as_fragment {
                    let line = run.split.get_mut(&start).unwrap();
                    line.widths.update(index - start, content.max(1.0));
                    run.line_width = run.split.values().map(|l| l.widths.total() + l.gutter).fold(0.0, f32::max);
                }
            } else {
                run.width = width.max(1.0);
                run.ordinary_width = run.ordinary_width.max(content);
            }
        }
        run.x = if at_right { run.x_range() } else { run.x.min(run.x_range()) };
        if fragment.is_some_and(|start| start != index) {
            return true;
        }
        let was_folded = run.folded();
        if run.natural.update(index - run.first, height).abs() > 0.001 {
            if was_folded || run.folded() {
                run.apply(outer);
            } else {
                outer.update(index, height);
            }
        }
        true
    }
}
