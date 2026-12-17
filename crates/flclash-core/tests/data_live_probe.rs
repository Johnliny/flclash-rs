//! Live probe for the Concord RPC shapes the profile pipeline depends on:
//! `config.validate`, `config.decrypt`, `convert.subscription` — including
//! whether absolute paths outside the core's home directory are accepted.
//!
//! Run with: cargo test -p flclash-core --test data_live_probe -- --ignored --nocapture
#![allow(clippy::unwrap_used, clippy::expect_used)]

use flclash_core::core_process;
use flclash_core::paths::Paths;
use serde_json::{json, Value};

/// Armored AGE file encrypting the YAML below to [`AGE_SECRET`].
/// Generated once with the `age` crate; safe to keep in the repository.
const AGE_SECRET: &str = "AGE-SECRET-KEY-1TC70DZLCV9KGV0LFNQ3SH60DANQ6UJTRYWWFRM27FAF5F50M9KHQTPPCV0";
const AGE_ARMOR: &str = "\
-----BEGIN AGE ENCRYPTED FILE-----
YWdlLWVuY3J5cHRpb24ub3JnL3YxCi0+IFgyNTUxOSB0QWhuVVVaMldzYWFSdkpJ
MFBjbk1MRjR2NXl1Umc0UU9GYTFQYmxxOEg0Ci9jSzlwdXpxM3hEOGllOW9kaDlp
NE5seW5UQ3FtSkNTeVBDdXdVODhWVEEKLT4gJi1ncmVhc2UgW2FmIFwlTlUiSj4g
KVgnJS4mRwp4OEo0dGdwdGhMMW5uZHdUWjR1TUFkTXo2V3p2SFlxSUhMSU5aeW1B
bkFZZXRUZ0oyUXRoQTA1OE15T2NPR1hLCnh6THZBdFlBWHV5ZEJCZkg1S1JXb0dC
elRXMkJ1NlhTMVgxdTRJbEZTVGNjOXVoVlBFUHM0QXdQeTN2ZmlzbWcKCi0tLSB5
bVZSRlZnTXhpanBNNk44K2MwdysrTGhlaDVJalZnN255cU5NLzB0a1RrCvmSyaON
obsWhN9kDfTROIh1DhapAINig/jgX9o9pxn0DO/EZt9wJqs18ejN/JlP1ow2x3MS
IzKRB4pWs2Ixfh1/HhnBxUqFzoUd8ytfkDtgYfKpQByStTbXsbKVjSWRZUeB1aNz
o6rXeObR91VkRz82Fa8BrVUgsi7dl+aBbUI8Hm72pzxL
-----END AGE ENCRYPTED FILE-----
";

