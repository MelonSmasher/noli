//! Account-scoped repository discovery and repository-scoped searches, with bounded native pages.
use noli_ui_api::*;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use crate::{ForgeError,transport::{ApiRequest,ForgeRequester,request_rest_page}};
type Result<T,E=ForgeError> = std::result::Result<T,E>;
fn input(s:&str)->ForgeError {ForgeError::Input(s.into())}
fn invalid(s:&str)->ForgeError {ForgeError::Failed(s.into())}
fn enc(s:&str)->String {crate::releases::encode(s)}
fn text<'a>(v:&'a Value,key:&str)->Result<&'a str> {v[key].as_str().ok_or_else(||invalid("Repository discovery omitted a required field."))}
fn id(v:&Value)->Result<String> {v.as_u64().filter(|n|*n>0).map(|n|n.to_string()).ok_or_else(||invalid("Repository discovery returned an invalid native ID."))}
fn number(s:&str)->Result<()> {if s.is_empty() || s.len()>40 || s.starts_with('0') || !s.bytes().all(|b|b.is_ascii_digit()) {return Err(input("Use a positive native decimal ID."));}Ok(())}
fn bounded(s:&str,max:usize)->Result<()> {if s.is_empty() || s.len()>max || s.chars().any(char::is_control) {return Err(input("Use nonempty bounded printable text."));}Ok(())}
fn page(n:u32)->Result<()> {if !(1..=20).contains(&n) {return Err(input("Repository pages range from 1 to 20."));}Ok(())}
pub fn validate_read(read:&ForgeRepositoryDiscoveryRead)->Result<()> {
    use ForgeRepositoryDiscoveryRead::*;
    match read {
        Repositories {scope,search,page:n}=>{page(*n)?;if let ForgeRepositoryDiscoveryScope::Organization {id,path}=scope {number(id)?;bounded(path,1024)?;if path.starts_with('/') || path.split('/').any(|p|p.is_empty() || p=="." || p=="..") {return Err(input("Use an explicit organization path."));}}if let Some(s)=search {bounded(s,256)?;}},
        Organizations {page:n}|Rulesets {page:n}|Contributors {page:n}|Members {page:n}|Mirrors {page:n}=>page(*n)?,
        Search {phrase,page:n,..}=>{bounded(phrase,256)?;page(*n)?;if phrase.contains(['"','\\']) {return Err(input("Search phrases cannot contain quotes or backslashes."));}},
        Templates {key,page:n,..}=>{page(*n)?;if let Some(key)=key {bounded(key,128)?;if !key.bytes().all(|b|b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {return Err(input("Use a template key, not a path or endpoint."));}}},
        Ruleset {id}=>bounded(id,256)?,RulesetCheck {branch}=>bounded(branch,1024)?,
    }Ok(())
}
fn request(path:impl Into<String>,query:Vec<(String,String)>)->ApiRequest {let mut r=ApiRequest::get(path);r.query=query;r.max_bytes=1024*1024;r}
async fn get(client:&(impl ForgeRequester+?Sized),request:ApiRequest,cancel:&CancellationToken)->Result<Value> {
    let response=client.request(request,cancel).await?;if response.status!=200 || response.truncation.is_some() {return Err(invalid("Repository discovery requires a complete response."));}
    crate::repository_content::blocking(cancel,move ||response.json()).await
}
fn canonical(client:&(impl ForgeRequester+?Sized),value:&str)->Result<String> {
    let base=url::Url::parse(&client.origin().web_base).map_err(|_|invalid("Invalid deployment URL."))?;
    let url=url::Url::parse(value).map_err(|_|invalid("Invalid provider URL."))?;
    if base.origin()!=url.origin() || !url.username().is_empty() || url.password().is_some() {return Err(invalid("Provider URL leaves its deployment."));}Ok(value.into())
}
fn repository(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,v:&Value,github:bool)->Result<ForgeDiscoveredRepository> {
    let native=id(&v["id"])?;
    let repository=if github {StableRepositoryId::Github {repository_id:native.clone(),node_id:text(v,"node_id")?.into()}}else{StableRepositoryId::Gitlab {project_id:native.clone()}};
    let resource=if github {ForgeResourceId::Github {id:native,node_id:Some(text(v,"node_id")?.into()),number:None}}else{ForgeResourceId::Gitlab {id:native,number:None}};
    let web=canonical(client,text(v,if github {"html_url"}else{"web_url"})?)?;
    let handle=crate::resources::resource_handle(client.origin(),&context.account,&repository,ForgeResourceKind::Repository,resource,web)?;
    Ok(ForgeDiscoveredRepository {handle,path:text(v,if github {"full_name"}else{"path_with_namespace"})?.into(),description:v["description"].as_str().map(str::to_owned),default_branch:v["default_branch"].as_str().map(str::to_owned),archived:v["archived"].as_bool().unwrap_or(false),template:v["is_template"].as_bool().or_else(||v["use_custom_template"].as_bool())})
}
fn organization(client:&(impl ForgeRequester+?Sized),v:&Value,github:bool)->Result<ForgeDiscoveredOrganization> {
    let path=text(v,if github {"login"}else{"full_path"})?;
    let web=if github {format!("{}/{}",client.origin().web_base.trim_end_matches('/'),enc(path))}else{text(v,"web_url")?.into()};
    Ok(ForgeDiscoveredOrganization {id:id(&v["id"])?,path:path.into(),web_url:canonical(client,&web)?,name:v["name"].as_str().map(str::to_owned)})
}
fn rule(v:&Value)->Result<ForgeRepositoryRule> {
    let definition=serde_json::to_string(v).map_err(|_|invalid("Rule cannot be encoded."))?;if definition.len()>128*1024 {return Err(invalid("Rule exceeds 128 KiB."));}
    Ok(ForgeRepositoryRule {id:v["id"].as_u64().map(|id|id.to_string()),name:v["name"].as_str().or_else(||v["type"].as_str()).unwrap_or("Native repository rule").into(),enforcement:v["enforcement"].as_str().map(str::to_owned),source:v["source"].as_str().map(str::to_owned),definition})
}
async fn rules(values:Vec<Value>,cancel:&CancellationToken)->Result<ForgeRepositoryDiscoveryItems> {
    crate::repository_content::blocking(cancel,move ||values.iter().map(rule).collect::<Result<Vec<_>>>().map(ForgeRepositoryDiscoveryItems::Rules)).await
}
fn person(v:&Value,github:bool,contributor:bool)->Result<ForgeRepositoryPerson> {
    let id=if contributor {v["id"].as_u64().map(|n|n.to_string()).unwrap_or_else(||v["email"].as_str().unwrap_or("unattributed").to_owned())}else{id(&v["id"])?};
    Ok(ForgeRepositoryPerson {id,login:v[if github {"login"}else{"username"}].as_str().or_else(||v["name"].as_str()).unwrap_or("unattributed").into(),name:v["name"].as_str().map(str::to_owned),access_level:v["access_level"].as_u64().and_then(|n|u32::try_from(n).ok()),contributions:v["contributions"].as_u64().or_else(||v["commits"].as_u64())})
}
pub async fn read(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,read:&ForgeRepositoryDiscoveryRead,cancel:&CancellationToken)->Result<ForgeRepositoryDiscoveryData> {
    use ForgeRepositoryDiscoveryRead as R;use ForgeRepositoryDiscoveryItems as D;
    validate_read(read)?;let (api,web)=crate::repository_content::repository(client,context,cancel).await?;let github=client.origin().provider==ForgeKind::Github;
    let mut next_page=None;let mut truncated=false;
    let items=match read {
        R::Repositories {scope,search,page}=>{
            let (endpoint,mut q)=match scope {
                ForgeRepositoryDiscoveryScope::ActingAccount=>if github {("user/repos".into(),vec![("affiliation".into(),"owner,collaborator,organization_member".into()),("sort".into(),"full_name".into())])}else{("projects".into(),vec![("membership".into(),"true".into()),("order_by".into(),"id".into()),("sort".into(),"asc".into())])},
                ForgeRepositoryDiscoveryScope::Organization {id:expected,path}=>{
                    let org=get(client,request(if github {format!("orgs/{}",enc(path))}else{format!("groups/{expected}")},vec![]),cancel).await?;
                    if id(&org["id"])?!=*expected || text(&org,if github {"login"}else{"full_path"})?!=path {return Err(ForgeError::Conflict("Organization identity or path changed.".into()));}
                    (if github {format!("orgs/{}/repos",enc(path))}else{format!("groups/{expected}/projects")},if github {vec![("type".into(),"all".into())]}else{vec![("include_subgroups".into(),"false".into()),("with_shared".into(),"false".into())]})
                },
            };
            if let Some(search)=search {if github {return Err(ForgeError::Unsupported("GitHub repository listings have no native search filter. Use bounded discovery pages or repository search.".into()));}q.push(("search".into(),search.clone()));}
            let p=request_rest_page::<Value>(client,request(endpoint,q),"",*page,50,cancel).await?;next_page=p.next_page;truncated=p.truncated;
            D::Repositories(p.items.iter().map(|v|repository(client,context,v,github)).collect::<Result<Vec<_>>>()?)
        },
        R::Organizations {page}=>{let r=if github {request("user/orgs",vec![])}else{request("groups",vec![("min_access_level".into(),"10".into()),("order_by".into(),"id".into()),("sort".into(),"asc".into())])};let p=request_rest_page::<Value>(client,r,"",*page,50,cancel).await?;next_page=p.next_page;truncated=p.truncated;D::Organizations(p.items.iter().map(|v|organization(client,v,github)).collect::<Result<Vec<_>>>()?)},
        R::Search {kind,phrase,page}=>{
            let (endpoint,q,pointer)=if github {
                let selected=web.strip_prefix(&format!("{}/",client.origin().web_base.trim_end_matches('/'))).ok_or_else(||invalid("Selected repository URL leaves deployment."))?;
                let scope=match kind {ForgeRepositorySearchKind::Reviews=>" is:pr",ForgeRepositorySearchKind::Skills=>" filename:SKILL.md",_=>""};
                let q=format!("\"{phrase}\" repo:{selected}{scope}");
                (match kind {ForgeRepositorySearchKind::Code|ForgeRepositorySearchKind::Skills=>"search/code",ForgeRepositorySearchKind::Commits=>"search/commits",ForgeRepositorySearchKind::Reviews=>"search/issues"}.to_owned(),vec![("q".into(),q)],"/items")
            }else{(format!("{api}/search"),vec![("scope".into(),match kind {ForgeRepositorySearchKind::Code|ForgeRepositorySearchKind::Skills=>"blobs",ForgeRepositorySearchKind::Commits=>"commits",ForgeRepositorySearchKind::Reviews=>"merge_requests"}.into()),("search".into(),if *kind==ForgeRepositorySearchKind::Skills {format!("{phrase} filename:SKILL.md")}else{phrase.clone()})],"")};
            let p=request_rest_page::<Value>(client,request(endpoint,q),pointer,*page,50,cancel).await?;next_page=p.next_page;truncated=p.truncated;
            let hits=p.items.iter().map(|v|{
                if github && matches!(kind,ForgeRepositorySearchKind::Code|ForgeRepositorySearchKind::Skills|ForgeRepositorySearchKind::Commits) && v["repository"]["id"].as_u64().map(|n|n.to_string()).as_deref()!=Some(context.repository.id.provider_id()) {return Err(ForgeError::Conflict("Search returned another repository.".into()));}
                if !github && v.get("project_id").is_some() && v["project_id"].as_u64().map(|n|n.to_string()).as_deref()!=Some(context.repository.id.provider_id()) {return Err(ForgeError::Conflict("Search returned another project.".into()));}
                let path=v["path"].as_str().or_else(||v["filename"].as_str()).map(str::to_owned);
                let commit_sha=if *kind==ForgeRepositorySearchKind::Commits {v["sha"].as_str().or_else(||v["id"].as_str())}else{v["ref"].as_str()}.filter(|s|crate::releases::sha(s)).map(str::to_owned);
                let native_id=v["id"].as_u64().map(|n|n.to_string()).or_else(||v["id"].as_str().map(str::to_owned)).or_else(||v["sha"].as_str().map(str::to_owned)).or_else(||path.clone()).ok_or_else(||invalid("Search result has no identity."))?;
                let title=v["title"].as_str().or_else(||v["name"].as_str()).or_else(||v["commit"]["message"].as_str()).or_else(||v["message"].as_str()).or_else(||v["filename"].as_str()).unwrap_or("Repository match").to_owned();
                let snippet=v["data"].as_str().map(str::to_owned);if title.len()>128*1024 || snippet.as_ref().is_some_and(|s|s.len()>128*1024) {return Err(invalid("Search result text exceeds its bound."));}
                let web_url=v[if github {"html_url"}else{"web_url"}].as_str().map(|url|canonical(client,url)).transpose()?;
                if github && *kind==ForgeRepositorySearchKind::Reviews && web_url.as_ref().is_none_or(|url|!url.starts_with(&format!("{}/pull/",web.trim_end_matches('/')))) {return Err(ForgeError::Conflict("Review search returned another repository.".into()));}
                Ok(ForgeRepositorySearchHit {id:native_id,title,path,commit_sha,web_url,snippet})
            }).collect::<Result<Vec<_>>>()?;D::Search(hits)
        },
        R::Templates {kind,key,page}=>{
            let category=match kind {ForgeRepositoryTemplateKind::License=>"licenses",ForgeRepositoryTemplateKind::Gitignore=>"gitignores",ForgeRepositoryTemplateKind::GitlabCi=>"gitlab_ci_ymls",ForgeRepositoryTemplateKind::Dockerfile=>"dockerfiles"};
            if github && matches!(kind,ForgeRepositoryTemplateKind::GitlabCi|ForgeRepositoryTemplateKind::Dockerfile) {return Err(ForgeError::Unsupported("GitHub has no GitLab CI or Dockerfile template catalog.".into()));}
            let endpoint=if github {if *kind==ForgeRepositoryTemplateKind::License {"licenses".to_owned()}else{"gitignore/templates".into()}}else{format!("templates/{category}")};
            let endpoint=if let Some(key)=key {format!("{endpoint}/{}",enc(key))}else{endpoint};
            let mut v=get(client,request(endpoint,vec![]),cancel).await?;
            let values=if key.is_some() {vec![v]}else{v.as_array_mut().map(std::mem::take).ok_or_else(||invalid("Template catalog has no list."))?};
            let start=(*page as usize-1)*50;let more=values.len()>start+50;next_page=if more && *page<20 {Some(page+1)}else{None};truncated=more && *page==20;
            D::Templates(values.iter().skip(start).take(50).map(|v|{
                let k=v.as_str().or_else(||v["key"].as_str()).or_else(||v["name"].as_str()).or(key.as_deref()).ok_or_else(||invalid("Template key is absent."))?;
                let body=v["body"].as_str().or_else(||v["content"].as_str()).or_else(||v["source"].as_str()).map(str::to_owned);if body.as_ref().is_some_and(|s|s.len()>512*1024) {return Err(invalid("Template content exceeds 512 KiB."));}
                Ok(ForgeRepositoryTemplate {key:k.into(),name:v["name"].as_str().unwrap_or(k).into(),body,web_url:v["html_url"].as_str().map(str::to_owned)})
            }).collect::<Result<Vec<_>>>()?)
        },
        R::Rulesets {page}=>{
            let p=request_rest_page::<Value>(client,request(format!("{api}/{}",if github {"rulesets"}else{"protected_branches"}),vec![]),"",*page,50,cancel).await?;
            next_page=p.next_page;truncated=p.truncated;rules(p.items,cancel).await?
        },
        R::Ruleset {id}=>{
            if github {number(id)?;}
            let v=get(client,request(format!("{api}/{}",if github {format!("rulesets/{id}")}else if id=="push_rules" {"push_rule".into()}else{format!("protected_branches/{}",enc(id))}),vec![]),cancel).await?;
            rules(vec![v],cancel).await?
        },
        R::RulesetCheck {branch}=>{
            if github {
                let mut value=get(client,request(format!("{api}/rules/branches/{}",enc(branch)),vec![]),cancel).await?;
                let mut values=value.as_array_mut().map(std::mem::take).ok_or_else(||invalid("Branch rules have no list."))?;
                if values.len()>50 {truncated=true;values.truncate(50);}
                rules(values,cancel).await?
            }else{
                let v=get(client,request(format!("{api}/repository/branches/{}",enc(branch)),vec![]),cancel).await?;
                if text(&v,"name")?!=branch {return Err(ForgeError::Conflict("Branch identity changed.".into()));}
                let observed=serde_json::json!({"name":branch,"protected":v["protected"],"can_push":v["can_push"],"developers_can_push":v["developers_can_push"],"developers_can_merge":v["developers_can_merge"]});
                rules(vec![observed],cancel).await?
            }
        },
        R::Contributors {page}|R::Members {page}=>{let contributor=matches!(read,R::Contributors {..});let suffix=if contributor {if github {"contributors"}else{"repository/contributors"}}else if github {"collaborators"}else{"members/all"};let p=request_rest_page::<Value>(client,request(format!("{api}/{suffix}"),vec![]),"",*page,50,cancel).await?;next_page=p.next_page;truncated=p.truncated;D::People(p.items.iter().map(|v|person(v,github,contributor)).collect::<Result<Vec<_>>>()?)},
        R::Mirrors {page}=>{if github {return Err(ForgeError::Unsupported("GitHub has no repository mirror-management endpoint.".into()));}let p=request_rest_page::<Value>(client,request(format!("{api}/remote_mirrors"),vec![]),"",*page,50,cancel).await?;next_page=p.next_page;truncated=p.truncated;D::Mirrors(p.items.iter().map(|v|{let mut url=url::Url::parse(text(v,"url")?).map_err(|_|invalid("Mirror URL is invalid."))?;let _=url.set_username("");let _=url.set_password(None);url.set_query(None);url.set_fragment(None);Ok(ForgeRepositoryMirror {id:id(&v["id"])?,url:url.into(),enabled:v["enabled"].as_bool().ok_or_else(||invalid("Mirror enabled state missing."))?,last_update_at:v["last_update_at"].as_str().map(str::to_owned),last_error:None})}).collect::<Result<Vec<_>>>()?)},
    };
    client.native_account_evidence(context)?;
    if cancel.is_cancelled() {return Err(ForgeError::Cancelled("Repository discovery cancelled.".into()));}
    let data=ForgeRepositoryDiscoveryData {context:context.clone(),read:read.clone(),items,next_page,truncated};validate_data(context,read,&data)?;Ok(data)
}
pub fn validate_data(context:&ForgeCacheContext,read:&ForgeRepositoryDiscoveryRead,data:&ForgeRepositoryDiscoveryData)->Result<()> {
    validate_read(read)?;if &data.context!=context || &data.read!=read {return Err(ForgeError::Conflict("Discovery belongs to another account, repository, authorization generation or requested scope.".into()));}
    if data.next_page.is_some_and(|n|!(2..=20).contains(&n)) {return Err(invalid("Discovery continuation exceeds its bound."));}
    use ForgeRepositoryDiscoveryItems as D;use ForgeRepositoryDiscoveryRead as R;
    let count=match (&data.items,read) {
        (D::Repositories(values),R::Repositories {..})=>{for value in values {if value.handle.account!=context.account || value.handle.origin!=context.repository.origin || value.handle.repository.provider()!=context.repository.id.provider() || value.handle.kind!=ForgeResourceKind::Repository {return Err(ForgeError::Conflict("Discovered repository belongs to another account or origin.".into()));}}values.len()},
        (D::Organizations(values),R::Organizations {..})=>values.len(),(D::Search(values),R::Search {..})=>values.len(),(D::Templates(values),R::Templates {..})=>values.len(),
        (D::Rules(values),R::Rulesets {..}|R::Ruleset {..}|R::RulesetCheck {..})=>values.len(),(D::People(values),R::Members {..}|R::Contributors {..})=>values.len(),(D::Mirrors(values),R::Mirrors {..})=>values.len(),_=>return Err(ForgeError::Conflict("Discovery cache does not match the requested read kind.".into())),
    };if count>50 {return Err(invalid("Discovery exceeds its 50-item page bound."));}Ok(())
}
