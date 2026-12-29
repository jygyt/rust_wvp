CREATE TABLE IF NOT EXISTS sessions(
  k TEXT PRIMARY KEY,
  v TEXT NOT NULL,
  deadline BIGINT
);
CREATE INDEX IF NOT EXISTS idx_sessions_deadline ON sessions(deadline) WHERE deadline IS NOT NULL;

CREATE TABLE IF NOT EXISTS admins(
  id INTEGER PRIMARY KEY CHECK(id=1),
  hash TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS devices(
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  manufacturer TEXT NOT NULL DEFAULT '',
  model TEXT NOT NULL DEFAULT '',
  firmware TEXT NOT NULL DEFAULT '',
  max_channels INTEGER NOT NULL DEFAULT 0,
  device_status TEXT NOT NULL DEFAULT '',
  device_reason TEXT NOT NULL DEFAULT '',
  rtp_mode TEXT NOT NULL DEFAULT '',
  strict_ssrc INTEGER,
  info_updated TEXT,
  status_updated TEXT,
  source_type TEXT NOT NULL DEFAULT 'gb28181',
  network_zone TEXT NOT NULL DEFAULT 'lan',
  lease_epoch BIGINT NOT NULL DEFAULT 0,
  gb_version TEXT NOT NULL DEFAULT '2016',
  gb35114_enabled INTEGER NOT NULL DEFAULT 0,
  sgcc_b_enabled INTEGER NOT NULL DEFAULT 0,
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS grants(
  account TEXT,
  role TEXT,
  action TEXT,
  scope TEXT,
  PRIMARY KEY(account, role, action, scope)
);

CREATE TABLE IF NOT EXISTS channels(
  channel_id TEXT PRIMARY KEY NOT NULL DEFAULT md5(random()::text || clock_timestamp()::text),
  device_id TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
  code TEXT NOT NULL,
  name TEXT NOT NULL,
  parent TEXT NOT NULL,
  civil_code TEXT NOT NULL DEFAULT '',
  business_group TEXT NOT NULL DEFAULT '',
  source_type TEXT NOT NULL DEFAULT 'gb28181',
  ptz_type INTEGER NOT NULL DEFAULT 0,
  resolution TEXT NOT NULL DEFAULT '',
  ext_2022_json TEXT NOT NULL DEFAULT '{}',
  status TEXT NOT NULL,
  revision INTEGER NOT NULL,
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  UNIQUE(device_id, code)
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
  session_kind TEXT NOT NULL DEFAULT 'live',
  zlm_node TEXT NOT NULL DEFAULT '',
  lease_epoch BIGINT NOT NULL DEFAULT 0,
  stream_gen BIGINT NOT NULL DEFAULT 0,
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS applied_changes(
  name TEXT PRIMARY KEY
);

CREATE TABLE IF NOT EXISTS users(
  username TEXT PRIMARY KEY,
  hash TEXT NOT NULL,
  disabled INTEGER NOT NULL DEFAULT 0,
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS roles(
  name TEXT PRIMARY KEY,
  description TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS user_roles(
  username TEXT NOT NULL,
  role TEXT NOT NULL,
  PRIMARY KEY(username, role)
);

CREATE TABLE IF NOT EXISTS role_permissions(
  role TEXT NOT NULL,
  action TEXT NOT NULL,
  PRIMARY KEY(role, action)
);

CREATE TABLE IF NOT EXISTS role_channel_scopes(
  role TEXT NOT NULL,
  scope TEXT NOT NULL,
  PRIMARY KEY(role, scope)
);

CREATE TABLE IF NOT EXISTS audit_logs(
  id BIGSERIAL PRIMARY KEY,
  actor TEXT NOT NULL,
  action TEXT NOT NULL,
  target TEXT NOT NULL,
  detail TEXT NOT NULL DEFAULT '',
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);
CREATE INDEX IF NOT EXISTS idx_audit_logs_created ON audit_logs(id DESC);

CREATE TABLE IF NOT EXISTS share_tokens(
  id TEXT PRIMARY KEY,
  token TEXT NOT NULL UNIQUE,
  channel_id TEXT NOT NULL REFERENCES channels(channel_id) ON DELETE CASCADE,
  profile TEXT NOT NULL DEFAULT 'main',
  label TEXT NOT NULL DEFAULT '',
  created_by TEXT NOT NULL,
  expires_at BIGINT NOT NULL,
  revoked INTEGER NOT NULL DEFAULT 0,
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS channel_presets(
  channel_id TEXT NOT NULL REFERENCES channels(channel_id) ON DELETE CASCADE,
  preset_id INTEGER NOT NULL,
  name TEXT NOT NULL DEFAULT '',
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  PRIMARY KEY(channel_id, preset_id)
);

CREATE TABLE IF NOT EXISTS download_tasks(
  id TEXT PRIMARY KEY,
  channel_id TEXT NOT NULL REFERENCES channels(channel_id) ON DELETE CASCADE,
  device_id TEXT NOT NULL,
  stream_id TEXT NOT NULL,
  ssrc TEXT NOT NULL,
  start_time TEXT NOT NULL,
  end_time TEXT NOT NULL,
  speed INTEGER NOT NULL DEFAULT 1,
  status TEXT NOT NULL DEFAULT 'starting',
  progress DOUBLE PRECISION NOT NULL DEFAULT 0,
  file_size BIGINT NOT NULL DEFAULT 0,
  created_by TEXT NOT NULL,
  error TEXT NOT NULL DEFAULT '',
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS pending_record_stops(
  node_id TEXT NOT NULL,
  stream_id TEXT NOT NULL,
  PRIMARY KEY(node_id,stream_id)
);
CREATE TABLE IF NOT EXISTS record_plans(
  channel_id TEXT PRIMARY KEY REFERENCES channels(channel_id) ON DELETE CASCADE,
  enabled INTEGER NOT NULL DEFAULT 0,
  profile TEXT NOT NULL DEFAULT 'main',
  window_start TEXT NOT NULL DEFAULT '00:00',
  window_end TEXT NOT NULL DEFAULT '23:59',
  retention_days INTEGER NOT NULL DEFAULT 7,
  max_bytes BIGINT NOT NULL DEFAULT 0,
  recording INTEGER NOT NULL DEFAULT 0,
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS record_stream_bindings(
  node_id TEXT NOT NULL,
  stream_id TEXT NOT NULL,
  channel_id TEXT NOT NULL REFERENCES channels(channel_id) ON DELETE CASCADE,
  expires_at BIGINT NOT NULL,
  PRIMARY KEY(node_id,stream_id)
);
CREATE INDEX IF NOT EXISTS idx_record_binding_expiry ON record_stream_bindings(expires_at);
CREATE TABLE IF NOT EXISTS pending_record_hooks(
  node_id TEXT NOT NULL,
  stream_id TEXT NOT NULL,
  file_name TEXT NOT NULL,
  payload TEXT NOT NULL,
  retry_at BIGINT NOT NULL,
  expires_at BIGINT NOT NULL,
  PRIMARY KEY(node_id,stream_id,file_name)
);
CREATE INDEX IF NOT EXISTS idx_record_hook_retry ON pending_record_hooks(retry_at);
CREATE TABLE IF NOT EXISTS cloud_records(
  id TEXT PRIMARY KEY,
  channel_id TEXT NOT NULL REFERENCES channels(channel_id) ON DELETE CASCADE,
  stream_id TEXT NOT NULL,
  file_name TEXT NOT NULL,
  file_path TEXT NOT NULL,
  file_size BIGINT NOT NULL DEFAULT 0,
  start_time BIGINT NOT NULL,
  duration BIGINT NOT NULL DEFAULT 0,
  storage_kind TEXT NOT NULL DEFAULT 'local',
  object_key TEXT NOT NULL DEFAULT '',
  archive_status TEXT NOT NULL DEFAULT 'local',
  local_copy INTEGER NOT NULL DEFAULT 0,
  storage_id TEXT NOT NULL DEFAULT 'default',
  record_tag TEXT NOT NULL DEFAULT '',
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  UNIQUE(stream_id, file_name)
);
CREATE INDEX IF NOT EXISTS idx_cloud_records_ch_start ON cloud_records(channel_id, start_time DESC);
CREATE INDEX IF NOT EXISTS idx_cloud_records_start_id ON cloud_records(start_time DESC, id DESC);

CREATE TABLE IF NOT EXISTS stream_proxies(
  id TEXT PRIMARY KEY,
  channel_id TEXT NOT NULL UNIQUE REFERENCES channels(channel_id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  stream_id TEXT NOT NULL UNIQUE,
  url TEXT NOT NULL,
  rtp_type INTEGER NOT NULL DEFAULT 0,
  enabled INTEGER NOT NULL DEFAULT 1,
  on_demand INTEGER NOT NULL DEFAULT 0,
  enable_hls INTEGER NOT NULL DEFAULT 1,
  enable_mp4 INTEGER NOT NULL DEFAULT 0,
  gb_code TEXT NOT NULL DEFAULT '',
  network_zone TEXT NOT NULL DEFAULT 'lan',
  zlm_node TEXT NOT NULL DEFAULT '',
  proxy_key TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'idle',
  retry_at BIGINT NOT NULL DEFAULT 0,
  retries INTEGER NOT NULL DEFAULT 0,
  last_error TEXT NOT NULL DEFAULT '',
  last_online BIGINT,
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS push_streams(
  id TEXT PRIMARY KEY,
  channel_id TEXT NOT NULL UNIQUE REFERENCES channels(channel_id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  stream_name TEXT NOT NULL UNIQUE,
  stream_id TEXT NOT NULL UNIQUE,
  publish_key TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  gb_code TEXT NOT NULL DEFAULT '',
  network_zone TEXT NOT NULL DEFAULT 'lan',
  zlm_node TEXT NOT NULL DEFAULT '',
  online INTEGER NOT NULL DEFAULT 0,
  last_publish BIGINT,
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS alarms(
  id TEXT PRIMARY KEY,
  device_id TEXT NOT NULL,
  channel_id TEXT NOT NULL DEFAULT '',
  channel_code TEXT NOT NULL DEFAULT '',
  alarm_time TEXT NOT NULL,
  alarm_epoch BIGINT NOT NULL DEFAULT 0,
  alarm_priority TEXT NOT NULL DEFAULT '1',
  alarm_method TEXT NOT NULL DEFAULT '1',
  alarm_type TEXT NOT NULL DEFAULT '',
  description TEXT NOT NULL DEFAULT '',
  longitude DOUBLE PRECISION,
  latitude DOUBLE PRECISION,
  status TEXT NOT NULL DEFAULT 'pending',
  confirmed_by TEXT NOT NULL DEFAULT '',
  confirmed_at BIGINT,
  snapshot_path TEXT NOT NULL DEFAULT '',
  record_id TEXT NOT NULL DEFAULT '',
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  UNIQUE(device_id, channel_code, alarm_time, alarm_method, alarm_type)
);
CREATE INDEX IF NOT EXISTS idx_alarms_epoch ON alarms(alarm_epoch DESC);

CREATE TABLE IF NOT EXISTS mobile_positions(
  id BIGSERIAL PRIMARY KEY,
  device_id TEXT NOT NULL,
  channel_id TEXT NOT NULL DEFAULT '',
  longitude DOUBLE PRECISION NOT NULL,
  latitude DOUBLE PRECISION NOT NULL,
  gcj_lng DOUBLE PRECISION NOT NULL,
  gcj_lat DOUBLE PRECISION NOT NULL,
  speed DOUBLE PRECISION NOT NULL DEFAULT 0,
  direction DOUBLE PRECISION NOT NULL DEFAULT 0,
  altitude DOUBLE PRECISION NOT NULL DEFAULT 0,
  recorded_at TEXT NOT NULL,
  recorded_epoch BIGINT NOT NULL,
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);
CREATE INDEX IF NOT EXISTS idx_pos_dev_epoch ON mobile_positions(device_id, recorded_epoch DESC);

CREATE TABLE IF NOT EXISTS map_config(
  id INTEGER PRIMARY KEY CHECK(id=1),
  tile_url TEXT NOT NULL DEFAULT '',
  coord_system TEXT NOT NULL DEFAULT 'gcj02',
  center_lng DOUBLE PRECISION NOT NULL DEFAULT 116.397428,
  center_lat DOUBLE PRECISION NOT NULL DEFAULT 39.90923,
  zoom INTEGER NOT NULL DEFAULT 12,
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS media_nodes(
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  url TEXT NOT NULL,
  secret TEXT NOT NULL,
  allow_plain_http INTEGER NOT NULL DEFAULT 0,
  rtp_ip TEXT NOT NULL DEFAULT '',
  rtp_mode TEXT NOT NULL DEFAULT 'udp',
  strict_ssrc INTEGER NOT NULL DEFAULT 1,
  rtp_port_min INTEGER NOT NULL DEFAULT 30000,
  rtp_port_max INTEGER NOT NULL DEFAULT 30500,
  max_streams INTEGER NOT NULL DEFAULT 200,
  weight INTEGER NOT NULL DEFAULT 100,
  network_zone TEXT NOT NULL DEFAULT 'lan',
  play_domain TEXT NOT NULL DEFAULT '',
  webrtc_ice_ip TEXT NOT NULL DEFAULT '',
  hook_base_url TEXT NOT NULL DEFAULT '',
  enabled INTEGER NOT NULL DEFAULT 1,
  maintenance INTEGER NOT NULL DEFAULT 0,
  auto_config INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL DEFAULT 'unknown',
  consecutive_failures INTEGER NOT NULL DEFAULT 0,
  fail_threshold INTEGER NOT NULL DEFAULT 3,
  zlm_node_id TEXT NOT NULL DEFAULT '',
  active_streams INTEGER NOT NULL DEFAULT 0,
  bandwidth_kbps BIGINT NOT NULL DEFAULT 0,
  rtp_ports_used INTEGER NOT NULL DEFAULT 0,
  disk_usage_pct DOUBLE PRECISION NOT NULL DEFAULT 0,
  last_error TEXT NOT NULL DEFAULT '',
  last_seen BIGINT,
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);
CREATE TABLE IF NOT EXISTS pending_proxy_stops(
  node_id TEXT NOT NULL REFERENCES media_nodes(id) ON DELETE CASCADE,
  proxy_key TEXT NOT NULL,
  proxy_id TEXT NOT NULL,
  network_zone TEXT NOT NULL,
  retries INTEGER NOT NULL DEFAULT 0,
  retry_at BIGINT NOT NULL DEFAULT 0,
  PRIMARY KEY(node_id,proxy_key)
);


CREATE TABLE IF NOT EXISTS network_routes(
  id TEXT PRIMARY KEY,
  node_id TEXT NOT NULL REFERENCES media_nodes(id) ON DELETE CASCADE,
  zone TEXT NOT NULL,
  sdp_ip TEXT NOT NULL DEFAULT '',
  play_base_url TEXT NOT NULL DEFAULT '',
  webrtc_ice_ip TEXT NOT NULL DEFAULT '',
  cascade_ip TEXT NOT NULL DEFAULT '',
  UNIQUE(node_id, zone)
);

CREATE TABLE IF NOT EXISTS cascade_platforms(
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  server_id TEXT NOT NULL,
  server_domain TEXT NOT NULL,
  server_ip TEXT NOT NULL,
  server_port INTEGER NOT NULL,
  local_id TEXT NOT NULL,
  local_domain TEXT NOT NULL,
  username TEXT NOT NULL DEFAULT '',
  password TEXT NOT NULL,
  transport TEXT NOT NULL DEFAULT 'UDP',
  expires INTEGER NOT NULL DEFAULT 3600,
  keepalive_interval INTEGER NOT NULL DEFAULT 60,
  charset TEXT NOT NULL DEFAULT 'UTF-8',
  enabled INTEGER NOT NULL DEFAULT 1,
  gatekeeper_mode INTEGER NOT NULL DEFAULT 0,
  gatekeeper_ip TEXT NOT NULL DEFAULT '',
  gatekeeper_port_min INTEGER NOT NULL DEFAULT 31000,
  gatekeeper_port_max INTEGER NOT NULL DEFAULT 31100,
  status TEXT NOT NULL DEFAULT 'offline',
  last_register BIGINT,
  last_keepalive BIGINT,
  last_error TEXT NOT NULL DEFAULT '',
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS cascade_channels(
  id TEXT PRIMARY KEY,
  platform_id TEXT NOT NULL REFERENCES cascade_platforms(id) ON DELETE CASCADE,
  channel_id TEXT NOT NULL REFERENCES channels(channel_id) ON DELETE CASCADE,
  mapped_code TEXT NOT NULL,
  mapped_name TEXT NOT NULL DEFAULT '',
  parent_group TEXT NOT NULL DEFAULT '',
  civil_code TEXT NOT NULL DEFAULT '',
  UNIQUE(platform_id, mapped_code),
  UNIQUE(platform_id, channel_id)
);

CREATE TABLE IF NOT EXISTS s3_config(
  id INTEGER PRIMARY KEY CHECK(id=1),
  enabled INTEGER NOT NULL DEFAULT 0,
  endpoint TEXT NOT NULL DEFAULT '',
  region TEXT NOT NULL DEFAULT 'us-east-1',
  bucket TEXT NOT NULL DEFAULT '',
  access_key TEXT NOT NULL DEFAULT '',
  secret_key TEXT NOT NULL DEFAULT '',
  prefix TEXT NOT NULL DEFAULT 'wvp/',
  path_style INTEGER NOT NULL DEFAULT 1,
  allow_plain_http INTEGER NOT NULL DEFAULT 0,
  delete_local_after_upload INTEGER NOT NULL DEFAULT 0,
  remote_retention_days INTEGER NOT NULL DEFAULT 30,
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS s3_targets(
  id TEXT PRIMARY KEY,
  direct_play INTEGER NOT NULL DEFAULT 0,
  auto_upload_local INTEGER NOT NULL DEFAULT 1,
  enabled INTEGER NOT NULL DEFAULT 0,
  endpoint TEXT NOT NULL DEFAULT '',
  public_endpoint TEXT NOT NULL DEFAULT '',
  region TEXT NOT NULL DEFAULT 'us-east-1',
  bucket TEXT NOT NULL DEFAULT '',
  access_key TEXT NOT NULL DEFAULT '',
  secret_key TEXT NOT NULL DEFAULT '',
  prefix TEXT NOT NULL DEFAULT 'wvp/',
  path_style INTEGER NOT NULL DEFAULT 1,
  allow_plain_http INTEGER NOT NULL DEFAULT 0,
  delete_local_after_upload INTEGER NOT NULL DEFAULT 0,
  remote_retention_days INTEGER NOT NULL DEFAULT 30,
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS s3_routes(
  scope TEXT NOT NULL,
  selector TEXT NOT NULL,
  target TEXT NOT NULL REFERENCES s3_targets(id),
  PRIMARY KEY(scope,selector)
);
CREATE TABLE IF NOT EXISTS s3_upload_jobs(
  record_id TEXT PRIMARY KEY REFERENCES cloud_records(id) ON DELETE CASCADE,
  lease TEXT NOT NULL DEFAULT '',
  object_key TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending',
  attempts INTEGER NOT NULL DEFAULT 0,
  next_retry_at BIGINT NOT NULL DEFAULT 0,
  last_error TEXT NOT NULL DEFAULT '',
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);
CREATE INDEX IF NOT EXISTS idx_s3_upload_jobs_status_retry ON s3_upload_jobs(status, next_retry_at);

CREATE TABLE IF NOT EXISTS jt808_terminals(
  id TEXT PRIMARY KEY,
  phone TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  plate_no TEXT NOT NULL DEFAULT '',
  plate_color INTEGER NOT NULL DEFAULT 0,
  protocol_version TEXT NOT NULL DEFAULT '2019',
  auth_code TEXT NOT NULL DEFAULT '',
  channel_count INTEGER NOT NULL DEFAULT 4,
  gb_device_id TEXT NOT NULL UNIQUE,
  status TEXT NOT NULL DEFAULT 'offline',
  last_seen BIGINT,
  last_lng DOUBLE PRECISION,
  last_lat DOUBLE PRECISION,
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS device_leases(
  device_id TEXT PRIMARY KEY,
  owner_instance TEXT NOT NULL,
  owner_addr TEXT NOT NULL DEFAULT '',
  lease_epoch BIGINT NOT NULL DEFAULT 1,
  stream_gen BIGINT NOT NULL DEFAULT 1,
  expires_at BIGINT NOT NULL,
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS channel_gb2022_configs(
  channel_id TEXT PRIMARY KEY REFERENCES channels(channel_id) ON DELETE CASCADE,
  encode_json TEXT NOT NULL DEFAULT '{}',
  osd_json TEXT NOT NULL DEFAULT '{}',
  mask_json TEXT NOT NULL DEFAULT '{}',
  flip_mode TEXT NOT NULL DEFAULT 'none',
  ptz_pan DOUBLE PRECISION,
  ptz_tilt DOUBLE PRECISION,
  ptz_zoom DOUBLE PRECISION,
  last_snapshot_url TEXT NOT NULL DEFAULT '',
  last_snapshot_at TEXT,
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS device_gb2022_ops(
  device_id TEXT PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
  smart_track_json TEXT NOT NULL DEFAULT '{}',
  sd_cards_json TEXT NOT NULL DEFAULT '[]',
  upgrade_status TEXT NOT NULL DEFAULT 'idle',
  upgrade_version TEXT NOT NULL DEFAULT '',
  upgrade_progress INTEGER NOT NULL DEFAULT 0,
  upgrade_message TEXT NOT NULL DEFAULT '',
  device_record_json TEXT NOT NULL DEFAULT '{}',
  device_alarm_json TEXT NOT NULL DEFAULT '{}',
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS onvif_devices(
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  xaddr TEXT NOT NULL UNIQUE,
  username TEXT NOT NULL DEFAULT '',
  password TEXT NOT NULL DEFAULT '',
  manufacturer TEXT NOT NULL DEFAULT '',
  model TEXT NOT NULL DEFAULT '',
  firmware TEXT NOT NULL DEFAULT '',
  serial_number TEXT NOT NULL DEFAULT '',
  media_xaddr TEXT NOT NULL DEFAULT '',
  ptz_xaddr TEXT NOT NULL DEFAULT '',
  imaging_xaddr TEXT NOT NULL DEFAULT '',
  recording_xaddr TEXT NOT NULL DEFAULT '',
  replay_xaddr TEXT NOT NULL DEFAULT '',
  gb_device_id TEXT NOT NULL UNIQUE,
  network_zone TEXT NOT NULL DEFAULT 'lan',
  status TEXT NOT NULL DEFAULT 'online',
  last_seen BIGINT,
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS onvif_relays(
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  target TEXT NOT NULL UNIQUE,
  network_zone TEXT NOT NULL DEFAULT 'lan',
  note TEXT NOT NULL DEFAULT '',
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS onvif_profiles(
  id TEXT PRIMARY KEY,
  onvif_device_id TEXT NOT NULL REFERENCES onvif_devices(id) ON DELETE CASCADE,
  channel_id TEXT NOT NULL UNIQUE REFERENCES channels(channel_id) ON DELETE CASCADE,
  profile_token TEXT NOT NULL,
  video_source_token TEXT NOT NULL DEFAULT '',
  name TEXT NOT NULL,
  rtsp_uri TEXT NOT NULL DEFAULT '',
  stream_id TEXT NOT NULL UNIQUE,
  width INTEGER NOT NULL DEFAULT 0,
  height INTEGER NOT NULL DEFAULT 0,
  encoding TEXT NOT NULL DEFAULT '',
  UNIQUE(onvif_device_id, profile_token)
);

CREATE TABLE IF NOT EXISTS vendor_gateways(
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  vendor TEXT NOT NULL,
  listen_addr TEXT NOT NULL DEFAULT '',
  ehome_key TEXT NOT NULL DEFAULT '',
  lib_path TEXT NOT NULL DEFAULT '',
  enabled INTEGER NOT NULL DEFAULT 1,
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS vendor_devices(
  id TEXT PRIMARY KEY,
  gateway_id TEXT NOT NULL REFERENCES vendor_gateways(id) ON DELETE CASCADE,
  device_code TEXT NOT NULL,
  name TEXT NOT NULL,
  model TEXT NOT NULL DEFAULT '',
  gb_device_id TEXT NOT NULL UNIQUE,
  status TEXT NOT NULL DEFAULT 'online',
  last_seen BIGINT,
  UNIQUE(gateway_id, device_code)
);

CREATE TABLE IF NOT EXISTS vendor_channels(
  id TEXT PRIMARY KEY,
  vendor_device_id TEXT NOT NULL REFERENCES vendor_devices(id) ON DELETE CASCADE,
  channel_id TEXT NOT NULL UNIQUE REFERENCES channels(channel_id) ON DELETE CASCADE,
  channel_no INTEGER NOT NULL,
  name TEXT NOT NULL,
  stream_id TEXT NOT NULL UNIQUE,
  online INTEGER NOT NULL DEFAULT 1,
  UNIQUE(vendor_device_id, channel_no)
);

CREATE TABLE IF NOT EXISTS gm_certificates(
  id TEXT PRIMARY KEY,
  role TEXT NOT NULL,
  device_id TEXT NOT NULL DEFAULT '',
  subject TEXT NOT NULL,
  issuer TEXT NOT NULL,
  serial TEXT NOT NULL UNIQUE,
  pub_hex TEXT NOT NULL,
  priv_hex TEXT NOT NULL DEFAULT '',
  cert_json TEXT NOT NULL,
  is_ca INTEGER NOT NULL DEFAULT 0,
  not_before BIGINT NOT NULL,
  not_after BIGINT NOT NULL,
  status TEXT NOT NULL DEFAULT 'active',
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS gm_vkek_keys(
  id TEXT PRIMARY KEY,
  device_id TEXT NOT NULL,
  channel_id TEXT NOT NULL,
  key_version INTEGER NOT NULL,
  iv_hex TEXT NOT NULL,
  wrapped_hex TEXT NOT NULL,
  sig_hex TEXT NOT NULL,
  expires_at BIGINT NOT NULL,
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS sgcc_b_resources(
  id TEXT PRIMARY KEY,
  res_code TEXT NOT NULL UNIQUE,
  parent_code TEXT NOT NULL DEFAULT '',
  res_name TEXT NOT NULL,
  res_type TEXT NOT NULL DEFAULT 'IPC',
  status TEXT NOT NULL DEFAULT 'ON',
  device_id TEXT NOT NULL DEFAULT '',
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS ai_settings(
  id INTEGER PRIMARY KEY CHECK(id=1),
  provider TEXT NOT NULL DEFAULT 'local_rule',
  base_url TEXT NOT NULL DEFAULT '',
  model TEXT NOT NULL DEFAULT '',
  api_key TEXT NOT NULL DEFAULT '',
  enabled INTEGER NOT NULL DEFAULT 1,
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
);

CREATE TABLE IF NOT EXISTS ai_proposals(
  id TEXT PRIMARY KEY,
  username TEXT NOT NULL,
  tool_name TEXT NOT NULL,
  target_channel_id TEXT NOT NULL DEFAULT '',
  params_json TEXT NOT NULL DEFAULT '{}',
  summary TEXT NOT NULL,
  impact TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending',
  result_json TEXT NOT NULL DEFAULT '{}',
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  decided_at TEXT
);

CREATE TABLE IF NOT EXISTS wall_presets(
  id TEXT PRIMARY KEY,
  username TEXT NOT NULL,
  name TEXT NOT NULL,
  layout INTEGER NOT NULL DEFAULT 4,
  profile_policy TEXT NOT NULL DEFAULT 'auto',
  proto TEXT NOT NULL DEFAULT 'flv',
  slots_json TEXT NOT NULL DEFAULT '{}',
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  updated TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  UNIQUE(username, name)
);

CREATE TABLE IF NOT EXISTS ops_tasks(
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  title TEXT NOT NULL,
  actor TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'running',
  total INTEGER NOT NULL DEFAULT 0,
  succeeded INTEGER NOT NULL DEFAULT 0,
  failed INTEGER NOT NULL DEFAULT 0,
  detail_json TEXT NOT NULL DEFAULT '[]',
  created TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'),
  finished_at TEXT
);
