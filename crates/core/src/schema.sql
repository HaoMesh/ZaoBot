-- ZaoBot 开发阶段基线 schema。
-- 每次改表直接改这里；版本不一致的旧库在启动时删除重建，不保留迁移链。

CREATE TABLE users (
    id                     INTEGER PRIMARY KEY AUTOINCREMENT,
    username               TEXT    NOT NULL UNIQUE,
    password_hash          TEXT    NOT NULL,
    created_at             INTEGER NOT NULL,
    last_login_at          INTEGER,
    must_change_password   INTEGER NOT NULL DEFAULT 1,
    totp_secret_enc        TEXT,
    totp_enabled           INTEGER NOT NULL DEFAULT 0,
    totp_recovery_hashes   TEXT
);

CREATE TABLE sessions (
    token_hash   TEXT    PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at   INTEGER NOT NULL,
    expires_at   INTEGER NOT NULL,
    ip           TEXT,
    user_agent   TEXT,
    last_seen_at INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_sessions_user ON sessions(user_id);
CREATE INDEX idx_sessions_exp  ON sessions(expires_at);

CREATE TABLE audit_log (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    ts       INTEGER NOT NULL,
    user_id  INTEGER,
    username TEXT,
    ip       TEXT,
    action   TEXT    NOT NULL,
    detail   TEXT
);
CREATE INDEX idx_audit_ts ON audit_log(ts DESC);

CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE providers (
    id             TEXT    PRIMARY KEY,
    name           TEXT    NOT NULL,
    protocol       TEXT    NOT NULL,
    base_url       TEXT    NOT NULL,
    api_key_enc    BLOB    NOT NULL,
    model          TEXT    NOT NULL,
    temperature    REAL    NOT NULL DEFAULT 0.2,
    max_tokens     INTEGER,
    timeout_secs   INTEGER NOT NULL DEFAULT 120,
    extra_body     TEXT    NOT NULL DEFAULT '{}',
    extra_headers  TEXT    NOT NULL DEFAULT '[]',
    proxy          TEXT,
    supports_tools INTEGER,
    is_default     INTEGER NOT NULL DEFAULT 0,
    created_at     INTEGER NOT NULL
);

-- ---------------------------------------------------------------- playbooks

CREATE TABLE playbook_runs (
    id            TEXT    PRIMARY KEY,
    playbook_id   TEXT    NOT NULL,
    playbook_name TEXT    NOT NULL,
    status        TEXT    NOT NULL,
    dry_run       INTEGER NOT NULL DEFAULT 0,
    trigger       TEXT    NOT NULL DEFAULT 'manual',
    started_at    INTEGER NOT NULL,
    finished_at   INTEGER,
    username      TEXT    NOT NULL,
    params        TEXT    NOT NULL DEFAULT '{}',
    report        TEXT    NOT NULL DEFAULT '[]',
    acked_at      INTEGER,
    bot_id        TEXT    REFERENCES bot_profiles(id) ON DELETE RESTRICT
);
CREATE INDEX idx_runs_started  ON playbook_runs(started_at DESC);
CREATE INDEX idx_runs_playbook ON playbook_runs(playbook_id, started_at DESC);
CREATE INDEX idx_runs_status   ON playbook_runs(status);
CREATE INDEX idx_runs_bot      ON playbook_runs(bot_id);

CREATE TABLE custom_playbooks (
    id         TEXT    PRIMARY KEY,
    yaml       TEXT    NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE playbook_drafts (
    id            TEXT    PRIMARY KEY,
    playbook_id   TEXT    NOT NULL,
    playbook_name TEXT    NOT NULL,
    title         TEXT    NOT NULL,
    reason        TEXT    NOT NULL DEFAULT '',
    params        TEXT    NOT NULL DEFAULT '{}',
    dry_report    TEXT    NOT NULL DEFAULT '[]',
    status        TEXT    NOT NULL,
    created_by    TEXT    NOT NULL,
    created_at    INTEGER NOT NULL,
    decided_at    INTEGER,
    decided_by    TEXT,
    run_id        TEXT,
    bot_id        TEXT    REFERENCES bot_profiles(id) ON DELETE CASCADE
);
CREATE INDEX idx_drafts_status ON playbook_drafts(status, created_at DESC);
CREATE INDEX idx_drafts_bot    ON playbook_drafts(bot_id);

CREATE TABLE playbook_schedules (
    id          TEXT    PRIMARY KEY,
    playbook_id TEXT    NOT NULL,
    params      TEXT    NOT NULL DEFAULT '{}',
    cron        TEXT    NOT NULL,
    enabled     INTEGER NOT NULL DEFAULT 1,
    next_run_at INTEGER NOT NULL,
    last_run_at INTEGER,
    last_status TEXT,
    created_by  TEXT    NOT NULL,
    created_at  INTEGER NOT NULL
);
CREATE INDEX idx_sched_due ON playbook_schedules(enabled, next_run_at);

CREATE TABLE managed_resources (
    id         TEXT    PRIMARY KEY,
    kind       TEXT    NOT NULL,
    key        TEXT    NOT NULL DEFAULT 'default',
    paths      TEXT    NOT NULL DEFAULT '[]',
    meta       TEXT    NOT NULL DEFAULT '{}',
    created_by TEXT    NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX idx_managed_kind ON managed_resources(kind, key);

-- ---------------------------------------------------------------- monitoring

CREATE TABLE metrics (
    ts         INTEGER PRIMARY KEY,
    cpu        REAL    NOT NULL,
    mem_used   INTEGER NOT NULL,
    mem_total  INTEGER NOT NULL,
    swap_used  INTEGER NOT NULL,
    swap_total INTEGER NOT NULL,
    load1      REAL    NOT NULL,
    load5      REAL    NOT NULL,
    load15     REAL    NOT NULL,
    disk_used  INTEGER NOT NULL,
    disk_total INTEGER NOT NULL,
    net_rx     INTEGER NOT NULL DEFAULT 0,
    net_tx     INTEGER NOT NULL DEFAULT 0,
    disk_read  INTEGER NOT NULL DEFAULT 0,
    disk_write INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_metrics_ts ON metrics(ts);

CREATE TABLE host_snapshots (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    ts      INTEGER NOT NULL,
    kind    TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX idx_host_snapshots ON host_snapshots(kind, ts);

CREATE TABLE alert_rules (
    id               TEXT    PRIMARY KEY,
    name             TEXT    NOT NULL,
    metric           TEXT    NOT NULL,
    op               TEXT    NOT NULL,
    threshold        REAL    NOT NULL,
    duration_min     INTEGER NOT NULL,
    aggregate        TEXT    NOT NULL,
    channel          TEXT    NOT NULL,
    target_enc       TEXT,
    enabled          INTEGER NOT NULL DEFAULT 1,
    state            TEXT    NOT NULL DEFAULT 'ok',
    pending_since    INTEGER,
    firing_since     INTEGER,
    last_notified_at INTEGER,
    last_resolved_at INTEGER,
    created_at       INTEGER NOT NULL
);
CREATE INDEX idx_alert_rules_enabled ON alert_rules(enabled);

CREATE TABLE alert_events (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    ts        INTEGER NOT NULL,
    rule_id   TEXT    NOT NULL,
    rule_name TEXT    NOT NULL,
    kind      TEXT    NOT NULL,
    value     REAL,
    detail    TEXT
);
CREATE INDEX idx_alert_events_ts ON alert_events(ts);

-- ---------------------------------------------------------------- agent / bot

CREATE TABLE bot_profiles (
    id                      TEXT PRIMARY KEY,
    user_id         INTEGER NOT NULL UNIQUE,
    name                    TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 80),
    avatar                  TEXT CHECK (avatar IS NULL OR length(avatar) <= 16),
    instructions            TEXT NOT NULL DEFAULT '' CHECK (length(instructions) <= 4000),
    provider_id             TEXT REFERENCES providers(id) ON DELETE RESTRICT,
    can_propose             INTEGER NOT NULL DEFAULT 1 CHECK (can_propose IN (0,1)),
    can_execute_low_risk    INTEGER NOT NULL DEFAULT 0 CHECK (can_execute_low_risk IN (0,1)),
    can_execute_dangerous   INTEGER NOT NULL DEFAULT 0 CHECK (can_execute_dangerous IN (0,1)),
    max_steps               INTEGER,
    max_history_messages    INTEGER,
    max_tool_result_chars   INTEGER,
    created_at              INTEGER NOT NULL,
    updated_at              INTEGER NOT NULL
);
CREATE INDEX idx_bot_profiles_user ON bot_profiles(user_id);

CREATE TABLE agent_sessions (
    id          TEXT PRIMARY KEY,
    user_id     INTEGER NOT NULL,
    bot_id      TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE CASCADE,
    title       TEXT NOT NULL,
    provider_id TEXT,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);
CREATE INDEX idx_agent_sessions_user ON agent_sessions(user_id, updated_at DESC);
CREATE INDEX idx_agent_sessions_bot  ON agent_sessions(bot_id);

CREATE TABLE agent_messages (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
    seq        INTEGER NOT NULL,
    role       TEXT NOT NULL CHECK (role IN ('user', 'assistant')),
    content    TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(session_id, seq)
);
CREATE INDEX idx_agent_messages_session ON agent_messages(session_id, seq);

CREATE TABLE bot_memories (
    id                TEXT PRIMARY KEY,
    bot_id            TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE CASCADE,
    title             TEXT NOT NULL CHECK (length(title) BETWEEN 1 AND 120),
    content           TEXT NOT NULL CHECK (length(content) <= 2000),
    source_session_id TEXT REFERENCES agent_sessions(id) ON DELETE SET NULL,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL
);
CREATE INDEX idx_bot_memories_bot ON bot_memories(bot_id);

CREATE TABLE knowledge_documents (
    id         TEXT PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title      TEXT NOT NULL CHECK (length(title) BETWEEN 1 AND 120),
    content    TEXT NOT NULL CHECK (length(content) <= 5000),
    enabled    INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0,1)),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_knowledge_documents_user ON knowledge_documents(user_id);

CREATE TABLE bot_presets (
    id           TEXT PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 80),
    instructions TEXT NOT NULL CHECK (length(instructions) <= 4000),
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
);
CREATE INDEX idx_bot_presets_user ON bot_presets(user_id);

CREATE TABLE bot_routines (
    id                   TEXT PRIMARY KEY,
    bot_id               TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE CASCADE,
    name                 TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 120),
    instructions         TEXT NOT NULL CHECK (length(instructions) <= 4000),
    task_type            TEXT NOT NULL CHECK (task_type IN ('host_inspect','site_backup','db_dump')),
    params               TEXT NOT NULL DEFAULT '{}',
    schedule             TEXT CHECK (schedule IS NULL OR length(schedule) <= 128),
    enabled              INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0,1)),
    next_run_at          INTEGER,
    last_run_at          INTEGER,
    last_status          TEXT CHECK (last_status IS NULL OR last_status IN ('queued','running','ok','failed','skipped','interrupted')),
    config_revision      INTEGER NOT NULL DEFAULT 1 CHECK (config_revision >= 1),
    schedule_timezone    TEXT CHECK (schedule_timezone IS NULL OR length(schedule_timezone) <= 128),
    policy_snapshot_json TEXT NOT NULL DEFAULT '{}' CHECK (length(policy_snapshot_json) <= 16384),
    notify_enabled       INTEGER NOT NULL DEFAULT 0 CHECK (notify_enabled IN (0,1)),
    notify_webhook_enc   TEXT CHECK (notify_webhook_enc IS NULL OR length(notify_webhook_enc) <= 32768),
    notify_on_success    INTEGER NOT NULL DEFAULT 1 CHECK (notify_on_success IN (0,1)),
    notify_on_failure    INTEGER NOT NULL DEFAULT 1 CHECK (notify_on_failure IN (0,1)),
    notify_on_skipped    INTEGER NOT NULL DEFAULT 0 CHECK (notify_on_skipped IN (0,1)),
    created_at           INTEGER NOT NULL,
    updated_at           INTEGER NOT NULL
);
CREATE INDEX idx_bot_routines_bot ON bot_routines(bot_id);
CREATE INDEX idx_bot_routines_due ON bot_routines(enabled, next_run_at)
    WHERE enabled = 1 AND next_run_at IS NOT NULL;

