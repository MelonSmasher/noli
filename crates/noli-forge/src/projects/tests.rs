use super::*;

#[test]
fn collection_documents_parse_on_the_default_test_stack() {
    for fields in [true, false] {
        let document = collection_document(fields);
        let parsed = graphql_parser::parse_query::<&str>(&document).unwrap();
        assert!(parsed.definitions.iter().any(|definition| matches!(definition,
            graphql_parser::query::Definition::Fragment(fragment) if fragment.name == "NoliProjectCollectionNode"
        )), "collection selections must not be inlined beneath the connection's nodes");
        ApiRequest::graphql_query(&document, json!({"id":"PVT_1","after":null}), 20).unwrap();
    }
}

fn owner_fixture() -> ForgeProjectOwner {ForgeProjectOwner {id:"O_1".into(),login:"team".into(),kind:ForgeProjectOwnerKind::Organization}}
fn project_fixture() -> ForgeProjectSnapshot {ForgeProjectSnapshot {id:"PVT_1".into(),number:"1".into(),owner:owner_fixture(),settings:ForgeProjectSettings {title:"Roadmap".into(),description:String::new(),readme:String::new(),public:false,closed:false,template:false},updated_at:"2026-10-17T10:00:00Z".into(),can_update:true,repositories:vec!["R_17".into()],teams:Vec::new()}}
fn board_fixture() -> ForgeIssueBoardSnapshot {ForgeIssueBoardSnapshot {id:"9".into(),settings:ForgeIssueBoardSettings {name:"Delivery".into(),scope:ForgeGitlabBoardScope {labels:Vec::new(),milestone_id:None,assignee_id:None,iteration_id:None,weight:None},hide_backlog_list:false,hide_closed_list:false}}}
fn draft_fixture() -> ForgeProjectItemSnapshot {ForgeProjectItemSnapshot {id:"PVTI_1".into(),project_id:"PVT_1".into(),updated_at:"2026-10-17T10:00:00Z".into(),archived:false,content:ForgeProjectItemContent::Draft {id:"DI_1".into(),title:"Draft".into(),body:"Body".into()},fields:Vec::new(),native_fields:Vec::new()}}
#[test]
fn fields_keep_native_types_and_single_select_options() {
    let native = field(&json!({"__typename":"ProjectV2Field","id":"F_1","name":"Title","dataType":"TITLE","updatedAt":"2026-10-17T10:00:00Z"})).unwrap();
    assert!(matches!(native,ForgeProjectLifecycleField::Native {data_type,..} if data_type == "TITLE"));
    let select = field(&json!({"__typename":"ProjectV2SingleSelectField","id":"F_2","name":"State","updatedAt":"2026-10-17T10:00:00Z","options":[{"id":"opt_1","name":"Ready"},{"id":"opt_2","name":"Done"}]})).unwrap();
    assert!(matches!(select.custom().unwrap().kind,ForgeProjectFieldKind::SingleSelect {ref options} if options.len() == 2 && options[1].name == "Done"));
    let invalid = ForgeProjectMutation::FieldCreate {project:project_fixture(),name:"State".into(),kind:ForgeProjectNewFieldKind::SingleSelect {options:vec!["Ready".into(),"Ready".into()]}};
    assert!(validate(&invalid).is_err());
}
#[test]
fn project_items_keep_cross_repository_and_redacted_native_ids() {
    let base = json!({"id":"PVTI_1","project":{"id":"PVT_1"},"updatedAt":"2026-10-17T10:00:00Z","isArchived":false,"fieldValues":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}},"content":{"__typename":"Issue","id":"I_1","title":"Other repository task","repository":{"id":"R_other"}}});
    assert!(matches!(item(&base).unwrap().content,ForgeProjectItemContent::Task {repository_id,..} if repository_id == "R_other"));
    let mut redacted = base; redacted["content"] = Value::Null;
    assert!(matches!(item(&redacted).unwrap().content,ForgeProjectItemContent::Redacted));
}
#[test]
fn list_semantics_reject_ambiguous_native_selectors_and_preserve_limits() {
    assert!(list(&json!({"id":3,"label":{"id":4},"milestone":{"id":5},"position":1})).is_err());
    let iteration = list(&json!({"id":3,"iteration":{"id":8},"position":1,"max_issue_count":4,"max_issue_weight":10,"limit_metric":"issue_weights"})).unwrap().unwrap();
    assert_eq!(iteration.kind,ForgeIssueBoardListKind::Iteration("8".into()));
    let mut settings = iteration.settings.clone(); settings.position = 2;
    assert!(ForgeProjectMutation::ListEdit {board:board_fixture(),expected:iteration.clone(),settings:settings.clone()}.validate().is_ok());
    assert_eq!(list_body(&settings),json!({"position":2}));
    settings.max_issue_count = 9;
    assert!(ForgeProjectMutation::ListEdit {board:board_fixture(),expected:iteration,settings}.validate().is_err());
}
#[test]
fn create_and_edit_never_ignore_unsupported_board_settings() {
    let mut settings = board_fixture().settings;
    settings.hide_closed_list = true;
    assert!(ForgeProjectMutation::BoardCreate {settings:settings.clone()}.validate().is_err());
    assert!(ForgeProjectMutation::BoardEdit {expected:board_fixture(),settings:settings.clone()}.validate().is_ok());
    settings.scope.iteration_id = Some("81".into());
    assert!(ForgeProjectMutation::BoardEdit {expected:board_fixture(),settings}.validate().is_err());
}
#[test]
fn template_is_one_dedicated_organization_operation() {
    let expected = project_fixture(); let mut settings = expected.settings.clone(); settings.template = true;
    assert!(ForgeProjectMutation::Edit {expected:expected.clone(),settings}.validate().is_err());
    assert!(ForgeProjectMutation::Template {expected:expected.clone(),template:true}.validate().is_ok());
    let mut personal = expected; personal.owner.kind = ForgeProjectOwnerKind::User;
    assert!(ForgeProjectMutation::Template {expected:personal,template:true}.validate().is_err());
}
#[test]
fn draft_edits_bind_item_content_identity_and_archive_state() {
    let expected = draft_fixture(); let op = ForgeProjectMutation::ItemEdit {project:project_fixture(),expected:expected.clone(),title:"Changed".into(),body:"New body".into()};
    let mut snapshot = expected; snapshot.content = ForgeProjectItemContent::Draft {id:"DI_1".into(),title:"Changed".into(),body:"New body".into()};
    assert!(ForgeProjectEvidence::Item {snapshot:snapshot.clone()}.matches(&op));
    snapshot.content = ForgeProjectItemContent::Draft {id:"DI_other".into(),title:"Changed".into(),body:"New body".into()};
    assert!(!ForgeProjectEvidence::Item {snapshot}.matches(&op));
}
#[test]
fn repository_and_team_receipts_bind_exact_link_targets() {
    let expected = project_fixture(); let op = ForgeProjectMutation::RepositoryLink {expected:expected.clone(),repository_id:"R_new".into(),linked:true};
    let mut snapshot = expected.clone(); snapshot.repositories.push("R_wrong".into());
    assert!(!ForgeProjectEvidence::Project {snapshot:snapshot.clone()}.matches(&op));
    snapshot.repositories = vec!["R_17".into(),"R_new".into()];
    assert!(ForgeProjectEvidence::Project {snapshot}.matches(&op));
    let team = ForgeProjectTeam {id:"T_1".into(),database_id:"2".into(),organization:owner_fixture(),slug:"developers".into()};
    let mut wrong = team.clone(); wrong.organization.id = "O_other".into();
    assert!(ForgeProjectMutation::TeamLink {expected:expected.clone(),team:wrong,linked:true}.validate().is_err());
    let op = ForgeProjectMutation::TeamLink {expected:expected.clone(),team,linked:true};
    let mut snapshot = expected; snapshot.teams.push("T_other".into());
    assert!(!ForgeProjectEvidence::Project {snapshot}.matches(&op));
}
#[test]
fn copy_receipts_compare_native_field_semantics_not_reallocated_ids() {
    let a = ForgeProjectLifecycleField::Custom {field:ForgeProjectField {id:"F_source".into(),name:"State".into(),kind:ForgeProjectFieldKind::SingleSelect {options:vec![ForgeBoardOption {id:"old".into(),name:"Ready".into()}]}},updated_at:"2026-10-17T10:00:00Z".into()};
    let mut b = a.clone(); if let ForgeProjectLifecycleField::Custom {field,..} = &mut b {field.id = "F_copy".into(); if let ForgeProjectFieldKind::SingleSelect {options} = &mut field.kind {options[0].id = "new".into();}}
    assert!(copied_project_fields_match(&[a.clone()],&[b.clone()]));
    if let ForgeProjectLifecycleField::Custom {field,..} = &mut b {field.name = "Unrelated".into();}
    assert!(!copied_project_fields_match(&[a],&[b]));
    assert!(copied_project_items_match(&[draft_fixture()],&[],false));
    assert!(!copied_project_items_match(&[draft_fixture()],&[],true));
}
#[test]
fn precondition_comparison_and_absence_fail_closed() {
    let original = project_fixture(); let mut changed = original.clone(); changed.updated_at = "2026-10-17T10:01:00Z".into();
    assert!(matches!(exact(same_project_snapshot(&changed,&original)),Err(ForgeError::Conflict(_))));
    assert!(absent(true).is_err());
    assert!(complete(&json!({"pageInfo":{"hasNextPage":true,"endCursor":"next"}})).is_err());
    assert!(complete(&json!({"pageInfo":{"hasNextPage":false,"endCursor":null}})).is_ok());
}
#[test]
fn every_removal_is_classified_destructive() {
    let project = project_fixture(); let board = board_fixture();
    let list = ForgeIssueBoardListSnapshot {id:"1".into(),kind:ForgeIssueBoardListKind::Label("2".into()),settings:ForgeIssueBoardListSettings {position:0,limit_metric:None,max_issue_count:0,max_issue_weight:0}};
    for op in [ForgeProjectMutation::Delete {expected:project.clone()},ForgeProjectMutation::FieldDelete {project:project.clone(),expected:ForgeProjectLifecycleField::Custom {field:ForgeProjectField {id:"F_1".into(),name:"Text".into(),kind:ForgeProjectFieldKind::Text},updated_at:"2026-10-17T10:00:00Z".into()}},ForgeProjectMutation::ItemDelete {project,expected:draft_fixture()},ForgeProjectMutation::BoardDelete {expected:board.clone()},ForgeProjectMutation::ListDelete {board,expected:list}] {assert!(op.is_destructive());}
}

