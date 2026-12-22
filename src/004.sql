ALTER TABLE runs ADD COLUMN log_gap TEXT NOT NULL DEFAULT '';
CREATE TABLE log_cursor(source TEXT PRIMARY KEY, token TEXT NOT NULL);
CREATE TABLE events(
 id INTEGER PRIMARY KEY, source TEXT NOT NULL, event_key TEXT NOT NULL, at INTEGER NOT NULL,
 kind TEXT NOT NULL, hint TEXT, serial TEXT, summary TEXT NOT NULL,
 disk INTEGER REFERENCES disks, run INTEGER NOT NULL REFERENCES runs,
 UNIQUE(source,event_key)
);
CREATE INDEX disk_events ON events(disk,at);
CREATE INDEX event_run ON events(run);
PRAGMA user_version=4;
ALTER TABLE slots ADD COLUMN event_path TEXT;
CREATE INDEX unassigned_events ON events(hint,at) WHERE disk IS NULL;
