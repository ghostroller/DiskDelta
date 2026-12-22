// Drain both pipes concurrently, including after the byte limit, to avoid blocking the child.
use anyhow::{Context, Result, bail};
use std::io::{Read, sink};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Default, Debug)]
pub struct Output {
    pub stdout: String,
    pub stderr: String,
    pub exit: i32,
    pub timeout: bool,
}

fn drain(mut pipe: impl Read) -> std::io::Result<String> {
    const LIMIT: u64 = 8 * 1024 * 1024;
    let mut data = vec![];
    pipe.by_ref().take(LIMIT + 1).read_to_end(&mut data)?;
    if data.len() > LIMIT as usize {
        std::io::copy(&mut pipe, &mut sink())?;
        return Err(std::io::Error::other("命令输出超过 8 MiB"));
    }
    Ok(String::from_utf8(data)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

pub fn run(cmd: &mut Command, seconds: u64) -> Result<Output> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("无法启动 {:?}，请检查安装和权限", cmd.get_program()))?;
    let a = child.stdout.take().unwrap();
    let b = child.stderr.take().unwrap();
    let stdout = thread::spawn(move || drain(a));
    let stderr = thread::spawn(move || drain(b));
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut timeout = false;
    // Also bound the wait for EOF. A helper can exit while its descendant
    // still holds the pipes, even after killing the direct child.
    let exit = loop {
        if stdout.is_finished()
            && stderr.is_finished()
            && let Some(status) = child.try_wait()?
        {
            break status.code().unwrap_or(-1);
        }
        if Instant::now() >= deadline {
            timeout = true;
            #[cfg(unix)]
            {
                // SAFETY: this child leads its own group, and we haven't reaped
                // the leader, so the group ID cannot be reused by another job.
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
            }
            let _ = child.kill();
            let exit = child.wait()?.code().unwrap_or(-1);
            let cleanup = Instant::now() + Duration::from_millis(100);
            while (!stdout.is_finished() || !stderr.is_finished()) && Instant::now() < cleanup {
                thread::sleep(Duration::from_millis(2));
            }
            break exit;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let finish = |handle: thread::JoinHandle<std::io::Result<String>>| -> Result<String> {
        if !handle.is_finished() {
            return Ok(String::new());
        }
        Ok(handle
            .join()
            .map_err(|_| anyhow::anyhow!("命令输出读取线程中断"))??)
    };
    Ok(Output {
        stdout: finish(stdout)?,
        stderr: finish(stderr)?,
        exit,
        timeout,
    })
}

pub fn checked(cmd: &mut Command) -> Result<String> {
    let out = run(cmd, 30)?;
    if out.timeout {
        bail!("{:?} 超时", cmd.get_program());
    }
    if out.exit != 0 {
        bail!(
            "{:?} 退出码 {} {} {}",
            cmd.get_program(),
            out.exit,
            out.stderr.trim(),
            out.stdout.trim()
        );
    }
    Ok(out.stdout)
}

#[cfg(unix)]
#[test]
fn timeout_terminates_the_command() {
    let timed = run(Command::new("/bin/sleep").arg("10"), 1).unwrap();
    assert!(timed.timeout);
}

#[cfg(unix)]
#[test]
fn inherited_pipe_does_not_extend_the_deadline() {
    let before = Instant::now();
    let out = run(
        Command::new("/bin/sh").args(["-c", "printf warning; /bin/sleep 6 & exit 0"]),
        1,
    )
    .unwrap();
    assert!(out.timeout);
    assert_eq!(out.stdout, "warning");
    assert!(before.elapsed() < Duration::from_secs(4));
}

#[test]
fn oversized_output_is_rejected_instead_of_truncating_the_json() {
    assert!(drain(std::io::repeat(b'X').take(8 * 1024 * 1024 + 1)).is_err());
}
