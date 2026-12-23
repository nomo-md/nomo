use super::*;
use std::io::Write;
use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("随记 📝.md");
    fs::write(&path, b"old").unwrap();
    (dir, path)
}

fn stage(target: &Path) -> File {
    let mut temp = create_temp(target, target.parent().unwrap()).unwrap();
    super::super::write_and_sync(&mut temp, |out| {
        out.write_all(b"new").map_err(|e| e.to_string())
    }).unwrap();
    temp
}

fn check_only_file(path: &Path, expected: &[u8]) {
    assert_eq!(fs::read(path).unwrap(), expected);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn only_existing_direct_children_are_eligible() {
    let (dir, target) = fixture();
    let root = dir.path();
    assert!(existing_child(&target, root));
    assert!(!existing_child(&root.join("missing.md"), root));
    let sub = root.join("notes");
    fs::create_dir(&sub).unwrap();
    assert!(!existing_child(&sub, root));
    let nested = sub.join("note.md");
    fs::write(&nested, b"nested").unwrap();
    assert!(!existing_child(&nested, root));
    assert!(!existing_child(&target, &sub));
}

#[test]
fn publishes_only_after_verification_and_removes_temporary_name() {
    let (_dir, target) = fixture();
    // 非本地 NTFS 的 Windows 临时目录仍要走原保存流程。
    if !local_ntfs(&File::open(&target).unwrap()) {
        super::super::write_document_atomically_checked(&target, |out| {
            out.write_all(b"new").map_err(|e| e.to_string())
        }, || Ok(())).unwrap();
        check_only_file(&target, b"new");
        return;
    }
    let mut checked = 0;
    replace(&target, stage(&target), || {
        checked += 1;
        assert_eq!(fs::read(&target).unwrap(), b"old");
        Ok(())
    }).unwrap();
    assert_eq!(checked, 1);
    check_only_file(&target, b"new");

    let file = File::open(&target).unwrap();
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: 输出结构在同步查询期间有效。
    assert_ne!(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) }, 0);
    assert_eq!(info.nNumberOfLinks, 1);
}

#[test]
fn external_change_and_occupied_target_are_not_overwritten() {
    let (_dir, target) = fixture();
    let result = replace(&target, stage(&target), || {
        fs::write(&target, b"external").unwrap();
        Err("conflict".into())
    });
    assert_eq!(result.unwrap_err(), "conflict");
    check_only_file(&target, b"external");

    let temp = stage(&target);
    let lock = OpenOptions::new().read(true).share_mode(0).open(&target).unwrap();
    assert!(replace(&target, temp, || Ok(())).is_err());
    drop(lock);
    check_only_file(&target, b"external");
}

#[test]
fn unsupported_link_reuses_bytes_and_rechecks_before_fallback() {
    let (_dir, target) = fixture();
    let result = finish(&target, stage(&target), STATUS_CLOUD_FILE_INCOMPATIBLE_HARDLINKS, || {
        fs::write(&target, b"external").unwrap();
        Err("conflict".into())
    });
    assert_eq!(result.unwrap_err(), "conflict");
    check_only_file(&target, b"external");

    finish(&target, stage(&target), STATUS_NOT_SUPPORTED, || Ok(())).unwrap();
    check_only_file(&target, b"new");
}

#[test]
fn access_denied_never_retries_publication() {
    let (_dir, target) = fixture();
    let status = windows_sys::Win32::Foundation::STATUS_ACCESS_DENIED;
    assert!(finish(&target, stage(&target), status, || panic!("unexpected retry")).is_err());
    check_only_file(&target, b"old");
}

#[test]
fn partial_write_is_discarded_without_touching_the_document() {
    let (_dir, target) = fixture();
    let mut temp = create_temp(&target, target.parent().unwrap()).unwrap();
    let result = super::super::write_and_sync(&mut temp, |out| {
        out.write_all(b"partial").unwrap();
        Err("write failed".into())
    });
    assert!(result.is_err());
    drop(temp);
    check_only_file(&target, b"old");
}
