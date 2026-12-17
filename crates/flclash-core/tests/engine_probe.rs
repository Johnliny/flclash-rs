//! Temporary live probe used while pinning down the Concord RPC shapes.
//! Run with: cargo test -p flclash-core --test engine_probe -- --ignored --nocapture
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use flclash_core::core_process;
use flclash_core::paths::Paths;
use serde_json::{json, Value};

const FLCLASH_DIR: &str = "/home/chanlim/.local/share/com.follow.clash";
const PROFILE_ID: &str = "391641275637436416";

fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(n).collect();
        out.push_str("…<truncated>");
        out
    }
}

fn print_json(label: &str, value: &Value, max: usize) {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "<unserializable>".into());
    println!("### {label}: {}", trunc(&text, max));
}

async fn drain(method: &str, watch: &mut flclash_core::ipc::Watch, label: &str) {
    loop {
        match tokio::time::timeout(Duration::from_millis(400), watch.next()).await {
            Ok(Some(event)) => {
                println!("### {label} {method}: {}", trunc(&format!("{event:?}"), 1600));
            }
            Ok(None) => {
                println!("### {label} {method}: stream ended");
                break;
            }
            Err(_) => break,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn probe_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let mut paths = Paths::discover().with_data_dir(dir.path().to_path_buf());
    paths.socket_path = paths.data_dir.join("probe.sock");
    paths.ensure_dirs().unwrap();

    // Build a config from the real FlClash built config, rewriting provider
    // paths to a temp copy so nothing in ~/.local/share/com.follow.clash is
    // touched.
    let providers_src = format!("{FLCLASH_DIR}/profiles/providers/{PROFILE_ID}");
    let providers_dst = paths.home_dir.join("providers");
    copy_dir_all(std::path::Path::new(&providers_src), &providers_dst);

    let real_config = std::fs::read_to_string(format!("{FLCLASH_DIR}/config.yaml")).unwrap();
    let config = real_config
        .replace(&providers_src, providers_dst.to_str().unwrap())
        .replace("mixed-port: 7890", "mixed-port: 17890");
    let config_path = paths.config_path.clone();
    std::fs::write(&config_path, &config).unwrap();

    let core = core_process::spawn(&paths).await.expect("spawn core");
    println!("spawned pid={} socket={}", core.pid(), core.socket_path().display());
    let client = core.client();

    let hello = client
        .call(
            "core.hello",
            json!({ "protocol": { "min": 1, "max": 1 }, "client": { "name": "flclash", "version": "0.1.0" } }),
        )
        .await;
    if let Ok(v) = &hello {
        let short: serde_json::Map<String, Value> = v
            .as_object()
            .map(|m| m.iter().filter(|(k, _)| !matches!(k.as_str(), "methods")).map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        print_json("core.hello (no methods)", &Value::Object(short), 1200);
    } else {
        println!("### core.hello => {hello:?}");
    }
    let init = client
        .call("core.init", json!({ "home": paths.home_dir, "sdkInt": 34 }))
        .await;
    println!("### core.init => {init:?}");

    let mut watches = Vec::new();
    for (method, params) in [
        ("engine.state", json!({})),
        ("events.watch", json!({ "delays": true, "state": true })),
        ("traffic.watch", json!({ "intervalMs": 1000 })),
        ("proxy.watch", json!({})),
        ("connection.watch", json!({})),
        ("log.watch", json!({ "level": "debug" })),
        ("dns.watch", json!({})),
    ] {
        match client.open_watch(method, params).await {
            Ok(watch) => {
                print_json(&format!("watch {method} snapshot"), &watch.snapshot, 1500);
                watches.push((method, watch));
            }
            Err(err) => println!("### watch {method} FAILED: {err}"),
        }
    }

    for (method, params) in [
        ("proxy.states", json!({})),
        ("proxy.groups", json!({})),
        ("config.general", json!({})),
    ] {
        match client.snapshot(method, params).await {
            Ok(v) => print_json(&format!("snapshot {method}"), &v, 1200),
            Err(err) => println!("### snapshot {method} FAILED: {err}"),
        }
    }

    let validate = client
        .call("config.validate", json!({ "profile": { "path": config_path } }))
        .await;
    println!("### config.validate => {validate:?}");

    let apply = client
        .call(
            "config.apply",
            json!({ "profile": { "path": config_path }, "selection": {} }),
        )
        .await;
    println!("### config.apply => {apply:?}");

    let start = client.call("engine.start", json!({})).await;
    println!("### engine.start => {start:?}");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    for (method, watch) in watches.iter_mut() {
        drain(method, watch, "boot").await;
    }
    for (method, params) in [
        ("proxy.states", json!({})),
        ("proxy.groups", json!({})),
        ("config.general", json!({})),
    ] {
        match client.snapshot(method, params).await {
            Ok(v) => print_json(&format!("running {method}"), &v, 1800),
            Err(err) => println!("### running {method} FAILED: {err}"),
        }
    }

    // Pick a Selector group and a node to select.
    let groups = client.snapshot("proxy.groups", json!({})).await.unwrap_or(Value::Null);
    let mut group_name = String::new();
    let mut node_name = String::new();
    if let Some(items) = groups.get("groups").and_then(Value::as_array) {
        for g in items {
            let gtype = g.get("type").and_then(Value::as_str).unwrap_or("");
            let name = g.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let now = g.get("now").and_then(Value::as_str).unwrap_or("").to_string();
            let all: Vec<String> = g
                .get("all")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            if group_name.is_empty() && gtype == "Selector" && all.len() > 1 && all.iter().any(|n| *n != now) {
                group_name = name;
                node_name = all.iter().find(|n| **n != now).cloned().unwrap_or_default();
            }
        }
    }
    println!("probe select: group={group_name:?} node={node_name:?}");
    if !group_name.is_empty() && !node_name.is_empty() {
        let sel = client
            .call("proxy.select", json!({ "group": group_name, "proxy": node_name }))
            .await;
        println!("### proxy.select => {sel:?}");
        tokio::time::sleep(Duration::from_millis(700)).await;
        let groups2 = client.snapshot("proxy.groups", json!({})).await.unwrap_or(Value::Null);
        print_json("proxy.groups after select", &groups2, 1800);
        for (method, watch) in watches.iter_mut() {
            if matches!(*method, "events.watch" | "proxy.watch") {
                drain(method, watch, "select").await;
            }
        }
    }

    // delay.run on a few names.
    let all_names: Vec<String> = groups
        .get("nodes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|n| n.get("name").and_then(Value::as_str).map(str::to_string))
                .take(4)
                .collect()
        })
        .unwrap_or_default();
    println!("probe delay names: {all_names:?}");
    match client
        .open_watch(
            "delay.run",
            json!({ "proxies": all_names, "url": "http://www.gstatic.com/generate_204", "timeout": 3000 }),
        )
        .await
    {
        Ok(mut dw) => {
            print_json("delay.run snapshot", &dw.snapshot, 300);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match tokio::time::timeout(remaining, dw.next()).await {
                    Ok(Some(event)) => println!("### delay.run event: {}", trunc(&format!("{event:?}"), 700)),
                    Ok(None) => {
                        println!("### delay.run stream ended");
                        break;
                    }
                    Err(_) => {
                        println!("### delay.run timeout");
                        break;
                    }
                }
            }
            dw.cancel();
        }
        Err(err) => println!("### delay.run FAILED: {err}"),
    }

    // Outbound IP probe through rules.
    let probe = client
        .call(
            "probe.outboundIp",
            json!({ "proxy": "", "urls": ["https://www.cloudflare.com/cdn-cgi/trace", "https://api.ip.sb/geoip"], "timeout": 6000 }),
        )
        .await;
    println!("### probe.outboundIp => {}", trunc(&format!("{probe:?}"), 900));

    // Open a connection through the mixed port to trigger connection/log/dns events.
    match tokio::net::TcpStream::connect("127.0.0.1:17890").await {
        Ok(mut stream) => {
            use tokio::io::AsyncWriteExt;
            let _ = stream
                .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
                .await;
            tokio::time::sleep(Duration::from_millis(1000)).await;
            drop(stream);
        }
        Err(err) => println!("### mixed port 17890 connect failed: {err}"),
    }
    tokio::time::sleep(Duration::from_millis(800)).await;
    for (method, watch) in watches.iter_mut() {
        drain(method, watch, "traffic").await;
    }
    let conns = client.snapshot("proxy.states", json!({})).await;
    if let Ok(v) = &conns {
        print_json("proxy.states after traffic", v, 1200);
    }

    // geo.update
    let geo = client.call("geo.update", json!({ "type": "GEOSITE" })).await;
    println!("### geo.update => {geo:?}");
    let geo_bad = client.call("geo.update", json!({ "type": "bogus" })).await;
    println!("### geo.update bogus => {geo_bad:?}");

    let stop = client.call("engine.stop", json!({})).await;
    println!("### engine.stop => {stop:?}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    for (method, watch) in watches.iter_mut() {
        if *method == "engine.state" || *method == "events.watch" {
            drain(method, watch, "stop").await;
        }
    }
    let state = client.snapshot("engine.state", json!({})).await;
    println!("### engine.state after stop => {state:?}");

    core.terminate(core_process::DEFAULT_STOP_GRACE).await;
    println!("terminated; exit_now={:?}", core.exit_now());
}

fn copy_dir_all(src: &std::path::Path, dst: &std::path::Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let ty = entry.file_type().unwrap();
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), &to).unwrap();
        }
    }
}
