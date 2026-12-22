use crate::process;
use anyhow::{Context, Result, bail, ensure};
use std::{env, fs, path::Path, process::Command};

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
    let exe = env::current_exe()?;
    if matches!(action, Action::Install) {
        ensure!(
            !exe.file_stem().is_some_and(|name| name == "diskdelta-gui"),
            "安装计划需要使用配套的 diskdelta 命令行程序"
        );
    }
    let dir = std::path::absolute(dir)?;
    let scheduler = Scheduler {
        exe: path_text(&exe)?,
        dir: path_text(&dir)?,
        run: &|cmd| process::run(cmd, 30),
    };
    let mut lines = match env::consts::OS {
        "linux" => scheduler.systemd(action, Path::new("/etc/systemd/system")),
        "macos" => scheduler.launchd(action, Path::new("/Library/LaunchDaemons")),
        "windows" => scheduler.windows(action),
        os => bail!("不支持 {os} 的调度器"),
    }
    .context("操作系统计划失败，请检查调度器及管理员权限")?;
    match action {
        Action::Install => lines.push(format!("已安装系统计划，数据目录 {}", dir.display())),
        Action::Uninstall => lines.push("已移除 DiskDelta 计划，保留历史".into()),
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
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o644);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    file.write_all(data.as_bytes())?;
    Ok(())
}

struct Scheduler<'a> {
    exe: &'a str,
    dir: &'a str,
    run: &'a dyn Fn(&mut Command) -> Result<process::Output>,
}

