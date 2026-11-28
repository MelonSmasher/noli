use std::net::IpAddr;
use std::sync::Arc;

use noli_ui_api::{ForgeCaPolicyRef, ForgeKind, ForgeOrigin};
use rustls_pki_types::{CertificateDer, pem::PemObject};
use sha2::{Digest, Sha256};
use url::Url;

use super::{GitlabOAuthOperation, OAuthOperation, same_origin};
use crate::ForgeError;

/// Immutable CA material resolved by the origin registry, not by a file path or
/// environment variable. The fingerprint hashes sorted, deduplicated DER certs;
/// for one certificate it is its ordinary SHA-256 certificate fingerprint.
#[derive(Debug, Clone)]
pub struct CaTrust {
    fingerprint: String,
    certificates: Arc<[reqwest::Certificate]>,
}

impl CaTrust {
    pub fn from_pem(pem: &[u8]) -> Result<Self, ForgeError> {
        if pem.is_empty() || pem.len() > 256 * 1024 {
            return Err(ForgeError::Input(
                "Custom CA PEM exceeds the trust material bound.".into(),
            ));
        }
        let invalid =
            || ForgeError::Input("Custom CA must contain only valid PEM certificates.".into());
        // Do not quietly store a pasted private key alongside a certificate.
        let text = std::str::from_utf8(pem).map_err(|_| invalid())?;
        let mut remaining = text.trim();
        let mut count = 0;
        while !remaining.is_empty() {
            let rest = remaining
                .strip_prefix("-----BEGIN CERTIFICATE-----")
                .ok_or_else(invalid)?;
            let end = rest.find("-----END CERTIFICATE-----").ok_or_else(invalid)?;
            remaining = rest[end + "-----END CERTIFICATE-----".len()..].trim();
            count += 1;
            if count > 16 {
                return Err(invalid());
            }
        }
        let mut ders = CertificateDer::pem_slice_iter(pem)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| invalid())?;
        if ders.is_empty() || ders.len() != count {
            return Err(invalid());
        }
        ders.sort_unstable_by(|a, b| a.as_ref().cmp(b.as_ref()));
        ders.dedup();
        let mut digest = Sha256::new();
        let mut certificates = Vec::with_capacity(ders.len());
        let mut roots = rustls::RootCertStore::empty();
        for der in ders {
            roots.add(der.clone()).map_err(|_| invalid())?;
            digest.update(der.as_ref());
            certificates.push(reqwest::Certificate::from_der(der.as_ref()).map_err(|_| invalid())?);
        }
        Ok(Self {
            fingerprint: format!("{:x}", digest.finalize()),
            certificates: certificates.into(),
        })
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn policy_ref(&self) -> ForgeCaPolicyRef {
        ForgeCaPolicyRef(format!("sha256:{}", self.fingerprint))
    }

    pub(super) fn certificates(&self) -> impl Iterator<Item = reqwest::Certificate> + '_ {
        self.certificates.iter().cloned()
    }
}

#[derive(Debug, Clone)]
pub(super) struct ValidatedOrigin {
    pub origin: ForgeOrigin,
    pub web: Url,
    pub rest: Url,
    pub graphql: Option<Url>,
}

impl ValidatedOrigin {
    pub fn new(
        origin: ForgeOrigin,
        trust: Option<&CaTrust>,
        loopback: bool,
    ) -> Result<Self, ForgeError> {
        crate::origins::validate_origin(&origin)?;
        if origin.ca_policy != trust.map(CaTrust::policy_ref) {
            return Err(ForgeError::Input(
                "Custom CA material does not match this origin's trust policy.".into(),
            ));
        }
        let web = parse_base(&origin.web_base, loopback)?;
        let mut rest = parse_base(&origin.rest_base, loopback)?;
        let graphql = origin
            .graphql_base
            .as_deref()
            .map(|base| parse_base(base, loopback))
            .transpose()?;
        let public_github = origin.provider == ForgeKind::Github
            && web.as_str() == "https://github.com/"
            && rest.origin().ascii_serialization() == "https://api.github.com";
        if !public_github && (!same_origin(&web, &rest) || !within_base(&web, &rest)) {
            return Err(ForgeError::Input(
                "Forge REST base must stay within its configured deployment.".into(),
            ));
        }
        if graphql.as_ref().is_some_and(|url| {
            !same_origin(&rest, url) || (!public_github && !within_base(&web, url))
        }) {
            return Err(ForgeError::Input(
                "Forge GraphQL base must stay within its configured deployment.".into(),
            ));
        }
        if !rest.path().ends_with('/') {
            rest.set_path(&format!("{}/", rest.path()));
        }
        Ok(Self {
            origin,
            web,
            rest,
            graphql,
        })
    }

