# FlClash RS — Team Contracts

> Coordination document for the Rust rewrite of FlClash. Read this before
> writing code. Contract changes must be announced to the lead (and affected
> teammates) via `send_message`.

> **实现状态（最终）**：本契约是开发期间 7 名协作者（core-ipc / core-data / core-system /
> ui-design / ui-pages-1..3）与 lead 的协作约定与接口基线，实现已全部完成并通过验证（见
> `README.md` 与 `docs/screenshots/`）。实现过程中经团队确认的增量/偏差以代码为准，主要包括：
> `PageCtx.snapshot: Arc<EngineSnapshot>`（页面统一读 `cx.snapshot`，供合成演示注入）；
> `Engine::set_passive/is_passive`（合成模式禁止真实内核调用）与 `Engine::set_snapshot_override`；
> `AppAction` 增加 `SwitchPage(Page)`；`GroupInfo.expected_status/fixed`；
> `pages::profiles::State::{edit_id, add_tab, close_dialogs(), ask_delete()}`、
> `pages::requests::State::{tab, selected_conn, confirm_close_all, selected_dns, …}`、
> `pages::settings::State.section`（`SettingsSection::from_name`）等演示钩子；
> `--demo` 脚本命令扩展（见 `crates/flclash-gui/src/demo.rs` 与 `examples/demo.txt`）；
> 页面滚动/弹窗高度用 `allocate_ui_with_layout` 显式给定子高度。

## 1. Goal & architecture

Build **FlClash RS**: a native Rust desktop client for Linux (GNOME/Wayland)
that replaces the Flutter UI of FlClash while reusing the existing Rust
**Concord** core binary (`FlClash/concord`) as a child process over its
JSON-RPC IPC protocol.

```
flclash-rs/
  crates/flclash-core/   lib: models, paths, store (SQLite), profile pipeline,
                              core process + IPC + engine orchestration, system integration
  crates/flclash-gui/    lib: egui 0.38 app (theme, components, pages, shell)
  crates/flclash/        bin `flclash-rs` (CLI args, logging, starts GUI)
  assets/                icon.png, JetBrainsMono, GEOIP.metadb, GEOSITE.dat
  docs/                  CONTRACTS.md, screenshots/
```

- Existing FlClash data in `~/.local/share/com.follow.clash` is imported
  (read-only source) on first run into `~/.local/share/flclash-rs`.
- Original FlClash Dart sources are at `FlClash/lib/` (reference for UX,
  strings, behaviour) and the core at `FlClash/concord/` (schema:
  `FlClash/concord/schema/api.json`, IPC: `crates/ipc/src/{auth,frame,dial}.rs`,
  binary entry: `bins/desktop/src/main.rs`).
- Core binary for dev: `FlClash/concord/target/debug/concord` (already built).
- Environment: `DISPLAY=:0 WAYLAND_DISPLAY=wayland-0 XDG_RUNTIME_DIR=/run/user/1000`,
  `XDG_CURRENT_DESKTOP=ubuntu:GNOME`. `gsettings` works. No `sqlite3` CLI (use
  rusqlite / python3 sqlite3). crates.io mirror configured in `~/.cargo/config.toml`.
- **Never** run `cargo build` with `--release` for iteration; use `cargo check`
  / `cargo test` / `cargo build -p flclash` (dev profile has opt-level 1 for
  workspace + 2 for deps; first build of egui takes a while).

## 2. Ownership / write scopes

| Owner | Files |
|---|---|
| **lead** | `Cargo.toml`s, `crates/flclash-core/src/{lib.rs,model.rs,error.rs,paths.rs}` (contract types), `crates/flclash-gui/src/{lib.rs,app.rs}`, `crates/flclash/src/main.rs`, `README.md`, `docs/`, assets, demo/screenshot automation, final integration |
| **core-ipc (A)** | `crates/flclash-core/src/{ipc.rs,core_process.rs,engine.rs}`, `crates/flclash-core/tests/engine_*.rs` |
| **core-data (B)** | `crates/flclash-core/src/{store.rs,profile.rs,import.rs}` (+ `paths.rs` additions allowed), tests in those modules / `tests/data_*.rs` |
| **core-system (C)** | `crates/flclash-core/src/system/*` (`mod.rs`, `tray.rs`, `system_proxy.rs`, `autostart.rs`, `single_instance.rs`), tests |
| **ui-design (D)** | `crates/flclash-gui/src/{theme.rs,icons.rs,i18n.rs,components/*}` |
| **ui-pages-1 (E)** | `crates/flclash-gui/src/pages/{dashboard.rs,proxies.rs}` (+ private submodules under `pages/dashboard/`, `pages/proxies/`) |
| **ui-pages-2 (F)** | `crates/flclash-gui/src/pages/{profiles.rs,requests.rs,logs.rs}` (+ private submodules) |
| **ui-pages-3 (G)** | `crates/flclash-gui/src/pages/{settings.rs,about.rs}` (+ private submodules) |

Rules:
- Only edit files in your scope. If you need a change elsewhere, message the
  owner (or lead) with the exact change requested.
- `lib.rs` module lists / `pages/mod.rs` / `components/mod.rs` are wired by the
  owners noted above; if a new file must be declared, tell the owner of that
  `mod` file (lead for `flclash-core/src/lib.rs`, `flclash-gui/src/lib.rs`,
  `flclash-gui/src/pages/mod.rs`; ui-design owns `components/mod.rs`).
- Keep `cargo check -p flclash-core` and `cargo check -p flclash-gui` green.
  Run `cargo check` frequently; fix your own errors before reporting done.
- Tests: add unit/async tests in your modules (`#[cfg(test)]` or `tests/`).
  Do not require external network for unit tests; live-core tests must be
  resilient (skip/ignore if binary missing, use ephemeral temp data dir, kill
  child processes).
- Use `tr(lang, "中文", "English")` (ui-design) for all user strings; Chinese
  is the default locale, English must be complete.
- No `unwrap()`/`expect()`/`panic!` on runtime paths; return errors / surface
  notices instead (tests may unwrap).

## 3. Environment & smoke-test facts (already verified by lead)

- Core launch: `concord <socket_path>`; host writes `{32-hex-token}\n` to core
  stdin then closes stdin; core dials the unix socket. SIGTERM to stop.
- Handshake (raw bytes, no framing): core→host 16B nonce; host→core 16B nonce +
  32B HMAC-SHA256 proof; core→host 32B proof. See `FlClash/concord/crates/ipc/src/auth.rs`.
- RPC frames: `u32 LE len` + JSON. Handshake method `$handshake`, hello
  `core.hello`, then `core.init`. Streams: result `{"sub":N,"snapshot":...}`,
  events `{"jsonrpc":"2.0","method":"$/event","params":{"sub":N,"data":[...],"dropped":0}}`,
  credit `{"jsonrpc":"2.0","method":"$/credit","params":{"sub":N,"n":4}}`,
  resync `{"jsonrpc":"2.0","method":"$/resync"?,...}` — verify exact shapes in
  `FlClash/lib/core/core_watch.dart` + `FlClash/concord/crates/ipc`.
- egui 0.38: `eframe::App::ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame)`;
  `ctx.request_screenshot(|img: Arc<ColorImage>| ...)`; `img.size()`, `img.pixels()`;
  Chinese renders with system `NotoSansCJK-Regular.ttc` (index 2), monospace
  `assets/fonts/JetBrainsMono-Regular.ttf`; color emoji fonts do NOT render —
  use `egui-phosphor` icons instead of emoji glyphs.
- FlClash profile data already present (real subscription):
  `~/.local/share/com.follow.clash/profiles/391641275637436416.yaml` (SharkCloud,
  URL profile). Imported settings in `shared_preferences.json` →
  `flutter.config` (JSON string): `appSettingProps`, `networkProps`, `vpnProps`,
  `themeProps`, `proxiesStyleProps`, `patchClashConfig`, `currentProfileId`.
  DB tables: `profiles`, `scripts`, `rules`, `proxy_groups`, ... (only `profiles`
  is imported).
- `config.apply` selection map: profile `selected_map` = group → proxy.

## 4. flclash-core contract

`model.rs`, `error.rs`, `paths.rs` are **lead-owned**; read them first.
`model.rs` defines `AppSettings`, `Profile`, `EngineSnapshot`, `Notice`, etc.
`paths.rs` defines `Paths` (dirs, core home, socket, assets, core binary
discovery). Do not change public field names without lead approval.

### 4.1 IPC + core process + engine (owner: A)

Files: `ipc.rs`, `core_process.rs`, `engine.rs`.

`ipc.rs`:
```rust
#[async_trait::async_trait]
pub trait CoreApi: Send + Sync {
    async fn rpc(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value, CoreError>;
}
```
- Self-contained IPC client (no dependency on `concord-*` crates): unix socket,
  handshake, framing, JSON-RPC 2.0 with u64 ids, `$/event` stream dispatch,
  `$/credit` accounting (start at credit 4; request more as consumed),
  `$/cancel`, resync on dropped events, request timeouts, clean shutdown.
- Expose at least: `CoreClient`/`RpcClient` with `connect(socket, token)` +
  `rpc` + `watch(method, params)` (stream events) + `CoreApi` impl, plus
  a way for `Engine` to run it.

`core_process.rs`: spawn/stop Concord. Parse token (32 hex), bind `UnixListener`
at `paths.socket_path` (unlink stale), spawn core with `paths.core_bin`, pass
socket path as argv[1]; write token line to stdin then close; capture stderr to
`paths.log_path`; accept + handshake with timeout; wait for exit; SIGTERM →
wait 2s → SIGKILL. Report `core_running`/`connected` in snapshot.

`engine.rs`: `Engine` (cloneable, `Send + Sync`) — sync facade + background
tokio runtime thread + serialized command worker. Contract:
```rust
impl Engine {
    pub fn new(paths: Paths, store: Arc<Store>) -> Self;  // spawns runtime; no I/O yet
    pub fn paths(&self) -> &Paths;
    pub fn snapshot(&self) -> Arc<EngineSnapshot>;
    pub fn api(&self) -> Arc<dyn CoreApi>;                 // for GUI subscription tasks
    pub fn shutdown(&self);                               // stop engine, disconnect, SIGTERM core, join thread

    pub fn connect(&self);          // spawn core + handshake + core.init(home) + core.hello + open watches
    pub fn disconnect(&self);
    pub fn apply_profile(&self, profile_id: i64, start: bool); // read profile+settings from store, build config (ConfigBuilder), write paths.config_path, config.apply {profile:{path}, selection}, optional engine.start, probe outbound ip
    pub fn reapply(&self);          // re-apply current profile from store (settings changed); keeps engine running if it was running (restart if needed, e.g. TUN toggled)
    pub fn start_engine(&self);
    pub fn stop_engine(&self);
    pub fn set_mode(&self, mode: CoreMode);
    pub fn select_proxy(&self, group: &str, proxy: &str);   // proxy.select + persist selected_map into current profile (store) + probe exit ip
    pub fn test_delay(&self, proxy: &str, url: Option<String>, timeout_ms: Option<u64>);
    pub fn test_delays(&self, proxies: Vec<String>, url: Option<String>, timeout_ms: Option<u64>);
    pub fn close_connection(&self, id: u64);
    pub fn close_all_connections(&self);
    pub fn clear_dns_cache(&self);
    pub fn flush_fake_ip(&self);
    pub fn reset_traffic(&self);
    pub fn probe_outbound_ip(&self, proxy: Option<String>);  // stores snapshot.outbound_ip
    pub fn update_geo(&self, kind: &str);                    // "MMDB" | "ASN" | "GEOSITE"; notice on done
    pub fn refresh_states(&self);                            // proxy.states -> snapshot.proxy_states
}
```
Behaviour requirements:
- Commands execute in order on the worker; callers never block. Errors are
  pushed as `Notice { level: Error, ... }` into the snapshot and must never
  panic the worker (log + recover).
- Watches opened after connect: `engine.state`, `events.watch` (general /
  selected / applied), `traffic.watch` (append to `traffic_history`, max ~180
  points), `proxy.watch` (+ `proxy.states` refresh every ~2s while running and
  after delay tests / select), `connection.watch` (apply `opened` → then
  `counters`/`ended` → then `closed`; keep active list newest-first),
  `log.watch` (bounded 2000), `dns.watch` (bounded 1000).
- `apply_profile`: build YAML with `profile::ConfigBuilder`; call
  `config.apply`; if `start` then `engine.start`; probe outbound ip when
  `settings.dashboard_exit_address`; bump `profile_rev` when store changes.
- `test_delays`: mark proxies in `snapshot.testing`; consume `delay.run` stream;
  merge results immediately into `proxy_states` history (or call
  `proxy.states`); clear `testing` at end; notices only on transport errors.
- `select_proxy`: update snapshot/general & store `selected_map` (current
  profile), call `config.apply` selection? (not needed; core `proxy.select` is
  enough) then probe exit IP if enabled.
- `open watches` must handle resync (`$/resync`) and dropped events by
  re-fetching snapshots where needed.
- Snapshot must become `connected=true` only after handshake+init+hello; set
  `core_running` from child status; on core exit set connected=false and push
  an Error notice.
- Integration tests (`tests/engine_*.rs`): with `FLCLASH_RS_CORE` or dev binary
  + temp data dir, test connect + apply real profile
  (`~/.local/share/com.follow.clash/profiles/391641275637436416.yaml` copied to
  temp dir; build config with default settings) + engine.start → verify
  `proxy_groups` non-empty, `engine.state` running, `mixed-port` accepts TCP,
  traffic/connection watches alive, then shutdown leaves no child process.
  If core binary is missing, skip gracefully (eprintln + return).
- Coordinate with B via `send_message` for exact `config.validate` /
  `config.decrypt` / `convert.subscription` request/response shapes and for the
  `ConfigBuilder` API. B owns the subscription/profile helpers (below);
  A's engine orchestrates `apply_profile`/`reapply` and may expose profile
  validation helpers if needed by the GUI.

### 4.2 Store + profiles + import (owner: B)

