//! 编辑器组：正文区域按 VS Code 的方式无限拆分。每组有自己的标签栏、大纲和视图；
//! 文档仍只打开一份，同一文档出现在多组时共用一个宿主，各组各占一个窗格。
//!
//! 未分组时 `Workspace::groups` 为空，原有单组路径不变。分组后 `Workspace` 上的
//! 标签滚动、标签轮廓和大纲状态属于焦点组，其余组的状态暂存在 `GroupView`。
use super::*;
use crate::ui::components::{pane_divider, press_capture_layers};
use std::collections::{HashMap, HashSet};

pub(super) type GroupId = u64;

/// 新组相对原组的位置。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SplitAxis { Right, Down }

/// 拖动分隔条时单组至少保留的尺寸。
const MIN_GROUP: f32 = 160.0;

#[derive(Clone, PartialEq, Debug)]
pub(super) enum Node {
    Leaf(GroupId),
    /// 子节点沿 `axis` 排列，权重之和保持为 1。
    Branch { axis: SplitAxis, children: Vec<(f32, Node)> },
}

impl Node {
    fn split(&mut self, target: GroupId, new: GroupId, axis: SplitAxis) -> bool {
        match self {
            Node::Leaf(id) => {
                if *id != target { return false; }
                *self = Node::Branch { axis, children: vec![(0.5, Node::Leaf(target)), (0.5, Node::Leaf(new))] };
                true
            }
            Node::Branch { axis: own, children } => {
                if *own == axis && let Some(index) = children.iter().position(|(_, child)| *child == Node::Leaf(target)) {
                    children.insert(index + 1, (0.0, Node::Leaf(new)));
                    // 同方向连续拆分时均分，避免后拆的组越来越窄。
                    let share = 1.0 / children.len() as f32;
                    for child in children.iter_mut() { child.0 = share; }
                    return true;
                }
                children.iter_mut().any(|(_, child)| child.split(target, new, axis))
            }
        }
    }

    fn remove(&mut self, target: GroupId) -> bool {
        let Node::Branch { axis, children } = self else { return false; };
        let axis = *axis;
        if let Some(index) = children.iter().position(|(_, child)| *child == Node::Leaf(target)) {
            children.remove(index);
        } else if !children.iter_mut().any(|(_, child)| child.remove(target)) {
            return false;
        }
        // 只剩一个子节点时上提；上提出来的同方向分支并入当前层。
        let mut merged = Vec::with_capacity(children.len());
        for (weight, child) in children.drain(..) {
            match child {
                Node::Branch { axis: inner, children } if inner == axis =>
                    merged.extend(children.into_iter().map(|(share, node)| (share * weight, node))),
                other => merged.push((weight, other)),
            }
        }
        let total: f32 = merged.iter().map(|child| child.0).sum();
        if total > 0.0 { for child in &mut merged { child.0 /= total; } }
        if merged.len() == 1 { *self = merged.pop().expect("single child").1; }
        else { *children = merged; }
        true
    }

    /// 目标组占整个正文区域宽度的比例。
    fn width_share(&self, target: GroupId) -> Option<f32> {
        match self {
            Node::Leaf(id) => (*id == target).then_some(1.0),
            Node::Branch { axis, children } => children.iter().find_map(|(weight, child)| child.width_share(target)
                .map(|share| if *axis == SplitAxis::Right { share * weight } else { share })),
        }
    }

    fn branch_mut(&mut self, path: &[usize]) -> Option<&mut Node> {
        let Some((&first, rest)) = path.split_first() else { return Some(self); };
        let Node::Branch { children, .. } = self else { return None; };
        children.get_mut(first)?.1.branch_mut(rest)
    }

    /// 把 `divider` 左（上）侧子节点的末端移到分支内的 `position`（0..1），只影响相邻两项。
    fn resize(&mut self, path: &[usize], divider: usize, position: f32, min: f32) -> bool {
        let Some(Node::Branch { children, .. }) = self.branch_mut(path) else { return false; };
        if divider + 1 >= children.len() { return false; }
        let start: f32 = children[..divider].iter().map(|child| child.0).sum();
        let pair = children[divider].0 + children[divider + 1].0;
        let min = min.min(pair / 2.0);
        let first = (position - start).clamp(min, pair - min);
        if (first - children[divider].0).abs() < 0.001 { return false; }
        children[divider].0 = first;
        children[divider + 1].0 = pair - first;
        true
    }
}

#[derive(Clone, PartialEq, Debug)]
pub(super) struct Members {
    pub id: GroupId,
    pub tabs: Vec<u64>,
    pub active: u64,
}

impl Members {
    fn remove(&mut self, key: u64) {
        let Some(position) = self.tabs.iter().position(|tab| *tab == key) else { return; };
        self.tabs.remove(position);
        if self.active == key {
            self.active = self.tabs.get(position).or(self.tabs.last()).copied().unwrap_or(0);
        }
    }
}

