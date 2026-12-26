use crate::{
    analysis::explain,
    model::{Metric, Metrics, local},
    query::{self, Snapshot},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::Connection;
use std::collections::BTreeSet;

const PAGE: usize = 128;

pub fn list(db: &Connection, disk: i64) -> Result<()> {
    list_rows(db, Some(disk))
}

pub fn unconfirmed(db: &Connection) -> Result<()> {
    list_rows(db, None)
}

fn list_rows(db: &Connection, disk: Option<i64>) -> Result<()> {
    let mut start = None;
    loop {
        let rows = query::history(
            db,
            disk,
            start.unwrap_or_else(|| query::PageStart::through(i64::MAX)),
            PAGE,
        )?;
        if start.is_none() {
            if let Some(disk) = disk {
                let first = rows
                    .first()
                    .with_context(|| format!("盘 {disk} 没有历史快照"))?;
                println!("盘 {disk}  {}", first.reading.identity.label());
            } else if rows.is_empty() {
                println!("暂无待确认记录");
            }
        }
        for s in &rows {
            let path = if disk.is_none() {
                format!("待确认  {} [{}]  ", s.path, s.kind)
            } else {
                String::new()
            };
            println!(
                "#{}  {}  {}  {path}{}  {}  {}  {}  运行 #{}",
                s.id,
                local(s.at),
                s.trigger,
                s.reading.state.label(),
                s.rule,
                s.reading.detail,
                s.reason,
                s.run
            );
        }
        if rows.len() < PAGE {
            break;
        }
        start = rows.last().map(|row| query::PageStart::through(row.id - 1));
    }
    Ok(())
}

/// Without an ID list only scans that reported problems; fetch raw evidence on demand.
pub fn scan(db: &Connection, id: Option<i64>) -> Result<()> {
    if let Some(id) = id {
        let scan = query::scan(db, id)?;
        let exit = scan.exit.map_or_else(|| "未知".into(), |e| e.to_string());
        println!(
            "运行 #{id}  {}  {}  exit={exit}  超时={}  {}",
            local(scan.run.at),
            scan.run.trigger,
            scan.timeout,
            scan.run.problem
        );
        println!("stderr\n{}\nstdout\n{}", scan.stderr, scan.stdout);
    } else {
        let mut start = None;
        loop {
            let rows = query::scans(
                db,
                start.unwrap_or_else(|| query::PageStart::through(i64::MAX)),
                PAGE,
            )?;
            if start.is_none() && rows.is_empty() {
                println!("暂无扫描异常")
            }
            for r in &rows {
                println!(
                    "运行 #{}  {}  {}  {}",
                    r.id,
                    local(r.at),
                    r.trigger,
                    r.problem
                );
            }
            if rows.len() < PAGE {
                break;
            }
            start = rows.last().map(|row| query::PageStart::through(row.id - 1));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Difference {
    pub key: String,
    pub unit: String,
    pub old: String,
    pub new: String,
    pub delta: String,
    pub reason: String,
    pub(crate) old_abnormal: bool,
    pub(crate) new_abnormal: bool,
    pub(crate) interrupted: bool,
}

impl Difference {
    // The abnormal-only filter includes both endpoints and interruptions
    // of error counters. A gap is not evidence of new errors.
    fn abnormal(&self) -> bool {
        self.old_abnormal
            || self.new_abnormal
            || (self.interrupted && crate::analysis::cumulative(&self.key))
    }
}

impl std::fmt::Display for Difference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}\t{}\t{}\t{}\t{}\t{}",
            self.key, self.unit, self.old, self.new, self.delta, self.reason
        )
    }
}

#[derive(Debug, Clone)]
pub struct Comparison {
    pub from: Snapshot,
    pub to: Snapshot,
    pub rows: Vec<Difference>,
    pub show_warnings: bool,
}

fn pair(db: &Connection, disk: i64, from: Option<i64>, to: Option<i64>) -> Result<[Snapshot; 2]> {
    let ids = match (from, to) {
        (None, None) => query::PageStart::through(i64::MAX).latest_pair(db, disk)?,
        (Some(a), Some(b)) if a != b => [a, b],
        (Some(_), Some(_)) => bail!("请选择两次不同的快照"),
        _ => bail!("--from 和 --to 需同时指定"),
    };
    let get = |id| -> Result<Snapshot> {
        let s = query::snapshot(db, id)?;
        ensure!(
            s.disk == Some(disk),
            "快照 #{id} 不属于盘 {disk}，禁止跨盘比较"
        );
        Ok(s)
    };
    Ok([get(ids[0])?, get(ids[1])?])
}

