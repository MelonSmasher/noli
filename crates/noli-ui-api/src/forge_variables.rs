//! Variable and secret contracts contain metadata and opaque selected-file references only.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCacheContext, ForgeCollectionSnapshot, ForgeReadOwner};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeVariableScope {
    GitlabProject,
    GitlabGroup { group_id: String },
    GitlabInstance,
    GithubRepository,
    GithubEnvironment { environment: String },
    GithubOrganization { organization: String },
}
impl ForgeVariableScope {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::GitlabGroup { group_id } if group_id.starts_with('0') || !group_id.bytes().all(|byte| byte.is_ascii_digit()) || !group_id.parse::<u64>().is_ok_and(|id| id > 0) => Err("Variable group requires a positive native group ID."),
            Self::GithubEnvironment { environment } if environment.is_empty() || environment.len() > 255 || environment.chars().any(char::is_control) => Err("Variable environment requires a nonempty name of at most 255 bytes without control characters."),
            Self::GithubOrganization { organization } if organization.is_empty() || organization.len() > 39 || organization.starts_with('-') || organization.ends_with('-') || !organization.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') => Err("Organization must be a valid GitHub organization login."),
            _ => Ok(()),
        }
    }
    pub fn provider(&self) -> crate::ForgeKind {
        match self {
            Self::GitlabProject | Self::GitlabGroup { .. } | Self::GitlabInstance => crate::ForgeKind::Gitlab,
            Self::GithubRepository | Self::GithubEnvironment { .. } | Self::GithubOrganization { .. } => crate::ForgeKind::Github,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeVariableKind { Variable, Secret }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeVariableTarget {
    pub scope: ForgeVariableScope,
    pub kind: ForgeVariableKind,
    pub key: String,
}
impl ForgeVariableTarget {
    pub fn validate(&self) -> Result<(), &'static str> {
        self.scope.validate()?;
        if self.key.is_empty() || self.key.len() > 255 || !self.key.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
            return Err("Variable keys require 1 to 255 ASCII letters, digits or underscores.");
        }
        if self.scope.provider() == crate::ForgeKind::Github && (self.key.starts_with(|character: char| character.is_ascii_digit()) || self.key.get(..7).is_some_and(|prefix| prefix.eq_ignore_ascii_case("GITHUB_"))) {
            return Err("GitHub variable keys cannot start with a digit or the reserved GITHUB_ prefix.");
        }
        Ok(())
    }
    pub fn validate_for(&self, context: &ForgeCacheContext) -> Result<(), &'static str> {
        self.validate()?;
        if self.scope.provider() != context.repository.id.provider() {
            return Err("Variable scope does not match the selected repository provider.");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeVariableVisibility { All, Private, Selected }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeVariableFlags {
    pub protected: bool,
    pub masked: bool,
    pub hidden: bool,
    pub raw: bool,
    pub environment_scope: String,
    pub description: Option<String>,
    #[serde(default)]
    pub visibility: Option<ForgeVariableVisibility>,
    #[serde(default)]
    pub selected_repository_ids: Vec<String>,
}
impl ForgeVariableFlags {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.hidden && !self.masked { return Err("Hidden variables must also be masked."); }
        if self.environment_scope.is_empty() || self.environment_scope.len() > 255 || self.environment_scope.chars().any(char::is_control) {
            return Err("Variable environment scope requires 1 to 255 bytes without control characters.");
        }
        if self.description.as_ref().is_some_and(|description| description.len() > 255 || description.chars().any(char::is_control)) {
            return Err("Variable descriptions cannot exceed 255 bytes or contain control characters.");
        }
        if self.selected_repository_ids.len() > 100 || self.selected_repository_ids.iter().any(|id| id.starts_with('0') || !id.bytes().all(|byte|byte.is_ascii_digit()) || !id.parse::<u64>().is_ok_and(|id|id>0))
            || self.selected_repository_ids.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err("Selected repositories require at most 100 sorted unique positive native IDs.");
        }
        Ok(())
    }
    pub fn validate_for(&self, target: &ForgeVariableTarget) -> Result<(), &'static str> {
        self.validate()?;
        if target.scope.provider() == crate::ForgeKind::Github && (self.protected || self.masked || self.hidden || self.raw || self.environment_scope != "*" || self.description.is_some()) {
            return Err("GitHub variable operations do not support GitLab flags, descriptions or environment filters.");
        }
        if target.scope.provider() == crate::ForgeKind::Gitlab && (target.kind == ForgeVariableKind::Secret) != (self.masked || self.hidden) {
            return Err("GitLab secret kind must match the masked or hidden flags.");
        }
        if matches!(target.scope, ForgeVariableScope::GitlabInstance) && (self.hidden || self.environment_scope != "*") {
            return Err("Instance variables do not support hidden state or environment scopes.");
        }
        if matches!(target.scope, ForgeVariableScope::GithubOrganization { .. }) {
            if self.visibility.is_none() || (self.visibility != Some(ForgeVariableVisibility::Selected) && !self.selected_repository_ids.is_empty()) {
                return Err("Organization access requires visibility and selected repository IDs only for selected visibility.");
            }
        } else if self.visibility.is_some() || !self.selected_repository_ids.is_empty() {
            return Err("Visibility and selected repositories apply only to GitHub organization variables.");
        }
        Ok(())
    }
}

