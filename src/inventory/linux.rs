//! Read cached kernel attributes only. Listing a block device must not open
//! the disk, wake sleeping media, or add an identity to the history database.
use super::{Capture, Inventory, Physical};
use anyhow::{Context, Result};
use std::{collections::BTreeMap, fs, path::Path};

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn namespace(name: &str) -> bool {
    name.strip_prefix("nvme")
        .and_then(|s| s.split_once('n'))
        .is_some_and(|(controller, ns)| digits(controller) && digits(ns))
}

fn disk_name(name: &str) -> bool {
    // Includes USB/SAS and libata. Never count eMMC boot/RPMB areas, NVMe
    // per-path nodes, partitions, optical media or software volumes as disks.
    ["sd", "hd"].into_iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase()))
    }) || name.strip_prefix("mmcblk").is_some_and(digits)
        || namespace(name)
}

fn field(path: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(path.join(key)).ok()?;
    let value = text.trim();
    (!value.is_empty()).then(|| value.replace(char::is_control, " "))
}

fn dev_number(path: &Path) -> Option<(u32, u32)> {
    let dev = field(path, "dev")?;
    let (major, minor) = dev.split_once(':')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

fn transport(path: &Path, name: &str) -> Option<&'static str> {
    let mut bus = if namespace(name) {
        "NVMe"
    } else if name.starts_with("mmcblk") {
        "MMC/SD"
    } else if name.starts_with("hd") {
        "ATA"
    } else {
        "SCSI"
    };
    for part in path.iter().filter_map(|s| s.to_str()) {
        if part.strip_prefix("usb").is_some_and(digits) {
            bus = "USB";
        } else if part.strip_prefix("ata").is_some_and(digits) && bus != "USB" {
            bus = "ATA";
        } else if part.strip_prefix("virtio").is_some_and(digits)
            || matches!(part, "vmbus" | "xen")
            // Native NVMe multipath also exposes whole namespace heads
            // under devices/virtual/nvme-subsystem.
            || (part == "virtual" && !namespace(name))
        {
            return None;
        }
    }
    Some(bus)
}

fn virtual_model(model: &str) -> bool {
    let label = model.to_ascii_lowercase();
    [
        "virtual disk",
        "virtual hd",
        "vbox harddisk",
        "qemu harddisk",
        "vmware virtual",
    ]
    .iter()
    .any(|pattern| label.contains(pattern))
}

fn media(block: &Path, name: &str) -> Option<Physical> {
    if block.join("partition").exists() {
        return None;
    }
    let bus = transport(block, name)?;
    // sysfs "size" is always in 512-byte sectors, including for 4Kn.
    let sectors = field(block, "size")?.parse::<u64>().ok()?;
    if sectors == 0 {
        return None; // An empty removable-media reader.
    }
    let model = field(block, "device/model")
        .or_else(|| field(block, "device/name"))
        .unwrap_or_else(|| name.to_owned());
    if virtual_model(&model) {
        return None;
    }
    Some(Physical {
        path: format!("/dev/{name}"),
        name: model,
        capacity: sectors.checked_mul(512)?,
        bus: bus.into(),
        smart: None,
        // The kernel's block "stat" does not report read/write error counts.
        io: None,
    })
}

pub(super) fn list(root: &Path) -> Result<Vec<Physical>> {
    let entries = fs::read_dir(root.join("class/block")).context("无法读取 Linux 块设备清单")?;
    let mut slots = BTreeMap::new();
    for entry in entries {
        let entry = entry?;
        let filename = entry.file_name();
        let Some(name) = filename.to_str().filter(|s| disk_name(s)) else {
            continue;
        };
        let Ok(block) = entry.path().canonicalize() else {
            continue;
        };
        let Some(dev) = dev_number(&block) else {
            continue;
        };
        let Some(disk) = media(&block, name) else {
            continue;
        };
        // Reused kernel numbers during a hotplug cannot safely identify
        // either occupant. Equal model names alone never combine two rows.
        slots
            .entry(dev)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(disk));
    }
    Ok(slots.into_values().flatten().collect())
}

