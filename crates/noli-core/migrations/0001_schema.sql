-- Baseline schema for 0.1.0. Future migrations append as 0002_<name>.sql.
CREATE TABLE events (
    seq INTEGER PRIMARY KEY,
    -- NULL only for events not tied to a thread (projects, settings).
    thread_id TEXT,
    kind TEXT NOT NULL,
    event_version INTEGER NOT NULL,
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    decided_or_observed TEXT NOT NULL CHECK (decided_or_observed IN ('decided', 'observed')),
    binding_id TEXT,
    process_generation INTEGER,
    native_id TEXT,
    command_id TEXT,
    created_ms INTEGER NOT NULL,
    -- Native IDs are only unique within a binding (section 4, identity rules).
    CHECK (native_id IS NULL OR binding_id IS NOT NULL),
    CHECK (decided_or_observed = 'decided' OR (thread_id IS NOT NULL AND binding_id IS NOT NULL))
) STRICT;
CREATE UNIQUE INDEX events_observed_native ON events (binding_id, native_id)
    WHERE native_id IS NOT NULL;
CREATE INDEX events_thread ON events (thread_id, seq);
CREATE INDEX events_command ON events (command_id) WHERE command_id IS NOT NULL;
CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;
CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;
CREATE TABLE command_receipts (
    command_id TEXT PRIMARY KEY,
    thread_id TEXT,
    created_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE operations (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    binding_id TEXT NOT NULL,
    process_generation INTEGER,
    turn_id TEXT,
    command_id TEXT REFERENCES command_receipts (command_id),
    kind TEXT NOT NULL,
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    idempotent INTEGER NOT NULL CHECK (idempotent IN (0, 1)),
    state TEXT NOT NULL CHECK (state IN (
        'pending', 'dispatch_started', 'succeeded', 'failed', 'abandoned', 'outcome_unknown'
    )),
    error TEXT CHECK (error IS NULL OR json_valid(error)),
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
, held INTEGER NOT NULL DEFAULT 0 CHECK (held IN (0, 1))) STRICT;
CREATE INDEX operations_open ON operations (state, created_ms)
    WHERE state IN ('pending', 'dispatch_started');
CREATE INDEX operations_command ON operations (command_id) WHERE command_id IS NOT NULL;
CREATE TABLE projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    path TEXT NOT NULL UNIQUE,
    is_git INTEGER NOT NULL CHECK (is_git IN (0, 1)),
    default_branch TEXT,
    created_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE bindings (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    native_session_id TEXT NOT NULL,
    resume_handle TEXT NOT NULL CHECK (json_valid(resume_handle)),
    state TEXT NOT NULL CHECK (state IN ('active', 'superseded', 'lost')),
    parent_binding_id TEXT,
    branched_from_entry TEXT,
    leaf_id TEXT,
    leaf_seq INTEGER,
    created_ms INTEGER NOT NULL
, live_turn_id TEXT, live_turn_generation INTEGER) STRICT;
CREATE UNIQUE INDEX bindings_one_active ON bindings (thread_id) WHERE state = 'active';
CREATE INDEX bindings_thread ON bindings (thread_id);
CREATE TABLE entries (
    binding_id TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    parent_id TEXT,
    kind TEXT NOT NULL,
    text TEXT,
    ord INTEGER NOT NULL,
    on_path INTEGER NOT NULL CHECK (on_path IN (0, 1)), effort TEXT, turn_id TEXT,
    PRIMARY KEY (binding_id, entry_id)
) STRICT;
CREATE INDEX entries_order ON entries (binding_id, ord);
CREATE TABLE turns (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    binding_id TEXT NOT NULL,
    text TEXT NOT NULL,
    delivery TEXT NOT NULL CHECK (delivery IN ('prompt', 'steer', 'follow_up')),
    state TEXT NOT NULL CHECK (state IN (
        'pending', 'sent', 'unknown', 'failed', 'completed', 'interrupted'
    )),
    error TEXT,
    -- Set once the agent is known to have the text.
    reached_agent INTEGER NOT NULL DEFAULT 0 CHECK (reached_agent IN (0, 1)),
    -- The agent's user-message entry that echoed this text, once seen.
    user_entry_id TEXT,
    created_ms INTEGER NOT NULL
, context_source TEXT) STRICT;
CREATE INDEX turns_binding ON turns (binding_id, created_ms);
CREATE TABLE input_requests (
    binding_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    process_generation INTEGER,
    title TEXT NOT NULL,
    prompt TEXT NOT NULL CHECK (json_valid(prompt)),
    state TEXT NOT NULL CHECK (state IN ('live', 'answered', 'cancelled', 'expired')),
    answer TEXT,
    created_ms INTEGER NOT NULL, turn_id TEXT,
    PRIMARY KEY (binding_id, request_id)
) STRICT;
CREATE TABLE timeline (
    thread_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    ord INTEGER NOT NULL,
    created_ms INTEGER NOT NULL,
    turn_id TEXT,
    binding_id TEXT NOT NULL,
    entry_id TEXT,
    on_path INTEGER NOT NULL CHECK (on_path IN (0, 1)),
    body TEXT NOT NULL CHECK (json_valid(body)), effort TEXT,
    PRIMARY KEY (thread_id, item_id)
) STRICT;
CREATE INDEX timeline_ord ON timeline (thread_id, ord, item_id);
CREATE INDEX timeline_binding ON timeline (binding_id, ord, item_id);
CREATE TABLE tool_calls (
    binding_id TEXT NOT NULL,
    call_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    PRIMARY KEY (binding_id, call_id)
) STRICT;
CREATE TABLE app_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    settings TEXT NOT NULL CHECK (json_valid(settings))
) STRICT;
CREATE TABLE project_forge (
    project_id TEXT PRIMARY KEY,
    repository TEXT CHECK (repository IS NULL OR json_valid(repository)),
    clone_state TEXT CHECK (clone_state IS NULL OR clone_state IN ('running', 'failed')),
    clone_error TEXT,
    clone_url TEXT,
    -- Settings for the first thread, created once the clone finishes.
    clone_settings TEXT CHECK (clone_settings IS NULL OR json_valid(clone_settings))
) STRICT;
CREATE TABLE project_clone_progress (
    project_id TEXT PRIMARY KEY,
    detail TEXT,
    percent INTEGER
) STRICT;
CREATE TABLE thread_forge (
    thread_id TEXT PRIMARY KEY,
    settled INTEGER NOT NULL DEFAULT 0 CHECK (settled IN (0, 1)),
    settled_ms INTEGER,
    reason TEXT,
    kept_active INTEGER NOT NULL DEFAULT 0 CHECK (kept_active IN (0, 1)),
    auto_settle_disabled INTEGER NOT NULL DEFAULT 0 CHECK (auto_settle_disabled IN (0, 1)),
    archived_ms INTEGER
, snoozed_until_ms INTEGER, review_context TEXT) STRICT;
CREATE INDEX thread_forge_archived ON thread_forge (archived_ms) WHERE archived_ms IS NOT NULL;
CREATE TABLE change_links (
    thread_id TEXT NOT NULL,
    forge TEXT NOT NULL,
    host TEXT NOT NULL,
    repo_key TEXT NOT NULL,
    repository TEXT NOT NULL,
    number INTEGER NOT NULL,
    link TEXT NOT NULL CHECK (link IN ('branch', 'manual')),
    dismissed INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1)),
    linked_ms INTEGER NOT NULL, url TEXT,
    PRIMARY KEY (thread_id, forge, host, repo_key, number)
) STRICT;
CREATE TABLE change_snapshots (
    thread_id TEXT NOT NULL,
    forge TEXT NOT NULL,
    host TEXT NOT NULL,
    repo_key TEXT NOT NULL,
    number INTEGER NOT NULL,
    snapshot TEXT NOT NULL CHECK (json_valid(snapshot)),
    PRIMARY KEY (thread_id, forge, host, repo_key, number)
) STRICT;
CREATE TABLE thread_git (
    thread_id TEXT PRIMARY KEY,
    status TEXT NOT NULL CHECK (json_valid(status))
) STRICT;
CREATE TABLE journal_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    floor INTEGER NOT NULL
) STRICT;
CREATE TABLE revisions (
    aggregate TEXT PRIMARY KEY,
    position INTEGER NOT NULL
) STRICT;
CREATE TABLE rpc_receipts (
    command_id TEXT PRIMARY KEY,
    fingerprint TEXT NOT NULL,
    finished INTEGER NOT NULL DEFAULT 0 CHECK (finished IN (0, 1)),
    succeeded INTEGER NOT NULL DEFAULT 0 CHECK (succeeded IN (0, 1)),
    outcome TEXT CHECK (outcome IS NULL OR json_valid(outcome)),
    created_ms INTEGER NOT NULL,
    finished_ms INTEGER,
    CHECK (finished = 1 OR (succeeded = 0 AND outcome IS NULL AND finished_ms IS NULL))
) STRICT;
CREATE INDEX rpc_receipts_results ON rpc_receipts (finished_ms) WHERE outcome IS NOT NULL;
CREATE TABLE thread_finish (
    thread_id TEXT PRIMARY KEY NOT NULL,
    request_id TEXT NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('settle', 'archive')),
    binding_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK (generation > 0),
    requested_ms INTEGER NOT NULL
);
CREATE TABLE "threads" (
    id TEXT PRIMARY KEY,
    project_id TEXT,
    title TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('draft', 'active', 'archived')),
    workspace_kind TEXT NOT NULL CHECK (workspace_kind IN ('checkout', 'worktree', 'temporary')),
    workspace_path TEXT NOT NULL,
    workspace_branch TEXT,
    approval TEXT NOT NULL,
    model TEXT,
    thinking TEXT,
    created_ms INTEGER NOT NULL,
    last_activity_ms INTEGER NOT NULL,
    unread INTEGER NOT NULL CHECK (unread IN (0, 1)),
    needs_attention INTEGER NOT NULL CHECK (needs_attention IN (0, 1)),
    attention_reason TEXT,
    preview TEXT,
    workspace_base TEXT,
    profile TEXT,
    deleted_ms INTEGER, prewalk TEXT, auto_compaction INTEGER CHECK (auto_compaction IS NULL OR auto_compaction IN (0, 1)), extended_context INTEGER CHECK (extended_context IS NULL OR extended_context IN (0, 1)),
    CHECK ((project_id IS NULL) = (workspace_kind = 'temporary')),
    CHECK (project_id IS NOT NULL OR (workspace_branch IS NULL AND workspace_base IS NULL))
) STRICT;
CREATE TABLE thread_presentation (
    thread_id TEXT PRIMARY KEY REFERENCES threads(id),
    state TEXT NOT NULL
);
CREATE TABLE context_references (
    reference_id TEXT NOT NULL,
    issued INTEGER NOT NULL CHECK (issued IN (0, 1)),
    grant_json TEXT NOT NULL CHECK (json_valid(grant_json)),
    controller_id TEXT NOT NULL,
    expires_ms INTEGER NOT NULL,
    activated INTEGER NOT NULL DEFAULT 0 CHECK (activated IN (0, 1)),
    revoked INTEGER NOT NULL DEFAULT 0 CHECK (revoked IN (0, 1)),
    confirmed_source INTEGER NOT NULL DEFAULT 0 CHECK (confirmed_source IN (0, 1)),
    PRIMARY KEY (reference_id, issued)
) STRICT;
CREATE INDEX context_references_controller ON context_references (issued, controller_id);
CREATE TABLE submitted_references (
    reference_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    PRIMARY KEY (reference_id, turn_id)
) STRICT;
CREATE INDEX submitted_references_turn ON submitted_references(turn_id);
CREATE INDEX turns_thread_delivery_created ON turns (thread_id, delivery, created_ms);
CREATE INDEX input_requests_live_thread ON input_requests (thread_id) WHERE state = 'live';
CREATE TABLE thread_open (
    thread_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    pending_json TEXT NOT NULL CHECK (json_valid(pending_json)),
    state TEXT NOT NULL CHECK (state IN ('pending', 'dismissed', 'created')),
    created_thread_id TEXT,
    PRIMARY KEY (thread_id, request_id)
) STRICT;
CREATE UNIQUE INDEX thread_open_one_pending ON thread_open(thread_id) WHERE state = 'pending';
CREATE TABLE child_rosters (
    thread_id TEXT NOT NULL,
    binding_id TEXT NOT NULL,
    roster TEXT NOT NULL CHECK (json_valid(roster)),
    PRIMARY KEY (thread_id, binding_id)
) STRICT;
CREATE TABLE child_histories (
    thread_id TEXT NOT NULL,
    binding_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    output TEXT NOT NULL CHECK (json_valid(output)), revision TEXT,
    PRIMARY KEY (thread_id, binding_id, agent_id)
) STRICT;
CREATE TABLE forge_ca_policies (
    policy_ref TEXT PRIMARY KEY,
    pem BLOB NOT NULL
);
CREATE TABLE forge_origins (
    origin_id TEXT PRIMARY KEY,
    provider TEXT NOT NULL CHECK (provider IN ('github', 'gitlab')),
    revision INTEGER NOT NULL CHECK (revision > 0),
    ca_policy_ref TEXT REFERENCES forge_ca_policies(policy_ref),
    configuration TEXT NOT NULL CHECK (json_valid(configuration))
);
CREATE TABLE forge_origin_probes (
    origin_id TEXT PRIMARY KEY REFERENCES forge_origins(origin_id),
    checked_ms INTEGER NOT NULL,
    observation TEXT NOT NULL CHECK (json_valid(observation))
);
CREATE TABLE forge_repositories (
    origin_id TEXT NOT NULL REFERENCES forge_origins(origin_id),
    provider_id TEXT NOT NULL,
    path TEXT NOT NULL,
    fetched_ms INTEGER NOT NULL,
    observation TEXT NOT NULL CHECK (json_valid(observation)),
    PRIMARY KEY (origin_id, provider_id)
);
CREATE INDEX forge_repositories_path ON forge_repositories(origin_id, path);
CREATE TABLE project_forge_bindings (
    project_id TEXT NOT NULL,
    remote TEXT NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('fetch', 'push')),
    locator_key TEXT NOT NULL,
    origin_id TEXT NOT NULL REFERENCES forge_origins(origin_id),
    provider_id TEXT,
    PRIMARY KEY (project_id, remote, direction, locator_key),
    FOREIGN KEY (origin_id, provider_id) REFERENCES forge_repositories(origin_id, provider_id)
);
CREATE TABLE thread_forge_bindings (
    thread_id TEXT PRIMARY KEY,
    target TEXT NOT NULL CHECK (json_valid(target)),
    head TEXT NOT NULL CHECK (json_valid(head)),
    branch TEXT NOT NULL
);
CREATE TABLE forge_accounts (
    account_id TEXT PRIMARY KEY,
    origin_id TEXT NOT NULL REFERENCES forge_origins(origin_id),
    authorization_generation INTEGER NOT NULL CHECK(authorization_generation > 0),
    state TEXT NOT NULL CHECK(state IN ('ready','needs_sign_in','revoked')),
    metadata TEXT NOT NULL
);
CREATE INDEX forge_accounts_origin ON forge_accounts(origin_id);
CREATE TABLE forge_actor_bindings (
    origin_id TEXT NOT NULL,
    repository_id TEXT NOT NULL,
    account_id TEXT NOT NULL REFERENCES forge_accounts(account_id),
    generation INTEGER NOT NULL CHECK(generation > 0),
    reference TEXT NOT NULL,
    PRIMARY KEY(origin_id, repository_id)
);
CREATE INDEX project_forge_bindings_repository ON project_forge_bindings(origin_id, provider_id, project_id);
CREATE TABLE forge_mutations (
    operation_id TEXT PRIMARY KEY NOT NULL,
    command_id TEXT NOT NULL UNIQUE,
    thread_id TEXT,
    target_key TEXT NOT NULL,
    identity_json TEXT NOT NULL CHECK(json_valid(identity_json)),
    state TEXT NOT NULL CHECK(state IN ('prepared','dispatched','acknowledged','failed','conflict','unknown')),
    revision INTEGER NOT NULL DEFAULT 0 CHECK(revision >= 0),
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL,
    evidence_json TEXT CHECK(evidence_json IS NULL OR json_valid(evidence_json)),
    detail TEXT,
    CHECK((state = 'acknowledged') = (evidence_json IS NOT NULL))
);
CREATE INDEX forge_mutations_thread ON forge_mutations(thread_id, created_ms, operation_id);
CREATE INDEX forge_mutations_target ON forge_mutations(thread_id, target_key, created_ms, operation_id);
CREATE INDEX forge_mutations_pending ON forge_mutations(created_ms, operation_id) WHERE state IN ('dispatched','unknown');
CREATE TRIGGER forge_mutations_identity_immutable BEFORE UPDATE OF operation_id,command_id,thread_id,target_key,identity_json,created_ms ON forge_mutations
BEGIN SELECT RAISE(ABORT, 'forge mutation identity is immutable'); END;
CREATE TRIGGER forge_mutations_transition BEFORE UPDATE OF state ON forge_mutations
WHEN NOT (
    (OLD.state = 'prepared' AND NEW.state IN ('dispatched','failed','conflict')) OR
    (OLD.state = 'dispatched' AND NEW.state IN ('acknowledged','failed','conflict','unknown')) OR
    (OLD.state = 'unknown' AND NEW.state IN ('acknowledged','conflict','unknown'))
)
BEGIN SELECT RAISE(ABORT, 'invalid forge mutation transition'); END;
CREATE INDEX events_thread_process_generation ON events(thread_id,process_generation);
CREATE TABLE forge_approvals (
    operation_id TEXT PRIMARY KEY NOT NULL REFERENCES forge_mutations(operation_id),
    binding_json TEXT NOT NULL CHECK(json_valid(binding_json)),
    state TEXT NOT NULL CHECK(state IN ('pending','approved','denied','cancelled','revoked','consumed')),
    receipt_json TEXT CHECK(receipt_json IS NULL OR json_valid(receipt_json)),
    consumed_ms INTEGER, owner_subject ANY GENERATED ALWAYS AS (json_extract(binding_json, '$.owner.subject')) VIRTUAL, created_ms INTEGER NOT NULL DEFAULT 0,
    CHECK((state = 'consumed') = (consumed_ms IS NOT NULL)),
    CHECK(state NOT IN ('approved','denied') OR receipt_json IS NOT NULL)
) STRICT;
CREATE INDEX forge_approvals_live_owner_controller ON forge_approvals(
    json_extract(binding_json,'$.owner.controller.controller_id'),
    json_extract(binding_json,'$.owner.controller.generation')) WHERE state IN ('pending','approved');
