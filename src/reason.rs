//! 只留进程内、按密钥隔离的索引。省略前在实际发送的副本中重新核对每条引用和内容。
use crate::history::{Document, read_str};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::{
    collections::HashSet,
    hash::{BuildHasher, RandomState},
};

pub const LIMIT: usize = 2048;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mark {
    pub id: u64,
    pub sealed: Option<u64>,
}
#[derive(Default, Clone)]
pub struct History {
    pub items: Vec<Mark>,
    pub compact: bool,
    pub native: bool,
    pub overflow: bool,
}

#[derive(Deserialize)]
struct Reasoning<'a> {
    #[serde(borrow)]
    id: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    encrypted_content: Option<&'a RawValue>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

pub fn valid_id(id: &str) -> bool {
    id.starts_with("rs_")
        && (4..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
pub fn mark(raw: &RawValue, salt: &RandomState, scope: u64) -> Option<Mark> {
    let row: Reasoning = serde_json::from_str(raw.get()).ok()?;
    if row.kind != "reasoning" || !valid_id(row.id) {
        return None;
    }
    let sealed = match row.encrypted_content {
        Some(v) => {
            let text = read_str(v)?;
            (!text.trim().is_empty()).then(|| salt.hash_one((scope, text.as_ref())))
        }
        None => None,
    };
    if sealed.is_none() && row.content.is_some_and(|v| !empty_array(v)) {
        return None;
    }
    Some(Mark {
        id: salt.hash_one((scope, row.id)),
        sealed,
    })
}
fn empty_array(raw: &RawValue) -> bool {
    raw.get()
        .strip_prefix('[')
        .is_some_and(|s| s.trim_start() == "]")
}
// 只接受标准摘要。新字段可能承载可见内容，交给原线路处理。
fn summary_only(raw: &RawValue) -> bool {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Summary<'a> {
        #[serde(rename = "type", borrow)]
        kind: &'a str,
        #[serde(borrow)]
        text: &'a RawValue,
    }
    #[derive(Deserialize)]
    struct Rows<'a>(
        #[serde(borrow, deserialize_with = "crate::history::read_input")] Vec<&'a RawValue>,
    );
    raw.get().starts_with('[')
        && serde_json::from_str::<Rows>(raw.get()).is_ok_and(|rows| {
            rows.0.iter().all(|v| {
                serde_json::from_str::<Summary>(v.get())
                    .is_ok_and(|s| s.kind == "summary_text" && s.text.get().starts_with('"'))
            })
        })
}

impl History {
    pub fn push(&mut self, row: &RawValue, salt: &RandomState, scope: u64) {
        if let Some(m) = mark(row, salt, scope) {
            if self.items.len() < LIMIT {
                self.items.push(m);
            } else {
                self.overflow = true;
            }
        }
    }
}

