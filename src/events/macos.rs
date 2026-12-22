use super::{Batch, Event, Kind};
use crate::process;
use anyhow::{Result, ensure};
use chrono::DateTime;
use serde_json::Value;
use std::process::Command;

const FILTER: &str = r#"process == "kernel" AND
(eventMessage CONTAINS[c] "disk" OR eventMessage CONTAINS[c] "nvme" OR eventMessage CONTAINS[c] "ahci" OR eventMessage CONTAINS[c] "scsi") AND
(eventMessage CONTAINS[c] "i/o error" OR eventMessage CONTAINS[c] "io error" OR eventMessage CONTAINS[c] "timed out" OR eventMessage CONTAINS[c] "timeout" OR eventMessage CONTAINS[c] "reset" OR eventMessage CONTAINS[c] "disconnect" OR eventMessage CONTAINS[c] "removed" OR eventMessage CONTAINS[c] "not responding")"#;

fn window(last: i64, now: i64) -> (i64, i64) {
    // Unified Log provides no persistent seek token. Overlap the time boundary
    // to catch late writers, deduplicate by boot and monotonic event identifiers.
    let start = if last > now {
        now - 1800
    } else {
        last.max(now - 604800) - 2
    };
    // Bound expensive log scans. A backlog advances one hour per check.
    (start, now.min(start + 3602))
}

pub(super) fn read(cursor: Option<&str>, now: i64) -> Result<Batch> {
    read_with(cursor, now, process::capture)
}

fn read_with(
    cursor: Option<&str>,
    now: i64,
    mut invoke: impl FnMut(&mut Command, u64) -> Result<process::Output>,
) -> Result<Batch> {
    let parsed = cursor.and_then(|s| s.parse::<i64>().ok());
    let last = parsed.unwrap_or(now - 1800);
    let (start, initial_end) = window(last, now);
    let mut end = initial_end;
    let began = std::time::Instant::now();
    let mut remaining = 30;
    let mut batch = loop {
        let output = invoke(
            Command::new("/usr/bin/log").args([
                "show",
                "--style",
                "ndjson",
                "--loss",
                "--start",
                &format!("@{start}"),
                "--end",
                &format!("@{end}"),
                "--predicate",
                FILTER,
            ]),
            remaining,
        )?;
        ensure!(!output.timeout, "Unified Log 查询超时 (30 秒)");
        ensure!(
            output.exit == 0,
            "Unified Log 查询失败 {} {}",
            output.exit,
            output.stderr.trim().chars().take(256).collect::<String>()
        );
        if output.truncated {
            // Retry one smaller window within the same time budget. A partial
            // response may suggest a split point but must never move the cursor.
            ensure!(
                end - start > 3 && end == initial_end,
                "Unified Log 单批超过 8 MiB，保留上次游标"
            );
            remaining = std::time::Duration::from_secs(30)
                .saturating_sub(began.elapsed())
                .as_secs();
            ensure!(remaining > 0, "Unified Log 查询超时 (30 秒)");
            end = output
                .stdout
                .rsplit('\n')
                .skip(1)
                .take(32)
                .find_map(|line| timestamp(&serde_json::from_str::<Value>(line).ok()?))
                .filter(|t| *t > start + 2 && *t < end)
                .unwrap_or(start + ((end - start) / 8).max(3));
            continue;
        }
        let mut batch = parse(&output.stdout)?;
        if !output.stderr.trim().is_empty() {
            batch
                .gaps
                .push(output.stderr.trim().chars().take(256).collect());
        }
        break batch;
    };
    if last > now || last < now - 604800 {
        batch.gaps.push("时间倒退或超过 7 天查询范围".into());
    }
    if cursor.is_some() && parsed.is_none() {
        batch
            .gaps
            .push("Unified Log 游标无效，仅回查最近 30 分钟".into());
    }
    if end < now {
        batch.gaps.push("日志积压，已分段读取，下次继续".into());
    }
    batch.cursor = end.to_string();
    Ok(batch)
}