Files: `store.rs`, `profile.rs`, `import.rs` (may add `paths.rs` helpers).

`store.rs`:
```rust
pub struct Store { /* Mutex<rusqlite::Connection>, Send + Sync */ }
impl Store {
    pub fn open(path: &Path) -> Result<Store, CoreError>;   // WAL, busy_timeout, migrations
    pub fn load_settings(&self) -> Result<AppSettings, CoreError>; // defaults if absent
    pub fn save_settings(&self, settings: &AppSettings) -> Result<(), CoreError>;
    pub fn is_first_run(&self) -> Result<bool, CoreError>;  // no settings row and no profiles
    pub fn list_profiles(&self) -> Result<Vec<Profile>, CoreError>; // ordered by order, id
    pub fn get_profile(&self, id: i64) -> Result<Option<Profile>, CoreError>;
    pub fn upsert_profile(&self, profile: &Profile) -> Result<(), CoreError>;
    pub fn update_profile(&self, id: i64, f: impl FnOnce(&mut Profile)) -> Result<Option<Profile>, CoreError>;
    pub fn delete_profile(&self, id: i64) -> Result<(), CoreError>;
    pub fn next_profile_id(&self) -> Result<i64, CoreError>; // unique, > existing
}
```
- SQLite tables: `kv(key TEXT PRIMARY KEY, value TEXT)`, `profiles(id INTEGER PRIMARY KEY, data TEXT NOT NULL)`; JSON blobs from `model.rs`.
- `profile.rs`:
  - `ConfigBuilder`: pure function `build(settings: &AppSettings, profile_yaml: &str) -> Result<String, CoreError>`; writes merged Clash config: keeps profile proxies/groups/rules/rule-providers/etc., overrides engine keys from settings (`mixed-port`, `port`/`socks-port`/`redir-port`/`tproxy-port` = 0, `mode`, `log-level`, `allow-lan`, `bind-address`, `ipv6`, `find-process-mode`, `unified-delay`, `tcp-concurrent`, `external-controller: ''`, `secret: ''`, `geo-auto-update: false`, `tun` block from settings, `dns` block only if `settings.dns_override`, `profile: {store-selected: false, store-fake-ip: false}`); errors on invalid YAML/non-mapping.
  - `pub fn write_config(paths: &Paths, content: &str) -> Result<(), CoreError>` atomic write to `paths.config_path`.
  - Subscription helpers:
    ```rust
    pub struct FetchedSubscription { pub bytes: Vec<u8>, pub filename: Option<String>, pub info: Option<SubscriptionInfo> }
    pub async fn fetch_subscription(url: &str, user_agents: &[String]) -> Result<FetchedSubscription, CoreError>;
    pub fn subscription_info_from_header(header: &str) -> Option<SubscriptionInfo>;
    pub fn filename_from_content_disposition(header: &str) -> Option<String>;
    pub fn decompress_unlabeled(data: &[u8]) -> Vec<u8>;
    pub struct ProfileIssue(pub String);
    /// Validate a profile file via core RPC (`config.validate`); handles age
    /// decryption (`config.decrypt`) and share-link subscription conversion
    /// (`convert.subscription` → rewrite as `{proxies: [...]}` YAML). Returns
    /// `None` if valid, else first issue message.
    pub async fn prepare_profile_file(api: &dyn CoreApi, paths: &Paths, file: &Path, age_secret: Option<&str>) -> Result<Option<String>, CoreError>;
    pub async fn add_url_profile(api: &dyn CoreApi, paths: &Paths, store: &Store, label: &str, url: &str, user_agents: &[String]) -> Result<Profile, CoreError>;
    pub async fn refresh_url_profile(api: &dyn CoreApi, paths: &Paths, store: &Store, id: i64, user_agents: &[String]) -> Result<Profile, CoreError>;
    pub async fn add_file_profile(api: &dyn CoreApi, paths: &Paths, store: &Store, label: &str, bytes: Vec<u8>) -> Result<Profile, CoreError>;
    pub async fn add_custom_profile(api: &dyn CoreApi, paths: &Paths, store: &Store, label: &str, content: &str) -> Result<Profile, CoreError>;
    pub async fn save_profile_content(api: &dyn CoreApi, paths: &Paths, store: &Store, id: i64, content: &str) -> Result<Profile, CoreError>;
    pub async fn validate_yaml_content(api: &dyn CoreApi, paths: &Paths, content: &str) -> Result<Option<String>, CoreError>;
    ```
    Exact `config.validate`/`config.decrypt`/`convert.subscription` shapes must
    be read from `FlClash/concord/schema/api.json` + `FlClash/lib/core/controller.dart`
    (`validateProfile`) and verified against the live core (coordinate with A,
    who can run `Engine`/`CoreApi` and let you reuse a test harness).
    Use `reqwest` with UA from settings (first of `user_agents` or
    `clash-verge/v2.4.2`), 20s timeout, follow redirects.
  - `write_profile_file(paths, id, content)` atomic.
- `import.rs`:
  `pub fn import_from_flclash(paths: &Paths, store: &Store) -> Result<ImportReport, CoreError>`
  - no-op when `!store.is_first_run()` or no FlClash data dir; returns report.
  - copy `database.sqlite*` to temp dir, read `profiles` (copy `<id>.yaml`
    files from FlClash `profiles/`), map to `Profile`; map `shared_preferences.json`
    → `AppSettings` (locale, autoLaunch, silentLaunch, autoRun, minimizeOnExit,
    delayTestTimeout, systemProxy, tun enable→`tun_enable` (default false if
    you prefer safety), theme primaryColor/themeMode/colorStyle/pureBlack/
    filledPrefixIcons, proxiesStyleProps, patchClashConfig port/mode/allow-lan/
    ipv6/find-process-mode/unified-delay/tcp-concurrent/log-level, currentProfileId).
    Never write to the FlClash dir. Warnings for unsupported features
    (scripts/custom rules/providers/tailscale/mitm).
  - call `paths.ensure_geo()`; report `geo_ready`.
  - Unit test with a temp fake FlClash dir (copy real files if available,
    else synthesize DB+prefs+YAML).

### 4.3 System integration (owner: C)

Files: `system/mod.rs`, `system/tray.rs`, `system/system_proxy.rs`,
`system/autostart.rs`, `system/single_instance.rs`, optional `system/notify.rs`.
Public API (keep it dependency-light; GUI calls it from sync code):
```rust
// tray.rs
pub enum TrayEvent { Show, ToggleEngine, SetMode(CoreMode), Quit }
pub struct TrayState { pub running: bool, pub mode: CoreMode, pub tooltip: String, pub icon_png: Option<Vec<u8>> }
pub struct TrayHandle { /* ... */ }
pub fn spawn_tray(events: std::sync::mpsc::Sender<TrayEvent>, initial: TrayState) -> Option<TrayHandle>;
impl TrayHandle { pub fn update(&self, state: TrayState); }
```
- ksni 0.3 tray thread with icon from PNG (`assets/images/icon.png`), menu:
  show, toggle engine, mode submenu (rule/global/direct), quit. Must not block
  or panic when no StatusNotifierWatcher is available (return None + log).
- `system_proxy.rs`: GNOME gsettings manual proxy:
  ```rust
  pub fn is_supported() -> bool;
  pub fn enable(host: &str, port: u16) -> Result<(), CoreError>;   // saves previous state to config_dir backup, sets mode=manual, http/https/socks host/port, sensible ignore-hosts
  pub fn disable() -> Result<(), CoreError>;                      // restores saved state (or mode=none)
  pub fn is_enabled() -> bool;                                    // gsettings mode == manual & host 127.0.0.1
  pub fn restore_backup() -> Result<(), CoreError>;               // best-effort on startup/quit
  ```
  Backup path must be under `paths.config_dir` (`Paths` passed or helper takes
  `&Paths`; prefer `enable(paths, host, port)` / `disable(paths)` /
  `restore_backup(paths)` taking `&Paths`). Verify with real `gsettings`
  against `org.gnome.system.proxy` (test then restore to original `'none'`).
- `autostart.rs`: `is_enabled()`, `enable(paths, exe: &Path, minimized: bool)`,
  `disable()`; writes `~/.config/autostart/flclash-rs.desktop` (XDG_CONFIG_HOME).
- `single_instance.rs`: file lock (`flock`) + unix socket signal:
  ```rust
  pub struct InstanceGuard { ... }  // Drop releases lock
  pub fn try_acquire(lock_path: &Path) -> Result<Option<InstanceGuard>, CoreError>; // None if another instance runs
  pub fn signal_existing(sock_path: &Path) -> bool;
  pub struct SignalListener { ... }
  impl SignalListener { pub fn bind(sock_path: &Path) -> Result<Self, CoreError>; pub fn poll(&self) -> bool; }
  ```
  Socket path: `$XDG_RUNTIME_DIR/flclash-rs-gui.sock` (fallback `paths.data_dir/gui.sock`); expose `pub fn default_paths(paths: &Paths) -> (PathBuf, PathBuf)` for (lock, socket).
- `notify.rs` (optional): `pub fn send(title: &str, body: &str)` best-effort.
- Unit tests where possible; a manual test script for gsettings restore.

## 5. flclash-gui contract

### 5.1 Design system + components + i18n (owner: D)

`theme.rs`:
- Material-3-ish seeded palette. `Theme::build(seed: u32, style: ColorStyle, dark: bool, pure_black: bool) -> Theme`; `Theme` holds `Palette` tokens + egui style.
- Token names (all `egui::Color32`): `page, card, block, inset, floating, primary, on_primary, primary_container, on_primary_container, secondary, on_secondary, secondary_container, on_secondary_container, surface, on_surface, on_surface_variant, surface_variant, outline, outline_variant, divider, success, success_container, on_success_container, warning, warning_container, on_warning_container, error, on_error, error_container, on_error_container, scrim, shadow, chart_up, chart_down, focus`.
- Palette rules (from FlClash `.agents/surfaces.md`): light: page=tone94, card=tone98, block=tone94/96, inset=tone90; dark: page=tone6, card=tone15, block=tone21, inset=tone27; pure_black → page=#000, darker cards. Surface chroma ≤ 3–6. Vivid/Tinted/Soft/Monochrome scheme styles vary primary saturation/tonality. success/warning/error standard M3 tones (dark: tone80 text, tone30 containers; light: tone40, tone90 containers).
- `Theme::set(&self, ctx: &Context)` stores in ctx data, applies egui `Style`/`Visuals` (fonts/background/spacing/rounding/widgets) ; `theme::current(ctx) -> Arc<Theme>`; `theme::palette(ctx) -> Palette` (clone); frame helpers: `frame_card(p)`, `frame_block(p)`, `frame_inset(p)`, `frame_floating(p)` returning styled `egui::Frame`.
- `theme::install_fonts(ctx)`: proportional = Noto Sans CJK SC (ttc index 2; fallback paths) + egui defaults; monospace = JetBrainsMono from assets + fallback; include egui-phosphor font (regular + fill variants) so icon constants work. Must work on this machine; gracefully fall back if files missing.
- `theme::apply(ctx, settings)` convenience: build Theme from `settings` + system dark detection (`ctx.style().visuals.dark_mode` or `dark_mode` detection) — caller (app.rs) passes resolved `dark: bool`; avoid depending on `settings` in D's theme? D may import `flclash_core::model::{AppSettings, ColorStyle, ThemeMode}`. Provide `Theme::build(...)` and `Theme::set` only; shell computes dark.

`icons.rs`: re-export phosphor icons actually used across the app (document mapping in comments):
dashboard=HOUSE, proxies=GIT_BRANCH/SHUFFLE? (use `SHARE_NETWORK`/`PLUGS_CONNECTED`), profiles=STACK/FOLDERS, requests=ARROWS_LEFT_RIGHT or `SWAP`, logs=SCROLL/LIST_BULLETS, settings=GEAR_SIX, about=INFO, resources=DATABASE, play=PLAY, stop=SQUARE, refresh=ARROWS_CLOCKWISE, trash=TRASH, edit=PENCIL_SIMPLE, plus=PLUS, check=CHECK, x=X, search=MAGNIFYING_GLASS, lightning=LIGHTNING, globe=GLOBE, shield=SHIELD_CHECK, wifi=WIFI_HIGH, close/window controls: MINUS, SQUARE, X. ui-pages may import `egui_phosphor::regular::*` directly; `icons.rs` is a convenience re-export (`pub use egui_phosphor::regular as ph;`).

`i18n.rs`:
```rust
pub fn tr(lang: Lang, zh: &'static str, en: &'static str) -> &'static str;
pub fn is_zh(lang: Lang) -> bool;
```