CREATE INDEX forge_approvals_live_issuer_controller ON forge_approvals(
    json_extract(receipt_json,'$.user.controller.controller_id'),
    json_extract(receipt_json,'$.user.controller.generation')) WHERE state IN ('pending','approved');
CREATE TRIGGER forge_approvals_identity_immutable BEFORE UPDATE OF operation_id,binding_json ON forge_approvals
BEGIN SELECT RAISE(ABORT, 'forge approval identity is immutable'); END;
CREATE TRIGGER forge_approvals_receipt_immutable BEFORE UPDATE OF receipt_json ON forge_approvals
WHEN OLD.receipt_json IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'forge approval receipt is immutable'); END;
CREATE TRIGGER forge_approvals_consumption_immutable BEFORE UPDATE OF consumed_ms ON forge_approvals
WHEN OLD.consumed_ms IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'forge approval consumption time is immutable'); END;
CREATE TRIGGER forge_approvals_transition BEFORE UPDATE OF state ON forge_approvals
WHEN NOT (
    (OLD.state = 'pending' AND NEW.state IN ('approved','denied','cancelled','revoked','consumed')) OR
    (OLD.state = 'approved' AND NEW.state IN ('cancelled','revoked','consumed'))
)
BEGIN SELECT RAISE(ABORT, 'invalid forge approval transition'); END;
CREATE TRIGGER forge_approvals_retained BEFORE DELETE ON forge_approvals
BEGIN SELECT RAISE(ABORT, 'forge approval history cannot be removed'); END;
CREATE TABLE forge_write_grants (
    grant_id TEXT PRIMARY KEY NOT NULL,
    grant_json TEXT NOT NULL CHECK(json_valid(grant_json)),
    consumed INTEGER NOT NULL DEFAULT 0 CHECK(consumed >= 0 AND consumed <= json_extract(grant_json,'$.max_operations')),
    revoked INTEGER NOT NULL DEFAULT 0 CHECK(revoked IN (0,1))
) STRICT;
CREATE INDEX forge_write_grants_owner ON forge_write_grants(json_extract(grant_json,'$.owner.subject'),grant_id);
CREATE INDEX forge_write_grants_live_owner_controller ON forge_write_grants(
    json_extract(grant_json,'$.owner.controller.controller_id'),
    json_extract(grant_json,'$.owner.controller.generation')) WHERE revoked=0;
