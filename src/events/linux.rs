//! journalctl --cursor is inclusive. Re-read the anchor to detect a rotated
//! journal, then advance on every kernel record, including non-storage events.
use super::{Batch, Event, Kind};
use crate::process::{Output, capture};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::process::Command;

const LIMIT: usize = 4096;

// Only bridge a controller node to a *single direct* block namespace. Never
// infer the namespace from the controller index, including on multipath hosts.
pub(super) fn namespace(
    root: &std::path::Path,
    path: &str,
    id: &crate::model::Identity,
) -> Option<String> {
    use std::fs;
    let ctrl = path.strip_prefix("/dev/")?;
    if !digits(ctrl.strip_prefix("nvme")?) || !id.reliable() {
        return None;
    }
    let parent = root.join("class/nvme").join(ctrl);
    let mut child = None;
    for entry in fs::read_dir(&parent).ok()? {
        let name = entry.ok()?.file_name().into_string().ok()?;
        if !name
            .strip_prefix("nvme")
            .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
        {
            continue;
        }
        if child.is_some() || !digits(name.strip_prefix(ctrl)?.strip_prefix('n')?) {
            return None;
        }
        child = Some(name);
    }
    let name = child?;
    let block = root.join("class/block").join(&name);
    // Sysfs "size" is measured in 512-byte sectors even for 4K drives.
    let sectors = fs::read_to_string(block.join("size"))
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    let dev = fs::read_to_string(parent.join(&name).join("dev")).ok()?;
    let (major, minor) = dev.trim().split_once(':')?;
    if !digits(major)
        || !digits(minor)
        || dev.trim() != fs::read_to_string(block.join("dev")).ok()?.trim()
        || Some(sectors.checked_mul(512)?) != id.capacity
        || fs::read_to_string(parent.join("serial")).ok()?.trim() != id.serial.as_deref()?
        || fs::read_to_string(parent.join("model")).ok()?.trim() != id.model.as_deref()?
    {
        return None;
    }
    Some(format!("/dev/{name}"))
}

fn query(cursor: Option<&str>, now: i64, limit: usize) -> Command {
    let mut cmd = Command::new("/usr/bin/journalctl");
    // -k would restrict the journal to the current boot.
    cmd.env("LC_ALL", "C")
        .args([
            "--system",
            "--no-pager",
            "--output=json",
            "--output-fields=MESSAGE,_UDEV_DEVNODE",
        ])
        // Read forward from the same inclusive anchor even on a smaller page.
        .arg(format!("--lines=+{limit}"))
        .arg(format!("--until=@{now}"))
        .arg(match cursor {
            Some(c) => format!("--cursor={c}"),
            None => format!("--since=@{}", now.saturating_sub(86400).max(0)),
        })
        .arg("_TRANSPORT=kernel");
    cmd
}

pub(super) fn read(cursor: Option<&str>, now: i64) -> Result<Batch> {
    read_with(cursor, now, capture)
}