`components/*` (all styling/typography centralized; take `ui` + data, look up theme via `theme::current(ui.ctx())`; return `Response` or values). Required API (keep names exactly; ui-pages code against these):
```rust
// buttons
pub fn primary_button(ui: &mut Ui, text: &str, icon: Option<&str>) -> Response;
pub fn tonal_button(ui: &mut Ui, text: &str, icon: Option<&str>) -> Response;
pub fn outlined_button(ui: &mut Ui, text: &str, icon: Option<&str>) -> Response;
pub fn text_button(ui: &mut Ui, text: &str, icon: Option<&str>) -> Response;
pub fn danger_button(ui: &mut Ui, text: &str, icon: Option<&str>) -> Response;
pub fn icon_button(ui: &mut Ui, icon: &str, tooltip: &str) -> Response;        // subtle
pub fn icon_button_tonal(ui: &mut Ui, icon: &str, tooltip: &str) -> Response;
// input / selection
pub fn text_input(ui: &mut Ui, id: impl Hash, value: &mut String, hint: &str, width: f32) -> Response;
pub fn search_input(ui: &mut Ui, id: impl Hash, value: &mut String, hint: &str, width: f32) -> Response;
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, id: impl Hash, options: &[(T, &str)], selected: T) -> Option<T>;
pub fn switch(ui: &mut Ui, value: &mut bool) -> Response;                      // click toggles
pub fn dropdown<T: PartialEq + Clone>(ui: &mut Ui, id: impl Hash, selected: &T, options: &[(T, String)], width: f32) -> Option<T>;
pub fn chip(ui: &mut Ui, text: &str, selected: bool) -> Response;
// surfaces / layout
pub fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) -> InnerResponse<()>;
pub fn block(ui: &mut Ui, add: impl FnOnce(&mut Ui)) -> InnerResponse<()>;
pub fn page_header(ui: &mut Ui, title: &str, subtitle: Option<&str>, right: impl FnOnce(&mut Ui));
pub fn section_title(ui: &mut Ui, title: &str);
pub fn setting_row(ui: &mut Ui, title: &str, description: Option<&str>, add_control: impl FnOnce(&mut Ui));
pub fn toggle_row(ui: &mut Ui, title: &str, description: Option<&str>, value: &mut bool) -> bool; // true if changed
pub fn empty_state(ui: &mut Ui, icon: &str, title: &str, hint: &str);
// indicators
pub fn badge(ui: &mut Ui, text: &str, tone: BadgeTone) -> Response;             // BadgeTone: Neutral, Primary, Success, Warning, Error
pub fn delay_badge(ui: &mut Ui, status: DelayStatus, lang: Lang) -> Response;  // colored latency pill (e.g. "42 ms"/"超时"/"测试中"?); Untested → muted "—" or "未测试"
pub fn spinner(ui: &mut Ui);
// overlays
pub fn modal(ctx: &Context, id: impl Hash, title: &str, width: f32, add: impl FnOnce(&mut Ui)) -> ModalState;
// ModalState { pub open: bool, pub close_requested: bool } ; modal draws scrim + centered card, Esc/X closes; caller keeps `open` bool
pub fn confirm_dialog(ctx: &Context, id: impl Hash, open: &mut bool, title: &str, message: &str, confirm_text: &str, danger: bool) -> bool; // true when confirmed
// toasts
pub struct ToastItem { pub text: String, pub level: NoticeLevel, pub created: f64 }
pub fn toast_stack(ctx: &Context, toasts: &mut Vec<ToastItem>);  // bottom-center/top-right stack, auto-dismiss ~3.5s, rounded card w/ icon
// charts
pub fn traffic_chart(ui: &mut Ui, points: &[TrafficPoint], height: f32); // area chart up/down using theme chart colors, grid + labels via painter
```
Also useful small helpers: `format_bytes(u64) -> String`, `format_speed(u64) -> String` ("12.3 KB/s"), `format_duration(secs)`; put in `components/mod.rs` or `theme`? → `components/fmt.rs` re-exported from `components`.

### 5.2 Shell (owner: lead)

`app.rs` defines `Page`, `AppAction`, `PageCtx`, `PageState`, `App`; `lib.rs`
declares modules. `app.rs` is lead-owned. UI pages must expose exactly:
```rust
// pages/<name>.rs
#[derive(Default)]
pub struct State { /* page-local */ }
pub fn ui(ui: &mut egui::Ui, ctx: &mut PageCtx, state: &mut State);
```
**Layout contract:** the shell draws the page inside a padded content area (24px left/right/top, 20px bottom, full remaining height). Pages own their internal layout and scrolling: wrap scrolling content in `egui::ScrollArea::vertical()` (Logs/Requests should use their own fixed-height scroll area; Dashboard/Settings/About/Profiles should wrap the whole page in a ScrollArea). Pages must not paint the window/titlebar/sidebar or system-level chrome.

`PageCtx` fields available to pages:
```rust
pub struct PageCtx<'a> {
    pub paths: &'a Paths,
    pub store: &'a Arc<Store>,
    pub engine: &'a Engine,
    pub settings: &'a mut AppSettings,
    pub lang: Lang,
    pub dark: bool,
    pub theme: &'a Theme,
    pub profiles: &'a [Profile],
    pub actions: &'a mut Vec<AppAction>,
    pub now_ms: i64,
}
```
`AppAction` variants (push into `ctx.actions`; shell handles after page draw):
```rust
pub enum AppAction {
  StartEngine,
  StopEngine,
  ApplyProfile(i64),
  RefreshProfile(i64),
  DeleteProfile(i64),
  AddProfileUrl { label: String, url: String },
  AddProfileFile { label: String, path: String },  // path to a local YAML file; shell reads it
  AddProfileCustom { label: String, content: String },
  SaveProfileContent { id: i64, content: String },
  ValidateContent { content: String },          // maybe skip
  SettingsChanged { apply: bool },              // shell persists; apply=true → re-apply config
  SetSystemProxy(bool),
  SetAutostart(bool),
  UpdateGeo(String),
  OpenUrl(String),
  Toast { text: String, level: NoticeLevel },
  Quit,
}
```
Pages may call `ctx.engine.*` directly for core operations that need no
shell coordination (select_proxy, test_delay(s), close_connection(s), set_mode,
clear_dns_cache, reset_traffic, probe_outbound_ip, refresh_states). All shell
actions are fire-and-forget; results show up via snapshot / profiles reload /
toasts.

Shell layout (lead): custom frameless window (`with_decorations(false)`,
inner size 1280×860, min 1120×720) with a custom title bar integrated into the
left sidebar: logo + "FlClash RS" + page nav (首页 Dashboard / 代理 Proxies /
配置 Profiles / 请求 Requests / 日志 Logs / 设置 Settings, and About via
settings/footer), bottom area with connection status pill + quick mode? Main
area on `page` surface. Window drag via `ViewportCommand::StartDrag`; window
buttons min/max/close top-right of sidebar/titlebar. Tray integration, close-to-
tray, system proxy sync, profile list reload, toasts, error handling.

Pages content requirements (minimum):
- **Dashboard (E)** — FlClash dashboard: hero status card (engine state, big
  connect/disconnect button, current outbound + exit IP if enabled, mode
  segmented Rule/Global/Direct, current profile), traffic chart card with
  up/down real-time speeds + totals, stats tiles (connections open, memory?
  uptime?, total traffic), current proxy group quick-select / nodes preview
  (optional), profile info card. Use `engine.snapshot()`, `ctx.profiles`.
- **Proxies (E)** — group tabs (order from `snapshot.proxy_groups.order`),
  node cards/list with delay badges, selected/current badges, mode switch,
  delay test all (testing spinner), sort (default/delay/name from settings),
  layout display (list/grid from settings), search filter, hide-timeout
  option; clicking node → `engine.select_proxy(group, name)`; refresh states
  on entry; pinned/preferred marker for url-test groups (optional).
- **Profiles (F)** — cards for each profile: label, type badge (URL/文件/自定义),
  URL, update time, traffic/expiry info, current marker, auto-update; actions:
  apply (card click/use button), update (URL), edit (YAML editor modal with
  save + validation errors), delete (confirm); add URL dialog (label, url),
  add custom dialog (YAML), add file (button using a simple file path input?
  No native file dialog available in egui; use a text field for path + read, or
  drag-and-drop files — implement: drop files onto window handled by shell →
  expose `ctx.dropped_files: &[DroppedFile]`? Keep simple: `AddProfileFile`
  dialog with path text input; also shell passes dropped paths if easy).
  Empty state with import button when no profiles.
- **Requests (F)** — tabs: 连接 Connections | DNS. Connections: toolbar (pause/
  resume auto-update of list, close all, search), stats line, list of
  connection cards/rows (destination host:port, process, network badge, rule +
  chains, upload/download, duration), click → detail modal/side panel (all
  fields) with close button; close single. Live updates from snapshot (re-sort
  newest first; keep it lightweight: cap displayed 500). DNS tab: search, clear
  cache (`engine.clear_dns_cache()`), flush fake-ip, entries list (domain, type,
  initiator, upstream, answers, delay, cached), click detail optional. Pause
  logic: keep a frozen `Vec<ConnectionInfo>` copy while paused.
- **Logs (F)** — toolbar: level filter chips (debug/info/warning/error),
  search, pause, clear, copy; monospace log list, colored level, timestamps,
  auto-scroll (stick to bottom unless paused/scrolled); cap display to
  newest ~1000. Follow snapshot.logs.
- **Settings (G)** — sections & settings bound to `ctx.settings`:
  外观: theme_mode (system/light/dark), color_style, primary color presets,
  pure_black, filled_prefix_icons, language (zh/en), proxies display/sort/
  layout/hide timeout; 通用: auto_run, auto_launch, silent_launch,
  minimize_on_exit, system_proxy, dashboard_exit_address, delay test url/timeout;
  网络: mixed port, allow_lan, ipv6, mode, log_level, find_process_mode,
  unified_delay, tcp_concurrent; TUN: tun_enable, tun_stack, auto_route,
  auto_detect_interface, strict_route, dns_hijack, mtu, dns_override;
  关于/资源: link buttons (GitHub/Concord), update GEO buttons, about info.
  Any change mutates `ctx.settings` then pushes
  `SettingsChanged { apply: true/false }` (apply=false for pure appearance).
  Appearance changes take effect on the next frame; engine changes trigger
  config re-apply (note: port/TUN changes take effect via reapply; show a
  hint if changed while running).
- **About (G)** — app logo/name/version, "FlClash RS — Rust rewrite of FlClash",
  core info from `snapshot.core` (version/platform), links (FlClash repo,
  Concord), license GPL-3.0, feature/limitations note.

### 5.3 Verification hooks (lead)

- `flclash-rs --data-dir <dir>` isolation; `--minimized`; `--screenshot <dir>`
  automated page tour; `--demo <dir>` scripted screenshots (actions + pages).
- All pages must render without panics with empty snapshot (before core
  connects) and with live data.
- Screenshots go in `docs/screenshots/`; final tour will be run by lead and
  tuned together with page owners.

## 6. Communication

- Use `send_message` to lead when: contract change needed, blocked, a file
  outside your scope must change, or you finish your assigned work.
- Keep messages short: what changed/done, what's blocked, exact file paths.
- Report done only after `cargo check` (and your tests) pass; include how you
  verified and any known gaps.

## 7. Round 2 deltas（遗留问题修复后）

- `EngineSnapshot` 新增 `outbound_probing: bool` 与 `outbound_probe_error: Option<String>`；探测失败不再回落
  「尚未检测」，停止/断开时清空。
- `flclash-core::auto_update::AutoUpdateScheduler`（`poll/complete/in_flight/next_due_at/retain_profiles`）+
  GUI 每 5 秒节流检查；演示/截图模式（`synthetic`/`automation`）不触发。
- `System::privilege`（`status/can_configure_tun/label`）供 TUN 页权限提示行使用；内核故障通过
  `EngineStatus.faults` 展示为仪表盘警告条 + 去重 Warning 通知。
- 配置保存失败：`ShellEvent::ProfileSaveFailed { id, content, error }` → 切回配置页并调用
  `pages::profiles::State::reopen_editor_with_error(&paths, &profiles, id, content, error)`；
  核心侧 `profile::non_mapping_issue` 在写盘前拒绝非映射 YAML（错误信息不含重复前缀）。
- 测试/演示：`cargo test --workspace` 218 非忽略通过；`--screenshot`/`--demo` 支持 `probe-fail [message]`、
  `conn-detail`/`dns-detail`/`confirm-close-all`/`logs-paused`/`logs-cleared`/`locale`/`theme`/`delete-profile` 等；
  交互验证（Xvfb/X11 + xdotool）截图见 `docs/screenshots/28..30`。

## 8. Round 3 deltas（sudo / root 运行支持）

- 新增 `flclash-core::session`（`SudoSession { uid, gid, user, home, runtime_dir, source_dir, applied }`、
  `is_sudo_session()`、`recover_sudo_session()`、`sudo_source_dir()`、`plan_session_env(...)` 等纯函数 +
  9 个单元测试）：`sudo` 启动时（euid 0 或 `FLCLASH_RS_SIMULATE_SUDO=1` 且存在 `SUDO_UID`/`PKEXEC_UID`/`SUDO_USER`）
  仅补未设置项 `XDG_RUNTIME_DIR`、`DBUS_SESSION_BUS_ADDRESS`、`WAYLAND_DISPLAY`、`XAUTHORITY`、`DISPLAY`。
- `crates/flclash/src/main.rs`：启动最早阶段调用恢复；日志 `running as root via sudo for user ...: recovered
  session env [...]`；sudo 且 root 数据目录为空时把 `FLCLASH_SOURCE_DIR` 指向调用用户的
  `~/.local/share/com.follow.clash`（`first_run || sudo_import` 触发导入）；sudo 下 `paths.socket_path =
  <data>/core.sock`、单实例锁/信号 socket 位于数据目录（不与普通用户实例冲突）；无显示环境时打印
  `no graphical display detected ...`；`eframe::run_native` 失败打印 `failed to start the GUI` + 提示；
  `--help` 增加 sudo 说明与 `FLCLASH_RS_SIMULATE_SUDO`。
- `flclash-core::import::import_from_flclash_with(paths, store, allow_existing)`：`allow_existing` 跳过首启守卫，
  用于 root 数据目录已有默认设置但无配置时仍从调用用户导入（`import_from_flclash` 保持原语义）。
- `crates/flclash-gui/src/app.rs`：`sync_autostart` 在 `automation` 或 `is_sudo_session()` 时跳过；
  `AppAction::SetAutostart` 在 sudo 下给出「不会修改开机自启」提示 Toast。
- 验证：`cargo test --workspace` 228 非忽略通过（核心库 144/4 忽略，含 session 9 项；数据流 35；engine_live 2；
  GUI 47）；`cargo check --workspace` 无警告；`cargo build --release -p flclash` 通过；非 root 仿真 sudo
  （`env -i` + `SUDO_*` + `FLCLASH_RS_SIMULATE_SUDO=1`）验证恢复/导入/X11 巡览 7 张/Wayland 交互会话/内核启动/
  无显示提示；截图为 `docs/screenshots/31-sudo-session-simulated.png`。

## 9. Round 4 deltas（Debian 安装包）

- 新增 `packaging/build-deb.sh`（可执行）：构建/复用 release 版 `flclash-rs` 与 concord 内核（默认
  `../FlClash/concord`，`CONCORD_DIR`/`CONCORD_BIN`/`SKIP_BUILD=1`/`ARCH`/`MAINTAINER` 可覆盖），
  组装 `dist/stage-<arch>` 并以 `dpkg-deb --build --root-owner-group` 产出 `dist/flclash-rs_<版本>_<arch>.deb`。
