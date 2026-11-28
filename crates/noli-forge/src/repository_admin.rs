//! Native repository administration. Preparation reads only; the common journal sends once.
use base64::{Engine, engine::general_purpose::STANDARD};
use noli_ui_api::*;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, mutations::Reconciliation, transport::{ApiRequest, ForgeRequester, MutationMethod}};
type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn input(s: &str) -> ForgeError { ForgeError::Input(s.into()) }
fn conflict(s: &str) -> ForgeError { ForgeError::Conflict(s.into()) }
fn unsupported(s: &str) -> ForgeError { ForgeError::Unsupported(s.into()) }
fn authority(identity: &ForgeMutationIdentity) -> Result<()> {
    if identity.actor.origin != identity.context.repository.origin || identity.actor.account != identity.context.account
        || identity.actor.authorization_generation != identity.context.authorization_generation || identity.actor.binding_generation != identity.context.binding_generation
        || identity.actor.user_id.is_empty() || crate::mutations::payload_digest(&identity.payload)? != identity.payload_digest {
        return Err(conflict("The repository operation account, authorization generation or payload changed."));
    }
    Ok(())
}
fn enc(s: &str) -> String { crate::releases::encode(s) }
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> { v[key].as_str().ok_or_else(|| input("Native repository response omitted a required field.")) }
fn encode(v: &Value) -> Result<String> {
    let value = serde_json::to_string(v).map_err(|_| input("Cannot encode repository state."))?;
    if value.len() > 32768 { return Err(input("Repository operation state exceeds 32 KiB.")); }
    Ok(value)
}
async fn get(client: &(impl ForgeRequester + ?Sized), path: String, cancel: &CancellationToken) -> Result<Value> {
    let mut request = ApiRequest::get(path); request.max_bytes = 256 * 1024;
    let response = client.request(request, cancel).await?;
    if response.status != 200 || response.truncation.is_some() { return Err(input("Repository administration needs a complete native read.")); }
    crate::repository_content::blocking(cancel,move ||response.json()).await
}
async fn optional(client: &(impl ForgeRequester + ?Sized), path: String, cancel: &CancellationToken) -> Result<Value> {
    match get(client, path, cancel).await { Ok(v) => Ok(v), Err(ForgeError::NotFound(_)) => Ok(Value::Null), Err(e) => Err(e) }
}
fn visibility(v: &ForgeRepositoryVisibility) -> &'static str { match v { ForgeRepositoryVisibility::Private => "private", ForgeRepositoryVisibility::Internal => "internal", ForgeRepositoryVisibility::Public => "public" } }
fn safe_url(s: &str) -> Result<()> {
    let u = url::Url::parse(s).map_err(|_| input("Use an explicit HTTPS repository URL."))?;
    if u.scheme() != "https" || u.host_str().is_none() || !u.username().is_empty() || u.password().is_some() || u.query().is_some() || u.fragment().is_some() { return Err(input("Repository URLs must use HTTPS without credentials, query or fragment.")); }
    Ok(())
}
fn safe_link(s: &str) -> Result<()> {
    let u=url::Url::parse(s).map_err(|_|input("Use an explicit issue tracker URL."))?;
    if !matches!(u.scheme(),"http"|"https") || u.host_str().is_none() || !u.username().is_empty() || u.password().is_some() {return Err(input("Issue tracker links cannot contain credentials or executable URL schemes."));}
    Ok(())
}
fn mirror_state(v: &Value) -> Result<Value> {
    if v.is_null(){return Ok(Value::Null);}
    let mut url=url::Url::parse(text(v,"url")?).map_err(|_|input("Native mirror URL is invalid."))?;
    let credentialed=!url.username().is_empty() || url.password().is_some() || url.query().is_some();
    let _=url.set_username("");let _=url.set_password(None);url.set_query(None);url.set_fragment(None);
    Ok(json!({"id":v["id"],"url":url.as_str(),"enabled":v["enabled"],"credentials_present":credentialed}))
}
fn supported(operation: &ForgeRepositoryAdminWrite, github: bool) -> Result<()> {
    use ForgeRepositoryAdminWrite::*;
    if github && matches!(operation, Mirror { .. }) { return Err(unsupported("GitHub has no repository mirroring configuration API.")); }
    if github && matches!(operation,Create {from_selected_template:true,visibility:ForgeRepositoryVisibility::Internal,..}) {return Err(unsupported("GitHub template generation supports public or private visibility, not internal."));}
    if !github && matches!(operation, Autolink { .. }) { return Err(unsupported("GitLab has no configurable-prefix autolink API. Use its typed issue_tracker integration for native external issue links.")); }
    if let Mirror { url, .. } = operation { safe_url(url)?; }
    if let Autolink { url_template, remove: false, .. } = operation { safe_link(&url_template.replace("<num>", "1"))?; }
    if let Sync { branch } = operation {
        if github != branch.is_some() {return Err(input("GitHub synchronization requires a branch; GitLab pull-mirror synchronization requires branch: null for all configured refs."));}
    }
    if matches!(operation,Mirror {direction:ForgeRepositoryMirrorDirection::Pull,mirror_id:Some(_),..}) {return Err(input("A pull mirror uses the repository ID, not a push mirror ID."));}
    if let IssueTracker { project_url,issues_url,new_issue_url,remove }=operation {
        if github {return Err(unsupported("GitHub uses typed autolinks and has no GitLab custom issue tracker integration API."));}
        if !remove {safe_link(project_url)?;safe_link(&issues_url.replace(":id","1"))?;safe_link(new_issue_url)?;}
    }
    Ok(())
}
async fn namespace(client: &(impl ForgeRequester + ?Sized), name: &str, github: bool, cancel: &CancellationToken) -> Result<Value> {
    if github {
        let user = get(client, "user".into(), cancel).await?;
        if user["login"].as_str() == Some(name) { return Ok(json!({"id":user["id"],"path":name,"personal":true})); }
        let group = get(client, format!("orgs/{}", enc(name)), cancel).await?;
        if group["login"].as_str() != Some(name) { return Err(conflict("Destination organization changed.")); }
        let member = get(client, format!("user/memberships/orgs/{}", enc(name)), cancel).await?;
        if member["state"].as_str() != Some("active") { return Err(ForgeError::PermissionDenied("The acting account has no active destination organization membership.".into())); }
        return Ok(json!({"id":group["id"],"path":name,"personal":false,"role":member["role"]}));
    }
    let mut request = ApiRequest::get("namespaces");
    request.query = vec![("search".into(), name.rsplit('/').next().unwrap_or(name).into()), ("per_page".into(), "100".into())];
    request.max_bytes = 256 * 1024;
    let response = client.request(request, cancel).await?;
    if response.truncation.is_some() || response.headers.get("x-next-page").is_some_and(|v| !v.as_bytes().is_empty()) { return Err(input("Namespace lookup is incomplete; select a narrower exact namespace.")); }
    let values: Vec<Value> = response.json()?;
    let mut matches = values.iter().filter(|v| v["full_path"].as_str() == Some(name));
    let value = matches.next().ok_or_else(|| ForgeError::NotFound("The destination namespace is not visible to this account.".into()))?;
    if matches.next().is_some() || !value["id"].is_u64() { return Err(conflict("Destination namespace is ambiguous.")); }
    Ok(json!({"id":value["id"],"path":name,"kind":value["kind"]}))
}
async fn transfer_namespace(client: &(impl ForgeRequester + ?Sized), name: &str, github: bool, cancel: &CancellationToken) -> Result<Value> {
    if !github {return namespace(client,name,false,cancel).await;}
    let destination=get(client,format!("users/{}",enc(name)),cancel).await?;
    if destination["login"].as_str()!=Some(name) {return Err(conflict("Transfer destination account changed."));}
    if destination["type"].as_str()==Some("User") {return Ok(json!({"id":destination["id"],"path":name,"personal":true}));}
    namespace(client,name,true,cancel).await
}
fn role(role: &ForgeRepositoryRole, github: bool) -> Result<Value> {
    use ForgeRepositoryRole::*;
    Ok(if github { json!(match role { Read => "pull", Triage => "triage", Write => "push", Maintain => "maintain", Admin => "admin", _ => return Err(input("Select a GitHub collaborator role.")) }) }
        else { json!(match role { Guest => 10, Reporter => 20, Developer => 30, Maintainer => 40, Owner => 50, _ => return Err(input("Select a GitLab member access level.")) }) })
}
async fn state(client: &(impl ForgeRequester + ?Sized), api: &str, operation: &ForgeRepositoryAdminWrite, repository: &Value, cancel: &CancellationToken) -> Result<Value> {
    use ForgeRepositoryAdminWrite::*;
    let gh = client.origin().provider == ForgeKind::Github;
    Ok(match operation {
        Create { namespace: ns, name, .. } | Fork { namespace: ns, name } => {
            let ns = namespace(client, ns, gh, cancel).await?;
            let path = format!("{}/{}", text(&ns,"path")?, name);
            let destination = optional(client, if gh {format!("repos/{}/{}",enc(text(&ns,"path")?),enc(name))} else {format!("projects/{}",enc(&path))}, cancel).await?;
            let template=if matches!(operation,Create {from_selected_template:true,..}) {
                if gh && repository["is_template"].as_bool()!=Some(true) {return Err(input("The selected GitHub repository is not a repository template."));}
                let branch=text(repository,"default_branch")?;
                let head=get(client,format!("{api}/{}/{}",if gh {"branches"}else{"repository/branches"},enc(branch)),cancel).await?;
                let hash=text(&head["commit"],if gh {"sha"}else{"id"})?;
                if head["name"].as_str()!=Some(branch) || !crate::releases::sha(hash) {return Err(conflict("Template branch identity changed."));}
                json!({"repository_id":repository["id"],"branch":branch,"head":hash})
            }else{Value::Null};
            json!({"namespace":ns,"destination_id":destination["id"],"template":template})
        },
        Transfer { namespace: ns } => transfer_namespace(client, ns, gh, cancel).await?,
        Membership { user, role: desired } => {
            if let Some(r) = desired { role(r, gh)?; }
            if gh {
                let p=optional(client,format!("{api}/collaborators/{}/permission",enc(user)),cancel).await?;
                if p.is_null() || p["permission"].as_str()==Some("none") {Value::Null}else{json!({"id":p["user"]["id"],"login":p["user"]["login"],"permission":p["permission"],"role_name":p["role_name"]})}
            } else {
                user.parse::<u64>().map_err(|_|input("GitLab membership requires a native numeric user ID."))?;
                let v=optional(client,format!("{api}/members/{}",enc(user)),cancel).await?;
                if v.is_null(){v}else{json!({"id":v["id"],"access_level":v["access_level"],"expires_at":v["expires_at"]})}
            }
        },
        Mirror { direction, mirror_id, .. } => {
            match (direction,mirror_id) {
                (ForgeRepositoryMirrorDirection::Push,None)=>{
                    let mut request=ApiRequest::get(format!("{api}/remote_mirrors"));request.query=vec![("per_page".into(),"100".into())];request.max_bytes=256*1024;
                    let response=client.request(request,cancel).await?;
                    if response.truncation.is_some() || response.headers.get("x-next-page").is_some_and(|v|!v.as_bytes().is_empty()) {return Err(input("Push mirror configuration is incomplete; select an exact mirror ID."));}
                    let values:Vec<Value>=response.json()?;Value::Array(values.iter().map(mirror_state).collect::<Result<Vec<_>>>()?)
                },
                _=>mirror_state(&optional(client,match mirror_id {Some(id)=>format!("{api}/remote_mirrors/{}",enc(id)),None=>format!("{api}/mirror/pull")},cancel).await?)?,
            }
        },
        Autolink { id, key_prefix, .. } => match id {
            Some(id)=>optional(client,format!("{api}/autolinks/{}",enc(id)),cancel).await?,
            None=>{
                let mut request=ApiRequest::get(format!("{api}/autolinks"));request.query=vec![("per_page".into(),"100".into())];request.max_bytes=256*1024;
                let response=client.request(request,cancel).await?;
                if response.truncation.is_some() || response.headers.contains_key("link") {return Err(input("Autolink configuration is incomplete; select an exact existing ID."));}
                let values:Vec<Value>=response.json()?;
                let mut matched=values.into_iter().filter(|v|v["key_prefix"].as_str()==Some(key_prefix));
                let value=matched.next().unwrap_or(Value::Null);
                if matched.next().is_some(){return Err(conflict("Autolink key prefix is ambiguous."));}value
            },
        },
        IssueTracker {..}=>{
            let v=optional(client,format!("{api}/integrations/custom-issue-tracker"),cancel).await?;
            if v.is_null(){Value::Null}else{json!({"id":v["id"],"active":v["active"],"updated_at":v["updated_at"],"inherited":v["inherited"],"project_url":v["properties"]["project_url"],"issues_url":v["properties"]["issues_url"],"new_issue_url":v["properties"]["new_issue_url"]})}
        },
        Sync { branch } => {
            if gh {
                let branch=branch.as_deref().ok_or_else(||input("Select the branch to synchronize."))?;
                let current=get(client,format!("{api}/branches/{}",enc(branch)),cancel).await?;
                let upstream=&repository["parent"];
                let (owner,name)=text(upstream,"full_name")?.split_once('/').filter(|(_,name)|!name.contains('/')).ok_or_else(||input("Synchronize a fork with a known native upstream repository."))?;
                let source=get(client,format!("repos/{}/{}/branches/{}",enc(owner),enc(name),enc(branch)),cancel).await?;
                if current["name"].as_str()!=Some(branch) || source["name"].as_str()!=Some(branch)
                    || !crate::releases::sha(text(&current["commit"],"sha")?) || !crate::releases::sha(text(&source["commit"],"sha")?) || !upstream["id"].is_u64() {return Err(conflict("Fork synchronization branch or upstream identity changed."));}
                json!({"branch":branch,"head":current["commit"]["sha"],"upstream_repository":upstream["id"],"upstream_path":upstream["full_name"],"upstream_head":source["commit"]["sha"]})
            } else {
                let v = get(client,format!("{api}/mirror/pull"),cancel).await?;
                if v["enabled"].as_bool()!=Some(true) {return Err(input("Configure an enabled GitLab pull mirror before synchronizing its configured refs."));}
                let mut s=mirror_state(&v)?;s["last_update_at"]=v["last_update_at"].clone();s
            }
        },
        CatalogPublication {git_ref, path, ..} => {
            let branch=get(client,format!("{api}/{}/{}",if gh {"branches"}else{"repository/branches"},enc(git_ref)),cancel).await?;
            if branch["name"].as_str()!=Some(git_ref) {return Err(conflict("Catalog branch changed."));}
            let mut request=ApiRequest::get(format!("{api}/{}/{}",if gh {"contents"}else{"repository/files"},enc(path)));
            request.query=vec![("ref".into(),git_ref.clone())];request.max_bytes=256*1024;
            let file=match client.request(request,cancel).await {Ok(r)=>{if r.truncation.is_some(){return Err(input("Catalog file response is incomplete."));}crate::repository_content::blocking(cancel,move ||r.json::<Value>()).await?},Err(ForgeError::NotFound(_))=>Value::Null,Err(e)=>return Err(e)};
            if gh && !file.is_null() && (file["type"].as_str()!=Some("file") || file.get("target").is_some() || file.get("submodule_git_url").is_some()) {return Err(input("Catalog publication cannot replace a symlink, submodule or directory."));}
            json!({"head":branch["commit"][if gh {"sha"}else{"id"}],"blob":file[if gh {"sha"}else{"blob_id"}],"last_commit_id":file["last_commit_id"]})
        },
        _ => Value::Null,
    })
}
pub async fn capture(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, operation: &ForgeRepositoryAdminWrite, cancel: &CancellationToken) -> Result<ForgeRepositoryAdminSnapshot> {
    operation.validate().map_err(input)?;
    let gh=client.origin().provider==ForgeKind::Github;supported(operation,gh)?;
    let (api,_)=crate::repository_content::repository(client,context,cancel).await?;
    let v=get(client,api.clone(),cancel).await?;
    let expected=match &context.repository.id {StableRepositoryId::Github {repository_id,..}=>repository_id,StableRepositoryId::Gitlab {project_id}=>project_id};
    if v["id"].as_u64().map(|n|n.to_string()).as_ref()!=Some(expected) {return Err(conflict("Repository native identity changed."));}
    if let StableRepositoryId::Github {node_id,..}=&context.repository.id {
        if v["node_id"].as_str()!=Some(node_id) {return Err(conflict("Repository native node identity changed."));}
    }
    let creation=matches!(operation,ForgeRepositoryAdminWrite::Create {..}|ForgeRepositoryAdminWrite::Fork {..});
    if !creation {
        let catalog=matches!(operation,ForgeRepositoryAdminWrite::CatalogPublication {..});
        let permitted=if gh {v["permissions"][if catalog || matches!(operation,ForgeRepositoryAdminWrite::Sync {..}) {"push"}else{"admin"}].as_bool()==Some(true)} else {
            let access=[v["permissions"]["project_access"]["access_level"].as_u64(),v["permissions"]["group_access"]["access_level"].as_u64()].into_iter().flatten().max().unwrap_or(0);
            access>=if catalog {30}else if matches!(operation,ForgeRepositoryAdminWrite::Delete|ForgeRepositoryAdminWrite::Transfer {..}) {50}else{40}
        };
        if !permitted {return Err(ForgeError::PermissionDenied("The acting account lacks the required repository administration permission.".into()));}
    }
    let vis=if gh {v["visibility"].as_str().unwrap_or(if v["private"].as_bool()==Some(true){"private"}else{"public"})}else{text(&v,"visibility")?};
    let visibility=match vis {"private"=>ForgeRepositoryVisibility::Private,"internal"=>ForgeRepositoryVisibility::Internal,"public"=>ForgeRepositoryVisibility::Public,_=>return Err(input("Unknown repository visibility."))};
    let operation_state=encode(&state(client,&api,operation,&v,cancel).await?)?;
    Ok(ForgeRepositoryAdminSnapshot {repository:context.repository.id.clone(),path:text(&v,if gh {"full_name"}else{"path_with_namespace"})?.into(),description:v["description"].as_str().unwrap_or("").into(),visibility,default_branch:v["default_branch"].as_str().unwrap_or("").into(),archived:v["archived"].as_bool().ok_or_else(||input("Repository archive state is missing."))?,operation_state})
}
pub async fn prepare(client: &(impl ForgeRequester + ?Sized), identity: &ForgeMutationIdentity, cancel: &CancellationToken) -> Result<ApiRequest> {
    use ForgeRepositoryAdminWrite::*;use MutationMethod::{Post,Put,Patch,Delete as HttpDelete};
    let ForgeMutationPayload::RepositoryAdmin {operation}=&identity.payload else {return Err(input("Select a typed repository administration operation."));};
    let ForgeMutationPrecondition::RepositoryAdmin {snapshot}=&identity.precondition else {return Err(conflict("Capture repository administration state before approval."));};
    authority(identity)?;
    crate::resources::validate_handle(client.origin(),&identity.context,&identity.target)?;
    let current=capture(client,&identity.context,operation,cancel).await?;
    if current!=*snapshot {return Err(conflict("The exact repository or operation state changed after approval."));}
    let gh=client.origin().provider==ForgeKind::Github;
    let api=match &identity.context.repository.id {StableRepositoryId::Gitlab {project_id}=>format!("projects/{project_id}"),_=>{let (owner,name)=current.path.split_once('/').ok_or_else(||input("Invalid repository path."))?;format!("repos/{}/{}",enc(owner),enc(name))}};
    let operation=operation.clone();let operation_state=snapshot.operation_state.clone();
    let operation_id=identity.operation_id.clone();let payload_digest=identity.payload_digest.clone();
    crate::repository_content::blocking(cancel,move || {
    let operation=&operation;
    let old:Value=serde_json::from_str(&operation_state).map_err(|_|input("Invalid captured repository operation state."))?;
    let (method,path,body)=match operation {
        Create {namespace:ns,name,description,visibility:v,from_selected_template} => {
            if !old["destination_id"].is_null() {return Err(conflict("The destination repository already exists."));}
            if *from_selected_template {
                if gh {(Post,format!("{api}/generate"),json!({"owner":ns,"name":name,"description":description,"private":*v==ForgeRepositoryVisibility::Private,"include_all_branches":false}))}
                else {(Post,"projects".into(),json!({"name":name,"path":name,"description":description,"visibility":visibility(v),"namespace_id":old["namespace"]["id"],"use_custom_template":true,"template_project_id":old["template"]["repository_id"]}))}
            }else if gh {(Post,if old["namespace"]["personal"].as_bool()==Some(true){"user/repos".into()}else{format!("orgs/{}/repos",enc(ns))},json!({"name":name,"description":description,"visibility":visibility(v),"private":*v==ForgeRepositoryVisibility::Private}))}
            else {(Post,"projects".into(),json!({"name":name,"path":name,"description":description,"visibility":visibility(v),"namespace_id":old["namespace"]["id"]}))}
        },
        Fork {namespace:ns,name} => {
            if !old["destination_id"].is_null() {return Err(conflict("The fork destination already exists."));}
            (Post,format!("{api}/{}",if gh {"forks"}else{"fork"}),if gh {let mut b=json!({"name":name});if old["namespace"]["personal"].as_bool()!=Some(true){b["organization"]=json!(ns);}b}else{json!({"name":name,"path":name,"namespace_id":old["namespace"]["id"]})})
        },
        Edit {description,visibility:v,default_branch} => (if gh {Patch}else{Put},api.clone(),json!({"description":description,"visibility":visibility(v),"default_branch":default_branch})),
        Rename {name} => (if gh {Patch}else{Put},api.clone(),if gh {json!({"name":name})}else{json!({"name":name,"path":name})}),
        Archive|Unarchive => (if gh {Patch}else{Post},if gh {api.clone()}else{format!("{api}/{}",if matches!(operation,Archive){"archive"}else{"unarchive"})},if gh {json!({"archived":matches!(operation,Archive)})}else{json!({})}),
        Delete => (HttpDelete,api.clone(),Value::Null),
        Transfer {namespace:ns} => (if gh {Post}else{Put},format!("{api}/transfer"),if gh {json!({"new_owner":ns})}else{json!({"namespace":old["id"]})}),
        Sync {branch} => (Post,format!("{api}/{}",if gh {"merge-upstream"}else{"mirror/pull"}),if gh {json!({"branch":branch})}else{json!({"force":false})}),
        Mirror {direction,url,enabled,mirror_id} => match (direction,mirror_id) {
            (ForgeRepositoryMirrorDirection::Push,None)=>{
                if old.as_array().is_some_and(|items|items.iter().any(|v|v["url"].as_str()==Some(url))) {return Err(conflict("A push mirror already exists for that destination. Select its exact ID."));}
                (Post,format!("{api}/remote_mirrors"),json!({"url":url,"enabled":enabled}))
            },
            (ForgeRepositoryMirrorDirection::Push,Some(id))=>{
                if old["url"].as_str()!=Some(url) {return Err(unsupported("GitLab cannot change a push mirror URL in place. Create a distinct destination mirror."));}
                (Put,format!("{api}/remote_mirrors/{}",enc(id)),json!({"enabled":enabled}))
            },
            (ForgeRepositoryMirrorDirection::Pull,_) => (Put,format!("{api}/mirror/pull"),json!({"url":url,"enabled":enabled})),
        },
        Membership {user,role:desired} => {
            let path=format!("{api}/{}/{}",if gh {"collaborators"}else{"members"},enc(user));
            match desired {None=>(HttpDelete,path,Value::Null),Some(r)=>if gh {(Put,path,json!({"permission":role(r,true)?}))}else if old.is_null(){let id=user.parse::<u64>().map_err(|_|input("GitLab membership requires a native numeric user ID."))?;(Post,format!("{api}/members"),json!({"user_id":id,"access_level":role(r,false)?}))}else{(Put,path,json!({"access_level":role(r,false)?}))}}
        },
        Autolink {id,key_prefix,url_template,alphanumeric,remove} => {
            if *remove {(HttpDelete,format!("{api}/autolinks/{}",enc(id.as_deref().ok_or_else(||input("Select an autolink ID."))?)),Value::Null)}
            else {
                if id.is_some(){return Err(unsupported("GitHub autolinks cannot be edited. Delete the exact old autolink and create its replacement with separate approvals."));}
                if !old.is_null(){return Err(conflict("An autolink already exists for that prefix. Select its exact ID before changing it."));}
                (Post,format!("{api}/autolinks"),json!({"key_prefix":key_prefix,"url_template":url_template,"is_alphanumeric":alphanumeric}))
            }
        },
        IssueTracker {project_url,issues_url,new_issue_url,remove}=>{
            if *remove {(HttpDelete,format!("{api}/integrations/custom-issue-tracker"),Value::Null)}else{(Put,format!("{api}/integrations/custom-issue-tracker"),json!({"project_url":project_url,"issues_url":issues_url,"new_issue_url":new_issue_url,"use_inherited_settings":false}))}
        },
        CatalogPublication {git_ref,expected_head,path,content,message} => {
            if old["head"].as_str()!=Some(expected_head) {return Err(conflict("Catalog branch no longer points to the approved commit."));}
            let message=format!("{message}\n\nNoli-Operation: {operation_id}\nNoli-Payload: {payload_digest}");
            let mut body=if gh {json!({"branch":git_ref,"content":STANDARD.encode(content.as_bytes()),"message":message})}else{json!({"branch":git_ref,"content":content,"commit_message":message})};
            let exists=!old["blob"].is_null();
            if exists {body[if gh {"sha"}else{"last_commit_id"}]=old[if gh {"blob"}else{"last_commit_id"}].clone();}
            (if gh || exists {Put}else{Post},format!("{api}/{}/{}",if gh {"contents"}else{"repository/files"},enc(path)),body)
        },
    };
    let body=if body.is_null(){None}else{Some(serde_json::to_vec(&body).map_err(|_|input("Cannot encode repository administration write."))?)};
    Ok(ApiRequest::mutation(method,path,body))
    }).await
}

