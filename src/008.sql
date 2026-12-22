-- Rebuild persistent identifier conflicts in Rust using the original readings.
-- Like disk_events(disk, at), each index ends with the event rowid as tie-breaker.
CREATE INDEX event_time ON events(at);
CREATE INDEX corrected_disk_events ON events(original_disk, at) WHERE original_disk IS NOT NULL;
PRAGMA user_version=8;
