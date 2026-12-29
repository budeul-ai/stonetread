//! Optional Axum console. Each mount is one visibility boundary. The host must
//! authenticate every request and supply a catalog and source scoped to that user group.
mod runs;
pub use runs::{RunAction, RunApi};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, OriginalUri, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin, sync::Arc};
use stonetread::{
    AgentKey, AgentSource, AgentSpec, AgentSpecError, AgentStore, Author, CheckedAgent, Error,
    ErrorCode, Runtime, StoredAgent,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const PAGE: u32 = 20;
type Job<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type Authenticate = Arc<dyn Fn(HeaderMap) -> Job<Option<Access>> + Send + Sync>;
type Policy = Arc<dyn Fn(&Author, &CheckedAgent) -> Result<(), AgentSpecError> + Send + Sync>;
type Tester =
    Arc<dyn Fn(Author, StoredAgent, String) -> Job<stonetread::Result<String>> + Send + Sync>;

/// Access to one scoped store, including its prompts, history and inventory.
/// The default permits reading and validating. All mutations require additional grants.
#[derive(Clone)]
#[must_use]
pub struct Access {
    author: Author,
    edit: bool,
    delete: bool,
    test: bool,
}
impl Access {
    pub fn read(author: Author) -> Self {
        Self {
            author,
            edit: false,
            delete: false,
            test: false,
        }
    }
    pub fn edit(mut self) -> Self {
        self.edit = true;
        self
    }
    pub fn delete(mut self) -> Self {
        self.delete = true;
        self
    }
    pub fn test(mut self) -> Self {
        self.test = true;
        self
    }
}

#[derive(Clone)]
enum Source {
    Store(Arc<dyn AgentStore>),
    ReadOnly(Arc<dyn AgentSource>, Option<Vec<AgentKey>>),
}

#[derive(Clone)]
#[must_use]
pub struct Admin {
    runtime: Runtime,
    source: Source,
    auth: Authenticate,
    policy: Option<Policy>,
    test: Option<Tester>,
    protected: Vec<AgentKey>,
    scope_label: Option<String>,
}

impl Admin {
    /// Mount the runtime's own definitions. Built-in database and memory stores
    /// expose writes, subject to per-request grants. A directory exposes only
    /// the current preloaded keys. Custom sources opt in via `writable_store`.
    pub fn from_runtime<F, Fut>(runtime: Runtime, auth: F) -> stonetread::Result<Self>
    where
        F: Fn(HeaderMap) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<Access>> + Send + 'static,
    {
        let source = runtime.agent_source().ok_or_else(|| {
            Error::invalid_argument("configure an agent_source before mounting the admin")
        })?;
        let backend = match source.writable_store() {
            Some(store) => Source::Store(store),
            None => Source::ReadOnly(source, None),
        };
        Ok(Self::configured(runtime, backend, auth))
    }

    /// Supply the same store that the runtime uses as its agent source.
    pub fn new<F, Fut>(runtime: Runtime, store: impl AgentStore, auth: F) -> Self
    where
        F: Fn(HeaderMap) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<Access>> + Send + 'static,
    {
        Self::configured(runtime, Source::Store(Arc::new(store)), auth)
    }

    /// Follow the current preloaded keys of a local directory.
    pub fn directory<F, Fut>(runtime: Runtime, source: stonetread::AgentDir, auth: F) -> Self
    where
        F: Fn(HeaderMap) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<Access>> + Send + 'static,
    {
        Self::configured(runtime, Source::ReadOnly(Arc::new(source), None), auth)
    }

    /// Only the listed keys can be read. An empty list grants no access.
    pub fn read_only<F, Fut>(
        runtime: Runtime,
        source: impl AgentSource,
        mut keys: Vec<AgentKey>,
        auth: F,
    ) -> Self
    where
        F: Fn(HeaderMap) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<Access>> + Send + 'static,
    {
        keys.sort();
        keys.dedup();
        Self::configured(
            runtime,
            Source::ReadOnly(Arc::new(source), Some(keys)),
            auth,
        )
    }

    fn configured<F, Fut>(runtime: Runtime, source: Source, auth: F) -> Self
    where
        F: Fn(HeaderMap) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<Access>> + Send + 'static,
    {
        Self {
            runtime,
            source,
            auth: Arc::new(move |h| Box::pin(auth(h))),
            policy: None,
            test: None,
            protected: Vec::new(),
            scope_label: None,
        }
    }

    /// Identify this mount in the editor. The label itself does not grant access.
    pub fn scope_label(mut self, label: impl Into<String>) -> Self {
        self.scope_label = Some(label.into());
        self
    }

    /// Additional host rules, applied on validation, every write and every test.
    pub fn policy(
        mut self,
        f: impl Fn(&Author, &CheckedAgent) -> Result<(), AgentSpecError> + Send + Sync + 'static,
    ) -> Self {
        self.policy = Some(Arc::new(f));
        self
    }

    /// The application supplies an isolated runner. Its input is the exact saved
    /// revision, never a mutable lookup by key. Do not pass production credentials.
    pub fn test_with<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Author, StoredAgent, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = stonetread::Result<String>> + Send + 'static,
    {
        self.test = Some(Arc::new(move |a, s, m| Box::pin(f(a, s, m))));
        self
    }

    /// Keep application-owned identities available while allowing their settings to change.
    pub fn protect(mut self, keys: impl IntoIterator<Item = AgentKey>) -> Self {
        self.protected.extend(keys);
        self
    }

    pub fn router(self) -> Router {
        Router::new()
            .route("/", get(index))
            .route("/index.html", get(index))
            .route(
                "/admin.css",
                get(asset(
                    "text/css; charset=utf-8",
                    include_str!("../python/stonetread_admin/assets/admin.css"),
                )),
            )
            .route(
                "/admin.js",
                get(asset(
                    JS,
                    include_str!("../python/stonetread_admin/assets/admin.js"),
                )),
            )
            .route(
                "/form.mjs",
                get(asset(
                    JS,
                    include_str!("../python/stonetread_admin/assets/form.mjs"),
                )),
            )
            .route(
                "/format.mjs",
                get(asset(
                    JS,
                    include_str!("../python/stonetread_admin/assets/format.mjs"),
                )),
            )
            .route(
                "/stonetread.svg",
                get(asset(
                    "image/svg+xml",
                    include_str!("../python/stonetread_admin/assets/stonetread.svg"),
                )),
            )
            .route("/api/context", get(context))
            .route("/api/agents", get(list).post(create))
            .route("/api/agent", get(read).put(update).delete(delete))
            .route("/api/parse", post(parse))
            .route("/api/check", post(check))
            .route("/api/history", get(history))
            .route("/api/test", post(test_run))
            .layer(DefaultBodyLimit::max(256 * 1024))
            .layer(middleware::from_fn_with_state(self.clone(), guard))
            .layer(middleware::from_fn(response_headers))
            .with_state(self)
    }

    fn store(&self) -> ApiResult<&dyn AgentStore> {
        match &self.source {
            Source::Store(s) => Ok(s.as_ref()),
            Source::ReadOnly(..) => Err(FORBIDDEN),
        }
    }

    async fn row(&self, key: &AgentKey) -> ApiResult<StoredAgent> {
        key.validate()?;
        let row = match &self.source {
            Source::Store(s) => s.get(key).await,
            Source::ReadOnly(s, keys) => {
                let visible = keys.as_ref().map_or_else(
                    || s.preloaded().iter().any(|r| &r.spec.key == key),
                    |keys| keys.binary_search(key).is_ok(),
                );
                if !visible {
                    return Err(MISSING);
                }
                s.get(key).await
            }
        }
        .map_err(|_| UNAVAILABLE)?
        .ok_or(MISSING)?;
        if row.spec.key != *key || !valid_revision(&row.revision) {
            return Err(UNAVAILABLE);
        }
        Ok(row)
    }

    async fn validate(&self, actor: &Author, spec: AgentSpec) -> ApiResult<CheckedAgent> {
        // Runtime validation can read subagent descriptions. Enforce this mount's
        // visibility before the runtime gets a chance to resolve any such keys.
        if let Source::ReadOnly(_, Some(keys)) = &self.source
            && (keys.binary_search(&spec.key).is_err()
                || spec
                    .subagents
                    .iter()
                    .any(|child| keys.binary_search(&child.key).is_err()))
        {
            return Err(MISSING);
        }
        let checked = self.runtime.check_agent(spec).await?;
        if let Some(f) = &self.policy {
            f(actor, &checked)?;
        }
        Ok(checked)
    }
}

#[derive(Debug)]
struct ApiError(StatusCode, &'static str, Option<AgentSpecError>);
type ApiResult<T> = Result<T, ApiError>;
type Reply = ApiResult<Json<Value>>;
const FORBIDDEN: ApiError = ApiError(StatusCode::FORBIDDEN, "FORBIDDEN", None);
const MISSING: ApiError = ApiError(StatusCode::NOT_FOUND, "AGENT_NOT_FOUND", None);
const UNAVAILABLE: ApiError = ApiError(StatusCode::SERVICE_UNAVAILABLE, "STORE_FAILED", None);
const TOO_LARGE: ApiError = ApiError(StatusCode::PAYLOAD_TOO_LARGE, "TOO_LARGE", None);
const BAD: ApiError = ApiError(StatusCode::BAD_REQUEST, "INVALID_ARGUMENT", None);

impl From<AgentSpecError> for ApiError {
    fn from(e: AgentSpecError) -> Self {
        Self(
            StatusCode::UNPROCESSABLE_ENTITY,
            "INVALID_ARGUMENT",
            Some(e),
        )
    }
}
impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        let status = match e.code() {
            ErrorCode::AgentRevisionConflict | ErrorCode::AgentAlreadyExists => {
                StatusCode::CONFLICT
            }
            ErrorCode::AgentNotFound
            | ErrorCode::ThreadNotFound
            | ErrorCode::RunNotFound
            | ErrorCode::ThreadDeleted => StatusCode::NOT_FOUND,
            ErrorCode::AnswerNotAllowed => StatusCode::FORBIDDEN,
            ErrorCode::QuestionNotPending | ErrorCode::ThreadArchived => StatusCode::CONFLICT,
            ErrorCode::InvalidId | ErrorCode::InvalidArgument => StatusCode::BAD_REQUEST,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        };
        Self(status, e.code().as_str(), None)
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.0,
            Json(json!({"code":self.1,"issues":self.2.map(|e|e.issues)})),
        )
            .into_response()
    }
}