/// 拆分树与组成员；不含任何视图状态。
#[derive(Debug)]
pub(super) struct Layout {
    pub root: Node,
    pub groups: Vec<Members>,
    pub focused: GroupId,
    next: GroupId,
}

impl Layout {
    pub fn new(tabs: Vec<u64>, active: u64) -> Self {
        Self { root: Node::Leaf(1), groups: vec![Members { id: 1, tabs, active }], focused: 1, next: 2 }
    }

    pub fn members(&self, id: GroupId) -> Option<&Members> { self.groups.iter().find(|group| group.id == id) }

    pub fn focused_members(&self) -> &Members { self.members(self.focused).expect("focused group exists") }

    pub fn width_share(&self, id: GroupId) -> f32 { self.root.width_share(id).unwrap_or(1.0) }

    /// 左右拆分里的组比整个正文区域窄，按窄纸面排版。
    pub fn narrow(&self, id: GroupId) -> bool { self.width_share(id) < 0.999 }

    /// 在焦点组旁边建立只含 `key` 的新组，新组获得焦点。
    pub fn split(&mut self, axis: SplitAxis, key: u64) -> GroupId {
        let id = self.next;
        self.next += 1;
        self.root.split(self.focused, id, axis);
        let position = self.groups.iter().position(|group| group.id == self.focused).map_or(self.groups.len(), |i| i + 1);
        self.groups.insert(position, Members { id, tabs: vec![key], active: key });
        self.focused = id;
        id
    }

    /// 在焦点组打开并显示标签。
    pub fn show(&mut self, key: u64) {
        let focused = self.focused;
        let Some(group) = self.groups.iter_mut().find(|group| group.id == focused) else { return; };
        if !group.tabs.contains(&key) {
            let position = group.tabs.iter().position(|tab| *tab == group.active).map_or(group.tabs.len(), |i| i + 1);
            group.tabs.insert(position, key);
        }
        group.active = key;
    }

    /// 组里有这个标签，并且别的组也有。
    pub fn shared(&self, id: GroupId, key: u64) -> bool {
        self.members(id).is_some_and(|group| group.tabs.contains(&key))
            && self.groups.iter().any(|group| group.id != id && group.tabs.contains(&key))
    }

    /// 预览标签换文件时在焦点组原位替换，组不会因旧标签移除而消失。
    /// 旧标签不在焦点组，或还开在别的组时不替换。
    pub fn replace(&mut self, old: u64, new: u64) -> bool {
        if self.shared(self.focused, old) { return false; }
        let focused = self.focused;
        let Some(group) = self.groups.iter_mut().find(|group| group.id == focused) else { return false; };
        let Some(tab) = group.tabs.iter_mut().find(|tab| **tab == old) else { return false; };
        *tab = new;
        if group.active == old { group.active = new; }
        true
    }

    /// 只从一个组移走标签；组空了就连组一起移除。
    pub fn take(&mut self, id: GroupId, key: u64) {
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == id) { group.remove(key); }
        self.drop_empty();
    }

    /// 文档关闭后从所有组移走。
    pub fn forget(&mut self, key: u64) {
        for group in &mut self.groups { group.remove(key); }
        self.drop_empty();
    }

    /// 与打开的标签对账：丢弃已不存在的，尚无归属的放进焦点组。
    pub fn reconcile(&mut self, known: &[u64]) {
        let alive: HashSet<u64> = known.iter().copied().collect();
        for group in &mut self.groups {
            let gone: Vec<u64> = group.tabs.iter().copied().filter(|key| !alive.contains(key)).collect();
            for key in gone { group.remove(key); }
        }
        let placed: HashSet<u64> = self.groups.iter().flat_map(|group| group.tabs.iter().copied()).collect();
        let focused = self.focused;
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == focused) {
            group.tabs.extend(known.iter().copied().filter(|key| !placed.contains(key)));
            if !group.tabs.contains(&group.active) { group.active = group.tabs.first().copied().unwrap_or(0); }
        }
        self.drop_empty();
    }

    /// 最后一个组即使为空也保留，由调用方退出分组。
    fn drop_empty(&mut self) {
        let mut index = 0;
        while index < self.groups.len() && self.groups.len() > 1 {
            if !self.groups[index].tabs.is_empty() { index += 1; continue; }
            let removed = self.groups.remove(index);
            self.root.remove(removed.id);
            if removed.id == self.focused { self.focused = self.groups[index.saturating_sub(1)].id; }
        }
    }
}

/// 一个组自己的视图状态。焦点组的状态在 `Workspace` 上，这里放的是换出来的备用值。
struct GroupView {
    tab_scroll: ScrollHandle,
    surface: WorkspaceSurface,
    tab_overflow: Rc<Cell<bool>>,
    tab_menu_button_bounds: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    outline_ui: outline::OutlineUi,
    outline_scroll: UniformListScrollHandle,
}

type SharedBounds = Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>;