#[test]
fn item_values_keep_custom_and_native_values_and_reject_partial_connections() {
    let connection = json!({"nodes":[{"__typename":"ProjectV2ItemFieldTextValue","field":{"id":"F_text"},"text":"Retained"},{"__typename":"ProjectV2ItemFieldLabelValue","field":{"id":"F_labels"},"labels":{"nodes":[{"id":"L_1","name":"Ready"}],"pageInfo":{"hasNextPage":false,"endCursor":null}}}],"pageInfo":{"hasNextPage":false,"endCursor":null}});
    let (fields,native) = item_values(&connection).unwrap();
    assert_eq!(fields[0].value,ForgeProjectValue::Text("Retained".into())); assert_eq!(native[0].kind,ForgeProjectNativeFieldKind::Labels); assert_eq!(native[0].nodes[0].id,"L_1");
    let mut partial = connection.clone(); partial["pageInfo"] = json!({"hasNextPage":true,"endCursor":"more"}); assert!(item_values(&partial).is_err());
    let mut nested = connection; nested["nodes"][1]["labels"]["pageInfo"] = json!({"hasNextPage":true,"endCursor":"more"}); assert!(item_values(&nested).is_err());
}
#[test]
fn copied_draft_field_values_bind_option_names_across_new_native_ids() {
    let field = |id:&str,option:&str| ForgeProjectLifecycleField::Custom {field:ForgeProjectField {id:id.into(),name:"State".into(),kind:ForgeProjectFieldKind::SingleSelect {options:vec![ForgeBoardOption {id:option.into(),name:"Ready".into()}]}},updated_at:"2026-10-17T10:00:00Z".into()};
    let mut source = draft_fixture(); source.fields.push(ForgeProjectFieldValue {field_id:"F_old".into(),value:ForgeProjectValue::SingleSelect("old_ready".into())});
    let mut target = source.clone(); target.fields[0] = ForgeProjectFieldValue {field_id:"F_new".into(),value:ForgeProjectValue::SingleSelect("new_ready".into())};
    assert!(copied_project_item_values_match(&[source.clone()],&[target.clone()],true,&[field("F_old","old_ready")],&[field("F_new","new_ready")]));
    target.fields[0].value = ForgeProjectValue::SingleSelect("wrong".into());
    assert!(!copied_project_item_values_match(&[source],&[target],true,&[field("F_old","old_ready")],&[field("F_new","new_ready")]));
}

