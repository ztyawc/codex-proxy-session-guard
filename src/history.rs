//! 只省略历史中已配对且未被引用的异常工具条目 ID，保留其他原始字节

use serde::Deserialize;
use serde_json::value::RawValue;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    hash::RandomState,
    ops::Range,
};

#[derive(Default)]
pub(super) struct Scan {
    pub metadata: Option<serde_json::Value>,
    pub reasoning: crate::reason::History,
    pub eligible: u64,
    pub skipped: u64,
    pub body: Option<Vec<u8>>,
    pub fingerprints: Vec<u64>,
    pub function_repaired: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Tool {
    Function,
    Custom,
}

impl Tool {
    fn from_call(kind: &str) -> Option<Self> {
        match kind {
            "function_call" => Some(Self::Function),
            "custom_tool_call" => Some(Self::Custom),
            _ => None,
        }
    }

    fn from_output(kind: &str) -> Option<Self> {
        match kind {
            "function_call_output" => Some(Self::Function),
            "custom_tool_call_output" => Some(Self::Custom),
            _ => None,
        }
    }

    fn has_payload(self, item: &Item<'_>) -> bool {
        match self {
            Self::Function => item
                .arguments
                .and_then(read_str)
                .is_some_and(|args| serde_json::from_str::<serde::de::IgnoredAny>(&args).is_ok()),
            Self::Custom => item.input.is_some_and(|v| v.get().starts_with('"')),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Document<'a> {
    #[serde(borrow, default, deserialize_with = "read_input")]
    pub input: Vec<&'a RawValue>,
    #[serde(borrow)]
    session_id: Option<&'a RawValue>,
    #[serde(borrow, rename = "turnMetadata")]
    turn_camel: Option<&'a RawValue>,
    #[serde(borrow)]
    turn_metadata: Option<&'a RawValue>,
    #[serde(borrow, rename = "x-codex-turn-metadata")]
    turn_header: Option<&'a RawValue>,
    #[serde(borrow)]
    client_metadata: Option<&'a RawValue>,
    #[serde(borrow)]
    pub previous_response_id: Option<&'a RawValue>,
    #[serde(borrow)]
    pub conversation: Option<&'a RawValue>,
}
// 直接读取 input 的元素，遇到第 32,769 个就停止，不为剩余元素分配索引。
pub(crate) fn read_input<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<&'de RawValue>, D::Error> {
    struct Bounded;
    impl<'de> serde::de::Visitor<'de> for Bounded {
        type Value = Vec<&'de RawValue>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("input")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(row) = seq.next_element::<&'de RawValue>()? {
                if out.len() >= 32768 {
                    return Err(serde::de::Error::custom("input limit"));
                }
                out.push(row);
            }
            Ok(out)
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(vec![])
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(vec![])
        }
    }
    d.deserialize_any(Bounded)
}
pub(crate) fn read_str(raw: &RawValue) -> Option<Cow<'_, str>> {
    #[derive(Deserialize)]
    struct S<'a>(#[serde(borrow)] Cow<'a, str>);
    serde_json::from_str::<S>(raw.get()).ok().map(|s| s.0)
}
// status 缺失由 serde(default) 处理。显式 null 不等于已完成。
pub(crate) fn status<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Cow<'de, str>>, D::Error> {
    Ok(Some(read_opt(d)?))
}
// 工具搜索等无关条目允许 call_id 为 null，不应中断整份历史的检查。
fn read_opt<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Cow<'de, str>, D::Error> {
    #[derive(Deserialize)]
    struct S<'a>(#[serde(borrow)] Cow<'a, str>);
    Ok(Option::<S>::deserialize(d)?
        .map(|s| s.0)
        .unwrap_or_default())
}
#[derive(Deserialize)]
struct Item<'a> {
    #[serde(default, rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "read_opt")]
    call_id: Cow<'a, str>,
    #[serde(default, borrow, deserialize_with = "read_opt")]
    item_id: Cow<'a, str>,
    #[serde(borrow)]
    name: Option<&'a RawValue>,
    #[serde(borrow)]
    input: Option<&'a RawValue>,
    #[serde(borrow)]
    arguments: Option<&'a RawValue>,
    #[serde(borrow)]
    namespace: Option<&'a RawValue>,
    #[serde(borrow)]
    output: Option<&'a RawValue>,
    #[serde(borrow)]
    encrypted_content: Option<&'a RawValue>,
    #[serde(borrow)]
    encrypted_function_args: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "status")]
    status: Option<Cow<'a, str>>,
    #[serde(borrow)]
    caller: Option<Caller<'a>>,
}

