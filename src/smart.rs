//! Pure smartctl adapter. Device enumeration never opens each candidate for SMART.
use crate::model::{Device, Identity, Metric, Metrics, Reading, State, WarningCause};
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

pub fn scan(raw: &str) -> Result<(Vec<Device>, Option<String>)> {
    let json: Value = serde_json::from_str(raw).context("smartctl 枚举 JSON 无效")?;
    let status = json["smartctl"]["exit_status"].as_u64();
    let mut warnings = Vec::new();
    if let Some(code) = status.filter(|s| *s != 0) {
        warnings.push(format!("smartctl exit={code}"));
    }
    let msg = messages(&json);
    if !msg.is_empty() {
        warnings.push(msg);
    }
    // With no disks, smartctl omits the devices array altogether.
    if json.get("devices").is_none() && status == Some(0) && warnings.is_empty() {
        return Ok((Vec::new(), None));
    }
    let mut devices: Vec<Device> = Vec::new();
    let list = json["devices"]
        .as_array()
        .with_context(|| format!("枚举结果缺少 devices 列表 {}", warnings.join(" / ")))?;
    let mut skipped = 0;
    for item in list {
        let Some(path) = item["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
        else {
            skipped += 1;
            continue;
        };
        let kind = item["type"].as_str().unwrap_or("auto");
        if kind.contains('\0') {
            skipped += 1;
            continue;
        }
        if !devices.iter().any(|d| d.path == path && d.kind == kind) {
            devices.push(Device {
                path: path.into(),
                kind: kind.into(),
            });
        }
    }
    if skipped > 0 {
        warnings.push(format!("{skipped} 条设备路径或类型无效"));
    }
    ensure!(
        !devices.is_empty() || warnings.is_empty(),
        "smartctl 枚举失败 {}",
        warnings.join(" / ")
    );
    Ok((
        devices,
        (!warnings.is_empty()).then(|| warnings.join(" / ")),
    ))
}

fn checks_standby(device: &Device) -> bool {
    !device.kind.starts_with("nvme") && !device.kind.starts_with("snt")
}

pub fn args(device: &Device) -> Vec<String> {
    // -c reports NVMe temperature thresholds and ATA SCT capabilities.
    let mut args = vec!["-j", "-i", "-H", "-A", "-c"];
    if checks_standby(device) {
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

fn ata_metrics(
    json: &Value,
    status: u8,
    metrics: &mut Metrics,
    warnings: &mut Vec<(WarningCause, String)>,
) {
    let mut has_prefailure = false;
    let mut all_clear = true;
    let mut named_failure = false;
    for a in json["ata_smart_attributes"]["table"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(id) = a["id"].as_u64() else {
            all_clear = false;
            continue;
        };
        let prefailure = a["flags"]["prefailure"].as_bool();
        match prefailure {
            Some(true) => {
                has_prefailure = true;
                all_clear &= matches!(a["when_failed"].as_str(), Some("" | "past"));
            }
            Some(false) => {}
            None => all_clear = false,
        }
        let name = a["name"].as_str().unwrap_or("unknown");
        // smartctl emits "" (never failed), "past" or "now" when the
        // threshold state is known. An omitted state is not a clearance.
        let failure = format!("ata_failure_{id}_{name}");
        match a["when_failed"].as_str() {
            Some("now") => add(metrics, &failure, "bool", 1),
            Some("" | "past") if !metrics.contains_key(&failure) => {
                add(metrics, &failure, "bool", 0)
            }
            _ => {}
        }
        // Normalized SMART values and thresholds share a vendor-specific
        // scale. Never compare a raw count to a normalized threshold.
        let limit = a["thresh"].as_u64().filter(|t| (1..=255).contains(t));
        if limit.is_some()
            && let Some(v) = a["value"].as_u64().filter(|n| *n <= 255)
        {
            add(
                metrics,
                &format!("ata_normalized_{id}_{name}"),
                "归一化值",
                v.into(),
            );
        }
        if a["when_failed"] == "now" {
            named_failure |= prefailure != Some(false);
            let threshold = limit.map_or_else(String::new, |v| format!(" {v}"));
            warnings.push((
                WarningCause::Ata(failure),
                format!("ATA #{id} {name} 已达厂商失败阈值{threshold}"),
            ));
        }
        let Some(raw) = number(&a["raw"]["value"])
            .or_else(|| number(&a["raw"]["string"]))
            .filter(|v| *v >= 0)
        else {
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
            (199, "UDMA_CRC_Error_Count" | "CRC_Error_Count" | "SATA_CRC_Error_Count") => {
                ("crc_errors", "count")
            }
            (241, "Total_LBAs_Written") => ("lbas_written", "LBA"),
            (242, "Total_LBAs_Read") => ("lbas_read", "LBA"),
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
    // Exit bit 4 can survive a missing attribute table. A later healthy -H
    // alone cannot clear it: require explicit states for pre-failure attributes.
    if status & 16 != 0 && !named_failure {
        add(metrics, "ata_failure_unspecified", "bool", 1);
    } else if status & 16 == 0 && has_prefailure && all_clear {
        add(metrics, "ata_failure_unspecified", "bool", 0);
    }
}

fn metrics(json: &Value, notes: &mut Vec<String>) -> Metrics {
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
        ("power_on_hours", "power_on_hours", "h"),
    ] {
        // Prefer exact *_s. Never fall back to a rounded/truncated number when
        // a 128-bit counter exceeds our signed range; retain its raw JSON.
        let field = nv.get(format!("{src}_s")).unwrap_or(&nv[src]);
        let max = match key {
            "available_spare" | "spare_threshold" => 100,
            "percentage_used" => 255,
            _ => i128::MAX,
        };
        if let Some(value) = number(field).filter(|v| (0..=max).contains(v)) {
            add(&mut out, key, unit, value);
        } else if !field.is_null() {
            notes.push(format!("{key} 数值无效或超出范围，保留原始值"));
        }
    }
    // Use only percentages explicitly normalized by smartctl. ATA attribute
    // numbers and raw vendor counters do not establish the scale or direction.
    if nv.is_null() && json["rotation_rate"].as_u64().unwrap_or_default() == 0 {
        for (group, field, key) in [
            ("spare_available", "current_percent", "available_spare"),
            ("spare_available", "threshold_percent", "spare_threshold"),
            ("endurance_used", "current_percent", "percentage_used"),
            (
                "endurance_used",
                "threshold_percent",
                "percentage_used_threshold",
            ),
        ] {
            let input = &json[group][field];
            if input.is_null() || key == "percentage_used_threshold" && number(input) == Some(0) {
                continue;
            }
            let range = match key {
                "percentage_used_threshold" => 1..=100,
                "percentage_used" => 0..=255,
                _ => 0..=100,
            };
            if let Some(value) = number(input).filter(|v| range.contains(v)) {
                add(&mut out, key, "%", value);
            } else {
                notes.push(format!("{key} 百分比超出范围，保留原始值"));
            }
        }
    }
    // Some outputs contain the warning in both -H and -A. Preserve set bits
    // even if only one of those commands succeeded or the reports disagree.
    let mut bits = None;
    let mut invalid = false;
    for (source, raw) in [
        ("critical_warning", &nv["critical_warning"]),
        (
            "smart_status.nvme.value",
            &json["smart_status"]["nvme"]["value"],
        ),
    ] {
        if raw.is_null() {
            continue;
        }
        let Some(value) = number(raw).filter(|v| (0..=255).contains(v)) else {
            invalid = true;
            notes.push(format!(
                "NVMe 警告位 {source} 数值无效或超出范围，保留原始值"
            ));
            continue;
        };
        if let Some(other) = bits
            && other != value
        {
            notes.push(format!(
                "NVMe 警告位不一致 (0x{other:02x}, 0x{value:02x})，保留两者"
            ));
        }
        bits = Some(bits.unwrap_or(0) | value);
    }
    // One zero cannot establish clearance when the other source is corrupt.
    if let Some(bits) = bits.filter(|mask| *mask != 0 || !invalid) {
        add(&mut out, "critical_warning", "bits", bits);
    }
    if nv.get("power_on_hours_s").is_none()
        && nv.get("power_on_hours").is_none()
        && let Some(h) = number(&json["power_on_time"]["hours"]).filter(|h| *h >= 0)
    {
        add(&mut out, "power_on_hours", "h", h);
    }
    let temp = &json["temperature"];
    if let Some(t) = number(&temp["current"])
        .or_else(|| number(&nv["temperature"]))
        .filter(|v| i16::try_from(*v).is_ok())
    {
        add(&mut out, "temperature", "°C", t);
    }
    temperature_limits(json, &mut out, notes);
    out
}

fn temperature_limits(json: &Value, out: &mut Metrics, notes: &mut Vec<String>) {
    let temp = &json["temperature"];
    let sct = &json["ata_sct_temperature_history"]["temperature"];
    let limits = &json["nvme_composite_temperature_threshold"];
    if let Some(limit) = [
        &limits["warning"],
        &temp["op_limit_max"],
        &temp["limit_max"],
        &sct["op_limit_max"],
        &sct["limit_max"],
        &limits["critical"],
        &temp["critical_limit_max"],
    ]
    .into_iter()
    .filter_map(number)
    .filter(|v| *v > 0 && i16::try_from(*v).is_ok())
    .min()
    {
        add(out, "temperature_limit", "°C", limit);
    }
    if let Some(minimum) = [
        &temp["op_limit_min"],
        &temp["limit_min"],
        &sct["op_limit_min"],
        &sct["limit_min"],
        &temp["critical_limit_min"],
    ]
    .into_iter()
    .filter_map(number)
    .filter(|n| i16::try_from(*n).is_ok())
    .max()
    {
        if out
            .get("temperature_limit")
            .is_some_and(|max| minimum >= max.value)
        {
            notes.push("设备温度下限不低于上限，忽略下限".into());
        } else {
            add(out, "temperature_min", "°C", minimum);
        }
    }
}

fn health_warnings(metrics: &mut Metrics, status: u8, warnings: &mut Vec<(WarningCause, String)>) {
    // Keep the original JSON and exit statuses in the snapshot. The normalized
    // health verdict must agree with the warning even in the comparison view.
    if status & 8 != 0 && metrics.get("health_passed").is_some_and(|m| m.value == 1) {
        add(metrics, "health_passed", "bool", 0);
        warnings.push((
            WarningCause::VendorHealth,
            "厂商 SMART 健康检查失败，证据冲突（smart_status.passed=true，退出状态含掩码 8）"
                .into(),
        ));
    } else if status & 8 != 0 || metrics.get("health_passed").is_some_and(|m| m.value == 0) {
        warnings.push((WarningCause::VendorHealth, "厂商 SMART 健康检查失败".into()));
    }
    if status & 16 != 0 {
        warnings.push((
            WarningCause::AtaPrefailure,
            "ATA 预故障属性已达厂商阈值".into(),
        ));
    }
    if let Some(mask) = metrics
        .get("critical_warning")
        .map(|m| m.value)
        .filter(|v| *v != 0)
    {
        warnings.push((WarningCause::Nvme(mask as u8), nvme_warning(mask as u8)));
    }
}

fn nvme_warning(mask: u8) -> String {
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
    format!("NVMe Critical Warning 0x{mask:02x}：{}", causes.join("、"))
}

/// Keep the original combined SMART messages for history. Reminders, however,
/// must distinguish individual NVMe bits and individual vendor attributes.
pub(crate) fn warning_causes(r: &Reading) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    for (index, text) in r.warnings.iter().enumerate() {
        let Some(cause) = r.warning_causes.get(index) else {
            // An older snapshot can have only an exit-bit message, without
            // health or ATA metrics. Keep it as evidence during watch recovery.
            out.insert(format!("legacy_{index}"), text.clone());
            continue;
        };
        let key = match cause {
            WarningCause::Nvme(mask) => {
                for bit in 0..8 {
                    if mask & (1 << bit) != 0 {
                        out.insert(format!("critical_warning_{bit}"), nvme_warning(1 << bit));
                    }
                }
                continue;
            }
            WarningCause::Ata(key) => key.clone(),
            WarningCause::AtaPrefailure if r.metrics.contains_key("ata_failure_unspecified") => {
                "ata_failure_unspecified".into()
            }
            WarningCause::AtaPrefailure => continue, // already described by a named attribute
            WarningCause::VendorHealth => "health_passed".into(),
        };
        out.insert(key, text.clone());
    }
    out
}

fn unreadable(json: &Value, detail: &str, standby_exit: bool) -> State {
    let lower = detail.to_lowercase();
    let contains = |keys: &[&str]| keys.iter().any(|k| lower.contains(k));
    let mode = &json["power_mode"];
    if contains(&[
        "permission denied",
        "operation not permitted",
        "access is denied",
        "access denied",
        "insufficient permissions",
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
    } else if mode
        .as_str()
        .or_else(|| mode["string"].as_str())
        .is_some_and(|m| {
            matches!(
                m.to_ascii_uppercase().as_str(),
                "SLEEP" | "STANDBY" | "STANDBY_Y"
            )
        })
        || contains(&["in standby", "in sleep mode"])
    {
        State::Standby
    } else if json["smart_support"]["available"] == false
        || json["smart_support"]["enabled"] == false
        || contains(&[
            "not supported",
            "unsupported",
            "unknown usb bridge",
            "smart disabled",
            "smart support is: disabled",
            "unable to detect device type",
            "smart support is: unavailable",
        ])
    {
        State::Unsupported
    } else if standby_exit && mode.is_null() {
        State::Standby
    } else {
        State::Failed
    }
}

pub fn parse(raw: &str, stderr: &str, exit: i32) -> Reading {
    // Historical input without a known command needs explicit power evidence.
    parse_with_sct(raw, stderr, exit, None).0
}

/// Also return the resolved ATA device type if a separate SCT read is useful.
pub(crate) fn parse_with_sct(
    raw: &str,
    stderr: &str,
    exit: i32,
    device: Option<&Device>,
) -> (Reading, Option<String>) {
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
    // 126/127 are also standard launcher failures. Without smartctl JSON
    // there is no basis for treating these as multiple health-warning bits.
    let status = if !json.is_object() && matches!(exit, 126 | 127) {
        notes.push(format!("无法执行 smartctl，exit={exit}"));
        0
    } else {
        reported | u8::try_from(exit).unwrap_or_default()
    };
    let mut metrics = metrics(&json, &mut notes);
    let incomplete = !notes.is_empty();
    let mut warnings = Vec::new();
    ata_metrics(&json, status, &mut metrics, &mut warnings);
    health_warnings(&mut metrics, status, &mut warnings);
    let (warning_causes, warnings) = warnings.into_iter().unzip();
    if !stderr.trim().is_empty() {
        notes.push(stderr.trim().to_string());
    }
    let msg = messages(&json);
    // Only our -n standby,3 invocation reserves this exit. Never synthesize
    // it by OR-ing two different failure codes, or override a diagnostic.
    let standby_exit = device.is_some_and(checks_standby)
        && matches!((exit, reported), (3, 0 | 3) | (0, 3))
        && msg.trim().is_empty()
        && stderr.trim().is_empty()
        && (json.is_object() || raw.trim().is_empty());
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
    // A controller can report static limits even when reading SMART failed.
    // A low-power skip, permission error or timeout must not replace a valid
    // baseline just because some incidental values were returned.
    let detail = notes.join(" / ");
    let problem = unreadable(&json, &detail, standby_exit);
    let measured = metrics
        .keys()
        .filter(|k| {
            !matches!(
                k.as_str(),
                "temperature_limit"
                    | "temperature_min"
                    | "spare_threshold"
                    | "percentage_used_threshold"
                    | "ata_failure_unspecified"
            )
        })
        .count();
    let disabled =
        json["smart_support"]["available"] == false || json["smart_support"]["enabled"] == false;
    let state = if measured == 0
        || matches!(
            problem,
            State::Standby | State::Denied | State::Missing | State::Timeout
        )
        || problem == State::Unsupported
            && (disabled || status & 2 != 0 || !metrics.contains_key("health_passed"))
    {
        if notes.is_empty() {
            notes.push("未读到 SMART 健康数据".into());
        }
        problem
    } else if exit < 0
        || incomplete
        || problem == State::Unsupported && !detail.contains("ignoring -n option")
        || status & 7 != 0
        || !metrics.contains_key("health_passed")
        || measured == 1
    {
        notes.push("SMART 数据不完整".into());
        State::Partial
    } else {
        State::Read
    };
    let reading = Reading {
        identity: identity(&json),
        state,
        detail: notes.join(" / "),
        metrics,
        warnings,
        warning_causes,
        coverage_gap: false,
    };
    let sct = json["device"]["type"]
        .as_str()
        .filter(|kind| {
            !matches!(*kind, "" | "scsi")
                && !kind.split(',').any(|part| part == "auto")
                && json["device"]["protocol"] == "ATA"
                && json["ata_sct_capabilities"]["data_table_supported"] == true
                && reading.valid()
                && reading.identity.reliable()
                && reading.metrics.contains_key("temperature")
                && !(reading.metrics.contains_key("temperature_min")
                    && reading.metrics.contains_key("temperature_limit"))
        })
        .map(str::to_owned);
    (reading, sct)
}

/// A path may change occupants between the two commands. Only supplement the
/// thresholds, never the temperature, health status or identity from the first read.
pub(crate) fn apply_sct(reading: &mut Reading, raw: &str) -> bool {
    let Ok(json) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    let other = identity(&json);
    if json["smartctl"]["exit_status"] != 0
        || json["device"]["protocol"] != "ATA"
        || !reading.identity.overlaps(&other)
        || reading.identity.merge(&other).is_none()
    {
        return false;
    }
    let mut limits = Metrics::new();
    let mut notes = Vec::new();
    temperature_limits(&json, &mut limits, &mut notes);
    let get = |key: &str| reading.metrics.get(key).or_else(|| limits.get(key));
    if !notes.is_empty()
        || get("temperature_min")
            .zip(get("temperature_limit"))
            .is_some_and(|(low, high)| low.value >= high.value)
    {
        return false;
    }
    let before = reading.metrics.len();
    for (key, value) in limits {
        reading.metrics.entry(key).or_insert(value);
    }
    reading.metrics.len() > before
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scan_and_read_only_args() {
        let (list, warning) = scan(r#"{"devices":[{"name":"IOService:/disk@1","type":"nvme"},{"name":"/dev/sda","type":"sat"}]}"#).unwrap();
        assert!(warning.is_none());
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
                "-c",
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
                .0
                .is_empty()
        );
        assert!(scan(r#"{"smartctl":{"exit_status":2}}"#).is_err());
        assert!(scan("{}").is_err());
        let (list, warning) = scan(r#"{"smartctl":{"exit_status":2,"messages":[{"string":"Permission denied"}]},"devices":[{},{"name":"/dev/b"},{"name":"/dev/b"}]}"#).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path, "/dev/b");
        let warning = warning.unwrap();
        assert!(
            warning.contains("Permission denied")
                && warning.contains("exit=2")
                && warning.contains("无效")
        );
        assert!(scan(r#"{"smartctl":{"exit_status":2},"devices":[]}"#).is_err());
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
    fn incomplete_reads_with_telemetry_do_not_replace_the_baseline() {
        for (mut raw, error, exit, expected) in [
            (
                json!({"power_mode":{"string":"standby"}}),
                "",
                3,
                State::Standby,
            ),
            (
                json!({"smart_support":{"available":false}}),
                "",
                0,
                State::Unsupported,
            ),
            (json!({}), "Permission denied", 2, State::Denied),
            (json!({}), "command timed out", 4, State::Timeout),
            (json!({}), "Unknown USB bridge", 2, State::Unsupported),
        ] {
            raw["temperature"] = json!({"current":32});
            raw["smart_status"] = json!({"passed":true});
            let reading = parse(&raw.to_string(), error, exit);
            assert_eq!(reading.state, expected);
            assert!(!reading.valid());
            assert_eq!(reading.metrics["temperature"].value, 32);
        }
        let only_limit = parse(r#"{"temperature":{"op_limit_max":75}}"#, "", 4);
        assert_eq!(only_limit.state, State::Failed);
        let partial = parse(
            r#"{"smart_status":{"passed":false},"temperature":{"current":40}}"#,
            "optional log not supported",
            4,
        );
        assert_eq!(partial.state, State::Partial);
        assert!(!partial.warnings.is_empty());
    }

    #[test]
    fn never_round_or_wrap_large_counters_and_keep_both_warning_sources() {
        let raw = json!({
            "smart_status":{"passed":false,"nvme":{"value":8}},
            "nvme_smart_health_information_log":{
                "critical_warning":4,"power_on_hours_s":"18446744073709551617",
                "media_errors":0,"media_errors_s":"340282366920938463463374607431768211455",
                "available_spare":255,"percentage_used":110
            },
            "temperature":{"current":63,"op_limit_max":65,"critical_limit_max":75},
            "nvme_composite_temperature_threshold":{"warning":0}
        });
        let r = parse(&raw.to_string(), "", 8);
        assert_eq!(r.state, State::Partial);
        assert_eq!(r.metrics["critical_warning"].value, 12);
        assert_eq!(r.metrics["percentage_used"].value, 110);
        assert_eq!(r.metrics["temperature_limit"].value, 65);
        assert!(!r.metrics.contains_key("media_errors"));
        assert!(!r.metrics.contains_key("available_spare"));
        assert!(r.detail.contains("media_errors"));
        let restored: Reading = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(
            restored.metrics["power_on_hours"].value,
            18446744073709551617
        );
    }

    #[test]
    fn sata_alias_and_lba_units_do_not_reinterpret_vendor_specific_ids() {
        let raw = json!({"smart_status":{"passed":true},"ata_smart_attributes":{"table":[
            {"id":199,"name":"SATA_CRC_Error_Count","raw":{"string":"12"}},
            {"id":241,"name":"Total_LBAs_Written","raw":{"value":345}},
            {"id":242,"name":"Host_Reads_32MiB","raw":{"value":30}},
            {"id":198,"name":"Offline_Uncorrectable","when_failed":"now","raw":{"value":2}}
        ]}});
        let r = parse(&raw.to_string(), "", 0);
        assert_eq!(r.metrics["crc_errors"].value, 12);
        assert_eq!(r.metrics["lbas_written"].unit, "LBA");
        assert!(!r.metrics.contains_key("lbas_read"));
        assert_eq!(r.metrics["ata_raw_242"].value, 30);
        assert!(r.warnings.join(" ").contains("#198"));
    }

    #[test]
    fn standby_code_must_not_hide_contradictory_exit_or_diagnostic() {
        let device = Device {
            path: "a".into(),
            kind: "sat".into(),
        };
        for (reported, exit, diagnostic, expected) in [
            (1, 2, "", State::Failed),
            (3, 4, "", State::Failed),
            (3, 3, "read failed", State::Failed),
            (3, 3, "Unknown USB bridge", State::Unsupported),
            (3, 3, "Device is in STANDBY mode, exit(3)", State::Standby),
            (3, 3, "", State::Standby),
        ] {
            let raw = json!({"smartctl":{"exit_status":reported}});
            let (r, _) = parse_with_sct(&raw.to_string(), diagnostic, exit, Some(&device));
            assert_eq!(r.state, expected);
        }
    }

    #[test]
    fn collection_errors_are_not_health_assessments() {
        for (code, message, state) in [
            (2, "Permission denied", State::Denied),
            (2, "No such device", State::Missing),
            (2, "Unknown USB bridge", State::Unsupported),
            (2, "Device is in STANDBY mode", State::Standby),
            (3, "", State::Failed),
            (3, "Permission denied", State::Denied),
            (3, "No such device", State::Missing),
            (3, "Unknown USB bridge", State::Unsupported),
            (3, "Command timed out", State::Timeout),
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
        let launcher = parse("", "not found", 127);
        assert!(launcher.warnings.is_empty());
        assert_eq!(launcher.state, State::Failed);
        assert_eq!(parse("permission denied", "", 2).state, State::Denied);
    }
}
