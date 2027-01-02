//! 关联同一请求的检查、调度和实际尝试。只读宿主账号运行信息，不接触凭据。
use crate::{
    reason::{self, History, Mark},
    stats::{Risk, Stats},
};
use gateway_plugin_sdk::client::{
    HttpBody, HttpCall, HttpFrame, HttpResponse, WebSocketCall, WebSocketDirection,
    WebSocketMessage, WebSocketPayload,
};
use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::{
        host::AUTH_GET_RUNTIME,
        middleware::AccountRelation,
        policy::{
            AccountScheduleDecision as Decision, AccountScheduleRequest, AccountScheduleRole,
        },
    },
    client::{MiddlewareResponse, RequestCall},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    hash::{BuildHasher, RandomState},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const ROUTES: usize = 256;
const SESSIONS: usize = 256;
const CACHE: usize = 65536;

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
pub enum Mode {
    #[default]
    #[serde(rename = "智能保护")]
    Smart,
    #[serde(rename = "仅检测")]
    Observe,
    #[serde(rename = "兼容修复")]
    Repair,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Serialize, Debug)]
pub(super) enum Kind {
    Api,
    Plus,
    Business,
    OAuth,
    #[default]
    Unknown,
}
impl Kind {
    fn oauth(self) -> bool {
        matches!(self, Self::Plus | Self::Business | Self::OAuth)
    }
    fn parse(auth: &str, plan: &str) -> Self {
        match auth.to_ascii_lowercase().as_str() {
            "api_key" | "apikey" | "api key" => Self::Api,
            "oauth" => match plan.to_ascii_lowercase().as_str() {
                "team" | "business" | "self_serve_business_usage_based" => Self::Business,
                "plus" => Self::Plus,
                _ => Self::OAuth,
            },
            _ => Self::Unknown,
        }
    }
}
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Route {
    label: String,
    kind: Kind,
    received: u64,
    missing: u64,
    invalid: u64,
    not_found: u64,
    source_errors: u64,
    blocked: u64,
    omitted: u64,
    checks: u64,
    #[serde(skip)]
    checked_at: Option<Instant>,
}
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    label: String,
    route: String,
    items: usize,
    missing: usize,
    foreign: usize,
    uncertain: usize,
    warning: bool,
    high: bool,
    refused_plus: bool,
    refused_business: bool,
    compact: bool,
    overflow: bool,
    action: &'static str,
    updated: u64,
    #[serde(skip)]
    last_ok: Option<u64>,
    #[serde(skip)]
    serial: u64,
}
#[derive(Default)]
struct Book {
    sources: HashMap<Mark, u64>,
    order: VecDeque<Mark>,
    failed: HashMap<Mark, HashMap<u64, Kind>>,
    failures: VecDeque<(Mark, u64)>,
    routes: HashMap<u64, Route>,
    sessions: HashMap<u64, Session>,
    live: HashMap<u64, Arc<Flight>>,
    // Responses 的延迟错误可能在模型正文读取结束之后才带上详情。
    recent: VecDeque<(u64, Delivery)>,
    serial: u64,
}
pub struct Guard {
    salt: RandomState,
    mode: Mode,
    stats: Arc<Stats>,
    book: Mutex<Book>,
}

