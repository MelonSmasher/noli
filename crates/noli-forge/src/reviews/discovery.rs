//! Native, account-scoped review pages. A page never reads individual reviews.
use std::collections::HashSet;

use noli_ui_api::*;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{bad, boolean, get, graphql, id, input, text, user, valid_sha};
use crate::{ForgeError, origins::{RepositorySelector, resolve_repository}, resources::resource_handle, transport::{ApiRequest, ForgeRequester, request_rest_page}};

type Result<T, E = ForgeError> = std::result::Result<T, E>;

fn valid_decimal(value: &str) -> bool {
    !value.is_empty() && value.len() <= 40 && !value.starts_with('0') && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn valid_repository(repository: &StableRepositoryId) -> bool {
    valid_decimal(repository.provider_id()) && match repository {
        StableRepositoryId::Github { node_id, .. } => !node_id.is_empty() && node_id.len() <= 2048 && !node_id.chars().any(char::is_control),
        StableRepositoryId::Gitlab { .. } => true,
    }
}

fn selection(query: &ForgeReviewDiscoveryRead) -> (ForgeReviewDiscoveryState, u32, Option<&str>) {
    match query {
        ForgeReviewDiscoveryRead::List { state, page, cursor }
        | ForgeReviewDiscoveryRead::Status { state, page, cursor, .. }
        | ForgeReviewDiscoveryRead::SourceBranch { state, page, cursor, .. } => (*state, *page, cursor.as_deref()),
    }
}

fn validate_query(provider: ForgeKind, query: &ForgeReviewDiscoveryRead) -> Result<()> {
    let (_, page, cursor) = selection(query);
    if !(1..=FORGE_REVIEW_DISCOVERY_MAX_PAGES).contains(&page)
        || cursor.is_some_and(|cursor| cursor.is_empty() || cursor.len() > 4096)
        || (provider == ForgeKind::Github && ((page == 1) != cursor.is_none()))
        || (provider == ForgeKind::Gitlab && cursor.is_some()) {
        return Err(input("Review discovery page and cursor are outside their bounded range."));
    }
    if let ForgeReviewDiscoveryRead::SourceBranch { source_repository, branch, .. } = query {
        if source_repository.provider() != provider || !valid_repository(source_repository)
            || branch.is_empty() || branch.len() > 1024 || branch.chars().any(char::is_control) {
            return Err(input("Select an exact source repository and branch."));
        }
    }
    Ok(())
}

fn matches_state(filter: ForgeReviewDiscoveryState, state: ForgeReviewDiscoveryState) -> bool {
    state != ForgeReviewDiscoveryState::All && (filter == ForgeReviewDiscoveryState::All || filter == state)
}

fn source_matches(query: &ForgeReviewDiscoveryRead, item: &ForgeReviewSummary) -> bool {
    match query {
        ForgeReviewDiscoveryRead::SourceBranch { source_repository, branch, .. } => {
            item.source_repository.as_ref() == Some(source_repository) && item.source_branch == *branch
        },
        _ => true,
    }
}

fn github_repository(value: &Value) -> Result<StableRepositoryId> {
    let repository = StableRepositoryId::Github { repository_id: id(value, "databaseId")?, node_id: text(value, "id")?.into() };
    if !valid_repository(&repository) { return Err(bad("Invalid stable source repository identity.")); }
    Ok(repository)
}

fn destination(repository: &ForgeRepository, number: &str, value: &str, github: bool) -> Result<String> {
    let expected = format!("{}/{}/{number}", repository.web_url.trim_end_matches('/'), if github { "pull" } else { "-/merge_requests" });
    if value != expected { return Err(input("Review destination leaves its exact native repository or number.")); }
    Ok(value.into())
}

fn github_summary(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, repository: &ForgeRepository, value: &Value) -> Result<ForgeReviewSummary> {
    if github_repository(&value["repository"])? != context.repository.id { return Err(input("Review page returned another repository.")); }
    let number = id(value, "number")?;
    let state = match text(value, "state")? {
        "OPEN" => ForgeReviewDiscoveryState::Open,
        "CLOSED" => ForgeReviewDiscoveryState::Closed,
        "MERGED" => ForgeReviewDiscoveryState::Merged,
        _ => return Err(bad("Unknown native pull request state.")),
    };
    let source_repository = if value["headRepository"].is_null() { None } else { Some(github_repository(&value["headRepository"])?) };
    let author = if value["author"].is_null() { None } else {
        let author = &value["author"];
        if author["databaseId"].is_null() { None } else { Some(ForgeUser { id: id(author, "databaseId")?, login: text(author, "login")?.into(), display_name: None }) }
    };
    let head = text(value, "headRefOid")?;
    if !valid_sha(head) { return Err(bad("Review head revision is invalid.")); }
    let commits = value["commits"]["nodes"].as_array().filter(|nodes| nodes.len() <= 1).ok_or_else(|| bad("Review check summary exceeds its bound."))?;
    let ci_state = if let Some(commit) = commits.first().map(|node| &node["commit"]) {
        if text(commit, "oid")? != head { return Err(bad("Review checks describe a different head revision.")); }
        commit["statusCheckRollup"]["state"].as_str().map(str::to_owned)
    } else { None };
    Ok(ForgeReviewSummary {
        handle: resource_handle(client.origin(), &context.account, &context.repository.id, ForgeResourceKind::Review,
            ForgeResourceId::Github { id: id(value, "databaseId")?, node_id: Some(text(value, "id")?.into()), number: Some(number.clone()) },
            destination(repository, &number, text(value, "url")?, true)?)?,
        title: text(value, "title")?.into(), state, draft: boolean(value, "isDraft")?, author, source_repository,
        source_branch: text(value, "headRefName")?.into(), target_branch: text(value, "baseRefName")?.into(), head_sha: Some(head.into()),
        updated_ms: crate::parse_time_ms(text(value, "updatedAt")?).ok_or_else(|| bad("Invalid review timestamp."))?,
        ci_state, review_state: value["reviewDecision"].as_str().map(str::to_owned),
    })
}

macro_rules! github_query {
    ($query:literal) => { concat!($query, " fragment NoliReviewSummary on PullRequest { id databaseId number url title state isDraft updatedAt headRefName headRefOid baseRefName reviewDecision author { login ... on User { databaseId } ... on Bot { databaseId } } repository { id databaseId } headRepository { id databaseId } commits(last:1) { nodes { commit { oid statusCheckRollup { state } } } } }") };
}

async fn github(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, repository: &ForgeRepository, query: &ForgeReviewDiscoveryRead, cancel: &CancellationToken) -> Result<(ForgeReviewPage<ForgeReviewSummary>, Option<ForgeUser>)> {
    let (state, page, cursor) = selection(query);
    let (document, variables, pointer, status) = if let ForgeReviewDiscoveryRead::Status { scope, .. } = query {
        // Repository names are provider observations, but must not introduce search qualifiers.
        if !repository.path.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-._/".contains(&byte)) {
            return Err(bad("Invalid repository search path."));
        }
        let scope = match scope { ForgeReviewStatusScope::Authored => "author:@me", ForgeReviewStatusScope::Assigned => "assignee:@me", ForgeReviewStatusScope::ReviewRequested => "review-requested:@me" };
        let state = match state { ForgeReviewDiscoveryState::Open => "is:open", ForgeReviewDiscoveryState::Closed => "is:closed is:unmerged", ForgeReviewDiscoveryState::Merged => "is:merged", ForgeReviewDiscoveryState::All => "" };
        (github_query!("query NoliReviewStatus($search:String!,$after:String) { viewer { databaseId login } connection:search(type:ISSUE,query:$search,first:50,after:$after) { issueCount nodes { ...NoliReviewSummary } pageInfo { hasNextPage endCursor } } }"),
            json!({"search":format!("repo:{} is:pr {scope} {state} sort:updated-desc", repository.path),"after":cursor}), "/data/connection", true)
    } else {
        let states = match state {
            ForgeReviewDiscoveryState::Open => json!(["OPEN"]), ForgeReviewDiscoveryState::Closed => json!(["CLOSED"]),
            ForgeReviewDiscoveryState::Merged => json!(["MERGED"]), ForgeReviewDiscoveryState::All => json!(["OPEN", "CLOSED", "MERGED"]),
        };
        let branch = match query { ForgeReviewDiscoveryRead::SourceBranch { branch, .. } => Some(branch), _ => None };
        (github_query!("query NoliReviewList($id:ID!,$states:[PullRequestState!],$branch:String,$after:String) { node(id:$id) { ... on Repository { id databaseId connection:pullRequests(states:$states,headRefName:$branch,first:50,after:$after,orderBy:{field:UPDATED_AT,direction:DESC}) { nodes { ...NoliReviewSummary } pageInfo { hasNextPage endCursor } } } } }"),
            json!({"id":match &context.repository.id {StableRepositoryId::Github {node_id,..} => node_id, _ => return Err(input("Select a GitHub repository."))},"states":states,"branch":branch,"after":cursor}), "/data/node/connection", false)
    };
    let value = graphql(client, document, variables, cancel).await?;
    if !status && github_repository(&value["data"]["node"])? != context.repository.id { return Err(input("Review discovery returned another repository.")); }
    let actor = if status { Some(ForgeUser { id: id(&value["data"]["viewer"], "databaseId")?, login: text(&value["data"]["viewer"], "login")?.into(), display_name: None }) } else { None };
    let connection = value.pointer(pointer).ok_or_else(|| bad("Review connection is missing."))?;
    let search_limited = status && connection["issueCount"].as_u64().ok_or_else(|| bad("Review search count is missing."))? > u64::from(FORGE_REVIEW_DISCOVERY_PAGE_SIZE * FORGE_REVIEW_DISCOVERY_MAX_PAGES);
    let nodes = connection["nodes"].as_array().filter(|nodes| nodes.len() <= FORGE_REVIEW_DISCOVERY_PAGE_SIZE as usize).ok_or_else(|| bad("Review connection exceeds its bound."))?;
    let mut items = Vec::with_capacity(nodes.len());
    for node in nodes {
        let item = github_summary(client, context, repository, node)?;
        if !matches_state(state, item.state) { return Err(bad("Review discovery ignored its state filter.")); }
        if let ForgeReviewDiscoveryRead::SourceBranch { branch, .. } = query {
            if item.source_branch != *branch { return Err(bad("Review discovery ignored its exact branch filter.")); }
        }
        // GitHub filters headRefName natively, but it has no stable head-repository filter.
        // Keep only exact source identities within this bounded native target-repository page.
        if source_matches(query, &item) { items.push(item); }
    }
    let more = boolean(&connection["pageInfo"], "hasNextPage")?;
    let next_cursor = if more {
        let next = text(&connection["pageInfo"], "endCursor")?;
        if next.is_empty() || next.len() > 4096 || Some(next) == cursor { return Err(bad("Review discovery repeated or omitted its cursor.")); }
        (page < FORGE_REVIEW_DISCOVERY_MAX_PAGES).then(|| next.to_owned())
    } else { None };
    Ok((ForgeReviewPage { items, next_page: next_cursor.as_ref().map(|_| page + 1), next_cursor, truncated: (more || search_limited) && page == FORGE_REVIEW_DISCOVERY_MAX_PAGES }, actor))
}