impl Item<'_> {
    fn complete_and_plain(&self) -> bool {
        self.status.as_deref().is_none_or(|s| s == "completed")
            && self.encrypted_content.is_none()
            && self.encrypted_function_args.is_none()
    }
}

#[derive(Deserialize)]
struct Caller<'a> {
    #[serde(borrow)]
    caller_id: Option<Cow<'a, str>>,
}

#[derive(Default)]
struct Links<'a> {
    calls: usize,
    outputs: usize,
    result: Option<Output<'a>>,
}

struct Output<'a> {
    index: usize,
    tool: Tool,
    name: Option<&'a RawValue>,
    namespace: Option<&'a RawValue>,
}

impl Output<'_> {
    fn matches(&self, index: usize, tool: Tool, call: &Item<'_>) -> bool {
        self.index > index
            && self.tool == tool
            && self.name.is_none_or(|v| {
                read_str(v).is_some_and(|s| Some(s) == call.name.and_then(read_str))
            })
            && self.namespace.is_none_or(|v| {
                read_str(v).is_some_and(|s| Some(s) == call.namespace.and_then(read_str))
            })
    }
}

// RawValue 借用请求正文，定位单个成员的边界，避免重写工具参数、未知字段或大数
fn cut(body: &[u8], value: &RawValue) -> Option<Range<usize>> {
    let raw = value.get();
    let start = (raw.as_ptr() as usize).checked_sub(body.as_ptr() as usize)?;
    let key = body
        .get(..start)?
        .trim_ascii_end()
        .strip_suffix(b":")?
        .trim_ascii_end();
    // serde 已将此成员解码为 id。它的两字符只可能是 ASCII 或各自的 Unicode 转义。
    let before = if let Some(prefix) = key.strip_suffix(br#""id""#) {
        prefix
    } else {
        let inner = key.strip_suffix(b"\"")?;
        let open = inner.iter().rposition(|byte| *byte == b'"')?;
        if serde_json::from_slice::<String>(&key[open..]).ok()? != "id" {
            return None;
        }
        &key[..open]
    };
    let end = start + raw.len();
    let prefix = before.trim_ascii_end();
    if prefix.ends_with(b",") {
        Some(prefix.len() - 1..end)
    } else if prefix.ends_with(b"{") {
        let suffix = body.get(end..)?.trim_ascii_start().strip_prefix(b",")?;
        Some(before.len()..body.len() - suffix.len())
    } else {
        None
    }
}

#[cfg(test)]
fn inspect(body: &[u8], repair: bool) -> Option<Scan> {
    inspect_with_reason(body, repair, |_, _| 0, &RandomState::new(), 0)
}