    pub fn gitlab_oauth_url(&self, operation: GitlabOAuthOperation) -> Result<Url, ForgeError> {
        if self.origin.provider != ForgeKind::Gitlab {
            return Err(ForgeError::Unsupported(
                "OAuth lifecycle intents require GitLab.".into(),
            ));
        }
        let endpoint = match operation {
            GitlabOAuthOperation::Refresh => "token",
            GitlabOAuthOperation::Revoke => "revoke",
        };
        let mut url = self.web.clone();
        // Append below the web deployment, not REST and not the host root.
        url.path_segments_mut()
            .map_err(|_| ForgeError::Input("Invalid GitLab web deployment.".into()))?
            .pop_if_empty()
            .push("oauth")
            .push(endpoint);
        Ok(url)
    }

    pub fn oauth_url(&self, operation: OAuthOperation) -> Result<Url, ForgeError> {
        let (provider, segments): (_, &[&str]) = match operation {
            OAuthOperation::GithubDeviceBegin => (ForgeKind::Github, &["login", "device", "code"]),
            OAuthOperation::GithubDevicePoll | OAuthOperation::GithubDeviceRefresh =>
                (ForgeKind::Github, &["login", "oauth", "access_token"]),
            OAuthOperation::GitlabAuthorizationCode | OAuthOperation::GitlabPkceRefresh =>
                (ForgeKind::Gitlab, &["oauth", "token"]),
        };
        if self.origin.provider != provider {
            return Err(ForgeError::Unsupported("OAuth intent does not match the selected provider.".into()));
        }
        let mut url = self.web.clone();
        url.path_segments_mut()
            .map_err(|_| ForgeError::Input("Invalid OAuth web deployment.".into()))?
            .pop_if_empty()
            .extend(segments.iter().copied());
        Ok(url)
    }
    pub fn rest_url(&self, path: &str) -> Result<Url, ForgeError> {
        let decoded = percent_encoding::percent_decode_str(path)
            .decode_utf8()
            .map_err(|_| {
                ForgeError::Input("Forge API path contains invalid UTF-8 encoding.".into())
            })?;
        if path.len() > 16 * 1024
            || path.starts_with('/')
            || path.contains(['?', '#', '\\', ':'])
            || decoded.bytes().any(|b| b.is_ascii_control())
            || decoded.contains('\\')
            || decoded.split('/').any(|part| matches!(part, "." | ".."))
        {
            return Err(ForgeError::Input(
                "Forge API intent requires a bounded relative path.".into(),
            ));
        }
        let url = self
            .rest
            .join(path)
            .map_err(|_| ForgeError::Input("Invalid forge API path.".into()))?;
        if !same_origin(&self.rest, &url) || !within_base(&self.rest, &url) {
            return Err(ForgeError::Input(
                "Forge API path escapes its configured base.".into(),
            ));
        }
        Ok(url)
    }