CREATE INDEX forge_write_grants_live_issuer_controller ON forge_write_grants(
    json_extract(grant_json,'$.issuer.controller.controller_id'),
    json_extract(grant_json,'$.issuer.controller.generation')) WHERE revoked=0;
CREATE TRIGGER forge_write_grants_identity_immutable BEFORE UPDATE OF grant_id,grant_json ON forge_write_grants
BEGIN SELECT RAISE(ABORT, 'forge write grant is immutable'); END;
CREATE TRIGGER forge_write_grants_no_revival BEFORE UPDATE ON forge_write_grants
WHEN NEW.revoked < OLD.revoked OR NEW.consumed < OLD.consumed OR NEW.consumed > OLD.consumed + 1
BEGIN SELECT RAISE(ABORT, 'forge write grant cannot revive or reset its count'); END;
CREATE TRIGGER forge_write_grants_retained BEFORE DELETE ON forge_write_grants
BEGIN SELECT RAISE(ABORT, 'forge write grants cannot be deleted and reissued'); END;
CREATE TABLE forge_write_claims (
    operation_id TEXT PRIMARY KEY NOT NULL REFERENCES forge_approvals(operation_id),
    digest TEXT NOT NULL,
    prepared_revision INTEGER NOT NULL CHECK(prepared_revision >= 0),
    authorization_json TEXT NOT NULL CHECK(json_valid(authorization_json)),
    claimed_ms INTEGER NOT NULL
) STRICT;
CREATE TRIGGER forge_write_claims_immutable BEFORE UPDATE ON forge_write_claims
BEGIN SELECT RAISE(ABORT, 'forge write claim is immutable'); END;
CREATE TRIGGER forge_write_claims_retained BEFORE DELETE ON forge_write_claims
BEGIN SELECT RAISE(ABORT, 'forge write claims retain send history'); END;
CREATE TABLE forge_approval_controller_revocations (
    controller_id TEXT NOT NULL,
    generation TEXT NOT NULL,
    PRIMARY KEY(controller_id,generation)
) STRICT;
CREATE TRIGGER forge_approval_controller_no_revival BEFORE UPDATE ON forge_approval_controller_revocations
BEGIN SELECT RAISE(ABORT, 'forge controller revocation cannot regress'); END;
CREATE TRIGGER forge_approval_controller_retained BEFORE DELETE ON forge_approval_controller_revocations
BEGIN SELECT RAISE(ABORT, 'forge controller revocation cannot be removed'); END;
CREATE TABLE forge_approval_projection (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    revision INTEGER NOT NULL CHECK(revision>=0)
) STRICT;
CREATE TRIGGER forge_approvals_insert_revision AFTER INSERT ON forge_approvals
BEGIN UPDATE forge_approval_projection SET revision=revision+1 WHERE singleton=1; END;
CREATE TRIGGER forge_approvals_update_revision AFTER UPDATE ON forge_approvals
BEGIN UPDATE forge_approval_projection SET revision=revision+1 WHERE singleton=1; END;
CREATE TRIGGER forge_grants_insert_revision AFTER INSERT ON forge_write_grants
BEGIN UPDATE forge_approval_projection SET revision=revision+1 WHERE singleton=1; END;
CREATE TRIGGER forge_grants_update_revision AFTER UPDATE ON forge_write_grants
BEGIN UPDATE forge_approval_projection SET revision=revision+1 WHERE singleton=1; END;
CREATE TRIGGER forge_mutations_update_revision AFTER UPDATE ON forge_mutations
WHEN EXISTS(SELECT 1 FROM forge_approvals WHERE operation_id=NEW.operation_id)
BEGIN UPDATE forge_approval_projection SET revision=revision+1 WHERE singleton=1; END;
CREATE TABLE forge_issue_drafts (
    id TEXT PRIMARY KEY NOT NULL,
    scope_key TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    draft_json TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);
