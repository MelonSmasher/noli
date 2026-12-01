//! Native forge HTTP. Callers select an origin and actor explicitly; this module
//! never discovers credentials, invokes tools, or falls back to another actor.
//!
//! Keep one `NativeTransport` per server. Its account-scoped budgets survive
//! credential renewal and origin revision changes. Mutation admissions are
//! serialized and spaced by at least one second by default. Only reads retry.
//! Validators belong in the caller's origin/account/resource-keyed cache.

pub mod download;
mod attestation;
mod http;
mod pagination;
mod scheduler;
mod trust;

pub use pagination::{CursorPage, PageLimits, PageResult, RestPage, paginate_graphql, paginate_rest, request_rest_page, request_rest_page_with_limits};
pub use trust::CaTrust;

use std::collections::HashMap;
use std::fmt;
use std::hash::BuildHasher;
use std::sync::Arc;
use std::time::Duration;

use noli_ui_api::{ForgeAccountId, ForgeKind, ForgeOrigin};
use parking_lot::Mutex;
use reqwest::header::{HeaderMap, HeaderValue};
use serde::de::DeserializeOwned;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::ForgeError;
use scheduler::Scheduler;
use trust::ValidatedOrigin;

/// Watcher traffic cannot spend the interactive reserve; agent reads and writes can.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    Interactive,
    Mutation,
    Watcher,
}

impl Priority {
    fn index(self) -> usize {
        match self {
            Self::Interactive => 0,
            Self::Mutation => 1,
            Self::Watcher => 2,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TransportConfig {
    /// Only literal loopback IPs, never arbitrary hosts or cleartext production URLs.
    pub allow_loopback_http: bool,
    pub connect_timeout: Duration,
    /// Bounds the entire operation, including scheduling, redirects and retries.
    pub request_timeout: Duration,
    pub max_wire_bytes: usize,
    pub max_decoded_bytes: usize,
    pub max_expansion_ratio: usize,
    pub max_request_bytes: usize,
    pub max_redirects: usize,
    pub max_read_retries: usize,
    pub max_scopes: usize,
    pub concurrent_requests: usize,
    pub requests_per_window: u32,
    pub interactive_reserve: u32,
    pub budget_window: Duration,
    pub mutation_spacing: Duration,
    pub secondary_backoff: Duration,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            allow_loopback_http: false,
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(90),
            max_wire_bytes: 8 * 1024 * 1024,
            max_decoded_bytes: 16 * 1024 * 1024,
            max_expansion_ratio: 100,
            max_request_bytes: 2 * 1024 * 1024,
            max_redirects: 5,
            max_read_retries: 2,
            max_scopes: 256,
            concurrent_requests: 4,
            requests_per_window: 60,
            interactive_reserve: 10,
            budget_window: Duration::from_secs(60),
            mutation_spacing: Duration::from_secs(1),
            secondary_backoff: Duration::from_secs(60),
        }
    }
}

/// A sensitive HTTP header, not serializable and never printed by Debug.
#[derive(Clone)]
pub struct BearerCredential(HeaderValue);

impl BearerCredential {
    pub fn new(token: &str) -> Result<Self, ForgeError> {
        if token.is_empty()
            || token.len() > 16 * 1024
            || !token.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(ForgeError::Input("Invalid forge bearer credential.".into()));
        }
        let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| ForgeError::Input("Invalid forge bearer credential.".into()))?;
        value.set_sensitive(true);
        Ok(Self(value))
    }
}

impl fmt::Debug for BearerCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BearerCredential([redacted])")
    }
}

