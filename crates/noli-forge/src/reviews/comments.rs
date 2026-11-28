//! Native comment and pending-review operations. Only the journal sends mutations.
use super::*;
use crate::{mutations::{marker, Reconciliation}, transport::MutationMethod};

fn denied() -> ForgeError { ForgeError::PermissionDenied("Only the exact acting author's comment or draft may be changed.".into()) }
fn unsupported(message: &str) -> ForgeError { ForgeError::Unsupported(message.into()) }
fn numeric(value: &str) -> bool { !value.is_empty() && !value.starts_with('0') && value.len() <= 40 && value.bytes().all(|b| b.is_ascii_digit()) }
fn body(value: &str, empty: bool) -> Result<()> {
    if value.len() > 128 * 1024 || value.contains('\0') || value.contains("noli-op:") || (!empty && value.trim().is_empty()) {
        return Err(input("Enter bounded comment text without reserved operation markers."));
    }
    Ok(())
}
fn valid_path(path: &str) -> bool { !path.is_empty() && path.len() <= 4096 && !path.chars().any(char::is_control) }
fn validate_position(position: &ForgeReviewCommentPosition) -> Result<()> {
    let valid = match position {
        ForgeReviewCommentPosition::Github { commit_id, path, side, line, start_line, start_side } => {
            valid_sha(commit_id) && valid_path(path) && *line > 0 && start_line.is_some() == start_side.is_some()
                && start_line.is_none_or(|start| start > 0 && (*start_side!=Some(*side)||start <= *line))
        }
        ForgeReviewCommentPosition::Gitlab { base_sha, start_sha, head_sha, old_path, new_path, old_line, new_line } => {
            valid_sha(base_sha) && valid_sha(start_sha) && valid_sha(head_sha) && valid_path(old_path) && valid_path(new_path)
                && (old_line.is_some() || new_line.is_some()) && old_line.is_none_or(|line| line > 0) && new_line.is_none_or(|line| line > 0)
        }
    };
    if valid { Ok(()) } else { Err(input("Select an exact provider-native diff position.")) }
}
fn validate_ref(reference: &ForgeReviewCommentRef, kinds: &[ForgeReviewCommentKind]) -> Result<()> {
    if !kinds.contains(&reference.kind) || !numeric(&reference.id) || reference.review_id.as_deref().is_some_and(|id| !numeric(id))
        || reference.expected_body.len() > 132 * 1024 || reference.expected_updated_at.as_deref().is_some_and(|v| crate::parse_time_ms(v).is_none()) {
        return Err(input("Select an observed native comment of the expected kind."));
    }
    if let Some(position) = &reference.expected_position { validate_position(position)?; }
    Ok(())
}
fn same_reference(left: &ForgeReviewCommentRef, right: &ForgeReviewCommentRef) -> bool {
    left.kind == right.kind && left.id == right.id && left.review_id == right.review_id
        && left.expected_body == right.expected_body && left.expected_position == right.expected_position
        && match (left.expected_updated_at.as_deref(), right.expected_updated_at.as_deref()) {
            (Some(left), Some(right)) => crate::changes::same_timestamp(left, right),
            (None, None) => true,
            _ => false,
        }
}
pub(super) fn validate_action(change: &ForgeReviewCommentAction) -> Result<()> {
    use ForgeReviewCommentAction::*;
    use ForgeReviewCommentKind::{DraftNote, DraftReview, Inline, TopLevel};
    match change {
        Create { body: value, position } | CreateDraftNote { body: value, position, .. } => {
            body(value, false)?;
            if let Some(position) = position { validate_position(position)?; }
            if let CreateDraftNote { review: Some(review), .. } = change { validate_ref(review, &[DraftReview])?; }
        }
        Edit { comment, body: value } => { validate_ref(comment, &[TopLevel, Inline])?; body(value, false)?; }
        Delete { comment } => validate_ref(comment, &[TopLevel, Inline])?,
        CreateDraftReview { body: value } => body(value, true)?,
        EditDraftReview { review, body: value } | PublishDraftReview { review, body: value, .. } => { validate_ref(review, &[DraftReview])?; body(value, true)?; }
        DeleteDraftReview { review } => validate_ref(review, &[DraftReview])?,
        EditDraftNote { note, body: value } => { validate_ref(note, &[DraftNote])?; body(value, false)?; }
        DeleteDraftNote { note } | PublishDraftNote { note } => validate_ref(note, &[DraftNote])?,
        PublishDrafts { notes } => {
            if notes.is_empty() || notes.len() > 1000 { return Err(input("Select between 1 and 1000 observed draft notes.")); }
            let mut ids = std::collections::HashSet::new();
            for note in notes { validate_ref(note, &[DraftNote])?; if !ids.insert(&note.id) { return Err(input("Draft note identities must be unique.")); } }
        }
    }
    Ok(())
}
fn mutation(method: MutationMethod, path: String, value: Value) -> Result<ApiRequest> {
    Ok(ApiRequest::mutation(method, path, Some(serde_json::to_vec(&value).map_err(|_| input("Comment payload cannot be encoded."))?)))
}
fn marked(op: &ForgeMutationIdentity, value: &str) -> String { format!("{value}\n\n{}", marker(op)) }
fn side(value: ForgeReviewCommentSide) -> &'static str { match value { ForgeReviewCommentSide::Left => "LEFT", ForgeReviewCommentSide::Right => "RIGHT" } }
fn parse_side(value: &str) -> Result<ForgeReviewCommentSide> { match value { "LEFT" => Ok(ForgeReviewCommentSide::Left), "RIGHT" => Ok(ForgeReviewCommentSide::Right), _ => Err(bad("Comment side is missing.")) } }
fn line(value: &Value) -> Option<u32> { value.as_u64().and_then(|value| u32::try_from(value).ok()).filter(|line| *line > 0) }
fn position(value: &Value, github: bool) -> Result<Option<ForgeReviewCommentPosition>> {
    if github {
        if value["path"].is_null() { return Ok(None); }
        // Outdated comments retain their original native position instead of being retargeted.
        let number = line(&value["line"]).or_else(|| line(&value["original_line"])).ok_or_else(|| bad("Inline comment line is missing."))?;
        Ok(Some(ForgeReviewCommentPosition::Github {
            commit_id: text(value, if value["line"].is_null() { "original_commit_id" } else { "commit_id" })?.into(),
            path: text(value, "path")?.into(), side: parse_side(text(value, "side")?)?, line: number,
            start_line: line(&value["start_line"]).or_else(|| line(&value["original_start_line"])),
            start_side: value["start_side"].as_str().map(parse_side).transpose()?,
        }))
    } else {
        let p = &value["position"];
        if p.is_null() || ["base_sha","start_sha","head_sha","old_path","new_path","old_line","new_line"].iter().all(|key|p[*key].is_null()) { return Ok(None); }
        Ok(Some(ForgeReviewCommentPosition::Gitlab {
            base_sha: text(p, "base_sha")?.into(), start_sha: text(p, "start_sha")?.into(), head_sha: text(p, "head_sha")?.into(),
            old_path: text(p, "old_path")?.into(), new_path: text(p, "new_path")?.into(), old_line: line(&p["old_line"]), new_line: line(&p["new_line"]),
        }))
    }
}
fn issue_api(t: &Target) -> Result<String> {
    let (repo, _) = t.api.split_once("/pulls/").ok_or_else(|| bad("Invalid pull request API path."))?;
    Ok(format!("{repo}/issues/{}", t.number))
}
fn note_api(t: &Target, reference: &ForgeReviewCommentRef) -> Result<String> {
    let id = &reference.id;
    Ok(if t.github {
        let (repo, _) = t.api.split_once("/pulls/").ok_or_else(|| bad("Invalid pull request API path."))?;
        match reference.kind {
            ForgeReviewCommentKind::TopLevel => format!("{repo}/issues/comments/{id}"),
            ForgeReviewCommentKind::Inline | ForgeReviewCommentKind::DraftNote => format!("{repo}/pulls/comments/{id}"),
            ForgeReviewCommentKind::DraftReview => format!("{}/reviews/{id}", t.api),
        }
    } else {
        match reference.kind {
            ForgeReviewCommentKind::TopLevel | ForgeReviewCommentKind::Inline => format!("{}/notes/{id}", t.api),
            ForgeReviewCommentKind::DraftNote => format!("{}/draft_notes/{id}", t.api),
            ForgeReviewCommentKind::DraftReview => return Err(unsupported("GitLab uses draft notes, not GitHub pending reviews.")),
        }
    })
}
fn entries(data: &ForgeReviewCommentData) -> &ForgeReviewPage<ForgeReviewCommentEntry> {
    match data { ForgeReviewCommentData::Published(page) | ForgeReviewCommentData::DraftReviews(page) | ForgeReviewCommentData::DraftNotes(page) => page }
}
fn read_for(reference: &ForgeReviewCommentRef, page: u32) -> ForgeReviewCommentRead {
    match reference.kind {
        ForgeReviewCommentKind::TopLevel | ForgeReviewCommentKind::Inline => ForgeReviewCommentRead::Published { kind: reference.kind, page },
        ForgeReviewCommentKind::DraftReview => ForgeReviewCommentRead::DraftReviews { page },
        ForgeReviewCommentKind::DraftNote => ForgeReviewCommentRead::DraftNotes { review: reference.review_id.as_ref().map(|id| ForgeReviewCommentRef { kind: ForgeReviewCommentKind::DraftReview, id: id.clone(), review_id: None, expected_body: String::new(), expected_updated_at: None, expected_position: None }), page },
    }
}
async fn collect(client: &(impl ForgeRequester + ?Sized), t: &Target, mut read: ForgeReviewCommentRead, cancel: &CancellationToken) -> Result<Vec<ForgeReviewCommentEntry>> {
    let mut result = Vec::new();
    for page in 1..=20 {
        match &mut read { ForgeReviewCommentRead::Published { page: p, .. } | ForgeReviewCommentRead::DraftReviews { page: p } | ForgeReviewCommentRead::DraftNotes { page: p, .. } => *p = page }
        let data = self::read(client, t, &read, cancel).await?;
        let observed = match data { ForgeReviewCommentData::Published(page) | ForgeReviewCommentData::DraftReviews(page) | ForgeReviewCommentData::DraftNotes(page) => page };
        result.extend(observed.items);
        if observed.truncated { return Err(bad("Comment collection exceeds the bounded recovery window.")); }
        if observed.next_page.is_none() { return Ok(result); }
    }
    Err(bad("Comment collection exceeds the bounded recovery window."))
}
async fn find(client: &(impl ForgeRequester + ?Sized), t: &Target, reference: &ForgeReviewCommentRef, actor: &str, exact: bool, cancel: &CancellationToken) -> Result<Option<ForgeReviewCommentEntry>> {
    let values = collect(client, t, read_for(reference, 1), cancel).await?;
    let mut found = values.into_iter().filter(|value| value.reference.id == reference.id);
    let Some(value) = found.next() else { return Ok(None); };
    if found.next().is_some() { return Err(bad("Duplicate native comment identities.")); }
    if value.author.id != actor { return Err(denied()); }
    if exact && !same_reference(&value.reference, reference) { return Err(conflict()); }
    Ok(Some(value))
}
async fn owned(client: &(impl ForgeRequester + ?Sized), t: &Target, reference: &ForgeReviewCommentRef, actor: &str, cancel: &CancellationToken) -> Result<ForgeReviewCommentEntry> {
    find(client, t, reference, actor, true, cancel).await?.ok_or_else(|| ForgeError::NotFound("The selected comment is absent from this review.".into()))
}
fn native_position(position: &ForgeReviewCommentPosition) -> Value {
    match position {
        ForgeReviewCommentPosition::Github { commit_id, path, side: s, line, start_line, start_side } => {
            let mut value = json!({"commit_id":commit_id,"path":path,"side":side(*s),"line":line});
            if let Some(start) = start_line { value["start_line"] = json!(start); }
            if let Some(start) = start_side { value["start_side"] = json!(side(*start)); }
            value
        }
        ForgeReviewCommentPosition::Gitlab { base_sha, start_sha, head_sha, old_path, new_path, old_line, new_line } => {
            let mut value = json!({"position_type":"text","base_sha":base_sha,"start_sha":start_sha,"head_sha":head_sha,"old_path":old_path,"new_path":new_path});
            if let Some(line) = old_line { value["old_line"] = json!(line); }
            if let Some(line) = new_line { value["new_line"] = json!(line); }
            value
        }
    }
}
pub(super) fn check_action_position(t:&Target,change:&ForgeReviewCommentAction)->Result<()> {
    use ForgeReviewCommentAction::*;
    match change {
        Create{position:Some(position),..}|CreateDraftNote{position:Some(position),..}=>check_position(t,position)?,
        PublishDraftNote{note}=>{if let Some(position)=&note.expected_position{check_position(t,position)?;}},
        PublishDrafts{notes}=>for note in notes {if let Some(position)=&note.expected_position{check_position(t,position)?;}},
        _=>{},
    }
    Ok(())
}
fn check_position(t: &Target, position: &ForgeReviewCommentPosition) -> Result<()> {
    let rev = revision(t)?;
    let same = match position {
        ForgeReviewCommentPosition::Github { commit_id, .. } => t.github && *commit_id == rev.head_sha,
        ForgeReviewCommentPosition::Gitlab { base_sha, start_sha, head_sha, .. } => !t.github && *base_sha == rev.base_sha && rev.start_sha.as_ref() == Some(start_sha) && *head_sha == rev.head_sha,
    };
    if same { Ok(()) } else { Err(conflict()) }
}
fn patch_contains(patch: &str, old: Option<u32>, new: Option<u32>) -> bool {
    let mut old_at = 0u32;
    let mut new_at = 0u32;
    let mut in_hunk = false;
    for row in patch.lines() {
        if row.starts_with("@@ ") {
            let mut fields = row.split_ascii_whitespace();
            let _ = fields.next();
            let parse = |value: Option<&str>, prefix: char| value.and_then(|v| v.strip_prefix(prefix)).and_then(|v| v.split(',').next()).and_then(|v| v.parse::<u32>().ok());
            let Some(o) = parse(fields.next(), '-') else { return false; };
            let Some(n) = parse(fields.next(), '+') else { return false; };
            old_at = o; new_at = n; in_hunk = true;
            continue;
        }
        if !in_hunk { continue; }
        let coordinates = match row.as_bytes().first() {
            Some(b' ') => { let pair=(Some(old_at),Some(new_at)); old_at=old_at.saturating_add(1);new_at=new_at.saturating_add(1);pair },
            Some(b'-') => { let pair=(Some(old_at),None);old_at=old_at.saturating_add(1);pair },
            Some(b'+') => { let pair=(None,Some(new_at));new_at=new_at.saturating_add(1);pair },
            _ => continue,
        };
        if old.is_none_or(|line|coordinates.0==Some(line)) && new.is_none_or(|line|coordinates.1==Some(line)) { return true; }
    }
    false
}
async fn check_diff_position(client: &(impl ForgeRequester + ?Sized), t: &Target, position: &ForgeReviewCommentPosition, cancel: &CancellationToken) -> Result<()> {
    check_position(t, position)?;
    for page in 1..=20 {
        let result=request_rest_page::<Value>(client,ApiRequest::get(format!("{}/{}",t.api,if t.github {"files"} else {"diffs"})),"",page,50,cancel).await?;
        for file in result.items {
            let (matches,old,new,start)=match position {
                ForgeReviewCommentPosition::Github {path,side,line,start_line,start_side,..} => (file["filename"].as_str()==Some(path),if *side==ForgeReviewCommentSide::Left {Some(*line)} else {None},if *side==ForgeReviewCommentSide::Right {Some(*line)} else {None},start_line.zip(*start_side).map(|(line,side)|if side==ForgeReviewCommentSide::Left {(Some(line),None)} else {(None,Some(line))})),
                ForgeReviewCommentPosition::Gitlab {old_path,new_path,old_line,new_line,..} => (file["old_path"].as_str()==Some(old_path)&&file["new_path"].as_str()==Some(new_path),*old_line,*new_line,None),
            };
            if !matches {continue;}
            let patch=file[if t.github {"patch"} else {"diff"}].as_str().ok_or_else(conflict)?;
            if file["too_large"].as_bool()==Some(true)||file["collapsed"].as_bool()==Some(true)||!patch_contains(patch,old,new) {return Err(conflict());}
            if let Some((old,new))=start {if !patch_contains(patch,old,new) {return Err(conflict());}}
            return Ok(());
        }
        if result.next_page.is_none() {break;}
    }
    Err(conflict())
}
fn event(value: GithubReviewEvent) -> &'static str { match value { GithubReviewEvent::Approve => "APPROVE", GithubReviewEvent::RequestChanges => "REQUEST_CHANGES", GithubReviewEvent::Comment => "COMMENT" } }

