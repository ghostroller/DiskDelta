//! Read the I/O Registry once. This includes USB media even when the bridge
//! exposes neither an ATA nor an NVMe SMART interface to macOS.
use super::{DriverIo, Physical};
use anyhow::{Context, Result, ensure};
use roxmltree::{Document, Node};
use std::collections::BTreeMap;

#[cfg(target_os = "macos")]
pub(super) fn list(timeout: u64) -> Result<Vec<Physical>> {
    let out = crate::process::run(
        std::process::Command::new("/usr/sbin/ioreg").args([
            "-a",
            "-r",
            "-c",
            "IOBlockStorageDevice",
            "-d",
            "3",
            "-l",
        ]),
        timeout,
    )
    .context("无法启动 macOS 物理盘查询")?;
    ensure!(!out.timeout, "macOS 物理盘查询超时");
    ensure!(
        out.exit == 0,
        "macOS 物理盘查询失败 ({}) {}",
        out.exit,
        out.stderr.trim().chars().take(240).collect::<String>()
    );
    parse(&out.stdout)
}

fn number(path: &str) -> Option<u32> {
    let digits = path
        .strip_prefix("/dev/rdisk")
        .or_else(|| path.strip_prefix("/dev/disk"))
        .or_else(|| path.strip_prefix("disk"))?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) || (digits.len() > 1 && digits.starts_with('0'))
    {
        return None;
    }
    digits.parse().ok()
}

pub(super) fn matches(device: &str, physical: &str) -> bool {
    number(physical).is_some_and(|id| number(device) == Some(id))
}

// A plist key refers only to its next sibling. Never search the whole tree
// for a key, as another driver or a partition may carry the same property.
fn field<'a, 'b>(dict: Node<'a, 'b>, key: &str) -> Option<Node<'a, 'b>> {
    dict.children()
        .find(|n| n.has_tag_name("key") && n.text() == Some(key))?
        .next_sibling_element()
}