fn gitlab_summary(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, repository: &ForgeRepository, value: &Value) -> Result<ForgeReviewSummary> {
    if id(value, "target_project_id")? != context.repository.id.provider_id() { return Err(input("Review page returned another target project.")); }
    let number = id(value, "iid")?;
    let state = match text(value, "state")? {
        "opened" => ForgeReviewDiscoveryState::Open, "closed" => ForgeReviewDiscoveryState::Closed, "merged" => ForgeReviewDiscoveryState::Merged,
        _ => return Err(bad("Unknown native merge request state.")),
    };
    let source_repository = if value["source_project_id"].is_null() { None } else { Some(StableRepositoryId::Gitlab { project_id: id(value, "source_project_id")? }) };
    let head_sha = value["sha"].as_str().map(str::to_owned);
    if head_sha.as_deref().is_some_and(|sha| !valid_sha(sha)) { return Err(bad("Review head revision is invalid.")); }
    let pipeline = if !value["head_pipeline"].is_null() { &value["head_pipeline"] } else { &value["pipeline"] };
    // A pipeline for a previous head is not the status of the displayed revision.
    let ci_state = if pipeline["sha"].as_str().is_some_and(|sha| Some(sha) == head_sha.as_deref()) {
        pipeline["status"].as_str().map(str::to_owned)
    } else { None };
    Ok(ForgeReviewSummary {
        handle: resource_handle(client.origin(), &context.account, &context.repository.id, ForgeResourceKind::Review,
            ForgeResourceId::Gitlab { id: id(value, "id")?, number: Some(number.clone()) }, destination(repository, &number, text(value, "web_url")?, false)?)?,
        title: text(value, "title")?.into(), state, draft: boolean(value, "draft")?,
        author: if value["author"].is_null() { None } else { Some(user(&value["author"], false)?) },
        source_repository, source_branch: text(value, "source_branch")?.into(), target_branch: text(value, "target_branch")?.into(), head_sha,
        updated_ms: crate::parse_time_ms(text(value, "updated_at")?).ok_or_else(|| bad("Invalid review timestamp."))?,
        ci_state, review_state: value["detailed_merge_status"].as_str().map(str::to_owned),
    })
}

