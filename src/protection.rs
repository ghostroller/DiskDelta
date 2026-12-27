//! Windows trust boundary for unattended jobs. Validate every launch, not
//! just the moment of registration. Never take ownership of untrusted data.
use crate::config::Config;
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::{OsString, c_void},
    fs::{self, File},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, GENERIC_ALL, GENERIC_WRITE, LocalFree},
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SE_FILE_OBJECT,
        },
        DACL_SECURITY_INFORMATION, GetAce, INHERIT_ONLY_ACE, IsValidAcl,
        OWNER_SECURITY_INFORMATION, SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, DELETE, FILE_APPEND_DATA,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA, GetDriveTypeW,
        GetFileInformationByHandle, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    },
    System::{
        Com::CoTaskMemFree,
        SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
        WindowsProgramming::DRIVE_FIXED,
    },
    UI::Shell::{FOLDERID_ProgramData, SHGetKnownFolderPath},
};

const REPLACE: u32 = DELETE | FILE_DELETE_CHILD | WRITE_DAC | WRITE_OWNER | GENERIC_ALL;
const MODIFY: u32 = REPLACE
    | GENERIC_WRITE
    | FILE_WRITE_ATTRIBUTES
    | FILE_WRITE_EA
    | FILE_WRITE_DATA
    | FILE_APPEND_DATA;

struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: all pointers wrapped here are returned for LocalFree by Win32.
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

// SAFETY: caller supplies a NUL-terminated Win32 string valid until this returns.
unsafe fn string(p: *const u16) -> OsString {
    let mut len = 0;
    // SAFETY: stop before the first NUL in the live API allocation.
    unsafe {
        while *p.add(len) != 0 {
            len += 1;
        }
        OsString::from_wide(std::slice::from_raw_parts(p, len))
    }
}

pub fn machine_dir() -> Result<PathBuf> {
    let mut raw = ptr::null_mut();
    // SAFETY: SHGetKnownFolderPath allocates a terminated string for this caller.
    unsafe {
        let hr = SHGetKnownFolderPath(&FOLDERID_ProgramData, 0, ptr::null_mut(), &mut raw);
        ensure!(hr >= 0 && !raw.is_null(), "无法确定系统 ProgramData 目录");
        let path = string(raw);
        CoTaskMemFree(raw.cast());
        Ok(PathBuf::from(path).join("DiskDelta"))
    }
}

pub fn is_machine_dir(path: &Path) -> bool {
    let (Ok(base), Ok(path)) = (machine_dir(), std::path::absolute(path)) else {
        return false;
    };
    path.components().count() == base.components().count()
        && path
            .components()
            .zip(base.components())
            .all(|(a, b)| a.as_os_str().eq_ignore_ascii_case(b.as_os_str()))
}

fn sid_text(sid: *mut c_void) -> Result<String> {
    let mut raw = ptr::null_mut();
    // SAFETY: sid comes from a live Windows security descriptor or one of
    // its validated ordinary access rules. The string is freed on return.
    unsafe {
        if sid.is_null() || ConvertSidToStringSidW(sid, &mut raw) == 0 {
            bail!("无法核对 Windows 身份标识");
        }
        let _memory = Local(raw.cast());
        Ok(string(raw).to_string_lossy().into_owned())
    }
}

