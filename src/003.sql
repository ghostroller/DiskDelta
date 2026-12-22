ALTER TABLE disks ADD COLUMN watch_fields TEXT NOT NULL DEFAULT '{}';
PRAGMA user_version=3;
