use std::collections::HashSet;

use serde::de::DeserializeOwned;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::trust::{parse_base, parse_url, within_base};
use super::*;

#[derive(Debug, Clone, Copy)]
pub struct PageLimits {
    pub max_items: usize,
    pub max_pages: usize,
}

impl Default for PageLimits {
    fn default() -> Self {
        Self {
            max_items: 1000,
            max_pages: 10,
        }
    }
}

impl PageLimits {
    fn validate(self) -> Result<(), ForgeError> {
        if self.max_items == 0
            || self.max_items > 100_000
            || self.max_pages == 0
            || self.max_pages > 1000
        {
            return Err(ForgeError::Input("Invalid forge pagination bounds.".into()));
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct PageResult<T> {
    pub items: Vec<T>,
    pub pages: usize,
    pub truncation: Option<Truncation>,
}

#[derive(Debug)]
pub struct CursorPage<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

#[derive(Debug)]
pub struct RestPage<T> {
    pub items: Vec<T>,
    pub next_page: Option<u32>,
    pub truncated: bool,
    pub reported_total: Option<u64>,
}

/// One resumable browser page. A provider continuation cannot change the endpoint or filters.
pub async fn request_rest_page<T: DeserializeOwned>(
    client: &(impl ForgeRequester + ?Sized), request: ApiRequest,
    items_pointer: &str, page: u32, page_size: u32, cancel: &CancellationToken,
) -> Result<RestPage<T>, ForgeError> {
    if !(1..=20).contains(&page) || !(1..=50).contains(&page_size) {
        return Err(ForgeError::Input("Forge browser pagination exceeds its bound.".into()));
    }
    request_rest_page_with_limits(client,request,items_pointer,page,page_size,20,cancel).await
}

/// One bounded native page with the same continuation fences as browser reads.
/// Native admission may inspect up to 10,000 entries; browser callers retain
/// their smaller display policy through `request_rest_page`.
pub async fn request_rest_page_with_limits<T: DeserializeOwned>(
    client: &(impl ForgeRequester + ?Sized), mut request: ApiRequest,
    items_pointer: &str, page: u32, page_size: u32, max_pages: u32, cancel: &CancellationToken,
) -> Result<RestPage<T>, ForgeError> {
    if !(1..=100).contains(&max_pages) || !(1..=max_pages).contains(&page) || !(1..=100).contains(&page_size) {
        return Err(ForgeError::Input("Forge native pagination exceeds its bound.".into()));
    }
    let Intent::Rest { path, method: None, .. } = &request.intent else {
        return Err(ForgeError::Input("Browser pages require a REST read.".into()));
    };
    if !matches!(request.redirects, RedirectPolicy::SameOrigin) {
        return Err(ForgeError::Input("Browser pages cannot use signed redirects.".into()));
    }
    let mut base = parse_base(&client.origin().rest_base, true)?;
    if !base.path().ends_with('/') { base.set_path(&format!("{}/", base.path())); }
    let current = base.join(path).map_err(|_| ForgeError::Input("Invalid browser page path.".into()))?;
    if request.query.iter().any(|(key, _)| key == "page" || key == "per_page") {
        return Err(ForgeError::Input("Page arguments must use the bounded page interface.".into()));
    }
    request.query.push(("per_page".into(), page_size.to_string()));
    request.query.push(("page".into(), page.to_string()));
    request.max_bytes = request.max_bytes.min(1024 * 1024);
    request.validators = Validators::default();
    let response = client.request(request.clone(), cancel).await?;
    if response.status != 200 || response.truncation.is_some() {
        return Err(ForgeError::Failed("Forge browser page requires a complete response.".into()));
    }
    let mut body: serde_json::Value = response.json()?;
    let incomplete = body.get("incomplete_results").and_then(serde_json::Value::as_bool).unwrap_or(false);
    let reported_total = body.get("total_count").map(|value| value.as_u64()
        .ok_or_else(|| ForgeError::Failed("Forge search count must be a nonnegative integer.".into()))).transpose()?;
    if client.origin().provider == noli_ui_api::ForgeKind::Github && path == "search/issues" && reported_total.is_none() {
        return Err(ForgeError::Failed("GitHub issue search omitted its native total count.".into()));
    }
    let total_limited = reported_total.is_some_and(|total| total > u64::from(page_size) * u64::from(max_pages));
    let values = body.pointer_mut(items_pointer).and_then(serde_json::Value::as_array_mut)
        .ok_or_else(|| ForgeError::Failed("Forge browser page has no item array.".into()))?;
    if values.len() > page_size as usize { return Err(ForgeError::Failed("Forge page exceeds requested item bound.".into())); }
    let items = values.drain(..).map(|value| serde_json::from_value(value)
        .map_err(|_| ForgeError::Failed("Invalid forge browser page item.".into()))).collect::<Result<Vec<T>, _>>()?;
    let mut next_page = None;
    if let Some(link) = next_link(&response.headers)? {
        let next = current.join(&link).map_err(|_| ForgeError::Failed("Invalid forge continuation.".into()))?;
        let next = parse_url(next.as_str(), base.scheme() == "http")?;
        if !same_origin(&base, &next) || !within_base(&base, &next) || next.path() != current.path() || next.fragment().is_some() {
            return Err(ForgeError::PermissionDenied("Forge continuation leaves its repository endpoint.".into()));
        }
        // Noli never follows the provider's continuation URL: the next call rebuilds
        // the caller's own request with only the page number changed. Providers
        // normalize their links (GitLab adds `id` and `with_labels_details`, and
        // rewrites `labels=a,b` as repeated `labels[]`), so only the page and page
        // size, which define the page numbering, must agree.
        let pairs: Vec<_> = next.query_pairs().map(|(k,v)| (k.into_owned(),v.into_owned())).collect();
        let pages: Vec<_> = pairs.iter().filter(|(k,_)| k == "page").collect();
        let number = pages.first().and_then(|(_,v)| v.parse::<u32>().ok());
        if pages.len() != 1 || number != Some(page + 1) {
            return Err(ForgeError::Failed("Forge continuation repeated or skipped a page.".into()));
        }
        let sizes: Vec<_> = pairs.iter().filter(|(k,_)| k == "per_page").collect();
        if sizes.len() > 1 || sizes.first().is_some_and(|(_,v)| v.parse::<u32>().ok() != Some(page_size)) {
            return Err(ForgeError::Failed("Forge continuation changed its page size.".into()));
        }
        next_page = number;
    }
    let mut page_headers = response.headers.get_all("x-next-page").iter();
    if let Some(value) = page_headers.next() {
        if page_headers.next().is_some() { return Err(ForgeError::Failed("Forge returned duplicate next-page headers.".into())); }
        let value = value.to_str().map_err(|_| ForgeError::Failed("Invalid next-page header.".into()))?;
        let header_next = if value.is_empty() { None } else {
            if !value.bytes().all(|byte| byte.is_ascii_digit()) { return Err(ForgeError::Failed("Invalid next-page number.".into())); }
            let number = value.parse::<u32>().map_err(|_| ForgeError::Failed("Invalid next-page number.".into()))?;
            if number != page + 1 { return Err(ForgeError::Failed("Forge continuation repeated or skipped a page.".into())); }
            Some(number)
        };
        if response.headers.contains_key("link") && next_page != header_next {
            return Err(ForgeError::Failed("Forge Link and next-page headers disagree.".into()));
        }
        next_page = header_next;
    }
    let capped = next_page.is_some_and(|next| next > max_pages);
    Ok(RestPage { items, next_page: next_page.filter(|next| *next <= max_pages), truncated: incomplete || capped || total_limited, reported_total })
}

/// The JSON pointer selects a REST array; use the empty pointer for a root
/// array. Link targets must stay inside the configured REST base. No raw
/// next URL escapes this client, and a body cap never becomes partial JSON.
pub async fn paginate_rest<T: DeserializeOwned>(
    client: &(impl ForgeRequester + ?Sized),
    mut request: ApiRequest,
    items_pointer: &str,
    limits: PageLimits,
    cancel: &CancellationToken,
) -> Result<PageResult<T>, ForgeError> {
    limits.validate()?;
    let mut base = parse_base(&client.origin().rest_base, true)?;
    if !base.path().ends_with('/') {
        base.set_path(&format!("{}/", base.path()));
    }
    if !matches!(request.intent, Intent::Rest { method: None, .. })
        || !matches!(request.redirects, RedirectPolicy::SameOrigin)
    {
        return Err(ForgeError::Input(
            "REST pagination requires an API read without signed redirects.".into(),
        ));
    }
    let mut result = PageResult {
        items: Vec::new(),
        pages: 0,
        truncation: None,
    };
    let mut seen = HashSet::new();
    loop {
        let response = client.request(request.clone(), cancel).await?;
        result.pages += 1;
        if let Some(reason) = response.truncation {
            result.truncation = Some(reason);
            return Ok(result);
        }
        let mut json: serde_json::Value = response.json()?;
        let array = json
            .pointer_mut(items_pointer)
            .and_then(|value| value.as_array_mut())
            .ok_or_else(|| {
                ForgeError::Failed("Forge REST page did not contain the expected array.".into())
            })?;
        let remaining = limits.max_items - result.items.len();
        let extra = array.len() > remaining;
        for item in array.drain(..array.len().min(remaining)) {
            result.items.push(
                serde_json::from_value(item)
                    .map_err(|_| ForgeError::Failed("Invalid forge REST page item.".into()))?,
            );
        }
        let current = match &request.intent {
            Intent::Rest { path, .. } => base.join(path)
                .map_err(|_| ForgeError::Input("Invalid REST pagination path.".into()))?,
            _ => return Err(ForgeError::Input("Invalid REST pagination intent.".into())),
        };
        let next = rest_continuation(&response.headers, &current, &request.query)?;
        if extra || (result.items.len() == limits.max_items && next.is_some()) {
            result.truncation = Some(Truncation::Items);
            return Ok(result);
        }
        let Some(next) = next else {
            return Ok(result);
        };
        if result.pages == limits.max_pages {
            result.truncation = Some(Truncation::Pages);
            return Ok(result);
        }
        let next = current
            .join(&next)
            .map_err(|_| ForgeError::Failed("Invalid forge next-page link.".into()))?;
        let next = parse_url(next.as_str(), base.scheme() == "http")?;
        if !same_origin(&base, &next) || !within_base(&base, &next) {
            return Err(ForgeError::PermissionDenied(
                "Forge next-page link leaves its configured API base.".into(),
            ));
        }
        if !seen.insert(next.as_str().to_owned()) {
            return Err(ForgeError::Failed(
                "Forge pagination repeated a page.".into(),
            ));
        }
        set_rest_page(&mut request, &base, &next)?;
        request.validators = Validators::default();
    }
}

/// Standard GraphQL `nodes` or `edges { node }` connections with pageInfo.
/// The query must use `cursor_variable` in its pagination argument and ask
/// for rateLimit cost/remaining/resetAt where the provider supports it.
pub async fn paginate_graphql<T: DeserializeOwned>(
    client: &(impl ForgeRequester + ?Sized),
    mut request: ApiRequest,
    connection_pointer: &str,
    cursor_variable: &str,
    limits: PageLimits,
    cancel: &CancellationToken,
) -> Result<PageResult<T>, ForgeError> {
    limits.validate()?;
    let Intent::Graphql {
        body,
        mutation: false,
        ..
    } = &request.intent
    else {
        return Err(ForgeError::Input(
            "Cursor pagination requires a GraphQL query.".into(),
        ));
    };
    if cursor_variable.is_empty() || cursor_variable.len() > 128 {
        return Err(ForgeError::Input("Invalid GraphQL cursor variable.".into()));
    }
    let mut document: serde_json::Value = serde_json::from_slice(body)
        .map_err(|_| ForgeError::Input("Invalid GraphQL request body.".into()))?;
    let mut seen = HashSet::new();
    let mut result = PageResult {
        items: Vec::new(),
        pages: 0,
        truncation: None,
    };
    loop {
        let response = client.request(request.clone(), cancel).await?;
        result.pages += 1;
        if let Some(reason) = response.truncation {
            result.truncation = Some(reason);
            return Ok(result);
        }
        let mut json: serde_json::Value = response.json()?;
        let connection = json
            .pointer_mut(connection_pointer)
            .ok_or_else(|| ForgeError::Failed("Forge GraphQL connection is missing.".into()))?;
        let page: CursorPage<T> = cursor_page(connection, limits.max_items - result.items.len())?;
        result.items.extend(page.items);
        let Some(cursor) = page.next_cursor else {
            return Ok(result);
        };
        if result.items.len() == limits.max_items {
            result.truncation = Some(Truncation::Items);
            return Ok(result);
        }
        if result.pages == limits.max_pages {
            result.truncation = Some(Truncation::Pages);
            return Ok(result);
        }
        if !seen.insert(cursor.clone()) {
            return Err(ForgeError::Failed(
                "Forge GraphQL pagination repeated a cursor.".into(),
            ));
        }
        document
            .get_mut("variables")
            .and_then(|v| v.as_object_mut())
            .ok_or_else(|| ForgeError::Input("GraphQL variables must be an object.".into()))?
            .insert(cursor_variable.into(), cursor.into());
        if let Intent::Graphql { body, .. } = &mut request.intent {
            *body = serde_json::to_vec(&document)
                .map_err(|_| ForgeError::Input("Could not encode the next GraphQL page.".into()))?
                .into();
        }
    }
}

fn cursor_page<T: DeserializeOwned>(
    connection: &mut serde_json::Value,
    remaining: usize,
) -> Result<CursorPage<T>, ForgeError> {
    let invalid =
        || ForgeError::Failed("Forge GraphQL page has invalid connection/pageInfo data.".into());
    let has_next = connection
        .pointer("/pageInfo/hasNextPage")
        .and_then(|v| v.as_bool())
        .ok_or_else(invalid)?;
    let cursor = connection
        .pointer("/pageInfo/endCursor")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    if has_next
        && cursor
            .as_ref()
            .is_none_or(|v| v.is_empty() || v.len() > 16 * 1024)
    {
        return Err(invalid());
    }
    let nodes = connection.get("nodes").is_some();
    let values = connection
        .get_mut(if nodes { "nodes" } else { "edges" })
        .and_then(|v| v.as_array_mut())
        .ok_or_else(invalid)?;
    let extra = values.len() > remaining;
    let mut items = Vec::with_capacity(values.len().min(remaining));
    for mut value in values.drain(..values.len().min(remaining)) {
        if !nodes {
            value = value.get_mut("node").ok_or_else(invalid)?.take();
        }
        items.push(serde_json::from_value(value).map_err(|_| invalid())?);
    }
    // A cap inside the final page is still truncation even with hasNextPage=false.
    let next_cursor = if extra {
        Some(cursor.unwrap_or_default())
    } else if has_next {
        cursor
    } else {
        None
    };
    Ok(CursorPage { items, next_cursor })
}

fn set_rest_page(request: &mut ApiRequest, base: &Url, next: &Url) -> Result<(), ForgeError> {
    let path = next.path().strip_prefix(base.path()).ok_or_else(|| {
        ForgeError::PermissionDenied("Forge next-page path leaves its API base.".into())
    })?;
    if let Intent::Rest { path: target, .. } = &mut request.intent {
        *target = path.into();
    }
    request.query = next
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    Ok(())
}

fn rest_continuation(
    headers: &HeaderMap, current: &Url, query: &[(String, String)],
) -> Result<Option<String>, ForgeError> {
    let link = next_link(headers)?;
    let mut values = headers.get_all("x-next-page").iter();
    let Some(value) = values.next() else { return Ok(link); };
    let invalid = || ForgeError::Failed("Invalid or contradictory forge next-page headers.".into());
    if values.next().is_some() { return Err(invalid()); }
    let value = value.to_str().map_err(|_| invalid())?;
    let number = if value.is_empty() { None } else {
        if !value.bytes().all(|byte| byte.is_ascii_digit()) { return Err(invalid()); }
        let next = value.parse::<u32>().map_err(|_| invalid())?;
        let pages: Vec<_> = query.iter().filter(|(key, _)| key == "page").collect();
        if pages.len() > 1 { return Err(invalid()); }
        let page = pages.first().map(|(_, value)| value.parse::<u32>())
            .transpose().map_err(|_| invalid())?.unwrap_or(1);
        if page == 0 || page.checked_add(1) != Some(next) { return Err(invalid()); }
        Some(next)
    };
    if headers.contains_key("link") {
        let linked = link.as_ref().map(|link| {
            let target = current.join(link).map_err(|_| invalid())?;
            let pages: Vec<_> = target.query_pairs().filter(|(key, _)| key == "page").collect();
            if pages.len() != 1 { return Err(invalid()); }
            pages[0].1.parse::<u32>().map_err(|_| invalid())
        }).transpose()?;
        if linked != number { return Err(invalid()); }
        return Ok(link);
    }
    Ok(number.map(|number| {
        let mut target = current.clone();
        target.set_query(None);
        target.query_pairs_mut().extend_pairs(query.iter().filter(|(key, _)| key != "page")
            .map(|(key, value)| (key.as_str(), value.as_str())))
            .append_pair("page", &number.to_string());
        target.into()
    }))
}

fn next_link(headers: &reqwest::header::HeaderMap) -> Result<Option<String>, ForgeError> {
    let mut next = None;
    for header in headers.get_all("link") {
        let text = header
            .to_str()
            .map_err(|_| ForgeError::Failed("Forge returned an invalid Link header.".into()))?;
        if text.len() > 32 * 1024 {
            return Err(ForgeError::Failed(
                "Forge Link header exceeds its bound.".into(),
            ));
        }
        // Commas in URL paths or quoted parameter values are not separators.
        let mut start = 0;
        let mut angle = false;
        let mut quoted = false;
        for (index, ch) in text
            .char_indices()
            .chain(std::iter::once((text.len(), ',')))
        {
            match ch {
                '<' if !quoted => angle = true,
                '>' if !quoted => angle = false,
                '"' if !angle => quoted = !quoted,
                _ => {}
            }
            if ch != ',' || angle || quoted {
                continue;
            }
            let entry = text[start..index].trim();
            start = index + 1;
            let Some(rest) = entry.strip_prefix('<') else {
                continue;
            };
            let Some((url, params)) = rest.split_once('>') else {
                continue;
            };
            let mut relations = params.split(';').filter_map(|parameter| parameter.trim().split_once('='))
                .filter(|(name, _)| name.trim().eq_ignore_ascii_case("rel"));
            let relation = relations.next();
            if relations.next().is_some() {
                return Err(ForgeError::Failed("Forge Link entry contains duplicate relation parameters.".into()));
            }
            let is_next = relation.is_some_and(|(_, value)| value.trim().trim_matches('"')
                .split_ascii_whitespace().any(|relation| relation == "next"));
            if is_next {
                if next.is_some() {
                    return Err(ForgeError::Failed(
                        "Forge returned ambiguous next-page links.".into(),
                    ));
                }
                next = Some(url.to_owned());
            }
        }
    }
    Ok(next)
}

#[cfg(test)]
#[allow(clippy::unwrap_used,clippy::expect_used)]
mod bounded_page_tests {
    use super::*;
    use serde_json::{Value,json};
    use std::collections::VecDeque;
    use parking_lot::Mutex;

    struct Fixture {origin:ForgeOrigin,responses:Mutex<VecDeque<ApiResponse>>,requests:Mutex<Vec<ApiRequest>>}
    impl ForgeRequester for Fixture {
        fn origin(&self)->&ForgeOrigin {&self.origin}
        async fn request(&self,request:ApiRequest,_cancel:&CancellationToken)->Result<ApiResponse,ForgeError> {
            self.requests.lock().push(request);Ok(self.responses.lock().pop_front().expect("Unexpected page request"))
        }
    }
    fn fixture(responses:Vec<ApiResponse>)->Fixture {
        Fixture {origin:crate::origins::default_origin(ForgeKind::Github,"https://forge.fixture.invalid").unwrap(),responses:Mutex::new(responses.into()),requests:Mutex::new(Vec::new())}
    }
    fn response(total:u32,count:usize,link:Option<&str>)->ApiResponse {
        let mut headers=HeaderMap::new();if let Some(link)=link {headers.insert("link",link.parse().unwrap());}
        ApiResponse {status:200,headers,body:ApiBody::Bytes(serde_json::to_vec(&json!({"total_count":total,"repositories":vec![json!({"id":17});count]})).unwrap()),validators:Validators::default(),truncation:None}
    }

    #[tokio::test]
    async fn rest_pagination_header_combinations() {
        for (link, header, valid) in [
            (Some("<?page=2>; rel=\"next\""), None, true),
            (None, Some("2"), true),
            (Some("<?page=2>; rel=\"next\""), Some("2"), true),
            (Some("<?page=2>; rel=\"next\""), Some(""), false),
            (Some("<?page=3>; rel=\"next\""), Some("2"), false),
            (Some("<?page=1>; rel=\"prev\""), Some("2"), false),
            (None, Some("3"), false), (None, Some("0"), false),
            (None, Some("-1"), false), (None, Some("4294967296"), false),
            (Some("<https://other.fixture.invalid/api/v3/items?page=2>; rel=\"next\""), Some("2"), false),
        ] {
            let mut first=response(2,1,link);
            if let Some(header)=header { first.headers.insert("x-next-page",header.parse().unwrap()); }
            let client=fixture(vec![first,response(2,1,None)]);
            let result=paginate_rest::<Value>(&client,ApiRequest::get("items"),"/repositories",PageLimits::default(),&CancellationToken::new()).await;
            if valid {
                let result=result.unwrap();assert_eq!(result.pages,2);assert_eq!(result.items.len(),2);
                assert!(client.requests.lock()[1].query.contains(&("page".into(),"2".into())));
            } else { assert!(result.is_err());assert_eq!(client.requests.lock().len(),1); }
        }
    }

    #[tokio::test]
    async fn native_pages_allow_100_by_100_while_browser_policy_remains_20_by_50() {
        let cancel=CancellationToken::new();
        for page in [21,100] {
            let client=fixture(vec![response(10000,100,None)]);
            let mut request=ApiRequest::get("user/installations/42/repositories");request.max_bytes=2*1024*1024;request.validators.etag=Some("old".into());request.validators.last_modified=Some("old".into());
            let result=request_rest_page_with_limits::<Value>(&client,request,"/repositories",page,100,100,&cancel).await.unwrap();
            assert_eq!(result.items.len(),100);assert!(!result.truncated);assert_eq!(result.next_page,None);
            let requests=client.requests.lock();assert_eq!(requests[0].max_bytes,1024*1024);assert_eq!(requests[0].validators,Validators::default());
        }
        let client=fixture(Vec::new());
        assert!(request_rest_page::<Value>(&client,ApiRequest::get("repos/team/name/issues"),"",21,50,&cancel).await.is_err());
        assert!(request_rest_page::<Value>(&client,ApiRequest::get("repos/team/name/issues"),"",1,51,&cancel).await.is_err());
        for (page,size,max) in [(0,100,100),(101,100,100),(1,0,100),(1,101,100),(1,100,0),(1,100,101)] {
            assert!(request_rest_page_with_limits::<Value>(&client,ApiRequest::get("user/installations"),"/installations",page,size,max,&cancel).await.is_err());
        }
        let mut signed=ApiRequest::get("user/installations");signed.redirects=RedirectPolicy::SignedDownload {allowed_origins:Vec::new()};
        assert!(request_rest_page_with_limits::<Value>(&client,signed,"/installations",1,100,100,&cancel).await.is_err());
        assert!(client.requests.lock().is_empty());
        let client=fixture(vec![response(10001,100,None),response(10000,100,Some("<https://forge.fixture.invalid/api/v3/user/installations/42/repositories?per_page=100&page=101>; rel=\"next\"")),response(1001,50,None)]);
        assert!(request_rest_page_with_limits::<Value>(&client,ApiRequest::get("user/installations/42/repositories"),"/repositories",1,100,100,&cancel).await.unwrap().truncated);
        let page=request_rest_page_with_limits::<Value>(&client,ApiRequest::get("user/installations/42/repositories"),"/repositories",100,100,100,&cancel).await.unwrap();assert!(page.truncated);assert_eq!(page.next_page,None);
        assert!(request_rest_page::<Value>(&client,ApiRequest::get("user/installations/42/repositories"),"/repositories",20,50,&cancel).await.unwrap().truncated);
    }

    #[tokio::test]
    async fn native_pages_reject_changed_endpoint_page_size_and_ambiguous_continuations() {
        for link in [
            "<https://forge.fixture.invalid/api/v3/user/installations/43/repositories?per_page=100&page=2>; rel=\"next\"",
            "<https://other.fixture.invalid/api/v3/user/installations/42/repositories?per_page=100&page=2>; rel=\"next\"",
            "<https://forge.fixture.invalid/api/v3/user/installations/42/repositories?per_page=50&page=2>; rel=\"next\"",
            "<https://forge.fixture.invalid/api/v3/user/installations/42/repositories?per_page=100&page=2&page=2>; rel=\"next\"",
            "<https://forge.fixture.invalid/api/v3/user/installations/42/repositories?per_page=100&page=3>; rel=\"next\"",
            "<?per_page=100&page=2>; rel=\"next\", <?per_page=100&page=2>; rel=\"next\"",
        ] {
            let client=fixture(vec![response(200,100,Some(link))]);
            assert!(request_rest_page_with_limits::<Value>(&client,ApiRequest::get("user/installations/42/repositories"),"/repositories",1,100,100,&CancellationToken::new()).await.is_err(),"{link}");assert_eq!(client.requests.lock().len(),1);
        }
        let mut conflict=response(200,100,Some("<?per_page=100&page=2>; rel=\"next\""));conflict.headers.insert("x-next-page","3".parse().unwrap());
        let mut duplicate=response(200,100,None);duplicate.headers.append("x-next-page","2".parse().unwrap());duplicate.headers.append("x-next-page","2".parse().unwrap());
        let mut incomplete=response(200,100,None);incomplete.status=304;
        for response in [conflict,duplicate,incomplete,response(200,101,None)] {
            let client=fixture(vec![response]);assert!(request_rest_page_with_limits::<Value>(&client,ApiRequest::get("user/installations/42/repositories"),"/repositories",1,100,100,&CancellationToken::new()).await.is_err());
        }
    }

    /// Observed GitLab 18 shape: the continuation repeats every filter, adds `id` and
    /// `with_labels_details`, and splits `labels=a,b` into repeated `labels[]` values.
    #[tokio::test]
    async fn native_pages_accept_provider_normalized_continuations_and_resend_own_query() {
        let link = "<https://forge.fixture.invalid/api/v3/projects/17/issues?confidential=false&id=17&labels%5B%5D=type%3A%3Abug&labels%5B%5D=backend&order_by=updated_at&page=2&per_page=50&scope=all&search=&sort=desc&state=opened&with_labels_details=false>; rel=\"next\", <https://forge.fixture.invalid/api/v3/projects/17/issues?id=17&page=1&per_page=50>; rel=\"first\"";
        let client=fixture(vec![response(1,50,Some(link)),response(1,50,None)]);
        let mut request=ApiRequest::get("projects/17/issues");
        request.query=vec![("scope".into(),"all".into()),("state".into(),"opened".into()),("search".into(),String::new()),("labels".into(),"type::bug,backend".into()),("confidential".into(),"false".into())];
        let first=request_rest_page::<Value>(&client,request.clone(),"/repositories",1,50,&CancellationToken::new()).await.unwrap();
        assert_eq!(first.next_page,Some(2));assert!(!first.truncated);
        let second=request_rest_page::<Value>(&client,request.clone(),"/repositories",2,50,&CancellationToken::new()).await.unwrap();
        assert_eq!(second.next_page,None);
        let requests=client.requests.lock();
        let mut expected=request.query.clone();expected.push(("per_page".into(),"50".into()));expected.push(("page".into(),"2".into()));
        assert_eq!(requests[1].query,expected,"the second page resends Noli's own filters, never the provider's continuation query");
    }
}