CREATE TABLE bot_routine_runs (
    id                    TEXT PRIMARY KEY,
    routine_id            TEXT NOT NULL,
    bot_id                TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE RESTRICT,
    scheduled_at          INTEGER NOT NULL,
    started_at            INTEGER,
    finished_at           INTEGER,
    routine_name          TEXT NOT NULL CHECK (length(routine_name) BETWEEN 1 AND 120),
    task_type             TEXT NOT NULL CHECK (task_type IN ('host_inspect','site_backup','db_dump')),
    config_revision       INTEGER NOT NULL CHECK (config_revision >= 1),
    policy_revision       INTEGER NOT NULL CHECK (policy_revision >= 1),
    execution_status      TEXT NOT NULL CHECK (execution_status IN ('queued','running','ok','failed','skipped','interrupted')),
    execution_kind        TEXT NOT NULL CHECK (execution_kind IN ('schedule','manual')),
    delivery_status       TEXT NOT NULL DEFAULT 'not_requested' CHECK (delivery_status IN ('not_requested','pending','sent','failed')),
    delivery_error        TEXT CHECK (delivery_error IS NULL OR length(delivery_error) <= 300),
    delivery_attempted_at INTEGER CHECK (delivery_attempted_at IS NULL OR delivery_attempted_at > 0),
    error_code            TEXT CHECK (error_code IS NULL OR length(error_code) <= 64),
    report_json           TEXT NOT NULL DEFAULT '{}' CHECK (length(report_json) <= 16384),
    playbook_run_id       TEXT,
    created_at            INTEGER NOT NULL,
    updated_at            INTEGER NOT NULL,
    CHECK (scheduled_at > 0),
    CHECK (started_at IS NULL OR started_at > 0),
    CHECK (finished_at IS NULL OR finished_at > 0),
    CHECK (started_at IS NULL OR finished_at IS NULL OR finished_at >= started_at),
    CHECK (
        (execution_status IN ('queued','skipped')
            AND started_at IS NULL AND finished_at IS NULL)
        OR (execution_status = 'running'
            AND started_at IS NOT NULL AND finished_at IS NULL)
        OR (execution_status IN ('ok','failed','interrupted')
            AND started_at IS NOT NULL AND finished_at IS NOT NULL
            AND finished_at >= started_at)
    )
);
CREATE UNIQUE INDEX idx_bot_routine_runs_occurrence
    ON bot_routine_runs(routine_id, scheduled_at, execution_kind);
