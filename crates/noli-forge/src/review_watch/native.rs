//! Agent-armed review observations. Persist only identities, digests and compact verdicts.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, BTreeMap};
use crate::transport::request_rest_page_with_limits;

/// Native collection page size (GitLab's maximum).
const PAGE: u32 = 100;
/// The native pagination bound: 10,000 items. A longer collection fails the watch visibly.
const MAX_PAGES: u32 = 100;
/// Pages read per poll towards a collection's tail.
const TAIL_PAGES: u32 = 8;
/// Older pages re-read per poll, rotating by the minute, so replies, resolutions
/// and edited bot summaries in older threads are observed within a bounded delay.
const REFRESH_PAGES: u32 = 2;
/// Keys bound to one head. Other heads' keys are pruned from the cursor.
const PER_HEAD: [&str; 5] = ["fail:", "checks:", "bot:", "merge:", "unresolved:"];

#[derive(Debug, Clone)]
pub struct NativeReviewEvent {
    pub key: String,
    pub class: EventClass,
    pub summary: String,
    pub link: Option<String>,
    pub needs_action: bool,
}
#[derive(Debug, Clone)]
pub struct NativeReviewObservation {
    pub head: String,
    pub cursor: Value,
    pub checks_digest: String,
    pub green: bool,
    pub pipeline_failed: bool,
    pub pipeline_link: Option<String>,
    pub unresolved_threads: u32,
    pub behind: bool,
    pub dirty: bool,
    pub merged: bool,
    pub closed: bool,
    pub events: Vec<NativeReviewEvent>,
}
#[derive(Default, Clone, Serialize, Deserialize)]
struct Pages {
    /// Complete pages already read. The next poll starts at the last of them.
    done: u32,
    /// The tail was reached once: newer items are changes, older ones the baseline.
    #[serde(default)]
    caught_up: bool,
}
#[derive(Default, Serialize, Deserialize)]
struct Cursor {
    base: String,
    #[serde(default, skip_serializing_if="BTreeMap::is_empty")]
    threads: BTreeMap<String, bool>,
    /// GitLab: the discussion page each tracked thread was last read on.
    #[serde(default, skip_serializing_if="BTreeMap::is_empty")]
    thread_pages: BTreeMap<String, u32>,
    #[serde(default)]
    checks_digest: String,
    seen: BTreeSet<String>,
    summaries: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if="BTreeMap::is_empty")]
    pages: BTreeMap<String, Pages>,
    /// Unresolved review threads last counted on `unresolved_head`.
    #[serde(default, skip_serializing_if="String::is_empty")]
    unresolved_head: String,
    #[serde(default, skip_serializing_if="is_zero")]
    unresolved: u32,
}
fn is_zero(value: &u32) -> bool { *value == 0 }
fn unsupported(message: &str) -> ForgeError { ForgeError::Unsupported(message.into()) }
fn bot(s: &str) -> Option<&'static str> {
    let s = s.to_ascii_lowercase();
    ["greptile", "macroscope", "coderabbit"].into_iter().find(|b| s.contains(b))
}
fn terminal_state(review: &Value) -> (bool, bool) {
    let state = text(review, "state");
    let merged = review["merged"].as_bool() == Some(true) || state == "merged";
    (merged, !merged && state == "closed")
}
fn review_allowed(node: &Value, mine: &[String; 2]) -> bool {
    let author = text(&node["user"], "login");
    !mine.contains(&author) && bot(&author).is_none() && node["user"]["type"].as_str() != Some("Bot") && (matches!(node["state"].as_str(), Some("APPROVED" | "CHANGES_REQUESTED")) || !text(node, "body").trim().is_empty())
}
fn plain(body: &str) -> String {
    let mut rest = body;
    let mut result = String::with_capacity(body.len());
    while let Some(start) = rest.find('<') {
        result.push_str(&rest[..start]);
        let tail = &rest[start..];
        let ending = if tail.starts_with("<!--") { "-->" } else { ">" };
        let Some(end) = tail.find(ending) else { result.push_str(tail); rest = ""; break; };
        result.push(' ');
        rest = &tail[end + ending.len()..];
    }
    result.push_str(rest);
    result.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&nbsp;", " ")
}
fn summary_digest(body: &str) -> String { hash(&[&plain(body).split_whitespace().collect::<Vec<_>>().join(" ")]) }
fn comment_allowed(github: bool, node: &Value, mine: &[String; 2]) -> bool {
    let author = text(&node[if github { "user" } else { "author" }], if github { "login" } else { "username" });
    let status_bot = ["github-actions", "vercel", "netlify", "railway", "cloudflare"].iter().any(|b| author.to_ascii_lowercase().contains(b));
    !mine.contains(&author) && bot(&author).is_none() && !status_bot && node["system"].as_bool() != Some(true) && (github || node["type"].as_str() != Some("DiffNote"))
}
fn merge_flags(github: bool, review: &Value) -> (bool, bool) {
    let state = text(review, if github { "mergeable_state" } else { "detailed_merge_status" });
    (matches!(state.as_str(), "behind" | "need_rebase" | "needs_rebase" | "diverged") || review["should_be_rebased"].as_bool() == Some(true), review["has_conflicts"].as_bool() == Some(true) || matches!(state.as_str(), "dirty" | "conflict"))
}
fn thread_nodes(github: bool, thread: &Value) -> Result<(&Vec<Value>, bool)> {
    let nodes = if github {
        if thread["comments"]["pageInfo"]["hasNextPage"].as_bool() != Some(false) { return Err(unsupported("A review thread has more than 100 replies, so this watch cannot observe it completely.")); }
        thread["comments"]["nodes"].as_array()
    } else { thread["notes"].as_array() }.ok_or_else(|| failed("Thread replies unavailable."))?;
    let unresolved = if github { thread["isResolved"].as_bool() == Some(false) } else { nodes.iter().any(|n| n["resolvable"].as_bool() == Some(true) && n["resolved"].as_bool() == Some(false)) };
    Ok((nodes, unresolved))
}
fn bot_finished(name: &str, head: &str, states: &[&str], reviews: &[Value], summaries: &[&Value]) -> bool {
    if !states.is_empty() { return states.iter().all(|s| *s != "pending"); }
    reviews.iter().any(|r| bot(&text(&r["user"], "login")) == Some(name) && r["commit_id"].as_str() == Some(head)) || summaries.iter().any(|s| text(s, "body").contains(&head[..7]))
}
fn file_names(github: bool, rows: &[Value]) -> BTreeSet<String> {
    rows.iter().flat_map(|v| if github { vec![text(v, "filename"), text(v, "previous_filename")] } else { vec![text(v, "new_path"), text(v, "old_path")] }).filter(|s| !s.is_empty()).collect()
}
fn text(v: &Value, key: &str) -> String { v[key].as_str().unwrap_or_default().to_owned() }
fn compact(s: &str) -> String { s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(160).collect() }
fn verdict(s: &str) -> String {
    plain(s).lines().find(|l| { let l = l.to_ascii_lowercase(); l.contains("verdict") || l.contains("confidence score") }).map(compact).unwrap_or_default()
}
fn bucket(status: &str, conclusion: Option<&str>) -> &'static str {
    match conclusion.unwrap_or(status) {
        "success" | "passed" | "neutral" | "skipped" => "pass",
        "failure" | "failed" | "error" | "timed_out" | "action_required" | "canceled" | "cancelled" => "fail",
        _ => "pending",
    }
}
/// A complete small collection (a review's changed files for the base check).
async fn pages(client: &(impl ForgeRequester + ?Sized), path: String, cancel: &CancellationToken) -> Result<Vec<Value>> {
    let mut values = Vec::new();
    for page in 1..=8 {
        let result = request_rest_page::<Value>(client, ApiRequest::get(path.clone()), "", page, 50, cancel).await?;
        if result.truncated || (page == 8 && result.next_page.is_some()) { return Err(unsupported("The review changes more than 400 files, so this watch cannot compare base movement.")); }
        values.extend(result.items);
        if result.next_page.is_none() { break; }
    }
    Ok(values)
}
/// The pages one poll read completely: those it requested and, once the tail
/// was reached, every page after the tail.
#[derive(Default)]
struct Coverage { read: BTreeSet<u32>, tail: Option<u32> }
impl Coverage {
    fn covers(&self, page: u32) -> bool { self.read.contains(&page) || self.tail.is_some_and(|tail| page > tail) }
    /// An item last seen on `page` and absent from this poll was deleted when
    /// its page and the page before it (where an earlier deletion would have
    /// shifted it) were both read.
    fn gone(&self, page: u32) -> bool { self.covers(page) && (page <= 1 || self.covers(page - 1)) }
}
/// Reads a provider collection incrementally, never its whole history. Each poll
/// starts at the last complete page (one page of overlap, so a deletion that
/// shifts items back loses none), reads at most `TAIL_PAGES` towards the tail,
/// and re-reads up to `refresh` older pages chosen by the minute. Returns the
/// items with their pages, whether the tail had been reached before this poll,
/// so that only then are new items reported as changes rather than recorded as
/// the baseline, and the pages this poll covered.
async fn collection(client: &(impl ForgeRequester + ?Sized), path: String, state: &mut Pages, refresh: u32, now_ms: i64, cancel: &CancellationToken) -> Result<(Vec<(u32, Value)>, bool, Coverage)> {
    let reported = state.caught_up;
    let start = state.done.max(1);
    let read = |page: u32| { let path = path.clone(); async move {
        let result = request_rest_page_with_limits::<Value>(client, ApiRequest::get(path), "", page, PAGE, MAX_PAGES, cancel).await?;
        if result.truncated { return Err(unsupported("A review collection has more than 10,000 native items, so this watch cannot observe it completely.")); }
        Ok::<_, ForgeError>(result)
    }};
    let mut values = Vec::new();
    let mut coverage = Coverage::default();
    let (mut page, mut reads) = (start, 0);
    loop {
        let result = read(page).await?;
        let full = result.items.len() == PAGE as usize;
        values.extend(result.items.into_iter().map(|item| (page, item)));
        coverage.read.insert(page);
        reads += 1;
        match result.next_page {
            None => { state.done = if full { page } else { page - 1 }; state.caught_up = true; coverage.tail = Some(page); break; },
            Some(next) if reads < TAIL_PAGES => page = next,
            Some(_) => { state.done = page; break; },
        }
    }
    let older = start - 1;
    if refresh > 0 && older > 0 {
        let count = refresh.min(older);
        let first = u32::try_from(now_ms.div_euclid(60_000).saturating_mul(i64::from(count)).rem_euclid(i64::from(older))).unwrap_or(0);
        for offset in 0..count {
            let page = 1 + (first + offset) % older;
            values.extend(read(page).await?.items.into_iter().map(|item| (page, item)));
            coverage.read.insert(page);
        }
    }
    Ok((values, reported, coverage))
}
fn emit(cursor: &mut Cursor, previous: bool, events: &mut Vec<NativeReviewEvent>, key: String, class: EventClass, summary: String, link: Option<String>, needs_action: bool) {
    // Leave overflow identities unseen so the next sweep delivers the remainder.
    if (previous || needs_action) && events.len() >= 128 { return; }
    let key = if key.len() > 256 { hash(&[&key]) } else { key };
    let summary = summary.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(256).collect();
    let link = link.filter(|url| url.len() <= 2048 && (url.starts_with("https://") || url.starts_with("http://")) && !url.chars().any(char::is_control));
    if cursor.seen.insert(key.clone()) && (previous || needs_action) {
        events.push(NativeReviewEvent { key, class, summary, link, needs_action });
    }
}

