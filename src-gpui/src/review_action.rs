//! 侧栏编辑以创建草稿时的文档与修订为准，不能把旧选区应用到新正文。
use std::ops::Range;

#[derive(Clone, Debug)]
pub(crate) struct Target {
    pub document: String,
    pub revision: u64,
    pub range: Range<u64>,
    pub paragraph: bool,
}

pub(crate) enum Change {
    Add(Target, String),
    Edit(String, String),
    Delete(String),
    Resolve(String, bool),
    Reattach(String, Target),
}
