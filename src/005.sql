-- Only span observations with the same verified disk AND the same log device.
ALTER TABLE slots ADD COLUMN verified_since INTEGER;
UPDATE slots SET verified_since=(SELECT at FROM snapshots WHERE id=slots.last_snapshot)
 WHERE present AND last_disk IS NOT NULL;
ALTER TABLE disks ADD COLUMN watch_io INTEGER NOT NULL DEFAULT 0;
-- Existing observations may already have been promoted by I/O events.
UPDATE disks SET watch_io=1 WHERE watch AND EXISTS(
  SELECT 1 FROM events WHERE events.disk=disks.id AND kind IN ('Io','Timeout')
);
CREATE INDEX path_disconnects ON events(hint,at) WHERE kind='Disconnect';
CREATE INDEX slot_event_path ON slots(event_path) WHERE present;
PRAGMA user_version=5;
