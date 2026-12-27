//! Confirmed writes can request UAC for the paired CLI only. The window
//! never asks for credentials, restarts itself or executes a shell command.
use crate::control::{
    Outcome, Reply,
    windows::{DataWrite, ScheduleChange, channel::Channel},
};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsStr,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr,
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_CANCELLED, WAIT_OBJECT_0},
        System::{
            Com::{
                COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
            },
            Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject},
        },
        UI::{
            Shell::{
                SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
                ShellExecuteExW,
            },
            WindowsAndMessaging::SW_HIDE,
        },
    },
    core::w,
};

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}

fn parameters(dir: &Path, change: ScheduleChange, id: u128) -> Result<String> {
    ensure!(dir.is_absolute(), "更改计划需要绝对数据目录");
    let dir = dir.to_str().context("任务路径必须是 UTF-8")?;
    ensure!(
        !dir.contains(['"', '%']) && !dir.chars().any(char::is_control),
        "Windows 任务目录不能包含双引号、百分号或控制字符"
    );
    // CommandLineToArgvW consumes one backslash in each pair before a
    // closing quote. Double only those at the end, including drive roots.
    let extra = &dir[dir.trim_end_matches('\\').len()..];
    Ok(format!(
        r#"--data-dir "{dir}{extra}" desktop {} {} --schedule-reply {id}"#,
        env!("CARGO_PKG_VERSION"),
        change.command()
    ))
}

pub(super) fn change_schedule(cli: &Path, dir: &Path, change: ScheduleChange) -> Result<Reply> {
    validate_cli(cli)?;
    let channel = Channel::create()?;
    let args = parameters(dir, change, channel.id)?;
    finish(channel, launch(cli, &args))
}

fn validate_cli(cli: &Path) -> Result<()> {
    ensure!(
        cli.is_absolute() && cli.file_name() == Some(OsStr::new("diskdelta.exe")) && cli.is_file(),
        "未找到 {}。请将同版本 CLI 和 GUI 放在同一目录。",
        cli.display()
    );
    ensure!(
        !cli.as_os_str().to_string_lossy().contains('%'),
        "Windows 任务程序路径不能包含百分号"
    );
    crate::protection::program(cli)
}

pub(super) fn write_data(cli: &Path, dir: &Path, op: DataWrite) -> Result<Reply> {
    ensure!(
        crate::protection::is_machine_dir(dir),
        "仅可授权默认系统数据目录"
    );
    validate_cli(cli)?;
    if dir.try_exists()? {
        crate::protection::storage(dir)?;
    }
    let channel = Channel::create()?;
    // The CLI resolves ProgramData independently, without a path from the caller.
    let args = format!(
        "desktop {} {} --data-reply {}",
        env!("CARGO_PKG_VERSION"),
        op.arguments(),
        channel.id
    );
    let reply = finish(channel, launch(cli, &args))?;
    if op == DataWrite::Check && matches!(reply.outcome, Outcome::Done | Outcome::Partial) {
        ensure!(reply.run.is_some(), "未返回本次检查的运行编号");
    }
    Ok(reply)
}

fn finish(channel: Channel, launched: io::Result<()>) -> Result<Reply> {
    match launched {
        Ok(()) => channel.receive(),
        Err(e) if e.raw_os_error() == Some(ERROR_CANCELLED as i32) => Ok(Reply::new(
            Outcome::Skipped,
            vec!["已取消 Windows 管理员授权，未更改计划或写入数据。".into()],
        )),
        Err(e) => Err(e).context("无法启动或等待管理员 CLI，请检查程序路径和 Windows 授权策略"),
    }
}