/// Recovery observes native state only. Missing or ambiguous evidence never replays a write.
pub async fn reconcile(client: &(impl ForgeRequester + ?Sized), identity: &ForgeMutationIdentity, cancel: &CancellationToken) -> Result<Reconciliation> {
    use ForgeRepositoryAdminWrite::*;
    let ForgeMutationPayload::RepositoryAdmin {operation}=&identity.payload else {return Err(input("Select a repository administration operation."));};
    let ForgeMutationPrecondition::RepositoryAdmin {snapshot}=&identity.precondition else {return Err(conflict("Repository administration snapshot is missing."));};
    authority(identity)?;
    crate::resources::validate_handle(client.origin(),&identity.context,&identity.target)?;
    client.native_account_evidence(&identity.context)?;
    let gh=client.origin().provider==ForgeKind::Github;
    let unknown=||Reconciliation::Unknown("The exact repository administration outcome has not been observed. No write was retried.".into());
    if snapshot.repository != identity.context.repository.id {return Err(conflict("Repository administration snapshot belongs to another repository."));}
    // After a lost creation response, somebody else might have created the same
    // path. Only the original native response can establish the new stable ID.
    if matches!(operation,Create {..}|Fork {..}) {return Ok(unknown());}
    let result;
    let observed={
        let resolved=crate::repository_content::repository(client,&identity.context,cancel).await;
        let (api,_) = match resolved {
            Ok(v)=>v,
            Err(ForgeError::NotFound(_)) if matches!(operation,Delete)=>return Ok(unknown()),
            Err(error)=>return Err(error),
        };
        let v=get(client,api.clone(),cancel).await?;
        let matches=match operation {
            Edit {description,visibility:vis,default_branch}=>v["description"].as_str().unwrap_or("")==description && v["visibility"].as_str().unwrap_or(if v["private"].as_bool()==Some(true){"private"}else{"public"})==visibility(vis) && v["default_branch"].as_str()==Some(default_branch),
            Rename {name}=>v[if gh {"name"}else{"path"}].as_str()==Some(name),
            Archive=>v["archived"].as_bool()==Some(true),
            Unarchive=>v["archived"].as_bool()==Some(false),
            Transfer {namespace}=>v[if gh {"full_name"}else{"path_with_namespace"}].as_str().and_then(|s|s.rsplit_once('/')).is_some_and(|(ns,_)|ns==namespace),
            IssueTracker {project_url,issues_url,new_issue_url,remove}=>{
                let s=state(client,&api,operation,&v,cancel).await?;
                if *remove {s.is_null() || s["active"].as_bool()==Some(false)}else{s["active"].as_bool()==Some(true) && s["project_url"].as_str()==Some(project_url) && s["issues_url"].as_str()==Some(issues_url) && s["new_issue_url"].as_str()==Some(new_issue_url)}
            },
            Membership {role:desired,..}=>{
                let s=state(client,&api,operation,&v,cancel).await?;
                match desired {None=>s.is_null(),Some(r)=>if gh {s["permission"]==role(r,true)? || s["role_name"]==json!(format!("{r:?}").to_lowercase())}else{s["access_level"]==role(r,false)?}}
            },
            Mirror {url,enabled,..}=>{
                let s=state(client,&api,operation,&v,cancel).await?;
                let matches=|v:&Value|v["url"].as_str()==Some(url) && v["enabled"].as_bool()==Some(*enabled);
                if let Some(values)=s.as_array(){values.iter().filter(|v|matches(v)).count()==1}else{matches(&s)}
            },
            Autolink {id:Some(_),remove:true,..}=>state(client,&api,operation,&v,cancel).await?.is_null(),
            Autolink {key_prefix,url_template,alphanumeric,remove:false,..}=>{
                let mut request=ApiRequest::get(format!("{api}/autolinks"));request.query=vec![("per_page".into(),"100".into())];request.max_bytes=256*1024;
                let response=client.request(request,cancel).await?;
                if response.truncation.is_some() || response.headers.contains_key("link") {return Ok(unknown());}
                let values:Vec<Value>=response.json()?;
                values.iter().filter(|a|a["key_prefix"].as_str()==Some(key_prefix)&&a["url_template"].as_str()==Some(url_template)&&a["is_alphanumeric"].as_bool()==Some(*alphanumeric)).count()==1
            },
            CatalogPublication {git_ref,expected_head,path,content,..}=>{
                let mut request=ApiRequest::get(format!("{api}/{}/{}",if gh {"contents"}else{"repository/files"},enc(path)));request.query=vec![("ref".into(),git_ref.clone())];request.max_bytes=256*1024;
                let response=client.request(request,cancel).await?;
                if response.truncation.is_some(){return Ok(unknown());}
                let file:Value=response.json()?;
                let compact:String=file["content"].as_str().unwrap_or("").chars().filter(|c|!c.is_ascii_whitespace()).collect();
                if STANDARD.decode(compact).ok().as_deref()!=Some(content.as_bytes()){return Ok(unknown());}
                let s=state(client,&api,operation,&v,cancel).await?;
                let commit=get(client,format!("{api}/{}/{}",if gh {"commits"}else{"repository/commits"},enc(text(&s,"head")?)),cancel).await?;
                let message=if gh {commit["commit"]["message"].as_str()}else{commit["message"].as_str()}.unwrap_or("");
                message.contains(&format!("Noli-Operation: {}",identity.operation_id)) && message.contains(&format!("Noli-Payload: {}",identity.payload_digest))
                    && commit[if gh {"parents"}else{"parent_ids"}].as_array().is_some_and(|parents| parents.first().is_some_and(|p|if gh {p["sha"].as_str()==Some(expected_head)}else{p.as_str()==Some(expected_head)}))
            },
            // Sync is asynchronous. A changed head or scheduler timestamp alone does not
            // prove this operation caused it; retain Unknown rather than fabricate success.
            Sync {..}|Delete|Autolink {..}=>false,
            Create {..}|Fork {..}=>false,
        };
        if !matches {return Ok(unknown());}
        result=Some(repository_handle(client,&identity.context,&v,gh)?);
        json!({"repository":v["id"],"path":v[if gh {"full_name"}else{"path_with_namespace"}],"payload_digest":identity.payload_digest})
    };
    Ok(Reconciliation::Acknowledged(ForgeMutationEvidence::RepositoryAdmin {evidence:ForgeRepositoryAdminEvidence {operation_id:identity.operation_id.clone(),payload_digest:identity.payload_digest.clone(),actor_id:identity.actor.user_id.clone(),observed_state:encode(&observed)?,result}}))
}
fn repository_handle(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, v: &Value, gh: bool) -> Result<ForgeResourceHandle> {
    let id=v["id"].as_u64().filter(|id|*id>0).ok_or_else(||input("Repository has no stable native ID."))?.to_string();
    let (stable,resource)=if gh {let node=text(v,"node_id")?.to_owned();(StableRepositoryId::Github {repository_id:id.clone(),node_id:node.clone()},ForgeResourceId::Github {id,node_id:Some(node),number:None})}else{(StableRepositoryId::Gitlab {project_id:id.clone()},ForgeResourceId::Gitlab {id,number:None})};
    crate::resources::resource_handle(client.origin(),&context.account,&stable,ForgeResourceKind::Repository,resource,text(v,if gh {"html_url"}else{"web_url"})?.into())
}