async fn gitlab_status(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, repository: &ForgeRepository, items: &mut [ForgeReviewSummary], cancel: &CancellationToken) -> Result<()> {
    if items.is_empty() || client.origin().graphql_base.is_none() { return Ok(()); }
    let iids = items.iter().map(|item| match &item.handle.resource {
        ForgeResourceId::Gitlab { number: Some(number), .. } => Ok(number.as_str()),
        _ => Err(bad("Review status has no native merge request number.")),
    }).collect::<Result<Vec<_>>>()?;
    const QUERY: &str = "query NoliReviewStatus($path:ID!,$iids:[String!]) { project(fullPath:$path) { id mergeRequests(iids:$iids,first:50) { nodes { id iid diffHeadSha detailedMergeStatus headPipeline { sha status } } pageInfo { hasNextPage } } } }";
    let value = graphql(client, QUERY, json!({"path":repository.path,"iids":iids}), cancel).await?;
    let project = &value["data"]["project"];
    if text(project, "id")? != format!("gid://gitlab/Project/{}", context.repository.id.provider_id()) {
        return Err(input("Review status batch returned another project."));
    }
    let connection = &project["mergeRequests"];
    let nodes = connection["nodes"].as_array().filter(|nodes| nodes.len() == items.len()).ok_or_else(|| bad("Review status batch omitted or added a merge request."))?;
    if boolean(&connection["pageInfo"], "hasNextPage")? { return Err(bad("Review status batch was incomplete.")); }
    let mut seen = HashSet::with_capacity(nodes.len());
    for node in nodes {
        let number = id(node, "iid")?;
        if !seen.insert(number.clone()) { return Err(bad("Review status batch repeated a merge request.")); }
        let item = items.iter_mut().find(|item| matches!(&item.handle.resource, ForgeResourceId::Gitlab { number: Some(iid), .. } if iid == &number)).ok_or_else(|| bad("Review status batch returned an unrequested merge request."))?;
        let ForgeResourceId::Gitlab { id: native, .. } = &item.handle.resource else { return Err(bad("Invalid merge request identity.")); };
        if text(node, "id")? != format!("gid://gitlab/MergeRequest/{native}") || node["diffHeadSha"].as_str() != item.head_sha.as_deref() {
            return Err(ForgeError::Conflict("The review head changed during its status read. Refresh the page.".into()));
        }
        let pipeline = &node["headPipeline"];
        item.ci_state = if pipeline["sha"].as_str().is_some_and(|sha| Some(sha) == item.head_sha.as_deref()) {
            pipeline["status"].as_str().map(str::to_owned)
        } else { None };
        item.review_state = node["detailedMergeStatus"].as_str().map(str::to_owned);
    }
    Ok(())
}