- 打包模板 `packaging/deb/`：`flclash-rs.desktop`（`Exec=flclash-rs`、`Icon=flclash-rs`、
  `Categories=Network`、`StartupWMClass=flclash-rs`、中英文 Name/Comment/Keywords）、`copyright`
  （GPL-3.0-only + 内置 concord 为 GPL-3.0-or-later + GEO 数据来源）、`postinst`/`postrm`
  （刷新 desktop database 与 hicolor 图标缓存，失败不阻塞安装）。
- 安装布局与既有路径解析约定一致：`/usr/bin/flclash-rs`、`/usr/lib/flclash-rs/concord`
  （`discover_core_bin` 的 `exe_dir/../lib/flclash-rs/concord`）、`/usr/share/flclash-rs/{data,fonts,images}`
  （`discover_assets` 的 `exe_dir/../share/flclash-rs`）、`/usr/share/applications/flclash-rs.desktop`、
  `/usr/share/icons/hicolor/{128,256,512}x…/apps/flclash-rs.png`、`/usr/share/doc/flclash-rs/{README.md,copyright}`。
- control：`Package: flclash-rs`、`Version` 取自工作区 `Cargo.toml`、`Architecture` 取自
  `dpkg --print-architecture`、`Depends: libc6 (>= <objdump 求得的最大 GLIBC 符号版本>), libgcc-s1`、
  `Installed-Size` 由 staging 的 `usr/` 统计；目录 0755、文件 0644/可执行 0755；`make` 阶段
  `desktop-file-validate` 校验桌面入口。
- 内核：concord release 构建 —— 脚本默认使用 concord 自身配置（fat LTO + codegen-units=1，本机 4m48s，
  36 MB；也可用 `CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
  CARGO_PROFILE_RELEASE_OPT_LEVEL=2` 覆盖，约 3 分钟 59 MB）；两种产物与 host 的 IPC/协议兼容性均由
  live 脚本验证（31 节点 / 5 分组 Running）。最终包 27 MB（安装占用约 80 MB）。
- 验证：`dpkg-deb --info/--contents` 正常；`dpkg-deb -x` 解包树运行 `--version`/`--help`、合成巡览 7 张、
  真实内核 live 8 张、sudo 仿真恢复 + 导入 + 7 张；`strace` 确认资源实际读取自解包树
  `usr/share/flclash-rs`（GEOIP/GEOSITE/icon.png/JetBrainsMono）。本环境无 root，未执行真实
  `apt install`；未做 GPG 签名与多架构构建。

## 10. Round 5 deltas（特权 helper：普通用户提权安装服务，支持 TUN）

- 新增 crate `crates/flclash-helper`（独立二进制 `flclash-rs-helper`，release 约 680 KB）：
  - `protocol.rs`（属主/协议形状，wire 冻结）：`HELPER_PROTOCOL_VERSION = 1`、头 `x-flclash-helper-protocol`、
    `HELPER_BIN_NAME = "flclash-rs-helper"`、`CORE_BIN_NAME = "concord"`、`HELPER_SOCKET_PATH =
    "/run/flclash-rs/helper.sock"`、`HELPER_RUNTIME_DIR = "/run/flclash-rs"`、`HELPER_UNIT_PATH =
    "/etc/systemd/system/flclash-rs-helper.service"`、`OWNER_UID_ENV = "FLCLASH_HELPER_OWNER_UID"`、
    `OWNER_GID_ENV = "FLCLASH_HELPER_OWNER_GID"`、`CORE_SHA256_ENV = "FLCLASH_RS_CORE_SHA256"`、
    `MAX_BODY_BYTES = 4096`；错误码 `bad_request`/`protocol_mismatch`/`forbidden`/`core_mismatch`/
    `start_failed`/`internal`/`not_found`；`StartRequest { address, token }`（address 必须位于
    `/run/user/<owner_uid>/flclash-rs-core*.sock` 形式；token 32 位十六进制）、`StopRequest { session_id }`；
    HTTP 路由 `GET /ping`、`POST /start`、`POST /stop`；`client.rs` 提供 `HelperClient::{ping, start, stop}`。
  - `hub.rs`（~1430 行）：HTTP/1.1-over-UDS 服务端；`SO_PEERCRED` 校验 `peer uid == owner_uid`（403 消息
    `peer uid <uid> is not the helper owner (uid <owner>)`）、协议头缺失/不匹配 → 400 `protocol_mismatch`、
    Host 白名单、POST `Content-Type: application/json`、body ≤ 4096；socket 0666（权限由 peer 校验兜底）；
    请求超时 2s；SIGTERM 经 `STOP_REQUESTED` 原子标志优雅退出并清理全部内核与 socket；陈旧 socket 在 bind 前
    替换、非 socket 文件永不删除。**修复 flake**：`bind_listener` 探活从 `UnixStream::connect().is_ok()`
    改为 `socket_has_live_peer()`（`PROBE_TIMEOUT = 200ms`；connect 失败→false；写 `GET /ping HTTP/1.1` 后
    `read` 得 `Ok(n>0)` 或 `WouldBlock`/`TimedOut` → 视为存活不抢占，`Ok(0)`/写失败/其它错误 → 视为陈旧可替换）。
  - `linux.rs`（~1319 行）：`install`/`uninstall` 写删 systemd 单元并 `systemctl enable --now` / `disable --now`；
    属主 uid/gid 解析（CLI > `PKEXEC_UID`/`SUDO_UID`/`SUDO_GID` > `id -g`）；**安装安全校验**：helper 可执行
    文件及父目录必须 root 所有且非组/全局可写、已有 unit 属他人时拒绝替换；内核路径发现（显式 `--core` →
    helper 旁 `concord` → `/usr/lib/flclash-rs/concord`）；`--expected-sha` 解析（CLI > 环境 > 编译期
    `option_env!("FLCLASH_RS_CORE_SHA256")`）；`run` 的 socket 默认 `$FLCLASH_RS_HELPER_SOCKET` →
    `/run/flclash-rs/helper.sock`。
  - `core.rs`（~865 行）：会话表；`POST /start` 前校验 core SHA-256（不匹配 `core_mismatch`）；生成 32 位 hex
    `session_id`；`Command::new(core).arg(address)`，stdin 管道写令牌、stderr 捕获转发为 `[concord] <line>`，
    cwd=core 所在目录；`pre_exec`：`setresgid(owner_gid, 0, 0)` + `setresuid(owner_uid, 0, 0)`（真实
    uid=gid=属主、euid=root）；`process_group(0)` 使 SIGTERM 能终止整棵进程树；内核退出即回收；ETXTBSY 重试
    （20×10ms，刚替换的 core 可能被写打开）。
  - `main.rs`（~483 行）：CLI `flclash-rs-helper [run|install|uninstall|version|help]`（无子命令 = run）；
    `--version` → `flclash-rs-helper 0.1.0`；未知参数 stderr + exit 2；`run` 支持 `--socket`、`--owner-uid`、
    `--owner-gid`、`--core`、`--expected-sha`；`install`/`uninstall` 支持 `--owner-uid`、`--owner-gid`、
    `--unit-dir`、`--no-systemctl`。日志行：`listening on <socket> as owner <uid>:<gid> (core <path>, sha256
    <16hex>…, euid=<euid>)`、`started core session=<id> pid=<pid> address=<addr>`、`stopped core session=<id>
    pid=<pid> (terminated=<bool>)`、`shutting down: stopped <n> core session(s), removed socket=true`。
  - `tests/helper_run.rs`（~1355 行，8 项）：CLI/version/help/usage 错误；install 非 root 报错 + 非 root
    `--unit-dir` uninstall 幂等；core 缺失/SHA 不匹配拒绝；HTTP ping/头/404/400 响应与 socket 0666；
    start/stop/重复地址/未知 stop/term-trap/SIGTERM 清理；非属主 403；二次 helper 拒绝、陈旧 socket 替换、
    非 socket 不删、嵌套目录创建。`cargo test -p flclash-helper` → 69 项（库 52 + 主程序 9 + 集成 8）全过。
- `crates/flclash-core/src/helper.rs`：`HelperState { NotInstalled, InstalledNotRunning, Running }`、
  `HelperStatus { state, version, socket, unit, binary, core_sha256, can_use, .. }`（含 `can_use()`/
  `can_configure_tun()` 等）；`status()` 探测 socket `GET /ping` + unit 文件；`install()`/`uninstall()` 经
  `run_elevated`（`FLCLASH_RS_HELPER_ELEVATE` → `pkexec` → `sudo -n`）并返回失败提示（含手动命令
  `sudo <helper> install`）；`socket_path()`/`unit_path()`/`helper_bin()` 支持环境覆盖
  （`FLCLASH_RS_HELPER_SOCKET`/`FLCLASH_RS_HELPER_UNIT`/`FLCLASH_RS_HELPER`）；`sha256_file_cached`。
- `crates/flclash-core/src/core_process.rs`：`spawn` 在 `helper::status()` 为 `Running`、地址通过
  `validate_address`、core sha 与 helper 一致时走 `HelperClient::start`（`HELPER_START_TIMEOUT = 10s`）并记录
  `[engine] starting core via privileged helper (pid=<pid>, session=<id>)`；否则记录
  `[core] helper not used: <reason>; starting core directly` 直接拉起。`terminate()`：helper 模式下
  `POST /stop`（`HELPER_FAILURE_STOP_TIMEOUT = 3s`），helper `Unavailable` 时回退本地 SIGTERM/SIGKILL；
  `Drop` 仅 best-effort `POST /stop`（`HELPER_DROP_STOP_TIMEOUT = 200ms`），**不删除 socket 文件**（避免旧会话
  延迟 Drop 误删新会话 socket 的竞态；socket 清理只在 terminate 与下次 spawn 的陈旧清理中进行）。
  `engine.rs`：`start_session`/`cmd_disconnect`/`shutdown_session` 等清理路径兼容 helper 模式；`cmd_reapply`
  仍只 hot-reload 配置；需要重起内核的操作用 `disconnect()` + `apply_profile(id, true)`。
- `crates/flclash-core/src/session.rs` 不变；`engine.rs` 的 `passive`/probe 状态等沿用。
- `crates/flclash-gui/src/app.rs`：`App` 新增 `helper: HelperStatus`、`helper_busy: bool`（启动时
  `helper::status()`，后台轮询线程每 2s 更新并发送 `ShellEvent::HelperStatus`）；`AppAction::{InstallHelper,
  UninstallHelper}`；`PageCtx` 传递 `helper`/`helper_busy`；`start_helper_op` 在 `spawn_blocking` 中执行安装/
  卸载并等待 helper 就绪（安装成功后最多 40×100ms 轮询 `can_use()`），完成后发 `ShellEvent::HelperOpDone
  { install, ok, message }`；处理：刷新 `helper` 状态、ok 时若安装且 `can_use()` 且引擎运行 →
  `engine.disconnect()` + `apply_profile(id, true)`（重起内核托管到 helper），卸载且引擎运行 → 同路径重起
  （回落直接内核；若内核已被 helper 停止则保持停止态），Toast 成功/失败（失败含原因与手动命令提示）。
- `crates/flclash-gui/src/pages/settings/tun.rs`（ui-pages-3）：TUN 顶部「特权服务」卡片（`helper_card`）：
  未安装/已启用·内核由特权服务以 root 权限启动/已安装未运行三态；安装/卸载按钮（忙碌禁用、安装按钮
  primary + 盾牌、卸载 tonal + 垃圾桶）；缺失 helper 可执行文件时的说明；手动命令脚注；`privilege_row`
  在 `helper.can_use()` 时显示「当前权限：普通用户 · 通过特权服务运行内核，TUN 可用」为 success 色，
  否则显示 warning 提示行。
- `crates/flclash-helper` 构建：`FLCLASH_RS_CORE_SHA256=<release concord sha> cargo build --release -p
  flclash-helper --bin flclash-rs-helper`（`packaging/build-deb.sh` 在打包时自动固定内核 SHA-256 并内置
  `/usr/lib/flclash-rs/flclash-rs-helper`；control 增加 `Recommends: pkexec, systemd` 与 helper 描述；
  `postrm` 停用并删除 `flclash-rs-helper.service` 并 `daemon-reload`）。
- 验证：`cargo test --workspace` 全绿 —— 321 非忽略通过（core lib 153/4 忽略；flows 35；engine_live 2；
  helper_flow 1；gui 61；helper lib 52 + main 9 + helper_run 8）；`cargo check --workspace --all-targets`
  无警告；release 构建 app 32.6 MB / helper 680 KB（28.9s / 5.7s）；deb 27,820,084 字节（sha256
  `80470dc1113564f4c1896a3ba98c40fcbacb95992ee082f17d7cfb4b501514ab`，Installed-Size 82,760，含 helper
  与内核 36.7 MB）；解包树验证 `--version`/`--help`、`flclash-rs-helper --help`、`desktop-file-validate`、
  合成巡览 7 张、**helper E2E**（解包树 helper 守护进程 + 应用，`[engine] starting core via privileged
  helper`，内核来自解包树，31 节点/5 分组 Running，live 5 张，无残留内核）；Xvfb 交互验证安装/就绪/重启/
  TUN 开关/卸载/回落/提权失败；helper 截图 `32`–`38` 共 7 张（docs/screenshots 现 38 张）。
- 已知缺口：真实 `systemctl`/root 安装与真实 TUN 设备创建未在本机执行（无免密 sudo；以非 root 测试模式 +
  `--elevate` 钩子 + 解包树 E2E + 单元测试/FakeRunner 覆盖）；`POST /stop` 在内核已自行退出时可能返回
  `stopped:false`（宿主容忍）；helper 未做请求级审计日志；源码树直接 `install` 会被安全校验拒绝（需 deb
  安装或 root 所有且不可写目录）。

## 11. Round 6 deltas（helper 自动切换修复 + 真机 TUN 验证）

