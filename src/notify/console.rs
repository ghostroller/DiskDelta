//! Windows keeps a username on a locked console. Only an explicitly
//! unlocked, active local session is eligible to receive a reminder.
use anyhow::{Context, Result, ensure};
use windows_sys::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_SESSIONSTATE_UNLOCK, WTSActive, WTSFreeMemory,
    WTSGetActiveConsoleSessionId, WTSINFOEX_LEVEL1_W, WTSINFOEXW, WTSQuerySessionInformationW,
    WTSSessionInfoEx,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Console {
    pub id: u32,
    // A new sign-in can reuse the same session ID.
    logon_time: i64,
}

fn recipient(id: u32, row: &WTSINFOEX_LEVEL1_W) -> Option<Console> {
    (id != 0
        && id != u32::MAX
        && row.SessionId == id
        && row.SessionState == WTSActive
        && row.UserName[0] != 0
        && row.SessionFlags as u32 == WTS_SESSIONSTATE_UNLOCK)
        .then_some(Console {
            id,
            logon_time: row.LogonTime,
        })
}

pub(super) fn unlocked() -> Result<Option<Console>> {
    // SAFETY: use the local WTS server and copy only the ID and logon time
    // from a complete level-one response. No WTS memory escapes this call.
    unsafe {
        let id = WTSGetActiveConsoleSessionId();
        if id == u32::MAX || id == 0 {
            return Ok(None);
        }
        let mut buffer = std::ptr::null_mut();
        let mut bytes = 0;
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            id,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        ) == 0
        {
            return Err(std::io::Error::last_os_error()).context("无法核对本机桌面的锁定状态");
        }
        ensure!(!buffer.is_null(), "未取得本机会话状态");
        let current = if bytes as usize >= size_of::<WTSINFOEXW>() {
            let info = &*buffer.cast::<WTSINFOEXW>();
            if info.Level == 1 {
                recipient(id, &info.Data.WTSInfoExLevel1)
            } else {
                None
            }
        } else {
            None
        };
        WTSFreeMemory(buffer.cast());
        Ok(current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::RemoteDesktop::{
        WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNKNOWN, WTSDisconnected,
    };

    #[test]
    fn only_an_explicit_unlock_of_the_active_local_user_qualifies() {
        let mut row = WTSINFOEX_LEVEL1_W {
            SessionId: 1,
            SessionState: WTSActive,
            LogonTime: 10,
            SessionFlags: WTS_SESSIONSTATE_UNLOCK as i32,
            ..Default::default()
        };
        assert_eq!(recipient(1, &row), None);
        row.UserName[0] = b'A' as u16;
        let first = recipient(1, &row).unwrap();
        assert_eq!(recipient(2, &row), None);
        for state in [WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNKNOWN, 2] {
            row.SessionFlags = state as i32;
            assert_eq!(recipient(1, &row), None);
        }
        row.SessionFlags = WTS_SESSIONSTATE_UNLOCK as i32;
        assert_eq!(recipient(1, &row), Some(first));
        row.LogonTime += 1;
        assert_ne!(recipient(1, &row), Some(first));
        row.SessionState = WTSDisconnected;
        assert_eq!(recipient(1, &row), None);
    }
}