/// Reads through the shared scoped requester; no credentials, timers or durable bodies.
/// `previous` is the last successfully committed cursor. A failed sweep never advances it.
/// Watches native CI on a persistent branch or tag target, without a review.
pub async fn read_ci_native(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, git_ref: &str, previous: Option<&Value>, cancel: &CancellationToken) -> Result<NativeReviewObservation> {
    if git_ref.is_empty() || git_ref.len() > 1024 || git_ref.chars().any(char::is_control) { return Err(input("Select a bounded native git ref.")); }
    let mut ci = crate::forge_ci::read(client, context, &ForgeCiRequest { selection: ForgeCiSelection { git_ref: Some(git_ref.into()), ..Default::default() }, include_retried: false, offline: false }, cancel).await?;
    // A plain GitLab ref has no merge request rules. For this watch, its newest
    // pipeline (always gated below) and its commit statuses are the complete
    // evidence, whatever the project's merge setting reports to CI reads.
    if client.origin().provider == ForgeKind::Gitlab && ci.selection.review.is_none() { ci.requirements.complete = ci.complete; }
    ci_native_observation(&ci, previous)
}

/// Watches only the selected native pipeline; never resolves newest-on-ref.
pub async fn read_run_native(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, run: &ForgeResourceHandle, previous: Option<&Value>, cancel: &CancellationToken) -> Result<NativeReviewObservation> {
    resources::validate_handle(client.origin(), context, run)?;
    if run.kind != ForgeResourceKind::Pipeline { return Err(input("Select an exact native pipeline.")); }
    let ci = crate::forge_ci::read_exact_run(client, context, run, cancel).await?;
    if !ci.selected_run.as_ref().is_some_and(|selected| selected.handle.same_resource(run)) { return Err(failed("The exact selected pipeline is unavailable.")); }
    ci_native_observation(&ci, previous)
}

