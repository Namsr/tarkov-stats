//! Translate logical Caddy selectors only after the Caddyfile adapter runs.
//! This offline command does not read environment secrets or reload a proxy.
use serde_json::Value;
use std::io::{self, Read, Write};

const MAX_CONFIG: u64 = 8 * 1024 * 1024;
const LEGACY_NATIVE: &str = "web:3001";

fn rewrite(node: &mut Value, target: &str) -> usize {
    match node {
        Value::Object(object) => {
            let mut changed = 0;
            if object.get("handler").and_then(Value::as_str) == Some("reverse_proxy")
                && let Some(upstreams) = object.get_mut("upstreams").and_then(Value::as_array_mut)
            {
                for upstream in upstreams {
                    if upstream.get("dial").and_then(Value::as_str) == Some(LEGACY_NATIVE) {
                        upstream["dial"] = Value::String(target.to_owned());
                        changed += 1;
                    }
                }
            }
            changed
                + object
                    .values_mut()
                    .map(|value| rewrite(value, target))
                    .sum::<usize>()
        }
        Value::Array(values) => values.iter_mut().map(|value| rewrite(value, target)).sum(),
        _ => 0,
    }
}

fn transform(
    mut input: impl Read,
    mut output: impl Write,
    target: &str,
) -> Result<(), &'static str> {
    if !matches!(target, LEGACY_NATIVE | "rust-api:3001") {
        return Err("unsupported native upstream topology");
    }
    let mut buffer = Vec::new();
    input
        .by_ref()
        .take(MAX_CONFIG + 1)
        .read_to_end(&mut buffer)
        .map_err(|_| "could not read adapted Caddy configuration")?;
    if buffer.len() as u64 > MAX_CONFIG {
        return Err("adapted Caddy configuration exceeds the staging limit");
    }
    let mut json: Value =
        serde_json::from_slice(&buffer).map_err(|_| "invalid adapted Caddy JSON")?;
    let http = json
        .pointer_mut("/apps/http/servers")
        .and_then(Value::as_object_mut)
        .ok_or("adapted Caddy configuration has no HTTP servers")?;
    let changed = http
        .values_mut()
        .map(|server| rewrite(server, target))
        .sum::<usize>();
    if changed == 0 {
        return Err("adapted Caddy configuration has no selected native upstream");
    }
    serde_json::to_writer(&mut output, &json).map_err(|_| "could not write Caddy configuration")?;
    output
        .write_all(b"\n")
        .map_err(|_| "could not write Caddy configuration")
}

pub(crate) fn run() -> i32 {
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    let [topology] = args.as_slice() else {
        eprintln!("usage: tarkov-backend stage-caddy-native-upstream TARGET < adapted.json");
        return 2;
    };
    let Some(topology) = topology.to_str() else {
        return 2;
    };
    match transform(io::stdin().lock(), io::stdout().lock(), topology) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_dials_in_http_reverse_proxy_change_in_both_success_and_error_routes() {
        let baseline = json!({"apps":{"http":{"servers":{"fixture":{
            "routes":[{"handle":[
                {"handler":"reverse_proxy","upstreams":[{"dial":"web:3000"},{"dial":"web:3001"}]},
                {"handler":"reverse_proxy","upstreams":[{"dial":"profile-challenge:3119"}]},
                {"handler":"headers","request":{"set":{"A":["web:3001"]}}}
            ]}],"errors":{"routes":[{"handle":[{"handler":"reverse_proxy","upstreams":[{"dial":"web:3001"}]}]}]}
        }}}}});
        let mut output = Vec::new();
        transform(
            baseline.to_string().as_bytes(),
            &mut output,
            "rust-api:3001",
        )
        .unwrap();
        let data: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(
            data["apps"]["http"]["servers"]["fixture"]["routes"][0]["handle"][0]["upstreams"],
            json!([{"dial":"web:3000"},{"dial":"rust-api:3001"}])
        );
        assert_eq!(
            data["apps"]["http"]["servers"]["fixture"]["routes"][0]["handle"][1]["upstreams"][0]["dial"],
            "profile-challenge:3119"
        );
        assert_eq!(
            data["apps"]["http"]["servers"]["fixture"]["routes"][0]["handle"][2]["request"]["set"]
                ["A"][0],
            "web:3001"
        );
        assert_eq!(
            data["apps"]["http"]["servers"]["fixture"]["errors"]["routes"][0]["handle"][0]["upstreams"]
                [0]["dial"],
            "rust-api:3001"
        );
        let mut output = Vec::new();
        transform(baseline.to_string().as_bytes(), &mut output, "web:3001").unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&output).unwrap(), baseline);
    }

    #[test]
    fn errors_do_not_emit_partial_config() {
        for (input, target) in [
            ("garbage", "rust-api:3001"),
            ("{}", "rust-api:3001"),
            (
                r#"{"apps":{"http":{"servers":{"a":{"routes":[]}}}}}"#,
                "rust-api:3001",
            ),
            ("{}", "other:3001"),
        ] {
            let mut output = Vec::new();
            assert!(transform(input.as_bytes(), &mut output, target).is_err());
            assert!(output.is_empty());
        }
    }
}
