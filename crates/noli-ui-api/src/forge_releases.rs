//! Release intent is separate from tag transport and from permission observations.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeAccountPermission, ForgeCacheContext, ForgeCollectionSnapshot, ForgeFeatureSupport, ForgeReadOwner};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReleaseCapability {
    LocalTag, LocalSignedTag, PushTag, ServerUnsignedTag, ProtectedTag,
    Create, Edit, Draft, Publish, UploadAsset, DeleteAsset, DeleteRelease, DeleteTag,
    GitlabReleaseLink, GitlabPackageUpload, GitlabAssetLink,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleaseAccess {
    pub capability: ForgeReleaseCapability,
    pub support: ForgeFeatureSupport,
    pub permission: ForgeAccountPermission,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeTagSignature { Unsigned, Verified, Unverified, Unknown }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleaseTag {
    pub name: String,
    pub object_sha: String,
    pub target_sha: String,
    pub signature: ForgeTagSignature,
    pub protected: Option<bool>,
    pub may_create: Option<bool>,
    pub handle: crate::ForgeResourceHandle,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleaseAsset {
    pub id: String,
    pub name: String,
    pub size: Option<u64>,
    pub sha256: Option<String>,
    pub web_url: String,
    pub kind: ForgeReleaseAssetKind,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReleaseAssetKind { GithubAsset, GitlabLink, GitlabPackage }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRelease {
    pub id: String,
    pub tag: String,
    pub target_sha: String,
    pub name: String,
    pub body: String,
    pub draft: bool,
    pub prerelease: bool,
    pub web_url: String,
    pub author_id: Option<String>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub milestones: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discussion_url: Option<String>,
    pub assets: Vec<ForgeReleaseAsset>,
    pub assets_complete: bool,
    pub handle: crate::ForgeResourceHandle,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleasePage<T> { pub items: Vec<T>, pub next_page: Option<u32>, pub truncated: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReleaseRead {
    List { page: u32 },
    Detail { tag: String },
    Tags { page: u32 },
    Capabilities,
    Tag { name: String },
    Assets { tag: String, page: u32 },
    Latest,
    GeneratedNotes { tag: String, target_sha: String, previous_tag: Option<String> },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleasesRequest { pub read: ForgeReleaseRead, pub offline: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReleaseData {
    List(ForgeReleasePage<ForgeRelease>), Detail(ForgeRelease),
    Tags(ForgeReleasePage<ForgeReleaseTag>), Tag(ForgeReleaseTag),
    Assets(ForgeReleasePage<ForgeReleaseAsset>),
    Capabilities { repository: crate::ForgeResourceHandle, capabilities: Vec<ForgeReleaseAccess> },
    GeneratedNotes { name: String, body: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleasesResponse { pub owner: ForgeReadOwner, pub context: ForgeCacheContext, pub snapshot: ForgeCollectionSnapshot<ForgeReleaseData> }

/// Captured asset content, not a path supplied by a model. Storage verifies the digest again before send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeSelectedReleaseAsset {
    pub selection_id: String,
    pub name: String,
    pub size: u64,
    pub sha256: String,
    pub content_type: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleaseAssetDigest { pub name: String, pub size: u64, pub sha256: String }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleaseContent {
    pub name: String, pub body: String, pub draft: bool, pub prerelease: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<ForgeReleaseOptions>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReleaseLatest { True, False }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleaseOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub make_latest: Option<ForgeReleaseLatest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discussion_category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestones: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReleaseLinkType { Other, Runbook, Image, Package }

/// Every variant needs a separate operation-bound approval. None qualifies for a reusable write grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReleaseWrite {
    Create { tag: String, target_sha: String, content: ForgeReleaseContent },
    Edit { release_id: String, tag: String, target_sha: String, expected_digest: String, content: ForgeReleaseContent },
    Publish { release_id: String, tag: String, target_sha: String, expected_digest: String, assets: Vec<ForgeReleaseAssetDigest> },
    UploadAsset { release_id: String, tag: String, target_sha: String, asset: ForgeSelectedReleaseAsset },
    DeleteAsset { release_id: String, tag: String, target_sha: String, asset_id: String, name: String, sha256: String, confirmed: bool },
    DeleteRelease { release_id: String, tag: String, target_sha: String, expected_digest: String, assets: Vec<ForgeReleaseAssetDigest>, confirmed: bool },
    ServerUnsignedTag { name: String, target_sha: String },
    DeleteTag { name: String, target_sha: String, object_sha: String, confirmed: bool },
    GitlabReleaseLink { tag: String, target_sha: String, name: String, package_name: String, package_version: String, filename: String, sha256: String },
    GitlabPackageUpload { tag: String, target_sha: String, package_name: String, package_version: String, asset: ForgeSelectedReleaseAsset },
    GitlabAssetLink { tag: String, target_sha: String, name: String, url: String, link_type: ForgeReleaseLinkType, direct_asset_path: Option<String> },
    LocalTag { name: String, target_sha: String, message: String, signed: bool },
    PushTag { name: String, target_sha: String, object_sha: String, remote: String, remote_url: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleaseEvidence {
    pub native_id: String, pub tag: String, pub target_sha: String,
    pub asset_name: Option<String>, pub sha256: Option<String>,
    /// The observed release or tag, or the containing release for an attached asset.
    /// Deleted/local actions and standalone package uploads have no resource handle.
    #[serde(default)]
    pub result: Option<crate::ForgeResourceHandle>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReleaseAssetRequest {
    Begin { name: String, size: u64, content_type: String },
    Append { selection_id: String, offset: u64, bytes: Vec<u8> },
    Seal { selection_id: String },
    Discard { selection_id: String, confirmed: bool },
    Download { tag: String, asset_id: String },
    Handover { selection_id: String },
    Handovers,
    RevokeHandover { selection_id: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleaseAssetProvenance {
    pub context: ForgeCacheContext, pub tag: String, pub target_sha: String,
    pub asset_id: String, pub asset_name: String, pub sha256: String,
    pub bytes: u64, pub fetched_ms: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReleaseAssetResponse {
    Staging { selection_id: String, received: u64 },
    Selected { asset: ForgeSelectedReleaseAsset },
    Downloaded { ticket: String, provenance: ForgeReleaseAssetProvenance },
    HandedOver { asset: ForgeSelectedReleaseAsset, thread_id: String },
    Handovers { assets: Vec<ForgeSelectedReleaseAsset> },
    Discarded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleaseSelectedFiles {
    pub context: ForgeCacheContext,
    pub assets: Vec<ForgeSelectedReleaseAsset>,
}

impl ForgeReleaseWrite {
    pub fn tag_target(&self) -> (&str, &str) {
        use ForgeReleaseWrite::*;
        match self {
            Create {tag,target_sha,..}|Edit {tag,target_sha,..}|Publish {tag,target_sha,..}|UploadAsset {tag,target_sha,..}|DeleteAsset {tag,target_sha,..}|DeleteRelease {tag,target_sha,..}|GitlabReleaseLink {tag,target_sha,..}|GitlabPackageUpload {tag,target_sha,..} => (tag,target_sha),
            GitlabAssetLink {tag,target_sha,..} => (tag,target_sha),
            ServerUnsignedTag {name,target_sha}|DeleteTag {name,target_sha,..}|LocalTag {name,target_sha,..}|PushTag {name,target_sha,..} => (name,target_sha),
        }
    }
    pub fn matches_evidence(&self, evidence: &ForgeReleaseEvidence) -> bool {
        let (tag,target)=self.tag_target();
        if evidence.native_id.is_empty() || tag!=evidence.tag || target!=evidence.target_sha {return false;}
        match self {
            Self::UploadAsset {asset,..}|Self::GitlabPackageUpload {asset,..} => evidence.asset_name.as_deref()==Some(asset.name.as_str()) && evidence.sha256.as_deref()==Some(asset.sha256.as_str()),
            Self::DeleteAsset {asset_id,name,sha256,..} => evidence.native_id==*asset_id && evidence.asset_name.as_deref()==Some(name.as_str()) && evidence.sha256.as_deref()==Some(sha256.as_str()),
            Self::GitlabReleaseLink {name,sha256,..} => evidence.asset_name.as_deref()==Some(name.as_str()) && evidence.sha256.as_deref()==Some(sha256.as_str()),
            Self::GitlabAssetLink {name,..} => evidence.asset_name.as_deref()==Some(name.as_str()) && evidence.sha256.is_none(),
            Self::Edit {release_id,..}|Self::Publish {release_id,..}|Self::DeleteRelease {release_id,..} => evidence.native_id==*release_id && evidence.asset_name.is_none() && evidence.sha256.is_none(),
            Self::PushTag {object_sha,..} => evidence.native_id==*object_sha && evidence.asset_name.is_none() && evidence.sha256.is_none(),
            _ => evidence.asset_name.is_none() && evidence.sha256.is_none(),
        }
    }
}

/// A bounded read of a private immutable download. Provider names are never local paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReleaseFileChunk {
    pub ticket: String,
    pub name: String,
    pub offset: u64,
    pub total_bytes: u64,
    pub base64: String,
    pub eof: bool,
    pub sha256: String,
    pub provenance: Option<ForgeReleaseAssetProvenance>,
}