pub(super) async fn read(client: &(impl ForgeRequester + ?Sized), t: &Target, read: &ForgeReviewCommentRead, cancel: &CancellationToken) -> Result<ForgeReviewCommentData> {
    use ForgeReviewCommentKind::*;
    let (path, kind, page, parent) = match read {
        ForgeReviewCommentRead::Published { kind, page } if matches!(kind, TopLevel | Inline) => {
            (if t.github { if *kind == TopLevel { format!("{}/comments", issue_api(t)?) } else { format!("{}/comments", t.api) } } else { format!("{}/{}",t.api,if *kind==Inline {"discussions"} else {"notes"}) }, *kind, *page, None)
        }
        ForgeReviewCommentRead::Published { .. } => return Err(input("Select top-level or inline published comments.")),
        ForgeReviewCommentRead::DraftReviews { page } => {
            if !t.github { return Err(unsupported("GitLab uses draft notes, not pending reviews.")); }
            (format!("{}/reviews", t.api), DraftReview, *page, None)
        }
        ForgeReviewCommentRead::DraftNotes { review, page } => {
            if t.github {
                let selected = review.as_ref().ok_or_else(|| input("Select a pending GitHub review."))?;
                validate_ref(selected, &[DraftReview])?;
                let pending = get(client, format!("{}/reviews/{}", t.api, selected.id), cancel).await?;
                if id(&pending, "id")? != selected.id || text(&pending, "state")? != "PENDING" || text(&pending, "commit_id")? != revision(t)?.head_sha { return Err(conflict()); }
                let actor = get(client, "user".into(), cancel).await?;
                if id(&pending["user"], "id")? != id(&actor, "id")? { return Err(denied()); }
                (format!("{}/reviews/{}/comments", t.api, selected.id), DraftNote, *page, Some(selected.id.clone()))
            } else {
                if review.is_some() { return Err(input("GitLab draft notes have no GitHub review parent.")); }
                (format!("{}/draft_notes", t.api), DraftNote, *page, None)
            }
        }
    };
    if !(1..=20).contains(&page) { return Err(input("Comment page must be between 1 and 20.")); }
    let actor = user(&get(client, "user".into(), cancel).await?, t.github)?;
    let result = request_rest_page::<Value>(client, ApiRequest::get(path), "", page, 50, cancel).await?;
    let mut truncated=result.truncated;
    let mut values=Vec::new();
    'discussions: for mut value in result.items {
        if !t.github && kind==Inline {
            let Some(Value::Array(notes))=value.get_mut("notes").map(Value::take) else { return Err(bad("Discussion omitted its notes.")); };
            for note in notes {
                if values.len()==1000 {truncated=true;break 'discussions;}
                values.push(note);
            }
        } else { values.push(value); }
    }
    let mut items = Vec::new();
    for value in values {
        if kind == DraftReview && (value["state"].as_str() != Some("PENDING") || id(&value["user"], "id")? != actor.id) { continue; }
        if kind == DraftReview && value["commit_id"].as_str()!=Some(revision(t)?.head_sha.as_str()) { return Err(conflict()); }
        if !t.github && matches!(kind, TopLevel | Inline) {
            if value["system"].as_bool() != Some(false) { continue; }
            if (kind == Inline) == value["position"].is_null() || (kind==TopLevel && value["type"].as_str()==Some("DiffNote")) { continue; }
        }
        let author = if !t.github && kind == DraftNote {
            // GitLab's draft_notes endpoint is scoped by the authenticated user and omits author/timestamps.
            if id(&value,"author_id")?!=actor.id || id(&value,"merge_request_id")?!=id(&t.value,"id")? { return Err(denied()); }
            actor.clone()
        } else { user(&value[if t.github { "user" } else { "author" }], t.github)? };
        let pos = if kind == DraftReview { None } else { position(&value, t.github)? };
        let text_key = if !t.github && kind == DraftNote { "note" } else { "body" };
        let updated = value["updated_at"].as_str().map(str::to_owned);
        let reference = ForgeReviewCommentRef { kind, id: id(&value, "id")?, review_id: parent.clone(), expected_body: text(&value,text_key)?.into(), expected_updated_at: updated, expected_position: pos.clone() };
        items.push(ForgeReviewCommentEntry { reference, author, created_at: value["created_at"].as_str().map(str::to_owned), position: pos, node_id: value["node_id"].as_str().map(str::to_owned), state: value["state"].as_str().map(str::to_owned) });
    }
    let page = ForgeReviewPage { items, next_page: result.next_page, next_cursor: None, truncated };
    Ok(match read { ForgeReviewCommentRead::Published { .. } => ForgeReviewCommentData::Published(page), ForgeReviewCommentRead::DraftReviews { .. } => ForgeReviewCommentData::DraftReviews(page), ForgeReviewCommentRead::DraftNotes { .. } => ForgeReviewCommentData::DraftNotes(page) })
}