pub(super) struct EditorGroups {
    pub layout: Layout,
    views: HashMap<GroupId, GroupView>,
    /// 拖动中的分隔条：所在分支路径与其左（上）侧子节点序号。
    resizing: Option<(Vec<usize>, usize)>,
    branch_bounds: HashMap<Vec<usize>, SharedBounds>,
    dividers: HashMap<(Vec<usize>, usize), FocusHandle>,
    /// 整个组区域，工具栏按它决定收纳几个按钮。
    pub bounds: SharedBounds,
}

impl EditorGroups {
    pub(super) fn set_reduced_motion(&mut self, reduced: bool) {
        for view in self.views.values_mut() {
            view.surface.set_reduced_motion(reduced);
            view.outline_ui.set_reduced_motion(reduced);
        }
    }
}

impl Workspace {
    fn new_group_view(&self, window: &mut Window, cx: &mut Context<Self>) -> GroupView {
        let surface = WorkspaceSurface::default();
        surface.set_reduced_motion(self.explorer.reduce_motion);
        let mut outline_ui = outline::OutlineUi::new(window, cx);
        outline_ui.set_reduced_motion(self.explorer.reduce_motion);
        GroupView {
            tab_scroll: ScrollHandle::new(), surface, tab_overflow: Default::default(),
            tab_menu_button_bounds: Default::default(), outline_ui,
            outline_scroll: UniformListScrollHandle::new(),
        }
    }

    /// 当前组标签栏里的项目；未分组时是全部标签。
    pub(super) fn visible_tab_items(&self) -> Vec<TabItem> {
        match &self.groups {
            Some(groups) if !self.home_visible => groups.layout.focused_members().tabs.iter().map(|&key| TabItem::Single(key)).collect(),
            _ => self.comparison.items.clone(),
        }
    }

    fn swap_group_view(&mut self, id: GroupId) {
        let Some(view) = self.groups.as_mut().and_then(|groups| groups.views.get_mut(&id)) else { return; };
        std::mem::swap(&mut self.tab_scroll, &mut view.tab_scroll);
        std::mem::swap(&mut self.surface, &mut view.surface);
        std::mem::swap(&mut self.tab_overflow, &mut view.tab_overflow);
        std::mem::swap(&mut self.tab_menu_button_bounds, &mut view.tab_menu_button_bounds);
        std::mem::swap(&mut self.outline_ui, &mut view.outline_ui);
        std::mem::swap(&mut self.outline_scroll, &mut view.outline_scroll);
    }

    /// 修改布局并随焦点变化交换视图状态；只剩一组时退出分组。
    /// 返回焦点组（退出分组时即留下的那组）及其活动标签。
    fn edit_groups(&mut self, edit: impl FnOnce(&mut Layout)) -> Option<(GroupId, u64)> {
        let groups = self.groups.as_mut()?;
        let before = groups.layout.focused;
        edit(&mut groups.layout);
        let after = groups.layout.focused;
        let active = groups.layout.focused_members().active;
        if before != after {
            self.swap_group_view(before);
            self.swap_group_view(after);
        }
        let groups = self.groups.as_mut()?;
        let layout = &groups.layout;
        groups.views.retain(|id, _| layout.members(*id).is_some());
        if groups.layout.groups.len() <= 1 { self.groups = None; }
        Some((after, active))
    }

    pub(super) fn groups_show(&mut self, key: u64) {
        self.edit_groups(|layout| layout.show(key));
    }

    /// 标签关闭：记下焦点组接下来该显示谁。
    pub(super) fn groups_forget(&mut self, key: u64) {
        if let Some((_, next)) = self.edit_groups(|layout| layout.forget(key)) { self.group_next = Some(next); }
    }

    /// 预览标签能否由焦点组里的新文件接替；未分组时不受限制。
    pub(super) fn group_owns_only(&self, key: u64) -> bool {
        self.groups.as_ref().is_none_or(|groups| groups.layout.focused_members().tabs.contains(&key)
            && !groups.layout.shared(groups.layout.focused, key))
    }

    pub(super) fn groups_replace(&mut self, old: u64, new: u64) {
        if let Some(groups) = &mut self.groups { groups.layout.replace(old, new); }
    }

    /// 退回单组；焦点组的视图状态本来就在工作区上。
    pub(super) fn close_groups(&mut self, cx: &mut Context<Self>) {
        if self.groups.take().is_none() { return; }
        if let Some(key) = self.tabs.get(self.active).map(|tab| tab.key) { self.show_members(&[key], cx); }
        cx.notify();
    }

    /// 非焦点组正在显示的标签。
    pub(super) fn other_group_keys(&self) -> Vec<u64> {
        self.groups.iter().flat_map(|groups| groups.layout.groups.iter()
            .filter(|group| group.id != groups.layout.focused).map(|group| group.active)).collect()
    }

