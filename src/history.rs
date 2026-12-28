//! 只省略历史中已配对且未被引用的异常工具条目 ID，保留其他原始字节

use serde::Deserialize;
use serde_json::value::RawValue;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ops::Range,
};

#[derive(Default)]
pub(super) struct Scan {
    pub eligible: u64,
    pub skipped: u64,
    pub body: Option<Vec<u8>>,
}

#[derive(Deserialize)]
struct Document<'a> {
    #[serde(borrow)]
    input: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Item<'a> {
    #[serde(default, rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    #[serde(default, borrow)]
    call_id: Cow<'a, str>,
    #[serde(default, borrow)]
    item_id: Cow<'a, str>,
    #[serde(borrow)]
    name: Option<&'a RawValue>,
    #[serde(borrow)]
    input: Option<&'a RawValue>,
    #[serde(borrow)]
    output: Option<&'a RawValue>,
    #[serde(borrow)]
    encrypted_content: Option<&'a RawValue>,
    #[serde(borrow)]
    status: Option<Cow<'a, str>>,
    #[serde(borrow)]
    caller: Option<Caller<'a>>,
}

#[derive(Deserialize)]
struct Caller<'a> {
    #[serde(borrow)]
    caller_id: Option<Cow<'a, str>>,
}

#[derive(Default)]
struct Links {
    calls: usize,
    outputs: usize,
    paired_at: Option<usize>,
}

// RawValue 借用请求正文，定位单个成员的边界，避免重写工具参数、未知字段或大数
fn cut(body: &[u8], value: &RawValue) -> Option<Range<usize>> {
    let raw = value.get();
    let start = (raw.as_ptr() as usize).checked_sub(body.as_ptr() as usize)?;
    let before = body
        .get(..start)?
        .trim_ascii_end()
        .strip_suffix(b":")?
        .trim_ascii_end()
        .strip_suffix(br#""id""#)?;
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

pub(super) fn inspect(body: &[u8], repair: bool) -> Option<Scan> {
    let doc: Document = serde_json::from_slice(body).ok()?;
    let mut scan = Scan::default();
    let Some(input) = doc.input.filter(|v| v.get().starts_with('[')) else {
        return Some(scan);
    };
    // 限制单次分配，超大或异常的条目集合交由宿主原样处理
    let raw: Vec<&RawValue> = serde_json::from_str(input.get()).ok()?;
    if raw.len() > 32_768 {
        return None;
    }
    let mut ids = HashSet::new();
    let mut referenced = HashSet::new();
    let mut links = HashMap::<Cow<str>, Links>::new();
    let mut candidates = Vec::new();
    for (index, raw_item) in raw.iter().enumerate() {
        let item: Item = serde_json::from_str(raw_item.get()).ok()?;
        let id = item
            .id
            .map(|raw| serde_json::from_str::<Cow<str>>(raw.get()))
            .transpose()
            .ok()?;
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
        let suspect = item.kind == "custom_tool_call"
            && id.as_deref().is_some_and(|id| id.starts_with("call_"));
        if item.call_id.is_empty() {
            scan.skipped += u64::from(suspect);
            continue;
        }
        let link = links.entry(item.call_id.clone()).or_default();
        match item.kind.as_ref() {
            "custom_tool_call_output" | "function_call_output" => {
                link.outputs += 1;
                if item.kind == "custom_tool_call_output"
                    && item.status.as_deref().is_none_or(|s| s == "completed")
                    && item.output.is_some_and(|v| v.get().starts_with(['"', '[']))
                {
                    link.paired_at = Some(index);
                }
            }
            _ => {
                link.calls += 1;
                if suspect {
                    candidates.push((index, item, id?));
                }
            }
        }
    }
    let mut cuts = Vec::new();
    for (index, item, id) in candidates {
        let link = &links[item.call_id.as_ref()];
        if id == item.call_id
            && id.len() > 5
            && id.len() <= 64
            && !id.chars().any(|c| c.is_whitespace() || c.is_control())
            && !referenced.contains(&id)
            && link.calls == 1
            && link.outputs == 1
            && link.paired_at.is_some_and(|n| n > index)
            && item.status.as_deref().is_none_or(|s| s == "completed")
            && item.encrypted_content.is_none()
            && item
                .name
                .and_then(|v| serde_json::from_str::<String>(v.get()).ok())
                .is_some_and(|s| !s.trim().is_empty())
            && item.input.is_some_and(|v| v.get().starts_with('"'))
            && let Some(range) = cut(body, item.id?)
        {
            scan.eligible += 1;
            if repair {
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
        for i in 0..=fields.len() {
            let mut row = fields.to_vec();
            row.insert(i, r#""id"  :  "call_1""#);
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
}
