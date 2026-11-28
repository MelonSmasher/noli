-- Baseline for 0.1.0; future migrations append as 0002_....
CREATE TABLE accounts (
    id TEXT PRIMARY KEY NOT NULL,
    family TEXT NOT NULL,
    channel_json TEXT NOT NULL,
    label TEXT NOT NULL,
    plan TEXT,
    secret_ref TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL,
    origin_machine TEXT NOT NULL,
    sync_scope TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);
CREATE INDEX accounts_created ON accounts(created_ms, id);
CREATE TABLE catalog_snapshots (
    account_id TEXT PRIMARY KEY NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    fetched_ms INTEGER NOT NULL,
    ok INTEGER NOT NULL CHECK (ok IN (0, 1)),
    models_json TEXT NOT NULL,
    last_good_ms INTEGER
);
CREATE TABLE policies (
    id TEXT PRIMARY KEY NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    policy_json TEXT NOT NULL
);
CREATE TABLE requests (
    id TEXT PRIMARY KEY NOT NULL,
    origin_machine TEXT NOT NULL,
    caller_kind TEXT NOT NULL,
    thread_id TEXT,
    binding_id TEXT,
    native_session_id TEXT,
    subagent_hint TEXT,
    component TEXT,
    task_id TEXT,
    project_id TEXT,
    fleet_project_id TEXT,
    client_protocol TEXT NOT NULL,
    requested_model TEXT NOT NULL,
    resolved_model TEXT,
    status TEXT NOT NULL CHECK (status IN ('open', 'succeeded', 'failed', 'cancelled', 'interrupted')),
    created_ms INTEGER NOT NULL,
    first_byte_ms INTEGER,
    finished_ms INTEGER,
    CHECK ((status = 'open') = (finished_ms IS NULL))
);
CREATE INDEX requests_created ON requests(created_ms, id);
CREATE INDEX requests_thread ON requests(origin_machine, thread_id, created_ms);
CREATE TABLE attempts (
    id TEXT PRIMARY KEY NOT NULL,
    request_id TEXT NOT NULL REFERENCES requests(id),
    n INTEGER NOT NULL CHECK (n > 0),
    -- History survives account removal.
    account_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    upstream_model TEXT NOT NULL,
    channel TEXT NOT NULL,
    upstream_protocol TEXT NOT NULL,
    route_reason TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('open', 'succeeded', 'failed_before_delivery', 'failed_after_delivery', 'cancelled', 'interrupted')),
    http_status INTEGER,
    error_class TEXT,
    retry_after_ms INTEGER,
    started_ms INTEGER NOT NULL,
    first_byte_ms INTEGER,
    finished_ms INTEGER,
    upstream_response_id TEXT,
    input INTEGER,
    input_quality TEXT NOT NULL DEFAULT 'unknown' CHECK (input_quality IN ('reported', 'estimated', 'unknown')),
    output INTEGER,
    output_quality TEXT NOT NULL DEFAULT 'unknown' CHECK (output_quality IN ('reported', 'estimated', 'unknown')),
    cache_read INTEGER,
    cache_read_quality TEXT NOT NULL DEFAULT 'unknown' CHECK (cache_read_quality IN ('reported', 'estimated', 'unknown')),
    cache_write_5m INTEGER,
    cache_write_5m_quality TEXT NOT NULL DEFAULT 'unknown' CHECK (cache_write_5m_quality IN ('reported', 'estimated', 'unknown')),
    cache_write_1h INTEGER,
    cache_write_1h_quality TEXT NOT NULL DEFAULT 'unknown' CHECK (cache_write_1h_quality IN ('reported', 'estimated', 'unknown')),
    reasoning INTEGER,
    reasoning_quality TEXT NOT NULL DEFAULT 'unknown' CHECK (reasoning_quality IN ('reported', 'estimated', 'unknown')),
    images INTEGER,
    images_quality TEXT NOT NULL DEFAULT 'unknown' CHECK (images_quality IN ('reported', 'estimated', 'unknown')),
    web_search_calls INTEGER,
    web_search_calls_quality TEXT NOT NULL DEFAULT 'unknown' CHECK (web_search_calls_quality IN ('reported', 'estimated', 'unknown')),
    price_card_id TEXT,
    cost_micros INTEGER,
    cost_kind TEXT NOT NULL DEFAULT 'unknown' CHECK (cost_kind IN ('api_estimate', 'subscription_equiv', 'unknown')), cache_write INTEGER, cache_write_quality TEXT NOT NULL DEFAULT 'unknown'
    CHECK (cache_write_quality IN ('reported', 'estimated', 'unknown')), accounting_json TEXT, injected_tools_json TEXT NOT NULL DEFAULT '[]', failure_json TEXT, cost_partial INTEGER NOT NULL DEFAULT 0 CHECK (cost_partial IN (0,1)),
    UNIQUE(request_id, n),
    CHECK ((status = 'open') = (finished_ms IS NULL))
);
CREATE INDEX attempts_account ON attempts(account_id, started_ms);
CREATE INDEX attempts_response ON attempts(upstream_response_id);
CREATE TABLE replica_domain_grants (
    peer TEXT NOT NULL,
    domain TEXT NOT NULL CHECK(domain IN ('gateway.policy','gateway.usage','gateway.secrets','gateway.serve')),
    granted_ms INTEGER NOT NULL,
    revoked_ms INTEGER,
    PRIMARY KEY(peer, domain)
) WITHOUT ROWID;
CREATE TABLE replica_ops (
    author TEXT NOT NULL,
    seq INTEGER NOT NULL CHECK(seq > 0),
    group_id TEXT NOT NULL,
    domain TEXT NOT NULL,
    key TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    context_json TEXT NOT NULL,
    signature TEXT NOT NULL,
    received_ms INTEGER NOT NULL,
    PRIMARY KEY(author, seq)
);
CREATE INDEX replica_ops_domain ON replica_ops(domain, author, seq);
CREATE INDEX replica_ops_usage_identity ON replica_ops(author, key) WHERE domain='gateway.usage';
CREATE TABLE replica_frontier (
    peer TEXT NOT NULL,
    domain TEXT NOT NULL,
    author TEXT NOT NULL,
    max_seq INTEGER NOT NULL CHECK(max_seq > 0),
    PRIMARY KEY(peer, domain, author)
) WITHOUT ROWID;
CREATE TABLE replica_applied (
    domain TEXT NOT NULL,
    author TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(domain, author, seq),
    FOREIGN KEY(author, seq) REFERENCES replica_ops(author, seq)
) WITHOUT ROWID;
CREATE TABLE replica_policy_heads (
    profile TEXT NOT NULL,
    key TEXT NOT NULL,
    author TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(profile, key, author, seq),
    FOREIGN KEY(author, seq) REFERENCES replica_ops(author, seq)
) WITHOUT ROWID;
CREATE TABLE replica_peer_domains (
    peer TEXT NOT NULL,
    domain TEXT NOT NULL,
    authors_json TEXT NOT NULL,
    PRIMARY KEY(peer, domain)
) WITHOUT ROWID;
CREATE TABLE replica_rejected (
    peer TEXT NOT NULL,
    domain TEXT NOT NULL,
    author TEXT NOT NULL,
    seq INTEGER NOT NULL,
    received_ms INTEGER NOT NULL,
    PRIMARY KEY(peer, domain, author, seq)
) WITHOUT ROWID;
CREATE TABLE price_cards (
    id TEXT PRIMARY KEY NOT NULL,
    model_ref TEXT NOT NULL,
    card_json TEXT NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('feed', 'user'))
);
CREATE TABLE price_versions (
    model_ref TEXT NOT NULL,
    card_id TEXT NOT NULL REFERENCES price_cards(id),
    effective_from_ms INTEGER NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('feed', 'user')),
    created_ms INTEGER NOT NULL,
    PRIMARY KEY(model_ref, source, effective_from_ms)
);
CREATE INDEX price_versions_lookup ON price_versions(model_ref, effective_from_ms DESC);
CREATE TRIGGER price_cards_immutable BEFORE UPDATE ON price_cards BEGIN SELECT RAISE(ABORT, 'immutable price card'); END;
CREATE TRIGGER price_versions_immutable BEFORE UPDATE ON price_versions BEGIN SELECT RAISE(ABORT, 'immutable price version'); END;
CREATE TRIGGER price_cards_no_delete BEFORE DELETE ON price_cards BEGIN SELECT RAISE(ABORT, 'immutable price card'); END;
CREATE TRIGGER price_versions_no_delete BEFORE DELETE ON price_versions BEGIN SELECT RAISE(ABORT, 'immutable price version'); END;
CREATE TABLE pricing_feed (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    url TEXT NOT NULL,
    etag TEXT,
    fetched_ms INTEGER NOT NULL,
    body BLOB NOT NULL
);
CREATE TABLE usage_daily (
    day_ms INTEGER NOT NULL,
    dimensions TEXT NOT NULL,
    totals TEXT NOT NULL,
    PRIMARY KEY(day_ms, dimensions)
);
CREATE TABLE usage_hourly (
    hour_ms INTEGER NOT NULL,
    dimensions TEXT NOT NULL,
    totals TEXT NOT NULL,
    PRIMARY KEY(hour_ms, dimensions)
);
CREATE TABLE secret_sync_keys (
    group_id TEXT NOT NULL,
    author TEXT NOT NULL,
    public_key BLOB NOT NULL CHECK(length(public_key) = 32),
    PRIMARY KEY(group_id, author)
);
CREATE TABLE secret_sync_leases (
    group_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    lease_json TEXT NOT NULL,
    PRIMARY KEY(group_id, account_id)
);
CREATE TABLE secret_sync_heads (
    group_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    author TEXT NOT NULL,
    seq INTEGER NOT NULL,
    envelope_json TEXT NOT NULL,
    installed INTEGER NOT NULL DEFAULT 0 CHECK(installed IN (0, 1)),
    PRIMARY KEY(group_id, account_id)
);
CREATE TABLE secret_sync_status (
    group_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    epoch INTEGER NOT NULL,
    holder TEXT NOT NULL,
    op_author TEXT NOT NULL,
    op_seq INTEGER NOT NULL,
    sequence INTEGER NOT NULL,
    needs_sign_in INTEGER NOT NULL CHECK(needs_sign_in IN (0, 1)),
    PRIMARY KEY(group_id, account_id)
);
CREATE TABLE secret_sync_grants (
    group_id TEXT NOT NULL,
    subject TEXT NOT NULL,
    author TEXT NOT NULL,
    seq INTEGER NOT NULL,
    granted INTEGER NOT NULL CHECK(granted IN (0, 1)),
    handled INTEGER NOT NULL CHECK(handled IN (0, 1)),
    PRIMARY KEY(group_id, subject, author)
);
CREATE TABLE image_media (
    id TEXT PRIMARY KEY NOT NULL,
    request_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    media_type TEXT NOT NULL CHECK (media_type IN ('image/png','image/jpeg','image/webp')),
    byte_len INTEGER NOT NULL CHECK (byte_len > 0),
    created_ms INTEGER NOT NULL,
    expires_ms INTEGER NOT NULL CHECK (expires_ms > created_ms)
);
CREATE INDEX image_media_retention ON image_media(created_ms,id);
CREATE INDEX image_media_request ON image_media(request_id,attempt_id);
CREATE TABLE routing_policy_baseline (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    policy_json TEXT NOT NULL CHECK (json_valid(policy_json))
);
CREATE TABLE routing_machine_fields (
    profile TEXT NOT NULL,
    field TEXT NOT NULL,
    desired_json TEXT NOT NULL CHECK (json_valid(desired_json)),
    PRIMARY KEY (profile, field)
);
CREATE TABLE routing_role_suggestions (
    role TEXT PRIMARY KEY,
    author TEXT NOT NULL,
    seq INTEGER NOT NULL
);
CREATE TABLE usage_outbox (
    attempt_id TEXT PRIMARY KEY NOT NULL,
    payload_json TEXT
) WITHOUT ROWID;
CREATE TABLE usage_request_outbox (
    request_id TEXT PRIMARY KEY NOT NULL,
    payload_json TEXT
) WITHOUT ROWID;
CREATE TABLE fleet_usage_hourly (
    hour_ms INTEGER NOT NULL,
    dimensions TEXT NOT NULL,
    totals TEXT NOT NULL,
    PRIMARY KEY(hour_ms,dimensions)
) WITHOUT ROWID;
CREATE TABLE fleet_usage_daily (
    day_ms INTEGER NOT NULL,
    dimensions TEXT NOT NULL,
    totals TEXT NOT NULL,
    PRIMARY KEY(day_ms,dimensions)
) WITHOUT ROWID;
CREATE TABLE secret_sync_withdrawals (
    group_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    epoch INTEGER NOT NULL,
    sequence INTEGER NOT NULL,
    retain_local INTEGER NOT NULL CHECK(retain_local IN (0, 1)),
    author TEXT NOT NULL,
    seq INTEGER NOT NULL,
    installed INTEGER NOT NULL DEFAULT 0 CHECK(installed IN (0, 1)),
    PRIMARY KEY(group_id, account_id)
);
CREATE TABLE secret_sync_reenabled (
    group_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    withdrawal_author TEXT NOT NULL,
    withdrawal_seq INTEGER NOT NULL,
    author TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(group_id, account_id)
);
CREATE TABLE secret_sync_installed (
    group_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    author TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(group_id, account_id)
);
CREATE TABLE quota_credit_observations (
    account_id TEXT PRIMARY KEY NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    credits_json TEXT NOT NULL,
    observed_ms INTEGER NOT NULL CHECK(observed_ms >= 0),
    source TEXT NOT NULL CHECK(source IN ('passive', 'probe'))
);
CREATE TABLE quota_account_metadata (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    plan TEXT NOT NULL,
    observed_ms INTEGER NOT NULL CHECK(observed_ms >= 0)
);
CREATE TABLE gateway_telemetry (
    group_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    electorate_json TEXT NOT NULL,
    owner TEXT,
    token TEXT,
    reserved_until_ms INTEGER NOT NULL DEFAULT 0,
    next_probe_ms INTEGER NOT NULL DEFAULT 0,
    result_json TEXT, result_signature TEXT,
    PRIMARY KEY(group_id, account_id)
);
CREATE TABLE reasoning_provenance (
    fingerprint BLOB PRIMARY KEY NOT NULL CHECK (length(fingerprint) = 32),
    caller_fingerprint BLOB NOT NULL CHECK (length(caller_fingerprint) = 32),
    origin_json TEXT NOT NULL,
    poisoned INTEGER NOT NULL DEFAULT 0 CHECK (poisoned IN (0, 1))
, created_ms INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
CREATE TABLE quota_window_absence (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    window TEXT NOT NULL,
    observed_ms INTEGER NOT NULL CHECK(observed_ms >= 0),
    PRIMARY KEY(account_id, window)
);
CREATE TABLE usage_machine_names (
    machine_id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (length(trim(name)) > 0)
);
CREATE TABLE usage_projection_meta (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    local_machine TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE usage_caller_requests (
    request_id TEXT PRIMARY KEY NOT NULL,
    thread_id TEXT,
    origin TEXT NOT NULL,
    local_ledger INTEGER NOT NULL,
    created_ms INTEGER NOT NULL,
    totals_json TEXT NOT NULL
);
CREATE INDEX usage_caller_thread ON usage_caller_requests(thread_id, request_id);
CREATE TABLE usage_thread_totals (
    thread_id TEXT PRIMARY KEY NOT NULL,
    totals_json TEXT NOT NULL,
    overflowed INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE replica_heads (
    domain TEXT NOT NULL,
    author TEXT NOT NULL,
    max_seq INTEGER NOT NULL,
    PRIMARY KEY(domain,author)
) WITHOUT ROWID;
CREATE INDEX replica_heads_author ON replica_heads(author,max_seq);
CREATE TABLE replica_pending (
    domain TEXT NOT NULL,
    author TEXT NOT NULL,
    seq INTEGER NOT NULL,
    op_rowid INTEGER NOT NULL,
    PRIMARY KEY(domain,author,seq)
) WITHOUT ROWID;
CREATE INDEX replica_pending_order ON replica_pending(domain,op_rowid);
CREATE TRIGGER replica_ops_insert AFTER INSERT ON replica_ops BEGIN
    INSERT INTO replica_heads(domain,author,max_seq) VALUES(NEW.domain,NEW.author,NEW.seq)
    ON CONFLICT(domain,author) DO UPDATE SET max_seq=excluded.max_seq WHERE excluded.max_seq>max_seq;
    INSERT INTO replica_pending(domain,author,seq,op_rowid)
    SELECT NEW.domain,NEW.author,NEW.seq,NEW.rowid
    WHERE NOT EXISTS(SELECT 1 FROM replica_applied WHERE domain=NEW.domain AND author=NEW.author AND seq=NEW.seq);
END;
CREATE TRIGGER replica_applied_insert AFTER INSERT ON replica_applied BEGIN
    DELETE FROM replica_pending WHERE domain=NEW.domain AND author=NEW.author AND seq=NEW.seq;
END;
CREATE TRIGGER replica_ops_delete AFTER DELETE ON replica_ops BEGIN
    DELETE FROM replica_pending WHERE domain=OLD.domain AND author=OLD.author AND seq=OLD.seq;
END;
CREATE TRIGGER gateway_telemetry_signature_insert AFTER INSERT ON gateway_telemetry
WHEN NEW.result_json IS NOT NULL BEGIN
    UPDATE gateway_telemetry SET result_signature=json_extract(NEW.result_json,'$.signature') WHERE group_id=NEW.group_id AND account_id=NEW.account_id;
END;
CREATE TRIGGER gateway_telemetry_signature_update AFTER UPDATE OF result_json ON gateway_telemetry
WHEN NEW.result_json IS NOT OLD.result_json BEGIN
    UPDATE gateway_telemetry SET result_signature=json_extract(NEW.result_json,'$.signature') WHERE group_id=NEW.group_id AND account_id=NEW.account_id;
END;
CREATE INDEX reasoning_provenance_retention ON reasoning_provenance(created_ms) WHERE poisoned=0;
CREATE TABLE replica_compaction_peers (
    peer TEXT PRIMARY KEY NOT NULL,
    supported INTEGER NOT NULL CHECK(supported IN (0,1))
) WITHOUT ROWID;
CREATE TABLE replica_usage_checkpoints (
    author TEXT PRIMARY KEY NOT NULL,
    group_id TEXT NOT NULL,
    through_seq INTEGER NOT NULL CHECK(through_seq>0),
    payload_json TEXT NOT NULL,
    signature TEXT NOT NULL,
    received_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE replica_usage_bases (
    author TEXT PRIMARY KEY NOT NULL,
    group_id TEXT NOT NULL,
    through_seq INTEGER NOT NULL,
    received_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE replica_checkpoint_frontier (
    peer TEXT NOT NULL,
    author TEXT NOT NULL,
    through_seq INTEGER NOT NULL,
    PRIMARY KEY(peer,author)
) WITHOUT ROWID;
CREATE TABLE "fleet_attempts" (
    origin TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    payload_json TEXT,
    op_author TEXT,
    op_seq INTEGER,
    usage_created_ms INTEGER,
    usage_thread TEXT,
    usage_caller TEXT,
    usage_request_id TEXT,
    usage_response_id TEXT,
    usage_component TEXT,
    PRIMARY KEY(origin,attempt_id),
    FOREIGN KEY(op_author,op_seq) REFERENCES replica_ops(author,seq),
    CHECK((op_author IS NULL)=(op_seq IS NULL)),
    CHECK(payload_json IS NOT NULL OR op_author IS NOT NULL)
) WITHOUT ROWID;
CREATE INDEX fleet_attempts_usage_time ON fleet_attempts(usage_created_ms);
CREATE INDEX fleet_attempts_usage_thread ON fleet_attempts(usage_thread,usage_created_ms);
CREATE INDEX fleet_attempts_usage_caller ON fleet_attempts(usage_caller,usage_request_id);
CREATE INDEX fleet_attempts_usage_request ON fleet_attempts(usage_request_id,origin);
CREATE INDEX fleet_attempts_response ON fleet_attempts(usage_response_id,usage_thread);
CREATE INDEX fleet_attempts_op ON fleet_attempts(op_author,op_seq);
CREATE VIEW fleet_attempt_records AS
SELECT a.origin,a.attempt_id,COALESCE(a.payload_json,json_extract(o.payload_json,'$.record')) AS payload_json,
    a.usage_created_ms,a.usage_thread,a.usage_caller,a.usage_request_id,a.usage_response_id,a.usage_component
FROM fleet_attempts a LEFT JOIN replica_ops o ON o.author=a.op_author AND o.seq=a.op_seq;
CREATE TABLE "fleet_requests" (
    origin TEXT NOT NULL,
    request_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    payload_json TEXT,
    compacted INTEGER NOT NULL DEFAULT 0 CHECK(compacted IN (0,1)),
    op_author TEXT,
    op_seq INTEGER,
    usage_created_ms INTEGER,
    usage_thread TEXT,
    usage_caller TEXT,
    usage_finished_ms INTEGER,
    usage_attempts INTEGER,
    usage_component TEXT,
    PRIMARY KEY(origin,request_id),
    FOREIGN KEY(op_author,op_seq) REFERENCES replica_ops(author,seq),
    CHECK((op_author IS NULL)=(op_seq IS NULL)),
    CHECK(compacted=1 OR payload_json IS NOT NULL OR op_author IS NOT NULL)
) WITHOUT ROWID;
CREATE INDEX fleet_requests_usage_time ON fleet_requests(usage_created_ms) WHERE compacted=0;
CREATE INDEX fleet_requests_usage_thread ON fleet_requests(usage_thread,usage_created_ms) WHERE compacted=0;
CREATE INDEX fleet_requests_usage_caller ON fleet_requests(usage_caller,request_id) WHERE compacted=0;
CREATE INDEX fleet_requests_usage_request ON fleet_requests(request_id,origin) WHERE compacted=0;
CREATE INDEX fleet_requests_finished ON fleet_requests(usage_finished_ms) WHERE compacted=0;
CREATE INDEX fleet_requests_op ON fleet_requests(op_author,op_seq);
CREATE VIEW fleet_request_records AS
SELECT r.origin,r.request_id,r.seq,COALESCE(r.payload_json,json_extract(o.payload_json,'$.record')) AS payload_json,
    r.compacted,r.usage_created_ms,r.usage_thread,r.usage_caller,r.usage_finished_ms,r.usage_attempts,r.usage_component
FROM fleet_requests r LEFT JOIN replica_ops o ON o.author=r.op_author AND o.seq=r.op_seq;
CREATE TABLE usage_thread_changes (
    thread_id TEXT PRIMARY KEY NOT NULL,
    seq INTEGER NOT NULL
);
CREATE UNIQUE INDEX usage_thread_changes_seq ON usage_thread_changes(seq);
CREATE TRIGGER usage_thread_totals_insert AFTER INSERT ON usage_thread_totals BEGIN
    INSERT INTO usage_thread_changes(thread_id,seq)
    VALUES(NEW.thread_id,(SELECT COALESCE(MAX(seq),0)+1 FROM usage_thread_changes))
    ON CONFLICT(thread_id) DO UPDATE SET seq=excluded.seq;
END;
CREATE TRIGGER usage_thread_totals_update AFTER UPDATE ON usage_thread_totals BEGIN
    INSERT INTO usage_thread_changes(thread_id,seq)
    VALUES(NEW.thread_id,(SELECT COALESCE(MAX(seq),0)+1 FROM usage_thread_changes))
    ON CONFLICT(thread_id) DO UPDATE SET seq=excluded.seq;
END;
CREATE TRIGGER usage_thread_totals_delete AFTER DELETE ON usage_thread_totals BEGIN
    INSERT INTO usage_thread_changes(thread_id,seq)
    VALUES(OLD.thread_id,(SELECT COALESCE(MAX(seq),0)+1 FROM usage_thread_changes))
    ON CONFLICT(thread_id) DO UPDATE SET seq=excluded.seq;
END;
CREATE TABLE replica_usage_frontier (
    author TEXT PRIMARY KEY NOT NULL,
    seq INTEGER NOT NULL,
    received_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TRIGGER replica_usage_frontier_applied AFTER INSERT ON replica_applied
WHEN NEW.domain='gateway.usage'
    AND NEW.seq=(SELECT MAX(seq) FROM replica_applied WHERE domain='gateway.usage' AND author=NEW.author)
BEGIN
    DELETE FROM replica_usage_frontier WHERE author=NEW.author;
    INSERT INTO replica_usage_frontier(author,seq,received_ms)
    SELECT author,seq,received_ms FROM replica_ops
    WHERE author=NEW.author AND seq=NEW.seq AND domain='gateway.usage';
END;
CREATE TRIGGER replica_usage_frontier_unapplied AFTER DELETE ON replica_applied
WHEN OLD.domain='gateway.usage'
    AND OLD.seq>COALESCE((SELECT MAX(seq) FROM replica_applied WHERE domain='gateway.usage' AND author=OLD.author),-1)
BEGIN
    DELETE FROM replica_usage_frontier WHERE author=OLD.author;
    INSERT INTO replica_usage_frontier(author,seq,received_ms)
    SELECT author,seq,received_ms FROM replica_ops
    WHERE author=OLD.author AND domain='gateway.usage'
        AND seq=(SELECT MAX(seq) FROM replica_applied WHERE domain='gateway.usage' AND author=OLD.author);
END;
CREATE TRIGGER replica_usage_frontier_op_insert AFTER INSERT ON replica_ops
WHEN NEW.domain='gateway.usage'
    AND NEW.seq=(SELECT MAX(seq) FROM replica_applied WHERE domain='gateway.usage' AND author=NEW.author)
BEGIN
    INSERT INTO replica_usage_frontier(author,seq,received_ms) VALUES(NEW.author,NEW.seq,NEW.received_ms)
    ON CONFLICT(author) DO UPDATE SET seq=excluded.seq,received_ms=excluded.received_ms;
END;
CREATE TRIGGER replica_usage_frontier_op_delete AFTER DELETE ON replica_ops
WHEN OLD.domain='gateway.usage' BEGIN
    DELETE FROM replica_usage_frontier WHERE author=OLD.author AND seq=OLD.seq;
END;
CREATE TABLE reasoning_provenance_revision (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    revision INTEGER NOT NULL
);
CREATE TRIGGER reasoning_provenance_update AFTER UPDATE ON reasoning_provenance BEGIN
    UPDATE reasoning_provenance_revision SET revision=revision+1 WHERE singleton=1;
END;
CREATE TRIGGER reasoning_provenance_delete AFTER DELETE ON reasoning_provenance BEGIN
    UPDATE reasoning_provenance_revision SET revision=revision+1 WHERE singleton=1;
END;
CREATE INDEX image_media_expiry ON image_media(expires_ms);
CREATE TABLE usage_hour_projection (
    hour_ms INTEGER NOT NULL,
    fleet INTEGER NOT NULL CHECK (fleet IN (0, 1)),
    machine TEXT NOT NULL,
    key TEXT NOT NULL,
    totals TEXT NOT NULL,
    last_ms INTEGER NOT NULL,
    PRIMARY KEY (hour_ms, fleet, key)
) WITHOUT ROWID;
CREATE TABLE usage_hour_dirty (
    hour_ms INTEGER PRIMARY KEY NOT NULL,
    generation INTEGER NOT NULL DEFAULT 1
) WITHOUT ROWID;
CREATE TABLE usage_hour_raw (
    hour_ms INTEGER PRIMARY KEY NOT NULL
) WITHOUT ROWID;
CREATE TRIGGER usage_hour_requests_insert AFTER INSERT ON requests BEGIN
    INSERT INTO usage_hour_dirty(hour_ms)
    VALUES (NEW.created_ms - ((NEW.created_ms % 3600000) + 3600000) % 3600000)
    ON CONFLICT(hour_ms) DO UPDATE SET generation=generation+1;
END;
CREATE TRIGGER usage_hour_requests_update AFTER UPDATE ON requests BEGIN
    INSERT INTO usage_hour_dirty(hour_ms)
    VALUES (OLD.created_ms - ((OLD.created_ms % 3600000) + 3600000) % 3600000),
           (NEW.created_ms - ((NEW.created_ms % 3600000) + 3600000) % 3600000)
    ON CONFLICT(hour_ms) DO UPDATE SET generation=generation+1;
END;
CREATE TRIGGER usage_hour_requests_delete AFTER DELETE ON requests BEGIN
    INSERT INTO usage_hour_dirty(hour_ms)
    VALUES (OLD.created_ms - ((OLD.created_ms % 3600000) + 3600000) % 3600000)
    ON CONFLICT(hour_ms) DO UPDATE SET generation=generation+1;
END;
CREATE TRIGGER usage_hour_attempts_insert AFTER INSERT ON attempts BEGIN
    INSERT INTO usage_hour_dirty(hour_ms)
    SELECT created_ms - ((created_ms % 3600000) + 3600000) % 3600000 FROM requests WHERE id=NEW.request_id
    ON CONFLICT(hour_ms) DO UPDATE SET generation=generation+1;
END;
CREATE TRIGGER usage_hour_attempts_update AFTER UPDATE ON attempts BEGIN
    INSERT INTO usage_hour_dirty(hour_ms)
    SELECT created_ms - ((created_ms % 3600000) + 3600000) % 3600000 FROM requests WHERE id IN (OLD.request_id, NEW.request_id)
    ON CONFLICT(hour_ms) DO UPDATE SET generation=generation+1;
END;
CREATE TRIGGER usage_hour_attempts_delete AFTER DELETE ON attempts BEGIN
    INSERT INTO usage_hour_dirty(hour_ms)
    SELECT created_ms - ((created_ms % 3600000) + 3600000) % 3600000 FROM requests WHERE id=OLD.request_id
    ON CONFLICT(hour_ms) DO UPDATE SET generation=generation+1;
END;
CREATE TRIGGER usage_hour_fleet_attempts_insert AFTER INSERT ON fleet_attempts
WHEN NEW.usage_created_ms IS NOT NULL BEGIN
    INSERT INTO usage_hour_dirty(hour_ms)
    VALUES (NEW.usage_created_ms - ((NEW.usage_created_ms % 3600000) + 3600000) % 3600000)
    ON CONFLICT(hour_ms) DO UPDATE SET generation=generation+1;
END;
CREATE TRIGGER usage_hour_fleet_attempts_update AFTER UPDATE ON fleet_attempts BEGIN
    INSERT INTO usage_hour_dirty(hour_ms)
    SELECT value - ((value % 3600000) + 3600000) % 3600000
    FROM (SELECT OLD.usage_created_ms AS value UNION SELECT NEW.usage_created_ms) WHERE value IS NOT NULL
    ON CONFLICT(hour_ms) DO UPDATE SET generation=generation+1;
END;
CREATE TRIGGER usage_hour_fleet_attempts_delete AFTER DELETE ON fleet_attempts
WHEN OLD.usage_created_ms IS NOT NULL BEGIN
    INSERT INTO usage_hour_dirty(hour_ms)
    VALUES (OLD.usage_created_ms - ((OLD.usage_created_ms % 3600000) + 3600000) % 3600000)
    ON CONFLICT(hour_ms) DO UPDATE SET generation=generation+1;
END;
CREATE TRIGGER usage_hour_fleet_requests_insert AFTER INSERT ON fleet_requests
WHEN NEW.usage_created_ms IS NOT NULL BEGIN
    INSERT INTO usage_hour_dirty(hour_ms)
    VALUES (NEW.usage_created_ms - ((NEW.usage_created_ms % 3600000) + 3600000) % 3600000)
    ON CONFLICT(hour_ms) DO UPDATE SET generation=generation+1;
END;
CREATE TRIGGER usage_hour_fleet_requests_update AFTER UPDATE ON fleet_requests BEGIN
    INSERT INTO usage_hour_dirty(hour_ms)
    SELECT value - ((value % 3600000) + 3600000) % 3600000
    FROM (SELECT OLD.usage_created_ms AS value UNION SELECT NEW.usage_created_ms) WHERE value IS NOT NULL
    ON CONFLICT(hour_ms) DO UPDATE SET generation=generation+1;
END;
CREATE TRIGGER usage_hour_fleet_requests_delete AFTER DELETE ON fleet_requests
WHEN OLD.usage_created_ms IS NOT NULL BEGIN
    INSERT INTO usage_hour_dirty(hour_ms)
    VALUES (OLD.usage_created_ms - ((OLD.usage_created_ms % 3600000) + 3600000) % 3600000)
    ON CONFLICT(hour_ms) DO UPDATE SET generation=generation+1;
END;
CREATE TABLE fleet_attempt_prices (
    origin TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    cost_micros INTEGER NOT NULL,
    price_card_id TEXT NOT NULL REFERENCES price_cards(id), cost_partial INTEGER NOT NULL DEFAULT 0 CHECK (cost_partial IN (0,1)),
    PRIMARY KEY (origin, attempt_id),
    FOREIGN KEY (origin, attempt_id) REFERENCES fleet_attempts(origin, attempt_id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE VIEW fleet_priced_attempt_records AS
SELECT a.origin,a.attempt_id,
    CASE WHEN p.attempt_id IS NULL THEN a.payload_json
    ELSE json_set(a.payload_json,'$.cost_micros',p.cost_micros,'$.price_card_id',p.price_card_id,'$.cost_partial',json(CASE p.cost_partial WHEN 1 THEN 'true' ELSE 'false' END)) END AS payload_json,
    a.usage_created_ms,a.usage_thread,a.usage_caller,a.usage_request_id,a.usage_response_id,a.usage_component
FROM fleet_attempt_records a LEFT JOIN fleet_attempt_prices p
ON p.origin=a.origin AND p.attempt_id=a.attempt_id;
CREATE INDEX replica_applied_op ON replica_applied (author, seq);
CREATE INDEX replica_policy_heads_op ON replica_policy_heads (author, seq);
CREATE INDEX requests_retention ON requests (finished_ms, id) WHERE status != 'open';
CREATE TABLE secret_sync_lease_releases (
    group_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    epoch INTEGER NOT NULL CHECK(epoch > 0),
    released_to TEXT NOT NULL,
    released_ms INTEGER NOT NULL,
    PRIMARY KEY(group_id, account_id)
);
CREATE TABLE anthropic_compression_state (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    latched_at_ms INTEGER NOT NULL CHECK (latched_at_ms >= 0),
    status INTEGER CHECK (status BETWEEN 100 AND 599)
);
CREATE TABLE "routing_cooldowns" (
    account_id TEXT NOT NULL,
    model TEXT NOT NULL,
    scope TEXT NOT NULL DEFAULT 'administrative' CHECK (scope IN ('administrative', 'credential')),
    until_ms INTEGER NOT NULL,
    failures INTEGER NOT NULL CHECK (failures >= 0),
    class_json TEXT NOT NULL CHECK (json_valid(class_json)),
    PRIMARY KEY (account_id, model, scope)
);
CREATE TABLE quota_recovery (
    account_id TEXT PRIMARY KEY NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    evidence_json TEXT NOT NULL CHECK (json_valid(evidence_json)),
    observed_ms INTEGER NOT NULL CHECK (observed_ms >= 0),
    all_before_ms INTEGER NOT NULL DEFAULT 0 CHECK (all_before_ms >= 0),
    paid_before_ms INTEGER NOT NULL DEFAULT 0 CHECK (paid_before_ms >= 0)
);
CREATE TABLE gateway_telemetry_capabilities (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    peer TEXT NOT NULL,
    binding TEXT NOT NULL,
    PRIMARY KEY (account_id, peer)
);
CREATE TABLE anthropic_client_identity (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    device_id TEXT NOT NULL CHECK (
        length(device_id) = 64 AND device_id NOT GLOB '*[^0-9a-f]*'
    )
);
CREATE TABLE anthropic_control_plane (
    account_id TEXT PRIMARY KEY NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    subscription_type TEXT CHECK (subscription_type IN ('max','pro','team','enterprise')),
    subscription_known INTEGER NOT NULL DEFAULT 0 CHECK (subscription_known IN (0,1)),
    principal TEXT CHECK (principal IS NULL OR (length(principal)=64 AND principal NOT GLOB '*[^0-9a-f]*')),
    settings_json TEXT,
    settings_saved_ms INTEGER,
    policy_json TEXT,
    policy_confirmed_ms INTEGER,
    CHECK ((settings_json IS NULL) = (settings_saved_ms IS NULL)),
    CHECK ((policy_json IS NULL) = (policy_confirmed_ms IS NULL)),
    CHECK (subscription_known = 1 OR subscription_type IS NULL)
);
CREATE TABLE claude_response_ids (
    message_id TEXT PRIMARY KEY NOT NULL CHECK (
        substr(message_id, 1, 4) = 'msg_' AND length(message_id) <= 256
    ),
    request_id TEXT NOT NULL CHECK (
        substr(request_id, 1, 4) = 'req_' AND length(request_id) <= 36
    ),
    conversation TEXT NOT NULL CHECK (length(conversation) = 36),
    created_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX claude_response_ids_conversation ON claude_response_ids(conversation, created_ms);
CREATE INDEX claude_response_ids_created ON claude_response_ids(created_ms);
CREATE TABLE quota_unified_observations (
    account_id TEXT PRIMARY KEY NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    state_json TEXT NOT NULL CHECK (json_valid(state_json)),
    observed_ms INTEGER NOT NULL CHECK (observed_ms >= 0)
);
CREATE TABLE gateway_quota_rechecks (
    group_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    owner TEXT NOT NULL,
    token TEXT NOT NULL,
    until_ms INTEGER NOT NULL CHECK (until_ms >= 0),
    PRIMARY KEY (group_id, account_id)
);
CREATE TABLE replica_usage_projects (
    origin TEXT NOT NULL,
    project_id TEXT NOT NULL,
    seq INTEGER NOT NULL CHECK(seq > 0),
    PRIMARY KEY(origin, project_id),
    FOREIGN KEY(origin, seq) REFERENCES replica_ops(author, seq)
) WITHOUT ROWID;
CREATE INDEX replica_usage_projects_op ON replica_usage_projects(origin, seq);
CREATE TABLE replica_input_revision (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    journal INTEGER NOT NULL DEFAULT 0,
    grants INTEGER NOT NULL DEFAULT 0,
    secrets INTEGER NOT NULL DEFAULT 0,
    telemetry INTEGER NOT NULL DEFAULT 0,
    outbox INTEGER NOT NULL DEFAULT 0
);
CREATE TRIGGER replica_input_replica_ops_insert AFTER INSERT ON replica_ops BEGIN
    UPDATE replica_input_revision SET journal=journal+1,secrets=secrets+(NEW.domain='gateway.secrets') WHERE singleton=1;
END;
CREATE TRIGGER replica_input_replica_ops_update AFTER UPDATE ON replica_ops BEGIN
    UPDATE replica_input_revision SET journal=journal+1,secrets=secrets+(NEW.domain='gateway.secrets' OR OLD.domain='gateway.secrets') WHERE singleton=1;
END;
CREATE TRIGGER replica_input_replica_ops_delete AFTER DELETE ON replica_ops BEGIN
    UPDATE replica_input_revision SET journal=journal+1,secrets=secrets+(OLD.domain='gateway.secrets') WHERE singleton=1;
END;
CREATE TRIGGER replica_input_replica_usage_checkpoints_insert AFTER INSERT ON replica_usage_checkpoints BEGIN
    UPDATE replica_input_revision SET journal=journal+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_replica_usage_checkpoints_update AFTER UPDATE ON replica_usage_checkpoints BEGIN
    UPDATE replica_input_revision SET journal=journal+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_replica_usage_checkpoints_delete AFTER DELETE ON replica_usage_checkpoints BEGIN
    UPDATE replica_input_revision SET journal=journal+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_replica_domain_grants_insert AFTER INSERT ON replica_domain_grants BEGIN
    UPDATE replica_input_revision SET grants=grants+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_replica_domain_grants_update AFTER UPDATE ON replica_domain_grants BEGIN
    UPDATE replica_input_revision SET grants=grants+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_replica_domain_grants_delete AFTER DELETE ON replica_domain_grants BEGIN
    UPDATE replica_input_revision SET grants=grants+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_heads_insert AFTER INSERT ON secret_sync_heads BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_heads_update AFTER UPDATE ON secret_sync_heads BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_heads_delete AFTER DELETE ON secret_sync_heads BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_leases_insert AFTER INSERT ON secret_sync_leases BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_leases_update AFTER UPDATE ON secret_sync_leases BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_leases_delete AFTER DELETE ON secret_sync_leases BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_grants_insert AFTER INSERT ON secret_sync_grants BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_grants_update AFTER UPDATE ON secret_sync_grants BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_grants_delete AFTER DELETE ON secret_sync_grants BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_withdrawals_insert AFTER INSERT ON secret_sync_withdrawals BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_withdrawals_update AFTER UPDATE ON secret_sync_withdrawals BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_withdrawals_delete AFTER DELETE ON secret_sync_withdrawals BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_lease_releases_insert AFTER INSERT ON secret_sync_lease_releases BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_lease_releases_update AFTER UPDATE ON secret_sync_lease_releases BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_secret_sync_lease_releases_delete AFTER DELETE ON secret_sync_lease_releases BEGIN
    UPDATE replica_input_revision SET secrets=secrets+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_gateway_telemetry_insert AFTER INSERT ON gateway_telemetry BEGIN
    UPDATE replica_input_revision SET telemetry=telemetry+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_gateway_telemetry_update AFTER UPDATE ON gateway_telemetry BEGIN
    UPDATE replica_input_revision SET telemetry=telemetry+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_gateway_telemetry_delete AFTER DELETE ON gateway_telemetry BEGIN
    UPDATE replica_input_revision SET telemetry=telemetry+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_usage_outbox_insert AFTER INSERT ON usage_outbox BEGIN
    UPDATE replica_input_revision SET outbox=outbox+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_usage_outbox_update AFTER UPDATE ON usage_outbox BEGIN
    UPDATE replica_input_revision SET outbox=outbox+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_usage_outbox_delete AFTER DELETE ON usage_outbox BEGIN
    UPDATE replica_input_revision SET outbox=outbox+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_usage_request_outbox_insert AFTER INSERT ON usage_request_outbox BEGIN
    UPDATE replica_input_revision SET outbox=outbox+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_usage_request_outbox_update AFTER UPDATE ON usage_request_outbox BEGIN
    UPDATE replica_input_revision SET outbox=outbox+1 WHERE singleton=1;
END;
CREATE TRIGGER replica_input_usage_request_outbox_delete AFTER DELETE ON usage_request_outbox BEGIN
    UPDATE replica_input_revision SET outbox=outbox+1 WHERE singleton=1;
END;
CREATE TABLE "quota_observations" (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    window TEXT NOT NULL,
    used_bp INTEGER CHECK (used_bp BETWEEN 0 AND 4294967295),
    resets_ms INTEGER,
    observed_ms INTEGER NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('passive', 'probe')),
    limit_window_seconds INTEGER CHECK (limit_window_seconds > 0),
    PRIMARY KEY(account_id, window, source)
);
CREATE TABLE "quota_observation_history" (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    window TEXT NOT NULL,
    used_bp INTEGER CHECK (used_bp BETWEEN 0 AND 4294967295),
    resets_ms INTEGER,
    limit_window_seconds INTEGER CHECK (limit_window_seconds > 0),
    observed_ms INTEGER NOT NULL CHECK (observed_ms >= 0),
    source TEXT NOT NULL CHECK (source IN ('passive', 'probe')),
    PRIMARY KEY(account_id, window, observed_ms, source)
);
CREATE INDEX quota_history_read ON quota_observation_history(account_id, window, observed_ms DESC);
CREATE TABLE usage_account_identity (
    account_id TEXT PRIMARY KEY NOT NULL,
    provider TEXT NOT NULL,
    email TEXT,
    label TEXT NOT NULL
);
CREATE INDEX usage_account_identity_email ON usage_account_identity(provider,email,account_id);
CREATE TABLE usage_account_identity_revision (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    revision INTEGER NOT NULL
);
CREATE TRIGGER usage_account_identity_account_insert AFTER INSERT ON accounts BEGIN
    UPDATE usage_account_identity_revision SET revision=revision+1 WHERE singleton=1;
END;
CREATE TRIGGER usage_account_identity_account_delete AFTER DELETE ON accounts BEGIN
    UPDATE usage_account_identity_revision SET revision=revision+1 WHERE singleton=1;
END;
CREATE TRIGGER usage_account_identity_account_update AFTER UPDATE OF family,channel_json,label ON accounts
WHEN OLD.family IS NOT NEW.family OR OLD.channel_json IS NOT NEW.channel_json OR OLD.label IS NOT NEW.label BEGIN
    UPDATE usage_account_identity_revision SET revision=revision+1 WHERE singleton=1;
END;
CREATE TABLE quota_model_window_absence (
    account_id TEXT PRIMARY KEY NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    observed_ms INTEGER NOT NULL
);
INSERT INTO reasoning_provenance_revision VALUES(1,0);
INSERT INTO replica_input_revision VALUES(1,0,0,0,0,0);
INSERT INTO usage_account_identity_revision VALUES(1,0);
