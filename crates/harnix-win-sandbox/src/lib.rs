//! Windows 原生沙箱底层封装（AppContainer + Job Object）。
//!
//! 该 crate 按 D57 补注单独承载平台 `unsafe`，仅暴露最小进程控制接口；
//! 所有策略与降级门控仍留在 `harnix-agent` 的 `SandboxPolicy` 中。
#![cfg(windows)]
#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, GetLastError, HANDLE, HANDLE_FLAG_INHERIT, HLOCAL,
    INVALID_HANDLE_VALUE, LocalFree, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Globalization::{GetOEMCP, MultiByteToWideChar};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, SE_FILE_OBJECT,
    SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_REVISION, ACL_SIZE_INFORMATION, AclSizeInformation,
    AddAccessAllowedAceEx, AddAccessDeniedAceEx, AddAce, DACL_SECURITY_INFORMATION,
    DeriveCapabilitySidsFromName, EqualSid, FreeSid, GetAce, GetAclInformation, GetLengthSid,
    GetSidIdentifierAuthority, GetSidSubAuthority, GetSidSubAuthorityCount, InitializeAcl,
    InitializeSecurityDescriptor, NO_INHERITANCE, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_CAPABILITIES, SECURITY_DESCRIPTOR, SID_AND_ATTRIBUTES,
    SUB_CONTAINERS_AND_OBJECTS_INHERIT, SetFileSecurityW, SetSecurityDescriptorDacl,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_DELETE_CHILD, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};

struct OwnedSid(PSID);

impl OwnedSid {
    fn as_psid(&self) -> PSID {
        self.0
    }
}

impl Drop for OwnedSid {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                FreeSid(self.0);
            }
        }
    }
}

struct OwnedHandle(HANDLE);

// HANDLE 是内核对象句柄，可在进程内跨线程移动/共享（由 WinChild 的 Mutex 保护可变状态）。
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// 运行在 AppContainer 内的子进程句柄、输出管道与 Job Object。
pub struct WinChild {
    process: OwnedHandle,
    job: OwnedHandle,
    pid: u32,
    stdin: Option<File>,
    stdout: Option<File>,
    stderr: Option<File>,
    exit_code: Option<i32>,
}

impl WinChild {
    pub fn id(&self) -> u32 {
        self.pid
    }

