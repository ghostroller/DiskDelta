use crate::process;
use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(clap::Subcommand, Clone, Copy)]
pub enum Action {
    /// 注册系统级开机检查和半小时定时任务（需要管理员权限）
    Install,
    /// 查询系统调度器中的任务
    Status,
    /// 移除 DiskDelta 任务，保留配置和历史
    Uninstall,
}

pub fn manage(action: Action, dir: &Path) -> Result<()> {
    for line in report(action, dir)? {
        println!("{line}");
    }
    Ok(())
}

/// Called in the CLI process, including when the desktop requests an action.
/// Captures scheduler output so machine-readable replies never mix with text.
pub fn report(action: Action, dir: &Path) -> Result<Vec<String>> {
    execute(action, dir, false)
}

/// A status query alone cannot establish a successful change. All three
/// registrations must match after installation or be absent after removal.
#[cfg(windows)]
pub fn windows_desktop_status(
    dir: &Path,
    change: Option<crate::control::windows::ScheduleChange>,
) -> Result<(Vec<String>, bool)> {
    use crate::control::windows::ScheduleChange;
    let expected = change.map(|change| match change {
        ScheduleChange::Install => Target::Matching,
        ScheduleChange::UninstallVerified => Target::Absent,
    });
    let exe = env::current_exe()?;
    let dir = std::path::absolute(dir)?;
    let (lines, uniform) = Scheduler {
        exe: path_text(&exe)?,
        dir: path_text(&dir)?,
        verify: false,
        run: &|cmd| process::run(cmd, 30),
    }
    .windows_report(Action::Status)
    .context("无法核实系统计划，请检查调度器及管理员权限")?;
    if change.is_none() && uniform == Some(Target::Absent) && !is_windows_admin().unwrap_or(false) {
        // Get-ScheduledTask may omit SYSTEM jobs for a limited caller.
        return Ok((vec!["当前权限下未发现任务，无法确认是否已安装。请在管理员 PowerShell 中运行配套 CLI 的 schedule status 核实。".into()], false));
    }
    Ok((
        lines,
        uniform.is_some() && expected.is_none_or(|e| uniform == Some(e)),
    ))
}

/// Repeat the same registration checks when the user confirms removal.
pub fn desktop_uninstall(dir: &Path, preview: bool) -> Result<Vec<String>> {
    execute(
        if preview {
            Action::Status
        } else {
            Action::Uninstall
        },
        dir,
        true,
    )
}

/// Check the effective token. Membership in Administrators can be disabled
/// on a UAC-filtered token even when the account belongs to that group.
#[cfg(windows)]
pub fn is_windows_admin() -> Result<bool> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Security::{
        CheckTokenMembership, CreateWellKnownSid, SECURITY_MAX_SID_SIZE,
        WinBuiltinAdministratorsSid,
    };

    // A SID contains DWORD sub-authorities and needs DWORD alignment.
    let mut buffer = [0u32; (SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<u32>())];
    let sid = buffer.as_mut_ptr().cast();
    let mut bytes = SECURITY_MAX_SID_SIZE;
    let mut member = 0;
    // SAFETY: the aligned buffer holds at least `bytes` bytes, stays alive
    // for both calls and is read only after successful initialization.
    unsafe {
        if CreateWellKnownSid(WinBuiltinAdministratorsSid, null_mut(), sid, &mut bytes) == 0 {
            return Err(std::io::Error::last_os_error()).context("无法获取 Windows 管理员组标识");
        }
        // A null token handle selects the caller's effective token.
        if CheckTokenMembership(null_mut(), sid, &mut member) == 0 {
            return Err(std::io::Error::last_os_error()).context("无法核实 Windows 管理员权限");
        }
    }
    Ok(member != 0)
}

#[cfg(any(windows, test))]
fn check_windows_permission(action: Action, is_admin: impl FnOnce() -> Result<bool>) -> Result<()> {
    if !matches!(action, Action::Status) {
        ensure!(
            is_admin()?,
            "更改 Windows 系统计划需要管理员权限，未改动计划。请在管理员 PowerShell 中运行配套的 diskdelta.exe schedule 命令"
        );
    }
    Ok(())
}

fn execute(action: Action, dir: &Path, verify: bool) -> Result<Vec<String>> {
    let exe = env::current_exe()?;
    if matches!(action, Action::Install) {
        ensure!(
            !exe.file_stem().is_some_and(|name| name == "diskdelta-gui"),
            "安装计划需要使用配套的 diskdelta 命令行程序"
        );
    }
    #[cfg(windows)]
    check_windows_permission(action, is_windows_admin)?;
    let dir = std::path::absolute(dir)?;
    let scheduler = Scheduler {
        exe: path_text(&exe)?,
        dir: path_text(&dir)?,
        verify,
        run: &|cmd| process::run(cmd, 30),
    };
    let mut lines = match env::consts::OS {
        "linux" => scheduler.systemd(action, Path::new("/etc/systemd/system")),
        "macos" => scheduler.launchd(action, Path::new("/Library/LaunchDaemons")),
        "windows" => scheduler.windows(action),
        os => bail!("不支持 {os} 的调度器"),
    }
    .context(if matches!(action, Action::Status) {
        "无法核实系统计划，请检查调度器及管理员权限"
    } else if cfg!(windows) {
        "Windows 系统计划变更失败"
    } else {
        "操作系统计划失败，请检查调度器及管理员权限"
    })?;
    if !matches!(action, Action::Status) {
        lines.clear();
    }
    match action {
        Action::Install => lines.push(format!("已安装系统计划，数据目录 {}", dir.display())),
        Action::Uninstall => lines.push("已移除 DiskDelta 计划，保留历史".into()),
        Action::Status if verify => {
            lines = vec![
                format!("已注册程序    {}", exe.display()),
                format!("数据目录    {}", dir.display()),
            ];
        }
        Action::Status => {}
    }
    Ok(lines)
}

fn path_text(path: &Path) -> Result<&str> {
    let text = path.to_str().context("任务路径必须是 UTF-8")?;
    ensure!(!text.chars().any(char::is_control), "任务路径包含控制字符");
    Ok(text)
}

// Never replace or delete an unrelated file that happens to have the same name.
fn managed(path: &Path) -> Result<Option<String>> {
    ensure!(!path.is_symlink(), "拒绝修改符号链接 {}", path.display());
    if !path.try_exists()? {
        return Ok(None);
    }
    ensure!(path.is_file(), "{} 不是常规文件", path.display());
    let data = fs::read_to_string(path)?;
    ensure!(
        matches!(
            data.lines().next(),
            Some("# Managed by DiskDelta" | "<!-- Managed by DiskDelta -->")
        ),
        "已有其他文件占用 {}，未改动该文件",
        path.display()
    );
    Ok(Some(data))
}

