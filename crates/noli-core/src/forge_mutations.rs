//! Durable forge journal, independent of expiring RPC outcomes and disposable caches.
use noli_ui_api::{ForgeMutationCursor, ForgeMutationPage, ForgeMutationEvidence, ForgeMutationIdentity, ForgeMutationRecord, ForgeMutationState, ForgeResourceHandle, ForgeResourceId};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use crate::{Core, CoreError};

type Result<T, E = CoreError> = std::result::Result<T, E>;
fn state_name(state: ForgeMutationState) -> &'static str {
    match state { ForgeMutationState::Prepared => "prepared", ForgeMutationState::Dispatched => "dispatched", ForgeMutationState::Acknowledged => "acknowledged", ForgeMutationState::Failed => "failed", ForgeMutationState::Conflict => "conflict", ForgeMutationState::Unknown => "unknown" }
}

fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<ForgeMutationRecord> {
    fn json<T: serde::de::DeserializeOwned>(value: String, column: usize) -> rusqlite::Result<T> {
        serde_json::from_str(&value).map_err(|e| rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, Box::new(e)))
    }
    let state = match row.get::<_, String>(1)?.as_str() {
        "prepared" => ForgeMutationState::Prepared, "dispatched" => ForgeMutationState::Dispatched,
        "acknowledged" => ForgeMutationState::Acknowledged, "failed" => ForgeMutationState::Failed,
        "conflict" => ForgeMutationState::Conflict, "unknown" => ForgeMutationState::Unknown,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    let revision = u64::try_from(row.get::<_, i64>(2)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Integer,
            Box::new(error),
        )
    })?;
    Ok(ForgeMutationRecord {
        identity: json(row.get(0)?, 0)?,
        state,
        revision,
        created_ms: row.get(3)?,
        updated_ms: row.get(4)?,
        evidence: row
            .get::<_, Option<String>>(5)?
            .map(|v| json(v, 5))
            .transpose()?,
        detail: row.get(6)?,
    })
}
macro_rules! select_record {
    ($suffix:literal) => { concat!("SELECT identity_json,state,revision,created_ms,updated_ms,evidence_json,detail, length(CAST(identity_json AS BLOB))+coalesce(length(CAST(evidence_json AS BLOB)),0)+6*coalesce(length(CAST(detail AS BLOB)),0)+2048 FROM forge_mutations ", $suffix) };
}
pub(crate) fn load(conn: &rusqlite::Connection, id: &str) -> Result<Option<ForgeMutationRecord>> {
    Ok(conn.prepare_cached(select_record!("WHERE operation_id=?1"))?.query_row([id], decode).optional()?)
}
fn target_key(target: &ForgeResourceHandle) -> Result<String> {
    let (kind, id, related) = match &target.resource {
        ForgeResourceId::Github { id, .. } => ("github", id.as_str(), ""),
        ForgeResourceId::Gitlab { id, .. } => ("gitlab", id.as_str(), ""),
        ForgeResourceId::GithubNode { node_id } => ("github_node", node_id.as_str(), ""),
        ForgeResourceId::GitlabDiscussion { discussion_id } => ("gitlab_discussion", discussion_id.as_str(), ""),
        ForgeResourceId::GitlabRelease { tag_name } => ("gitlab_release", tag_name.as_str(), ""),
        ForgeResourceId::GitlabBoardItem { board_id, issue_id } => ("gitlab_board_item", board_id.as_str(), issue_id.as_str()),
        ForgeResourceId::GithubTag { name } => ("github_tag", name.as_str(), ""),
        ForgeResourceId::GitlabTag { name } => ("gitlab_tag", name.as_str(), ""),
    };
    Ok(serde_json::to_string(&(&target.origin, &target.account, &target.repository, target.kind, kind, id, related))?)
}
fn page(rows: &mut rusqlite::Rows<'_>, target: Option<&ForgeResourceHandle>) -> Result<ForgeMutationPage> {
    let mut operations = Vec::with_capacity(32);
    let mut bytes = 2048usize;
    let mut last = None;
    while let Some(row) = rows.next()? {
        let size = usize::try_from(row.get::<_, i64>(7)?)
            .map_err(|_| CoreError::Corrupt("Invalid stored journal row size.".into()))?;
        if operations.len() == 32 || bytes.saturating_add(size) > 1024 * 1024 {
            if operations.is_empty() { return Err(CoreError::Corrupt("Journal row exceeds the page byte bound.".into())); }
            return Ok(ForgeMutationPage { operations, next: last });
        }
        let record = decode(row)?;
        if let Some(target) = target {
            target.validate_for(&record.identity.context).map_err(|message| CoreError::InvalidInput(message.into()))?;
            if !target.same_resource(&record.identity.target) { return Err(CoreError::InvalidInput("Resource node identity differs from the durable target.".into())); }
        }
        bytes += size;
        last = Some(ForgeMutationCursor { created_ms: record.created_ms, operation_id: record.identity.operation_id.clone() });
        operations.push(record);
    }
    Ok(ForgeMutationPage { operations, next: None })
}
fn evidence_matches(identity: &ForgeMutationIdentity, evidence: &ForgeMutationEvidence) -> bool {
    use noli_ui_api::{ForgeMutationPayload as P, ForgeMutationEvidence as E};
    match (&identity.payload, evidence) {
        (P::Issue { mutation }, E::Issue { evidence }) => evidence.matches(mutation, identity),
        (P::WorkItem { mutation }, E::WorkItem { evidence }) => evidence.matches(mutation, identity),
        (P::Metadata { mutation }, E::Metadata { evidence }) => evidence.matches(mutation),
        (P::Projects { operation }, E::Projects { evidence }) => evidence.matches(operation),
        (P::Ci { action }, E::Ci { evidence }) => evidence.matches(action, &identity.context),
        (P::Release { operation }, E::ReleaseOperation(observed)) => operation.matches_evidence(observed),
        (P::Variables { operation }, E::Variable { target }) => operation.target() == target,
        (P::RepositoryAdmin { operation }, E::RepositoryAdmin { evidence }) => operation.matches_evidence(identity, evidence),
        (P::Distribution { operation }, E::Distribution { evidence }) => *operation == evidence.operation
            && evidence.deleted == !matches!(operation, noli_ui_api::ForgeDistributionWrite::CreateSecureFile { .. } | noli_ui_api::ForgeDistributionWrite::UploadPackage { .. } | noli_ui_api::ForgeDistributionWrite::UploadContainer { .. } | noli_ui_api::ForgeDistributionWrite::FetchPackage { .. } | noli_ui_api::ForgeDistributionWrite::FetchArtifactPackage { .. }),
        (P::Board { mutation }, E::Board { value }) => match (mutation, value) {
            (noli_ui_api::ForgeBoardMutation::ProjectField { project_id, field, value, .. },
                noli_ui_api::ForgeBoardWriteEvidence::ProjectField { project_id: actual_project, field_id, value: actual }) =>
                project_id == actual_project && field.id == *field_id && value == actual,
            (noli_ui_api::ForgeBoardMutation::Move { board_id, source, target },
                noli_ui_api::ForgeBoardWriteEvidence::Move { board_id: actual, source: actual_source, target: actual_target }) =>
                board_id == actual && source.scope == *actual_source && target.scope == *actual_target,
            _ => false,
        },
        (P::Review { action }, E::Review { receipt }) => {
            let head_matches = matches!(&identity.precondition, noli_ui_api::ForgeMutationPrecondition::Review { head_sha, .. } if head_sha == &receipt.head_sha);
            let append = matches!(action, noli_ui_api::ForgeReviewAction::Reply { .. } | noli_ui_api::ForgeReviewAction::GithubReview { .. })
                || matches!(action, noli_ui_api::ForgeReviewAction::Comment { change } if change.requires_native_id());
            head_matches && receipt.actor_id == identity.actor.user_id
                && (!append || receipt.native_id.as_ref().is_some_and(|id| !id.is_empty() && id.len() <= 512))
        },
        (P::Merge { action }, E::ExactMerge { receipt }) => {
            action.head_sha == receipt.head_sha && action.target_ref == receipt.target_ref && action.mode == receipt.mode
                && match action.mode {
                    noli_ui_api::ForgeMergeMode::Merge => receipt.queue_entry_id.is_none() && receipt.merge_sha.as_ref().is_some_and(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())),
                    noli_ui_api::ForgeMergeMode::Enqueue => receipt.merge_sha.is_none() && receipt.queue_entry_id.as_ref().is_some_and(|s| !s.is_empty()),
                }
        },
        (P::Comment { .. } | P::CreateIssue { .. } | P::CreateReview { .. }, E::Text { native_id, author_id, marker, result }) =>
            native_id.parse::<u64>().is_ok_and(|id| id > 0) && author_id == &identity.actor.user_id && marker == &format!("<!-- noli-op:{}:{} -->", identity.operation_id, identity.payload_digest)
                && result.as_ref().is_none_or(|handle| matches!(identity.payload,P::CreateReview { .. }) && handle.kind == noli_ui_api::ForgeResourceKind::Review
                    && handle.validate_for(&identity.context).is_ok() && match &handle.resource {
                        noli_ui_api::ForgeResourceId::Github {id,..} | noli_ui_api::ForgeResourceId::Gitlab {id,..} => id == native_id,
                        _ => false,
                    }),
        (P::SetLabels { labels }, E::Labels { values }) => labels == values,
        (P::SetAssignees { users }, E::Assignees { values }) => users == values,
        (
            P::SetFields { title, body },
            E::Fields {
                title: actual_title,
                body: actual_body,
            },
        ) => title == actual_title && body == actual_body,
        _ => false,
    }
}
/// Transaction-local preparation shared with the approval engine. Native operations may
/// only enter through that engine, which commits their immutable capability owner too.
pub(crate) fn prepare_on(conn: &rusqlite::Connection, identity: &ForgeMutationIdentity, now_ms: i64) -> Result<ForgeMutationRecord> {
    use noli_ui_api::forge_approvals::ForgeMutationOwner;
    identity.target.validate_for(&identity.context).map_err(|message| CoreError::InvalidInput(message.into()))?;
    match &identity.payload {
        noli_ui_api::ForgeMutationPayload::Issue { mutation } => mutation
            .validate()
            .map_err(|message| CoreError::InvalidInput(message.into()))?,
        noli_ui_api::ForgeMutationPayload::Board { mutation } => mutation
            .validate()
            .map_err(|message| CoreError::InvalidInput(message.into()))?,
        noli_ui_api::ForgeMutationPayload::WorkItem { mutation } => mutation
            .validate()
            .map_err(|message| CoreError::InvalidInput(message.into()))?,
        noli_ui_api::ForgeMutationPayload::Metadata { mutation } => mutation
            .validate()
            .map_err(|message| CoreError::InvalidInput(message.into()))?,
        noli_ui_api::ForgeMutationPayload::Projects { operation } => operation
            .validate()
            .map_err(|message| CoreError::InvalidInput(message.into()))?,
        noli_ui_api::ForgeMutationPayload::Decompose { batch } => batch
            .validate()
            .map_err(|message| CoreError::InvalidInput(message.into()))?,
        noli_ui_api::ForgeMutationPayload::Variables { operation } => {
            operation.validate().map_err(|message| CoreError::InvalidInput(message.into()))?;
            operation.target().validate_for(&identity.context).map_err(|message| CoreError::InvalidInput(message.into()))?;
            if !matches!(identity.precondition, noli_ui_api::ForgeMutationPrecondition::Variables) {
                return Err(CoreError::InvalidInput("Variable operations require a variable precondition.".into()));
            }
        },
        noli_ui_api::ForgeMutationPayload::RepositoryAdmin { operation } => operation.validate().map_err(|message| CoreError::InvalidInput(message.into()))?,
        _ => {},
    }
    let set = match &identity.payload {
        noli_ui_api::ForgeMutationPayload::SetLabels { labels } => Some(labels),
        noli_ui_api::ForgeMutationPayload::SetAssignees { users } => Some(users),
        noli_ui_api::ForgeMutationPayload::Review { action: noli_ui_api::ForgeReviewAction::SetReviewers { users } } => Some(users),
        noli_ui_api::ForgeMutationPayload::Review { action: noli_ui_api::ForgeReviewAction::Lifecycle { change: noli_ui_api::ForgeReviewLifecycleAction::SetLabels { labels } } } => Some(labels),
        noli_ui_api::ForgeMutationPayload::Review { action: noli_ui_api::ForgeReviewAction::Lifecycle { change: noli_ui_api::ForgeReviewLifecycleAction::SetAssignees { users } } } => Some(users),
        _ => None,
    };
    let payload = serde_json::to_vec(&identity.payload)?;
    if set.is_some_and(|values| values.windows(2).any(|pair| pair[0] >= pair[1]))
        || payload.len() > 256 * 1024 || format!("{:x}", Sha256::digest(&payload)) != identity.payload_digest {
        return Err(CoreError::InvalidInput("Payload is not canonical or its digest differs.".into()));
    }
    let owner_valid = match &identity.owner {
        ForgeMutationOwner::Rpc { session_id } => !session_id.is_empty(),
        ForgeMutationOwner::Native { binding_id, native_session_id, process_generation, requester } =>
            !binding_id.is_empty() && !native_session_id.is_empty() && *process_generation >= 0
                && requester.as_ref().is_none_or(|requester| !requester.is_empty()),
    };
    let subject_valid = match &identity.subject {
        noli_ui_api::ForgeApprovalSubject::Thread { thread_id } => !thread_id.is_empty(),
        noli_ui_api::ForgeApprovalSubject::RepositoryHuman { repository } =>
            matches!(identity.owner, ForgeMutationOwner::Rpc { .. }) && *repository == identity.context.repository,
        noli_ui_api::ForgeApprovalSubject::Remote { grant, caller, repository } =>
            matches!(caller.subject, noli_ui_api::ForgeApprovalSubject::Thread { .. })
                && caller.principal == identity.owner && caller.machine_id == grant.scope.peer
                && *repository == identity.context.repository && grant.scope.repositories.contains(repository),
    };
    if uuid::Uuid::parse_str(&identity.operation_id).is_err() || identity.command_id.is_empty() || !subject_valid || !owner_valid
        || identity.actor.origin != identity.target.origin || identity.actor.account != identity.target.account
        || identity.context.repository != identity.target.repository_ref() || identity.context.account != identity.actor.account
        || identity.context.authorization_generation != identity.actor.authorization_generation || identity.context.binding_generation != identity.actor.binding_generation
        || identity.payload_digest.len() != 64 || !identity.payload_digest.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(CoreError::InvalidInput("Invalid captured forge operation identity.".into()));
    }
    let encoded = serde_json::to_string(identity)?;
    if encoded.len() > 384 * 1024 { return Err(CoreError::InvalidInput("Captured mutation identity exceeds 384 KiB.".into())); }
    let prior = conn.prepare_cached(select_record!("WHERE command_id=?1"))?.query_row([&identity.command_id], decode).optional()?;
    if let Some(prior) = prior {
        let mut replay = identity.clone();
        replay.operation_id.clone_from(&prior.identity.operation_id);
        if replay != prior.identity { return Err(CoreError::conflict("forge_operation_identity", "The command already names a different forge operation.")); }
        return Ok(prior);
    }
    conn.prepare_cached("INSERT INTO forge_mutations(operation_id,command_id,thread_id,target_key,identity_json,state,created_ms,updated_ms) VALUES (?1,?2,?3,?4,?5,'prepared',?6,?6)")?.execute(params![identity.operation_id, identity.command_id, identity.subject.thread_id(), target_key(&identity.target)?, encoded, now_ms])?;
    load(conn, &identity.operation_id)?.ok_or_else(|| CoreError::Corrupt("Prepared operation vanished.".into()))
}

