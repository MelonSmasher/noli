//! Vertex service-account JWT and ADC refresh. JSON is borrowed from a zeroizing
//! vault buffer, never written to a file, environment variable, request or log.
use super::{errors, transport};
use crate::accounts::AccountRecord;
use crate::auth::refresh::ServiceAccountAccess;
use crate::auth::{AccessGrant, AuthError, AuthHeader, CredentialVault, SecretMaterial};
use crate::ids::AccountId;
use crate::provider::{Channel, ProviderError, VertexLocation};
use async_trait::async_trait;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;
use zeroize::Zeroizing;

#[derive(Deserialize)]
struct Credential<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    project_id: Option<&'a str>,
    quota_project_id: Option<&'a str>,
    client_email: Option<&'a str>,
    // PEM strings contain JSON escapes, so borrow when possible and zeroize the
    // unavoidable decoded allocation on drop.
    private_key: Option<Zeroizing<String>>,
    private_key_id: Option<&'a str>,
    client_id: Option<&'a str>,
    client_secret: Option<&'a str>,
    refresh_token: Option<&'a str>,
}
fn credential(json: &str) -> Result<Credential<'_>, AuthError> {
    let parsed: Credential<'_> = serde_json::from_str(json).map_err(|_| invalid())?;
    match parsed.kind {
        "service_account" if parsed.client_email.is_some() && parsed.private_key.is_some() => {}
        "authorized_user"
            if parsed.client_id.is_some()
                && parsed.client_secret.is_some()
                && parsed.refresh_token.is_some() => {}
        _ => return Err(invalid()),
    }
    project(&parsed)?;
    Ok(parsed)
}
fn project<'a>(value: &'a Credential<'a>) -> Result<&'a str, AuthError> {
    value
        .project_id
        .or(value.quota_project_id)
        .filter(|v| valid_segment(v))
        .ok_or_else(invalid)
}
pub(super) fn valid_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
pub(super) fn valid_model(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
fn invalid() -> AuthError {
    AuthError::Refresh("The Vertex credential or project is invalid.".into())
}
/// Pasted credential detection returns only a safe, human-readable project id.
/// No token URI from a credential is followed (prevents credential exfiltration).
pub fn detect_project(json: &str) -> Result<String, AuthError> {
    let value = credential(json)?;
    Ok(project(&value)?.to_owned())
}
pub async fn account_project(
    vault: &dyn CredentialVault,
    record: &AccountRecord,
) -> Result<String, ProviderError> {
    match vault.get(&record.secret).await.map_err(AuthError::from)? {
        Some(SecretMaterial::ServiceAccount(json)) => Ok(detect_project(&json)?),
        _ => Err(AuthError::MissingCredential(record.id.clone()).into()),
    }
}
struct Cached {
    fingerprint: [u8; 32],
    grant: AccessGrant,
}
/// Validates pasted JSON with token exchange and publisher listing, never paid inference.
pub async fn check(
    json: &str,
    cancel: &CancellationToken,
) -> Result<Vec<crate::provider::DiscoveredModel>, ProviderError> {
    let project = detect_project(json)?;
    let provider = VertexAccess::new(cancel.clone())?;
    let grant = provider
        .exchange(&AccountId::generate(), json, true)
        .await?;
    let headers = transport::headers(&http::HeaderMap::new(), &http::HeaderMap::new(), &grant)?;
    super::api_key::discover(
        &provider.client,
        endpoint(None, &VertexLocation::default(), &project, None, false)?,
        headers,
        cancel,
        Instant::now() + Duration::from_secs(30),
        true,
    )
    .await
}
/// Cached bearer grants only. Private keys never survive the exchange call.
pub struct VertexAccess {
    token_url: Url,
    client: reqwest::Client,
    cache: Mutex<HashMap<AccountId, Cached>>,
    cancel: CancellationToken,
}
impl std::fmt::Debug for VertexAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VertexAccess").finish_non_exhaustive()
    }
}
impl VertexAccess {
    pub fn new(cancel: CancellationToken) -> Result<Self, ProviderError> {
        Self::with_token_url(
            Url::parse("https://oauth2.googleapis.com/token").map_err(|_| errors::decode())?,
            cancel,
        )
    }
    pub fn with_token_url(
        token_url: Url,
        cancel: CancellationToken,
    ) -> Result<Self, ProviderError> {
        transport::validate_url(&token_url)?;
        Ok(Self {
            token_url,
            client: transport::client(None)?,
            cache: Mutex::new(HashMap::new()),
            cancel,
        })
    }
    /// Used by paste-once key checking before an account exists. Returns no JSON.
    pub async fn exchange(
        &self,
        id: &AccountId,
        material: &str,
        force: bool,
    ) -> Result<AccessGrant, AuthError> {
        let fingerprint: [u8; 32] = Sha256::digest(material.as_bytes()).into();
        let now = crate::auth::lifecycle::now_ms();
        if !force
            && let Some(cached) = self.cache.lock().get(id)
            && cached.fingerprint == fingerprint
            && cached
                .grant
                .expires_ms
                .is_some_and(|end| end > now + 60_000)
        {
            return Ok(cached.grant.clone());
        }
        let value = credential(material)?;
        let request = if value.kind == "service_account" {
            #[derive(Serialize)]
            struct Claims<'a> {
                iss: &'a str,
                scope: &'static str,
                aud: &'a str,
                iat: i64,
                exp: i64,
            }
            let key = EncodingKey::from_rsa_pem(
                value.private_key.as_ref().ok_or_else(invalid)?.as_bytes(),
            )
            .map_err(|_| invalid())?;
            let mut header = Header::new(Algorithm::RS256);
            header.kid = value.private_key_id.map(str::to_owned);
            let assertion = Zeroizing::new(
                jsonwebtoken::encode(
                    &header,
                    &Claims {
                        iss: value.client_email.ok_or_else(invalid)?,
                        scope: "https://www.googleapis.com/auth/cloud-platform",
                        aud: self.token_url.as_str(),
                        iat: now / 1000,
                        exp: now / 1000 + 3600,
                    },
                    &key,
                )
                .map_err(|_| invalid())?,
            );
            form(
                &self.client,
                &self.token_url,
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                    ("assertion", assertion.as_str()),
                ],
            )
        } else {
            form(
                &self.client,
                &self.token_url,
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", value.client_id.ok_or_else(invalid)?),
                    ("client_secret", value.client_secret.ok_or_else(invalid)?),
                    ("refresh_token", value.refresh_token.ok_or_else(invalid)?),
                ],
            )
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        let response = transport::guarded(&self.cancel, deadline, request.send())
            .await
            .map_err(|_| invalid())?
            .map_err(|_| invalid())?;
        if !response.status().is_success() {
            return Err(invalid());
        }
        let bytes = transport::collect(response, &self.cancel, deadline, 64 * 1024)
            .await
            .map_err(|_| invalid())?;
        let bytes = Zeroizing::new(bytes.to_vec());
        #[derive(Deserialize)]
        struct Token<'a> {
            access_token: &'a str,
            expires_in: u64,
            token_type: Option<&'a str>,
        }
        let token: Token<'_> = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if token.access_token.is_empty()
            || token.expires_in == 0
            || token
                .token_type
                .is_some_and(|t| !t.eq_ignore_ascii_case("bearer"))
        {
            return Err(invalid());
        }
        let grant = AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Bearer(token.access_token.to_owned().into()),
        expires_ms: Some(now.saturating_add(
            i64::try_from(token.expires_in.saturating_mul(1000)).unwrap_or(i64::MAX),
        )), };
        let mut cache = self.cache.lock();
        cache.retain(|_, c| c.grant.expires_ms.is_some_and(|end| end > now));
        cache.insert(
            id.clone(),
            Cached {
                fingerprint,
                grant: grant.clone(),
            },
        );
        Ok(grant)
    }
}
#[async_trait]
impl ServiceAccountAccess for VertexAccess {
    async fn access(
        &self,
        record: &AccountRecord,
        material: Zeroizing<String>,
        force: bool,
    ) -> Result<AccessGrant, AuthError> {
        if !matches!(record.channel, Channel::Vertex { .. }) {
            return Err(invalid());
        }
        self.exchange(&record.id, &material, force).await
    }
}
/// Regional hosts are derived from validated metadata, never credential URLs.
pub(super) fn endpoint(
    override_url: Option<&Url>,
    location: &VertexLocation,
    project: &str,
    model: Option<&str>,
    stream: bool,
) -> Result<Url, ProviderError> {
    if !valid_segment(project) || model.is_some_and(|m| !valid_model(m)) {
        return Err(errors::decode());
    }
    let mut url = match override_url {
        Some(url) => url.clone(),
        None => Url::parse(&if location.as_str() == "global" {
            "https://aiplatform.googleapis.com/".to_owned()
        } else {
            format!("https://{}-aiplatform.googleapis.com/", location.as_str())
        })
        .map_err(|_| errors::decode())?,
    };
    let root = url.path().trim_end_matches('/');
    url.set_path(&match model {
        Some(model) => format!(
            "{root}/v1/projects/{project}/locations/{}/publishers/google/models/{model}:{}",
            location.as_str(),
            if stream {
                "streamGenerateContent"
            } else {
                "generateContent"
            }
        ),
        None => format!("{root}/v1beta1/publishers/google/models"),
    });
    if stream {
        url.set_query(Some("alt=sse"));
    }
    Ok(url)
}

fn form(client: &reqwest::Client, url: &Url, fields: &[(&str, &str)]) -> reqwest::RequestBuilder {
    let mut encoded = url::form_urlencoded::Serializer::new(String::new());
    encoded.extend_pairs(fields.iter().copied());
    let encoded = Zeroizing::new(encoded.finish());
    client
        .post(url.clone())
        .header("content-type", "application/x-www-form-urlencoded")
        .body(encoded.as_bytes().to_vec())
}
