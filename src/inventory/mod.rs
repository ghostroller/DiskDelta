//! A one-shot view of connected devices, independent of the history database.
//! Slot names can correlate two results in this scan, never two snapshots.
use crate::{
    collect::{self, Capture},
    config::Config,
    model::{Reading, State},
};

#[cfg(any(test, target_os = "linux"))]
mod linux;
#[cfg(any(test, target_os = "macos"))]
mod macos;
#[cfg(any(test, windows))]
mod windows;

#[derive(Debug, Clone)]
pub struct DriverIo {
    pub read: u64,
    pub written: u64,
    pub read_errors: u64,
    pub write_errors: u64,
}

#[derive(Debug, Clone)]
pub struct Physical {
    pub path: String,
    pub name: String,
    /// Bytes. Zero means that the capacity is unknown.
    pub capacity: u64,
    pub bus: String,
    pub smart: Option<String>,
    pub io: Option<DriverIo>,
}

#[derive(Debug, Clone)]
pub struct Drive {
    pub physical: Physical,
    pub reading: Option<Reading>,
}

#[derive(Default, Debug, Clone)]
pub struct Inventory {
    pub drives: Vec<Drive>,
    pub notices: Vec<String>,
}

fn same_slot(a: &str, b: &str) -> bool {
    #[cfg(windows)]
    if windows::matches(a, b) {
        return true;
    }
    #[cfg(target_os = "macos")]
    if macos::matches(a, b) {
        return true;
    }
    a == b
}

pub fn physical(_timeout: u64) -> anyhow::Result<Vec<Physical>> {
    #[cfg(target_os = "linux")]
    return linux::list(std::path::Path::new("/sys"));
    #[cfg(target_os = "macos")]
    return macos::list(_timeout);
    #[cfg(windows)]
    return windows::list(_timeout);
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    Ok(Vec::new())
}

impl Inventory {
    fn from_system(result: anyhow::Result<Vec<Physical>>) -> Self {
        let mut view = Self::default();
        match result {
            Ok(media) => view.drives.extend(media.into_iter().map(|physical| Drive {
                physical,
                reading: None,
            })),
            Err(e) => view.notices.push(format!("物理盘清单不完整。{e:#}")),
        }
        view
    }

    fn attach(&mut self, capture: Capture) {
        let Capture {
            device,
            reading,
            event_path,
            ..
        } = capture;
        let path = event_path.unwrap_or(device.path);
        let id = &reading.identity;
        let capacity = id.capacity.unwrap_or_default();
        if let Some(drive) = self
            .drives
            .iter_mut()
            .find(|d| same_slot(&path, &d.physical.path))
        {
            #[cfg(windows)]
            if windows::rounded_size(drive.physical.capacity, capacity) {
                drive.physical.capacity = capacity;
            }
            // A hot swap between enumeration and the read can invalidate a slot.
            if capacity != 0 && drive.physical.capacity != 0 && drive.physical.capacity != capacity
            {
                self.notices.push(format!("{path} 容量已变化，请重新检测"));
                return;
            }
            if let Some(previous) = &drive.reading {
                if previous.identity.merge(id).is_none() {
                    drive.reading = None;
                    drive.physical.smart = Some("同一位置的设备标识冲突，请重新检测".into());
                    return;
                }
                if !previous.warnings.is_empty()
                    || (reading.warnings.is_empty() && (previous.valid() || !reading.valid()))
                {
                    return;
                }
            }
            drive.reading = Some(reading);
            return;
        }
        self.drives.push(Drive {
            physical: Physical {
                name: id.model.clone().unwrap_or_else(|| path.clone()),
                path,
                capacity,
                bus: device.kind,
                smart: None,
                io: None,
            },
            reading: Some(reading),
        });
    }
}

/// Publish the system list before potentially slow device reads. Never run a
/// history check, persist identities, read the event log or send notifications.
pub fn probe(cfg: &Config, discovered: impl FnOnce(&Inventory)) -> Inventory {
    #[cfg(windows)]
    if crate::schedule::is_windows_admin().unwrap_or(true)
        && let Err(error) = crate::protection::program(&cfg.smartctl)
    {
        return physical_only(format!("管理员模式已跳过未受保护的采集器。{error:#}"));
    }
    probe_with(cfg, physical(cfg.timeout_seconds.min(8)), discovered)
}

pub fn physical_only(reason: String) -> Inventory {
    let mut view = Inventory::from_system(physical(8));
    view.notices.push(reason);
    view
}

fn probe_with(
    cfg: &Config,
    system: anyhow::Result<Vec<Physical>>,
    discovered: impl FnOnce(&Inventory),
) -> Inventory {
    let mut view = Inventory::from_system(system);
    discovered(&view);
    match collect::scan(cfg, None) {
        Ok(scan) => {
            view.notices.extend(scan.warning);
            for device in scan.devices {
                #[cfg(target_os = "linux")]
                if linux::excluded(std::path::Path::new("/sys"), &device.path) {
                    continue;
                }
                let capture = collect::read(cfg, device, None);
                #[cfg(target_os = "linux")]
                linux::attach(&mut view, capture, std::path::Path::new("/sys"));
                #[cfg(not(target_os = "linux"))]
                view.attach(capture);
            }
        }
        Err(e) => view.notices.push(format!("SMART 枚举失败。{e:#}")),
    }
    view
}