fn timestamp(v: &Value) -> Option<i64> {
    DateTime::parse_from_str(v["timestamp"].as_str()?, "%Y-%m-%d %H:%M:%S%.f%z")
        .ok()
        .map(|t| t.timestamp())
}

#[test]
fn three_days_offline_catch_up_with_bounded_overlapping_pages() -> Result<()> {
    let mut cursor = 1_800_000_000;
    let mut now = cursor + 72 * 3600;
    for _ in 0..144 {
        let end = now.min(cursor + 3600);
        let batch = read_with(Some(&cursor.to_string()), now, |cmd, seconds| {
            assert_eq!(seconds, 30);
            let args = cmd
                .get_args()
                .map(|a| a.to_str().unwrap())
                .collect::<Vec<_>>();
            assert!(
                args.windows(2)
                    .any(|pair| pair == ["--start", &format!("@{}", cursor - 2)])
            );
            assert!(
                args.windows(2)
                    .any(|pair| pair == ["--end", &format!("@{end}")])
            );
            Ok(process::Output {
                stdout: r#"{"finished":1}"#.into(),
                ..Default::default()
            })
        })?;
        assert_eq!(batch.cursor, end.to_string());
        assert_eq!(batch.gaps.is_empty(), end == now);
        if now == end {
            return Ok(());
        }
        cursor = end;
        now += 1800;
    }
    panic!("did not catch up");
}

#[test]
fn oversized_unified_page_retries_a_shorter_complete_window() -> Result<()> {
    let mut calls = 0;
    let batch = read_with(Some("2"), 9000, |cmd, seconds| {
        calls += 1;
        let has = |arg: &str| cmd.get_args().any(|a| a == arg);
        assert!(has("@0") && seconds <= 30);
        if calls == 1 {
            assert!(has("@3602"));
            return Ok(process::Output {
                stdout: "{\"timestamp\":\"1970-01-01 00:10:00.100000+0000\"}\n{\"partial".into(),
                truncated: true,
                ..Default::default()
            });
        }
        assert!(has("@600"));
        let complete = r#"{"timestamp":"1970-01-01 00:05:00.000000+0000","eventMessage":"disk1 timeout","bootUUID":"b","machTimestamp":1}
{"finished":1}"#;
        Ok(process::Output {
            stdout: complete.into(),
            ..Default::default()
        })
    })?;
    assert_eq!(calls, 2);
    assert_eq!(batch.cursor, "600");
    assert_eq!(batch.events[0].at, 300);
    assert!(batch.gaps.iter().any(|s| s.contains("积压")));
    Ok(())
}

#[test]
fn no_cursor_advance_on_incomplete_or_twice_oversized_pages() {
    for truncated in [false, true] {
        let mut calls = 0;
        let result = read_with(Some("100"), 8_000, |_, _| {
            calls += 1;
            Ok(process::Output {
                stdout: "{}".into(),
                truncated,
                ..Default::default()
            })
        });
        assert!(result.is_err());
        assert_eq!(calls, if truncated { 2 } else { 1 });
    }
}

fn device(text: &str) -> Option<String> {
    let mut names = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter_map(|s| {
            let mut pieces = s
                .strip_prefix("disk")
                .or_else(|| s.strip_prefix("rdisk"))?
                .split('s');
            let number = pieces.next()?;
            if number.is_empty()
                || !number.bytes().all(|b| b.is_ascii_digit())
                || !pieces.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            {
                return None;
            }
            Some(format!("/dev/disk{number}"))
        });
    let first = names.next()?;
    names.all(|s| s == first).then_some(first)
}

