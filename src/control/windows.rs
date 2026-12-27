//! The Windows shell cannot redirect stdout across a UAC prompt. Use a
//! one-shot, session-local, page-file-backed mapping solely for the JSON reply.
//! No privileged file writes, arbitrary output paths or requests over IPC.
use super::{Outcome, Reply};
use anyhow::{Context, Result, ensure};
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use windows_sys::Win32::System::Memory::{
    FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
};

const CAPACITY: usize = 128 * 1024;

/// The entire set of operations that may run through the schedule reply channel.
/// Removal always uses the target-verified desktop command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScheduleChange {
    Install,
    UninstallVerified,
}

impl ScheduleChange {
    pub fn command(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::UninstallVerified => "uninstall-verified",
        }
    }

    pub fn from_command(command: Option<&str>) -> Option<Self> {
        [Self::Install, Self::UninstallVerified]
            .into_iter()
            .find(|change| Some(change.command()) == command)
    }
}

/// Writes are a separate protocol, scoped to ProgramData. There is no
/// executable path, output file, arbitrary TOML or shell command in a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataWrite {
    Check,
    Flush,
    Frequency {
        previous: crate::config::Frequency,
        new: crate::config::Frequency,
    },
}

impl DataWrite {
    pub fn decode(name: Option<&str>, minutes: &[i64]) -> Result<Self> {
        let frequency = |v: &[i64]| crate::config::Frequency {
            normal_minutes: v[0],
            watch_minutes: v[1],
            retry_minutes: v[2],
        };
        let op = match (name, minutes) {
            (Some("check"), []) => Self::Check,
            (Some("flush"), []) => Self::Flush,
            (Some("frequency"), values) if values.len() == 6 => {
                let previous = frequency(&values[..3]);
                let new = frequency(&values[3..]);
                previous.validate()?;
                new.validate()?;
                Self::Frequency { previous, new }
            }
            _ => anyhow::bail!("系统数据授权请求无效"),
        };
        Ok(op)
    }

    pub fn arguments(self) -> String {
        match self {
            Self::Check => "check".into(),
            Self::Flush => "flush".into(),
            Self::Frequency {
                previous: a,
                new: b,
            } => format!(
                "frequency --minutes {} {} {} {} {} {}",
                a.normal_minutes,
                a.watch_minutes,
                a.retry_minutes,
                b.normal_minutes,
                b.watch_minutes,
                b.retry_minutes
            ),
        }
    }
}

fn name(id: u128) -> Vec<u16> {
    format!("Local\\DiskDelta.Schedule.{id:032x}\0")
        .encode_utf16()
        .collect()
}

struct View(MEMORY_MAPPED_VIEW_ADDRESS);

impl View {
    fn map(handle: &OwnedHandle, access: u32) -> Result<Self> {
        // SAFETY: the handle is live. Windows rejects an undersized mapping.
        let view = unsafe { MapViewOfFile(handle.as_raw_handle(), access, 0, 0, CAPACITY) };
        if view.Value.is_null() {
            return Err(io::Error::last_os_error()).context("无法映射计划变更结果");
        }
        Ok(Self(view))
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: this view owns the successful MapViewOfFile call.
        unsafe { UnmapViewOfFile(self.0) };
    }
}

/// Open the return channel before doing any work, including when the calling
/// window was closed during the consent prompt. Never read instructions from it.
pub fn reply_to_change(id: u128, change: impl FnOnce() -> Result<Reply>) -> Result<()> {
    let mapping_name = name(id);
    // SAFETY: the name is NUL terminated and valid for this call.
    let handle = unsafe { OpenFileMappingW(FILE_MAP_WRITE, 0, mapping_name.as_ptr()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error()).context("无法连接授权窗口，未执行操作");
    }
    // SAFETY: we own this non-null handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let view = View::map(&handle, FILE_MAP_WRITE)?;
    let mut reply = Reply::from_result(change());
    let mut bytes = serde_json::to_vec(&reply)?;
    if bytes.len() >= CAPACITY {
        if reply.outcome == Outcome::Done {
            reply.outcome = Outcome::Partial;
        }
        reply.lines = vec!["详细结果过长，请刷新数据并核对操作结果。".into()];
        bytes = serde_json::to_vec(&reply)?;
    }
    ensure!(bytes.len() < CAPACITY, "计划变更结果超出容量");
    bytes.push(0);
    // SAFETY: the mapped range is writable for CAPACITY bytes and does not
    // overlap the private Vec. The reader waits for this process to exit.
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), view.0.Value.cast(), bytes.len()) };
    Ok(())
}