async fn gitlab(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, repository: &ForgeRepository, query: &ForgeReviewDiscoveryRead, cancel: &CancellationToken) -> Result<(ForgeReviewPage<ForgeReviewSummary>, Option<ForgeUser>)> {
    let (state, page, _) = selection(query);
    let mut request = ApiRequest::get(format!("projects/{}/merge_requests", context.repository.id.provider_id()));
    request.query = vec![("scope".into(), "all".into()), ("state".into(), match state {ForgeReviewDiscoveryState::Open => "opened", ForgeReviewDiscoveryState::Closed => "closed", ForgeReviewDiscoveryState::Merged => "merged", ForgeReviewDiscoveryState::All => "all"}.into()), ("order_by".into(), "updated_at".into()), ("sort".into(), "desc".into())];
    let actor = if let ForgeReviewDiscoveryRead::Status { scope, .. } = query {
        let actor = user(&get(client, "user".into(), cancel).await?, false)?;
        let key = match scope { ForgeReviewStatusScope::Authored => "author_id", ForgeReviewStatusScope::Assigned => "assignee_id", ForgeReviewStatusScope::ReviewRequested => "reviewer_id" };
        request.query.push((key.into(), actor.id.clone()));
        Some(actor)
    } else { None };
    if let ForgeReviewDiscoveryRead::SourceBranch { branch, .. } = query { request.query.push(("source_branch".into(), branch.clone())); }
    let result = request_rest_page::<Value>(client, request, "", page, FORGE_REVIEW_DISCOVERY_PAGE_SIZE, cancel).await?;
    let mut items = Vec::with_capacity(result.items.len());
    for value in &result.items {
        let item = gitlab_summary(client, context, repository, value)?;
        if !matches_state(state, item.state) { return Err(bad("Review discovery ignored its state filter.")); }
        if let ForgeReviewDiscoveryRead::SourceBranch { branch, .. } = query {
            if item.source_branch != *branch { return Err(bad("Review discovery ignored its exact branch filter.")); }
        }
        if source_matches(query, &item) { items.push(item); }
    }
    if actor.is_some() { gitlab_status(client, context, repository, &mut items, cancel).await?; }
    Ok((ForgeReviewPage { items, next_page: result.next_page, next_cursor: None, truncated: result.truncated }, actor))
}

