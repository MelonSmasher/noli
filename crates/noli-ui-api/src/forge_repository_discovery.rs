//! Explicitly scoped discovery and search. The acting account is supplied only by the host.
use schemars::JsonSchema;
use serde::{Deserialize,Serialize};
use crate::*;
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(tag="scope",rename_all="snake_case",deny_unknown_fields)]
pub enum ForgeRepositoryDiscoveryScope {
    ActingAccount,
    Organization { id:String, path:String },
}
#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(rename_all="snake_case")]
pub enum ForgeRepositorySearchKind { Code, Commits, Reviews, Skills }
#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(rename_all="snake_case")]
pub enum ForgeRepositoryTemplateKind { License, Gitignore, GitlabCi, Dockerfile }
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(tag="action",rename_all="snake_case",deny_unknown_fields)]
pub enum ForgeRepositoryDiscoveryRead {
    Repositories { scope:ForgeRepositoryDiscoveryScope, search:Option<String>, page:u32 },
    Organizations { page:u32 },
    /// Search is confined to the selected stable repository, including skill search.
    Search { kind:ForgeRepositorySearchKind, phrase:String, page:u32 },
    Templates { kind:ForgeRepositoryTemplateKind, key:Option<String>, page:u32 },
    Rulesets { page:u32 },
    Ruleset { id:String },
    RulesetCheck { branch:String },
    Contributors { page:u32 },
    Members { page:u32 },
    Mirrors { page:u32 },
}
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryDiscoveryRequest {pub read:ForgeRepositoryDiscoveryRead,pub offline:bool}
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeDiscoveredRepository {pub handle:ForgeResourceHandle,pub path:String,pub description:Option<String>,pub default_branch:Option<String>,pub archived:bool,pub template:Option<bool>}
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeDiscoveredOrganization {pub id:String,pub path:String,pub web_url:String,pub name:Option<String>}
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositorySearchHit {
    pub id:String,pub title:String,pub path:Option<String>,pub commit_sha:Option<String>,pub web_url:Option<String>,pub snippet:Option<String>,
}
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryTemplate {pub key:String,pub name:String,pub body:Option<String>,pub web_url:Option<String>}
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryRule {
    pub id:Option<String>,pub name:String,pub enforcement:Option<String>,pub source:Option<String>,
    /// Native typed rule fields vary by deployment version. JSON is display-only provider content.
    pub definition:String,
}
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryPerson {pub id:String,pub login:String,pub name:Option<String>,pub access_level:Option<u32>,pub contributions:Option<u64>}
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryMirror {pub id:String,pub url:String,pub enabled:bool,pub last_update_at:Option<String>,pub last_error:Option<String>}
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(tag="type",content="items",rename_all="snake_case",deny_unknown_fields)]
pub enum ForgeRepositoryDiscoveryItems {
    Repositories(Vec<ForgeDiscoveredRepository>), Organizations(Vec<ForgeDiscoveredOrganization>),
    Search(Vec<ForgeRepositorySearchHit>),Templates(Vec<ForgeRepositoryTemplate>),Rules(Vec<ForgeRepositoryRule>),
    People(Vec<ForgeRepositoryPerson>),Mirrors(Vec<ForgeRepositoryMirror>),
}
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryDiscoveryData {pub context:ForgeCacheContext,pub read:ForgeRepositoryDiscoveryRead,pub items:ForgeRepositoryDiscoveryItems,pub next_page:Option<u32>,pub truncated:bool}
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize,JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryDiscoveryResponse {pub owner:ForgeReadOwner,pub context:ForgeCacheContext,pub snapshot:ForgeCollectionSnapshot<ForgeRepositoryDiscoveryData>}
