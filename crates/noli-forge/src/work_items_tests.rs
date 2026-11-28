#![allow(clippy::unwrap_used,clippy::expect_used)]
use super::*;
use parking_lot::Mutex;
use crate::transport::{ApiBody, Validators};
const PATH:&str="team/repo";
const UPDATED:&str="2026-10-17T12:00:00Z";
fn connection(nodes:Value,next:Option<&str>)->Value {json!({"nodes":nodes,"pageInfo":{"hasNextPage":next.is_some(),"endCursor":next}})}
fn native_type()->Value {
    let mut definitions:Vec<Value>=["DESCRIPTION","ASSIGNEES","LABELS","MILESTONE","ITERATION","WEIGHT","HEALTH_STATUS","PROGRESS","START_AND_DUE_DATE","COLOR"].iter().map(|name|json!({"type":name})).collect();
    definitions.push(json!({"type":"HIERARCHY","allowedParentTypes":connection(json!([{"id":"gid://gitlab/WorkItems::Type/1"}]),None),"allowedChildTypes":connection(json!([{"id":"gid://gitlab/WorkItems::Type/1"}]),None)}));
    definitions.push(json!({"type":"STATUS","allowedStatuses":[{"id":"gid://gitlab/WorkItems::Statuses::SystemDefined::Status/1","name":"In progress"}]}));
    json!({"id":"gid://gitlab/WorkItems::Type/1","name":"Task","canUserCreateItems":true,"widgetDefinitions":definitions})
}
fn node(id:u32,iid:u32,path:&str)->Value {
    json!({"id":format!("gid://gitlab/WorkItem/{id}"),"iid":iid.to_string(),"title":"Before","webUrl":format!("https://forge.fixture.invalid/{path}/-/work_items/{iid}"),
        "namespace":{"id":if path==PATH {"gid://gitlab/Namespaces::ProjectNamespace/41"} else {"gid://gitlab/Group/7"},"fullPath":path},
        "project":if path==PATH {json!({"id":"gid://gitlab/Project/17","fullPath":PATH})} else {Value::Null},
        "workItemType":native_type(),"author":{"id":"gid://gitlab/User/19"},"confidential":false,"state":"OPEN","updatedAt":UPDATED,"lockVersion":2,
        "userPermissions":{"updateWorkItem":true,"deleteWorkItem":true,"setWorkItemMetadata":true,"adminParentLink":true},
        "widgets":[{"type":"DESCRIPTION","description":"Original"},{"type":"ASSIGNEES","assignees":connection(json!([]),None)},
            {"type":"LABELS","labels":connection(json!([]),None)},{"type":"MILESTONE","milestone":null},{"type":"ITERATION","iteration":null},
            {"type":"WEIGHT","weight":null},{"type":"HEALTH_STATUS","healthStatus":null},{"type":"PROGRESS","currentValue":0,"startValue":0,"endValue":100},
            {"type":"START_AND_DUE_DATE","startDate":null,"dueDate":null,"isFixed":true},{"type":"COLOR","color":null},
            {"type":"STATUS","status":null},{"type":"HIERARCHY","parent":null,"hasChildren":false}]})
}
struct State {item:Option<Value>,others:Vec<Value>,types:Vec<Value>,requests:Vec<Value>,effects:usize,create:bool,metadata:bool,deny_send:bool,list_duplicate:bool,repeat_cursor:bool,partial_schema:bool,children:Vec<Value>}
struct Fixture {origin:ForgeOrigin,state:Mutex<State>}
fn response(body:Value)->ApiResponse {ApiResponse {status:200,headers:Default::default(),body:ApiBody::Bytes(serde_json::to_vec(&body).unwrap()),validators:Validators::default(),truncation:None}}
impl ForgeRequester for Fixture {
    fn origin(&self)->&ForgeOrigin {&self.origin}
    async fn request(&self,request:ApiRequest,cancel:&CancellationToken)->Result<ApiResponse> {
        if cancel.is_cancelled() {return Err(ForgeError::Cancelled("Fixture cancelled".into()));}
        let mut state=self.state.lock();
        if let Some(key)=request.rest_read_cache_key() {
            let key:Value=serde_json::from_str(&key).unwrap();
            state.requests.push(json!({"rest":key[0]}));
            return Ok(response(match key[0].as_str().unwrap() {
                "projects/17"=>json!({"id":17,"path_with_namespace":PATH,"web_url":format!("https://forge.fixture.invalid/{PATH}"),"namespace":{"id":7,"full_path":"team"}}),
                "groups/7"=>json!({"id":7,"full_path":"team"}),
                other=>panic!("Unexpected REST read {other}"),
            }));
        }
        let body:Value=serde_json::from_slice(request.body().unwrap()).unwrap();
        state.requests.push(body.clone());
        let document=body["query"].as_str().unwrap();
        let variables=&body["variables"];
        if request.is_mutation() {
            if state.deny_send {return Err(ForgeError::PermissionDenied("Fixture permission revoked before send".into()));}
            let input=&variables["input"];
            state.effects+=1;
            if document.contains("workItemDelete(") {
                let old=state.item.take().unwrap();
                return Ok(response(json!({"data":{"workItemDelete":{"clientMutationId":input["clientMutationId"],"errors":[],"namespace":old["namespace"]}}})));
            }
            let create=document.contains("workItemCreate(");
            let mut item=if create {node(901,91,input["namespacePath"].as_str().unwrap())} else {state.item.take().unwrap()};
            if create {item["workItemType"]["id"]=input["workItemTypeId"].clone();}
            for key in ["title","confidential"] {if let Some(value)=input.get(key) {item[key]=value.clone();}}
            if let Some(value)=input["stateEvent"].as_str() {item["state"]=json!(if value=="CLOSE" {"CLOSED"} else {"OPEN"});}
            let related=state.others.clone();
            for widget in item["widgets"].as_array_mut().unwrap() {
                let (key,field)=match widget["type"].as_str().unwrap() {
                    "DESCRIPTION"=>("descriptionWidget",None),"ASSIGNEES"=>("assigneesWidget",Some(("assignees","assigneeIds"))),
                    "LABELS"=>("labelsWidget",None),"MILESTONE"=>("milestoneWidget",Some(("milestone","milestoneId"))),
                    "ITERATION"=>("iterationWidget",Some(("iteration","iterationId"))),"WEIGHT"=>("weightWidget",None),
                    "HEALTH_STATUS"=>("healthStatusWidget",None),"PROGRESS"=>("progressWidget",None),"START_AND_DUE_DATE"=>("startAndDueDateWidget",None),
                    "COLOR"=>("colorWidget",None),"STATUS"=>("statusWidget",None),"HIERARCHY"=>("hierarchyWidget",None),other=>panic!("Unexpected widget {other}"),
                };
                let Some(change)=input.get(key) else {continue;};
                if let Some((field,input_field))=field {
                    widget[field]=if field=="assignees" {connection(json!(change[input_field].as_array().unwrap().iter().map(|id|json!({"id":id})).collect::<Vec<_>>()),None)} else if change[input_field].is_null() {Value::Null} else {json!({"id":change[input_field]})};
                } else if key=="labelsWidget" {
                    let mut ids:Vec<Value>=widget["labels"]["nodes"].as_array().unwrap().iter().map(|v|v["id"].clone()).collect();
                    if create {ids=change["labelIds"].as_array().unwrap().clone();}
                    else {let remove=change["removeLabelIds"].as_array().unwrap();ids.retain(|id|!remove.contains(id));for id in change["addLabelIds"].as_array().unwrap() {if !ids.contains(id) {ids.push(id.clone());}}}
                    widget["labels"]=connection(json!(ids.into_iter().map(|id|json!({"id":id})).collect::<Vec<_>>()),None);
                } else if key=="hierarchyWidget" {
                    widget["parent"]=related.iter().find(|v|v["id"]==change["parentId"]).cloned().unwrap_or(Value::Null);
                    if let Some(ids)=change["childrenIds"].as_array() {state.children=related.iter().filter(|v|ids.contains(&v["id"])).cloned().collect();}
                    widget["hasChildren"]=json!(!state.children.is_empty());
                } else if key=="statusWidget" {widget["status"]=json!({"id":change["status"]});}
                else {for (key,value) in change.as_object().unwrap() {widget[key]=value.clone();}}
            }
            item["updatedAt"]=json!(format!("2026-10-17T12:00:{:02}Z",state.effects));
            item["lockVersion"]=json!(state.effects+2);
            state.item=Some(item.clone());
            let name=if create {"workItemCreate"} else {"workItemUpdate"};
            return Ok(response(json!({"data":{name:{"clientMutationId":input["clientMutationId"],"errors":[],"workItem":item}}})));
        }
        if state.partial_schema {return Ok(response(json!({"errors":[{"message":"field unavailable"}],"data":{"namespace":null}})));}
        let path=variables["path"].as_str().unwrap_or(PATH);
        let after=variables["after"].as_str();
        let offset=after.and_then(|s|s.strip_prefix("page-")).map(|s|s.parse::<usize>().unwrap()).unwrap_or(0);
        let page=|nodes:&[Value]| {
            let end=(offset+PAGE_SIZE).min(nodes.len());
            let next=if end<nodes.len() {Some(if state.repeat_cursor {after.unwrap_or("page-20").to_owned()} else {format!("page-{end}")})} else {None};
            connection(json!(nodes[offset.min(nodes.len())..end].to_vec()),next.as_deref())
        };
        if document.contains("NoliWorkItemTypes(") {return Ok(response(json!({"data":{"namespace":{"fullPath":path,"userPermissions":{"createWorkItem":state.create,"setNewWorkItemMetadata":state.metadata},"workItemTypes":page(&state.types)}}})));}
        if document.contains("NoliWorkItemRelation(") {return Ok(response(json!({"data":{"node":state.others.iter().chain(state.item.iter()).find(|v|v["id"]==variables["id"])}})));}
        if document.contains("NoliWorkItems(") {
            let search=variables["search"].as_str();
            let mut items:Vec<Value>=state.item.iter().chain(state.others.iter()).filter(|v|v["namespace"]["fullPath"]==path && search.is_none_or(|s|v["widgets"].as_array().unwrap().iter().any(|w|w["description"].as_str().is_some_and(|d|d.contains(s))))).cloned().collect();
            if state.list_duplicate && !items.is_empty() {items.push(items[0].clone());}
            return Ok(response(json!({"data":{"namespace":{"fullPath":path,"workItems":page(&items)}}})));
        }
        if document.contains("NoliWorkItemChildren(") {
            let item=state.item.as_ref().unwrap();
            return Ok(response(json!({"data":{"namespace":{"workItem":{"id":item["id"],"widgets":[{"type":"HIERARCHY","children":page(&state.children)}]}}}})));
        }
        assert!(document.contains("NoliWorkItem("),"Unexpected native query {document}");
        Ok(response(json!({"data":{"namespace":{"fullPath":path,"workItem":state.item}}})))
    }
}
fn fixture(path:&str)->(Fixture,ForgeCacheContext,ForgeWorkItemScope) {
    let origin=crate::origins::default_origin(ForgeKind::Gitlab,"https://forge.fixture.invalid").unwrap();
    let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:origin.id.clone(),id:StableRepositoryId::Gitlab {project_id:"17".into()}},account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:origin.revision,ca_policy:None};
    let scope=if path==PATH {ForgeWorkItemScope::Project {project_id:"17".into(),full_path:PATH.into()}} else {ForgeWorkItemScope::Group {group_id:"7".into(),full_path:path.into()}};
    (Fixture {origin,state:Mutex::new(State {item:Some(node(91,7,path)),others:vec![],types:vec![native_type()],requests:vec![],effects:0,create:true,metadata:true,deny_send:false,list_duplicate:false,repeat_cursor:false,partial_schema:false,children:vec![]})},context,scope)
}
fn operation(client:&Fixture,context:&ForgeCacheContext,mutation:ForgeWorkItemMutation)->ForgeMutationIdentity {
    let create=matches!(mutation,ForgeWorkItemMutation::Create {..});
    let target=if create {crate::resources::resource_handle(client.origin(),&context.account,&context.repository.id,ForgeResourceKind::Repository,ForgeResourceId::Gitlab {id:"17".into(),number:None},format!("https://forge.fixture.invalid/{PATH}")).unwrap()}
        else {parse_item(client,context,mutation.scope(),client.state.lock().item.as_ref().unwrap()).unwrap().handle};
    let precondition=if create {ForgeMutationPrecondition::Create} else {ForgeMutationPrecondition::UpdatedAt {value:client.state.lock().item.as_ref().unwrap()["updatedAt"].as_str().unwrap().into()}};
    let payload=ForgeMutationPayload::WorkItem {mutation};
    ForgeMutationIdentity {operation_id:"019a12a0-0000-7000-8000-000000000177".into(),command_id:"fixture-command".into(),subject:ForgeApprovalSubject::Thread {thread_id:"fixture-thread".into()},owner:ForgeMutationOwner::Rpc {session_id:"fixture-session".into()},
        actor:ForgeActingIdentity {origin:context.repository.origin.clone(),account:context.account.clone(),user_id:"19".into(),login:"actor".into(),authorization_generation:context.authorization_generation,binding_generation:context.binding_generation},
        context:context.clone(),target,payload_digest:mutations::payload_digest(&payload).unwrap(),payload,precondition}
}
fn update(scope:&ForgeWorkItemScope,widgets:Vec<ForgeWorkItemWidgetInput>)->ForgeWorkItemMutation {ForgeWorkItemMutation::Update {scope:scope.clone(),fields:ForgeWorkItemFields {title:Some("After".into()),widgets,..Default::default()}}}
#[tokio::test]
async fn work_items_native_project_and_group_crud_and_typed_widgets() {
    for path in [PATH,"team"] {
        let (client,context,scope)=fixture(path);
        let cancel=CancellationToken::new();
        let ForgeWorkItemsData::Types {types,creation_target,..}=read(&client,&context,&ForgeWorkItemsRead::Types {scope:scope.clone(),after:None},&cancel).await.unwrap() else {panic!("typed types");};
        assert_eq!(types[0].name,"Task");assert_eq!(creation_target.kind,ForgeResourceKind::Repository);
        let widgets=vec![ForgeWorkItemWidgetInput::Description {description:"Typed description".into()},ForgeWorkItemWidgetInput::Assignees {ids:vec!["gid://gitlab/User/19".into()]},
            ForgeWorkItemWidgetInput::Labels {add:vec!["gid://gitlab/Label/4".into()],remove:vec![]},ForgeWorkItemWidgetInput::Milestone {id:Some("gid://gitlab/Milestone/8".into())},
            ForgeWorkItemWidgetInput::Iteration {id:Some("gid://gitlab/Iteration/9".into())},ForgeWorkItemWidgetInput::Weight {weight:Some(5)},ForgeWorkItemWidgetInput::HealthStatus {health_status:Some(ForgeWorkItemHealth::AtRisk)},
            ForgeWorkItemWidgetInput::StartAndDueDate {start_date:Some("2026-10-17".into()),due_date:Some("2026-10-20".into()),is_fixed:true},ForgeWorkItemWidgetInput::Color {color:"#aabbcc".into()},
            ForgeWorkItemWidgetInput::Status {id:"gid://gitlab/WorkItems::Statuses::SystemDefined::Status/1".into()}];
        let create=operation(&client,&context,ForgeWorkItemMutation::Create {scope:scope.clone(),type_id:types[0].id.clone(),title:"Created".into(),fields:ForgeWorkItemFields {widgets,..Default::default()}});
        let prepared=mutations::prepare(&client,&create,&cancel).await.unwrap();
        assert_eq!(client.state.lock().effects,0,"Preparation is read-only");
        mutations::dispatch(&client,prepared,&cancel).await.unwrap();
        let Reconciliation::Acknowledged(ForgeMutationEvidence::WorkItem {evidence})=mutations::reconcile(&client,&create,&cancel).await.unwrap() else {panic!("Creation not reconciled");};
        let ForgeMutationPayload::WorkItem {mutation}= &create.payload else {panic!("typed payload");};
        assert!(evidence.matches(mutation,&create));
        let op=operation(&client,&context,update(&scope,vec![ForgeWorkItemWidgetInput::Progress {current_value:35,start_value:None,end_value:Some(100)},ForgeWorkItemWidgetInput::Milestone {id:None}]));
        mutations::dispatch(&client,mutations::prepare(&client,&op,&cancel).await.unwrap(),&cancel).await.unwrap();
        assert!(matches!(mutations::reconcile(&client,&op,&cancel).await.unwrap(),Reconciliation::Acknowledged(_)));
        let current=client.state.lock().item.as_ref().unwrap()["iid"].as_str().unwrap().to_owned();
        assert!(matches!(read(&client,&context,&ForgeWorkItemsRead::Read {scope:scope.clone(),iid:current},&cancel).await.unwrap(),ForgeWorkItemsData::Item {..}));
        let delete=operation(&client,&context,ForgeWorkItemMutation::Delete {scope:scope.clone(),confirmed:true});
        assert_eq!(ForgeWriteClass::of(&delete.payload).tier(),ForgeApprovalTier::Destructive);
        let response=client.request(mutations::prepare(&client,&delete,&cancel).await.unwrap().into_request(),&cancel).await.unwrap();
        let evidence=acknowledge(&delete,&response).unwrap().unwrap();
        let ForgeMutationEvidence::WorkItem {evidence}=evidence else {panic!("typed receipt");};
        let ForgeMutationPayload::WorkItem {mutation}= &delete.payload else {panic!("typed mutation");};
        assert!(evidence.matches(mutation,&delete));
        assert!(matches!(mutations::reconcile(&client,&delete,&cancel).await.unwrap(),Reconciliation::Unknown(_)),"Absence never replays deletion");
        assert_eq!(client.state.lock().effects,3);
    }
}
#[tokio::test]
async fn work_items_permissions_conflicts_and_unsupported_fields_never_send() {
    let (client,context,scope)=fixture(PATH);let cancel=CancellationToken::new();
    let op=operation(&client,&context,update(&scope,vec![]));
    client.state.lock().item.as_mut().unwrap()["updatedAt"]=json!("changed");
    assert!(matches!(mutations::prepare(&client,&op,&cancel).await,Err(ForgeError::Conflict(_))));
    client.state.lock().item.as_mut().unwrap()["updatedAt"]=json!(UPDATED);
    client.state.lock().item.as_mut().unwrap()["userPermissions"]["updateWorkItem"]=json!(false);
    assert!(matches!(mutations::prepare(&client,&op,&cancel).await,Err(ForgeError::PermissionDenied(_))));
    client.state.lock().item.as_mut().unwrap()["userPermissions"]["updateWorkItem"]=json!(true);
    let status=operation(&client,&context,update(&scope,vec![ForgeWorkItemWidgetInput::Status {id:"gid://gitlab/WorkItems::Statuses::SystemDefined::Status/99".into()}]));
    assert!(matches!(mutations::prepare(&client,&status,&cancel).await,Err(ForgeError::Unsupported(_))));
    client.state.lock().item.as_mut().unwrap()["workItemType"]["widgetDefinitions"].as_array_mut().unwrap().retain(|w|w["type"]!="WEIGHT");
    let weight=operation(&client,&context,update(&scope,vec![ForgeWorkItemWidgetInput::Weight {weight:Some(3)}]));
    assert!(matches!(mutations::prepare(&client,&weight,&cancel).await,Err(ForgeError::Unsupported(_))));
    let delete=operation(&client,&context,ForgeWorkItemMutation::Delete {scope:scope.clone(),confirmed:false});
    assert!(matches!(mutations::prepare(&client,&delete,&cancel).await,Err(ForgeError::Input(_))));
    let prepared=mutations::prepare(&client,&op,&cancel).await.unwrap();client.state.lock().deny_send=true;
    assert!(matches!(mutations::dispatch(&client,prepared,&cancel).await,Err(ForgeError::PermissionDenied(_))));
    assert_eq!(client.state.lock().effects,0);
    client.state.lock().partial_schema=true;
    assert!(matches!(read(&client,&context,&ForgeWorkItemsRead::Read {scope,iid:"7".into()},&cancel).await,Err(ForgeError::Unsupported(_))));
}
#[tokio::test]
async fn work_items_cursor_pages_duplicate_rejection_and_no_background_polling() {
    let (client,context,scope)=fixture("team");let cancel=CancellationToken::new();
    client.state.lock().others=(100..125).map(|id|node(id,id,"team")).collect();
    let intent=|after|ForgeWorkItemsRead::List {scope:scope.clone(),after,search:None,type_ids:vec![]};
    let ForgeWorkItemsData::List {items,next}=read(&client,&context,&intent(None),&cancel).await.unwrap() else {panic!("typed list");};
    assert_eq!(items.len(),20);assert_eq!(next.as_deref(),Some("page-20"));
    let before=client.state.lock().requests.len();
    let ForgeWorkItemsData::List {items,next}=read(&client,&context,&intent(next),&cancel).await.unwrap() else {panic!("typed next list");};
    assert_eq!(items.len(),6);assert!(next.is_none());assert_eq!(client.state.lock().requests.len()-before,3,"One project, one group, one requested GraphQL page");
    let body=client.state.lock().requests.last().cloned().unwrap();
    assert!(body["query"].as_str().unwrap().contains("excludeProjects:true"));assert_eq!(body["variables"]["after"],"page-20");
    let idle_requests=client.state.lock().requests.len();
    tokio::task::yield_now().await;
    assert_eq!(client.state.lock().requests.len(),idle_requests,"Completed reads schedule no background poll");
    client.state.lock().others=(100..145).map(|id|node(id,id,"team")).collect();
    client.state.lock().repeat_cursor=true;
    assert!(read(&client,&context,&intent(Some("page-20".into())),&cancel).await.is_err());
    client.state.lock().repeat_cursor=false;
    client.state.lock().others.clear();client.state.lock().list_duplicate=true;
    assert!(read(&client,&context,&intent(None),&cancel).await.is_err());
    assert_eq!(client.state.lock().effects,0);
}
#[tokio::test]
async fn work_items_group_project_hierarchy_and_type_constraints() {
    let (client,context,scope)=fixture("team");let cancel=CancellationToken::new();
    client.state.lock().others=vec![node(180,18,PATH)];
    let op=operation(&client,&context,update(&scope,vec![ForgeWorkItemWidgetInput::Hierarchy {parent:None,children:vec!["gid://gitlab/WorkItem/180".into()]}]));
    mutations::dispatch(&client,mutations::prepare(&client,&op,&cancel).await.unwrap(),&cancel).await.unwrap();
    assert!(matches!(mutations::reconcile(&client,&op,&cancel).await.unwrap(),Reconciliation::Acknowledged(_)));
    let ForgeWorkItemsData::Children {items,..}=read(&client,&context,&ForgeWorkItemsRead::Children {scope:scope.clone(),iid:"7".into(),after:None},&cancel).await.unwrap() else {panic!("children");};
    assert_eq!(items[0].namespace_path,PATH);
    client.state.lock().others[0]["userPermissions"]["adminParentLink"]=json!(false);
    let op=operation(&client,&context,update(&scope,vec![ForgeWorkItemWidgetInput::Hierarchy {parent:None,children:vec!["gid://gitlab/WorkItem/180".into()]}]));
    assert!(matches!(mutations::prepare(&client,&op,&cancel).await,Err(ForgeError::PermissionDenied(_))));
    client.state.lock().others[0]["userPermissions"]["adminParentLink"]=json!(true);
    client.state.lock().others[0]["workItemType"]["id"]=json!("gid://gitlab/WorkItems::Type/99");
    assert!(matches!(mutations::prepare(&client,&op,&cancel).await,Err(ForgeError::Unsupported(_))));
    assert_eq!(client.state.lock().effects,1);
}
#[tokio::test]
async fn work_items_lost_creation_receipt_reconciles_exact_author_marker_and_duplicates() {
    let (client,context,scope)=fixture(PATH);let cancel=CancellationToken::new();
    let op=operation(&client,&context,ForgeWorkItemMutation::Create {scope:scope.clone(),type_id:"gid://gitlab/WorkItems::Type/1".into(),title:"Created".into(),fields:ForgeWorkItemFields::default()});
    assert!(matches!(mutations::reconcile(&client,&op,&cancel).await.unwrap(),Reconciliation::Unknown(_)));
    mutations::dispatch(&client,mutations::prepare(&client,&op,&cancel).await.unwrap(),&cancel).await.unwrap();
    assert!(matches!(mutations::reconcile(&client,&op,&cancel).await.unwrap(),Reconciliation::Acknowledged(_)));
    let mut duplicate=client.state.lock().item.clone().unwrap();duplicate["id"]=json!("gid://gitlab/WorkItem/902");duplicate["iid"]=json!("92");
    client.state.lock().others.push(duplicate);
    assert!(matches!(mutations::reconcile(&client,&op,&cancel).await.unwrap(),Reconciliation::Conflict(_)));
    client.state.lock().others.clear();client.state.lock().item.as_mut().unwrap()["author"]["id"]=json!("gid://gitlab/User/20");
    assert!(matches!(mutations::reconcile(&client,&op,&cancel).await.unwrap(),Reconciliation::Conflict(_)));
    assert_eq!(client.state.lock().effects,1,"Reconciliation never replays a write");
}
#[test]
fn work_items_schema_rejects_generic_fields_and_bounds_native_inputs() {
    let scope=ForgeWorkItemScope::Project {project_id:"17".into(),full_path:PATH.into()};
    assert!(serde_json::from_value::<ForgeWorkItemMutation>(json!({"action":"update","scope":scope,"fields":{"arbitrary":"issue fallback"}})).is_err());
    for widgets in [vec![ForgeWorkItemWidgetInput::Weight {weight:Some(u32::MAX)}],vec![ForgeWorkItemWidgetInput::StartAndDueDate {start_date:Some("2026-02-30".into()),due_date:None,is_fixed:true}],
        vec![ForgeWorkItemWidgetInput::Assignees {ids:vec!["gid://gitlab/User/19".into(),"gid://gitlab/User/19".into()]}]] {assert!(update(&scope,widgets).validate().is_err());}
    assert_eq!(serde_json::to_value(ForgeWorkItemHealth::AtRisk).unwrap(),"atRisk");
}