fn show(label: &str, result: &Result<Value, flclash_core::CoreError>) {
    match result {
        Ok(value) => {
            let text = serde_json::to_string(value).unwrap_or_default();
            let mut short: String = text.chars().take(700).collect();
            if text.chars().count() > 700 {
                short.push_str("…");
            }
            println!("### {label} => OK {short}");
        }
        Err(err) => println!("### {label} => ERR {err:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn probe_profile_rpcs() {
    let dir = tempfile::tempdir().unwrap();
    let mut paths = Paths::discover().with_data_dir(dir.path().to_path_buf());
    paths.socket_path = paths.data_dir.join("probe.sock");
    std::fs::create_dir_all(&paths.profiles_dir).unwrap();
    std::fs::create_dir_all(&paths.home_dir).unwrap();
    std::fs::create_dir_all(&paths.home_dir.join("temp")).unwrap();

    let outside = tempfile::tempdir().unwrap();

    let valid = paths.profiles_dir.join("1.yaml");
    std::fs::write(&valid, "mixed-port: 7890\nproxies: []\n").unwrap();
    let missing = paths.profiles_dir.join("999.yaml");
    let home_file = paths.home_dir.join("in-home.yaml");
    std::fs::write(&home_file, "mixed-port: 7890\nproxies: []\n").unwrap();
    let outside_valid = outside.path().join("outside.yaml");
    std::fs::write(&outside_valid, "mixed-port: 7890\nproxies: []\n").unwrap();
    let invalid_syntax = paths.profiles_dir.join("2.yaml");
    std::fs::write(&invalid_syntax, "proxies:\n  - {name: bad, type: ss\n").unwrap();
    let invalid_semantic = paths.profiles_dir.join("3.yaml");
    std::fs::write(
        &invalid_semantic,
        "proxies: []\nrules:\n  - 'NOT-A-RULE,foo'\n",
    )
    .unwrap();
    let share = paths.profiles_dir.join("share.txt");
    std::fs::write(
        &share,
        "ss://YWVzLTEyOC1nY206cGFzcw@1.2.3.4:443#hk\nvless://11111111-2222-3333-4444-555555555555@5.6.7.8:443?security=tls#us\n",
    )
    .unwrap();
    let age_file = paths.profiles_dir.join("4.age");
    std::fs::write(&age_file, AGE_ARMOR).unwrap();

    let core = core_process::spawn(&paths).await.expect("spawn core");
    let client = core.client();

    let hello = client
        .call(
            "core.hello",
            json!({ "protocol": { "min": 1, "max": 1 }, "client": { "name": "flclash", "version": "0.1.0" } }),
        )
        .await;
    println!(
        "### core.hello => {}",
        if hello.is_ok() { "OK" } else { "ERR" }
    );
    let init = client
        .call("core.init", json!({ "home": paths.home_dir, "sdkInt": 34 }))
        .await;
    show("core.init", &init);

    // 1. Validate inside home, inside profiles dir (outside home), and in /tmp.
    let r = client
        .call("config.validate", json!({ "profile": { "path": home_file } }))
        .await;
    show("config.validate home-file (abs, in home)", &r);
    let r = client
        .call("config.validate", json!({ "profile": { "path": valid } }))
        .await;
    show("config.validate profiles-file (abs, outside home)", &r);
    let r = client
        .call("config.validate", json!({ "profile": { "path": outside_valid } }))
        .await;
    show("config.validate /tmp-file (abs, outside home)", &r);
    let r = client
        .call("config.validate", json!({ "profile": { "path": missing } }))
        .await;
    show("config.validate missing-file", &r);
    let r = client
        .call("config.validate", json!({ "profile": { "path": invalid_syntax } }))
        .await;
    show("config.validate invalid-syntax", &r);
    let r = client
        .call("config.validate", json!({ "profile": { "path": invalid_semantic } }))
        .await;
    show("config.validate invalid-semantic", &r);

    // 2. Share-link conversion.
    let r = client
        .call("convert.subscription", json!({ "profile": { "path": share } }))
        .await;
    show("convert.subscription share-links (abs, outside home)", &r);
    let r = client
        .call("convert.subscription", json!({ "profile": { "path": valid } }))
        .await;
    show("convert.subscription non-link yaml", &r);
    let r = client
        .call("convert.subscription", json!({ "profile": { "path": missing } }))
        .await;
    show("convert.subscription missing-file", &r);

    // 3. AGE decryption: explicit inline output, omitted output, wrong key,
    //    and non-armored input.
    let r = client
        .call(
            "config.decrypt",
            json!({ "profile": { "path": age_file }, "key": AGE_SECRET, "output": { "inline": true } }),
        )
        .await;
    show("config.decrypt age (inline output)", &r);
    let r = client
        .call(
            "config.decrypt",
            json!({ "profile": { "path": age_file }, "key": AGE_SECRET }),
        )
        .await;
    show("config.decrypt age (output omitted)", &r);
    let r = client
        .call(
            "config.decrypt",
            json!({ "profile": { "path": age_file }, "key": "AGE-SECRET-KEY-1WRONGWRONGWRONGWRONGWRONGWRONGWRONGWRONGWRONGWRONGWRONG" }),
        )
        .await;
    show("config.decrypt age wrong key", &r);
    let r = client
        .call(
            "config.decrypt",
            json!({ "profile": { "path": valid }, "key": AGE_SECRET }),
        )
        .await;
    show("config.decrypt non-armored yaml", &r);
    let r = client
        .call(
            "config.decrypt",
            json!({ "profile": { "path": age_file }, "key": "" }),
        )
        .await;
    show("config.decrypt age empty key", &r);

    // 4. AGE-encrypted config validate, as prepare_profile_file would do.
    let r = client
        .call("config.validate", json!({ "profile": { "path": age_file } }))
        .await;
    show("config.validate age-file directly", &r);

    core.terminate(core_process::DEFAULT_STOP_GRACE).await;
    println!("terminated; exit_now={:?}", core.exit_now());
}

/// End-to-end: import the real FlClash data (read-only), build the merged
/// config with `ConfigBuilder`, then validate + apply it on the live core.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn probe_import_build_apply_live() {
    use flclash_core::import::import_from_flclash;
    use flclash_core::profile::{ConfigBuilder, write_config};
    use flclash_core::store::Store;

    let dir = tempfile::tempdir().unwrap();
    let mut paths = Paths::discover().with_data_dir(dir.path().to_path_buf());
    paths.socket_path = paths.data_dir.join("probe.sock");
    paths.ensure_dirs().unwrap();
    paths.flclash_data_dir = Some(std::path::PathBuf::from(
        "/home/chanlim/.local/share/com.follow.clash",
    ));

    let store = Store::open(&paths.database_path).unwrap();
    let report = import_from_flclash(&paths, &store).unwrap();
    println!("### import report => {report:?}");
    let profiles = store.list_profiles().unwrap();
    let settings = store.load_settings().unwrap();
    println!(
        "### profiles={} settings: mixed_port={} tun_enable={} dns_override={} mode={:?} current={:?}",
        profiles.len(),
        settings.mixed_port,
        settings.tun_enable,
        settings.dns_override,
        settings.mode,
        settings.current_profile_id
    );
    let profile = &profiles[0];
    let yaml = std::fs::read_to_string(paths.profile_file(profile.id)).unwrap();
    let built = ConfigBuilder::build(&settings, &yaml).unwrap();
    write_config(&paths, &built).unwrap();
    // Show provider paths in the built config.
    if let Ok(mut doc) = serde_yaml::from_str::<serde_json::Value>(&built) {
        if let Some(rp) = doc.get_mut("rule-providers").and_then(|v| v.as_object_mut()) {
            let mut sample = Vec::new();
            for (name, prov) in rp.iter().take(2) {
                sample.push(format!(
                    "{name}: {}",
                    prov.get("path").and_then(|p| p.as_str()).unwrap_or("?")
                ));
            }
            println!("### built rule-provider paths (sample): {sample:?}");
        }
    }

    let core = core_process::spawn(&paths).await.expect("spawn core");
    let client = core.client();
    let _ = client
        .call(
            "core.hello",
            json!({ "protocol": { "min": 1, "max": 1 }, "client": { "name": "flclash", "version": "0.1.0" } }),
        )
        .await;
    show(
        "core.init",
        &client
            .call("core.init", json!({ "home": paths.home_dir, "sdkInt": 34 }))
            .await,
    );

    let r = client
        .call("config.validate", json!({ "profile": { "path": paths.config_path } }))
        .await;
    show("config.validate built config", &r);
    let r = client
        .call(
            "config.apply",
            json!({ "profile": { "path": paths.config_path }, "selection": profile.selected_map }),
        )
        .await;
    show("config.apply built config", &r);
    let r = client.snapshot("config.general", json!({})).await;
    show("config.general after apply", &r);
    let r = client.snapshot("proxy.groups", json!({})).await;
    show("proxy.groups after apply", &r);

    core.terminate(core_process::DEFAULT_STOP_GRACE).await;
    println!("terminated; exit_now={:?}", core.exit_now());
}

/// Diagnose why `RULE-SET,applications` is "not found": relative provider
/// paths, absolute cache paths, and cache layout.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn probe_rule_provider_paths() {
    let dir = tempfile::tempdir().unwrap();
    let mut paths = Paths::discover().with_data_dir(dir.path().to_path_buf());
    paths.socket_path = paths.data_dir.join("probe.sock");
    paths.ensure_dirs().unwrap();

    let real_cache = std::path::Path::new(
        "/home/chanlim/.local/share/com.follow.clash/profiles/providers/391641275637436416/rules",
    );
    let real_apps = real_cache.join("b951001951c8a8176aa3d1df542c3596");
    std::fs::create_dir_all(paths.home_dir.join("ruleset")).unwrap();
    std::fs::copy(&real_apps, paths.home_dir.join("ruleset/applications.yaml")).unwrap();

    let base = |providers: &str| {
        format!(
            "mixed-port: 17891\nproxies: []\nrules:\n  - RULE-SET,applications,DIRECT\nrule-providers:\n{providers}"
        )
    };
    let cases = [
        (
            "relative ./ruleset (file exists in home)",
            base("  applications: {type: file, behavior: classical, path: ./ruleset/applications.yaml}\n"),
        ),
        (
            "relative ./ruleset (missing file)",
            base("  applications: {type: file, behavior: classical, path: ./ruleset/missing.yaml}\n"),
        ),
        (
            "absolute FlClash cache path",
            base(&format!(
                "  applications: {{type: file, behavior: classical, path: {}}}\n",
                real_apps.display()
            )),
        ),
        (
            "type http + relative path",
            base("  applications: {type: http, behavior: classical, url: 'https://rule.dy.moeazusa.app/rules/applications.txt', path: ./ruleset/applications.yaml, interval: 86400}\n"),
        ),
    ];

    let core = core_process::spawn(&paths).await.expect("spawn core");
    let client = core.client();
    let _ = client
        .call(
            "core.hello",
            json!({ "protocol": { "min": 1, "max": 1 }, "client": { "name": "flclash", "version": "0.1.0" } }),
        )
        .await;
    show(
        "core.init",
        &client
            .call("core.init", json!({ "home": paths.home_dir, "sdkInt": 34 }))
            .await,
    );

    for (i, (label, yaml)) in cases.iter().enumerate() {
        let file = paths.profiles_dir.join(format!("case-{i}.yaml"));
        std::fs::write(&file, yaml).unwrap();
        let r = client
            .call("config.validate", json!({ "profile": { "path": file } }))
            .await;
        show(&format!("validate [{label}]"), &r);
        let r = client
            .call("config.apply", json!({ "profile": { "path": file }, "selection": {} }))
            .await;
        show(&format!("apply   [{label}]"), &r);
    }

    core.terminate(core_process::DEFAULT_STOP_GRACE).await;
    println!("terminated; exit_now={:?}", core.exit_now());
}