fn differences(
    old: &Metrics,
    new: &Metrics,
    changed_only: bool,
    chronological: bool,
) -> Vec<Difference> {
    let keys: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    let value = |m: Option<&Metric>| m.map_or_else(|| "未知".into(), |m| m.value.to_string());
    let mut rows = Vec::new();
    for key in keys {
        let (a, b) = (old.get(key), new.get(key));
        let comparable = a.zip(b).filter(|(x, y)| x.unit == y.unit);
        if changed_only && comparable.is_some_and(|(x, y)| x.value == y.value) {
            continue;
        }
        let unit = match (a, b) {
            (Some(x), Some(y)) if x.unit != y.unit => format!("{} → {}", x.unit, y.unit),
            _ => a.or(b).unwrap().unit.clone(),
        };
        let (why, abnormal) = explain(
            key,
            comparable.filter(|_| chronological).map(|(x, _)| x),
            new,
        );
        let old_abnormal = explain(key, None, old).1;
        let reason = match (a, b) {
            (_, None) => "新快照缺少该字段".into(),
            (None, _) => format!("旧快照缺少该字段  {why}"),
            _ if comparable.is_none() => format!("单位或含义变化，无法计算差值  {why}"),
            _ if !chronological => "非正序，仅显示差值，不判断趋势".into(),
            _ => why,
        };
        let delta = comparable
            .filter(|_| !key.starts_with("ata_raw_"))
            .and_then(|(x, y)| y.value.checked_sub(x.value))
            .map_or_else(|| "未知".into(), |n| format!("{n:+}"));
        rows.push(Difference {
            key: key.clone(),
            unit,
            old: value(a),
            new: value(b),
            delta,
            reason,
            old_abnormal,
            new_abnormal: abnormal,
            interrupted: chronological
                && crate::analysis::counter(key)
                && comparable.is_some_and(|(x, y)| y.value < x.value),
        });
    }
    rows
}

// Stream only normalized samples. Subtracting two counters is arithmetically
// possible across a reset, but the result cannot be labelled as new errors.
fn check_continuity(
    db: &Connection,
    a: &Snapshot,
    b: &Snapshot,
    rows: &mut [Difference],
) -> Result<()> {
    if a.id >= b.id - 1 || a.at >= b.at || !a.valid || !b.valid {
        return Ok(());
    }
    let mut counters: Vec<_> = rows
        .iter_mut()
        .filter_map(|row| {
            if !crate::analysis::counter(&row.key) {
                return None;
            }
            let first = a.reading.metrics.get(&row.key)?;
            let last = b.reading.metrics.get(&row.key)?;
            (first.unit == last.unit).then_some((row, first.value))
        })
        .collect();
    if counters.is_empty() {
        return Ok(());
    }
    let mut stmt = db.prepare(
        "SELECT at,valid,reading FROM snapshots WHERE disk=? AND id>? AND id<=? ORDER BY id",
    )?;
    let mut samples = stmt.query(rusqlite::params![a.disk, a.id, b.id])?;
    let mut previous = a.at;
    while let Some(sample) = samples.next()? {
        let at: i64 = sample.get(0)?;
        let valid: bool = sample.get(1)?;
        let reading: crate::model::Reading = serde_json::from_str(&sample.get::<_, String>(2)?)?;
        let interrupted = !valid || !reading.valid();
        counters.retain_mut(|(row, value)| {
            let (reason, gap) = match reading.metrics.get(&row.key) {
                _ if at <= previous => ("时间未前进", false),
                _ if interrupted => ("采集无效", true),
                None => ("字段缺失", true),
                Some(m) if m.unit != row.unit => ("单位变化", false),
                Some(m) if m.value < *value => ("计数器回落或重置", false),
                Some(_) if reading.coverage_gap => ("同路径有待确认超时，存在采集覆盖缺口", true),
                Some(m) => {
                    *value = m.value;
                    return true;
                }
            };
            row.interrupted = true;
            row.reason = if gap
                && a.reading.metrics[&row.key].value < b.reading.metrics[&row.key].value
                && let Some(note) = crate::analysis::interrupted_growth(&row.key, reason)
            {
                note
            } else {
                format!("区间内{reason}，差值仅为首尾相减，无法确定期间增量")
            };
            false
        });
        if counters.is_empty() {
            break;
        }
        previous = at;
    }
    Ok(())
}

pub fn compare(
    db: &Connection,
    disk: i64,
    from: Option<i64>,
    to: Option<i64>,
    changed_only: bool,
    abnormal_only: bool,
) -> Result<Comparison> {
    ensure!(!(changed_only && abnormal_only), "请选择一种对比视图");
    query::consistent(db, |tx| {
        let [a, b] = pair(tx, disk, from, to)?;
        let unknown = Metrics::new();
        let mut rows = differences(
            if a.valid && a.reading.valid() {
                &a.reading.metrics
            } else {
                &unknown
            },
            if b.valid && b.reading.valid() {
                &b.reading.metrics
            } else {
                &unknown
            },
            changed_only,
            a.at < b.at && a.id < b.id,
        );
        check_continuity(tx, &a, &b, &mut rows)?;
        if abnormal_only {
            rows.retain(Difference::abnormal);
        }
        Ok(Comparison {
            show_warnings: !changed_only || a.reading.warnings != b.reading.warnings,
            from: a,
            to: b,
            rows,
        })
    })
}