- **问题**（用户桌面实测）：安装 `.deb` 并以普通用户启动应用（自动运行直接拉起内核）后，在「设置 → TUN」点击
  「安装特权服务」：helper 服务与 socket 正常启动、卡片显示「已启用」，但旧内核（安装前启动、无 root/caps）仍
  在跑，TUN 仍报 `Operation not permitted`；应用内 `HelperOpDone` 触发的「断开并重启内核」在真实 pkexec 路径下
  未发生。已确认 helper 启动内核机制本身正确（真实 root helper 下内核 `Uid: 1000 0 0 0`、`CapEff=000001ffffffffff`）。
- **`crates/flclash-gui/src/app.rs`**：
  - `App` 新增 `helper_was_running: bool`（`App::new` 初始化为 `initial_helper.can_use()`）。
  - 模块级纯函数 `helper_transition_action(was_usable, is_usable, core_running) = !was_usable && is_usable &&
    core_running`；`helper_op_respawn(install, ok, was_usable, is_usable, core_running)`：`!ok || !core_running
    → false`；install → `is_usable && !was_usable`；uninstall → true（与轮询边沿去重）。
  - `sync_helper_transition()`（`logic()` 中跟在 `first_tick` 后调用）：取 `helper::status().can_use()` 与
    `helper_was_running` 比较并更新后者；`synth` 跳过；边沿命中时记录
    `[flclash-rs] privileged helper became available; restarting the core through it`，
    `engine.disconnect()` + `engine.apply_profile(current_profile_id, true)`，Info Toast
    「特权服务已就绪，正在经特权服务重启内核 / Privileged helper ready; restarting the core through it」。
  - `ShellEvent::HelperOpDone`：先记 `was_running = self.helper_was_running`，刷新 `helper` 与 `helper_was_running`；
    日志 `[flclash-rs] privileged helper install={install} ok={ok}: {message}`；`respawn = helper_op_respawn(…)`；
    ok 且 respawn → `disconnect` + `apply_profile`；install 成功但未就绪 → Warning Toast「特权服务已安装，服务
    尚未就绪；就绪后会自动切换内核」；成功/失败 Toast 同前。
  - `start_helper_op`：spawn_blocking 内记录 `[flclash-rs] privileged helper install={install} command
    succeeded|failed: {message}`；安装成功后仍轮询 `helper::status().can_use()` ≤4s。
  - 新增 `#[cfg(test)] mod helper_transition_tests` 4 项（切换/去重/卸载/未就绪）。
- **验证**：
  - `cargo test --workspace` 全绿 —— **325 非忽略通过 / 11 ignored**（core lib 153 + 4 ignored；data_live 0/6；
    flows 35；engine_live 2；engine_probe 0/1；helper_flow 1；gui **65**；helper lib 52 + main 9 + helper_run 8）。
  - 自动切换 E2E（`/tmp/trans-e2e`，debug bin，`--data-dir` + 自定义 socket，先用直连 core，之后外部启动
    `flclash-rs-helper run --socket …`）：app 日志 `privileged helper became available; restarting the core
    through it` → `[engine] starting core via privileged helper (pid=1362552, session=…)`；helper 日志
    `started core`；stop-engine 后 `stopped core (terminated=true)`；内核父进程由 app 变为 helper。
  - 安装去重 E2E（`/tmp/install-e2e`，fake-elevate 钩子，xdotool 点击 设置→TUN→安装特权服务）：仅一次
    `[engine] starting core via privileged helper`（且无 `became available` 行）；helper `started core` 一次。
  - **真机 TUN**（用户桌面已安装的 root helper，`/run/flclash-rs/helper.sock`，`euid=0`；`/tmp/tun-e2e`：
    tunEnable=true、auto-route=false、auto-detect-interface=false、dns-hijack=[]、mixedPort 17899、dns 11059）：
    `[engine] starting core via privileged helper`；journal/NetworkManager 记录 `(FlClash): new Tun device` …
    `activated`（19:38:55）与 `removed`（19:39:03）；仪表盘 Running 无「部分服务未生效」故障条；
    `/etc/resolv.conf` sha256 与路由未变；无残留进程。
- **打包/文档**：`cargo build --release -p flclash` 24.2s → 32.6 MB（`13afbfe2…`）；deb 重建
  `SKIP_BUILD=1 packaging/build-deb.sh` → 27,824,642 字节，sha256
  `133137a18eddcd4353c28814dbf264278b3cb0052bc08aa67dac25745552210c`，Installed-Size 82,776（app 32,639,520 B、
  helper 680,216 B、core 36,712,152 B 不变）；解包 `/tmp/deb7/root` 验证 `--version` / helper `--version` /
  合成巡览 7 张 EXIT=0、包内 README 含第五轮内容。README 新增「第五轮修复」章节、截图 38→40
  （`39-helper-auto-switch`、`40-tun-live-working`）、验证结果/已知限制更新；代码 64 个 `.rs` 44,972 行
  （源码 39,631 + 测试 5,341）。
- **已知缺口**：真实 `sudo` 运行仍未直接执行；helper `install`/`uninstall` 的真实 `systemctl` 路径由用户在桌面
  执行成功（journal 确认），本机自动化仍为 FakeRunner/`--unit-dir`/非 root 测试模式；helper 无请求级审计日志。

## 12. Round 7 deltas（helper 状态式切换修复：第二轮「已安装 helper 仍无 TUN 网卡」）

- **用户二次反馈**：升级并安装 helper 后，`ip a` 仍看不到 TUN 网卡；仪表盘 Running + TUN EPERM 故障条。
- **根因**：
  1. Round 6 的「轮询边沿切换」在 helper 就绪时引擎尚未进入 Running（自动运行 `apply_profile` 进行中）会
     消耗掉 false→true 边沿（`helper_was_running` 被置 true、`helper_op_respawn` 因 `core_running=false`
     返回 false），之后引擎 Running 也不再切换 → 直连无权限内核持续运行。用户 19:43 会话实测符合：app 1368180
     19:43:09 启动时 helper 不可用（旧包 postrm 19:43:03 删了服务）→ 19:43:10 直连内核 1368238；19:43:22
     helper 1369653 就绪、`install=true ok=true`；之后无 `starting core via privileged helper` / `became
     available` 日志，helper 无 `started core`。
  2. 旧 deb `postrm` 对 `upgrade` 也停用并删除 helper 服务（用户 `apt install` 新包时旧包 postrm 19:43:03
     停掉 helper 1356277 并删 socket/unit），导致升级后首次启动必然先回退直连内核。
- **修复（状态式同步，取代 Round 6 的边沿式）**：
  - `crates/flclash-core/src/model.rs`：`EngineSnapshot` 新增 `pub core_via_helper: bool`（`#[derive(Default)]`
    自动 false）；`crates/flclash-core/src/engine.rs` `start_session` 在 spawn 后置
    `core_via_helper = core.is_helper_managed()`，并在 `Shared::shutdown`、`cmd_disconnect`、`abort_start`、
    `shutdown_session`、`cmd_stop`、exit monitor、`start_session` 开头等所有重置点归零；`tests/helper_flow.rs`
    断言 `core_via_helper` 为 true。
  - `crates/flclash-core/src/core_process.rs`：`CoreProcess::is_helper_managed(&self) -> bool`（`helper.is_some()`）；
    `request_helper_stop` 校验失败时 `eprintln!("[engine] ignoring helper stop for session …")`。
  - `crates/flclash-core/src/helper.rs`：新增 `pub fn address_supported(socket: &Path, owner_uid: u32) -> bool`
    （接受 `/run/user/<uid>/flclash-rs-core*.sock` 与同目录 pid 后缀 socket，拒绝 `..`/非属主目录）；
    `helper::tests::address_supported_accepts_runtime_sockets_and_rejects_other_paths`。
  - `crates/flclash-gui/src/app.rs`：删除 `helper_was_running`/`helper_transition_action`/`helper_op_respawn`；
    新增 `pub enum HelperSwitch { None, ToHelper, ToDirect }`、`pub fn helper_switch_action(helper_usable,
    helper_was_usable, core_running, core_via_helper) -> HelperSwitch`（`ToHelper = helper_usable && core_running
    && !core_via_helper`；`ToDirect = !helper_usable && helper_was_usable && core_via_helper`）、
    `const HELPER_SWITCH_TIMEOUT = 20s`、`App` 字段 `helper_was_usable: bool`、`helper_switch_pending:
    Option<Instant>`、`fn sync_helper_transition(&mut self, ctx)`（每轮 `logic()` 中 `sync_autostart` 之前执行：
    更新 `helper_was_usable`；命中且非 pending 时记日志 `privileged helper is usable while a directly started
    core is running; restarting the core through it` / `privileged helper became unavailable; leaving the
    current core as it is`，`ToHelper` → `disconnect()` + `apply_profile(id, true)`，`ToDirect` → `disconnect()`
    并 Info Toast「特权服务已不可用，内核已停止；重新连接将回退为普通内核」；成功发起切换后记录 pending 时间
    戳，20 秒内不重复；`HelperOpDone` 只更新 `helper_busy=false`、`helper=status()`、`helper_was_usable` 与
    Toast（成功未就绪 → Warning「特权服务已安装，服务尚未就绪；就绪后会自动切换内核」；失败 → Error），
    不再直接重启内核）；`demo.rs` 的 `EngineSnapshot` 字面量补 `core_via_helper: false`。
  - `crates/flclash-gui/src/demo.rs`：初始量补字段。
  - 单测：`helper_transition_tests` 重写为 4 项（running+helper 可用+直连内核 → ToHelper；已是 helper 内核 →
    None；helper 失联+helper 内核 → ToDirect；引擎未运行 → None）；GUI 65 通过。
  - 打包：`packaging/deb/postrm` 改为 `case "${1:-}" in remove|purge|disappear) …systemctl disable --now +
    rm unit + daemon-reload ;; esac`；`packaging/deb/postinst` 在 unit 存在时
    `systemctl try-restart flclash-rs-helper.service`（`|| true`）。
- **验证（debug bin 20:00 构建，用户桌面真实 root helper 1369653）**：
  - 测试 A（`/tmp/fixA-e2e`，运行中安装，fake-elevate 立即就绪）：`privileged helper is usable while a directly
    started core is running; restarting the core through it` → `[engine] starting core via privileged helper
    (pid=1377729, session=7d7df11a…)`；旧直连内核被替换；单次重启；退出无残留。
  - 测试 B（`/tmp/fixB-e2e`，fake-elevate 延迟 6 秒起 helper）：`install=true ok=true` 后先捕获
    `fixB-01-not-ready.png`（卡片「已安装但未运行」+ Warning Toast），随后 `[engine] starting core via
    privileged helper (pid=1378357, session=ff6c2959…)`（父进程=helper 1378332）；无重复重启；退出后 helper
    `stopped core`。
  - 测试 C（`/tmp/fix-tun-e2e`，真实 root helper + TUN 开、`auto-route=false`、`auto-detect-interface=false`、
    `dns-hijack=[]`、`mixedPort=17890`、dns 11056；debug bin）：`[engine] starting core via privileged helper
    (pid=1378658, session=49550e50…)`；`ip -o link` 出现 `FlClash`（`<POINTOPOINT,MULTICAST,NOARP,UP,LOWER_UP>
    mtu 1500 qdisc mq state UNKNOWN … link/none`）于 20:02:14；内核 `Uid: 1000 0 0 0`、`Gid: 1000 0 0 0`、
    `CapPrm/CapEff=000001ffffffffff`；截图 `/tmp/cap-fixTun/tun-running.png` 无故障条；退出后 `FlClash` 移除、
    宿主路由未变。
  - 旧已装 release 回归（`/usr/bin/flclash-rs` sha `13afbfe2306b1380dcb7…`，19:40 构建）：使用运行中的真实
    helper 重启应用 → `[engine] starting core via privileged helper (pid=1381494, session=97be0326…)`、核心
    父进程=help 1369653、`FlClash` 20:03:47 出现、退出后移除、无残留 → **重启应用即可让 TUN 生效**。
  - `cargo test --workspace`：**326 非忽略通过 / 11 ignored**（core lib 154 + 4 ignored；flows 35；engine_live 2；
    helper_flow 1；gui 65；helper lib 52 + main 9 + helper_run 8；`cargo check --workspace` 无警告）。
- **打包/文档**：`cargo build --release -p flclash` 26.9s → `target/release/flclash-rs` 32,631,456 B（sha256
  `dc58a4441bcfed6f…`）；`SKIP_BUILD=1 packaging/build-deb.sh` → `dist/flclash-rs_0.1.0_amd64.deb` 27,839,052 B
  （sha256 `761f418d0cd5b6b0b15d84d90344e632c8fc2a266a889f650d9c5163368b0a84`，Installed-Size 82,772；app
  32,631,456 B、helper 680,216 B、core 36,712,152 B）；解包 `/tmp/deb8` 校验 `--version`、包内 README 含
  第五轮/326/41 张、postrm 升级守卫存在。README 第五轮章节重写为状态式修复与三组验证、截图 40→41
  （`39-helper-auto-switch`、`40-helper-not-ready`、`41-tun-live-working`）、打包/验证/已知限制同步；代码 64 个
  `.rs` 45,031 行（源码 39,690 + 测试 5,341）。
- **已知缺口**：用户真机复测（新 deb）待确认；从旧版 `.deb`（≤19:40）升级时旧包 `postrm` 仍会删 helper，
  需重新安装一次（新包升级不再丢失）；真实 `systemctl` 路径仍由用户桌面执行，本机为 FakeRunner/非 root 测试
  模式覆盖。

## 13. Round 8 deltas（关闭按钮修复：默认 X11/XWayland 后端 + Wayland 回退最小化 + 启动隐藏修复）

- **用户反馈（m04902）**：「主窗口点右上角关闭按钮主窗口界面不会关闭」（Wayland 会话，Ubuntu 26.10 /
  GNOME，`XDG_SESSION_TYPE=wayland`、`WAYLAND_DISPLAY=wayland-0`、`DISPLAY=:0`、XWayland 3840×2400、
  scale 2.0、gnome-shell 提供 StatusNotifierWatcher）。