#[derive(Clone)]
struct Delivery {
    flight: Arc<Flight>,
    route: u64,
    attempt: u32,
    blocked: bool,
    reported: Arc<AtomicBool>,
    started: Instant,
}
struct Flight {
    scope: u64,
    session: u64,
    label: String,
    history: History,
    serial: u64,
    preferred: Option<u64>,
}
pub struct Lease<'a> {
    guard: &'a Guard,
    id: u64,
}
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        self.guard.lock().live.remove(&self.id);
    }
}
#[derive(Default)]
struct Check {
    high: HashSet<Mark>,
    unsafe_edit: bool,
    refused_plus: bool,
    refused_business: bool,
    warning: bool,
    missing: usize,
    foreign: usize,
    unknown: usize,
}
impl Book {
    fn check(
        &self,
        history: &History,
        target: u64,
        kind: Kind,
        relation: AccountRelation,
    ) -> Check {
        let mut risk = Check::default();
        for &mark in &history.items {
            let source = self.sources.get(&mark).copied().filter(|&v| v != 0);
            let foreign = source.is_some_and(|s| s != target);
            let missing = mark.sealed.is_none();
            let api = self
                .routes
                .get(&source.unwrap_or(0))
                .filter(|_| foreign)
                .filter(|r| r.kind == Kind::Api);
            let mut failed = false;
            if let Some(targets) = self.failed.get(&mark) {
                failed = targets.contains_key(&target);
                risk.refused_plus |= targets.values().any(|k| *k == Kind::Plus);
                risk.refused_business |= targets.values().any(|k| *k == Kind::Business);
            }
            let likely_missing = missing
                && (kind.oauth() && source != Some(target)
                    || foreign && api.is_some()
                    || kind == Kind::Unknown && relation == AccountRelation::Different);

            risk.missing += usize::from(missing);
            risk.foreign += usize::from(foreign);
            risk.unknown += usize::from(source.is_none());
            if likely_missing || failed {
                risk.high.insert(mark);
                // 线路告警不能作为删除密文的依据。来源不明的缺失项也不能直接删除。
                risk.unsafe_edit |= !failed && (!missing || api.is_none());
            }
            risk.warning |= missing || failed || foreign || relation == AccountRelation::Different;
        }
        risk
    }
    fn session(&mut self, f: &Flight) -> Option<&mut Session> {
        if self.sessions.len() >= SESSIONS
            && !self.sessions.contains_key(&f.session)
            && let Some(old) = self
                .sessions
                .iter()
                .min_by_key(|(_, s)| s.serial)
                .map(|(&id, _)| id)
        {
            self.sessions.remove(&old);
        }
        let s = self.sessions.entry(f.session).or_default();
        if s.serial > f.serial {
            return None;
        }
        s.serial = f.serial;
        s.label.clone_from(&f.label);
        s.updated = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Some(s)
    }
    fn prefer(&self, h: &History, session: u64) -> Option<u64> {
        // 原线路必须来自实际成功的会话或本次历史中可唯一归属的异常项。
        let last = self.sessions.get(&session).and_then(|s| s.last_ok);
        if h.native || h.overflow {
            return None;
        }
        let mut original = None;
        let mut last_rejected = false;
        for &m in &h.items {
            let Some(&source) = self.sources.get(&m) else {
                continue;
            };
            if m.sealed.is_none() || self.failed.contains_key(&m) {
                // 原账号自己也拒绝过这条历史，不能再把它作为首选。
                if self.failed.get(&m).is_some_and(|a| a.contains_key(&source)) {
                    return None;
                }
                last_rejected |=
                    last.is_some_and(|id| self.failed.get(&m).is_some_and(|a| a.contains_key(&id)));
                if original.is_some_and(|x| x != source) {
                    return None;
                }
                original = Some(source);
            }
        }
        original.filter(|&id| {
            (last_rejected || last.is_none_or(|s| s == id))
                && self
                    .routes
                    .get(&id)
                    .is_some_and(|r| r.kind == Kind::Api || last_rejected)
        })
    }
    fn source(&mut self, mark: Mark, route: u64) -> bool {
        if let Some(old) = self.sources.get_mut(&mark) {
            if *old != route {
                *old = 0;
            }
            return false;
        }
        if self.order.len() >= CACHE
            && let Some(old) = self.order.pop_front()
        {
            self.sources.remove(&old);
        }
        self.sources.insert(mark, route);
        self.order.push_back(mark);
        true
    }
    fn reject(&mut self, m: Mark, route: u64) {
        let kind = self.routes.get(&route).map(|r| r.kind).unwrap_or_default();
        if self
            .failed
            .entry(m)
            .or_default()
            .insert(route, kind)
            .is_some()
        {
            return;
        }
        if self.failures.len() >= CACHE
            && let Some((old, account)) = self.failures.pop_front()
            && let Some(accounts) = self.failed.get_mut(&old)
        {
            accounts.remove(&account);
            if accounts.is_empty() {
                self.failed.remove(&old);
            }
        }
        self.failures.push_back((m, route));
        if let Some(r) = self.sources.get(&m).and_then(|id| self.routes.get_mut(id)) {
            r.source_errors += 1;
        }
    }
}

