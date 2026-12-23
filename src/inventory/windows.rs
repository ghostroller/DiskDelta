//! Inventory only. A physical disk number identifies a slot in the current
//! scan, never the occupant of that slot across scans.
use super::Physical;
use anyhow::{Context, Result};
use std::collections::BTreeMap;

#[cfg(windows)]
pub(super) fn list(timeout: u64) -> Result<Vec<Physical>> {
    use anyhow::ensure;
    use std::{env, path::PathBuf, process::Command};

    // Query only the selected properties. In particular, never forward a
    // CIM object (including identifiers) to the UI. Keep singleton arrays.
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$fields = 'DeviceID','Index','Model','Size','InterfaceType'
$disks = @(Get-CimInstance -ClassName Win32_DiskDrive -Property $fields | Select-Object -Property $fields)
ConvertTo-Json -Compress -InputObject $disks
"#;
    let shell = env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| r"C:\Windows".into())
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let out = crate::process::run(
        Command::new(shell).args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT]),
        timeout,
    )
    .context("无法启动 Windows 物理盘查询")?;
    ensure!(!out.timeout, "Windows 物理盘查询超时");
    ensure!(
        out.exit == 0,
        "Windows 物理盘查询失败 ({}) {}",
        out.exit,
        out.stderr.trim().chars().take(240).collect::<String>()
    );
    parse(&out.stdout)
}

// smartctl's Windows enumerator uses sd[a-z], then sdaa, sdab, ... for
// PhysicalDrive0, PhysicalDrive1, ...; pdN is the explicit numeric alias.
fn number(path: &str) -> Option<u32> {
    if let Some(letters) = path.strip_prefix("/dev/sd") {
        let letter = |ch: u8| u32::from(ch - b'a');
        return match letters.as_bytes() {
            [a @ b'a'..=b'z'] => Some(letter(*a)),
            [a @ b'a'..=b'z', b @ b'a'..=b'z'] => Some((letter(*a) + 1) * 26 + letter(*b)),
            _ => None,
        };
    }
    let lower = path.to_ascii_lowercase();
    let digits = lower
        .strip_prefix(r"\\.\physicaldrive")
        .or_else(|| path.strip_prefix("/dev/pd"))?;
    if !digits.bytes().all(|c| c.is_ascii_digit()) || (digits.len() > 1 && digits.starts_with('0'))
    {
        return None;
    }
    digits.parse().ok().filter(|&n| n != u32::MAX)
}

pub(super) fn matches(device: &str, physical: &str) -> bool {
    number(physical).is_some_and(|index| number(device) == Some(index))
}

// Win32_DiskDrive.Size uses CHS and can omit the last partial cylinder.
// Only reconcile a known rounding boundary in the same PhysicalDrive slot.
// Do not apply any capacity tolerance to persistent disk identities.
pub(super) fn rounded_size(wmi: u64, smart: u64) -> bool {
    [512, 4096].into_iter().any(|sector| {
        let cylinder = 255 * 63 * sector;
        wmi > 0 && wmi == smart - smart % cylinder
    })
}