/// Actual pipeline success, independent of the repository's required-check policy.
pub async fn read_pipeline_native(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, target: &WatchTarget, previous: Option<&Value>, cancel: &CancellationToken) -> Result<NativeReviewObservation> {
    let selection=match target {
        WatchTarget::Review {handle,..}=>ForgeCiSelection {review:Some(handle.clone()),..Default::default()},
        WatchTarget::GitRef {repository,git_ref} if repository==&context.repository=>ForgeCiSelection {git_ref:Some(git_ref.clone()),..Default::default()},
        WatchTarget::Ci {handle}=>ForgeCiSelection {run:Some(handle.clone()),..Default::default()},
        _=>return Err(input("Pipeline-success requires a review, git ref or exact pipeline in this repository.")),
    };
    let ci=crate::forge_ci::read_pipeline_watch(client,context,selection,cancel).await?;
    pipeline_observation(&ci,client.origin().provider,previous)
}

fn pipeline_observation(ci:&ForgeCiObservation,provider:ForgeKind,previous:Option<&Value>)->Result<NativeReviewObservation> {
    if !ci.complete {return Err(failed("Pipeline watch requires complete current run evidence."));}
    let head=ci.selection.sha.as_deref().ok_or_else(||failed("Pipeline watch head is unavailable."))?;
    if !matches!(head.len(),40|64) || !head.bytes().all(|b|b.is_ascii_hexdigit()) {return Err(failed("Pipeline watch head is invalid."));}
    let mut cursor:Cursor=match previous {Some(value) if !value.is_null()=>serde_json::from_value(value.clone()).map_err(|_|input("Invalid native watch cursor."))?,_=>Cursor::default()};
    prune_heads(&mut cursor,head);
    let (green,pipeline_failed,needs_action,status,conclusion,pipeline_link)=if let Some(run)=&ci.selected_run {
        if run.sha!=head || run.attempt!=run.latest_attempt {return Err(failed("Pipeline watch cannot observe an obsolete run attempt."));}
        if ci.current_run.as_ref().is_some_and(|current|!current.same_resource(&run.handle)) {return Err(failed("Pipeline watch cannot observe a superseded run."));}
        let (success,failure,attention)=pipeline_verdict(provider,&run.status,run.conclusion.as_deref());
        (success,failure,attention,run.status.as_str(),run.conclusion.as_deref().unwrap_or(""),Some(run.handle.web_url.clone()))
    } else {(false,false,true,"missing","",None)};
    let attempt=run_attempt(ci);
    let checks_digest=hash(&["pipeline-success",head,ci.review_head_sha.as_deref().unwrap_or(""),&attempt,status,conclusion]);
    let mut events=Vec::new();
    if cursor.checks_digest!=checks_digest {
        let summary=match &ci.selected_run {
            Some(run)=>format!("Pipeline {}: {}{}",resource_id(&run.handle),compact(status),if conclusion.is_empty() {String::new()}else{format!(" ({})",compact(conclusion))}),
            None=>format!("No pipeline found for {}",&head[..7]),
        };
        events.push(NativeReviewEvent {key:format!("pipeline:{checks_digest}"),class:EventClass::CiState,summary,link:pipeline_link.clone(),needs_action});
    }
    cursor.checks_digest=checks_digest.clone();
    let cursor=serde_json::to_value(cursor).map_err(|_|failed("Invalid pipeline watch cursor."))?;
    if serde_json::to_vec(&cursor).map_err(|_|failed("Invalid pipeline watch cursor."))?.len()>256*1024 {return Err(failed("Pipeline watch cursor exceeded its byte limit."));}
    Ok(NativeReviewObservation {head:head.into(),cursor,checks_digest,green,pipeline_failed,pipeline_link,unresolved_threads:0,behind:false,dirty:false,merged:false,closed:false,events})
}

/// Success is stricter than check readiness: neutral/skipped are not a successful run.
fn pipeline_verdict(provider:ForgeKind,status:&str,conclusion:Option<&str>)->(bool,bool,bool) {
    let state=match provider {
        ForgeKind::Github if status=="completed"=>conclusion.unwrap_or("unknown"),
        ForgeKind::Github=>status,
        ForgeKind::Gitlab=>status,
    };
    match state {
        "success" if provider==ForgeKind::Gitlab || status=="completed"=>(true,false,false),
        "failed"|"failure"|"error"|"timed_out"|"startup_failure"|"canceled"|"cancelled"=>(false,true,true),
        "created"|"pending"|"preparing"|"running"|"queued"|"in_progress"|"requested"|"scheduled"|"waiting_for_resource"=>(false,false,false),
        _=>(false,false,true),
    }
}

/// Native identity of a CI run or job.
fn resource_id(handle: &ForgeResourceHandle) -> &str {
    match &handle.resource { ForgeResourceId::Github { id, .. } | ForgeResourceId::Gitlab { id, .. } => id, _ => "" }
}
/// The selected run's attempt. GitHub numbers re-runs; GitLab keeps the
/// pipeline and replaces each retried job, so its current jobs name the attempt.
fn run_attempt(ci: &ForgeCiObservation) -> String {
    let Some(run) = &ci.selected_run else { return "-".into() };
    match run.attempt {
        Some(attempt) => format!("{}.{attempt}", resource_id(&run.handle)),
        None => {
            let jobs: BTreeSet<&str> = ci.jobs.iter().chain(ci.bridges.iter().map(|b| &b.job)).filter(|j| !j.retried).map(|j| resource_id(&j.handle)).collect();
            format!("{}.{}", resource_id(&run.handle), &hash(&jobs.into_iter().collect::<Vec<_>>())[..16])
        }
    }
}