pub fn diff(
    db: &Connection,
    disk: i64,
    from: Option<i64>,
    to: Option<i64>,
    changed_only: bool,
    abnormal_only: bool,
) -> Result<()> {
    let Comparison {
        from: a,
        to: b,
        rows,
        show_warnings,
    } = compare(db, disk, from, to, changed_only, abnormal_only)?;
    println!(
        "盘 {disk}  #{} {} {} → #{} {} {}",
        a.id,
        local(a.at),
        a.reading.state.label(),
        b.id,
        local(b.at),
        b.reading.state.label()
    );
    if a.at >= b.at || a.id > b.id {
        println!("时间相同或顺序倒置，差值仅按所选顺序展示");
    }
    for s in [&a, &b] {
        if !s.reading.detail.is_empty() {
            println!("#{} 采集详情  {}", s.id, s.reading.detail);
        }
        if show_warnings && !s.reading.warnings.is_empty() {
            println!("#{} 健康警告  {}", s.id, s.reading.warnings.join(" / "));
        }
    }
    println!("字段\t单位\t旧值\t新值\t差值\t原因");
    for row in rows {
        println!("{row}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Reading;
    use rusqlite::params;

    #[test]
    fn latest_valid_pair_skips_failures_and_rejects_foreign_ids() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("001.sql"))?;
        db.execute("INSERT INTO runs VALUES (1,0,'manual','','')", [])?;
        db.execute(
            "INSERT INTO disks(id,identity,due) VALUES(1,'{}',0),(2,'{}',0)",
            [],
        )?;
        for (disk, valid) in [(1, true), (1, false), (1, true), (2, true), (1, false)] {
            db.execute(
                "INSERT INTO snapshots(run,disk,at,path,kind,raw,stderr,exit,reading,valid,rule,reason)
                 VALUES(1,?,0,'x','','','',0,?,?,'v1','')",
                params![disk, serde_json::to_string(&Reading::default())?, valid],
            )?;
        }
        assert_eq!(pair(&db, 1, None, None)?.map(|s| s.id), [1, 3]);
        assert_eq!(pair(&db, 1, Some(2), Some(5))?.map(|s| s.id), [2, 5]);
        assert!(pair(&db, 2, None, None).is_err());
        assert!(pair(&db, 1, Some(1), Some(4)).is_err());
        assert!(pair(&db, 1, Some(3), None).is_err());
        Ok(())
    }

    #[test]
    fn comparison_keeps_recovery_counter_growth_and_resets_distinct() {
        let compare = |key: &str, old, new| {
            let sample = |value| {
                Metrics::from([(
                    key.to_owned(),
                    Metric {
                        value,
                        unit: "count".into(),
                    },
                )])
            };
            differences(&sample(old), &sample(new), false, true)
                .pop()
                .unwrap()
        };
        let recovered = compare("health_passed", 0, 1);
        assert!(recovered.old_abnormal && !recovered.new_abnormal && recovered.abnormal());
        let growth = compare("media_errors", 1, 4);
        assert!(growth.new_abnormal && !growth.interrupted && growth.abnormal());
        let reset = compare("media_errors", 8, 4);
        assert!(reset.interrupted && reset.abnormal());
        let background = compare("power_on_hours", 8, 4);
        assert!(background.interrupted && !background.abnormal());
        assert!(!compare("power_on_hours", 1, 4).abnormal());
    }

    #[test]
    fn fields_are_joined_without_filling_gaps_or_mixing_units() {
        let metric = |value, unit: &str| Metric {
            value,
            unit: unit.into(),
        };
        let old = Metrics::from([
            ("health_passed".into(), metric(1, "bool")),
            ("temperature".into(), metric(25, "°C")),
            ("data_units_written".into(), metric(1, "B")),
            ("media_errors".into(), metric(1, "count")),
        ]);
        let new = Metrics::from([
            ("health_passed".into(), metric(1, "bool")),
            ("power_on_hours".into(), metric(20, "h")),
            ("data_units_written".into(), metric(1, "512000 B")),
            ("media_errors".into(), metric(4, "count")),
        ]);
        assert_eq!(differences(&old, &new, false, true).len(), 5);
        let changed = differences(&old, &new, true, true);
        assert_eq!(changed.len(), 4);
        assert!(changed[0].to_string().contains("B → 512000 B\t1\t1\t未知"));
        assert!(
            changed[1]
                .to_string()
                .contains("media_errors\tcount\t1\t4\t+3")
        );
        assert!(changed[2].to_string().contains("未知\t20\t未知"));
        assert!(changed[3].to_string().contains("25\t未知\t未知"));
        let abnormal: Vec<_> = differences(&old, &new, false, true)
            .into_iter()
            .filter(Difference::abnormal)
            .collect();
        assert!(
            abnormal
                .iter()
                .any(|line| line.key.starts_with("media_errors"))
        );
        assert!(
            !abnormal
                .iter()
                .any(|line| line.key.starts_with("health_passed"))
        );
    }
}
