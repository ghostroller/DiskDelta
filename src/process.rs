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
    Ok(String::from_utf8_lossy(&data).into_owned())
}

pub fn run(cmd: &mut Command, seconds: u64) -> Result<Output> {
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
    let start = Instant::now();
    let mut timeout = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= Duration::from_secs(seconds) {
            timeout = true;
            let _ = child.kill();
            break child.wait()?;
        }
        thread::sleep(Duration::from_millis(20));
    };
    Ok(Output {
        stdout: stdout.join().expect("stdout reader")?,
        stderr: stderr.join().expect("stderr reader")?,
        exit: status.code().unwrap_or(-1),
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
