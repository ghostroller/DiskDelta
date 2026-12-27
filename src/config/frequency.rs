//! Edit only the three cadence values. The CLI continues to read a complete
//! config.toml even if a scheduled check starts partway through a save.
use super::Config;
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frequency {
    pub normal_minutes: i64,
    pub watch_minutes: i64,
    pub retry_minutes: i64,
}

impl From<&Config> for Frequency {
    fn from(cfg: &Config) -> Self {
        Self {
            normal_minutes: cfg.normal_minutes,
            watch_minutes: cfg.watch_minutes,
            retry_minutes: cfg.retry_minutes,
        }
    }
}

const CHANGED: &str = "检查设置已被其他程序修改，请刷新后重新设置";

impl Frequency {
    /// Keep the regular half-hour log scan and align every configured
    /// interval with a whole number of scheduler wake-ups.
    pub fn wake_minutes(self) -> i64 {
        let mut wake = 30;
        for mut interval in [self.normal_minutes, self.watch_minutes, self.retry_minutes] {
            while interval > 0 {
                (wake, interval) = (interval, wake % interval);
            }
        }
        wake
    }

    pub fn validate(self) -> Result<()> {
        ensure!(
            (1..=10080).contains(&self.normal_minutes),
            "常规检查间隔须为 1 至 10080 分钟"
        );
        ensure!(
            (1..=self.normal_minutes).contains(&self.watch_minutes),
            "观察期间隔须至少为 1 分钟，且不能超过常规检查间隔"
        );
        ensure!(
            (1..=10080).contains(&self.retry_minutes),
            "失败重试间隔须为 1 至 10080 分钟"
        );
        Ok(())
    }

    /// The expected values come from the settings the user actually saw.
    /// Concurrent edits to other keys are retained, never copied from the UI.
    pub fn save(self, dir: &Path, expected: Self) -> Result<()> {
        self.validate()?;
        let path = dir.join("config.toml");
        fs::create_dir_all(dir)
            .with_context(|| format!("无法创建 {}，请检查写入权限", dir.display()))?;
        let parent = fs::symlink_metadata(dir)?;
        ensure!(
            parent.is_dir() && !is_link(&parent),
            "无法保存到链接目录 {}",
            dir.display()
        );

        // Exclusive creation also serializes independent windows. Never
        // truncate, follow or remove a pre-existing temporary entry.
        let tmp = dir.join(".config.toml.tmp");
        let mut options = fs::File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp).with_context(|| {
            format!(
                "无法创建 {}，请检查目录写入权限或是否有其他窗口正在保存",
                tmp.display()
            )
        })?;
        let write = || -> Result<()> {
            let old = existing(&path)?;
            let source = old.as_ref().map_or("", |(s, _)| s.as_str());
            let current = Config::parse(source, &path)?;
            ensure!(Self::from(&current) == expected, CHANGED);
            let updated = self.edit(source)?;
            ensure!(
                Self::from(&Config::parse(&updated, &path)?) == self,
                "检查设置验证失败"
            );
            file.write_all(updated.as_bytes())
                .context("写入检查设置失败，请检查磁盘空间")?;
            #[cfg(unix)]
            if let Some((_, permissions)) = &old {
                file.set_permissions(permissions.clone())?;
            }
            file.sync_all()?;
            drop(file);
            ensure!(existing(&path)? == old, CHANGED);
            publish(&tmp, &path, old.is_some())
                .with_context(|| format!("无法更新 {}，请检查文件权限或是否被占用", path.display()))
        };
        let result = write();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    fn edit(self, source: &str) -> Result<String> {
        // Spans refer to the original UTF-8 bytes, including quoted keys,
        // comments and multiline strings that happen to contain key names.
        let fields: BTreeMap<String, toml::Spanned<toml::Value>> = toml::from_str(source)?;
        let mut text = source.to_owned();
        let newline = if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let mut edits = Vec::new();
        for (name, minutes) in [
            ("normal_minutes", self.normal_minutes),
            ("watch_minutes", self.watch_minutes),
            ("retry_minutes", self.retry_minutes),
        ] {
            if let Some(number) = fields.get(name) {
                if number.get_ref().as_integer() != Some(minutes) {
                    edits.push((number.span(), minutes));
                }
            } else {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push_str(newline);
                }
                text.push_str(&format!("{name} = {minutes}{newline}"));
            }
        }
        edits.sort_unstable_by_key(|(range, _)| range.start);
        for (range, minutes) in edits.into_iter().rev() {
            text.replace_range(range, &minutes.to_string());
        }
        Ok(text)
    }
}