async fn guard(State(app): State<Admin>, mut req: Request, next: Next) -> Response {
    let api = req.uri().path().starts_with("/api/");
    let headers = req.headers();
    if headers
        .get("sec-fetch-site")
        .is_some_and(|v| v != "same-origin" && v != "none")
        || (api && headers.get("x-stonetread-admin").is_none_or(|v| v != "1"))
    {
        return FORBIDDEN.into_response();
    }
    let Some(mut access) = (app.auth)(headers.clone())
        .await
        .filter(|a| a.author.validate().is_ok())
    else {
        return ApiError(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", None).into_response();
    };
    if matches!(app.source, Source::ReadOnly(..)) {
        access.edit = false;
        access.delete = false;
    }
    access.test &= app.test.is_some();
    req.extensions_mut().insert(access);
    next.run(req).await
}

async fn response_headers(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    // Replace extractor diagnostics (which may include user input) with JSON.
    if response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_none_or(|v| v != "application/json")
    {
        match response.status() {
            StatusCode::BAD_REQUEST => response = BAD.into_response(),
            StatusCode::PAYLOAD_TOO_LARGE => response = TOO_LARGE.into_response(),
            _ => (),
        }
    }
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        "no-store".parse().expect("static header"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        concat!(
            "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; ",
            "img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
        )
        .parse()
        .expect("static header"),
    );
    headers.insert(
        "x-content-type-options",
        "nosniff".parse().expect("static header"),
    );
    headers.insert(
        "referrer-policy",
        "no-referrer".parse().expect("static header"),
    );
    response
}

const JS: &str = "text/javascript; charset=utf-8";

fn asset(
    media: &'static str,
    content: &'static str,
) -> impl Fn() -> std::future::Ready<Response> + Clone {
    move || std::future::ready(([(header::CONTENT_TYPE, media)], content).into_response())
}

async fn index(OriginalUri(uri): OriginalUri) -> Response {
    let path = uri.path();
    if path.ends_with('/') || path.ends_with("/index.html") {
        Html(include_str!("../python/stonetread_admin/assets/index.html")).into_response()
    } else {
        Redirect::temporary(&format!("/{}/index.html", path.trim_matches('/'))).into_response()
    }
}
async fn context(State(app): State<Admin>, Extension(user): Extension<Access>) -> Json<Value> {
    Json(json!({
        "author": user.author.id(),
        "edit": user.edit,
        "delete": user.delete,
        "test": user.test,
        "scope": app.scope_label,
        "protected": if user.delete {app.protected.as_slice()} else {&[]},
        "history": matches!(app.source, Source::Store(_)),
        "catalog": app.runtime.catalog().map(stonetread::AgentCatalog::inventory)
    }))
}

#[derive(Deserialize)]
struct Cursor {
    after: Option<AgentKey>,
}
async fn list(State(app): State<Admin>, Query(q): Query<Cursor>) -> Reply {
    if let Some(after) = &q.after {
        after.validate()?;
    }
    let limit = PAGE as usize;
    let mut rows = match &app.source {
        Source::Store(s) => s.list(q.after.as_ref(), PAGE + 1).await?,
        Source::ReadOnly(source, None) => {
            let mut rows = source.preloaded();
            rows.sort_by(|a, b| a.spec.key.cmp(&b.spec.key));
            rows.retain(|r| q.after.as_ref().is_none_or(|key| r.spec.key > *key));
            rows
        }
        Source::ReadOnly(_, Some(keys)) => {
            let mut rows = Vec::new();
            for key in keys
                .iter()
                .filter(|k| q.after.as_ref().is_none_or(|a| *k > a))
            {
                match app.row(key).await {
                    Ok(row) => rows.push(row),
                    Err(e) if e.0 == StatusCode::NOT_FOUND => continue,
                    Err(e) => return Err(e),
                }
                if rows.len() > limit {
                    break;
                }
            }
            rows
        }
    };
    if rows
        .iter()
        .any(|r| r.spec.key.validate().is_err() || !valid_revision(&r.revision))
    {
        return Err(UNAVAILABLE);
    }
    let more = rows.len() > limit;
    rows.truncate(limit);
    let items = rows
        .into_iter()
        .map(|r| json!({"key":r.spec.key,"name":r.spec.name,"revision":r.revision}))
        .collect::<Vec<_>>();
    Ok(Json(json!({"items":items,"more":more})))
}

#[derive(Deserialize)]
struct Target {
    key: AgentKey,
    before: Option<String>,
}
async fn read(State(app): State<Admin>, Query(q): Query<Target>) -> ApiResult<Response> {
    record(&q.key, app.row(&q.key).await?, StatusCode::OK)
}

// The API accepts one strong entity tag, including opaque custom store revisions.
fn valid_revision(value: &str) -> bool {
    (1..=256).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic() && b != b'"')
}