#[derive(Debug, Clone)]
pub enum ActorContext {
    /// An intentional public metadata read. Authentication failures never select this.
    PublicMetadata,
    Account {
        id: ForgeAccountId,
        credential: BearerCredential,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Validators {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

impl Validators {
    fn from_headers(headers: &HeaderMap) -> Self {
        let text = |name| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        Self {
            etag: text("etag"),
            last_modified: text("last-modified"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truncation {
    WireBytes,
    DecodedBytes,
    ExpansionRatio,
    Items,
    Pages,
}

/// Byte downloads return an explicit file receipt, never an empty JSON success.
pub enum ApiBody {
    Bytes(Vec<u8>),
    Download(download::DownloadReceipt),
}
impl ApiBody {
    pub fn bytes(&self) -> Result<&[u8], ForgeError> {
        match self {
            Self::Bytes(bytes) => Ok(bytes),
            Self::Download(_) => Err(ForgeError::Failed("A file download cannot be decoded as an API body.".into())),
        }
    }
    pub fn into_bytes(self) -> Result<Vec<u8>, ForgeError> {
        match self {
            Self::Bytes(bytes) => Ok(bytes),
            Self::Download(_) => Err(ForgeError::Failed("A file download cannot be decoded as an API body.".into())),
        }
    }
}
impl fmt::Debug for ApiBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bytes(bytes) => f.debug_struct("Bytes").field("length", &bytes.len()).finish(),
            Self::Download(receipt) => f.debug_tuple("Download").field(receipt).finish(),
        }
    }
}

/// Body bytes are bounded, and partial bodies are never treated as valid JSON.
/// Typed acquisition intents also return bounded HTTP 400/401/403 protocol
/// receipts. Their bodies are private OAuth input, never diagnostics or cache
/// entries. Consumers must move body bytes into a zeroizing buffer immediately.
pub struct ApiResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: ApiBody,
    pub validators: Validators,
    pub truncation: Option<Truncation>,
}

impl fmt::Debug for ApiResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiResponse")
            .field("status", &self.status)
            .field("body", &self.body)
            .field("truncation", &self.truncation)
            .finish_non_exhaustive()
    }
}

impl ApiResponse {
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, ForgeError> {
        if self.truncation.is_some() {
            return Err(ForgeError::Failed(
                "Forge response was truncated; refusing partial JSON.".into(),
            ));
        }
        serde_json::from_slice(self.body.bytes()?)
            .map_err(|_| ForgeError::Failed("Forge returned invalid JSON.".into()))
    }
}

/// Redirects never turn a mutation into a read or replay its body.
#[derive(Debug, Clone, Default)]
pub enum RedirectPolicy {
    #[default]
    SameOrigin,
    /// Exact HTTPS origins, not suffixes. Every redirect hop after leaving the
    /// API origin is anonymous, including any later hop back to the API.
    SignedDownload { allowed_origins: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationMethod {
    Post,
    Put,
    Patch,
    Delete,
}

#[derive(Clone, Copy)]
enum GitlabOAuthOperation {
    Refresh,
    Revoke,
}

#[derive(Clone, Copy)]
enum OAuthOperation {
    GithubDeviceBegin,
    GithubDevicePoll,
    GithubDeviceRefresh,
    GitlabAuthorizationCode,
    GitlabPkceRefresh,
}
#[derive(Clone)]
enum Intent {
    Rest {
        path: String,
        method: Option<MutationMethod>,
        body: Option<bytes::Bytes>,
    },
    GithubReleaseNotes { path: String, body: bytes::Bytes },
    Graphql {
        body: bytes::Bytes,
        mutation: bool,
        estimated_cost: u32,
    },
    GitlabOAuth {
        operation: GitlabOAuthOperation,
        body: bytes::Bytes,
    },
    GitlabTokenInfo,
    GitlabArtifactToken { body: bytes::Bytes },
    OAuth {
        operation: OAuthOperation,
        body: bytes::Bytes,
    },
    ReleaseUpload {
        destination: ReleaseUploadDestination,
        body: bytes::Bytes,
        content_type: String,
    },
}

#[derive(Clone)]
enum ReleaseUploadDestination {
    Github { owner: String, repository: String, release_id: String, upload_url: String },
    Gitlab { project_id: String, package: String, version: String, filename: String },
    GitlabSecureFile { project_id: String },
    GitlabIssueAttachment { project_id: String },
    GithubIssueAttachment { repository_id: String },
}

/// Internal application intent, never a model-facing arbitrary-URL proxy.
/// REST paths are relative to the configured API base. Query strings are added
/// through `query`, not embedded in paths. No caller-supplied auth/host headers.
#[derive(Clone)]
pub struct ApiRequest {
    intent: Intent,
    download: Option<download::DownloadIntent>,
    /// Only provider-observed GitHub bundle URLs, fetched anonymously with DNS pinning.
    attestation_bundle_url: Option<String>,
    github_merge_receipt: bool,
    sensitive: bool,
    private_response: Option<PrivateResponse>,
    // Only attachments allocate immutable hash state, shared cheaply by request clones.
    // Keep ordinary request/future layouts small; mutable metadata is compared separately.
    cached_write_intent: Option<Arc<sha2::Sha256>>,
    pub query: Vec<(String, String)>,
    pub priority: Priority,
    pub validators: Validators,
    pub max_bytes: usize,
    pub redirects: RedirectPolicy,
}
#[derive(Clone,Copy)]
enum PrivateResponse { NpmMetadata, SelectedFile }

impl fmt::Debug for ApiRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiRequest")
            .field("mutation", &self.is_mutation())
            .field("priority", &self.priority)
            .field("max_bytes", &self.max_bytes)
            .finish_non_exhaustive()
    }
}

impl ApiRequest {
    /// Cache identity for a normal REST read. OAuth, writes and signed downloads never qualify.
    pub fn rest_read_cache_key(&self)->Option<String> {
        if self.sensitive || self.private_response.is_some() || self.download.is_some() || self.attestation_bundle_url.is_some() || !matches!(self.redirects,RedirectPolicy::SameOrigin) {return None;}
        let Intent::Rest {path,method:None,body:None}=&self.intent else {return None};
        serde_json::to_string(&(path,&self.query,self.max_bytes)).ok()
    }
    pub fn is_graphql_read(&self)->bool {
        !self.sensitive && self.download.is_none() && matches!(self.intent,Intent::Graphql {mutation:false,..}) && matches!(self.redirects,RedirectPolicy::SameOrigin)
    }
    pub fn get(path: impl Into<String>) -> Self {
        Self {
            intent: Intent::Rest {
                path: path.into(),
                method: None,
                body: None,
            },
            query: Vec::new(),
            priority: Priority::Interactive,
            validators: Validators::default(),
            max_bytes: 16 * 1024 * 1024,
            redirects: RedirectPolicy::SameOrigin,
            download: None,
            attestation_bundle_url: None,
            github_merge_receipt: false,
            sensitive: false,
            private_response: None,
            cached_write_intent: None,
        }
    }
    pub(crate) fn npm_metadata(package:&str)->Self {
        Self {private_response:Some(PrivateResponse::NpmMetadata),max_bytes:256*1024,..Self::get(crate::releases::encode(package))}
    }
    pub(crate) fn selected_file_download(path:String)->Self {
        Self {private_response:Some(PrivateResponse::SelectedFile),..Self::get(path)}
    }

