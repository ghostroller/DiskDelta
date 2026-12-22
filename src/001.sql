CREATE TABLE runs(
 id INTEGER PRIMARY KEY, at INTEGER NOT NULL, trigger TEXT NOT NULL,
 scan TEXT NOT NULL, problem TEXT NOT NULL
);
CREATE TABLE disks(
 id INTEGER PRIMARY KEY, identity TEXT NOT NULL,
 due INTEGER NOT NULL, watch INTEGER NOT NULL DEFAULT 0, stable INTEGER NOT NULL DEFAULT 0
);
-- A slot is a routing hint only. Its last known disk cannot establish identity.
CREATE TABLE slots(
 path TEXT NOT NULL, kind TEXT NOT NULL, present INTEGER NOT NULL, last_disk INTEGER REFERENCES disks,
 retry_at INTEGER, last_snapshot INTEGER REFERENCES snapshots,
 PRIMARY KEY(path,kind)
);
CREATE TABLE snapshots(
 id INTEGER PRIMARY KEY, run INTEGER NOT NULL REFERENCES runs,
 disk INTEGER REFERENCES disks, at INTEGER NOT NULL, path TEXT NOT NULL, kind TEXT NOT NULL,
 raw TEXT NOT NULL, stderr TEXT NOT NULL, exit INTEGER NOT NULL,
 reading TEXT NOT NULL, valid INTEGER NOT NULL, rule TEXT NOT NULL, reason TEXT NOT NULL
);
CREATE INDEX disk_history ON snapshots(disk, id DESC);
CREATE INDEX run_history ON snapshots(run);
PRAGMA user_version=1;
