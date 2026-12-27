//! One committed outbox batch, with no hardware scan and no write access.
use super::Level;
use crate::{model::local, query};
use anyhow::{Result, ensure};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reminder {
    pub subject: String,
    pub at: String,
    pub message: String,
    pub level: Level,
}

fn ids(list: &str) -> Result<Vec<i64>> {
    let mut ids = Vec::new();
    for part in list.split(',') {
        ensure!(
            ids.len() < 20 && part.bytes().all(|b| b.is_ascii_digit()),
            "无效的提醒批次"
        );
        let id = part.parse::<i64>()?;
        ensure!(id > 0 && !ids.contains(&id), "无效的提醒编号");
        ids.push(id);
    }
    Ok(ids)
}

pub fn read(dir: &Path, list: &str) -> Result<Vec<Reminder>> {
    ensure!(dir.is_absolute(), "提醒需要绝对数据目录");
    let ids = ids(list)?;
    let db = query::open(dir, false)?;
    // Delivery can be acknowledged just after this read. Match the requested
    // IDs regardless of delivery state; don't select the next pending batch.
    query::consistent(&db, |db| {
        let mut statement =
            db.prepare("SELECT at,disk,snapshot,body FROM notifications WHERE id=?")?;
        ids.into_iter()
            .map(|id| {
                let (at, disk, snapshot, body) = statement.query_row([id], |r| {
                    Ok((
                        local(r.get(0)?),
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?;
                ensure!(!body.trim().is_empty(), "提醒内容为空");
                let subject = match (disk, snapshot) {
                    (Some(d), _) => format!("盘 {d}"),
                    (None, Some(_)) => "身份待确认".to_string(),
                    _ => "本机检查".to_string(),
                };
                // Legacy notifications store the device, timestamp, reason and
                // advice in a single line. Keep unknown formats intact.
                let message = body.strip_prefix(&format!("{subject}  ")).unwrap_or(&body);
                let message = message.replacen(&at, "", 1).trim().to_owned();
                let level = if message.contains("无新增异常且无持续警告，恢复每 ")
                    && message.ends_with("分钟检查，保留历史并继续关注")
                {
                    Level::Good
                } else if message.contains("归属更正，补读到断开记录") {
                    Level::Warning
                } else {
                    Level::Error
                };
                Ok(Reminder {
                    subject,
                    at,
                    message,
                    level,
                })
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_positive_unique_outbox_ids() {
        for invalid in ["", "0", "-1", "+1", "1,01", "2,", "3, 1", "1 OR 1", "警告"] {
            assert!(ids(invalid).is_err(), "{invalid}");
        }
        let large = (1..=21)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert!(ids(&large).is_err());
        assert!(read(Path::new("."), "1").is_err());
    }

    #[test]
    fn reminders_are_a_read_only_batch_and_include_already_delivered_rows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("diskdelta.sqlite");
        let db = crate::db::open(&path)?;
        db.execute_batch("INSERT INTO notifications(id,at,body,delivered_at) VALUES
          (1,1,'请检查设备',NULL),
          (2,2,'连续 3 次有效检查无新增异常且无持续警告，恢复每 360 分钟检查，保留历史并继续关注',10)")?;
        drop(db);
        let before = std::fs::read(&path)?;
        let entries = read(dir.path(), "2,1")?;
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].level, Level::Good);
        assert_eq!(entries[1].level, Level::Error);
        assert_eq!(entries[1].message, "请检查设备");
        assert!(read(dir.path(), "1,22").is_err());
        assert_eq!(before, std::fs::read(&path)?);
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }
}