CREATE INDEX idx_bot_routine_runs_bot_time
    ON bot_routine_runs(bot_id, scheduled_at DESC, id DESC);
CREATE INDEX idx_bot_routine_runs_routine_time
    ON bot_routine_runs(routine_id, scheduled_at DESC, id DESC);
CREATE INDEX idx_bot_routine_runs_active
    ON bot_routine_runs(execution_status, routine_id)
    WHERE execution_status IN ('queued','running');

-- ---------------------------------------------------------------- integrations

CREATE TABLE mcp_connectors (
    id              TEXT PRIMARY KEY,
    user_id         INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name            TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 60),
    endpoint        TEXT NOT NULL CHECK(length(endpoint) <= 300),
    auth_mode       TEXT NOT NULL DEFAULT 'none' CHECK(auth_mode IN ('none','bearer','header')),
    credential_enc  BLOB,
    enabled         INTEGER NOT NULL DEFAULT 0 CHECK(enabled IN (0,1)),
    status          TEXT NOT NULL DEFAULT 'untested' CHECK(status IN ('connected','error','untested')),
    last_error      TEXT,
    last_checked_at INTEGER,
    owner_kind      TEXT NOT NULL DEFAULT 'manual' CHECK(owner_kind IN ('manual','computer')),
    owner_ref       TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
