#![allow(clippy::unwrap_used)]
use super::*;
use serde_json::{Value, json};

fn document() -> Value { serde_json::from_str(EMBEDDED).unwrap() }
fn parse(value: &Value) -> Result<ClaudeCatalog, InvalidCatalog> { ClaudeCatalog::parse(value.to_string().as_bytes()) }
fn model<'a>(value: &'a mut Value, id: &str) -> &'a mut Value {
    value["models"].as_array_mut().unwrap().iter_mut().find(|model| model["id"] == id).unwrap()
}

#[test]
fn embedded_catalog_is_valid_and_lists_only_current_models() {
    let catalog = ClaudeCatalog::parse(EMBEDDED.as_bytes()).unwrap();
    assert!(catalog.catalog_version >= 1);
    assert_eq!(embedded().catalog_version, catalog.catalog_version);
    let listed: Vec<_> = catalog.listed().iter().map(|model| model.id.clone()).collect();
    for current in ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-1", "claude-mythos-5-1",
        "claude-opus-4-6", "claude-sonnet-4-6", "claude-haiku-4-5", "claude-sonnet-4-5"] {
        assert!(listed.iter().any(|id| id == current), "{current}");
    }
    // Retired on the Claude API (model-deprecations page): never listed.
    for retired in ["claude-opus-4-1", "claude-opus-4-0", "claude-sonnet-4-0", "claude-3-7-sonnet", "claude-3-5-haiku", "claude-3-5-sonnet"] {
        assert!(!listed.iter().any(|id| id == retired), "{retired}");
        assert!(catalog.model(retired).is_some(), "retired models keep their facts");
    }
    assert!(catalog.listed().iter().all(|model| model.capabilities.is_some() && model.display_name.is_some()));
    assert_eq!(catalog.small_fast(), "claude-haiku-5-5");
    assert_eq!(catalog.verify(), "claude-haiku-4-5-20251001");
    // The schema is published beside the data and names it.
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    assert_eq!(schema["$id"], document()["$schema"]);
}

#[test]
fn lookups_resolve_aliases_dates_and_latest_but_pricing_is_exact() {
    let catalog = embedded();
    assert_eq!(catalog.model("claude-sonnet-4-5-20250929").unwrap().id, "claude-sonnet-4-5");
    assert_eq!(catalog.model("claude-sonnet-4-5-20991231").unwrap().id, "claude-sonnet-4-5");
    assert_eq!(catalog.model("claude-opus-5-5-latest").unwrap().id, "claude-opus-5-5");
    assert_eq!(catalog.model("claude-sonnet-4-20250514").unwrap().id, "claude-sonnet-4-0");
    assert!(catalog.model("claude-haiku-5-5-future").is_none());
    assert!(catalog.model("claude-future").is_none());
    assert!(catalog.price("claude-sonnet-4-5-20250929").unwrap().rates.is_some());
    assert!(catalog.price("claude-sonnet-4-5-20991231").is_none(), "no suffix stripping for prices");
    let haiku = catalog.price("claude-haiku-5-5").unwrap();
    assert_eq!(haiku.long_context.unwrap().above_input_tokens, 100_000);
    assert_eq!(haiku.rates.unwrap().input, 0.1);
    let preview = catalog.price("claude-mythos-preview").unwrap();
    assert!(preview.rates.is_none() && preview.long_context.is_none(), "pricing-only identity, verified flat");
    assert!(catalog.model("claude-mythos-preview").is_none());
}

#[test]
fn capabilities_follow_native_facts() {
    let catalog = embedded();
    let haiku = catalog.model("claude-haiku-5-5").unwrap().capabilities();
    assert_eq!((haiku.context_window, haiku.max_output_tokens), (Some(1_000_000), Some(128_000)));
    assert_eq!(haiku.efforts, [Effort::None, Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh, Effort::Max]);
    assert_eq!(haiku.effort_mapping.as_ref().unwrap().budget_range, None);
    assert!(!haiku.controls.unwrap().temperature);
    assert_eq!(haiku.metadata.unwrap().default_effort, Some(Effort::Medium));
    let sonnet = catalog.model("claude-sonnet-4-6").unwrap().capabilities();
    assert_eq!(sonnet.efforts, [Effort::None, Effort::Low, Effort::Medium, Effort::High, Effort::Max]);
    assert!(sonnet.controls.unwrap().temperature);
    assert_eq!(sonnet.metadata.as_ref().unwrap().max_context_window, Some(1_000_000));
    assert_eq!(sonnet.effort_mapping.as_ref().unwrap().budget_range, Some((1024, 127_999)));
    // Effort without adaptive thinking (opus-4-5) keeps the budget ladder.
    let opus = catalog.model("claude-opus-4-5").unwrap();
    assert!(opus.accepts_effort());
    let caps = opus.capabilities();
    assert!(matches!(caps.effort_mapping.unwrap().levels[&Effort::High], EffortEncoding::Budget(16384)));
    let mythos = catalog.model("claude-mythos-5").unwrap();
    assert!(mythos.thinking.adaptive && !mythos.thinking.disabled, "native EKo/LLe special case");
    let old = catalog.model("claude-3-5-haiku").unwrap().capabilities();
    assert!(!old.reasoning && !old.image_in && old.effort_mapping.is_none());
}

