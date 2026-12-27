//! Run the paired reminder in the interactive desktop, never under the
//! collector's elevated identity. Delivery is acknowledged by the first
//! rendered window, not by a successful process creation.
use super::console;
use crate::{alerts::PopupDelivery, protection, schedule};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsStr,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            },
            GetTokenInformation, SECURITY_ATTRIBUTES, SECURITY_MAX_SID_SIZE, TOKEN_ELEVATION,
            TOKEN_INFORMATION_CLASS, TOKEN_LINKED_TOKEN, TOKEN_QUERY, TOKEN_USER, TokenElevation,
            TokenElevationType, TokenElevationTypeFull, TokenElevationTypeLimited,
            TokenLinkedToken, TokenSessionId, TokenUser,
        },
        System::{
            Com::CoCreateGuid,
            Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
            RemoteDesktop::{ProcessIdToSessionId, WTSQueryUserToken},
            Threading::{
                CREATE_UNICODE_ENVIRONMENT, CreateEventW, CreateProcessAsUserW, CreateProcessW,
                CreateProcessWithTokenW, EVENT_MODIFY_STATE, GetCurrentProcess, OpenEventW,
                OpenProcessToken, PROCESS_INFORMATION, STARTUPINFOW, SetEvent,
                WaitForMultipleObjects,
            },
        },
    },
    core::GUID,
};

fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

fn event_name(key: &str) -> Result<Vec<u16>> {
    ensure!(
        key.len() == 32 && key.bytes().all(|c| c.is_ascii_hexdigit()),
        "无效的提醒回执"
    );
    Ok(wide(OsStr::new(&format!(
        "Global\\DiskDelta.Reminder.{key}"
    ))))
}

/// Called once after the requested alerts were read and laid out.
pub fn ready(key: &str) -> Result<()> {
    let mut id = 0;
    // SAFETY: the output variable lives through the synchronous query.
    check(unsafe { ProcessIdToSessionId(std::process::id(), &mut id) })?;
    ensure!(
        console::unlocked()?.is_some_and(|session| session.id == id),
        "提醒所在的桌面已锁定或切换"
    );
    signal_ready(key)
}

fn signal_ready(key: &str) -> Result<()> {
    let name = event_name(key)?;
    // SAFETY: the name is terminated. The only access requested is to signal
    // this one event. If the caller has timed out there is nothing to signal.
    unsafe {
        let handle = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if handle.is_null() {
            return Err(io::Error::last_os_error()).context("提醒回执已失效");
        }
        let event = OwnedHandle::from_raw_handle(handle);
        check(SetEvent(event.as_raw_handle()))?;
    }
    Ok(())
}

fn acknowledgement(recipient: Option<&str>) -> Result<(String, OwnedHandle)> {
    let mut id = GUID::default();
    // SAFETY: id points to writable storage.
    ensure!(unsafe { CoCreateGuid(&mut id) } >= 0, "无法生成提醒编号");
    let key = format!(
        "{:08x}{:04x}{:04x}{:016x}",
        id.data1,
        id.data2,
        id.data3,
        u64::from_be_bytes(id.data4)
    );
    let name = event_name(&key)?;
    let mut attr = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    // SAFETY: Windows copies the security descriptor at creation. The OS
    // buffer and the resulting event handle have separate lifetimes.
    unsafe {
        // A GUI launched as the same user can use the default event ACL
        // and integrity level, including under a restricted desktop token.
        // Only the privileged collector crosses an integrity boundary.
        if let Some(sid) = recipient {
            let descriptor = wide(OsStr::new(&format!(
                "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x2;;;{sid})S:(ML;;NW;;;ME)"
            )));
            check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                descriptor.as_ptr(),
                1,
                &mut attr.lpSecurityDescriptor,
                null_mut(),
            ))?;
        }
        let raw = CreateEventW(&attr, 1, 0, name.as_ptr());
        let error = GetLastError();
        if !attr.lpSecurityDescriptor.is_null() {
            LocalFree(attr.lpSecurityDescriptor);
        }
        if raw.is_null() {
            return Err(io::Error::from_raw_os_error(error as i32)).context("无法创建提醒回执");
        }
        let handle = OwnedHandle::from_raw_handle(raw);
        ensure!(error != ERROR_ALREADY_EXISTS, "提醒回执编号冲突");
        Ok((key, handle))
    }
}

fn current_token() -> Result<OwnedHandle> {
    let mut handle = null_mut();
    // SAFETY: the current process pseudo-handle is valid and a successful
    // OpenProcessToken transfers a fresh handle to the caller.
    unsafe {
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut handle,
        ))?;
        Ok(OwnedHandle::from_raw_handle(handle))
    }
}

