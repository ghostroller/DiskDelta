//! Deliver only to the logged-in local console. The caller retains failed deliveries.
#[cfg(unix)]
use crate::process::checked;
use anyhow::{Result, ensure};
#[cfg(any(unix, test))]
use std::process::Command;

fn summary(body: &str) -> String {
    // Keep the device/time and final advice. A long diagnostic must not exceed
    // the platform's argument limit and block the entire notification queue.
    let mut chars = body.chars();
    let mut text: String = chars.by_ref().take(512).collect();
    let rest = chars.as_str();
    if let Some((last, _)) = rest.char_indices().nth_back(64) {
        text.push('…');
        text.push_str(&rest[last..]);
    } else {
        text.push_str(rest);
    }
    text.replace(char::is_control, " ")
}

pub fn send(body: &str) -> Result<()> {
    let text = summary(body);
    #[cfg(windows)]
    {
        windows(&text)
    }
    #[cfg(unix)]
    {
        let caller: u32 = checked(Command::new("/usr/bin/id").arg("-u"))?
            .trim()
            .parse()?;
        #[cfg(target_os = "macos")]
        let mut cmd = {
            use std::os::unix::fs::MetadataExt;
            mac_command(caller, std::fs::metadata("/dev/console")?.uid(), &text)?
        };
        #[cfg(target_os = "linux")]
        let mut cmd = {
            let session = checked(Command::new("/usr/bin/loginctl").args([
                "show-seat",
                "seat0",
                "-p",
                "ActiveSession",
                "--value",
            ]))?;
            let session = session.trim();
            ensure!(
                !session.is_empty() && !session.starts_with('-'),
                "无活动桌面会话"
            );
            let info = checked(Command::new("/usr/bin/loginctl").args(["show-session", session]))?;
            linux_command(caller, &info, &text)?
        };
        checked(&mut cmd)?;
        Ok(())
    }
}

#[cfg(any(target_os = "macos", test))]
fn mac_command(caller: u32, user: u32, text: &str) -> Result<Command> {
    ensure!(
        user != 0 && (caller == 0 || caller == user),
        "无可用控制台用户"
    );
    const OSA: &str = "/usr/bin/osascript";
    const SCRIPT: &str =
        "on run argv\n display notification (item 1 of argv) with title \"DiskDelta\"\nend run";
    let mut cmd = if caller == 0 {
        let mut root = Command::new("/bin/launchctl");
        root.args([
            "asuser",
            &user.to_string(),
            "/usr/bin/sudo",
            "-n",
            "-u",
            &format!("#{user}"),
            OSA,
        ]);
        root
    } else {
        Command::new(OSA)
    };
    cmd.args(["-e", SCRIPT, "--", text]);
    Ok(cmd)
}

#[cfg(any(target_os = "linux", test))]
fn linux_command(caller: u32, info: &str, text: &str) -> Result<Command> {
    let property = |key| {
        info.lines()
            .filter_map(|s| s.split_once('='))
            .find_map(|(k, v)| (k == key).then_some(v))
            .unwrap_or("")
    };
    let user: u32 = property("User").parse()?;
    let name = property("Name");
    ensure!(
        matches!(
            property("Class"),
            "user" | "user-early" | "user-light" | "user-early-light"
        ) && property("Active") == "yes"
            && property("Remote") != "yes"
            && matches!(property("Type"), "x11" | "wayland")
            && !name.is_empty()
            && !name.starts_with('-')
            && user != 0
            && (caller == 0 || caller == user),
        "无可用本机图形会话"
    );
    const NOTIFY: &str = "/usr/bin/notify-send";
    let bus = format!("unix:path=/run/user/{user}/bus");
    let mut cmd = if caller == 0 {
        let mut root = Command::new("/usr/sbin/runuser");
        root.args([
            "-u",
            name,
            "--",
            "/usr/bin/env",
            &format!("DBUS_SESSION_BUS_ADDRESS={bus}"),
            NOTIFY,
        ]);
        root
    } else {
        let mut local = Command::new(NOTIFY);
        local.env("DBUS_SESSION_BUS_ADDRESS", bus);
        local
    };
    // Freedesktop notification servers can interpret the body as markup.
    cmd.args(["--", "DiskDelta"]).arg(
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;"),
    );
    Ok(cmd)
}