CREATE INDEX idx_mcp_connectors_user ON mcp_connectors(user_id);

CREATE TABLE mcp_connector_tools (
    connector_id TEXT NOT NULL REFERENCES mcp_connectors(id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    description  TEXT NOT NULL DEFAULT '',
    input_schema TEXT NOT NULL DEFAULT '{}',
    read_only    INTEGER,
    allowed      INTEGER NOT NULL DEFAULT 0 CHECK(allowed IN (0,1)),
    discovered_at INTEGER NOT NULL,
    PRIMARY KEY (connector_id, name)
);

CREATE TABLE bot_connector_grants (
    bot_id       TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE CASCADE,
    connector_id TEXT NOT NULL REFERENCES mcp_connectors(id) ON DELETE CASCADE,
    tool_name    TEXT NOT NULL DEFAULT '*',
    enabled      INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0,1)),
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (bot_id, connector_id, tool_name)
);
CREATE INDEX idx_bot_connector_grants_connector ON bot_connector_grants(connector_id);

CREATE TABLE computers (
    id              TEXT PRIMARY KEY,
    owner_user_id   INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    bot_id          TEXT REFERENCES bot_profiles(id) ON DELETE CASCADE,
    session_id      TEXT REFERENCES agent_sessions(id) ON DELETE CASCADE,
    name            TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 60),
    runtime         TEXT NOT NULL DEFAULT 'process' CHECK(runtime IN ('process','podman')),
    status          TEXT NOT NULL DEFAULT 'stopped'
        CHECK(status IN ('stopped','starting','running','stopping','error')),
    display         TEXT,
    mcp_port        INTEGER,
    vnc_port        INTEGER,
    rfb_port        INTEGER,
    connector_id    TEXT REFERENCES mcp_connectors(id) ON DELETE SET NULL,
    allowed_hosts   TEXT NOT NULL DEFAULT '',
    memory_mb       INTEGER,
    cpus            REAL,
    vnc_password_enc   BLOB,
    last_started_at INTEGER,
    last_active_at  INTEGER,
    last_error      TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