/// A successful native response proves acceptance of this single dispatched request.
/// Asynchronous sync and deletion receipts explicitly say accepted, not completed.
pub fn acknowledge(client: &(impl ForgeRequester + ?Sized), identity: &ForgeMutationIdentity, response: &crate::transport::ApiResponse) -> Result<Option<ForgeMutationEvidence>> {
    use ForgeRepositoryAdminWrite::*;
    authority(identity)?;
    let ForgeMutationPayload::RepositoryAdmin {operation}=&identity.payload else {return Err(input("Select repository administration."));};
    if !(200..300).contains(&response.status) || response.truncation.is_some() {return Ok(None);}
    let gh=client.origin().provider==ForgeKind::Github;
    let (observed,result)=match operation {
        Delete | Membership {role:None,..} | Autolink {remove:true,..} | IssueTracker {remove:true,..} => (json!({"accepted":true,"status":response.status,"operation":operation}),None),
        Sync {..} => (json!({"accepted":true,"status":response.status,"operation":operation,"completion":"Synchronization request accepted; asynchronous work may still be running"}),Some(identity.target.clone())),
        Membership {user,role:Some(role)} => {
            let v:Value=if response.status==204 {Value::Null}else{response.json()?};
            if gh && response.status==201 {
                if v["invitee"]["login"].as_str()!=Some(user) {return Ok(None);}
                (json!({"accepted":true,"invitation_id":v["id"],"user":user,"role":role}),Some(identity.target.clone()))
            } else {return Ok(None);}
        },
        Mirror {url,enabled,..}=>{
            let value:Value=response.json()?;
            let value=mirror_state(&value)?;
            if value["url"].as_str()!=Some(url) || value["enabled"].as_bool()!=Some(*enabled) || !value["id"].is_u64() {return Ok(None);}
            (json!({"accepted":true,"mirror":value}),Some(identity.target.clone()))
        },
        Create {namespace,name,..}|Fork {namespace,name} => {
            let v:Value=response.json()?;
            if v[if gh {"full_name"}else{"path_with_namespace"}].as_str()!=Some(format!("{namespace}/{name}").as_str()) {return Ok(None);}
            let result=repository_handle(client,&identity.context,&v,gh)?;
            (json!({"accepted":true,"repository":result.repository,"path":format!("{namespace}/{name}"),"import_status":v["import_status"]}),Some(result))
        },
        _=>return Ok(None),
    };
    Ok(Some(ForgeMutationEvidence::RepositoryAdmin {evidence:ForgeRepositoryAdminEvidence {operation_id:identity.operation_id.clone(),payload_digest:identity.payload_digest.clone(),actor_id:identity.actor.user_id.clone(),observed_state:encode(&observed)?,result}}))
}