#[test]
fn scope_clearing_is_explicit_and_never_creates_none_milestone_filters() {
    let mut expected = board_fixture().settings; expected.scope.milestone_id = Some("21".into()); expected.scope.weight = Some(4);
    let settings = board_fixture().settings;
    assert_eq!(board_body(&expected,&settings),json!({"milestone_id":null,"weight":null}));
    let unchanged = board_body(&settings,&settings); assert!(unchanged.as_object().unwrap().is_empty());
    let native = board(&json!({"id":9,"name":"Delivery","project":{"id":17},"labels":[],"milestone":{"id":0},"assignee":null,"iteration":{"id":-2},"weight":-1,"hide_backlog_list":false,"hide_closed_list":false}),"17").unwrap();
    assert_eq!(native.settings.scope.milestone_id.as_deref(),Some("0")); assert_eq!(native.settings.scope.iteration_id.as_deref(),Some("-2")); assert_eq!(native.settings.scope.weight,None);
}

fn lifecycle_field_fixture(id: &str, kind: ForgeProjectFieldKind) -> ForgeProjectLifecycleField {ForgeProjectLifecycleField::Custom {field:ForgeProjectField {id:id.into(),name:id.into(),kind},updated_at:"2026-10-17T10:00:00Z".into()}}

#[test]
fn item_fields_validate_types_dates_numbers_options_and_clear_semantics() {
    let cases = [
        (ForgeProjectFieldKind::Text,ForgeProjectValue::Text("".into()),ForgeProjectValue::Text("bad\0text".into())),
        (ForgeProjectFieldKind::Number,ForgeProjectValue::Number("1e3".into()),ForgeProjectValue::Number("NaN".into())),
        (ForgeProjectFieldKind::Date,ForgeProjectValue::Date("2028-02-29".into()),ForgeProjectValue::Date("2026-02-29".into())),
        (ForgeProjectFieldKind::SingleSelect {options:vec![ForgeBoardOption {id:"ready".into(),name:"Ready".into()}]},ForgeProjectValue::SingleSelect("ready".into()),ForgeProjectValue::SingleSelect("foreign".into())),
        (ForgeProjectFieldKind::Iteration {iterations:vec![ForgeBoardOption {id:"sprint".into(),name:"Sprint".into()}]},ForgeProjectValue::Iteration("sprint".into()),ForgeProjectValue::Iteration("foreign".into())),
    ];
    for (kind,value,invalid) in cases {
        let field = lifecycle_field_fixture("F_custom",kind); let expected = draft_fixture();
        let operation = ForgeProjectMutation::ItemField {project:project_fixture(),expected:expected.clone(),field:field.clone(),value:Some(value.clone())}; assert!(operation.validate().is_ok());
        assert!(!valid_project_item_field_value(&field,Some(&invalid)));
        let mut snapshot = expected; snapshot.fields.push(ForgeProjectFieldValue {field_id:field.id().into(),value});
        assert!(ForgeProjectEvidence::Item {snapshot:snapshot.clone()}.matches(&operation));
        assert!(ForgeProjectMutation::ItemField {project:project_fixture(),expected:snapshot.clone(),field:field.clone(),value:None}.validate().is_ok());
        let unchanged = ForgeProjectMutation::ItemField {project:project_fixture(),expected:snapshot,field:field.clone(),value:match operation {ForgeProjectMutation::ItemField {value,..}=>value,_=>unreachable!()}}; assert!(unchanged.validate().is_err());
        assert!(ForgeProjectMutation::ItemField {project:project_fixture(),expected:draft_fixture(),field,value:None}.validate().is_err());
    }
    let native = ForgeProjectLifecycleField::Native {id:"F_title".into(),name:"Title".into(),data_type:"TITLE".into(),updated_at:"2026-10-17T10:00:00Z".into()}; assert!(!valid_project_item_field_value(&native,None));
    let number = lifecycle_field_fixture("F_number",ForgeProjectFieldKind::Number);
    for invalid in ["+1","inf","1e500"] {assert!(!valid_project_item_field_value(&number,Some(&ForgeProjectValue::Number(invalid.into()))));}
    assert!(!valid_project_item_field_value(&number,Some(&ForgeProjectValue::Text("1".into()))));
}

