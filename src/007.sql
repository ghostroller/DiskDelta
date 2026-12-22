ALTER TABLE runs ADD COLUMN log_at INTEGER;
CREATE TABLE identity_conflicts(key TEXT PRIMARY KEY, serial TEXT);
-- A timestamp inside a clock rollback cannot identify a unique path owner.
CREATE TABLE clock_gaps(first_at INTEGER NOT NULL, last_at INTEGER NOT NULL);
INSERT INTO clock_gaps
SELECT at,previous FROM (SELECT at,lag(at) OVER (ORDER BY id) AS previous FROM runs)
 WHERE at<previous;

-- Each interval is backed by two observations of the same disk at this
-- log device. A delayed page may concern an interval that has already closed.
CREATE TABLE event_intervals(
 hint TEXT NOT NULL, path_from INTEGER NOT NULL, path_to INTEGER NOT NULL,
 disk INTEGER NOT NULL REFERENCES disks,
 PRIMARY KEY(hint,path_to)
) WITHOUT ROWID;

-- Pre-v7 snapshots did not store device aliases. Only the current, verified
-- span of a slot has a known alias. Never guess across a replacement.
INSERT OR IGNORE INTO event_intervals(hint,path_from,path_to,disk)
SELECT hint,previous,at,disk FROM (
 SELECT s.event_path AS hint,n.disk,n.at,
        lag(n.at) OVER (PARTITION BY s.path,s.kind ORDER BY n.id) AS previous
 FROM slots s JOIN snapshots n ON n.disk=s.last_disk AND n.path=s.path AND n.kind=s.kind
 WHERE s.present AND s.event_path IS NOT NULL AND n.at>=s.verified_since
   AND n.id<=s.last_snapshot AND 1=(SELECT count(*) FROM slots other
     WHERE other.present AND other.event_path=s.event_path)
) WHERE previous<at;
-- In v7 the lower bound is the latest proof, not the oldest uninterrupted one.
UPDATE slots SET verified_since=(SELECT at FROM snapshots WHERE id=slots.last_snapshot)
 WHERE present AND last_disk IS NOT NULL AND verified_since IS NOT NULL;
PRAGMA user_version=7;