CREATE INDEX idx_computers_owner     ON computers(owner_user_id);
CREATE INDEX idx_computers_connector ON computers(connector_id);
CREATE UNIQUE INDEX idx_computers_session ON computers(session_id)
    WHERE session_id IS NOT NULL;

-- ---------------------------------------------------------------- first-party clients

CREATE TABLE client_devices (
    id                     TEXT PRIMARY KEY,
    user_id                INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name                   TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 80),
    platform               TEXT NOT NULL CHECK(platform IN ('desktop','mobile')),
    client_version         TEXT NOT NULL,
    install_id             TEXT NOT NULL,
    public_key             BLOB NOT NULL CHECK(length(public_key)=32),
    public_key_fingerprint TEXT NOT NULL,
    scopes_json            TEXT NOT NULL DEFAULT '["bot.chat"]',
    status                 TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','active','revoked')),
    created_at             INTEGER NOT NULL,
    approved_at            INTEGER NOT NULL,
    last_seen_at           INTEGER,
    revoked_at             INTEGER,
    revoked_by_user_id     INTEGER REFERENCES users(id) ON DELETE SET NULL,
    revoke_reason          TEXT,
    CHECK(status != 'revoked' OR revoked_at IS NOT NULL),
    UNIQUE(user_id, install_id)
);
CREATE INDEX idx_client_devices_user ON client_devices(user_id,status,created_at);

