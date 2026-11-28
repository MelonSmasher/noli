//! Snapshot the model-facing definitions separately from the UI command protocol.
use std::path::PathBuf;
#[test]
fn native_forge_tool_schemas_are_current() {
    for (file,schema) in [
        ("noli-forge-read-tool.schema.json",noli_ui_api::ForgeReadToolRequest::model_parameters().unwrap()),
        ("noli-forge-write-tool.schema.json",noli_ui_api::ForgeWriteToolProposal::model_parameters().unwrap()),
        ("noli-forge-watch-tool.schema.json",noli_ui_api::ForgeWatchToolRequest::model_parameters().unwrap()),
    ] {
        let path=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../protocol").join(file);
        let generated=format!("{}\n",serde_json::to_string_pretty(&schema).unwrap());
        if std::env::var_os("NOLI_UPDATE_SCHEMAS").is_some() {std::fs::write(path,&generated).unwrap();}
        else {assert_eq!(std::fs::read_to_string(path).unwrap_or_default(),generated,"Native forge tool schema is stale; regenerate with NOLI_UPDATE_SCHEMAS=1");}
    }
}
#[test]
fn repository_reads_are_closed_typed_requests_not_urls_or_mutations() {
    let request=serde_json::json!({"action":"read","read":{"resource":"repository_content","request":{"read":{"action":"file","commit_sha":"1111111111111111111111111111111111111111","path":"SKILL.md"},"offline":false}}});
    assert!(serde_json::from_value::<noli_ui_api::ForgeReadToolRequest>(request.clone()).is_ok());
    for field in ["account","owner","origin","url","session","repository"] {
        let mut forged=request.clone();forged["read"]["request"][field]=serde_json::json!("foreign");
        assert!(serde_json::from_value::<noli_ui_api::ForgeReadToolRequest>(forged).is_err());
    }
    let mut forged=request;forged["read"]["request"]["read"]=serde_json::json!({"action":"delete","confirmed":true});
    assert!(serde_json::from_value::<noli_ui_api::ForgeReadToolRequest>(forged).is_err());
}

#[test]
fn gitlab_issue_filters_accept_native_ordering_and_report_the_field() {
    use noli_ui_api::ForgeIssueQuery;
    let query = |state: &str, order_by: &str, sort: &str| ForgeIssueQuery::Gitlab {
        search: String::new(), state: state.into(), labels: vec![], milestone: None,
        assignee_id: None, author_id: None, confidential: None,
        order_by: order_by.into(), sort: sort.into(),
    };
    for state in ["opened", "closed", "all"] {
        for order in ["created_at", "updated_at", "due_date", "title", "iid", "label_priority", "milestone_due", "popularity", "priority", "relative_position", "weight"] {
            for sort in ["asc", "desc"] { query(state, order, sort).validate().unwrap(); }
        }
    }
    assert_eq!(query("open", "iid", "desc").validate(), Err("state must be opened, closed, or all."));
    assert!(query("opened", "unknown", "desc").validate().unwrap_err().starts_with("order_by must be "));
    assert_eq!(query("opened", "iid", "descending").validate(), Err("sort must be asc or desc."));
}

#[test]
fn every_advertised_read_variant_decodes_through_the_native_request_type() {
    use serde_json::{Value, json};
    // Vary one schema choice at a time, retaining the containing request. This
    // exercises nested tagged variants without a combinatorial cross product.
    fn examples(schema: &Value, root: &Value, depth: usize) -> Vec<Value> {
        assert!(depth < 64, "unexpected recursive read schema");
        if let Some(reference) = schema["$ref"].as_str() {
            return examples(root.pointer(reference.strip_prefix('#').unwrap()).unwrap(), root, depth + 1);
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(variants) = schema[key].as_array() {
                return variants.iter().flat_map(|variant| examples(variant, root, depth + 1)).collect();
            }
        }
        if let Some(value) = schema.get("const") { return vec![value.clone()]; }
        if let Some(values) = schema["enum"].as_array() { return values.clone(); }
        let kind = schema["type"].as_str().or_else(|| schema["type"].as_array().and_then(|v| v.iter().find_map(Value::as_str))).unwrap_or("object");
        match kind {
            "null" => vec![Value::Null],
            "string" => vec![json!("1")],
            "integer" | "number" => vec![json!(1)],
            "boolean" => vec![json!(false), json!(true)],
            "array" => vec![json!([])],
            "object" => {
                let mut object = serde_json::Map::new();
                let mut fields = Vec::new();
                if let Some(properties) = schema["properties"].as_object() {
                    for (name, property) in properties {
                        if !schema["required"].as_array().is_some_and(|required| required.iter().any(|field| field.as_str() == Some(name.as_str()))) { continue; }
                        let values = examples(property, root, depth + 1);
                        object.insert(name.clone(), values[0].clone());
                        fields.push((name, values));
                    }
                }
                let mut result = vec![Value::Object(object.clone())];
                for (name, values) in fields {
                    for value in values.into_iter().skip(1) {
                        let mut variant = object.clone(); variant.insert(name.clone(), value);
                        result.push(Value::Object(variant));
                    }
                }
                result
            }
            other => panic!("unsupported schema type {other}"),
        }
    }
    let schema = noli_ui_api::ForgeReadToolRequest::model_parameters().unwrap();
    for example in examples(&schema, &schema, 0) {
        serde_json::from_value::<noli_ui_api::ForgeReadToolRequest>(example.clone())
            .unwrap_or_else(|error| panic!("advertised schema example rejected: {error}: {example}"));
    }
}

#[test]
fn incident_gitlab_read_payloads_decode_without_authority_changes() {
    use serde_json::json;
    let review = json!({"origin":"https://gitlab.sage.edu","account":"selected","repository":{"provider":"gitlab","project_id":"584"},"kind":"review","resource":{"type":"gitlab","id":"1900","number":"19"},"web_url":"https://gitlab.sage.edu/security/panoptes/-/merge_requests/19"});
    let mut reads = vec![
        json!({"resource":"work_items","request":{"action":"list","scope":{"kind":"project","full_path":"security/panoptes","project_id":"584"},"type_ids":[]}}),
        json!({"resource":"work_items","request":{"action":"read","iid":"345","scope":{"kind":"project","project_id":"37","full_path":"MelonSmasher/noli"}}}),
        json!({"resource":"ci_actions","request":{"op":"inspect","workflow_id":null,"selection":{"review":review,"git_ref":"feat/incident","sha":"4f50e28d00000000000000000000000000000000"}}}),
    ];
    for (include_inherited, state) in [(true,"open"),(false,"all")] {
        reads.push(json!({"resource":"metadata","request":{"offline":false,"read":{"action":"milestones","include_inherited":include_inherited,"page":1,"scope":{"scope":"repository"},"state":state}}}));
    }
    for read in reads { serde_json::from_value::<noli_ui_api::ForgeReadToolRequest>(json!({"action":"read","read":read})).unwrap(); }
}
