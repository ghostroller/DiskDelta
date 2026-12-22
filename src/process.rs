// Drain both pipes concurrently, including after the byte limit, to avoid blocking the child.
use anyhow::{Context, Result, bail};
use std::io::{Read, sink};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod windows;

#[derive(Clone, Default, Debug, serde::Deserialize)]
#[serde(default)]
pub struct Output {
    pub stdout: String,
    pub stderr: String,
    pub exit: i32,
    pub timeout: bool,
    #[serde(skip)]
    pub truncated: bool,
}

const LIMIT: usize = 8 * 1024 * 1024;

// Keep the prefix accessible even if a descendant holds the pipe past timeout.
struct Pipe {
    data: Arc<Mutex<Vec<u8>>>,
    reader: thread::JoinHandle<std::io::Result<()>>,
}

impl Pipe {
    fn start(mut pipe: impl Read + Send + 'static) -> Self {
        let data = Arc::new(Mutex::new(Vec::new()));
        let storage = Arc::clone(&data);
        let reader = thread::spawn(move || {
            let mut buf = [0; 16384];
            loop {
                let n = match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                };
                let mut data = storage.lock().unwrap();
                let take = n.min(LIMIT + 1 - data.len());
                data.extend_from_slice(&buf[..take]);
                if data.len() > LIMIT {
                    drop(data);
                    std::io::copy(&mut pipe, &mut sink())?;
                    break;
                }
            }
            Ok(())
        });
        Self { data, reader }
    }

    fn finish(self) -> Result<String> {
        if self.reader.is_finished() {
            self.reader
                .join()
                .map_err(|_| anyhow::anyhow!("命令输出读取线程中断"))??;
        }
        let bytes = std::mem::take(&mut *self.data.lock().unwrap());
        Ok(String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }
}

impl Output {
    pub(crate) fn bounded(mut self) -> Self {
        fn trim(text: &mut String) -> bool {
            if text.len() <= LIMIT {
                return false;
            }
            let mut end = LIMIT;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            true
        }
        let stream = match (trim(&mut self.stdout), trim(&mut self.stderr)) {
            (false, false) => return self,
            (true, true) => "stdout、stderr",
            (true, false) => "stdout",
            (false, true) => "stderr",
        };
        self.stderr
            .insert_str(0, &format!("[{stream} 超过 8 MiB，已截断]\n"));
        self.truncated = true;
        self
    }
}

pub fn run(cmd: &mut Command, seconds: u64) -> Result<Output> {
    let out = capture(cmd, seconds)?;
    if out.truncated {
        bail!("命令输出超过 8 MiB");
    }
    Ok(out)
}

/// SMART callers retain partial evidence and report truncation. Other callers
/// reject oversized replies via run() to avoid acting on incomplete results.
pub fn capture(cmd: &mut Command, seconds: u64) -> Result<Output> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(not(windows))]
    let spawned = cmd.spawn();
    #[cfg(windows)]
    let spawned = windows::spawn(cmd);
    let child =
        spawned.with_context(|| format!("无法启动 {:?}，请检查安装和权限", cmd.get_program()))?;
    #[cfg(windows)]
    let (child, job) = child;
    wait_for_output(
        child,
        seconds,
        #[cfg(windows)]
        job,
    )
}

fn wait_for_output(
    mut child: std::process::Child,
    seconds: u64,
    #[cfg(windows)] job: std::os::windows::io::OwnedHandle,
) -> Result<Output> {
    let stdout = Pipe::start(child.stdout.take().unwrap());
    let stderr = Pipe::start(child.stderr.take().unwrap());
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut timeout = false;
    // Also bound the wait for EOF. A helper can exit while its descendant
    // still holds the pipes, even after killing the direct child.
    let exit = loop {
        if stdout.reader.is_finished()
            && stderr.reader.is_finished()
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
            // The job is independent of the original child, which may have
            // exited already while descendants still hold inherited pipes.
            #[cfg(windows)]
            drop(job);
            let _ = child.kill();
            let exit = child.wait()?.code().unwrap_or(-1);
            let cleanup = Instant::now() + Duration::from_millis(100);
            while (!stdout.reader.is_finished() || !stderr.reader.is_finished())
                && Instant::now() < cleanup
            {
                thread::sleep(Duration::from_millis(2));
            }
            break exit;
        }
        thread::sleep(Duration::from_millis(20));
    };
    Ok(Output {
        stdout: stdout.finish()?,
        stderr: stderr.finish()?,
        exit,
        timeout,
        ..Default::default()
    }
    .bounded())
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
fn oversized_output_retains_bounded_evidence() {
    let pipe = Pipe::start(std::io::repeat(b'X').take(LIMIT as u64 + 1));
    while !pipe.reader.is_finished() {
        thread::yield_now();
    }
    let output = Output {
        stdout: pipe.finish().unwrap(),
        ..Default::default()
    }
    .bounded();
    assert!(output.truncated);
    assert_eq!(output.stdout.len(), LIMIT);
    assert!(output.stderr.contains("stdout 超过 8 MiB"));
}