fn string<'a>(dict: Node<'a, '_>, key: &str) -> Option<&'a str> {
    field(dict, key)
        .filter(|n| n.has_tag_name("string"))?
        .text()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn integer(dict: Node<'_, '_>, key: &str) -> Option<u64> {
    let value = field(dict, key)?;
    if !value.has_tag_name("integer") {
        return None;
    }
    value.text()?.trim().parse().ok()
}

fn children<'a, 'b>(dict: Node<'a, 'b>) -> impl Iterator<Item = Node<'a, 'b>> {
    field(dict, "IORegistryEntryChildren")
        .into_iter()
        .flat_map(|array| array.children())
        .filter(|n| n.has_tag_name("dict"))
}

fn driver_io(driver: Node<'_, '_>) -> Option<DriverIo> {
    let stats = field(driver, "Statistics")?;
    Some(DriverIo {
        read: integer(stats, "Bytes (Read)")?,
        written: integer(stats, "Bytes (Write)")?,
        read_errors: integer(stats, "Errors (Read)")?,
        write_errors: integer(stats, "Errors (Write)")?,
    })
}

fn physical(
    device: Node<'_, '_>,
    driver: Node<'_, '_>,
    media: Node<'_, '_>,
) -> Option<(u32, Physical)> {
    if string(media, "IOObjectClass") != Some("IOMedia")
        || !field(media, "Whole")?.has_tag_name("true")
    {
        return None;
    }
    let bsd = string(media, "BSD Name").filter(|s| s.starts_with("disk"))?;
    let id = number(bsd)?;
    let capacity = integer(media, "Size").filter(|n| *n > 0)?;
    let protocol = field(device, "Protocol Characteristics")?;
    let bus = string(protocol, "Physical Interconnect")?;
    let location = string(protocol, "Physical Interconnect Location");
    if bus.starts_with("Virtual") || matches!(location, Some("File" | "RAM" | "Virtual")) {
        return None;
    }

    let info = field(device, "Device Characteristics");
    let vendor = info.and_then(|n| string(n, "Vendor Name")).unwrap_or("");
    let model = info.and_then(|n| string(n, "Product Name")).unwrap_or("");
    let name = match (vendor, model) {
        ("", "") => format!("disk{id}"),
        (_, "") => vendor.to_owned(),
        _ if model.starts_with(vendor) => model.to_owned(),
        _ => format!("{vendor} {model}"),
    };
    // kIOATAFeatureSMART also covers legacy ATA storage devices.
    let capable = ["SMART Capable", "NVMe SMART Capable"]
        .iter()
        .any(|k| field(device, k).is_some_and(|v| v.has_tag_name("true")))
        || info
            .and_then(|n| integer(n, "ATA Features"))
            .is_some_and(|v| v & 0x20 != 0);
    let smart = match (capable, bus) {
        (true, _) => None,
        (false, "USB") => Some("当前 macOS 接口未读到 USB 硬盘的 SMART 数据".into()),
        (false, _) => Some("当前 macOS 接口未读到此设备的 SMART 数据".into()),
    };
    Some((
        id,
        Physical {
            path: format!("/dev/disk{id}"),
            name: name.replace(char::is_control, " "),
            capacity,
            bus: bus.replace(char::is_control, " "),
            smart,
            io: driver_io(driver),
        },
    ))
}

fn parse(raw: &str) -> Result<Vec<Physical>> {
    // Drop Apple's external DOCTYPE without enabling DTD processing.
    let start = raw.find("<plist").context("缺少 macOS 物理盘清单")?;
    let doc = Document::parse(&raw[start..]).context("macOS 物理盘清单 XML 无效")?;
    let plist = doc.root_element();
    let array = plist
        .first_element_child()
        .filter(|n| plist.has_tag_name("plist") && n.has_tag_name("array"))
        .context("macOS 物理盘清单格式无效")?;
    let mut disks = BTreeMap::new();
    for device in array.children().filter(Node::is_element) {
        ensure!(device.has_tag_name("dict"), "macOS 物理盘条目格式无效");
        for driver in children(device) {
            if string(driver, "IOObjectClass") != Some("IOBlockStorageDriver") {
                continue;
            }
            for media in children(driver) {
                if let Some((id, disk)) = physical(device, driver, media) {
                    // Conflicting BSD names during hotplug are ambiguous.
                    disks
                        .entry(id)
                        .and_modify(|d| *d = None)
                        .or_insert(Some(disk));
                }
            }
        }
    }
    Ok(disks.into_values().flatten().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry(entries: &str) -> Result<Vec<Physical>> {
        parse(&format!(
            r#"<?xml version="1.0"?>
            <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
            <plist version="1.0"><array>{entries}</array></plist>"#
        ))
    }

    fn disk(bsd: &str, bus: &str) -> String {
        format!(
            r#"<dict>
            <key>Device Characteristics</key><dict>
                <key>Vendor Name</key><string> Vendor </string>
                <key>Product Name</key><string>SSD &amp; 外置</string>
                <key>Serial Number</key><string>private</string>
            </dict>
            <key>Protocol Characteristics</key><dict>
                <key>Physical Interconnect</key><string>{bus}</string>
                <key>Physical Interconnect Location</key><string>External</string>
            </dict>
            <key>IORegistryEntryChildren</key><array><dict>
                <key>IOObjectClass</key><string>IOBlockStorageDriver</string>
                <key>Statistics</key><dict>
                    <key>Bytes (Read)</key><integer>50000000000</integer>
                    <key>Bytes (Write)</key><integer>454</integer>
                    <key>Errors (Read)</key><integer>0</integer>
                    <key>Errors (Write)</key><integer>3</integer>
                </dict>
                <key>IORegistryEntryChildren</key><array><dict>
                    <key>IOObjectClass</key><string>IOMedia</string>
                    <key>Whole</key><true/>
                    <key>BSD Name</key><string>{bsd}</string>
                    <key>Size</key><integer>2000398934016</integer>
                </dict></array>
            </dict></array>
        </dict>"#
        )
    }

    #[test]
    fn two_usb_disks_remain_visible_without_smart() -> Result<()> {
        let nvme = disk("disk0", "Apple Fabric").replacen(
            "<dict>",
            "<dict><key>NVMe SMART Capable</key><true/>",
            1,
        );
        let usb = disk("disk4", "USB");
        let second = disk("disk11", "USB").replace("Errors (Read)", "Other");
        let rows = registry(&format!("{second}{usb}{nvme}"))?;
        assert_eq!(rows.len(), 3);
        assert!(rows[0].smart.is_none());
        assert_eq!(rows[1].path, "/dev/disk4");
        assert_eq!(rows[1].name, "Vendor SSD & 外置");
        assert_eq!(rows[1].bus, "USB");
        assert_eq!(rows[1].capacity, 2_000_398_934_016);
        assert!(rows[1].smart.as_deref().unwrap().contains("USB"));
        let io = rows[1].io.as_ref().unwrap();
        assert_eq!((io.read, io.written), (50_000_000_000, 454));
        assert_eq!((io.read_errors, io.write_errors), (0, 3));
        assert_eq!(rows[2].path, "/dev/disk11");
        assert!(rows[2].smart.is_some() && rows[2].io.is_none());
        Ok(())
    }

    #[test]
    fn ata_capability_does_not_depend_on_usb_bus_or_model_name() -> Result<()> {
        let usb =
            disk("disk2", "USB").replacen("<dict>", "<dict><key>SMART Capable</key><true/>", 1);
        let sata = disk("disk3", "SATA").replace(
            "<key>Vendor Name</key>",
            "<key>ATA Features</key><integer>33</integer><key>Vendor Name</key>",
        );
        let rows = registry(&format!("{usb}{sata}"))?;
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|d| d.smart.is_none()));
        Ok(())
    }

    #[test]
    fn rejects_virtual_media_partitions_and_ambiguous_hotplug() -> Result<()> {
        let entries = [
            disk("disk1s1", "USB"),
            disk("disk2", "USB").replace("<true/>", "<false/>"),
            disk("disk3", "Virtual Interface"),
            disk("disk4", "USB").replace("External", "RAM"),
            disk("disk5", "USB").replace("2000398934016", "0"),
            disk("disk6", "USB"),
            disk("disk6", "SATA"),
        ];
        assert!(registry(&entries.concat())?.is_empty());
        assert!(registry("")?.is_empty());
        assert!(parse("<plist><dict/></plist>").is_err());
        assert!(parse("<plist><array>").is_err());
        Ok(())
    }

    #[test]
    fn only_matches_whole_disk_aliases() {
        for path in ["/dev/disk12", "/dev/rdisk12", "disk12"] {
            assert!(matches(path, "/dev/disk12"));
            assert!(!matches(path, "/dev/disk1"));
        }
        for invalid in [
            "disk",
            "disk00",
            "disk+1",
            "/dev/rdisk0s1",
            "rdisk0",
            "/dev/disk1s2",
            "disk4294967296",
        ] {
            assert!(!matches(invalid, invalid), "{invalid}");
        }
    }
}
