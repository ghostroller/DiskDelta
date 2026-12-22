//! Pure smartctl adapter. Device enumeration never opens each candidate for SMART.
use crate::model::{Device, Identity, Metric, Metrics, Reading, State};
use anyhow::{Context, Result, ensure};
use serde_json::Value;

fn messages(json: &Value) -> String {
    json["smartctl"]["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["string"].as_str())
        .collect::<Vec<_>>()
        .join(" / ")
}

pub fn scan(raw: &str) -> Result<Vec<Device>> {
    let json: Value = serde_json::from_str(raw).context("smartctl 枚举 JSON 无效")?;
    let status = json["smartctl"]["exit_status"].as_u64();
    ensure!(
        status.unwrap_or(0) == 0,
        "smartctl 枚举失败：{}",
        messages(&json)
    );
    // With no disks, smartctl omits the devices array altogether.
    if json.get("devices").is_none() && status == Some(0) {
        return Ok(Vec::new());
    }
    let mut devices: Vec<Device> = Vec::new();
    let list = json["devices"]
        .as_array()
        .context("枚举结果缺少 devices 列表")?;
    for item in list {
        let Some(path) = item["name"].as_str().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let kind = item["type"].as_str().unwrap_or("auto");
        if !devices.iter().any(|d| d.path == path && d.kind == kind) {
            devices.push(Device {
                path: path.into(),
                kind: kind.into(),
            });
        }
    }
    ensure!(
        list.is_empty() || !devices.is_empty(),
        "枚举结果缺少设备路径"
    );
    Ok(devices)
}

pub fn args(device: &Device) -> Vec<String> {
    let mut args = vec!["-j", "-i", "-H", "-A"];
    if device.kind.starts_with("nvme") || device.kind.starts_with("snt") {
        args.push("-c"); // Includes the controller temperature thresholds.
    } else {
        // 2 would also mean open failed. The dedicated code avoids guessing from it.
        args.extend(["-n", "standby,3"]);
    }
    // --scan may call a SATA disk behind a generic Linux SCSI device "scsi".
    // Forcing that mode disables smartctl's SAT/USB autodetection.
    if !matches!(device.kind.as_str(), "" | "auto" | "scsi") {
        args.extend(["-d", &device.kind]);
    }
    args.extend(["--", &device.path]);
    args.into_iter().map(String::from).collect()
}

fn label(value: &Value) -> Option<String> {
    let s = value.as_str()?.trim();
    (!s.is_empty()
        && !matches!(
            s.to_ascii_lowercase().as_str(),
            "n/a" | "unknown" | "none" | "null" | "unspecified" | "to be filled by o.e.m."
        ))
    .then(|| s.to_string())
}

fn hardware(json: &Value) -> Option<String> {
    let wwn = &json["wwn"];
    if let (Some(naa), Some(oui), Some(id)) =
        (wwn["naa"].as_u64(), wwn["oui"].as_u64(), wwn["id"].as_u64())
        && (1..=15).contains(&naa)
        && (1..0xffffff).contains(&oui)
        && id < (1 << 36)
    {
        return Some(format!("wwn:{naa:x}{oui:06x}{id:09x}"));
    }
    if let Some([ns]) = json["nvme_namespaces"].as_array().map(Vec::as_slice) {
        let eui = &ns["eui64"];
        if let (Some(oui), Some(id)) = (eui["oui"].as_u64(), eui["ext_id"].as_u64())
            && (1..0xffffff).contains(&oui)
            && id < (1 << 40)
        {
            return Some(format!("eui:{oui:06x}{id:010x}"));
        }
    }
    // The NVMe controller's vendor OUI alone is shared by many physical disks.
    let lu = json["logical_unit_id"]
        .as_str()?
        .trim()
        .trim_start_matches("0x");
    (matches!(lu.len(), 16 | 32)
        && lu.bytes().all(|b| b.is_ascii_hexdigit())
        && !lu.chars().all(|c| matches!(c, '0' | 'f' | 'F')))
    .then(|| format!("lu:{}", lu.to_ascii_lowercase()))
}

fn identity(json: &Value) -> Identity {
    Identity {
        hardware: hardware(json),
        model: label(&json["model_name"]).or_else(|| label(&json["product"])),
        serial: label(&json["serial_number"]).filter(|s| {
            !s.chars().all(|c| matches!(c, '0' | ' ' | '-'))
                && !matches!(s.as_str(), "0123456789" | "123456789" | "1234567890")
        }),
        capacity: json["user_capacity"]["bytes"]
            .as_u64()
            .filter(|n| *n > 0)
            .or_else(|| json["nvme_total_capacity"].as_u64().filter(|n| *n > 0)),
    }
}

fn number(value: &Value) -> Option<i128> {
    value
        .as_i64()
        .map(i128::from)
        .or_else(|| value.as_u64().map(i128::from))
        .or_else(|| value.as_str()?.parse().ok())
}

fn add(metrics: &mut Metrics, key: &str, unit: &str, value: i128) {
    metrics.insert(
        key.into(),
        Metric {
            value,
            unit: unit.into(),
        },
    );
}

fn ata_metrics(json: &Value, metrics: &mut Metrics, warnings: &mut Vec<String>) {
    for a in json["ata_smart_attributes"]["table"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(id) = a["id"].as_u64() else { continue };
        let name = a["name"].as_str().unwrap_or("unknown");
        if a["when_failed"] == "now" {
            warnings.push(format!("ATA #{id} {name} 已达厂商失败阈值"));
        }
        let Some(raw) = number(&a["raw"]["value"]).filter(|v| *v >= 0) else {
            continue;
        };
        // IDs are not standardized. Keep unrecognized/vendor encodings opaque.
        let (key, unit) = match (id, name) {
            (5, "Reallocated_Sector_Ct" | "Reallocated_Sector_Count") => ("reallocated", "sectors"),
            (197, "Current_Pending_Sector" | "Current_Pending_Sector_Count") => {
                ("pending", "sectors")
            }
            (198, "Offline_Uncorrectable" | "Offline_Uncorrectable_Sector_Ct") => {
                ("offline_uncorrectable", "sectors")
            }
            (199, "UDMA_CRC_Error_Count" | "CRC_Error_Count") => ("crc_errors", "count"),
            // Packed multiword values on some models are not one cumulative count.
            (188, "Command_Timeout") if raw <= 65535 => ("command_timeout", "count"),
            _ => {
                add(
                    metrics,
                    &format!("ata_raw_{id}"),
                    &format!("raw/{name}"),
                    raw,
                );
                continue;
            }
        };
        add(metrics, key, unit, raw);
    }
}

fn metrics(json: &Value) -> Metrics {
    let mut out = Metrics::new();
    if let Some(passed) = json["smart_status"]["passed"].as_bool() {
        add(&mut out, "health_passed", "bool", passed.into());
    }
    let nv = &json["nvme_smart_health_information_log"];
    for (src, key, unit) in [
        ("media_errors", "media_errors", "count"),
        ("available_spare", "available_spare", "%"),
        ("available_spare_threshold", "spare_threshold", "%"),
        ("percentage_used", "percentage_used", "%"),
        ("data_units_read", "data_units_read", "512000 B"),
        ("data_units_written", "data_units_written", "512000 B"),
        ("unsafe_shutdowns", "unsafe_shutdowns", "count"),
    ] {
        // smartctl emits an exact *_s string alongside oversized 128-bit counters.
        if let Some(value) = number(&nv[format!("{src}_s")])
            .or_else(|| number(&nv[src]))
            .filter(|v| *v >= 0)
        {
            add(&mut out, key, unit, value);
        }
    }
    if let Some(bits) = number(&nv["critical_warning"])
        .or_else(|| number(&json["smart_status"]["nvme"]["value"]))
        .filter(|v| (0..=255).contains(v))
    {
        add(&mut out, "critical_warning", "bits", bits);
    }
    if let Some(h) = number(&json["power_on_time"]["hours"])
        .or_else(|| number(&nv["power_on_hours"]))
        .filter(|h| *h >= 0)
    {
        add(&mut out, "power_on_hours", "h", h);
    }
    let temp = &json["temperature"];
    if let Some(t) = number(&temp["current"]).or_else(|| number(&nv["temperature"])) {
        add(&mut out, "temperature", "°C", t);
    }
    let limits = &json["nvme_composite_temperature_threshold"];
    if let Some(limit) = [
        &limits["warning"],
        &temp["op_limit_max"],
        &temp["limit_max"],
        &limits["critical"],
        &temp["critical_limit_max"],
    ]
    .into_iter()
    .filter_map(number)
    .find(|v| *v > 0)
    {
        add(&mut out, "temperature_limit", "°C", limit);
    }
    out
}

fn health_warnings(metrics: &Metrics, status: u8, warnings: &mut Vec<String>) {
    if status & 8 != 0 || metrics.get("health_passed").is_some_and(|m| m.value == 0) {
        warnings.push("厂商 SMART 健康检查失败".into());
    }
    if status & 16 != 0 {
        warnings.push("ATA 预故障属性已达厂商阈值".into());
    }
    if let Some(mask) = metrics
        .get("critical_warning")
        .map(|m| m.value)
        .filter(|v| *v != 0)
    {
        let mut causes = Vec::new();
        for (i, reason) in [
            "备用空间不足",
            "温度越界",
            "可靠性下降",
            "介质只读",
            "易失存储器备份失效",
            "持久内存区域不可靠",
        ]
        .into_iter()
        .enumerate()
        {
            if mask & (1 << i) != 0 {
                causes.push(reason);
            }
        }
        if mask & 0xc0 != 0 {
            causes.push("未知警告位");
        }
        warnings.push(format!(
            "NVMe Critical Warning 0x{mask:02x}：{}",
            causes.join("、")
        ));
    }
}

fn unreadable(json: &Value, detail: &str, status: u8) -> State {
    let lower = detail.to_lowercase();
    let contains = |keys: &[&str]| keys.iter().any(|k| lower.contains(k));
    let mode = &json["power_mode"];
    if status == 3
        || matches!(
            mode.as_str().or_else(|| mode["string"].as_str()),
            Some("SLEEP" | "STANDBY")
        )
        || contains(&["in standby", "in sleep mode"])
    {
        State::Standby
    } else if contains(&[
        "permission denied",
        "operation not permitted",
        "access is denied",
        "access denied",
        "requires administrator",
        "root privileges",
        "拒绝访问",
    ]) {
        State::Denied
    } else if contains(&[
        "no such device",
        "no such file",
        "cannot find the file",
        "device not found",
    ]) {
        State::Missing
    } else if contains(&["timed out", "timeout"]) {
        State::Timeout
    } else if json["smart_support"]["available"] == false
        || json["smart_support"]["enabled"] == false
        || contains(&[
            "not supported",
            "unsupported",
            "unknown usb bridge",
            "smart disabled",
            "unable to detect device type",
            "smart support is: unavailable",
        ])
    {
        State::Unsupported
    } else {
        State::Failed
    }
}

pub fn parse(raw: &str, stderr: &str, exit: i32) -> Reading {
    let mut notes = Vec::new();
    let json: Value = serde_json::from_str(raw).unwrap_or_else(|err| {
        notes.push(format!("smartctl JSON 无效：{err}"));
        // Some bridges/older tools only report an open error as plaintext.
        if !raw.trim().is_empty() && !raw.trim_start().starts_with('{') {
            notes.push(raw.trim().chars().take(256).collect());
        }
        Value::Null
    });
    let reported = json["smartctl"]["exit_status"]
        .as_u64()
        .and_then(|s| u8::try_from(s).ok())
        .unwrap_or_default();
    let status = reported | u8::try_from(exit).unwrap_or_default();
    let mut metrics = metrics(&json);
    let mut warnings = Vec::new();
    ata_metrics(&json, &mut metrics, &mut warnings);
    health_warnings(&metrics, status, &mut warnings);
    if !stderr.trim().is_empty() {
        notes.push(stderr.trim().to_string());
    }
    let msg = messages(&json);
    if !msg.is_empty() {
        notes.push(msg);
    }
    if status != 0 {
        notes.push(format!("smartctl exit={status}"));
    }
    for (bit, note) in [
        (32, "属性曾达阈值"),
        (64, "错误日志有历史记录"),
        (128, "自检日志有历史失败记录"),
    ] {
        if status & bit != 0 {
            notes.push(note.into());
        }
    }
    let state = if metrics.is_empty() {
        if notes.is_empty() {
            notes.push("未读到 SMART 健康数据".into());
        }
        unreadable(&json, &notes.join(" "), status)
    } else if exit < 0
        || status & 7 != 0
        || !metrics.contains_key("health_passed")
        || metrics.len() == 1
    {
        notes.push("SMART 数据不完整".into());
        State::Partial
    } else {
        State::Read
    };
    Reading {
        identity: identity(&json),
        state,
        detail: notes.join(" / "),
        metrics,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scan_and_read_only_args() {
        let list = scan(r#"{"devices":[{"name":"IOService:/disk@1","type":"nvme"},{"name":"/dev/sda","type":"sat"}]}"#).unwrap();
        assert_eq!(
            args(&list[0]),
            [
                "-j",
                "-i",
                "-H",
                "-A",
                "-c",
                "-d",
                "nvme",
                "--",
                "IOService:/disk@1"
            ]
        );
        assert_eq!(
            args(&list[1]),
            [
                "-j",
                "-i",
                "-H",
                "-A",
                "-n",
                "standby,3",
                "-d",
                "sat",
                "--",
                "/dev/sda"
            ]
        );
        assert!(
            scan(r#"{"smartctl":{"exit_status":0}}"#)
                .unwrap()
                .is_empty()
        );
        assert!(scan(r#"{"smartctl":{"exit_status":2}}"#).is_err());
        assert!(scan("{}").is_err());
        assert_eq!(
            scan(r#"{"devices":[{},{"name":"/dev/b"}]}"#).unwrap().len(),
            1
        );
    }

    #[test]
    fn ata_keep_vendor_fields_opaque_and_distinguish_old_failures() {
        let json = json!({
            "smart_status":{"passed":true},
            "wwn":{"naa":5,"oui":123,"id":10},
            "ata_smart_attributes":{"table":[
                {"id":5,"name":"Reallocated_Sector_Ct","raw":{"value":3}},
                {"id":197,"name":"Vendor_Use","raw":{"value":50},"when_failed":"past"},
                {"id":188,"name":"Command_Timeout","raw":{"value":4294967296_i64}},
                {"id":199,"name":"UDMA_CRC_Error_Count","raw":{"value":1}}
            ]}
        });
        let r = parse(&json.to_string(), "", 224);
        assert_eq!(r.identity.hardware.as_deref(), Some("wwn:500007b00000000a"));
        assert_eq!(r.state, State::Read);
        assert_eq!(r.metrics["reallocated"].value, 3);
        assert_eq!(r.metrics["crc_errors"].value, 1);
        assert_eq!(r.metrics["ata_raw_197"].value, 50);
        assert!(r.metrics.contains_key("ata_raw_188"));
        assert!(!r.metrics.contains_key("pending"));
        assert!(r.warnings.is_empty());
        assert!(r.detail.contains("历史"));
    }

    #[test]
    fn partial_data_keeps_health_evidence_and_precise_large_values() {
        let json = json!({
            "smartctl":{"exit_status":8},
            "smart_status":{"passed":false},
            "nvme_namespaces":[{"eui64":{"oui":123,"ext_id":2}}],
            "nvme_composite_temperature_threshold":{"warning":65,"critical":70},
            "nvme_smart_health_information_log":{
                "critical_warning":12, "temperature":64, "available_spare_threshold":10,
                "data_units_written_s":"18446744073709551617", "media_errors":0
            }
        });
        let r = parse(&json.to_string(), "", 4);
        assert_eq!(r.state, State::Partial);
        assert_eq!(r.identity.hardware.as_deref(), Some("eui:00007b0000000002"));
        assert_eq!(r.metrics["temperature_limit"].value, 65);
        assert_eq!(r.metrics["spare_threshold"].value, 10);
        assert_eq!(r.metrics["data_units_written"].value, 18446744073709551617);
        assert_eq!(r.metrics["media_errors"].value, 0);
        assert!(!r.metrics.contains_key("data_units_read"));
        assert!(r.warnings.join(" ").contains("可靠性下降、介质只读"));
        assert!(r.warnings.join(" ").contains("厂商"));
    }

    #[test]
    fn never_use_oui_or_fake_serial_as_identity() {
        let json = json!({
            "model_name":"External", "serial_number":" 00000000 ",
            "nvme_ieee_oui_identifier":123,
            "user_capacity":{"bytes":100}
        });
        assert!(!identity(&json).reliable());
    }

    #[test]
    fn collection_errors_are_not_health_assessments() {
        for (code, message, state) in [
            (2, "Permission denied", State::Denied),
            (2, "No such device", State::Missing),
            (2, "Unknown USB bridge", State::Unsupported),
            (2, "Device is in STANDBY mode", State::Standby),
            (3, "", State::Standby),
            (2, "read failed", State::Failed),
            (2, "command timed out", State::Timeout),
        ] {
            let r = parse("{}", message, code);
            assert_eq!(r.state, state);
            assert!(r.metrics.is_empty() && r.warnings.is_empty());
        }
        let failed = parse("invalid", "", 8);
        assert_eq!(failed.state, State::Failed);
        assert!(!failed.warnings.is_empty());
        assert_eq!(parse("permission denied", "", 2).state, State::Denied);
    }
}