/// Hypothesis: `config.apply` with `profile.path` merges that file as the *profile*
/// (only proxies/groups/rules/sub-rules) over the overlay root, so the merged
/// engine config gets dropped. `config.apply` with neither profile nor overlay
/// reads the working `home/config.yaml` whole.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn probe_working_apply() {
    let dir = tempfile::tempdir().unwrap();
    let mut paths = Paths::discover().with_data_dir(dir.path().to_path_buf());
    paths.socket_path = paths.data_dir.join("probe.sock");
    paths.ensure_dirs().unwrap();

    // Minimal config with a rule-provider and a rule-set rule; cache file present.
    std::fs::create_dir_all(paths.home_dir.join("ruleset")).unwrap();
    std::fs::write(
        paths.home_dir.join("ruleset/applications.list"),
        "DOMAIN,example.com\n",
    )
    .unwrap();
    let yaml = "\
mixed-port: 17892
mode: rule
proxies: []
rule-providers:
  applications:
    type: file
    behavior: classical
    path: ./ruleset/applications.list
rules:
  - RULE-SET,applications,DIRECT
  - MATCH,DIRECT
";
    std::fs::write(&paths.config_path, yaml).unwrap();

    let core = core_process::spawn(&paths).await.expect("spawn core");
    let client = core.client();
    let _ = client
        .call(
            "core.hello",
            json!({ "protocol": { "min": 1, "max": 1 }, "client": { "name": "flclash", "version": "0.1.0" } }),
        )
        .await;
    show(
        "core.init",
        &client
            .call("core.init", json!({ "home": paths.home_dir, "sdkInt": 34 }))
            .await,
    );
    show(
        "validate config.yaml",
        &client
            .call("config.validate", json!({ "profile": { "path": paths.config_path } }))
            .await,
    );
    // (a) working apply: no profile, no overlay
    show(
        "apply WORKING {}",
        &client.call("config.apply", json!({ "selection": {} })).await,
    );
    show(
        "general after working",
        &client.call("config.general", json!({})).await,
    );
    // (b) merged apply: profile = config.yaml, no overlay (what engine does today)
    show(
        "apply MERGED profile=config.yaml (no overlay)",
        &client
            .call("config.apply", json!({ "profile": { "path": paths.config_path }, "selection": {} }))
            .await,
    );
    // (c) overlay-only without profile is invalid per API
    show(
        "apply OVERLAY only",
        &client
            .call("config.apply", json!({ "overlay": { "mixed-port": 17893 }, "selection": {} }))
            .await,
    );

    core.terminate(core_process::DEFAULT_STOP_GRACE).await;
    println!("terminated; exit_now={:?}", core.exit_now());
}