CREATE TABLE client_pairings (
    id                            TEXT PRIMARY KEY,
    user_id                       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name                          TEXT NOT NULL,
    code_hash                     TEXT NOT NULL,
    claim_secret_hash             TEXT,
    claim_attempts                INTEGER NOT NULL DEFAULT 0 CHECK(claim_attempts BETWEEN 0 AND 5),
    exchange_attempts             INTEGER NOT NULL DEFAULT 0 CHECK(exchange_attempts BETWEEN 0 AND 5),
    status                        TEXT NOT NULL CHECK(status IN ('pending','claimed','approved','rejected','expired','consumed')),
    device_id                     TEXT REFERENCES client_devices(id) ON DELETE SET NULL,
    public_key                    BLOB,
    device_name                   TEXT,
    platform                      TEXT,
    client_version                TEXT,
    install_id                    TEXT,
    exchange_challenge_hash       TEXT,
    exchange_challenge_expires_at INTEGER,
    created_at                    INTEGER NOT NULL,
    expires_at                    INTEGER NOT NULL,
    approved_at                   INTEGER,
    approved_by_user_id           INTEGER REFERENCES users(id) ON DELETE SET NULL,
    consumed_at                   INTEGER,
    CHECK(status IN ('pending','rejected','expired') OR claim_secret_hash IS NOT NULL),
    CHECK(status NOT IN ('approved','consumed') OR exchange_challenge_hash IS NOT NULL),
    UNIQUE(code_hash)
);
CREATE INDEX idx_client_pairings_user ON client_pairings(user_id,created_at);

CREATE TABLE client_device_tokens (
    id                   TEXT PRIMARY KEY,
    device_id            TEXT NOT NULL REFERENCES client_devices(id) ON DELETE CASCADE,
    user_id              INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind                 TEXT NOT NULL CHECK(kind IN ('access','refresh')),
    token_hash           TEXT NOT NULL UNIQUE,
    family_id            TEXT NOT NULL,
    generation           INTEGER NOT NULL CHECK(generation>=0),
    scopes_json          TEXT NOT NULL,
    issued_at            INTEGER NOT NULL,
    expires_at           INTEGER NOT NULL,
    used_at              INTEGER,
    replaced_by_token_id TEXT REFERENCES client_device_tokens(id) ON DELETE SET NULL,
    revoked_at           INTEGER,
    revoke_reason        TEXT,
    CHECK(kind='access' OR used_at IS NULL OR revoked_at IS NOT NULL)
);
CREATE INDEX idx_client_device_tokens_device ON client_device_tokens(device_id,kind,expires_at);
CREATE INDEX idx_client_device_tokens_family ON client_device_tokens(family_id,generation);

CREATE TABLE client_session_creations (
    user_id             INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    bot_id              TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE CASCADE,
    idempotency_key     TEXT NOT NULL,
    request_fingerprint TEXT NOT NULL,
    session_id          TEXT NOT NULL UNIQUE REFERENCES agent_sessions(id) ON DELETE CASCADE,
    message_id          TEXT NOT NULL,
    run_id              TEXT NOT NULL,
    created_at          INTEGER NOT NULL,
    PRIMARY KEY(user_id,bot_id,idempotency_key)
);