CREATE INDEX forge_issue_drafts_scope ON forge_issue_drafts(scope_key, id);
CREATE TABLE task_attempts (
    attempt_id TEXT PRIMARY KEY NOT NULL,
    task_key TEXT NOT NULL,
    role TEXT NOT NULL,
    start_slot INTEGER NOT NULL DEFAULT 1 CHECK (start_slot IN (0,1)),
    project_id TEXT NOT NULL,
    thread_id TEXT UNIQUE NOT NULL,
    phase TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    record_json TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);
CREATE UNIQUE INDEX task_attempt_start_slot ON task_attempts(task_key, project_id, role)
    WHERE start_slot=1;
CREATE INDEX task_attempt_issue_history ON task_attempts(task_key, created_ms, attempt_id);
CREATE TABLE task_issue_aliases (
    alias_key TEXT PRIMARY KEY NOT NULL,
    task_key TEXT NOT NULL
);
CREATE INDEX task_issue_aliases_task ON task_issue_aliases(task_key);
CREATE TABLE task_issue_snapshots (
    attempt_id TEXT NOT NULL REFERENCES task_attempts(attempt_id),
    sequence INTEGER NOT NULL CHECK(sequence >= 0),
    record_json TEXT NOT NULL,
    PRIMARY KEY(attempt_id, sequence)
);
CREATE TABLE task_snapshot_heads (
    attempt_id TEXT PRIMARY KEY REFERENCES task_attempts(attempt_id),
    status_json TEXT NOT NULL
);
CREATE TABLE task_snapshot_changes (
    attempt_id TEXT NOT NULL REFERENCES task_attempts(attempt_id),
    sequence INTEGER NOT NULL CHECK(sequence > 0),
    record_json TEXT NOT NULL,
    event_seq INTEGER REFERENCES events(seq),
    PRIMARY KEY(attempt_id, sequence)
);
CREATE TABLE task_snapshot_receipts (
    attempt_id TEXT NOT NULL REFERENCES task_attempts(attempt_id),
    request_sequence INTEGER NOT NULL CHECK(request_sequence > 0),
    outcome_hash TEXT NOT NULL,
    PRIMARY KEY(attempt_id, request_sequence)
);
CREATE TRIGGER task_issue_snapshots_no_update BEFORE UPDATE ON task_issue_snapshots
BEGIN SELECT RAISE(ABORT, 'Issue snapshots are immutable'); END;
CREATE TRIGGER task_issue_snapshots_no_delete BEFORE DELETE ON task_issue_snapshots
BEGIN SELECT RAISE(ABORT, 'Issue snapshots are immutable'); END;
CREATE TRIGGER task_snapshot_changes_no_update BEFORE UPDATE OF attempt_id,sequence,record_json ON task_snapshot_changes
BEGIN SELECT RAISE(ABORT, 'Issue changes are immutable'); END;
CREATE TRIGGER task_snapshot_changes_publication_immutable BEFORE UPDATE OF event_seq ON task_snapshot_changes
WHEN OLD.event_seq IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'Issue change publication is immutable'); END;
CREATE TABLE task_admissions (
    attempt_id TEXT PRIMARY KEY,
    task_key TEXT NOT NULL,
    workspace_key TEXT NOT NULL,
    role TEXT NOT NULL CHECK(role IN ('writer','reviewer','researcher')),
    state TEXT NOT NULL CHECK(state IN ('reserved','active','stopping','recovery_required','stopped','released')),
    revision INTEGER NOT NULL DEFAULT 1 CHECK(revision > 0),
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);
CREATE UNIQUE INDEX task_admissions_writer ON task_admissions(task_key,workspace_key)
WHERE role='writer' AND state IN ('reserved','active','stopping','recovery_required');
CREATE INDEX task_admissions_task ON task_admissions(task_key,attempt_id);
CREATE TABLE task_admission_delegations (
    attempt_id TEXT PRIMARY KEY REFERENCES task_admissions(attempt_id),
    association_json TEXT NOT NULL,
    domain_id TEXT NOT NULL,
    controller_id TEXT NOT NULL,
    coordinator_id TEXT NOT NULL
);
CREATE TABLE task_handoffs (
    handoff_id TEXT PRIMARY KEY,
    local_attempt_id TEXT NOT NULL REFERENCES task_attempts(attempt_id),
    source_server TEXT NOT NULL,
    source_attempt_id TEXT NOT NULL,
    destination_server TEXT NOT NULL,
    destination_attempt_id TEXT NOT NULL,
    record_json TEXT NOT NULL,
    peer_machine_id TEXT NOT NULL,
    peer_recorded INTEGER NOT NULL DEFAULT 0 CHECK(peer_recorded IN (0,1)),
    created_ms INTEGER NOT NULL, continue_request_json TEXT,
    UNIQUE(source_server,source_attempt_id,destination_server,destination_attempt_id)
);
CREATE INDEX task_handoffs_attempt ON task_handoffs(local_attempt_id,created_ms,handoff_id);
CREATE INDEX task_handoffs_source ON task_handoffs(source_attempt_id,created_ms,handoff_id);
CREATE INDEX task_handoffs_destination ON task_handoffs(destination_attempt_id,created_ms,handoff_id);
CREATE TABLE task_acceptance_provenance (
    attempt_id TEXT PRIMARY KEY REFERENCES task_attempts(attempt_id),
    admission_revision INTEGER NOT NULL CHECK(admission_revision > 0),
    record_json TEXT NOT NULL,
    observed_ms INTEGER NOT NULL
);
CREATE TABLE task_watch_consumers (
    consumer TEXT PRIMARY KEY,
    sequence INTEGER NOT NULL CHECK(sequence >= 0)
);
CREATE TABLE task_watch_wakes (
    wake_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    claimed_ms INTEGER NOT NULL,
    last_sequence INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('claimed','sent','unknown','cancelled'))
