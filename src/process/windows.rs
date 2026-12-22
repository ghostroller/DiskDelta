//! Keep the entire helper tree in a private, non-inheritable job.
use anyhow::{Context, Result, ensure};
use std::io;
use std::os::windows::{
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::CommandExt,
};
use std::process::{Child, Command};
use windows_sys::Win32::System::{
    Diagnostics::ProcessSnapshotting::*, JobObjects::*, Threading::*,
};

pub(super) fn spawn(cmd: &mut Command) -> Result<(Child, OwnedHandle)> {
    // SAFETY: both optional parameters are null. Only this process owns the
    // returned handle, so dropping it also cleans up on early error returns.
    let job = unsafe {
        let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if handle.is_null() {
            return Err(io::Error::last_os_error()).context("无法创建 Windows 作业对象");
        }
        OwnedHandle::from_raw_handle(handle)
    };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the type, address and length match the information class.
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error()).context("无法设置 Windows 作业清理策略");
    }

    // Assign before user code can create a descendant, even for a short-lived
    // wrapper. Don't leave CREATE_SUSPENDED set on a caller's reusable Command.
    let spawned = cmd
        .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
        .spawn();
    cmd.creation_flags(CREATE_NO_WINDOW);
    let mut child = spawned?;
    attach(&mut child, &job)?;
    Ok((child, job))
}

fn attach(child: &mut Child, job: &OwnedHandle) -> Result<()> {
    // SAFETY: both handles remain live throughout assignment.
    let start = if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) }
        == 0
    {
        Err(io::Error::last_os_error()).context("无法将命令加入 Windows 作业，请检查外层任务限制")
    } else {
        resume(child)
    };
    if let Err(error) = start {
        // On assignment failure the suspended child is outside our job.
        child.kill().context("无法清理暂停的命令")?;
        child.wait()?;
        return Err(error);
    }
    Ok(())
}

// Stable Rust does not expose the primary thread handle from CreateProcess.
// Request thread IDs only for this suspended child, without enumerating the
// machine's threads, copying process memory or opening unrelated processes.
fn resume(child: &Child) -> Result<()> {
    // SAFETY: the snapshot, walk marker and thread each have a single owner.
    // The entry type and length correspond to PSS_WALK_THREADS.
    unsafe {
        let mut snapshot = std::ptr::null_mut();
        let code = PssCaptureSnapshot(child.as_raw_handle(), PSS_CAPTURE_THREADS, 0, &mut snapshot);
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32)).context("无法获取命令线程快照");
        }
        let mut entry = PSS_THREAD_ENTRY::default();
        let mut marker = std::ptr::null_mut();
        let mut code = PssWalkMarkerCreate(std::ptr::null(), &mut marker);
        if code == 0 {
            code = PssWalkSnapshot(
                snapshot,
                PSS_WALK_THREADS,
                marker,
                std::ptr::from_mut(&mut entry).cast(),
                size_of_val(&entry) as u32,
            );
            PssWalkMarkerFree(marker);
        }
        PssFreeSnapshot(GetCurrentProcess(), snapshot);
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32)).context("无法定位命令线程");
        }
        let handle = OpenThread(
            THREAD_QUERY_LIMITED_INFORMATION | THREAD_SUSPEND_RESUME,
            0,
            entry.ThreadId,
        );
        if handle.is_null() {
            return Err(io::Error::last_os_error()).context("无法打开命令线程");
        }
        let thread = OwnedHandle::from_raw_handle(handle);
        ensure!(
            GetProcessIdOfThread(thread.as_raw_handle()) == child.id(),
            "命令线程归属发生变化"
        );
        ensure!(
            ResumeThread(thread.as_raw_handle()) == 1,
            "无法恢复暂停的命令线程"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        env, fs,
        os::windows::fs::OpenOptionsExt,
        process::Stdio,
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn windows_job_releases_inherited_pipes_and_locks() -> Result<()> {
        // Run just this test in two helper roles. The wrapper exits immediately
        // and the grandchild retains both pipes and an exclusive file handle.
        const FILE: &str = "DISKDELTA_TEST_LOCK_FILE";
        const ROLE: &str = "DISKDELTA_TEST_JOB_ROLE";
        let mut cmd = Command::new(env::current_exe()?);
        cmd.args([
            "--nocapture",
            "windows_job_releases_inherited_pipes_and_locks",
        ]);
        match env::var(ROLE).as_deref() {
            Ok("holder") => {
                eprintln!("holder-ready");
                let path = std::path::PathBuf::from(env::var_os(FILE).unwrap());
                let _lock = fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .share_mode(0)
                    .open(&path)?;
                fs::write(path.with_extension("ready"), b"ready")?;
                thread::sleep(Duration::from_secs(60));
                return Ok(());
            }
            Ok("wrapper") => {
                drop(
                    cmd.env(ROLE, "holder")
                        .creation_flags(CREATE_NO_WINDOW)
                        .spawn()?,
                );
                println!("wrapper-done");
                return Ok(());
            }
            _ => {}
        }
        let temp = tempfile::tempdir()?;
        let lock = temp.path().join("helper.lock");
        cmd.env(ROLE, "wrapper")
            .env(FILE, &lock)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, job) = spawn(&mut cmd)?;
        // Start the timeout test only after both startup conditions hold.
        let ready = Instant::now() + Duration::from_secs(30);
        while child.try_wait()?.is_none() || !lock.with_extension("ready").try_exists()? {
            ensure!(Instant::now() < ready, "fixture failed to start");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(fs::File::open(&lock).is_err());
        let before = Instant::now();
        let out = crate::process::wait_for_output(child, 1, job)?;
        assert!(out.timeout && out.exit == 0, "{out:?}");
        assert!(
            out.stdout.contains("wrapper-done") && out.stderr.contains("holder-ready"),
            "{out:?}"
        );
        assert!(before.elapsed() < Duration::from_secs(8));
        // Job termination can finish asynchronously. A detached reader alone
        // would return quickly but leave this file locked for a full minute.
        let until = Instant::now() + Duration::from_secs(5);
        while fs::File::open(&lock).is_err() && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
        fs::File::open(lock)?;
        Ok(())
    }

    #[test]
    fn assignment_failure_reaps_the_suspended_child() -> Result<()> {
        // A real handle with no job rights forces the assignment error path.
        let wrong_job: OwnedHandle = tempfile::tempfile()?.into();
        let mut child = Command::new(env::current_exe()?)
            .arg("--list")
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .spawn()?;
        assert!(attach(&mut child, &wrong_job).is_err());
        assert!(child.try_wait()?.is_some());
        Ok(())
    }
}