#[test]
fn item_field_evidence_accepts_only_the_selected_change() {
    let field = lifecycle_field_fixture("F_text",ForgeProjectFieldKind::Text); let mut expected = draft_fixture();
    expected.fields.push(ForgeProjectFieldValue {field_id:"F_other".into(),value:ForgeProjectValue::Text("Stable".into())});
    expected.native_fields.push(ForgeProjectNativeFieldValue {field_id:"F_users".into(),kind:ForgeProjectNativeFieldKind::Users,nodes:vec![ForgeProjectNativeFieldNode {id:"U_19".into(),name:"actor".into()}]});
    let operation = ForgeProjectMutation::ItemField {project:project_fixture(),expected:expected.clone(),field:field.clone(),value:Some(ForgeProjectValue::Text("Changed".into()))};
    let mut snapshot = expected.clone(); snapshot.updated_at = "2026-10-17T11:00:00Z".into(); snapshot.fields.push(ForgeProjectFieldValue {field_id:field.id().into(),value:ForgeProjectValue::Text("Changed".into())});
    assert!(ForgeProjectEvidence::Item {snapshot:snapshot.clone()}.matches(&operation));
    let mut other = snapshot.clone(); other.fields[0].value = ForgeProjectValue::Text("Unexpected".into()); assert!(!ForgeProjectEvidence::Item {snapshot:other}.matches(&operation));
    let mut other = snapshot.clone(); other.native_fields[0].nodes.clear(); assert!(!ForgeProjectEvidence::Item {snapshot:other}.matches(&operation));
    let mut other = snapshot.clone(); other.archived = true; assert!(!ForgeProjectEvidence::Item {snapshot:other}.matches(&operation));
    let mut other = snapshot.clone(); other.content = ForgeProjectItemContent::Redacted; assert!(!ForgeProjectEvidence::Item {snapshot:other}.matches(&operation));
    let clear = ForgeProjectMutation::ItemField {project:project_fixture(),expected:snapshot.clone(),field,value:None}; assert!(!ForgeProjectEvidence::Item {snapshot}.matches(&clear)); assert!(ForgeProjectEvidence::Item {snapshot:expected}.matches(&clear));
}

#[test]
fn numeric_item_field_receipts_allow_native_spelling_without_rounding_other_integers() {
    let field = lifecycle_field_fixture("F_number",ForgeProjectFieldKind::Number); let expected = draft_fixture();
    let operation = ForgeProjectMutation::ItemField {project:project_fixture(),expected:expected.clone(),field:field.clone(),value:Some(ForgeProjectValue::Number("1e3".into()))};
    let mut snapshot = expected.clone(); snapshot.fields.push(ForgeProjectFieldValue {field_id:"F_number".into(),value:ForgeProjectValue::Number("1000.0".into())});
    assert!(ForgeProjectEvidence::Item {snapshot}.matches(&operation));
    let operation = ForgeProjectMutation::ItemField {project:project_fixture(),expected:expected.clone(),field,value:Some(ForgeProjectValue::Number("9007199254740993".into()))};
    let mut snapshot = expected; snapshot.fields.push(ForgeProjectFieldValue {field_id:"F_number".into(),value:ForgeProjectValue::Number("9007199254740992".into())});
    assert!(!ForgeProjectEvidence::Item {snapshot}.matches(&operation));
}