pub(super) fn validate_data(read: &ForgeReviewCommentRead, data: &ForgeReviewCommentData) -> Result<()> {
    let kinds: &[ForgeReviewCommentKind] = match (read, data) {
        (ForgeReviewCommentRead::Published { kind, .. }, ForgeReviewCommentData::Published(_)) if matches!(kind, ForgeReviewCommentKind::TopLevel | ForgeReviewCommentKind::Inline) => std::slice::from_ref(kind),
        (ForgeReviewCommentRead::DraftReviews { .. }, ForgeReviewCommentData::DraftReviews(_)) => &[ForgeReviewCommentKind::DraftReview],
        (ForgeReviewCommentRead::DraftNotes { .. }, ForgeReviewCommentData::DraftNotes(_)) => &[ForgeReviewCommentKind::DraftNote],
        _ => return Err(input("Comment cache does not match the requested collection.")),
    };
    let page = entries(data);
    if page.items.len() > 1000 || page.next_cursor.is_some() || page.next_page.is_some_and(|page| !(2..=20).contains(&page)) { return Err(input("Invalid bounded comment page.")); }
    for value in &page.items {
        validate_ref(&value.reference, kinds)?;
        if value.reference.expected_position != value.position || !numeric(&value.author.id) { return Err(input("Comment observation has inconsistent identity.")); }
    }
    Ok(())
}

