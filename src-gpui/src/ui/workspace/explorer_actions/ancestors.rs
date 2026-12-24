use crate::webdav;
use std::path::Path;

pub(super) fn ancestors(root: &Path) -> impl Iterator<Item = &Path> {
    // 离线或断开连接时仍按逻辑挂载根截断，不展示它上面的连接标识和应用数据目录。
    let levels = if webdav::is_remote(root) {
        root.ancestors().position(webdav::is_root).unwrap_or(0)
    } else {
        usize::MAX
    };
    root.ancestors()
        .skip(1)
        .take(levels)
        .filter(|path| !path.as_os_str().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_parents_end_at_the_filesystem_root() {
        let drive = Path::new(if cfg!(windows) { r"\\?\C:\" } else { "/" });
        let notes = drive.join("文稿");
        let trips = notes.join("旅行");
        assert!(ancestors(&trips.join("照片")).eq([trips.as_path(), notes.as_path(), drive]));
        assert!(ancestors(drive).next().is_none());
        assert!(ancestors(Path::new("文稿")).next().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn network_parents_end_at_the_share() {
        let share = Path::new(r"\\server\share\");
        assert!(ancestors(&share.join("notes")).eq([share]));
        assert!(ancestors(share).next().is_none());
    }

    #[test]
    fn disconnected_webdav_parents_stop_at_the_mount() {
        let mount = webdav::Config {
            address: "https://example.invalid/dav/".into(),
            root: "文稿".into(),
            ..Default::default()
        }.workspace().unwrap();
        let trips = mount.join("旅行");
        assert!(ancestors(&trips.join("照片")).eq([trips.as_path(), mount.as_path()]));
        assert!(ancestors(&mount).next().is_none());
        assert!(ancestors(mount.parent().unwrap()).next().is_none());
    }
}