/// Each write requires its own human approval. Content stays in the server-held selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeVariableWrite {
    Create { target: ForgeVariableTarget, flags: ForgeVariableFlags, selection_id: String },
    Update { target: ForgeVariableTarget, flags: ForgeVariableFlags, selection_id: String },
    Delete { target: ForgeVariableTarget, flags: ForgeVariableFlags },
}
impl ForgeVariableWrite {
    pub fn target(&self) -> &ForgeVariableTarget {
        match self { Self::Create { target, .. } | Self::Update { target, .. } | Self::Delete { target, .. } => target }
    }
    pub fn flags(&self) -> &ForgeVariableFlags {
        match self { Self::Create { flags, .. } | Self::Update { flags, .. } | Self::Delete { flags, .. } => flags }
    }
    pub fn selection_id(&self) -> Option<&str> {
        match self { Self::Create { selection_id, .. } | Self::Update { selection_id, .. } => Some(selection_id), Self::Delete { .. } => None }
    }
    pub fn validate(&self) -> Result<(), &'static str> {
        self.target().validate()?;
        self.flags().validate_for(self.target())?;
        if self.selection_id().is_some_and(|selection| selection.is_empty() || selection.len() > 256 || selection.chars().any(char::is_control)) {
            return Err("Variable writes require an opaque selected-file reference of at most 256 bytes.");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeVariableRead {
    List { scope: ForgeVariableScope, kind: ForgeVariableKind, page: u32 },
    Get { target: ForgeVariableTarget, environment_scope: Option<String> },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeVariablesRequest { pub read: ForgeVariableRead, pub offline: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeVariableMetadata {
    pub target: ForgeVariableTarget,
    pub flags: ForgeVariableFlags,
    pub updated_at: Option<String>,
    pub visibility: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeVariableData {
    List { items: Vec<ForgeVariableMetadata>, next_page: Option<u32> },
    Detail(ForgeVariableMetadata),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeVariablesResponse {
    pub owner: ForgeReadOwner,
    pub context: ForgeCacheContext,
    pub snapshot: ForgeCollectionSnapshot<ForgeVariableData>,
}

#[cfg(test)]
mod read_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn gitlab_metadata_reads_preserve_exact_environment_selection() -> Result<(), serde_json::Error> {
        for environment_scope in [None, Some("production".to_owned())] {
            let target = ForgeVariableTarget { scope: ForgeVariableScope::GitlabGroup { group_id: "71".into() }, kind: ForgeVariableKind::Secret, key: "DEPLOY_TOKEN".into() };
            let request = ForgeVariablesRequest { read: ForgeVariableRead::Get { target: target.clone(), environment_scope: environment_scope.clone() }, offline: false };
            let encoded = serde_json::to_value(&request)?;
            assert_eq!(encoded, json!({"read":{"action":"get","target":target,"environment_scope":environment_scope},"offline":false}));
            assert_eq!(serde_json::from_value::<ForgeVariablesRequest>(encoded)?, request);
        }
        Ok(())
    }

    #[test]
    fn metadata_read_requests_reject_inline_content() -> Result<(), serde_json::Error> {
        let target = ForgeVariableTarget { scope: ForgeVariableScope::GithubRepository, kind: ForgeVariableKind::Variable, key: "DEPLOY_REGION".into() };
        for read in [
            ForgeVariableRead::Get { target, environment_scope: None },
            ForgeVariableRead::List { scope: ForgeVariableScope::GithubEnvironment { environment: "production".into() }, kind: ForgeVariableKind::Secret, page: 1 },
        ] {
            let request = ForgeVariablesRequest { read, offline: false };
            let mut encoded = serde_json::to_value(&request)?;
            encoded["value"] = json!("must-not-be-accepted");
            assert!(serde_json::from_value::<ForgeVariablesRequest>(encoded).is_err());
            let mut encoded = serde_json::to_value(&request)?;
            encoded["read"]["value"] = json!("must-not-be-accepted");
            assert!(serde_json::from_value::<ForgeVariablesRequest>(encoded).is_err());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn target() -> ForgeVariableTarget {
        ForgeVariableTarget { scope: ForgeVariableScope::GithubRepository, kind: ForgeVariableKind::Secret, key: "DEPLOY_TOKEN".into() }
    }
    fn flags() -> ForgeVariableFlags {
        ForgeVariableFlags { protected: false, visibility: None, selected_repository_ids: Vec::new(), masked: false, hidden: false, raw: false, environment_scope: "*".into(), description: None }
    }
    fn metadata() -> ForgeVariableMetadata {
        ForgeVariableMetadata { target: target(), flags: flags(), updated_at: None, visibility: None }
    }
    #[test]
    fn variable_contracts_reject_inline_content_at_every_boundary() -> Result<(), serde_json::Error> {
        for forbidden in ["value", "secret", "bytes", "sha256", "size"] {
            let mut target = serde_json::to_value(target())?;
            target[forbidden] = json!("must-not-be-accepted");
            assert!(serde_json::from_value::<ForgeVariableTarget>(target).is_err());
            let mut flags = serde_json::to_value(flags())?;
            flags[forbidden] = json!("must-not-be-accepted");
            assert!(serde_json::from_value::<ForgeVariableFlags>(flags).is_err());
            let mut metadata = serde_json::to_value(metadata())?;
            metadata[forbidden] = json!("must-not-be-accepted");
            assert!(serde_json::from_value::<ForgeVariableMetadata>(metadata).is_err());
            for operation in [
                ForgeVariableWrite::Create { target: self::target(), flags: self::flags(), selection_id: "selected-file".into() },
                ForgeVariableWrite::Update { target: self::target(), flags: self::flags(), selection_id: "selected-file".into() },
                ForgeVariableWrite::Delete { target: self::target(), flags: self::flags() },
            ] {
                let mut write = serde_json::to_value(operation)?;
                write[forbidden] = json!("must-not-be-accepted");
                assert!(serde_json::from_value::<ForgeVariableWrite>(write.clone()).is_err());
                assert!(serde_json::from_value::<crate::ForgeMutationPayload>(json!({"kind":"variables","operation":write})).is_err());
            }
        }
        let mut delete = serde_json::to_value(ForgeVariableWrite::Delete { target: target(), flags: flags() })?;
        delete["selection_id"] = json!("selected-file");
        assert!(serde_json::from_value::<ForgeVariableWrite>(delete).is_err());
        Ok(())
    }
    #[test]
    fn metadata_and_mutations_serialize_only_approved_metadata() -> Result<(), serde_json::Error> {
        let expected_target = json!({"scope":{"kind":"github_repository"},"kind":"secret","key":"DEPLOY_TOKEN"});
        let expected_flags = json!({"protected":false,"masked":false,"hidden":false,"raw":false,"environment_scope":"*","description":null,"visibility":null,"selected_repository_ids":[]});
        let expected_metadata = json!({"target":expected_target,"flags":expected_flags,"updated_at":null,"visibility":null});
        assert_eq!(serde_json::to_value(metadata())?, expected_metadata);
        assert_eq!(serde_json::to_value(ForgeVariableData::Detail(metadata()))?, json!({"type":"detail","value":expected_metadata}));
        assert_eq!(serde_json::to_value(ForgeVariableData::List { items: vec![metadata()], next_page: None })?, json!({"type":"list","value":{"items":[expected_metadata],"next_page":null}}));
        for action in ["create", "update", "delete"] {
            let mut expected = json!({"action":action,"target":expected_target,"flags":expected_flags});
            if action != "delete" { expected["selection_id"] = json!("selected-file"); }
            let operation: ForgeVariableWrite = serde_json::from_value(expected.clone())?;
            assert!(operation.validate().is_ok());
            assert_eq!(serde_json::to_value(&operation)?, expected);
            assert_eq!(serde_json::to_value(crate::ForgeMutationPayload::Variables { operation })?, json!({"kind":"variables","operation":expected}));
        }
        assert_eq!(serde_json::to_value(crate::ForgeMutationEvidence::Variable { target: target() })?, json!({"kind":"variable","target":expected_target}));
        assert_eq!(serde_json::to_value(crate::ForgeMutationPrecondition::Variables)?, json!({"kind":"variables"}));
        Ok(())
    }
    #[test]
    fn writes_validate_scopes_keys_flags_and_selections() {
        let mut operation = ForgeVariableWrite::Create { target: target(), flags: flags(), selection_id: "selected-file".into() };
        assert!(operation.validate().is_ok());
        if let ForgeVariableWrite::Create { selection_id, .. } = &mut operation { selection_id.clear(); }
        assert!(operation.validate().is_err());
        for key in ["", "1TOKEN", "GITHUB_TOKEN", "github_token", "TOKEN/name", "TOKEN\n"] {
            let invalid = ForgeVariableTarget { key: key.into(), ..target() };
            assert!(invalid.validate().is_err());
        }
        for group_id in ["", "0", "01", "-1", "../1", "18446744073709551616"] {
            assert!(ForgeVariableScope::GitlabGroup { group_id: group_id.into() }.validate().is_err());
        }
        assert!(ForgeVariableScope::GithubEnvironment { environment: String::new() }.validate().is_err());
        let mut invalid_flags = flags();
        invalid_flags.hidden = true;
        assert!(invalid_flags.validate().is_err());
        invalid_flags.hidden = false;
        invalid_flags.raw = true;
        assert!(invalid_flags.validate_for(&target()).is_err());
    }
    #[test]
    fn instance_and_organization_access_settings_are_typed_and_bounded() {
        let instance = ForgeVariableTarget { scope: ForgeVariableScope::GitlabInstance, kind: ForgeVariableKind::Variable, key: "INSTANCE_TOKEN".into() };
        assert!(flags().validate_for(&instance).is_ok());
        let mut scoped = flags();
        scoped.environment_scope = "production".into();
        assert!(scoped.validate_for(&instance).is_err());
        for organization in ["", "../other", "-team", "team-", "team/other"] {
            assert!(ForgeVariableScope::GithubOrganization { organization:organization.into() }.validate().is_err());
        }
        let org = ForgeVariableTarget { scope: ForgeVariableScope::GithubOrganization { organization:"team".into() }, ..target() };
        let mut access = flags();
        assert!(access.validate_for(&org).is_err(), "organization access must be explicit");
        access.visibility = Some(ForgeVariableVisibility::Selected);
        access.selected_repository_ids = vec!["17".into(), "23".into()];
        assert!(access.validate_for(&org).is_ok());
        for invalid in [vec!["+17"], vec!["017"], vec!["17", "17"], vec!["23", "17"]] {
            let mut flags = access.clone();
            flags.selected_repository_ids = invalid.into_iter().map(str::to_owned).collect();
            assert!(flags.validate_for(&org).is_err());
        }
        access.visibility = Some(ForgeVariableVisibility::All);
        assert!(access.validate_for(&org).is_err());
        access.selected_repository_ids.clear();
        assert!(access.validate_for(&org).is_ok());
        assert!(access.validate_for(&target()).is_err(), "repository-scoped writes cannot acquire organization authority");
    }
}