#[cfg(unix)]
fn is_link(meta: &fs::Metadata) -> bool {
    meta.is_symlink()
}

#[cfg(windows)]
fn is_link(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn existing(path: &Path) -> Result<Option<(String, fs::Permissions)>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("无法读取 config.toml 的文件属性，请检查权限"),
    };
    ensure!(
        meta.is_file() && !is_link(&meta),
        "config.toml 须为普通文件，不能是链接"
    );
    ensure!(
        !meta.permissions().readonly(),
        "config.toml 为只读文件，无法保存"
    );
    // Check write access to the original file too. Having rename permissions
    // on a directory alone should not allow bypassing the file's permissions.
    let mut options = fs::File::options();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = options
        .open(path)
        .context("无法打开 config.toml，请检查读写权限")?;
    let meta = file.metadata()?;
    #[cfg(unix)]
    let single = {
        use std::os::unix::fs::MetadataExt;
        meta.nlink() == 1
    };
    #[cfg(windows)]
    let single = {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file owns a valid handle and info is writable.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        ok != 0 && info.nNumberOfLinks == 1
    };
    ensure!(
        single && meta.is_file() && !is_link(&meta),
        "无法确认 config.toml 是独立的普通文件"
    );
    let mut source = String::new();
    file.read_to_string(&mut source)
        .context("无法读取 config.toml，请检查文件编码和权限")?;
    Ok(Some((source, meta.permissions())))
}

#[cfg(unix)]
fn publish(tmp: &Path, path: &Path, exists: bool) -> io::Result<()> {
    if exists {
        fs::rename(tmp, path)
    } else {
        // Don't overwrite a config created by an external editor mid-save.
        fs::hard_link(tmp, path)?;
        fs::remove_file(tmp)
    }
}