fn record(key: &AgentKey, row: StoredAgent, status: StatusCode) -> ApiResult<Response> {
    if &row.spec.key != key || !valid_revision(&row.revision) {
        return Err(UNAVAILABLE);
    }
    let etag = format!("\"{}\"", row.revision);
    Ok((status, [(header::ETAG, etag)], Json(row)).into_response())
}

fn draft(headers: &HeaderMap, body: Bytes) -> ApiResult<AgentSpec> {
    let media = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .map(str::trim);
    Ok(match media {
        Some(m) if m.eq_ignore_ascii_case("application/json") => AgentSpec::from_json(body)?,
        Some(m) if m.eq_ignore_ascii_case("application/yaml") => AgentSpec::from_yaml(body)?,
        _ => {
            return Err(ApiError(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "UNSUPPORTED_MEDIA_TYPE",
                None,
            ));
        }
    })
}
fn expected(headers: &HeaderMap) -> ApiResult<&str> {
    let mut values = headers.get_all(header::IF_MATCH).iter();
    values
        .next()
        .filter(|_| values.next().is_none())
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix('"')?.strip_suffix('"'))
        .filter(|v| valid_revision(v))
        .ok_or(ApiError(
            StatusCode::PRECONDITION_REQUIRED,
            "IF_MATCH_REQUIRED",
            None,
        ))
}

