//! Windows.PrintDialog requests the page source through COM when UAC is disabled.
use std::{mem::size_of_val, ptr::null_mut};

use windows::{
    core::{w, Owned, Result},
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, E_INVALIDARG, E_UNEXPECTED, HANDLE, HLOCAL},
        Security::{
            Authorization::{BuildTrusteeWithSidW, SetEntriesInAclW, EXPLICIT_ACCESS_W, GRANT_ACCESS},
            Isolation::DeriveAppContainerSidFromAppContainerName, CreateWellKnownSid, FreeSid,
            GetTokenInformation, InitializeSecurityDescriptor, IsWellKnownSid, SetSecurityDescriptorDacl,
            SetSecurityDescriptorGroup, SetSecurityDescriptorOwner, TokenIntegrityLevel, TokenUser,
            WinHighLabelSid, WinLocalSystemSid, PSECURITY_DESCRIPTOR, PSID, SECURITY_DESCRIPTOR,
            TOKEN_INFORMATION_CLASS, TOKEN_QUERY,
        },
        System::{
            Com::{
                CoInitializeEx, CoInitializeSecurity, CoUninitialize, COINIT_APARTMENTTHREADED,
                COM_RIGHTS_EXECUTE, COM_RIGHTS_EXECUTE_LOCAL, EOAC_NONE, RPC_C_AUTHN_LEVEL,
                RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_AUTHN_LEVEL_NONE, RPC_C_IMP_LEVEL, RPC_C_IMP_LEVEL_IDENTIFY,
            },
            SystemServices::{SECURITY_DESCRIPTOR_REVISION, SE_TOKEN_USER, SE_TOKEN_USER_1},
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    },
};
use windows_registry::{CLASSES_ROOT, LOCAL_MACHINE};

// CoUninitialize must run on the same thread as CoInitializeEx.
pub(crate) struct PrintComApartment(std::marker::PhantomData<*mut ()>);

impl Drop for PrintComApartment {
    fn drop(&mut self) { unsafe { CoUninitialize() } }
}

fn optional_registry_value<T>(value: Result<T>) -> Result<Option<T>> {
    match value {
        Ok(value) => Ok(Some(value)),
        Err(e) if [ERROR_FILE_NOT_FOUND.to_hresult(), ERROR_PATH_NOT_FOUND.to_hresult()].contains(&e.code()) => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) fn initialize() -> Result<Option<PrintComApartment>> {
    let policy = LOCAL_MACHINE.open(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System")?;
    if policy.get_u32("EnableLUA")? != 0 { return Ok(None); }

    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)? };
    let token = unsafe { Owned::new(token) };
    let mut identity = SE_TOKEN_USER::default();
    read_token_sid(*token, TokenIntegrityLevel, &mut identity)?;
    if !unsafe { IsWellKnownSid(identity.Anonymous1.User.Sid, WinHighLabelSid) }.as_bool() {
        return Ok(None);
    }

    // COM uses its own registered AppID or the machine's access list when one exists.
    // Replacing either with the standard local principals would discard the administrator's rules.
    let ole = LOCAL_MACHINE.open(r"SOFTWARE\Microsoft\Ole")?;
    let exe = std::env::current_exe()?;
    let name = exe.file_name().and_then(|name| name.to_str())
        .ok_or(E_INVALIDARG)?;
    if optional_registry_value(ole.get_type("DefaultAccessPermission"))?.is_some()
        || optional_registry_value(ole.get_string("LegacySecureReferences"))?.is_some_and(|v| v.eq_ignore_ascii_case("Y"))
        || optional_registry_value(CLASSES_ROOT.open(format!(r"AppID\{name}")))?.is_some()
    {
        eprintln!("[print] 保留 Windows 管理员配置的 COM 访问策略");
        return Ok(None);
    }
    let authentication = optional_registry_value(ole.get_u32("LegacyAuthenticationLevel"))?
        .map(RPC_C_AUTHN_LEVEL).unwrap_or(RPC_C_AUTHN_LEVEL_DEFAULT);
    if authentication == RPC_C_AUTHN_LEVEL_NONE {
        eprintln!("[print] 当前 COM 配置未启用身份验证，保留系统策略");
        return Ok(None);
    }
    let impersonation = optional_registry_value(ole.get_u32("LegacyImpersonationLevel"))?
        .map(RPC_C_IMP_LEVEL).unwrap_or(RPC_C_IMP_LEVEL_IDENTIFY);

    read_token_sid(*token, TokenUser, &mut identity)?;
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    let apartment = PrintComApartment(std::marker::PhantomData);
    unsafe {
        let package = DeriveAppContainerSidFromAppContainerName(w!("Windows.PrintDialog_cw5n1h2txyewy"))?;
        let result = set_print_access(identity.Anonymous1.User.Sid, package, authentication, impersonation);
        FreeSid(package);
        result?;
    }
    Ok(Some(apartment))
}

fn read_token_sid(token: HANDLE, class: TOKEN_INFORMATION_CLASS, buffer: &mut SE_TOKEN_USER) -> Result<()> {
    // TokenUser and TokenIntegrityLevel each return a SID_AND_ATTRIBUTES followed by the SID.
    let size = size_of_val(buffer) as u32;
    let mut written = 0;
    unsafe { GetTokenInformation(token, class, Some(std::ptr::from_mut(buffer).cast()), size, &mut written) }
}

fn set_print_access(user: PSID, package: PSID, authentication: RPC_C_AUTHN_LEVEL, impersonation: RPC_C_IMP_LEVEL) -> Result<()> {
    let mut system_storage = SE_TOKEN_USER_1::default();
    let system = PSID(std::ptr::from_mut(&mut system_storage).cast());
    let mut size = size_of_val(&system_storage) as u32;
    unsafe {
        CreateWellKnownSid(WinLocalSystemSid, None, Some(system), &mut size)?;
        let entries = [user, system, package].map(|sid| {
            let mut entry = EXPLICIT_ACCESS_W {
                grfAccessPermissions: COM_RIGHTS_EXECUTE | COM_RIGHTS_EXECUTE_LOCAL,
                grfAccessMode: GRANT_ACCESS,
                ..Default::default()
            };
            BuildTrusteeWithSidW(&mut entry.Trustee, Some(sid));
            entry
        });
        let mut acl = null_mut();
        SetEntriesInAclW(Some(&entries), None, &mut acl).ok()?;
        let acl = std::ptr::NonNull::new(acl).ok_or(E_UNEXPECTED)?;
        let _acl = Owned::new(HLOCAL(acl.as_ptr().cast()));
        let mut descriptor = SECURITY_DESCRIPTOR::default();
        let sd = PSECURITY_DESCRIPTOR(std::ptr::from_mut(&mut descriptor).cast());
        InitializeSecurityDescriptor(sd, SECURITY_DESCRIPTOR_REVISION)?;
        SetSecurityDescriptorOwner(sd, Some(system), false)?;
        SetSecurityDescriptorGroup(sd, Some(system), false)?;
        SetSecurityDescriptorDacl(sd, true, Some(acl.as_ptr()), false)?;
        CoInitializeSecurity(Some(sd), -1, None, None, authentication, impersonation, None, EOAC_NONE, None)
    }
}