pub fn size(bytes: u64) -> String {
    match bytes {
        0..=999 => format!("{bytes} B"),
        1_000..=999_999 => format!("{:.1} KB", bytes as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.1} MB", bytes as f64 / 1e6),
        1_000_000_000..=999_999_999_999 => format!("{:.1} GB", bytes as f64 / 1e9),
        _ => format!("{:.2} TB", bytes as f64 / 1e12),
    }
}

impl DriverIo {
    pub fn summary(&self) -> String {
        format!(
            "驱动统计    读取 {}    写入 {}    读错误 {} 次    写错误 {} 次",
            size(self.read),
            size(self.written),
            self.read_errors,
            self.write_errors
        )
    }
}

impl Drive {
    pub fn description(&self) -> String {
        let disk = &self.physical;
        let mut parts = Vec::new();
        if disk.capacity > 0 {
            parts.push(size(disk.capacity));
        }
        if !disk.bus.is_empty() {
            parts.push(disk.bus.clone());
        }
        parts.push(disk.path.clone());
        parts.join("    ")
    }

    pub fn status(&self) -> String {
        let Some(r) = &self.reading else {
            return self.physical.smart.clone().unwrap_or_else(|| {
                if cfg!(windows) {
                    "SMART 不可用，可尝试以管理员身份运行".into()
                } else {
                    "未获取 SMART 数据".into()
                }
            });
        };
        let mut fields = vec![match r.state {
            State::Denied if cfg!(windows) => "SMART 权限不足，可尝试以管理员身份运行".into(),
            _ => format!("SMART {}", r.state.label()),
        }];
        if r.valid() {
            if let Some(health) = r.metrics.get("health_passed") {
                fields.push(
                    if health.value == 1 {
                        "自评通过"
                    } else {
                        "自评未通过"
                    }
                    .into(),
                );
            }
            if let Some(t) = r.metrics.get("temperature") {
                fields.push(format!("{} °C", t.value));
            }
        }
        fields.join("    ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Device;

    fn external(n: u8) -> Physical {
        Physical {
            path: format!("/dev/disk{n}"),
            name: "NVMe USB".into(),
            bus: "USB".into(),
            capacity: 500_107_862_016,
            smart: Some("未提供 SMART 通道".into()),
            io: None,
        }
    }

    fn capture(path: &str) -> Capture {
        Capture {
            enumerated: true,
            at: 1,
            event_path: Some(path.into()),
            device: Device {
                path: "IOService:/controller/NS_01".into(),
                kind: "nvme".into(),
            },
            reading: Reading {
                state: State::Denied,
                ..Default::default()
            },
            output: Default::default(),
        }
    }

    #[test]
    fn same_model_is_not_identity_and_denied_does_not_imply_health() {
        let mut view = Inventory::from_system(Ok(vec![external(4), external(6)]));
        view.attach(capture("/dev/disk6"));
        assert_eq!(view.drives.len(), 2);
        assert_eq!(view.drives[0].status(), "未提供 SMART 通道");
        assert!(view.drives[0].reading.is_none());
        assert!(view.drives[1].status().contains("权限不足"));
        assert!(view.drives[1].description().contains("500.1 GB"));
        let mut changed = capture("/dev/disk4");
        changed.reading.identity.capacity = Some(8);
        view.attach(changed);
        assert!(view.drives[0].reading.is_none());
        assert!(view.notices[0].contains("容量已变化"));
    }

    #[test]
    fn duplicate_slot_prefers_readable_data_without_silencing_a_warning() {
        let mut view = Inventory::from_system(Ok(vec![external(4)]));
        let path = "/dev/disk4";
        view.attach(capture(path));
        let mut good = capture(path);
        good.reading.state = State::Read;
        good.reading.metrics.insert(
            "temperature".into(),
            crate::model::Metric {
                value: 33,
                unit: "°C".into(),
            },
        );
        view.attach(good);
        assert!(view.drives[0].status().contains("33 °C"));
        let mut alarm = capture(path);
        alarm.reading.warnings.push("告警".into());
        view.attach(alarm);
        view.attach(capture(path));
        assert_eq!(view.drives.len(), 1);
        assert_eq!(view.drives[0].reading.as_ref().unwrap().warnings, ["告警"]);
    }

    #[test]
    fn smart_only_devices_survive_system_enumeration_failure() {
        let mut view = Inventory::from_system(Err(anyhow::anyhow!("模拟失败")));
        view.attach(capture("/dev/disk0"));
        assert_eq!(view.drives.len(), 1);
        assert!(!view.drives[0].description().contains("0 B"));
        assert!(view.notices[0].contains("模拟失败"));
    }
}
