use super::*;
use gateway_plugin_sdk::call::observation::WebSocketResponse;

fn sample() -> Arc<Guard> {
    let g = Arc::new(Guard::new(RandomState::new(), Mode::Smart, Arc::default()));
    for (id, kind) in [
        ("api", Kind::Api),
        ("business", Kind::Business),
        ("plus", Kind::Plus),
    ] {
        g.lock().routes.insert(
            g.salt.hash_one(id),
            Route {
                label: id.into(),
                kind,
                ..Route::default()
            },
        );
    }
    g
}
fn history(g: &Guard, scope: u64, input: Value) -> History {
    let body = serde_json::to_vec(&json!({"input":input})).unwrap();
    crate::history::inspect_with_reason(&body, false, |_, _| 0, &g.salt, scope)
        .unwrap()
        .reasoning
}
fn observer(g: &Arc<Guard>, route: &str, h: History) -> Observer {
    Observer {
        guard: g.clone(),
        key: g.salt.hash_one(route),
        reported: Arc::default(),
        f: Arc::new(Flight {
            scope: 1,
            session: 2,
            label: "test".into(),
            history: h,
            serial: 1,
            preferred: None,
        }),
    }
}

#[test]
fn complete_outputs_warn_before_switch_and_deduplicate_sse_replays() {
    let g = sample();
    let mut o = observer(&g, "api", History::default());
    let mut rows = vec![];
    for i in 0..39 {
        let mut item = json!({"type":"reasoning","id":format!("rs_fixture_{i}"),"summary":[{"type":"summary_text","text":"private summary"}]});
        o.read(
            format!("data: {{\"type\":\"response.output_item.added\",\"item\":{item}}}\n\n")
                .as_bytes(),
        );
        if i >= 30 {
            item["encrypted_content"] = json!("secret payload");
        }
        o.read(
            format!("data: {{\"type\":\"response.output_item.done\",\"item\":{item}}}\n\n")
                .as_bytes(),
        );
        rows.push(item);
    }
    o.read(
        json!({"type":"response.completed","response":{"status":"completed","output":rows}})
            .to_string()
            .as_bytes(),
    );
    let view = g.view();
    let s = &view["sessions"][0];
    assert_eq!(s["items"], 39);
    assert_eq!(s["missing"], 30);
    assert_eq!(s["warning"], true);
    for secret in ["secret payload", "private summary", "rs_fixture"] {
        assert!(!view.to_string().contains(secret));
    }
    let h = history(&g, 1, json!(rows));
    let b = g.lock();
    assert_eq!(b.prefer(&h, 2), Some(o.key));
    assert!(
        b.check(&h, o.key, Kind::Api, AccountRelation::Same)
            .high
            .is_empty()
    );
    for kind in [Kind::Business, Kind::Plus] {
        let risk = b.check(&h, 99, kind, AccountRelation::Different);
        assert_eq!(risk.high.len(), 30);
        assert!(!risk.unsafe_edit);
        assert_eq!(risk.foreign, 39);
        let other = history(&g, 2, json!(rows));
        let unknown = b.check(&other, 99, kind, AccountRelation::Unknown);
        assert!(unknown.unsafe_edit);
        assert_eq!(unknown.unknown, 39);
    }
    assert_eq!(g.stats.view()["week"]["risk"]["received"], 39);
}

#[test]
fn rejection_is_specific_to_actual_target_client_and_ciphertext() {
    let g = sample();
    let rows = json!([{"type":"reasoning","id":"rs_sample","encrypted_content":"one"}]);
    let h = history(&g, 1, rows.clone());
    let source = g.salt.hash_one("api");
    g.lock().source(h.items[0], source);
    let mut o = observer(&g, "business", h.clone());
    let check = |h: &History, target| {
        g.lock()
            .check(h, target, Kind::Business, AccountRelation::Different)
    };
    assert!(check(&h, o.key).high.is_empty());
    let e=br#"{"type":"error","status":400,"error":{"code":"invalid_encrypted_content","message":"The encrypted content for item rs_sample could not be verified."}}"#;
    o.read(e);
    o.read(e);
    assert_eq!(g.stats.view()["totals"]["risk"]["invalid"], 1);
    let blocked = check(&h, o.key);
    assert_eq!(blocked.high.len(), 1);
    assert!(blocked.refused_business && !blocked.refused_plus);
    assert!(check(&h, g.salt.hash_one("plus")).high.is_empty());
    assert!(check(&history(&g, 2, rows.clone()), o.key).high.is_empty());
    let mut new = rows;
    new[0]["encrypted_content"] = json!("two");
    let new = history(&g, 1, new);
    g.lock().source(new.items[0], source);
    assert!(check(&new, o.key).high.is_empty());
    // 普通请求在目标账号成功后，同一账号的压缩仍可能失败。
    g.lock().sessions.get_mut(&2).unwrap().last_ok = Some(o.key);
    assert_eq!(g.lock().prefer(&h, 2), Some(source));
    assert_eq!(g.lock().prefer(&new, 2), None);
}