fn trusted(sid: &str) -> bool {
    // Local System, built-in Administrators and Windows Modules Installer.
    matches!(
        sid,
        "S-1-5-18"
            | "S-1-5-32-544"
            | "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Object {
    Ancestor,
    Directory,
    File,
}

// SAFETY: both inputs must remain within a live security descriptor.
unsafe fn check_acl(owner: *mut c_void, acl: *mut ACL, kind: Object) -> Result<()> {
    ensure!(
        trusted(&sid_text(owner)?),
        "所有者不是管理员组或受信任的系统账户"
    );
    // SAFETY: the owner and ACL were returned together by GetSecurityInfo.
    ensure!(
        !acl.is_null() && unsafe { IsValidAcl(acl) } != 0,
        "缺少有效访问控制列表"
    );
    let mask = if kind == Object::Ancestor {
        REPLACE
    } else {
        MODIFY
    };
    // SAFETY: IsValidAcl validated the ACL and count; GetAce supplies its entries.
    for index in 0..unsafe { (*acl).AceCount } {
        let mut raw = ptr::null_mut();
        ensure!(
            unsafe { GetAce(acl, index.into(), &mut raw) } != 0,
            "无法读取访问规则"
        );
        // SAFETY: each valid ACE begins with ACE_HEADER.
        let header = unsafe { &*raw.cast::<ACE_HEADER>() };
        let inherited_only = u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0;
        if inherited_only && kind != Object::Directory {
            continue;
        }
        match u32::from(header.AceType) {
            ACCESS_DENIED_ACE_TYPE => continue,
            ACCESS_ALLOWED_ACE_TYPE => {}
            _ => bail!("存在无法核实的访问规则"),
        }
        ensure!(
            usize::from(header.AceSize) >= size_of::<ACCESS_ALLOWED_ACE>(),
            "访问规则长度异常"
        );
        // SAFETY: ordinary allow ACE, variable SID starts at SidStart.
        let ace = unsafe { &*raw.cast::<ACCESS_ALLOWED_ACE>() };
        if ace.Mask & mask == 0 {
            continue;
        }
        let sid = sid_text(ptr::addr_of!(ace.SidStart).cast_mut().cast())?;
        // Only an already trusted principal can create files in a protected
        // directory, so an inherit-only CREATOR OWNER rule is acceptable.
        ensure!(
            trusted(&sid) || (inherited_only && sid == "S-1-3-0"),
            "存在普通账户可写或可替换的访问规则"
        );
    }
    Ok(())
}

fn inspect(path: &Path, kind: Object) -> Result<()> {
    let file = File::options()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let (mut owner, mut acl, mut sd) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    // SAFETY: the file owns a live handle, all outputs are writable. The
    // descriptor owns both returned pointers until the Local guard drops.
    unsafe {
        if GetFileInformationByHandle(file.as_raw_handle(), &mut info) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        ensure!(
            info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "禁止使用链接或重解析点"
        );
        let dir = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        ensure!(
            dir == (kind != Object::File) && (dir || info.nNumberOfLinks == 1),
            "路径类型异常或存在硬链接"
        );
        let error = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut acl,
            ptr::null_mut(),
            &mut sd,
        );
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32).into());
        }
        let _memory = Local(sd);
        check_acl(owner, acl, kind)
    }
}

fn local_path(path: &Path) -> Result<()> {
    let mut parts = path.components();
    ensure!(
        matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
            && matches!(parts.next(), Some(Component::RootDir))
            && parts.all(|p| matches!(p, Component::Normal(_))
                && p.as_os_str()
                    .to_str()
                    .is_some_and(|s| !s.contains([':', '\0']) && !s.ends_with(['.', ' ']))),
        "需要本地磁盘上的绝对路径，不能使用上级目录或数据流"
    );
    let root = path.ancestors().last().context("缺少盘符")?;
    // SAFETY: wide returns a terminated string valid throughout this call.
    ensure!(
        unsafe { GetDriveTypeW(wide(root).as_ptr()) } == DRIVE_FIXED,
        "需要本地固定磁盘"
    );
    Ok(())
}

fn verify_path(path: &Path, file: bool) -> Result<()> {
    local_path(path)?;
    let nodes: Vec<_> = path.ancestors().collect();
    for (i, entry) in nodes.into_iter().enumerate().rev() {
        let kind = match (i, file) {
            (0, true) => Object::File,
            (0, false) | (1, true) => Object::Directory,
            _ => Object::Ancestor,
        };
        inspect(entry, kind).with_context(|| format!("权限检查未通过：{}", entry.display()))?;
    }
    Ok(())
}

pub fn program(path: &Path) -> Result<()> {
    verify_path(path, true).context("请使用安装在受保护目录中的程序和 smartctl")
}

pub fn storage(dir: &Path) -> Result<()> {
    verify_path(dir, false)?;
    // SQLite may recover an existing journal on open. Check all of its
    // sidecars before handing the path to SQLite, not only the main file.
    for name in [
        "config.toml",
        "diskdelta.lock",
        "diskdelta.sqlite",
        "diskdelta.sqlite-journal",
        "diskdelta.sqlite-wal",
        "diskdelta.sqlite-shm",
    ] {
        let path = dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(_) => inspect(&path, Object::File)
                .with_context(|| format!("权限检查未通过：{}", path.display()))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("无法核对 {}", path.display())),
        }
    }
    Ok(())
}

