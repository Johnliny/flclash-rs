# FlClash RS

用 **Rust** 重写的 [FlClash](https://github.com/concord-net/FlClash) 桌面客户端（Linux / egui），
复用 FlClash 的 Rust 内核 **concord**，完整实现了客户端侧的协议接入、配置/订阅管理、
系统集成与界面。

> 原版 FlClash 是 Flutter（Dart）桌面应用 + Rust 内核（concord）。本项目将其桌面端整体改写为
> 纯 Rust 工作区：`egui` 绘制界面、`tokio` 驱动内核进程与 RPC、`rusqlite` 读写数据、
> 自绘无边框标题栏与 Material 3 风格主题；内核继续使用 concord（通过 Unix socket + JSON-RPC 2.0 接入）。
>
> 代码规模：64 个 `.rs` 文件，约 4.64 万行（源码约 4.10 万行 + 测试约 0.53 万行）；356 个非忽略测试全部通过
> （另有 11 个真实内核/系统 `#[ignore]` 用例）。另提供 `packaging/build-deb.sh`，一条命令生成可直接安装的
> Debian 安装包（内置 concord 内核、特权 helper 服务、GEO 数据、字体图标与桌面入口）。


## 功能概览

- **仪表盘**：运行状态英雄卡（运行中/连接中/失败/已停止、当前配置、当前出口与延迟、断开/连接、模式切换）、
  出口 IP 探测（检测中 / 成功显示 IP·归属地·延迟 / 检测失败并提示重试；失败状态与错误原因跨页保留到下次探测或断开）、
  实时流量走势图（下载/上传、峰值、悬停十字线与读数、累计流量、重置）、
  活跃连接 / 累计上传 / 累计下载 / 代理节点四宫格、当前配置卡片、快捷代理分组预览；
  内核出现故障（如 TUN 无权限）时显示持久的「部分服务未生效」警告条与悬停详情。
- **代理**：分组标签页（GLOBAL / 节点选择 / 自动选择 / 故障转移 / 负载均衡…）、
  模式切换（规则/全局/直连）、节点行/卡片（协议徽标、延迟徽标、选中态、推荐/固定标记、测速中动画）、
  列表/网格、排序（默认/延迟/名称）、搜索、隐藏超时节点、布局密度、测试全部（走 `delay.run` 流式回传）；
  **停止态预览**：引擎未启动时离线解析当前配置文件 YAML，展示与运行态同构的分组标签页与节点列表
  （顶部提示「引擎未启动：以下为当前配置文件的分组与节点，选择后点击「连接」生效」），可先选节点/切模式
  （写入 `selected_map`），连接时由 `config.apply` 生效；预览不拉起内核、不显示延迟。
- **配置**：导入订阅 URL / 本地文件 / 自定义 YAML；YAML 编辑器（Ctrl+S 保存、自动校验并写盘、当前配置热重载；
  **保存失败时保留已编辑内容并内联显示错误**，非映射 YAML 在写盘前被拒绝且不覆盖原文件）；
  刷新订阅（解析 `subscription-userinfo` / `content-disposition`，支持 gzip/deflate/brotli/未标注压缩）；
  **订阅自动更新**（后台调度：按配置间隔检查到期订阅，刷新成功后更新元数据/文件并自动重载当前配置与 Toast 提示，
  失败按退避间隔重试）；删除（确认弹窗）；应用配置（自动连接并启动内核）；流量配额进度与到期信息展示。
- **请求**：活动连接列表（搜索、暂停/继续、关闭单条、全部关闭确认、实时/TCP·UDP 徽标、进程/规则/代理链、
  上/下行与耗时）；连接详情弹窗（24 项字段：来源、目标、进程、规则、ASN、代理链等）；
  DNS 标签页（清空缓存、刷新 Fake-IP、搜索、缓存/失败/延迟/上游展示）；DNS 查询详情弹窗。
- **日志**：级别统计徽标与过滤、搜索、跟随最新（自动滚动 + 跳转）、暂停（冻结快照）、清空（空状态提示）、
  复制、单行定高虚拟化渲染（上限 1000 行）。
- **设置**：两栏布局（左菜单 168px + 右滚动内容）。
  - 外观：主题模式（跟随系统/浅色/深色）、配色风格（鲜明/淡彩/柔和/单色）、8 个强调色预设、纯黑模式、
    填充前缀图标、界面语言、代理列表显示/排序/密度/隐藏超时。
  - 通用：自动运行、开机自启、静默启动、退出时最小化、系统代理、仪表盘显示出口地址、延迟测试 URL/超时。
  - 网络：混合端口、允许局域网、IPv6、代理模式、日志等级、进程匹配模式、统一延迟、TCP 并发。
  - TUN：**特权服务卡片**（未安装 / 已启用·内核由特权服务以 root 权限启动 / 已安装未运行；一键安装/卸载，
    通过 `pkexec`/`sudo` 提权，无法弹授权窗口时给出手动 `sudo flclash-rs-helper install` 命令；缺失 helper
    可执行文件时给出说明）、特权/重启提示条、**当前权限提示行**（普通用户或通过特权服务运行内核）、启用 TUN、
    协议栈、自动路由、自动检测接口、严格路由、DNS 劫持、MTU、DNS 覆盖（含预览）。
  - 高级与资源：GeoIP/ASN/GeoSite 更新（`geo.update`）、配置/数据/内核配置路径与复制、关于入口。
- **关于**：应用图标与版本、简介与三栏特性、内核信息（版本/平台/引擎/协议）、仓库与问题链接、
  支持/不支持功能清单、GPL-3.0 许可。
- **系统集成**：系统托盘（StatusNotifierItem / ksni：显示窗口、启动/停止引擎、切换代理模式、退出）、
  GNOME 系统代理（gsettings，带备份/恢复/失败回滚）、开机自启动（XDG autostart，随设置自动同步）、
  单实例（flock + Unix socket 唤醒已有窗口）、桌面通知（notify-rust）。
- **窗口关闭与托盘**：标题栏关闭按钮按「退出时最小化到托盘」设置隐藏窗口（`minimizeOnExit=true`），
  托盘「显示窗口」或再次启动应用即可恢复；默认使用 X11/XWayland 后端（会话存在 `DISPLAY` 时），隐藏、
  恢复与 `--minimized` 静默启动均可正常工作。纯 Wayland 会话（winit 无法隐藏/取消最小化窗口）回退为
  最小化窗口（关闭按钮不会「点了没反应」），此时托盘「显示窗口」/再次启动会请求用户注意，GNOME 弹出
  「FlClash RS 已就绪」通知，点击通知或从任务栏恢复窗口；`FLCLASH_RS_NATIVE_WAYLAND=1` 可强制原生
  Wayland 后端。
- **启动与导入**：首次启动自动从原版 FlClash 数据目录（`~/.local/share/com.follow.clash`）导入配置、
  订阅、设置与规则集/代理集缓存；之后独立使用 `~/.local/share/flclash-rs`。
- **特权 helper（普通用户即可使用 TUN）**：`flclash-rs-helper` 由安装包内置并安装为 systemd 服务
  `flclash-rs-helper.service`（以 root 运行，仅接受属主用户经本地 socket 的请求）。在「设置 → TUN」点击
  「安装特权服务」即可（`pkexec`/`sudo` 授权）；helper 以 root 有效身份拉起内核（真实 uid=gid=属主用户），
  从而无需以 root 启动整个应用即可创建 TUN 虚拟网卡（设备名 `FlClash`）；引擎停止/退出时由 helper 回收内核；
  helper 不可用时自动回退为直接拉起内核。**内核自动切换**：应用每 2 秒探测 helper 状态，只要 helper 可用、
  引擎正在运行且当前内核不是由 helper 托管的，就会自动断开并经 helper 重启内核（覆盖应用内安装、终端安装、
  服务晚启动、安装时引擎尚未启动完成等所有时机；若安装后 helper 尚未就绪会提示「服务尚未就绪，就绪后会自动
  切换内核」，就绪后由轮询完成切换）；helper 从可用变为不可用且内核由 helper 托管时，停止该内核并提示用户
  重新连接（回落为普通内核）。卸载 helper 会停止当前由它托管的内核，重新点击「连接」即回落为普通内核。
- **以 root / sudo 运行（TUN 备选）**：`sudo ./flclash-rs` 时自动恢复调用用户的桌面会话环境（D-Bus、
  Wayland/X11、runtime dir、Xauthority），并从调用用户的 FlClash 数据目录导入配置；数据写入 root 独立目录
  `/root/.local/share/flclash-rs`，单实例锁与内核 socket 同样隔离，不修改调用用户的开机自启项。
- **失效 DNS 上游清理**：未开启「DNS 覆盖」、沿用订阅自带的 `dns` 块时，生成内核配置会自动剔除已停服的
  DNS.SB 系上游（`doh.dns.sb`、`dns.sb`、`doh.sb` 及其子域——该服务已停服，域名现解析到 `127.0.0.1`/`::1`，
  内核会把它们当作回退上游，每次回退查询都去拨 `127.0.0.1:443` 并刷 `dial DIRECT (match RuleSet/lancidr)
  … Connection refused` WARN），并在发起连接时以 Toast 说明被忽略的条目；其余上游与 `fallback-filter` 等
  字段保持不变。显式配置的本地 DNS（如 `127.0.0.1:5353`）不会被剔除。
- **自动化验证**：`--screenshot [DIR]` 内置页面巡览（合成数据，无需内核/网络）；`--demo <FILE>`
  可脚本化执行动作、页面跳转、演示状态并截图，既支持 `synthetic` 也支持 `live`（真实内核）。
- **Debian 安装包**：`packaging/build-deb.sh` 构建并打包为 `dist/flclash-rs_<版本>_<架构>.deb`，
  内置 concord 内核、特权 helper（`flclash-rs-helper`，内核 SHA-256 在打包时固定）、GEO 数据库、字体与
  图标、`.desktop` 入口和 hicolor 图标；安装后可从应用菜单或 `flclash-rs` 启动，无需源码树与原版
  FlClash 仓库（见「打包为 Debian 安装包」）。


## 架构

```
flclash-rs/
├── crates/
│   ├── flclash/               # 可执行程序（CLI、单实例、窗口初始化、X11/XWayland 后端选择）
│   ├── flclash-helper/        # 特权 helper：systemd 服务 + 以 root 有效身份拉起/回收内核（TUN）
│   ├── flclash-core/          # 核心接入层（无 UI）
│   │   ├── model.rs           # 契约数据模型（serde camelCase，与 concord schema 对齐）
│   │   ├── ipc.rs             # JSON-RPC 2.0 客户端、u32 分帧、HMAC 握手、事件流 + 信用回流
│   │   ├── core_process.rs    # 拉起/令牌认证/守护/关闭 concord 进程（helper 模式 + 直接回退）
│   │   ├── helper.rs          # 特权 helper 客户端与状态探测（socket + systemd unit + 提权安装）
│   │   ├── engine.rs          # Engine 门面：快照、事件泵、watch 重订阅、乐观更新、通知
│   │   ├── store.rs           # SQLite 持久化（settings/profiles）
│   │   ├── profile.rs         # 订阅抓取、解压、配置合并、校验、写盘
│   │   ├── auto_update.rs     # 订阅自动更新调度（到期判断、失败退避、防重入）
│   │   ├── import.rs          # 从原版 FlClash 数据目录导入（含规则集/代理集缓存迁移）
│   │   ├── session.rs         # sudo 启动时的桌面会话环境恢复（D-Bus / Wayland / X11 / Xauthority）
│   │   └── system/            # tray / system_proxy / autostart / single_instance / notify
│   └── flclash-gui/           # egui 桌面界面
│       ├── app.rs             # 无边框窗口、侧边栏、标题栏、动作分发、关闭/可见性、系统集成、自动化
│       ├── theme.rs           # Material 3 种子配色（vivid/tinted/soft/monochrome × 明暗 × pure black）
│       ├── components/        # 按钮、输入、分段、开关、下拉、卡片、弹窗、Toast、流量图、徽标…
│       ├── pages/             # dashboard / proxies / profiles(+dialogs) / requests / logs / settings(+sections) / about
│       ├── i18n.rs            # 中文 / 英文
│       ├── icons.rs           # 图标常量
│       └── demo.rs            # 演示脚本解析、合成数据夹具、内置巡览
├── assets/                    # 字体（Noto CJK / JetBrains Mono）、GeoIP/GeoSite、图标
├── packaging/                 # Debian 打包：build-deb.sh + desktop/copyright/postinst/postrm 模板
├── dist/                      # 打包产物 flclash-rs_<版本>_<架构>.deb（由 build-deb.sh 生成）
├── examples/demo.txt          # 演示脚本示例
└── Cargo.toml
```

### 内核接入

- 内核使用 FlClash 的原版 **concord** 二进制（`FlClash/concord` 构建产物）。查找顺序：
  `FLCLASH_RS_CORE` 环境变量 → 可执行文件旁（`/usr/bin/concord`）→ `/usr/lib/flclash-rs/concord`
  （`.deb` 安装布局）→ 仓库内 `FlClash/concord/target/{release,debug}/concord`。
- 进程模型：本程序作为 **host** 监听 Unix socket（`$XDG_RUNTIME_DIR/flclash-rs-core-<pid>.sock`），
  启动 `concord <socket>`，经 stdin 传递 32 位十六进制会话令牌；双方以 HMAC-SHA256
  （`concord-ipc/1` 标签，length-framed 握手）完成认证后，使用 **u32 小端长度前缀 + JSON-RPC 2.0**
  分帧通信。会话断开即停止内核。
- 引擎采用 **watch 流 + 事件** 模式：`traffic.watch`、`connection.watch`、`log.watch`、`dns.watch`、
  `proxy.watch`、`engine.state`、`events.watch` 等；`$/event` 推送增量，`$/credit` 回流信用，
  `$/cancel` 取消，`resync` 触发重订阅。`Engine` 另以 1–2s 节奏轮询 `proxy.states` 等，聚合为
  `EngineSnapshot` 供界面以 100–120ms 节奏读取。
- 配置应用流程：读取 profile YAML → `ConfigBuilder` 注入 `tun`/`dns`/`mixed-port`/`mode` 等覆写 →
  写入 `core/config.yaml` → `config.apply`（Working 模式：`profile.path = home/config.yaml`，附带
  `selection` 与 `options`）→ `engine.start` → 订阅事件流。使用 Working 模式是因为 Merged 模式会丢弃
  配置里的 rule-providers/dns/tun/端口等字段。
- 特权 helper 模式：当 `flclash-rs-helper.service` 正在运行、地址合法（`/run/user/<owner_uid>/flclash-rs-core*.sock`）
  且 helper 报告的内核 SHA-256 与宿主内核一致时，内核改由 helper 启动：宿主生成本地 Unix socket 地址与 32 位
  令牌 → `POST /start {address, token}`（HTTP-over-UDS，`x-flclash-helper-protocol: 1`，仅属主 uid 可访问）→
  helper 以真实 uid=属主、euid=root 拉起 `concord <address>` 并把令牌写入 stdin；宿主照常连接该 socket 完成
  HMAC 握手与 RPC。停止/断开/退出通过 `POST /stop {session_id}` 回收内核；helper 不可用时回退直接拉起本地
  concord（日志记录原因）。
- 订阅刷新：`reqwest` 拉取（gzip/deflate/brotli 及未标注压缩的响应体）→ 解析
  `subscription-userinfo` / `content-disposition` → 临时文件交给内核 `config.validate`
  （不合法时尝试 `convert.subscription` 转 YAML）→ 写回 profile 与 SQLite → 当前配置自动重载。
- 代理选择/模式切换/延迟测试/关闭连接/清缓存/刷新 Fake-IP/更新 Geo 数据等操作均映射到对应 RPC，
  并对选择、模式、测速状态做乐观更新，失败时由事件流自愈。

### 界面与主题

- 无边框窗口（1280×860，最小 1120×720）+ 自绘标题栏/侧边栏（208px，可拖拽、双击最大化、窗口按钮）。
- Material 3 种子配色：8 个强调色预设 × 4 种配色风格 × 明/暗 × 纯黑；四级表面（page/card/block/inset）、
  选中态填充徽标、状态色（success/warning/error）与对应 wash 容器色。
- 字体：Noto Sans CJK SC（中文）+ Inter/系统默认 + JetBrains Mono（等宽/日志/YAML 编辑器）+
  egui-phosphor（图标，含填充变体）；中英文完整双语。
- 弹窗/Toast/下拉/流量图均自绘；下拉弹层、模态滚动区域与输入光标推进等 egui 细节有专门单元测试覆盖。

## 构建与运行

前置：Rust 工具链（stable，1.85+ 即可）、Linux 桌面环境（X11/Wayland）、可用的 `concord` 内核二进制。

```bash
# 1. 构建内核（若尚未构建；原版仓库位于 ../FlClash/concord）
cd ../FlClash/concord && cargo build --release && cd -

# 2. 构建并运行
cargo build --release
./target/release/flclash-rs
```

开发构建 `cargo build` 即可（本仓库验证使用 debug 构建）；`cargo run -- --data-dir /tmp/flclash-dev`
可使用隔离数据目录；`cargo run -- --screenshot /tmp/shots` 可在不启动内核的情况下生成内置巡览截图。

> 若网络访问 crates.io 受限，可配置 cargo 镜像（例如 `~/.cargo/config.toml` 中将 `crates-io`
> 替换为 `sparse+https://rsproxy.cn/index/`，并设置 `net.git-fetch-with-cli = true`）。

### 打包为 Debian 安装包（.deb）

```bash
# 构建 release 版应用与 concord 内核（默认使用 ../FlClash/concord，可用 CONCORD_DIR 覆盖）
packaging/build-deb.sh

# 已构建过二进制时可跳过 cargo，直接重新打包
SKIP_BUILD=1 packaging/build-deb.sh

# 安装 / 卸载
sudo apt install ./dist/flclash-rs_0.1.0_amd64.deb
sudo apt remove flclash-rs
```

- 产物：`dist/flclash-rs_0.1.0_amd64.deb`（约 27.8 MB，安装占用约 81 MB，内置约 36 MB 的 release 版
  concord 内核与约 0.7 MB 的 `flclash-rs-helper`）。
- 脚本可配置：`CONCORD_DIR`（concord 仓库位置）、`CONCORD_BIN`（直接指定内核二进制）、`SKIP_BUILD=1`
  （复用 `target/release` 与 concord 的现成 release 产物）、`ARCH`（默认 `dpkg --print-architecture`）、
  `MAINTAINER`（control 的 Maintainer 字段）。
- 内核构建：脚本默认调用 concord 自身的 release 配置（fat LTO + codegen-units=1）；本机实测 4 分 48 秒
  产出约 36 MB 的 release 内核，与 host 协议完全兼容（见验证结果）。如需更快可用环境变量覆盖，例如
  `CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_RELEASE_OPT_LEVEL=2`
  约 3 分钟产出 59 MB 内核，同样已验证与 host 兼容。
- 依赖：`libc6 (>= 2.44), libgcc-s1`（本机 Ubuntu 26.10 / glibc 2.44 编译；更老的发行版请在目标系统
  重新运行 `packaging/build-deb.sh`）；`Recommends: pkexec, systemd`（安装特权 helper 时用于弹授权窗口与
  托管 systemd 服务，缺失时仍可使用 sudo 安装与直接拉起内核）。X11/Wayland 客户端库由 winit 在运行时按
  桌面会话动态加载，不列为硬依赖。
- 卸载软件包（`remove`/`purge`）时 `postrm` 会停用并删除 `flclash-rs-helper.service`（若已由应用内安装）并
  `daemon-reload`；**升级**（`upgrade`/`abort-upgrade`/`failed-upgrade`）时保留 helper 服务，由 `postinst`
  在 unit 存在时执行 `systemctl try-restart flclash-rs-helper.service`，使 helper 新二进制生效。

安装布局：

| 路径 | 内容 |
| --- | --- |
| `/usr/bin/flclash-rs` | 应用程序（`flclash-rs --help`） |
| `/usr/lib/flclash-rs/concord` | 内置 concord 内核（release 构建） |
| `/usr/lib/flclash-rs/flclash-rs-helper` | 特权 helper（`flclash-rs-helper --help`；内核 SHA-256 已固定） |
| `/usr/share/flclash-rs/{data,fonts,images}` | GEOIP/GEOSITE 数据库、等宽字体、应用图标 |
| `/usr/share/applications/flclash-rs.desktop` | 桌面入口（`Categories=Network`、`StartupWMClass=flclash-rs`） |
| `/usr/share/icons/hicolor/{128,256,512}x…/apps/flclash-rs.png` | 主题图标 |
| `/usr/share/doc/flclash-rs/{README.md,copyright}` | 文档与版权信息 |

安装后行为与源码运行一致：首次启动从 `~/.local/share/com.follow.clash` 导入；数据在
`~/.local/share/flclash-rs`；需要 TUN 时在「设置 → TUN」点击「安装特权服务」（`pkexec`/`sudo` 授权），
helper 以 root 启动内核（普通用户无需 root 运行整个应用）；也可选择 `sudo flclash-rs`（自动恢复调用用户
桌面会话并导入其数据，数据写入 `/root/.local/share/flclash-rs`）。桌面会话存在 `DISPLAY` 时默认使用
X11/XWayland 后端：标题栏关闭按钮按「退出时最小化到托盘」设置隐藏窗口，托盘「显示窗口」或再次启动应用
恢复窗口（见「第六轮修复」）。

### 命令行

```
flclash-rs [OPTIONS]

  --data-dir <DIR>      使用自定义数据目录（默认 ~/.local/share/flclash-rs）
  --minimized           启动时最小化到托盘（无托盘则自动显示窗口）
  --screenshot [DIR]    运行内置页面巡览并输出截图（默认 docs/screenshots），完成后退出
  --demo <FILE>         运行脚本化演示（动作 + 页面 + 截图）；FILE 不是脚本时回退到内置巡览
  -V, --version         版本信息
  -h, --help            帮助
```

环境变量：

| 变量 | 作用 |
| --- | --- |
| `FLCLASH_RS_CORE` | 指定 concord 内核二进制路径 |
| `FLCLASH_RS_DATA_DIR` | 数据目录（等价于 `--data-dir`） |
| `FLCLASH_RS_ASSETS` | 附加资源目录（`data/`、`fonts/`、`images/`） |
| `FLCLASH_SOURCE_DIR` | 首次导入时使用的原版 FlClash 数据目录（默认 `~/.local/share/com.follow.clash`） |
| `FLCLASH_RS_SIMULATE_SUDO` | 自动化钩子：不切换 uid 地仿真 `sudo` 会话恢复（配合 `SUDO_USER`/`SUDO_UID`/`SUDO_GID`） |
| `FLCLASH_RS_HELPER` | 指定 `flclash-rs-helper` 可执行文件路径（默认：可执行文件旁 → `/usr/lib/flclash-rs/` → 仓库 target） |
| `FLCLASH_RS_HELPER_SOCKET` | helper 本地 socket 路径（默认 `/run/flclash-rs/helper.sock`；测试钩子） |
| `FLCLASH_RS_HELPER_UNIT` | helper systemd 单元路径（默认 `/etc/systemd/system/flclash-rs-helper.service`；测试钩子） |
| `FLCLASH_RS_HELPER_ELEVATE` | 提权命令覆盖（默认依次尝试 `pkexec`、`sudo -n`；测试钩子） |
| `FLCLASH_RS_CORE_SHA256` | 固定 helper 期望的内核 SHA-256（打包时编入；运行时可覆盖，`--expected-sha` 等价） |
| `FLCLASH_HELPER_OWNER_UID` / `FLCLASH_HELPER_OWNER_GID` | helper 属主 uid/gid（等价于 `--owner-uid/--owner-gid`；默认由 pkexec/sudo 解析） |
| `FLCLASH_RS_NATIVE_WAYLAND` | 保留原生 Wayland 后端（不切换到 X11/XWayland）；该后端下无法隐藏到托盘，关闭按钮回退为最小化窗口；托盘「显示窗口」/再次启动会请求用户注意（GNOME 弹「已就绪」通知，点击通知恢复窗口） |

只要桌面会话存在 `DISPLAY`，程序默认使用 X11/XWayland 后端（自动化与交互运行均如此：Wayland 原生后端
无法隐藏/取消最小化/聚焦窗口，关闭到托盘、托盘恢复与 `--minimized`/静默启动依赖 X11 的可见性控制），
自动化运行时还能保证窗口被遮挡/锁屏时仍能稳定拿到帧并截图；`FLCLASH_RS_NATIVE_WAYLAND=1` 可保留原生
Wayland 后端（纯 Wayland 无 `DISPLAY` 时自动回退到该行为）。

特权 helper 也提供命令行（安装包路径 `/usr/lib/flclash-rs/flclash-rs-helper`）：

```
flclash-rs-helper [run|install|uninstall|version|help]

  run       启动守护进程（--socket、--owner-uid/--owner-gid、--core、--expected-sha）
  install   写入并启用 systemd 服务（--unit-dir、--no-systemctl；需 root，通常经 pkexec/sudo 调用）
  uninstall 停用并删除 systemd 服务（--unit-dir、--no-systemctl）
```


### 数据目录

| 路径 | 内容 |
| --- | --- |
| `~/.local/share/flclash-rs/flclash.sqlite` | 设置与配置元数据（`kv` / `profiles` 表） |
| `~/.local/share/flclash-rs/profiles/<id>.yaml` | 各配置的 YAML 文件 |
| `~/.local/share/flclash-rs/core/config.yaml` | 合并后交给内核的最终配置 |
| `~/.local/share/flclash-rs/core/` | 内核 home（GeoIP/GeoSite、规则集/代理集缓存、`ruleset/`） |
| `~/.cache/flclash-rs/` | 缓存 |
| `~/.config/flclash-rs/` | 系统代理备份（`system_proxy_backup.json`）等 |
| `~/.config/autostart/flclash-rs.desktop` | 开机自启动项（由设置自动同步） |
| `/run/flclash-rs/helper.sock` | 特权 helper 本地 socket（0666 + `SO_PEERCRED` 校验仅属主 uid 可访问） |
| `/etc/systemd/system/flclash-rs-helper.service` | 特权 helper 的 systemd 服务单元（安装特权服务后存在） |
| `/usr/lib/flclash-rs/flclash-rs-helper` | 特权 helper 可执行文件（由 `.deb` 安装；源码树可用 `target/release/`） |

> 以 `sudo` 运行时数据目录为 `/root/.local/share/flclash-rs`（独立于普通用户数据；内核 socket 为
> `<data>/core.sock`，单实例锁也在该目录）。sudo 会话不会修改调用用户的开机自启项。

首次启动时若存在原版 FlClash 数据目录（`~/.local/share/com.follow.clash`），自动导入：

- **配置**：`database.sqlite` 的 `profiles` 行与 `profiles/<id>.yaml`；同时把 `profiles/providers/<id>/`
  下已缓存的规则集/代理集文件按 YAML 中声明的相对路径迁移到内核 home（离线即可用）。
- **设置**：`shared_preferences.json` 中的外观/语言/网络/延迟测试/代理列表/窗口/模式/TUN/DNS 等字段，
  未支持的字段记入导入警告。
- **保持原样**：原版开启的 TUN（`tunEnable: true`）按原样导入（见「已知限制」）；系统代理不自动接管。

## 自动化与验证

```bash
# 全量测试（单元测试 + 数据流测试 + 真实内核集成测试 + 界面测试）
cargo test --workspace

# 内置合成巡览截图（无需内核/网络）
cargo run -- --screenshot /tmp/flclash-shots

# 脚本化演示（合成数据）
cargo run -- --demo examples/demo.txt --screenshot /tmp/flclash-demo

# 真实内核联调（隔离数据目录 + live 脚本；详见下）
cargo run -- --data-dir /tmp/flclash-live --demo /tmp/live.txt --screenshot /tmp/flclash-live-shots
```

### 演示脚本

`--demo` 脚本为逐行命令（`#` 注释），第一行 `synthetic`（使用内置夹具，不启动内核）或
`live`（转发到真实引擎并等待状态）。支持命令见 `crates/flclash-gui/src/demo.rs` 顶部与
`examples/demo.txt`：

```
synthetic | live | page <dashboard|proxies|profiles|requests|logs|settings|about>
requests-tab <connections|dns> | settings-section <appearance|general|network|tun|advanced>
edit-profile [id] | add-profile [url|file|custom] | delete-profile [id] | close-dialogs
conn-detail [id|off] | dns-detail | confirm-close-all [off]
logs-paused | logs-cleared | locale <zh|en> | theme <dark|light|system>
mode <rule|global|direct> | select-proxy <group|proxy> | test-delay <proxy>
connect | disconnect | start-engine | stop-engine | apply-profile [id] | refresh-profile [id]
probe | probe-fail [message] | refresh-states | toast <level> <text>
wait <ms> | wait-connected <ms> | wait-running <ms> | frames <n>
shot <name> | quit
```

合成模式下的 `mode` / `select-proxy` / `test-delay` / `connect` / `start-engine` / `stop-engine` 等会
直接修改合成快照并即时渲染；此时引擎处于 **passive** 模式，任何引擎调用都会被拒绝且不会拉起内核。


## 与原版 FlClash 的对应关系

| FlClash（Dart/Flutter） | FlClash RS（Rust/egui） |
| --- | --- |
| `lib/views/dashboard` | `crates/flclash-gui/src/pages/dashboard.rs` |
| `lib/views/proxies` | `pages/proxies.rs` |
| `lib/views/profiles` | `pages/profiles.rs` + `pages/profiles/` |
| `lib/views/connection` | `pages/requests.rs` |
| `lib/views/logs` | `pages/logs.rs` |
| `lib/views/config/*` | `pages/settings.rs` + `pages/settings/` |
| `lib/views/about` | `pages/about.rs` |
| `lib/views/theme*` | `theme.rs`、`components/` |
| `lib/core/*`（RPC 客户端、控制器） | `flclash-core::{ipc, engine, core_process, profile, store}` |
| `lib/common/task.dart`（订阅解析/清洗） | `flclash-core/src/profile.rs` |
| 自动更新定时任务 | `flclash-core/src/auto_update.rs` + `app.rs` 周期检查 |
| 系统托盘/系统代理/自启动 | `flclash-core/src/system/*` |
| `services/helper`（特权 helper 服务） | `crates/flclash-helper`（独立二进制 + systemd 单元；协议与安全模型自研） |
| 内核经 helper 启动（原版 helper 拉起 core） | `flclash-core::{helper, core_process}`（`POST /start`；不可用时回退直接拉起） |
| `lib/providers/actions/system.dart`（关闭窗口/最小化到托盘） | `crates/flclash-gui/src/app.rs`（`close_action` / `startup_visibility`；默认 X11/XWayland，Wayland 回退最小化） |
| `assets/` | `flclash-rs/assets/`（字体、Geo 数据、图标） |

## 已知限制

- 仅提供 Linux 桌面实现；托盘依赖 StatusNotifierItem（GNOME 需 AppIndicator 扩展；无 StatusNotifierWatcher
  时托盘不可用并回退为无托盘运行：关闭窗口按设置直接退出；本机存在 watcher 的会话中已验证正常注册）。
  **关闭到托盘/恢复依赖 X11/XWayland**：会话存在 `DISPLAY` 时默认走 X11/XWayland 后端（隐藏、托盘
  「显示窗口」/再次启动恢复、`--minimized`/静默启动均生效）；`FLCLASH_RS_NATIVE_WAYLAND=1` 或纯 Wayland
  无 XWayland 时回退为原生 Wayland（winit 无法隐藏/取消最小化/聚焦窗口）：关闭按钮只会最小化窗口（不会
  「点了没反应」），托盘「显示窗口」与单实例唤醒无法直接恢复窗口——会经 `xdg_activation` 请求用户注意，
  GNOME 弹「“FlClash RS” 已就绪」通知，点击通知或从任务栏/概览恢复（开启勿扰模式时可能只在通知中心显示）。
- 源码运行时依赖外部 `concord` 内核二进制（`.deb` 安装包已内置 release 版 concord 与 `flclash-rs-helper`，
  见「打包为 Debian 安装包」；源码树与仓库内开发二进制仍按查找顺序优先使用外部核）。**TUN 免 root**：在
  「设置 → TUN」安装特权服务即可（helper 以 root 启动内核，应用保持普通用户运行）；若未安装或 helper 未
  运行，引擎回退为直接拉起内核（普通用户启用 TUN 时内核进入 Running 并报告 TUN 故障，界面显示「部分服务
  未生效」警告条，在「设置 → TUN」关闭 TUN 即恢复；原版开启 TUN 时导入会保留该设置）。仍支持
  `sudo ./flclash-rs` 兜底（自动恢复调用用户桌面会话并导入其数据，见「以 root / sudo 运行」）。helper
  安装要求 helper 可执行文件及其父目录为 root 所有且非组/全局可写，因此源码树里直接运行 `install` 会被
  安全校验拒绝（源码运行请使用 `.deb` 安装的 helper，或部署到 root 所有目录后再安装）。


## 许可与致谢

- 界面与功能对齐 [FlClash](https://github.com/concord-net/FlClash)（GPL-3.0）与
  [prism_ui](https://github.com/chen08209/prism_ui) 的设计语言；内核协议来自
  [concord](https://github.com/concord-net/concord)；项目以 GPL-3.0 发布。
- 字体：Noto Sans CJK SC、JetBrains Mono；图标：[egui-phosphor](https://github.com/Amjad50/egui_phosphor)。