fn masked(id: &str, hash: u64) -> String {
    if id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        format!("{}…{}", &id[..8], &id[32..])
    } else {
        format!("#{:08x}", hash as u32)
    }
}
impl Guard {
    pub fn new(salt: RandomState, mode: Mode, stats: Arc<Stats>) -> Self {
        Self {
            salt,
            mode,
            stats,
            book: Mutex::default(),
        }
    }
    fn lock(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn view(&self) -> Value {
        let b = self.lock();
        let mut sessions: Vec<_> = b.sessions.values().collect();
        sessions.sort_by_key(|s| std::cmp::Reverse(s.serial));
        let mut routes: Vec<_> = b.routes.values().collect();
        routes.sort_by_key(|r| std::cmp::Reverse(r.checks));
        json!({"mode":self.mode,"sessions":sessions,"routes":routes})
    }
    pub fn begin(
        &self,
        call: &RequestCall,
        mut history: History,
        meta: (Option<String>, bool),
    ) -> Option<Lease<'_>> {
        let h = &call.request.head;
        let id = self.salt.hash_one(&h.request_id);
        let scope = self.salt.hash_one(&h.client_key_id);
        let session = self
            .salt
            .hash_one((scope, meta.0.as_deref().unwrap_or(&h.request_id)));
        let label = meta.0.as_deref().map_or_else(
            || format!("单次请求 #{:06x}", session & 0xffffff),
            |s| masked(s, session),
        );
        history.compact |= meta.1;
        let mut b = self.lock();
        if h.request_id.is_empty() || b.live.contains_key(&id) || b.live.len() >= 1024 {
            return None;
        }
        b.serial += 1;
        let preferred = if self.mode == Mode::Smart {
            b.prefer(&history, session)
        } else {
            None
        };
        let f = Arc::new(Flight {
            scope,
            session,
            label,
            history,
            serial: b.serial,
            preferred,
        });
        b.live.insert(id, f);
        Some(Lease { guard: self, id })
    }
    pub fn schedule(&self, q: &AccountScheduleRequest) -> Decision {
        let preferred = self
            .lock()
            .live
            .get(&self.salt.hash_one(&q.request_id))
            .and_then(|f| f.preferred);
        if let Some(source) = preferred
            && q.attempt_index == 1
            && !q.candidates.iter().any(|c| {
                matches!(
                    c.role,
                    AccountScheduleRole::Pinned | AccountScheduleRole::FollowOnly
                )
            })
            && let Some(c) = q
                .candidates
                .iter()
                .find(|c| c.available && self.salt.hash_one(&c.account_id) == source)
        {
            self.stats.risk(Risk {
                preferred: 1,
                ..Risk::default()
            });
            return Decision::Pick {
                account_id: c.account_id.clone(),
            };
        }
        Decision::Delegate
    }
    async fn route(&self, call: &RequestCall, account: &str, key: u64) -> Kind {
        if let Some(route) = self.lock().routes.get(&key)
            && route
                .checked_at
                .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
        {
            return route.kind;
        }
        let mut kind = Kind::Unknown;
        let mut name = String::new();
        let payload = json!({"account_id":account}).to_string().into_bytes();
        if let Ok(Ok(reply)) = tokio::time::timeout(
            Duration::from_millis(100),
            call.host.call(AUTH_GET_RUNTIME, json!({}), payload),
        )
        .await
            && let Ok(info) = serde_json::from_slice::<Value>(&reply.payload)
            && info["account_id"] == account
        {
            kind = Kind::parse(
                info["authentication_kind"].as_str().unwrap_or_default(),
                info["plan_type"].as_str().unwrap_or_default(),
            );
            if kind == Kind::Api
                && let Some(n) = info["name"].as_str()
                && n.chars().count() <= 24
                && !n.to_ascii_lowercase().contains("sk-")
                && n.chars().all(|c| c.is_alphanumeric() || " -_.".contains(c))
            {
                name = format!("{n} ");
            }
        }
        let mut b = self.lock();
        if b.routes.len() < ROUTES || b.routes.contains_key(&key) {
            let route = b.routes.entry(key).or_default();
            route.kind = kind;
            route.label = format!("{name}{}", masked(account, key));
            route.checked_at = Some(Instant::now());
        }
        kind
    }
    pub async fn attempt(
        self: &Arc<Self>,
        mut call: RequestCall,
        slots: Arc<tokio::sync::Semaphore>,
    ) -> Result<MiddlewareResponse, PluginFault> {
        let h = &call.request.head;
        let f = self
            .lock()
            .live
            .get(&self.salt.hash_one(&h.request_id))
            .cloned();
        let (Some(f), Some(account)) = (
            f.filter(|f| f.scope == self.salt.hash_one(&h.client_key_id)),
            h.account_id.as_deref(),
        ) else {
            return call.next.run(call.request).await;
        };
        let key = self.salt.hash_one(account);
        let kind = self.route(&call, account, key).await;
        let risk = self.lock().check(&f.history, key, kind, h.account_relation);
        let high = !risk.high.is_empty();
        let mut delta = Risk {
            attempts: 1,
            warnings: u64::from(risk.warning),
            compact: u64::from(f.history.compact),
            ..Risk::default()
        };
        if high && self.mode != Mode::Observe {
            let mut edited = None;
            if self.mode == Mode::Repair
                && !risk.unsafe_edit
                && !f.history.overflow
                && !f.history.native
            {
                let body = call.request.body.clone();
                let salt = self.salt.clone();
                let scope = f.scope;
                let targets = risk.high;
                let count = targets.len();
                if let Ok(permit) = slots.acquire_owned().await {
                    edited = tokio::task::spawn_blocking(move || {
                        let _permit = permit;
                        reason::omit(&body, &targets, &salt, scope)
                    })
                    .await
                    .ok()
                    .flatten();
                }
                if edited.is_some() {
                    delta.omitted = count as u64;
                }
            }
            if let Some(body) = edited {
                call.request.replace_body(body)
            } else {
                delta.blocked = 1;
            }
        }
        let blocked = delta.blocked > 0;
        {
            let mut b = self.lock();
            let route = b.routes.get_mut(&key);
            let label = if let Some(route) = route {
                route.checks += 1;
                route.blocked += delta.blocked;
                route.omitted += delta.omitted;
                route.label.clone()
            } else {
                "未分类".into()
            };
            if let Some(s) = b.session(&f) {
                s.items = f.history.items.len();
                s.missing = risk.missing;
                s.foreign = risk.foreign;
                s.uncertain = risk.unknown;
                s.compact = f.history.compact;
                s.warning = risk.warning;
                s.high = high;
                s.refused_plus = risk.refused_plus;
                s.refused_business = risk.refused_business;
                s.overflow = f.history.overflow;
                s.route = label;
                s.action = if blocked {
                    "已保护，建议回原线路"
                } else if delta.omitted > 0 {
                    "已省略异常旧记录"
                } else if f.preferred == Some(key) {
                    "沿用原线路"
                } else {
                    "已放行"
                };
            }
        }
        let reported = Arc::new(AtomicBool::new(false));
        {
            let mut b = self.lock();
            if b.recent.len() >= 128 {
                b.recent.pop_front();
            }
            b.recent.push_back((
                self.salt.hash_one(&call.request.head.request_id),
                Delivery {
                    flight: f.clone(),
                    route: key,
                    attempt: call.request.head.attempt_index.unwrap_or_default(),
                    blocked,
                    reported: reported.clone(),
                    started: Instant::now(),
                },
            ));
        }
        self.stats.risk(delta);
        if blocked {
            let mut fault = PluginFault::new(ErrorCode::Rejected, NOTICE);
            fault.http_status = Some(403);
            return Err(fault);
        }
        let mut observer = Observer {
            guard: Arc::clone(self),
            f,
            key,
            reported,
        };
        match call.next.run(call.request).await {
            Err(error) => {
                observer.fault(&error);
                Err(error)
            }
            Ok(mut response) => {
                response.body = response
                    .body
                    .inspect_frames(move |frame| observer.read(&frame.payload))?;
                Ok(response)
            }
        }
    }
}