// launchd rejects group/world writable jobs. fs::write alone preserves an
// existing unsafe mode and otherwise depends on the invoking shell's umask.
fn write_job(path: &Path, data: &str) -> Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o644);
    }
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = options.open(&temp)?;
    let save = || -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o644))?;
        }
        file.write_all(data.as_bytes())?;
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    };
    let result = save();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

struct JobFile {
    path: PathBuf,
    old: Option<String>,
    new: String,
}

impl JobFile {
    fn new(path: PathBuf, new: String) -> Result<Self> {
        Ok(Self {
            old: managed(&path)?,
            path,
            new,
        })
    }
    fn matches(&self) -> bool {
        self.old.as_ref() == Some(&self.new)
    }
    fn apply(&self, install: bool) -> Result<()> {
        ensure!(
            managed(&self.path)? == self.old,
            "配置已变化 {}",
            self.path.display()
        );
        if install {
            write_job(&self.path, &self.new)?;
        } else if self.old.is_some() {
            fs::remove_file(&self.path)?;
        }
        Ok(())
    }
    fn restore(&self) -> Result<()> {
        let current = managed(&self.path)?;
        if current != self.old {
            ensure!(
                current.is_none() || current.as_ref() == Some(&self.new),
                "配置已被其他程序修改 {}",
                self.path.display()
            );
            if let Some(old) = &self.old {
                write_job(&self.path, old)?;
            } else {
                fs::remove_file(&self.path)?;
            }
        }
        Ok(())
    }
}

// A scheduler can reject a command after applying part of it (e.g. enable
// succeeds but start fails). Include the failing job in reverse-order recovery.
fn change_all<T>(
    jobs: &[T],
    apply: impl Fn(&T) -> Result<()>,
    restore: impl Fn(&T) -> Result<()>,
) -> Result<()> {
    for (i, job) in jobs.iter().enumerate() {
        if let Err(error) = apply(job) {
            let mut errors = Vec::new();
            for item in jobs[..=i].iter().rev() {
                if let Err(e) = restore(item) {
                    errors.push(format!("{e:#}"));
                }
            }
            if errors.is_empty() {
                bail!("{error:#}。已恢复原计划配置");
            }
            bail!(
                "{error:#}。恢复未完成，请核对系统任务并重新查询计划。{}",
                errors.join(" / ")
            );
        }
    }
    Ok(())
}

const MISMATCH: &str = "无法确认已注册的程序和数据目录与当前目标一致，已阻止卸载。请检查系统任务并使用注册时的程序和目录";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Absent,
    Matching,
    Different,
    Unknown,
}

impl Target {
    fn label(self) -> &'static str {
        match self {
            Self::Absent => "未安装",
            Self::Matching => "目标匹配",
            Self::Different => "目标不匹配",
            Self::Unknown => "无法核实目标",
        }
    }

    // Run inside change_all so an acknowledged but ineffective command is
    // recovered in exactly the same way as a command that returned an error.
    fn confirm(self, job: &str, install: bool) -> Result<()> {
        let expected = if install {
            Self::Matching
        } else {
            Self::Absent
        };
        ensure!(
            self == expected,
            "{job} 变更后复核失败，{}，预期{}",
            self.label(),
            expected.label()
        );
        Ok(())
    }
}

struct Scheduler<'a> {
    exe: &'a str,
    dir: &'a str,
    verify: bool,
    run: &'a dyn Fn(&mut Command) -> Result<process::Output>,
}