fn ci_native_observation(ci: &ForgeCiObservation, previous: Option<&Value>) -> Result<NativeReviewObservation> {
    if !ci.complete || !ci.requirements.complete { return Err(failed("CI watch requires complete current check evidence.")); }
    let head = ci.selection.sha.as_deref().or_else(|| ci.selected_run.as_ref().map(|r| r.sha.as_str())).ok_or_else(|| failed("CI watch head is unavailable."))?.to_owned();
    if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(failed("CI watch head is invalid.")); }
    let mut cursor: Cursor = match previous { Some(v) if !v.is_null() => serde_json::from_value(v.clone()).map_err(|_| input("Invalid native watch cursor."))?, _ => Cursor::default() };
    prune_heads(&mut cursor, &head);
    let baseline = previous.is_some_and(|v| !v.is_null());
    // Failure and summary keys hold the run attempt: a retry on the same head
    // that fails again is a new failure, so a restarted watch reaches `Failed`.
    let attempt = run_attempt(ci);
    let mut events = Vec::new();
    let mut checks: BTreeMap<String, (&str, Option<String>)> = BTreeMap::new();
    for c in &ci.checks {
        if c.sha != head { return Err(failed("CI watch check belongs to an obsolete head.")); }
        if c.ci_job == Some(true) && ci.jobs.iter().any(|j| matches!(&j.handle.resource, ForgeResourceId::Gitlab { id, .. } if id == &c.id) && (j.allow_failure || j.retried)) { continue; }
        let state = bucket(&c.status, c.conclusion.as_deref());
        let rank = |b| match b { "fail" => 3, "pending" => 2, _ => 1 };
        if checks.get(&c.name).is_none_or(|(old, _)| rank(state) > rank(old)) { checks.insert(c.name.clone(), (state, c.web_url.clone())); }
    }
    if let Some(run) = &ci.selected_run {
        if run.sha != head || run.attempt != run.latest_attempt { return Err(failed("CI watch cannot observe an obsolete run attempt.")); }
        for job in ci.jobs.iter().chain(ci.bridges.iter().map(|b| &b.job)) {
            if job.retried || job.allow_failure { continue; }
            if !job.run.same_resource(&run.handle) || job.attempt != run.attempt { return Err(failed("CI watch job belongs to another run attempt.")); }
            checks.entry(job.name.clone()).or_insert((bucket(&job.status, job.conclusion.as_deref()), None));
        }
        // A run can fail before scheduling a job; its native status must still wake.
        checks.insert("pipeline".into(), (bucket(&run.status, run.conclusion.as_deref()), None));
    }
    let mut gate: BTreeSet<String> = if ci.requirements.checks.is_empty() { checks.keys().filter(|n| bot(n).is_none()).cloned().collect() } else { ci.requirements.checks.iter().filter(|r| bot(&r.name) != Some("coderabbit")).map(|r| r.name.clone()).collect() };
    if ci.selected_run.is_some() { gate.insert("pipeline".into()); }
    let green = !gate.is_empty() && gate.iter().all(|name| checks.get(name).is_some_and(|(state, _)| *state == "pass"));
    for name in &gate {
        if let Some(("fail", link)) = checks.get(name) { emit(&mut cursor, true, &mut events, format!("fail:{head}:{attempt}:{name}:{}", link.as_deref().unwrap_or_default()), EventClass::CiState, format!("required check failed: {}", compact(name)), link.clone(), true); }
    }
    let snapshot: Vec<_> = checks.iter().filter(|(n, _)| bot(n) != Some("coderabbit")).map(|(name, (state, _))| (name, state)).collect();
    let checks_digest = hash(&[&head, &serde_json::to_string(&snapshot).map_err(|_| failed("Invalid CI snapshot."))?]);
    if (!baseline || cursor.checks_digest == checks_digest) && !gate.is_empty() && gate.iter().all(|n| checks.get(n).is_some_and(|(b, _)| *b != "pending")) && snapshot.iter().all(|(_, state)| **state != "pending") {
        emit(&mut cursor, baseline, &mut events, format!("checks:{head}:{attempt}"), EventClass::CiState, format!("checks finished on {}: {}", &head[..7], checks.iter().map(|(n, (s, _))| format!("{} {s}", compact(n))).collect::<Vec<_>>().join(", ")), None, false);
    }
    cursor.checks_digest = checks_digest.clone();
    let cursor = serde_json::to_value(cursor).map_err(|_| failed("Invalid CI cursor."))?;
    if serde_json::to_vec(&cursor).map_err(|_| failed("Invalid CI cursor."))?.len() > 256 * 1024 { return Err(failed("CI watch cursor exceeded its byte limit.")); }
    Ok(NativeReviewObservation { head, cursor, checks_digest, green, pipeline_failed:false, pipeline_link:None, unresolved_threads: 0, behind: false, dirty: false, merged: false, closed: false, events })
}

/// Drops keys bound to earlier heads; comment, review, thread and base keys stay.
fn prune_heads(cursor: &mut Cursor, head: &str) {
    cursor.seen.retain(|key| !PER_HEAD.iter().any(|prefix| key.starts_with(prefix)) || key.contains(head));
}