/// End-to-end check of the recommended apply protocol on the real imported profile:
/// import FlClash data read-only, build the merged config, `config.apply` in
/// working mode (no `profile`/`overlay`), and see whether rules/providers load.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn probe_working_apply_real() {
    use flclash_core::import::import_from_flclash;
    use flclash_core::profile::{ConfigBuilder, write_config};
    use flclash_core::store::Store;

    let dir = tempfile::tempdir().unwrap();
    let mut paths = Paths::discover().with_data_dir(dir.path().to_path_buf());
    paths.socket_path = paths.data_dir.join("probe.sock");
    paths.ensure_dirs().unwrap();

    let store = Store::open(&paths.database_path).unwrap();
    let report = import_from_flclash(&paths, &store).unwrap();
    println!("### import => {report:?}");
    let settings = store.load_settings().unwrap();
    let profile = store.list_profiles().unwrap().remove(0);
    let yaml = std::fs::read_to_string(paths.profile_file(profile.id)).unwrap();
    let built = ConfigBuilder::build(&settings, &yaml).unwrap();
    write_config(&paths, &built).unwrap();
    println!("### config_path = {}", paths.config_path.display());

    let core = core_process::spawn(&paths).await.expect("spawn core");
    let client = core.client();
    let _ = client
        .call(
            "core.hello",
            json!({ "protocol": { "min": 1, "max": 1 }, "client": { "name": "flclash", "version": "0.1.0" } }),
        )
        .await;
    show(
        "core.init",
        &client
            .call("core.init", json!({ "home": paths.home_dir, "sdkInt": 34 }))
            .await,
    );
    show(
        "validate config.yaml",
        &client
            .call("config.validate", json!({ "profile": { "path": paths.config_path } }))
            .await,
    );
    let t = std::time::Instant::now();
    show(
        "apply WORKING (real profile)",
        &client
            .call(
                "config.apply",
                json!({
                    "selection": profile.selected_map,
                    "options": {
                        "testUrl": settings.delay_test_url,
                        "skipCertVerify": false,
                        "delayTestTimeout": settings.delay_test_timeout_ms,
                        "mitmCapture": false,
                    }
                }),
            )
            .await,
    );
    println!("### apply took {:?}", t.elapsed());
    show(
        "general",
        &client.call("config.general", json!({})).await,
    );
    show(
        "groups",
        &client.call("proxy.groups", json!({})).await,
    );
    // The imported FlClash rule-provider caches live in home/ruleset and the
    // built config keeps the profile's relative `./ruleset/...` paths, so the
    // rule providers must load immediately without touching the network.
    let mut rule_providers = Vec::new();
    for _ in 0..15 {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let result = client
            .call("provider.list", json!({}))
            .await
            .expect("provider.list");
        rule_providers = result["providers"].as_array().cloned().unwrap_or_default();
        if rule_providers.len() == 13
            && rule_providers
                .iter()
                .all(|provider| provider["count"].as_u64().unwrap_or(0) > 0)
        {
            break;
        }
    }
    let home_str = paths.home_dir.to_string_lossy().to_string();
    println!("### providers: {} rule providers", rule_providers.len());
    for provider in &rule_providers {
        println!(
            "###   {} behavior={} count={} format={} path={}",
            provider["name"], provider["behavior"], provider["count"], provider["format"], provider["path"]
        );
    }
    assert_eq!(
        rule_providers.len(),
        13,
        "all real rule providers should load from the imported FlClash caches"
    );
    assert!(
        rule_providers
            .iter()
            .all(|provider| provider["count"].as_u64().unwrap_or(0) > 0),
        "all imported rule providers should have loaded their cached rules"
    );
    assert!(
        rule_providers
            .iter()
            .all(|provider| provider["path"].as_str().unwrap_or("").starts_with(&home_str)),
        "provider caches must live inside the core home"
    );
    let groups = client
        .call("proxy.groups", json!({}))
        .await
        .expect("proxy.groups");
    let groups_text = groups.to_string();
    assert!(
        groups_text.contains("自动选择") && groups_text.contains("anytls 香港 1"),
        "real profile groups/nodes should be active: {groups_text}"
    );
    show("engine.status", &client.call("engine.status", json!({})).await);

    core.terminate(core_process::DEFAULT_STOP_GRACE).await;
    println!("terminated; exit_now={:?}", core.exit_now());
}