#[tokio::test]
async fn work_items_type_pagination_permissions_and_github_are_explicit() {
    let (mut client,context,scope)=fixture("team");
    let cancel=CancellationToken::new();
    client.state.lock().types=(1..=22).map(|id| {let mut value=native_type();value["id"]=json!(format!("gid://gitlab/WorkItems::Type/{id}"));value}).collect();
    let ForgeWorkItemsData::Types {types,next,can_create,can_set_metadata,..}=read(&client,&context,&ForgeWorkItemsRead::Types {scope:scope.clone(),after:None},&cancel).await.unwrap() else {panic!("typed type page");};
    assert!(can_create&&can_set_metadata);assert_eq!(types.len(),20);assert_eq!(next.as_deref(),Some("page-20"));
    let create=operation(&client,&context,ForgeWorkItemMutation::Create {scope:scope.clone(),type_id:"gid://gitlab/WorkItems::Type/22".into(),title:"Second-page type".into(),fields:ForgeWorkItemFields::default()});
    let prepared=mutations::prepare(&client,&create,&cancel).await.unwrap();
    assert_eq!(client.state.lock().effects,0);
    mutations::dispatch(&client,prepared,&cancel).await.unwrap();
    client.state.lock().types[21]["canUserCreateItems"]=json!(false);
    assert!(matches!(mutations::prepare(&client,&create,&cancel).await,Err(ForgeError::PermissionDenied(_))));
    let before=client.state.lock().requests.len();
    client.origin.provider=ForgeKind::Github;
    assert!(matches!(read(&client,&context,&ForgeWorkItemsRead::Types {scope,after:None},&cancel).await,Err(ForgeError::Unsupported(_))));
    assert_eq!(client.state.lock().requests.len(),before,"No generic GitHub issue fallback");
}

#[test]
fn work_items_native_ascii_storage_does_not_strip_unicode_spaces() {
    assert!(work_item_title_matches("Stored title"," \tStored title\r\n"));
    assert!(!work_item_title_matches("Stored title","\u{a0}Stored title\u{a0}"));
    let (client,context,scope)=fixture(PATH);
    let edit=operation(&client,&context,update(&scope,vec![ForgeWorkItemWidgetInput::Description {description:"  Leading markdown\r\n\t".into()}]));
    let mut native=client.state.lock().item.clone().unwrap();
    native["title"]=json!("After");native["widgets"][0]["description"]=json!("  Leading markdown");
    let observed=parse_item(&client,&context,&scope,&native).unwrap();
    let ForgeMutationPayload::WorkItem {mutation:ForgeWorkItemMutation::Update {fields,..}}=&edit.payload else {panic!("typed update");};
    assert!(work_item_fields_match(&observed,fields,false,&edit));
}