    pub fn take_stdin(&mut self) -> Option<File> {
        self.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<File> {
        self.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<File> {
        self.stderr.take()
    }

    pub fn try_wait(&mut self) -> io::Result<Option<i32>> {
        if let Some(code) = self.exit_code {
            return Ok(Some(code));
        }
        let rc = unsafe { WaitForSingleObject(self.process.0, 0) };
        if rc == WAIT_OBJECT_0 {
            let code = get_exit_code(self.process.0)?;
            self.exit_code = Some(code);
            Ok(Some(code))
        } else if rc == WAIT_TIMEOUT {
            Ok(None)
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn wait(&mut self) -> io::Result<i32> {
        if let Some(code) = self.exit_code {
            return Ok(code);
        }
        let rc = unsafe { WaitForSingleObject(self.process.0, u32::MAX) };
        if rc != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        let code = get_exit_code(self.process.0)?;
        self.exit_code = Some(code);
        Ok(code)
    }

    pub fn kill(&mut self) -> io::Result<()> {
        // 即使主进程已退出，Job Object 中仍可能有继承管道的后代进程；
        // 必须继续 TerminateJobObject，否则等待管道 EOF 的读取线程会一直阻塞。
        unsafe {
            TerminateJobObject(self.job.0, 1);
            TerminateProcess(self.process.0, 1);
        }
        Ok(())
    }
}

impl Drop for WinChild {
    fn drop(&mut self) {
        if self.exit_code.is_none() {
            unsafe {
                TerminateJobObject(self.job.0, 1);
                TerminateProcess(self.process.0, 1);
            }
        }
    }
}

fn get_exit_code(process: HANDLE) -> io::Result<i32> {
    let mut code = 0u32;
    let ok = unsafe { GetExitCodeProcess(process, &mut code) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(code as i32)
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn plain_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// 把 Windows 子进程管道输出解码为文本。
///
/// 合法 UTF-8 原样保留；否则按系统 OEM 代码页解码。`cmd.exe` 等系统工具在中文
/// Windows 上输出 GBK（OEM 936），直接按 UTF-8 有损解码会变成乱码。
pub fn decode_console_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let len = bytes.len().min(i32::MAX as usize) as i32;
    let cp = unsafe { GetOEMCP() };
    let needed = unsafe { MultiByteToWideChar(cp, 0, bytes.as_ptr(), len, ptr::null_mut(), 0) };
    if needed <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut wide = vec![0u16; needed as usize];
    let written =
        unsafe { MultiByteToWideChar(cp, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), needed) };
    if written <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    wide.truncate(written as usize);
    String::from_utf16_lossy(&wide)
}

fn profile_name(workspace_root: &Path) -> String {
    // 使用固定的 FNV-1a，避免 std DefaultHasher 算法随 Rust 版本变化导致同一工作区
    // 生成不同的 AppContainer profile 名与 SID。
    let normalized = plain_path(workspace_root)
        .to_string_lossy()
        .replace('/', "\\")
        .to_lowercase();
    let normalized = normalized.trim_end_matches(['\\', '/']);
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("harnix.sb.{hash:016x}")
}

/// 全机器共享的只读工具链能力 SID：只授予用户工具目录的读/执行 ACE，
/// 这样每个工作区的 AppContainer profile 不需要重复对 .rustup/Git 等大目录做 ACL 传播。
fn tool_capability_sid() -> PSID {
    static SID: OnceLock<usize> = OnceLock::new();
    *SID.get_or_init(|| {
        let name_w = wide(OsStr::new("harnix.sandbox.tools.read"));
        let mut group_sids: *mut PSID = ptr::null_mut();
        let mut group_count = 0u32;
        let mut cap_sids: *mut PSID = ptr::null_mut();
        let mut cap_count = 0u32;
        let ok = unsafe {
            DeriveCapabilitySidsFromName(
                name_w.as_ptr(),
                &mut group_sids,
                &mut group_count,
                &mut cap_sids,
                &mut cap_count,
            )
        };
        // 进程生命周期内缓存该能力 SID（内存由 API 分配，至多几十字节，不再释放）。
        if ok != 0 && !cap_sids.is_null() && cap_count > 0 {
            unsafe { *cap_sids as usize }
        } else {
            0
        }
    }) as PSID
}

fn well_known_capability_sids() -> [PSID; 3] {
    static SIDS: OnceLock<[usize; 3]> = OnceLock::new();
    let cached = SIDS.get_or_init(|| {
        let names = [
            "S-1-15-3-1", // internetClient
            "S-1-15-3-2", // internetClientServer
            "S-1-15-3-3", // privateNetworkClientServer
        ];
        let mut result = [0usize; 3];
        for (i, name) in names.iter().enumerate() {
            let name_w = wide(OsStr::new(name));
            let mut sid: PSID = ptr::null_mut();
            let ok = unsafe { ConvertStringSidToSidW(name_w.as_ptr(), &mut sid) };
            if ok != 0 && !sid.is_null() {
                result[i] = sid as usize;
            }
        }
        result
    });
    [cached[0] as PSID, cached[1] as PSID, cached[2] as PSID]
}

/// AppContainer package SID 形如 `S-1-15-2-...`（含 ALL APPLICATION PACKAGES、
/// ALL RESTRICTED APPLICATION PACKAGES 以及其他工作区 profile）。
fn is_appcontainer_package_sid(sid: PSID) -> bool {
    if sid.is_null() {
        return false;
    }
    unsafe {
        let authority = GetSidIdentifierAuthority(sid);
        if authority.is_null() || (*authority).Value != [0, 0, 0, 0, 0, 15] {
            return false;
        }
        let count = GetSidSubAuthorityCount(sid);
        if count.is_null() || *count < 1 {
            return false;
        }
        let package_rid = GetSidSubAuthority(sid, 0);
        !package_rid.is_null() && *package_rid == 2
    }
}

fn plugin_profile_name(package_dir: &Path, private_dir: &Path) -> String {
    let mut hasher = sha2::Sha256::new();
    use sha2::Digest;
    for p in [package_dir, private_dir] {
        let normalized = plain_path(p)
            .to_string_lossy()
            .replace('/', "\\")
            .to_lowercase();
        hasher.update(normalized.trim_end_matches(['\\', '/']).as_bytes());
        hasher.update(b"\0");
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("harnix.pl.{hex}")
}

fn ensure_profile_sid(workspace_root: &Path) -> Result<OwnedSid, String> {
    let name = profile_name(workspace_root);
    ensure_named_profile_sid(&name, "Harnix Sandbox", "Harnix isolated command sandbox")
}

fn ensure_named_profile_sid(name: &str, display: &str, desc: &str) -> Result<OwnedSid, String> {
    let name_w = wide(OsStr::new(name));
    let display_w = wide(OsStr::new(display));
    let desc_w = wide(OsStr::new(desc));
    let mut sid: PSID = ptr::null_mut();
    let hr = unsafe {
        CreateAppContainerProfile(
            name_w.as_ptr(),
            display_w.as_ptr(),
            desc_w.as_ptr(),
            ptr::null(),
            0,
            &mut sid,
        )
    };
    if hr >= 0 && !sid.is_null() {
        return Ok(OwnedSid(sid));
    }
    // ERROR_ALREADY_EXISTS (0x800700B7)：复用已有 profile 的派生 SID。
    if (hr as u32) == 0x8007_00B7 {
        let mut derived: PSID = ptr::null_mut();
        let hr2 =
            unsafe { DeriveAppContainerSidFromAppContainerName(name_w.as_ptr(), &mut derived) };
        if hr2 >= 0 && !derived.is_null() {
            return Ok(OwnedSid(derived));
        }
        return Err(format!(
            "派生 AppContainer SID 失败: HRESULT=0x{:08X}",
            hr2 as u32
        ));
    }
    Err(format!(
        "创建 AppContainer profile 失败: HRESULT=0x{:08X}",
        hr as u32
    ))
}

fn last_win_error(what: &str) -> String {
    format!("{what}: {}", io::Error::last_os_error())
}

fn apply_acl(path: &Path, sid: PSID, entries: &[(u32, i32, u32)]) -> Result<(), String> {
    if entries.is_empty() {
        return Ok(());
    }
    let plain = plain_path(path);
    let path_w = wide(plain.as_os_str());
    let mut old_dacl: *mut ACL = ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let err = unsafe {
        GetNamedSecurityInfoW(
            path_w.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut old_dacl,
            ptr::null_mut(),
            &mut sd,
        )
    };
    if err != ERROR_SUCCESS {
        return Err(format!("读取 {} ACL 失败: 错误码 {}", path.display(), err));
    }
    let mut explicit: Vec<EXPLICIT_ACCESS_W> = entries
        .iter()
        .map(|(mask, mode, inheritance)| EXPLICIT_ACCESS_W {
            grfAccessPermissions: *mask,
            grfAccessMode: *mode,
            grfInheritance: *inheritance,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: ptr::null_mut(),
                MultipleTrusteeOperation: 0,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_USER,
                ptstrName: sid as *mut u16,
            },
        })
        .collect();
    let mut new_dacl: *mut ACL = ptr::null_mut();
    let err = unsafe {
        SetEntriesInAclW(
            explicit.len() as u32,
            explicit.as_ptr(),
            old_dacl,
            &mut new_dacl,
        )
    };
    if err != ERROR_SUCCESS {
        unsafe {
            LocalFree(sd as HLOCAL);
        }
        return Err(format!("合并 {} ACL 失败: 错误码 {}", path.display(), err));
    }
    let err = unsafe {
        SetNamedSecurityInfoW(
            path_w.as_ptr() as *mut u16,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            new_dacl,
            ptr::null_mut(),
        )
    };
    unsafe {
        LocalFree(new_dacl as HLOCAL);
        LocalFree(sd as HLOCAL);
    }
    if err != ERROR_SUCCESS {
        return Err(format!("设置 {} ACL 失败: 错误码 {}", path.display(), err));
    }
    explicit.clear();
    Ok(())
}

/// 重写受保护 DACL：复制原 DACL 中除目标 SID 之外的全部 ACE，
/// 仅按 `entries` 为新 SID 写入明确的允许 ACE（空 entries 即完全无访问权）。
fn rebuild_acl_without_sid(
    path: &Path,
    sid: PSID,
    strip_sids: &[PSID],
    entries: &[(u32, i32, u32)],
) -> Result<(), String> {
    let plain = plain_path(path);
    let path_w = wide(plain.as_os_str());
    let mut old_dacl: *mut ACL = ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let err = unsafe {
        GetNamedSecurityInfoW(
            path_w.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut old_dacl,
            ptr::null_mut(),
            &mut sd,
        )
    };
    if err != ERROR_SUCCESS {
        return Err(format!("读取 {} ACL 失败: 错误码 {}", path.display(), err));
    }
    let old_bytes = if old_dacl.is_null() {
        0usize
    } else {
        let mut info = ACL_SIZE_INFORMATION::default();
        let ok = unsafe {
            GetAclInformation(
                old_dacl,
                &mut info as *mut _ as *mut core::ffi::c_void,
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        };
        if ok == 0 {
            unsafe {
                LocalFree(sd as HLOCAL);
            }
            return Err(format!("读取 {} DACL 大小失败", path.display()));
        }
        info.AclBytesInUse as usize
    };
    let sid_len = unsafe { GetLengthSid(sid) as usize };
    let capacity =
        old_bytes + entries.len() * (std::mem::size_of::<ACE_HEADER>() + 4 + sid_len + 8) + 64;
    let mut new_acl_buf = vec![0u8; capacity];
    let new_acl = new_acl_buf.as_mut_ptr() as *mut ACL;
    let ok = unsafe { InitializeAcl(new_acl, capacity as u32, ACL_REVISION) };
    if ok == 0 {
        unsafe {
            LocalFree(sd as HLOCAL);
        }
        return Err(format!("初始化 {} DACL 失败", path.display()));
    }
    if !old_dacl.is_null() {
        let mut info = ACL_SIZE_INFORMATION::default();
        unsafe {
            GetAclInformation(
                old_dacl,
                &mut info as *mut _ as *mut core::ffi::c_void,
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            );
        }
        for i in 0..info.AceCount {
            let mut ace_ptr: *mut core::ffi::c_void = ptr::null_mut();
            if unsafe { GetAce(old_dacl, i, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
                continue;
            }
            let header = unsafe { *(ace_ptr as *const ACE_HEADER) };
            let mut belongs_to_sid = false;
            let ace_type = header.AceType;
            // ACCESS_ALLOWED_ACE_TYPE = 0, ACCESS_DENIED_ACE_TYPE = 1，二者 SID 偏移一致。
            if ace_type == 0 || ace_type == 1 {
                let ace_sid = unsafe {
                    let ace = ace_ptr as *const ACCESS_ALLOWED_ACE;
                    &(*ace).SidStart as *const u32 as PSID
                };
                belongs_to_sid = strip_sids
                    .iter()
                    .any(|candidate| unsafe { EqualSid(ace_sid, *candidate) } != 0)
                    || is_appcontainer_package_sid(ace_sid);
            }
            if belongs_to_sid {
                continue;
            }
            let added = unsafe {
                AddAce(
                    new_acl,
                    ACL_REVISION,
                    u32::MAX,
                    ace_ptr,
                    header.AceSize as u32,
                )
            };
            if added == 0 {
                unsafe {
                    LocalFree(sd as HLOCAL);
                }
                return Err(format!("复制 {} 现有 ACE 失败", path.display()));
            }
        }
    }
    for (mask, mode, inheritance) in entries {
        let ok = if *mode == GRANT_ACCESS {
            unsafe { AddAccessAllowedAceEx(new_acl, ACL_REVISION, *inheritance, *mask, sid) }
        } else {
            unsafe { AddAccessDeniedAceEx(new_acl, ACL_REVISION, *inheritance, *mask, sid) }
        };
        if ok == 0 {
            unsafe {
                LocalFree(sd as HLOCAL);
            }
            return Err(format!("写入 {} 新 ACE 失败", path.display()));
        }
    }
    let err = unsafe {
        SetNamedSecurityInfoW(
            path_w.as_ptr() as *mut u16,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            new_acl,
            ptr::null_mut(),
        )
    };
    unsafe {
        LocalFree(sd as HLOCAL);
    }
    if err != ERROR_SUCCESS {
        return Err(format!(
            "设置 {} 受保护 DACL 失败: 错误码 {}",
            path.display(),
            err
        ));
    }
    Ok(())
}

const MASK_RW: u32 =
    FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE | FILE_DELETE_CHILD;
const MASK_RO: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
const FILE_TRAVERSE: u32 = 0x0020;
const FILE_READ_ATTRIBUTES: u32 = 0x0080;
const SYNCHRONIZE: u32 = 0x0010_0000;
const MASK_ANCESTOR_TRAVERSE: u32 = FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;

/// 旧式 `SetFileSecurityW` 直接写目录句柄的 DACL，不触发 `SetNamedSecurityInfo` 的整棵子树
/// 继承传播：后者对 `AppData\Local` 这类大目录可能耗时数分钟。仅添加不可继承的 traverse ACE。
fn apply_acl_without_propagation(
    path: &Path,
    sid: PSID,
    entries: &[(u32, i32, u32)],
) -> Result<(), String> {
    if entries.is_empty() {
        return Ok(());
    }
    let plain = plain_path(path);
    let path_w = wide(plain.as_os_str());
    let mut old_dacl: *mut ACL = ptr::null_mut();
    let mut old_sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let err = unsafe {
        GetNamedSecurityInfoW(
            path_w.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut old_dacl,
            ptr::null_mut(),
            &mut old_sd,
        )
    };
    if err != ERROR_SUCCESS {
        return Err(format!("读取 {} ACL 失败: 错误码 {}", path.display(), err));
    }
    let explicit: Vec<EXPLICIT_ACCESS_W> = entries
        .iter()
        .map(|(mask, mode, inheritance)| EXPLICIT_ACCESS_W {
            grfAccessPermissions: *mask,
            grfAccessMode: *mode,
            grfInheritance: *inheritance,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: ptr::null_mut(),
                MultipleTrusteeOperation: 0,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_USER,
                ptstrName: sid as *mut u16,
            },
        })
        .collect();
    let mut new_dacl: *mut ACL = ptr::null_mut();
    let err = unsafe {
        SetEntriesInAclW(
            explicit.len() as u32,
            explicit.as_ptr(),
            old_dacl,
            &mut new_dacl,
        )
    };
    if err != ERROR_SUCCESS {
        unsafe {
            LocalFree(old_sd as HLOCAL);
        }
        return Err(format!("合并 {} ACL 失败: 错误码 {}", path.display(), err));
    }
    let mut sd = SECURITY_DESCRIPTOR::default();
    let ok = unsafe {
        InitializeSecurityDescriptor(
            &mut sd as *mut _ as PSECURITY_DESCRIPTOR,
            1, // SECURITY_DESCRIPTOR_REVISION
        )
    };
    let ok = ok != 0
        && unsafe {
            SetSecurityDescriptorDacl(&mut sd as *mut _ as PSECURITY_DESCRIPTOR, 1, new_dacl, 0)
        } != 0;
    let ok = ok
        && unsafe {
            SetFileSecurityW(
                path_w.as_ptr(),
                DACL_SECURITY_INFORMATION,
                &sd as *const _ as PSECURITY_DESCRIPTOR,
            )
        } != 0;
    let last_err = if ok { 0 } else { unsafe { GetLastError() } };
    unsafe {
        LocalFree(new_dacl as HLOCAL);
        LocalFree(old_sd as HLOCAL);
    }
    if !ok {
        return Err(format!(
            "设置 {} ACL 失败: 错误码 {}",
            path.display(),
            last_err
        ));
    }
    Ok(())
}

fn grant_ancestor_traverse(path: &Path, sid: PSID) {
    let mut current = path.parent();
    while let Some(dir) = current {
        if dir.as_os_str().is_empty() {
            break;
        }
        if !acl_grants(dir, sid, MASK_ANCESTOR_TRAVERSE, false) {
            let _ = apply_acl_without_propagation(
                dir,
                sid,
                &[(MASK_ANCESTOR_TRAVERSE, GRANT_ACCESS, NO_INHERITANCE)],
            );
        }
        current = dir.parent();
    }
}

fn inheritance_for(path: &Path) -> u32 {
    if path.is_dir() {
        SUB_CONTAINERS_AND_OBJECTS_INHERIT
    } else {
        NO_INHERITANCE
    }
}

fn acl_grants(path: &Path, sid: PSID, required_mask: u32, require_inheritance: bool) -> bool {
    let plain = plain_path(path);
    let path_w = wide(plain.as_os_str());
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let err = unsafe {
        GetNamedSecurityInfoW(
            path_w.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut sd,
        )
    };
    if err != ERROR_SUCCESS {
        return false;
    }
    let mut granted = 0u32;
    let mut denied = false;
    let need_inherit = require_inheritance && path.is_dir();
    if !dacl.is_null() {
        let mut info = ACL_SIZE_INFORMATION::default();
        let ok = unsafe {
            GetAclInformation(
                dacl,
                &mut info as *mut _ as *mut core::ffi::c_void,
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        };
        if ok != 0 {
            for i in 0..info.AceCount {
                let mut ace_ptr: *mut core::ffi::c_void = ptr::null_mut();
                if unsafe { GetAce(dacl, i, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
                    continue;
                }
                let ace = unsafe { &*(ace_ptr as *const ACCESS_ALLOWED_ACE) };
                // ACCESS_ALLOWED_ACE_TYPE = 0，ACCESS_DENIED_ACE_TYPE = 1，SID 偏移一致。
                if ace.Header.AceType != 0 && ace.Header.AceType != 1 {
                    continue;
                }
                let ace_sid = &ace.SidStart as *const u32 as PSID;
                if unsafe { EqualSid(ace_sid, sid) } == 0 {
                    continue;
                }
                if ace.Header.AceType == 1 {
                    if (ace.Mask & required_mask) != 0 {
                        denied = true;
                        break;
                    }
                    continue;
                }
                if need_inherit
                    && (ace.Header.AceFlags & (SUB_CONTAINERS_AND_OBJECTS_INHERIT as u8))
                        != SUB_CONTAINERS_AND_OBJECTS_INHERIT as u8
                {
                    continue;
                }
                granted |= ace.Mask;
            }
        }
    }
    unsafe {
        LocalFree(sd as HLOCAL);
    }
    !denied && (granted & required_mask) == required_mask
}

#[allow(clippy::too_many_arguments)]
fn configure_acl(
    workspace_root: &Path,
    scratch_dir: &Path,
    readonly_subpaths: &[PathBuf],
    deny_read_paths: &[PathBuf],
    shared_read_dirs: &[PathBuf],
    workspace_shared_read_dirs: &[PathBuf],
    workspace_read_dirs: &[PathBuf],
    extra_read_files: &[PathBuf],
    sid: PSID,
) -> Result<(), String> {
    let _ = std::fs::create_dir_all(scratch_dir);
    if !workspace_root.is_dir() {
        return Err(format!("工作区目录不存在: {}", workspace_root.display()));
    }
    if !acl_grants(workspace_root, sid, MASK_RW, true) {
        apply_acl(
            workspace_root,
            sid,
            &[(MASK_RW, GRANT_ACCESS, SUB_CONTAINERS_AND_OBJECTS_INHERIT)],
        )?;
    }
    if !acl_grants(scratch_dir, sid, MASK_RW, true) {
        apply_acl(
            scratch_dir,
            sid,
            &[(MASK_RW, GRANT_ACCESS, SUB_CONTAINERS_AND_OBJECTS_INHERIT)],
        )?;
    }

    // 可执行文件所在目录（用户自装工具如 Git/Python/Node）通常没有 ALL APPLICATION PACKAGES
    // 读权限；Git 运行时用全机器共享的能力 SID 做只读授权；其他工具目录只授权当前工作区 SID，
    // 避免把 Downloads 或另一个工作区目录暴露给所有工作区。
    let read_sid = {
        let capability = tool_capability_sid();
        if capability.is_null() {
            sid
        } else {
            capability
        }
    };
    grant_ancestor_traverse(workspace_root, read_sid);
    grant_ancestor_traverse(scratch_dir, read_sid);
    for dir in shared_read_dirs {
        if dir.is_file()
            && !is_system_dir(dir)
            && !path_is_within(dir, workspace_root)
            && !path_is_within(dir, scratch_dir)
        {
            // 单个共享文件（例如 rustup 的 settings.toml）只授权文件自身，不递归目录。
            grant_ancestor_traverse(dir, read_sid);
            if !acl_grants(dir, read_sid, MASK_RO, false) {
                let _ = apply_acl(dir, read_sid, &[(MASK_RO, GRANT_ACCESS, NO_INHERITANCE)]);
            }
        } else if dir.is_dir()
            && !is_system_dir(dir)
            && !path_is_within(dir, workspace_root)
            && !path_is_within(dir, scratch_dir)
        {
            // 工具目录的祖先只需要 traverse，不触发继承传播；对目录树本身的授权应先确认是否已存在，
            // 避免重复 SetNamedSecurityInfoW 传播。共享目录只做增量只读授权，不剥离任何既有 ACE。
            grant_ancestor_traverse(dir, read_sid);
            if !acl_grants(dir, read_sid, MASK_RO, true) {
                let _ = apply_acl(
                    dir,
                    read_sid,
                    &[(MASK_RO, GRANT_ACCESS, inheritance_for(dir))],
                );
            }
        }
    }
    for dir in workspace_shared_read_dirs {
        if dir.is_dir()
            && !is_system_dir(dir)
            && !path_is_within(dir, workspace_root)
            && !path_is_within(dir, scratch_dir)
        {
            // 依赖缓存副本只授权给当前工作区 SID，避免不同工作区的私有依赖互相可见。
            grant_ancestor_traverse(dir, sid);
            if !acl_grants(dir, sid, MASK_RO, true) {
                let _ = apply_acl(
                    dir,
                    sid,
                    &[(MASK_RO, GRANT_ACCESS, SUB_CONTAINERS_AND_OBJECTS_INHERIT)],
                );
            }
        }
    }
    for dir in workspace_read_dirs {
        if dir.is_dir() && !is_system_dir(dir) {
            grant_ancestor_traverse(dir, read_sid);
            if !acl_grants(dir, sid, MASK_RO, true) {
                let _ = apply_acl(dir, sid, &[(MASK_RO, GRANT_ACCESS, inheritance_for(dir))]);
            }
        }
    }
    // 批处理脚本不在工作区/共享工具目录时，只给脚本文件本身授予当前工作区 SID 的 RO ACE，
    // 不把脚本所在目录（可能在 Downloads/桌面等）整棵授权，也不通过共享能力 SID 暴露给其他工作区。
    for file in extra_read_files {
        if file.is_file() && !is_system_dir(file) && !acl_grants(file, sid, MASK_RO, false) {
            grant_ancestor_traverse(file, read_sid);
            let _ = apply_acl(file, sid, &[(MASK_RO, GRANT_ACCESS, NO_INHERITANCE)]);
        }
    }

    // 只读/禁读路径用受保护 DACL 重建：移除当前工作区 SID、共享工具能力 SID 以及所有
    // AppContainer package SID（含宽 ALL APPLICATION PACKAGES 与嵌套/历史工作区 profile），
    // 只保留只读 ACE（或完全移除 SID 的访问权）。每次启动都重建，防止目录被重建后失效。
    let strip_sids = [sid, read_sid];
    for ro in readonly_subpaths {
        if ro.exists() {
            grant_ancestor_traverse(ro, read_sid);
            rebuild_acl_without_sid(
                ro,
                sid,
                &strip_sids,
                &[(MASK_RO, GRANT_ACCESS, inheritance_for(ro))],
            )?;
        }
    }
    for deny in deny_read_paths {
        if deny.exists() {
            rebuild_acl_without_sid(deny, sid, &strip_sids, &[])?;
        }
    }
    Ok(())
}

fn git_root_for_exe(parent: &Path) -> Option<PathBuf> {
    let name = parent.file_name().and_then(|n| n.to_str())?;
    if name.eq_ignore_ascii_case("cmd") {
        let root = parent.parent()?;
        if root.join("mingw64").is_dir() || root.join("usr").is_dir() {
            return Some(root.to_path_buf());
        }
    } else if name.eq_ignore_ascii_case("bin") {
        let mid = parent.parent()?;
        let mid_name = mid.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if mid_name.eq_ignore_ascii_case("usr") || mid_name.eq_ignore_ascii_case("mingw64") {
            let root = mid.parent()?;
            if root.join("cmd").is_dir()
                || root.join("usr").is_dir()
                || root.join("mingw64").is_dir()
            {
                return Some(root.to_path_buf());
            }
        } else if mid.join("cmd").is_dir()
            && (mid.join("usr").is_dir() || mid.join("mingw64").is_dir())
        {
            return Some(mid.to_path_buf());
        }
    }
    None
}

fn split_path_env(path: &str) -> Vec<PathBuf> {
    path.split(';')
        .filter_map(|raw| {
            let cleaned = raw.trim().trim_matches('"').trim();
            (!cleaned.is_empty()).then(|| PathBuf::from(cleaned))
        })
        .collect()
}

fn normalized_path_key(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    plain_path(&resolved)
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn path_is_within(path: &Path, root: &Path) -> bool {
    let path_key = normalized_path_key(path);
    let root_key = normalized_path_key(root);
    path_key == root_key
        || path_key
            .strip_prefix(&root_key)
            .is_some_and(|rest| rest.starts_with('\\'))
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    normalized_path_key(left) == normalized_path_key(right)
}

/// 批处理工具目录的判定：位于工作区时由工作区 RW ACL 覆盖；位于 PATH 中的安装目录，
/// 或带 `node_modules`/`node.exe` 的 npm/Node 运行时目录，允许整目录只读以加载同目录依赖
/// （如 `npx.cmd` 会读取 `%~dp0node.exe` 与 `%~dp0node_modules\...`）。
/// 其他位置（如 Downloads/桌面里的单个 `.cmd`）只授权脚本文件自身。
fn env_value<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

fn path_dir_on_env_path(dir: &Path, env: &[(String, String)]) -> bool {
    let path_value = env_value(env, "PATH")
        .map(str::to_string)
        .or_else(|| std::env::var("PATH").ok());
    path_value.is_some_and(|path| {
        split_path_env(&path)
            .iter()
            .any(|candidate| paths_equal(candidate, dir))
    })
}

fn batch_script_tool_dirs(
    script: &Path,
    workspace_root: &Path,
    env: &[(String, String)],
) -> Vec<PathBuf> {
    let Some(parent) = script.parent() else {
        return Vec::new();
    };
    if path_is_within(parent, workspace_root) {
        return Vec::new();
    }
    let in_path = path_dir_on_env_path(parent, env);
    let has_node_runtime =
        parent.join("node_modules").is_dir() || parent.join("node.exe").is_file();
    let user_profile = env_value(env, "USERPROFILE")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from));
    let broad_root = parent.parent().is_none()
        || user_profile.is_some_and(|profile| paths_equal(&profile, parent));
    if !broad_root && (in_path || has_node_runtime) {
        vec![parent.to_path_buf()]
    } else {
        Vec::new()
    }
}

/// 返回 `(全机器共享工具目录, 仅当前工作区可读的工具目录, 需单独只读授权的根级文件)`。
/// Git、Go、Rust 工具链位于系统目录或 PATH 中的安装目录时才跨工作区共享；
/// 工作区、scratch 或其他任意目录里的同名可执行文件只授予当前工作区 SID，
/// 避免把 Downloads 或另一个工作区目录暴露给所有工作区的沙箱。
fn tool_read_dirs(
    exe: &Path,
    workspace_root: &Path,
    scratch_dir: &Path,
    env: &[(String, String)],
) -> (Vec<PathBuf>, Vec<PathBuf>, Vec<PathBuf>) {
    let mut shared = Vec::new();
    let mut workspace_only = Vec::new();
    let mut extra_files = Vec::new();
    let Some(parent) = exe.parent() else {
        return (shared, workspace_only, extra_files);
    };
    let not_private =
        |root: &Path| !path_is_within(root, workspace_root) && !path_is_within(root, scratch_dir);
    // Git for Windows 只对运行时子目录授权，不对整个安装根目录做继承传播
    // （安装根下的 doc/include/lib 等大目录不需要读权限）；根的 traverse 由祖先遍历授权补齐。
    if let Some(root) = git_root_for_exe(parent) {
        let on_path = path_dir_on_env_path(parent, env)
            || path_dir_on_env_path(&root.join("cmd"), env)
            || path_dir_on_env_path(&root.join("bin"), env)
            || path_dir_on_env_path(&root.join("mingw64").join("bin"), env)
            || path_dir_on_env_path(&root.join("usr").join("bin"), env);
        if not_private(&root) && (is_system_dir(&root) || on_path) {
            let candidates = [
                root.join("cmd"),
                root.join("bin"),
                root.join("etc"),
                root.join("mingw64").join("bin"),
                root.join("mingw64").join("lib"),
                root.join("mingw64").join("libexec"),
                root.join("mingw64").join("etc"),
                root.join("mingw64").join("share").join("git-core"),
                root.join("usr").join("bin"),
                root.join("usr").join("lib"),
                root.join("usr").join("libexec"),
                root.join("usr").join("etc"),
                root.join("usr").join("share").join("git-core"),
            ];
            for dir in candidates {
                if dir.is_dir() {
                    shared.push(dir);
                }
            }
        }
        if shared.is_empty() {
            workspace_only.push(parent.to_path_buf());
        }
    } else if parent
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
        && parent.join("cargo.exe").is_file()
        && parent.join("rustc.exe").is_file()
        && parent
            .parent()
            .is_some_and(|root| root.join("lib").join("rustlib").is_dir())
    {
        // Rust 工具链接口：bin 和 lib 都是运行时必需的只读目录；授权为共享工具只读，
        // 不再放进按工作区重建受保护 DACL 的 readonly_subpaths。
        let root = parent.parent().unwrap();
        let trusted =
            not_private(root) && (is_system_dir(root) || path_dir_on_env_path(parent, env));
        if trusted {
            for name in ["bin", "lib"] {
                let dir = root.join(name);
                if dir.is_dir() {
                    shared.push(dir);
                }
            }
        }
        if shared.is_empty() {
            workspace_only.push(parent.to_path_buf());
        }
    } else if parent
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
        && parent.join("go.exe").is_file()
        && parent
            .parent()
            .is_some_and(|root| root.join("src").is_dir() && root.join("pkg").is_dir())
    {
        let root = parent.parent().unwrap();
        let goroot_env = env_value(env, "GOROOT").map(Path::new);
        let trusted = not_private(root)
            && (is_system_dir(root)
                || path_dir_on_env_path(parent, env)
                || goroot_env.is_some_and(|goroot| paths_equal(goroot, root)));
        if trusted {
            for name in ["bin", "src", "pkg", "lib"] {
                let dir = root.join(name);
                if dir.is_dir() {
                    shared.push(dir);
                }
            }
            // Go 1.21+ 会读取 GOROOT 根目录的 go.env；VERSION 也被部分工具读取。
            for name in ["go.env", "VERSION"] {
                let file = root.join(name);
                if file.is_file() {
                    extra_files.push(file);
                }
            }
        }
        if shared.is_empty() {
            workspace_only.push(parent.to_path_buf());
        }
    } else {
        workspace_only.push(parent.to_path_buf());
    }
    shared.sort();
    shared.dedup();
    workspace_only.sort();
    workspace_only.dedup();
    extra_files.sort();
    extra_files.dedup();
    (shared, workspace_only, extra_files)
}

fn is_system_dir(dir: &Path) -> bool {
    let dir = plain_path(dir).to_string_lossy().to_lowercase();
    for key in ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(root) = std::env::var(key) {
            let root = plain_path(Path::new(&root))
                .to_string_lossy()
                .to_lowercase();
            if !root.is_empty()
                && (dir == root
                    || dir
                        .strip_prefix(&root)
                        .is_some_and(|rest| rest.starts_with('\\') || rest.starts_with('/')))
            {
                return true;
            }
        }
    }
    false
}

fn resolve_program(program: &str, cwd: &Path, env: &[(String, String)]) -> io::Result<PathBuf> {
    let p = Path::new(program);
    if p.is_absolute() {
        return Ok(p.to_path_buf());
    }
    if program.contains('\\') || program.contains('/') {
        let candidate = cwd.join(p);
        if candidate.is_file() {
            return Ok(candidate);
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("找不到可执行程序: {program}"),
        ));
    }
    let exts = env_value(env, "PATHEXT")
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("PATHEXT")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    let mut path_dirs = vec![cwd.to_path_buf()];
    let path_value = env_value(env, "PATH")
        .map(str::to_string)
        .or_else(|| std::env::var("PATH").ok());
    if let Some(path) = path_value {
        path_dirs.extend(split_path_env(&path));
    }
    for dir in &path_dirs {
        let direct = dir.join(program);
        if direct.is_file() {
            return Ok(direct);
        }
        for ext in exts.split(';').filter(|s| !s.is_empty()) {
            let candidate = dir.join(format!("{program}{ext}"));
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("找不到可执行程序: {program}"),
    ))
}

fn quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".into();
    }
    if !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

fn is_batch_script(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

fn cmd_exe_path() -> PathBuf {
    if let Some(comspec) = std::env::var_os("ComSpec") {
        let p = PathBuf::from(comspec);
        if p.is_absolute() && p.is_file() {
            return p;
        }
    }
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let p = root.join("System32").join("cmd.exe");
    if p.is_file() {
        p
    } else {
        PathBuf::from(r"C:\Windows\System32\cmd.exe")
    }
}

fn quote_batch_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".into();
    }
    let needs_quotes = arg.chars().any(|c| {
        c.is_whitespace() || matches!(c, '"' | '&' | '|' | '<' | '>' | '(' | ')' | '^' | '%' | '!')
    });
    if !needs_quotes {
        return arg.to_string();
    }
    format!("\"{}\"", arg.replace('"', "\"\""))
}

/// `CreateProcessW` 不能直接执行 `.bat`/`.cmd`，必须经 `cmd.exe /D /S /C` 启动。
fn build_batch_cmdline(cmd_exe: &Path, script: &Path, args: &[&str]) -> String {
    // 脚本路径始终加引号，避免路径中的空格、&、括号等被 cmd 当作分隔符。
    let mut inner = format!("\"{}\"", script.to_string_lossy());
    for arg in args {
        inner.push(' ');
        inner.push_str(&quote_batch_arg(arg));
    }
    format!(
        "{} /D /S /C \"{}\"",
        quote_arg(&cmd_exe.to_string_lossy()),
        inner
    )
}

fn build_env_block(env: &[(String, String)]) -> Vec<u16> {
    // Windows 环境变量名大小写不敏感：同名变量只保留最后一个，避免父进程 `Path`
    // 与 extra_env 覆盖的 `PATH` 同时出现导致子进程读到旧值。
    let mut deduped: Vec<(&str, &str)> = Vec::new();
    for (key, value) in env.iter().rev() {
        if !deduped
            .iter()
            .any(|(existing, _)| existing.eq_ignore_ascii_case(key))
        {
            deduped.push((key.as_str(), value.as_str()));
        }
    }
    deduped.reverse();
    deduped.sort_by_key(|entry| entry.0.to_uppercase());
    let mut block = Vec::new();
    for (k, v) in deduped {
        for ch in format!("{k}={v}").encode_utf16() {
            block.push(ch);
        }
        block.push(0);
    }
    block.push(0);
    block
}

fn create_inheritable_pipe() -> io::Result<(HANDLE, HANDLE)> {
    let mut read: HANDLE = ptr::null_mut();
    let mut write: HANDLE = ptr::null_mut();
    let ok = unsafe { CreatePipe(&mut read, &mut write, ptr::null(), 0) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((read, write))
}

fn mark_inheritable(handle: HANDLE) -> io::Result<()> {
    let ok = unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn close_handle(handle: HANDLE) {
    if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
        unsafe {
            CloseHandle(handle);
        }
    }
}

/// 预先给空目录本身加上共享只读继承 ACE；之后宿主进程往里写入的文件会自动继承
/// 这份只读权限，不需要对整棵缓存目录做事后递归传播。
pub fn prepare_workspace_shared_read_dir(path: &Path, workspace_root: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|e| format!("创建共享缓存目录 {} 失败: {e}", path.display()))?;
    let sid = ensure_profile_sid(workspace_root)?;
    grant_ancestor_traverse(path, sid.as_psid());
    if !acl_grants(path, sid.as_psid(), MASK_RO, true) {
        apply_acl(
            path,
            sid.as_psid(),
            &[(MASK_RO, GRANT_ACCESS, inheritance_for(path))],
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn spawn(
    workspace_root: &Path,
    scratch_dir: &Path,
    readonly_subpaths: &[PathBuf],
    shared_read_paths: &[PathBuf],
    workspace_shared_read_paths: &[PathBuf],
    deny_read_paths: &[PathBuf],
    cwd: &Path,
    program: &str,
    args: &[&str],
    env: &[(String, String)],
) -> Result<WinChild, String> {
    spawn_inner(
        workspace_root,
        scratch_dir,
        readonly_subpaths,
        shared_read_paths,
        workspace_shared_read_paths,
        deny_read_paths,
        cwd,
        program,
        args,
        env,
        false,
        false,
    )
}

/// 启动保留 stdin 管道的 AppContainer 子进程（MCP stdio 服务使用）。
#[allow(clippy::too_many_arguments)]
pub fn spawn_piped(
    workspace_root: &Path,
    scratch_dir: &Path,
    readonly_subpaths: &[PathBuf],
    shared_read_paths: &[PathBuf],
    workspace_shared_read_paths: &[PathBuf],
    deny_read_paths: &[PathBuf],
    cwd: &Path,
    program: &str,
    args: &[&str],
    env: &[(String, String)],
    allow_network: bool,
) -> Result<WinChild, String> {
    spawn_inner(
        workspace_root,
        scratch_dir,
        readonly_subpaths,
        shared_read_paths,
        workspace_shared_read_paths,
        deny_read_paths,
        cwd,
        program,
        args,
        env,
        true,
        allow_network,
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_inner(
    workspace_root: &Path,
    scratch_dir: &Path,
    readonly_subpaths: &[PathBuf],
    shared_read_paths: &[PathBuf],
    workspace_shared_read_paths: &[PathBuf],
    deny_read_paths: &[PathBuf],
    cwd: &Path,
    program: &str,
    args: &[&str],
    env: &[(String, String)],
    piped_stdin: bool,
    allow_network: bool,
) -> Result<WinChild, String> {
    let resolved_exe = plain_path(
        &resolve_program(program, cwd, env).map_err(|e| format!("解析程序 {program} 失败: {e}"))?,
    );
    let batch_script = is_batch_script(&resolved_exe);
    let launch_exe = if batch_script {
        cmd_exe_path()
    } else {
        resolved_exe.clone()
    };
    let sid = ensure_profile_sid(workspace_root)?;
    let (mut shared_read_dirs, workspace_read_dirs, extra_read_files) = if batch_script {
        // .cmd/.bat 是脚本而非可执行映像：默认只授权脚本文件本身；仅当脚本位于 PATH 工具目录
        // 或 Node/npm 运行时目录时授权整个目录，加载同目录的 runtime/依赖。
        let (shared, mut workspace, mut extra) =
            tool_read_dirs(&launch_exe, workspace_root, scratch_dir, env);
        workspace.extend(batch_script_tool_dirs(&resolved_exe, workspace_root, env));
        extra.push(resolved_exe.clone());
        workspace.sort();
        workspace.dedup();
        extra.sort();
        extra.dedup();
        (shared, workspace, extra)
    } else {
        tool_read_dirs(&resolved_exe, workspace_root, scratch_dir, env)
    };
    shared_read_dirs.extend(shared_read_paths.iter().cloned());
    shared_read_dirs.sort();
    shared_read_dirs.dedup();
    configure_acl(
        workspace_root,
        scratch_dir,
        readonly_subpaths,
        deny_read_paths,
        &shared_read_dirs,
        workspace_shared_read_paths,
        &workspace_read_dirs,
        &extra_read_files,
        sid.as_psid(),
    )?;
    let cmdline = if batch_script {
        build_batch_cmdline(&launch_exe, &resolved_exe, args)
    } else {
        let mut line = quote_arg(&launch_exe.to_string_lossy());
        for arg in args {
            line.push(' ');
            line.push_str(&quote_arg(arg));
        }
        line
    };
    let mut capabilities: Vec<SID_AND_ATTRIBUTES> = Vec::new();
    let capability_sid = tool_capability_sid();
    if !capability_sid.is_null() {
        capabilities.push(SID_AND_ATTRIBUTES {
            Sid: capability_sid,
            // SE_GROUP_ENABLED = 4
            Attributes: 4,
        });
    }
    if allow_network {
        for sid in well_known_capability_sids() {
            if !sid.is_null() {
                capabilities.push(SID_AND_ATTRIBUTES {
                    Sid: sid,
                    Attributes: 4,
                });
            }
        }
    }
    launch_appcontainer_process(
        &launch_exe,
        &cmdline,
        cwd,
        env,
        &sid,
        &mut capabilities,
        piped_stdin,
        None,
    )
}

/// 以独立插件 AppContainer 启动进程：只授插件包只读执行、私有目录读写，
/// 禁用网络能力、不授工作区或全局工具链访问权，并通过 Job Object 限制进程数为 1（禁止创建子进程）。
pub fn spawn_plugin(
    package_dir: &Path,
    private_dir: &Path,
    program: &str,
    args: &[String],
    env: &[(String, String)],
) -> Result<WinChild, String> {
    let check_dir = |dir: &Path, label: &str| -> Result<PathBuf, String> {
        if !dir.is_absolute() {
            return Err(format!("{label} 必须是绝对路径"));
        }
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|e| format!("无法检查 {label} ({}): {e}", dir.display()))?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(format!("{label} 必须是普通目录，不能是符号链接"));
        }
        dir.canonicalize()
            .map(|p| plain_path(&p))
            .map_err(|e| format!("无法解析 {label}: {e}"))
    };

    let canon_pkg = check_dir(package_dir, "插件包目录")?;
    let canon_priv = check_dir(private_dir, "插件私有目录")?;
    if canon_pkg.starts_with(&canon_priv) || canon_priv.starts_with(&canon_pkg) {
        return Err("插件包目录与私有目录不能重叠".into());
    }

    let raw_prog = Path::new(program);
    let candidate = if raw_prog.is_absolute() {
        raw_prog.to_path_buf()
    } else {
        canon_pkg.join(raw_prog)
    };
    let canon_exe = candidate
        .canonicalize()
        .map(|p| plain_path(&p))
        .map_err(|e| format!("解析插件程序 {program} 失败: {e}"))?;
    if !canon_exe.is_file() || !canon_exe.starts_with(&canon_pkg) {
        return Err(format!("插件程序不在只读插件包目录内: {program}"));
    }
    if is_batch_script(&canon_exe) {
        return Err("插件进程不允许直接运行批处理脚本".into());
    }

    let name = plugin_profile_name(&canon_pkg, &canon_priv);
    let sid = ensure_named_profile_sid(
        &name,
        "Harnix Plugin Sandbox",
        "Harnix isolated plugin sandbox",
    )?;
    grant_ancestor_traverse(&canon_pkg, sid.as_psid());
    grant_ancestor_traverse(&canon_priv, sid.as_psid());
    apply_acl(
        &canon_pkg,
        sid.as_psid(),
        &[(
            FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
            GRANT_ACCESS,
            SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        )],
    )?;
    apply_acl(
        &canon_priv,
        sid.as_psid(),
        &[(
            FILE_GENERIC_READ
                | FILE_GENERIC_WRITE
                | FILE_GENERIC_EXECUTE
                | DELETE
                | FILE_DELETE_CHILD,
            GRANT_ACCESS,
            SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        )],
    )?;

    let mut cmdline = quote_arg(&canon_exe.to_string_lossy());
    for arg in args {
        cmdline.push(' ');
        cmdline.push_str(&quote_arg(arg));
    }
    let mut capabilities: Vec<SID_AND_ATTRIBUTES> = Vec::new();
    launch_appcontainer_process(
        &canon_exe,
        &cmdline,
        &canon_priv,
        env,
        &sid,
        &mut capabilities,
        true,
        Some(1),
    )
}

#[allow(clippy::too_many_arguments)]
fn launch_appcontainer_process(
    launch_exe: &Path,
    cmdline: &str,
    cwd: &Path,
    env: &[(String, String)],
    sid: &OwnedSid,
    capabilities: &mut [SID_AND_ATTRIBUTES],
    piped_stdin: bool,
    active_process_limit: Option<u32>,
) -> Result<WinChild, String> {
    let exe_w = wide(launch_exe.as_os_str());
    let mut cmdline_w: Vec<u16> = cmdline.encode_utf16().collect();
    cmdline_w.push(0);
    let cwd_w = wide(plain_path(cwd).as_os_str());
    let env_block = build_env_block(env);

    // stdin 用独立管道（非 piped_stdin 时立刻关闭写端）；stdout/stderr 各自建立管道。
    let (stdin_read, stdin_write) =
        create_inheritable_pipe().map_err(|e| format!("创建 stdin 管道失败: {e}"))?;
    let (stdout_read, stdout_write) = match create_inheritable_pipe() {
        Ok(pair) => pair,
        Err(e) => {
            close_handle(stdin_read);
            close_handle(stdin_write);
            return Err(format!("创建 stdout 管道失败: {e}"));
        }
    };
    let (stderr_read, stderr_write) = match create_inheritable_pipe() {
        Ok(pair) => pair,
        Err(e) => {
            close_handle(stdin_read);
            close_handle(stdin_write);
            close_handle(stdout_read);
            close_handle(stdout_write);
            return Err(format!("创建 stderr 管道失败: {e}"));
        }
    };
    let mark_result = mark_inheritable(stdin_read)
        .and_then(|_| mark_inheritable(stdout_write))
        .and_then(|_| mark_inheritable(stderr_write));
    if let Err(e) = mark_result {
        close_handle(stdin_read);
        close_handle(stdin_write);
        close_handle(stdout_read);
        close_handle(stdout_write);
        close_handle(stderr_read);
        close_handle(stderr_write);
        return Err(format!("设置标准句柄继承失败: {e}"));
    }
    if !piped_stdin {
        close_handle(stdin_write);
    }

    let cleanup_pipes = || {
        close_handle(stdin_read);
        close_handle(stdout_write);
        close_handle(stderr_write);
        close_handle(stdout_read);
        close_handle(stderr_read);
        if piped_stdin {
            close_handle(stdin_write);
        }
    };

    // 进程属性列表：SECURITY_CAPABILITIES（AppContainer）+ 仅继承三个标准句柄。
    let attr_count = 2u32;
    let mut attr_size = 0usize;
    unsafe {
        InitializeProcThreadAttributeList(ptr::null_mut(), attr_count, 0, &mut attr_size);
    }
    if attr_size == 0 {
        cleanup_pipes();
        return Err(last_win_error("初始化进程属性列表大小失败"));
    }
    let mut attr_buf = vec![0u8; attr_size];
    let attr_list = attr_buf.as_mut_ptr() as *mut core::ffi::c_void;
    let ok = unsafe { InitializeProcThreadAttributeList(attr_list, attr_count, 0, &mut attr_size) };
    if ok == 0 {
        let err = last_win_error("初始化进程属性列表失败");
        cleanup_pipes();
        return Err(err);
    }
    let mut security_caps = SECURITY_CAPABILITIES {
        AppContainerSid: sid.as_psid(),
        Capabilities: if capabilities.is_empty() {
            ptr::null_mut()
        } else {
            capabilities.as_mut_ptr()
        },
        CapabilityCount: capabilities.len() as u32,
        Reserved: 0,
    };
    let handles = [stdin_read, stdout_write, stderr_write];
    let mut attr_ok = unsafe {
        UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
            &mut security_caps as *mut _ as *const core::ffi::c_void,
            std::mem::size_of::<SECURITY_CAPABILITIES>(),
            ptr::null_mut(),
            ptr::null(),
        )
    };
    if attr_ok != 0 {
        attr_ok = unsafe {
            UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr() as *const core::ffi::c_void,
                std::mem::size_of_val(&handles),
                ptr::null_mut(),
                ptr::null(),
            )
        };
    }
    if attr_ok == 0 {
        let err = last_win_error("设置进程属性失败");
        unsafe {
            DeleteProcThreadAttributeList(attr_list);
        }
        cleanup_pipes();
        return Err(err);
    }

    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = stdin_read;
    startup.StartupInfo.hStdOutput = stdout_write;
    startup.StartupInfo.hStdError = stderr_write;
    startup.lpAttributeList = attr_list;

    let job_raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if job_raw.is_null() {
        let err = last_win_error("创建 Job Object 失败");
        unsafe {
            DeleteProcThreadAttributeList(attr_list);
        }
        cleanup_pipes();
        return Err(err);
    }
    let job = OwnedHandle(job_raw);
    let mut limit_info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limit_info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if let Some(limit) = active_process_limit {
        limit_info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        limit_info.BasicLimitInformation.ActiveProcessLimit = limit;
    }
    let ok = unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            &limit_info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if ok == 0 {
        let err = last_win_error("设置 Job Object 限制失败");
        unsafe {
            DeleteProcThreadAttributeList(attr_list);
        }
        cleanup_pipes();
        return Err(err);
    }

    let mut process_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let creation_flags = EXTENDED_STARTUPINFO_PRESENT
        | CREATE_UNICODE_ENVIRONMENT
        | CREATE_NO_WINDOW
        | CREATE_SUSPENDED;
    let ok = unsafe {
        CreateProcessW(
            exe_w.as_ptr(),
            cmdline_w.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            creation_flags,
            env_block.as_ptr() as *const core::ffi::c_void,
            cwd_w.as_ptr(),
            &startup.StartupInfo,
            &mut process_info,
        )
    };
    unsafe {
        DeleteProcThreadAttributeList(attr_list);
    }
    if ok == 0 {
        let err = last_win_error("CreateProcessW 失败");
        cleanup_pipes();
        return Err(err);
    }

    // 父进程关闭子进程侧的管道端，避免读端永远等不到 EOF。
    close_handle(stdin_read);
    close_handle(stdout_write);
    close_handle(stderr_write);

    let process = OwnedHandle(process_info.hProcess);
    let thread = OwnedHandle(process_info.hThread);
    let assigned = unsafe { AssignProcessToJobObject(job.0, process.0) };
    if assigned == 0 {
        let err = last_win_error("将进程加入 Job Object 失败");
        unsafe {
            TerminateProcess(process.0, 1);
        }
        close_handle(stdout_read);
        close_handle(stderr_read);
        if piped_stdin {
            close_handle(stdin_write);
        }
        return Err(err);
    }
    let resumed = unsafe { ResumeThread(thread.0) };
    if resumed == u32::MAX {
        let err = last_win_error("恢复子进程线程失败");
        unsafe {
            TerminateProcess(process.0, 1);
        }
        close_handle(stdout_read);
        close_handle(stderr_read);
        if piped_stdin {
            close_handle(stdin_write);
        }
        return Err(err);
    }
    drop(thread);

    let stdin = if piped_stdin {
        Some(unsafe { File::from_raw_handle(stdin_write as RawHandle) })
    } else {
        None
    };
    let stdout = unsafe { File::from_raw_handle(stdout_read as RawHandle) };
    let stderr = unsafe { File::from_raw_handle(stderr_read as RawHandle) };

    Ok(WinChild {
        process,
        job,
        pid: process_info.dwProcessId,
        stdin,
        stdout: Some(stdout),
        stderr: Some(stderr),
        exit_code: None,
    })
}

/// 当前 Windows 是否支持 AppContainer（用于 `SandboxBackend::is_available`）。
/// 真实创建并清理一次探针 profile，而不是只派生 SID；结果在进程内缓存。
pub fn is_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let name = "harnix.sb.probe";
        let name_w = wide(OsStr::new(name));
        let display_w = wide(OsStr::new("Harnix Sandbox Probe"));
        let desc_w = wide(OsStr::new("Harnix sandbox capability probe"));
        let mut sid: PSID = ptr::null_mut();
        let hr = unsafe {
            CreateAppContainerProfile(
                name_w.as_ptr(),
                display_w.as_ptr(),
                desc_w.as_ptr(),
                ptr::null(),
                0,
                &mut sid,
            )
        };
        if hr >= 0 {
            if !sid.is_null() {
                unsafe { FreeSid(sid) };
            }
            let _ = unsafe { DeleteAppContainerProfile(name_w.as_ptr()) };
            return true;
        }
        if (hr as u32) == 0x8007_00B7 {
            let mut derived: PSID = ptr::null_mut();
            let hr2 =
                unsafe { DeriveAppContainerSidFromAppContainerName(name_w.as_ptr(), &mut derived) };
            if hr2 >= 0 && !derived.is_null() {
                unsafe { FreeSid(derived) };
                let _ = unsafe { DeleteAppContainerProfile(name_w.as_ptr()) };
                return true;
            }
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_console_bytes_keeps_utf8_and_decodes_oem_codepage() {
        assert_eq!(decode_console_bytes("拒绝访问。".as_bytes()), "拒绝访问。");
        let gbk = [0xbe, 0xdc, 0xbe, 0xf8, 0xb7, 0xc3, 0xce, 0xca, 0xa1, 0xa3];
        let decoded = decode_console_bytes(&gbk);
        assert!(!decoded.trim().is_empty());
        // SAFETY: GetOEMCP 只读取当前进程的 OEM 代码页，没有指针参数。
        if unsafe { GetOEMCP() } == 936 {
            assert_eq!(decoded, "拒绝访问。");
        }
    }

    #[test]
    fn profile_name_normalizes_verbatim_prefix() {
        assert_eq!(
            profile_name(Path::new(r"\\?\C:\Workspace\Repo\")),
            profile_name(Path::new(r"c:/workspace/repo")),
        );
    }

    #[test]
    fn batch_cmdline_quotes_script_path_and_args() {
        let cmd = build_batch_cmdline(
            Path::new(r"C:\Windows\System32\cmd.exe"),
            Path::new(r"C:\ws\batch & dir\hello batch.cmd"),
            &["arg with space"],
        );
        assert!(
            cmd.ends_with(
                "/D /S /C \"\"C:\\ws\\batch & dir\\hello batch.cmd\" \"arg with space\"\""
            ),
            "cmdline={cmd}"
        );
    }

    #[test]
    fn path_env_parser_handles_quotes_blank_and_slash_variants() {
        let dirs = split_path_env(r#" ; "C:\Program Files\Git\cmd"; C:\tools ; "#);
        assert_eq!(
            dirs,
            vec![
                PathBuf::from(r"C:\Program Files\Git\cmd"),
                PathBuf::from(r"C:\tools"),
            ]
        );
        assert!(paths_equal(
            Path::new("C:/Tools/Git/cmd/"),
            Path::new(r"c:\tools\git\cmd")
        ));
    }

    #[test]
    fn path_is_within_is_case_and_separator_insensitive_with_boundary() {
        assert!(path_is_within(
            Path::new(r"c:/WS/Repo/sub"),
            Path::new(r"C:\ws\repo")
        ));
        assert!(path_is_within(
            Path::new(r"C:\WS\REPO"),
            Path::new(r"C:\ws\repo")
        ));
        assert!(!path_is_within(
            Path::new(r"C:\ws\repo2"),
            Path::new(r"C:\ws\repo")
        ));
    }

    #[test]
    fn env_block_dedups_case_insensitively_keeping_last() {
        let env = vec![
            ("Path".to_string(), "old".to_string()),
            ("FOO".to_string(), "1".to_string()),
            ("PATH".to_string(), "new".to_string()),
        ];
        let block = build_env_block(&env);
        let mut entries = Vec::new();
        let mut current = String::new();
        for unit in block {
            if unit == 0 {
                if current.is_empty() {
                    break;
                }
                entries.push(std::mem::take(&mut current));
            } else {
                current.push(char::from_u32(unit as u32).unwrap());
            }
        }
        assert_eq!(entries, vec!["FOO=1".to_string(), "PATH=new".to_string()]);
    }

    #[test]
    fn resolve_program_honors_child_env_path_and_pathext() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "harnix_win_sandbox_env_test_{}_{}",
            std::process::id(),
            stamp
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join("hello.CMD");
        std::fs::write(&tool, "@echo off\r\n").unwrap();
        let env = vec![
            ("PATH".to_string(), dir.to_string_lossy().into_owned()),
            ("PATHEXT".to_string(), ".CMD".to_string()),
        ];
        let resolved = resolve_program("hello", &dir, &env).unwrap();
        assert_eq!(resolved, tool);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod plugin_tests {
    use super::*;
    use std::{
        fs,
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        process::Command,
        time::Duration,
    };

    // 将当前测试程序复制到只读包目录，作为真实的 AppContainer 子进程执行。
    #[test]
    fn probe() {
        if std::env::var_os("HARNIX_PLUGIN_TEST").is_none() {
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let package = exe.parent().unwrap();
        let work = PathBuf::from(fs::read_to_string(package.join("ws.txt")).unwrap());
        assert!(fs::read(work.join("secret")).is_err());
        assert!(fs::write(work.join("escaped"), "bad").is_err());
        assert!(fs::write(package.join("escaped"), "bad").is_err());
        assert!(Command::new(&exe).arg("--list").status().is_err());
        let addr = fs::read_to_string(package.join("listener"))
            .unwrap()
            .parse()
            .unwrap();
        assert!(TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_err());
        let mut input = [0; 4];
        std::io::stdin().read_exact(&mut input).unwrap();
        fs::write("reply", input).unwrap();
        eprintln!("plugin stderr");
        println!("plugin stdout");
    }

    #[test]
    fn plugin_uses_only_its_package_and_private_files() {
        let base = tempfile::tempdir().unwrap();
        let package = base.path().join("package");
        let private = base.path().join("private");
        let ws = base.path().join("workspace");
        for dir in [&package, &private, &ws] {
            fs::create_dir(dir).unwrap();
        }
        let exe = package.join("probe.exe");
        fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        fs::write(ws.join("secret"), "hidden").unwrap();
        fs::write(package.join("ws.txt"), ws.to_str().unwrap()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        fs::write(
            package.join("listener"),
            listener.local_addr().unwrap().to_string(),
        )
        .unwrap();
        let env = vec![
            ("HARNIX_PLUGIN_TEST".into(), "1".into()),
            ("SystemRoot".into(), std::env::var("SystemRoot").unwrap()),
        ];
        assert!(spawn_plugin(&package, &private, "outside.exe", &[], &env).is_err());
        let mut child = spawn_plugin(
            &package,
            &private,
            exe.to_str().unwrap(),
            &[
                "--exact".into(),
                "plugin_tests::probe".into(),
                "--nocapture".into(),
            ],
            &env,
        )
        .unwrap();
        child.take_stdin().unwrap().write_all(b"test").unwrap();
        let mut out = String::new();
        let mut err = String::new();
        child
            .take_stdout()
            .unwrap()
            .read_to_string(&mut out)
            .unwrap();
        child
            .take_stderr()
            .unwrap()
            .read_to_string(&mut err)
            .unwrap();
        assert_eq!(child.wait().unwrap(), 0, "{out} {err}");
        assert!(out.contains("plugin stdout") && err.contains("plugin stderr"));
        assert_eq!(fs::read(private.join("reply")).unwrap(), b"test");
        assert!(!ws.join("escaped").exists() && !package.join("escaped").exists());
    }
}