struct Observer {
    guard: Arc<Guard>,
    f: Arc<Flight>,
    key: u64,
    reported: Arc<AtomicBool>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Failure {
    Invalid,
    Missing,
}
fn failure(text: &str) -> Option<(Failure, Option<&str>)> {
    // 不把请求回显或多条记录混杂的错误当作指定条目的拒绝依据。
    let mut refs = text
        .split(|c: char| !c.is_ascii_alphanumeric() && !"_-".contains(c))
        .filter(|token| reason::valid_id(token));
    let first = refs.next();
    let id = first.filter(|name| refs.all(|i| i == *name));
    let t = text.to_ascii_lowercase();
    if t.contains("invalid_encrypted_content")
        || t.contains("encrypted content") && t.contains("could not be verified")
        || t.contains("reasoning hydration failed")
    {
        Some((Failure::Invalid, id))
    } else if first.is_some()
        && (t.contains("item with id") && t.contains("not found") || t.contains("item_not_found"))
    {
        Some((Failure::Missing, id))
    } else {
        None
    }
}
impl Observer {
    fn error(&mut self, text: &str) {
        if self.reported.load(Ordering::Relaxed) || text.len() > 65536 {
            return;
        }
        // 仅检查错误的 code/message，避免将嵌套的原始请求或模型输出视作拒绝证据。
        let message;
        let text = if text.trim_start().starts_with('{') {
            let Ok(v) = serde_json::from_str::<Value>(text) else {
                return;
            };
            let e = v.get("error").unwrap_or(&v);
            message = format!(
                "{} {}",
                e["code"].as_str().unwrap_or_default(),
                e["message"].as_str().unwrap_or_default()
            );
            &message
        } else {
            text
        };
        let Some((kind, id)) = failure(text) else {
            return;
        };
        if self.reported.swap(true, Ordering::Relaxed) {
            return;
        }

        let mut b = self.guard.lock();
        let mut delta = Risk::default();
        let r = b.routes.get_mut(&self.key);
        match kind {
            Failure::Invalid => {
                delta.invalid = 1;
                if let Some(r) = r {
                    r.invalid += 1;
                }
            }
            Failure::Missing => {
                delta.not_found = 1;
                if let Some(r) = r {
                    r.not_found += 1;
                }
            }
        }
        if let Some(id) = id {
            let hash = self.guard.salt.hash_one((self.f.scope, id));
            let mut matches = self.f.history.items.iter().filter(|m| m.id == hash);
            if let Some(&m) = matches.next()
                && matches.next().is_none()
                && (kind == Failure::Invalid) == m.sealed.is_some()
            {
                b.reject(m, self.key);
            }
        }
        let target = b.routes.get(&self.key).map(|r| r.kind);
        if let Some(s) = b.session(&self.f) {
            s.refused_plus |= target == Some(Kind::Plus);
            s.refused_business |= target == Some(Kind::Business);
            s.warning = true;
            s.high = true;
            s.action = match kind {
                Failure::Invalid => "上游无法验证密文",
                Failure::Missing => "上游找不到记录",
            };
        }
        drop(b);
        self.guard.stats.risk(delta);
    }
    fn fault(&mut self, e: &PluginFault) {
        if let Some(r) = e.response.as_ref()
            && let Ok(s) = std::str::from_utf8(&r.body)
        {
            self.error(s);
        }
        if let Some(d) = &e.details
            && !self.reported.load(Ordering::Relaxed)
        {
            self.error(&d.to_string());
        }
        self.error(&e.message);
    }
    fn received(&mut self, row: &serde_json::value::RawValue) {
        let Some(m) = reason::mark(row, &self.guard.salt, self.f.scope) else {
            return;
        };
        let mut b = self.guard.lock();
        if !b.source(m, self.key) {
            return;
        }
        let missing = u64::from(m.sealed.is_none());
        if let Some(r) = b.routes.get_mut(&self.key) {
            r.received += 1;
            r.missing += missing;
        }
        if let Some(s) = b.session(&self.f) {
            s.items += 1;
            s.missing += missing as usize;
            s.warning |= missing > 0;
        }
        drop(b);
        self.guard.stats.risk(Risk {
            received: 1,
            missing,
            ..Risk::default()
        });
    }
    // 仅观察完整条目，忽略 added 和 delta。SDK 负责背压，正文和错误原样返回。
    fn read(&mut self, frame: &[u8]) {
        let Ok(s) = std::str::from_utf8(frame) else {
            return;
        };
        let mut data = std::borrow::Cow::Borrowed("");
        if s.trim_start().starts_with('{') {
            data = std::borrow::Cow::Borrowed(s);
        } else {
            for line in s.lines().filter_map(|l| l.strip_prefix("data:")) {
                if data.is_empty() {
                    data = std::borrow::Cow::Borrowed(line.trim_start());
                } else {
                    data.to_mut().push('\n');
                    data.to_mut().push_str(line);
                }
            }
        }
        #[derive(Deserialize)]
        struct Envelope<'a> {
            #[serde(rename = "type", borrow)]
            kind: Option<&'a str>,
            #[serde(borrow)]
            item: Option<&'a serde_json::value::RawValue>,
            #[serde(borrow)]
            response: Option<&'a serde_json::value::RawValue>,
            #[serde(borrow)]
            error: Option<&'a serde_json::value::RawValue>,
            #[serde(borrow)]
            output: Option<&'a serde_json::value::RawValue>,
            #[serde(borrow)]
            status: Option<&'a serde_json::value::RawValue>,
        }
        let Ok(mut env) = serde_json::from_str::<Envelope>(&data) else {
            return;
        };
        match env.kind {
            Some("response.output_item.done") => {
                if let Some(row) = env.item {
                    self.received(row)
                }
                return;
            }
            Some("response.failed" | "error") => {
                if let Some(err) = env.error {
                    self.error(err.get())
                } else if let Some(err) = env
                    .response
                    .and_then(|r| serde_json::from_str::<Envelope>(r.get()).ok())
                    .and_then(|v| v.error)
                {
                    self.error(err.get())
                } else {
                    self.error(&data);
                }
                return;
            }
            Some("response.completed") => {
                let Some(reply) = env
                    .response
                    .and_then(|v| serde_json::from_str(v.get()).ok())
                else {
                    return;
                };
                env = reply;
            }
            None | Some("response") => {}
            _ => return,
        }
        if let Some(err) = env.error {
            self.error(err.get());
            return;
        }
        #[derive(Deserialize)]
        struct Output<'a>(
            #[serde(borrow, deserialize_with = "crate::history::read_input")]
            Vec<&'a serde_json::value::RawValue>,
        );
        if let Some(output) = env.output
            && let Ok(Output(rows)) = serde_json::from_str::<Output>(output.get())
        {
            for row in rows.into_iter().take(reason::LIMIT) {
                self.received(row)
            }
        }
        if !self.reported.load(Ordering::Relaxed)
            && env.status.is_some_and(|s| s.get() == r#""completed""#)
            && let Some(s) = self.guard.lock().session(&self.f)
        {
            s.last_ok = Some(self.key);
        }
    }
}