fn parse(raw: &str) -> Result<Vec<Physical>> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(raw).context("Windows 物理盘清单格式无效")?;
    let mut disks = BTreeMap::new();
    for row in rows {
        let Some(id) = row["DeviceID"]
            .as_str()
            .filter(|s| s.starts_with(r"\\.\"))
            .and_then(number)
        else {
            continue;
        };
        let Some(capacity) = row["Size"].as_u64().filter(|&s| s > 0) else {
            continue; // Empty removable-media reader
        };
        if row["Index"].as_u64() != Some(u64::from(id)) {
            continue;
        }
        let label = |key: &str, fallback: &str| {
            row[key]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback)
                .replace(char::is_control, " ")
        };
        let name = label("Model", &format!("PhysicalDrive{id}"));
        let lower = name.to_ascii_lowercase();
        if [
            "virtual disk",
            "virtual hd",
            "virtual hard disk",
            "msft storage space",
            "microsoft storage space",
            "vbox harddisk",
            "qemu harddisk",
            "imdisk",
        ]
        .iter()
        .any(|s| lower.contains(s))
        {
            continue;
        }
        // A duplicate index can occur during hotplug. Don't combine two
        // occupants' properties or trust whichever happened to arrive last.
        disks
            .entry(id)
            .and_modify(|d| *d = None)
            .or_insert_with(|| {
                Some(Physical {
                    path: format!("/dev/pd{id}"),
                    name,
                    capacity,
                    bus: label("InterfaceType", "未知"),
                    smart: None,
                    io: None,
                })
            });
    }
    Ok(disks.into_values().flatten().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn disk(n: u32, model: &str) -> serde_json::Value {
        json!({"Index":n,"DeviceID":format!(r"\\.\PHYSICALDRIVE{n}"),"Model":model,
            "Size":2000398934016_u64,"InterfaceType":"USB"})
    }

    #[test]
    fn only_accepts_known_chs_rounding_in_the_current_scan() {
        let actual = 2_000_398_934_016;
        let size = 2_000_396_321_280;
        assert!(rounded_size(size, actual));
        assert!(!rounded_size(size + 512, actual));
        assert!(!rounded_size(size, actual + 8_225_280));
        assert!(!rounded_size(size, 500_107_862_016));
    }

    #[test]
    fn maps_only_complete_smartctl_physical_paths() {
        for (path, index) in [
            ("/dev/sda", 0),
            ("/dev/sdz", 25),
            ("/dev/sdaa", 26),
            ("/dev/sdab", 27),
            ("/dev/pd27", 27),
            (r"\\.\PhysicalDrive27", 27),
        ] {
            assert!(matches(path, &format!("/dev/pd{index}")));
            assert!(!matches(path, &format!("/dev/pd{}", index + 1)));
        }
        for path in [
            "/dev/sda1",
            "/dev/sd",
            "/dev/sdA",
            "/dev/sda,0",
            "/dev/pd+1",
            "/dev/pd01",
            "/dev/pd4294967295",
            "/dev/pd1,0",
            "/dev/nvme0",
            "C:",
            r"\\.\PhysicalDrive1\Part1",
        ] {
            assert_eq!(number(path), None, "{path}");
            assert!(!matches(path, path));
        }
    }

    #[test]
    fn external_storage_is_visible_without_a_health_or_identity_claim() -> Result<()> {
        let rows = parse(&json!([disk(7, "  外置 SSD  ")]).to_string())?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, "/dev/pd7");
        assert_eq!(rows[0].name, "外置 SSD");
        assert_eq!(rows[0].bus, "USB");
        assert_eq!(rows[0].capacity, 2_000_398_934_016);
        assert!(rows[0].smart.is_none());
        assert!(parse("[]")?.is_empty());
        assert!(parse("{}").is_err());
        Ok(())
    }

    #[test]
    fn omits_empty_readers_virtual_disks_and_conflicting_indices() -> Result<()> {
        let mut empty = disk(0, "Reader");
        empty["Size"] = json!(0);
        let mut moved = disk(1, "Moved");
        moved["Index"] = json!(2);
        let mut non_native = disk(2, "Unexpected alias");
        non_native["DeviceID"] = json!("/dev/sdc");
        let rows = parse(
            &json!([
                empty,
                moved,
                non_native,
                disk(3, "Msft Virtual Disk"),
                disk(4, "A"),
                disk(4, "B"),
                disk(5, "Msft Storage Space Device"),
                disk(6, "same"),
                disk(8, "same")
            ])
            .to_string(),
        )?;
        assert_eq!(
            rows.iter().map(|d| d.path.as_str()).collect::<Vec<_>>(),
            ["/dev/pd6", "/dev/pd8"]
        );
        Ok(())
    }
}
