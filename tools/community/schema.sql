-- Community launcher configs. Apply with: npx wrangler d1 execute winmac-community --remote --file schema.sql
CREATE TABLE IF NOT EXISTS configs (
  id         TEXT PRIMARY KEY,
  name       TEXT NOT NULL,
  author     TEXT NOT NULL DEFAULT '',
  note       TEXT NOT NULL DEFAULT '',
  chip       TEXT,              -- "M5 Pro"; NULL means any Mac
  family     INTEGER,           -- Apple GPU family: M1 = 7, M2 = 8, M3/M4 = 9, M5 = 10
  ram_gb     INTEGER,           -- NULL means any amount
  macos      TEXT,
  fps        REAL,              -- the uploader's own measurement, optional
  switches   TEXT NOT NULL,     -- JSON object, keys sorted
  owner      TEXT NOT NULL,     -- SHA-256 of the uploader's install id
  ip         TEXT NOT NULL,     -- HMAC of the uploader's address
  created_at INTEGER NOT NULL,
  prefers    INTEGER NOT NULL DEFAULT 0,
  reports    INTEGER NOT NULL DEFAULT 0,
  hidden     INTEGER NOT NULL DEFAULT 0,
  verified   INTEGER NOT NULL DEFAULT 0  -- tested by the maintainer
);
CREATE INDEX IF NOT EXISTS configs_preferred ON configs (hidden, prefers DESC, created_at DESC);
CREATE INDEX IF NOT EXISTS configs_new ON configs (hidden, created_at DESC);
CREATE INDEX IF NOT EXISTS configs_owner ON configs (owner, created_at);

CREATE TABLE IF NOT EXISTS prefers (
  config_id  TEXT NOT NULL,
  owner      TEXT NOT NULL,
  ip         TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (config_id, owner)
);
CREATE INDEX IF NOT EXISTS prefers_ip ON prefers (config_id, ip);

CREATE TABLE IF NOT EXISTS reports (
  config_id  TEXT NOT NULL,
  owner      TEXT NOT NULL,
  ip         TEXT NOT NULL,
  reason     TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  PRIMARY KEY (config_id, owner)
);
