//! 桌面上覆盖同名文件时，NTFS 用硬链接替换只通知目标已修改。
//! 直接移动临时文件会通知删除和改名，资源管理器可能给图标重新分配位置。
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Seek},
    mem::{offset_of, size_of},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows::Win32::{
    System::{Com::CoTaskMemFree, SystemServices::FILE_SUPPORTS_HARD_LINKS},
    UI::Shell::{FOLDERID_Desktop, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath},
};
use windows_sys::{
    Wdk::Storage::FileSystem::{FILE_LINK_INFORMATION, FileLinkInformation, NtSetInformationFile},
    Win32::{
        Foundation::{
            ERROR_CLOUD_FILE_NOT_UNDER_SYNC_ROOT, ERROR_INVALID_FUNCTION, ERROR_NOT_A_CLOUD_FILE,
            FreeLibrary, HANDLE, NTSTATUS, RtlNtStatusToDosError, STATUS_CLOUD_FILE_INCOMPATIBLE_HARDLINKS,
            STATUS_INVALID_DEVICE_REQUEST, STATUS_INVALID_INFO_CLASS, STATUS_NOT_IMPLEMENTED,
            STATUS_NOT_SUPPORTED, STATUS_SUCCESS,
        },
        Storage::{
            CloudFilters::{CF_SYNC_ROOT_BASIC_INFO, CF_SYNC_ROOT_INFO_BASIC},
            FileSystem::{
                FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_DELETE_ON_CLOSE,
                FILE_FLAG_WRITE_THROUGH, FILE_NAME_OPENED, GetFinalPathNameByHandleW,
                GetVolumeInformationByHandleW, VOLUME_NAME_GUID,
            },
        },
        System::{
            IO::IO_STATUS_BLOCK,
            LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        },
    },
};

fn desktop_path() -> Option<PathBuf> {
    // 桌面可以被迁移。按保存时的已知文件夹判断，不把旧路径缓存到进程退出。
    let raw = unsafe { SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DONT_VERIFY, None) }.ok()?;
    // SAFETY: 成功返回的宽字符串由系统分配，复制后用匹配的分配器释放。
    let path = unsafe { std::ffi::OsString::from_wide(raw.as_wide()) };
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    let path = PathBuf::from(path);
    if !path.is_absolute() || path.as_os_str().as_encoded_bytes().starts_with(br"\\") {
        return None;
    }
    fs::canonicalize(path).ok()
}

fn local_ntfs(file: &File) -> bool {
    let handle = file.as_raw_handle();
    let mut flags = 0;
    let mut name = [0u16; 32];
    // SAFETY: 句柄由借用的 File 持有。卷 GUID 只查询长度，其他缓冲区长度与类型匹配。
    unsafe {
        // 映射的网络盘也可以有盘符，但网络共享没有本地卷 GUID。
        if GetFinalPathNameByHandleW(handle, null_mut(), 0, VOLUME_NAME_GUID | FILE_NAME_OPENED) == 0 {
            return false;
        }
        if GetVolumeInformationByHandleW(
            handle, null_mut(), 0, null_mut(), null_mut(), &mut flags, name.as_mut_ptr(), name.len() as u32,
        ) == 0 || flags & FILE_SUPPORTS_HARD_LINKS == 0
            || !name[..5].iter().copied().eq("NTFS\0".encode_utf16())
        {
            return false;
        }
    }
    outside_sync_root(handle)
}