fn launch(cli: &Path, args: &str) -> io::Result<()> {
    let file = wide(cli.as_os_str());
    let params = wide(OsStr::new(args));
    let cwd = wide(cli.parent().expect("absolute CLI path").as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("runas"),
        lpFile: file.as_ptr(),
        lpParameters: params.as_ptr(),
        lpDirectory: cwd.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: this is a fresh worker thread. All NUL-terminated arguments
    // remain alive through the synchronous launch. Balance COM on both paths.
    let child = unsafe {
        let hr = CoInitializeEx(
            ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        if hr < 0 {
            return Err(io::Error::other(format!("COM 初始化失败 0x{hr:08X}")));
        }
        let result = if ShellExecuteExW(&mut info) == 0 {
            Err(io::Error::last_os_error())
        } else if info.hProcess.is_null() {
            Err(io::Error::other("无法核实授权进程，请刷新后核对结果"))
        } else {
            // SEE_MASK_NOCLOSEPROCESS transfers ownership to us.
            Ok(OwnedHandle::from_raw_handle(info.hProcess))
        };
        CoUninitialize();
        result?
    };
    // SAFETY: child owns this process handle until the wait completes.
    // Only the worker waits. Never kill a CLI during a change or rollback.
    use std::os::windows::io::AsRawHandle;
    if unsafe { WaitForSingleObject(child.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    let mut exit = 0;
    // SAFETY: the owned process handle is still live and exit is writable.
    if unsafe { GetExitCodeProcess(child.as_raw_handle(), &mut exit) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if exit != 0 {
        return Err(io::Error::other(format!(
            "管理员 CLI 异常退出（{exit}），请核对配套版本并刷新"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::windows::reply_to_change;

    #[test]
    fn cancel_and_missing_results_do_not_claim_success() -> Result<()> {
        let reply = finish(Channel::create()?, Err(io::Error::from_raw_os_error(1223)))?;
        assert_eq!(reply.outcome, Outcome::Skipped);
        assert!(reply.lines[0].contains("未更改计划"));
        assert!(finish(Channel::create()?, Ok(())).is_err());
        let channel = Channel::create()?;
        reply_to_change(channel.id, || {
            Ok(Reply::new(Outcome::Done, vec!["目标匹配".into()]))
        })?;
        assert_eq!(finish(channel, Ok(()))?.lines, ["目标匹配"]);
        Ok(())
    }

    #[test]
    fn schedule_parameters_preserve_one_directory_argument_and_verified_operation() -> Result<()> {
        use windows_sys::Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW};
        for (change, command_name) in [
            (ScheduleChange::Install, "install"),
            (ScheduleChange::UninstallVerified, "uninstall-verified"),
        ] {
            for dir in [r"D:\", r"D:\中文 文件 & $a'\", r"C:\ProgramData\DiskDelta"] {
                let command = format!("diskdelta.exe {}", parameters(Path::new(dir), change, 17)?);
                let mut n = 0;
                // SAFETY: a NUL-terminated command is passed to the system parser.
                // Copy its n argument strings before freeing the one allocation.
                let args = unsafe {
                    let argv = CommandLineToArgvW(wide(OsStr::new(&command)).as_ptr(), &mut n);
                    assert!(!argv.is_null());
                    let args = std::slice::from_raw_parts(argv, n as usize)
                        .iter()
                        .map(|&p| {
                            let mut len = 0;
                            while *p.add(len) != 0 {
                                len += 1;
                            }
                            String::from_utf16(std::slice::from_raw_parts(p, len)).unwrap()
                        })
                        .collect::<Vec<_>>();
                    LocalFree(argv.cast());
                    args
                };
                assert_eq!(
                    args,
                    [
                        "diskdelta.exe",
                        "--data-dir",
                        dir,
                        "desktop",
                        env!("CARGO_PKG_VERSION"),
                        command_name,
                        "--schedule-reply",
                        "17"
                    ]
                );
            }
            for bad in ["relative", "C:\\bad\" arg", "C:\\bad\narg", "C:\\%TEMP%"] {
                assert!(parameters(Path::new(bad), change, 1).is_err());
            }
        }
        Ok(())
    }
}