pub(super) async fn prepare(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, t: &Target, current: &ForgeReviewDetail, change: &ForgeReviewCommentAction, cancel: &CancellationToken) -> Result<ApiRequest> {
    use ForgeReviewCommentAction::*;
    validate_action(change)?;
    if current.actor.id != op.actor.user_id { return Err(denied()); }
    match change {
        Create { body, position } => {
            if !current.permissions.comment { return Err(denied()); }
            if let Some(position) = position { check_diff_position(client, t, position, cancel).await?; }
            let body = marked(op, body);
            if t.github {
                let mut value = position.as_ref().map(native_position).unwrap_or_else(|| json!({})); value["body"] = json!(body);
                mutation(MutationMethod::Post, if position.is_some() { format!("{}/comments", t.api) } else { format!("{}/comments", issue_api(t)?) }, value)
            } else if let Some(position) = position { mutation(MutationMethod::Post, format!("{}/discussions", t.api), json!({"body":body,"position":native_position(position)})) }
            else { mutation(MutationMethod::Post, format!("{}/notes", t.api), json!({"body":body})) }
        }
        Edit { comment, body } | EditDraftNote { note: comment, body } | EditDraftReview { review: comment, body } => {
            owned(client, t, comment, &op.actor.user_id, cancel).await?;
            let key=if !t.github && comment.kind==ForgeReviewCommentKind::DraftNote {"note"} else {"body"};
            let mut fields=json!({});fields[key]=json!(marked(op,body));
            mutation(if t.github { if comment.kind == ForgeReviewCommentKind::DraftReview { MutationMethod::Put } else { MutationMethod::Patch } } else { MutationMethod::Put }, note_api(t, comment)?,fields)
        }
        Delete { comment } | DeleteDraftNote { note: comment } | DeleteDraftReview { review: comment } => {
            owned(client, t, comment, &op.actor.user_id, cancel).await?;
            mutation(MutationMethod::Delete, note_api(t, comment)?, json!({}))
        }
        CreateDraftReview { body } => {
            if !t.github { return Err(unsupported("GitLab uses individual draft notes.")); }
            if !current.permissions.comment || !current.open { return Err(denied()); }
            if !collect(client,t,ForgeReviewCommentRead::DraftReviews { page:1 },cancel).await?.is_empty() { return Err(ForgeError::Conflict("The actor already has a pending review. Use that observed review.".into())); }
            mutation(MutationMethod::Post,format!("{}/reviews",t.api),json!({"commit_id":current.revision.head_sha,"body":marked(op,body)}))
        }
        PublishDraftReview { review, event: selected, body } => {
            if !t.github { return Err(unsupported("GitLab publishes native draft notes.")); }
            if if *selected == GithubReviewEvent::Comment { !current.permissions.comment } else { !current.permissions.github_review } { return Err(denied()); }
            owned(client,t,review,&op.actor.user_id,cancel).await?;
            mutation(MutationMethod::Post,format!("{}/events",note_api(t,review)?),json!({"event":event(*selected),"body":marked(op,body)}))
        }
        CreateDraftNote { review, body, position } => {
            if !current.permissions.comment || !current.open { return Err(denied()); }
            if let Some(position) = position { check_diff_position(client,t,position,cancel).await?; }
            if t.github {
                let review = review.as_ref().ok_or_else(||input("Select a pending GitHub review."))?;
                let pending = owned(client,t,review,&op.actor.user_id,cancel).await?;
                let node = pending.node_id.ok_or_else(||bad("Pending review node identity is missing."))?;
                let Some(ForgeReviewCommentPosition::Github { path, side:s, line, start_line, start_side, .. }) = position else { return Err(input("GitHub pending review notes require an inline position.")); };
                let mut fields = json!({"pullRequestReviewId":node,"body":marked(op,body),"path":path,"side":side(*s),"line":line});
                if let Some(start) = start_line { fields["startLine"]=json!(start); }
                if let Some(start) = start_side { fields["startSide"]=json!(side(*start)); }
                ApiRequest::graphql_mutation("mutation($input:AddPullRequestReviewThreadInput!){addPullRequestReviewThread(input:$input){thread{id comments(first:1){nodes{databaseId}}}}}",json!({"input":fields}),10)
            } else {
                if review.is_some() { return Err(input("GitLab drafts have no pending-review parent.")); }
                let mut fields=json!({"note":marked(op,body)}); if let Some(position)=position { fields["position"]=native_position(position); }
                mutation(MutationMethod::Post,format!("{}/draft_notes",t.api),fields)
            }
        }
        PublishDraftNote { note } => {
            if t.github { return Err(unsupported("GitHub publishes a pending review, not an individual draft note.")); }
            owned(client,t,note,&op.actor.user_id,cancel).await?;
            if let Some(position)=&note.expected_position { check_position(t,position)?; }
            mutation(MutationMethod::Put,format!("{}/publish",note_api(t,note)?),json!({}))
        }
        PublishDrafts { notes } => {
            if t.github { return Err(unsupported("GitHub publishes an observed pending review.")); }
            let values=collect(client,t,ForgeReviewCommentRead::DraftNotes { review:None,page:1 },cancel).await?;
            if values.len()!=notes.len() { return Err(conflict()); }
            let observed=values.iter().map(|value|(&value.reference.id,value)).collect::<std::collections::HashMap<_,_>>();
            for note in notes {
                if !observed.get(&note.id).is_some_and(|value|same_reference(&value.reference,note)&&value.author.id==op.actor.user_id) { return Err(conflict()); }
                if let Some(position)=&note.expected_position { check_position(t,position)?; }
            }
            mutation(MutationMethod::Post,format!("{}/draft_notes/bulk_publish",t.api),json!({}))
        }
    }
}