impl Scheduler<'_> {
    fn exec(&self, cmd: &mut Command) -> Result<String> {
        let out = (self.run)(cmd)?;
        ensure!(!out.timeout, "{:?} 超时", cmd.get_program());
        // launchctl print returns 113 for an absent job.
        if out.exit == 113
            && cmd.get_program() == "/bin/launchctl"
            && cmd.get_args().next().is_some_and(|arg| arg == "print")
        {
            return Ok(String::new());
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
        // Preflight both triggers before touching the first one. A conflicting
        // periodic job must not leave a newly enabled boot job behind.
        let mut jobs = Vec::new();
        for (kind, when) in [
            ("boot", "OnBootSec=2min"),
            ("timer", "OnCalendar=*-*-* *:00,30:00\nPersistent=true"),
        ] {
            let unit = format!("diskdelta-{kind}.timer");
            let timer = root.join(&unit);
            let service = root.join(format!("diskdelta-{kind}.service"));
            let installed = managed(&timer)?.is_some();
            let has_service = managed(&service)?.is_some();
            jobs.push((kind, when, unit, timer, service, installed, has_service));
        }
        for (kind, when, unit, timer, service, installed, has_service) in jobs {
            match action {
                Action::Install => {
                    write_job(
                        &service,
                        &format!(
                            "# Managed by DiskDelta\n[Service]\nType=oneshot\nExecStart={} --data-dir {} check --trigger {kind}\n",
                            quote(&format!(":{}", self.exe)),
                            quote(self.dir)
                        ),
                    )?;
                    write_job(
                        &timer,
                        &format!(
                            "# Managed by DiskDelta\n[Timer]\n{when}\nAccuracySec=1s\n[Install]\nWantedBy=timers.target\n"
                        ),
                    )?;
                    ctl(&["daemon-reload"])?;
                    ctl(&["enable", "--now", &unit])?;
                }
                Action::Uninstall => {
                    if installed {
                        ctl(&["disable", "--now", &unit])?;
                        fs::remove_file(timer)?;
                    }
                    if has_service {
                        fs::remove_file(service)?;
                    }
                    if installed || has_service {
                        ctl(&["daemon-reload"])?;
                    }
                }
                Action::Status if !installed || !has_service => {
                    lines.push(format!(
                        "{unit} 定时器配置={installed} 服务配置={has_service}"
                    ));
                }
                Action::Status => {
                    let state = ctl(&[
                        "show",
                        &unit,
                        "-p",
                        "UnitFileState,LoadState,ActiveState,NextElapseUSecRealtime",
                    ])?;
                    lines.push(unit);
                    lines.extend(state.trim().lines().map(str::to_owned));
                }
            }
        }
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
        let mut jobs = Vec::new();
        for kind in ["boot", "timer"] {
            let label = format!("local.diskdelta.{kind}");
            let target = format!("system/{label}");
            let file = root.join(format!("{label}.plist"));
            let old = managed(&file)?;
            let loaded = !ctl(&["print", &target])?.is_empty();
            if matches!(action, Action::Install) {
                ensure!(!loaded || old.is_some(), "已有同名任务 {label}");
            }
            jobs.push((kind, label, target, file, old, loaded));
        }
        for (kind, label, target, file, old, loaded) in jobs {
            match action {
                Action::Install => {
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
                    if old.as_ref() != Some(&data) {
                        if loaded {
                            ctl(&["bootout", &target])?;
                        }
                    } else if loaded {
                        continue;
                    }
                    write_job(&file, &data)?;
                    ctl(&["bootstrap", "system", path_text(&file)?])?;
                }
                Action::Uninstall => {
                    if old.is_some() {
                        if loaded {
                            ctl(&["bootout", &target])?;
                        }
                        fs::remove_file(file)?;
                    }
                }
                Action::Status => {
                    lines.push(format!("{label} 配置={} 已加载={loaded}", old.is_some()))
                }
            }
        }
        Ok(lines)
    }

    fn windows(&self, action: Action) -> Result<Vec<String>> {
        let mut lines = Vec::new();
        // Use separate Execute/Argument fields. Pass all path data outside the script.
        let body = match action {
            Action::Status => "if ($task) { $task.State.ToString() } else { 'Not installed' }",
            Action::Uninstall => "if ($task) { $task | Unregister-ScheduledTask -Confirm:$false }",
            Action::Install => {
                r#"
switch ($name) {
    'DiskDelta-Boot'  { $trigger = New-ScheduledTaskTrigger -AtStartup
                        $trigger.Delay = 'PT2M' }
    'DiskDelta-Timer' { $trigger = New-ScheduledTaskTrigger -Once -At (Get-Date).Date -RepetitionInterval (New-TimeSpan -Minutes 30) }
    'DiskDelta-Logon' { $trigger = New-ScheduledTaskTrigger -AtLogOn }
}
$action = New-ScheduledTaskAction -Execute $env:DD_EXE -Argument $env:DD_ARGS
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName $name -TaskPath '\' -Description $owner -Action $action -Trigger $trigger -Settings $settings -User SYSTEM -RunLevel Highest -Force | Out-Null
"#
            }
        };
        let script = format!(
            r#"
$ErrorActionPreference = 'Stop'
$owner = 'Managed by DiskDelta'
$name = $env:DD_NAME
$names = @('DiskDelta-Boot','DiskDelta-Timer','DiskDelta-Logon')
$jobs = Get-ScheduledTask | Where-Object {{ $_.TaskPath -eq '\' -and $_.TaskName -in $names }}
foreach ($job in $jobs) {{
    if ($job.Description -ne $owner) {{ throw ('Task name in use: ' + $job.TaskName) }}
}}
$task = $jobs | Where-Object {{ $_.TaskName -eq $name }}
{body}
"#
        );
        let shell = std::path::PathBuf::from(
            env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()),
        )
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
            self.dir.to_string()
        };
        for (name, args) in [
            ("DiskDelta-Boot", "check --trigger boot"),
            ("DiskDelta-Timer", "check --trigger timer"),
            ("DiskDelta-Logon", "flush"),
        ] {
            let output = self.exec(
                Command::new(&shell)
                    .args(["-NonInteractive", "-NoProfile", "-Command", &script])
                    .env("DD_NAME", name)
                    .env("DD_EXE", self.exe)
                    .env("DD_ARGS", format!(r#"--data-dir "{dir}" {args}"#)),
            )?;
            if matches!(action, Action::Status) {
                lines.push(format!("{name} {}", output.trim()));
            }
        }
        Ok(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::HashSet};

    #[test]
    fn authorization_failure_is_never_reported_as_a_success() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let scheduler = Scheduler {
            exe: "/usr/local/bin/diskdelta",
            dir: "/data",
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
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("Permission denied")
                );
            }
        }
        assert_eq!(temp.path().read_dir()?.count(), 0);
        Ok(())
    }

    #[test]
    fn three_schedulers_are_repeatable_and_preserve_history() -> Result<()> {
        for os in ["linux", "macos", "windows"] {
            let temp = tempfile::tempdir()?;
            let root = temp.path();
            let history = root.join("diskdelta.sqlite");
            fs::write(&history, b"retained")?;
            let tasks = RefCell::new(HashSet::<String>::new());
            let run = |cmd: &mut Command| {
                let mut out = process::Output::default();
                let mut tasks = tasks.borrow_mut();
                let args: Vec<_> = cmd.get_args().map(|a| a.to_str().unwrap()).collect();
                match os {
                    "linux" => {
                        assert_eq!(cmd.get_program(), "systemctl");
                        match args.as_slice() {
                            ["daemon-reload"] => {}
                            ["enable", "--now", timer] => {
                                tasks.insert(timer.to_string());
                            }
                            ["disable", "--now", timer] => {
                                assert!(tasks.remove(*timer));
                            }
                            ["show", timer, ..] => {
                                assert!(tasks.contains(*timer));
                                out.stdout = "UnitFileState=enabled\nActiveState=active\n".into();
                            }
                            _ => panic!("unexpected systemctl {args:?}"),
                        }
                    }
                    "macos" => {
                        assert_eq!(cmd.get_program(), "/bin/launchctl");
                        match args.as_slice() {
                            ["print", target] => {
                                if tasks.contains(*target) {
                                    out.stdout = "loaded".into()
                                } else {
                                    out.exit = 113
                                }
                            }
                            ["bootstrap", "system", path] => {
                                let file = Path::new(path);
                                assert_eq!(file.parent(), Some(root));
                                let label = file.file_stem().unwrap().to_str().unwrap();
                                assert!(tasks.insert(format!("system/{label}")));
                                let xml = fs::read_to_string(file)?;
                                assert!(xml.contains("/Disk &amp; Delta"));
                                assert!(xml.contains("/data &lt;&amp;&gt;"));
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
                                assert!(tasks.remove(*target));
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
                        assert!(get("DD_ARGS").starts_with(r#"--data-dir "C:\$weird & 'path" "#));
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
                        if script.contains("Register-ScheduledTask") {
                            assert!(
                                script.contains("-StartWhenAvailable") && script.contains("-Force")
                            );
                            assert!(script.contains("PT2M") && script.contains("-Minutes 30"));
                            assert_eq!(
                                get("DD_ARGS").ends_with("flush"),
                                name == "DiskDelta-Logon"
                            );
                            tasks.insert(name.to_string());
                        } else if script.contains("Unregister-ScheduledTask") {
                            tasks.remove(name);
                        } else {
                            assert!(script.contains("$task.State"));
                            out.stdout = if tasks.contains(name) {
                                "Ready\r\n"
                            } else {
                                "Not installed\r\n"
                            }
                            .into();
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
                run: &run,
            };
            let manage = |action| match os {
                "linux" => scheduler.systemd(action, root),
                "macos" => scheduler.launchd(action, root),
                "windows" => scheduler.windows(action),
                _ => unreachable!(),
            };
            manage(Action::Install)?;
            manage(Action::Install)?;
            let status = manage(Action::Status)?;
            assert!(status.iter().all(|s| !s.contains(['\n', '\r'])));
            match os {
                "linux" => assert_eq!(
                    status,
                    [
                        "diskdelta-boot.timer",
                        "UnitFileState=enabled",
                        "ActiveState=active",
                        "diskdelta-timer.timer",
                        "UnitFileState=enabled",
                        "ActiveState=active"
                    ]
                ),
                "macos" => assert!(
                    status.len() == 2 && status.iter().all(|s| s.contains("配置=true 已加载=true"))
                ),
                "windows" => assert_eq!(
                    status,
                    [
                        "DiskDelta-Boot Ready",
                        "DiskDelta-Timer Ready",
                        "DiskDelta-Logon Ready"
                    ]
                ),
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
            manage(Action::Uninstall)?;
            manage(Action::Uninstall)?;
            let status = manage(Action::Status)?;
            assert!(
                status
                    .iter()
                    .all(|s| s.contains("false") || s.contains("Not installed"))
            );
            assert!(tasks.borrow().is_empty());
            assert_eq!(fs::read(&history)?, b"retained");
            assert_eq!(root.read_dir()?.count(), 1);
        }
        Ok(())
    }

    #[test]
    fn leaves_unrelated_units_untouched() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let file = temp.path().join("diskdelta-boot.timer");
        fs::write(&file, "unrelated")?;
        let scheduler = Scheduler {
            exe: "/bin/diskdelta",
            dir: "/data",
            run: &|_| panic!("unexpected command"),
        };
        for action in [Action::Install, Action::Uninstall] {
            assert!(scheduler.systemd(action, temp.path()).is_err());
            assert_eq!(fs::read_to_string(&file)?, "unrelated");
        }
        Ok(())
    }

    #[test]
    fn periodic_conflict_is_detected_before_boot_registration() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let scheduler = Scheduler {
            exe: "/usr/local/bin/diskdelta",
            dir: "/data",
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
            run: &|_| Ok(process::Output::default()),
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