// Convert an editor draft without resolving names or running the publication policy.
// Check, create and update always perform their own full validation.
async fn parse(headers: HeaderMap, body: Bytes) -> ApiResult<Json<AgentSpec>> {
    Ok(Json(draft(&headers, body)?))
}

async fn check(
    State(app): State<Admin>,
    Extension(u): Extension<Access>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let checked = app.validate(&u.author, draft(&headers, body)?).await?;
    Ok(Json(json!({"spec":checked.spec(),"uses":checked.uses()})))
}
async fn create(
    State(app): State<Admin>,
    Extension(u): Extension<Access>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    if !u.edit {
        return Err(FORBIDDEN);
    }
    let checked = app.validate(&u.author, draft(&headers, body)?).await?;
    let key = checked.spec().key.clone();
    record(
        &key,
        app.store()?.create(checked, &u.author).await?,
        StatusCode::CREATED,
    )
}
async fn update(
    State(app): State<Admin>,
    Extension(u): Extension<Access>,
    Query(q): Query<Target>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    if !u.edit {
        return Err(FORBIDDEN);
    }
    q.key.validate()?;
    let revision = expected(&headers)?;
    let spec = draft(&headers, body)?;
    if spec.key != q.key {
        return Err(BAD);
    }
    let checked = app.validate(&u.author, spec).await?;
    record(
        &q.key,
        app.store()?.update(checked, revision, &u.author).await?,
        StatusCode::OK,
    )
}
async fn delete(
    State(app): State<Admin>,
    Extension(u): Extension<Access>,
    Query(q): Query<Target>,
    headers: HeaderMap,
) -> ApiResult<StatusCode> {
    if !u.delete || app.protected.contains(&q.key) {
        return Err(FORBIDDEN);
    }
    q.key.validate()?;
    app.store()?
        .delete(&q.key, expected(&headers)?, &u.author)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn history(State(app): State<Admin>, Query(q): Query<Target>) -> Reply {
    q.key.validate()?;
    let mut rows = app
        .store()?
        .history(&q.key, q.before.as_deref(), 11)
        .await?;
    if rows.iter().any(|r| {
        r.key != q.key
            || r.spec.as_ref().is_some_and(|s| s.key != q.key)
            || !valid_revision(&r.revision)
    }) {
        return Err(UNAVAILABLE);
    }
    let more = rows.len() > 10;
    rows.truncate(10);
    let items = rows
        .into_iter()
        .map(|r| {
            let when = OffsetDateTime::from(r.changed_at).format(&Rfc3339).ok();
            json!({"revision":r.revision,"changed_by":r.changed_by,"changed_at":when,"spec":r.spec})
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"items":items,"more":more})))
}
async fn test_run(
    State(app): State<Admin>,
    Extension(u): Extension<Access>,
    Query(q): Query<Target>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let runner = app.test.as_ref().filter(|_| u.test).ok_or(FORBIDDEN)?;
    let revision = expected(&headers)?;
    if body.len() > 8192 {
        return Err(TOO_LARGE);
    }
    let message = std::str::from_utf8(&body).map_err(|_| BAD)?.trim();
    if message.is_empty() {
        return Err(BAD);
    }
    let row = app.row(&q.key).await?;
    if row.revision != revision {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "AGENT_REVISION_CONFLICT",
            None,
        ));
    }
    app.validate(&u.author, row.spec.clone()).await?;
    let text = runner(u.author, row, message.into()).await?;
    Ok(Json(json!({"revision":revision,"text":text})))
}