    pub fn release_upload_url(&self, destination: &super::ReleaseUploadDestination) -> Result<Url, ForgeError> {
        let invalid=|| ForgeError::Input("Release upload destination does not match the selected deployment and release.".into());
        let number=|id:&str| !id.is_empty() && id.len()<=20 && !id.starts_with('0') && id.bytes().all(|b|b.is_ascii_digit());
        match destination {
            super::ReleaseUploadDestination::GithubIssueAttachment {repository_id} => {
                if self.origin.provider != ForgeKind::Github || !number(repository_id) {return Err(invalid());}
                let host = self.web.host_str().ok_or_else(invalid)?;
                if self.web.scheme() != "https" || (host != "github.com" && !host.strip_suffix(".ghe.com").is_some_and(|tenant|!tenant.is_empty() && !tenant.contains('.'))) {return Err(ForgeError::Unsupported("User attachments are unsupported on GitHub Enterprise Server.".into()));}
                if self.rest.as_str() != format!("https://api.{host}/") {return Err(invalid());}
                Url::parse(&format!("https://uploads.{host}/user-attachments/assets")).map_err(|_|invalid())
            },
            super::ReleaseUploadDestination::GitlabIssueAttachment {project_id} => {
                if self.origin.provider != ForgeKind::Gitlab || !number(project_id) {return Err(invalid());}
                self.rest_url(&format!("projects/{project_id}/uploads"))
            },
            super::ReleaseUploadDestination::Github {owner,repository,release_id,upload_url} => {
                if self.origin.provider!=ForgeKind::Github || !number(release_id)
                    || [owner,repository].iter().any(|s|s.is_empty() || s.len()>255 || !s.bytes().all(|b|b.is_ascii_alphanumeric() || b"-_.".contains(&b)) || matches!(s.as_str(),"."|"..")) { return Err(invalid()); }
                let path=format!("repos/{owner}/{repository}/releases/{release_id}/assets");
                let expected=if self.web.as_str()=="https://github.com/" && self.rest.as_str()=="https://api.github.com/" {
                    Url::parse(&format!("https://uploads.github.com/{path}")).map_err(|_|invalid())?
                } else {
                    let root=self.rest.path().strip_suffix("api/v3/").ok_or_else(invalid)?;
                    let mut expected=self.rest.clone();
                    expected.set_path(&format!("{root}api/uploads/{path}"));
                    expected
                };
                let observed=upload_url.strip_suffix("{?name,label}").unwrap_or(upload_url);
                let observed=parse_url(observed,self.rest.scheme()=="http")?;
                if observed!=expected || observed.query().is_some() { return Err(invalid()); }
                Ok(expected)
            },
            super::ReleaseUploadDestination::Gitlab {project_id,package,version,filename} => {
                if self.origin.provider!=ForgeKind::Gitlab || !number(project_id) { return Err(invalid()); }
                for name in [package,version,filename] { crate::releases::validate_filename(name)?; }
                self.rest_url(&format!("projects/{project_id}/packages/generic/{}/{}/{}",crate::releases::encode(package),crate::releases::encode(version),crate::releases::encode(filename)))
            },
            super::ReleaseUploadDestination::GitlabSecureFile {project_id} => {
                if self.origin.provider!=ForgeKind::Gitlab || !number(project_id) {return Err(invalid());}
                self.rest_url(&format!("projects/{project_id}/secure_files"))
            },
        }
    }
}

pub(super) fn within_base(base: &Url, url: &Url) -> bool {
    let prefix = base.path().trim_end_matches('/');
    url.path() == prefix
        || url
            .path()
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub(super) fn parse_base(text: &str, loopback: bool) -> Result<Url, ForgeError> {
    let url = parse_url(text, loopback)?;
    if url.query().is_some()
        || text.contains(['?', '#', '\\'])
        || text.split('/').any(|s| matches!(s, "." | ".."))
    {
        return Err(ForgeError::Input(
            "Forge bases cannot contain queries, fragments or relative segments.".into(),
        ));
    }
    Ok(url)
}

pub(super) fn parse_url(text: &str, loopback: bool) -> Result<Url, ForgeError> {
    let url = Url::parse(text).map_err(|_| ForgeError::Input("Invalid forge URL.".into()))?;
    let fixture = loopback
        && url.scheme() == "http"
        && url
            .host_str()
            .and_then(|s| s.trim_matches(['[', ']']).parse::<IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
    if (url.scheme() != "https" && !fixture)
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || text.contains('\\')
        || text.bytes().any(|b| b.is_ascii_control())
    {
        return Err(ForgeError::Input(
            "Forge URLs require HTTPS without embedded credentials or fragments.".into(),
        ));
    }
    Ok(url)
}
