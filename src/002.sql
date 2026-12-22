CREATE TABLE issues(
 subject TEXT NOT NULL, kind TEXT NOT NULL, signature TEXT NOT NULL, last_alert INTEGER NOT NULL,
 PRIMARY KEY (subject,kind)
);
CREATE TABLE notifications(
 id INTEGER PRIMARY KEY, at INTEGER NOT NULL, disk INTEGER REFERENCES disks,
 snapshot INTEGER REFERENCES snapshots, body TEXT NOT NULL, delivered_at INTEGER
);
CREATE INDEX pending_messages ON notifications(id) WHERE delivered_at IS NULL;
PRAGMA user_version=2;