fn parse(raw: &str) -> Result<Batch> {
    let mut batch = Batch::default();
    let mut finished = false;
    for line in raw.lines().filter(|s| !s.trim().is_empty()) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            batch.gaps.push("Unified Log 存在损坏的记录".into());
            continue;
        };
        if v["finished"] == 1 || v["finished"] == true {
            finished = true;
            continue;
        }
        if v["eventType"] == "lossEvent" {
            batch.gaps.push("系统报告日志丢失".into());
            continue;
        }
        let Some(text) = v["eventMessage"].as_str() else {
            batch.gaps.push("缺少日志正文".into());
            continue;
        };
        let lower = text.to_lowercase();
        let tokens = || lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        let kind = if tokens().any(|t| matches!(t, "reset" | "resetting" | "resets")) {
            Kind::Reset
        } else if lower.contains("timed out")
            || lower.contains("not responding")
            || (tokens().any(|t| t == "timeout")
                && ![
                    "timeout=",
                    "timeout =",
                    "timeout set",
                    "set timeout",
                    "timeout value",
                    "timeout is",
                ]
                .iter()
                .any(|s| lower.contains(s)))
        {
            Kind::Timeout
        } else if lower.contains("i/o error") || lower.contains("io error") {
            Kind::Io
        } else if lower.contains("disconnect") || lower.contains("removed") {
            Kind::Disconnect
        } else {
            continue;
        };
        let Some(at) = timestamp(&v) else {
            batch.gaps.push("缺少可解析时间".into());
            continue;
        };
        let (Some(boot), Some(mach)) = (
            v["bootUUID"].as_str().filter(|s| !s.is_empty()),
            v["machTimestamp"].as_u64(),
        ) else {
            batch.gaps.push("缺少日志标识".into());
            continue;
        };
        let hint =
            if kind == Kind::Reset || lower.contains("controller") || lower.contains("<private>") {
                None
            } else {
                device(&lower)
            };
        if lower.contains("<private>") {
            batch.gaps.push("日志字段被系统隐藏".into());
        }
        batch.events.push(Event {
            at,
            key: format!("{boot}/{mach}/{}/{}", v["threadID"], v["traceID"]),
            source: "Unified Log/kernel".into(),
            kind,
            hint,
            serial: None,
            summary: text.chars().take(240).collect(),
        });
    }
    ensure!(finished, "Unified Log 返回不完整，保留上次游标");
    Ok(batch)
}

#[test]
fn raw_disk_boundaries_and_redacted_or_controller_messages() {
    let rows = [
        "disk1 preset timeout=15",
        "I/O error on /dev/rdisk2s3",
        "NVMe controller timeout on disk4",
        "<private> I/O error disk5",
    ];
    let mut log = String::from("invalid line\n");
    for (i, text) in rows.iter().enumerate() {
        log.push_str(
            &serde_json::json!({"timestamp":"2026-12-22 09:15:09.412702-0800",
            "eventMessage":text,"machTimestamp":i,"bootUUID":"uuid"})
            .to_string(),
        );
        log.push('\n');
    }
    log.push_str(r#"{"finished":true}"#);
    let batch = parse(&log).unwrap();
    assert_eq!(batch.events.len(), 3);
    assert_eq!(batch.events[0].hint.as_deref(), Some("/dev/disk2"));
    assert!(batch.events[1..].iter().all(|e| e.hint.is_none()));
    assert_eq!(batch.gaps.len(), 2);
    assert_eq!(device("rdisk2s2 disk20"), None);
}

#[test]
fn unified_log_boundaries_and_storage_clues() {
    let data = r#"{"timestamp":"2026-12-22 08:00:00.123456+0800","eventMessage":"disk10s1: I/O error","bootUUID":"abc","machTimestamp":10}
{"timestamp":"2026-12-22 00:00:00.123456+0000","eventMessage":"NVMe reset disk0","bootUUID":"abc","machTimestamp":20}
{"eventType":"lossEvent"}
{"eventMessage":"disk0 timeout"}
{"count":4,"finished":1}"#;
    let b = parse(data).unwrap();
    assert_eq!(b.events.len(), 2);
    assert_eq!(b.events[0].at, b.events[1].at);
    assert_eq!(b.events[0].hint.as_deref(), Some("/dev/disk10"));
    assert!(b.events[1].hint.is_none());
    assert_eq!(b.gaps.len(), 2);
    assert_eq!(device("disk2 disk21"), None);
    assert!(parse("{}").is_err());
}