// A smartctl-only device (e.g. a RAID pass-through port) still belongs in
// the list. Do not let a second enumeration reintroduce excluded block nodes.
pub(super) fn excluded(root: &Path, path: &str) -> bool {
    let Some(name) = path.strip_prefix("/dev/").filter(|name| {
        !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    }) else {
        return false;
    };
    let Ok(block) = root.join("class/block").join(name).canonicalize() else {
        return false;
    };
    !disk_name(name)
        || block.join("partition").exists()
        || transport(&block, name).is_none()
        || field(&block, "size").as_deref() == Some("0")
        || field(&block, "device/model").is_some_and(|m| virtual_model(&m))
}

pub(super) fn attach(view: &mut Inventory, mut capture: Capture, root: &Path) {
    // Successful NVMe readings already carry an event_path when the
    // controller, namespace and identity all match. A denied read has no
    // identity. Use sysfs topology only to show this failure,
    // never to transfer a health result or to infer a namespace by index.
    if capture.event_path.is_none()
        && let Some(ctrl) = capture.device.path.strip_prefix("/dev/")
        && ctrl.strip_prefix("nvme").is_some_and(digits)
    {
        let parent = root.join("class/nvme").join(ctrl);
        let mut candidates = view.drives.iter().filter_map(|drive| {
            let name = drive.physical.path.strip_prefix("/dev/")?;
            if !namespace(name) {
                return None;
            }
            let block = root.join("class/block").join(name);
            let number = dev_number(&block)?;
            // Native multipath exposes a namespace head in the subsystem,
            // with links to the controllers rather than a controller parent.
            let direct = dev_number(&parent.join(name)) == Some(number);
            let via_subsystem = || {
                block
                    .join("device")
                    .join(ctrl)
                    .canonicalize()
                    .is_ok_and(|p| {
                        parent
                            .canonicalize()
                            .is_ok_and(|controller| controller == p)
                    })
            };
            (direct || via_subsystem()).then_some(&drive.physical.path)
        });
        if let Some(slot) = candidates.next() {
            let reading = &capture.reading;
            if candidates.next().is_none()
                && !matches!(reading.state, super::State::Read | super::State::Partial)
                && !reading.identity.reliable()
                && reading.metrics.is_empty()
                && reading.warnings.is_empty()
            {
                capture.event_path = Some(slot.clone());
            } else {
                view.notices.push(format!(
                    "{} 控制器 SMART {}，无法唯一核对命名空间。{}",
                    capture.device.path,
                    reading.state.label(),
                    reading.detail
                ));
                view.notices.extend(
                    reading
                        .warnings
                        .iter()
                        .map(|warning| format!("{} 控制器    {warning}", capture.device.path)),
                );
                return;
            }
        }
    }
    view.attach(capture);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Config,
        model::{Device, Reading, State},
    };
    use std::path::PathBuf;

    fn block(root: &Path, name: &str, dev: &str) -> Result<PathBuf> {
        let path = root.join("class/block").join(name);
        fs::create_dir_all(path.join("device"))?;
        fs::write(path.join("dev"), dev)?;
        fs::write(path.join("size"), "1953525168\n")?;
        fs::write(path.join("device/model"), "  Fast\tSSD  \n")?;
        fs::write(path.join("device/serial"), "sensitive-identifier")?;
        Ok(path)
    }

    #[test]
    fn usb_discovery_survives_missing_smartctl_without_identity_or_health_claims() -> Result<()> {
        let temp = tempfile::tempdir()?;
        // Exercise USB topology with plain directories on all platforms.
        let sys = temp.path().join("pci/usb2/host3");
        block(&sys, "sdb", "8:16")?;
        block(&sys, "sda", "8:0")?;
        let cfg = Config {
            smartctl: temp.path().join("absent-smartctl"),
            ..Config::default()
        };
        let view = super::super::probe_with(&cfg, list(&sys), |preview| {
            assert_eq!(preview.drives.len(), 2);
            assert!(preview.notices.is_empty());
        });
        assert_eq!(view.drives.len(), 2);
        assert_eq!(view.drives[0].physical.path, "/dev/sda");
        assert_eq!(view.drives[1].physical.path, "/dev/sdb");
        assert!(view.notices[0].contains("SMART 枚举失败"));
        assert!(!format!("{view:?}").contains("sensitive-identifier"));
        for drive in view.drives {
            assert_eq!(drive.physical.name, "Fast SSD");
            assert_eq!(drive.physical.bus, "USB");
            assert_eq!(drive.physical.capacity, 1_000_204_886_016);
            assert!(drive.reading.is_none() && drive.physical.io.is_none());
            assert!(!drive.status().contains("通过"));
        }
        Ok(())
    }

    #[test]
    fn omits_partitions_empty_readers_virtual_nodes_and_reused_numbers() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        assert!(list(root).is_err());
        for name in [
            "dm-0",
            "md0",
            "zram0",
            "loop0",
            "vda",
            "sr0",
            "sda1",
            "nvme0n1p1",
            "nvme0c0n1",
            "mmcblk1boot0",
            "mmcblk1p1",
        ] {
            block(root, name, "7:0")?;
            assert!(excluded(root, &format!("/dev/{name}")));
        }
        fs::write(block(root, "sdb", "8:16")?.join("partition"), "1")?;
        fs::write(block(root, "sdc", "8:32")?.join("size"), "0")?;
        fs::write(
            block(root, "sdd", "8:48")?.join("device/model"),
            "QEMU HARDDISK",
        )?;
        fs::write(
            block(root, "sde", "8:64")?.join("size"),
            u64::MAX.to_string(),
        )?;
        block(root, "sdf", "8:80")?;
        block(root, "sdg", "8:80")?;
        block(root, "mmcblk1", "179:1")?;
        for name in ["sdb", "sdc", "sdd"] {
            assert!(excluded(root, &format!("/dev/{name}")));
        }
        assert!(!excluded(root, "/dev/sg1"));
        assert!(!excluded(root, "/dev/bus/1"));
        assert!(!excluded(root, "/dev/mmcblk1"));
        let disks = list(root)?;
        assert_eq!(disks.len(), 1);
        assert_eq!(disks[0].path, "/dev/mmcblk1");
        assert_eq!(disks[0].bus, "MMC/SD");
        assert_eq!(
            transport(Path::new("virtual/nvme-subsystem"), "nvme0n1"),
            Some("NVMe")
        );
        assert_eq!(transport(Path::new("pci/virtio0/host1"), "sda"), None);
        assert_eq!(transport(Path::new("pci/ata1/host1"), "sda"), Some("ATA"));
        Ok(())
    }

    fn controller() -> Capture {
        Capture {
            enumerated: true,
            at: 1,
            event_path: None,
            device: Device {
                path: "/dev/nvme0".into(),
                kind: "nvme".into(),
            },
            reading: Reading {
                state: State::Denied,
                ..Default::default()
            },
            output: Default::default(),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn multipath_head_is_visible_once_even_when_controller_number_differs() -> Result<()> {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let ctrl = root.join("class/nvme/nvme0");
        fs::create_dir_all(&ctrl)?;
        let head = block(root, "nvme3n1", "259:2")?;
        symlink(&ctrl, head.join("device/nvme0"))?;
        let mut view = Inventory::from_system(list(root));
        attach(&mut view, controller(), root);
        assert_eq!(view.drives.len(), 1);
        assert!(view.drives[0].status().contains("权限不足"));
        Ok(())
    }

    #[test]
    fn nvme_failure_needs_direct_sysfs_link_and_ambiguous_health_is_not_duplicated() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let ctrl = root.join("class/nvme/nvme0");
        block(root, "nvme0n1", "259:0")?;
        let mut view = Inventory::from_system(list(root));
        fs::create_dir_all(ctrl.join("nvme0n1"))?;
        fs::write(ctrl.join("nvme0n1/dev"), "259:0")?;
        attach(&mut view, controller(), root);
        assert_eq!(view.drives.len(), 1);
        assert!(view.drives[0].status().contains("权限不足"));
        block(root, "nvme0n2", "259:1")?;
        fs::create_dir_all(ctrl.join("nvme0n2"))?;
        fs::write(ctrl.join("nvme0n2/dev"), "259:1")?;
        let mut view = Inventory::from_system(list(root));
        let mut warn = controller();
        warn.reading.warnings.push("控制器告警".into());
        attach(&mut view, warn, root);
        assert_eq!(view.drives.len(), 2);
        assert!(view.drives.iter().all(|d| d.reading.is_none()));
        assert!(view.notices.join("").contains("控制器告警"));
        let mut direct = controller();
        direct.event_path = Some("/dev/nvme0n2".into());
        attach(&mut view, direct, root);
        assert_eq!(view.drives.len(), 2);
        assert!(view.drives[0].reading.is_none());
        assert!(view.drives[1].reading.is_some());
        Ok(())
    }
}