#[test]
fn unknown_or_ambiguous_errors_never_authorize_an_edit() {
    let g = sample();
    let h = history(
        &g,
        1,
        json!([{"type":"reasoning","id":"rs_first","encrypted_content":"opaque"}]),
    );
    for event in [
        json!({"type":"response.output_text.delta","delta":"invalid_encrypted_content rs_first"}),
        json!({"error":{"code":"bad_argument","input":"invalid_encrypted_content rs_first"}}),
        json!({"error":{"code":"invalid_encrypted_content","message":"rs_first or rs_second"}}),
        json!({"error":{"code":"invalid_encrypted_content","message":"other_rs_first"}}),
        json!({"error":{"code":"item_not_found","message":"Item with id 'rs_first' not found"}}),
    ] {
        observer(&g, "business", h.clone()).read(event.to_string().as_bytes());
        assert!(g.lock().failed.is_empty());
    }
}

#[test]
fn websocket_observer_requires_a_matching_request_attempt_and_account() {
    let g = sample();
    let h = history(
        &g,
        1,
        json!([{"type":"reasoning","id":"rs_a","summary":[]}]),
    );
    let o = observer(&g, "plus", h);
    g.lock().recent.push_back((
        g.salt.hash_one("request"),
        Delivery {
            flight: o.f.clone(),
            route: o.key,
            attempt: 2,
            blocked: false,
            reported: o.reported.clone(),
            started: Instant::now(),
        },
    ));
    let ws = |id: &str, account: &str, attempt: u32| {
        serde_json::from_value::<WebSocketResponse>(json!({
            "event_id":"x","request_id":id,"config_revision":1,"operation":"generate","protocol":"openai","provider":"openai","attempt_index":attempt,
            "sequence":1,"payload_included":true,"account_id":account,"event_type":"error"
        })).unwrap()
    };
    let error =
        br#"{"type":"error","status":404,"error":{"message":"Item with id 'rs_a' not found."}}"#;
    for bad in [
        ws("request", "plus", 1),
        ws("other", "plus", 2),
        ws("request", "business", 2),
    ] {
        g.upstream_error(&bad, error);
        assert!(g.lock().failed.is_empty());
    }
    g.upstream_error(&ws("request", "plus", 2), error);
    g.delivery("request").unwrap().0.read(error);
    assert_eq!(g.stats.view()["totals"]["risk"]["notFound"], 1);
    assert_eq!(g.lock().failed.len(), 1);
    assert_eq!(g.view()["sessions"][0]["refusedPlus"], true);
}

#[test]
fn oauth_to_api_is_allowed_and_ambiguous_source_does_not_trigger_repair() {
    let g = sample();
    let h = history(
        &g,
        1,
        json!([{"type":"reasoning","id":"rs_a","summary":[]}]),
    );
    let m = h.items[0];
    let mut b = g.lock();
    let api = g.salt.hash_one("api");
    b.source(m, g.salt.hash_one("business"));
    assert!(
        b.check(&h, api, Kind::Api, AccountRelation::Different)
            .high
            .is_empty()
    );
    b.source(m, api);
    assert_eq!(b.prefer(&h, 2), None);
    assert!(
        b.check(
            &h,
            g.salt.hash_one("plus"),
            Kind::Plus,
            AccountRelation::Different
        )
        .unsafe_edit
    );
    assert_eq!(
        Kind::parse("oauth", "self_serve_business_usage_based"),
        Kind::Business
    );
    assert_eq!(Kind::parse("oauth", "team"), Kind::Business);
    assert_eq!(Kind::parse("oauth", "plus"), Kind::Plus);
    assert_eq!(Kind::parse("api_key", "team"), Kind::Api);
}

#[test]
fn scheduler_respects_constraints_and_delegates_untracked_traffic() {
    let g = sample();
    let mut q:AccountScheduleRequest=serde_json::from_value(json!({
            "request_id":"fixture","attempt_index":1,"provider":"openai",
            "candidates":[{"account_id":"api","role":"ordinary","available":true,"session_bound":false,"weight":1,"in_flight":0,"maximum_concurrency":2}]
        })).unwrap();
    assert_eq!(g.schedule(&q), Decision::Delegate);
    let o = observer(&g, "api", History::default());
    let mut f = o.f;
    Arc::get_mut(&mut f).unwrap().preferred = Some(o.key);
    g.lock().live.insert(g.salt.hash_one(&q.request_id), f);
    assert_eq!(
        g.schedule(&q),
        Decision::Pick {
            account_id: "api".into()
        }
    );
    q.attempt_index = 2;
    assert_eq!(g.schedule(&q), Decision::Delegate);
    q.attempt_index = 1;
    q.candidates[0].available = false;
    assert_eq!(g.schedule(&q), Decision::Delegate);
    q.candidates[0].available = true;
    for role in [AccountScheduleRole::Pinned, AccountScheduleRole::FollowOnly] {
        q.candidates[0].role = role;
        assert_eq!(g.schedule(&q), Decision::Delegate);
    }
    assert_eq!(g.stats.view()["totals"]["risk"]["preferred"], 1);
}