CREATE TABLE client_runs (
    id                  TEXT PRIMARY KEY,
    user_id             INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    bot_id              TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE RESTRICT,
    session_id          TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
    message_id          TEXT NOT NULL,
    device_id           TEXT REFERENCES client_devices(id) ON DELETE SET NULL,
    kind                TEXT NOT NULL CHECK(kind IN ('agent')),
    status              TEXT NOT NULL CHECK(status IN ('queued','running','cancel_requested','completed','failed','cancelled','interrupted')),
    permission          TEXT NOT NULL,
    idempotency_key     TEXT NOT NULL,
    request_fingerprint TEXT NOT NULL,
    client_message_id   TEXT NOT NULL,
    cancel_requested_at INTEGER,
    cancel_reason       TEXT,
    queued_at           INTEGER NOT NULL,
    started_at          INTEGER,
    finished_at         INTEGER,
    heartbeat_at        INTEGER,
    recovery_reason     TEXT,
    error_code          TEXT,
    error_public        TEXT,
    delta_gap_at        INTEGER,
    delta_gap_reason    TEXT,
    event_count         INTEGER NOT NULL DEFAULT 0,
    event_bytes         INTEGER NOT NULL DEFAULT 0,
    UNIQUE(session_id,idempotency_key),
    UNIQUE(session_id,client_message_id),
    UNIQUE(session_id,message_id)
);
CREATE INDEX idx_client_runs_session ON client_runs(session_id,queued_at);
CREATE INDEX idx_client_runs_status  ON client_runs(status,heartbeat_at);

CREATE TABLE client_run_events (
    id             TEXT PRIMARY KEY,
    run_id         TEXT NOT NULL REFERENCES client_runs(id) ON DELETE CASCADE,
    session_id     TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
    bot_id         TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE RESTRICT,
    seq            INTEGER NOT NULL,
    type           TEXT NOT NULL,
    schema_version INTEGER NOT NULL DEFAULT 1,
    payload_json   TEXT NOT NULL,
    created_at     INTEGER NOT NULL,
    UNIQUE(run_id,seq),
    UNIQUE(session_id,seq)
);
CREATE INDEX idx_client_run_events_session_seq ON client_run_events(session_id,seq);
CREATE INDEX idx_client_run_events_created     ON client_run_events(created_at);

