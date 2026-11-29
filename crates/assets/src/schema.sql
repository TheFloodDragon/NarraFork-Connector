CREATE TABLE servers (
  id TEXT PRIMARY KEY, mount TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1,
  rebuild INTEGER NOT NULL DEFAULT 0, current INTEGER REFERENCES versions(id)
);
CREATE TABLE versions (
  id INTEGER PRIMARY KEY AUTOINCREMENT, server TEXT NOT NULL REFERENCES servers(id),
  encoding TEXT NOT NULL, nonce TEXT NOT NULL,
  state INTEGER NOT NULL DEFAULT 0 CHECK(state IN (0,1,2)), fingerprint TEXT
);
CREATE UNIQUE INDEX one_staging ON versions(server) WHERE state=0;
CREATE INDEX server_versions ON versions(server);
CREATE INDEX current_versions ON servers(current);
CREATE INDEX gc_versions ON versions(state,id);
CREATE TABLE pins (
  server TEXT NOT NULL REFERENCES servers(id), pane TEXT NOT NULL,
  version INTEGER NOT NULL REFERENCES versions(id), token TEXT NOT NULL,
  PRIMARY KEY(server,pane)
);
CREATE INDEX pinned_versions ON pins(version);
CREATE TABLE blobs (
  id INTEGER PRIMARY KEY, scope TEXT NOT NULL, digest TEXT NOT NULL,
  size INTEGER NOT NULL CHECK(size>=0), bytes BLOB NOT NULL,
  UNIQUE(scope,digest), CHECK(size=length(bytes))
);
CREATE TABLE entries (
  version INTEGER NOT NULL REFERENCES versions(id), url TEXT NOT NULL,
  blob INTEGER NOT NULL REFERENCES blobs(id), size INTEGER NOT NULL,
  meta TEXT NOT NULL, deps TEXT NOT NULL, PRIMARY KEY(version,url)
);
CREATE INDEX entries_by_blob ON entries(blob);
PRAGMA user_version=1;
