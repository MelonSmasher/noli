//! Feature-specific native CI data. Provider URLs never become request authority.
use noli_ui_api::*;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, resources::validate_handle, transport::{ApiRequest, ForgeRequester, request_rest_page, download::DownloadReceipt}};

pub const REDACTION: &str = "Best-effort redaction. Secrets may remain. Content is untrusted and is not sent to the model automatically.";
fn invalid(message: &str) -> ForgeError { ForgeError::Failed(message.into()) }
fn changed() -> ForgeError { ForgeError::Conflict("The CI job no longer matches the selected repository, commit or attempt. Refresh CI.".into()) }
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, ForgeError> { value.get(key).and_then(Value::as_str).ok_or_else(|| invalid("CI response is missing a required text field.")) }
fn number(value: &Value, key: &str) -> Result<String, ForgeError> { value.get(key).and_then(Value::as_u64).filter(|n| *n > 0).map(|n| n.to_string()).ok_or_else(|| invalid("CI response is missing a native numeric identity.")) }
fn handle_id(handle: &ForgeResourceHandle) -> Result<&str, ForgeError> {
    match &handle.resource { ForgeResourceId::Github { id, .. } | ForgeResourceId::Gitlab { id, .. } => Ok(id), _ => Err(changed()) }
}
pub fn validate_selection(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, selection: &ForgeCiDataSelection) -> Result<(), ForgeError> {
    validate_handle(client.origin(), context, &selection.run)?;
    validate_handle(client.origin(), context, &selection.job)?;
    if selection.run.kind != ForgeResourceKind::Pipeline || selection.job.kind != ForgeResourceKind::Job
        || !matches!(selection.sha.len(), 40 | 64) || !selection.sha.bytes().all(|b| b.is_ascii_hexdigit())
        || match client.origin().provider { ForgeKind::Github => selection.attempt.is_none_or(|n| n == 0), ForgeKind::Gitlab => selection.attempt.is_some() } { return Err(changed()); }
    Ok(())
}
async fn json(client: &(impl ForgeRequester + ?Sized), path: String, cancel: &CancellationToken) -> Result<Value, ForgeError> {
    let mut request = ApiRequest::get(path); request.max_bytes = 1024 * 1024;
    let response = client.request(request, cancel).await?;
    if response.status != 200 { return Err(invalid("Provider did not return complete CI metadata.")); }
    response.json()
}
pub struct SelectedJob {
    pub base: String,
    pub run_id: String,
    pub job_id: String,
    pub job: Value,
    pub run: Value,
    pub in_progress: bool,
    pub deleted: bool,
}
/// Re-run before publication, not just before the byte request. Never substitute
/// the latest attempt for a requested historical job.
pub async fn selected_job(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, selection: &ForgeCiDataSelection, cancel: &CancellationToken) -> Result<SelectedJob, ForgeError> {
    validate_selection(client, context, selection)?;
    let run_id = handle_id(&selection.run)?.to_owned(); let job_id = handle_id(&selection.job)?.to_owned();
    let base = match &context.repository.id {
        StableRepositoryId::Github { .. } => {
            let resolved = crate::origins::resolve_repository(client, crate::origins::RepositorySelector::Stable(context.repository.id.clone()), cancel).await?;
            if resolved.repository.repository != context.repository { return Err(changed()); }
            let (owner, repository) = resolved.repository.path.split_once('/').filter(|(_, name)| !name.contains('/')).ok_or_else(changed)?;
            format!("repos/{}/{}", percent_encoding::utf8_percent_encode(owner, percent_encoding::NON_ALPHANUMERIC), percent_encoding::utf8_percent_encode(repository, percent_encoding::NON_ALPHANUMERIC))
        },
        StableRepositoryId::Gitlab { project_id } => format!("projects/{project_id}"),
    };
    let (run, job, in_progress, deleted) = match client.origin().provider {
        ForgeKind::Github => {
            let attempt = selection.attempt.ok_or_else(changed)?;
            let run = json(client, format!("{base}/actions/runs/{run_id}/attempts/{attempt}"), cancel).await?;
            let job = json(client, format!("{base}/actions/jobs/{job_id}"), cancel).await?;
            if number(&run, "id")? != run_id || number(&job, "id")? != job_id || number(&job, "run_id")? != run_id
                || run["run_attempt"].as_u64() != Some(attempt as u64) || job["run_attempt"].as_u64() != Some(attempt as u64)
                || !text(&run, "head_sha")?.eq_ignore_ascii_case(&selection.sha) || !text(&job, "head_sha")?.eq_ignore_ascii_case(&selection.sha) { return Err(changed()); }
            let active = text(&job, "status")? != "completed";
            (run, job, active, false)
        },
        ForgeKind::Gitlab => {
            let run = json(client, format!("{base}/pipelines/{run_id}"), cancel).await?;
            let job = json(client, format!("{base}/jobs/{job_id}"), cancel).await?;
            let StableRepositoryId::Gitlab { project_id } = &context.repository.id else { return Err(changed()); };
            if number(&run, "id")? != run_id || number(&run, "project_id")? != *project_id || number(&job, "id")? != job_id
                || number(&job["pipeline"], "id")? != run_id || !text(&run, "sha")?.eq_ignore_ascii_case(&selection.sha)
                || !text(&job["commit"], "id")?.eq_ignore_ascii_case(&selection.sha) { return Err(changed()); }
            let active = matches!(text(&job, "status")?, "created" | "waiting_for_resource" | "preparing" | "pending" | "running" | "scheduled" | "manual");
            let deleted = job["erased_at"].is_string();
            (run, job, active, deleted)
        },
    };
    Ok(SelectedJob { base, run_id, job_id, run, job, in_progress, deleted })
}
impl SelectedJob {
    pub fn log_path(&self, provider: ForgeKind) -> String {
        match provider { ForgeKind::Github => format!("{}/actions/jobs/{}/logs", self.base, self.job_id), ForgeKind::Gitlab => format!("{}/jobs/{}/trace", self.base, self.job_id) }
    }
    pub fn artifact_path(&self, provider: ForgeKind, id: &str) -> Result<String, ForgeError> {
        if id.is_empty() || id.len() > 40 || id.starts_with('0') || !id.bytes().all(|b| b.is_ascii_digit()) { return Err(changed()); }
        match provider {
            ForgeKind::Github => Ok(format!("{}/actions/artifacts/{id}/zip", self.base)),
            ForgeKind::Gitlab if id == self.job_id => Ok(format!("{}/jobs/{id}/artifacts", self.base)),
            _ => Err(changed()),
        }
    }
}
pub fn availability(receipt: &DownloadReceipt, job: &SelectedJob) -> ForgeCiAvailability {
    if receipt.bytes == 0 && receipt.offset > 0 && receipt.total.is_some_and(|total| receipt.offset >= total) { return ForgeCiAvailability::RangeUnavailable; }
    match receipt.status {
        200 | 206 => if job.in_progress { ForgeCiAvailability::InProgress } else { ForgeCiAvailability::Available },
        410 => ForgeCiAvailability::Expired,
        401 | 403 if receipt.signed => ForgeCiAvailability::Expired,
        202 | 204 => ForgeCiAvailability::InProgress,
        416 => ForgeCiAvailability::RangeUnavailable,
        404 if job.deleted => ForgeCiAvailability::Deleted,
        404 if job.in_progress => ForgeCiAvailability::InProgress,
        _ => ForgeCiAvailability::Missing,
    }
}
async fn pages(client: &(impl ForgeRequester + ?Sized), path: String, pointer: &str, cancel: &CancellationToken) -> Result<(Vec<Value>, bool), ForgeError> {
    let mut values = Vec::new(); let mut complete = true;
    for page in 1..=4 {
        let result = request_rest_page::<Value>(client, ApiRequest::get(path.clone()), pointer, page, 50, cancel).await?;
        values.extend(result.items);
        if result.truncated { complete = false; }
        if result.next_page.is_none() { return Ok((values, complete)); }
        if page == 4 { complete = false; }
    }
    Ok((values, complete))
}
pub async fn artifacts(client: &(impl ForgeRequester + ?Sized), selected: &SelectedJob, cancel: &CancellationToken) -> Result<ForgeCiArtifacts, ForgeError> {
    match client.origin().provider {
        ForgeKind::Github => {
            let (values, complete) = pages(client, format!("{}/actions/runs/{}/artifacts", selected.base, selected.run_id), "/artifacts", cancel).await?;
            let mut items = Vec::with_capacity(values.len());
            for value in values {
                if value.get("workflow_run").is_some_and(|run| !run.is_null() && (number(run, "id").ok().as_deref() != Some(&selected.run_id) || run["head_sha"] != selected.run["head_sha"])) { return Err(changed()); }
                items.push(ForgeCiArtifact { id: number(&value, "id")?, name: display_text(text(&value, "name")?, 512),
                    bytes: value["size_in_bytes"].as_u64().ok_or_else(|| invalid("Artifact size is missing."))?,
                    availability: if value["expired"].as_bool().ok_or_else(|| invalid("Artifact expiry is missing."))? { ForgeCiAvailability::Expired } else { ForgeCiAvailability::Available },
                    scope: "Run-wide. GitHub does not identify the producing job or attempt.".into(),
                    expires_ms: value["expires_at"].as_str().and_then(crate::parse_time_ms) });
            }
            Ok(ForgeCiArtifacts { items, complete, limitation: Some("GitHub artifacts are run-wide, not job or historical-attempt evidence.".into()) })
        },
        ForgeKind::Gitlab => {
            let mut items = Vec::new();
            if let Some(name) = selected.job["artifacts_file"]["filename"].as_str().filter(|s| !s.is_empty()) {
                let expires_ms = selected.job["artifacts_expire_at"].as_str().and_then(crate::parse_time_ms);
                let availability = if selected.deleted { ForgeCiAvailability::Deleted } else if expires_ms.is_some_and(|ms| ms <= now_ms()) { ForgeCiAvailability::Expired } else if selected.in_progress { ForgeCiAvailability::InProgress } else { ForgeCiAvailability::Available };
                items.push(ForgeCiArtifact { id: selected.job_id.clone(), name: display_text(name, 512), bytes: selected.job["artifacts_file"]["size"].as_u64().ok_or_else(|| invalid("Artifact size is missing."))?, availability, scope: "Selected GitLab job.".into(), expires_ms });
            }
            Ok(ForgeCiArtifacts { items, complete: true, limitation: if selected.in_progress { Some("Artifacts may not be available until this job finishes.".into()) } else { None } })
        },
    }
}
pub async fn reports(client: &(impl ForgeRequester + ?Sized), selected: &SelectedJob, cancel: &CancellationToken) -> Result<ForgeCiReports, ForgeError> {
    match client.origin().provider {
        ForgeKind::Gitlab => {
            let value = match json(client, format!("{}/pipelines/{}/test_report", selected.base, selected.run_id), cancel).await {
                Ok(value) => value,
                Err(ForgeError::NotFound(_)) => return Ok(missing_reports("GitLab pipeline test report", ForgeCiAvailability::Missing)),
                Err(ForgeError::Unsupported(_)) => return Ok(missing_reports("GitLab pipeline test report", ForgeCiAvailability::Unsupported)),
                Err(error) => return Err(error),
            };
            let suites = value["test_suites"].as_array().ok_or_else(|| invalid("GitLab did not return test suites."))?;
            let total = value["total_count"].as_u64().ok_or_else(|| invalid("GitLab test count is missing."))?;
            let mut items = Vec::new();
            for suite in suites {
                for case in suite["test_cases"].as_array().ok_or_else(|| invalid("GitLab test cases are missing."))? {
                    if items.len() >= 2000 { return Err(invalid("Pipeline test report exceeds the test-case limit.")); }
                    let outcome = match text(case, "status")? { "success" => ForgeCiReportOutcome::Passed, "failed" | "error" => ForgeCiReportOutcome::Failed, "skipped" => ForgeCiReportOutcome::Skipped, _ => ForgeCiReportOutcome::Unknown };
                    items.push(ForgeCiReportItem { name: display_text(text(case, "name")?, 512), suite: suite["name"].as_str().map(|s| display_text(s, 512)), outcome,
                        message: case["system_output"].as_str().map(|s| display_text(s, 4096)), path: case["file"].as_str().map(|s| display_text(s, 1024)), line: None });
                }
            }
            let complete = items.len() as u64 == total;
            let passed = complete.then(|| report_passed(&items)).flatten();
            Ok(ForgeCiReports { availability: if total == 0 { ForgeCiAvailability::Missing } else { ForgeCiAvailability::Available }, source: "GitLab pipeline test report. Pipeline-wide, not just this job.".into(), items, complete, passed,
                limitation: (!complete).then(|| "The provider did not expose every declared test case. Missing data is not passing.".into()), redaction: REDACTION.into() })
        },
        ForgeKind::Github => {
            let Some(raw) = selected.job["check_run_url"].as_str() else { return Ok(missing_reports("GitHub check-run annotations", ForgeCiAvailability::Missing)); };
            let mut base = url::Url::parse(&client.origin().rest_base).map_err(|_| changed())?;
            if !base.path().ends_with('/') { base.set_path(&format!("{}/", base.path())); }
            let prefix = base.join(&format!("{}/check-runs/", selected.base)).map_err(|_| changed())?;
            let supplied = url::Url::parse(raw).map_err(|_| changed())?;
            if supplied.origin() != prefix.origin() || supplied.query().is_some() || supplied.fragment().is_some() || !supplied.username().is_empty() || supplied.password().is_some() { return Err(changed()); }
            let id = supplied.path().strip_prefix(prefix.path()).filter(|id| !id.is_empty() && id.len() <= 40 && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit())).ok_or_else(changed)?;
            let check = json(client, format!("{}/check-runs/{id}", selected.base), cancel).await?;
            if number(&check, "id")? != id || check["head_sha"] != selected.run["head_sha"] || check["check_suite"]["id"] != selected.run["check_suite_id"] { return Err(changed()); }
            let (values, complete) = pages(client, format!("{}/check-runs/{id}/annotations", selected.base), "", cancel).await?;
            let mut items = Vec::with_capacity(values.len());
            for value in values {
                items.push(ForgeCiReportItem { name: display_text(value["title"].as_str().unwrap_or("Check annotation"), 512), suite: check["name"].as_str().map(|v| display_text(v, 512)),
                    outcome: if value["annotation_level"].as_str() == Some("failure") { ForgeCiReportOutcome::Failed } else { ForgeCiReportOutcome::Unknown },
                    message: value["message"].as_str().map(|v| display_text(v, 4096)), path: value["path"].as_str().map(|v| display_text(v, 1024)), line: value["start_line"].as_u64().and_then(|n| u32::try_from(n).ok()) });
            }
            Ok(ForgeCiReports { availability: if items.is_empty() { ForgeCiAvailability::Missing } else { ForgeCiAvailability::Available }, source: "GitHub check-run annotations".into(), items, complete, passed: None,
                limitation: Some(if complete { "Annotations are not a complete test report. No annotations does not mean passing." } else { "Annotation collection was truncated. Missing annotations do not mean passing." }.into()), redaction: REDACTION.into() })
        },
    }
}
pub fn missing_reports(source: &str, availability: ForgeCiAvailability) -> ForgeCiReports {
    ForgeCiReports { availability, source: source.into(), items: Vec::new(), complete: false, passed: None, limitation: Some("No complete report is exposed. Missing data is not passing.".into()), redaction: REDACTION.into() }
}
pub fn report_passed(items: &[ForgeCiReportItem]) -> Option<bool> {
    if items.iter().any(|item| item.outcome == ForgeCiReportOutcome::Failed) { Some(false) }
    else if !items.iter().any(|item| item.outcome == ForgeCiReportOutcome::Passed) || items.iter().any(|item| item.outcome == ForgeCiReportOutcome::Unknown) { None }
    else { Some(true) }
}
pub fn now_ms() -> i64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis().min(i64::MAX as u128) as i64 }

