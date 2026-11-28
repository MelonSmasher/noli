//! GitLab Gate credential exchange. Tokens stay native and are never serializable.
use base64::Engine;
use noli_ui_api::{ForgeArtifactRegistryStatus, ForgeKind};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;
use crate::{ForgeError, transport::{ApiRequest, ForgeRequester}};

const AUDIENCE: &str = "gitlab-artifact-registry";

pub struct ArtifactCredential {
    token: Zeroizing<String>,
    pub status: ForgeArtifactRegistryStatus,
}
impl std::fmt::Debug for ArtifactCredential {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {f.debug_struct("ArtifactCredential").field("token",&"[REDACTED]").field("status",&self.status).finish()}
}
impl ArtifactCredential {
    /// Only native package-manager configuration may consume this bearer credential.
    pub fn token(&self)->&str {self.token.as_str()}
}
#[derive(Deserialize)]
struct Receipt<'a> { #[serde(borrow)] token: &'a str }
#[derive(Deserialize)]
struct Claims { iss:String, sub:String, aud:Audience, exp:i64 }
#[derive(Deserialize)]
#[serde(untagged)]
enum Audience { One(String), Many(Vec<String>) }
fn invalid()->ForgeError {ForgeError::Failed("Artifact Registry returned an invalid, expired or incorrectly scoped credential; no credential was handed off.".into())}
fn now_seconds()->i64 {std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0,|time|i64::try_from(time.as_secs()).unwrap_or(i64::MAX))}

pub async fn exchange(client:&(impl ForgeRequester+?Sized), user_id:&str, cancel:&CancellationToken)->Result<ArtifactCredential,ForgeError> {
    if client.origin().provider!=ForgeKind::Gitlab {return Err(ForgeError::Unsupported("Artifact Registry token exchange requires GitLab EE 19.1 or later with gate_token_exchange_endpoint enabled.".into()));}
    let response=match client.request(ApiRequest::gitlab_artifact_token(),cancel).await {
        Err(ForgeError::NotFound(_))=>return Err(ForgeError::Unsupported("This GitLab deployment does not expose Artifact Registry token exchange; GitLab EE 19.1 and gate_token_exchange_endpoint are required.".into())),
        other=>other?,
    };
    if response.status!=200 || response.truncation.is_some() {return Err(invalid());}
    let body=response.body.bytes()?;
    let receipt:Receipt<'_>=serde_json::from_slice(body).map_err(|_|invalid())?;
    decode(receipt.token,&client.origin().web_base,user_id,client.origin().artifact_registry_base.clone(),now_seconds())
}
fn decode(token:&str, issuer:&str, user_id:&str, registry_base:Option<String>, now:i64)->Result<ArtifactCredential,ForgeError> {
    if token.len()>16*1024 || !token.bytes().all(|b|b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {return Err(invalid());}
    let mut segments=token.split('.');
    let header=segments.next().filter(|s|!s.is_empty()).ok_or_else(invalid)?;
    let payload=segments.next().filter(|s|!s.is_empty()).ok_or_else(invalid)?;
    let signature=segments.next().filter(|s|!s.is_empty()).ok_or_else(invalid)?;
    if segments.next().is_some() || header.len()>4096 || signature.len()>4096 {return Err(invalid());}
    // TLS to the selected native origin authenticates the exchange receipt. This
    // inspects claims, not the JWT signature; the registry validates the bearer.
    let claims:Claims=serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).map_err(|_|invalid())?).map_err(|_|invalid())?;
    let audience=match claims.aud {Audience::One(value)=>vec![value],Audience::Many(values)=>values};
    if claims.iss.trim_end_matches('/')!=issuer.trim_end_matches('/') || claims.sub!=format!("gid://gitlab/User/{user_id}")
        || !audience.iter().any(|value|value==AUDIENCE) || audience.len()>8 || audience.iter().any(|value|value.len()>256)
        || claims.exp<=now || claims.exp>now.saturating_add(930) {return Err(invalid());}
    Ok(ArtifactCredential {token:Zeroizing::new(token.into()),status:ForgeArtifactRegistryStatus {issuer:claims.iss,subject:claims.sub,audience,expires_ms:claims.exp.saturating_mul(1000),registry_base}})
}

#[cfg(test)]
mod tests {
    use super::*;
    fn jwt(claims:serde_json::Value)->String {let payload=base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());format!("e30.{payload}.c2ln")}
    #[test]
    fn exchange_claims_bind_origin_actor_audience_and_short_lifetime() {
        let valid=serde_json::json!({"iss":"https://git.example","sub":"gid://gitlab/User/17","aud":[AUDIENCE],"exp":1900});
        let token=jwt(valid.clone());
        let credential=decode(&token,"https://git.example","17",Some("https://ar.example/npm".into()),1000).unwrap();
        assert_eq!(credential.token(),token);assert_eq!(credential.status.expires_ms,1_900_000);
        assert!(!format!("{credential:?}").contains(&token));
        for (field,value) in [("iss",serde_json::json!("https://attacker.example")),("sub",serde_json::json!("gid://gitlab/User/18")),("aud",serde_json::json!(["container-registry"])),("exp",serde_json::json!(1000)),("exp",serde_json::json!(1931))] {
            let mut changed=valid.clone();changed[field]=value;assert!(decode(&jwt(changed),"https://git.example","17",None,1000).is_err());
        }
        for bad in [format!("{token}\n_authToken=secret"),format!("{token}.extra"),String::new()] {assert!(decode(&bad,"https://git.example","17",None,1000).is_err());}
    }
    #[test]
    fn configured_registry_is_explicit_https_and_backward_compatible() {
        let mut origin=crate::origins::default_origin(ForgeKind::Gitlab,"https://git.example").unwrap();
        let old=serde_json::to_value(&origin).unwrap();assert!(old.get("artifact_registry_base").is_none());
        assert!(serde_json::from_value::<noli_ui_api::ForgeOrigin>(old).unwrap().artifact_registry_base.is_none());
        origin.artifact_registry_base=Some("https://ar.example/npm".into());assert!(crate::origins::validate_origin(&origin).is_ok());
        for endpoint in ["http://ar.example/npm","https://secret@ar.example/npm","https://ar.example/npm?token=secret","https://ar.example/npm/"] {
            origin.artifact_registry_base=Some(endpoint.into());assert!(crate::origins::validate_origin(&origin).is_err());
        }
        origin.provider=ForgeKind::Github;origin.artifact_registry_base=Some("https://ar.example/npm".into());assert!(crate::origins::validate_origin(&origin).is_err());
    }
}