/// Only create the known machine directory. Never adopt an existing writable
/// directory, owner, config, junction or arbitrary user-supplied location.
pub fn initialize() -> Result<PathBuf> {
    let dir = machine_dir()?;
    ensure!(
        crate::schedule::is_windows_admin()?,
        "初始化系统目录需要管理员权限"
    );
    if !dir.try_exists()? {
        local_path(&dir)?;
        for p in dir.ancestors().skip(1) {
            inspect(p, Object::Ancestor)?;
        }
        let mut attr = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        // SAFETY: a static SDDL string creates a self-relative descriptor;
        // CreateDirectoryW copies it at creation, leaving no writable window.
        unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                windows_sys::core::w!(
                    "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)"
                ),
                1,
                &mut attr.lpSecurityDescriptor,
                ptr::null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error().into());
            }
            let _memory = Local(attr.lpSecurityDescriptor);
            if CreateDirectoryW(wide(&dir).as_ptr(), &attr) == 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
                    return Err(err.into());
                }
            }
        }
    }
    storage(&dir)?;
    Ok(dir)
}

pub fn protected_config(dir: &Path) -> Result<Config> {
    storage(dir)?;
    let cfg = Config::read(dir)?;
    program(&cfg.smartctl)?;
    Ok(cfg)
}

pub fn audit(dir: &Path, cli: &Path, cfg: &Config) -> Result<()> {
    storage(dir)?;
    program(cli)?;
    program(&cfg.smartctl)
}

pub fn prepare(dir: &Path) -> Result<()> {
    program(&std::env::current_exe()?)?;
    if is_machine_dir(dir) && !dir.try_exists()? {
        initialize()?;
    }
    storage(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::{GetSecurityDescriptorDacl, GetSecurityDescriptorOwner};

    fn validate(sddl: &str, kind: Object) -> Result<()> {
        let input = wide(Path::new(sddl));
        let mut sd = ptr::null_mut();
        let (mut acl, mut owner) = (ptr::null_mut(), ptr::null_mut());
        let (mut present, mut defaulted) = (0, 0);
        // SAFETY: parse an in-memory test descriptor only. No system objects
        // are modified, and all borrowed fields remain live through the call.
        unsafe {
            assert_ne!(
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    input.as_ptr(),
                    1,
                    &mut sd,
                    ptr::null_mut()
                ),
                0
            );
            let _memory = Local(sd);
            assert_ne!(
                GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted),
                0
            );
            assert_ne!(
                GetSecurityDescriptorDacl(sd, &mut present, &mut acl, &mut defaulted),
                0
            );
            check_acl(owner, acl, kind)
        }
    }
    #[test]
    fn reject_untrusted_writers_owners_and_inherited_writes() {
        let protected = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";
        for kind in [Object::File, Object::Directory, Object::Ancestor] {
            validate(protected, kind).unwrap();
            for weak in [
                "O:BUD:P(A;;FR;;;BU)",
                "O:SYD:P(A;;WD;;;BU)",
                "O:SYD:P(A;;WO;;;AU)",
                "O:SYD:P(A;;0x40;;;WD)",
                "O:SYD:P(A;;FA;;;WD)",
            ] {
                assert!(validate(weak, kind).is_err(), "{weak}");
            }
        }
        let parent = "O:SYD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;CI;0x116;;;BU)";
        validate(parent, Object::Ancestor).unwrap();
        assert!(validate(parent, Object::Directory).is_err());
        assert!(validate("O:BAD:P(A;OIIO;FW;;;BU)", Object::Directory).is_err());
    }

    #[test]
    fn reject_indirect_program_paths_and_recognize_default_variants() -> Result<()> {
        let dir = machine_dir()?;
        assert!(is_machine_dir(&dir.join("")));
        assert!(is_machine_dir(Path::new(
            &dir.display()
                .to_string()
                .replace('\\', "/")
                .to_ascii_lowercase()
        )));
        assert!(!is_machine_dir(&dir.join("user")));
        for p in [
            r"relative",
            r"\\server\dir\test.exe",
            r"C:\app\..\tmp\test.exe",
            r"C:\test:stream",
            r"C:\dir.\x",
            r"C:\path \x",
        ] {
            assert!(local_path(Path::new(p)).is_err(), "{p}");
        }
        Ok(())
    }
}