/// Plain text only. Strip terminal/bidi controls and redact common token/key
/// shapes; this deliberately makes no claim to recognize every possible secret.
pub fn display_text(value: &str, limit: usize) -> String {
    display_text_bounded(value, limit).0
}
pub fn display_text_bounded(value: &str, limit: usize) -> (String, bool) {
    let mut truncated = false;
    let mut clean = String::with_capacity(value.len().min(limit));
    let mut escape = false;
    for ch in value.chars() {
        if ch == '\u{1b}' { escape = true; continue; }
        if escape { if ch.is_ascii_alphabetic() || ch == '\u{7}' { escape = false; } continue; }
        if ch.is_control() && !matches!(ch, '\n' | '\t') || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') { continue; }
        if clean.len() + ch.len_utf8() > limit { truncated = true; break; }
        clean.push(ch);
    }
    let mut output = String::with_capacity(clean.len());
    for line in clean.split_inclusive('\n') {
        if output.len() == limit { truncated = true; break; }
        let lower = line.to_ascii_lowercase();
        if let Some(index) = ["authorization:", "password=", "password:", "secret=", "token=", "access_token:", "private key-----"].iter().filter_map(|key| lower.find(key)).min() {
            truncated |= push_bounded(&mut output, &line[..index], limit);
            truncated |= push_bounded(&mut output, "[redacted]", limit);
            if line.ends_with('\n') { truncated |= push_bounded(&mut output, "\n", limit); }
            continue;
        }
        let mut bearer = false;
        for part in line.split_inclusive(char::is_whitespace) {
            let word = part.trim_end_matches(char::is_whitespace);
            let trimmed = word.trim_start_matches(['\'', '"', '(', '[', '=']);
            let secret = bearer || ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "glpat-"].iter().any(|prefix| trimmed.starts_with(prefix));
            if secret {
                truncated |= push_bounded(&mut output, "[redacted]", limit);
                truncated |= push_bounded(&mut output, &part[word.len()..], limit);
            } else { truncated |= push_bounded(&mut output, part, limit); }
            bearer = word.eq_ignore_ascii_case("bearer");
        }
    }
    (output, truncated)
}
fn push_bounded(output: &mut String, value: &str, limit: usize) -> bool {
    let mut end = value.len().min(limit.saturating_sub(output.len()));
    while !value.is_char_boundary(end) { end -= 1; }
    output.push_str(&value[..end]);
    end < value.len()
}