// SAFETY: the caller supplies the corresponding Win32 output type for class.
unsafe fn get<T: Default>(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Result<T> {
    let mut value = T::default();
    let mut size = 0;
    unsafe {
        check(GetTokenInformation(
            token,
            class,
            (&mut value as *mut T).cast(),
            size_of::<T>() as u32,
            &mut size,
        ))?;
    }
    Ok(value)
}

fn user_sid(token: HANDLE) -> Result<String> {
    // TOKEN_USER holds a pointer into its own output buffer. Keep the aligned
    // buffer in this stack frame until ConvertSidToStringSidW has finished.
    const N: usize =
        (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>());
    let mut bytes = [0usize; N];
    let mut size = 0;
    let mut raw = null_mut();
    // SAFETY: Win32 initializes TOKEN_USER plus the variable-length SID and
    // returns a NUL-terminated numeric SID string that requires LocalFree.
    unsafe {
        check(GetTokenInformation(
            token,
            TokenUser,
            bytes.as_mut_ptr().cast(),
            size_of_val(&bytes) as u32,
            &mut size,
        ))?;
        let user = &*bytes.as_ptr().cast::<TOKEN_USER>();
        check(ConvertSidToStringSidW(user.User.Sid, &mut raw))?;
        let mut n = 0;
        while *raw.add(n) != 0 {
            n += 1;
        }
        let text = String::from_utf16(std::slice::from_raw_parts(raw, n));
        LocalFree(raw.cast());
        Ok(text?)
    }
}

enum Launch {
    Local,
    SystemTask,
    ConsentedCheck,
}

fn desktop_token(console: u32, dir: &Path, gui: &Path) -> Result<(Launch, OwnedHandle, String)> {
    let current = current_token()?;
    let caller = current.as_raw_handle();
    let caller_sid = user_sid(caller)?;
    let privileged = schedule::is_windows_admin()? || caller_sid == "S-1-5-18";
    if privileged {
        ensure!(protection::is_machine_dir(dir), "仅允许系统数据目录的提醒");
        protection::storage(dir)?;
        protection::program(&std::env::current_exe()?)?;
        protection::program(gui)?;
    }
    // SAFETY: every class is queried with its matching SDK type. Only handles
    // returned by successful Windows calls are adopted and all are closed.
    unsafe {
        let (mode, token) = if caller_sid == "S-1-5-18" {
            let mut user = null_mut();
            check(WTSQueryUserToken(console, &mut user))?;
            (Launch::SystemTask, OwnedHandle::from_raw_handle(user))
        } else if privileged {
            // Only the restricted half of this caller's own UAC pair is
            // eligible. A non-split admin must use the system message path.
            ensure!(
                get::<i32>(caller, TokenElevationType)? == TokenElevationTypeFull,
                "没有普通桌面身份"
            );
            let linked = get::<TOKEN_LINKED_TOKEN>(caller, TokenLinkedToken)?;
            let user = OwnedHandle::from_raw_handle(linked.LinkedToken);
            ensure!(
                get::<i32>(user.as_raw_handle(), TokenElevationType)? == TokenElevationTypeLimited
                    && user_sid(user.as_raw_handle())? == caller_sid,
                "无法核对普通桌面身份"
            );
            (Launch::ConsentedCheck, user)
        } else {
            (Launch::Local, current)
        };
        let handle = token.as_raw_handle();
        let sid = user_sid(handle)?;
        ensure!(
            get::<u32>(handle, TokenSessionId)? == console
                && console != 0
                && get::<TOKEN_ELEVATION>(handle, TokenElevation)?.TokenIsElevated == 0
                && !matches!(sid.as_str(), "S-1-5-18" | "S-1-5-19" | "S-1-5-20"),
            "没有可用的普通权限控制台用户"
        );
        Ok((mode, token, sid))
    }
}

fn command(gui: &Path, dir: &Path, ids: &[i64], key: &str) -> Result<Vec<u16>> {
    ensure!(
        gui.is_absolute() && dir.is_absolute(),
        "提醒路径必须为绝对路径"
    );
    ensure!(
        (1..=20).contains(&ids.len()) && ids[0] > 0 && ids.windows(2).all(|w| w[0] < w[1]),
        "无效的提醒编号"
    );
    let mut line = Vec::new();
    for (path, suffix) in [(gui, " --data-dir "), (dir, " --alert-ids ")] {
        let path: Vec<_> = path.as_os_str().encode_wide().collect();
        ensure!(!path.contains(&0) && !path.contains(&34), "无效的提醒路径");
        line.push(34);
        line.extend(&path);
        // A quoted argument must double backslashes before the closing quote.
        line.extend(path.iter().rev().take_while(|c| **c == 92));
        line.push(34);
        line.extend(suffix.encode_utf16());
    }
    let ids = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    line.extend(format!("{ids} --alert-ready {key}\0").encode_utf16());
    Ok(line)
}

fn launch(mode: Launch, token: HANDLE, gui: &Path, mut line: Vec<u16>) -> Result<OwnedHandle> {
    let cwd = wide(gui.parent().context("缺少程序目录")?.as_os_str());
    let application = wide(gui.as_os_str());
    let mut desktop = wide(OsStr::new("winsta0\\default"));
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        lpDesktop: desktop.as_mut_ptr(),
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let mut env = null_mut();
    // SAFETY: the application is specified separately and every UTF-16
    // argument (including the mutable command line) lives through creation.
    // No inherited CLI pipes or environment from the privileged account.
    unsafe {
        if !matches!(mode, Launch::Local) {
            check(CreateEnvironmentBlock(&mut env, token, 0))?;
        }
        let result = check(match mode {
            Launch::Local => CreateProcessW(
                application.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                0,
                0,
                null(),
                cwd.as_ptr(),
                &startup,
                &mut pi,
            ),
            Launch::SystemTask => CreateProcessAsUserW(
                token,
                application.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                0,
                CREATE_UNICODE_ENVIRONMENT,
                env,
                cwd.as_ptr(),
                &startup,
                &mut pi,
            ),
            Launch::ConsentedCheck => CreateProcessWithTokenW(
                token,
                0,
                application.as_ptr(),
                line.as_mut_ptr(),
                CREATE_UNICODE_ENVIRONMENT,
                env,
                cwd.as_ptr(),
                &startup,
                &mut pi,
            ),
        });
        if !env.is_null() {
            DestroyEnvironmentBlock(env);
        }
        result.context("无法启动普通权限的硬盘提醒")?;
        drop(OwnedHandle::from_raw_handle(pi.hThread));
        Ok(OwnedHandle::from_raw_handle(pi.hProcess))
    }
}

pub(super) fn show(dir: &Path, ids: &[i64]) -> Result<PopupDelivery> {
    let Some(session) = console::unlocked()? else {
        return Ok(PopupDelivery::Deferred);
    };
    let gui = std::env::current_exe()?.with_file_name("diskdelta-gui.exe");
    let dir = std::path::absolute(dir)?;
    let (mode, token, sid) = desktop_token(session.id, &dir, &gui)?;
    let (key, event) = acknowledgement((!matches!(mode, Launch::Local)).then_some(&sid))?;
    let line = command(&gui, &dir, ids, &key)?;
    if console::unlocked()? != Some(session) {
        return Ok(PopupDelivery::Deferred);
    }
    let process = launch(mode, token.as_raw_handle(), &gui, line)?;
    drop(token);
    let handles = [event.as_raw_handle(), process.as_raw_handle()];
    // SAFETY: these two distinct waitable handles stay open for this call.
    // A window may remain open after the CLI releases the check lock.
    match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 12_000) } {
        WAIT_OBJECT_0 if console::unlocked()? == Some(session) => Ok(PopupDelivery::Acknowledged),
        WAIT_OBJECT_0 => Ok(PopupDelivery::Deferred),
        WAIT_TIMEOUT => bail!("等待硬盘提醒窗口超时"),
        code if code == WAIT_OBJECT_0 + 1 => bail!("硬盘提醒窗口提前关闭"),
        _ => Err(io::Error::last_os_error()).context("未收到提醒回执"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminder_arguments_are_paths_and_ids_only() {
        let gui = Path::new(r"C:\Program Files\DiskDelta\diskdelta-gui.exe");
        let dir = Path::new("D:\\记录 空间\\");
        let line = command(gui, dir, &[12, 20], "nonce").unwrap();
        assert_eq!(
            String::from_utf16(&line[..line.len() - 1]).unwrap(),
            r#""C:\Program Files\DiskDelta\diskdelta-gui.exe" --data-dir "D:\记录 空间\\" --alert-ids 12,20 --alert-ready nonce"#
        );
        for ids in [vec![], vec![0], vec![1, 1], vec![2, 1], (1..=21).collect()] {
            assert!(command(gui, dir, &ids, "nonce").is_err());
        }
        assert!(command(gui, Path::new("D:\\x\" --flag"), &[1], "nonce").is_err());
        assert!(event_name("Global\\AnotherName").is_err());
    }

    #[test]
    fn first_frame_is_the_only_acknowledgement() -> Result<()> {
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let (key, event) = acknowledgement(None)?;
        // SAFETY: this local test owns the live event for both snapshots.
        let state = || unsafe { WaitForSingleObject(event.as_raw_handle(), 0) };
        assert_eq!(state(), WAIT_TIMEOUT);
        signal_ready(&key)?;
        assert_eq!(state(), WAIT_OBJECT_0);
        drop(event);
        assert!(signal_ready(&key).is_err());
        Ok(())
    }
}