    pub(crate) fn github_attestation_bundle(url: String) -> Self {
        Self { attestation_bundle_url: Some(url), max_bytes: crate::attestations::MAX_BUNDLE_BYTES, ..Self::get("") }
    }

    pub fn mutation(
        method: MutationMethod,
        path: impl Into<String>,
        body: Option<Vec<u8>>,
    ) -> Self {
        Self {
            intent: Intent::Rest {
                path: path.into(),
                method: Some(method),
                body: body.map(Into::into),
            },
            priority: Priority::Mutation,
            ..Self::get("")
        }
    }

    /// Suppress all provider body and header diagnostics for an intent carrying
    /// private input. The response may echo that input in otherwise public error
    /// fields; status-only diagnostics remain safe for durable operation errors.
    /// Sensitive reads cannot supply cache identities.
    pub fn sensitive(mut self) -> Self {
        self.sensitive = true;
        self
    }

    fn has_sensitive_diagnostics(&self) -> bool {
        self.sensitive || self.private_response.is_some() || self.is_oauth()
            || matches!(self.intent, Intent::GitlabTokenInfo | Intent::GitlabArtifactToken { .. } | Intent::ReleaseUpload { .. })
    }

    /// GitHub's POST generate-notes endpoint is read-only. No arbitrary POST path is accepted.
    pub fn github_release_notes(owner: &str, repository: &str, tag: &str, target_sha: &str, previous_tag: Option<&str>) -> Result<Self, ForgeError> {
        for component in [owner, repository] {
            if component.is_empty() || component.len() > 255 || component.chars().any(|c| c.is_control() || "/\\?#".contains(c)) {
                return Err(ForgeError::Input("Invalid release-notes repository path.".into()));
            }
        }
        crate::releases::validate_tag(tag)?;
        if !crate::releases::sha(target_sha) {return Err(ForgeError::Input("Generated notes require an exact commit SHA.".into()));}
        if let Some(previous) = previous_tag {crate::releases::validate_tag(previous)?;}
        let mut payload = serde_json::json!({"tag_name":tag,"target_commitish":target_sha});
        if let Some(previous) = previous_tag {payload["previous_tag_name"] = previous.into();}
        let body = serde_json::to_vec(&payload).map_err(|_|ForgeError::Input("Cannot encode generated notes request.".into()))?;
        Ok(Self {intent:Intent::GithubReleaseNotes {path:format!("repos/{}/{}/releases/generate-notes",crate::releases::encode(owner),crate::releases::encode(repository)),body:body.into()},max_bytes:256*1024,..Self::get("")})
    }

    /// GitHub returns HTTP 200 even when its merge endpoint rejects protection.
    pub fn require_github_merge_receipt(mut self) -> Self {
        self.github_merge_receipt = true;
        self
    }