, urgent INTEGER NOT NULL DEFAULT 0 CHECK(urgent IN (0,1)));
CREATE INDEX task_watch_wake_budget ON task_watch_wakes(thread_id,claimed_ms);
CREATE TABLE task_watch_allowlist (
    project_id TEXT PRIMARY KEY REFERENCES projects(id),
    users_json TEXT NOT NULL
);
CREATE TABLE task_progress_policy (
    attempt_id TEXT PRIMARY KEY NOT NULL REFERENCES task_attempts(attempt_id),
    policy TEXT NOT NULL CHECK(policy IN ('off','ask','scoped_grant')),
    revision INTEGER NOT NULL DEFAULT 0 CHECK(revision >= 0)
);
CREATE TABLE task_publications (
    attempt_id TEXT NOT NULL REFERENCES task_attempts(attempt_id),
    kind TEXT NOT NULL CHECK(kind IN ('progress','outcome')),
    association_json TEXT NOT NULL CHECK(json_valid(association_json)),
    revision INTEGER NOT NULL DEFAULT 0 CHECK(revision >= 0),
    event_revision INTEGER NOT NULL CHECK(event_revision >= 0),
    admission_revision INTEGER NOT NULL CHECK(admission_revision > 0),
    status TEXT NOT NULL CHECK(status IN ('awaiting_approval','denied','pending','published','reconciliation_required','conflict')),
    desired_body TEXT NOT NULL,
    desired_digest TEXT NOT NULL,
    published_body TEXT,
    comment_json TEXT CHECK(comment_json IS NULL OR json_valid(comment_json)),
    author_id TEXT,
    command_id TEXT NOT NULL UNIQUE,
    operation_id TEXT UNIQUE REFERENCES forge_mutations(operation_id),
    updated_ms INTEGER NOT NULL,
    PRIMARY KEY(attempt_id,kind),
    CHECK((comment_json IS NULL) = (author_id IS NULL)),
    CHECK(status <> 'published' OR (comment_json IS NOT NULL AND published_body IS NOT NULL))
);
CREATE TRIGGER task_publication_identity_immutable
BEFORE UPDATE OF attempt_id,kind,association_json ON task_publications
BEGIN SELECT RAISE(ABORT, 'task publication identity is immutable'); END;
CREATE INDEX task_publications_pending ON task_publications(updated_ms,attempt_id,kind)
WHERE status IN ('awaiting_approval','pending','reconciliation_required');
CREATE TABLE task_dispatcher_projects (
    project_id TEXT PRIMARY KEY NOT NULL,
    policy_json TEXT NOT NULL,
    epoch INTEGER NOT NULL DEFAULT 1 CHECK(epoch > 0),
    stopped INTEGER NOT NULL DEFAULT 1 CHECK(stopped IN (0,1))
, error TEXT, retry_count INTEGER NOT NULL DEFAULT 0 CHECK(retry_count >= 0));
CREATE TABLE task_dispatcher_items (
    project_id TEXT NOT NULL REFERENCES task_dispatcher_projects(project_id),
    issue_key TEXT NOT NULL,
    issue_json TEXT NOT NULL,
    observation_json TEXT NOT NULL,
    observed_ms INTEGER NOT NULL,
    created_ms INTEGER NOT NULL,
    state TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1 CHECK(revision > 0),
    attempt_id TEXT,
    updated_ms INTEGER NOT NULL,
    retry_after_ms INTEGER,
    detail TEXT,
    PRIMARY KEY(project_id,issue_key)
);
CREATE INDEX task_dispatcher_selection ON task_dispatcher_items(project_id,state,created_ms,issue_key);
CREATE TABLE task_dispatcher_reservations (
    id TEXT PRIMARY KEY NOT NULL,
    project_id TEXT NOT NULL,
    issue_key TEXT NOT NULL,
    epoch INTEGER NOT NULL,
    item_revision INTEGER NOT NULL,
    day_start_ms INTEGER NOT NULL,
    model TEXT NOT NULL,
    reserved_usd_micros INTEGER NOT NULL CHECK(reserved_usd_micros > 0),
    actual_usd_micros INTEGER CHECK(actual_usd_micros >= 0),
    usage_complete INTEGER NOT NULL DEFAULT 0 CHECK(usage_complete IN (0,1)),
    active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0,1)),
    workspace_held INTEGER NOT NULL DEFAULT 1 CHECK(workspace_held IN (0,1)),
    attempt_id TEXT UNIQUE,
    created_ms INTEGER NOT NULL,
    FOREIGN KEY(project_id,issue_key) REFERENCES task_dispatcher_items(project_id,issue_key)
);
CREATE UNIQUE INDEX task_dispatcher_one_admission ON task_dispatcher_reservations(project_id,issue_key) WHERE active=1;
CREATE INDEX task_dispatcher_daily_budget ON task_dispatcher_reservations(project_id,day_start_ms,model);
CREATE TABLE task_coordination_domains (
    domain_id TEXT PRIMARY KEY NOT NULL,
    repository_key TEXT NOT NULL,
    coordinator_id TEXT NOT NULL,
    request_json TEXT NOT NULL,
    record_json TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision > 0),
    stopped_ms INTEGER,
    created_ms INTEGER NOT NULL
);
CREATE INDEX task_coordination_repository ON task_coordination_domains(repository_key,created_ms,domain_id);
CREATE TABLE task_coordination_observations (
    domain_id TEXT PRIMARY KEY NOT NULL,
    repository_key TEXT NOT NULL,
    coordinator_id TEXT NOT NULL,
    record_json TEXT NOT NULL,
    observed_ms INTEGER NOT NULL
);
CREATE INDEX task_coordination_observed_repository ON task_coordination_observations(repository_key,observed_ms,domain_id);
CREATE TABLE task_coordination_bindings (
    attempt_id TEXT PRIMARY KEY NOT NULL,
    repository_key TEXT NOT NULL,
    selection_json TEXT NOT NULL,
    record_json TEXT NOT NULL
);
CREATE TABLE task_coordination_known (
    domain_id TEXT PRIMARY KEY NOT NULL,
    repository_key TEXT NOT NULL,
    selection_json TEXT NOT NULL
);
CREATE INDEX task_coordination_known_repository ON task_coordination_known(repository_key);
CREATE TABLE forge_proxy_grants (
    grant_id TEXT PRIMARY KEY NOT NULL,
    peer TEXT NOT NULL,
    account_id TEXT NOT NULL,
    expires_ms INTEGER NOT NULL,
    revoked_ms INTEGER,
    grant_json TEXT NOT NULL
);
CREATE INDEX forge_proxy_grants_peer ON forge_proxy_grants(peer, grant_id);
CREATE TABLE forge_proxy_operations (
    operation_id TEXT PRIMARY KEY NOT NULL REFERENCES forge_mutations(operation_id),
    grant_id TEXT NOT NULL REFERENCES forge_proxy_grants(grant_id),
    caller_json TEXT NOT NULL
);
CREATE TRIGGER forge_proxy_grants_immutable BEFORE UPDATE OF grant_id,peer,account_id,expires_ms,grant_json ON forge_proxy_grants
BEGIN SELECT RAISE(ABORT, 'forge proxy grant scope is immutable'); END;
CREATE TRIGGER forge_proxy_grants_revocation BEFORE UPDATE OF revoked_ms ON forge_proxy_grants
WHEN OLD.revoked_ms IS NOT NULL AND NEW.revoked_ms IS NOT OLD.revoked_ms
BEGIN SELECT RAISE(ABORT, 'forge proxy revocation is permanent'); END;
CREATE TRIGGER forge_proxy_operations_immutable BEFORE UPDATE ON forge_proxy_operations
BEGIN SELECT RAISE(ABORT, 'forge proxy provenance is immutable'); END;
CREATE TRIGGER forge_proxy_operations_retained BEFORE DELETE ON forge_proxy_operations
BEGIN SELECT RAISE(ABORT, 'forge proxy provenance is retained'); END;
CREATE TABLE forge_proxy_routes (
    thread_id TEXT PRIMARY KEY NOT NULL REFERENCES threads(id),
    revision INTEGER NOT NULL CHECK(revision > 0),
    route_json TEXT CHECK(route_json IS NULL OR json_valid(route_json))
);
CREATE TABLE task_schedules (
    id TEXT PRIMARY KEY,
    machine_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision > 0),
    creator_scope TEXT NOT NULL,
    spec_json TEXT NOT NULL,
    paused INTEGER NOT NULL CHECK(paused IN (0,1)),
    deleted INTEGER NOT NULL DEFAULT 0 CHECK(deleted IN (0,1)),
    next_ms INTEGER,
    created_ms INTEGER NOT NULL
);
CREATE INDEX task_schedules_due ON task_schedules(machine_id,next_ms) WHERE paused=0 AND deleted=0;
CREATE TABLE task_schedule_runs (
    id TEXT PRIMARY KEY,
    schedule_id TEXT NOT NULL REFERENCES task_schedules(id),
    schedule_revision INTEGER NOT NULL,
    spec_json TEXT NOT NULL,
    creator_scope TEXT NOT NULL,
    manual INTEGER NOT NULL CHECK(manual IN (0,1)),
    scheduled_ms INTEGER NOT NULL,
    recorded_ms INTEGER NOT NULL,
    started_ms INTEGER,
    ended_ms INTEGER,
    state TEXT NOT NULL,
    thread_id TEXT NOT NULL UNIQUE,
    command_id TEXT NOT NULL UNIQUE,
    turn_id TEXT NOT NULL UNIQUE,
    native_binding_id TEXT,
    native_goal_id TEXT,
    detail TEXT,
    observed_cost_usd REAL
);
CREATE UNIQUE INDEX task_schedule_occurrence ON task_schedule_runs(schedule_id,schedule_revision,scheduled_ms) WHERE manual=0;
CREATE TABLE task_schedule_wakes (
    machine_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    trigger_key TEXT NOT NULL,
    due_ms INTEGER NOT NULL,
    PRIMARY KEY(machine_id,project_id,trigger_key)
);
CREATE TABLE task_schedule_due (
    id TEXT PRIMARY KEY,
    machine_id TEXT NOT NULL,
    target_json TEXT NOT NULL,
    scheduled_ms INTEGER NOT NULL,
    observed_ms INTEGER NOT NULL,
    acknowledged INTEGER NOT NULL DEFAULT 0 CHECK(acknowledged IN (0,1))
, kind TEXT GENERATED ALWAYS AS (json_extract(target_json, '$.kind')) VIRTUAL);
CREATE TABLE forge_decompositions (
    operation_id TEXT PRIMARY KEY NOT NULL REFERENCES forge_mutations(operation_id),
    approval_digest TEXT NOT NULL,
    batch_json TEXT NOT NULL CHECK(json_valid(batch_json)),
    admitted_ms INTEGER,
    revoked INTEGER NOT NULL DEFAULT 0 CHECK(revoked IN (0,1))
);
CREATE TABLE forge_decomposition_steps (
    parent_id TEXT NOT NULL REFERENCES forge_decompositions(operation_id),
    ordinal INTEGER NOT NULL CHECK(ordinal >= 0 AND ordinal < 20),
    item_id TEXT NOT NULL,
    step TEXT NOT NULL CHECK(step IN ('create','link')),
    operation_id TEXT NOT NULL UNIQUE,
    PRIMARY KEY(parent_id, ordinal, step),
    UNIQUE(parent_id, item_id, step)
);
CREATE TRIGGER forge_decomposition_immutable
BEFORE UPDATE OF operation_id,approval_digest,batch_json ON forge_decompositions
BEGIN SELECT RAISE(ABORT, 'decomposition identity is immutable'); END;
CREATE TRIGGER forge_decomposition_no_refund
BEFORE UPDATE OF admitted_ms,revoked ON forge_decompositions
WHEN (OLD.admitted_ms IS NOT NULL AND NEW.admitted_ms IS NOT OLD.admitted_ms)
    OR NEW.revoked < OLD.revoked