#[test]
fn malformed_oversize_and_inconsistent_documents_are_rejected() {
    assert_eq!(ClaudeCatalog::parse(&vec![b' '; MAX_DOCUMENT_BYTES + 1]).unwrap_err(), InvalidCatalog("document exceeds 1 MiB"));
    assert!(ClaudeCatalog::parse(b"{").is_err());
    assert!(ClaudeCatalog::parse(b"[]").is_err());
    let cases: Vec<(&str, Box<dyn Fn(&mut Value)>)> = vec![
        ("unknown member", Box::new(|value| { value["endpoint"] = json!("https://example.invalid"); })),
        ("unknown model member", Box::new(|value| { model(value, "claude-opus-5-5")["betas"] = json!(["x"]); })),
        ("schema version", Box::new(|value| { value["schema_version"] = json!(2); })),
        ("zero version", Box::new(|value| { value["catalog_version"] = json!(0); })),
        ("missing nullable member", Box::new(|value| { model(value, "claude-opus-5-5").as_object_mut().unwrap().remove("replacement"); })),
        ("duplicate alias", Box::new(|value| { model(value, "claude-opus-5-5")["aliases"] = json!(["claude-sonnet-4-5"]); })),
        ("effort default", Box::new(|value| { model(value, "claude-sonnet-4-6")["effort"]["default"] = json!("xhigh"); })),
        ("adaptive without effort", Box::new(|value| { model(value, "claude-sonnet-4-6")["effort"] = Value::Null; })),
        ("limits", Box::new(|value| { model(value, "claude-opus-5-5")["default_max_tokens"] = json!(200_000); })),
        ("price", Box::new(|value| { model(value, "claude-opus-5-5")["pricing"]["input"] = json!(-1); })),
        ("retired small-fast", Box::new(|value| { value["defaults"]["small_fast"] = json!("claude-3-5-haiku"); })),
        ("verify id", Box::new(|value| { value["defaults"]["verify"] = json!("claude-haiku-4-5-20991231"); })),
        ("lifecycle", Box::new(|value| { model(value, "claude-opus-5-5")["status"] = json!("retired"); })),
        ("bad id", Box::new(|value| { model(value, "claude-opus-5-5")["id"] = json!("gpt-5"); })),
    ];
    for (name, mutate) in cases {
        let mut value = document();
        mutate(&mut value);
        assert!(parse(&value).is_err(), "{name}");
    }
    // Retiring a model with its date is accepted, and drops it from the list.
    let mut value = document();
    value["catalog_version"] = json!(value["catalog_version"].as_u64().unwrap() + 1);
    let retiring = model(&mut value, "claude-sonnet-4-5");
    retiring["status"] = json!("retired");
    let catalog = parse(&value).unwrap();
    assert!(!catalog.listed().iter().any(|model| model.id == "claude-sonnet-4-5"));
}

#[test]
fn install_ignores_equal_or_older_versions() {
    // The process catalog is the embedded floor in unit tests; an equal
    // version is never installed (and therefore never wakes discovery).
    let before = *subscribe().borrow();
    assert!(!install(embedded()));
    assert_eq!(*subscribe().borrow(), before);
    assert_eq!(current().catalog_version, embedded().catalog_version);
}

const UPSTREAM: &str = include_str!("../../../tests/support/claude-catalog.json");