// 输入要有新的用户轮次。保留活动工具链、压缩及其返回的窗口、原生续接和任何不确定的引用。
pub fn omit(
    body: &[u8],
    targets: &HashSet<Mark>,
    salt: &RandomState,
    scope: u64,
) -> Option<Vec<u8>> {
    let doc: Document = serde_json::from_slice(body).ok()?;
    if targets.is_empty() || doc.previous_response_id.is_some() || doc.conversation.is_some() {
        return None;
    }
    let mut indices = Vec::new();
    let mut ids = HashSet::new();
    let mut last_user = None;
    let mut last_compact = None;
    let mut open_tools = std::collections::HashMap::new();
    for (i, row) in doc.input.iter().enumerate() {
        #[derive(Deserialize)]
        struct Shape<'a> {
            #[serde(rename = "type", borrow)]
            kind: Option<&'a str>,
            #[serde(borrow)]
            role: Option<&'a str>,
            #[serde(borrow)]
            call_id: Option<&'a str>,
            #[serde(borrow)]
            content: Option<&'a RawValue>,
            #[serde(default, deserialize_with = "crate::history::status")]
            status: Option<std::borrow::Cow<'a, str>>,
        }
        let shape: Shape = serde_json::from_str(row.get()).ok()?;
        if shape.role == Some("user")
            && matches!(shape.kind, None | Some("message"))
            && shape
                .content
                .is_some_and(|v| v.get().starts_with(['"', '[']))
        {
            if !open_tools.is_empty() {
                return None;
            }
            last_user = Some(i);
        }
        match shape.kind {
            Some(kind @ ("function_call" | "custom_tool_call")) => {
                if shape.status.is_some_and(|s| s != "completed")
                    || open_tools.insert(shape.call_id?, kind).is_some()
                {
                    return None;
                }
            }
            Some("function_call_output" | "custom_tool_call_output") => {
                let expected = shape.kind?.strip_suffix("_output");
                if shape.status.is_some_and(|s| s != "completed")
                    || open_tools.remove(shape.call_id?) != expected
                {
                    return None;
                }
            }
            _ => {}
        }
        if matches!(
            shape.kind,
            Some("compaction" | "compaction_summary" | "context_compaction")
        ) {
            last_compact = Some(i);
        }
        if shape.kind != Some("reasoning") {
            continue;
        }
        let Some(m) = mark(row, salt, scope) else {
            continue;
        };
        if !targets.contains(&m) {
            continue;
        }
        // Unknown fields, duplicates, non-empty visible content or in-progress items veto the whole edit.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Candidate<'a> {
            id: &'a str,
            #[serde(rename = "type")]
            _kind: &'a str,
            #[serde(borrow, rename = "encrypted_content")]
            _encrypted: Option<&'a RawValue>,
            #[serde(borrow)]
            content: Option<&'a RawValue>,
            #[serde(borrow)]
            summary: Option<&'a RawValue>,
            #[serde(default, deserialize_with = "crate::history::status")]
            status: Option<std::borrow::Cow<'a, str>>,
        }
        let c: Candidate = serde_json::from_str(row.get()).ok()?;
        if c.status.is_some_and(|s| s != "completed")
            || c.content.is_some_and(|v| !empty_array(v))
            || c.summary.is_some_and(|v| !summary_only(v))
            || !ids.insert(c.id)
        {
            return None;
        }
        indices.push(i);
    }
    if !open_tools.is_empty()
        || indices.len() != targets.len()
        || *indices.last()? >= last_user?
        || last_compact.is_some_and(|n| indices[0] <= n)
    {
        return None;
    }
    // Check string tokens, including escaped keys/values and nested references, without materializing a JSON tree.
    let mut hits = 0;
    let mut at = 0;
    while at < body.len() {
        if body[at] != b'"' {
            at += 1;
            continue;
        }
        let start = at;
        at += 1;
        while *body.get(at)? != b'"' {
            at += if body[at] == b'\\' { 2 } else { 1 };
        }
        at += 1;
        let token = &body[start..at];
        if token.len() <= 128 * 6 + 2 && (token.starts_with(b"\"rs_") || token.contains(&b'\\')) {
            let s: String = serde_json::from_slice(token).ok()?;
            if ids.contains(s.as_str()) {
                hits += 1;
            }
        }
    }
    if hits != targets.len() {
        return None;
    }
    let mut out = Vec::with_capacity(body.len());
    let offset =
        |i: usize| (doc.input[i].get().as_ptr() as usize).checked_sub(body.as_ptr() as usize);
    let mut prev = 0;
    for index in indices {
        let start = offset(index)?;
        out.extend_from_slice(body.get(prev..start)?);
        prev = offset(index + 1)?;
    }
    out.extend_from_slice(body.get(prev..)?);
    Some(out)
}