BEGIN SELECT RAISE(ABORT, 'decomposition authority cannot be replayed'); END;
CREATE TRIGGER forge_decomposition_steps_immutable
BEFORE UPDATE ON forge_decomposition_steps
BEGIN SELECT RAISE(ABORT, 'decomposition step identity is immutable'); END;
CREATE TRIGGER forge_mutations_approval_required BEFORE UPDATE OF state ON forge_mutations
WHEN NEW.state = 'dispatched' AND NOT (
    EXISTS (
        SELECT 1 FROM forge_write_claims c JOIN forge_approvals a USING(operation_id)
        WHERE c.operation_id = NEW.operation_id AND c.prepared_revision = OLD.revision
          AND a.state = 'consumed' AND c.digest = json_extract(a.binding_json,'$.digest')
    ) OR EXISTS (
        SELECT 1 FROM forge_decomposition_steps s
        JOIN forge_decompositions d ON d.operation_id = s.parent_id
        JOIN forge_write_claims c ON c.operation_id = d.operation_id
        JOIN forge_approvals a ON a.operation_id = d.operation_id
        JOIN forge_mutations p ON p.operation_id = d.operation_id
        WHERE s.operation_id = NEW.operation_id AND d.admitted_ms IS NOT NULL AND d.revoked = 0
          AND a.state = 'consumed' AND d.approval_digest = c.digest
          AND c.digest = json_extract(a.binding_json,'$.digest')
          AND p.state IN ('dispatched','unknown')
    )
)
BEGIN SELECT RAISE(ABORT, 'forge dispatch requires atomic capability consumption'); END;
CREATE INDEX task_dispatcher_items_attempt ON task_dispatcher_items(attempt_id);
CREATE INDEX task_schedule_history ON task_schedule_runs(schedule_id,recorded_ms DESC,id DESC);
CREATE TABLE message_queues (
    thread_id TEXT PRIMARY KEY REFERENCES threads(id),
    state TEXT NOT NULL
);
CREATE TABLE "journal" (
    position INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL CHECK (kind IN (
        'project', 'project_removed', 'thread', 'timeline', 'settings', 'clone_finished', 'queued'
    )),
    thread_id TEXT,
    project_id TEXT,
    item_id TEXT,
    created_ms INTEGER NOT NULL,
    queue_json TEXT
) STRICT;
CREATE INDEX journal_thread ON journal (thread_id, position) WHERE thread_id IS NOT NULL;
CREATE INDEX journal_kind ON journal (kind, position);
CREATE TABLE accepted_effects (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    is_prompt INTEGER NOT NULL CHECK (is_prompt IN (0, 1)),
    held INTEGER NOT NULL DEFAULT 0 CHECK (held IN (0, 1)),
    created_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX accepted_effects_pending ON accepted_effects(thread_id, created_ms);
CREATE INDEX accepted_effects_held ON accepted_effects(thread_id) WHERE held=1;
CREATE INDEX events_thread_kind ON events (thread_id, kind, created_ms);
CREATE TABLE task_snapshot_pending (
    thread_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY (thread_id, seq)
) STRICT;
CREATE INDEX thread_open_created ON thread_open (created_thread_id) WHERE state = 'created';
CREATE INDEX context_references_pending ON context_references (issued, expires_ms)
    WHERE activated = 0 AND revoked = 0;
CREATE INDEX task_schedule_due_queue ON task_schedule_due (machine_id, kind DESC, observed_ms, id)
    WHERE acknowledged = 0;
CREATE INDEX task_schedule_due_retired ON task_schedule_due (observed_ms) WHERE acknowledged = 1 AND kind = 'schedule';
CREATE INDEX task_schedule_runs_state ON task_schedule_runs (state, schedule_id);
CREATE INDEX threads_project_worktrees ON threads (project_id, workspace_path) WHERE workspace_kind = 'worktree';
CREATE INDEX task_attempt_project_phase ON task_attempts (project_id, phase, thread_id);
CREATE INDEX task_dispatcher_items_order ON task_dispatcher_items (project_id, created_ms, issue_key);
CREATE INDEX task_dispatcher_reservations_held ON task_dispatcher_reservations (project_id)
    WHERE workspace_held = 1 AND attempt_id IS NULL;
CREATE INDEX task_dispatcher_reservations_open ON task_dispatcher_reservations (project_id)
    WHERE active = 1 OR usage_complete = 0;
CREATE INDEX task_dispatcher_reservations_released ON task_dispatcher_reservations (project_id, day_start_ms)
    WHERE attempt_id IS NULL AND active = 0 AND usage_complete = 1;
CREATE INDEX task_dispatcher_reservations_item ON task_dispatcher_reservations (project_id, issue_key);
CREATE INDEX task_dispatcher_items_closed ON task_dispatcher_items (project_id, observed_ms)
    WHERE attempt_id IS NULL AND state = 'ineligible';
CREATE INDEX task_attempt_unsettled ON task_attempts (created_ms, attempt_id)
    WHERE phase NOT IN ('active', 'compensated');
CREATE INDEX task_schedule_wakes_due ON task_schedule_wakes(machine_id,due_ms);
CREATE TABLE task_watches (
    watch_id TEXT PRIMARY KEY,
    attempt_id TEXT,
    thread_id TEXT REFERENCES threads(id),
    owner_key TEXT NOT NULL,
    target_key TEXT NOT NULL,
    record_json TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision > 0),
    state TEXT NOT NULL CHECK(state IN ('active','paused','offline','failed','cancelled','terminal','validating')),
    due_ms INTEGER NOT NULL,
    UNIQUE(owner_key,target_key)
);
CREATE TABLE task_watch_events (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    watch_id TEXT NOT NULL REFERENCES task_watches(watch_id),
    revision INTEGER NOT NULL,
    event_key TEXT NOT NULL,
    event_json TEXT NOT NULL,
    thread_id TEXT,
    observed_ms INTEGER NOT NULL,
    wake_id TEXT,
    wake_state TEXT NOT NULL DEFAULT 'pending' CHECK(wake_state IN ('pending','claimed','cancelled','attention')),
    UNIQUE(watch_id,revision,event_key)
);
CREATE INDEX task_watches_thread_attempt ON task_watches(thread_id,attempt_id,watch_id);
CREATE INDEX task_watches_attempt_state ON task_watches(attempt_id,state);
CREATE INDEX task_watches_project ON task_watches(json_extract(record_json,'$.project_id'));
CREATE INDEX task_watch_pending ON task_watch_events(thread_id,wake_state,observed_ms);
CREATE INDEX task_watch_events_pending_threads ON task_watch_events(wake_state,thread_id,observed_ms);
CREATE INDEX task_watch_events_watch_state ON task_watch_events(watch_id,wake_state);
CREATE TABLE queued_message_identities (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES threads(id),
    accepted_seq INTEGER NOT NULL
) STRICT;
CREATE INDEX queued_message_identities_thread ON queued_message_identities(thread_id, accepted_seq);
CREATE INDEX operations_turn ON operations(thread_id, turn_id) WHERE turn_id IS NOT NULL;
CREATE INDEX events_effect_identity ON events(json_extract(payload, '$.id')) WHERE kind = 'effect.accepted';
CREATE INDEX operations_thread_pending ON operations(thread_id, held, created_ms) WHERE state='pending';
CREATE INDEX turns_thread_unknown ON turns (thread_id) WHERE state = 'unknown';
CREATE INDEX operations_thread_state ON operations (thread_id, state);
CREATE INDEX threads_live_activity ON threads (last_activity_ms DESC, id)
    WHERE state <> 'archived' AND deleted_ms IS NULL;