fn read_with(
    cursor: Option<&str>,
    now: i64,
    mut invoke: impl FnMut(&mut Command, u64) -> Result<Output>,
) -> Result<Batch> {
    let cursor = cursor.filter(|s| !s.is_empty());
    let start = std::time::Instant::now();
    let mut page = |anchor: Option<&str>| -> Result<(Output, usize)> {
        let minimum = if anchor.is_some() { 2 } else { 1 };
        let mut limit = LIMIT;
        loop {
            let seconds = 15_u64.saturating_sub(start.elapsed().as_secs());
            ensure!(seconds > 0, "journalctl 超时");
            let out = invoke(&mut query(anchor, now, limit), seconds)?;
            ensure!(!out.timeout, "journalctl 超时");
            if !out.truncated {
                return Ok((out, limit));
            }
            // The anchor itself takes one row. Never parse a prefix or
            // advance to a cursor from an incomplete response.
            ensure!(
                limit > minimum,
                "journalctl 最小可推进页仍超过 8 MiB，保留原游标"
            );
            limit /= 2;
        }
    };
    let (mut out, mut limit) = page(cursor)?;
    let mut seek_warning = String::new();
    if cursor.is_some()
        && (out.exit != 0 && out.stderr.contains("cursor")
            || out.exit == 0 && out.stdout.trim().is_empty())
    {
        // A rejected cursor or an absent anchor should not permanently block new events.
        seek_warning = out.stderr.trim().chars().take(240).collect();
        (out, limit) = page(None)?;
    }
    let quiet = out.stderr.trim().is_empty();
    let mut batch = finish(out, cursor)?;
    if limit < LIMIT {
        batch.gaps.push(format!(
            "journald 原页超过 8 MiB，已缩至 {limit} 条，后续记录下次继续读取"
        ));
    }
    if !seek_warning.is_empty() {
        batch.gaps.push(format!("journalctl: {seek_warning}"));
    }
    // JSON implies --quiet. Even a nonempty page may come from just the
    // accessible journal files. Check diagnostics without reading any entries.
    if quiet {
        let probe = invoke(
            Command::new("/usr/bin/journalctl")
                .env("LC_ALL", "C")
                .args(["--system", "--no-pager", "--lines=0"]),
            5,
        );
        match probe {
            Err(e) => batch.gaps.push(format!("journalctl 权限检查失败 {e:#}")),
            Ok(p) if p.timeout => batch.gaps.push("journalctl 权限检查超时".into()),
            Ok(p) if p.truncated || p.exit != 0 || !p.stderr.trim().is_empty() => {
                let detail: String = p.stderr.trim().chars().take(240).collect();
                batch
                    .gaps
                    .push(format!("journalctl 权限检查 ({}) {detail}", p.exit));
            }
            _ => {}
        }
    }
    Ok(batch)
}

fn finish(out: Output, cursor: Option<&str>) -> Result<Batch> {
    let detail: String = out.stderr.trim().chars().take(240).collect();
    ensure!(out.exit == 0, "journalctl 读取失败 ({}) {detail}", out.exit);
    let mut batch = parse(&out.stdout, cursor);
    if !detail.is_empty() {
        batch.gaps.push(format!("journalctl: {detail}"));
    }
    Ok(batch)
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

// Match whole tokens only. Strip the partition, never the NVMe namespace.
fn physical(token: &str) -> Option<&str> {
    if let Some(sd) = token.strip_prefix("sd") {
        let name = sd.trim_end_matches(|c: char| c.is_ascii_digit());
        return ((1..=3).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_lowercase()))
            .then_some(&token[..2 + name.len()]);
    }
    let base = match token.split_once('p') {
        Some((s, part)) if digits(part) => s,
        _ => token,
    };
    let (controller, ns) = base.strip_prefix("nvme")?.split_once('n')?;
    (digits(controller) && digits(ns)).then_some(base)
}

fn classify(message: &str, node: Option<&str>) -> Option<(Kind, Option<String>)> {
    let lower = message.to_ascii_lowercase();
    let has = |terms: &[&str]| terms.iter().any(|s| lower.contains(s));
    let tokens = || lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    let kind = if has(&[
        "disconnect",
        "device offline",
        "offline device",
        "device removed",
        "link down",
        "device disabled",
    ]) || lower.ends_with(" to 0") && lower.contains("capacity change")
    {
        Kind::Disconnect
    } else if tokens().any(|s| matches!(s, "reset" | "resetting" | "hardreset" | "softreset")) {
        Kind::Reset
    } else if has(&["timed out", "timing out", "time-out"])
        || (tokens().any(|s| s == "timeout")
            && !has(&[
                "timeout=",
                "timeout =",
                "set timeout",
                "timeout value",
                "timeout set",
                "timeout is",
            ]))
    {
        Kind::Timeout
    } else if has(&[
        "i/o error",
        "io error",
        "medium error",
        "uncorrectable error",
        "critical target error",
    ]) {
        Kind::Io
    } else {
        return None;
    };
    let mut names = node
        .and_then(|n| n.strip_prefix("/dev/"))
        .and_then(physical)
        .into_iter()
        .chain(tokens().filter_map(physical));
    let name = names.next();
    let storage = has(&[
        "nvme",
        "scsi",
        "sata",
        "blk_update_request",
        "blk_print_req_error",
        "uas_",
        "ahci",
    ]) || lower
        .strip_prefix("ata")
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
    if name.is_none() && !storage {
        return None;
    }
    // A bus reset or contradictory device clues are only host-level evidence.
    let hint = name
        .filter(|n| {
            kind != Kind::Reset
                && !has(&["controller", "host bus", "bus error"])
                && names.all(|other| *n == other)
        })
        .map(|n| format!("/dev/{n}"));
    Some((kind, hint))
}

