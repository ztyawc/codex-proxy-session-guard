//! 在模型请求阶段检查 Responses 历史，通过独立管理页提供汇总统计

mod guard;
mod history;
mod reason;
mod stats;

use gateway_plugin_sdk::{
    call::{
        management::{
            ManagementPage, ManagementRegistration, ManagementResource, ManagementResponse,
            ManagementRoute,
        },
        middleware::{MiddlewareMount, MiddlewareTransport},
    },
    client::{
        ComposedPlugin, MiddlewareCall, MiddlewareResult, PluginBuilder, TypedReply, methods,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    hash::{BuildHasher, RandomState},
    sync::Arc,
    time::Instant,
};

pub const MANIFEST: &[u8] = include_bytes!("../plugin.json");
const ROLLBACK: &str = "session-guard/v1/prepare-rollback";
const STATS: &str = "session-guard/v1/stats";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    repair: bool,
    #[serde(default)]
    protection: guard::Mode,
}

// 小请求直接检查；大历史通过共享正文转交工作线程，最多两份同时解析。
struct Inspector {
    salt: RandomState,
    slots: Arc<tokio::sync::Semaphore>,
}

impl Inspector {
    async fn scan(&self, body: Arc<Vec<u8>>, key: &str, repair: bool) -> Option<history::Scan> {
        let salt = self.salt.clone();
        let scope = salt.hash_one(key);
        let large = body.len() >= 128 * 1024;
        let inspect = move || {
            history::inspect_with_reason(
                &body,
                repair,
                |tool, id| salt.hash_one((scope, tool, id)),
                &salt,
                scope,
            )
        };
        if !large {
            return inspect();
        }
        let permit = self.slots.clone().acquire_owned().await.ok()?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            inspect()
        })
        .await
        .ok()
        .flatten()
    }
}

fn page() -> ManagementRegistration {
    ManagementRegistration {
        routes: vec![
            ManagementRoute {
                method: "GET".into(),
                path: STATS.into(),
                request_content_types: vec![],
                response_content_types: vec!["application/json".into()],
            },
            ManagementRoute {
                method: "POST".into(),
                path: ROLLBACK.into(),
                request_content_types: vec!["application/json".into()],
                response_content_types: vec!["application/json".into()],
            },
        ],
        resources: ["web/index.html", "web/app.js", "web/app.css"]
            .into_iter()
            .map(|path| ManagementResource {
                path: path.into(),
                public: false,
            })
            .collect(),
        pages: vec![ManagementPage {
            id: "overview".into(),
            title: "会话兼容助手".into(),
            description: Some("预警跨线路续聊风险，检查历史工具调用".into()),
            entry: "web/index.html".into(),
            icon: None,
        }],
        callbacks: vec![],
    }
}