pub async fn read(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, query: &ForgeReviewDiscoveryRead, cancel: &CancellationToken) -> Result<ForgeReviewDiscoveryData> {
    let origin = client.origin();
    validate_query(origin.provider, query)?;
    crate::origins::validate_origin(origin)?;
    if context.repository.origin != origin.id || context.repository.id.provider() != origin.provider
        || context.origin_revision != origin.revision || context.ca_policy != origin.ca_policy {
        return Err(input("Review discovery deployment or trust context changed."));
    }
    let repository = resolve_repository(client, RepositorySelector::Stable(context.repository.id.clone()), cancel).await?.repository;
    if repository.repository != context.repository { return Err(input("Review discovery repository identity changed.")); }
    let (page, actor) = match origin.provider {
        ForgeKind::Github => github(client, context, &repository, query, cancel).await?,
        ForgeKind::Gitlab => gitlab(client, context, &repository, query, cancel).await?,
    };
    let data = match query {
        ForgeReviewDiscoveryRead::List { .. } => ForgeReviewDiscoveryData::List(page),
        ForgeReviewDiscoveryRead::SourceBranch { .. } => ForgeReviewDiscoveryData::SourceBranch(page),
        ForgeReviewDiscoveryRead::Status { scope, .. } => ForgeReviewDiscoveryData::Status { scope: *scope, actor: actor.ok_or_else(|| bad("Review status actor is missing."))?, page },
    };
    validate_data(context, query, &data)?;
    Ok(data)
}

pub fn validate_data(context: &ForgeCacheContext, query: &ForgeReviewDiscoveryRead, data: &ForgeReviewDiscoveryData) -> Result<()> {
    validate_query(context.repository.id.provider(), query)?;
    let (state, ordinal, cursor) = selection(query);
    let page = match (query, data) {
        (ForgeReviewDiscoveryRead::List { .. }, ForgeReviewDiscoveryData::List(page))
        | (ForgeReviewDiscoveryRead::SourceBranch { .. }, ForgeReviewDiscoveryData::SourceBranch(page)) => page,
        (ForgeReviewDiscoveryRead::Status { scope, .. }, ForgeReviewDiscoveryData::Status { scope: observed, actor, page }) if scope == observed => {
            if !valid_decimal(&actor.id) || actor.login.is_empty() { return Err(input("Review status actor is missing.")); }
            page
        },
        _ => return Err(input("Review discovery cache contains a different observation.")),
    };
    let github = context.repository.id.provider() == ForgeKind::Github;
    if page.items.len() > FORGE_REVIEW_DISCOVERY_PAGE_SIZE as usize
        || page.next_page.is_some_and(|next| next != ordinal + 1 || next > FORGE_REVIEW_DISCOVERY_MAX_PAGES)
        || (github && page.next_page.is_some() != page.next_cursor.is_some())
        || (!github && page.next_cursor.is_some())
        || page.next_cursor.as_deref().is_some_and(|next| next.is_empty() || next.len() > 4096 || Some(next) == cursor)
        || (page.truncated && page.next_page.is_some()) {
        return Err(input("Review discovery cache contains invalid pagination."));
    }
    let mut seen = HashSet::with_capacity(page.items.len());
    let mut numbers = HashSet::with_capacity(page.items.len());
    for item in &page.items {
        item.handle.validate_for(context).map_err(input)?;
        let (native_id, number) = match &item.handle.resource {
            ForgeResourceId::Github { id, number: Some(number), node_id: Some(_), .. } if github => (id, number),
            ForgeResourceId::Gitlab { id, number: Some(number) } if !github => (id, number),
            _ => return Err(input("Review discovery cache has no stable native review number.")),
        };
        if item.handle.kind != ForgeResourceKind::Review || !matches_state(state, item.state) || !source_matches(query, item)
            || !seen.insert(native_id) || !numbers.insert(number) || item.head_sha.as_deref().is_some_and(|sha| !valid_sha(sha))
            || item.source_repository.as_ref().is_some_and(|repository| repository.provider() != context.repository.id.provider() || !valid_repository(repository)) {
            return Err(input("Review discovery cache contains an invalid or duplicate review."));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "discovery_tests.rs"]
mod tests;