- **根因**：winit 0.30 Wayland 后端 `set_visible` 为空操作（`wl_window`）、`set_minimized(false)` 忽略、
  `focus_window()` 空；`close_requested` 实际已走隐藏分支（日志 `minimized to tray`），但
  `ViewportCommand::Visible(false)` 在 Wayland 原生后端不生效 → 窗口始终可见。另发现 eframe 0.38 首帧后
  无条件 `window.set_visible(true)`（`epi_integration.rs:454`），覆盖 `with_visible(false)`，导致
  `--minimized`/`silentLaunch` 启动隐藏失效。
- **修复**：
  - `crates/flclash/src/main.rs`：新增 `FLCLASH_RS_NATIVE_WAYLAND`（`--help` 环境变量列出）；`DISPLAY`
    存在且未强制原生 Wayland 时移除 `WAYLAND_DISPLAY`/`WAYLAND_SOCKET` 走 X11/XWayland（交互与自动化均
    如此），日志 `[flclash-rs] using X11/XWayland backend (Wayland cannot hide/restore windows; set
    FLCLASH_RS_NATIVE_WAYLAND=1 to force native Wayland)`；automation 时另打
    `[flclash-rs] automation: preferring X11/XWayland backend for reliable frames`。
  - `crates/flclash-gui/src/app.rs`：`App` 增 `wayland: bool`（`native_wayland_backend()`，检测
    `WAYLAND_DISPLAY`/`WAYLAND_SOCKET`）；新增 `pub enum CloseAction { Hide, Minimize, Quit }`、
    `pub fn close_action(can_hide, native_wayland)`（`!can_hide → Quit`；原生 Wayland → `Minimize`；
    否则 `Hide`）、`fn wayland_env(wayland_display, wayland_socket) -> bool`；关闭钩子改为按 `close_action`
    分支（`Hide`：`CancelClose`+`Visible(false)`+`hidden=true`+日志 `minimized to tray`；`Minimize`：
    `CancelClose`+`Minimized(true)`+`hidden=true`+日志 `minimized to tray (native Wayland: window minimized,
    restore from the taskbar)`；`Quit`：`quitting=true`）；`show_window()` 在 `was_hidden && wayland` 时打
    日志 `show request on native Wayland cannot unminimize the window; restore it from the taskbar`；
    新增 `pub enum StartupVisibility { Show, Hide, Minimize }`、`pub fn startup_visibility(tray_present,
    native_wayland)`（无托盘 → `Show`；原生 Wayland → `Minimize`；否则 `Hide`），`first_tick` 对
    `options.minimized` 首帧后显式 `Visible(false)`/`Minimized(true)` 并打日志 `started minimized to tray` /
    `started minimized (native Wayland: restore from the taskbar)`（修复 eframe 首帧强制显示）；
    新增 `close_action_tests` 5 项（含 `started_minimized_hides_on_x11_minimizes_on_wayland_and_shows_without_tray`）。
  - 无其他模块改动；`engine`/`helper` 状态式切换逻辑不变。
- **验证**：
  - 单测：gui 70 通过（65 + `close_action_tests` 5）；`cargo test --workspace` **331 非忽略通过 / 11 ignored**
    （core lib 154+4 ignored；flows 35；engine_live 2；helper_flow 1；gui 70；helper lib 52 + main 9 +
    helper_run 8）；`cargo check --workspace` 无警告。
  - Xvfb :5（1600×1000）+ `xdotool`：A `minimizeOnExit=true` 点关闭 → `minimized to tray`、`IsUnMapped`、
    进程存活；第二实例 → `another instance is already running; signalled it to show`、`IsViewable`；
    B `minimizeOnExit=false` → 进程退出（慢速点击；快 `click 1` 偶发输入丢帧为 xdotool 伪影）；
    C `--minimized` → `started minimized to tray`、`IsUnMapped`，第二实例恢复 `IsViewable`；
    D `WAYLAND_DISPLAY=wayland-0 DISPLAY=:5` → 日志显示选 X11/XWayland 后端，窗口开在 :5，点关闭隐藏。
  - 真机 XWayland（用户桌面 `:0`，scale 2.0）：`DISPLAY=:0` 启动（自动移除会话 `WAYLAND_DISPLAY`）→
    窗口 `0x1000004 "FlClash RS"` 几何 `2560x1720+640+340`（逻辑 1280×860）；`xdotool` 点击「代理」
    （逻辑 85,132 → 物理 810,604）切页生效；点击关闭（逻辑 1250,22 → 物理 3140,384）→
    `[flclash-rs] minimized to tray`、`IsUnMapped`。教训：`xdotool windowclose` 会绕过正常关闭路径导致
    winit X11 panic（测试伪影，非产品问题）。
- **打包/文档**：`cargo build --release -p flclash --bin flclash-rs` 24.94s → `target/release/flclash-rs`
  32,633,248 B（sha256 `bfca7c731a511e28…`）；helper release 未变（680,216 B，`4f854ffc…`，pin core
  `e9a6715a…`）；`SKIP_BUILD=1 packaging/build-deb.sh` → `dist/flclash-rs_0.1.0_amd64.deb`
  27,845,068 B（sha256 `1fe8bcd94a87d2be8a848759b5550c99bbca7c777b8581f0c5ffc2571d4ff72d`，
  Installed-Size 82,784；app 32,633,248 B、helper 680,216 B、core 36,712,152 B）；解包 `/tmp/debchk` 校验
  `--version`（0.1.0）、`flclash-rs-helper --version`（0.1.0）、新二进制字符串
  （`started minimized to tray`、`FLCLASH_RS_NATIVE_WAYLAND`、`using X11/XWayland backend`）、包内 README
  含第六轮/331/41 张。README 新增「第六轮修复」章节、env 表 `FLCLASH_RS_NATIVE_WAYLAND`、对应关系与已知
  限制更新；代码 64 个 `.rs` **45,188 行**（源码 39,847 + 测试 5,341）。注：包内 README 的 deb 大小/sha 为
  打包前一次构建的数值（自引用无法固定点），以仓库 README 与 `dist` 为准。
- **已知缺口**：原生 Wayland 后端下关闭=最小化、托盘「显示窗口」/单实例唤醒无法恢复窗口（winit 限制，
  需从任务栏恢复），仅单测覆盖未做交互验证；托盘图标菜单点击未逐项自动化；真实 `xdotool windowclose`
  非人工关闭路径（产品关闭走标题栏按钮已验证）。

## 14. Round 9 deltas（原生 Wayland 恢复兜底：xdg_activation 请求用户注意）

- **触发**：用户 m05468 引用上一轮答复末尾「这是 winit Wayland 后端的固有限制」后问「有解决办法吗」——
  即询问**原生 Wayland 会话**下（不走 XWayland）如何恢复被最小化的窗口。
- **调研结论**（mutter sparse clone `/tmp/mutter-src`、GNOME Shell 51 `windowAttentionHandler.js`、winit
  0.30.13 / egui-winit 0.38.1 源码）：
  - xdg-shell 无「取消最小化/重激活」客户端请求；winit Wayland `set_visible`/`set_minimized(false)`/
    `focus_window` 均为空操作，`set_maximized` 在 mutter 中也不取消最小化（`meta_window_set_maximize_flags`
    无 unminimize 路径）。
  - `xdg_activation_v1.activate(token, surface)` 在 mutter 中经 `maybe_activate()`：仅当 token 本地且
    `token_can_activate()`（需 seat + 与 keyboard grab 或 seat grab 匹配的 serial）才
    `meta_window_activate_full`（→ `unminimize_window_and_all_transient_parents`）；否则
    `meta_window_set_demands_attention()`。winit 的 `request_user_attention`（Wayland）自建 token 且只
    `set_surface`、不 set_seat/set_serial → 必走 demands-attention。
  - `meta_window_set_demands_attention()` 对 `window->minimized` 直接 `obscured = TRUE` 并发
    `window-demands-attention`；GNOME Shell `WindowAttentionHandler` 在窗口未聚焦且非 skip-taskbar 时发
    message tray 通知（标题=应用名，正文=“%s” is ready），点击 → `WindowAttentionSource.open()` →
    `Main.activateWindow(window)` → 激活并取消最小化。开启勿扰模式时可能只在通知中心显示。
  - 其他尝试：`org.gnome.Shell.Screenshot` D-Bus 被拒（AccessDenied）无法自动截屏验证通知；第二实例的
    `XDG_ACTIVATION_TOKEN` 无法在已存在窗口上复用（winit 不暴露 xdg_activation，`with_activation_token`
    仅窗口创建时）；GTK `gtk_widget_hide()` 可在 Wayland 隐藏（客户端侧），但需换 GTK 栈，成本高未采用。
- **修复**（`crates/flclash-gui/src/app.rs`）：
  - `show_window()`：`self.wayland` 时总是追加 `ViewportCommand::RequestUserAttention(
    egui::UserAttentionType::Informational)`（不再仅在 `was_hidden` 时）；`was_hidden` 时日志改为
    `[flclash-rs] show request on native Wayland cannot unminimize the window; requested user attention
    (click the notification or use the taskbar to restore it)`（原日志为 `...; restore it from the
    taskbar`）。X11/XWayland 路径不变（不请求注意）。
  - `first_tick`：`StartupVisibility::Hide`/`Minimize` 分支补 `self.hidden = true`（`--minimized` 启动后
    的首次 show 请求可按 `was_hidden` 记录日志并请求注意）。
- **验证**：
  - `cargo test --workspace`：**331 非忽略通过 / 11 ignored**（gui 70，含 `close_action_tests` 5 项）；
    `cargo check --workspace` 无警告（无新增单测：`show_window` 依赖 egui `Context`，纯函数逻辑未变）。
  - 协议层实测（真机原生 Wayland，`FLCLASH_RS_NATIVE_WAYLAND=1`，fixture `/tmp/way-close`，`WAYLAND_DEBUG=1`
    时间戳日志 + 第二实例触发 show）：两次运行（20:47:28.421 与 20:48:04.137）日志均出现
    `show request on native Wayland cannot unminimize the window; requested user attention (...)`，同时刻
    Wayland 协议依次出现 `xdg_activation_v1#15.get_activation_token` → `set_surface(wl_surface#27)` →
    `commit` → `xdg_activation_token_v1#108.done("…_TIME0")` → `activate("…", wl_surface#27)` → `destroy`；
    第二实例日志 `another instance is already running; signalled it to show`、退出码 0。
  - 对照实验（无 show 请求的 `--minimized` 启动）：窗口 map 后约 3.2s 合成器仍会发一次
    `configure(1280,800,array[4])`（mutter `SUSPEND_HIDDEN_TIMEOUT_S=3` 隐藏窗口挂起机制），随后仅渲染 1 帧；
    与 show 请求无关（无激活 token 时不恢复窗口）。
  - GNOME 通知弹窗与「点击通知恢复」无法自动验证（截图 D-Bus 被拒），机制依据 mutter/GNOME Shell 源码与
    协议层日志；需在桌面手动点一次确认。
- **打包/文档**：`cargo build --release -p flclash --bin flclash-rs` 24.64s → `target/release/flclash-rs`
  32,633,248 B（sha256 `8c0e5f522d1b602d…`）；helper/core 未变（helper 680,216 B `4f854ffc…`，core
  36,712,152 B `e9a6715a…`）；`SKIP_BUILD=1 packaging/build-deb.sh` → `dist/flclash-rs_0.1.0_amd64.deb`
  27,845,826 B（sha256 `8ef74eb924b3e2c9cdafaec8902e81dc1f4f92e8e7a87e6af7d1adc43fbdf554`，
  Installed-Size 82,784；app 32,633,248 B、helper 680,216 B、core 36,712,152 B）；解包 `/tmp/deb9/root` 校验
  `--version`（0.1.0）、`flclash-rs-helper --version`（0.1.0）、`desktop-file-validate` OK、二进制含
  `requested user attention` 字符串、包内 README 含第六轮/331/41 张/恢复兜底说明。README 更新：功能概览、
  第六轮章节（回退与恢复兜底、协议层验证、未覆盖）、env 表 `FLCLASH_RS_NATIVE_WAYLAND`、已知限制、deb/release
  数值。注：包内 README 的 deb 大小/sha 为打包前一次构建的数值（自引用无法固定点），以仓库 README 与
  `dist` 为准。代码 64 个 `.rs` **45,200 行**（源码 39,859 + 测试 5,341）。
- **已知缺口**：GNOME 通知弹窗/点击恢复未自动验证（需 DND 关闭；勿扰模式可能只进通知中心）；托盘图标菜单
  点击未逐项自动化；默认 XWayland 路径仍是完整方案（隐藏/恢复/`--minimized` 全可用）。

## 15. Round 10 deltas（连接后关闭再打开一直显示「正在连接」：watch 打开预算 + 应用失败置 Failed + 诊断日志）

- **触发**：用户 m05875 报告「连接正常以后，关闭软件重新打开以后，一直显示正在连接，无法连接」+ 两张截图
  （`2026-12-17 22-25-34.png` 仪表盘「连接中 + v0.1.0」+「断开连接」+「引擎已停止」+「尚未加载代理组」；
  `2026-12-17 22-25-22.png` 代理页「正在连接核心…」）。
