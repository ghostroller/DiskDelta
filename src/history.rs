use crate::{
    analysis::explain,
    model::{Metric, Metrics, Reading, local},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeSet;

pub fn list(db: &Connection, disk: i64) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT s.id,s.at,r.trigger,s.reading,s.rule,s.reason,s.run
         FROM snapshots s JOIN runs r ON s.run=r.id
         WHERE s.disk=? ORDER BY s.id DESC",
    )?;
    let mut rows = stmt.query([disk])?;
    let mut found = false;
    while let Some(row) = rows.next()? {
        let reading: Reading = serde_json::from_str(&row.get::<_, String>(3)?)?;
        if !found {
            println!("盘 {disk}  {}", reading.identity.label());
            found = true;
        }
        println!(
            "#{}  {}  {}  {}  {}  {}  {}  运行 #{}",
            row.get::<_, i64>(0)?,
            local(row.get(1)?),
            row.get::<_, String>(2)?,
            reading.state.label(),
            row.get::<_, String>(4)?,
            reading.detail,
            row.get::<_, String>(5)?,
            row.get::<_, i64>(6)?,
        );
    }
    ensure!(found, "盘 {disk} 没有历史快照");
    Ok(())
}

struct Snapshot {
    id: i64,
    at: i64,
    reading: Reading,
}

fn pair(db: &Connection, disk: i64, from: Option<i64>, to: Option<i64>) -> Result<[Snapshot; 2]> {
    let ids = match (from, to) {
        (None, None) => {
            // Insertion order remains reliable even when the system clock moves backwards.
            let mut stmt = db.prepare(
                "SELECT id FROM snapshots WHERE disk=? AND valid=1 ORDER BY id DESC LIMIT 2",
            )?;
            let mut rows = stmt.query([disk])?;
            let mut next_id = || -> Result<i64> {
                Ok(rows.next()?.context("该盘不足两次有效快照")?.get(0)?)
            };
            let newest = next_id()?;
            [next_id()?, newest]
        }
        (Some(a), Some(b)) if a != b => [a, b],
        (Some(_), Some(_)) => bail!("请选择两次不同的快照"),
        _ => bail!("--from 和 --to 需同时指定"),
    };
    let get = |id| -> Result<Snapshot> {
        let (at, json): (i64, String) = db
            .query_row(
                "SELECT at,reading FROM snapshots WHERE disk=? AND id=?",
                params![disk, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .with_context(|| format!("快照 #{id} 不存在或不属于盘 {disk}，禁止跨盘比较"))?;
        Ok(Snapshot {
            id,
            at,
            reading: serde_json::from_str(&json)?,
        })
    };
    Ok([get(ids[0])?, get(ids[1])?])
}

fn differences(
    old: &Metrics,
    new: &Metrics,
    changed_only: bool,
    abnormal_only: bool,
    chronological: bool,
) -> Vec<String> {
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
        if abnormal_only && !abnormal && !old_abnormal {
            continue;
        }
        let delta = comparable
            .filter(|_| !key.starts_with("ata_raw_"))
            .and_then(|(x, y)| y.value.checked_sub(x.value))
            .map_or_else(|| "未知".into(), |n| format!("{n:+}"));
        rows.push(format!(
            "{key}\t{unit}\t{}\t{}\t{delta}\t{reason}",
            value(a),
            value(b)
        ));
    }
    rows
}

pub fn diff(
    db: &Connection,
    disk: i64,
    from: Option<i64>,
    to: Option<i64>,
    changed_only: bool,
    abnormal_only: bool,
) -> Result<()> {
    ensure!(!(changed_only && abnormal_only), "请选择一种对比视图");
    let [a, b] = pair(db, disk, from, to)?;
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
        if !s.reading.warnings.is_empty()
            && (!changed_only || a.reading.warnings != b.reading.warnings)
        {
            println!("#{} 健康警告  {}", s.id, s.reading.warnings.join(" / "));
        }
    }
    println!("字段\t单位\t旧值\t新值\t差值\t原因");
    let unknown = Metrics::new();
    for row in differences(
        if a.reading.valid() {
            &a.reading.metrics
        } else {
            &unknown
        },
        if b.reading.valid() {
            &b.reading.metrics
        } else {
            &unknown
        },
        changed_only,
        abnormal_only,
        a.at < b.at && a.id < b.id,
    ) {
        println!("{row}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(differences(&old, &new, false, false, true).len(), 5);
        let changed = differences(&old, &new, true, false, true);
        assert_eq!(changed.len(), 4);
        assert!(changed[0].contains("B → 512000 B\t1\t1\t未知"));
        assert!(changed[1].contains("media_errors\tcount\t1\t4\t+3"));
        assert!(changed[2].contains("未知\t20\t未知"));
        assert!(changed[3].contains("25\t未知\t未知"));
        let abnormal = differences(&old, &new, false, true, true);
        assert!(abnormal.iter().any(|line| line.starts_with("media_errors")));
        assert!(
            !abnormal
                .iter()
                .any(|line| line.starts_with("health_passed"))
        );
    }
}
