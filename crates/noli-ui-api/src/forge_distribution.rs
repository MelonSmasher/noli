//! Native distribution requests select resources, never credentials or arbitrary endpoints.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCacheContext, ForgeSelectedReleaseAsset};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgePackageKind { Generic, Container, Npm, Maven, Pypi, Nuget, Rubygems, Cargo }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "resource", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeDistributionFile {
    Package { package_id: String, file_id: String, name: String, version: String, filename: String, sha256: String },
    ContainerBlob { repository_id: String, digest: String },
    SecureFile { id: String, name: String, sha256: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeDistributionRead {
    Access { kind: ForgePackageKind },
    ArtifactRegistryAccess {},
    Packages { kind: ForgePackageKind, page: u32 },
    Package { kind: ForgePackageKind, name: String, version: String },
    PackageVersions { kind: ForgePackageKind, name: String, page: u32 },
    PackageFiles { package_id: String, page: u32 },
    Containers { page: u32 },
    Container { repository_id: String },
    ContainerTags { repository_id: String, page: u32 },
    ContainerTag { repository_id: String, tag: String },
    SecureFiles { page: u32 },
    SecureFile { id: String },
    Download { file: ForgeDistributionFile },
}

/// All writes require an operation-bound approval. A deletion names its observed revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeDistributionWrite {
    UploadPackage { kind: ForgePackageKind, name: String, version: String, file: ForgeSelectedReleaseAsset },
    DeletePackage { kind: ForgePackageKind, package_id: String, name: String, version: String, expected_digest: String, confirmed: bool },
    DeletePackageFile { file: ForgeDistributionFile, confirmed: bool },
    UploadContainer { repository_id: String, tag: String, manifest: ForgeSelectedReleaseAsset, blobs: Vec<ForgeSelectedReleaseAsset> },
    DeleteContainer { repository_id: String, expected_digest: String, confirmed: bool },
    DeleteContainerTag { repository_id: String, tag: String, digest: String, confirmed: bool },
    CreateSecureFile { file: ForgeSelectedReleaseAsset },
    /// Native retrieval of one exact npm archive. No executable, argv, environment or registry URL.
    FetchPackage { manager: ForgePackageManager, package: String, version: String },
    /// Uses a newly exchanged Artifact Registry audience token, never the account token.
    FetchArtifactPackage { manager: ForgePackageManager, package: String, version: String },
    DeleteSecureFile { id: String, name: String, sha256: String, confirmed: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeDistributionItem {
    pub id: String,
    pub name: String,
    pub version: Option<String>,
    pub kind: ForgePackageKind,
    pub sha256: Option<String>,
    pub size: Option<u64>,
    pub web_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeDistributionDownload {
    pub ticket: String,
    pub source: ForgeDistributionFile,
    pub sha256: String,
    pub bytes: u64,
    pub fetched_ms: i64,
    pub expires_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeDistributionData {
    Access { allowed: bool, reason: Option<String> },
    ArtifactRegistryAccess { status: ForgeArtifactRegistryStatus },
    Items { items: Vec<ForgeDistributionItem>, next_page: Option<u32>, truncated: bool },
    Item { item: ForgeDistributionItem, revision: String },
    Downloaded { file: ForgeDistributionDownload },
    Unsupported { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeDistributionResponse {
    pub context: ForgeCacheContext,
    pub checked_ms: i64,
    pub data: ForgeDistributionData,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeArtifactRegistryStatus {
    pub issuer: String,
    pub subject: String,
    pub audience: Vec<String>,
    pub expires_ms: i64,
    pub registry_base: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgePackageManager { Docker, Npm, Cargo, Pip, Maven, Nuget, Generic }

/// A bounded provider receipt binds to the complete approved operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeDistributionEvidence {
    pub operation: ForgeDistributionWrite,
    pub native_id: Option<String>,
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<ForgeSelectedReleaseAsset>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn distribution_intents_reject_credentials_and_endpoints() {
        for extra in ["token", "credential", "url", "owner", "account"] {
            let mut value = json!({"action":"packages","kind":"generic","page":0});
            value[extra] = json!("private-canary");
            assert!(serde_json::from_value::<ForgeDistributionRead>(value).is_err());
        }
        assert!(serde_json::from_value::<ForgeDistributionWrite>(json!({
            "action":"delete_container_tag","repository_id":"9","tag":"latest","digest":"sha256:abc"
        })).is_err(), "destructive intent must carry explicit confirmation");
        assert!(serde_json::from_value::<ForgeDistributionWrite>(json!({
            "action":"fetch_package","manager":"npm","package":"@org/app","version":"1.0.0","token":"private-canary"
        })).is_err());
        assert!(serde_json::from_value::<ForgeDistributionRead>(json!({"action":"artifact_registry_access"})).is_ok());
        for extra in ["registry", "token", "credential", "url", "owner", "account"] {
            let mut value=json!({"action":"artifact_registry_access"});
            value[extra]=json!("private-canary");
            assert!(serde_json::from_value::<ForgeDistributionRead>(value).is_err(),"unexpected field {extra} must not be ignored");
        }
        assert!(serde_json::from_value::<ForgeDistributionWrite>(json!({"action":"fetch_artifact_package","manager":"npm","package":"@org/app","version":"1.0.0","registry":"https://attacker.invalid"})).is_err());
    }
}
