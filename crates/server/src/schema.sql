CREATE TABLE IF NOT EXISTS sessions(k TEXT PRIMARY KEY,v TEXT NOT NULL,deadline REAL);
CREATE TABLE IF NOT EXISTS admins(id INTEGER PRIMARY KEY CHECK(id=1), hash TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS devices(id TEXT PRIMARY KEY,name TEXT NOT NULL,created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
CREATE TABLE IF NOT EXISTS grants(account TEXT,role TEXT,action TEXT,scope TEXT,PRIMARY KEY(account,role,action,scope));
CREATE TABLE IF NOT EXISTS channels(
  channel_id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
  device_id TEXT NOT NULL REFERENCES devices(id),
  code TEXT NOT NULL,
  name TEXT NOT NULL,
  parent TEXT NOT NULL,
  status TEXT NOT NULL,
  revision INTEGER NOT NULL,
  updated TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  UNIQUE(device_id,code)
);
CREATE TABLE IF NOT EXISTS active_dialogs(
  call_id TEXT PRIMARY KEY,
  channel_id TEXT NOT NULL,
  device_id TEXT NOT NULL,
  channel_code TEXT NOT NULL,
  stream_id TEXT NOT NULL,
  ssrc TEXT NOT NULL,
  rtp_port INTEGER NOT NULL,
  from_header TEXT NOT NULL,
  to_header TEXT NOT NULL,
  remote_target TEXT NOT NULL,
  peer_addr TEXT NOT NULL,
  transport TEXT NOT NULL,
  cseq INTEGER NOT NULL,
  established INTEGER NOT NULL DEFAULT 0,
  updated TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE IF NOT EXISTS applied_changes(name TEXT PRIMARY KEY);
BEGIN IMMEDIATE;
INSERT OR IGNORE INTO grants(account,role,action,scope)
SELECT 'admin','administrator','live:play','*' WHERE EXISTS(SELECT 1 FROM admins)
AND NOT EXISTS(SELECT 1 FROM applied_changes WHERE name='live-v1');
INSERT OR IGNORE INTO applied_changes VALUES('live-v1');
COMMIT;
BEGIN IMMEDIATE;
INSERT OR IGNORE INTO grants(account,role,action,scope)
SELECT 'admin','administrator',action,'*' FROM (SELECT 'ptz:control' AS action UNION ALL SELECT 'sip:configure')
WHERE EXISTS(SELECT 1 FROM admins) AND NOT EXISTS(SELECT 1 FROM applied_changes WHERE name='controls-v1');
INSERT OR IGNORE INTO applied_changes VALUES('controls-v1');
COMMIT;