#[cfg(feature = "app")]
#[doc(hidden)]
pub mod channel {
    use super::*;
    use windows_sys::{
        Win32::{
            Foundation::{ERROR_ALREADY_EXISTS, GetLastError, INVALID_HANDLE_VALUE, LocalFree},
            Security::{
                Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SECURITY_ATTRIBUTES,
            },
            System::{
                Com::CoCreateGuid,
                Memory::{CreateFileMappingW, FILE_MAP_READ, PAGE_READWRITE},
            },
        },
        core::{GUID, w},
    };

    pub struct Channel {
        pub id: u128,
        reader: View,
        _handle: OwnedHandle,
    }

    impl Channel {
        pub fn create() -> Result<Self> {
            let mut guid = GUID::default();
            // SAFETY: guid is a writable GUID.
            ensure!(
                unsafe { CoCreateGuid(&mut guid) } >= 0,
                "无法生成计划请求编号"
            );
            let id = (u128::from(guid.data1) << 96)
                | (u128::from(guid.data2) << 80)
                | (u128::from(guid.data3) << 64)
                | u128::from(u64::from_be_bytes(guid.data4));

            // The creating user owns the object. An administrator supplying
            // different credentials to UAC also needs to write the reply.
            let mut security = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                ..Default::default()
            };
            // SAFETY: SDDL is a constant string. The descriptor only has to
            // outlive CreateFileMappingW and is released even if creation fails.
            let mapping_name = name(id);
            let (raw, error) = unsafe {
                if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    w!("D:P(A;;GA;;;OW)(A;;0x0002;;;BA)"),
                    1,
                    &mut security.lpSecurityDescriptor,
                    ptr::null_mut(),
                ) == 0
                {
                    return Err(io::Error::last_os_error()).context("无法保护计划变更结果");
                }
                let raw = CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    &security,
                    PAGE_READWRITE,
                    0,
                    CAPACITY as u32,
                    mapping_name.as_ptr(),
                );
                let error = GetLastError();
                LocalFree(security.lpSecurityDescriptor);
                (raw, error)
            };
            if raw.is_null() {
                return Err(io::Error::from_raw_os_error(error as i32))
                    .context("无法创建计划变更通道");
            }
            // SAFETY: CreateFileMappingW returned a new, owned handle.
            let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
            ensure!(error != ERROR_ALREADY_EXISTS, "计划请求编号冲突，请重试");
            let reader = View::map(&handle, FILE_MAP_READ)?;
            Ok(Self {
                id,
                reader,
                _handle: handle,
            })
        }

        pub fn receive(self) -> Result<Reply> {
            let mut bytes = vec![0u8; CAPACITY];
            // SAFETY: the view is readable for CAPACITY bytes. Copy to private
            // memory before interpreting any of the untrusted reply.
            unsafe {
                ptr::copy_nonoverlapping(self.reader.0.Value.cast(), bytes.as_mut_ptr(), CAPACITY)
            };
            let len = bytes.iter().position(|b| *b == 0).unwrap_or(CAPACITY);
            serde_json::from_slice(&bytes[..len])
                .context("未收到有效结果，请核对配套 CLI 版本并刷新")
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reply_is_scoped_to_one_change_and_missing_channel_never_runs_it() -> Result<()> {
            let channel = Channel::create()?;
            let id = channel.id;
            reply_to_change(id, || {
                Ok(Reply::new(Outcome::Failed, vec!["已恢复原计划配置".into()]))
            })?;
            let reply = channel.receive()?;
            assert_eq!(reply.outcome, Outcome::Failed);
            assert_eq!(reply.lines, ["已恢复原计划配置"]);
            assert!(reply_to_change(id, || panic!("missing channel")).is_err());
            assert!(Channel::create()?.receive().is_err());
            Ok(())
        }
    }
}