- **现场数据**（用户数据目录 `~/.local/share/flclash-rs`、journal、helper）：
  - 22:22 会话（失败）：app 1419305 启动 22:22:34.481，`[engine] starting core via privileged helper
    (pid=1419354, session=593ca31e70a07afc5d53b80fc52487f2)` 22:22:37.449；`minimized to tray` 22:25:36.624；
    core `exited on its own (exit status: 0)` 22:25:43.295；app scope 结束 22:25:43.431（CPU 15.197s /
    wall 3min8.9s）。**期间无 config.yaml 写入、无 TUN 创建、无任何 `[engine] open watch … failed` /
    `应用配置失败` 错误行**。快照 `connected=true`（`core.hello`/`core.init` 已通过）而 `engine.state` 仍
    Created/Initialized → `conn_state` = Connecting。
  - 22:21 会话（前一次）：app 1419011 22:21:07.390；core 1419068 22:21:26.881；**TUN `FlClash` 创建
    22:22:05.814（core 启动后 38.9s）**、activated 22:22:05.856；**TUN 移除 22:22:15.994（10.2s 后）**；
    config.yaml mtime 22:22:19.947；helper `stopped core 1419068 (terminated=true)` 22:22:27.238；app 结束
    22:22:27.317。20:52 会话（20:49 构建）同样无 TUN、52s 后退出；20:34 会话（20:30 构建）core→TUN 28.4s。
  - 本机对照（真实数据目录 + 真实 root helper + 桌面 `:0`，`FLCLASH_RS_CAPTURE_DIR` 截图）：点「连接」→ core
    1426391 22:47:55.273、TUN 22:47:55.293、config mtime 22:47:55 → <1s；多轮复现（启动后立即点连接、断开→重连、
    托盘退出→重启、关闭到托盘→再次启动、TUN 全开）均 <1s 正常 —— **未能复现用户现场**。
- **根因/加固点**（`crates/flclash-core/src/{ipc,engine}.rs`）：
  - `start_session` 在 `core.init` 成功后立即置 `connected=true`，随后**串行**打开 7 个 watch
    （`engine.state`/`events.watch`/`traffic.watch`/`proxy.watch`/`connection.watch`/`log.watch`/`dns.watch`），
    每个 `open_watch` 用 `DEFAULT_CALL_TIMEOUT=120s`；`apply_inner` 无整体超时，worker 单线程串行 —— 任一
    `open_watch` 被内核拖住即卡住数分钟，期间「断开连接」等命令排队；失败路径只 `report` 不更新
    `engine.state` → 失败后仍显示「连接中」。
  - **watch 打开预算**：`ipc.rs` 新增 `open_watch_timeout(method, params, timeout)`（`open_stream_raw` 接
    超时参数；`open_watch` 仍 120s）；`engine.rs` 新增 `WATCH_OPEN_TIMEOUT=3s`、`WATCH_OPEN_BUDGET=8s`、
    `WATCH_REOPEN_TIMEOUT=10s`；`open_watches` 用共享截止时间逐个打开（单个 `min(3s, 剩余预算)`），超预算者
    `eprintln!`（`[engine] skipping watch open of {method}: open budget exhausted; retrying in the background`）
    并转后台 `run_watch`；`spawn_open_watch`/`run_watch` 改用 `open_watch_timeout`。
  - **失败置 Failed**：`fail_apply` / `mark_apply_failed`（`if s.engine.state != EngineState::Running {
    s.engine.state = EngineState::Failed }`）；`apply_inner` 各失败分支、`config.apply` 失败、`engine.start` 失败
    （在 `refresh_all` 之后）、`cmd_connect`/`cmd_start` 的「连接核心失败」均置 Failed；`cmd_start` 的
    `engine.start` 失败同时 `refresh_engine_state`。
  - **诊断日志**：`[engine] applying profile {id} (start=…)`、`[engine] session ready in {总}ms (spawn …, hello …,
    init …, watches …, refresh …)`、`[engine] apply finished in {总}ms (profile {id}, running=…)`。
  - **单测**：`ipc::tests::open_watch_timeout_gives_up_on_a_silent_core`、
    `engine::tests::open_watches_stays_within_its_budget_on_a_silent_core`（8.00s）、
    `engine::tests::failed_apply_shows_as_failed_but_never_downgrades_running`、`ipc.rs`
    `test_support::handshake_as_core`（握手辅助）。
- **验证**：
  - `cargo test --workspace`：**334 非忽略通过 / 11 ignored**（core lib 157、GUI 70、helper 69 等；原 331 +3）。
  - 新 release（32,644,000 B，sha256 `f19fd102725759c9…`，增量 27.0s）真机 `:0` + 真实数据目录 + 真实 helper：
    点连接 → `[engine] applying profile 391641275637436416 (start=true)`、
    `starting core via privileged helper (pid=1436423, session=43188f6a9cfb34ead4ccadb70fabad90)`、
    `session ready in 69ms (spawn 67ms, hello 0ms, init 0ms, watches 0ms, refresh 0ms)`、
    `apply finished in 624ms (profile …, running=true)`；TUN `FlClash` 创建、7890/1053 监听、仪表盘「运行中」、
    出口 109.122.3.151、31 节点/5 分组。
  - 失败态：`/tmp/fail-e2e`（profile YAML 改为 `proxies: [unterminated`）→
    `[engine] 构建配置失败: yaml error: did not find expected ',' or ']' at line 2 column 1, while parsing a
    flow sequence at line 1 column 10`；仪表盘红色「启动失败」pill + 按钮「连接」；代理页「核心启动失败 /
    请检查配置或查看日志，然后重试 / 查看日志」。
  - 复现尝试（均正常）：关闭到托盘/托盘退出（`stopped core … (terminated=true)`）→ 重启点连接 <1s；断开→重连；
    重启后 3s 内点连接；真实数据目录 + TUN 全开；`core_process` stale socket 清理已存在（`cannot remove stale
    socket …`）。
- **打包/文档**：`SKIP_BUILD=1 packaging/build-deb.sh`（README 更新后重建）→ `dist/flclash-rs_0.1.0_amd64.deb`
  27,857,142 B（sha256 `56b1007439b19cd434dfb12237e6fb3c792c832c183531adc69d4adf25f7c155`，Installed-Size 82,800；
  app 32,644,000 B、helper 680,216 B、core 36,712,152 B）；解包 `/tmp/debchk3`：包内 README 含「第七轮修复」/
  334/41 张、`--version` 0.1.0、新字符串 `applying profile`/`session ready in`/`apply finished in`/
  `skipping watch open of`。README 更新（第七轮修复章节、验证结果、已知限制、代码规模 64 `.rs` 45,404 行 =
  源码 40,063 + 测试 5,341）。注：包内 README 的 deb 数值为打包前一次构建（自引用无法固定点），以仓库 README
  与 `dist` 为准。
- **已知缺口**：用户现场未能本机复现（真实数据 + 真实桌面 + 真实 helper 下均 <1s 正常）；本轮按根因加固 +
  诊断日志；若用户在旧内核/系统负载/网络条件下仍遇到卡住，journal 中 `session ready in …` 各阶段耗时可直接
  定位卡点；`open_watches` 超预算的 watch 转后台重试（10s 超时）——若内核整体静默，最多 10s 后再次报错重试。

## 16. Round 11 deltas（「一直显示正在连接」的真正根因：ensure_session-only 路径 + 无配置连接）

- **根因（用户 23:15/23:16 失败会话的日志）**：只有 `[engine] starting core via privileged helper (…)` +
  `[engine] session ready in 73ms (spawn 71ms, hello 0ms, init 0ms, watches 1ms, refresh 0ms)`，**没有**
  `[engine] applying profile …` → 「连接」走了 `AppAction::StartEngine` 的 `current_profile_id == None` 旧分支
  `engine.connect(); engine.start_engine()`：`connect` 仅 `ensure_session`（拉起内核、`connected=true`、
  `state=Initialized`），`start_engine` 不发 `config.apply` → 无配置、无 TUN、无端口；旧 `conn_state` 把
  `connected && Created|Initialized` 当 `Connecting` → UI 永远「连接中 + v0.1.0 + 断开连接」+「引擎已停止」，
  代理页永远「正在连接核心…」；再点「连接」仍走同一分支。同样的「先 ensure_session、后判断/不应用」模式还在
  `cmd_set_mode` / `cmd_select` / `cmd_test_delays`（停止态切模式/选节点/测延迟会拉起无配置内核并留下
  `connected=true`）。
- **修复**：
  - `crates/flclash-gui/src/app.rs`：`fn resolve_start_profile(current: Option<i64>, profiles: &[Profile]) -> Option<i64>`
    （current 存在且仍在 profiles 中则用，否则 `profiles.first()`）；`App::start_engine_action(&mut self) -> bool`
    （resolve → 若 current 变化则设并 `persist_settings` → `engine.apply_profile(id, true)`；无配置返回 false）；
    `AppAction::StartEngine`、`first_tick` 的 `autoRun` 分支、`DemoStep::Connect` 改用它；无配置时 StartEngine
    弹 Warning Toast「请先在配置页选择或导入配置文件」并 `self.page = Page::Profiles`，autoRun 无配置静默停止。
  - `crates/flclash-core/src/engine.rs`：`fn marks_applying(command: &Command) -> bool`（Connect / StartEngine /
    ApplyProfile / Reapply）；`worker_loop` 处理命令前 `shared.mutate(|s| s.applying = true)`、返回/panic 后清零；
    `Worker::config_applied(&self) -> bool`（`general.port/mixed_port != 0` 或 `state ∈ {Configured, Running}`）；
    `cmd_set_mode`：先 persist → 乐观 `general.mode` → `if !self.config_applied() { return; }` → `ensure_session`
    → `config.patch`；`cmd_select`：乐观 selected_map + persist → `if !self.config_applied() { return; }` →
    `ensure_session` → `proxy.select`；`cmd_test_delays`：`if !self.config_applied() { notice(Warning,
    "请先连接后再测试延迟"); return; }`；`Shared::shutdown` 加 `guard.applying = false;`。
  - `crates/flclash-core/src/model.rs`：`EngineSnapshot.applying: bool`（Default false）。
  - `crates/flclash-gui/src/pages/dashboard.rs`：`ConnState` derive Debug；`conn_state` 改为
    `Running` → Running；`Failed` → Failed；`_ if snap.applying` → Connecting；否则 Stopped。
  - `crates/flclash-gui/src/demo.rs`：合成快照补 `applying: false`。
  - 单测：`engine::tests` +3（`applying_is_reported_only_for_apply_and_start_commands`、
    `config_applied_tracks_the_configured_or_running_engine`、
    `set_mode_without_an_applied_config_persists_without_spawning_a_session`）；`dashboard::conn_state_tests` 3 项；
    `app::start_profile_tests` 3 项。
- **验证（`/tmp/e2e-*` 隔离数据目录 + 用户桌面 `:0` + 真实 root helper，用户数据副本）**：
  - S1（用户设置 `autoRun=false` + `currentProfileId`）：启动「已停止」；点「连接」→
    `[engine] applying profile 391641275637436416 (start=true)` → `session ready in 69ms` →
    `apply finished in 2270ms (…, running=true)`；TUN `FlClash` + 7890/1053 监听 + 仪表盘「运行中」。
    托盘「退出」→（应用/内核退出、TUN 移除）→ 重开 → 点「连接」→ `apply finished in 2085ms (running=true)`，
    TUN/端口就绪。
  - S2（`autoRun=true`、`currentProfileId=NULL`、有配置）：启动自动 `applying profile … apply finished in 619ms
    (running=true)`，TUN + 端口就绪（不再「运行中 + 未选择配置 + 检测失败」）。
  - S3（停止态点「全局」）：日志无 `starting core`、无内核进程/TUN；UI「已停止」+「全局模式」；再点「连接」→
    `apply finished in 6098ms (running=true)`、`core/config.yaml` `mode: global`、TUN/端口就绪。
  - S4（无配置）：点「连接」→ 配置页 + Toast「请先在配置页选择或导入配置文件」+「引擎已停止」，不拉起内核。
  - `cargo test --workspace`：**343 非忽略通过 / 11 ignored**（core 160、gui 76、helper 69、data_profile_flows 35、
    engine_live 2、helper_flow 1）。
- **打包/文档**：release `target/release/flclash-rs` 32,629,408 B、sha256 `99dd4a12ba67c4fc…`（增量 27.6s）；
  `SKIP_BUILD=1 packaging/build-deb.sh` → `dist/flclash-rs_0.1.0_amd64.deb` **27,849,446 B**，
  sha256 `6e3e4f73273730ac7bfdb6c02efaef0dc770ff1ad95609f5b6faa9076286a448`，Installed-Size 82,796；
  包内 app sha `99dd4a12…`、README 含「第八轮修复」/343/41 张；解包 `/tmp/debchk2` 校验通过。LOC：64 `.rs`
  45,639 行 = 源码 40,298 + 测试 5,341。README 新增「第八轮修复」章节并更新计数（343 / 4.56 万行 / 76 GUI）、
  发布构建、打包、验证结果；注：包内 README 的 deb 数值为打包前一次构建（自引用无法固定点），以仓库 README 与
  `dist` 为准。
- **已知缺口**：用户 22:22 会话中 `currentProfileId` 在 DB 有值而应用内为 None 的具体触发原因未完全定位；本次
  修复后即使 current 为空也回退到第一个配置、无配置时明确提示而不拉起空内核，该路径不再导致「永久连接中」。
  旧 20:49 构建的「38.9s 才出 TUN」未复现（怀疑外部/系统因素），第七轮起的 `session ready in` 诊断日志可定位。

## 17. Round 12 deltas（打开代理页永久转圈「正在连接核心」：代理页轮询拉起空内核 + 空态误判「连接中」）

- **触发**：用户 m07300 复现步骤：1. 打开软件，不点「连接」；2. 点左侧「代理」菜单 → 右侧分组/节点不显示，
  一直转圈「正在连接核心」；3. 点「仪表盘」→ 点「连接」→ 显示「运行中」后分组/节点才出现。
  （此前用户 m07314 同一步骤，因消息分两条发出被拆开。）
- **现场数据**：用户 23:38:51 安装第八轮 deb（6e3e4f73）；journal 中 23:39:11 启动 app 1452957 →
  23:39:17 `[engine] starting core via privileged helper (pid=1453074, session=e981a159…)` +
  `session ready in 54ms`，**无 `applying profile`**；23:40:18 点「连接」→ `applying profile 391641275637436416
  (start=true)` + `apply finished in 1254ms (running=true)`；23:40:28 最小化到托盘、23:40:48 退出。
  23:42:07 启动 app 1453430 → 23:42:11 同样 `starting core` 无 `applying profile` → 23:42:26 最小化、23:42:28
  退出；23:45:23 启动 app 1453786 → 直接点「连接」→ 23:45:27 `applying profile … (start=true)` +
  `apply finished in 1580ms (running=true)` 成功（无卡住）。→ 停止态打开代理页会拉起无配置内核。
