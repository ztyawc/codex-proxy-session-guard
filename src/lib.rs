//! 在模型请求阶段检查 Responses 历史，通过独立管理页提供进程内统计

mod history;

use gateway_plugin_sdk::{
    call::{
        management::{
            ManagementPage, ManagementRegistration, ManagementResource, ManagementResponse,
            ManagementRoute,
        },
        middleware::MiddlewareTransport,
    },
    client::{ComposedPlugin, PluginBuilder, RequestCall, TypedReply},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

pub const MANIFEST: &[u8] = include_bytes!("../plugin.json");
const STATS: &str = "session-guard/v1/stats";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    repair: bool,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Totals {
    checked: u64,
    affected: u64,
    eligible: u64,
    repaired: u64,
    skipped: u64,
    unparsed: u64,
}

fn page() -> ManagementRegistration {
    ManagementRegistration {
        routes: vec![ManagementRoute {
            method: "GET".into(),
            path: STATS.into(),
            request_content_types: vec![],
            response_content_types: vec!["application/json".into()],
        }],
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
            description: Some("检查跨中转续聊时的工具调用 ID".into()),
            entry: "web/index.html".into(),
            icon: None,
        }],
        callbacks: vec![],
    }
}

pub fn plugin(configuration: &Value) -> Result<ComposedPlugin, Box<dyn std::error::Error>> {
    let Config { repair } = Config::deserialize(configuration)?;
    let started = Instant::now();
    let totals = Arc::new(Mutex::new(Totals::default()));
    let counters = totals.clone();
    Ok(PluginBuilder::from_json(MANIFEST)?
        .middleware(move |mut call: RequestCall| {
            let totals = counters.clone();
            async move {
                let head = &call.request.head;
                if head.protocol == "openai" && head.operation == "generate"
                    && head.endpoint == "/v1/responses"
                    && !head.body_omitted && head.transport != MiddlewareTransport::Internal
                {
                    let result = history::inspect(&call.request.body, repair);
                    let mut total = totals.lock().unwrap_or_else(|e| e.into_inner());
                    total.checked += 1;
                    match result {
                        Some(scan) => {
                            total.affected += u64::from(scan.eligible + scan.skipped > 0);
                            total.eligible += scan.eligible;
                            total.skipped += scan.skipped;
                            if let Some(body) = scan.body {
                                total.repaired += scan.eligible;
                                call.request.replace_body(body);
                            }
                        }
                        None => total.unparsed += 1,
                    }
                }
                call.next.run(call.request).await
            }
        })?
        .management(page(), move |call| {
            let totals = totals.clone();
            async move {
                let (status, data) = if call.request.method == "GET" && call.request.path == STATS
                    && call.request.query.is_empty() && call.payload.is_empty() {
                    let total = totals.lock().unwrap_or_else(|e| e.into_inner());
                    (200, json!({"repair":repair,"uptime":started.elapsed().as_secs(),"totals":*total}))
                } else {
                    (400, json!({"error":"invalid"}))
                };
                Ok(TypedReply::new(ManagementResponse {
                    status, content_type:"application/json".into(), headers:vec![],
                }).with_payload(data.to_string().into_bytes()))
            }
        })?
        .build()?)
}