const NOTICE: &str =
    "会话兼容助手已暂停转发，当前线路可能无法读取历史推理。请回到原线路，或在插件中查看会话风险。";
impl Guard {
    pub fn upstream_error(
        self: &Arc<Self>,
        ws: &gateway_plugin_sdk::call::observation::WebSocketResponse,
        payload: &[u8],
    ) {
        // 原生 WS 的上游错误有时没有网关头。只信任 SDK 随事件提供的请求和实际账号。
        if !payload.windows(5).any(|w| w == b"error") {
            return;
        }
        let Some(account) = ws.account_id.as_ref() else {
            return;
        };
        let key = self.salt.hash_one(account);
        let id = self.salt.hash_one(&ws.request_id);
        let d = self
            .lock()
            .recent
            .iter()
            .rev()
            .find(|(i, d)| {
                *i == id
                    && d.route == key
                    && d.attempt == ws.attempt_index
                    && !d.blocked
                    && d.started.elapsed() <= Duration::from_secs(600)
            })
            .map(|(_, d)| d.clone());
        if let Some(d) = d {
            Observer {
                guard: self.clone(),
                key,
                f: d.flight,
                reported: d.reported,
            }
            .read(payload);
        }
    }
    fn delivery(self: &Arc<Self>, request: &str) -> Option<(Observer, bool)> {
        let id = self.salt.hash_one(request);
        let b = self.lock();
        let (_, d) = b.recent.iter().rev().find(|(i, _)| *i == id)?;
        if d.started.elapsed() > Duration::from_secs(600) {
            return None;
        }
        Some((
            Observer {
                guard: self.clone(),
                key: d.route,
                f: d.flight.clone(),
                reported: d.reported.clone(),
            },
            d.blocked,
        ))
    }