fn unknown() -> Reconciliation { Reconciliation::Unknown("No unique exact comment evidence was found. The operation was not replayed.".into()) }
fn receipt(op: &ForgeMutationIdentity, native_id: Option<String>) -> Result<Reconciliation> {
    let ForgeMutationPrecondition::Review { head_sha, .. }=&op.precondition else { return Err(input("Comment actions require a review revision.")); };
    Ok(Reconciliation::Acknowledged(ForgeMutationEvidence::Review { receipt:ForgeReviewReceipt { head_sha:head_sha.clone(),native_id,actor_id:op.actor.user_id.clone() } }))
}
async fn marked_match(client: &(impl ForgeRequester + ?Sized), t: &Target, read: ForgeReviewCommentRead, op: &ForgeMutationIdentity, body: &str, position: Option<&ForgeReviewCommentPosition>, cancel: &CancellationToken) -> Result<Option<String>> {
    let values=collect(client,t,read,cancel).await?;
    let wanted=marked(op,body);
    let matches=values.iter().filter(|value|value.author.id==op.actor.user_id&&value.reference.expected_body==wanted&&value.position.as_ref()==position).collect::<Vec<_>>();
    Ok(if matches.len()==1 { Some(matches[0].reference.id.clone()) } else { None })
}
pub(super) async fn reconcile(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, t: &Target, change: &ForgeReviewCommentAction, cancel: &CancellationToken) -> Result<Reconciliation> {
    use ForgeReviewCommentAction::*;
    let before=revision(t)?;
    // Ownership must still be bound to the selected native account after restart.
    if id(&get(client,"user".into(),cancel).await?,"id")?!=op.actor.user_id { return Err(denied()); }
    let native = match change {
        Create { body,position } => marked_match(client,t,ForgeReviewCommentRead::Published { kind:if position.is_some() { ForgeReviewCommentKind::Inline } else { ForgeReviewCommentKind::TopLevel },page:1 },op,body,position.as_ref(),cancel).await?,
        CreateDraftReview { body } => marked_match(client,t,ForgeReviewCommentRead::DraftReviews { page:1 },op,body,None,cancel).await?,
        CreateDraftNote { review,body,position } => marked_match(client,t,ForgeReviewCommentRead::DraftNotes { review:review.clone(),page:1 },op,body,position.as_ref(),cancel).await?,
        Edit { comment,body } | EditDraftNote { note:comment,body } | EditDraftReview { review:comment,body } => {
            match find(client,t,comment,&op.actor.user_id,false,cancel).await? {
                Some(value) if value.reference.expected_body==marked(op,body)&&value.position==comment.expected_position => Some(comment.id.clone()),
                _=>None,
            }
        }
        Delete { comment } | DeleteDraftNote { note:comment } | DeleteDraftReview { review:comment } => {
            // Absence is not an operation receipt. Another client could have deleted it.
            let _=find(client,t,comment,&op.actor.user_id,false,cancel).await?;
            None
        }
        PublishDraftReview { review,event:selected,body } => {
            if !t.github { return Err(unsupported("GitLab has no pending GitHub review.")); }
            let value=get(client,note_api(t,review)?,cancel).await?;
            let state=match selected { GithubReviewEvent::Approve=>"APPROVED",GithubReviewEvent::RequestChanges=>"CHANGES_REQUESTED",GithubReviewEvent::Comment=>"COMMENTED" };
            if id(&value,"id")?==review.id&&id(&value["user"],"id")?==op.actor.user_id&&value["state"].as_str()==Some(state)&&value["commit_id"].as_str()==Some(before.head_sha.as_str())&&value["body"].as_str()==Some(marked(op,body).as_str()) { Some(review.id.clone()) } else { None }
        }
        PublishDraftNote { note } => {
            if t.github { return Err(unsupported("GitHub publishes pending reviews.")); }
            published_drafts(client,t,std::slice::from_ref(note),op,cancel).await?
        }
        PublishDrafts { notes } => {
            if t.github { return Err(unsupported("GitHub publishes pending reviews.")); }
            published_drafts(client,t,notes,op,cancel).await?
        }
    };
    // Exact author/body/position evidence already proves the comment. A later push
    // cannot undo it; only the selected native parent identity must remain current.
    target(client,&op.context,&op.target,cancel).await?;
    Ok(match native { Some(id)=>receipt(op,Some(id))?,None=>unknown() })
}
async fn published_drafts(client: &(impl ForgeRequester + ?Sized), t: &Target, notes: &[ForgeReviewCommentRef], op: &ForgeMutationIdentity, cancel: &CancellationToken) -> Result<Option<String>> {
    // Publishing preserves each draft's original marker. Recovery never invents a receipt by writing.
    let pending=collect(client,t,ForgeReviewCommentRead::DraftNotes {review:None,page:1},cancel).await?;
    if notes.iter().any(|note|!note.expected_body.contains("<!-- noli-op:")||pending.iter().any(|value|value.reference.id==note.id)) {return Ok(None);}
    let mut published=Vec::new();
    for kind in [ForgeReviewCommentKind::TopLevel,ForgeReviewCommentKind::Inline] {
        if notes.iter().any(|note|(note.expected_position.is_some())==(kind==ForgeReviewCommentKind::Inline)) {
            published.extend(collect(client,t,ForgeReviewCommentRead::Published {kind,page:1},cancel).await?);
        }
    }
    let mut counts=std::collections::HashMap::new();
    for value in &published {
        if value.author.id==op.actor.user_id {
            let key=serde_json::to_string(&(&value.reference.expected_body,&value.position)).map_err(|_|bad("Cannot compare published draft identity."))?;
            let entry=counts.entry(key).or_insert((0usize,value.reference.id.as_str()));entry.0+=1;
        }
    }
    let mut first=None;
    for note in notes {
        let key=serde_json::to_string(&(&note.expected_body,&note.expected_position)).map_err(|_|bad("Cannot compare draft identity."))?;
        let Some((1,id))=counts.get(&key) else {return Ok(None);};
        if first.is_none() {first=Some((*id).to_owned());}
    }
    Ok(first)
}