impl Scheduler<'_> {
    fn exec(&self, cmd: &mut Command) -> Result<String> {
        let out = (self.run)(cmd)?;
        ensure!(!out.timeout, "{:?} 超时", cmd.get_program());
        // Only an explicit "no such service" can confirm removal.
        if cmd.get_program() == "/bin/launchctl"
            && cmd.get_args().next().is_some_and(|arg| arg == "print")
        {
            if out.exit == 113 {
                return Ok(String::new());
            }
            ensure!(
                out.exit != 0 || !out.stdout.trim().is_empty(),
                "launchctl 未返回任务信息，无法核实目标"
            );
        }
        ensure!(
            out.exit == 0,
            "{:?} 退出码 {} {} {}",
            cmd.get_program(),
            out.exit,
            out.stderr.trim(),
            out.stdout.trim()
        );
        Ok(out.stdout)
    }

    fn systemd(&self, action: Action, root: &Path) -> Result<Vec<String>> {
        let mut lines = Vec::new();
        let ctl = |args: &[&str]| self.exec(Command::new("systemctl").args(args));
        // The ':' command prefix disables $ expansion. Escape unit specifiers separately.
        let quote = |s: &str| {
            format!(
                "\"{}\"",
                s.replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('%', "%%")
            )
        };
        struct Pair {
            unit: String,
            timer: JobFile,
            service: JobFile,
            enabled: bool,
            active: bool,
        }
        let mut jobs = Vec::new();
        for (kind, when) in [
            ("boot", "OnBootSec=2min"),
            ("timer", "OnCalendar=*-*-* *:00,30:00\nPersistent=true"),
        ] {
            let unit = format!("diskdelta-{kind}.timer");
            let timer = JobFile::new(
                root.join(&unit),
                format!(
                    "# Managed by DiskDelta\n[Timer]\n{when}\nAccuracySec=1s\n[Install]\nWantedBy=timers.target\n"
                ),
            )?;
            let service = JobFile::new(
                root.join(format!("diskdelta-{kind}.service")),
                format!(
                    "# Managed by DiskDelta\n[Service]\nType=oneshot\nExecStart={} --data-dir {} check --trigger {kind}\n",
                    quote(&format!(":{}", self.exe)),
                    quote(self.dir)
                ),
            )?;
            jobs.push(Pair {
                unit,
                timer,
                service,
                enabled: false,
                active: false,
            });
        }
        // A vendor or runtime unit can occupy a name even when /etc has no file.
        if matches!(action, Action::Install) {
            let known = ctl(&[
                "list-unit-files",
                "--no-legend",
                "--no-pager",
                "diskdelta-*",
            ])?;
            for file in jobs.iter().flat_map(|j| [&j.timer, &j.service]) {
                let name = file.path.file_name().unwrap().to_str().unwrap();
                ensure!(
                    file.old.is_some()
                        || !known
                            .lines()
                            .any(|line| line.split_whitespace().next() == Some(name)),
                    "已有同名系统单元 {name}，未改动计划"
                );
            }
        }
        let inspect = |job: &Pair| -> Result<(Target, String)> {
            let state = ctl(&[
                "show",
                &job.unit,
                "-p",
                "UnitFileState,LoadState,ActiveState,NextElapseUSecRealtime,FragmentPath,DropInPaths,NeedDaemonReload",
            ])?;
            let timer = managed(&job.timer.path)?;
            let service = managed(&job.service.path)?;
            let target = match (timer, service) {
                (None, None)
                    if state.lines().any(|l| l == "LoadState=not-found")
                        && state.lines().any(|l| l == "ActiveState=inactive") =>
                {
                    Target::Absent
                }
                (Some(timer), Some(service)) => {
                    let unchanged = |out: &str, file: &Path| {
                        let fragment = format!("FragmentPath={}", file.display());
                        out.lines().any(|l| l == fragment)
                            && out.lines().any(|l| l == "LoadState=loaded")
                            && out.lines().any(|l| l == "NeedDaemonReload=no")
                            && !out
                                .lines()
                                .any(|l| l.starts_with("DropInPaths=") && l != "DropInPaths=")
                    };
                    let service_state = ctl(&[
                        "show",
                        job.service.path.file_name().unwrap().to_str().unwrap(),
                        "-p",
                        "LoadState,FragmentPath,DropInPaths,NeedDaemonReload",
                    ])?;
                    if !unchanged(&state, &job.timer.path)
                        || !unchanged(&service_state, &job.service.path)
                    {
                        Target::Unknown
                    } else if timer != job.timer.new || service != job.service.new {
                        Target::Different
                    } else {
                        Target::Matching
                    }
                }
                _ => Target::Unknown,
            };
            Ok((target, state))
        };
        for job in &mut jobs {
            let service = job.service.old.is_some();
            let (target, state) = inspect(job)?;
            ensure!(!self.verify || target == Target::Matching, MISMATCH);
            lines.push(format!("{}    {}", job.unit, target.label()));
            if target == Target::Absent {
                continue;
            }
            let has = |s: &str| state.lines().any(|l| l == s);
            job.enabled = has("UnitFileState=enabled");
            job.active = has("ActiveState=active");
            if !matches!(action, Action::Status) {
                ensure!(
                    target != Target::Unknown,
                    "无法核实 {} 的实际来源或配置，未改动计划",
                    job.unit
                );
                ensure!(
                    (job.enabled || has("UnitFileState=disabled"))
                        && (job.active || has("ActiveState=inactive") || has("ActiveState=failed")),
                    "无法确认 {} 的启用或运行状态，未改动计划",
                    job.unit
                );
            }
            if !service {
                lines.push("缺少关联服务配置".into());
            }
            lines.extend(state.trim().lines().map(str::to_owned));
        }
        if matches!(action, Action::Status) {
            return Ok(lines);
        }
        let install = matches!(action, Action::Install);
        jobs.retain(|j| install || j.timer.old.is_some() || j.service.old.is_some());
        change_all(
            &jobs,
            |job| {
                if !install && job.timer.old.is_some() {
                    ctl(&["disable", "--now", &job.unit])?;
                }
                job.service.apply(install)?;
                job.timer.apply(install)?;
                ctl(&["daemon-reload"])?;
                if install {
                    ctl(&["enable", "--now", &job.unit])?;
                }
                let (target, state) = inspect(job)?;
                target.confirm(&job.unit, install)?;
                ensure!(
                    !install
                        || (state.lines().any(|l| l == "UnitFileState=enabled")
                            && state.lines().any(|l| l == "ActiveState=active")),
                    "{} 未启用或未运行",
                    job.unit
                );
                Ok(())
            },
            |job| {
                // Stop a newly enabled timer while its unit still exists.
                let stop = if job.timer.old.is_none()
                    && managed(&job.timer.path)?.as_ref() == Some(&job.timer.new)
                {
                    ctl(&["disable", "--now", &job.unit]).map(|_| ())
                } else {
                    Ok(())
                };
                let service = job.service.restore();
                job.timer.restore()?;
                service?;
                ctl(&["daemon-reload"])?;
                if job.timer.old.is_some() {
                    ctl(&[if job.enabled { "enable" } else { "disable" }, &job.unit])?;
                    ctl(&[if job.active { "start" } else { "stop" }, &job.unit])?;
                }
                stop
            },
        )?;
        Ok(lines)
    }

    fn launchd(&self, action: Action, root: &Path) -> Result<Vec<String>> {
        let mut lines = Vec::new();
        let ctl = |args: &[&str]| self.exec(Command::new("/bin/launchctl").args(args));
        let xml = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        let inspect = |target: &str, file: &JobFile| -> Result<(Target, bool)> {
            let info = ctl(&["print", target])?;
            let current = managed(&file.path)?;
            if info.is_empty() {
                return Ok((
                    if current.is_none() {
                        Target::Absent
                    } else {
                        Target::Unknown
                    },
                    false,
                ));
            }
            let path = format!("path = {}", file.path.display());
            let args: Vec<_> = info.lines().map(str::trim).collect();
            if current.is_none() || !args.contains(&path.as_str()) {
                return Ok((Target::Unknown, true));
            }
            let status = match args.windows(3).find(|a| a[1] == "--data-dir") {
                Some(a)
                    if a[0] == self.exe
                        && a[2] == self.dir
                        && current.as_ref() == Some(&file.new) =>
                {
                    Target::Matching
                }
                Some(_) => Target::Different,
                None => Target::Unknown,
            };
            Ok((status, true))
        };
        let mut jobs = Vec::new();
        for kind in ["boot", "timer"] {
            let label = format!("local.diskdelta.{kind}");
            let target = format!("system/{label}");
            let (prefix, when) = if kind == "boot" {
                // The script is fixed. Neither path is interpreted by the shell.
                (
                    r#"<string>/bin/sh</string><string>-c</string><string>/bin/sleep 120; exec "$@"</string><string>sh</string>"#,
                    "<key>RunAtLoad</key><true/>",
                )
            } else {
                (
                    "",
                    "<key>StartCalendarInterval</key><array>
<dict><key>Minute</key><integer>0</integer></dict>
<dict><key>Minute</key><integer>30</integer></dict></array>",
                )
            };
            let data = format!(
                r#"<!-- Managed by DiskDelta -->
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array>{prefix}
<string>{}</string><string>--data-dir</string><string>{}</string>
<string>check</string><string>--trigger</string><string>{kind}</string>
</array>{when}
</dict></plist>
"#,
                xml(self.exe),
                xml(self.dir)
            );
            let file = JobFile::new(root.join(format!("{label}.plist")), data)?;
            let (status, loaded) = inspect(&target, &file)?;
            if self.verify {
                ensure!(
                    file.matches() && (!loaded || status == Target::Matching),
                    MISMATCH
                );
            }
            if loaded && !matches!(action, Action::Status) {
                ensure!(
                    status != Target::Unknown,
                    "无法核实已加载任务的来源或参数 {label}"
                );
                // The on-disk plist cannot restore a different live command.
                ensure!(
                    !matches!(action, Action::Install)
                        || !file.matches()
                        || status == Target::Matching,
                    "{label} 已加载的目标与配置不匹配，请核对原计划并卸载后重新安装"
                );
            }
            lines.push(format!(
                "{label} 配置={} 已加载={loaded}    {}",
                file.old.is_some(),
                status.label()
            ));
            match action {
                Action::Install if !file.matches() || !loaded => {}
                Action::Uninstall if file.old.is_some() => {}
                _ => continue,
            }
            jobs.push((target, file, loaded));
        }
        let install = matches!(action, Action::Install);
        change_all(
            &jobs,
            |(target, file, loaded)| {
                if *loaded {
                    ctl(&["bootout", target])?;
                }
                file.apply(install)?;
                if install {
                    ctl(&["bootstrap", "system", path_text(&file.path)?])?;
                }
                inspect(target, file)?.0.confirm(target, install)
            },
            |(target, file, loaded)| {
                let state = ctl(&["print", target]);
                let running = state.as_ref().is_ok_and(|s| !s.is_empty());
                let replace = managed(&file.path)? != file.old;
                let stop = if running && (!loaded || replace) {
                    ctl(&["bootout", target]).map(|_| ())
                } else {
                    Ok(())
                };
                file.restore()?;
                state?;
                stop?;
                if *loaded && (!running || replace) {
                    ctl(&["bootstrap", "system", path_text(&file.path)?])?;
                }
                Ok(())
            },
        )?;
        Ok(lines)
    }

    fn windows(&self, action: Action) -> Result<Vec<String>> {
        self.windows_report(action).map(|(lines, _)| lines)
    }

    fn windows_report(&self, action: Action) -> Result<(Vec<String>, Option<Target>)> {
        const INSPECT: &str = r#"
if ($task) {
    $target = if (@($task.Actions).Count -ne 1 -or !$task.Actions[0].Execute) { 'unknown' }
              elseif ($matchesTarget) { 'match' } else { 'mismatch' }
    "$($task.State)`t$target"
    if ($env:DD_SAVE -eq '1') { Export-ScheduledTask -TaskName $name -TaskPath '\' }
} else { 'Not installed' }
"#;
        const REMOVE: &str = "if ($task) { $task | Unregister-ScheduledTask -Confirm:$false }";
        const RESTORE: &str = r#"Register-ScheduledTask -TaskName $name -TaskPath '\' -Xml $env:DD_XML -Force | Out-Null"#;
        const INSTALL: &str = r#"
switch ($name) {
    'DiskDelta-Boot'  { $trigger = New-ScheduledTaskTrigger -AtStartup
                        $trigger.Delay = 'PT2M' }
    'DiskDelta-Timer' { $trigger = New-ScheduledTaskTrigger -Once -At (Get-Date).Date -RepetitionInterval (New-TimeSpan -Minutes 30) }
    'DiskDelta-Logon' { $trigger = New-ScheduledTaskTrigger -AtLogOn }
}
$action = New-ScheduledTaskAction -Execute $env:DD_EXE -Argument $env:DD_ARGS
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName $name -TaskPath '\' -Description $owner -Action $action -Trigger $trigger -Settings $settings -User SYSTEM -RunLevel Highest -Force | Out-Null
"#;
        let shell =
            PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
                .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        if matches!(action, Action::Install) {
            ensure!(
                !self.dir.contains(['"', '%']) && !self.exe.contains(['"', '%']),
                "Windows 任务路径不能包含双引号或百分号"
            );
        }
        // Escape a trailing backslash before the closing quote, e.g. a drive root.
        let dir = if self.dir.ends_with('\\') {
            format!("{}.", self.dir)
        } else {
            self.dir.to_owned()
        };
        let inspect_only = matches!(action, Action::Status);
        let call = |name: &str, args: &str, body: &str, xml: &str, undo: bool, post: bool| {
            let script = format!(
                r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$owner = 'Managed by DiskDelta'
$name = $env:DD_NAME
$names = @('DiskDelta-Boot','DiskDelta-Timer','DiskDelta-Logon')
$jobs = Get-ScheduledTask | Where-Object {{ $_.TaskPath -eq '\' -and $_.TaskName -in $names }}
foreach ($job in $jobs) {{
    if ($job.Description -ne $owner) {{ throw ('Task name in use: ' + $job.TaskName) }}
}}
$task = $jobs | Where-Object {{ $_.TaskName -eq $name }}
$matchesTarget = $task -and @($task.Actions).Count -eq 1 -and
    $task.Actions[0].Execute -ceq $env:DD_EXE -and $task.Actions[0].Arguments -ceq $env:DD_ARGS
if ($env:DD_VERIFY -eq '1' -and !$matchesTarget) {{
    throw ('Cannot verify task target: ' + $name)
}}
if ($env:DD_UNDO -eq '1' -and $task) {{
    if ($env:DD_XML -and (Export-ScheduledTask -TaskName $name -TaskPath '\').Trim() -ceq $env:DD_XML) {{ exit 0 }}
    if (!$matchesTarget) {{ throw ('Task target has changed: ' + $name) }}
}}
{body}
"#
            );
            self.exec(
                Command::new(&shell)
                    .args(["-NonInteractive", "-NoProfile", "-Command", &script])
                    .env("DD_NAME", name)
                    .env("DD_EXE", self.exe)
                    .env("DD_ARGS", args)
                    .env("DD_XML", xml)
                    .env("DD_SAVE", if inspect_only || post { "0" } else { "1" })
                    .env("DD_UNDO", if undo { "1" } else { "0" })
                    .env(
                        "DD_VERIFY",
                        if self.verify && !undo && !post {
                            "1"
                        } else {
                            "0"
                        },
                    ),
            )
            .map_err(|err| {
                // Keep the job name and recovery result added by change_all
                // without echoing PowerShell's multi-line invocation trace.
                let message = err.to_string();
                if matches!(body, INSTALL | RESTORE | REMOVE)
                    && (message.contains("Register-ScheduledTask") || message.contains("Unregister-ScheduledTask"))
                    && (message.contains("0x80070005") || message.contains("0X80070005"))
                {
                    let operation = if body == REMOVE { "Unregister-ScheduledTask" } else { "Register-ScheduledTask" };
                    anyhow::anyhow!(
                        "{operation} 拒绝访问（0x80070005）。请检查 Windows 组策略和任务计划程序中的任务权限"
                    )
                } else {
                    err
                }
            })
        };
        let inspect = |name: &str, args: &str, post: bool| -> Result<_> {
            let out = call(name, args, INSPECT, "", false, post).with_context(|| {
                if self.verify && !post {
                    MISMATCH.to_owned()
                } else {
                    format!("无法核实任务 {name}")
                }
            })?;
            let (first, xml) = out.trim().split_once('\n').unwrap_or((out.trim(), ""));
            let (state, target) = match first.trim().split_once('\t') {
                Some((state, "match")) => (state, Target::Matching),
                Some((state, "mismatch")) => (state, Target::Different),
                Some((state, _)) => (state, Target::Unknown),
                None if first.trim() == "Not installed" => ("Not installed", Target::Absent),
                None => (first.trim(), Target::Unknown),
            };
            ensure!(!state.is_empty(), "无法读取任务 {name}");
            Ok((target, state.to_owned(), xml.to_owned()))
        };
        let mut lines = Vec::new();
        let mut jobs = Vec::new();
        let mut all_matching = true;
        let mut all_absent = true;
        for (name, tail) in [
            ("DiskDelta-Boot", "check --trigger boot"),
            ("DiskDelta-Timer", "check --trigger timer"),
            ("DiskDelta-Logon", "flush"),
        ] {
            let args = format!(r#"--data-dir "{dir}" {tail}"#);
            let (target, state, xml) = inspect(name, &args, false)?;
            all_matching &= target == Target::Matching;
            all_absent &= target == Target::Absent;
            let exists = target != Target::Absent;
            ensure!(!self.verify || target == Target::Matching, MISMATCH);
            lines.push(format!("{name} {state}    {}", target.label()));
            if inspect_only || (!exists && matches!(action, Action::Uninstall)) {
                continue;
            }
            ensure!(
                target != Target::Unknown,
                "无法核实任务 {name} 的目标，未改动计划"
            );
            ensure!(
                !exists || (!xml.is_empty() && xml.encode_utf16().count() < 32000),
                "无法备份任务 {name}，未改动计划"
            );
            jobs.push((name, args, xml));
        }
        let body = if matches!(action, Action::Install) {
            INSTALL
        } else {
            REMOVE
        };
        change_all(
            &jobs,
            |(name, args, _)| {
                call(name, args, body, "", false, false).context(*name)?;
                inspect(name, args, true)?
                    .0
                    .confirm(name, matches!(action, Action::Install))
            },
            |(name, args, xml)| {
                let undo = if xml.is_empty() { REMOVE } else { RESTORE };
                call(name, args, undo, xml, true, false)
                    .map(|_| ())
                    .context(*name)
            },
        )?;
        let uniform = if all_matching {
            Some(Target::Matching)
        } else if all_absent {
            Some(Target::Absent)
        } else {
            None
        };
        Ok((lines, uniform))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        collections::HashMap,
    };

    #[test]
    fn windows_status_requires_every_task_to_reach_the_requested_state() -> Result<()> {
        for (baseline, timer, installed, removed) in [
            ("Ready\tmatch", "Ready\tmatch", true, false),
            ("Ready\tmatch", "Not installed", false, false),
            ("Not installed", "Not installed", false, true),
            ("Not installed", "Ready\tmatch", false, false),
            ("Not installed", "Ready\tmismatch", false, false),
            ("Not installed", "Ready\tunknown", false, false),
        ] {
            let scheduler = Scheduler {
                exe: r"C:\DiskDelta\diskdelta.exe",
                dir: r"C:\Data",
                verify: false,
                run: &|cmd| {
                    let is_timer = cmd
                        .get_envs()
                        .any(|(k, v)| k == "DD_NAME" && v == Some("DiskDelta-Timer".as_ref()));
                    Ok(process::Output {
                        stdout: if is_timer { timer } else { baseline }.into(),
                        ..Default::default()
                    })
                },
            };
            let (lines, uniform) = scheduler.windows_report(Action::Status)?;
            assert_eq!(lines.len(), 3);
            assert_eq!(uniform == Some(Target::Matching), installed);
            assert_eq!(uniform == Some(Target::Absent), removed);
            assert_eq!(uniform.is_some(), installed || removed);
        }
        Ok(())
    }

    #[test]
    fn windows_permission_check_fails_closed_but_does_not_gate_status() -> Result<()> {
        check_windows_permission(Action::Status, || panic!("unexpected privilege check"))?;
        for action in [Action::Install, Action::Uninstall] {
            check_windows_permission(action, || Ok(true))?;
            let denied = check_windows_permission(action, || Ok(false)).unwrap_err();
            assert!(denied.to_string().contains("未改动计划"));
            let unknown = check_windows_permission(action, || bail!("token error")).unwrap_err();
            assert_eq!(unknown.to_string(), "token error");
        }
        Ok(())
    }

    #[test]
    fn windows_registration_denial_keeps_job_and_rollback_diagnostics() {
        for rollback_fails in [false, true] {
            let undo = Cell::new(false);
            let scheduler = Scheduler {
                exe: r"C:\DiskDelta\diskdelta.exe",
                dir: r"C:\Data",
                verify: false,
                run: &|cmd| {
                    let mut out = process::Output::default();
                    let script = cmd.get_args().nth(3).unwrap().to_str().unwrap();
                    if script.contains("$task.State") {
                        out.stdout = "Not installed".into();
                    } else if script.contains("Register-ScheduledTask") {
                        out.exit = 1;
                        out.stderr = concat!(
                            "Register-ScheduledTask : 拒绝访问。\r\n+ invocation trace\r\n",
                            "FullyQualifiedErrorId : HRESULT 0x80070005,Register-ScheduledTask"
                        )
                        .into();
                    } else {
                        assert!(script.contains("Unregister-ScheduledTask"));
                        undo.set(true);
                        if rollback_fails {
                            bail!("restore failed");
                        }
                    }
                    Ok(out)
                },
            };
            let message = scheduler.windows(Action::Install).unwrap_err().to_string();
            assert!(undo.get());
            for text in ["DiskDelta-Boot", "0x80070005", "组策略", "任务权限"] {
                assert!(message.contains(text), "{message}");
            }
            assert!(!message.contains("invocation trace"));
            if rollback_fails {
                assert!(message.contains("恢复未完成") && message.contains("restore failed"));
            } else {
                assert!(message.contains("已恢复原计划配置"));
            }
        }
    }

    #[test]
    fn authorization_failure_is_never_reported_as_a_success() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let scheduler = Scheduler {
            exe: "/usr/local/bin/diskdelta",
            dir: "/data",
            verify: false,
            run: &|_| {
                Ok(process::Output {
                    exit: 1,
                    stderr: "Permission denied".into(),
                    ..Default::default()
                })
            },
        };
        for action in [Action::Install, Action::Status, Action::Uninstall] {
            for result in [
                scheduler.windows(action),
                scheduler.launchd(action, temp.path()),
            ] {
                assert!(format!("{:#}", result.unwrap_err()).contains("Permission denied"));
            }
        }
        assert_eq!(temp.path().read_dir()?.count(), 0);
        Ok(())
    }

    fn systemd_state(root: &Path, unit: &str) -> String {
        format!(
            "LoadState=loaded\nUnitFileState=enabled\nActiveState=active\nFragmentPath={}\nNeedDaemonReload=no\n",
            root.join(unit).display()
        )
    }

    const NOT_FOUND: &str = "LoadState=not-found\nActiveState=inactive\n";

    fn simulate(
        test: impl Fn(&str, &Path, Scheduler<'_>, &RefCell<HashMap<String, String>>) -> Result<()>,
    ) -> Result<()> {
        for os in ["linux", "macos", "windows"] {
            let temp = tempfile::tempdir()?;
            let root = temp.path();
            let history = root.join("diskdelta.sqlite");
            fs::write(&history, b"retained")?;
            let tasks = RefCell::new(HashMap::<String, String>::new());
            let run = |cmd: &mut Command| {
                let mut out = process::Output::default();
                let mut tasks = tasks.borrow_mut();
                let args: Vec<_> = cmd.get_args().map(|a| a.to_str().unwrap()).collect();
                match os {
                    "linux" => {
                        assert_eq!(cmd.get_program(), "systemctl");
                        match args.as_slice() {
                            ["daemon-reload"] | ["list-unit-files", ..] => {}
                            ["enable", "--now", timer] | ["enable", timer] | ["start", timer] => {
                                tasks.insert(timer.to_string(), String::new());
                            }
                            ["disable", "--now", timer] => {
                                tasks.remove(*timer);
                            }
                            ["show", unit, ..] => {
                                out.stdout = if tasks.contains_key(*unit)
                                    || (unit.ends_with(".service") && root.join(unit).exists())
                                {
                                    systemd_state(root, unit)
                                } else {
                                    NOT_FOUND.into()
                                };
                            }
                            _ => panic!("unexpected systemctl {args:?}"),
                        }
                    }
                    "macos" => {
                        assert_eq!(cmd.get_program(), "/bin/launchctl");
                        match args.as_slice() {
                            ["print", target] => {
                                if let Some(program) = tasks.get(*target) {
                                    let label = target.trim_start_matches("system/");
                                    out.stdout = format!(
                                        "path = {}\n{program}\n--data-dir\n/data <&> %u $HOME\n",
                                        root.join(format!("{label}.plist")).display()
                                    );
                                } else {
                                    out.exit = 113
                                }
                            }
                            ["bootstrap", "system", path] => {
                                let file = Path::new(path);
                                assert_eq!(file.parent(), Some(root));
                                let label = file.file_stem().unwrap().to_str().unwrap();
                                let xml = fs::read_to_string(file)?;
                                assert!(xml.contains("/Disk &amp; Delta"));
                                assert!(xml.contains("/data &lt;&amp;&gt;"));
                                let (before, _) =
                                    xml.split_once("</string><string>--data-dir").unwrap();
                                let (_, program) = before.rsplit_once("<string>").unwrap();
                                assert!(
                                    tasks
                                        .insert(
                                            format!("system/{label}"),
                                            program.replace("&amp;", "&")
                                        )
                                        .is_none()
                                );
                                if label.ends_with(".boot") {
                                    assert!(xml.contains("RunAtLoad") && xml.contains("sleep 120"));
                                    assert!(xml.contains(r#"exec "$@""#));
                                } else {
                                    assert!(xml.contains("StartCalendarInterval"));
                                    assert!(xml.contains("<integer>30</integer>"));
                                }
                                #[cfg(target_os = "macos")]
                                process::checked(
                                    Command::new("/usr/bin/plutil").arg("-lint").arg(file),
                                )?;
                            }
                            ["bootout", target] => {
                                assert!(tasks.remove(*target).is_some());
                            }
                            _ => panic!("unexpected launchctl {args:?}"),
                        }
                    }
                    "windows" => {
                        assert!(
                            cmd.get_program()
                                .to_str()
                                .unwrap()
                                .ends_with("powershell.exe")
                        );
                        let get = |name: &str| {
                            cmd.get_envs()
                                .find(|(k, _)| *k == name)
                                .unwrap()
                                .1
                                .unwrap()
                                .to_str()
                                .unwrap()
                        };
                        let name = get("DD_NAME");
                        let script = args.last().unwrap();
                        assert!(!script.contains(get("DD_EXE")));
                        let correct_dir =
                            get("DD_ARGS").starts_with(r#"--data-dir "C:\$weird & 'path" "#);
                        assert!(
                            correct_dir || get("DD_ARGS").starts_with(r#"--data-dir "C:\other" "#)
                        );
                        assert!(script.contains("Task name in use"));
                        assert!(
                            script.contains("foreach ($job in $jobs)")
                                && script.contains("DiskDelta-Logon")
                        );
                        // Parse one copy of each generated script on Windows.
                        // Creating a ScriptBlock does not invoke it.
                        #[cfg(windows)]
                        if name == "DiskDelta-Boot" {
                            process::checked(
                                Command::new(cmd.get_program())
                                    .args(["-NoProfile", "-NonInteractive", "-Command",
                                        "$ErrorActionPreference='Stop'; [void][scriptblock]::Create($env:DD_PARSE_ONLY)"])
                                    .env("DD_PARSE_ONLY", script),
                            )?;
                        }
                        let matches =
                            tasks.get(name).is_some_and(|exe| exe == get("DD_EXE")) && correct_dir;
                        if get("DD_VERIFY") == "1" {
                            assert!(script.contains("$task.Actions[0].Execute -ceq $env:DD_EXE"));
                            assert!(
                                script.contains("$task.Actions[0].Arguments -ceq $env:DD_ARGS")
                            );
                            if !matches {
                                bail!("Cannot verify task target");
                            }
                        }
                        if script.contains("-Xml $env:DD_XML") {
                            assert_eq!(get("DD_XML"), "<Task/>");
                            tasks.insert(name.into(), "/Disk & Delta".into());
                        } else if script.contains("Register-ScheduledTask") {
                            assert!(
                                script.contains("-StartWhenAvailable") && script.contains("-Force")
                            );
                            assert!(script.contains("PT2M") && script.contains("-Minutes 30"));
                            assert_eq!(
                                get("DD_ARGS").ends_with("flush"),
                                name == "DiskDelta-Logon"
                            );
                            tasks.insert(name.to_string(), get("DD_EXE").into());
                        } else if script.contains("Unregister-ScheduledTask") {
                            tasks.remove(name);
                        } else {
                            assert!(script.contains("$task.State"));
                            if tasks.contains_key(name) {
                                assert!(script.contains("elseif ($matchesTarget)"));
                                out.stdout = if matches {
                                    "Ready\tmatch\r\n"
                                } else {
                                    "Ready\tmismatch\r\n"
                                }
                                .into();
                                if get("DD_SAVE") == "1" {
                                    out.stdout.push_str("<Task/>\r\n");
                                }
                            } else {
                                out.stdout = "Not installed\r\n".into();
                            }
                        }
                    }
                    _ => unreachable!(),
                }
                Ok(out)
            };
            let scheduler = Scheduler {
                exe: "/Disk & Delta",
                dir: if os == "windows" {
                    r"C:\$weird & 'path"
                } else {
                    "/data <&> %u $HOME"
                },
                verify: false,
                run: &run,
            };
            test(os, root, scheduler, &tasks)?;
            assert_eq!(fs::read(&history)?, b"retained");
        }
        Ok(())
    }

    fn execute_fake(
        os: &str,
        root: &Path,
        scheduler: &Scheduler,
        action: Action,
    ) -> Result<Vec<String>> {
        match os {
            "linux" => scheduler.systemd(action, root),
            "macos" => scheduler.launchd(action, root),
            "windows" => scheduler.windows(action),
            _ => unreachable!(),
        }
    }

    fn changes_periodic_job(os: &str, cmd: &Command) -> bool {
        let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
        match os {
            "linux" => args.contains(&"--now") && args.contains(&"diskdelta-timer.timer"),
            "macos" => {
                matches!(args[0], "bootstrap" | "bootout")
                    && args.last().unwrap().contains("diskdelta.timer")
            }
            _ => {
                cmd.get_envs()
                    .any(|(k, v)| k == "DD_NAME" && v.unwrap() == "DiskDelta-Timer")
                    && !args.last().unwrap().contains("$task.State")
            }
        }
    }

    #[test]
    fn three_schedulers_are_repeatable_and_preserve_history() -> Result<()> {
        simulate(|os, root, scheduler, tasks| {
            let run = scheduler.run;
            let exec = |s: &Scheduler, a| execute_fake(os, root, s, a);
            let manage = |action| exec(&scheduler, action);
            let fail = Cell::new(true);
            let fail_after_change = |cmd: &mut Command| {
                let out = run(cmd)?;
                if changes_periodic_job(os, cmd) && fail.replace(false) {
                    bail!("simulated failure after change");
                }
                Ok(out)
            };
            let faulty = Scheduler {
                run: &fail_after_change,
                exe: "/Disk & Delta 2",
                ..scheduler
            };
            let err = exec(&faulty, Action::Install).unwrap_err();
            assert!(!fail.get(), "{os} failed before changing the second job");
            assert!(err.to_string().contains("已恢复"), "{os} {err}");
            assert!(tasks.borrow().is_empty());
            assert_eq!(root.read_dir()?.count(), 1);
            manage(Action::Install)?;
            manage(Action::Install)?;
            let status = manage(Action::Status)?;
            assert!(status.iter().all(|s| !s.contains(['\n', '\r'])));
            match os {
                "linux" => assert_eq!(
                    status.iter().filter(|s| *s == "ActiveState=active").count(),
                    2
                ),
                "macos" => assert!(
                    status.len() == 2 && status.iter().all(|s| s.contains("配置=true 已加载=true"))
                ),
                "windows" => {
                    assert_eq!(status.len(), 3);
                    for (line, task) in status.iter().zip(["Boot", "Timer", "Logon"]) {
                        assert!(line.starts_with(&format!("DiskDelta-{task} Ready")));
                    }
                }
                _ => unreachable!(),
            }
            assert_eq!(tasks.borrow().len(), if os == "windows" { 3 } else { 2 });
            if os == "linux" {
                let read = |file| fs::read_to_string(root.join(file));
                assert!(read("diskdelta-boot.timer")?.contains("OnBootSec=2min"));
                assert!(read("diskdelta-timer.timer")?.contains("00,30:00\nPersistent=true"));
                assert!(read("diskdelta-boot.service")?.contains(
                    r#"ExecStart=":/Disk & Delta" --data-dir "/data <&> %%u $HOME" check --trigger boot"#
                ));
            }
            let old = tasks.borrow().clone();
            let verified = Scheduler {
                verify: true,
                ..scheduler
            };
            exec(&verified, Action::Status)?;
            let wrong = Scheduler {
                exe: "/wrong",
                ..verified
            };
            for action in [Action::Status, Action::Uninstall] {
                assert!(exec(&wrong, action).is_err());
                assert_eq!(*tasks.borrow(), old);
            }
            for action in [Action::Install, Action::Uninstall] {
                fail.set(true);
                let err = exec(&faulty, action).unwrap_err();
                assert!(!fail.get(), "{os} failed before changing the second job");
                assert!(err.to_string().contains("已恢复"), "{os} {err}");
                assert_eq!(*tasks.borrow(), old);
                // Checking the original target also verifies both restored files.
                exec(&verified, Action::Status)?;
            }
            exec(&verified, Action::Uninstall)?;
            manage(Action::Uninstall)?;
            let status = manage(Action::Status)?;
            assert!(status.iter().all(|s| s.contains("false")
                || s.contains("Not installed")
                || s.contains("未安装")));
            assert!(tasks.borrow().is_empty());
            assert_eq!(root.read_dir()?.count(), 1);
            Ok(())
        })
    }

    #[test]
    fn status_distinguishes_missing_matching_different_and_unverifiable_targets() -> Result<()> {
        simulate(|os, root, scheduler, tasks| {
            let status = |s: &Scheduler| -> Result<String> {
                Ok(execute_fake(os, root, s, Action::Status)?.join("\n"))
            };
            let missing = status(&scheduler)?;
            execute_fake(os, root, &scheduler, Action::Install)?;
            let original = tasks.borrow().clone();
            let expected = status(&scheduler)?;
            for other in [
                Scheduler {
                    exe: "/wrong",
                    ..scheduler
                },
                Scheduler {
                    dir: if os == "windows" {
                        r"C:\other"
                    } else {
                        "/other"
                    },
                    ..scheduler
                },
            ] {
                let actual = status(&other)?;
                assert!(actual.contains("目标不匹配"), "{os} {actual}");
                assert!(!actual.contains("目标匹配"));
            }
            // Keep the OS task state but hide the evidence of its command.
            let incomplete = |cmd: &mut Command| {
                let mut out = (scheduler.run)(cmd)?;
                out.stdout = match os {
                    "linux" => out
                        .stdout
                        .replace("NeedDaemonReload=no", "NeedDaemonReload=yes"),
                    "macos" => out.stdout.lines().next().unwrap_or_default().into(),
                    _ => "Ready\tunknown\r\n".into(),
                };
                Ok(out)
            };
            let unknown = status(&Scheduler {
                run: &incomplete,
                ..scheduler
            })?;
            assert!(
                unknown.contains("无法核实") && !unknown.contains("目标匹配"),
                "{os} {unknown}"
            );
            assert!(expected.contains("目标匹配"), "{os} {expected}");
            assert!(missing.contains("未安装"), "{os} {missing}");
            assert_eq!(*tasks.borrow(), original);
            Ok(())
        })
    }

    #[test]
    fn launchd_must_not_accept_stale_loaded_arguments_when_plist_is_current() -> Result<()> {
        simulate(|os, root, scheduler, tasks| {
            if os != "macos" {
                return Ok(());
            }
            scheduler.launchd(Action::Install, root)?;
            let original = tasks.borrow().clone();
            let stale = |cmd: &mut Command| {
                assert_eq!(cmd.get_args().next().unwrap(), "print");
                let mut out = (scheduler.run)(cmd)?;
                out.stdout = out.stdout.replace("/Disk & Delta", "/old-cli");
                Ok(out)
            };
            let stale = Scheduler {
                run: &stale,
                ..scheduler
            };
            let err = stale.launchd(Action::Install, root).unwrap_err();
            assert!(format!("{err:#}").contains("不匹配"), "{err:#}");
            assert!(
                stale
                    .launchd(Action::Status, root)?
                    .iter()
                    .all(|s| s.contains("目标不匹配"))
            );
            assert_eq!(*tasks.borrow(), original);
            Ok(())
        })
    }

    #[test]
    fn successful_command_without_registration_or_removal_rolls_back() -> Result<()> {
        simulate(|os, root, scheduler, tasks| {
            for action in [Action::Install, Action::Uninstall] {
                if matches!(action, Action::Uninstall) {
                    execute_fake(os, root, &scheduler, Action::Install)?;
                }
                let original = tasks.borrow().clone();
                let ignore = Cell::new(true);
                let noop = |cmd: &mut Command| {
                    if changes_periodic_job(os, cmd) && ignore.replace(false) {
                        return Ok(process::Output::default());
                    }
                    (scheduler.run)(cmd)
                };
                let result = execute_fake(
                    os,
                    root,
                    &Scheduler {
                        run: &noop,
                        ..scheduler
                    },
                    action,
                );
                assert!(!ignore.get(), "{os} did not attempt second job");
                let err = result.unwrap_err();
                assert!(format!("{err:#}").contains("已恢复"), "{os} {err:#}");
                assert_eq!(*tasks.borrow(), original);
                if matches!(action, Action::Uninstall) {
                    execute_fake(
                        os,
                        root,
                        &Scheduler {
                            verify: true,
                            ..scheduler
                        },
                        Action::Status,
                    )?;
                } else {
                    assert_eq!(root.read_dir()?.count(), 1);
                }
            }
            Ok(())
        })
    }

    #[test]
    fn missing_service_does_not_authorize_stopping_a_foreign_timer() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let timer = temp.path().join("diskdelta-boot.timer");
        fs::write(&timer, "# Managed by DiskDelta\n[Timer]\nOnBootSec=2min\n")?;
        let s = Scheduler {
            exe: "/cli",
            dir: "/store",
            verify: false,
            run: &|cmd| {
                assert_eq!(cmd.get_args().next().unwrap(), "show");
                Ok(process::Output {
                    stdout: systemd_state(Path::new("/run/systemd/system"), "diskdelta-boot.timer"),
                    ..Default::default()
                })
            },
        };
        assert!(s.systemd(Action::Uninstall, temp.path()).is_err());
        assert!(timer.is_file());
        Ok(())
    }

    #[test]
    fn blank_launchctl_reply_cannot_confirm_removal() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let s = Scheduler {
            exe: "/cli",
            dir: "/store",
            verify: false,
            run: &|cmd| {
                assert_eq!(cmd.get_args().next().unwrap(), "print");
                Ok(process::Output::default())
            },
        };
        let err = s.launchd(Action::Uninstall, temp.path()).unwrap_err();
        assert!(err.to_string().contains("无法核实"));
        Ok(())
    }

    #[test]
    fn rollback_error_is_visible_and_does_not_skip_earlier_jobs() {
        let order = RefCell::new(Vec::new());
        let err = change_all(
            &["boot", "timer"],
            |job| {
                ensure!(*job == "boot", "access denied");
                Ok(())
            },
            |job| {
                order.borrow_mut().push(job.to_string());
                ensure!(*job == "boot", "unavailable");
                Ok(())
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("恢复未完成")
                && err.contains("unavailable")
                && err.contains("access denied")
        );
        assert_eq!(*order.borrow(), ["timer", "boot"]);
    }

    #[test]
    fn leaves_unrelated_units_untouched() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let file = temp.path().join("diskdelta-boot.timer");
        fs::write(&file, "unrelated")?;
        let scheduler = Scheduler {
            exe: "/bin/diskdelta",
            dir: "/data",
            verify: false,
            run: &|_| panic!("unexpected command"),
        };
        for action in [Action::Install, Action::Uninstall] {
            assert!(scheduler.systemd(action, temp.path()).is_err());
            assert_eq!(fs::read_to_string(&file)?, "unrelated");
        }
        Ok(())
    }

    #[test]
    fn foreign_systemd_unit_outside_etc_prevents_all_changes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let scheduler = Scheduler {
            exe: "/bin/diskdelta",
            dir: "/data",
            verify: false,
            run: &|cmd| {
                assert_eq!(cmd.get_args().next().unwrap(), "list-unit-files");
                Ok(process::Output {
                    stdout: "diskdelta-timer.service static -\n".into(),
                    ..Default::default()
                })
            },
        };
        assert!(scheduler.systemd(Action::Install, temp.path()).is_err());
        assert_eq!(temp.path().read_dir()?.count(), 0);
        Ok(())
    }

    #[test]
    fn periodic_conflict_is_detected_before_boot_registration() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let scheduler = Scheduler {
            exe: "/usr/local/bin/diskdelta",
            dir: "/data",
            verify: false,
            run: &|cmd| {
                // Only a read-only launchd lookup is expected in the preflight.
                assert_eq!(cmd.get_program(), "/bin/launchctl");
                assert_eq!(cmd.get_args().next().unwrap(), "print");
                Ok(process::Output {
                    exit: 113,
                    ..Default::default()
                })
            },
        };
        fs::write(root.join("diskdelta-timer.service"), "someone else's unit")?;
        fs::write(
            root.join("local.diskdelta.timer.plist"),
            "someone else's plist",
        )?;
        assert!(scheduler.systemd(Action::Install, root).is_err());
        assert!(scheduler.launchd(Action::Install, root).is_err());
        assert_eq!(root.read_dir()?.count(), 2);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn updates_fix_writable_job_permissions() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let file = temp.path().join("test.plist");
        fs::write(&file, "old")?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o666))?;
        write_job(&file, "new")?;
        assert_eq!(fs::metadata(file)?.permissions().mode() & 0o777, 0o644);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn systemd_can_parse_generated_units() -> Result<()> {
        let verifier = Path::new("/usr/bin/systemd-analyze");
        if !verifier.exists() {
            return Ok(());
        }
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let exe = root.join("Disk Delta %u");
        std::os::unix::fs::symlink("/bin/true", &exe)?;
        Scheduler {
            exe: path_text(&exe)?,
            dir: "/data $HOME %u",
            verify: false,
            run: &|cmd| {
                let mut output = process::Output::default();
                if cmd.get_args().next().unwrap() == "show" {
                    let unit = cmd.get_args().nth(1).unwrap().to_str().unwrap();
                    output.stdout = if root.join(unit).exists() {
                        systemd_state(root, unit)
                    } else {
                        NOT_FOUND.into()
                    };
                }
                Ok(output)
            },
        }
        .systemd(Action::Install, root)?;
        process::checked(
            Command::new(verifier)
                .args(["verify", "--man=no"])
                .arg(root.join("diskdelta-boot.timer"))
                .arg(root.join("diskdelta-timer.timer"))
                .arg(root.join("diskdelta-boot.service"))
                .arg(root.join("diskdelta-timer.service")),
        )?;
        Ok(())
    }
}