    // CPRS 在模型正文延迟失败时只向 attempt 提供通用故障。
    // HTTP 出口仅查看已经过本实例 request + attempt 的错误，不读取入口请求或成功流。
    pub async fn http(self: &Arc<Self>, call: HttpCall) -> Result<HttpResponse, PluginFault> {
        let post = call.request.method == "POST";
        let mut r = call.next.run(call.request).await?;
        if post
            && r.status >= 400
            && let Some(id) = r
                .headers
                .iter()
                .find(|h| h.name.eq_ignore_ascii_case("x-gateway-request-id"))
                .and_then(|h| std::str::from_utf8(&h.value).ok())
            && let Some((mut observer, blocked)) = self.delivery(id)
        {
            if blocked && r.status == 403 {
                r.body.close().await?;
                let body = json!({"error":{"type":"invalid_request_error","code":"session_guard_risk","message":NOTICE}});
                r.body = HttpBody::from_bytes(body.to_string().into_bytes());
                r.headers.retain(|h| {
                    !["content-encoding", "content-length", "transfer-encoding"]
                        .iter()
                        .any(|k| h.name.eq_ignore_ascii_case(k))
                });
            } else if !blocked {
                let mut buf = Vec::new();
                r.body = r.body.map_frames(move |frame| {
                    if let HttpFrame::Data(chunk) = &frame
                        && buf.len() < 65536
                        && !observer.reported.load(Ordering::Relaxed)
                    {
                        buf.extend_from_slice(&chunk[..chunk.len().min(65536 - buf.len())]);
                        if let Ok(value) = serde_json::from_slice::<Value>(&buf)
                            && let Some(err) = value.get("error")
                        {
                            observer.error(&err.to_string());
                        }
                    }
                    Ok(Some(frame))
                });
            }
        }
        Ok(r)
    }
    pub async fn socket(
        self: &Arc<Self>,
        mut call: WebSocketCall,
    ) -> Result<Option<WebSocketMessage>, PluginFault> {
        if call.direction == WebSocketDirection::Outgoing {
            let mut bytes = call.message.payload.collect().await?;
            if bytes.len() <= 65536
                && let Ok(mut event) = serde_json::from_slice::<Value>(&bytes)
                && event["type"] == "error"
                && let Some(id) = event["headers"]["x-gateway-request-id"].as_str()
                && let Some((mut observer, blocked)) = self.delivery(id)
            {
                if blocked && event["error"]["code"] == "policy_denied" {
                    event["error"]["message"] = json!(NOTICE);
                    event["error"]["code"] = json!("session_guard_risk");
                    bytes = event.to_string().into_bytes();
                } else if !blocked {
                    observer.error(&event["error"].to_string());
                }
            }
            call.message.payload = WebSocketPayload::from_bytes(bytes);
        }
        call.next.run(call.message).await
    }
}

#[cfg(test)]
mod tests;