/// `ready`: the watch waits for `ready`, so BEHIND and unresolved threads block it
/// and need action. `now_ms` rotates the re-read of older collection pages.
pub async fn read_native(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, handle: &ForgeResourceHandle, previous: Option<&Value>, ready: bool, now_ms: i64, cancel: &CancellationToken) -> Result<NativeReviewObservation> {
    resources::validate_handle(client.origin(), context, handle)?;
    if handle.kind != ForgeResourceKind::Review { return Err(input("Native watch requires a review.")); }
    let mut cursor: Cursor = match previous { Some(v) if !v.is_null() => serde_json::from_value(v.clone()).map_err(|_| input("Invalid native watch cursor."))?, _ => Cursor::default() };
    let baseline = previous.is_some_and(|v| !v.is_null());
    let resolved = crate::origins::resolve_repository(client, crate::origins::RepositorySelector::Stable(context.repository.id.clone()), cancel).await?;
    if resolved.repository.repository != context.repository { return Err(input("Watch repository changed.")); }
    let github = client.origin().provider == ForgeKind::Github;
    let base = match &context.repository.id {
        StableRepositoryId::Github { .. } => { let (owner, name) = resolved.repository.path.split_once('/').ok_or_else(|| input("Invalid repository path."))?; format!("repos/{}/{}", encode(owner), encode(name)) },
        StableRepositoryId::Gitlab { project_id } => format!("projects/{project_id}"),
    };
    let number = match &handle.resource { ForgeResourceId::Github { number: Some(n), .. } | ForgeResourceId::Gitlab { number: Some(n), .. } => n, _ => return Err(input("Review number is unavailable.")) };
    let review_path = if github { format!("{base}/pulls/{number}") } else { format!("{base}/merge_requests/{number}") };
    let review = object(client, review_path.clone(), cancel).await?;
    let head = if github { text(&review["head"], "sha") } else { text(&review, "sha") };
    if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(failed("Review head is unavailable.")); }
    prune_heads(&mut cursor, &head);
    let link = text(&review, if github { "html_url" } else { "web_url" });
    let state = text(&review, "state");
    let (merged, closed) = terminal_state(&review);
    let mut events = Vec::new();
    if merged || closed {
        emit(&mut cursor, true, &mut events, format!("terminal:{state}:{merged}"), EventClass::ReviewState, if merged { "merged".into() } else { "closed without merging".into() }, Some(link), true);
        return Ok(NativeReviewObservation { head: head.clone(), cursor: serde_json::to_value(cursor).map_err(|_| failed("Invalid cursor."))?, checks_digest: hash(&[&head, &state]), green: false, pipeline_failed:false, pipeline_link:None, unresolved_threads: 0, behind: false, dirty: false, merged, closed, events });
    }
    let ci = crate::forge_ci::read(client, context, &ForgeCiRequest { selection: ForgeCiSelection { review: Some(handle.clone()), ..Default::default() }, include_retried: false, offline: false }, cancel).await?;
    check_facts(&ci, &head)?;
    if !ci.requirements.complete { return Err(failed("Required check evidence is incomplete.")); }
    let mut checks: BTreeMap<String, (&str, Option<String>)> = BTreeMap::new();
    for c in &ci.checks {
        if c.ci_job == Some(true) && ci.jobs.iter().any(|j| matches!(&j.handle.resource, ForgeResourceId::Gitlab { id, .. } if id == &c.id) && (j.allow_failure || j.retried)) { continue; }
        let b = bucket(&c.status, c.conclusion.as_deref());
        let rank = |b| match b { "fail" => 3, "pending" => 2, _ => 1 };
        if checks.get(&c.name).is_none_or(|(old, _)| rank(b) > rank(old)) { checks.insert(c.name.clone(), (b, c.web_url.clone())); }
    }
    for job in ci.jobs.iter().chain(ci.bridges.iter().map(|b| &b.job)).filter(|j| !j.retried && !j.allow_failure) {
        let b = bucket(&job.status, job.conclusion.as_deref());
        checks.entry(job.name.clone()).or_insert((b, None));
    }
    if ci.requirements.pipeline_required == Some(true) {
        let state = ci.selected_run.as_ref().map(|r| bucket(&r.status, r.conclusion.as_deref())).unwrap_or("pending");
        checks.insert("required pipeline".into(), (state, None));
    }
    let mut gate: BTreeSet<String> = ci.requirements.checks.iter().map(|c| c.name.clone()).collect();
    if ci.requirements.pipeline_required == Some(true) { gate.insert("required pipeline".into()); }
    // Native policy, not the presence of a particular review bot, defines required CI.
    // A complete empty requirement set is green; unknown requirements never are.
    let green = crate::forge_ci::summary(&ci) == Some(noli_ui_api::ChecksState::Passing);
    for name in &gate {
        if let Some(("fail", url)) = checks.get(name) { emit(&mut cursor, true, &mut events, format!("fail:{head}:{name}:{}", url.as_deref().unwrap_or_default()), EventClass::CiState, format!("required check failed: {}", compact(name)), url.clone(), true); }
    }
    let snapshot: Vec<_> = checks.iter().filter(|(n, _)| bot(n) != Some("coderabbit")).map(|(n, (b, _))| (n, b)).collect();
    let checks_digest = hash(&[&head, &serde_json::to_string(&snapshot).map_err(|_| failed("Invalid checks snapshot."))?]);
    if (!baseline || cursor.checks_digest == checks_digest) && !gate.is_empty() && gate.iter().all(|n| checks.get(n).is_some_and(|(b, _)| *b != "pending")) && snapshot.iter().all(|(_, b)| **b != "pending") {
        emit(&mut cursor, baseline, &mut events, format!("checks:{head}"), EventClass::CiState, format!("checks finished on {}: {}", &head[..7], checks.iter().map(|(n, (b, _))| format!("{} {b}", compact(n))).collect::<Vec<_>>().join(", ")).chars().take(512).collect(), Some(link.clone()), false);
    }
    cursor.checks_digest = checks_digest.clone();
    let viewer = object(client, if github { "user".into() } else { "user".into() }, cancel).await?;
    let login_key = if github { "login" } else { "username" };
    let mine = [text(&review[if github { "user" } else { "author" }], login_key), text(&viewer, login_key)];
    let pages_before = cursor.pages.clone();
    let collect = |name: &str, cursor: &mut Cursor| cursor.pages.remove(name).unwrap_or_default();
    // Each collection reports items as changes only once its tail was read; the
    // first polls of a long review record its history silently.
    let (comments, comments_reported, reviews, reviews_reported, threads, threads_reported, threads_complete, coverage) = if github {
        let mut state = collect("comments", &mut cursor);
        let (comments, reported, _) = collection(client, format!("{base}/issues/{number}/comments"), &mut state, REFRESH_PAGES, now_ms, cancel).await?;
        let comments: Vec<Value> = comments.into_iter().map(|(_, item)| item).collect();
        cursor.pages.insert("comments".into(), state);
        let comments_reported = baseline && reported;
        let mut state = collect("reviews", &mut cursor);
        let (reviews, reported, _) = collection(client, format!("{review_path}/reviews"), &mut state, 0, now_ms, cancel).await?;
        let reviews: Vec<Value> = reviews.into_iter().map(|(_, item)| item).collect();
        cursor.pages.insert("reviews".into(), state);
        let reviews_reported = baseline && reported;
        let (owner, name) = resolved.repository.path.split_once('/').ok_or_else(|| input("Invalid repository path."))?;
        let query = "query($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,name:$name){pullRequest(number:$number){reviewThreads(first:100){pageInfo{hasNextPage} nodes{isResolved path line comments(first:100){pageInfo{hasNextPage} nodes{id url author{login} body}}}}}}}";
        let response = client.request(ApiRequest::graphql_query(query, serde_json::json!({"owner":owner,"name":name,"number":number.parse::<u64>().map_err(|_| input("Invalid review number."))?}), 100)?, cancel).await?;
        if response.status != 200 || response.truncation.is_some() { return Err(failed("Review threads are incomplete.")); }
        let value: Value = response.json()?;
        if value["errors"].as_array().is_some_and(|e| !e.is_empty()) { return Err(failed("Review thread query failed.")); }
        let connection = &value["data"]["repository"]["pullRequest"]["reviewThreads"];
        if connection["pageInfo"]["hasNextPage"].as_bool() != Some(false) { return Err(unsupported("The review has more than 100 threads, so this watch cannot observe them completely.")); }
        // Every thread is read on each poll: they carry no page.
        let threads = connection["nodes"].as_array().ok_or_else(|| failed("Review threads unavailable."))?.iter().map(|thread| (0, thread.clone())).collect::<Vec<_>>();
        (comments, comments_reported, reviews, reviews_reported, threads, baseline, true, None)
    } else {
        // Every GitLab note belongs to a discussion; an individual note is a
        // top-level comment. System notes ("added commits", approvals) are
        // discussions too, which is why the collection is read incrementally.
        let mut state = collect("discussions", &mut cursor);
        let (discussions, reported, coverage) = collection(client, format!("{review_path}/discussions"), &mut state, REFRESH_PAGES, now_ms, cancel).await?;
        let complete = state.caught_up;
        cursor.pages.insert("discussions".into(), state);
        let reported = baseline && reported;
        let (individual, threads): (Vec<_>, Vec<_>) = discussions.into_iter().partition(|(_, d)| d["individual_note"].as_bool() == Some(true));
        let comments = individual.iter().filter_map(|(_, d)| d["notes"].get(0).cloned()).collect::<Vec<_>>();
        (comments, reported, Vec::new(), reported, threads, reported, complete, Some(coverage))
    };
    let mut read_unresolved = BTreeSet::new();
    let mut read_threads = BTreeSet::new();
    for (page, thread) in &threads {
        let (nodes, unresolved) = thread_nodes(github, thread)?;
        if let Some(first) = nodes.first() {
            let id = first["id"].to_string();
            if unresolved { read_unresolved.insert(id.clone()); }
            if coverage.is_some() { cursor.thread_pages.insert(id.clone(), *page); }
            read_threads.insert(id.clone());
            let prior = cursor.threads.insert(id.clone(), unresolved);
            if prior == Some(true) && !unresolved {
                emit(&mut cursor, threads_reported, &mut events, format!("resolved:{id}"), EventClass::ReviewState, "review thread resolved".into(), Some(link.clone()), false);
            }
        }
        for (index, node) in nodes.iter().enumerate() {
            let author = text(&node["author"], login_key);
            if mine.contains(&author) || node["system"].as_bool() == Some(true) { continue; }
            let id = node["id"].to_string();
            let location = if github { format!("{}:{}", text(thread, "path"), thread["line"]) } else { format!("{}:{}", text(&node["position"], "new_path"), node["position"]["new_line"]) };
            let url = if github { text(node, "url") } else { format!("{link}#note_{}", node["id"]) };
            emit(&mut cursor, threads_reported, &mut events, if github { format!("thread:{id}") } else { format!("comment:{id}") }, EventClass::Comment, format!("{} from {} on {}", if index == 0 { "new thread" } else { "thread reply" }, compact(&author), compact(&location)), Some(url), false);
        }
    }
    // GitHub returns every thread on each poll; GitLab threads accumulate as
    // their pages are read, so the cursor holds the complete resolution state.
    // A GitLab thread missing from its fully re-read page was deleted.
    if let Some(coverage) = &coverage {
        let gone: Vec<String> = cursor.thread_pages.iter().filter(|(id, page)| !read_threads.contains(*id) && coverage.gone(**page)).map(|(id, _)| id.clone()).collect();
        for id in gone { cursor.threads.remove(&id); cursor.thread_pages.remove(&id); }
    }
    let unresolved_ids: BTreeSet<String> = if github { read_unresolved } else { cursor.threads.iter().filter(|(_, unresolved)| **unresolved).map(|(id, _)| id.clone()).collect() };
    // Unread discussion pages could hold unresolved threads: `ready` waits for the complete set.
    let unresolved_threads = u32::try_from(unresolved_ids.len()).unwrap_or(u32::MAX).max(u32::from(!threads_complete));
    for node in &comments {
        let author = text(&node[if github { "user" } else { "author" }], login_key);
        if !comment_allowed(github, node, &mine) { continue; }
        emit(&mut cursor, comments_reported, &mut events, format!("comment:{}", node["id"]), EventClass::Comment, format!("comment from {}", compact(&author)), Some(if github { text(node, "html_url") } else { format!("{link}#note_{}", node["id"]) }), false);
    }
    for node in &reviews {
        let author = text(&node["user"], "login");
        if review_allowed(node, &mine) {
            emit(&mut cursor, reviews_reported, &mut events, format!("review:{}", node["id"]), EventClass::ReviewState, format!("review from {} ({})", compact(&author), compact(&text(node, "state"))), Some(text(node, "html_url")), false);
        }
    }
    for name in ["greptile", "macroscope", "coderabbit"] {
        let own: Vec<_> = checks.iter().filter(|(n, _)| bot(n) == Some(name)).collect();
        let summaries: Vec<_> = comments.iter().filter(|n| bot(&text(&n[if github { "user" } else { "author" }], login_key)) == Some(name)).collect();
        let states: Vec<_> = own.iter().map(|(_, (state, _))| *state).collect();
        let key = format!("bot:{name}:{head}");
        let was_done = cursor.seen.contains(&key);
        // A bot that finished on this head stays finished, even when its summary
        // is on an older page this poll did not re-read.
        let done = was_done || bot_finished(name, &head, &states, &reviews, &summaries);
        if done {
            let detail = summaries.iter().map(|s| verdict(&text(s, "body"))).find(|v| !v.is_empty()).unwrap_or_default();
            emit(&mut cursor, baseline, &mut events, key, EventClass::ReviewState, format!("{name} finished on {}{}{}", &head[..7], if detail.is_empty() { String::new() } else { format!(": {detail}") }, if name == "coderabbit" { " (advisory, not waited on)" } else { "" }), Some(link.clone()), false);
        }
        if name != "coderabbit" {
            for s in summaries {
                if baseline && events.len() >= 128 { continue; }
                let id = s["id"].to_string();
                let digest = summary_digest(&text(s, "body"));
                let old = cursor.summaries.insert(id.clone(), digest.clone());
                if was_done && old.as_ref().is_some_and(|old| old != &digest) { emit(&mut cursor, baseline, &mut events, format!("summary:{id}:{digest}"), EventClass::ReviewState, format!("{name} summary changed on {}: {}", &head[..7], verdict(&text(s, "body"))), Some(if github { text(s, "html_url") } else { format!("{link}#note_{}", s["id"]) }), false); }
            }
        }
    }
    // Blockers fire once per head on entering the blocked state: their keys hold
    // the head, so a flap (BEHIND, then unknown, then BEHIND) does not repeat.
    let (behind, dirty) = merge_flags(github, &review);
    if dirty { emit(&mut cursor, true, &mut events, format!("merge:DIRTY:{head}"), EventClass::ReviewConflict, "merge state is DIRTY".into(), Some(link.clone()), true); }
    // BEHIND blocks only `ready`. Other watches report it as a change, and a
    // branch that was already behind when armed is their baseline.
    if behind { emit(&mut cursor, baseline, &mut events, format!("merge:BEHIND:{head}"), EventClass::ReviewConflict, "merge state is BEHIND".into(), Some(link.clone()), ready); }
    // Unresolved threads block only `ready`, and wake it only when their count
    // rises on this head; resolving them one by one wakes nothing.
    let earlier = if cursor.unresolved_head == head { cursor.unresolved } else { 0 };
    if ready && threads_complete && unresolved_threads > earlier {
        let ids: Vec<&str> = unresolved_ids.iter().map(String::as_str).collect();
        emit(&mut cursor, true, &mut events, format!("unresolved:{head}:{}", hash(&ids)), EventClass::ReviewState, format!("blocked by {unresolved_threads} unresolved threads on {}", &head[..7]), Some(link.clone()), true);
    }
    if threads_complete { cursor.unresolved_head = head.clone(); cursor.unresolved = unresolved_threads; }
    // GitHub's pull `base.sha` is the base when the pull request was last
    // updated, not the branch tip (github.com/orgs/community/discussions/59677),
    // so base movement reads the base branch itself, as GitLab does.
    let base_sha = if github {
        let branch = object(client, format!("{base}/branches/{}", encode(&text(&review["base"], "ref"))), cancel).await?;
        text(&branch["commit"], "sha")
    } else {
        let branch = object(client, format!("{base}/repository/branches/{}", encode(&text(&review, "target_branch"))), cancel).await?;
        text(&branch["commit"], "id")
    };
    if baseline && !cursor.base.is_empty() && !base_sha.is_empty() && cursor.base != base_sha {
        let pr_files: Vec<Value> = if github { pages(client, format!("{review_path}/files"), cancel).await? } else {
            let changes = object(client, format!("{review_path}/changes"), cancel).await?;
            if changes["overflow"].as_bool() == Some(true) { return Err(failed("Review file comparison is incomplete.")); }
            changes["changes"].as_array().cloned().ok_or_else(|| failed("Review files unavailable."))?
        };
        let compare = object(client, if github { format!("{base}/compare/{}...{}", encode(&cursor.base), encode(&base_sha)) } else { format!("{base}/repository/compare?from={}&to={}&straight=true", encode(&cursor.base), encode(&base_sha)) }, cancel).await?;
        if compare["compare_timeout"].as_bool() == Some(true) || compare["compare_same_ref"].as_bool() == Some(true) { return Err(failed("Base comparison is incomplete.")); }
        let moved = compare[if github { "files" } else { "diffs" }].as_array().ok_or_else(|| failed("Base comparison files unavailable."))?;
        if moved.len() >= 300 { return Err(failed("Base comparison exceeds its complete-file bound.")); }
        let files = file_names(github, &pr_files); let changed = file_names(github, moved);
        let overlap: Vec<_> = files.intersection(&changed).collect();
        if !overlap.is_empty() { emit(&mut cursor, baseline, &mut events, format!("base:{base_sha}"), EventClass::ReviewState, format!("base moved to {} and touches files in this PR: {}", base_sha.chars().take(7).collect::<String>(), overlap.into_iter().take(5).map(|s| compact(s)).collect::<Vec<_>>().join(", ")), Some(link.clone()), false); }
    }
    // Events left over the 128 bound stay unseen; re-read their pages next poll.
    if events.len() < 128 { cursor.base = base_sha; } else { cursor.pages = pages_before; }
    if cursor.seen.len() > 2048 || cursor.summaries.len() > 800 || cursor.threads.len() > 800 { return Err(unsupported("The review has more conversation than this watch can track.")); }
    let after = object(client, review_path, cancel).await?;
    let after_head = if github { text(&after["head"], "sha") } else { text(&after, "sha") };
    if after_head != head || after["updated_at"] != review["updated_at"] || after["state"] != review["state"] { return Err(ForgeError::Conflict("Review changed during native observation.".into())); }
    let cursor = serde_json::to_value(cursor).map_err(|_| failed("Invalid native watch cursor."))?;
    if serde_json::to_vec(&cursor).map_err(|_| failed("Invalid native watch cursor."))?.len() > 256 * 1024 { return Err(unsupported("The review has more conversation than this watch can track.")); }
    Ok(NativeReviewObservation { head, cursor, checks_digest, green, pipeline_failed:false, pipeline_link:None, unresolved_threads, behind, dirty, merged, closed, events })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    #[test]
    fn github_and_gitlab_check_states_share_pending_failure_and_success_semantics() {
        for state in ["queued", "in_progress", "pending", "running", "created", "manual", "blocked"] {
            assert_eq!(bucket(state, None), "pending", "{state}");
        }
        for state in ["failure", "failed", "error", "timed_out", "action_required", "cancelled", "canceled"] {
            assert_eq!(bucket(state, None), "fail", "{state}");
        }
        for state in ["success", "passed", "skipped", "neutral"] {
            assert_eq!(bucket(state, None), "pass", "{state}");
        }
        assert_eq!(bucket("completed", Some("success")), "pass");
        assert_eq!(bucket("completed", Some("failure")), "fail");
    }

    #[test]
    fn provider_bot_fixtures_identify_both_gates_and_advisory_checks() {
        for (name, expected) in [("greptile-app[bot]", Some("greptile")), ("Macroscope", Some("macroscope")), ("CodeRabbit / review", Some("coderabbit")), ("test", None)] {
            assert_eq!(bot(name), expected);
        }
        assert_eq!(verdict("long provider body\nConfidence score: 4/5\nmore details"), "Confidence score: 4/5");
        assert_eq!(verdict("## Verdict: clean\nnot retained"), "## Verdict: clean");
        assert!(verdict("arbitrary provider body").is_empty());
    }

    #[test]
    fn conversational_fixtures_baseline_and_comment_edits_do_not_replay() {
        for provider in ["github", "gitlab"] {
            let mut cursor = Cursor::default();
            let mut events = Vec::new();
            for kind in ["comment", "review", "thread", "reply"] {
                let key = format!("{provider}:{kind}:17");
                emit(&mut cursor, false, &mut events, key.clone(), EventClass::Comment, "original".into(), None, false);
                emit(&mut cursor, true, &mut events, key, EventClass::Comment, "edited body".into(), None, false);
            }
            assert!(events.is_empty());
            let saved = serde_json::to_value(&cursor).unwrap();
            assert!(!saved.to_string().contains("body"));
            let mut restored: Cursor = serde_json::from_value(saved).unwrap();
            emit(&mut restored, true, &mut events, format!("{provider}:reply:18"), EventClass::Comment, "thread reply from reviewer".into(), Some("https://forge.example/reply/18".into()), false);
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].link.as_deref(), Some("https://forge.example/reply/18"));
        }
    }

    #[test]
    fn actionable_fixtures_are_delivered_on_first_observation_and_deduplicated() {
        for key in ["fail:head:required-check", "merge:DIRTY:head", "merge:BEHIND:head", "unresolved:head:1", "terminal:merged", "terminal:closed"] {
            let mut cursor = Cursor::default();
            let mut events = Vec::new();
            emit(&mut cursor, false, &mut events, key.into(), EventClass::ReviewState, key.into(), Some("https://forge.example/pr/1".into()), true);
            emit(&mut cursor, true, &mut events, key.into(), EventClass::ReviewState, key.into(), None, true);
            assert_eq!(events.len(), 1);
            assert!(events[0].needs_action);
        }
    }

    #[test]
    fn provider_comment_filters_and_merge_blockers() {
        let mine = ["author".into(), "viewer".into()];
        for github in [true, false] {
            let user = if github { "user" } else { "author" };
            let login = if github { "login" } else { "username" };
            for name in ["author", "viewer", "github-actions[bot]", "vercel[bot]", "greptile"] {
                let mut node = json!({"body":"a comment"});
                node[user] = json!({login:name});
                assert!(!comment_allowed(github, &node, &mine), "{name}");
            }
            let mut human = json!({"body":"a comment"});
            human[user] = json!({login:"reviewer"});
            assert!(comment_allowed(github, &human, &mine));
            human["system"] = json!(true);
            assert!(!comment_allowed(github, &human, &mine));
        }
        assert_eq!(merge_flags(true, &json!({"mergeable_state":"behind"})), (true, false));
        assert_eq!(merge_flags(true, &json!({"mergeable_state":"dirty"})), (false, true));
        assert_eq!(merge_flags(false, &json!({"detailed_merge_status":"need_rebase"})), (true, false));
        assert_eq!(merge_flags(false, &json!({"has_conflicts":true})), (false, true));
        assert_eq!(merge_flags(false, &json!({"detailed_merge_status":"mergeable"})), (false, false));
        for github in [true, false] {
            let field = if github { "filename" } else { "new_path" };
            let original = file_names(github, &[json!({field:"src/a.rs"})]);
            assert!(original.is_disjoint(&file_names(github, &[json!({field:"src/b.rs"})])));
            assert!(!original.is_disjoint(&file_names(github, &[json!({field:"src/a.rs"})])));
        }
    }

    #[test]
    fn bot_completion_is_head_bound_without_checks() {
        let head = "a".repeat(40);
        for name in ["greptile", "macroscope", "coderabbit"] {
            assert!(!bot_finished(name, &head, &[], &[], &[]));
            assert!(!bot_finished(name, &head, &["pending"], &[], &[]));
            assert!(bot_finished(name, &head, &["pass"], &[], &[]));
            let old = json!({"user":{"login":name},"commit_id":"b".repeat(40)});
            assert!(!bot_finished(name, &head, &[], &[old], &[]));
            let current = json!({"user":{"login":name},"commit_id":head});
            assert!(bot_finished(name, &head, &[], &[current], &[]));
        }
    }

    #[test]
    fn a_thread_is_gone_only_when_its_page_and_the_page_before_were_read() {
        // Tail pages 4-5 plus page 2 re-read; the tail was reached at page 5.
        let coverage = Coverage { read: BTreeSet::from([2, 4, 5]), tail: Some(5) };
        assert!(coverage.gone(5) && coverage.gone(6) && coverage.gone(7), "pages after the tail are empty");
        assert!(!coverage.gone(4), "an earlier deletion may have shifted it to the unread page 3");
        assert!(!coverage.gone(2) && !coverage.gone(3) && !coverage.gone(1), "unread pages decide nothing");
        assert!(Coverage { read: BTreeSet::from([1]), tail: Some(1) }.gone(1));
        assert!(!Coverage { read: BTreeSet::from([1, 2]), tail: None }.gone(3), "nothing past an unreached tail");
    }

    #[test]
    fn cursor_roundtrip_retains_base_and_bot_summary_digest_without_bodies() {
        let fixture = json!({"base":"old-base-sha","seen":["base:new-base-sha","bot:coderabbit:head","bot:greptile:head","bot:macroscope:head","checks:head"],"summaries":{"17":"summary-digest"},"checks_digest":"checks-digest"});
        let cursor: Cursor = serde_json::from_value(fixture.clone()).unwrap();
        assert_eq!(serde_json::to_value(cursor).unwrap(), fixture);
        assert_ne!(hash(&["old summary"]), hash(&["changed summary"]));
    }
}