pub fn plugin(configuration: &Value) -> Result<ComposedPlugin, Box<dyn std::error::Error>> {
    let Config { repair, protection } = Config::deserialize(configuration)?;
    let started = Instant::now();
    let totals = Arc::new(stats::Stats::default());
    let scanner = Arc::new(Inspector {
        salt: RandomState::new(),
        slots: Arc::new(tokio::sync::Semaphore::new(2)),
    });
    let counters = totals.clone();
    let guard = Arc::new(guard::Guard::new(
        scanner.salt.clone(),
        protection,
        totals.clone(),
    ));
    let monitor = guard.clone();
    let scheduler = guard.clone();
    let events = guard.clone();
    Ok(PluginBuilder::from_json(MANIFEST)?
        .on(methods::OBSERVE, move |call| {
            use gateway_plugin_sdk::call::observation::Event;
            if let Event::WebSocketResponse(ws) = call.request
                && ws.payload_included
                && call.payload.len() <= 65536
                && matches!(
                    ws.event_type.as_deref(),
                    Some("error" | "response.failed") | None
                )
            {
                events.upstream_error(&ws, &call.payload);
            }
            async { Ok(TypedReply::new(gateway_plugin_sdk::client::Empty {})) }
        })?
        .on(methods::SCHEDULE_ACCOUNT, move |call| {
            let decision = scheduler.schedule(&call.request);
            async move { Ok(TypedReply::new(decision)) }
        })?
        .middleware(move |call: MiddlewareCall| {
            let guard = guard.clone();
            let totals = counters.clone();
            let scanner = scanner.clone();
            async move {
                let mut call = match call {
                    MiddlewareCall::Http(c) => {
                        return guard.http(*c).await.map(MiddlewareResult::Http);
                    }
                    MiddlewareCall::WebSocket(c) => {
                        return guard.socket(*c).await.map(MiddlewareResult::WebSocket);
                    }
                    MiddlewareCall::Request(c) => *c,
                    other => return other.forward().await,
                };
                let head = &call.request.head;
                let _lease;
                if head.protocol == "openai"
                    && head.operation == "generate"
                    && matches!(
                        head.endpoint.as_str(),
                        "/v1/responses" | "/v1/responses/compact"
                    )
                    && !head.body_omitted
                    && head.transport != MiddlewareTransport::Internal
                {
                    if head.mount == MiddlewareMount::Attempt {
                        return guard
                            .attempt(call, scanner.slots.clone())
                            .await
                            .map(MiddlewareResult::Request);
                    }
                    let start = Instant::now();
                    let compact = head.endpoint.ends_with("/compact");
                    let mut result = scanner
                        .scan(call.request.body.clone(), &head.client_key_id, repair)
                        .await;
                    if let Some(body) = result.as_mut().and_then(|s| s.body.take()) {
                        call.request.replace_body(body);
                    }
                    _lease = result.as_mut().and_then(|scan| {
                        let meta = reason::turn_metadata(
                            &call.request.head.headers,
                            scan.metadata.as_ref().unwrap_or(&Value::Null),
                        );
                        scan.reasoning.compact |= compact;
                        guard.begin(&call, std::mem::take(&mut scan.reasoning), meta)
                    });
                    totals.record(result.as_ref(), start.elapsed());
                    totals.checkpoint(&call.host, false).await;
                }
                call.next
                    .run(call.request)
                    .await
                    .map(MiddlewareResult::Request)
            }
        })?
        .management(page(), move |call| {
            let monitor = monitor.clone();
            let totals = totals.clone();
            async move {
                let (status, data) = if call.request.method == "GET"
                    && call.request.path == STATS
                    && call.request.query.is_empty()
                    && call.payload.is_empty()
                {
                    totals.checkpoint(&call.host, true).await;
                    let mut snapshot = totals.view();
                    snapshot["compatibility"] = monitor.view();
                    snapshot["repair"] = json!(repair);
                    snapshot["uptime"] = json!(started.elapsed().as_secs());
                    (200, snapshot)
                } else if call.request.method == "POST"
                    && call.request.path == ROLLBACK
                    && call.request.query.is_empty()
                    && call.request.content_type.as_deref() == Some("application/json")
                    && let Some(target) = rollback_target(&call.payload)
                {
                    match tokio::time::timeout(
                        std::time::Duration::from_secs(3),
                        totals.prepare_rollback(&call.host, target),
                    )
                    .await
                    {
                        Ok(Some(())) => {
                            (200, json!({"rollbackReady":true,"rollbackVersion":target}))
                        }
                        _ => (503, json!({"error":"not_ready"})),
                    }
                } else {
                    (400, json!({"error":"invalid"}))
                };
                Ok(TypedReply::new(ManagementResponse {
                    status,
                    content_type: "application/json".into(),
                    headers: vec![],
                })
                .with_payload(data.to_string().into_bytes()))
            }
        })?
        .build()?)
}

fn rollback_target(payload: &[u8]) -> Option<&'static str> {
    match payload {
        br#"{"confirm":"erase-statistics-for-0.1.0"}"# => Some("0.1.0"),
        br#"{"confirm":"restore-statistics-for-0.2.1"}"# => Some("0.2.1"),
        br#"{"confirm":"merge-statistics-for-0.2.0"}"# => Some("0.2.0"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn large_scans_share_body_but_not_client_identity() {
        let scanner = Inspector {
            salt: RandomState::new(),
            slots: Arc::new(tokio::sync::Semaphore::new(2)),
        };
        let body=Arc::new(serde_json::to_vec(&json!({"input":[
            {"type":"custom_tool_call","id":"call_a","call_id":"call_a","name":"exec","input":"example"},
            {"type":"custom_tool_call_output","call_id":"call_a","output":"x".repeat(512*1024)}
        ]})).unwrap());
        let (a, b, c, d) = tokio::join!(
            scanner.scan(body.clone(), "key-a", true),
            scanner.scan(body.clone(), "key-b", true),
            scanner.scan(body.clone(), "key-a", true),
            scanner.scan(body.clone(), "key-a", false)
        );
        let a = a.unwrap();
        assert!(a.body.is_some());
        assert_eq!(a.fingerprints.len(), 1);
        assert_ne!(a.fingerprints, b.unwrap().fingerprints);
        assert_eq!(a.fingerprints, c.unwrap().fingerprints);
        assert!(d.unwrap().fingerprints.is_empty());
        assert_eq!(scanner.slots.available_permits(), 2);
    }
}
