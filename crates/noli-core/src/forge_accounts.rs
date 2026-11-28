//! Durable authorization fences and explicit repository actors. Never credentials.
use noli_ui_api::{ForgeAccountId, ForgeAccountState, ForgeActorBinding, ForgeOrigin, ForgeRepositoryRef, NativeForgeAccount};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use crate::{Core, CoreError};

fn invalid(message: &str) -> CoreError { CoreError::InvalidInput(message.into()) }
fn state(value: ForgeAccountState) -> &'static str {
    match value { ForgeAccountState::Ready => "ready", ForgeAccountState::NeedsSignIn => "needs_sign_in", ForgeAccountState::Revoked => "revoked" }
}
pub(crate) fn account_on(conn: &rusqlite::Connection, id: &ForgeAccountId) -> crate::Result<Option<NativeForgeAccount>> {
    let row: Option<String> = conn.query_row("SELECT metadata FROM forge_accounts WHERE account_id=?1", [&id.0], |row| row.get(0)).optional()?;
    row.map(|value| serde_json::from_str(&value).map_err(CoreError::from)).transpose()
}

pub(crate) fn binding_on(conn: &rusqlite::Connection, repository: &ForgeRepositoryRef) -> crate::Result<Option<ForgeActorBinding>> {
    let row: Option<(String,i64,String)> = conn.query_row(
        "SELECT account_id,generation,reference FROM forge_actor_bindings WHERE origin_id=?1 AND repository_id=?2",
        params![repository.origin.0,repository.id.provider_id()], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
    row.map(|(account,generation,reference)| {
        let generation = u64::try_from(generation).ok().filter(|n| *n > 0).ok_or_else(|| invalid("Invalid stored actor binding generation."))?;
        let reference: ForgeRepositoryRef = serde_json::from_str(&reference)?;
        if reference != *repository { return Err(invalid("Repository stable identity changed.")); }
        Ok(ForgeActorBinding { repository: reference, account: ForgeAccountId(account), generation })
    }).transpose()
}

impl Core {
    pub fn forge_account(&self, id: &ForgeAccountId) -> crate::Result<Option<NativeForgeAccount>> {
        account_on(&*self.read()?, id)
    }

    pub fn forge_accounts(&self) -> crate::Result<Vec<NativeForgeAccount>> {
        let conn = self.read()?;
        let mut query = conn.prepare("SELECT metadata FROM forge_accounts ORDER BY origin_id,account_id")?;
        query.query_map([], |row| row.get::<_, String>(0))?
            .map(|row| Ok(serde_json::from_str(&row?)?)).collect()
    }

    /// CAS fences metadata writes against logout and reconnect. New accounts use None.
    pub fn compare_exchange_forge_account(&self, expected: Option<&NativeForgeAccount>, replacement: &NativeForgeAccount) -> crate::Result<bool> {
        self.compare_exchange_forge_account_fenced(expected, replacement, None, || Ok(true))
    }

    /// Commit only under the origin/trust and optional repository actor that authorized the work.
    pub fn compare_exchange_forge_account_authorized(&self, expected: Option<&NativeForgeAccount>, replacement: &NativeForgeAccount, origin: &ForgeOrigin, binding: Option<&ForgeActorBinding>) -> crate::Result<bool> {
        self.compare_exchange_forge_account_fenced(expected, replacement, Some((origin, binding)), || Ok(true))
    }

    /// The synchronous guard runs only while the expected activation is current.
    /// It may perform SecretStore CAS, but must not call back into Core.
    pub fn compare_exchange_forge_account_guarded(&self, expected: &NativeForgeAccount, replacement: &NativeForgeAccount, origin: Option<&ForgeOrigin>, guard: impl FnOnce() -> crate::Result<bool>) -> crate::Result<bool> {
        self.compare_exchange_forge_account_fenced(Some(expected), replacement, origin.map(|origin| (origin, None)), guard)
    }

    fn compare_exchange_forge_account_fenced(&self, expected: Option<&NativeForgeAccount>, replacement: &NativeForgeAccount, authority: Option<(&ForgeOrigin, Option<&ForgeActorBinding>)>, guard: impl FnOnce() -> crate::Result<bool>) -> crate::Result<bool> {
        if replacement.id.0.is_empty() || replacement.user_id.is_empty() || replacement.login.is_empty()
            || replacement.authorization_generation == 0 {
            return Err(invalid("Invalid forge account identity or generation."));
        }
        let authorization_generation = i64::try_from(replacement.authorization_generation).map_err(|_| invalid("Forge authorization generation exceeds SQLite range."))?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = account_on(&tx, &replacement.id)?;
        if current.as_ref() != expected { return Ok(false); }
        if let Some((origin, binding)) = authority {
            if origin.id != replacement.origin || crate::forge_identity::origin_on(&tx, &origin.id)?.as_ref() != Some(origin) { return Ok(false); }
            if let Some(binding) = binding {
                if binding.account != replacement.id || binding.repository.origin != origin.id
                    || binding_on(&tx, &binding.repository)?.as_ref() != Some(binding) { return Ok(false); }
            }
        }
        if let Some(old) = &current {
            if old.origin != replacement.origin || old.user_id != replacement.user_id
                || replacement.authorization_generation < old.authorization_generation
                || (old.state != replacement.state
                    && replacement.authorization_generation <= old.authorization_generation) {
                return Err(invalid("Forge account replacement violates its identity or authorization fence."));
            }
        }
        if !guard()? { return Ok(false); }
        if current.as_ref() == Some(replacement) { tx.commit()?; return Ok(true); }
        tx.execute("INSERT INTO forge_accounts(account_id,origin_id,authorization_generation,state,metadata) VALUES(?1,?2,?3,?4,?5)
            ON CONFLICT(account_id) DO UPDATE SET authorization_generation=excluded.authorization_generation,state=excluded.state,metadata=excluded.metadata",
            params![replacement.id.0,replacement.origin.0,authorization_generation,state(replacement.state),serde_json::to_string(replacement)?])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn forge_actor_binding(&self, repository: &ForgeRepositoryRef) -> crate::Result<Option<ForgeActorBinding>> {
        binding_on(&*self.read()?, repository)
    }

    /// An absent binding never selects the first account or the provider's default.
    pub fn bind_forge_actor(&self, repository: &ForgeRepositoryRef, account: &ForgeAccountId) -> crate::Result<ForgeActorBinding> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let binding = bind_actor_on(&tx, repository, account)?;
        tx.commit()?;
        Ok(binding)
    }

    /// Automatic selection: binds only when no usable account is selected, in the same
    /// transaction as the check, so it never replaces a concurrent explicit choice.
    /// A selection whose account was disconnected (revoked or removed) may be replaced.
    pub fn bind_forge_actor_if_unselected(&self, repository: &ForgeRepositoryRef, account: &ForgeAccountId) -> crate::Result<Option<ForgeActorBinding>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(current) = binding_on(&tx, repository)?
            && account_on(&tx, &current.account)?.is_some_and(|selected| selected.state != ForgeAccountState::Revoked) {
            return Ok(None);
        }
        let binding = bind_actor_on(&tx, repository, account)?;
        tx.commit()?;
        Ok(Some(binding))
    }
}

