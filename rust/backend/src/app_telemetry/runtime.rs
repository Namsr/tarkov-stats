//! Private per-process diagnostics. No HTTP metrics route and no request identifiers.
use super::*;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Default)]
pub(super) struct Runtime {
    requests: AtomicU64,
    client_errors: AtomicU64,
    server_errors: AtomicU64,
    limited: AtomicU64,
    slow: AtomicU64,
    peak: AtomicU64,
    total_ms: AtomicU64,
}
impl Runtime {
    pub(super) fn observe(&self, status: StatusCode, ms: u64, occupied: u64) {
        self.requests.fetch_add(1, Relaxed);
        self.total_ms.fetch_add(ms, Relaxed);
        self.peak.fetch_max(occupied, Relaxed);
        if ms >= 1000 {
            self.slow.fetch_add(1, Relaxed);
        }
        if status.is_client_error() {
            self.client_errors.fetch_add(1, Relaxed);
        }
        if status.is_server_error() {
            self.server_errors.fetch_add(1, Relaxed);
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            self.limited.fetch_add(1, Relaxed);
        }
    }

    fn publish(&self, dir: &Path) -> std::io::Result<()> {
        use std::{fs, io::Write};
        let tmp = dir.join(format!(".app-runtime-{}.tmp", std::process::id()));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut out = opts.open(&tmp)?;
        let result = (|| -> std::io::Result<()> {
            let report = json!({"at":crate::now_ms()/1000,"requests":self.requests.swap(0,Relaxed),
                "errors_4xx":self.client_errors.swap(0,Relaxed),"errors_5xx":self.server_errors.swap(0,Relaxed),
                "limited":self.limited.swap(0,Relaxed),"slow":self.slow.swap(0,Relaxed),
                "peak_inflight":self.peak.swap(0,Relaxed),"total_ms":self.total_ms.swap(0,Relaxed)});
            out.write_all(report.to_string().as_bytes())?;
            drop(out);
            fs::rename(&tmp, dir.join("app-runtime.json"))
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

pub(super) fn monitored(a: App) -> Router {
    let runtime = Arc::new(Runtime::default());
    let admission = a.admission.clone();
    let dir = a.db.parent().unwrap().to_path_buf();
    let writer = runtime.clone();
    tokio::spawn(async move {
        loop {
            let path = dir.clone();
            let metrics = writer.clone();
            if !matches!(
                tokio::task::spawn_blocking(move || metrics.publish(&path)).await,
                Ok(Ok(()))
            ) {
                eprintln!("APP_TELEMETRY_METRICS_WRITE_FAILED");
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
    routes(a).layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let state = runtime.clone();
            let occupied = 32usize
                .saturating_sub(admission.available_permits())
                .saturating_add(1)
                .min(32);
            async move {
                let start = Instant::now();
                let response = next.run(request).await;
                state.observe(
                    response.status(),
                    start.elapsed().as_millis() as u64,
                    occupied as u64,
                );
                response
            }
        },
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_runtime_snapshot() {
        let path = std::env::temp_dir().join(format!(
            "app-metrics-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        std::fs::create_dir(&path).unwrap();
        let m = Runtime::default();
        m.observe(StatusCode::TOO_MANY_REQUESTS, 23, 2);
        m.observe(StatusCode::SERVICE_UNAVAILABLE, 1500, 32);
        m.publish(&path).unwrap();
        let file = path.join("app-runtime.json");
        let read =
            || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&file).unwrap()).unwrap();
        let x = read();
        assert_eq!(x["requests"], 2);
        assert_eq!(x["limited"], 1);
        assert_eq!(x["errors_4xx"], 1);
        assert_eq!(x["errors_5xx"], 1);
        assert_eq!(x["slow"], 1);
        assert_eq!(x["peak_inflight"], 32);
        m.publish(&path).unwrap();
        assert_eq!(read()["requests"], 0);
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(path).unwrap();
    }
}