    /// An immutable, size/digest-bound body. The caller still needs the operation's final-send approval.
    pub fn github_release_asset_upload(owner: &str, repository: &str, release_id: &str, upload_url: &str,
        selected: &noli_ui_api::ForgeSelectedReleaseAsset, body: bytes::Bytes) -> Result<Self, ForgeError> {
        Self::release_upload(ReleaseUploadDestination::Github {owner:owner.into(),repository:repository.into(),release_id:release_id.into(),upload_url:upload_url.into()},selected,body)
    }
    pub fn gitlab_package_upload(project_id: &str, package: &str, version: &str,
        selected: &noli_ui_api::ForgeSelectedReleaseAsset, body: bytes::Bytes) -> Result<Self, ForgeError> {
        crate::releases::validate_filename(package)?;
        crate::releases::validate_filename(version)?;
        Self::release_upload(ReleaseUploadDestination::Gitlab {project_id:project_id.into(),package:package.into(),version:version.into(),filename:selected.name.clone()},selected,body)
    }
    /// Multipart bytes come only from a private selected file. Neither Debug nor the
    /// provider error path includes its content. The boundary is digest-bound and stable.
    pub fn gitlab_secure_file_upload(project_id: &str, selected: &noli_ui_api::ForgeSelectedReleaseAsset,
        body: bytes::Bytes) -> Result<Self, ForgeError> {
        use sha2::{Digest, Sha256};
        crate::releases::validate_filename(&selected.name)?;
        if body.len()>5*1024*1024 || body.len() as u64!=selected.size || format!("{:x}",Sha256::digest(&body))!=selected.sha256 {
            return Err(ForgeError::Input("The selected secure file size or checksum changed.".into()));
        }
        let boundary=format!("noli{}",selected.sha256);
        if body.windows(boundary.len()).any(|part| part==boundary.as_bytes()) {
            return Err(ForgeError::Input("The selected secure file conflicts with its multipart delimiter.".into()));
        }
        let prefix=format!("--{boundary}\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\n{}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: application/octet-stream\r\n\r\n",selected.name,selected.name);
        let suffix=format!("\r\n--{boundary}--\r\n");
        let mut multipart=Vec::with_capacity(prefix.len()+body.len()+suffix.len());
        multipart.extend_from_slice(prefix.as_bytes()); multipart.extend_from_slice(&body); multipart.extend_from_slice(suffix.as_bytes());
        Ok(Self {intent:Intent::ReleaseUpload {destination:ReleaseUploadDestination::GitlabSecureFile {project_id:project_id.into()},body:multipart.into(),content_type:format!("multipart/form-data; boundary={boundary}")},priority:Priority::Mutation,..Self::get("")})
    }
    /// Only private storage bytes reach this constructor. The multipart body is also approval-fingerprinted.
    pub fn gitlab_issue_attachment_upload(project_id: &str, selected: &noli_ui_api::ForgeSelectedReleaseAsset, bytes: bytes::Bytes) -> Result<Self, ForgeError> {
        let mut request = Self::release_upload(ReleaseUploadDestination::GitlabIssueAttachment {project_id:project_id.into()},selected,bytes)?;
        let Intent::ReleaseUpload {body:bytes,..} = &request.intent else {unreachable!("typed upload constructor")};
        let boundary = format!("noli-{}",selected.selection_id);
        if bytes.windows(boundary.len()).any(|w| w == boundary.as_bytes()) {return Err(ForgeError::Input("Selected content conflicts with its multipart boundary.".into()));}
        let header = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",selected.name,selected.content_type);
        let end = format!("\r\n--{boundary}--\r\n");
        let mut body = Vec::with_capacity(header.len() + bytes.len() + end.len());
        body.extend_from_slice(header.as_bytes()); body.extend_from_slice(bytes); body.extend_from_slice(end.as_bytes());
        if let Intent::ReleaseUpload {body:stored,content_type,..} = &mut request.intent {*stored=body.into();*content_type=format!("multipart/form-data; boundary={boundary}");}
        request.cached_write_intent = Some(Arc::new(request.write_intent_fingerprint()?));
        Ok(request)
    }
    pub fn github_issue_attachment_upload(repository_id: &str, selected: &noli_ui_api::ForgeSelectedReleaseAsset, body: bytes::Bytes) -> Result<Self, ForgeError> {
        let mut request = Self::release_upload(ReleaseUploadDestination::GithubIssueAttachment {repository_id:repository_id.into()},selected,body)?;
        request.query = vec![("name".into(),selected.name.clone()),("content_type".into(),selected.content_type.clone()),("repository_id".into(),repository_id.into())];
        if let Intent::ReleaseUpload {content_type,..} = &mut request.intent {*content_type = "application/octet-stream".into();}
        request.cached_write_intent = Some(Arc::new(request.write_intent_fingerprint()?));
        Ok(request)
    }
    fn release_upload(destination: ReleaseUploadDestination, selected: &noli_ui_api::ForgeSelectedReleaseAsset, body: bytes::Bytes) -> Result<Self, ForgeError> {
        use sha2::{Digest, Sha256};
        crate::releases::validate_filename(&selected.name)?;
        if body.len()>32*1024*1024 || body.len() as u64!=selected.size || format!("{:x}",Sha256::digest(&body))!=selected.sha256
            || !crate::releases::valid_asset_content_type(&selected.content_type) {
            return Err(ForgeError::Input("Selected asset bytes, size, digest or content type changed.".into()));
        }
        let query=if matches!(&destination,ReleaseUploadDestination::Github {..}) {vec![("name".into(),selected.name.clone())]} else {Vec::new()};
        Ok(Self {intent:Intent::ReleaseUpload {destination,body,content_type:selected.content_type.clone()},query,priority:Priority::Mutation,..Self::get("")})
    }