impl Core {
    /// Replay returns the original ID. A command cannot be rebound to another actor or intent.
    pub fn forge_mutation_prepare(&self, identity: &ForgeMutationIdentity, now_ms: i64) -> Result<ForgeMutationRecord> {
        if !matches!(identity.owner, noli_ui_api::forge_approvals::ForgeMutationOwner::Rpc { .. }) {
            return Err(CoreError::InvalidInput("Native operations require atomic approval ownership capture.".into()));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = prepare_on(&tx, identity, now_ms)?;
        tx.commit()?;
        Ok(record)
    }
    pub fn forge_mutation(&self, id: &str) -> Result<Option<ForgeMutationRecord>> { load(&*self.read()?, id) }
    pub fn forge_mutations_for_thread(&self, thread: &str, target: Option<&ForgeResourceHandle>, cursor: Option<&ForgeMutationCursor>) -> Result<ForgeMutationPage> {
        let key = target.map(target_key).transpose()?;
        let conn = self.read()?;
        let sql = if target.is_some() {
            select_record!("WHERE thread_id=?1 AND target_key=?2 AND (created_ms,operation_id)<(?3,?4) ORDER BY created_ms DESC,operation_id DESC LIMIT 33")
        } else {
            select_record!("WHERE thread_id=?1 AND ?2 IS NULL AND (created_ms,operation_id)<(?3,?4) ORDER BY created_ms DESC,operation_id DESC LIMIT 33")
        };
        let mut statement = conn.prepare_cached(sql)?;
        let mut rows = statement.query(params![thread, key, cursor.map_or(i64::MAX, |c| c.created_ms), cursor.map_or("~", |c| c.operation_id.as_str())])?;
        page(&mut rows, target)
    }
    /// Startup consumes bounded uncertain-send batches and releases the connection before HTTP.
    pub fn forge_mutations_pending(&self, cursor: Option<&ForgeMutationCursor>) -> Result<ForgeMutationPage> {
        let conn = self.read()?;
        let mut statement = conn.prepare_cached(select_record!("WHERE state IN ('dispatched','unknown') AND (created_ms,operation_id)>(?1,?2) ORDER BY created_ms,operation_id LIMIT 33"))?;
        let mut rows = statement.query(params![cursor.map_or(i64::MIN, |c| c.created_ms), cursor.map_or("", |c| c.operation_id.as_str())])?;
        page(&mut rows, None)
    }
    /// Revision and state CAS prevent concurrent dispatch and stale evidence adoption.
    pub fn forge_mutation_transition(&self, expected: &ForgeMutationRecord, next: ForgeMutationState,
        evidence: Option<&ForgeMutationEvidence>, detail: Option<&str>, now_ms: i64) -> Result<ForgeMutationRecord> {
        self.forge_mutation_transition_guarded(expected, next, evidence, detail, now_ms, |_| Ok(()))
    }

    pub(crate) fn forge_mutation_transition_guarded(&self, expected: &ForgeMutationRecord, next: ForgeMutationState,
        evidence: Option<&ForgeMutationEvidence>, detail: Option<&str>, now_ms: i64,
        current: impl FnOnce(&rusqlite::Connection) -> Result<()>) -> Result<ForgeMutationRecord> {
        use ForgeMutationState::*;
        let allowed = matches!((expected.state, next), (Prepared, Dispatched | Failed | Conflict) | (Dispatched, Acknowledged | Failed | Conflict | Unknown) | (Unknown, Acknowledged | Conflict | Unknown));
        if !allowed || (next == Acknowledged) != evidence.is_some() || evidence.is_some_and(|value| !evidence_matches(&expected.identity, value)) {
            return Err(CoreError::conflict("forge_operation_transition", "Invalid forge journal transition or missing acknowledgment evidence."));
        }
        let evidence = evidence.map(serde_json::to_string).transpose()?;
        if evidence.as_ref().is_some_and(|value| value.len() > 384 * 1024) || detail.is_some_and(|value| value.len() > 4096) {
            return Err(CoreError::InvalidInput("Mutation evidence or detail exceeds its durable bound.".into()));
        }
        let revision = i64::try_from(expected.revision)
            .map_err(|_| CoreError::InvalidInput("Mutation revision exceeds SQLite range.".into()))?;
        revision.checked_add(1)
            .ok_or_else(|| CoreError::InvalidInput("Mutation revision exhausted.".into()))?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Compare the complete record under this transaction before changing it.
        if load(&tx, &expected.identity.operation_id)?.as_ref() != Some(expected) {
            return Err(CoreError::conflict("forge_operation_changed", "The forge operation changed; reload its durable state."));
        }
        // Re-observing the same uncertain outcome is not a change. Writing it would
        // bump the revision on every status read and restart, so reads never settle.
        if next == expected.state && evidence.is_none() && detail == expected.detail.as_deref() {
            current(&tx)?;
            return Ok(expected.clone());
        }
        let changed = tx.prepare_cached("UPDATE forge_mutations SET state=?1,revision=revision+1,evidence_json=?2,detail=?3,updated_ms=?4 WHERE operation_id=?5 AND state=?6 AND revision=?7")?.execute(
            params![state_name(next), evidence, detail, now_ms, expected.identity.operation_id, state_name(expected.state), revision])?;
        if changed != 1 { return Err(CoreError::conflict("forge_operation_changed", "The forge operation changed; reload its durable state.")); }
        let record = load(&tx, &expected.identity.operation_id)?.ok_or_else(|| CoreError::Corrupt("Transitioned operation vanished.".into()))?;
        current(&tx)?;
        tx.commit()?;
        Ok(record)
    }
}