/// Would copying FlClash's rule-provider cache payloads into `home/ruleset/` make
/// them load immediately on first apply (offline)? Try one classical YAML payload.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn probe_cache_import() {
    let dir = tempfile::tempdir().unwrap();
    let mut paths = Paths::discover().with_data_dir(dir.path().to_path_buf());
    paths.socket_path = paths.data_dir.join("probe.sock");
    paths.ensure_dirs().unwrap();

    let real_cache = std::path::Path::new(
        "/home/chanlim/.local/share/com.follow.clash/profiles/providers/391641275637436416/rules",
    );
    std::fs::create_dir_all(paths.home_dir.join("ruleset")).unwrap();
    std::fs::copy(
        real_cache.join("b951001951c8a8176aa3d1df542c3596"),
        paths.home_dir.join("ruleset/applications.yaml"),
    )
    .unwrap();
    // Also copy one domain payload.
    std::fs::copy(
        real_cache.join("16ddf3131851fcc26d4400d74fec2774"),
        paths.home_dir.join("ruleset/reject.yaml"),
    )
    .unwrap();

    let yaml = "\
mixed-port: 17894
mode: rule
proxies: []
rule-providers:
  applications:
    type: http
    behavior: classical
    url: https://rule.dy.moeazusa.app/rules/applications.txt
    path: ./ruleset/applications.yaml
    interval: 86400
  reject:
    type: http
    behavior: domain
    url: https://rule.dy.moeazusa.app/rules/reject.txt
    path: ./ruleset/reject.yaml
    interval: 86400
rules:
  - RULE-SET,applications,DIRECT
  - RULE-SET,reject,REJECT
  - MATCH,DIRECT
";
    std::fs::write(&paths.config_path, yaml).unwrap();

    let core = core_process::spawn(&paths).await.expect("spawn core");
    let client = core.client();
    let _ = client
        .call(
            "core.hello",
            json!({ "protocol": { "min": 1, "max": 1 }, "client": { "name": "flclash", "version": "0.1.0" } }),
        )
        .await;
    show(
        "core.init",
        &client
            .call("core.init", json!({ "home": paths.home_dir, "sdkInt": 34 }))
            .await,
    );
    show(
        "apply WORKING",
        &client.call("config.apply", json!({ "selection": {} })).await,
    );
    for i in 0..6 {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        show(
            &format!("providers poll {i}"),
            &client.call("provider.list", json!({})).await,
        );
    }

    core.terminate(core_process::DEFAULT_STOP_GRACE).await;
    println!("terminated; exit_now={:?}", core.exit_now());
}