fn bind_actor_on(tx: &rusqlite::Transaction<'_>, repository: &ForgeRepositoryRef, account: &ForgeAccountId) -> crate::Result<ForgeActorBinding> {
    let actor = account_on(tx, account)?.ok_or_else(|| invalid("Forge account is not connected."))?;
    if actor.origin != repository.origin || actor.state != ForgeAccountState::Ready {
        return Err(invalid("Repository requires a connected account on the same origin."));
    }
    let previous: Option<(String,i64)> = tx.query_row(
        "SELECT account_id,generation FROM forge_actor_bindings WHERE origin_id=?1 AND repository_id=?2",
        params![repository.origin.0,repository.id.provider_id()], |row| Ok((row.get(0)?,row.get(1)?))).optional()?;
    let generation = match previous {
        Some((id, generation)) if id == account.0 => generation,
        Some((_, generation)) => generation.checked_add(1).ok_or_else(|| invalid("Actor binding generation exhausted."))?,
        None => 1,
    };
    let generation = u64::try_from(generation).ok().filter(|n| *n > 0).ok_or_else(|| invalid("Invalid stored actor binding generation."))?;
    tx.execute("INSERT INTO forge_actor_bindings(origin_id,repository_id,account_id,generation,reference) VALUES(?1,?2,?3,?4,?5)
        ON CONFLICT(origin_id,repository_id) DO UPDATE SET account_id=excluded.account_id,generation=excluded.generation,reference=excluded.reference",
        params![repository.origin.0,repository.id.provider_id(),account.0,i64::try_from(generation).map_err(|_| invalid("Actor binding generation exceeds SQLite range."))?,serde_json::to_string(repository)?])?;
    Ok(ForgeActorBinding { repository: repository.clone(), account: account.clone(), generation })
}