CREATE TABLE client_session_counters (
    session_id      TEXT PRIMARY KEY REFERENCES agent_sessions(id) ON DELETE CASCADE,
    last_event_seq  INTEGER NOT NULL DEFAULT 0,
    oldest_event_seq INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE client_message_ids (
    session_id       TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
    seq              INTEGER NOT NULL,
    message_id       TEXT NOT NULL UNIQUE,
    agent_message_id INTEGER NOT NULL UNIQUE REFERENCES agent_messages(id) ON DELETE CASCADE,
    PRIMARY KEY(session_id,seq),
    FOREIGN KEY(session_id,seq) REFERENCES agent_messages(session_id,seq) ON DELETE CASCADE
);

CREATE TABLE client_session_active (
    session_id   TEXT PRIMARY KEY REFERENCES agent_sessions(id) ON DELETE CASCADE,
    run_id       TEXT NOT NULL,
    channel      TEXT NOT NULL CHECK(channel IN ('web','v1')),
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    bot_id       TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE RESTRICT,
    status       TEXT NOT NULL CHECK(status IN ('queued','running','cancel_requested')),
    started_at   INTEGER NOT NULL,
    heartbeat_at INTEGER
);
CREATE INDEX idx_client_session_active_bot ON client_session_active(bot_id,status);

CREATE TABLE client_attachments (
    id          TEXT PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    bot_id      TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE RESTRICT,
    session_id  TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
    message_id  TEXT,
    run_id      TEXT,
    filename    TEXT NOT NULL,
    mime        TEXT NOT NULL,
    size_bytes  INTEGER NOT NULL CHECK(size_bytes > 0 AND size_bytes <= 10485760),
    sha256      TEXT NOT NULL,
    object_path TEXT NOT NULL,
    status      TEXT NOT NULL CHECK(status IN ('pending','ready','deleted')),
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER,
    ready_at    INTEGER,
    deleted_at  INTEGER,
    CHECK(status != 'ready' OR ready_at IS NOT NULL),
    CHECK(status != 'deleted' OR deleted_at IS NOT NULL)
);
CREATE INDEX idx_client_attachments_session      ON client_attachments(session_id,status);
CREATE INDEX idx_client_attachments_user_message ON client_attachments(user_id,message_id);
CREATE INDEX idx_client_attachments_pending      ON client_attachments(status,expires_at);

CREATE TABLE client_attachment_cleanup (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    attachment_id TEXT NOT NULL,
    object_path   TEXT NOT NULL,
    attempts      INTEGER NOT NULL DEFAULT 0,
    last_error    TEXT,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);
CREATE INDEX idx_client_attachment_cleanup_order ON client_attachment_cleanup(id);

CREATE TABLE client_run_tombstones (
    run_id     TEXT PRIMARY KEY,
    user_id    INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    bot_id     TEXT NOT NULL,
    expired_at INTEGER NOT NULL
);
CREATE INDEX idx_client_run_tombstones_user ON client_run_tombstones(user_id,expired_at);

-- ---------------------------------------------------------------- infrastructure

CREATE TABLE app_instances (
    id          TEXT PRIMARY KEY,
    app_key     TEXT NOT NULL,
    app_version TEXT NOT NULL,
    dir         TEXT NOT NULL,
    ports_json  TEXT NOT NULL DEFAULT '[]',
    created_at  INTEGER NOT NULL,
    status      TEXT NOT NULL DEFAULT 'unknown'
);

CREATE TABLE certificates (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    domain      TEXT NOT NULL,
    source      TEXT NOT NULL,
    cert_path   TEXT NOT NULL,
    key_path    TEXT NOT NULL,
    not_after   INTEGER NOT NULL,
    fingerprint TEXT NOT NULL,
    created_at  INTEGER NOT NULL
);

CREATE TABLE db_connections (
    id           TEXT PRIMARY KEY,
    engine       TEXT NOT NULL,
    name         TEXT NOT NULL,
    socket       TEXT,
    host         TEXT NOT NULL DEFAULT '127.0.0.1',
    port         INTEGER NOT NULL,
    username     TEXT NOT NULL,
    password_enc TEXT,
    origin       TEXT NOT NULL DEFAULT 'manual',
    app_instance TEXT,
    created_at   INTEGER NOT NULL
);
CREATE UNIQUE INDEX idx_db_connections_app ON db_connections(app_instance)
    WHERE app_instance IS NOT NULL;

CREATE TABLE db_bindings (
    id          TEXT PRIMARY KEY,
    source_id   TEXT NOT NULL,
    engine      TEXT NOT NULL,
    database    TEXT NOT NULL,
    username    TEXT NOT NULL,
    target_kind TEXT NOT NULL,
    target_id   TEXT NOT NULL,
    note        TEXT,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);
CREATE INDEX idx_db_bindings_source ON db_bindings(source_id);
CREATE INDEX idx_db_bindings_target ON db_bindings(target_kind, target_id);

CREATE TABLE docker_image_notes (
    image_id   TEXT PRIMARY KEY,
    note       TEXT NOT NULL DEFAULT '',
    keep       INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);

CREATE TABLE docker_notes (
    kind       TEXT    NOT NULL CHECK (kind IN ('network', 'volume')),
    object_id  TEXT    NOT NULL,
    note       TEXT    NOT NULL DEFAULT '',
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (kind, object_id)
);

CREATE TABLE docker_registries (
    id         TEXT    PRIMARY KEY,
    host       TEXT    UNIQUE NOT NULL,
    username   TEXT    NOT NULL,
    password_enc TEXT    NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE api_keys (
    id            TEXT PRIMARY KEY,
    name          TEXT NOT NULL,
    prefix        TEXT NOT NULL,
    token_hash    TEXT NOT NULL UNIQUE,
    scopes        TEXT NOT NULL,
    created_at    INTEGER NOT NULL,
    created_by_id INTEGER NOT NULL,
    created_by    TEXT NOT NULL,
    last_used_at  INTEGER,
    last_used_ip  TEXT,
    expires_at    INTEGER,
    revoked_at    INTEGER
);
CREATE INDEX idx_api_keys_hash    ON api_keys(token_hash);
CREATE INDEX idx_api_keys_revoked ON api_keys(revoked_at);