    /// Refresh an explicitly selected GitLab account at its web deployment.
    /// Credentials travel only in the form body, never in bearer headers.
    /// Legacy lifecycle validation rejections remain generic failures. Managed
    /// PKCE renewal uses its separate bounded private OAuth receipt intent.
    pub fn gitlab_oauth_refresh(
        client_id: &str,
        refresh_token: &str,
        redirect_uri: &str,
    ) -> Result<Self, ForgeError> {
        Self::gitlab_oauth(
            GitlabOAuthOperation::Refresh,
            &[
                ("grant_type", "refresh_token"),
                ("client_id", client_id),
                ("refresh_token", refresh_token),
                ("redirect_uri", redirect_uri),
            ],
        )
    }

    /// Observe this authenticated OAuth token's grant at the selected GitLab
    /// web deployment. Not an acquisition, mutation or cacheable REST intent.
    pub fn gitlab_token_info() -> Self {
        Self { intent: Intent::GitlabTokenInfo, max_bytes: 64 * 1024, ..Self::get("") }
    }

    /// Native credential exchange, not a cacheable REST read or replayable write.
    pub fn gitlab_artifact_token() -> Self {
        Self {intent:Intent::GitlabArtifactToken {body:bytes::Bytes::from_static(br#"{"audience":"gitlab-artifact-registry","expires_in":900}"#)},max_bytes:64*1024,..Self::get("")}
    }

    /// Revoke a token at the selected GitLab web deployment, without replay.
    pub fn gitlab_oauth_revoke(client_id: &str, token: &str) -> Result<Self, ForgeError> {
        Self::gitlab_oauth(
            GitlabOAuthOperation::Revoke,
            &[("client_id", client_id), ("token", token)],
        )
    }

    /// Begin a GitHub App device grant using an explicitly registered public ID.
    pub fn github_device_begin(client_id: &str) -> Result<Self, ForgeError> {
        Self::oauth(OAuthOperation::GithubDeviceBegin, &[("client_id", client_id)])
    }

    /// One device poll. The provider flow, not transport retries, owns polling.
    pub fn github_device_poll(client_id: &str, device_code: &str) -> Result<Self, ForgeError> {
        Self::oauth(OAuthOperation::GithubDevicePoll, &[
            ("client_id", client_id),
            ("device_code", device_code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ])
    }

    /// Only for a token whose stored provenance proves a GitHub device grant.
    /// The account service must fence rotation before dispatching this intent.
    pub fn github_device_refresh(client_id: &str, refresh_token: &str) -> Result<Self, ForgeError> {
        Self::oauth(OAuthOperation::GithubDeviceRefresh, &[
            ("client_id", client_id),
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
        ])
    }

    /// Exchange once at the selected GitLab deployment, without a client secret.
    pub fn gitlab_authorization_code(
        client_id: &str,
        code: &str,
        redirect_uri: &str,
        code_verifier: &str,
    ) -> Result<Self, ForgeError> {
        if !(43..=128).contains(&code_verifier.len())
            || !code_verifier.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        {
            return Err(ForgeError::Input("Invalid OAuth proof key.".into()));
        }
        Self::oauth(OAuthOperation::GitlabAuthorizationCode, &[
            ("client_id", client_id),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", code_verifier),
            ("grant_type", "authorization_code"),
        ])
    }

    /// Rotate a proven non-confidential GitLab PKCE grant once. The account
    /// lifecycle owner must stage its durable pending fence before dispatch.
    /// Unlike the legacy refresh intent, this returns bounded private OAuth
    /// error receipts so the owner can distinguish rejection from ambiguity.
    pub fn gitlab_pkce_refresh(
        client_id: &str,
        refresh_token: &str,
        redirect_uri: &str,
    ) -> Result<Self, ForgeError> {
        Self::oauth(OAuthOperation::GitlabPkceRefresh, &[
            ("client_id", client_id),
            ("refresh_token", refresh_token),
            ("redirect_uri", redirect_uri),
            ("grant_type", "refresh_token"),
        ])
    }

    fn oauth(operation: OAuthOperation, fields: &[(&str, &str)]) -> Result<Self, ForgeError> {
        if fields.iter().any(|(_, value)| value.is_empty() || value.len() > 16 * 1024
            || value.bytes().any(|b| b.is_ascii_control()))
        {
            return Err(ForgeError::Input("Invalid bounded OAuth form field.".into()));
        }
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields.iter().copied()).finish().into_bytes();
        Ok(Self {
            intent: Intent::OAuth { operation, body: body.into() },
            priority: Priority::Interactive,
            max_bytes: 64 * 1024,
            ..Self::get("")
        })
    }

    fn is_acquisition_oauth(&self) -> bool {
        matches!(self.intent, Intent::OAuth { .. })
    }
    fn gitlab_oauth(
        operation: GitlabOAuthOperation,
        fields: &[(&str, &str)],
    ) -> Result<Self, ForgeError> {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields.iter().copied())
            .finish()
            .into_bytes();
        Ok(Self {
            intent: Intent::GitlabOAuth {
                operation,
                body: body.into(),
            },
            priority: Priority::Mutation,
            ..Self::get("")
        })
    }

    fn is_oauth(&self) -> bool {
        matches!(self.intent, Intent::GitlabOAuth { .. } | Intent::OAuth { .. })
    }

    pub fn graphql_query(
        document: &str,
        variables: serde_json::Value,
        estimated_cost: u32,
    ) -> Result<Self, ForgeError> {
        Self::graphql(document, variables, estimated_cost, false)
    }

    pub fn graphql_mutation(
        document: &str,
        variables: serde_json::Value,
        estimated_cost: u32,
    ) -> Result<Self, ForgeError> {
        Self::graphql(document, variables, estimated_cost, true)
    }

    fn graphql(
        document: &str,
        variables: serde_json::Value,
        estimated_cost: u32,
        mutation: bool,
    ) -> Result<Self, ForgeError> {
        use graphql_parser::query::{Definition, OperationDefinition};
        if document.len() > 1024 * 1024 || estimated_cost == 0 || estimated_cost > 100_000 {
            return Err(ForgeError::Input(
                "GraphQL document or cost exceeds the request bound.".into(),
            ));
        }
        let parsed = graphql_parser::parse_query::<&str>(document)
            .map_err(|_| ForgeError::Input("Invalid GraphQL document.".into()))?;
        let mut operations = 0;
        for definition in parsed.definitions {
            if let Definition::Operation(op) = definition {
                operations += 1;
                let matches = match op {
                    OperationDefinition::SelectionSet(_) | OperationDefinition::Query(_) => {
                        !mutation
                    }
                    OperationDefinition::Mutation(_) => mutation,
                    OperationDefinition::Subscription(_) => false,
                };
                if !matches {
                    return Err(ForgeError::Input(
                        "GraphQL operation does not match its read/mutation intent.".into(),
                    ));
                }
            }
        }
        if operations != 1 || !variables.is_object() {
            return Err(ForgeError::Input(
                "GraphQL requires one operation and an object of variables.".into(),
            ));
        }
        let body =
            serde_json::to_vec(&serde_json::json!({ "query": document, "variables": variables }))
                .map_err(|_| ForgeError::Input("Could not encode GraphQL request.".into()))?;
        Ok(Self {
            intent: Intent::Graphql {
                body: body.into(),
                mutation,
                estimated_cost,
            },
            priority: if mutation {
                Priority::Mutation
            } else {
                Priority::Interactive
            },
            ..Self::get("")
        })
    }

    /// Hash immutable intent content only during construction for large attachments.
    fn write_intent_fingerprint(&self) -> Result<sha2::Sha256, ForgeError> {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        let mut field = |value: &[u8]| { digest.update((value.len() as u64).to_le_bytes()); digest.update(value); };
        match &self.intent {
            Intent::Rest { path, method: Some(method), body } => {
                field(&[0, match method { MutationMethod::Post => 0, MutationMethod::Put => 1, MutationMethod::Patch => 2, MutationMethod::Delete => 3 }]);
                field(path.as_bytes());
                field(&[u8::from(body.is_some())]);
                field(body.as_deref().unwrap_or_default());
            },
            Intent::Graphql { body, mutation: true, .. } => { field(&[1]); field(body); },
            Intent::ReleaseUpload {destination,body,content_type} => {
                field(&[2]);
                match destination {
                    ReleaseUploadDestination::Github {owner,repository,release_id,upload_url} => {field(&[0]);for value in [owner,repository,release_id,upload_url] {field(value.as_bytes());}},
                    ReleaseUploadDestination::Gitlab {project_id,package,version,filename} => {field(&[1]);for value in [project_id,package,version,filename] {field(value.as_bytes());}},
                    ReleaseUploadDestination::GitlabSecureFile {project_id} => {field(&[4]);field(project_id.as_bytes());},
                    ReleaseUploadDestination::GitlabIssueAttachment {project_id} => {field(&[2]);field(project_id.as_bytes());},
                    ReleaseUploadDestination::GithubIssueAttachment {repository_id} => {field(&[3]);field(repository_id.as_bytes());},
                }
                field(content_type.as_bytes()); field(body);
            },
            _ => return Err(ForgeError::Input("Only native mutation intents have write fingerprints.".into())),
        }
        Ok(digest)
    }

    /// Compare exact revalidated intents without walking cached attachment bytes again.
    pub fn write_fingerprint(&self) -> Result<[u8; 32], ForgeError> {
        use sha2::Digest;
        let mut digest = match &self.cached_write_intent {
            Some(cached) => cached.as_ref().clone(),
            None => self.write_intent_fingerprint()?,
        };
        let mut field = |value: &[u8]| { digest.update((value.len() as u64).to_le_bytes()); digest.update(value); };
        field(&[u8::from(self.github_merge_receipt)]);
        for (key, value) in &self.query { field(key.as_bytes()); field(value.as_bytes()); }
        Ok(digest.finalize().into())
    }
    pub fn is_mutation(&self) -> bool {
        matches!(
            self.intent,
            Intent::Rest {
                method: Some(_),
                ..
            } | Intent::Graphql { mutation: true, .. }
                | Intent::GitlabOAuth { .. }
                | Intent::OAuth { .. }
                | Intent::ReleaseUpload { .. }
        )
    }

    pub(crate) fn body(&self) -> Option<&bytes::Bytes> {
        match &self.intent {
            Intent::Rest { body, .. } => body.as_ref(),
            Intent::GitlabTokenInfo => None,
            Intent::Graphql { body, .. } | Intent::GitlabOAuth { body, .. }
                | Intent::OAuth { body, .. } | Intent::ReleaseUpload {body,..} | Intent::GithubReleaseNotes {body,..} | Intent::GitlabArtifactToken {body} => Some(body),
        }
    }
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct ScopeKey {
    origin: String,
    account: Option<String>,
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct ClientKey {
    scope: ScopeKey,
    revision: u64,
    trust: Option<String>,
    rest: String,
    graphql: Option<String>,
}

#[derive(Debug, Default)]
struct Registry {
    budgets: HashMap<ScopeKey, Arc<Scheduler>>,
    clients: HashMap<ClientKey, reqwest::Client>,
}

#[derive(Debug, Clone)]
pub struct NativeTransport {
    config: Arc<TransportConfig>,
    registry: Arc<Mutex<Registry>>,
}

impl NativeTransport {
    pub fn new(config: TransportConfig) -> Result<Self, ForgeError> {
        if config.concurrent_requests < 2
            || config.concurrent_requests > 64
            || config.requests_per_window <= config.interactive_reserve
            || config.interactive_reserve == 0
            || config.max_wire_bytes == 0
            || config.max_decoded_bytes == 0
            || config.max_expansion_ratio == 0
            || config.max_request_bytes == 0
            || config.max_scopes == 0
            || config.max_redirects > 10
            || config.max_read_retries > 5
            || config.request_timeout.is_zero()
            || config.connect_timeout.is_zero()
            || config.budget_window.is_zero()
            || config.secondary_backoff.is_zero()
            || config.request_timeout > Duration::from_secs(3600)
            || config.budget_window > Duration::from_secs(86400)
            || config.mutation_spacing > Duration::from_secs(3600)
            || config.secondary_backoff > Duration::from_secs(86400)
        {
            return Err(ForgeError::Input(
                "Invalid native forge transport limits.".into(),
            ));
        }
        Ok(Self {
            config: Arc::new(config),
            registry: Arc::default(),
        })
    }

    /// A credential-free client restricted to typed authorization intents.
    /// Acquisition shares the origin's anonymous scheduler budget; creating a
    /// new login does not create a fresh budget or an unbounded registry entry.
    pub fn oauth_client(
        &self,
        origin: ForgeOrigin,
        trust: Option<CaTrust>,
    ) -> Result<ForgeClient, ForgeError> {
        let mut client = self.client(origin, trust, ActorContext::PublicMetadata)?;
        client.oauth_only = true;
        Ok(client)
    }
    pub fn client(
        &self,
        origin: ForgeOrigin,
        trust: Option<CaTrust>,
        actor: ActorContext,
    ) -> Result<ForgeClient, ForgeError> {
        let validated =
            ValidatedOrigin::new(origin, trust.as_ref(), self.config.allow_loopback_http)?;
        let account = match &actor {
            ActorContext::PublicMetadata => None,
            ActorContext::Account { id, .. } if !id.0.is_empty() => Some(id.0.clone()),
            ActorContext::Account { .. } => {
                return Err(ForgeError::Input(
                    "Forge actor requires an account ID.".into(),
                ));
            }
        };
        let scope = ScopeKey {
            origin: validated.origin.id.0.clone(),
            account,
        };
        let key = ClientKey {
            scope: scope.clone(),
            revision: validated.origin.revision,
            trust: trust.as_ref().map(|ca| ca.fingerprint().to_owned()),
            rest: validated.rest.as_str().to_owned(),
            graphql: validated
                .graphql
                .as_ref()
                .map(|url| url.as_str().to_owned()),
        };
        let mut registry = self.registry.lock();
        if !registry.budgets.contains_key(&scope)
            && registry.budgets.len() >= self.config.max_scopes
        {
            return Err(ForgeError::Failed(
                "Native forge account scope limit reached.".into(),
            ));
        }
        let http = if let Some(client) = registry.clients.get(&key) {
            client.clone()
        } else {
            let client = http::build_client(&self.config, trust.as_ref())?;
            // Budget state is not evicted. Idle connection pools may be rebuilt.
            if registry.clients.len() >= self.config.max_scopes {
                registry.clients.clear();
            }
            registry.clients.insert(key, client.clone());
            client
        };
        let jitter_seed = registry.budgets.hasher().hash_one(&scope);
        let scheduler = registry
            .budgets
            .entry(scope)
            .or_insert_with(|| Arc::new(Scheduler::new(self.config.clone(), jitter_seed)))
            .clone();
        Ok(ForgeClient {
            origin: validated,
            actor,
            http,
            scheduler,
            config: self.config.clone(),
            oauth_only: false,
        })
    }

    /// Local and observed provider headroom for an existing account scope,
    /// without creating a scope or sending a request. Empty for unknown scopes.
    pub fn rate_headroom(&self, origin: &noli_ui_api::ForgeOriginId, account: &noli_ui_api::ForgeAccountId) -> Vec<RateHeadroom> {
        let scope = ScopeKey { origin: origin.0.clone(), account: Some(account.0.clone()) };
        let scheduler = self.registry.lock().budgets.get(&scope).cloned();
        scheduler.map(|scheduler| scheduler.headroom()).unwrap_or_default()
    }

    /// Bounded, credential-free scheduler pressure for an existing account scope.
    pub fn local_pressure(&self, origin: &noli_ui_api::ForgeOriginId, account: &noli_ui_api::ForgeAccountId) -> Option<LocalPressure> {
        let scope = ScopeKey { origin: origin.0.clone(), account: Some(account.0.clone()) };
        let scheduler = self.registry.lock().budgets.get(&scope).cloned();
        scheduler.map(|scheduler| scheduler.pressure())
    }
}

/// One local fixed-window budget or an unexpired observed provider window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateHeadroom {
    /// `local`, `rest`, `search` or `graphql`.
    pub budget: &'static str,
    pub remaining: u32,
    pub limit: u32,
    pub reset_in: Duration,
}

/// A local scheduler snapshot, not a promise that a request can be admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalPressure {
    pub active_requests: usize,
    pub queued_requests: usize,
    pub mutation_active: bool,
    pub interactive_reserve: u32,
    pub backoff_in: Duration,
    pub mutation_ready_in: Duration,
    /// Requests admitted in the current local window, by who asked for them.
    pub window_interactive: u32,
    pub window_mutations: u32,
    pub window_watchers: u32,
}

/// Credential-bound native account evidence. Raw clients have no native record.
/// Borrowing does not copy scopes or establish an operation-specific permission.
pub enum NativeAccountEvidence<'a> {
    Unknown,
    Verified(&'a noli_ui_api::NativeForgeAccount),
}

/// Account services implement this with generation checks and revocation-linked
/// cancellation. Provider adapters use this trait, not a retained raw client.
/// The returned future is statically dispatched and does not require boxing.
pub trait ForgeRequester: Send + Sync {
    fn origin(&self) -> &ForgeOrigin;

    /// Borrow evidence for the selected native credential. Implementations bind
    /// the account and generation to this context and revalidate authority around
    /// provider I/O. None means no native account. Some(Unknown) means native
    /// credential provenance is unavailable, including unverified GitLab scopes.
    fn native_account_evidence(&self, _context: &noli_ui_api::ForgeCacheContext) -> Result<Option<NativeAccountEvidence<'_>>, ForgeError> {
        Ok(None)
    }

    fn request(
        &self,
        request: ApiRequest,
        cancel: &CancellationToken,
    ) -> impl Future<Output = Result<ApiResponse, ForgeError>> + Send;
}

#[derive(Debug, Clone)]
pub struct ForgeClient {
    origin: ValidatedOrigin,
    actor: ActorContext,
    http: reqwest::Client,
    scheduler: Arc<Scheduler>,
    config: Arc<TransportConfig>,
    oauth_only: bool,
}

impl ForgeClient {
    pub fn origin(&self) -> &ForgeOrigin {
        &self.origin.origin
    }