pub fn turn_metadata(
    headers: &[gateway_plugin_sdk::call::middleware::MiddlewareHeader],
    metadata: &Value,
) -> (Option<String>, bool) {
    let header = |key: &str| {
        headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(key) && h.value.len() <= 16384)
            .and_then(|h| std::str::from_utf8(&h.value).ok())
    };
    // WS 每帧可以更新逻辑会话，session-id 本身也可能只是缓存路由键。
    let turn = [
        "x-codex-turn-metadata",
        "turnMetadata",
        "turn_metadata",
        "body_turn",
    ]
    .into_iter()
    .find_map(|key| {
        metadata.get(key).and_then(|v| {
            if let Some(raw) = v.as_str() {
                serde_json::from_str(raw).ok()
            } else {
                v.is_object().then(|| v.clone())
            }
        })
    })
    .or_else(|| header("x-codex-turn-metadata").and_then(|s| serde_json::from_str(s).ok()))
    .unwrap_or(Value::Null);
    let id = [
        metadata["session_id"].as_str(),
        turn["session_id"].as_str(),
        metadata["body_session"].as_str(),
        header("session-id"),
        header("session_id"),
        header("conversation-id"),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|s| (1..=256).contains(&s.len()))
    .map(str::to_owned);
    (
        id,
        turn["request_kind"].as_str().map(str::trim) == Some("compaction"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gateway_plugin_sdk::call::middleware::MiddlewareHeader;
    use serde_json::json;
    fn attempt(body: &[u8]) -> Option<Vec<u8>> {
        let salt = RandomState::new();
        let doc: Document = serde_json::from_slice(body).ok()?;
        let targets = doc
            .input
            .iter()
            .filter_map(|row| mark(row, &salt, 1))
            .collect();
        omit(body, &targets, &salt, 1)
    }
    #[test]
    fn raw_edits_preserve_tool_parameters_outputs_and_unknown_bytes() {
        let original=br#"{"store":false,"input":[{"type":"reasoning","id":"rs_a","summary":[]}, {"type":"reasoning","id":"rs_b","encrypted_content":"opaque"},{"type":"function_call","arguments":"{\"a\": 4.00}","call_id":"call_test"},{"type":"function_call_output","call_id":"call_test","output":"ok"}, {"type":"message","role":"user","content":"next"}],"custom":1.02e+09}"#;
        let result = attempt(original).unwrap();
        assert_eq!(result,br#"{"store":false,"input":[{"type":"function_call","arguments":"{\"a\": 4.00}","call_id":"call_test"},{"type":"function_call_output","call_id":"call_test","output":"ok"}, {"type":"message","role":"user","content":"next"}],"custom":1.02e+09}"#);
    }
    #[test]
    fn nested_escaped_references_duplicates_and_native_continuations_veto_edits() {
        let reason = json!({"type":"reasoning","id":"rs_ab","summary":[]});
        let user = json!({"role":"user","content":"hi"});
        for protected in [
            json!({"type":"item_reference","id":"rs_ab"}),
            json!({"type":"function_call","call_id":"call_pending","name":"pending"}),
            json!({"type":"function_call","caller":{"caller_id":"rs_ab"}}),
            json!({"type":"unknown","refs":[{"id":"rs_ab"}]}),
            reason.clone(),
            json!({"type":"compaction","encrypted_content":"opaque"}),
        ] {
            assert!(
                attempt(&serde_json::to_vec(&json!({"input":[reason,protected,user]})).unwrap())
                    .is_none()
            );
        }
        for field in ["previous_response_id", "conversation"] {
            assert!(
                attempt(
                    &serde_json::to_vec(&json!({"input":[reason,user],(field):"native"})).unwrap()
                )
                .is_none()
            );
        }
        assert!(attempt(br#"{"input":[{"type":"reasoning","id":"rs_a"},{"item_id":"rs_\u0061"},{"role":"user","content":"next"}]}"#).is_none());
    }
    #[test]
    fn do_not_prune_current_turn_or_unrecognized_records() {
        let r = json!({"type":"reasoning","id":"rs_test","encrypted_content":"opaque"});
        let u = json!({"role":"user","content":"hello"});
        assert!(
            attempt(
                &serde_json::to_vec(&json!({"input":[u,r,{"type":"compaction_trigger"}]})).unwrap()
            )
            .is_none()
        );
        for (field, v) in [
            ("content", json!([{"text":"retain"}])),
            ("extra", json!(true)),
            ("status", Value::Null),
            ("status", json!("in_progress")),
            ("summary", json!("bad")),
            ("summary", json!([{"type":"future","text":"retain"}])),
        ] {
            let mut changed = r.clone();
            changed[field] = v;
            assert!(attempt(&serde_json::to_vec(&json!({"input":[changed,u]})).unwrap()).is_none());
        }
    }
    #[test]
    fn metadata_and_trigger_recognize_compaction_without_matching_chat_text() {
        let headers = [
            MiddlewareHeader {
                name: "Session-Id".into(),
                value: b"sid".to_vec(),
            },
            MiddlewareHeader {
                name: "X-Codex-Turn-Metadata".into(),
                value: br#"{"request_kind":"compaction"}"#.to_vec(),
            },
        ];
        assert_eq!(
            turn_metadata(&headers, &Value::Null),
            (Some("sid".into()), true)
        );
        assert_eq!(
            turn_metadata(
                &headers,
                &json!({"turn_metadata":"{\"request_kind\":\"turn\"}"})
            ),
            (Some("sid".into()), false)
        );
        let salt = RandomState::new();
        for body in [
            json!({"turnMetadata":"{\"session_id\":\"root\",\"request_kind\":\"compaction\"}"}),
            json!({"client_metadata":{"session_id":"root","x-codex-turn-metadata":"{\"request_kind\":\"compaction\"}"}}),
            json!({"session_id":"root","turn_metadata":"{\"request_kind\":\"compaction\"}"}),
        ] {
            let scan = crate::history::inspect_with_reason(
                &serde_json::to_vec(&body).unwrap(),
                false,
                |_, _| 0,
                &salt,
                1,
            )
            .unwrap();
            assert_eq!(
                turn_metadata(&headers[..1], &scan.metadata.unwrap()),
                (Some("root".into()), true)
            );
        }
        for active in [false, true] {
            let mut items =
                vec![json!({"type":"message","role":"user","content":"compaction_trigger"})];
            if active {
                items.push(json!({"type":"compaction_trigger"}))
            }
            let doc = serde_json::to_vec(&json!({"input":items})).unwrap();
            assert_eq!(
                crate::history::inspect_with_reason(&doc, true, |_, _| 0, &salt, 1)
                    .unwrap()
                    .reasoning
                    .compact,
                active
            );
        }
    }
}
