//! 宿主只接收汇总计数。去重缓存按进程随机化，既不落盘也不返回给管理页。
use crate::history::Scan;
use gateway_plugin_sdk::{
    call::host::{
        STATE_DELETE, STATE_GET, STATE_PUT, StateDeleteResult, StateGetResult, StatePutResult,
    },
    client::HostClient,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    hash::{BuildHasher, RandomState},
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CAPACITY: usize = 65_536;
const FLUSH_INTERVAL: Duration = Duration::from_secs(10);
const BUCKETS: [u64; 24] = [
    10,
    20,
    40,
    60,
    80,
    100,
    150,
    200,
    300,
    500,
    750,
    1_000,
    1_500,
    2_000,
    3_000,
    5_000,
    7_500,
    10_000,
    15_000,
    25_000,
    50_000,
    100_000,
    250_000,
    u64::MAX,
];

fn day(seconds: u64) -> u64 {
    (seconds + 8 * 3600) / 86_400
}

fn today() -> u64 {
    day(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs())
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Repairs {
    function: u64,
    custom: u64,
}

impl Repairs {
    fn empty(&self) -> bool {
        self.function == 0 && self.custom == 0
    }
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub(super) struct Risk {
    pub attempts: u64,
    pub compact: u64,
    pub warnings: u64,
    pub received: u64,
    pub missing: u64,
    pub not_found: u64,
    pub invalid: u64,
    pub preferred: u64,
    pub blocked: u64,
    pub omitted: u64,
}
impl Risk {
    fn empty(&self) -> bool {
        self == &Self::default()
    }
    fn add(&mut self, more: &Self) {
        self.attempts = self.attempts.saturating_add(more.attempts);
        self.compact = self.compact.saturating_add(more.compact);
        self.warnings = self.warnings.saturating_add(more.warnings);
        self.received = self.received.saturating_add(more.received);
        self.missing = self.missing.saturating_add(more.missing);
        self.not_found = self.not_found.saturating_add(more.not_found);
        self.invalid = self.invalid.saturating_add(more.invalid);
        self.preferred = self.preferred.saturating_add(more.preferred);
        self.blocked = self.blocked.saturating_add(more.blocked);
        self.omitted = self.omitted.saturating_add(more.omitted);
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Totals {
    #[serde(default, skip_serializing_if = "Risk::empty")]
    risk: Risk,
    checked: u64,
    affected: u64,
    eligible: u64,
    repaired: u64,
    // v0.2.0 只保存总数，回退前移除新增字段以兼容旧版的严格反序列化。
    #[serde(default, skip_serializing_if = "Repairs::empty")]
    by_tool: Repairs,
    repeated: u64,
    skipped: u64,
    unparsed: u64,
    elapsed_us: u64,
    max_us: u64,
    histogram: [u64; BUCKETS.len()],
}

impl Totals {
    fn add(&mut self, rhs: &Self) {
        self.risk.add(&rhs.risk);
        self.checked = self.checked.saturating_add(rhs.checked);
        self.affected = self.affected.saturating_add(rhs.affected);
        self.eligible = self.eligible.saturating_add(rhs.eligible);
        self.repaired = self.repaired.saturating_add(rhs.repaired);
        self.by_tool.function = self.by_tool.function.saturating_add(rhs.by_tool.function);
        self.by_tool.custom = self.by_tool.custom.saturating_add(rhs.by_tool.custom);
        self.repeated = self.repeated.saturating_add(rhs.repeated);
        self.skipped = self.skipped.saturating_add(rhs.skipped);
        self.unparsed = self.unparsed.saturating_add(rhs.unparsed);
        self.elapsed_us = self.elapsed_us.saturating_add(rhs.elapsed_us);
        self.max_us = self.max_us.max(rhs.max_us);
        for (count, more) in self.histogram.iter_mut().zip(rhs.histogram) {
            *count = count.saturating_add(more);
        }
    }

    fn latency(&mut self, us: u64) {
        self.elapsed_us = us;
        self.max_us = us;
        self.histogram[BUCKETS.partition_point(|&limit| limit < us)] = 1;
    }

    fn p95(&self) -> u64 {
        let mut target = self.checked - self.checked / 20;
        for (count, limit) in self.histogram.iter().zip(BUCKETS) {
            target = target.saturating_sub(*count);
            if target == 0 {
                return limit.min(self.max_us);
            }
        }
        self.max_us
    }

    fn view(&self) -> Value {
        json!({
            "risk":self.risk,"checked": self.checked, "affected": self.affected, "eligible": self.eligible,
            "repaired": self.repaired, "skipped": self.skipped, "unparsed": self.unparsed,
            "functionRepaired": self.by_tool.function, "customRepaired": self.by_tool.custom,
            "unclassified": self.repaired.saturating_sub(self.by_tool.function).saturating_sub(self.by_tool.custom),
            "firstSeen": self.repaired.saturating_sub(self.repeated), "repeated": self.repeated,
            "meanUs": self.elapsed_us.checked_div(self.checked).unwrap_or(0),
            "p95Us": self.p95(), "maxUs": self.max_us,
        })
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Aggregate {
    total: Totals,
    days: BTreeMap<u64, Totals>,
    // 随机批次号仅用于处理写成功但应答丢失的情形，与请求内容无关。
    batch: u64,
}

impl Aggregate {
    fn remove_risk(&mut self) {
        self.total.risk = Risk::default();
        for d in self.days.values_mut() {
            d.risk = Risk::default();
        }
    }
    fn remove_breakdown(&mut self) {
        self.remove_risk();
        self.total.by_tool = Repairs::default();
        for day in self.days.values_mut() {
            day.by_tool = Repairs::default();
        }
    }

    fn add(&mut self, other: &Self, now: u64) {
        self.total.add(&other.total);
        for (&d, counts) in &other.days {
            self.days.entry(d).or_default().add(counts);
        }
        self.prune(now);
    }
    fn prune(&mut self, now: u64) {
        self.days.retain(|&d, _| d <= now && now - d < 7);
    }
}

#[derive(Default)]
struct Recent {
    fifo: VecDeque<u64>,
    seen: HashSet<u64>,
}

impl Recent {
    fn repeated(&mut self, hash: u64) -> bool {
        if !self.seen.insert(hash) {
            return true;
        }
        if self.fifo.len() == CAPACITY
            && let Some(old) = self.fifo.pop_front()
        {
            self.seen.remove(&old);
        }
        self.fifo.push_back(hash);
        false
    }
}

#[derive(Default)]
struct Inner {
    recent: Recent,
    saved: Aggregate,
    in_flight: Aggregate,
    pending: Aggregate,
    last_attempt: Option<Instant>,
    ready: bool,
    rollback: Option<&'static str>,
}

impl Inner {
    fn record(&mut self, scan: Option<&Scan>, us: u64, now: u64) {
        let mut delta = Totals {
            checked: 1,
            ..Totals::default()
        };
        delta.latency(us);
        if let Some(scan) = scan {
            delta.affected = u64::from(scan.eligible + scan.skipped > 0);
            delta.eligible = scan.eligible;
            delta.skipped = scan.skipped;
            delta.repaired = scan.fingerprints.len() as u64;
            delta.by_tool.function = scan.function_repaired;
            delta.by_tool.custom = delta.repaired.saturating_sub(scan.function_repaired);
            for &hash in &scan.fingerprints {
                delta.repeated += u64::from(self.recent.repeated(hash));
            }
        } else {
            delta.unparsed = 1;
        }
        self.pending.total.add(&delta);
        self.pending.prune(now);
        self.pending.days.entry(now).or_default().add(&delta);
    }

    // 读取最新版本后才合并，失败或父请求被取消时保留整批；并发新增单独累积。
    fn prepare(&mut self, remote: Aggregate, now: u64) -> Option<Aggregate> {
        self.saved = remote;
        if self.saved.batch == self.in_flight.batch {
            self.in_flight = Aggregate::default();
        }
        self.in_flight.add(&std::mem::take(&mut self.pending), now);
        if self.in_flight.total.checked == 0 && self.in_flight.total.risk.empty() {
            self.ready = true;
            return None;
        }
        let mut next = self.saved.clone();
        next.add(&self.in_flight, now);
        next.batch = RandomState::new().hash_one(()) & (i64::MAX as u64);
        next.batch = next.batch.max(1);
        self.in_flight.batch = next.batch;
        Some(next)
    }

    fn view(&self, now: u64) -> Value {
        let mut all = self.saved.clone();
        all.add(&self.in_flight, now);
        all.add(&self.pending, now);
        let mut week = Totals::default();
        let days: Vec<_> = (now.saturating_sub(6)..=now)
            .map(|d| {
                let daily = all.days.get(&d).cloned().unwrap_or_default();
                week.add(&daily);
                json!({"day":d, "totals":daily.view()})
            })
            .collect();
        json!({"totals":all.total.view(), "week":week.view(), "days":days,
            "riskPending":!self.pending.total.risk.empty() || !self.in_flight.total.risk.empty(),"storageReady":self.ready, "rollbackReady":self.rollback.is_some(), "rollbackVersion":self.rollback,
            "pending":self.pending.total.checked.saturating_add(self.in_flight.total.checked)})
    }
}

#[derive(Default)]
pub(super) struct Stats {
    inner: Mutex<Inner>,
    writing: tokio::sync::Mutex<()>,
}

impl Stats {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn record(&self, scan: Option<&Scan>, elapsed: Duration) {
        self.lock()
            .record(scan, elapsed.as_micros() as u64, today());
    }

    pub fn risk(&self, delta: Risk) {
        let now = today();
        let mut state = self.lock();
        state.pending.total.risk.add(&delta);
        state.pending.prune(now);
        state.pending.days.entry(now).or_default().risk.add(&delta);
    }
    pub fn view(&self) -> Value {
        self.lock().view(today())
    }

    pub async fn checkpoint(&self, host: &HostClient, force: bool) {
        let Ok(_permit) = self.writing.try_lock() else {
            return;
        };
        {
            let mut state = self.lock();
            if state.rollback.is_some() {
                return;
            }
            if !force
                && state
                    .last_attempt
                    .is_some_and(|t| t.elapsed() < FLUSH_INTERVAL)
            {
                return;
            }
            state.last_attempt = Some(Instant::now());
            state.ready = false;
        }
        // 宿主回调必须依附当前调用；统计异常不能阻断或重发业务请求。
        let budget = Duration::from_millis(if force { 500 } else { 25 });
        let _ = tokio::time::timeout(budget, self.save(host, None)).await;
    }

    async fn load(host: &HostClient) -> Option<StateGetResult> {
        let reply = host
            .call(
                STATE_GET,
                json!({"namespace":"statistics","key":"summary"}),
                vec![],
            )
            .await
            .ok()?;
        serde_json::from_value(reply.result).ok()
    }

    // v0.1.0 未声明私有状态。仅在管理员显式确认后清除这一条记录，
    // 并在本进程余下生命周期禁写，避免回退前有流量重新创建记录。
    pub async fn prepare_rollback(&self, host: &HostClient, target: &'static str) -> Option<()> {
        let _permit = self.writing.lock().await;
        if let Some(previous) = self.lock().rollback {
            return (previous == target).then_some(());
        }
        if matches!(target, "0.2.0" | "0.2.1") {
            self.save(host, Some(target)).await?;
            self.lock().rollback = Some(target);
            return Some(());
        }
        if target != "0.1.0" {
            return None;
        }
        if let Some(record) = Self::load(host).await?.record {
            if record.schema_version != 1 {
                return None;
            }
            let params =
                json!({"namespace":"statistics","key":"summary","expected_version":record.version});
            let reply = host.call(STATE_DELETE, params, vec![]).await.ok()?;
            let result: StateDeleteResult = serde_json::from_value(reply.result).ok()?;
            if !result.deleted {
                return None;
            }
        }
        *self.lock() = Inner {
            rollback: Some(target),
            ..Inner::default()
        };
        Some(())
    }

    async fn save(&self, host: &HostClient, legacy: Option<&str>) -> Option<()> {
        let response = Self::load(host).await?;
        let (remote, version) = match response.record {
            Some(r) if r.schema_version == 1 => {
                (serde_json::from_value(r.value).ok()?, Some(r.version))
            }
            Some(_) => return None,
            None => (Aggregate::default(), None),
        };
        let mut next = {
            let mut state = self.lock();
            match state.prepare(remote, today()) {
                Some(next) => next,
                None if legacy.is_some() && version.is_some() => state.saved.clone(),
                None => return Some(()),
            }
        };
        if legacy == Some("0.2.0") {
            next.remove_breakdown();
        } else if legacy.is_some() {
            next.remove_risk();
        }
        let params = json!({"namespace":"statistics","key":"summary","expected_version":version,"value":next});
        let reply = host.call(STATE_PUT, params, vec![]).await.ok()?;
        let _: StatePutResult = serde_json::from_value(reply.result).ok()?;
        let mut state = self.lock();
        state.saved = next;
        state.in_flight = Aggregate::default();
        state.ready = true;
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_mixed_counts_and_export_for_previous_version() {
        let mut old = Inner::default();
        old.record(
            Some(&Scan {
                eligible: 1,
                fingerprints: vec![1],
                ..Scan::default()
            }),
            45,
            10,
        );
        let mut legacy = old.pending;
        legacy.remove_breakdown();
        let original = serde_json::to_value(&legacy).unwrap();
        assert!(!original.to_string().contains("byTool"));
        let mut s = Inner::default();
        s.record(
            Some(&Scan {
                eligible: 3,
                function_repaired: 2,
                fingerprints: vec![2, 3, 4],
                ..Scan::default()
            }),
            34,
            11,
        );
        let mut combined = s
            .prepare(serde_json::from_value(original).unwrap(), 11)
            .unwrap();
        let stored = serde_json::to_value(&combined).unwrap();
        let restored = Inner {
            saved: serde_json::from_value(stored).unwrap(),
            ..Inner::default()
        };
        let v = restored.view(11);
        for k in ["totals", "week"] {
            assert_eq!(v[k]["repaired"], 4);
            assert_eq!(v[k]["functionRepaired"], 2);
            assert_eq!(v[k]["customRepaired"], 1);
            assert_eq!(v[k]["unclassified"], 1);
        }
        assert_eq!(v["days"][6]["totals"]["functionRepaired"], 2);
        combined.remove_breakdown();
        let exported = serde_json::to_value(&combined).unwrap();
        assert!(!exported.to_string().contains("byTool"));
        assert_eq!(exported["total"]["repaired"], 4);
        assert_eq!(exported["days"]["11"]["repaired"], 3);
    }

    #[test]
    fn repeat_cache_is_bounded_and_not_serialized() {
        let mut s = Inner::default();
        let scan = Scan {
            eligible: 2,
            fingerprints: vec![987654321, 123456789],
            ..Scan::default()
        };
        for _ in 0..2 {
            s.record(Some(&scan), 77, 12);
        }
        let v = s.view(12);
        assert_eq!(v["totals"]["firstSeen"], 2);
        assert_eq!(v["totals"]["repeated"], 2);
        let serialized = serde_json::to_string(&s.pending).unwrap();
        assert!(!serialized.contains("987654321"));
        assert_eq!(s.recent.seen.len(), 2);
        for i in 0..CAPACITY {
            assert!(!s.recent.repeated(i as u64));
        }
        assert!(!s.recent.repeated(987654321));
        assert_eq!(s.recent.fifo.len(), CAPACITY);
    }

    #[test]
    fn week_rollover_and_weighted_percentile() {
        assert_eq!(day(16 * 3600 - 1), 0);
        assert_eq!(day(16 * 3600), 1);
        let mut s = Inner::default();
        for _ in 0..19 {
            s.record(None, 50, 10);
        }
        s.record(None, 152_000, 16);
        let v = s.view(16);
        assert_eq!(v["week"]["p95Us"], 60);
        assert_eq!(v["days"][6]["totals"]["checked"], 1);
        assert_eq!(s.view(17)["week"]["checked"], 1);
        assert_eq!(s.view(23)["week"]["checked"], 0);
        assert_eq!(s.view(23)["totals"]["unparsed"], 20);
    }

    #[test]
    fn lost_ack_and_pending_records_are_not_counted_twice() {
        let mut s = Inner::default();
        s.record(None, 150, 10);
        let first = s.prepare(Aggregate::default(), 10).unwrap();
        s.record(None, 100, 10);
        assert_eq!(s.view(10)["totals"]["checked"], 2);
        let second = s.prepare(first.clone(), 10).unwrap();
        assert_eq!(second.total.checked, 2);
        let retry = s.prepare(first, 10).unwrap();
        assert_eq!(retry.total.checked, 2);
        assert!(s.prepare(retry, 10).is_none());
        assert_eq!(s.view(10)["pending"], 0);
        assert_eq!(s.view(10)["totals"]["checked"], 2);
    }

    #[test]
    fn delayed_risk_only_batch_survives_retry_restart_and_rollback() {
        let mut state = Inner::default();
        state.record(
            Some(&Scan {
                eligible: 1,
                function_repaired: 1,
                fingerprints: vec![1],
                ..Scan::default()
            }),
            12,
            10,
        );
        let first = state.prepare(Aggregate::default(), 10).unwrap();
        let delta = Risk {
            attempts: 1,
            invalid: 1,
            ..Risk::default()
        };
        state.pending.total.risk.add(&delta);
        state.pending.days.entry(10).or_default().risk.add(&delta);
        let next = state.prepare(first, 10).unwrap();
        assert!(state.prepare(next.clone(), 10).is_none());
        let mut restored: Aggregate =
            serde_json::from_slice(&serde_json::to_vec(&next).unwrap()).unwrap();
        assert_eq!(state.view(10)["week"]["risk"]["invalid"], 1);
        assert_eq!(restored.total.risk.attempts, 1);
        restored.remove_risk();
        let saved = serde_json::to_value(&restored).unwrap();
        assert!(!saved.to_string().contains("risk"));
        assert_eq!(saved["total"]["byTool"]["function"], 1);
        assert_eq!(saved["days"]["10"]["byTool"]["function"], 1);
        restored.remove_breakdown();
        assert!(!serde_json::to_string(&restored).unwrap().contains("byTool"));
        assert_eq!(restored.total.repaired, 1);
    }
}