#[test]
fn upstream_discovers_unbundled_models_without_inheriting_prices_or_controls() {
    let mut document: Value = serde_json::from_str(UPSTREAM).unwrap();
    let rows = document["surfaces"]["cc"]["model_selector_config"][0]["models"].as_array_mut().unwrap();
    rows[0]["id"] = json!("claude-future-9-7");
    rows[0]["name"] = json!("Future 9.7");
    rows[0]["runtime"]["family"] = json!("future");
    rows[0]["runtime"]["max_input_tokens"] = json!(750_000);
    rows[0]["runtime"]["max_output_tokens"] = json!(96_000);
    rows[0]["runtime"]["default_output_tokens"] = json!(48_000);
    rows[0]["runtime"]["effort_levels"] = json!(["low", "medium", "high"]);
    rows[0]["runtime"]["future_field"] = json!({"ignored": true});
    assert!(embedded().model("claude-future-9-7").is_none());
    let catalog = ClaudeCatalog::parse_upstream(&serde_json::to_vec(&document).unwrap()).unwrap();
    let model = catalog.model("claude-future-9-7").unwrap();
    let caps = model.capabilities();
    assert_eq!((caps.context_window, caps.max_output_tokens), (Some(750_000), Some(96_000)));
    assert_eq!(model.default_max_tokens, 48_000);
    assert_eq!(caps.efforts, [Effort::None, Effort::Low, Effort::Medium, Effort::High]);
    assert_eq!(caps.metadata.unwrap().default_effort, Some(Effort::Medium));
    assert!(caps.tools && caps.image_in && caps.file_in);
    assert!(!model.thinking.disabled && !model.thinking.budget_tokens);
    assert!(!model.conversation.tool_changes && !model.structured_outputs);
    assert!(catalog.price("claude-future-9-7").is_none());
    let listed = catalog.listed();
    for id in ["claude-future-9-7", "claude-haiku-4-5", "claude-mythos-5-1"] {
        assert!(listed.iter().any(|model| model.id == id), "missing {id}");
    }
    assert!(!listed.iter().any(|model| model.id == "claude-opus-4-1"));
    assert!(catalog.model("claude-haiku-4-5-20251001").unwrap().thinking.budget_tokens,
        "exact known profiles retain native compatibility facts absent from selector UI");
    assert!(catalog.price("claude-haiku-4-5-20251001").is_some());
}

#[test]
fn upstream_filters_unavailable_rows_and_keeps_counter_namespaces_separate() {
    let mut document: Value = serde_json::from_str(UPSTREAM).unwrap();
    document["version"] = json!(1);
    document["surfaces"]["cc"]["model_selector_config"][0]["models"][0]["disabled"] = json!(true);
    let rows = document["surfaces"]["cc"]["model_selector_config"][0]["models"].as_array_mut().unwrap();
    let mut excluded = rows[1].clone();
    excluded["id"] = json!("claude-fable-5-1");
    excluded["offered_on"] = json!(["bedrock"]);
    rows.push(excluded);
    let catalog = ClaudeCatalog::parse_upstream(&serde_json::to_vec(&document).unwrap()).unwrap();
    assert!(!catalog.listed().iter().any(|model| matches!(model.id.as_str(), "claude-fable-5-2" | "claude-fable-5-1")));
    assert!(catalog.listed().iter().any(|model| model.id == "claude-haiku-4-5"));
    assert!(catalog.is_newer_than(&embedded()));
    assert!(!embedded().is_newer_than(&catalog));
    assert!(!catalog.is_newer_than(&catalog));
    document["version"] = json!(2);
    let newer = ClaudeCatalog::parse_upstream(&serde_json::to_vec(&document).unwrap()).unwrap();
    assert!(newer.is_newer_than(&catalog));
    assert!(!catalog.is_newer_than(&newer));
}

#[test]
fn upstream_rejects_invalid_runtime_and_envelopes() {
    let cases: Vec<Box<dyn Fn(&mut Value)>> = vec![
        Box::new(|value| value["schema_version"] = json!(2)),
        Box::new(|value| value["version"] = json!(0)),
        Box::new(|value| value["issued_at"] = json!("not a timestamp")),
        Box::new(|value| value["expires_at"] = value["issued_at"].clone()),
        Box::new(|value| value["endpoint"] = json!("https://example.invalid")),
        Box::new(|value| value["surfaces"]["cc"]["model_selector_config"][0]["models"][0]["runtime"]["default_output_tokens"] = json!(999_999)),
        Box::new(|value| value["surfaces"]["cc"]["model_selector_config"][0]["models"][0]["runtime"]["effort_levels"] = json!(["high", "low"])),
        Box::new(|value| value["surfaces"]["cc"]["model_selector_config"][0]["models"][0]["runtime"]["default_effort"] = json!("unknown")),
        Box::new(|value| {
            let rows = value["surfaces"]["cc"]["model_selector_config"][0]["models"].as_array_mut().unwrap();
            rows.push(rows[0].clone());
        }),
    ];
    for mutate in cases {
        let mut document: Value = serde_json::from_str(UPSTREAM).unwrap();
        mutate(&mut document);
        assert!(ClaudeCatalog::parse_upstream(&serde_json::to_vec(&document).unwrap()).is_err());
    }
    assert!(ClaudeCatalog::parse_upstream(&vec![b' '; MAX_DOCUMENT_BYTES + 1]).is_err());
}
