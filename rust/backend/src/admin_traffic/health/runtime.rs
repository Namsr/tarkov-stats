use crate::now_ms;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const RETENTION: usize = 120;
pub(super) struct Runtime(Mutex<VecDeque<Value>>);
fn round(n: f64) -> f64 {
    (n * 100.0).round() / 100.0
}
#[cfg(target_os = "linux")]
fn process_cpu_ms() -> Option<f64> {
    let mut stamp = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: this is a valid, writable timespec. Linux writes it synchronously
    // and does not retain its address.
    let result = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut stamp) };
    (result == 0).then(|| stamp.tv_sec as f64 * 1_000.0 + stamp.tv_nsec as f64 / 1_000_000.0)
}
#[cfg(not(target_os = "linux"))]
fn process_cpu_ms() -> Option<f64> {
    None
}
fn proc_read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}
fn memory() -> Option<u64> {
    let status = proc_read("/proc/self/status");
    let value = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?;
    let mut fields = value.split_ascii_whitespace();
    let kb = fields.next()?.parse::<u64>().ok()?;
    (fields.next()? == "kB").then(|| kb.saturating_mul(1024))
}
fn pressure(input: &str) -> Value {
    let mut result = serde_json::Map::new();
    for line in input.lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some(kind @ ("some" | "full")) = fields.next() else {
            continue;
        };
        let tokens = fields
            .filter_map(|field| field.split_once('='))
            .collect::<Vec<_>>();
        let find = |name| {
            tokens
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, value)| *value)
        };
        let average = find("avg10")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0);
        let total = find("total").and_then(|v| v.parse::<u64>().ok());
        if let (Some(average), Some(total)) = (average, total) {
            result.insert(kind.into(), json!({"avg10Percent":average,"totalUs":total}));
        }
    }
    if result.is_empty() {
        Value::Null
    } else {
        Value::Object(result)
    }
}
fn swap(input: &str) -> Option<(u64, u64)> {
    let mut counters = (None, None);
    for line in input.lines() {
        let mut fields = line.split_ascii_whitespace();
        let key = fields.next();
        let parse = || fields.clone().next().and_then(|s| s.parse::<u64>().ok());
        match key {
            Some("pswpin") => counters.0 = parse(),
            Some("pswpout") => counters.1 = parse(),
            _ => {}
        }
    }
    Some((counters.0?, counters.1?))
}
struct CounterSample {
    memory: Option<u64>,
    pressure: Value,
    swap: Option<(u64, u64)>,
    stamp: Instant,
    at: i64,
}
impl CounterSample {
    fn fetch() -> Self {
        let pressure = json!({"cpu":pressure(&proc_read("/proc/pressure/cpu")),"io":pressure(&proc_read("/proc/pressure/io")),
            "memory":pressure(&proc_read("/proc/pressure/memory"))});
        Self {
            memory: memory(),
            pressure,
            swap: swap(&proc_read("/proc/vmstat")),
            stamp: Instant::now(),
            at: now_ms(),
        }
    }
}
impl Runtime {
    pub fn start() -> Arc<Self> {
        let state = Arc::new(Self(Mutex::new(VecDeque::new())));
        let weak = Arc::downgrade(&state);
        #[cfg(debug_assertions)]
        let interval = std::env::var("RUST_TEST_HEALTH_SAMPLE_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|n| (30..=2_000).contains(n))
            .unwrap_or(60_000);
        #[cfg(not(debug_assertions))]
        let interval = 60_000;
        tokio::spawn(async move {
            let mut last_time = Instant::now();
            let mut last_cpu = process_cpu_ms();
            let mut last_host = None::<CounterSample>;
            loop {
                tokio::time::sleep(Duration::from_millis(interval)).await;
                let Some(state) = weak.upgrade() else {
                    break;
                };
                let time = Instant::now();
                let cpu = process_cpu_ms();
                let window = time.duration_since(last_time).as_secs_f64() * 1000.0;
                let cpu_delta = cpu
                    .zip(last_cpu)
                    .map(|(new, old)| new - old)
                    .filter(|v| *v >= 0.0);
                last_time = time;
                last_cpu = cpu;
                let Ok(host) = tokio::task::spawn_blocking(CounterSample::fetch).await else {
                    continue;
                };
                if host.memory.is_none()
                    && cpu.is_none()
                    && host.swap.is_none()
                    && ["cpu", "io", "memory"]
                        .iter()
                        .all(|key| host.pressure[key].is_null())
                {
                    continue;
                }
                let swap=host.swap.map(|(incoming,outgoing)|{
                    let previous=last_host.as_ref();
                    let prev_values=previous.and_then(|sample|sample.swap);
                    json!({"inPages":incoming,"outPages":outgoing,
                        "windowMs":previous.map(|v|round(host.stamp.duration_since(v.stamp).as_secs_f64()*1000.0)),
                        "inPagesDelta":prev_values.and_then(|(old,_)|incoming.checked_sub(old)),
                        "outPagesDelta":prev_values.and_then(|(_,old)|outgoing.checked_sub(old))})
                });
                let value = json!({"event":"runtime_health_v1","runtimeEngine":"tokio","at":host.at,"pid":std::process::id(),
                    "windowMs":round(window),"eventLoop":{"p99Ms":null,"maxMs":null,"utilization":null},
                    "cpuMs":cpu_delta.map(round),"cpuPercent":cpu_delta.map(|cpu|round(cpu/window*100.0)),
                    "memory":{"rss":host.memory},"host":{"at":host.at,"pressure":host.pressure,"swap":swap}});
                last_host = Some(host);
                let mut samples = state
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if samples.len() == RETENTION {
                    samples.pop_front();
                }
                samples.push_back(value);
            }
        });
        state
    }
    pub fn report(&self, from: i64, to: i64) -> Value {
        let history = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let samples = history
            .iter()
            .filter(|sample| {
                sample["at"]
                    .as_i64()
                    .is_some_and(|at| (from..=to).contains(&at))
            })
            .collect::<Vec<_>>();
        json!({"available":!samples.is_empty(),"retentionSamples":RETENTION,"sampleCount":samples.len(),
            "latest":samples.last(),"samples":samples})
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_parse_rejects_bad_rows_and_keeps_counters() {
        assert_eq!(
            pressure("some avg10=9.10 avg60=2 avg300=0 total=42\nfull avg10=NaN total=5"),
            json!({"some":{"avg10Percent":9.1,"totalUs":42}})
        );
        assert_eq!(pressure("noise total=30"), Value::Null);
        assert_eq!(swap("pswpout 30\nreadahead 33\npswpin 14"), Some((14, 30)));
        assert_eq!(swap("pswpout -12\npswpin 14"), None);
    }
}
