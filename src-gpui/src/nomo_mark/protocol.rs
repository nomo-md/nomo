//! 与原版 markdown-document/protocol.ts 对齐的窗口、事务及生命周期契约。
pub use crate::markdown_templates::{InlineTemplate, TemplateUpdate};
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// 普通复制保留富文本；显式 Markdown 命令只写文本。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyFormat { Readable, Markdown, MarkdownOnly }

impl CopyFormat {
    pub fn for_command(markdown_only: bool, default_markdown: bool) -> Self {
        if markdown_only { Self::MarkdownOnly }
        else if default_markdown { Self::Markdown }
        else { Self::Readable }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceEdit {
    pub from_byte: u64,
    pub to_byte: u64,
    pub inserted_text: String,
}
/// 原版原生全文操作返回的范围变化；正文仍由原版会话持有。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeRangeEdit {
    pub from_byte: u64,
    pub to_byte: u64,
    pub inserted_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentSelection {
    pub anchor_byte: u64,
    pub head_byte: u64,
}
impl DocumentSelection {
    pub fn range(self) -> Range<u64> {
        self.anchor_byte.min(self.head_byte)..self.anchor_byte.max(self.head_byte)
    }
    /// 仅裁切绘制范围，保留全文锚点和反向选择的方向。
    pub(crate) fn highlight_in(self, window: &WindowIdentity) -> Option<Range<usize>> {
        let range = self.range();
        let start = range.start.max(window.from_byte);
        let end = range.end.min(window.to_byte);
        (start < end).then(|| (start - window.from_byte) as usize..(end - window.from_byte) as usize)
    }
    pub fn caret(at: u64) -> Self {
        Self {
            anchor_byte: at,
            head_byte: at,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentWindow {
    pub document_id: String,
    pub revision: u64,
    pub from_byte: u64,
    pub to_byte: u64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inline_templates: Vec<InlineTemplate>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WindowIdentity {
    pub document_id: String,
    pub window_id: String,
    pub revision: u64,
    pub view_generation: u64,
    /// 控件内部的乐观投影代数；不得推进宿主拥有的 viewGeneration。
    pub projection_generation: u64,
    pub from_byte: u64,
    pub to_byte: u64,
}
#[test]
fn selection_projection_clips_both_ends_and_excludes_touching_ranges() {
    let window = WindowIdentity {
        document_id: String::new(), window_id: String::new(), revision: 1,
        view_generation: 0, projection_generation: 0, from_byte: 10, to_byte: 20,
    };
    for (a, b, expected) in [
        (0, 10, None), (20, 25, None), (12, 12, None), (15, 18, Some(5..8)),
        (5, 12, Some(0..2)), (14, 22, Some(4..10)), (0, u64::MAX, Some(0..10)),
    ] {
        for (anchor_byte, head_byte) in [(a, b), (b, a)] {
            assert_eq!(DocumentSelection { anchor_byte, head_byte }.highlight_in(&window), expected);
        }
    }
}

impl WindowIdentity {
    pub fn from_window(
        window: &DocumentWindow,
        window_id: impl Into<String>,
        view_generation: u64,
    ) -> Self {
        Self {
            document_id: window.document_id.clone(),
            window_id: window_id.into(),
            revision: window.revision,
            view_generation,
            projection_generation: 0,
            from_byte: window.from_byte,
            to_byte: window.to_byte,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentTransaction {
    pub base_revision: u64,
    pub operation_id: String,
    pub history_group_id: String,
    pub edits: Vec<SourceEdit>,
    pub selection_before: DocumentSelection,
    pub selection_after: DocumentSelection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_update: Option<TemplateUpdate>,
}

/// 必须由宿主提供完整边界或上下文；不得根据加载片段猜测容器起点。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowContext {
    Complete,
    Prepared(super::parse::PreparedWindow),
    Resolved(ParseContext),
    Missing { reason: String },
}
impl Default for WindowContext {
    fn default() -> Self {
        Self::Missing {
            reason: "宿主尚未提供解析上下文".into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParseContext {
    /// 跨窗口的长行只有首片显示行号。
    pub starts_mid_line: bool,
    pub embedded_line: bool,
    /// 只有宿主明确保证片段位于可独立解析的边界时才允许语义编辑。
    pub structural_boundary: bool,
    pub table_slice: Option<crate::text_document::TableSlice>,
    pub list_start: Option<u64>,
    pub heading_level: Option<u8>,
    /// 已超过完整对象工作量预算，视口仅接收当前页。
    pub paged_object: Option<String>,
    pub code_slice: Option<crate::text_document::CodeSlice>,
    /// Header and delimiter used only to interpret rows of a continuation.
    pub table_header: std::sync::Arc<str>,
    pub table_sample_widths: std::sync::Arc<[u16]>,
    pub table_fixed_widths: std::sync::Arc<[u32]>,
    /// 超大或未完整解析的结构只提供有界原文，不把截断片段当成独立 Markdown。
    pub source_only: bool,
    /// 当前完整结构窗口后还有正文；末尾分隔空行不是文档末尾的空段落。
    pub has_following_block: bool,
    /// 首屏引用定义仍在索引中；局部语义照常显示，待定目标暂不开放交互。
    pub pending_references: bool,
    /// 仅当前窗口实际使用或候选的引用键，随窗口解析更新。
    pub reference_keys: Vec<String>,
    /// 当前投影中待定链接／图片的真实局部源码范围，不以空地址推断就绪状态。
    pub unresolved_references: Vec<Range<usize>>,
    pub references: std::collections::BTreeMap<String, ReferenceTarget>,
    pub ancestors: Vec<AncestorContainer>,
    pub inline_templates: Vec<InlineTemplate>,
}
impl ParseContext {
    pub(crate) fn reference_target_pending(&self, range: &Range<usize>) -> bool {
        self.unresolved_references.binary_search_by_key(&(range.start, range.end), |pending| (pending.start, pending.end)).is_ok()
    }
    pub(crate) fn reference_pending(&self, range: &Range<usize>) -> bool {
        self.unresolved_references.iter().any(|pending| {
            if range.is_empty() { pending.contains(&range.start) }
            else { pending.start < range.end && range.start < pending.end }
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReferenceTarget {
    pub destination: String,
    pub title: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // 局部窗口投影暂不生成容器祖先；保留协议与匹配分支供容器语义使用。
pub enum AncestorContainer {
    Quote,
    ListItem { number: Option<u64> },
    Details { summary: String, open: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presentation {
    Preparing,
    Editable,
    ReadOnly,
    Suspended,
    Failed,
    Detached,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlError {
    InvalidRange,
    InvalidUtf8Boundary,
    NeedsContext(String),
    IndexPending,
    Stale,
    ReadOnly,
    Busy,
    Detached,
    ExternalChange(String),
    HostFailure(String),
    Unsupported(String),
}
impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRange => f.write_str("窗口或编辑范围无效"),
            Self::InvalidUtf8Boundary => f.write_str("位置不在 UTF-8 字符边界"),
            Self::NeedsContext(reason) => write!(f, "窗口上下文未就绪：{reason}"),
            Self::IndexPending => f.write_str("结构索引仍在准备，可重试当前定位"),
            Self::Stale => f.write_str("窗口映射已过期"),
            Self::ReadOnly => f.write_str("窗口当前不可编辑"),
            Self::Busy => f.write_str("窗口仍有组字、草稿或未确认编辑"),
            Self::Detached => f.write_str("窗口已卸载"),
            Self::ExternalChange(reason) => f.write_str(reason),
            Self::HostFailure(reason) => write!(f, "宿主提交失败：{reason}"),
            Self::Unsupported(reason) => write!(f, "当前控件尚不支持：{reason}"),
        }
    }
}
impl std::error::Error for ControlError {}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutStamp {
    pub identity: WindowIdentity,
    pub width: f32,
    pub font_generation: u64,
    pub resource_generation: u64,
    pub zoom: f32,
}

/// GPUI 逻辑像素、当前应用窗口坐标。与 stamp 一起使用，禁止跨代复用。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeometryRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ControlEvent {
    Review(Option<String>),
    ContextMenuOpened,
    CodeViewStateChanged,
    ObjectExit { forward: bool },
    FootnotePreview {
        identity: WindowIdentity,
        label: String,
        tooltip: gpui::WeakEntity<super::footnote_preview::FootnotePreview>,
    },
    QuickInsertChanged,
    QuickInsertChoose(super::quick_insert::QuickInsertAction),
    InsertImages {
        identity: WindowIdentity,
        selection: DocumentSelection,
        inputs: Vec<crate::image_import::ImageInput>,
    },
    Submit(DocumentTransaction),
    /// 事务直接写入会话，确认后重取有界窗口，不在控件里扩张正文投影。
    SubmitRewindow(DocumentTransaction),
    /// 与普通输入共用确认队列，但不生成独立撤销历史。
    SubmitDerived(DocumentTransaction),
    SelectionChanged {
        identity: WindowIdentity,
        selection: DocumentSelection,
        reveal: bool,
    },
    Navigate {
        identity: WindowIdentity,
        source_byte: u64,
        focus: bool,
    },
    EditOutsideWindow {
        identity: WindowIdentity,
        selection: DocumentSelection,
        intent: super::commands::EditIntent,
    },
    Undo,
    Redo,
    SelectAll,
    WindowBoundary {
        identity: WindowIdentity,
        forward: bool,
        extend_selection: bool,
    },
    CursorBoundary {
        identity: WindowIdentity,
        unit: super::navigation::CursorUnit,
        forward: bool,
        extend_selection: bool,
        delete: bool,
    },
    CompleteLogicalLine {
        identity: WindowIdentity,
        selection: DocumentSelection,
        before: bool,
        after: bool,
        include_ending: bool,
    },
    DocumentBoundary { identity: WindowIdentity, end: bool, extend_selection: bool },
    VerticalNavigation { identity: WindowIdentity, down: bool, extend_selection: bool, page: bool },
    OpenLink(String),
    DraftChanged {
        identity: WindowIdentity,
        active: bool,
    },
    EmojiCatalogRequested {
        identity: WindowIdentity,
    },
    ClipboardRequest {
        identity: WindowIdentity,
        selection: DocumentSelection,
        cut: bool,
        format: CopyFormat,
    },
    ResourceUsage {
        identity: WindowIdentity,
        parsed_bytes: usize,
        layout_bytes: usize,
        pending_bytes: usize,
    },
    ResourceDemand {
        identity: WindowIdentity,
        requests: Vec<super::resources::ResourceRequest>,
    },
    Released(WindowIdentity),
    LayoutReady {
        stamp: LayoutStamp,
        height: f32,
    },
    HeightChanged {
        stamp: LayoutStamp,
        height: f32,
    },
    Geometry {
        stamp: LayoutStamp,
        viewport: GeometryRect,
        anchor_byte: u64,
        anchor_y: f32,
        caret: Option<GeometryRect>,
        selection: Vec<GeometryRect>,
    },
    CompositionChanged {
        identity: WindowIdentity,
        active: bool,
    },
    NeedsContext(String),
    Failure(String),
}
