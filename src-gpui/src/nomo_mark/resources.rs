//! 仅查询宿主共享资源和报告需求，不进行文件访问、解码或持有独立大型缓存。
use crate::{
    embeds::{EmbedKind, EmbedSpec, EmbedState, EmbedStore},
    images::ImageStore,
};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub enum ResourceRequest {
    Image(PathBuf),
    Embed(EmbedSpec),
}
impl PartialEq for ResourceRequest {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Image(a), Self::Image(b)) => a == b,
            (Self::Embed(a), Self::Embed(b)) => a.key() == b.key(),
            _ => false,
        }
    }
}
pub struct ResourceAdapter<'a> {
    pub images: &'a ImageStore,
    pub embeds: &'a EmbedStore,
    pub em_px: f32,
    pub device_scale: f32,
    pub font_family: &'a str,
    pub dark: bool,
    pub mermaid: crate::embeds::MermaidPalette,
    pub color: [u8; 3],
    pub demands: RefCell<Vec<ResourceRequest>>,
    pub dependencies: RefCell<ResourceDependencies>,
}

#[derive(Default)]
pub struct ResourceDependencies { images: BTreeSet<PathBuf>, embeds: BTreeSet<u64>, bytes: usize, overflow: bool }
impl ResourceDependencies {
    pub(super) fn image(&mut self, path: &Path) -> bool {
        if self.images.contains(path) { return false; }
        let bytes = path.as_os_str().len() + 128;
        if self.bytes + bytes > 256 * 1024 || self.images.len() + self.embeds.len() >= 512 { self.overflow = true; return true; }
        self.bytes += bytes;
        self.images.insert(path.into());
        true
    }
    pub(super) fn embed(&mut self, key: u64) -> bool {
        if self.embeds.contains(&key) { return false; }
        if self.bytes + 48 > 256 * 1024 || self.images.len() + self.embeds.len() >= 512 { self.overflow = true; return true; }
        self.bytes += 48;
        self.embeds.insert(key);
        true
    }
    pub fn estimated_bytes(&self) -> usize {
        self.bytes
    }
    pub(super) fn extend(&mut self, other: &Self) {
        self.overflow |= other.overflow;
        for path in &other.images { self.image(path); }
        for key in &other.embeds { self.embed(*key); }
    }
    pub(super) fn into_images(self) -> impl Iterator<Item = PathBuf> { self.images.into_iter() }
    pub(super) fn image_paths(&self) -> impl Iterator<Item = PathBuf> + '_ { self.images.iter().cloned() }
    pub(super) fn has_images(&self) -> bool { self.overflow || !self.images.is_empty() }
    pub(super) fn keeps_image(&self, path: &Path) -> bool { self.overflow || self.images.contains(path) }
    pub(super) fn keeps_embed(&self, key: u64) -> bool { self.overflow || self.embeds.contains(&key) }
    pub fn generation(&self, images: &ImageStore, embeds: &EmbedStore) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        if self.overflow { (images.generation,embeds.generation).hash(&mut hash); }
        for path in &self.images { path.hash(&mut hash); images.version(path).hash(&mut hash); }
        for key in &self.embeds {
            key.hash(&mut hash);
            match embeds.state(*key) {
                Some(EmbedState::Ready(info)) => { 1u8.hash(&mut hash); (info.width.to_bits(),info.height.to_bits(),info.depth.to_bits()).hash(&mut hash); }
                Some(EmbedState::Failed(message)) => { 2u8.hash(&mut hash); message.hash(&mut hash); }
                Some(EmbedState::Pending) => 0u8.hash(&mut hash),
                None => { 3u8.hash(&mut hash); embeds.generation.hash(&mut hash); }
            }
        }
        hash.finish()
    }
}
impl ResourceAdapter<'_> {
    pub fn image_size(&self, path: &Path) -> Option<(u32, u32)> {
        let first = self.dependencies.borrow_mut().image(path);
        let size = self.images.size(path);
        if first && size.is_none() && !self.images.is_pending_or_known(path) {
            self.demands.borrow_mut().push(ResourceRequest::Image(path.into()));
        }
        size
    }
    pub fn embed(&self, kind: EmbedKind, source: &str) -> (u64, EmbedState) {
        let spec = EmbedSpec {
            kind: kind.with_palette(self.mermaid),
            source: source.into(),
            em_px: self.em_px,
            device_scale: self.device_scale,
            font_family: self.font_family.into(),
            dark: self.dark,
            color: self.color,
        };
        let key = spec.key();
        let first = self.dependencies.borrow_mut().embed(key);
        let state = self.embeds.state(key);
        let fallback = if state.is_none() || matches!(state, Some(EmbedState::Pending)) {
            self.embeds.scaled_fallback(&spec)
        } else { None };
        if state.is_none() && first { self.demands.borrow_mut().push(ResourceRequest::Embed(spec)); }
        if let Some((fallback_key, info)) = fallback {
            // 同时跟踪目标键：高清结果完成后必须重新布局并切换到目标位图。
            self.dependencies.borrow_mut().embed(fallback_key);
            (fallback_key, EmbedState::Ready(info))
        } else { (key, state.unwrap_or(EmbedState::Pending)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_owners_merge_shared_keys_and_fail_closed_on_overflow() {
        let mut first = ResourceDependencies::default();
        first.image(Path::new("shared.png")); first.embed(1);
        let mut second = ResourceDependencies::default();
        second.image(Path::new("shared.png")); second.embed(2);
        let mut live = ResourceDependencies::default();
        live.extend(&first); live.extend(&second);
        assert_eq!((live.images.len(), live.embeds.len()), (1, 2));
        assert!(!live.keeps_embed(3));
        let mut remaining = ResourceDependencies::default();
        remaining.extend(&second);
        assert!(remaining.keeps_image(Path::new("shared.png")));
        assert!(!remaining.keeps_embed(1));
        for key in 0..1024 { remaining.embed(key); }
        assert!(remaining.estimated_bytes() <= 256 * 1024);
        assert!(remaining.images.len() + remaining.embeds.len() <= 512);
        assert!(remaining.keeps_embed(u64::MAX));
        assert!(remaining.keeps_image(Path::new("untracked.png")));
    }
}
