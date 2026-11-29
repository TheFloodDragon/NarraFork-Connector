-- Reference indexes make discovery as well as deletion bounded. All changes
-- are in the same transaction as the authoritative references. Version 1
-- directories rebuild these derived queues once, before serving any reads.
CREATE TABLE garbage_versions(id INTEGER PRIMARY KEY REFERENCES versions(id) ON DELETE CASCADE);
CREATE TABLE garbage_blobs(id INTEGER PRIMARY KEY REFERENCES blobs(id) ON DELETE CASCADE);
CREATE VIEW unreferenced_versions AS SELECT v.id FROM versions v WHERE v.state<>0
 AND NOT EXISTS(SELECT 1 FROM servers WHERE current=v.id)
 AND NOT EXISTS(SELECT 1 FROM pins WHERE version=v.id);
CREATE TRIGGER abandoned AFTER UPDATE OF state ON versions WHEN NEW.state=2 BEGIN
 INSERT OR IGNORE INTO garbage_versions SELECT id FROM unreferenced_versions WHERE id=NEW.id; END;
CREATE TRIGGER switched AFTER UPDATE OF current ON servers WHEN OLD.current IS NOT NEW.current BEGIN
 DELETE FROM garbage_versions WHERE id=NEW.current;
 INSERT OR IGNORE INTO garbage_versions SELECT id FROM unreferenced_versions WHERE id=OLD.current; END;
CREATE TRIGGER closed AFTER DELETE ON pins BEGIN
 INSERT OR IGNORE INTO garbage_versions SELECT id FROM unreferenced_versions WHERE id=OLD.version; END;
CREATE TRIGGER repinned AFTER UPDATE OF version ON pins WHEN OLD.version<>NEW.version BEGIN
 DELETE FROM garbage_versions WHERE id=NEW.version;
 INSERT OR IGNORE INTO garbage_versions SELECT id FROM unreferenced_versions WHERE id=OLD.version; END;
CREATE TRIGGER object_new AFTER INSERT ON blobs BEGIN
 INSERT INTO garbage_blobs VALUES(NEW.id); END;
CREATE TRIGGER linked AFTER INSERT ON entries BEGIN
 DELETE FROM garbage_blobs WHERE id=NEW.blob; END;
CREATE TRIGGER unlinked AFTER DELETE ON entries BEGIN
 INSERT OR IGNORE INTO garbage_blobs SELECT OLD.blob
 WHERE NOT EXISTS(SELECT 1 FROM entries WHERE blob=OLD.blob); END;
INSERT INTO garbage_versions SELECT id FROM unreferenced_versions;
INSERT INTO garbage_blobs SELECT id FROM blobs b
 WHERE NOT EXISTS(SELECT 1 FROM entries e WHERE e.blob=b.id);
PRAGMA user_version=2;