// 已下载到本地的同步文件也可能不带占位标记。按需查询，避免旧系统缺少 cldapi 时影响启动。
fn outside_sync_root(handle: HANDLE) -> bool {
    type Query = unsafe extern "system" fn(HANDLE, i32, *mut std::ffi::c_void, u32, *mut u32) -> i32;
    let mut info = CF_SYNC_ROOT_BASIC_INFO::default();
    // SAFETY: 仅从系统目录加载，签名对应 CfGetSyncRootInfoByHandle，在释放模块前完成调用。
    let result = unsafe {
        let dll = LoadLibraryExW(windows_sys::w!("cldapi.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if dll.is_null() { return false; }
        let result = GetProcAddress(dll, windows_sys::s!("CfGetSyncRootInfoByHandle")).map(|proc| {
            let query: Query = std::mem::transmute(proc);
            query(handle, CF_SYNC_ROOT_INFO_BASIC, (&mut info as *mut CF_SYNC_ROOT_BASIC_INFO).cast(),
                size_of::<CF_SYNC_ROOT_BASIC_INFO>() as u32, null_mut())
        });
        FreeLibrary(dll);
        result
    };
    // 未挂载云文件筛选器的本地卷返回 ERROR_INVALID_FUNCTION。其他未知结果沿用普通保存。
    [ERROR_INVALID_FUNCTION, ERROR_NOT_A_CLOUD_FILE, ERROR_CLOUD_FILE_NOT_UNDER_SYNC_ROOT]
        .into_iter().any(|code| result == Some(windows_core::HRESULT::from_win32(code).0))
}

pub(super) fn open_temp(target: &Path) -> Option<File> {
    let desktop = desktop_path()?;
    if !existing_child(target, &desktop) || !local_ntfs(&File::open(target).ok()?) {
        return None;
    }
    create_temp(target, &desktop).ok()
}

// 会话已将目标规范化。只匹配桌面根目录下已有的普通文件。
fn existing_child(target: &Path, desktop: &Path) -> bool {
    if target.parent() != Some(desktop) { return false; }
    let Ok(meta) = fs::symlink_metadata(target) else { return false; };
    let Ok(parent) = fs::symlink_metadata(desktop) else { return false; };
    let attrs = meta.file_attributes() | parent.file_attributes();
    meta.is_file() && attrs & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE) == 0
}

fn create_temp(target: &Path, desktop: &Path) -> io::Result<File> {
    // 句柄独占临时名。进程退出或保存失败也由系统清理，成功后只留下正式文件名。
    OpenOptions::new().create_new(true).read(true).write(true).share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_WRITE_THROUGH)
        .open(super::unique_temp_path(desktop, target))
}

pub(super) fn replace(
    target: &Path,
    temp: File,
    mut verify: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    verify()?;
    let name = target.file_name().ok_or("保存路径缺少文件名")?;
    let status = replace_link(&temp, name);
    finish(target, temp, status, verify)
}

fn finish(
    target: &Path,
    mut temp: File,
    status: NTSTATUS,
    verify: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    match status {
        STATUS_SUCCESS => Ok(()),
        STATUS_NOT_SUPPORTED | STATUS_NOT_IMPLEMENTED | STATUS_INVALID_INFO_CLASS
        | STATUS_INVALID_DEVICE_REQUEST | STATUS_CLOUD_FILE_INCOMPATIBLE_HARDLINKS => {
            // 卷支持硬链接但实际策略拒绝时，原临时名会随句柄关闭而消失，不能直接改名。
            // 复用已编码字节，复制完成后再次校验外部修改，不重复生成保存意图。
            super::write_file_atomically_checked(target, |out| {
                temp.rewind().and_then(|_| io::copy(&mut temp, out))
                    .map(|_| ()).map_err(|e| e.to_string())
            }, verify)
        }
        _ => {
            let error = io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32);
            Err(format!("保存文件失败：{error}"))
        }
    }
}

fn replace_link(temp: &File, name: &std::ffi::OsStr) -> NTSTATUS {
    let name: Vec<_> = name.encode_wide().collect();
    let bytes = size_of_val(name.as_slice());
    let len = size_of::<FILE_LINK_INFORMATION>() + bytes;
    let mut data = vec![0usize; len.div_ceil(size_of::<usize>())];
    let base = data.as_mut_ptr();
    let info = base.cast::<FILE_LINK_INFORMATION>();
    let mut iosb = IO_STATUS_BLOCK::default();
    // SAFETY: 缓冲区按指针对齐并预留完整 UTF-16 文件名。RootDirectory 为空时单个
    // 文件名相对源文件所在目录解析。同步句柄在请求结束前保持有效。
    unsafe {
        (*info).Anonymous.ReplaceIfExists = true;
        (*info).FileNameLength = bytes as u32;
        let dst = base.cast::<u8>().add(offset_of!(FILE_LINK_INFORMATION, FileName));
        std::ptr::copy_nonoverlapping(name.as_ptr(), dst.cast::<u16>(), name.len());
        NtSetInformationFile(temp.as_raw_handle(), &mut iosb, info.cast(), len as u32, FileLinkInformation)
    }
}

#[cfg(test)]
mod tests;
