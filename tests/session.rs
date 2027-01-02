//! 通过实际插件进程验证协议握手、单次下传、原流转交和异常返回

use codex_proxy_session_guard::MANIFEST;
use gateway_plugin_sdk::{
    CallContext, ErrorCode, Frame, Handshake, Manifest, Message, PROTOCOL_VERSION, PluginFault,
    ResolvedCallBudgets, Stage,
    client::{read_frame, write_frame},
};
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::process::{Child, Command};

struct Peer(Child);

impl Peer {
    async fn send(&mut self, frame: Frame) {
        write_frame(self.0.stdin.as_mut().unwrap(), &frame)
            .await
            .unwrap();
    }
    async fn recv(&mut self) -> Frame {
        tokio::time::timeout(
            Duration::from_secs(10),
            read_frame(self.0.stdout.as_mut().unwrap()),
        )
        .await
        .unwrap()
        .unwrap()
    }
}

async fn start(repair: bool, stage: Stage) -> (Peer, CallContext) {
    let exe = std::env::var_os("SESSION_GUARD_BIN")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_codex-proxy-session-guard").into());
    let mut host = Peer(
        Command::new(exe)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let manifest = Manifest::from_author_slice(MANIFEST).unwrap();
    let handshake = Handshake {
        protocol_version: PROTOCOL_VERSION,
        artifact_sha256: "a".repeat(64),
        plugin_id: manifest.plugin_id().unwrap(),
        instance_id: "one".into(),
        generation: 1,
        incarnation: "run".into(),
        configuration: json!({"repair":repair}),
        contributes: manifest.contributes,
    };
    host.send(Frame::control(Message::Hello { handshake }))
        .await;
    let Message::Ready { call_budgets, .. } = host.recv().await.message else {
        panic!("handshake")
    };
    let timeout_ms = ResolvedCallBudgets::resolve(&call_budgets)
        .unwrap()
        .budget(stage)
        .as_millis()
        .try_into()
        .unwrap();
    let context = CallContext {
        request: None,
        call_id: 1,
        instance_id: "one".into(),
        generation: 1,
        incarnation: "run".into(),
        stage,
        timeout_ms,
        resource_stream: true,
        resource_scope_id: "run".into(),
        request_id: Some("r".into()),
        attempt_id: None,
        account_id: None,
        credential_revision: None,
    };
    (host, context)
}

async fn exchange(repair: bool, transport: &str, path: &str, reject: bool) {
    let (mut host, context) = start(repair, Stage::Request).await;
    let params = json!({"settings_sources":null,"settings":null,"client_key_id":"fixture","account_group_ids":[],"request_id":"r","mount":"request","operation":"generate","protocol":"openai","endpoint":path,"transport":transport,"account_relation":"unknown"});
    let mut body = json!({"input":[
        {"type":"custom_tool_call","id":"call_test","call_id":"call_test","input":"1","name":"exec"},
        {"type":"custom_tool_call_output","call_id":"call_test","output":"done"},
        {"type":"function_call","id":"call_example","call_id":"call_example","arguments":"{}","name":"lookup"},
        {"type":"function_call_output","call_id":"call_example","output":"done"},
        {"type":"reasoning","id":"rs_sample","encrypted_content":"unchanged"}
    ]});
    host.send(Frame {
        message: Message::Call {
            id: 1,
            context,
            method: "middleware.handle".into(),
            params,
        },
        payload: body.to_string().into_bytes(),
    })
    .await;
    host.send(Frame::control(Message::Credit {
        id: 1,
        bytes: 1,
        frames: 1,
    }))
    .await;
    let mut calls = 0;
    let mut passed = false;
    loop {
        let f = host.recv().await;
        match f.message {
            Message::Suspend { .. } | Message::CallbackConsumed { .. } => {}
            Message::Resume { id, epoch } => {
                host.send(Frame::control(Message::Resumed { id, epoch }))
                    .await
            }
            Message::Callback {
                id,
                parent_id: 1,
                method,
                params,
            } => {
                if method == "host.state.get" {
                    assert_eq!(params, json!({"namespace":"statistics","key":"summary"}));
                    host.send(Frame::control(Message::Result {
                        id,
                        result: json!({"record":null}),
                    }))
                    .await;
                    continue;
                }
                if method == "host.state.put" {
                    assert_eq!(params["value"]["total"]["checked"], 1);
                    assert_eq!(params["value"]["total"]["repaired"], 2 * u64::from(repair));
                    if repair {
                        assert_eq!(
                            params["value"]["total"]["byTool"],
                            json!({"function":1,"custom":1})
                        );
                    }
                    assert!(!params.to_string().contains("call_example"));
                    assert!(!params.to_string().contains("call_test"));
                    let reply = if reject {
                        Message::Error {
                            id,
                            error: PluginFault::new(ErrorCode::Upstream, "state unavailable"),
                        }
                    } else {
                        Message::Result {
                            id,
                            result: json!({"version":1}),
                        }
                    };
                    host.send(Frame::control(reply)).await;
                    continue;
                }
                calls += 1;
                assert_eq!(calls, 1);
                assert_eq!(method, "host.middleware.next");
                if repair && transport != "internal" && path == "/v1/responses" {
                    body["input"][0].as_object_mut().unwrap().remove("id");
                    body["input"][2].as_object_mut().unwrap().remove("id");
                    assert_eq!(params["body"], "replace");
                    assert_eq!(serde_json::from_slice::<Value>(&f.payload).unwrap(), body);
                } else {
                    assert_eq!(params["body"], "preserve");
                    assert!(f.payload.is_empty());
                }
                assert_eq!(params["header_mutations"], json!([]));
                let reply = if reject {
                    Message::Error {
                        id,
                        error: PluginFault::new(ErrorCode::InvalidInput, "downstream"),
                    }
                } else {
                    Message::Result {
                        id,
                        result: json!({"response":"wire","protocol":"openai","status":200,"body":{"handle":"original","framing":"sse_event"}}),
                    }
                };
                host.send(Frame::control(reply)).await;
            }
            Message::Result { id: 1, result } if !reject => {
                assert_eq!(result["response"], "wire");
                assert_eq!(result["body"]["kind"], "pass_through");
                assert_eq!(result["body"]["body"]["handle"], "original");
                passed = true;
            }
            Message::End { id: 1, error: None } if passed => break,
            Message::Error { id: 1, error } if reject => {
                assert_eq!(error.code, ErrorCode::InvalidInput);
                break;
            }
            msg => panic!("unexpected {msg:?}"),
        }
    }
    assert_eq!(calls, 1);
    host.0.kill().await.unwrap();
}

#[tokio::test]
async fn fixes_paired_custom_calls_before_a_single_forward() {
    for t in ["http_json", "http_sse", "web_socket"] {
        exchange(true, t, "/v1/responses", false).await;
    }
}

#[tokio::test]
async fn observer_and_unrelated_traffic_pass_through() {
    exchange(false, "http_sse", "/v1/responses", false).await;
    exchange(true, "internal", "/v1/responses", false).await;
    exchange(true, "http_json", "/v1/chat/completions", false).await;
}

#[tokio::test]
async fn downstream_error_is_not_retried() {
    exchange(true, "http_json", "/v1/responses", true).await;
}

#[tokio::test]
async fn rollback_requires_confirmation_and_successful_versioned_delete() {
    for (confirm, deleted, expected) in [(false, true, 400), (true, false, 503), (true, true, 200)]
    {
        let (mut host, context) = start(true, Stage::Management).await;
        let params = json!({
            "method":"POST", "path":"session-guard/v1/prepare-rollback",
            "query":"", "content_type":"application/json"
        });
        let payload = if confirm {
            br#"{"confirm":"erase-statistics-for-0.1.0"}"#.to_vec()
        } else {
            br#"{"confirm":"no"}"#.to_vec()
        };
        host.send(Frame {
            message: Message::Call {
                id: 1,
                context,
                method: "management.handle".into(),
                params,
            },
            payload,
        })
        .await;
        let mut callbacks = 0;
        loop {
            let frame = host.recv().await;
            match frame.message {
                Message::Suspend { .. } | Message::CallbackConsumed { .. } => {}
                Message::Resume { id, epoch } => {
                    host.send(Frame::control(Message::Resumed { id, epoch }))
                        .await;
                }
                Message::Callback {
                    id,
                    parent_id: 1,
                    method,
                    params,
                } => {
                    assert!(confirm);
                    let result = match callbacks {
                        0 => {
                            assert_eq!(method, "host.state.get");
                            assert_eq!(params, json!({"namespace":"statistics","key":"summary"}));
                            json!({"record":{"schema_version":1,"version":17,"value":{}}})
                        }
                        1 => {
                            assert_eq!(method, "host.state.delete");
                            assert_eq!(
                                params,
                                json!({"namespace":"statistics","key":"summary","expected_version":17})
                            );
                            json!({"deleted":deleted})
                        }
                        _ => panic!("unexpected callback"),
                    };
                    callbacks += 1;
                    host.send(Frame::control(Message::Result { id, result }))
                        .await;
                }
                Message::Result { id: 1, result } => {
                    assert_eq!(result["status"], expected);
                    let body: Value = serde_json::from_slice(&frame.payload).unwrap();
                    assert_eq!(body["rollbackReady"] == true, expected == 200);
                    break;
                }
                msg => panic!("unexpected {msg:?}"),
            }
        }
        assert_eq!(callbacks, if confirm { 2 } else { 0 });
        host.0.kill().await.unwrap();
    }
}

// Simulate the host entering the attempt stage while the outer request is suspended.
// The protection decision must precede any upstream callback, including for compaction.
#[tokio::test]
async fn smart_guard_blocks_before_send_only_for_the_selected_client() {
    for same_key in [true, false] {
        let (mut host, context) = start(false, Stage::Request).await;
        let mut params = json!({"settings_sources":null,"settings":null,"client_key_id":"selected","account_group_ids":[],"request_id":"r","mount":"request","operation":"generate","protocol":"openai","endpoint":"/v1/responses","transport":"http_sse","account_relation":"unknown"});
        let body=br#"{"store":false,"input":[{"type":"reasoning","id":"rs_history","summary":[]},{"type":"compaction_trigger"}]}"#;
        host.send(Frame {
            message: Message::Call {
                id: 1,
                context: context.clone(),
                method: "middleware.handle".into(),
                params: params.clone(),
            },
            payload: body.to_vec(),
        })
        .await;
        let mut attempts = 0;
        let mut lookups = 0;
        loop {
            let f = host.recv().await;
            match f.message {
                Message::Suspend { .. } | Message::CallbackConsumed { .. } => {}
                Message::Resume { id, epoch } => {
                    host.send(Frame::control(Message::Resumed { id, epoch }))
                        .await
                }
                Message::Callback {
                    id,
                    parent_id: 1,
                    method,
                    ..
                } if method.starts_with("host.state.") => {
                    host.send(Frame::control(Message::Error {
                        id,
                        error: PluginFault::new(ErrorCode::Upstream, "no storage"),
                    }))
                    .await;
                }
                Message::Callback {
                    parent_id: 1,
                    method,
                    ..
                } => {
                    assert_eq!(method, "host.middleware.next");
                    attempts += 1;
                    assert_eq!(attempts, 1);
                    let mut inner = context.clone();
                    inner.stage = Stage::Attempt;
                    inner.call_id = 3;
                    inner.account_id = Some("target".into());
                    params["mount"] = json!("attempt");
                    params["account_id"] = json!("target");
                    params["attempt_index"] = json!(1);
                    params["account_relation"] = json!("different");
                    if !same_key {
                        params["client_key_id"] = json!("unselected");
                    }
                    host.send(Frame {
                        message: Message::Call {
                            id: 3,
                            context: inner,
                            method: "middleware.handle".into(),
                            params: params.clone(),
                        },
                        payload: body.to_vec(),
                    })
                    .await;
                }
                Message::Callback {
                    id,
                    parent_id: 3,
                    method,
                    ..
                } if same_key => {
                    assert_eq!(method, "host.auth.get_runtime");
                    assert_eq!(
                        serde_json::from_slice::<Value>(&f.payload).unwrap(),
                        json!({"account_id":"target"})
                    );
                    lookups += 1;
                    host.send(Frame{message:Message::Result{id,result:json!({})},payload:br#"{"account_id":"target","authentication_kind":"oauth","plan_type":"team"}"#.to_vec()}).await;
                }
                Message::Callback {
                    parent_id: 3,
                    method,
                    params,
                    ..
                } if !same_key => {
                    assert_eq!(method, "host.middleware.next");
                    assert_eq!(params["body"], "preserve");
                    assert!(f.payload.is_empty());
                    break;
                }
                Message::Error { id: 3, error } if same_key => {
                    assert_eq!(error.code, ErrorCode::Rejected);
                    assert_eq!(error.http_status, Some(403));
                    break;
                }
                msg => panic!("unexpected {msg:?}"),
            }
        }
        assert_eq!(attempts, 1);
        assert_eq!(lookups, usize::from(same_key));
        host.0.kill().await.unwrap();
    }
}
