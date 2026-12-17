# FlClash RS

用 **Rust** 重写的 [FlClash](https://github.com/chen08209/FlClash) 桌面客户端（Linux / egui），
复用 FlClash 的 Rust 内核 **concord**，完整实现了客户端侧的协议接入、配置/订阅管理、
系统集成与界面。

> 原版 FlClash 是 Flutter（Dart）桌面应用 + Rust 内核（concord）。本项目将其桌面端整体改写为
> 纯 Rust 工作区：`egui` 绘制界面、`tokio` 驱动内核进程与 RPC、`rusqlite` 读写数据、
> 自绘无边框标题栏与 Material 3 风格主题；内核继续使用 concord（通过 Unix socket + JSON-RPC 2.0 接入）。
>
> 代码规模：64 个 `.rs` 文件，约 4.61 万行（源码约 4.08 万行 + 测试约 0.53 万行）；352 个非忽略测试全部通过
> （另有 11 个真实内核/系统 `#[ignore]` 用例）。另提供 `packaging/build-deb.sh`，一条命令生成可直接安装的
> Debian 安装包（内置 concord 内核、特权 helper 服务、GEO 数据、字体图标与桌面入口）。

![仪表盘](docs/screenshots/01-dashboard.png)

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
- **自动化验证**：`--screenshot [DIR]` 内置页面巡览（合成数据，无需内核/网络）；`--demo <FILE>`
  可脚本化执行动作、页面跳转、演示状态并截图，既支持 `synthetic` 也支持 `live`（真实内核）。
- **Debian 安装包**：`packaging/build-deb.sh` 构建并打包为 `dist/flclash-rs_<版本>_<架构>.deb`，
  内置 concord 内核、特权 helper（`flclash-rs-helper`，内核 SHA-256 在打包时固定）、GEO 数据库、字体与
  图标、`.desktop` 入口和 hicolor 图标；安装后可从应用菜单或 `flclash-rs` 启动，无需源码树与原版
  FlClash 仓库（见「打包为 Debian 安装包」）。

## 第二轮修复（遗留问题）

- **TUN 权限可感知**：TUN 设置页新增「当前权限」提示行（普通用户 / 已提权）；内核进入 Running 但服务故障时，
  仪表盘显示持久黄色「部分服务未生效」警告条（悬停查看完整故障列表），并弹出 Warning Toast（3 秒内相同通知去重）。
- **出口 IP 探测失败可见**：探测进行中显示「检测中…」，失败后保持「检测失败」+ 提示与错误原因（悬停查看），
  不再回落到「尚未检测」；自动探测失败不会无限重试，成功结果保留到下次探测/断开，停止引擎后清空。
- **订阅自动更新**：新增 `flclash-core::auto_update::AutoUpdateScheduler`（到期判断、防重入、失败退避 60–1800s、
  保留已删除配置的调度状态），并在 GUI 侧每 5 秒节流检查；刷新走 `profile::refresh_url_profile`（本地/远程订阅均可），
  完成后 `ReloadProfiles` + 当前配置 `Reapply` + Toast。演示/截图模式下不启用。
- **配置保存失败不丢内容**：`SaveProfileContent` 失败回传 `ProfileSaveFailed`，重新打开编辑器并保留用户输入与内联错误；
  编辑器内修改内容即清除错误；成功路径不变。核心侧在写盘前拒绝非映射 YAML（注释-only、空文档、序列、标量），
  原文件与元数据保持不变；错误前缀不再出现重复的 `invalid config:`。
- **首次启动与自启同步**：开机自启项与 `autoLaunch`/`silentLaunch` 设置双向对齐（含静默启动 `--minimized`），
  首次运行/导入后自动写入，关闭开关即移除；安装目录移动后重新启用也会更新路径。
- **界面细节**：修复浅色主题 + 纯黑模式同时开启时错误使用纯黑表面；修复关于页三栏间距、设置行 RTL 后缀/色板顺序、
  连接详情 24 行自适应高度（不再裁切）与编辑/自定义弹窗高度、代理页搜索/排序间距、请求页英文占位符等。

## 第三轮修复（sudo 运行支持）

- **问题**：`sudo ./flclash-rs` 时 `sudo` 重置环境（`HOME=/root`，清空 `XDG_RUNTIME_DIR`、
  `DBUS_SESSION_BUS_ADDRESS`、`WAYLAND_DISPLAY`/`DISPLAY`、`XAUTHORITY`）：托盘先报
  `D-Bus session bus unavailable (unix:path=/run/user/0/bus)`，随后桌面会话不可用、数据目录变为
  `/root` 且无法从原版数据导入。
- **会话恢复**：新增 `flclash-core::session`（`recover_sudo_session`，启动最早阶段调用；按
  `SUDO_UID`/`SUDO_USER`/`PKEXEC_UID` 与 `/etc/passwd` 解析调用用户）：仅补充**未设置**的
  `XDG_RUNTIME_DIR`、`DBUS_SESSION_BUS_ADDRESS`、`WAYLAND_DISPLAY`（优先 `wayland-0`，忽略 `.lock`）、
  `XAUTHORITY`（`/run/user/<uid>/.mutter-Xwaylandauth*`）与 `DISPLAY=:0`（存在 `/tmp/.X11-unix/X0`），
  日志输出 `recovered session env [..]`；找不到会话时给出 `sudo -E` 提示。
- **导入与隔离**：root 数据目录独立（`/root/.local/share/flclash-rs`），首次运行自动把 `FLCLASH_SOURCE_DIR`
  指向调用用户的 `~/.local/share/com.follow.clash` 完成导入（root 目录已有空库/设置但无配置时也会导入）；
  单实例锁与内核 socket 均放在 root 数据目录（`core.sock`），不占用调用用户的 runtime dir、也不与普通用户
  实例冲突；sudo 下跳过开机自启同步，界面修改自启动时提示以普通用户设置。
- **错误提示**：无显示环境时打印 `no graphical display detected ...` 与 `failed to start the GUI` 提示；
  `--help` 增补 sudo 说明与 `FLCLASH_RS_SIMULATE_SUDO` 仿真钩子。
- **验证**：`session::tests` 9 项通过；非 root 环境用
  `env -i HOME=... SUDO_USER=chanlim SUDO_UID=1000 SUDO_GID=1000 FLCLASH_RS_SIMULATE_SUDO=1` 仿真 root 启动，
  验证恢复日志、自动导入（1 个配置 + 设置，31 节点）、X11 自动巡览 7 张、Wayland 真实交互会话
  启动/截图/内核启动（`core.sock` 位于数据目录）、无显示环境提示；仿真未提权，TUN 仍显示权限故障条，
  实际 `sudo` 以 root 运行时应可正常创建 TUN（见「以 root / sudo 运行」）。见 `31-sudo-session-simulated`。

## 第四轮：特权 helper（普通用户提权安装服务，支持 TUN）

- **目标**：普通用户免 root 使用 TUN（原版 FlClash 的等价能力），同时保持「内核崩溃不拖垮界面、内核以 root
  创建 TUN 但不以 root 拥有用户文件」的安全模型。
- **组成**：新增独立二进制 `crates/flclash-helper`（`flclash-rs-helper`）：
  - `run`：常驻守护进程，监听 `/run/flclash-rs/helper.sock`（0666，但用 `SO_PEERCRED` 校验对端 uid 必须等于
    属主用户；协议头 `x-flclash-helper-protocol: 1`；仅 `GET /ping`、`POST /start`、`POST /stop`），
    以 root 启动内核：`setresgid(owner_gid, 0, 0)` + `setresuid(owner_uid, 0, 0)`（真实 uid=属主、euid=root，
    因此 TUN 能力可用而内核写出的文件仍归用户所有），stdin 写入 32 位十六进制会话令牌，stderr 转发为
    `[concord] ...`；内核退出即回收；收到 SIGTERM 时终止全部内核并清理 socket。
  - `install` / `uninstall`：写入/删除 `/etc/systemd/system/flclash-rs-helper.service`
    （`ExecStart=<helper> run`、`Environment=FLCLASH_HELPER_OWNER_UID/GID`、`RuntimeDirectory=flclash-rs`、
    `Restart=on-failure`）并执行 `daemon-reload` + `enable` + `restart` / `disable --now`；安装前校验 helper 可执行文件及其父
    目录为 root 所有且非组/全局可写（源码树里用户可写的调试二进制会被拒绝），已有 unit 属他人时拒绝替换。
  - 属主 uid/gid 由 `PKEXEC_UID`/`SUDO_UID` + `SUDO_GID`（或 `id -g <uid>`）解析；`--owner-uid/--owner-gid`、
    `--socket`、`--unit-dir`、`--core`、`--expected-sha`、`--no-systemctl` 可覆盖（测试/调试用）。
  - **内核一致性**：打包时把内置 concord 的 SHA-256 编入 helper（`FLCLASH_RS_CORE_SHA256`），`/start` 前校验
    实际内核文件；宿主也校验 helper 报告的 core sha 与自身内核一致才走 helper，否则回退直接拉起。
- **宿主侧**（`crates/flclash-core/src/helper.rs` + `core_process.rs` + `engine.rs`）：
  `helper::status()` 探测 socket + systemd unit → `NotInstalled / InstalledNotRunning / Running`；
  `core_process::spawn` 在 helper `Running`、地址合法（`/run/user/<owner_uid>/flclash-rs-core*.sock`）且 core
  sha 一致时经 helper `POST /start {address, token}` 启动内核（stdout/stderr 经 helper 日志），否则回退直接
  拉起本地 concord（记录 `[core] helper not used: <原因>`）；停止/退出通过 helper `POST /stop {session_id}`
  回收内核，helper 不可用时回退本地终止；`CoreProcess::Drop` 只做 best-effort 停止，不删除 socket 文件
  （避免旧会话延迟 Drop 误删新会话 socket 的竞态）。
- **界面**（设置 → TUN 顶部「特权服务」卡片）：未安装 → 显示「安装特权服务」按钮与手动命令提示；
  已启用 → 「已启用 · 内核由特权服务以 root 权限启动 / TUN 可用；无需以 root 身份启动整个应用」+
  「卸载特权服务」按钮；已安装但未运行 / 版本不匹配 → 黄色提示 + 「重新安装」；操作进行中按钮显示忙碌并禁用
  （等待授权期间显示「正在请求管理员授权…」）；失败弹出 Error Toast（含提权失败原因与手动命令提示）；
  操作结果与 2 秒轮询共同刷新卡片。内核重启由统一的状态式同步完成（见「第五轮修复」）：操作成功时只更新
  状态与提示，若 helper 尚不可用则提示「服务尚未就绪，就绪后会自动切换内核」，待 helper 就绪后自动切换内核。
- **验证（本机实测）**：
  - `flclash-helper`：69 项测试全部通过（库 52 + 主程序 9 + `tests/helper_run.rs` 8），覆盖 CLI/version/help、
    install 非 root 报错、uninstall 幂等、core 缺失/SHA 不匹配拒绝、HTTP 响应与协议头、socket 0666、
    start/stop/重复地址/未知 stop/SIGTERM 清理、非属主 403、二次 helper 拒绝、陈旧 socket 替换；并修复了
    `hub::tests::stale_sockets_are_replaced_and_non_sockets_are_never_removed` 的偶发 flake：探活由
    「`connect` 成功即存活」改为**协议感知**（发送 `GET /ping`，按是否收到应答判断；200ms 超时内无应答仍视为
    存活不抢占），回归 15+ 次连续全过（内核 7.3 的 socket 拆解时序竞态下 `connect` 偶发误成功）。
  - 真实内核 E2E：`cargo test -p flclash-core --test helper_flow` 通过（helper 真实启动 concord，PID 由 helper
    持有、stop/清理正确）；界面端到端用测试模式的 helper（非 root，`--socket /tmp/...`，`--core` 指向 release
    concord，`--elevate` 测试钩子模拟 pkexec）验证：安装 → 内核经 helper 重启（`[engine] starting core via
    privileged helper`，内核 PID 的父进程为 helper）→ 真实订阅 31 节点/5 分组进入 Running → 停机/退出时
    内核被回收；TUN 开启/关闭（测试模式非 root 时内核报 `Operation not permitted` 并显示「部分服务未生效」
    警告条，关闭后清除）；卸载 → helper 退出并回收内核（引擎回到「已停止」）→ 重新点击「连接」回落为
    直接拉起内核；提权失败路径显示 Error Toast。见 `32-helper-not-installed`、`33-helper-running`、
    `34-helper-live-dashboard`、`35-helper-live-stopped`、`36-helper-install-failed`、
    `37-helper-tun-fault-nonroot`、`38-helper-uninstalled`。
  - 本机无免密 sudo，真实 `systemctl` 安装/卸载由用户在桌面实际执行（journal 已确认 `daemon-reload`/`enable`/
    `restart` 与 helper 启动成功）；真实 TUN 设备创建已在真实 root helper 上验证（见「第五轮修复」与「已知限制」）。

## 第五轮修复（安装 helper 后 TUN 仍不可用：内核切换与升级/就绪时序）

- **现象（首报）**：在桌面安装 `.deb` 并启动应用（自动运行直接拉起内核）后，于「设置 → TUN」点击「安装特权服务」：
  helper 服务正常启动、卡片显示「已启用 · 内核由特权服务以 root 权限启动」，但 TUN 仍报
  `tun start failed at tun device: Operation not permitted (os error 1)`（仪表盘「部分服务未生效」琥珀条，
  普通用户内核 `CapEff=0`）。helper 启动内核机制本身正确：实测经真实 helper 启动的内核 `Uid: 1000 0 0 0`、
  `Gid: 1000 0 0 0`、`CapEff=000001ffffffffff`，可正常创建 TUN 设备（设备名 `FlClash`）。
- **根因（两处）**：
  1. 内核是在安装 helper **之前**由应用直接拉起的无权限进程；第一版修复改为「轮询边沿切换」（helper 由不可用
     变为可用且引擎正在运行时自动重启内核），但**边沿式**在「helper 就绪时引擎尚未进入 Running（自动运行
     apply 进行中）」时会把「就绪」信号消耗掉——之后引擎进入 Running 也不再切换，直连内核持续运行 →
     TUN 仍 EPERM、`ip a` 看不到 TUN 网卡（用户二次反馈）。
  2. `.deb` 的旧 `postrm` 在**升级**时也会停用并删除 helper 服务（19:43 用户 `apt install` 新包时旧包 postrm
     把正在运行的 helper 停掉并删了 unit），导致升级后应用启动时 helper 不可用、先回退直连内核，把切换问题
     放大。
- **修复（第二轮，状态式）**：
  - `EngineSnapshot.core_via_helper: bool`（`flclash-core/src/model.rs`）：内核经 helper 启动时置 true，
    断开/停止/退出/启动失败等所有重置点归零；`CoreProcess::is_helper_managed()` 暴露内核是否由 helper 托管；
    `helper::address_supported()` 校验宿主 socket 路径（默认 `/run/user/<uid>/flclash-rs-core.sock` 与
    `--data-dir` 的 `flclash-rs-core-<pid>.sock` 均接受）。
  - `app.rs` 改为**状态式同步**：`helper_switch_action(helper_usable, helper_was_usable, core_running,
    core_via_helper)` → `None / ToHelper / ToDirect`：引擎正在运行且 helper 可用但当前内核非 helper 托管 →
    `ToHelper`（`engine.disconnect()` + `apply_profile(id, true)`）；helper 从可用变为不可用且内核由 helper
    托管 → `ToDirect`（先断开，由用户重新连接时回落直连，不再自动重连以免 helper 已卸载时循环）。`sync_helper_transition`
    在每轮 `logic()` 中执行，用 20 秒 `helper_switch_pending` 去重（一次切换只触发一次，20 秒内不重复）；
    `HelperOpDone` 只更新状态、忙碌标志与 Toast（不再直接重起内核）：成功但 helper 尚未就绪时输出 Warning
    Toast「特权服务已安装，服务尚未就绪；就绪后会自动切换内核」，后续由状态式同步接管。
  - 日志：`privileged helper is usable while a directly started core is running; restarting the core through it`、
    `privileged helper became unavailable; leaving the current core as it is`、`privileged helper install=… ok=…`。
  - 打包：`packaging/deb/postrm` 仅在 `remove|purge|disappear` 时停用并删除 helper unit（升级/abort 不再删除）；
    `packaging/deb/postinst` 在 unit 存在时 `systemctl try-restart flclash-rs-helper.service`（升级后让 helper
    新二进制生效）。
  - 单测：`helper_transition_tests` 重写为状态式 4 项（切换/不重复/卸载转直连/未运行不触发）；`helper` 新增
    `address_supported` 测试；GUI 测试 65 项（第六轮新增关闭/隐藏测试后 70 项；第八轮后 76 项；第九轮后 79 项）。
- **验证（本机实测）**：
  - **测试 A（运行中安装）**：fake-elevate 安装 helper 并立即就绪 → 日志 `privileged helper is usable while a
    directly started core is running; restarting the core through it` → `[engine] starting core via privileged
    helper (pid=1377729, session=7d7df11a…)`；旧直连内核被替换，仅一次重启。
  - **测试 B（延迟就绪）**：fake-elevate 安装后 6 秒 helper 才监听 → 安装返回 ok=true 但未就绪：卡片显示
    「已安装但未运行」，Warning Toast「特权服务已安装，服务尚未就绪；就绪后会自动切换内核」（`40-helper-not-ready`）；
    约 1 秒后轮询检测到可用并自动切换 → `[engine] starting core via privileged helper (pid=1378357, session=ff6c2959…)`，
    内核父进程=helper；无重复重启。
  - **测试 C（真实 root helper + TUN 生效）**：用户桌面已安装的 root helper（`/run/flclash-rs/helper.sock`，
    euid=0，pin sha `e9a6715a…`）+ 隔离数据目录 `/tmp/fix-tun-e2e`（TUN 开、`auto-route=false`、
    `auto-detect-interface=false`、`dns-hijack=[]` 以免改动宿主网络）：`[engine] starting core via privileged
    helper (pid=1378658, session=49550e50…)`；`ip -o link` 出现 **`FlClash`** 网卡
    （`<POINTOPOINT,MULTICAST,NOARP,UP,LOWER_UP> mtu 1500 qdisc mq state UNKNOWN ... link/none`）于启动后
    2 秒；内核 `Uid: 1000 0 0 0`、`Gid: 1000 0 0 0`、`CapPrm/CapEff=000001ffffffffff`；仪表盘「运行中」
    且**无**「部分服务未生效」故障条（`41-tun-live-working`）；退出后 `FlClash` 设备移除、宿主路由未变。
  - **旧已装二进制回归**：对用户机上已安装的旧 release（19:40 构建，sha `13afbfe2…`）验证：helper 已在运行时
    重启应用 → 1 秒内 `FlClash` 设备出现、内核父进程=helper（`[engine] starting core via privileged helper
    (pid=1381494, session=97be0326…)`）—— 即**重启应用（或断开再连接）即可让 TUN 生效**，无需先重装 deb。
  - `cargo test --workspace`：352 个非忽略测试通过 / 11 ignored（第六轮新增 `close_action_tests` 5 项；
    第七轮新增 watch 打开预算与 apply 失败态 3 项；第八轮新增 applying/conn_state/start_profile 9 项；
    第九轮新增 refresh_states/辅助命令不拉起内核与代理页空态 5 项；第十轮新增 profile 预览与停止态
    选择持久化 4 项）；
    `cargo check --workspace` 无警告。
- **注意**：TUN 网卡名为 `FlClash`（`ip a` / `ip link` 查看）；开启 `auto-route` 时该网卡会按设置接管系统路由，
  TUN 开关切换时界面会提示可能造成短暂断流。从旧版 `.deb`（≤19:40 构建）升级时，旧包 `postrm` 会删除 helper
  服务，升级后需在「设置 → TUN」再点一次「安装特权服务」（或先启动应用再安装）；使用新包升级则不再丢失 helper。

## 第六轮修复（关闭按钮不关闭：默认 X11/XWayland 后端 + Wayland 回退最小化）

**现象（用户反馈）**：在 Wayland 桌面会话（Ubuntu 26.10 / GNOME）中，点击主窗口标题栏右上角关闭按钮后
窗口既不关闭也不隐藏 —— `close_requested` 实际已按设置走了「隐藏到托盘」分支，但窗口仍然可见。

**根因**：
- winit 0.30 的 Wayland 后端无法隐藏窗口：`wl_window::set_visible` 为空操作、`set_minimized(false)` 被忽略、
  `focus_window()` 为空。Wayland 原生会话中 `ViewportCommand::Visible(false)`（隐藏到托盘）不会让窗口消失；
  本机 journal 可见每次点击关闭只打印 `[flclash-rs] minimized to tray`，窗口照旧。原版 FlClash 用 GTK
  `window.hide()`（Wayland 下可隐藏），egui/winit 无等价能力。
- 附带发现：eframe 0.38 首帧渲染后会无条件 `window.set_visible(true)`，覆盖 `with_visible(false)`，因此
  `--minimized` / 静默启动（`silentLaunch`）此前不会真正隐藏窗口。

**修复**：
- **默认 X11/XWayland 后端**（`crates/flclash/src/main.rs`）：只要会话存在 `DISPLAY`（XWayland 或 X11），
  交互与自动化运行都移除 `WAYLAND_DISPLAY`/`WAYLAND_SOCKET` 走 X11 后端（winit X11 的
  `set_visible`/`set_minimized`/`focus_window` 完整可用），日志输出 `[flclash-rs] using X11/XWayland backend
  (Wayland cannot hide/restore windows; set FLCLASH_RS_NATIVE_WAYLAND=1 to force native Wayland)`；
  `FLCLASH_RS_NATIVE_WAYLAND=1` 保留原生 Wayland 后端。窗口物理尺寸与原生 Wayland 视觉一致
  （XWayland scale 2.0 经 mutter 1.5 缩放 ≈ 原生 1.3333，逻辑 1280×860）。
- **关闭 / 启动可见性纯函数**（`crates/flclash-gui/src/app.rs`）：`CloseAction { Hide, Minimize, Quit }` +
  `close_action(can_hide, native_wayland)`：`minimizeOnExit && tray` 时 X11 → `Hide`（`CancelClose` +
  `Visible(false)` + `hidden=true` + 日志 `[flclash-rs] minimized to tray`）；原生 Wayland → `Minimize`
  （`CancelClose` + `Minimized(true)` + 日志 `... (native Wayland: window minimized, restore from the taskbar)`）；
  否则 `Quit`。`StartupVisibility { Show, Hide, Minimize }` + `startup_visibility(tray_present, native_wayland)`
  在 `first_tick` 首帧后显式隐藏（`--minimized`/静默启动真正隐藏，日志
  `[flclash-rs] started minimized to tray`）；`native_wayland_backend()` 检测 `WAYLAND_DISPLAY`/`WAYLAND_SOCKET`。
- **原生 Wayland 回退与恢复兜底**：关闭按钮 = 最小化窗口（不再无反应）；由于 winit 的 `set_visible`/
  `set_minimized(false)`/`focus_window` 在 Wayland 上为空操作（xdg-shell 也没有客户端取消最小化/聚焦的请求），
  托盘「显示窗口」与单实例唤醒改为发送 `ViewportCommand::RequestUserAttention(Informational)`：winit 经
  `xdg_activation_v1` 申请 token 并对窗口 `activate`（不带 seat/serial，mutter 无法校验 → 对最小化/被遮挡
  窗口置 demands-attention），GNOME 的 `WindowAttentionHandler` 随即弹出「“FlClash RS” 已就绪」通知，
  点击通知由 `Main.activateWindow` 取消最小化并激活窗口；也可从任务栏/概览恢复。日志记录
  `show request on native Wayland cannot unminimize the window; requested user attention (click the
  notification or use the taskbar to restore it)`。
- **单测**：`close_action_tests` 5 项（隐藏 / 最小化 / 退出 / Wayland 环境检测 / `startup_visibility`）；
  GUI 测试 70 项（第八轮后 76 项，第九轮后 79 项）、全量 334 个非忽略测试通过（第八轮后 343 个，第九轮后 348 个，
  第十轮后 352 个）。

**验证（本机实测）**：
- Xvfb :5（1600×1000）+ `xdotool`：`minimizeOnExit=true` 点标题栏关闭 → 日志 `minimized to tray`、窗口
  `IsUnMapped`、进程存活；启动第二实例 → `another instance is already running; signalled it to show`、窗口
  恢复 `IsViewable`；`minimizeOnExit=false` 点关闭 → 进程退出；`--minimized` 启动 → 日志
  `started minimized to tray`、`IsUnMapped`，第二实例 → `IsViewable`；`WAYLAND_DISPLAY=wayland-0 DISPLAY=:5`
  → 日志显示选择 X11/XWayland 后端且窗口开在 `:5`。
- **真机 XWayland（用户桌面 `:0`，scale 2.0）**：`DISPLAY=:0` 启动（会话自带 `WAYLAND_DISPLAY=wayland-0`
  被自动移除）→ 窗口 `2560x1720+640+340`（逻辑 1280×860）正常显示；`xdotool` 点击侧栏「代理」（逻辑
  85,132 → 物理 810,604）切页生效；点击关闭按钮（逻辑 1250,22 → 物理 3140,384）→ 日志
  `[flclash-rs] minimized to tray`、窗口 `IsUnMapped` ✓。
- 说明：`xdotool windowclose` 直接销毁窗口会触发 winit X11 panic（人工销毁窗口的测试伪影，非产品路径）；
  真实关闭走标题栏按钮，已验证正常。

## 第七轮修复（连接后关闭再打开一直显示「正在连接」：watch 打开预算 + 应用失败置 Failed + 诊断日志）

**现象（用户反馈）**：连接正常后退出应用，再次打开并从仪表盘点「连接」，仪表盘一直停在浅棕色
「连接中 + v0.1.0」+ spinner（按钮为「断开连接」、左下「引擎已停止」、代理节点「尚未加载代理组」），
代理页一直是 spinner +「正在连接核心…」，等待 3 分钟也不恢复；`minimized to tray` / 退出均正常。

**现场与根因分析**：
- 用户会话 journal：`[engine] starting core via privileged helper (pid=1419354, session=593c…)` 之后
  `connected=true`（`core.hello`/`core.init` 已通过）但 `config.yaml` 未写入、无 TUN、无任何
  `[engine] open watch … failed` / `应用配置失败` 等错误行 —— 即会话启动停在「init 成功之后、写配置之前」
  的成功路径上；另一会话还出现内核启动到 TUN 出现间隔 38.9 秒、TUN 10 秒后被移除的异常。
- 代码层面对照：`start_session` 在 `core.init` 成功后立刻置 `connected=true`（`engine.rs` 唯一一处），
  随后才**串行**打开 7 个 watch（`engine.state` / `events.watch` / `traffic.watch` / `proxy.watch` /
  `connection.watch` / `log.watch` / `dns.watch`），每个 `open_watch` 走 `DEFAULT_CALL_TIMEOUT=120s`；
  `apply_inner` 没有整体超时，worker 又是单线程串行处理命令 —— 任一 `open_watch` 被内核拖住都会让
  `apply_inner` 卡住数分钟，且期间所有命令（包括「断开连接」→`StopEngine`）都在队列里排队，界面就表现为
  「一直显示正在连接、无法连接」。同时失败路径只 `report` 不更新 `engine.state`：`connected=true` +
  `Created/Initialized` 仍被 `conn_state` 判为「连接中」，失败后界面不会变成「启动失败」。
- 本机用真实数据目录 + 真实 root helper + 用户桌面 `:0` 做了多轮端到端复现（启动后立即点连接、断开→重连、
  托盘退出→重启、关闭到托盘→再次启动），均 <1s 正常完成，未能复现用户现场；因此本轮按「根因 + 健壮性
  加固」修复，并加入耗时诊断日志便于下次现场定位。

**修复**（`crates/flclash-core/src/{ipc,engine}.rs`）：
- **watch 打开预算**：`ipc.rs` 新增 `open_watch_timeout(method, params, timeout)`（`open_stream_raw` 接收超时；
  `open_watch` 仍为 120s 默认）；`engine.rs` 新增 `WATCH_OPEN_TIMEOUT=3s`、`WATCH_OPEN_BUDGET=8s`、
  `WATCH_REOPEN_TIMEOUT=10s` —— `open_watches` 改为共享 8 秒截止时间（deadline）逐个打开 7 个 watch
  （单个超时取 `min(3s, 剩余预算)`），超预算的 watch 直接转后台 `run_watch` 重试（日志
  `[engine] skipping watch open of {method}: open budget exhausted; retrying in the background`），
  会话启动不再被 watch 拖到分钟级。
- **应用失败置 Failed**：新增 `fail_apply` / `mark_apply_failed` —— `apply_inner` 各失败分支、`config.apply`
  失败、`engine.start` 失败（在 `refresh_all` 之后）、`cmd_connect`/`cmd_start` 的「连接核心失败」都会把
  `engine.state` 置为 `Failed`（不降级 `Running`），仪表盘显示红色「启动失败」、代理页显示「核心启动失败 /
  请检查配置或查看日志，然后重试 / 查看日志」，不再一直停在「连接中」。
- **耗时诊断日志**：`[engine] applying profile {id} (start=…)`、
  `[engine] session ready in {总}ms (spawn …, hello …, init …, watches …, refresh …)`、
  `[engine] apply finished in {总}ms (profile {id}, running=…)`；任一阶段异常耗时都会直接落在 journal。
- **单测**：`ipc::tests::open_watch_timeout_gives_up_on_a_silent_core`（静默假核心 250ms 超时）；
  `engine::tests::open_watches_stays_within_its_budget_on_a_silent_core`（静默假核心下 8 秒预算内返回）；
  `engine::tests::failed_apply_shows_as_failed_but_never_downgrades_running`；核心库 154→157、
  全量 331→334 个非忽略测试通过。

**验证（本机实测）**：
- 新 release（`target/release/flclash-rs`，32,644,000 B，sha256 `f19fd102725759c9…`）在用户桌面 `:0` + 真实
  数据目录 + 真实 helper 上运行：点「连接」→ 日志依次出
  `[engine] applying profile 391641275637436416 (start=true)`、
  `[engine] starting core via privileged helper (pid=1436423, session=43188f6a…)`、
  `[engine] session ready in 69ms (spawn 67ms, hello 0ms, init 0ms, watches 0ms, refresh 0ms)`、
  `[engine] apply finished in 624ms (profile 391641275637436416, running=true)`；`FlClash` TUN 创建、
  7890/1053 监听，仪表盘「运行中」、出口 109.122.3.151、31 节点/5 分组。
- **失败态验证**：把 profile YAML 改成非法（`proxies: [unterminated`）后用隔离数据目录启动并点「连接」 →
  日志 `[engine] applying profile …` + `[engine] 构建配置失败: yaml error: …`；仪表盘变红色「启动失败」
  （按钮回到「连接」，不再「连接中 + 断开连接」），代理页显示「核心启动失败 / 请检查配置或查看日志，然后重试
  / 查看日志」。
- 复现尝试（均正常、未卡住）：关闭到托盘 / 托盘退出（`minimized to tray`、`stopped core … (terminated=true)`）
  → 重启并点连接 <1s 完成；断开→重连、重新启动后 3 秒内点连接、真实数据目录 + TUN 全开（auto-route /
  auto-detect-interface / dns-hijack）均正常；`core_process` 对 stale socket 已有清理逻辑
  （`cannot remove stale socket …`）。

## 第八轮修复（一直显示「正在连接」的真正根因：只保证会话、不应用配置的路径被当成「连接中」）

**根因（本轮定位，来自用户 23:15 / 23:16 两次失败会话的启动日志）**：
- 用户点「连接」后的日志只有 `[engine] starting core via privileged helper (…)` 和
  `[engine] session ready in 73ms (spawn 71ms, hello 0ms, init 0ms, watches 1ms, refresh 0ms)`，
  **没有** `[engine] applying profile …` —— 说明这次「连接」根本没有走 `apply_profile`，而是走了
  `AppAction::StartEngine` 里「没有当前配置」的旧分支：`engine.connect()` + `engine.start_engine()`。
  `connect` 只 `ensure_session`（拉起内核 + hello/init，`connected=true`），`start_engine` 只发 `engine.start`
  而**不加载任何配置**：内核没配置、不建 TUN、不监听端口，`engine.state` 停在 `Initialized`。
- 旧 `conn_state` 把「`connected && Created|Initialized`」直接当成「连接中」—— 于是界面永远停在
  「连接中 + v0.1.0」+「断开连接」+「引擎已停止」、代理页永远「正在连接核心…」；再点「连接」仍走同一路径，
  永远无法连接。（用户 DB 里 `currentProfileId` 其实有值，但应用内 `self.settings.current_profile_id` 在该次
  运行中为 `None`；`StartEngine` 不检查 `self.profiles`，就落入了无配置分支。）
- 同一个「只 ensure_session、不应用配置」的模式还存在于 `cmd_set_mode` / `cmd_select` / `cmd_test_delays`：
  引擎停止时切换模式（规则/全局/直连）、选节点或测延迟会拉起一个没有配置的内核并留下 `connected=true`，
  同样让界面卡在「连接中」。

**修复**：
- **连接 / 自动连接统一走「应用配置」**（`crates/flclash-gui/src/app.rs`）：新增 `resolve_start_profile`
  （`current_profile_id` 存在且在列表里就用它，否则用第一个配置）与 `App::start_engine_action`
  （必要时持久化选中的配置 → `engine.apply_profile(id, true)`）；`AppAction::StartEngine`、首帧 `autoRun`、
  演示脚本 `DemoStep::Connect` 全部改用它。没有任何配置时：`StartEngine` 弹提示「请先在配置页选择或导入配置文件」
  并跳到配置页，不再拉起空内核（`autoRun` 则静默保持停止）。
- **停止状态下不再拉起内核**（`crates/flclash-core/src/engine.rs`）：`cmd_set_mode` / `cmd_select` /
  `cmd_test_delays` 在 `config_applied()`（`general` 有端口，或引擎处于 `Configured`/`Running`）为 false 时
  只持久化设置（模式/选中节点）后直接返回；`cmd_test_delays` 提示「请先连接后再测试延迟」。
- **「连接中」只由进行中的 apply/start 决定**（`engine.rs` + `pages/dashboard.rs`）：`EngineSnapshot` 新增
  `applying: bool`，worker 处理 `Connect`/`StartEngine`/`ApplyProfile`/`Reapply` 期间置位、返回或 panic 后清除；
  `conn_state` 改为 `Running`/`Failed` 优先，其后仅 `applying` 才判 `Connecting`，其它一律 `Stopped` ——
  会话存在（`connected=true`）而引擎空闲时显示「已停止」，不再假「连接中」。
- **单测**：`engine::tests` 新增 3 项（`applying_is_reported_only_for_apply_and_start_commands`、
  `config_applied_tracks_the_configured_or_running_engine`、
  `set_mode_without_an_applied_config_persists_without_spawning_a_session`）；`dashboard::conn_state_tests` 3 项；
  `app::start_profile_tests` 3 项。核心库 157→160、界面库 70→76，全量 334→343 个非忽略测试通过。

**验证（本机实测：用户桌面 `:0` + 真实 root helper + 用户数据副本）**：
- 用户原始设置（`autoRun=false`、有 `currentProfileId`）：启动「已停止」→ 点「连接」→ 日志
  `[engine] applying profile 391641275637436416 (start=true)` → `session ready in 69ms` →
  `apply finished in 2270ms (profile …, running=true)`；`FlClash` TUN 创建、7890/1053 监听、仪表盘「运行中」。
- 「关闭软件重新打开」：托盘菜单「退出」→ 应用/内核退出、TUN 移除 → 重新启动 → 点「连接」→ 同样
  `applying profile … apply finished in 2085ms (running=true)`、TUN/端口就绪 —— 不再卡在「连接中」。
- 22:22 卡住场景（`autoRun=true`、`currentProfileId` 为空、有配置）：启动后自动应用第一个配置
  （`apply finished in 619ms, running=true`），TUN + 7890/1053 就绪，不再出现「运行中 + 未选择配置 + 检测失败」。
- 停止状态切模式：点「全局」→ 日志无 `starting core`、无内核进程/无 TUN；界面「已停止」+「全局模式」；
  再点「连接」→ `apply finished in 6098ms (running=true)`、`core/config.yaml` 的 `mode: global`、TUN/端口就绪。
    - 无配置：点「连接」→ 跳转配置页 + Toast「请先在配置页选择或导入配置文件」，不拉起内核。

## 第九轮修复（打开代理页一直转圈「正在连接核心」：代理页轮询拉起空内核 + 空态误判「连接中」）

**用户复现步骤（第八轮发布后实测反馈）**：1. 打开软件，不点击连接按钮；2. 点击左侧「代理」菜单 → 右侧分组/
节点信息不显示，一直转圈并显示「正在连接核心」；3. 点击左侧「仪表盘」菜单并点「连接」→ 显示「运行中」后
分组与节点才出现。

**根因**（`crates/flclash-gui/src/pages/proxies.rs` + `crates/flclash-core/src/engine.rs`）：
- 代理页可见时每 2 秒轮询 `cx.engine.refresh_states()`（`REFRESH_INTERVAL_MS = 2000`）；worker 的
  `cmd_refresh_states` 无条件 `ensure_session()` → 引擎停止时也会拉起内核（hello/init 成功即
  `connected = true`、`engine.state = Initialized`），但**不应用任何配置**：不建 TUN、不监听端口、
  `engine.start` 从未调用。
- 旧 `groups_empty` 把「`core_running && !connected`」或「`connected && (Created|Initialized)`」都当 loading
  —— 于是「有会话、未配置、已停止」被渲染成永久「正在连接核心…」；用户点「连接」走 `apply_profile` 进入
  Running 后分组/节点才出现。
- 这也解释了第七/八轮用户现场日志中「`starting core via privileged helper` + `session ready` 但**没有**
  `applying profile`」的来源：是打开代理页触发的轮询，而不是点「连接」（23:39 / 23:42 两次会话即此路径）；
  第八轮的「无配置 `StartEngine` 兜底」仍保留为防御性修复。
- 同类「只 `ensure_session`、不应用配置」入口：`cmd_set_mode` / `cmd_select` / `cmd_test_delays` 已在第八轮
  加 `config_applied()` 守卫，本轮补齐剩余无会话命令。

**修复**：
- **代理页轮询与辅助命令不再拉起内核**（`crates/flclash-core/src/engine.rs`）：新增
  `Worker::live_session()`（存活会话才返回 client）；`cmd_refresh_states` 仅当 `engine_is_running()` 且存在
  存活会话时刷新，否则直接返回；`cmd_stop`、`cmd_close_connections`、`cmd_reset_traffic`、
  `cmd_probe_outbound`、`cmd_simple`（清 DNS 缓存/清 FakeIP 池）同样改为「无存活会话就不 `ensure_session`」：
  停止态点「断开连接」、清理、刷新出口 IP 等不再拉起空内核；未运行时探测出口 IP 显示「检测失败」并提示
  「核心未运行，请先连接」，清理类操作提示「请先连接后再操作」。
- **代理页空态判定**（`crates/flclash-gui/src/pages/proxies.rs`）：新增 `groups_empty_kind(snap)`：
  `Failed` → 失败态；`engine.is_running()` → 「暂无代理组」（运行中但配置无分组）；`snap.applying ||
  (core_running && !connected)` → loading（真正在连接/握手时才转圈）；否则 → 停止态「暂无代理组 /
  连接并启动核心后即可查看代理分组与节点 / 前往仪表盘」。
- **单测**：`engine::tests` 新增 2 项（`refresh_states_without_a_running_engine_does_not_spawn_a_session`、
  `auxiliary_commands_without_a_session_do_not_spawn_a_core`）；`pages::proxies::groups_empty_tests` 3 项
  （`a_connected_session_without_an_in_flight_apply_is_not_loading`、`an_apply_or_start_in_flight_is_loading`、
  `failed_and_running_take_precedence_over_loading`）。核心库 160→162、界面库 76→79，全量 343→348 个
  非忽略测试通过。

**验证（本机实测：`--demo` live 脚本 + 用户桌面 `:0` + 真实 root helper + 用户数据副本）**：
- 停止态打开代理页并停留 6 秒（覆盖 3 次以上 2 秒轮询）：日志**无** `starting core`、无内核进程、无 TUN、
  无 7890/1053 监听；截图显示「暂无代理组 / 连接并启动核心后即可查看代理分组与节点 / 前往仪表盘」，
  不再转圈「正在连接核心」。
- 随后 `connect`（等价于点「连接」）：`applying profile 391641275637436416 (start=true)` →
  `session ready in 65ms` → `apply finished in 587ms (running=true)`；代理页正常显示 SELECT 29 / 自动选择 25 /
  故障转移 25 / 负载均衡 25 与各节点。
- `stop-engine` 后再打开代理页 3 秒：无 `starting core`、无内核/TUN；侧栏显示「引擎已停止」，无转圈。
  用户 23:39 / 23:42 两次会话（打开代理页即出 `starting core`、无 `applying profile`）与本轮复现路径一致。

## 第十轮修复（停止态代理页加载当前配置文件的分组与节点，先选节点再连接）

**用户需求（第九轮发布后反馈）**：停止态（引擎未启动）打开代理页时，应能直接加载当前配置文件的分组与节点，
先选好分组/节点，再点「连接」启动内核并生效 —— 而不是只显示「暂无代理组 / 连接并启动核心后即可查看」。

**实现**：
- **本地解析 profile YAML 生成预览**（`crates/flclash-core/src/profile.rs`）：新增
  `preview_proxy_groups(profile_yaml, selected_map) -> Result<ProxyGroups>`：解析 `proxies:`（节点名/类型）与
  `proxy-groups:`（分组名/类型、成员列表、`url`、`hidden`、`icon`），`now` 优先取 `selected_map`，
  无选择时 `select` 分组回退首个成员；顶层非映射报错；`proxies`/`proxy-groups` 缺省或空时返回空分组。
- **引擎预览快照**（`crates/flclash-core/src/engine.rs`）：`Worker::refresh_profile_preview()` 读当前 profile
  文件与 `selected_map`，把解析结果写入 `snapshot.proxy_groups`（失败清空并记录
  `[engine] profile preview failed: …`）；`worker_loop` 启动时先刷新一次；`cmd_refresh_states` 在引擎未运行时
  只刷新预览、不再 `ensure_session`；停止态 `cmd_select` 仍乐观更新预览并持久化 `selected_map`（连接时
  `config.apply {"selection": …}` 生效）。
- **代理页展示与提示**（`crates/flclash-gui/src/pages/proxies.rs`）：有分组时正常渲染分组标签页与节点列表
  （与运行态同构；停止态可点选节点/切换模式）；停止态顶部追加提示条「引擎未启动：以下为当前配置文件的分组
  与节点，选择后点击「连接」生效」；空态 Stopped 文案改为「当前配置未包含代理分组，或尚未选择配置文件」。
- **仪表盘出口不显示预览选择**（`crates/flclash-gui/src/pages/dashboard.rs`）：`outbound_view` 在
  `!engine.is_running() && !applying` 时不再把预览里的 `SELECT` 选择当作「当前出口」（仍显示「—」），
  避免停止态误报出口。
- **单测**：`profile::tests` 新增 2 项（`preview_proxy_groups_mirrors_the_profile_and_selections`、
  `preview_proxy_groups_tolerates_empty_sections_and_rejects_non_mappings`）；`engine::tests` 新增 2 项
  （`refresh_states_while_stopped_previews_the_profile_groups`、
  `selecting_a_node_while_stopped_persists_it_for_the_next_connect`，验证停止态选择持久化且不拉起会话）。
  核心库 162→166，全量 348→352 个非忽略测试通过。

**验证（`--demo` live 脚本 + 用户桌面 `:0` + 真实 root helper + 用户数据副本 `/tmp/e2e-r13`）**：
- 停止态打开代理页：日志**无** `starting core`、无内核进程/TUN/端口；截图显示分组标签页
  （SELECT 29 / 自动选择 25 / 故障转移 25 / 负载均衡 25）与节点列表 + 提示条「引擎未启动：以下为当前配置
  文件的分组与节点，选择后点击「连接」生效」，侧栏「引擎已停止」。
- 停止态 `select-proxy SELECT | DIRECT` / `SELECT | anytls 日本 1`：无内核拉起；界面选中态即时移动
  （勾选与高亮），`flclash.sqlite` 的 `selected_map` 变为 `SELECT → anytls 日本 1`。
- 再 `connect`：`applying profile 391641275637436416 (start=true)` → `session ready in 67ms` →
  `apply finished in 1307ms (running=true)`；仪表盘「运行中 / 当前出口 anytls 日本 1 · SELECT / 出口 IP
  161.248.62.4 / 31 节点 5 分组」——停止态所选节点在连接后生效。
- `stop-engine` 后再进代理页：仍显示分组/节点预览 + 提示条，侧栏「引擎已停止」，无 `starting core`。
- 附：全新数据目录（从原版 FlClash 导入 1 配置 + 设置，`mode: 直连`）下预览 `SELECT` 无 `selected_map` 时
  默认落在首成员「自动选择」，连接后正常运行；停止态延迟测试提示「请先连接后再测试延迟」，不拉起内核。

## 截图

| 页面 | 预览 |
| --- | --- |
| 仪表盘（暗色） | ![仪表盘](docs/screenshots/01-dashboard.png) |
| 代理（分组/节点/延迟） | ![代理](docs/screenshots/02-proxies.png) |
| 配置（订阅卡片） | ![配置](docs/screenshots/03-profiles.png) |
| 请求 · 连接 | ![请求连接](docs/screenshots/04-requests-connections.png) |
| 请求 · DNS | ![请求DNS](docs/screenshots/05-requests-dns.png) |
| 日志 | ![日志](docs/screenshots/06-logs.png) |
| 设置 · 外观 | ![设置外观](docs/screenshots/07-settings-appearance.png) |

完整 41 张截图见 [`docs/screenshots/`](docs/screenshots/)（含浅色/英文、连接详情、DNS 详情、配置编辑/新增/删除、
空状态、Toast、真实内核联调与 TUN 故障提示条；28–30 为第二轮交互验证截图，31 为 sudo 会话恢复仿真截图，
32–38 为特权 helper 验证截图，39–41 为自动切换/未就绪提示与真机 TUN 生效截图）：

- 页面：`01-dashboard`、`02-proxies`、`03-profiles`、`04-requests-connections`、`05-requests-dns`、`06-logs`、
  `07-settings-appearance`、`08-settings-general`、`09-settings-network`、`10-settings-tun`、
  `11-settings-advanced`、`12-about`
- 弹窗与状态：`13-conn-detail`、`14-edit-profile`、`15-dns-detail`、`16-add-profile-url`、
  `17-add-profile-custom`、`18-delete-confirm`、`19-toast`、`20-empty-profiles`
- 主题与语言：`21-light-dashboard`、`22-light-settings`、`23-english-dashboard`
- 真实内核联调：`24-live-dashboard`、`25-live-proxies`、`26-live-stopped`
- TUN 无权限故障提示：`27-tun-fault-banner`
- 第二轮交互验证：`28-save-failed-editor`（保存失败保留内容 + 内联错误）、`29-auto-update-toast`（自动更新完成 Toast）、
  `30-auto-update-applied`（自动更新后新订阅生效）
- sudo 会话恢复仿真：`31-sudo-session-simulated`（非 root 仿真 sudo 启动：恢复会话 + 自动导入 + 真实内核运行；
  仿真未提权，TUN 仍显示权限故障条）
- 特权 helper：`32-helper-not-installed`（TUN 页未安装卡片 + 安装按钮 + 手动命令）、`33-helper-running`
  （已启用卡片：内核由特权服务以 root 权限启动 + 卸载按钮 + 权限提示行）、`34-helper-live-dashboard`
  （内核经 helper 启动后的真实仪表盘）、`35-helper-live-stopped`（helper 托管内核停止后状态）、
  `36-helper-install-failed`（提权失败 Error Toast + 手动命令提示）、`37-helper-tun-fault-nonroot`
  （测试模式非 root 开 TUN：内核上报权限故障条）、`38-helper-uninstalled`（卸载后回到未安装状态）
- 自动切换与真机 TUN：`39-helper-auto-switch`（helper 在应用运行期间就绪后自动经特权服务重启内核，仪表盘保持运行）、
  `40-helper-not-ready`（安装后 helper 尚未就绪：卡片「已安装但未运行」+ Warning Toast「就绪后会自动切换内核」）、
  `41-tun-live-working`（普通用户 + 已安装 root helper 开启 TUN：真实 `FlClash` TUN 设备创建成功，仪表盘无故障条）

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
├── docs/                      # CONTRACTS.md（开发契约）、screenshots/（41 张验证截图）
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

### 以 root / sudo 运行（启用 TUN）

启用 TUN 的首选方式是「设置 → TUN → 安装特权服务」（helper 以 root 启动内核，应用本身保持普通用户运行，
见「第四轮：特权 helper」）。若无法使用 systemd 服务，仍可直接以 root 运行整个应用：

```bash
sudo ./target/release/flclash-rs
```

`sudo` 会重置环境变量（`HOME=/root`，清空 `XDG_RUNTIME_DIR`、`DBUS_SESSION_BUS_ADDRESS`、
`WAYLAND_DISPLAY`/`DISPLAY`、`XAUTHORITY`），程序在启动早期按 `SUDO_UID`/`SUDO_USER` 自动恢复调用用户的
桌面会话环境，窗口、托盘与输入仍连接到当前桌面；数据写入 root 的独立目录
`/root/.local/share/flclash-rs`，首次运行会从调用用户的 `~/.local/share/com.follow.clash` 导入配置与设置；
单实例锁与内核 socket 也位于该目录，不会与普通用户实例互相干扰；sudo 下不会修改调用用户的开机自启项
（设置页会提示），系统代理建议在普通用户实例中管理。若会话恢复失败（日志会输出
`no desktop session found ...`），可改用 `sudo -E ./flclash-rs` 或显式传入
`DISPLAY`/`XAUTHORITY`/`XDG_RUNTIME_DIR`。若希望 root 与普通用户共用同一数据目录，可在两种运行方式下
都加 `--data-dir <DIR>`。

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

### 验证结果（本机实测）

- **测试**：`cargo test --workspace` 全绿 —— 核心库 166 通过 / 4 忽略（含 `session::tests` 9 项、`helper::tests`
  与 `core_process::tests` helper 模式用例、`engine::tests` 9 项、`ipc::tests` 4 项与 `profile::tests` 预览 2 项）、数据流 35 通过、真实内核集成 `engine_live` 2 通过 +
  `helper_flow` 1 通过、界面库 79 通过（含 `helper_transition_tests` 4 项、`close_action_tests` 5 项、
  `conn_state_tests` 3 项、`start_profile_tests` 3 项、`groups_empty_tests` 3 项）、
  `flclash-helper` 69 项
  （库 52 + 主程序 9 + 集成 `helper_run` 8）；`data_live`（6）、`engine_probe`（1）与 4 个系统实机用例为
  `#[ignore]`。合计 **352 个非忽略测试通过**（另有 11 个忽略）；`cargo check --workspace` 无警告。
- **发布构建**：`cargo build --release -p flclash` 通过（增量 27.98s，产物 32,653,472 B / 约 32.7 MB，
  sha256 `9e4f0a8f612c0d88…`）；`flclash-rs-helper`
  release 构建 5.7s（680 KB，编译期固定内核 SHA-256 `e9a6715a…`）；`target/release/flclash-rs`
  `--screenshot` 合成巡览 7 页冒烟通过，无残留内核进程。
- **Debian 安装包**：`packaging/build-deb.sh` 生成 `dist/flclash-rs_0.1.0_amd64.deb`（27,857,022 B / 约 27.9 MB，
  installed-size 82,828 KB / 安装占用约 81 MB，sha256 `984d87b10a20b1d500e66775e41747c8665c02ca5153dbfe7d66549c1ef6d1cf`，
  `Depends: libc6 (>= 2.44), libgcc-s1`，`Recommends: pkexec, systemd`，含内置 release 版
  concord 内核 36.7 MB 与 `flclash-rs-helper` 680 KB；`desktop-file-validate` 无告警）。本环境无 root 权限
  无法执行真实 `apt install`，改为 `dpkg-deb -x` 解包后直接运行解包树验证：`--version`/`--help` 与
  `flclash-rs-helper --help` 正常；合成巡览 7 张；**helper 端到端**（从解包树启动 helper 守护进程，应用也
  从解包树运行）：`[engine] starting core via privileged helper`，内核由解包树
  `usr/lib/flclash-rs/concord` 启动（helper 内置 SHA-256 校验通过），31 节点 / 5 分组进入 Running，live
  脚本 5 张（与 40–44 同款），helper 日志 `started core ...` / `exited on its own`，无残留内核；资源解析
  沿用 `exe_dir/../share/flclash-rs`（`strace` 已在上一轮解包树验证）；解包树 sudo 仿真恢复会话环境、
  从用户 FlClash 数据导入 1 个配置并完成 7 张巡览。解包树 `--version` / `flclash-rs-helper --version` 正常；
  新二进制含 `[flclash-rs] started minimized to tray`、`FLCLASH_RS_NATIVE_WAYLAND`、
  `[flclash-rs] using X11/XWayland backend`、`requested user attention`、`session ready in`、
  `apply finished in`、`applying profile`、`skipping watch open of`、`核心未运行，请先连接`、
  `请先连接后再操作` 与 `引擎未启动：以下为当前配置文件的分组与节点` 字符串；包内 README 含「第七轮修复」
  「第八轮修复」「第九轮修复」「第十轮修复」/352/41 张/恢复兜底说明。（包内 README 的 deb 数值为打包前一次构建 —— README
  自引用无法固定点，以仓库 README 与 `dist/` 为准。）
- **合成巡览**：`--screenshot` 7 页全量、状态脚本 13 张、弹窗脚本 7 张、设置分区 8 张、
  浅色 8 张、空配置状态 2 张、真实内核 8 张、TUN 1 张、交互验证 3 张与特权 helper 7 张，均逐张目视检查
  （产物汇总在 [`docs/screenshots/`](docs/screenshots/)）。
- **真实内核联调**（隔离数据目录 `/tmp/flclash-live`，导入原版 SharkCloud 订阅配置，混合端口 17890、
  DNS 11054 以避开原版）：真实 profile 25 节点 + 4 分组 + 13 个离线规则集成功加载（内核侧 31 节点 /
  5 分组，含 DIRECT 与订阅信息节点）；`config.apply` + `engine.start` 成功进入 Running；
  真实延迟测试因当前网络沙箱无法连通代理节点而显示「失败」（DIRECT/REJECT 行为正确）；
  出口 IP 探测在探测服务不可达时显示「检测失败」+ 重试提示；停止引擎后英雄卡回到「已停止」，
  出口面板显示「未连接」。实测原版 FlClash 的 `FlClashCore` 以完整 capabilities 运行（拥有 TUN 设备），
  联调使用独立数据目录与端口，未改动原版配置与进程。
- **TUN 无权限路径**：把 `tunEnable` 设为 true 并以普通用户启动，内核进入 Running 但上报
  `tun: Start TUN listening error: tun start failed at tun device: Operation not permitted (os error 1)`；
  界面显示「运行中」+ 黄色「部分服务未生效」警告条（悬停看详情）+ 一条 Warning Toast（重复通知已去重），
  代理端口功能仍可用。交互验证：设置 → TUN 开启后警告条出现，关闭后消失，设置同步写回 SQLite；
  TUN 页显示「当前权限：普通用户」提示行（`system/privilege.rs` 读取 euid/capabilities）。
- **特权 helper（端到端）**：`cargo test -p flclash-core --test helper_flow` 通过（真实 concord 经 helper
  启动、PID 归属、停止/清理）；`cargo test -p flclash-helper` 69 项通过（库 52 + 主程序 9 + `helper_run` 8，
  含 3 次连续全量运行）；`helper::tests` 覆盖状态探测、提权命令顺序与失败提示、unit 解析；`core_process`
  单测覆盖 helper 决策与直连回退。Xvfb 下的交互验证（非 root 测试模式 helper + `FLCLASH_RS_HELPER_ELEVATE`
  测试钩子模拟 pkexec）：安装特权服务 → 等待 helper 就绪 → 自动断开并经 helper 重启内核
  （`[engine] starting core via privileged helper`，内核父进程为 helper）→ Running（31 节点 / 5 分组）；
  TUN 开关（测试模式非 root 时内核报 EPERM，界面显示「部分服务未生效」警告条，关闭后清除，`tunEnable`
  写回 SQLite）；卸载 → helper 回收内核、引擎回到「已停止」→ 重新「连接」回落为直接拉起内核（父进程为
  应用）；提权失败路径显示 Error Toast 与手动命令提示。见 `32`–`38` 号截图。
- **helper 自动切换与真机 TUN（第五轮修复验证）**：状态式同步在三种时序下均自动切换内核 —— 运行中安装
  （fake-elevate 立即就绪，单次重启，`privileged helper is usable while a directly started core is running;
  restarting the core through it` → `[engine] starting core via privileged helper (pid=1377729)`）；安装后
  helper 延迟 6 秒就绪（先显示「已安装但未运行」+ Warning Toast「服务尚未就绪，就绪后会自动切换内核」，
  就绪后自动切换，`pid=1378357`，无重复重启）；以及「helper 已在运行 → 重启应用」场景（旧已装二进制
  1 秒内经 helper 启动内核，`pid=1381494`，`FlClash` 设备出现）。**真实 TUN 生效**：用户桌面已安装的真实
  root helper 上以普通用户开 TUN（隔离数据目录 `auto-route=false`、`dns-hijack=[]` 以免改动宿主网络）：
  内核 `Uid: 1000 0 0 0`、`CapEff=000001ffffffffff`，`ip -o link` 出现 `FlClash` 网卡（`mtu 1500`、`UP`）
  于启动后 2 秒，仪表盘「运行中」无故障条，退出后设备移除、宿主路由未变。见 `39-helper-auto-switch`、
  `40-helper-not-ready`、`41-tun-live-working`。
- **helper stale socket flake 修复**：`hub::tests::stale_sockets_are_replaced_and_non_sockets_are_never_removed`
  曾偶发失败（内核 7.3 上 socket 拆解时序竞态使 `connect` 探活误判「已有 helper 在监听」）；`bind_listener`
  改为**协议感知探活**（`GET /ping`，200ms 超时无应答仍视为存活不抢占），回归 15+ 次连续 `--lib` 全过；
  独立压力探针（0/30000+）用于前期定位。
- **订阅自动更新（端到端）**：用本地 HTTP 订阅服务（`http://127.0.0.1:18888/sub`，带
  `Subscription-Userinfo` / `Content-Disposition` 响应头）替换 profile URL，`lastUpdate` 设为已到期、
  间隔 60s 后启动：首次检查即完成刷新 —— 服务端收到 GET（UA `clash-verge/v2.4.2`），SQLite
  `lastUpdate` 更新、`subscriptionInfo = {upload:1000, download:2000, total:3000, expire:1800000000}`，
  profile 文件被重写为新 YAML，界面弹出「订阅已自动更新」Toast，随后 `Reapply` 生效（节点 31→7、
  分组 5→2、快捷代理 SELECT→AUTO）；全程无错误日志。见 `29-auto-update-toast`、`30-auto-update-applied`。
- **配置保存失败不丢内容（交互）**：编辑 YAML 改为非法（`# bad yaml`，注释-only 非映射）并点击保存：
  编辑器重新打开且保留输入内容，内联红色错误为 `invalid config: profile must be a YAML mapping`
  （单前缀），原 profile 文件保持 15748 字节不变；改为合法 YAML 保存 → 弹窗关闭、`配置已保存` Toast、
  文件更新为 52 字节并热重载；恢复原内容后节点/分组恢复。见 `28-save-failed-editor`。
- **交互自动化**（Xvfb/X11 + `xdotool`）：侧栏切页、下拉弹层（打开/选项/勾选/收起）、按延迟排序
  （持久化 `proxiesSort=delay`）、列表/网格切换（持久化 `proxiesDisplay`）、节点选择（持久化
  `selectedMap`）、规则/全局/直连模式切换（持久化 `mode`）、请求页 DNS 标签、日志暂停/继续/搜索输入/
  清空/跟随最新、TUN 开关与故障条出现/恢复、出口 IP 探测「检测中→检测失败」、编辑器全选替换/
  保存失败/保存成功/Ctrl+S、Esc 关闭弹窗、删除确认与 Toast、设置各分区切换。
- **关闭按钮与启动隐藏（第六轮修复验证）**：Xvfb + `xdotool`：`minimizeOnExit=true` 点标题栏关闭 → 日志
  `[flclash-rs] minimized to tray`、窗口 `IsUnMapped`、进程存活；第二实例 → `another instance is already
  running; signalled it to show`、窗口恢复 `IsViewable`；`minimizeOnExit=false` 点关闭 → 进程退出；
  `--minimized` 启动 → 日志 `[flclash-rs] started minimized to tray`、`IsUnMapped`，第二实例恢复
  `IsViewable`；`WAYLAND_DISPLAY=wayland-0 DISPLAY=:5` 时日志显示选择 X11/XWayland 后端且窗口开在 `:5`。
  **真机 XWayland（用户桌面 `:0`，scale 2.0）**：`DISPLAY=:0` 启动（会话自带 `WAYLAND_DISPLAY=wayland-0`
  被自动移除）→ 窗口 `2560×1720+640+340`（逻辑 1280×860）；`xdotool` 点击「代理」（物理 810,604）切页
  生效；点击关闭按钮（物理 3140,384）→ 日志 `[flclash-rs] minimized to tray`、窗口 `IsUnMapped`。原生
  Wayland 的最小化回退与恢复兜底见下条。
- **原生 Wayland 恢复兜底（协议层验证）**：`FLCLASH_RS_NATIVE_WAYLAND=1` 启动 `--minimized`
  （`WAYLAND_DEBUG=1` 时间戳日志）→ 日志 `started minimized (native Wayland: restore from the taskbar)`，
  随后发出 `set_minimized()`；启动第二实例 → 日志 `show request on native Wayland cannot unminimize the
  window; requested user attention (...)`，同一时刻 Wayland 协议依次出现
  `xdg_activation_v1.get_activation_token` → `set_surface` → `commit` → `done("…")` →
  `xdg_activation_v1.activate(token, wl_surface#27)` → `destroy`（20:47:28.421 与 20:48:04.137 两次实测）。
  mutter 源码（`src/wayland/meta-wayland-activation.c`）对无 seat/serial 的 token 走
  `meta_window_set_demands_attention`（最小化窗口 `obscured=TRUE` 必触发 `window-demands-attention`），
  GNOME Shell 51 `windowAttentionHandler.js` 收到信号后发通知、点击 `WindowAttentionSource.open()` →
  `Main.activateWindow` → 取消最小化并激活；通知弹窗本身无法自动截屏验证（`org.gnome.Shell.Screenshot`
  D-Bus 返回 AccessDenied），实际点击恢复需在桌面手动确认。
- **连接后重启卡在「正在连接」修复（第七轮）**：新 release 在用户桌面 `:0` + 真实数据目录 + 真实 root helper
  上点「连接」→ 日志 `[engine] applying profile 391641275637436416 (start=true)`、
  `[engine] session ready in 69ms (spawn 67ms, hello 0ms, init 0ms, watches 0ms, refresh 0ms)`、
  `[engine] apply finished in 624ms (profile …, running=true)`；`FlClash` TUN 出现、7890/1053 监听、
  仪表盘「运行中」。失败态：非法 profile YAML → `[engine] 构建配置失败: yaml error: …`，仪表盘红色
  「启动失败」+ 代理页「核心启动失败 / 请检查配置或查看日志，然后重试 / 查看日志」。复现尝试（启动后立即点连接、
  断开→重连、托盘退出→重启并点连接、关闭到托盘→再次启动、TUN 全开）均 <1s 正常，未能复现用户现场；
  单测覆盖 8 秒 watch 预算与 `Failed` 状态（见「第七轮修复」）。
- **「一直显示正在连接」根因修复（第八轮）**：用户桌面 `:0` + 真实 root helper + 隔离数据目录（用户数据副本）
  实测 4 个场景：S1 用户设置（`autoRun=false` + `currentProfileId`）启动「已停止」→ 点连接 → `applying profile
  391641275637436416 (start=true)` → `session ready in 69ms` → `apply finished in 2270ms (running=true)`、TUN +
  7890/1053；托盘「退出」→ 重开 → 再点连接 `apply finished in 2085ms (running=true)`；S2（`autoRun=true`、
  `currentProfileId` 为空）自动应用第一个配置 `apply finished in 619ms (running=true)`；S3 停止态点「全局」无
  `starting core`、无内核/TUN（UI「已停止」+「全局模式」），再点连接 `apply finished in 6098ms (running=true)`、
  `mode: global`；S4 无配置点连接 → 配置页 + Toast「请先在配置页选择或导入配置文件」、不拉起内核。
  单测覆盖 applying 标记、`config_applied` 与 `conn_state`（见「第八轮修复」）。
- **代理页永久转圈修复（第九轮）**：用户桌面 `:0` + 真实 root helper + 用户数据副本，`--demo` live 脚本
  按用户复现步骤执行：停止态打开代理页并停留 6 秒（3 次以上 2 秒轮询）→ 日志无 `starting core`、无内核进程/
  TUN/端口；截图显示「暂无代理组 / 连接并启动核心后即可查看代理分组与节点 / 前往仪表盘」（不再「正在连接
  核心」）；`connect` → `applying profile 391641275637436416 (start=true)` → `session ready in 65ms` →
  `apply finished in 587ms (running=true)`，代理页显示 SELECT 29 等 4 个分组与各节点；`stop-engine` 后再进
  代理页 3 秒无 `starting core`、无内核/TUN、侧栏「引擎已停止」。单测覆盖 `refresh_states` 不拉起会话、
  辅助命令不拉起内核与代理页空态判定（见「第九轮修复」）。
- **停止态代理预览（第十轮）**：用户桌面 `:0` + 真实 root helper + 用户数据副本，`--demo` live 脚本：停止态
  打开代理页 → 日志无 `starting core`、无内核进程/TUN/端口，截图显示分组标签页（SELECT 29 / 自动选择 25 /
  故障转移 25 / 负载均衡 25）与节点列表 + 提示条「引擎未启动：以下为当前配置文件的分组与节点，选择后点击
  「连接」生效」；停止态选 `SELECT | DIRECT`（可见勾选移动）与 `SELECT | anytls 日本 1` → 无内核拉起，
  `flclash.sqlite` 的 `selected_map` 变为 `SELECT → anytls 日本 1`；`connect` → `applying profile
  391641275637436416 (start=true)` → `session ready in 67ms` → `apply finished in 1307ms (running=true)`，
  仪表盘「运行中 / 当前出口 anytls 日本 1 · SELECT / 出口 IP 161.248.62.4 / 31 节点 5 分组」；`stop-engine`
  后再进代理页仍显示预览 + 提示条、无 `starting core`。单测覆盖 `preview_proxy_groups` 解析与停止态选择
  持久化（见「第十轮修复」）。
- **sudo 运行（非 root 仿真）**：本机无免密 sudo，改用 `FLCLASH_RS_SIMULATE_SUDO=1` + `env -i`（仅
  `SUDO_USER/SUDO_UID/SUDO_GID`）仿真 root 启动：日志输出 `running as root via sudo for user chanlim ...
  recovered session env [XDG_RUNTIME_DIR, DBUS_SESSION_BUS_ADDRESS, WAYLAND_DISPLAY, XAUTHORITY, DISPLAY]`，
  自动从 `/home/chanlim/.local/share/com.follow.clash` 导入 1 个配置 + 设置；X11 自动巡览 7 张、Wayland
  真实交互会话正常打开窗口并自动连接（SharkCloud 31 节点、真实内核运行、`core.sock` 位于数据目录、
  runtime dir 无残留），`/root` 数据目录与调用用户数据互不影响；TUN 在仿真中因未真正提权仍显示权限故障条
  （真实 root 应可创建）；无显示环境时输出 `no graphical display detected ...` 与 `failed to start the GUI`
  提示。见 `31-sudo-session-simulated`。
- **未覆盖/环境限制**：真实 `sudo` 提权运行未在本机直接执行（无免密 sudo；验证为非 root 仿真 + 解包树
  E2E）；真实 `systemctl`/root 安装 helper 由用户在桌面实际执行（journal 确认 `daemon-reload`/`enable`/
  `restart`/`Started flclash-rs-helper.service` 与 helper `euid=0` 日志），本机自动化以 FakeRunner +
  `--unit-dir` + `--no-systemctl` 与非 root 测试模式覆盖；真实 TUN 设备创建已在用户桌面已安装的 root helper
  上验证（`FlClash` tun 设备出现/移除、无 EPERM，见「第五轮修复」）；
  Wayland 原生桌面会话下的鼠标/键盘输入（交互验证在 Xvfb/X11 下完成；用户实际 Wayland 桌面默认走
  X11/XWayland 后端，已用 `xdotool` 验证点击切页与关闭隐藏，第二实例恢复窗口在 Xvfb 下验证；原生
  Wayland 后端关闭=最小化与 show 请求的激活 token 已在协议层验证，GNOME 通知弹窗/点击恢复未自动验证）；
  系统托盘菜单点击（托盘依赖 StatusNotifierWatcher：本机当前会话
  存在 watcher 时注册成功、无 `tray icon unavailable` 日志；无 watcher 的会话已验证回退为无托盘）；
  系统代理与开机自启的 GUI 开关点击未逐项自动化（`system_proxy` 的 gsettings 实机用例与 `autostart`
  单元测试通过；`sync_autostart` 在自动化/仿真 sudo 模式下主动跳过以避免触碰真实 autostart 文件）；
  720 高度窗口边界、中文 IME 输入与 hover 视觉细节未逐项截图验证。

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
- 特权 helper 真实 TUN 设备创建已在本机验证（用户桌面安装 `.deb` 并安装特权服务后，内核经 helper 以 euid=0
  启动，创建 `FlClash` TUN 设备且无 EPERM）；真实 `systemctl` 安装/卸载由用户在桌面实际执行成功，本机自动化
  以 FakeRunner + `--unit-dir` + `--no-systemctl`、非 root 测试模式与解包树 E2E 覆盖；helper 内核启动机制用
  真实 root helper 验证过（`Uid: 1000 0 0 0`、`CapEff=000001ffffffffff`）。内核切换为**状态式**：每 2 秒探测
  helper 状态，引擎运行中且当前内核非 helper 托管时自动断开并重启内核（20 秒 pending 去重，避免重复重启）；
  安装返回成功但 helper 尚未就绪时先提示，就绪后自动切换；卸载特权服务会停止当前由 helper 托管的内核，
  界面回到「已停止」，重新点击「连接」回落为普通内核（TUN 不可用直到重新安装 helper）；`POST /stop` 在内核
  已自行退出时可能返回 `stopped:false`（宿主容忍）；helper 以 `SO_PEERCRED` + 协议头 + 内核 SHA-256 固定
  做最小权限校验，未做请求级审计日志等进一步加固。从旧版 `.deb`（≤19:40 构建）升级时旧包 `postrm` 会停用并
  删除 helper 服务（新包已修复为升级时保留并 `try-restart`），升级后需在「设置 → TUN」重新点一次
  「安装特权服务」。TUN 网卡名为 `FlClash`（不是 `tun*`），可用 `ip a` 查看；`auto-route` 开启时由内核负责
  接管系统路由（测试时关闭以免影响宿主网络）。
- `sudo` 运行时的数据目录是 `/root/.local/share/flclash-rs`（与普通用户数据独立，若需共享可用 `--data-dir`
  指定同一目录）；sudo 下不会修改调用用户的开机自启项（设置页会提示），系统代理建议在普通用户实例中
  设置；sudo 会话恢复依赖 `/run/user/<uid>` 下存在会话 socket 与 D-Bus 总线，`sudo -E` 可作为兜底。
- 系统代理通过 GNOME `gsettings` 实现（KDE 等桌面可扩展 `system_proxy.rs`）。
- 订阅自动更新仅在应用运行期间由 GUI 调度（每 5 秒节流检查，不常驻后台）；期限判断依据 `lastUpdate`
  与配置的更新间隔，失败后按间隔的一半退避（60–1800s）；演示/截图模式不触发。
- 新增配置弹窗（URL/文件/自定义）在创建失败时只弹出错误 Toast，已填写的表单内容不会保留
  （配置编辑器的保存失败路径已保留内容并内联报错）。
- 高级内核能力（MITM 证书与脚本、Tailscale mesh、规则/覆写/脚本/图标集/用量统计等原版高级页面）
  未在本客户端提供交互页面，仅保留设置中 TUN/DNS/Geo 数据等常用入口；本项目聚焦核心使用流程。
- 延迟测试与出口 IP 探测依赖真实网络；探测服务不可达时显示「检测失败」并可手动重试（悬停可看原始错误），
  延迟测试失败显示「失败」徽标。
- 停止态代理页展示的是本地离线解析 profile YAML 的预览：不启动内核、无延迟/测速数据（延迟显示「未测试」），
  延迟测试在停止态会提示「请先连接后再测试延迟」；预览的 `now` 来自 `selected_map`（无选择时 select 分组
  回退首成员），仅解析 `proxies`/`proxy-groups` 的常规字段（不含规则/覆写/脚本展开）；连接后以所选节点生效
  并由内核快照接管。
- 引擎命令在单个 worker 上串行执行：会话启动的 7 个 watch 打开总预算 8 秒（单个 3 秒，超时转后台重试
  `WATCH_REOPEN_TIMEOUT=10s`）；`config.apply` 45 秒、`engine.start` 60 秒、`core.hello` 15 秒、
  `core.init` 45 秒、其它 RPC 120 秒超时；应用退出时若 worker 正卡在长 RPC，`Shared::shutdown` 最多等待
  10+5 秒后强制终止内核。若内核在某个 RPC 上长时间无响应（既不回包也不断开），界面会在该 RPC 超时后进入
  「启动失败」并给出错误 Toast，而不会永远停在「连接中」。
- 自动化演示覆盖静态与脚本状态；真实鼠标/键盘交互在 Xvfb/X11 与真机 XWayland（`:0`）下用 `xdotool`
  做了交互验证（含导航点击、关闭隐藏与第二实例恢复），但原生 Wayland 会话下的交互（关闭=最小化）与
  鼠标/键盘输入、真实系统托盘菜单点击、720 高度边界与中文 IME 尚未逐项验证（见上节）。
- Debian 安装包仅在 Ubuntu 26.10（glibc 2.44）上构建并做解包运行验证，未在真实 `dpkg -i`/`apt install`
  下安装（本环境无 root），也未做 GPG 签名；只产出 `amd64`；`Maintainer` 为占位值
  `FlClash RS <flclash-rs@localhost>`（可用 `MAINTAINER` 覆盖）。安装后内核路径与资源均取自
  `/usr/lib/flclash-rs`、`/usr/share/flclash-rs`，不再依赖源码仓库。

## 许可与致谢

- 界面与功能对齐 [FlClash](https://github.com/chen08209/FlClash)（GPL-3.0）与
  [prism_ui](https://github.com/chen08209/prism_ui) 的设计语言；内核协议来自
  [concord](https://github.com/concord-net/concord)；项目以 GPL-3.0 发布。
- 字体：Noto Sans CJK SC、JetBrains Mono；图标：[egui-phosphor](https://github.com/Amjad50/egui_phosphor)。
