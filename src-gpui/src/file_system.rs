//! 同目录原子写入。文档的桌面兼容处理不影响配置、导出和会话文件。
use std::{fs::{self,OpenOptions},io::Write,path::{Path,PathBuf},process,time::{SystemTime,UNIX_EPOCH}};

pub(crate) fn write_file_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_file_atomically_with(path, |writer| writer.write_all(bytes).map_err(|error| error.to_string()))
}

/// 完整快照流式写入；仅在编码、写入和同步全部成功后替换目标。
pub(crate) fn write_file_atomically_with(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> Result<(), String>,
) -> Result<(), String> {
    write_file_atomically_checked(path, write, || Ok(()))
}

/// 导出可在临时文件同步完成后、替换目标前再次检查取消状态。
pub(crate) fn write_file_atomically_checked(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> Result<(), String>,
    before_replace: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    write_atomically(path, write, before_replace, replace_file)
}

#[cfg(windows)]
mod desktop;

/// 仅用于本地文档覆盖。新建、WebDAV 和非文档写入由各自的调用方处理。
pub(crate) fn write_document_atomically_checked(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> Result<(), String>,
    before_replace: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    #[cfg(windows)]
    if let Some(mut temp) = desktop::open_temp(path) {
        write_and_sync(&mut temp, write)?;
        return desktop::replace(path, temp, before_replace);
    }
    write_file_atomically_checked(path, write, before_replace)
}

pub(crate) fn write_new_file_atomically_with(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> Result<(), String>,
) -> Result<(), String> {
    write_atomically(path, write, || Ok(()), rename_no_replace)
}

fn write_and_sync(
    file: &mut fs::File,
    write: impl FnOnce(&mut fs::File) -> Result<(), String>,
) -> Result<(), String> {
    write(file).map_err(|error| format!("写入临时保存文件失败：{error}"))?;
    file.sync_all().map_err(|error| format!("同步临时保存文件失败：{error}"))
}

fn write_atomically(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> Result<(), String>,
    before_replace: impl FnOnce() -> Result<(), String>,
    publish: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|value| !value.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temp_path = unique_temp_path(parent, path);

    let mut temp_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .map_err(|error| format!("创建临时保存文件失败：{error}"))?;

    let result = write_and_sync(&mut temp_file, write);
    drop(temp_file);

    if let Err(error) = result.and_then(|()| before_replace()) {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    if let Err(error) = publish(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(format!("保存文件失败：{error}"));
    }

    sync_parent_dir(parent);
    Ok(())
}

fn unique_temp_path(parent: &Path, target: &Path) -> PathBuf {
    let file_name = target
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("document.md");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    parent.join(format!(".{file_name}.{}.{}.tmp", process::id(), nonce))
}

#[cfg(target_os = "windows")]
fn replace_file(temp_path: &Path, target_path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let mut from: Vec<u16> = temp_path.as_os_str().encode_wide().collect();
    from.push(0);
    let mut to: Vec<u16> = target_path.as_os_str().encode_wide().collect();
    to.push(0);

    let result = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(target_os = "windows"))]
fn replace_file(temp_path: &Path, target_path: &Path) -> std::io::Result<()> {
    fs::rename(temp_path, target_path)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sync_parent_dir(parent: &Path) {
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn sync_parent_dir(_parent: &Path) {}

#[cfg(target_os = "windows")]
pub(crate) fn rename_no_replace(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" { fn MoveFileW(existing: *const u16, new: *const u16) -> i32; }
    let from: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = destination.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } != 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(target_os = "linux")]
pub(crate) fn rename_no_replace(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" { fn renameat2(oldfd: i32, old: *const i8, newfd: i32, new: *const i8, flags: u32) -> i32; }
    let from = std::ffi::CString::new(source.as_os_str().as_bytes())?;
    let to = std::ffi::CString::new(destination.as_os_str().as_bytes())?;
    if unsafe { renameat2(-100, from.as_ptr(), -100, to.as_ptr(), 1) } == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(target_os = "macos")]
pub(crate) fn rename_no_replace(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" { fn renamex_np(old: *const i8, new: *const i8, flags: u32) -> i32; }
    let from = std::ffi::CString::new(source.as_os_str().as_bytes())?;
    let to = std::ffi::CString::new(destination.as_os_str().as_bytes())?;
    if unsafe { renamex_np(from.as_ptr(), to.as_ptr(), 4) } == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}