fn parse(lines: &str, cursor: Option<&str>) -> Batch {
    let mut batch = Batch::default();
    let mut anchor = false;
    let mut malformed = 0;
    let mut count = 0;
    for line in lines
        .lines()
        .filter(|s| !s.is_empty() && !s.starts_with("-- "))
    {
        count += 1;
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            malformed += 1;
            continue;
        };
        let Some(key) = row["__CURSOR"].as_str().filter(|s| !s.is_empty()) else {
            malformed += 1;
            continue;
        };
        key.clone_into(&mut batch.cursor);
        if Some(key) == cursor {
            anchor = true;
            continue;
        }
        let time = &row["__REALTIME_TIMESTAMP"];
        let micros = time.as_i64().or_else(|| time.as_str()?.parse().ok());
        let (Some(us), Some(message)) = (micros.filter(|t| *t >= 0), row["MESSAGE"].as_str())
        else {
            malformed += 1;
            continue;
        };
        if let Some((kind, hint)) = classify(message, row["_UDEV_DEVNODE"].as_str()) {
            batch.events.push(Event {
                key: format!("journal:{key}"),
                at: us / 1_000_000,
                source: "journald/kernel".into(),
                kind,
                hint,
                summary: message
                    .chars()
                    .take(240)
                    .collect::<String>()
                    .replace(char::is_control, " "),
                serial: None,
            });
        }
    }
    if cursor.is_some() && !anchor {
        batch
            .gaps
            .push("journald 上次游标未找到，日志可能已轮转".into());
    }
    if malformed > 0 {
        batch.gaps.push(format!(
            "journald 有 {malformed} 条记录缺少游标、时间或可读消息"
        ));
    }
    if count >= LIMIT {
        batch
            .gaps
            .push(format!("journald 达到单次 {LIMIT} 条上限，覆盖可能不完整"));
    }
    batch
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_journal_retries_from_the_anchor_and_never_uses_a_truncated_cursor() -> Result<()> {
        let mut sizes = Vec::new();
        let batch = read_with(Some("old"), 123, |cmd, seconds| {
            let has = |arg: &str| cmd.get_args().any(|a| a == arg);
            if has("--lines=0") {
                return Ok(Output {
                    stderr: "Insufficient permissions".into(),
                    ..Output::default()
                });
            }
            assert!(has("--cursor=old") && has("--until=@123"));
            assert!((1..=15).contains(&seconds));
            let limit = cmd
                .get_args()
                .find_map(|s| s.to_str()?.strip_prefix("--lines=")?.parse::<usize>().ok())
                .unwrap();
            sizes.push(limit);
            if limit > 2048 {
                return Ok(Output {
                    truncated: true,
                    stdout: "{\"__CURSOR\":\"bogus\"}\n".into(),
                    ..Output::default()
                });
            }
            assert!(has("--lines=+2048"));
            let mut stdout = String::from("{\"__CURSOR\":\"old\"}\n");
            for i in 1..limit {
                stdout.push_str(&format!("{{\"__CURSOR\":\"c{i}\",\"__REALTIME_TIMESTAMP\":1000000,\"MESSAGE\":\"I/O error, dev sda\"}}\n"));
            }
            Ok(Output {
                stdout,
                ..Output::default()
            })
        })?;
        assert_eq!(sizes, [4096, 2048]);
        assert_eq!(batch.cursor, "c2047");
        assert_eq!(batch.events.len(), 2047);
        assert!(batch.gaps.iter().any(|g| g.contains("2048")));
        assert!(batch.gaps.iter().any(|g| g.contains("permissions")));
        let next = read_with(Some(&batch.cursor), 160, |cmd, _| {
            if cmd.get_args().any(|a| a == "--lines=0") {
                return Ok(Output::default());
            }
            assert!(cmd.get_args().any(|a| a == "--cursor=c2047"));
            Ok(Output { stdout:concat!(
                r#"{"__CURSOR":"c2047","MESSAGE":"I/O error, dev sda","__REALTIME_TIMESTAMP":1000000}"#, "\n",
                r#"{"__CURSOR":"c2048","MESSAGE":"I/O error, dev sda","__REALTIME_TIMESTAMP":2000000}"#
            ).into(), ..Output::default()})
        })?;
        assert_eq!(next.events.len(), 1);
        assert_eq!(next.cursor, "c2048");
        Ok(())
    }

    #[test]
    fn oversized_journal_bounds_retries_and_preserves_rotation_diagnostics() -> Result<()> {
        for anchor in [None, Some("anchor")] {
            let mut calls = 0;
            let result = read_with(anchor, 100, |_, _| {
                calls += 1;
                assert!(calls <= 13);
                Ok(Output {
                    truncated: true,
                    ..Output::default()
                })
            });
            assert!(result.unwrap_err().to_string().contains("8 MiB"));
        }
        let mut calls = 0;
        let batch = read_with(Some("rotated"), 100, |cmd, _| {
            calls += 1;
            let mut out = Output::default();
            match calls {
                1 => {
                    out.exit = 1;
                    out.stderr = "Failed to seek cursor".into();
                }
                2 => out.truncated = true,
                3 => {
                    assert!(!cmd.get_args().any(|s| s == "--cursor=rotated"));
                    out.stdout =
                        r#"{"__CURSOR":"now","MESSAGE":"ok","__REALTIME_TIMESTAMP":2000000}"#
                            .into();
                }
                _ => assert!(cmd.get_args().any(|s| s == "--lines=0")),
            }
            Ok(out)
        })?;
        assert_eq!(batch.cursor, "now");
        assert!(batch.gaps.iter().any(|g| g.contains("轮转")));
        assert!(batch.gaps.iter().any(|g| g.contains("seek cursor")));
        Ok(())
    }

    #[test]
    fn nvme_namespace_needs_a_unique_topology_and_matching_hardware() -> Result<()> {
        use std::fs;
        let sys = tempfile::tempdir()?;
        let ctrl = sys.path().join("class/nvme/nvme0");
        let ns = ctrl.join("nvme0n1");
        let block = sys.path().join("class/block/nvme0n1");
        fs::create_dir_all(&block)?;
        fs::create_dir_all(&ns)?;
        fs::write(ctrl.join("model"), "SSD A   \n")?;
        fs::write(ctrl.join("serial"), "S123\n")?;
        fs::write(ns.join("dev"), "259:0\n")?;
        fs::write(block.join("dev"), "259:0\n")?;
        let mut disk = crate::model::Identity {
            serial: Some("S123".into()),
            model: Some("SSD A".into()),
            capacity: Some(1024),
            hardware: None,
        };
        let resolve = |disk: &crate::model::Identity| namespace(sys.path(), "/dev/nvme0", disk);
        assert_eq!(resolve(&disk), None);
        fs::write(block.join("size"), "2\n")?;
        assert_eq!(resolve(&disk).as_deref(), Some("/dev/nvme0n1"));
        assert_eq!(namespace(sys.path(), "/dev/nvme0n1", &disk), None);
        assert_eq!(namespace(sys.path(), "/dev/nvme0/../nvme0", &disk), None);
        disk.serial = Some("replacement".into());
        assert_eq!(resolve(&disk), None);
        disk.serial = Some("S123".into());
        fs::write(block.join("dev"), "259:1\n")?;
        assert_eq!(resolve(&disk), None);
        fs::write(block.join("dev"), "259:0\n")?;
        fs::create_dir(ctrl.join("nvme0n2"))?;
        assert_eq!(resolve(&disk), None);
        Ok(())
    }

    #[test]
    fn retain_anchor_and_advance_even_past_unrelated_kernel_messages() {
        let log = r#"{"__CURSOR":"a","MESSAGE":"I/O error, dev sda","__REALTIME_TIMESTAMP":"1000000"}
{"__CURSOR":"b","MESSAGE":"Buffer I/O error on dev sdaa12, logical block 2","__REALTIME_TIMESTAMP":"2999999"}
{"__CURSOR":"c","MESSAGE":"CPU online","__REALTIME_TIMESTAMP":"3000000"}"#;
        let batch = parse(log, Some("a"));
        assert!(batch.gaps.is_empty());
        assert_eq!(batch.cursor, "c");
        assert_eq!(batch.events.len(), 1);
        let e = &batch.events[0];
        assert_eq!(
            (e.key.as_str(), e.at, e.hint.as_deref()),
            ("journal:b", 2, Some("/dev/sdaa"))
        );
        assert_eq!(e.kind, Kind::Io);
    }

    #[test]
    fn rotation_and_broken_records_do_not_drop_valid_rows() {
        let log = r#"bad json
{"__CURSOR":"b","MESSAGE":"I/O error, dev sda"}
{"__CURSOR":"c","MESSAGE":"nvme0n1p3: command timed out","__REALTIME_TIMESTAMP":"3000000"}"#;
        let batch = parse(log, Some("a"));
        assert_eq!(batch.gaps.len(), 2);
        assert_eq!(batch.cursor, "c");
        assert_eq!(batch.events[0].hint.as_deref(), Some("/dev/nvme0n1"));
        assert_eq!(batch.events[0].kind, Kind::Timeout);
    }

    #[test]
    fn report_denied_or_partial_journal_access() {
        let denied = Output {
            exit: 1,
            stderr: "Permission denied".into(),
            ..Output::default()
        };
        assert!(finish(denied, None).is_err());
        let partial = Output {
            stderr: "Some files inaccessible".into(),
            ..Output::default()
        };
        assert_eq!(finish(partial, None).unwrap().gaps.len(), 1);
    }

    #[test]
    fn quiet_empty_journal_checks_permissions_without_reading_other_logs() {
        let batch = read_with(None, 86400, |cmd, _| {
            let mut out = Output::default();
            if cmd.get_args().any(|a| a == "--lines=0") {
                assert!(!cmd.get_args().any(|a| a == "--output=json"));
                out.stderr = "No journal files were opened due to insufficient permissions".into();
            }
            Ok(out)
        })
        .unwrap();
        assert!(batch.gaps.iter().any(|s| s.contains("permissions")));
        assert!(batch.cursor.is_empty());
    }

    #[test]
    fn invalid_cursor_resumes_with_bounded_lookback_and_reports_gap() {
        let batch = read_with(Some("bad"), 86401, |cmd, _| {
            let mut out = Output::default();
            if cmd.get_args().any(|a| a == "--lines=0") {
                return Ok(out);
            }
            if cmd.get_args().any(|a| a == "--cursor=bad") {
                out.exit = 1;
                out.stderr = "Failed to seek to cursor".into();
            } else {
                assert!(cmd.get_args().any(|a| a == "--since=@1"));
                out.stdout =
                    r#"{"__CURSOR":"ok","MESSAGE":"CPU online","__REALTIME_TIMESTAMP":"9000000"}"#
                        .into();
            }
            Ok(out)
        })
        .unwrap();
        assert_eq!(batch.cursor, "ok");
        assert!(batch.gaps.iter().any(|g| g.contains("轮转")));
        assert!(batch.gaps.iter().any(|g| g.contains("Failed to seek")));
    }

    #[test]
    fn nonempty_page_does_not_mask_partial_access_or_lose_readable_events() -> Result<()> {
        for timeout in [false, true] {
            let mut calls = 0;
            let batch = read_with(Some("old"), 100, |cmd, seconds| {
                calls += 1;
                let has = |arg: &str| cmd.get_args().any(|a| a == arg);
                assert!(has("--system"));
                if calls == 1 {
                    assert!(has("--cursor=old") && has("_TRANSPORT=kernel") && has("--until=@100"));
                    assert!(!has("-k") && !has("--lines=0"));
                    return Ok(Output {
                        stdout: concat!(
                            r#"{"__CURSOR":"old"}"#, "\n",
                            r#"{"__CURSOR":"new","MESSAGE":"I/O error, dev sda","__REALTIME_TIMESTAMP":"12000000"}"#
                        ).into(), ..Default::default()
                    });
                }
                assert!(has("--lines=0") && !has("--output=json"));
                assert_eq!(seconds, 5);
                Ok(Output {
                    timeout,
                    stderr: "Some journal files were not opened due to insufficient permissions"
                        .into(),
                    ..Default::default()
                })
            })?;
            assert_eq!(calls, 2);
            assert_eq!(batch.cursor, "new");
            assert_eq!(batch.events[0].key, "journal:new");
            assert!(batch.gaps[0].contains(if timeout { "超时" } else { "permissions" }));
        }
        Ok(())
    }

    #[test]
    fn rotation_fallback_retains_permission_warning_and_never_commits_a_failed_read() -> Result<()>
    {
        for denied in [false, true] {
            let mut calls = 0;
            let result = read_with(Some("removed"), 90_000, |cmd, _| {
                calls += 1;
                if calls == 1 {
                    return Ok(Output {
                        stderr: "Permission denied".into(),
                        ..Default::default()
                    });
                }
                if cmd.get_args().any(|arg| arg == "--lines=0") {
                    return Ok(Output::default());
                }
                assert!(cmd.get_args().any(|arg| arg == "--since=@3600"));
                let row = r#"{"__CURSOR":"current","__REALTIME_TIMESTAMP":3000000,"MESSAGE":"CPU online"}"#;
                Ok(Output {
                    exit: i32::from(denied),
                    stdout: row.into(),
                    ..Default::default()
                })
            });
            assert_eq!(calls, if denied { 2 } else { 3 });
            if denied {
                assert!(result.is_err());
            } else {
                let batch = result?;
                assert_eq!(batch.cursor, "current");
                assert!(batch.gaps.iter().any(|g| g.contains("Permission denied")));
            }
        }
        Ok(())
    }

    #[test]
    fn controller_timeouts_and_configuration_are_not_drive_errors() {
        let node = Some("/dev/nvme0n1");
        assert_eq!(
            classify("nvme nvme0: controller timed out", node),
            Some((Kind::Timeout, None))
        );
        assert_eq!(
            classify("ata1: softreset failed", Some("/dev/sda")),
            Some((Kind::Reset, None))
        );
        for text in [
            "nvme_core.io_timeout=30",
            "nvme0n1: timeout set to 30s",
            "sda: timeout = 5",
        ] {
            assert_eq!(classify(text, node), None);
        }
        assert_eq!(
            classify("nvme0n1: command timed out, timeout=30", node),
            Some((Kind::Timeout, Some("/dev/nvme0n1".into())))
        );
    }

    #[test]
    fn do_not_guess_the_disk_or_treat_generic_usb_events_as_faults() {
        assert_eq!(
            classify("ata2: hard resetting link", Some("/dev/sda")),
            Some((Kind::Reset, None))
        );
        assert_eq!(
            classify(
                "nvme nvme0: controller is down; will reset",
                Some("/dev/nvme0n1")
            ),
            Some((Kind::Reset, None))
        );
        assert_eq!(
            classify("nvme nvme0: I/O 123 timeout, aborting", None),
            Some((Kind::Timeout, None))
        );
        assert_eq!(
            classify("I/O error, dev sda", Some("/dev/sdb1")),
            Some((Kind::Io, None))
        );
        assert_eq!(
            classify("sda: detected capacity change from 123 to 0", None),
            Some((Kind::Disconnect, Some("/dev/sda".into())))
        );
        assert!(classify("usb 2-1: USB disconnect, device number 2", None).is_none());
        assert!(classify("eth0: timeout", None).is_none());
    }
}
