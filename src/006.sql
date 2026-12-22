ALTER TABLE runs ADD COLUMN scan_stderr TEXT NOT NULL DEFAULT '';
ALTER TABLE runs ADD COLUMN scan_exit INTEGER;
ALTER TABLE runs ADD COLUMN scan_timeout INTEGER NOT NULL DEFAULT 0;
CREATE INDEX disk_notifications ON notifications(disk,id DESC);
CREATE INDEX log_gaps ON runs(id DESC) WHERE log_gap<>'';

-- Record the observations that justified a path-only match. A later log
-- page can invalidate that match without overwriting the original judgment.
ALTER TABLE events ADD COLUMN path_from INTEGER;
ALTER TABLE events ADD COLUMN path_to INTEGER;
ALTER TABLE events ADD COLUMN assigned_run INTEGER REFERENCES runs;
ALTER TABLE events ADD COLUMN original_disk INTEGER REFERENCES disks;
ALTER TABLE events ADD COLUMN corrected_run INTEGER REFERENCES runs;
ALTER TABLE events ADD COLUMN correction TEXT NOT NULL DEFAULT '';
CREATE INDEX snapshot_disk_time ON snapshots(disk,at);
CREATE INDEX matched_paths ON events(hint,path_to) WHERE disk IS NOT NULL AND serial IS NULL;
UPDATE events SET assigned_run=run WHERE disk IS NOT NULL;
UPDATE events SET
 path_from=(SELECT max(at) FROM snapshots WHERE disk=events.disk AND at <= events.at),
 path_to=(SELECT min(at) FROM snapshots WHERE disk=events.disk AND at >= events.at)
WHERE disk IS NOT NULL AND serial IS NULL AND kind IN ('Io','Timeout');

-- A SMART reason can keep a disk under observation independently of I/O.
ALTER TABLE disks ADD COLUMN watch_smart INTEGER NOT NULL DEFAULT 0;
ALTER TABLE disks ADD COLUMN io_since_run INTEGER REFERENCES runs;
UPDATE disks SET watch_smart=1 WHERE watch AND (NOT watch_io OR watch_fields <> '{}');
PRAGMA user_version=6;