- **根因**：`crates/flclash-gui/src/pages/proxies.rs` 可见时每 2 秒（`REFRESH_INTERVAL_MS = 2000`）调
  `cx.engine.refresh_states()`；`crates/flclash-core/src/engine.rs` `cmd_refresh_states` 无条件
  `ensure_session()` → 停止态也 spawn 内核（hello/init 后 `connected=true`、`engine.state = Initialized`），
  但不应用配置、不建 TUN、不监听端口；旧 `groups_empty` 的 `starting = (Created|Initialized) && connected` →
  `loading = (core_running && !connected && !failed) || starting` 把「有会话、未配置、已停止」渲染成永久
  「正在连接核心…」。**对 Round 11 结论的修正**：用户 22:22 及 23:15/23:16 会话日志中「有 `starting core`
  无 `applying profile`」来自此轮询路径（而非 `currentProfileId` 在内存缺失后的 `StartEngine` 无配置分支）；
  第八轮的 `StartEngine` 兜底修复仍保留为防御性。其余仅 `ensure_session` 的入口（`cmd_set_mode`/
  `cmd_select`/`cmd_test_delays`）已在 Round 11 加 `config_applied()` 守卫。
- **修复（`crates/flclash-core/src/engine.rs`）**：新增 `Worker::live_session()`（`session` 存在且
  `!client.is_closed() && core.exit_now().is_none()` 才返回 client）；`ensure_session` 复用
  `live_session()`；`cmd_refresh_states` 仅 `engine_is_running()` 且有存活会话时刷新（否则直接返回）；
  `cmd_stop` 无存活会话 → `reset_probe_state()` 后返回；`cmd_close_connections` 无会话 → 仅本地清空连接列表；
  `cmd_reset_traffic` 无会话 → 仅本地清流量/历史；`cmd_probe_outbound` 未运行 → 置
  `outbound_ip=None`/`outbound_probing=false`/`outbound_probe_error=Some("核心未运行，请先连接")` +
  `report("检测出口 IP 失败")`；`cmd_simple`（清 DNS 缓存 / 清 FakeIP 池）无会话 → 提示
  「请先连接后再操作」。停止态这些命令不再 spawn 内核。
- **修复（`crates/flclash-gui/src/pages/proxies.rs`）**：新增 `enum GroupsEmptyKind { Loading, Failed,
  RunningWithoutGroups, Stopped }` 与 `fn groups_empty_kind(snap: &EngineSnapshot)`（顺序：`Failed` →
  `engine.is_running()` → `RunningWithoutGroups` → `snap.applying || (core_running && !connected)` →
  `Loading` → 否则 `Stopped`）；`groups_empty` 按 kind 渲染：loading 才转圈「正在连接核心…」，failed 失败态，
  running 无分组显示「暂无代理组 / 当前配置未包含代理组…」，stopped 显示「暂无代理组 / 连接并启动核心后即可
  查看代理分组与节点 / 前往仪表盘」。
- **单测**：`engine::tests` 新增 `refresh_states_without_a_running_engine_does_not_spawn_a_session`、
  `auxiliary_commands_without_a_session_do_not_spawn_a_core`；`pages::proxies::groups_empty_tests` 3 项
  （`a_connected_session_without_an_in_flight_apply_is_not_loading`、`an_apply_or_start_in_flight_is_loading`、
  `failed_and_running_take_precedence_over_loading`）。`cargo test --workspace`：**348 非忽略通过 / 11 ignored**
  （core lib 162、gui 79、helper 69、data_profile_flows 35、engine_live 2、helper_flow 1）。
- **验证（`--demo` live 脚本 + 用户桌面 `:0` + 真实 root helper + 用户数据副本 `/tmp/e2e-r12b`）**：
  - 停止态 `page proxies` + `wait 6000`（3 次以上 2 秒轮询）：日志**无** `starting core`、无内核进程、无 TUN、
    无 7890/1053 监听；截图「暂无代理组 / 连接并启动核心后即可查看代理分组与节点 / 前往仪表盘」（不再转圈）。
  - `connect` → `[engine] applying profile 391641275637436416 (start=true)` → `session ready in 65ms` →
    `apply finished in 587ms (profile …, running=true)`；代理页显示 SELECT 29 / 自动选择 25 / 故障转移 25 /
    负载均衡 25 与各节点；截图 `03-proxies-running`。
  - `stop-engine` + `page proxies` + `wait 3000`：无 `starting core`、无内核/TUN，侧栏「引擎已停止」，无转圈。
  - 说明：桌面 `:0` 上 xdotool 点击本次因窗口未被用户桌面置顶/激活未命中（`xdotool getmouselocation` 报
    root，`windowactivate` 后悬停高亮但按钮未触发），改用仓库内置 `--demo <file> --screenshot <dir>` 的 live
    脚本驱动（`page`/`connect`/`stop-engine`/`wait`/`shot`），走同一页面渲染与同一 engine 命令路径。
- **打包/文档**：release `target/release/flclash-rs` 32,630,688 B、sha256
  `ceb8ebc6da15f6217b96e0a57017d65d5df61745e930a6145abf645ca090cb1a`（增量 27.0s）；
  `SKIP_BUILD=1 packaging/build-deb.sh` → `dist/flclash-rs_0.1.0_amd64.deb` **27,851,558 B**，
  sha256 `5d7cce1c88baf381d2a5e43abd48f69d95a881211537ba48eab8d8f5c9bb0ca0`，Installed-Size 82,800；
  包内 app sha `ceb8ebc6…`、README 含「第九轮修复」/348/41 张；解包 `/tmp/debchk-r12` 校验通过。LOC：64 `.rs`
  45,824 行 = 源码 40,483 + 测试 5,341。README 新增「第九轮修复」章节并更新计数（348 / 4.58 万行 / 79 GUI）、
  发布构建、打包、验证结果；注：包内 README 的 deb 数值为打包前一次构建（自引用无法固定点），以仓库 README 与
  `dist` 为准。
- **已知缺口**：用户现场桌面交互（真实点击「代理」菜单）在本机 `:0` 上因窗口激活问题未直接点击验证，改用
  `--demo` live 脚本验证同一路径（`page proxies` 轮询 + engine 命令）；`groups_empty_kind` 与 engine 守卫均有
  单测覆盖。停止后快照保留上次分组（`proxy_groups` 不清空），代理页停留时仍显示上次列表；不视为转圈问题。

## 18. Round 13 deltas（停止态代理页加载当前配置文件的分组与节点，先选节点再连接）

- **触发（用户 m07879）**：停止态（引擎未启动）打开代理页时，应能直接加载当前配置文件的分组与节点，先选好
  分组/节点，再点「连接」启动内核并生效；而不是只显示「暂无代理组 / 连接并启动核心后即可查看」。
- **实现**：
  - `crates/flclash-core/src/profile.rs`：新增
    `pub fn preview_proxy_groups(profile_yaml: &str, selected_map: &BTreeMap<String, String>) -> Result<ProxyGroups>`：
    解析 `proxies:`（`name`、`type` → `NodeInfo{name, kind, provider:None}`）与 `proxy-groups:`
    （`name`、`type`、`proxies` 成员 → `all`、`url` → `test_url`、`hidden`、`icon`；`now` 优先取
    `selected_map.get(name)`，无则 `type=="select"` 回退首成员，否则 `None`；`order` 为分组名顺序）；
    顶层非映射 → `CoreError::InvalidConfig("profile must be a YAML mapping")`；`proxies`/`proxy-groups`
    缺省或空 → 空分组。单测 2 项：`preview_proxy_groups_mirrors_the_profile_and_selections`、
    `preview_proxy_groups_tolerates_empty_sections_and_rejects_non_mappings`。
  - `crates/flclash-core/src/engine.rs`：新增 `Worker::refresh_profile_preview(&self)`：`store.load_settings()`
    → `profile_id = settings.current_profile_id.or(self.last_profile)`（无则清空预览）→ `store.get_profile`
    + `std::fs::read_to_string(self.paths.profile_file(id))` + `profile::preview_proxy_groups(&yaml,
    &profile.selected_map)` → 写 `snapshot.proxy_groups`；失败 `eprintln!("[engine] profile preview failed:
    {err}")` 并清空。`worker_loop` 启动时调用一次（首帧即有预览）；`cmd_refresh_states`：
    `if !self.engine_is_running() { self.refresh_profile_preview(); return; }`；停止态 `cmd_select` 仍乐观
    更新 `proxy_groups.now` + `general.selections` 并持久化 `selected_map`（`config.apply {"selection": …}`
    在连接时应用）。单测 2 项：`refresh_states_while_stopped_previews_the_profile_groups`、
    `selecting_a_node_while_stopped_persists_it_for_the_next_connect`（断言无 session/connected/core_running，
    持久化后再次刷新仍为该选择）。
  - `crates/flclash-gui/src/pages/proxies.rs`：`groups.is_empty()` 提前返回后新增停止态提示条（`!snap.engine.
    is_running() && !snap.applying`）：「引擎未启动：以下为当前配置文件的分组与节点，选择后点击「连接」生效」
    （英文 `Engine stopped: showing the profile's groups and nodes; your pick applies on connect`）；空态
    Stopped 文案改为「当前配置未包含代理分组，或尚未选择配置文件」。
  - `crates/flclash-gui/src/pages/dashboard.rs`：`outbound_view` 增加
    `if !snap.engine.is_running() && !snap.applying { None }` 分支（停止态不把预览 `SELECT` 选择当「当前出口」，
    仍显示「—」）。
  - 说明：停止态预览不启动内核（`cmd_refresh_states` 不再 `ensure_session`）；停止态延迟测试仍由
    `cmd_test_delays` 的 `config_applied()` 守卫提示「请先连接后再测试延迟」。
- **单测**：`cargo test -p flclash-core --lib -- profile::tests::preview engine::tests` → 11 passed；
  `cargo test --workspace` → **352 非忽略通过 / 11 ignored**（core lib 166、gui 79、helper 69、data_profile_flows
  35、engine_live 2、helper_flow 1）。
- **验证（`--demo` live 脚本 + 用户桌面 `:0` + 真实 root helper + 用户数据副本 `/tmp/e2e-r13`；用户 app 当时仍在
  运行，自动化运行免单实例锁、`--data-dir` 的 core socket 为 `flclash-rs-core-<pid>.sock`，互不干扰）**：
  - 停止态 `page proxies` + `wait`：日志无 `starting core`、无内核进程/TUN/端口；截图
    `r13-01-proxies-stopped.png`：提示条 + 模式分段 + tabs（SELECT 29 / 自动选择 25 / 故障转移 25 / 负载均衡
    25）+ 节点列表 + 侧栏「引擎已停止」。
  - 停止态 `select-proxy SELECT | DIRECT` → 勾选/高亮即时移到 DIRECT 行（`r13b-02-after-select-direct.png`）；
    `select-proxy SELECT | anytls 日本 1` → `flclash.sqlite` 的 `selected_map` 变为
    `{'SELECT': 'anytls 日本 1', '自动选择': 'anytls 香港 1'}`。
  - `connect` → `[engine] applying profile 391641275637436416 (start=true)` → `starting core via privileged
    helper (pid=1471614, session=80203c97…)` → `session ready in 67ms` → `apply finished in 1307ms (profile …,
    running=true)`；仪表盘截图 `r13-04-dashboard-running.png`：「运行中 / 当前出口 anytls 日本 1 · SELECT /
    出口 IP 161.248.62.4 / 31 节点 5 分组」。
  - `stop-engine` + `page proxies`：仍显示预览分组 + 提示条、侧栏「引擎已停止」、无 `starting core`
    （`r13-05-proxies-stopped-again.png`）。
  - 附：全新数据目录（从原版 FlClash 导入 1 配置 + 设置 `mode: 直连`）下 `SELECT` 无 `selected_map` 时预览
    `now` 默认落在首成员「自动选择」（`r13b-01-stopped.png`），连接后 `r13b-04-dashboard.png` 正常「运行中」。
  - 说明：`r13-01` 与 `r13-02` 截图 md5 相同是因为所选节点在列表折叠下方（截图内不可见）；改用 DIRECT 行做
    可见勾选验证（`r13b-02`）。
- **打包/文档**：release `target/release/flclash-rs` 32,653,472 B、sha256
  `9e4f0a8f612c0d88fe100e04a8c658c12b9dafdb42532a6bc8119d71fc7d1ec7`（增量 27.98s）；
  `SKIP_BUILD=1 packaging/build-deb.sh` → `dist/flclash-rs_0.1.0_amd64.deb` **27,857,022 B**，sha256
  `984d87b10a20b1d500e66775e41747c8665c02ca5153dbfe7d66549c1ef6d1cf`，Installed-Size 82,828；
  包内 app sha `9e4f0a8f…`、core `e9a6715a…`、helper `4f854ffc…`、README 含「第十轮修复」/352；解包
  `/tmp/debchk-r13` 校验通过。LOC：64 `.rs` 46,146 行 = 源码 40,805 + 测试 5,341。README 新增「第十轮修复」
  章节并更新计数（352 / 4.61 万行 / 4.08 万 + 0.53 万）、发布构建、打包、验证结果、已知限制（停止态预览为
  离线解析、无延迟数据、仅常规 `proxies`/`proxy-groups` 字段）；注：包内 README 的 deb 数值为打包前一次构建
  （自引用无法固定点），以仓库 README 与 `dist` 为准。
- **已知缺口**：停止态预览仅解析 `proxies`/`proxy-groups` 常规字段（不做规则/覆写/脚本展开）；无延迟数据
  （显示「未测试」，延迟测试提示先连接）；`groups_empty` 空态与预览在无 profile / 空 sections 下为「暂无代理组」
  空态；桌面 `:0` 实际鼠标点击本次仍受窗口激活/遮挡影响，改用仓库内置 `--demo` live 脚本驱动同一页面渲染与
  engine 命令路径。
