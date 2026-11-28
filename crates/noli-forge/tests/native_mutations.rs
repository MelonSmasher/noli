//! Strict TLS stateful provider fixture. Counts committed provider effects, never echoed requests.
use noli_forge::{
    mutations::{self, Reconciliation},
    transport::{
        ActorContext, BearerCredential, CaTrust, ForgeClient, NativeTransport, TransportConfig,
    },
};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::{TlsAcceptor, rustls};
use tokio_util::sync::CancellationToken;
pub type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
pub const SHA: &str = "1111111111111111111111111111111111111111";
pub const MERGED: &str = "2222222222222222222222222222222222222222";
pub const TOKEN: &str = "disposable-native-journal-token-171";
#[path = "support/issue_lifecycle_fixture.rs"]
mod lifecycle;
#[derive(Default)]
pub struct State {
    pub comments: Vec<Value>,
    pub reviews: Vec<Value>,
    pub issues: Vec<Value>,
    pub labels: Vec<String>,
    pub users: Vec<String>,
    pub title: Option<String>,
    pub body: Option<String>,
    pub merged: bool,
    pub tags: BTreeMap<String, String>,
    pub releases: BTreeMap<String, Value>,
    pub effects: usize,
    pub reads: usize,
    pub closed: bool,
    pub milestone: Option<u64>,
    pub children: Vec<Value>,
    pub deny_writes: bool,
    pub deny_hierarchy: bool,
    pub unknown_hierarchy: bool,
    pub write_requests: usize,
    pub offline: bool,
    pub updated_at: Option<String>,
    pub lifecycle: lifecycle::State,
}
pub struct Fixture {
    pub origin: ForgeOrigin,
    pub pem: String,
    pub state: Arc<Mutex<State>>,
    pub drop_response: Arc<AtomicBool>,
    read_gate: Arc<Mutex<Option<Arc<ReadGate>>>>,
    stop: CancellationToken,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
pub struct ReadGate {
    suffix: String,
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}
fn child_issue(github: bool, base: &str) -> Value {
    if github {
        json!({"id":180,"node_id":"child-node","number":18,"title":"Child","body":"Child body","html_url":format!("{base}/group/repo/issues/18"),"repository_url":format!("{base}/api/v3/repos/group/repo"),"user":{"id":19,"login":"actor"},"labels":[],"assignees":[],"milestone":null,"state":"open","created_at":"2026-10-11T11:00:00Z","updated_at":"2026-10-11T12:00:00Z"})
    } else {
        json!({"id":180,"iid":18,"project_id":71,"title":"Child","description":"Child body","web_url":format!("{base}/group/repo/-/issues/18"),"author":{"id":19,"username":"actor"},"labels":[],"assignees":[],"milestone":null,"state":"opened","created_at":"2026-10-11T11:00:00Z","updated_at":"2026-10-11T12:00:00Z"})
    }
}
fn route(
    state: &mut State,
    github: bool,
    method: &str,
    path: &str,
    body: Value,
    base: &str,
) -> (u16, Value) {
    if method == "GET" {
        state.reads += 1;
    }
    let graphql_read = path == "/api/graphql"
        && body["query"]
            .as_str()
            .is_some_and(|query| query.trim_start().starts_with("query "));
    if method != "GET" && !graphql_read {
        state.write_requests += 1;
    }
    if state.offline {
        return (503, json!({"message":"Disposable provider offline"}));
    }
    if state.deny_writes && method != "GET" && !graphql_read {
        return (
            403,
            json!({"message":"Disposable account lacks write permission"}),
        );
    }
    if let Some(response) = lifecycle::route(state, github, method, path, &body, base) {
        return response;
    }
    if path.ends_with("/user") {
        return (
            200,
            if github {
                json!({"id":19,"login":"actor"})
            } else {
                json!({"id":19,"username":"actor"})
            },
        );
    }
    if !github && path.ends_with("/personal_access_tokens/self") {
        return (
            200,
            json!({"id":8,"user_id":19,"active":true,"revoked":false,"scopes":["api"]}),
        );
    }
    if path.ends_with("/repositories/71")
        || path.ends_with("/projects/71")
        || (github && method == "GET" && path == "/api/v3/repos/group/repo")
    {
        return (
            200,
            if github {
                json!({"id":71,"node_id":"repo-node","full_name":"group/repo","html_url":format!("{base}/group/repo"),"default_branch":"main","fork":false,"archived":false,"private":false,"visibility":"public","permissions":if state.unknown_hierarchy {Value::Null} else {json!({"triage":!state.deny_hierarchy && !state.deny_writes,"push":!state.deny_hierarchy && !state.deny_writes,"admin":false,"maintain":false,"pull":true})}})
            } else {
                json!({"id":71,"path_with_namespace":"group/repo","web_url":format!("{base}/group/repo"),"default_branch":"main","forked_from_project":null,"permissions":{"project_access":{"access_level":if state.deny_writes {10} else {40}},"group_access":null}})
            },
        );
    }
    if github
        && path == "/api/graphql"
        && body["query"]
            .as_str()
            .is_some_and(|query| query.contains("NoliIssueSubscription"))
    {
        if graphql_read {
            return (
                200,
                json!({"data":{"node":{"id":"review-node","viewerSubscription":if state.lifecycle.subscribed {"SUBSCRIBED"} else {"UNSUBSCRIBED"}}}}),
            );
        }
        if body["variables"]["input"]["subscribableId"] != "review-node" {
            return (400, json!({}));
        }
        state.lifecycle.subscribed = body["variables"]["input"]["state"] == "SUBSCRIBED";
        state.effects += 1;
        return (
            200,
            json!({"data":{"updateSubscription":{"subscribable":{"id":"review-node"}}}}),
        );
    }
    if github
        && path == "/api/graphql"
        && method == "POST"
        && graphql_read
        && body["query"]
            .as_str()
            .is_some_and(|query| query.contains("query NoliIssueLocation("))
    {
        if body["variables"]["id"] != "review-node" {
            return (200, json!({"data":{"node":null}}));
        }
        return (
            200,
            json!({"data":{"node":{"id":"review-node","databaseId":170,"number":17,"url":format!("{base}/group/repo/issues/17"),"repository":{"id":"repo-node","databaseId":71}}}}),
        );
    }
    if path == "/api/graphql" && !github {
        if body["query"]
            .as_str()
            .is_some_and(|query| query.contains("mutation NoliAddChild"))
        {
            if state.deny_hierarchy || state.unknown_hierarchy {
                return (403, json!({"message":"Hierarchy write denied"}));
            }
            if body["variables"]["input"]["id"] != "gid://gitlab/WorkItem/170"
                || body["variables"]["input"]["childrenIds"] != json!(["gid://gitlab/WorkItem/180"])
            {
                return (
                    200,
                    json!({"errors":[{"message":"Wrong native hierarchy input"}]}),
                );
            }
            state.children.push(child_issue(false, base));
            state.effects += 1;
            return (
                200,
                json!({"data":{"workItemHierarchyAddChildrenItems":{"addedChildren":[{"id":"gid://gitlab/WorkItem/180"}],"errors":[]}}}),
            );
        }
        let nodes:Vec<Value>=state.children.iter().map(|_|json!({"id":"gid://gitlab/WorkItem/180","iid":"18","title":"Child","webUrl":format!("{base}/group/repo/-/issues/18"),"namespace":{"fullPath":"group/repo"}})).collect();
        return (
            200,
            json!({"data":{"namespace":{"workItem":{"id":"gid://gitlab/WorkItem/170","iid":"17","namespace":{"fullPath":"group/repo"},"userPermissions":{"adminParentLink":if state.unknown_hierarchy {Value::Null} else {json!(!state.deny_hierarchy && !state.deny_writes)}},"widgets":[{"__typename":"WorkItemWidgetHierarchy","children":{"nodes":nodes,"pageInfo":{"hasNextPage":false,"endCursor":null}}}]}}}}),
        );
    }
    if github
        && method == "POST"
        && let Some(id) = path
            .strip_prefix("/api/uploads/repos/group/repo/releases/")
            .and_then(|path| path.strip_suffix("/assets"))
            .and_then(|id| id.parse::<u64>().ok())
    {
        let Some(release) = state
            .releases
            .values_mut()
            .find(|release| release["id"].as_u64() == Some(id))
        else {
            return (404, json!({}));
        };
        let Some(name) = body["fixture_upload"]["name"].as_str() else {
            return (400, json!({"message":"Asset name missing"}));
        };
        state.effects += 1;
        let asset = json!({"id":5000+state.effects,"name":name,"size":body["fixture_upload"]["size"],"digest":format!("sha256:{}",body["fixture_upload"]["sha256"].as_str().unwrap()),"browser_download_url":format!("{base}/group/repo/releases/download/{}/{}",release["tag_name"].as_str().unwrap(),percent_encoding::utf8_percent_encode(name,percent_encoding::NON_ALPHANUMERIC))});
        release["assets"]
            .as_array_mut()
            .unwrap()
            .push(asset.clone());
        return (201, asset);
    }
    let root = if github {
        "/api/v3/repos/group/repo"
    } else {
        "/api/v4/projects/71"
    };
    let Some(path) = path.strip_prefix(root) else {
        return (404, json!({}));
    };
    let review = if github {
        "/pulls/17"
    } else {
        "/merge_requests/17"
    };
    let issue = "/issues/17";
    if path == "/issues/18" && method == "GET" {
        return (200, child_issue(github, base));
    }
    // GitHub serves pull requests through /issues by number.
    if github && path == "/issues/21" && method == "GET" {
        return (
            200,
            json!({"id":210,"node_id":"pull-issue-node","number":21,"html_url":format!("{base}/group/repo/pull/21"),"pull_request":{"url":format!("{base}/api/v3/repos/group/repo/pulls/21")},"title":"A pull request","body":"","user":{"id":19,"login":"actor"},"labels":[],"assignees":[],"milestone":null,"state":"open","created_at":"2026-10-11T11:00:00Z","updated_at":"2026-10-11T12:00:00Z"}),
        );
    }
    if method == "GET"
        && let Some(name) = path.strip_prefix(if github {
            "/branches/"
        } else {
            "/repository/branches/"
        })
    {
        let name = percent_encoding::percent_decode_str(name).decode_utf8_lossy();
        return if matches!(name.as_ref(), "topic" | "main") {
            (
                200,
                if github {
                    json!({"name":name,"commit":{"sha":SHA},"protected":false})
                } else {
                    json!({"name":name,"commit":{"id":SHA}})
                },
            )
        } else {
            (404, json!({"message":"404 Branch Not Found"}))
        };
    }
    if method == "GET"
        && ((github && path == "/issues/17/timeline")
            || (!github
                && matches!(
                    path,
                    "/issues/17/links" | "/issues/17/dependencies/blocked_by"
                )))
    {
        return (200, json!([]));
    }
    if path == "/issues/17/sub_issues" {
        if method == "GET" {
            return (200, json!(state.children));
        }
        if state.deny_hierarchy || state.unknown_hierarchy {
            return (403, json!({"message":"Hierarchy write denied"}));
        }
        if method == "POST" && body["sub_issue_id"] == 180 {
            state.children.push(child_issue(true, base));
            state.effects += 1;
            return (201, child_issue(true, base));
        }
    }
    if github && path == "/issues/17/lock" && matches!(method, "PUT" | "DELETE") {
        state.lifecycle.locked = method == "PUT";
        state.lifecycle.lock_reason = body["lock_reason"].clone();
        state.effects += 1;
        return (204, Value::Null);
    }
    if !github
        && matches!(path, "/issues/17/subscribe" | "/issues/17/unsubscribe")
        && method == "POST"
    {
        state.lifecycle.subscribed = path.ends_with("/subscribe");
        state.effects += 1;
        return (201, json!({}));
    }
    if method == "GET" && (path == review || path == issue) {
        return (
            200,
            if github {
                json!({
                    "id":170,"node_id":"review-node","number":17,"html_url":format!("{base}/group/repo/{}/17",if path==issue {"issues"} else {"pull"}),"repository_url":format!("{base}/api/v3/repos/group/repo"),
                    "created_at":"2026-10-11T11:00:00Z","updated_at":state.updated_at.as_deref().unwrap_or("2026-10-11T12:00:00Z"),
                    "title":state.title.as_deref().unwrap_or("Before"),"body":state.body.as_deref().unwrap_or("Before"),
                    "locked":state.lifecycle.locked,"active_lock_reason":state.lifecycle.lock_reason,"state_reason":state.lifecycle.close_reason,
                    "user":{"id":19,"login":"actor"},"state":if state.merged || state.closed {"closed"} else {"open"},"draft":false,"milestone":state.milestone.map(|id|json!({"id":id,"number":2,"title":"Tasks"})),
                    "labels":state.labels.iter().map(|name|json!({"name":name})).collect::<Vec<_>>(),
                    "assignees":state.users.iter().map(|login|json!({"login":login})).collect::<Vec<_>>(),
                    "head":{"sha":SHA,"ref":"topic","repo":{"id":71,"node_id":"repo-node"}},
                    "base":{"sha":SHA,"ref":"main","repo":{"id":71,"node_id":"repo-node"}},
                    "merged":state.merged,"merge_commit_sha":if state.merged {Some(MERGED)}else{None}
                })
            } else {
                json!({
                    "id":170,"iid":17,"project_id":71,"target_project_id":71,"source_project_id":71,
                    "web_url":format!("{base}/group/repo/-/{}/17",if path==issue {"issues"} else {"merge_requests"}),
                    "created_at":"2026-10-11T11:00:00Z","updated_at":state.updated_at.as_deref().unwrap_or("2026-10-11T12:00:00Z"),
                    "title":state.title.as_deref().unwrap_or("Before"),"description":state.body.as_deref().unwrap_or("Before"),
                    "discussion_locked":state.lifecycle.locked,"subscribed":state.lifecycle.subscribed,
                    "author":{"id":19,"username":"actor","name":"Fixture actor"},
                    "source_branch":"topic","target_branch":"main","draft":false,
                    "labels":state.labels,"assignees":state.users.iter().map(|id|json!({"id":id.parse::<u64>().unwrap(),"username":"actor"})).collect::<Vec<_>>(),"milestone":state.milestone.map(|id|json!({"id":id,"title":"Tasks"})),
                    "sha":SHA,"state":if state.merged {"merged"}else if state.closed {"closed"}else{"opened"},"detailed_merge_status":"mergeable",
                    "blocking_discussions_resolved":true,"merge_when_pipeline_succeeds":false,
                    "merge_commit_sha":if state.merged {Some(MERGED)}else{None}
                })
            },
        );
    }
    let comments = if github {
        "/issues/17/comments"
    } else {
        "/merge_requests/17/notes"
    };
    if path == comments || (!github && path == "/issues/17/notes") {
        if method == "GET" {
            return (200, json!(state.comments));
        }
        if method == "POST" {
            state.effects += 1;
            let id = 1000 + state.effects;
            let value = if github {
                json!({"id":id,"node_id":format!("comment-{id}"),"html_url":format!("{base}/group/repo/issues/17#issuecomment-{id}"),"body":body["body"],"user":{"id":19,"login":"actor"},"updated_at":"2026-10-11T12:00:00Z"})
            } else {
                json!({"id":id,"body":body["body"],"author":{"id":19,"username":"actor"},"system":false,"updated_at":"2026-10-11T12:00:00Z"})
            };
            state.comments.push(value.clone());
            return (201, value);
        }
    }
    let comment_prefix = if github {
        "/issues/comments/"
    } else {
        "/issues/17/notes/"
    };
    if let Some(id) = path
        .strip_prefix(comment_prefix)
        .and_then(|id| id.parse::<u64>().ok())
    {
        if method == "DELETE" {
            let before = state.comments.len();
            state
                .comments
                .retain(|comment| comment["id"].as_u64() != Some(id));
            if state.comments.len() == before {
                return (404, json!({}));
            }
            state.effects += 1;
            return (204, Value::Null);
        }
        if let Some(comment) = state
            .comments
            .iter_mut()
            .find(|comment| comment["id"].as_u64() == Some(id))
        {
            if matches!(method, "PATCH" | "PUT") {
                comment["body"] = body["body"].clone();
                state.effects += 1;
            }
            return (200, comment.clone());
        }
        return (404, json!({}));
    }
    // GitLab lists ancestor-group milestones too; their numbers are independent of the project's.
    if path == "/milestones" && method == "GET" {
        return (
            200,
            if github {
                json!([{"id":8,"number":2,"title":"Tasks"}])
            } else {
                json!([{"id":8,"iid":2,"title":"Tasks","project_id":71},{"id":9,"iid":3,"title":"Group plan","group_id":5}])
            },
        );
    }
    if path == "/issues/17/labels" && method == "POST" {
        for label in body["labels"].as_array().unwrap() {
            let label = label.as_str().unwrap().to_owned();
            if !state.labels.contains(&label) {
                state.labels.push(label);
            }
        }
        state.effects += 1;
        return (200, json!({}));
    }
    if method == "DELETE"
        && let Some(label) = path.strip_prefix("/issues/17/labels/")
    {
        let label = percent_encoding::percent_decode_str(label).decode_utf8_lossy();
        state.labels.retain(|value| value != label.as_ref());
        state.effects += 1;
        return (200, json!({}));
    }
    let reviews = if github { "/pulls" } else { "/merge_requests" };
    if path == reviews {
        if method == "GET" {
            return (200, json!(state.reviews));
        }
        if method == "POST" {
            if !github && body["target_project_id"].as_u64() != Some(71) {
                return (
                    400,
                    json!({"error":"target_project_id must be an exact native integer"}),
                );
            }
            state.effects += 1;
            let id = 2000 + state.effects;
            let value = if github {
                json!({"id":id,"node_id":format!("review-{id}"),"number":id,"html_url":format!("{base}/group/repo/pull/{id}"),"title":body["title"],"body":body["body"],"user":{"id":19},"head":{"repo":{"id":71},"ref":"topic"},"base":{"repo":{"id":71},"ref":body["base"]},"draft":body["draft"]})
            } else {
                json!({"id":id,"iid":id,"web_url":format!("{base}/group/repo/-/merge_requests/{id}"),"title":body["title"],"description":body["description"],"author":{"id":19},"source_project_id":71,"target_project_id":71,"source_branch":body["source_branch"],"target_branch":body["target_branch"],"draft":false})
            };
            state.reviews.push(value.clone());
            return (201, value);
        }
    }
    if path == "/issues" {
        if method == "GET" {
            return (200, json!(state.issues));
        }
        if method == "POST" {
            state.effects += 1;
            let id = 3000 + state.effects;
            let value = if github {
                json!({"id":id,"node_id":format!("issue-{id}"),"number":id,"html_url":format!("{base}/group/repo/issues/{id}"),"title":body["title"],"body":body["body"],"user":{"id":19}})
            } else {
                json!({"id":id,"iid":id,"project_id":71,"web_url":format!("{base}/group/repo/-/issues/{id}"),"title":body["title"],"description":body["description"],"author":{"id":19}})
            };
            state.issues.push(value.clone());
            return (201, value);
        }
    }
    if (path == "/issues/17/labels" || (!github && path == review))
        && body.get("labels").is_some()
        && method == "PUT"
    {
        state.effects += 1;
        state.labels = if github {
            body["labels"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect()
        } else {
            body["labels"]
                .as_str()
                .unwrap()
                .split(',')
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .collect()
        };
        return (200, json!({}));
    }
    if (path == issue || path == review) && matches!(method, "PATCH" | "PUT") {
        if !github
            && body
                .get("assignee_ids")
                .and_then(Value::as_array)
                .is_some_and(|ids| ids.iter().any(|id| id.as_u64().is_none()))
        {
            return (
                400,
                json!({"error":"assignee_ids must contain native integers, not strings or floats"}),
            );
        }
        state.effects += 1;
        if let Some(labels) = body["add_labels"].as_str() {
            for label in labels.split(',').filter(|v| !v.is_empty()) {
                if !state.labels.iter().any(|v| v == label) {
                    state.labels.push(label.into());
                }
            }
        }
        if let Some(labels) = body["remove_labels"].as_str() {
            state
                .labels
                .retain(|label| !labels.split(',').any(|v| v == label));
        }
        if body.get("milestone").is_some() {
            state.milestone = body["milestone"].as_u64().map(|_| 8);
        }
        // GitLab answers 200 and leaves the milestone unchanged for an ID it does not know.
        if let Some(id) = body.get("milestone_id").and_then(Value::as_u64) {
            match id {
                0 => state.milestone = None,
                8 | 9 => state.milestone = Some(id),
                _ => {}
            }
        }
        if let Some(value) = body["state"].as_str() {
            state.closed = value == "closed";
        }
        if let Some(value) = body["state_event"].as_str() {
            state.closed = value == "close";
        }
        if let Some(locked) = body["discussion_locked"].as_bool() {
            state.lifecycle.locked = locked;
        }
        if body.get("state_reason").is_some() {
            state.lifecycle.close_reason = body["state_reason"].clone();
        }
        if let Some(users) = body
            .get(if github { "assignees" } else { "assignee_ids" })
            .and_then(Value::as_array)
        {
            state.users = users
                .iter()
                .map(|v| {
                    if github {
                        v.as_str().unwrap().to_owned()
                    } else {
                        v.as_u64().unwrap().to_string()
                    }
                })
                .collect();
        }
        // GitLab applies Ruby `strip` to titles and `rstrip` to descriptions: ASCII whitespace and NUL only.
        const RUBY_WHITESPACE: [char; 7] = [' ', '\t', '\n', '\u{0B}', '\u{0C}', '\r', '\0'];
        if let Some(title) = body.get("title").and_then(Value::as_str) {
            state.title = Some(
                if github {
                    title
                } else {
                    title.trim_matches(RUBY_WHITESPACE)
                }
                .into(),
            );
        }
        if let Some(text) = body
            .get(if github { "body" } else { "description" })
            .and_then(Value::as_str)
        {
            state.body = Some(
                if github {
                    text
                } else {
                    text.trim_end_matches(RUBY_WHITESPACE)
                }
                .into(),
            );
        }
        return (200, json!({}));
    }
    if path == format!("{review}/merge") && method == "PUT" {
        if body["sha"] != SHA {
            return (409, json!({}));
        }
        state.effects += 1;
        state.merged = true;
        return (200, json!({"merged":true,"sha":MERGED}));
    }
    if (path == "/git/refs" || path == "/repository/tags") && method == "POST" {
        let name = if github {
            body["ref"]
                .as_str()
                .unwrap()
                .strip_prefix("refs/tags/")
                .unwrap()
        } else {
            body["tag_name"].as_str().unwrap()
        };
        if state.tags.contains_key(name) {
            return (409, json!({}));
        }
        state.effects += 1;
        state.tags.insert(
            name.into(),
            body[if github { "sha" } else { "ref" }]
                .as_str()
                .unwrap()
                .into(),
        );
        return (201, json!({}));
    }
    let tag_prefix = if github {
        "/git/ref/tags/"
    } else {
        "/repository/tags/"
    };
    if let Some(name) = path.strip_prefix(tag_prefix) {
        let name = percent_encoding::percent_decode_str(name).decode_utf8_lossy();
        return match state.tags.get(name.as_ref()) {
            Some(sha) => (
                200,
                if github {
                    json!({"ref":format!("refs/tags/{name}"),"object":{"type":"commit","sha":sha}})
                } else {
                    json!({"name":name,"target":sha,"commit":{"id":sha}})
                },
            ),
            None => (404, json!({})),
        };
    }
    if path == "/releases" && method == "POST" {
        let tag = body["tag_name"].as_str().unwrap().to_owned();
        if state.releases.contains_key(&tag) {
            return (409, json!({}));
        }
        state.effects += 1;
        let mut value = body;
        value["id"] = json!(4000 + state.effects);
        value["author"] = json!({"id":19});
        if !github {
            value["commit"] = json!({"id":state.tags.get(&tag).expect("release must reference an existing fixture tag")});
        }
        value["created_at"] = json!("2026-10-11T12:00:00Z");
        if github {
            value["html_url"] = json!(format!("{base}/group/repo/releases/tag/{tag}"));
            value["upload_url"] = json!(format!(
                "{base}/api/uploads/repos/group/repo/releases/{}/assets{{?name,label}}",
                4000 + state.effects
            ));
            value["assets"] = json!([]);
        } else {
            value["_links"] = json!({"self":format!("{base}/group/repo/-/releases/{tag}")});
            value["assets"] = json!({"links":[],"sources":[],"count":0});
        }
        state.releases.insert(tag, value.clone());
        return (201, value);
    }
    let release_prefix = if github {
        "/releases/tags/"
    } else {
        "/releases/"
    };
    if let Some(tag) = path.strip_prefix(release_prefix) {
        let tag = percent_encoding::percent_decode_str(tag).decode_utf8_lossy();
        return match state.releases.get(tag.as_ref()) {
            Some(value) => (200, value.clone()),
            None => (404, json!({})),
        };
    }
    if github && let Some(suffix) = path.strip_prefix("/releases/") {
        let (id, assets) = suffix
            .strip_suffix("/assets")
            .map_or((suffix, false), |id| (id, true));
        if let Ok(id) = id.parse::<u64>() {
            let Some(release) = state
                .releases
                .values_mut()
                .find(|release| release["id"].as_u64() == Some(id))
            else {
                return (404, json!({}));
            };
            if method == "GET" {
                return (
                    200,
                    if assets {
                        release["assets"].clone()
                    } else {
                        release.clone()
                    },
                );
            }
            if method == "PATCH" && !assets {
                for key in ["draft", "name", "body", "prerelease"] {
                    if let Some(value) = body.get(key) {
                        release[key] = value.clone();
                    }
                }
                state.effects += 1;
                return (200, release.clone());
            }
        }
    }
    (404, json!({}))
}
impl Fixture {
    pub async fn start(provider: ForgeKind) -> Result<Self> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let ca_key = rcgen::KeyPair::generate()?;
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new())?;
        // Its own name: Windows takes a leaf whose issuer equals its subject (rcgen's default for both) as self-signed.
        ca_params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Noli test CA");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::CrlSign,
        ];
        let ca = ca_params.self_signed(&ca_key)?;
        let pem = ca.pem();
        let trust = CaTrust::from_pem(pem.as_bytes())?;
        let key = rcgen::KeyPair::generate()?;
        let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])?
            .signed_by(&key, &rcgen::Issuer::from_params(&ca_params, &ca_key))?;
        let config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )?;
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("https://{}", listener.local_addr()?);
        let origin = ForgeOrigin {
            artifact_registry_base: None,
            id: ForgeOriginId(base.clone()),
            provider,
            web_base: base.clone(),
            rest_base: format!(
                "{base}/api/{}",
                if provider == ForgeKind::Github {
                    "v3"
                } else {
                    "v4"
                }
            ),
            graphql_base: Some(format!("{base}/api/graphql")),
            ca_policy: Some(trust.policy_ref()),
            revision: 1,
        };
        let state = Arc::new(Mutex::new(State::default()));
        let drop_response = Arc::new(AtomicBool::new(false));
        let stop = CancellationToken::new();
        let read_gate = Arc::new(Mutex::new(None::<Arc<ReadGate>>));
        let task_state = state.clone();
        let task_drop = drop_response.clone();
        let task_stop = stop.clone();
        let task_gate = read_gate.clone();
        tokio::spawn(async move {
            loop {
                let accepted =
                    tokio::select! {_=task_stop.cancelled()=>return,value=listener.accept()=>value};
                let Ok((socket, _)) = accepted else {
                    return;
                };
                let acceptor = acceptor.clone();
                let state = task_state.clone();
                let drop_response = task_drop.clone();
                let base = base.clone();
                let read_gate = task_gate.clone();
                let stop = task_stop.clone();
                tokio::spawn(async move {
                    let Ok(mut stream) = acceptor.accept(socket).await else {
                        return;
                    };
                    let mut bytes = Vec::new();
                    let mut buffer = [0u8; 4096];
                    let end = loop {
                        let n = stream.read(&mut buffer).await.unwrap_or(0);
                        if n == 0 || bytes.len() > 1024 * 1024 {
                            return;
                        }
                        bytes.extend_from_slice(&buffer[..n]);
                        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                            break end + 4;
                        }
                    };
                    let header = String::from_utf8_lossy(&bytes[..end]).to_string();
                    let mut first = header.lines().next().unwrap_or("").split_ascii_whitespace();
                    let method = first.next().unwrap_or("").to_owned();
                    let target = first.next().unwrap_or("");
                    let path = target.split('?').next().unwrap_or("").to_owned();
                    let get = |key: &str| {
                        header
                            .lines()
                            .filter_map(|line| line.split_once(':'))
                            .find(|(k, _)| k.eq_ignore_ascii_case(key))
                            .map(|(_, v)| v.trim())
                    };
                    if get("authorization") != Some(format!("Bearer {TOKEN}").as_str()) {
                        let _=stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                        return;
                    }
                    let length = get("content-length")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(0);
                    if length > 1024 * 1024 {
                        return;
                    }
                    while bytes.len() < end + length {
                        let n = stream.read(&mut buffer).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        bytes.extend_from_slice(&buffer[..n]);
                    }
                    let body = if method == "POST"
                        && path.starts_with("/api/uploads/repos/group/repo/releases/")
                    {
                        let name = target.split_once('?').and_then(|(_, query)| {
                            url::form_urlencoded::parse(query.as_bytes())
                                .find(|(key, _)| key == "name")
                                .map(|(_, value)| value.into_owned())
                        });
                        json!({"fixture_upload":{"name":name,"size":length,"sha256":format!("{:x}",Sha256::digest(&bytes[end..end+length]))}})
                    } else if length == 0 {
                        Value::Null
                    } else {
                        serde_json::from_slice(&bytes[end..end + length]).unwrap_or(Value::Null)
                    };
                    let graphql_read = path == "/api/graphql"
                        && body["query"]
                            .as_str()
                            .is_some_and(|query| query.trim_start().starts_with("query "));
                    let (status, value) = route(
                        &mut state.lock(),
                        provider == ForgeKind::Github,
                        &method,
                        &path,
                        body,
                        &base,
                    );
                    let pause = {
                        let mut gate = read_gate.lock();
                        if method == "GET"
                            && gate
                                .as_ref()
                                .is_some_and(|gate| path.ends_with(&gate.suffix))
                        {
                            gate.take()
                        } else {
                            None
                        }
                    };
                    if let Some(pause) = pause {
                        pause.entered.notify_one();
                        tokio::select! {_=pause.release.notified()=>{},_=stop.cancelled()=>return};
                    }
                    if method != "GET"
                        && !graphql_read
                        && drop_response.swap(false, Ordering::SeqCst)
                    {
                        return;
                    }
                    let body = serde_json::to_vec(&value).unwrap();
                    let response = format!(
                        "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nX-OAuth-Scopes: repo\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Ok(Self {
            origin,
            pem,
            state,
            drop_response,
            read_gate,
            stop,
        })
    }
    pub fn pause_next_read(&self, suffix: &str) -> Arc<ReadGate> {
        let gate = Arc::new(ReadGate {
            suffix: suffix.into(),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        assert!(
            self.read_gate.lock().replace(gate.clone()).is_none(),
            "Only one fixture read gate may be armed"
        );
        gate
    }
    pub fn reset(&self) {
        *self.state.lock() = State::default();
        self.state
            .lock()
            .tags
            .insert("release-v1".into(), SHA.into());
        self.drop_response.store(false, Ordering::SeqCst);
    }
    pub fn client(&self) -> Result<ForgeClient> {
        let transport = NativeTransport::new(TransportConfig {
            mutation_spacing: Duration::ZERO,
            requests_per_window: 10000,
            ..TransportConfig::default()
        })?;
        Ok(transport.client(
            self.origin.clone(),
            Some(CaTrust::from_pem(self.pem.as_bytes())?),
            ActorContext::Account {
                id: ForgeAccountId("0199d3a0-0000-7000-8000-000000000171".into()),
                credential: BearerCredential::new(TOKEN)?,
            },
        )?)
    }
    pub fn identity(&self, index: usize) -> Result<ForgeMutationIdentity> {
        let github = self.origin.provider == ForgeKind::Github;
        let repository = if github {
            StableRepositoryId::Github {
                repository_id: "71".into(),
                node_id: "repo-node".into(),
            }
        } else {
            StableRepositoryId::Gitlab {
                project_id: "71".into(),
            }
        };
        let payload = match index {
            0 => ForgeMutationPayload::Comment {
                body: "Exact comment".into(),
            },
            1 => ForgeMutationPayload::SetLabels {
                labels: vec!["ready".into()],
            },
            2 => ForgeMutationPayload::CreateReview {
                title: "Native review".into(),
                body: "Exact review".into(),
                head_repository: repository.clone(),
                head_ref: "topic".into(),
                base_ref: "main".into(),
                draft: false,
            },
            6 => ForgeMutationPayload::CreateIssue {
                title: "Native issue".into(),
                body: "Exact issue".into(),
            },
            7 => ForgeMutationPayload::SetAssignees {
                users: vec![if github { "actor" } else { "19" }.into()],
            },
            _ => ForgeMutationPayload::SetFields {
                title: Some("After".into()),
                body: Some("After body".into()),
            },
        };
        let precondition = match index {
            0 | 8 => ForgeMutationPrecondition::UpdatedAt {
                value: "2026-10-11T12:00:00Z".into(),
            },
            1 => ForgeMutationPrecondition::Labels { values: vec![] },
            7 => ForgeMutationPrecondition::Assignees { values: vec![] },
            _ => ForgeMutationPrecondition::Create,
        };
        let resource_target = matches!(index, 0 | 1 | 7 | 8);
        let kind = if resource_target {
            ForgeResourceKind::Review
        } else {
            ForgeResourceKind::Repository
        };
        let resource = if github {
            ForgeResourceId::Github {
                id: if resource_target { "170" } else { "71" }.into(),
                node_id: Some(
                    if resource_target {
                        "review-node"
                    } else {
                        "repo-node"
                    }
                    .into(),
                ),
                number: if resource_target {
                    Some("17".into())
                } else {
                    None
                },
            }
        } else {
            ForgeResourceId::Gitlab {
                id: if resource_target { "170" } else { "71" }.into(),
                number: if resource_target {
                    Some("17".into())
                } else {
                    None
                },
            }
        };
        let account = ForgeAccountId("0199d3a0-0000-7000-8000-000000000171".into());
        Ok(ForgeMutationIdentity {
            operation_id: format!("0199d3a0-0000-7000-8000-{:012x}", index + 1),
            command_id: format!("command-{index}"),
            subject: noli_ui_api::ForgeApprovalSubject::Thread {
                thread_id: "thread-171".into(),
            },
            owner: noli_ui_api::ForgeMutationOwner::Rpc {
                session_id: "fixture-session".into(),
            },
            actor: ForgeActingIdentity {
                origin: self.origin.id.clone(),
                account: account.clone(),
                user_id: "19".into(),
                login: "actor".into(),
                authorization_generation: 1,
                binding_generation: Some(1),
            },
            context: ForgeCacheContext {
                repository: ForgeRepositoryRef {
                    origin: self.origin.id.clone(),
                    id: repository.clone(),
                },
                account: account.clone(),
                authorization_generation: 1,
                binding_generation: Some(1),
                origin_revision: 1,
                ca_policy: self.origin.ca_policy.clone(),
            },
            target: ForgeResourceHandle {
                origin: self.origin.id.clone(),
                account,
                repository,
                kind,
                resource,
                web_url: format!("{}/group/repo", self.origin.web_base),
            },
            payload_digest: mutations::payload_digest(&payload)?,
            payload,
            precondition,
        })
    }
}
pub async fn qualify_native() -> Result<()> {
    for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
        let fixture = Fixture::start(provider).await?;
        let client = fixture.client()?;
        for index in [0, 1, 2, 6, 7, 8] {
            for fault in 0..3 {
                fixture.reset();
                let op = fixture.identity(index)?;
                let cancel = CancellationToken::new();
                let prepared = mutations::prepare(&client, &op, &cancel).await?;
                if fault == 0 {
                    cancel.cancel();
                } else if fault == 1 {
                    fixture.drop_response.store(true, Ordering::SeqCst);
                }
                let sent = mutations::dispatch(&client, prepared, &cancel).await;
                assert_eq!(
                    sent.is_ok(),
                    fault == 2,
                    "{provider:?} operation {index} fault {fault}"
                );
                let fresh = fixture.client()?;
                let outcome = mutations::reconcile(&fresh, &op, &CancellationToken::new()).await?;
                assert_eq!(
                    fixture.state.lock().effects,
                    usize::from(fault != 0),
                    "duplicate provider effects"
                );
                assert_eq!(
                    matches!(outcome, Reconciliation::Acknowledged(_)),
                    fault != 0,
                    "{provider:?} operation {index} fault {fault}: {outcome:?}"
                );
                let _ = mutations::reconcile(&fresh, &op, &CancellationToken::new()).await?;
                assert_eq!(fixture.state.lock().effects, usize::from(fault != 0));
            }
        }
        for index in [0, 2, 6] {
            fixture.reset();
            let op = fixture.identity(index)?;
            let cancel = CancellationToken::new();
            mutations::dispatch(
                &client,
                mutations::prepare(&client, &op, &cancel).await?,
                &cancel,
            )
            .await?;
            {
                let mut state = fixture.state.lock();
                let values = match index {
                    0 => &mut state.comments,
                    2 => &mut state.reviews,
                    _ => &mut state.issues,
                };
                let duplicate = values[0].clone();
                values.push(duplicate);
            }
            assert!(matches!(
                mutations::reconcile(&client, &op, &cancel).await?,
                Reconciliation::Unknown(_)
            ));
            {
                let mut state = fixture.state.lock();
                let values = match index {
                    0 => &mut state.comments,
                    2 => &mut state.reviews,
                    _ => &mut state.issues,
                };
                values.pop();
                let key = if provider == ForgeKind::Github || index == 0 {
                    "body"
                } else {
                    "description"
                };
                values[0][key] = json!(format!("Edited {}", values[0][key].as_str().unwrap()));
            }
            assert!(matches!(
                mutations::reconcile(&client, &op, &cancel).await?,
                Reconciliation::Unknown(_)
            ));
            assert_eq!(fixture.state.lock().effects, 1);
        }
        for index in [0, 2, 6] {
            fixture.reset();
            let op = fixture.identity(index)?;
            let cancel = CancellationToken::new();
            mutations::dispatch(
                &client,
                mutations::prepare(&client, &op, &cancel).await?,
                &cancel,
            )
            .await?;
            let original = {
                let state = fixture.state.lock();
                match index {
                    0 => state.comments[0].clone(),
                    2 => state.reviews[0].clone(),
                    _ => state.issues[0].clone(),
                }
            };
            for bad_id in [json!(0), json!("0"), json!("18446744073709551616")] {
                {
                    let mut state = fixture.state.lock();
                    let values = match index {
                        0 => &mut state.comments,
                        2 => &mut state.reviews,
                        _ => &mut state.issues,
                    };
                    values[0] = original.clone();
                    values[0]["id"] = bad_id;
                }
                assert!(
                    matches!(
                        mutations::reconcile(&client, &op, &cancel).await?,
                        Reconciliation::Unknown(_)
                    ),
                    "invalid native ID must not acknowledge"
                );
            }
            {
                let mut state = fixture.state.lock();
                let values = match index {
                    0 => &mut state.comments,
                    2 => &mut state.reviews,
                    _ => &mut state.issues,
                };
                values[0] = original.clone();
                values[0][if provider == ForgeKind::Github {
                    "user"
                } else {
                    "author"
                }]["id"] = json!(20);
            }
            assert!(
                matches!(
                    mutations::reconcile(&client, &op, &cancel).await?,
                    Reconciliation::Unknown(_)
                ),
                "another author must not acknowledge"
            );
            if provider == ForgeKind::Github && index == 6 {
                {
                    let mut state = fixture.state.lock();
                    state.issues[0] = original;
                    state.issues[0]["pull_request"] =
                        json!({"url":"https://example.invalid/pulls/1"});
                }
                assert!(
                    matches!(
                        mutations::reconcile(&client, &op, &cancel).await?,
                        Reconciliation::Unknown(_)
                    ),
                    "a pull request returned by /issues is not an issue creation"
                );
            }
            assert_eq!(fixture.state.lock().effects, 1);
        }
        if provider == ForgeKind::Gitlab {
            fixture.reset();
            let mut op = fixture.identity(7)?;
            let cancel = CancellationToken::new();
            op.payload = ForgeMutationPayload::SetAssignees {
                users: vec!["9007199254740993".into()],
            };
            op.payload_digest = mutations::payload_digest(&op.payload)?;
            mutations::dispatch(
                &client,
                mutations::prepare(&client, &op, &cancel).await?,
                &cancel,
            )
            .await?;
            assert_eq!(fixture.state.lock().users, vec!["9007199254740993"]);
            assert!(matches!(
                mutations::reconcile(&client, &op, &cancel).await?,
                Reconciliation::Acknowledged(_)
            ));
            fixture.reset();
            op.payload = ForgeMutationPayload::SetAssignees {
                users: vec!["18446744073709551616".into()],
            };
            op.payload_digest = mutations::payload_digest(&op.payload)?;
            assert!(matches!(
                mutations::prepare(&client, &op, &cancel).await,
                Err(noli_forge::ForgeError::Input(_))
            ));
            assert_eq!(
                fixture.state.lock().effects,
                0,
                "Overflow must fail before any native send"
            );
        }
        println!(
            "PASS {provider:?}: native send faults; exact evidence; duplicate/edited markers unknown"
        );
    }
    Ok(())
}
#[tokio::test]
async fn native_effects_faults_and_edited_markers() -> Result<()> {
    qualify_native().await
}