pub(super) fn inspect_with_reason(
    body: &[u8],
    repair: bool,
    fingerprint: impl Fn(Tool, &str) -> u64,
    salt: &RandomState,
    scope: u64,
) -> Option<Scan> {
    let doc: Document = serde_json::from_slice(body).ok()?;
    let mut metadata: Option<serde_json::Value> = doc
        .client_metadata
        .filter(|v| v.get().len() <= 16384)
        .and_then(|v| serde_json::from_str(v.get()).ok())
        .filter(serde_json::Value::is_object);
    for (field, raw) in [
        ("body_session", doc.session_id),
        (
            "body_turn",
            doc.turn_camel.or(doc.turn_metadata).or(doc.turn_header),
        ),
    ] {
        if let Some(v) = raw.filter(|s| s.get().len() <= 16384).and_then(read_str) {
            metadata.get_or_insert_with(|| serde_json::json!({}))[field] = serde_json::json!(v);
        }
    }
    let mut scan = Scan {
        metadata,
        ..Scan::default()
    };
    scan.reasoning.native = doc.conversation.is_some() || doc.previous_response_id.is_some();
    let raw = doc.input;
    let mut ids = HashSet::new();
    let mut referenced = HashSet::new();
    let mut links = HashMap::<Cow<str>, Links>::new();
    let mut candidates = Vec::new();
    for (index, raw_item) in raw.iter().enumerate() {
        if !raw_item.get().starts_with('{') {
            return None;
        }
        let item: Item = serde_json::from_str(raw_item.get()).ok()?;
        let id = match item.id {
            Some(value) => Some(read_str(value)?),
            None => None,
        };
        if let Some(id) = id.as_ref()
            && !ids.insert(id.clone())
        {
            referenced.insert(id.clone());
        }
        if !item.item_id.is_empty() {
            referenced.insert(item.item_id.clone());
        }
        if let Some(caller) = &item.caller
            && let Some(key) = &caller.caller_id
        {
            referenced.insert(key.clone());
        }
        match item.kind.as_ref() {
            "compaction_trigger" => scan.reasoning.compact = true,
            "reasoning" => scan.reasoning.push(raw_item, salt, scope),
            _ => {}
        }
        let suspect = Tool::from_call(&item.kind)
            .filter(|_| id.as_deref().is_some_and(|id| id.starts_with("call_")));
        if item.call_id.is_empty() {
            scan.skipped += u64::from(suspect.is_some());
            continue;
        }
        let link = links.entry(item.call_id.clone()).or_default();
        if let Some(tool) = Tool::from_output(&item.kind) {
            link.outputs += 1;
            if item.complete_and_plain()
                && item.output.is_some_and(|v| v.get().starts_with(['"', '[']))
            {
                link.result = Some(Output {
                    index,
                    tool,
                    name: item.name,
                    namespace: item.namespace,
                });
            }
        } else {
            link.calls += 1;
            if let Some(tool) = suspect {
                candidates.push((index, tool, item, id?));
            }
        }
    }
    let mut cuts = Vec::new();
    for (index, tool, item, id) in candidates {
        let link = &links[item.call_id.as_ref()];
        if id == item.call_id
            && id.len() > 5
            && id.len() <= 64
            && !id.chars().any(|c| c.is_whitespace() || c.is_control())
            && !referenced.contains(&id)
            && link.calls == 1
            && link.outputs == 1
            && link
                .result
                .as_ref()
                .is_some_and(|out| out.matches(index, tool, &item))
            && item.complete_and_plain()
            && item
                .name
                .and_then(read_str)
                .is_some_and(|s| !s.trim().is_empty())
            && tool.has_payload(&item)
            && let Some(range) = cut(body, item.id?)
        {
            scan.eligible += 1;
            if repair {
                scan.function_repaired += u64::from(tool == Tool::Function);
                scan.fingerprints.push(fingerprint(tool, &id));
                cuts.push(range);
            }
        } else {
            scan.skipped += 1;
        }
    }
    if !cuts.is_empty() {
        let mut out = Vec::with_capacity(body.len());
        let mut previous = 0;
        for range in cuts {
            out.extend_from_slice(body.get(previous..range.start)?);
            previous = range.end;
        }
        out.extend_from_slice(body.get(previous..)?);
        scan.body = Some(out);
    }
    Some(scan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn pair(id: &str) -> [Value; 2] {
        [
            json!({"type":"custom_tool_call","id":id,"call_id":id,"name":"exec","input":"text"}),
            json!({"type":"custom_tool_call_output","call_id":id,"output":"ok","id":"ctco_1"}),
        ]
    }
    fn function_pair(id: &str) -> [Value; 2] {
        [
            json!({"type":"function_call","id":id,"call_id":id,"name":"lookup","namespace":"demo","arguments":r#"{"place":"X"}"#}),
            json!({"type":"function_call_output","call_id":id,"output":[{"type":"input_text","text":"done"}],"name":"lookup","namespace":"demo"}),
        ]
    }

    #[test]
    fn function_at_both_reported_offsets_and_custom_in_same_history() {
        for at in [76, 88] {
            let mut items = vec![json!({"type":"message","role":"user","content":"hello"}); at];
            items.extend(function_pair("call_fixture"));
            items.extend(pair("call_custom"));
            items.push(json!({"type":"reasoning","id":"rs_demo","encrypted_content":"keep"}));
            let observer = scan(items.clone(), false);
            assert_eq!((observer.eligible, observer.function_repaired), (2, 0));
            assert!(observer.body.is_none() && observer.fingerprints.is_empty());
            let fixed = scan(items.clone(), true);
            assert_eq!(
                (
                    fixed.eligible,
                    fixed.function_repaired,
                    fixed.fingerprints.len()
                ),
                (2, 1, 2)
            );
            for n in [at, at + 2] {
                items[n].as_object_mut().unwrap().remove("id");
            }
            let body = fixed.body.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap()["input"],
                json!(items)
            );
            assert!(inspect(&body, true).unwrap().body.is_none());
        }
    }

    #[test]
    fn function_arguments_and_unknown_fields_are_byte_preserved() {
        let s = r#"{"input":[{"type":"function_call","name":"lookup","i\u0064":"call_A","call_id":"call_A","arguments":"{\"x\":999999999999999999999}","namespace":"demo","status":"completed"},{"type":"function_call_output","call_id":"call_A","output":"raw","status":"completed"}],"extra":"\u0041"}"#;
        let actual = inspect(s.as_bytes(), true).unwrap().body.unwrap();
        assert_eq!(actual, s.replace(r#","i\u0064":"call_A""#, "").as_bytes());
    }

    #[test]
    fn do_not_cross_pair_or_guess_missing_details() {
        let [a, b] = function_pair("call_test");
        let [c, d] = pair("call_test");
        for input in [
            vec![a.clone(), d],
            vec![c, b.clone()],
            vec![a.clone()],
            vec![b.clone(), a.clone()],
            vec![a.clone(), b.clone(), b.clone()],
            vec![a.clone(), a.clone(), b.clone()],
            vec![
                a.clone(),
                b.clone(),
                json!({"type":"item_reference","id":"call_test"}),
            ],
            vec![
                a.clone(),
                b.clone(),
                json!({"type":"message","caller":{"type":"program","caller_id":"call_test"}}),
            ],
        ] {
            assert!(scan(input, true).body.is_none());
        }
        for (n, key, value) in [
            (0, "id", json!("fc_valid")),
            (0, "id", json!("call_other")),
            (0, "status", json!("in_progress")),
            (1, "status", Value::Null),
            (0, "arguments", json!({})),
            (0, "arguments", json!("{")),
            (0, "arguments", Value::Null),
            (0, "encrypted_content", json!("opaque")),
            (0, "encrypted_function_args", json!(["opaque"])),
            (1, "encrypted_content", json!("opaque")),
            (1, "call_id", Value::Null),
            (1, "namespace", json!("other")),
            (1, "name", json!("different")),
            (1, "output", Value::Null),
        ] {
            let mut input = [a.clone(), b.clone()];
            input[n][key] = value;
            assert!(scan(input.into(), true).body.is_none(), "{key}");
        }
    }

    #[test]
    fn unrelated_tools_and_other_prefixes_are_untouched() {
        for kind in [
            "tool_search_call",
            "computer_call",
            "web_search_call",
            "local_shell_call",
            "mcp_call",
            "image_generation_call",
            "reasoning",
            "compaction",
            "message",
            "custom_tool_call_output",
            "function_call_output",
        ] {
            let mut input = function_pair("call_unrelated");
            input[0]["type"] = json!(kind);
            let result = scan(input.into(), true);
            assert!(result.body.is_none());
            assert_eq!(result.eligible, 0);
        }
    }
    fn scan(items: Vec<Value>, repair: bool) -> Scan {
        inspect(
            &serde_json::to_vec(&json!({"input":items})).unwrap(),
            repair,
        )
        .unwrap()
    }
    #[test]
    fn removes_only_invalid_fields_in_long_mixed_history() {
        let mut items = vec![json!({"type":"message","role":"user","content":"text"}); 192];
        for n in [19, 135, 185] {
            let [a, mut b] = pair(&format!("call_example_{n}"));
            b["id"] = json!(format!("ctco_{n}"));
            items[n] = a;
            items[n + 1] = b;
        }
        items[5] = json!({"type":"reasoning","id":"rs_fixture","encrypted_content":"opaque"});
        items[9] = json!({"type":"compaction","encrypted_content":"opaque"});
        items[10] = json!({"type":"function_call","id":"fc_value","call_id":"call_other"});
        items[11] = json!({"type":"custom_tool_call","id":"ctc_ok","call_id":"call_ok"});
        let observed = scan(items.clone(), false);
        assert_eq!(observed.eligible, 3);
        assert!(observed.body.is_none());
        let result = scan(items.clone(), true);
        assert_eq!(result.eligible, 3);
        for n in [19, 135, 185] {
            items[n].as_object_mut().unwrap().remove("id");
        }
        let body = result.body.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["input"],
            json!(items)
        );
        assert!(inspect(&body, true).unwrap().body.is_none());
    }
    #[test]
    fn byte_exact_for_every_other_field() {
        let fields = [
            r#""type":"custom_tool_call""#,
            r#""name":"apply""#,
            r#""input":"{\"id\":1}""#,
            r#""call_id":"call_1""#,
        ];
        for key in [
            r#""id""#,
            r#""\u0069d""#,
            r#""i\u0064""#,
            r#""\u0069\u0064""#,
        ] {
            let member = format!(r#"{key}  :  "call_\u0031""#);
            for i in 0..=fields.len() {
                let mut row = fields.to_vec();
                row.insert(i, &member);
                let body = format!(
                    r#"{{ "large": 99999999999999999999999999, "input":[{{{}}},{{"type":"custom_tool_call_output","call_id":"call_1","output":[{{"type":"input_text","text":"好"}}]}}], "nested":{{"id":"call_1"}} }}"#,
                    row.join(",")
                );
                let expected = body.replace(&row.join(","), &fields.join(","));
                assert_eq!(
                    inspect(body.as_bytes(), true).unwrap().body.unwrap(),
                    expected.as_bytes()
                );
            }
        }
    }
    #[test]
    fn refuses_ambiguous_referenced_unpaired_or_incomplete_items() {
        let [a, b] = pair("call_a");
        for extra in [
            json!({"id":"call_a","type":"item_reference"}),
            json!({"id":"call_a"}),
            json!({"item_id":"call_a"}),
            json!({"caller":{"caller_id":"call_a"}}),
            a.clone(),
            b.clone(),
            json!({"type":"function_call","call_id":"call_a"}),
        ] {
            for k in [0, 2] {
                let mut row = vec![a.clone(), b.clone()];
                row.insert(k, extra.clone());
                assert!(scan(row, true).body.is_none());
            }
        }
        for (k, v) in [
            ("name", json!(" ")),
            ("status", json!("in_progress")),
            ("id", json!("call_wrong")),
            ("id", json!("ctc_a")),
            ("input", json!(null)),
            ("encrypted_content", json!("opaque")),
        ] {
            let mut bad = a.clone();
            bad[k] = v;
            assert!(scan(vec![bad, b.clone()], true).body.is_none());
        }
        assert!(scan(vec![a.clone()], true).body.is_none());
        assert!(scan(vec![b, a], true).body.is_none());
    }
    #[test]
    fn unsupported_or_duplicate_json_is_untouched() {
        for raw in [
            "{}",
            r#"{"input":"plain text"}"#,
            r#"{"input":[{"id":"x","id":"y"}]}"#,
            "{",
            r#"{"input":[],"input":[]}"#,
        ] {
            assert!(inspect(raw.as_bytes(), true).and_then(|s| s.body).is_none());
        }
    }

    #[test]
    fn null_search_call_does_not_hide_paired_custom_call() {
        let [a, b] = pair("call_a");
        let search = json!({"type":"tool_search_call","arguments":{},"execution":"server","call_id":null,"id":"ts_demo"});
        let mut items = vec![search, a, b];
        let result = scan(items.clone(), true);
        assert_eq!((result.eligible, result.skipped), (1, 0));
        items[1].as_object_mut().unwrap().remove("id");
        assert_eq!(
            serde_json::from_slice::<Value>(&result.body.unwrap()).unwrap()["input"],
            json!(items)
        );
    }

    #[test]
    fn null_is_not_a_completed_status() {
        for index in [0, 1] {
            let mut items = pair("call_a");
            items[index]["status"] = Value::Null;
            let result = scan(items.into(), true);
            assert!(result.body.is_none());
            assert_eq!((result.eligible, result.skipped), (0, 1));
        }
    }

    #[test]
    fn duplicate_escaped_id_and_nullable_references_are_conservative() {
        let [a, b] = pair("call_a");
        let input = json!({"input":[a,b]}).to_string();
        let dup = input.replacen(r#""id":"#, r#""\u0069d":"call_a","id":"#, 1);
        assert!(inspect(dup.as_bytes(), true).is_none());
        assert_eq!(
            scan(
                vec![
                    a.clone(),
                    b.clone(),
                    json!({"type":"message","item_id":null})
                ],
                true
            )
            .eligible,
            1
        );
        assert_eq!(
            scan(
                vec![
                    a,
                    b,
                    json!({"type":"message","item_id":"call_a","call_id":null})
                ],
                true
            )
            .skipped,
            1
        );
    }

    #[test]
    fn over_limit_does_not_rewrite_an_early_pair() {
        let mut items = pair("call_a").to_vec();
        items.resize(32_768, json!({"role":"user","content":"test"}));
        assert_eq!(scan(items.clone(), true).eligible, 1);
        items.push(json!({"role":"user","content":"test"}));
        let body = serde_json::to_vec(&json!({"input":items})).unwrap();
        assert!(inspect(&body, true).is_none());
    }
}