    pub async fn request(
        &self,
        request: ApiRequest,
        cancel: &CancellationToken,
    ) -> Result<ApiResponse, ForgeError> {
        self.execute(request, cancel).await
    }

    /// Runs once after transport admission and request construction, immediately before send.
    pub async fn request_with_before_send<F, Fut>(
        &self, request: ApiRequest, cancel: &CancellationToken, before_send: F,
    ) -> Result<ApiResponse, ForgeError>
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<(), ForgeError>> + Send,
    {
        if !request.is_mutation() {
            return Err(ForgeError::Input("Final write authority requires a mutation intent.".into()));
        }
        self.execute_with_before_send(request, cancel, before_send).await
    }
}

impl ForgeRequester for ForgeClient {
    fn origin(&self) -> &ForgeOrigin {
        &self.origin.origin
    }

    async fn request(
        &self,
        request: ApiRequest,
        cancel: &CancellationToken,
    ) -> Result<ApiResponse, ForgeError> {
        self.execute(request, cancel).await
    }
}

fn cancelled() -> ForgeError {
    ForgeError::Cancelled("Forge request cancelled.".into())
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.origin() == b.origin()
}

#[cfg(test)]
#[test]
fn attachment_fingerprint_cache_keeps_request_storage_pointer_sized() {
    let request = ApiRequest::get("issues");
    assert!(request.cached_write_intent.is_none());
    assert_eq!(std::mem::size_of_val(&request.cached_write_intent), std::mem::size_of::<usize>());
}