    /// 组合标签与编辑器组不叠加，分组时拆成单独标签。
    fn dissolve_pairs(&mut self) {
        if !self.comparison.items.iter().any(|item| item.pair().is_some()) { return; }
        self.comparison.items = self.comparison.items.iter().flat_map(|item| item.keys()).map(TabItem::Single).collect();
        self.comparison.pane_focus = None;
        self.comparison.resizing = false;
    }

    fn comparison_keys(&self) -> Vec<u64> {
        self.comparison.items.iter().flat_map(|item| item.keys()).collect()
    }

    /// 把当前文档拆到右侧或下方的新组；组合标签则按左右成员拆成两组。
    pub(super) fn split_group(&mut self, axis: SplitAxis, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.tabs.get(self.active).map(|tab| tab.key) else { return; };
        let pair = self.active_pair();
        if self.groups.is_none() {
            self.dissolve_pairs();
            let mut known = self.comparison_keys();
            if let Some(pair) = pair { known.retain(|k| *k != pair.right); }
            let layout = Layout::new(known, pair.map_or(key, |pair| pair.left));
            let view = self.new_group_view(window, cx);
            self.groups = Some(EditorGroups {
                layout, views: HashMap::from([(1, view)]), resizing: None,
                branch_bounds: HashMap::new(), dividers: HashMap::new(),
                // 首帧沿用拆分前的尺寸，工具栏不会先收起再展开。
                bounds: Rc::new(Cell::new(self.outline_ui.bounds.get())),
            });
        }
        let view = self.new_group_view(window, cx);
        let Some(groups) = self.groups.as_mut() else { return; };
        let from = groups.layout.focused;
        let id = groups.layout.split(axis, pair.map_or(key, |pair| pair.right));
        groups.views.insert(id, view);
        self.swap_group_view(from);
        self.swap_group_view(id);
        if pair.is_some_and(|pair| pair.focused == pair.left) {
            self.edit_groups(|layout| layout.focused = from);
        }
        self.popover = None;
        self.toolbar_popup = None;
        self.tab_menu_open = false;
        self.record_layout(cx);
        self.sync_groups(window, cx);
        if let Some(document) = self.document() { window.focus(&document.focus_handle(cx), cx); }
        cx.notify();
    }

    /// 切换焦点组。文档暂时不能交出输入时返回 `false`。
    pub(super) fn focus_group(&mut self, id: GroupId, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(groups) = &self.groups else { return true; };
        if groups.layout.focused == id { return true; }
        let Some(key) = groups.layout.members(id).map(|group| group.active) else { return false; };
        let target = self.host_for(key);
        let current = self.document();
        // 同一文档换组也要先结束组字，编辑控件才能换到另一个窗格。
        let resume = move |w: &mut Self, window: &mut Window, cx: &mut Context<Self>| { w.focus_group(id, window, cx); };
        if let Some(current) = &current && !self.prepare_document_transition(current, false, window, cx, resume) { return false; }
        if target != current {
            if let Some(target) = &target && !self.prepare_document_transition(target, false, window, cx, resume) { return false; }
            self.dismiss_search(cx);
        }
        self.edit_groups(|layout| layout.focused = id);
        self.popover = None;
        self.toolbar_popup = None;
        self.tab_menu_open = false;
        self.close_status(cx);
        self.activate_group_tab(id, key, window, cx);
        cx.notify();
        true
    }

    fn activate_group_tab(&mut self, group: GroupId, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tab_index(key) else {
            self.load_saved_item(TabItem::Single(key), window, cx);
            return;
        };
        let document = self.tabs[index].document.clone();
        // 同一文档开在两组时，先把编辑控件交给目标组的窗格；退回单组时收起的就是另一栏。
        document.update(cx, |host, cx| { host.focus_group_pane(group, cx); });
        self.activate(index, window, cx);
    }

    /// 同一文档还开在别的组时，关闭标签只把它移出当前组。返回是否已处理。
    pub(super) fn close_in_group(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // 批量关闭和关闭窗口要真正关闭文档。
        if self.home_visible || self.closing_window || self.comparison.closing.is_some() || !self.comparison.batch.is_empty() { return false; }
        let Some(groups) = &self.groups else { return false; };
        let id = groups.layout.focused;
        if !groups.layout.shared(id, key) { return false; }
        if let Some(document) = self.host_for(key)
            && !self.prepare_document_transition(&document, false, window, cx, move |w, win, cx| { w.close_in_group(key, win, cx); }) {
            return true;
        }
        if let Some((group, next)) = self.edit_groups(|layout| layout.take(id, key)) { self.activate_group_tab(group, next, window, cx); }
        cx.notify();
        true
    }