#[cfg(windows)]
fn publish(tmp: &Path, path: &Path, exists: bool) -> io::Result<()> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::Storage::FileSystem::{MoveFileW, ReplaceFileW};
    let wide = |p: &Path| {
        p.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    let (tmp, path) = (wide(tmp), wide(path));
    // SAFETY: the paths are NUL terminated and live through the call.
    // ReplaceFileW preserves the original DACL. MoveFileW never overwrites.
    let ok = unsafe {
        if exists {
            ReplaceFileW(
                path.as_ptr(),
                tmp.as_ptr(),
                ptr::null(),
                0,
                ptr::null(),
                ptr::null(),
            )
        } else {
            MoveFileW(tmp.as_ptr(), path.as_ptr())
        }
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn intervals(normal_minutes: i64, watch_minutes: i64, retry_minutes: i64) -> Frequency {
        Frequency {
            normal_minutes,
            watch_minutes,
            retry_minutes,
        }
    }

    #[test]
    fn scheduler_wake_is_the_common_divisor_of_every_interval_and_thirty() {
        assert_eq!(Frequency::from(&Config::default()).wake_minutes(), 30);
        assert_eq!(intervals(360, 5, 60).wake_minutes(), 5);
        assert_eq!(intervals(45, 30, 60).wake_minutes(), 15);
        assert_eq!(intervals(360, 30, 7).wake_minutes(), 1);
        assert_eq!(intervals(60, 60, 60).wake_minutes(), 30);
    }

    #[test]
    fn new_settings_validate_before_writing_and_read_back_in_cli() -> Result<()> {
        let tmp = tempdir()?;
        let dir = tmp.path().join("新的检查目录");
        let defaults = Frequency::from(&Config::read(&dir)?);
        for invalid in [
            intervals(0, 1, 1),
            intervals(10081, 1, 1),
            intervals(1, 0, 1),
            intervals(30, 31, 1),
            intervals(30, 5, 0),
            intervals(30, 5, 10081),
        ] {
            assert!(invalid.save(&dir, defaults).is_err());
            assert!(!dir.exists());
        }
        let first = intervals(1, 1, 1);
        first.save(&dir, defaults)?;
        assert_eq!(Frequency::from(&Config::read(&dir)?), first);
        let last = intervals(10080, 10080, 10080);
        last.save(&dir, first)?;
        assert_eq!(Frequency::from(&Config::read(&dir)?), last);
        assert_eq!(fs::read_dir(dir)?.count(), 1);
        Ok(())
    }

    #[test]
    fn save_preserves_user_text_and_rejects_stale_or_invalid_edits() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("config.toml");
        let defaults = Frequency::from(&Config::default());
        let source = concat!(
            "\u{feff}# 检查频率\r\n",
            "smartctl = 'C:\\Smart Tools\\watch_minutes = 30.exe'\r\n",
            "'watch_minutes' = 30   # 观察期\r\n",
            "normal_minutes=3_60 # 备注\r\n",
            "timeout_seconds = 42"
        );
        fs::write(&path, source)?;
        let next = intervals(120, 15, 60);
        next.save(dir.path(), defaults)?;
        let expected = source
            .replace("= 30   #", "= 15   #")
            .replace("=3_60", "=120")
            + "\r\nretry_minutes = 60\r\n";
        assert_eq!(fs::read_to_string(&path)?, expected);
        assert_eq!(Config::read(dir.path())?.timeout_seconds, 42);
        assert!(defaults.save(dir.path(), defaults).is_err());
        assert_eq!(fs::read_to_string(&path)?, expected);
        for invalid in ["stable_checks=0", "unknown=7", "normal_minutes = "] {
            fs::write(&path, invalid)?;
            assert!(next.save(dir.path(), defaults).is_err());
            assert_eq!(fs::read_to_string(&path)?, invalid);
            assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        }
        Ok(())
    }

    #[test]
    fn an_existing_work_file_or_link_is_never_replaced() -> Result<()> {
        let dir = tempdir()?;
        let target = dir.path().join("config.toml");
        let scratch = dir.path().join(".config.toml.tmp");
        let save = || intervals(45, 15, 30).save(dir.path(), Frequency::from(&Config::default()));
        fs::write(&scratch, "occupied")?;
        assert!(save().is_err());
        assert_eq!(fs::read_to_string(&scratch)?, "occupied");
        assert!(!target.exists());
        fs::remove_file(scratch)?;
        let other = dir.path().join("other.toml");
        fs::write(&other, "# other")?;
        fs::hard_link(&other, &target)?;
        assert!(save().is_err());
        assert_eq!(fs::read_to_string(&target)?, "# other");
        assert_eq!(fs::read_to_string(&other)?, "# other");
        #[cfg(unix)]
        {
            fs::remove_file(&target)?;
            std::os::unix::fs::symlink(&other, &target)?;
            assert!(save().is_err());
            assert!(target.is_symlink());
            assert_eq!(fs::read_to_string(&other)?, "# other");
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn private_file_mode_survives_replacement() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir()?;
        let file = dir.path().join("config.toml");
        fs::write(&file, "# private\n")?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        intervals(120, 10, 5).save(dir.path(), Frequency::from(&Config::default()))?;
        assert_eq!(fs::metadata(file)?.permissions().mode() & 0o777, 0o600);
        Ok(())
    }
}