CREATE INDEX change_links_thread_order ON change_links (thread_id, linked_ms, number);
CREATE INDEX forge_mutations_created ON forge_mutations (created_ms, operation_id);
CREATE INDEX forge_approvals_pending ON forge_approvals (operation_id) WHERE state = 'pending';
CREATE TRIGGER forge_approvals_created_immutable BEFORE UPDATE OF created_ms ON forge_approvals
BEGIN SELECT RAISE(ABORT, 'forge approval creation time is immutable'); END;
CREATE INDEX forge_approvals_subject ON forge_approvals (owner_subject, created_ms, operation_id);
CREATE INDEX task_watches_due ON task_watches (due_ms, watch_id) WHERE state IN ('active', 'offline');
CREATE INDEX task_watches_validating ON task_watches (watch_id) WHERE state = 'validating';
CREATE INDEX turns_thread_created ON turns (thread_id, created_ms);
CREATE INDEX timeline_attachments ON timeline (item_id)
    WHERE item_id >= 'attachment:' AND item_id < 'attachment;';
CREATE INDEX task_coordination_bindings_repository ON task_coordination_bindings (repository_key);
CREATE INDEX task_snapshot_changes_event ON task_snapshot_changes (event_seq);
CREATE INDEX task_watch_events_watch_sequence ON task_watch_events(watch_id,sequence);
CREATE INDEX task_watches_agent_thread ON task_watches(thread_id,watch_id) WHERE json_extract(record_json,'$.agent_until') IS NOT NULL;
CREATE INDEX task_watches_agent_finished ON task_watches(due_ms,watch_id) WHERE state IN ('terminal','cancelled','failed','paused') AND json_extract(record_json,'$.agent_until') IS NOT NULL;
CREATE INDEX timeline_prompts ON timeline (thread_id, ord, item_id)
    WHERE json_extract(body, '$.kind') = 'prompt';
INSERT INTO journal_meta VALUES(1,0);
INSERT INTO forge_origins VALUES('https://github.com','github',1,NULL,'{"id":"https://github.com","provider":"github","web_base":"https://github.com","rest_base":"https://api.github.com","graphql_base":"https://api.github.com/graphql","ca_policy":null,"revision":1}');
INSERT INTO forge_origins VALUES('https://gitlab.com','gitlab',1,NULL,'{"id":"https://gitlab.com","provider":"gitlab","web_base":"https://gitlab.com","rest_base":"https://gitlab.com/api/v4","graphql_base":"https://gitlab.com/api/graphql","ca_policy":null,"revision":1}');
INSERT INTO forge_approval_projection VALUES(1,0);
INSERT INTO sqlite_sequence VALUES('journal',0);
INSERT INTO sqlite_sequence VALUES('task_watch_events',0);