    /// 批量关闭前，别处还开着的标签只移出当前组；返回仍需真正关闭的标签。
    pub(super) fn take_shared_from_group(&mut self, keys: Vec<u64>, window: &mut Window, cx: &mut Context<Self>) -> Vec<u64> {
        let Some(groups) = self.groups.as_ref().filter(|_| !self.home_visible) else { return keys; };
        let id = groups.layout.focused;
        let (shared, rest): (Vec<u64>, Vec<u64>) = keys.into_iter().partition(|key| groups.layout.shared(id, *key));
        if shared.is_empty() { return rest; }
        if let Some((group, next)) = self.edit_groups(|layout| for key in shared { layout.take(id, key); }) {
            self.activate_group_tab(group, next, window, cx);
        }
        cx.notify();
        rest
    }

    /// 渲染前调用：对账组成员，并让每个宿主的窗格与显示它的组一一对应。
    pub(super) fn sync_groups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.groups.is_some() {
            self.dissolve_pairs();
            let known = self.comparison_keys();
            let active = self.edit_groups(|layout| layout.reconcile(&known));
            // 对账或整批关闭后，当前标签始终是焦点组显示的那个。
            if self.groups.is_some() && let Some(index) = active.and_then(|(_, key)| self.tab_index(key)) {
                self.active = index;
            }
            if !self.home_visible {
                for key in self.other_group_keys() {
                    let Some(document) = self.host_for(key) else { continue; };
                    let host = document.read(cx);
                    if host.is_visible() || host.ready(cx).is_err() { continue; }
                    let _ = document.update(cx, |host, cx| host.set_active(true, cx));
                }
            }
        }
        let mut retry = false;
        for index in 0..self.tabs.len() {
            let key = self.tabs[index].key;
            let (panes, focused): (Vec<(GroupId, bool)>, Option<GroupId>) = match &self.groups {
                Some(groups) => (groups.layout.groups.iter().filter(|group| group.active == key)
                    .map(|group| (group.id, groups.layout.narrow(group.id))).collect(), Some(groups.layout.focused)),
                None => (Vec::new(), None),
            };
            let document = self.tabs[index].document.clone();
            // 换到另一个窗格时键盘焦点要跟着走。
            let before = document.focus_handle(cx);
            let held = before.contains_focused(window, cx);
            // 分组后模式固定，语义 / 源码分栏的文档退回语义模式。
            if !panes.is_empty() && self.tabs[index].mode == EditorMode::Split {
                match document.update(cx, |host, cx| host.change_mode(EditorMode::Semantic, cx)) {
                    Ok(()) => self.tabs[index].mode = EditorMode::Semantic,
                    Err(_) => { retry = true; continue; }
                }
            }
            if !document.read(cx).group_panes_match(&panes)
                && document.update(cx, |host, cx| host.set_group_panes(&panes, focused, cx)).is_err() {
                retry = true;
                continue;
            }
            if let Some(focused) = focused && panes.iter().any(|pane| pane.0 == focused) {
                document.update(cx, |host, cx| { host.focus_group_pane(focused, cx); });
            }
            if held {
                let after = document.focus_handle(cx);
                if after != before { window.focus(&after, cx); }
            }
        }
        // 正在组字或保存时下一帧再试。
        if retry { window.request_animation_frame(); }
    }

    fn resize_groups(&mut self, path: &[usize], divider: usize, position: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let Some(groups) = &mut self.groups else { return; };
        let Some(area) = groups.branch_bounds.get(path).and_then(|bounds| bounds.get()) else { return; };
        let Some(Node::Branch { axis, .. }) = groups.layout.root.branch_mut(path) else { return; };
        let (offset, size) = match *axis {
            SplitAxis::Right => (position.x - area.left(), area.size.width),
            SplitAxis::Down => (position.y - area.top(), area.size.height),
        };
        let size = f32::from(size).max(1.0);
        if groups.layout.root.resize(path, divider, f32::from(offset) / size, MIN_GROUP / size) { cx.notify(); }
    }

    pub(super) fn group_mouse_move(&mut self, event: &gpui::MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((path, divider)) = self.groups.as_ref().and_then(|groups| groups.resizing.clone()) else { return; };
        if event.pressed_button != Some(MouseButton::Left) { self.finish_group_resize(cx); return; }
        self.resize_groups(&path, divider, event.position, cx);
    }

    pub(super) fn finish_group_resize(&mut self, cx: &mut Context<Self>) {
        if self.groups.as_mut().and_then(|groups| groups.resizing.take()).is_some() { cx.notify(); }
    }

    /// 绘制全部编辑器组。返回正文区域和焦点组的浮动大纲范围。
    pub(super) fn render_groups(&mut self, theme: &Theme, animate_ui: bool, window: &mut Window, cx: &mut Context<Self>)
        -> (AnyElement, Option<gpui::Bounds<gpui::Pixels>>) {
        let Some(groups) = &self.groups else { return (div().into_any_element(), None); };
        let focused = groups.layout.focused;
        let root = groups.layout.root.clone();
        let bounds = groups.bounds.clone();
        // 焦点组先画，大纲的跟随滚动由它领取。
        let mut order: Vec<(GroupId, u64)> = groups.layout.groups.iter().map(|group| (group.id, group.active)).collect();
        order.sort_by_key(|(id, _)| *id != focused);
        let save_directory = self.tree.as_ref().map(|tree| tree.root.clone());
        let mut synced = HashSet::new();
        for &(id, key) in &order {
            let Some(document) = self.host_for(key) else { continue; };
            if !synced.insert(key) { continue; }
            // 每个宿主每帧只同步一次，同一文档开在多组时滚轮动画不会加速。
            document.update(cx, |host, cx| {
                host.set_save_directory(save_directory.as_deref());
                host.set_workspace_focus(id == focused, cx);
                host.sync_panes_frame(window, cx);
            });
        }
        let mut floating = None;
        let mut cells = HashMap::new();
        for (id, key) in order {
            let element = if id == focused {
                self.render_group(id, key, true, &mut floating, theme, animate_ui, window, cx)
            } else {
                // 暂时换成本组的视图状态，沿用现有的标签栏和大纲绘制。
                let saved_active = self.active;
                let saved_menu = std::mem::take(&mut self.tab_menu_open);
                self.swap_group_view(focused);
                self.swap_group_view(id);
                if let Some(groups) = &mut self.groups { groups.layout.focused = id; }
                self.active = self.tab_index(key).unwrap_or(saved_active);
                let element = self.render_group(id, key, false, &mut floating, theme, animate_ui, window, cx);
                if let Some(groups) = &mut self.groups { groups.layout.focused = focused; }
                self.swap_group_view(id);
                self.swap_group_view(focused);
                self.active = saved_active;
                self.tab_menu_open = saved_menu;
                element
            };
            cells.insert(id, element);
        }
        let grid = self.assemble_groups(&root, &mut Vec::new(), &mut cells, theme, window, cx);
        let weak = cx.entity().downgrade();
        let element = div().relative().flex_1().min_h_0().min_w_0()
            .child(gpui::canvas(move |area, window, _| {
                if bounds.replace(Some(area)) != Some(area) {
                    let weak = weak.clone();
                    window.on_next_frame(move |_, cx| { let _ = weak.update(cx, |_, cx| cx.notify()); });
                }
            }, |_, _, _, _| {}).absolute().size_full())
            .child(grid)
            .into_any_element();
        (element, floating)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_group(&mut self, id: GroupId, key: u64, focused: bool, floating: &mut Option<gpui::Bounds<gpui::Pixels>>,
        theme: &Theme, animate_ui: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // 非焦点组的活动标签略淡，便于分辨输入落在哪一组。
        let tabs = self.render_tabs(theme, if focused { 1.0 } else { 0.6 }, cx).into_any_element();
        let tab = self.tab_index(key).map(|index| (self.tabs[index].document.clone(), self.tabs[index].mode));
        let mode = tab.as_ref().map_or(EditorMode::Semantic, |tab| tab.1);
        let editor = tab.as_ref().and_then(|(document, _)| {
            document.update(cx, |host, cx| host.render_group(id, focused, window, cx))
        }).unwrap_or_else(|| div().size_full().into_any_element());
        let measured = self.outline_ui.bounds.clone();
        let weak = cx.entity().downgrade();
        let measure = gpui::canvas(move |area, window, _| {
            if measured.replace(Some(area)) != Some(area) {
                let weak = weak.clone();
                window.on_next_frame(move |_, cx| { let _ = weak.update(cx, |_, cx| cx.notify()); });
            }
        }, |_, _, _, _| {}).absolute().top_0().left_0().size_full();
        // 尚未载入的标签没有文档，不能借用焦点组的大纲。
        let column = if tab.is_some() { self.render_outline_column(theme, mode, window, cx) } else { None };
        let previous = self.outline_ui.panel_bounds.get();
        let outline = if focused { self.render_outline_panel(theme, mode, window, cx) } else { None };
        let mut overlays = Vec::new();
        if focused {
            *floating = outline.as_ref().and(previous).filter(|_| self.outline_visible(cx));
            if let Some((document, _)) = &tab {
                let area = *floating;
                document.update(cx, |host, cx| host.set_review_outline(area, cx));
            }
            if cx.global::<Settings>().reviews_enabled { overlays.extend(self.render_review_list(*floating, theme, cx)); }
            overlays.extend(self.render_search(*floating, theme, cx));
        }
        let surface = self.surface.clone();
        surface.set_rail_hidden(false);
        let body = div().flex_1().min_h_0().min_w_0().flex().overflow_hidden()
            .bg(theme.surface).rounded_tl(px(12.0))
            .children(column)
            .child(div().relative().h_full().flex_1().min_w_0().min_h_0()
                .child(measure).child(editor).children(outline).children(overlays));
        // 按在本组的标签、大纲或正文上都先激活本组，随后的点击才会作用于本组文档。
        let (press_listener, press_area) = press_capture_layers(cx.listener(move |workspace, _, window, cx| {
            if !workspace.focus_group(id, window, cx) { cx.stop_propagation(); }
        }));
        div().id(("editor-group", id as usize)).relative().size_full().min_w_0().min_h_0().flex().flex_col().overflow_hidden()
            .child(press_listener)
            .child(surface.background(theme.clone(), animate_ui))
            .child(tabs)
            .child(body)
            .child(surface.outline(theme.clone()))
            .child(press_area)
            .into_any_element()
    }

    fn assemble_groups(&mut self, node: &Node, path: &mut Vec<usize>, cells: &mut HashMap<GroupId, AnyElement>,
        theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (axis, children) = match node {
            Node::Leaf(id) => return cells.remove(id).unwrap_or_else(|| div().into_any_element()),
            Node::Branch { axis, children } => (*axis, children),
        };
        let row = axis == SplitAxis::Right;
        let Some(groups) = &mut self.groups else { return div().into_any_element(); };
        let bounds = groups.branch_bounds.entry(path.clone()).or_default().clone();
        let mut container = div().relative().size_full().min_w_0().min_h_0().flex()
            .when(!row, |el| el.flex_col())
            .child(gpui::canvas(move |area, _, _| bounds.set(Some(area)), |_, _, _, _| {}).absolute().size_full());
        for (index, (weight, child)) in children.iter().enumerate() {
            if index > 0 { container = container.child(self.group_divider(path, index - 1, row, theme, window, cx)); }
            path.push(index);
            let inner = self.assemble_groups(child, path, cells, theme, window, cx);
            path.pop();
            container = container.child(div().flex_basis(gpui::relative(*weight)).flex_grow(1.0).flex_shrink(1.0)
                .min_w_0().min_h_0().overflow_hidden().child(inner));
        }
        container.into_any_element()
    }

    fn group_divider(&mut self, path: &[usize], index: usize, row: bool, theme: &Theme, window: &mut Window,
        cx: &mut Context<Self>) -> AnyElement {
        let Some(groups) = &mut self.groups else { return div().into_any_element(); };
        let focus = groups.dividers.entry((path.to_vec(), index)).or_insert_with(|| cx.focus_handle()).clone();
        let dragging = groups.resizing.as_ref().is_some_and(|(at, divider)| at == path && *divider == index);
        let (start_path, key_path) = (path.to_vec(), path.to_vec());
        let divider_focus = focus.clone();
        let divider = pane_divider("group-divider", &focus, dragging, !row, theme, window)
            .bg(theme.rail_bg)
            .tab_index(0)
            .on_mouse_down(MouseButton::Left, cx.listener(move |workspace, _, window, cx| {
                cx.stop_propagation();
                if let Some(groups) = &mut workspace.groups { groups.resizing = Some((start_path.clone(), index)); }
                window.focus(&divider_focus, cx);
                cx.notify();
            }))
            .on_key_down(cx.listener(move |workspace, event: &gpui::KeyDownEvent, _, cx| {
                let step = if event.keystroke.modifiers.shift { 0.1 } else { 0.02 };
                let delta = match (row, event.keystroke.key.as_str()) {
                    (true, "left") | (false, "up") => -step,
                    (true, "right") | (false, "down") => step,
                    _ => return,
                };
                let Some(groups) = &mut workspace.groups else { return; };
                let Some(Node::Branch { children, .. }) = groups.layout.root.branch_mut(&key_path) else { return; };
                if index >= children.len() { return; }
                let end: f32 = children[..=index].iter().map(|child| child.0).sum();
                if groups.layout.root.resize(&key_path, index, end + delta, 0.08) { cx.notify(); }
                cx.stop_propagation();
            }));
        // 分隔条组件的标识固定，外层按路径区分。
        let name = format!("group-divider-{path:?}-{index}");
        div().id(SharedString::from(name)).flex().flex_none()
            .when(row, |el| el.h_full()).when(!row, |el| el.w_full().flex_col())
            .child(divider).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaves(node: &Node) -> Vec<GroupId> {
        match node {
            Node::Leaf(id) => vec![*id],
            Node::Branch { children, .. } => children.iter().flat_map(|(_, child)| leaves(child)).collect(),
        }
    }

    fn weights(node: &Node) -> Vec<f32> {
        match node {
            Node::Leaf(_) => Vec::new(),
            Node::Branch { children, .. } => children.iter().map(|child| child.0).collect(),
        }
    }

    #[test]
    fn repeated_splits_in_one_direction_stay_flat_and_even() {
        let mut layout = Layout::new(vec![10, 11], 11);
        for _ in 0..5 { let key = layout.focused_members().active; layout.split(SplitAxis::Right, key); }
        assert_eq!(layout.groups.len(), 6);
        assert_eq!(leaves(&layout.root), vec![1, 2, 3, 4, 5, 6]);
        assert!(weights(&layout.root).iter().all(|weight| (weight - 1.0 / 6.0).abs() < 1e-6));
        assert_eq!(layout.focused, 6);
        assert_eq!(layout.focused_members().tabs, vec![11]);
    }

    #[test]
    fn a_split_in_the_other_direction_nests_and_removal_collapses() {
        let mut layout = Layout::new(vec![1], 1);
        let right = layout.split(SplitAxis::Right, 1);
        let below = layout.split(SplitAxis::Down, 1);
        assert_eq!(leaves(&layout.root), vec![1, right, below]);
        assert!(layout.narrow(1) && layout.narrow(below));
        layout.take(right, 1);
        // 只剩左右两组，嵌套分支上提。
        assert_eq!(layout.root, Node::Branch { axis: SplitAxis::Right, children: vec![(0.5, Node::Leaf(1)), (0.5, Node::Leaf(below))] });
        layout.take(below, 1);
        assert_eq!(layout.root, Node::Leaf(1));
        assert!(!layout.narrow(1));
    }

    #[test]
    fn a_stacked_pair_of_groups_keeps_the_full_width() {
        let mut layout = Layout::new(vec![1], 1);
        let below = layout.split(SplitAxis::Down, 1);
        assert!(!layout.narrow(1) && !layout.narrow(below));
    }

    #[test]
    fn removing_a_nested_branch_merges_the_same_direction() {
        let mut layout = Layout::new(vec![1], 1);
        let right = layout.split(SplitAxis::Right, 1);
        let below = layout.split(SplitAxis::Down, 1);
        let inner = layout.split(SplitAxis::Right, 1);
        layout.take(right, 1);
        // 去掉 `right` 后内层左右分支与外层同向，应并成一层。
        assert_eq!(leaves(&layout.root), vec![1, below, inner]);
        let Node::Branch { axis, children } = &layout.root else { panic!("branch") };
        assert_eq!(*axis, SplitAxis::Right);
        assert_eq!(children.len(), 3);
        assert!((weights(&layout.root).iter().sum::<f32>() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn closing_tabs_removes_empty_groups_and_moves_focus() {
        let mut layout = Layout::new(vec![1, 2], 2);
        let right = layout.split(SplitAxis::Right, 2);
        assert!(layout.shared(right, 2) && !layout.shared(1, 1));
        layout.show(3);
        assert_eq!(layout.focused_members().tabs, vec![2, 3]);
        layout.forget(2);
        assert_eq!(layout.members(1).unwrap().active, 1);
        assert_eq!(layout.members(right).unwrap().active, 3);
        layout.forget(3);
        assert_eq!(layout.groups.len(), 1);
        assert_eq!(layout.focused, 1);
    }

    #[test]
    fn a_preview_is_replaced_in_place_only_when_the_focused_group_owns_it() {
        let mut layout = Layout::new(vec![1, 2], 1);
        let right = layout.split(SplitAxis::Right, 1);
        // 两组都开着同一文档时保留，不能关掉另一侧的内容。
        assert!(!layout.replace(1, 9));
        layout.show(3);
        layout.take(right, 1);
        // 本组唯一的标签换文件后，组和焦点都还在。
        assert!(layout.replace(3, 9));
        layout.forget(3);
        assert_eq!(layout.focused, right);
        assert_eq!(layout.focused_members().tabs, vec![9]);
        assert_eq!(layout.focused_members().active, 9);
        // 只属于另一组的标签不动。
        assert!(!layout.replace(2, 10));
        assert_eq!(layout.members(1).unwrap().tabs, vec![1, 2]);
    }

    #[test]
    fn reconcile_adopts_new_tabs_and_drops_closed_ones() {
        let mut layout = Layout::new(vec![1, 2], 1);
        let right = layout.split(SplitAxis::Right, 1);
        layout.reconcile(&[1, 2, 7]);
        assert_eq!(layout.members(right).unwrap().tabs, vec![1, 7]);
        layout.reconcile(&[2]);
        assert_eq!(layout.groups.len(), 1);
        assert_eq!(layout.focused_members().tabs, vec![2]);
        assert_eq!(layout.focused_members().active, 2);
    }

    #[test]
    fn dividers_only_move_their_two_neighbours() {
        let mut layout = Layout::new(vec![1], 1);
        layout.split(SplitAxis::Right, 1);
        layout.split(SplitAxis::Right, 1);
        assert!(layout.root.resize(&[], 0, 0.5, 0.1));
        let now = weights(&layout.root);
        assert!((now[0] - 0.5).abs() < 1e-6 && (now[1] - 1.0 / 6.0).abs() < 1e-6 && (now[2] - 1.0 / 3.0).abs() < 1e-6);
        // 拖过头时相邻组保留最小尺寸。
        assert!(layout.root.resize(&[], 0, 2.0, 0.1));
        assert!((weights(&layout.root)[1] - 0.1).abs() < 1e-6);
        assert!(!layout.root.resize(&[], 2, 0.5, 0.1));
    }
}