#[cfg(windows)]
fn windows(text: &str) -> Result<()> {
    use windows_sys::Win32::{
        System::RemoteDesktop::{
            WTS_CURRENT_SERVER_HANDLE as LOCAL, WTSFreeMemory, WTSGetActiveConsoleSessionId,
            WTSQuerySessionInformationW, WTSSendMessageW, WTSUserName,
        },
        UI::WindowsAndMessaging::MB_ICONWARNING,
    };
    // SAFETY: on success WTS allocates the username buffer. Inspect its first
    // UTF-16 code unit only inside the reported length, then free it exactly once.
    unsafe {
        let session = WTSGetActiveConsoleSessionId();
        ensure!(session != u32::MAX, "无活动控制台会话");
        let mut name = std::ptr::null_mut();
        let mut bytes = 0;
        if WTSQuerySessionInformationW(LOCAL, session, WTSUserName, &mut name, &mut bytes) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        ensure!(!name.is_null(), "未登录");
        let logged_in = bytes >= 2 && *name != 0;
        WTSFreeMemory(name.cast());
        ensure!(logged_in, "未登录");

        let title: Vec<u16> = "DiskDelta\0".encode_utf16().collect();
        let message: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let mut response = 0;
        // WTS takes byte lengths excluding the terminator. bWait=FALSE exits
        // as soon as Windows accepts the message, without waiting for input.
        if WTSSendMessageW(
            LOCAL,
            session,
            title.as_ptr(),
            (title.len() - 1) as u32 * 2,
            message.as_ptr(),
            (message.len() - 1) as u32 * 2,
            MB_ICONWARNING,
            60,
            &mut response,
            0,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_diagnostics_keep_the_advice_and_do_not_break_argv() {
        let text = summary(&format!("盘 123  盘\0甲{}请备份", "故障".repeat(5000)));
        assert!(text.starts_with("盘 123  盘 甲") && text.ends_with("请备份"));
        assert!(text.chars().count() < 600);
    }

    #[test]
    fn mac_keeps_device_text_out_of_script() {
        let body = "-e \"foo\" ; $(unsafe)";
        let cmd = mac_command(0, 501, body).unwrap();
        let args = cmd
            .get_args()
            .map(|a| a.to_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(cmd.get_program(), "/bin/launchctl");
        assert_eq!(
            &args[..7],
            [
                "asuser",
                "501",
                "/usr/bin/sudo",
                "-n",
                "-u",
                "#501",
                "/usr/bin/osascript"
            ]
        );
        assert_eq!(&args[9..], ["--", body]);
        assert!(!args[8].contains(body));
        assert_eq!(
            mac_command(501, 501, body).unwrap().get_program(),
            "/usr/bin/osascript"
        );
        assert!(mac_command(0, 0, body).is_err());
        assert!(mac_command(502, 501, body).is_err());
    }

    #[test]
    fn linux_only_targets_active_graphical_user() {
        let info = "User=1000\nName=dev\nClass=user\nType=wayland\nActive=yes\n";
        let cmd = linux_command(0, info, "<b> & $HOME").unwrap();
        let args = cmd
            .get_args()
            .map(|a| a.to_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            args,
            [
                "-u",
                "dev",
                "--",
                "/usr/bin/env",
                "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus",
                "/usr/bin/notify-send",
                "--",
                "DiskDelta",
                "&lt;b&gt; &amp; $HOME"
            ]
        );
        assert_eq!(
            linux_command(1000, info, "").unwrap().get_program(),
            "/usr/bin/notify-send"
        );
        assert!(linux_command(1001, info, "").is_err());
        assert!(linux_command(0, &format!("{info}Remote=yes\n"), "").is_err());
        for class in ["user-early", "user-light", "user-early-light"] {
            assert!(
                linux_command(
                    0,
                    &info.replace("Class=user", &format!("Class={class}")),
                    ""
                )
                .is_ok()
            );
        }
        for change in [
            ("yes", "no"),
            ("wayland", "tty"),
            ("user", "greeter"),
            ("user", "user-incomplete"),
        ] {
            assert!(linux_command(0, &info.replace(change.0, change.1), "").is_err());
        }
    }
}
