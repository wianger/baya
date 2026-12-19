# Baya → Collie 彻底重构方案（Windows / Linux 主机 + Android 客户端）· 修订版 7

## 给实现 agent 的交接说明

- 本文档是唯一的设计依据；各节的决定都已和用户逐条确认，实现时不要重新讨论，也不要加兼容层。遇到文档没写到的取舍，选更严格、更简单的一方，并在本文档末尾的“实现记录”里补一行。
- 起点：worktree `/home/wiang/baya-cockpit`（分支 `rewrite/cockpit`，基于 origin/main `7e8fefb`，未设 upstream）已建好，本文档即 `docs/design.md`，在这里工作。`~/baya` 是共享 checkout，里面有别人未提交的改动，**不要在 `~/baya` 里切分支、stash 或提交**。
- 按阶段顺序推进（P0 → P10），每个阶段结束时验收项全部通过、CI 绿，再开始下一阶段。每阶段一个或多个提交，提交信息结尾附 `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`。只有用户要求时才 push。
- 主机环境：WSL 内 Rust 1.100、node 24、`hc` 0.1.23（`~/.local/bin/hc`）；Windows 侧有 herdr-app/herdr-core、Sunshine、Android SDK + NDK 28.2（`/mnt/c/Scoop/apps/android-clt/current`）。Windows 构建和测试经 `pwsh.exe` 在 Windows 侧执行。WSL 尚未装 Android rust targets 和 cargo-ndk。
- 旧代码只作参考（见“关键复用来源”），移植逻辑和细节，不复制代码；P10 之前不要删除 `host/`、`app/`。
- 每个阶段完成后，在本文档末尾的“实现记录”追加：完成日期、偏离设计之处及原因、遗留问题。

## Context

现状：host 为 Node/TS（~19k 行，Noise-over-WebSocket + Tailscale serve、JSON 文件持久化、靠 JSONL/hooks/屏幕抓取镜像原生 TUI 的 Agent），app 为 Flutter（~60k 行，ACP v1 + ~75 个 `_baya/*` 扩展、sqlite3+FTS5、libghostty FFI 终端、内嵌 moonlight）。早期自研 BayaQUIC/中继已被证明是弱点（`reports/baya-review-2026-12-01.md`），工作区里正有一个未提交改动在删除它。

目标：重写为 **单一 Rust 核心 + 原生 Android Compose（UniFFI）+ 后期 ratatui 桌面外壳**，零兼容旧版本、只追求细节打磨。已确认的决策：
- Agent 仅走 ACP，`acp-worker` 为独立无头进程；records/hooks/Codex app-server/屏幕镜像全部删除；外部会话经 ACP `session/list` + `session/resume`（v2）或 `session/load`（v1 Agent）导入。
- desktop-tui（`collie-desktop`）与 collied 平级，直接读会话日志并订阅 worker IPC；它做出后 `collie attach` 即删除。
- 通知：不用任何第三方推送服务（2026-12-05 用户决定，取代 FCM + Push Relay）。手机在后台保持与主机的连接（前台服务），审批经这条连接到达并在本地发通知（§6、§9）。
- 终端：**路线 A——VT 权威只在主机侧**（§5）。
- 仓库：本仓库新分支 `rewrite/cockpit`，从 `origin/main` 在独立 worktree `../baya-cockpit` 开发，不动 `~/baya` 的未提交改动；切换时删除 `host/ app/ core/ .orchestration/`。
- 主机仅 Windows + Linux；客户端仅 Android（minSdk 33）。
- 网络（修订版 7，2026-12-04 用户决定）：**完全信任个人 Tailnet**。所有设备（主机、手机）都在同一个 Tailscale Tailnet 内；设备身份、加密与 NAT 穿透全部由 Tailscale 提供，Collie 不做 P2P、不签证书、不维护信任环。

## 设计原则（全局门禁）

### P1 Fail-Fast 零兼容
- **冻结外层握手帧**（永不随 schema 变化，`contracts/hello.bin` 锁定）：`[magic "COLL" 4B][schema_hash 32B][ver_len u16 BE][utf8 build_version]`，不带任何证书：对端是谁由 Tailscale 回答（§4）。每条 TCP 连接的双方先交换 Hello；`schema_hash` 不等 → 发冻结帧 `[magic "COLX"][reason u8 = VersionMismatch][对端可读的 build_version]`（`contracts/reject.bin` 锁定）后关闭，UI 显示“主机 X 运行 vY，请同步升级”。通过后才进入 postcard 会话。代码中**不存在**任何协议版本分支、`V1/V2` 变体或兼容字段。
- **SCHEMA_HASH 生成**：所有线类型 `#[derive(postcard_schema::Schema)]`，得到 `const SCHEMA: &'static NamedType`；在 `core-schema` 内实现一个流式 const fn SHA-256 状态机（`const fn update(state, bytes) -> state`），遍历 schema 树时边走边 update 规范编码（类型名、字段名、类型标签、顺序），不拼定长缓冲 → `pub static WIRE_HASH: [u8; 32]`。遍历带深度计数，编译期断言 `depth <= 32`；递归（自引用）线类型被禁止，出现即编译失败。无 build.rs、无重复定义；`contracts/wire_hash.txt` 黄金测试锁定，任何字段名/类型/顺序变化都会让测试失败并要求显式更新。
- **三套独立的编译期指纹**，由 `core-schema` 用同一个 const 遍历派生、各有黄金向量锁定：`WIRE_HASH`（网络各通道，Hello 校验）、`EVENTS_HASH`（`EventKey` 与 `Persisted`：主机会话分库与手机镜像所存的东西）、`WORKER_HASH`（本机 WorkerIpc）。改一侧的类型不会打破另一侧：只改控制、实时、终端或 Bulk 消息时会话历史全部保留；改了持久事件才要 `collie reset-store`（零兼容：不迁移、不读旧格式）。
- 本地库 `PRAGMA user_version = SCHEMA_DB_VERSION`，不写迁移：
  - 纯派生缓存不匹配即删库重建：手机 `mirror.db` 删库重拉，主机 `index.db` 删库后经 reconcile 重建。
  - 权威数据不匹配则拒绝启动并提示 `collie reset-store`：主机 `sessions/<id>.db`，手机 `hosts.db`（应用内“重置并继续”）。
  - `hosts.db` / `mirror.db` / `index.db` / 会话分库用各自独立版本号。
- ACP 边界（2026-12-03 用户决定，取代原“只实现 v1”）：外部协议，全部封装在 acp-worker。使用 `agent-client-protocol = "=5.6.1"`（精确锁定，开启 `unstable_protocol_v2`；v2 仍是 Draft，SDK 声明该特性会在 minor 版本中变化，所以只能有意识地手动升级）。连接时经 `Client::protocol_connector()` **优先协商 v2**，对端只支持 v1 时由 SDK 回退到 v1，再由 acp-worker 的 **v1→v2 无损升维适配层**补齐差异。内部模型 `CanonicalEvent` 完全按 v2 思维定义（§6）。这是全系统唯一允许的“版本分支”，且只存在于 acp-worker 的两个适配器里：Collie 自己的线协议、存储、归约和 UI 都看不到 ACP 版本。等所有目标 Agent 都支持 v2 之后，直接删除 v1 适配器。

### 信任边界：Tailnet 与 Agent Harness
- 定位：Collie 是多主机算力驾驶舱与移动端调度壳（类似移动端的 herdr）。执行安全**完全交由 Agent Harness**（Claude Code、Codex、pi、dsh 等）自己负责：它们的权限模式与审批流决定 Agent 能做什么。Collie 不对 Agent 做 OS 级隔离，不设资源上限。
- Collie 读写文件、检出仓库、运行进程，都以当前 OS 用户的权限、按标准方式进行，不对路径、仓库或其钩子与过滤器设防。
- 网络信任完全交给个人 Tailnet：能以允许的身份出现在本 Tailnet 里的设备就是可信设备，移出 Tailnet 即失去访问（§4）。
- 威胁模型：执行安全交由 Agent Harness；网络身份交由 Tailnet。留下的机制各有唯一用途：
  - `setsid` / Windows Job Object（`KILL_ON_JOB_CLOSE`）：仅用于进程树的生命周期清理。
  - `SO_PEERCRED` / SDDL：仅保护本机控制面（WorkerIpc）。
  - Tailscale `WhoIs` 角色校验与移出即踢线：保护 Collie 自身的网络控制面。
  - `SpawnBudget` 与会话配额：仅作防递归死循环的工程保险丝。
  - 工作区模式（Worktree / Snapshot）：多会话并发写的隔离与时间点一致性。

### P2 分层与依赖门禁（P0 起 CI 强制）

| 层 | crate | 允许依赖 | 禁止 |
|---|---|---|---|
| L0 纯模型 | `core-schema`, `core-reducer` | serde、postcard、postcard-schema、thiserror | tokio、任何 I/O、SQLite、网络、时钟/随机（由调用方传入） |
| L1 端口 | `core-ports` | L0、futures | 具体实现 |
| L2 适配器 | `store-sqlite`, `net-tailscale`, `term-herdr`, `term-vt`, `term-render`, `screen-sunshine`, `ipc-local`, `vcs`, `collie-config` | L0、L1 + 各自外部库 | 互相引用 |
| L3 进程 | `acp-worker`, `collied`, `collie-cli`, `desktop-tui`, `mobile-ffi` | L0–L2 | 彼此引用；`agent-client-protocol` 只能出现在 acp-worker；`libghostty-vt` 只能出现在 term-vt |

- `core-ports` traits：`Transport`（一个对端的连接组：固定的 `Control` / `Live` / `Terminal` / `Bulk` 四条帧流、`path() -> PathInfo{kind: Direct | Relay(derp_region), rtt}`、`pace(Option<Duration>)` 双方心跳节奏、整组关闭）、`EventStore`、`IndexStore`、`BlobStore`、`TerminalRuntime`、`VtEngine`、`ScreenBackend`、`WorkerIpc`、`Clock`、`Rng`。
- 每个 trait 有内存实现（`testkit`，仅 dev-dependency）；`tests/e2e` 用内存 Transport/Store + 假 TerminalRuntime + 假 ACP Agent（v1 与 v2 两种）跑满“手机 ↔ collied ↔ acp-worker”全链路。
- `xtask check-layers` 读 `cargo metadata`，按上表校验 workspace 依赖边与受限外部 crate 出现位置，并禁止 `iroh*`、`quinn*`、`noq*`、`yamux` 出现在解析出的依赖图中的任何位置（含 dev 依赖），L0 / L1 的源码不得出现 Tailscale 的类型或概念；`cargo deny` 管许可证与重复依赖。
- Android Gradle 模块：`:ffi`（UniFFI 生成）→ `:core`（StateFlow 包装）→ `:feature-inbox` `:feature-session` `:feature-terminal` `:feature-screen` `:feature-hosts` → `:app`；Moonlight Java/JNI 隔离在 `:moonlight-bridge`（仅 `:feature-screen` 可依赖）。Konsist 断言 `:feature-*` 不 import `android.database.*`、`java.net.*`、`okhttp3.*`、`com.limelight.*`。

## 对原蓝图的事实校正（2026-12）

| 蓝图说法 | 实际情况 | 调整 |
|---|---|---|
| `agent-client-protocol` v5.x / v2 优先 | crate 最新 5.6.1（2026-11-25），含 `v1`/`v2` 两套 API 与 `protocol_connector` 自动回退；v2 在 `unstable_protocol_v2` 后；现有适配器多数只说 v1 | 精确锁定 5.6.1，优先 v2，v1 经升维适配层（§6） |
| Android 上的 Tailscale | 官方 App 承载 VPN；其他 App 只能经 VPN 接口发普通 TCP，拿不到 LocalAPI | 手机只拨号、不监听；身份由主机侧 `WhoIs` 判定；主机清单与路径状态由主机经 Ch0 下发 |
| Apollo 虚拟屏 | 仅 Windows、维护缓慢；Linux 无等价物 | Windows：Sunshine 原样串流主机的主屏幕（不建虚拟屏）；Linux 主机（无桌面）不提供远程桌面（见实现记录 P8 与 2026-12-11 的改动） |
| 手机端 libghostty-vt | 与主机脏行 diff 冲突（见 §5） | VT 只在主机，手机纯光栅化，去掉 Android Zig 交叉编译 |

## 目标 Monorepo 布局

```
crates/
  core-schema/ core-reducer/ core-ports/                                  # L0/L1
  store-sqlite/ net-tailscale/ term-herdr/ term-vt/ screen-sunshine/ ipc-local/ vcs/ collie-config/   # L2
  acp-worker/ collied/ collie-cli/ mobile-ffi/ desktop-tui/  # L3
  testkit/                                                                 # 内存实现 + 假 Agent + e2e
xtask/          # check-layers, gen-contracts, android-build
apps/android/
contracts/      # hello.bin, reject.bin, 两套 schema 指纹, 终端快照/diff 向量, 归约快照
```
`edition = "2024"`，锁定 `rust-version`，`clippy::pedantic`，`unsafe_code = "deny"`（仅 term-vt、mobile-ffi 渲染与平台 FFI 局部 allow + SAFETY 注释）。

## 1. core-schema（L0）
- ID：`DeviceId` 是不透明的规范标识：1–64 字节，只含 ASCII 字母、数字、`-`、`_`、`.`，构造与解码时校验，非法即拒绝。L0 不知道它从哪里来；把 Tailscale `StableNodeID` 映射成 `DeviceId` 只发生在 net-tailscale 内部；`SessionId` UUIDv7（调用方生成）；`TurnId` 每会话单调 u32；`FenceEpoch` u32；`BlobHash = BLAKE3(未压缩明文)`（与 zstd 等级无关）。
- 每个持久事件带 `created_seq`（不可变，决定展示顺序）与 `updated_seq`（单调递增，增量同步游标）。
- 事件族（全部可按偏序归约）：`MessageUpsert{id, role, blocks: Vec<Block{id, kind: Thinking|Text|Code|Image, content}>}`、`ToolCallUpsert`、`PlanUpsert`、`StateUpdate{field, value, updated_seq}`（每字段 LWW）、`TurnStarted{turn}`/`TurnEnded{turn, stop}`、`PromptQueued{turn_target}`、`PromptDropped(prompt)`（abort 丢弃的排队提示，占据该提示的键）、`ApprovalRequested{request_id, fence_epoch, context}`、`ApprovalResolved{request_id, fence_epoch, by_device, decision}`、`SubagentUpdate`、`BlobRef{hash, size, mime, preview}`。
- 瞬态：`LiveSnapshot{message_id, blocks 当前内存态, as_of_seq}`、`LiveDelta{message_id, block_id, byte_offset, text}`——只走 Ch1-Live，从不持久化。
- 终端（路线 A）：`TermSnapshot{term_id, frame_no, cols, rows, cursor, modes, rows: Vec<Row>, images: Vec<ImagePlacement{blob}>}`、`TermDiff{term_id, base_frame, frame_no, changed_rows}`；`Row` = run-length 编码的 `Cell{grapheme, width: 1|2, style_id}` + 样式表。

## 2. core-reducer（L0）
- `reduce(state, event)` / `apply_live(state, delta)` 纯函数；输出不可变视图模型。主机、手机、desktop-tui 同源。
- 不变量（proptest 覆盖任意重复、乱序、截断重放）：
  - Upsert 按 `updated_seq` 取最大；展示顺序只看 `created_seq`。
  - Turn 生命周期为偏序格：已见 `TurnEnded(t)` 时丢弃迟到的 `TurnStarted(t)`/`PromptQueued` 到 `t`；`StateUpdate` 每字段 LWW。
  - 审批：`ApprovalResolved(r, e)` 吸收任何 `ApprovalRequested(r, e)`；`fence_epoch < 当前` 的请求视为过期。
  - `apply_live` 仅当 `block.len() == byte_offset` 时追加，否则丢弃并请求 `LiveSnapshot`；持久 `MessageUpsert` 到达后覆盖同 block 的实时态，无重影。
  - 终端：`TermDiff.base_frame != state.frame_no` 时丢弃并请求 `TermSnapshot`。

## 3. 存储（store-sqlite）
- **主机**：
  - `sessions/<id>.db` —— 仅该 acp-worker 写：`events(created_seq, updated_seq, id, kind, body)`（`id` 唯一，`updated_seq` 索引）、`approvals`、`meta(fence_epoch, next_seq, turn)`。
  - 分库的 `info` 表记录会话来源 `SessionOrigin{session, agent, workspace, parent: Option<SessionRef>, budget: Option<SpawnBudget>, created_at}`，由 worker 建库时写入、此后不变。
    - `SessionRef{host_id: DeviceId, session_id: SessionId}` 是跨主机统一的会话引用。
    - `workspace = {mode: Direct | Worktree | Snapshot, path, base?}`：`Direct` 是用户在现有目录建的会话；`base` 是建工作区时的基准提交，`session_read(diff)` 以它为准。
    - 协作树血缘只存在这里（父会话可在另一台主机上），`index.db` 重建后由 reconcile 恢复。
  - `index.db` —— 仅 collied 写，**100% 可删库重建的派生缓存**：sessions 元数据与 `parent` 血缘、全局 FTS5（collied 在收到 `TurnEnded` 时从分库读终态文本写入，删旧词条再插入）、blob 索引、`coord_claims(resource PRIMARY KEY, session_id)`（存活 worker 所报持有关系的缓存，见 §6 Coordination）。collied 启动或连上存活 worker 时按各分库 `max(updated_seq)` 做 reconcile，漂移即重建该会话条目。
  - 跨进程读：一律 `SQLITE_OPEN_READWRITE` + `PRAGMA query_only = ON; PRAGMA busy_timeout = 3000;`，不使用 `mode=ro`。
  - 防膨胀：`LiveDelta` 只实时转发；worker 按 250 ms / 4 KiB 微批对同一 `id` 执行 `UPDATE … SET body=?, updated_seq=?`（`created_seq` 不动），`TurnEnded` 时最终合并。每消息一行，FTS 不跟随微批写。
  - Blob：>4 KiB 载荷 zstd(3) 写 `blobs/ab/cdef…`（tmp + fsync + rename）。GC 由 collied 两阶段 mark-and-sweep：mark 遍历所有分库引用，sweep 仅删除未被标记且 mtime 超过 15 分钟的文件。拉取端流式解压，限额 = `BlobRef.size`，结束校验 BLAKE3，超限或不符即中止（防解压炸弹）。
- **Android**（两库互相独立）：`hosts.db`（用户添加的主机地址与从 Ch0 学到的主机清单）、`mirror.db`（`(host_id, session_id)` 分区事件镜像，可随时删库重拉）。

## 4. 网络（net-tailscale）
- **前提**：全部设备在同一个个人 Tailnet 内。Tailscale 负责设备身份、WireGuard 加密、NAT 穿透与 DERP 中继；net-tailscale 只在其上跑普通 TCP，零 `quinn`、零 `yamux`、零自研 P2P。
- **端口**：主机固定监听 `COLLIE_PORT`（常量）。监听**只绑定本机的 Tailscale 地址**（LocalAPI `Status.Self.TailscaleIPs`），绝不绑定 `0.0.0.0` / `::`。Tailscale 未运行时等它进入 `Running` 再绑定。
- **每条 TCP 的握手**：建立后双方交换冻结 Hello（P1），失配回 Reject 后关闭。之后统一为 `[len u32 BE][payload]` 帧，`len ≤ 8 MiB`。
- **连接组：常驻 TCP + `ConnEpoch` 原子归组**（零按需短连接）。每个已连对端在上层表现为一个逻辑连接组，每个通道一条独立 TCP 长连接。通道集合由 `LinkKind` 决定：客户端与主机（`ClientHost`）四条齐全；主机与主机（`HostHost`）只协作，只有 Ch0 一条。接受方按拨号方经 `WhoIs` 认定的角色决定，在 `PrimaryReady{conn_epoch, acceptor, kind}` 里告诉拨号方，拨号方照开；只有 Ch0 的组随 Primary 即完整，不等归组超时。

  | 通道 | `TCP_NODELAY` | 内容 |
  |---|---|---|
  | Ch0 Control | 是 | 控制、审批请求与决议、发现同步、心跳、屏幕启停与配对 |
  | Ch1 Live | 是 | 已订阅会话的持久事件尾部 + LiveSnapshot/LiveDelta |
  | Ch2 Terminal | 是 | 全部终端多路复用，每条消息带 `term_id`；配合主机 60 Hz 脏行合并与丢帧背压 |
  | Bulk | 否 | 冷历史 `Sync` 分页与 Blob 拉取 / 上传，按请求顺序分块复用；DERP 下也无需再建连 |

  - 归组：拨号方先连 Ch0，通过 Hello 后发 postcard `ChannelBind::Primary`。接受方经 `WhoIs` 鉴权，分配本机唯一的 `ConnEpoch`，回 `PrimaryReady{conn_epoch, acceptor, kind}`。拨号方随即并行打开 `kind` 的其余通道，各自通过 Hello 后发 `ChannelBind::Secondary{conn_epoch, channel}`。接受方核对每条都来自同一对端、属于该 `kind`，5 s 内全部到齐才向上层报告连接，否则全部关闭。不属于该组的通道（例如主机间的 Bulk）在 `take` 时即被拒绝。
  - 原子销毁：4 条中任一条断开、出错，或 Ch0 心跳超时，立即关闭该 `ConnEpoch` 下的全部 4 条连接，上层只看到一次结束。不会留下僵尸流，也不会在重连时串到别的连接组。
  - 只有拨号方开连接（手机只拨号、不监听）。
  - 流尾：`finish` = TCP 半关闭（FIN），对端 `recv` 得到 `None`。带原因的关闭：长度字 `0xFFFF_FFFF` 后跟 1 字节 `CloseReason`。长度字 `0xFFFF_FFFE` / `0xFFFF_FFFD` 为心跳 ping / pong，`0xFFFF_FFFC` 为流尾，`0xFFFF_FFFB` 后跟 u32 BE 毫秒为心跳节奏（0 = 各用自己的）。保留字都大于 8 MiB，永远不是合法长度，由传输层吞掉，应用看不到。
  - Ch0 心跳：双方各自每 15 s 发 ping，5 s 内收不到 pong 即判定半开死连接，以 `Lost` 原子关闭整组。移动网络切换、DERP 切换后留下的死连接由此在 20 s 内发现。最近一次心跳往返就是 `PathInfo.rtt`。
  - 心跳节奏（`Transport::pace`）：一侧可要求双方改用更长的间隔，对端随之改用，范围限定在各自的默认间隔与 300 s 之间（只能放慢、不能加快对端）。手机在应用离开前台时把全部连接放慢到 120 s，让射频休眠；回到前台恢复默认。代价是后台时死连接最迟约 125 s 才被发现。
  - 大流量只走 Bulk：连续传输大 Blob 时，Ch0 与 Ch2 的帧延迟不受拖累。
- **鉴权（LocalAPI `WhoIs`）**：接受每条 TCP 时，主机以对端 `ip:port` 调 Tailscale LocalAPI `WhoIs`：
  - 必须是本 Tailnet 的节点；**外部共享进来的节点（`ShareeNode`）一律拒绝**，密钥已过期的节点同样拒绝。
  - 角色按 Tailscale 身份判定（配置 `[tailnet]`）：带主机 Tag 的节点为 `Host`，不带 Tag 且属于配置的 Tailnet 用户 ID 的节点为 `Client`；其余拒绝（`Unauthorized`）。collied 接受 `Client` 与 `Host`。
  - 主机拨出（Host ↔ Host）时同样对目标地址 `WhoIs`，角色不符即断开。手机拿不到 LocalAPI，只拨号，信任 Tailnet 的路由。
- **移出即踢线（`WatchIPNBus`）**：主机订阅 LocalAPI 的 IPN 总线，网络图每次变化都重新取 `Status` 与在线对端比对。对端被移出 Tailnet、变成共享节点、Tag 或用户授权失效时，1 s 内以 `Removed` 原子关闭它的全部连接组。主机清单变化时才向各对端重发 `PeerWelcome`，客户端进出不打扰其他对端。
- **路径（LocalAPI `Status`）**：对端的 `CurAddr` 非空为 `Direct`，否则为 `Relay(derp_region)`，供 UI 与 Ch3 画质策略使用。
- **Ch0 首条业务消息 `PeerWelcome`**：Android 拿不到 LocalAPI，所以主机在 Ch0 建立后先发 `PeerWelcome{device_id, hosts}`，告诉对端主机自己的 `DeviceId`，以及经 `Status` 查得的同 Tailnet 内其他 Collie 主机（地址 + 标签 + 角色，按主机 Tag 筛选）。Android 把主机清单持久化到 `hosts.db`，冷启动时并行直连全部已知主机，种子主机关机也不会失联。主机清单变化时重发。
- **LocalAPI 适配**：Linux 经 `/var/run/tailscale/tailscaled.sock`；Windows 经命名管道 `\\.\pipe\ProtectedPrefix\Administrators\Tailscale\tailscaled`（以 Identification 级打开，`unsafe` 局限在模块内，模块级 `#![expect(unsafe_code, reason)]`，逐块 `SAFETY` 说明）。请求为 HTTP/1.0。全部调用封装在 net-tailscale 内部的 trait 之后，单测与 e2e 注入内存假实现。
- **Host ↔ Host**：同 Tailnet 内带主机 Tag 的 Collie 主机之间按需直接拨号（`COLLIE_PORT`），同样的连接组、Hello、`WhoIs` 与踢线，不新增层间依赖边。
  - 每条 Ch0 上，主机在 `PeerWelcome` 之后广播自己的仓库别名清单 `Repos{aliases}`（只列 `[repos]` 别名，不暴露本地路径）。主机之间只承载会话协作（§6），会话的流式内容不经别的主机转发。
- **本地 IPC**（ipc-local）：Linux Unix socket，目录 `0700`，`SO_PEERCRED` 校验 UID；Windows Named Pipe 显式 SDDL `D:P(A;;GA;;;OW)`，`PIPE_REJECT_REMOTE_CLIENTS`，并校验客户端 SID。

## 5. 终端（路线 A：主机唯一 VT 权威）
- `term-herdr`（`TerminalRuntime`）只管交互式终端 / Shell / Dev Server：移植 `host/src/herdr/core.ts` 的 `hc connect` 帧协议（`[channel u32 LE][kind u8][len u32 LE][payload]`、credit 流控、repaint），覆盖 `terminal.{list,run,attach,send,keys,read,kill,rm,label,get,wait}`、`events.subscribe`。
- `term-vt`（`VtEngine`）：唯一链接 libghostty-vt（Zig 构建，仅 Linux/Windows 主机）。消费 herdr 原始字节 → 维护权威屏幕 → 产出 `TermSnapshot` / `TermDiff`；宽度表、行模型、图片放置全部在此决定，手机与 desktop-tui 共享同一结果。
- collied 每终端一个 VtEngine；60 Hz tick 合并脏行；发送端积压时丢弃中间 diff，下一帧以“自最后已发送帧起的累积脏行”发出（或直接发快照），永远安全。
- desktop-tui 进程内也可实例化 term-vt 直连 herdr，从而不依赖 collied。
- 手机：mobile-ffi 只做光栅化（§9），无 VT 状态机、无 Zig。

## 6. acp-worker、协调与审批送达
- **acp-worker**：独立无头进程（Linux `systemd-run --user --scope` 或 `setsid` 脱离；Windows `DETACHED_PROCESS` + Job Object 绑定 Agent 与 worker 的生命周期、collied 不持有其生命周期，仅用于进程树的生命周期清理，见“安全边界”），不进入任何 PTY，无 OSC。
  - 生命周期、状态、审批、实时流全部经 `WorkerIpc`（postcard 帧，与 Ch1 同构）；`collie-desktop` 订阅同一 IPC。调用方连接关闭时，worker 以 `FromWorker::Withdraw` 撤回其 MCP 调用仍在等的请求。
  - **存活发现**：worker 启动即打开 `run/workers/<session_id>.lock` 并持有 OS 独占文件锁（Linux `flock(LOCK_EX)` / Windows `LockFileEx(LOCKFILE_EXCLUSIVE_LOCK)`），内容 `{endpoint: sock 路径 | pipe 名, pid, started_at}`。collied / desktop-tui 启动时扫描目录：试锁失败 = worker 存活，读 endpoint 直连 IPC；试锁成功 = worker 已死（OS 在进程退出瞬间释放锁），清理残留并把会话标记为可恢复。两平台行为一致，不依赖 PID，也不需要枚举 Named Pipe。
  - 作为 ACP client 拉起适配器（agent-client-protocol 唯一出现处）。`protocol_connector().with_v2(..).with_v1(..)` 优先 v2；协商结果写入 `meta.acp_version` 并上报 UI 诊断页。
  - **CanonicalEvent（acp-worker 内部类型，按 ACP v2 思维定义）**：
    - **按 ID 的 Upsert 增量补丁**：`MessagePatch{id, blocks: [BlockPatch{block_id, kind?, append | replace}]}`、`ToolCallPatch{id, 字段: Option<…>}`、`PlanPatch{id, entries}`。`None` 表示“不变”，从不用整对象覆盖。
    - **非阻塞 Prompt**：`Prompt` 立即返回 `PromptAccepted{turn}`，turn 的结束只由 `TurnEnded{turn, stop}` 表达，不依赖任何请求的返回。
    - **中途 Steering**：`Steer{turn, content}` 在 Running 期间随时可发，结果是 `SteerAccepted` 或 `SteerQueued{turn_target}`。
    - **独立 `StateUpdate{field, value}`**：模式、模型、配置、标题、用量等各自成字段，不夹带在消息或工具事件里。
    - **审批上下文解耦**：`ApprovalRequested{request_id, context: ApprovalContext}` 中，`context` 是独立实体（tool_call_id 引用 + 选项 + 摘要），不嵌入 ToolCall，也不阻塞事件流。
    - **独立 `SubagentUpdate{subagent_id, parent_tool_call_id?, state}`**。
  - **持久化边界**：worker 是会话的唯一写者，按到达顺序把补丁折叠成实体的物化状态，再以 §1 的 `*Upsert`（整实体 + `updated_seq`）写入分库并发往 Ch1。线上与库内永远是物化状态，因此 §2 “取 updated_seq 最大”的格不变量在重复、乱序、截断重放下依然成立；补丁只存在于 worker 进程内。文本增量仍走 `LiveDelta`。
  - **v2 适配器**：v2 线消息一一映射到 CanonicalEvent，不做语义变换。
  - **v1→v2 无损升维适配层**：
    - `session/update` 的每个 v1 变体都显式映射：`agent_message_chunk`/`agent_thought_chunk` → `MessagePatch` 追加；`tool_call`/`tool_call_update` → `ToolCallPatch`；`plan` → `PlanPatch`（v1 的 plan 是整表，转成按条目 ID 的补丁）；`current_mode_update` 等 → `StateUpdate`。
    - 阻塞的 `session/request_permission` → `ApprovalRequested`，适配层持有 JSON-RPC 请求句柄，直到收到决议。
    - 阻塞的 `session/prompt` 由适配层放进后台任务，对上表现为非阻塞 Prompt；它的返回值转成 `TurnEnded`。
    - v1 没有原生 steering，由适配层的 **Steering 状态机**模拟（见下条）。v1 没有 subagent 概念，因此不产生 `SubagentUpdate`。
    - “无损”的判定：v1 schema 中带 `#[non_exhaustive]` 的枚举，通配分支一律产生 `AdapterGap{raw}` 事件（记入诊断、UI 可见），**不静默丢弃**。v1 录制流量金样本经适配后不得出现任何 `AdapterGap`，且与等价 v2 流折叠出的物化状态逐字段相等。
  - 只声明真正实现的客户端能力：`fs.readTextFile/writeTextFile`（绝对路径原样使用，相对路径按会话 cwd 解析；能读写什么由 OS 用户权限与 Agent Harness 自己的审批决定）、`terminal`（v1 能力；v2 Agent 自带终端）；未实现的一律不声明。
  - `terminal` 由 acp-worker（L3）**直接**依赖 term-herdr（L2）提供，绝不经 collied 代理：collied 崩溃重启时，存活 Agent 与它正在跑的终端工具都不受影响。
  - **Steering 状态机（仅 v1 适配层；v2 Agent 原生处理 steering，不经过它）**：`Idle → Running(turn) → Cancelling{pending} → Draining(超时 5 s) → Idle → Running(turn+1)`；任何时刻最多一个在途 `session/prompt`；Running 中的新 prompt 进 pending 队列（可配“排队”或“取消并合并”），Cancelling 未得到 `session/prompt` 返回前绝不发下一条；Draining 超时则杀适配器并以 `session/load` 恢复。
  - `fence_epoch` 持久化于 `meta`，worker 启动及每次 turn 切换 +1；决议必须匹配当前 epoch，否则 `Stale`。
  - Worktree：标准 `git worktree add -b <branch> <path> [base]`；检测到 `.jj` 用标准 `jj workspace add`。仓库的 hooks、filter 与 LFS 照常运行。
- **Coordination MCP**：acp-worker 向 Agent 暴露 stdio MCP 入口，请求经 `WorkerIpc` 转发给本机 collied；collied 不可用时返回可重试错误。Agent ↔ Agent 协作只走这一条路（MCP → WorkerIpc → collied，跨机再经 collied ↔ collied 的 Ch0），不退回 PTY / OSC；term-herdr 只管交互式 Shell 与进程。
  - **资源**（单机作用域）：`claim`（不阻塞）、`release`、`wait{resource | topic}`、`notify`。
  - **会话协作**（同一协作树内，见下；`session_ref` 是 `SessionRef`）：
    - `session_spawn(agent, prompt, workspace_mode = Worktree, target_host?, repo?, base?, mode?)`：立即返回 `{session_ref, turn_id}`。
      - `target_host` 缺省为本机；否则是同 Tailnet 主机清单里的主机，按 `DeviceId` 或唯一 `label` 解析，不唯一即拒绝。
      - 目标主机的 collied 拉起新的无头 acp-worker，设好模式后投递首条 prompt。`agent` 是目标主机配置（`<root>/collie.toml`）中登记的名字；`mode` 是该 Agent 的模式配置值。
      - 跨机派出后，会话完全由目标主机管辖：日志落目标主机分库，审批由目标主机直接推给手机，流式内容不经发起主机转发。
      - **工作区**：
        - `Worktree`（本机与跨机）：标准 `git worktree add`（有 `.jj` 则 `jj workspace add`）。仓库：本机缺省为父会话工作区所在仓库；跨机必须给 `repo`，先按目标主机登记的仓库别名解析，否则必须是目标主机上的绝对路径。`base` 缺省为该仓库的 `HEAD`（jj 为当前工作副本的父提交）；显式给出而目标仓库在本地解析不了，立即失败，绝不隐式 `fetch`，主机之间也不传仓库内容。
        - `Snapshot`（只限本机，跨机调用返回不支持）：唯一目的是**时间点一致性与工作区并发隔离**，让审查或验证用的子会话不与父会话互踩文件、不撞 `.git/index.lock`；它不是安全隔离手段。捕获不侵入父会话：绝不修改父工作区、父索引或 refs（禁止 `git stash`）。git 下用临时 `GIT_INDEX_FILE` 对父目录 `add -A`（遵循 `.gitignore`）→ `write-tree` → `commit-tree -p HEAD`，得到一个不挂在任何 ref 上的快照提交，再以标准 `git worktree add --detach` 检出：子会话看到父的全部未提交改动与未跟踪文件，`git diff HEAD~1` 就是父的 WIP。`.jj` 下物化父当前工作树为独立快照，不挂到父的可变 `@` 之下。Agent 有只读或审查模式时透传为该模式（配置项 `read_only_mode`），Collie 自己不拦写入。`Snapshot` 会话不能被合并或提交回任何分支。会话删除时一并移除快照目录；collied 启动时清理会话已不存在的快照目录（`Worktree` 目录可能有用户的工作，从不自动删除）。
      - **防进程炸弹**：沿调用链透传 `SpawnBudget{remaining_depth, root: SessionRef}`。根会话的预算是 3 层，每派出一层减 1，到 0 即拒绝；跨机也照样带着走。另外每台主机上同一 `root` 同时存活的会话最多 8 个。超限即拒绝，不排队。
    - `session_send(session_ref, prompt, steering = false)`：本机经 `WorkerIpc`，跨机经 Ch0 路由到目标主机。`steering = true` 且目标有运行中的 turn 时发 `Steer`（v2 原生，v1 经 steering 状态机），否则发 `Prompt`。返回 worker 的回复。
    - `session_wait(session_ref, until = Turn(t) | Idle, wake_on_blocked = false)`：本机与跨机都支持。`Turn(t)` 等第 t 个 turn 结束（缺省为调用方最近一次投递所得的 turn），`Idle` 等目标没有运行中的 turn 且队列为空。返回 `Ended{turn, stop}`，`stop` 含 `Error`。`wake_on_blocked = true` 时，目标发起人工审批即返回 `Blocked{request_id, title}`；否则静默等人类批复后继续等。目标的 worker 死去时返回 `Lost`。
    - `session_read(session_ref, view)`：目标主机以 `query_only` 只读目标分库。`final_reply`：最后一个已结束 turn 中 Agent 最后一条消息的文本，原样无损；`diff`：目标工作区相对 `workspace.base` 的结构化改动（含未提交与未跟踪文件；用临时索引计算，不碰目标的索引）；`events{last: N}`：最近 N 个实体的归一化摘要。
    - `session_list(host?)`：调用方所在协作树在该主机（缺省本机）上的会话及状态（存活 / 无响应 / 已死、运行中的 turn、待审批数）。`session_cancel(session_ref)`：取消目标运行中的 turn 并清空其队列，会话保留。
    - 协作树：根会话及其全部后代，可跨主机。所有 `session_*` 只能作用于调用方自己的树（以 `budget.root` 判定），Agent 碰不到用户的其他会话。
  - **死锁检测（无中心）**：
    - 本机等待图的边有两种：`wait{resource}` 等待资源持有者，`session_wait` 等待目标会话。任何一次 `wait` 或 `session_wait` 若会闭合环路，立即返回 `Deadlock{cycle}`，不入图。`claim` 不阻塞，但如果持有者经等待链已在等调用方（例如 A 持有 R1 并 `session_wait` B，B 再 `claim(R1)`），返回 `Deadlock{cycle}` 而不是 `Busy`：调用方再怎么重试也拿不到。
    - 跨机的 `session_wait` 边由 **Edge-Chasing 探针**判环：新增一条等待（或 `claim` 遇到持有者）时，若从目标出发的等待链走到一条跨机边，就沿该边把探针 `Probe{origin: SessionRef, path, hops_left}` 发给对端主机；对端沿本机图继续走，遇到跨机边再转发，探针回到 `origin` 即成环，沿原路回答 `Cycle(path)`，调用方得到 `Deadlock{cycle}`。最大 16 跳，每跳超时 2 s；超跳或超时的分支按“无环”处理（宁可漏报，不误报），等待照常进行。环总是由最后加入的那条边闭合，所以它的探针一定会走到。
  - **持有关系持久化与重启屏障**（不杀 worker、不静默双授权、不永久拉黑）：
    - 仲裁者在回复 `Held` 之前把持有关系写入 `index.db` 的 `coord_claims`；`release` 或该 worker 的锁被发现 `Dead` 时删除；worker 每次重连并报 `FromWorker::Holding` 时，以它报的为准整体替换它的行。
    - collied 启动后等待首次扫描中全部存活 worker 报 `Holding` 的屏障有 **5 s 硬超时**。超时后：断开未响应的 IPC，把该 worker 标为 `Unresponsive`，屏障放行，健康 worker 立即恢复全部无关资源的协调。`Unresponsive` worker 在 `coord_claims` 中的持有**冻结为仍被持有**，绝不静默重复授予；它和它持有的资源出现在 UI / CLI 诊断中，是否结束它由用户手动决定。collied 从不结束 worker（它不持有 worker 的生命周期）。
    - 自愈：对 `Unresponsive` worker 按慢速退避持续探测。锁释放（`Dead`）→ 清理并释放冻结的持有，唤醒等待者；它恢复响应 → 完成 `Holding` 对账，回到健康，turn 不丢。
    - 只有 `index.db` 被外部删空的同时恰有 worker 挂死，它的持有才变成未知：此时视为不持有，并上报诊断告警。
- **审批送达**（不经任何第三方推送服务）：
  - 每个已连客户端在 Ch0 上收到主机的 `Approvals(全部待决)`（连接时，在 `Sessions` 之后），随后是逐条的 `Approval` 与 `Cancel`。客户端在连接断开期间保留该主机的待决审批，重连后的 `Approvals` 整体替换之：断线重连既不丢审批，也不重复提醒。客户端不再跟随某主机时才丢弃它的审批。
  - 手机保持连接靠 §9 的前台服务；应用不在前台时，经连接到达的审批在本地发通知，决议从通知直接经同一条连接发出。
  - 权威始终是主机：过期或 fence 不符的决议由 worker 判 `Stale`。
  - 任一设备决议 → worker 发 `ApprovalResolved` → collied 向其余客户端发 `Cancel`。

## 7. collied（主机守护）
- 职责：Hello 与 `WhoIs` 鉴权、移出即踢线、Ch0–Ch2 路由、拉起 worker（主机配置 `<root>/collie.toml`：`[tailnet]` 的用户 ID 与主机 Tag，`[agents.<name>]` 的命令行与可选 `read_only_mode`，`[repos]` 的仓库别名 → 本地路径；严格解析，未知键即报错）、Host ↔ Host 连接与主机清单、发现并重连存活 worker、index.db reconcile、全局 FTS、blob GC、Coordination 仲裁（§6）、终端 VT、审批扇出、屏幕生命周期、服务化（systemd user unit / Windows 计划任务）、自更新（GitHub release + SHA256SUMS + Ed25519 签名，移植 `host/src/update.ts`）。
- **保留功能**：多主机 Inbox、会话新建/导入/删除、对话与审批、steering、并行运行（多 worktree 对比 + 合并/丢弃）、会话 diff 与 worktree 提交/合并、@文件提及与文本/代码/图片查看、附件上传、GPU 终端、远程桌面、主机与连接状态（含 Direct / DERP 路径）。
- **不迁入**：Office→PDF、ADB 桥、音视频/归档/SVG/CSV/Notebook 查看器、剪贴板同步、Web 预览端口代理、额度探测、标题生成、完整 git 页面（branch/stash/log/PR）、分享入口与桌面快捷方式。

## 8. Ch3 远程桌面（screen-sunshine，`ScreenBackend`）
- 仅 Windows 主机：Sunshine 串流主机的主屏幕，原样（`screen-sunshine`，collied 装配）；Linux 主机对屏幕请求回 `Refused`。
- 数据面完全交给 Tailscale：Sunshine **只放行 Tailnet 地址**（防火墙规则限定 `100.64.0.0/10`、`fd7a:115c:a1e0::/48`），手机 `:moonlight-bridge` 直接连接目标主机的 Tailscale IP，Collie 不转发、不解析任何串流字节。
- 控制走 Ch0：`ScreenStart` → 主机确认 Sunshine 以 Collie 的账户应答，回 `Screen{port, width, height}`：主屏幕的像素尺寸；手机按这一形状、在自身屏幕能显示的最大尺寸（不超过主机屏幕）向 Sunshine 请求串流。主机的屏幕与显示布局从不改动，Sunshine 不指定显示器（`output_name` 留空即采集主屏幕）；`ScreenPair{pin}` 经 Sunshine 本机 Web API 完成一次性 PIN 配对；`ScreenStop`、Ch0 断开或路径转为中继，主机经 Web API（`/api/apps/close`）结束串流。
- `collie screen setup`（管理员运行一次）准备 Sunshine：端口、Web 账户、采集主屏幕（清除 `output_name`）、不改显示布局、防火墙只放行 Tailnet。
- 主机的 `Welcome` 带 `desktop`（collied 装配了屏幕后端即为真）；手机只对这样的已连主机显示“桌面”。
- **只走直连，从不经中继**：连通性完全交给 Tailscale，直连与否只看它的 LocalAPI。主机只对它报告为 `Direct` 的客户端开屏（中继或路径未知都拒绝），客户端的路径转为中继时立即撤屏；手机在中继路径上让“桌面”不可用并说明原因，串流中路径转为中继即停流。Collie 不自建中继，也不为桌面另找通道。
  - 直连预设：手机整屏尺寸、60 fps、20 Mbps。
  - 串流期间 Moonlight 报告网络跟不上、或 Ch0 心跳 RTT 超过 250 ms 时，画面角落提示“网络较慢”。

## 9. mobile-ffi + Android
- **mobile-ffi**（UniFFI proc-macro，cargo-ndk 构建 arm64-v8a + x86_64）：
  - `CollieCore` 进程级单例：tokio runtime、hosts/mirror 两库、全部主机连接；同步查询 + `CoreListener` callback 推送不可变 ViewModel diff；无 UniFFI async。`set_foreground(bool)` 设定全部连接的心跳节奏（§4）。
  - **终端光栅化**（wgpu → SurfaceView `ANativeWindow`）：
    - 字体：`rustybuzz` 整形（组合字符、ZWJ Emoji），`swash` 光栅化；回退链 JetBrains Mono → 随包 Symbols Nerd Font → 系统 CJK（NDK `AFontMatcher` 按 locale 匹配，`AFont_getFontFilePath` + **`AFont_getCollectionIndex` 传给 `swash::FontRef::from_index`**，避免中文落到日文字形）→ Noto Color Emoji（CBDT/COLRv1，独立 RGBA 图集页）。宽度由主机 `Cell.width` 决定，超宽字形缩放居中。
    - 图集：R8 单色 + RGBA 彩色，LRU 换页，仅重绘脏行。
    - 生命周期：`surfaceDestroyed()` 同步阻塞，直到渲染线程确认 `drop(wgpu::Surface)` 完成才返回；`surfaceChanged` 重建 swapchain。
    - 降级：Vulkan 设备创建失败或命中驱动黑名单 → wgpu GLES → Compose Canvas 渲染器（同一 cell 数据）；原因写诊断页。
    - 视口：矢量缩放（光标跟随）/ 接管重排（resize → SIGWINCH）/ 独立 shell；粘滞修饰键条输出 CSI u。
    - **IME**：SurfaceView 子类覆写 `onCreateInputConnection`，自定义 `BaseInputConnection`：`setComposingText` 只更新预编辑层（光标处下划线绘制，不发 PTY），`commitText` 才把 UTF-8 发给终端，`deleteSurroundingText` 映射为退格，硬件键与修饰键走 CSI u 通道；预编辑与原始键码完全分离，覆盖 Gboard / 搜狗 / 微信输入法中英混输与联想。
- **`:moonlight-bridge` + `:feature-screen`（远程桌面）**：
  - 原生部分只有 moonlight-common-c（原样引入）与一个自写的 JNI 胶水 `bridge.c`；加密用源码构建的 TF-PSA-Crypto（`USE_PSA_CRYPTO`），音频解码用源码构建的 Opus，二者经 CMake 按 SHA-256 钉死下载。没有预编译库，没有 `com.limelight` 的 Java。
  - Kotlin 侧：配对（客户端密钥在 AndroidKeyStore，服务器证书按主机钉死）、launch/cancel 走 `HttpURLConnection`；视频用硬件解码器（HEVC 优先、`KEY_LOW_LATENCY`），音频立体声 `AudioTrack` 低延迟。
  - PIN 由手机生成，经 `ScreenPair` 交给主机代填，用户无需输入。
  - 串流的生命等于 SurfaceView 的 surface：离开或退到后台即停流，随后在后台依次 quit 与 `ScreenStop`，下一次开始会等它做完。只横屏、沉浸式。
  - 输入：触摸原样作为 Windows 触摸发送（主机须支持笔/触摸事件，否则拒绝开始）；软键盘只把提交的文字发为 UTF-8 文本，删除与回车映射为键，硬件键盘按 VK 码。

- **Android**（Kotlin 2.x, Compose, minSdk 33）：单 Activity + Navigation Compose；ViewModel 只把 `CoreListener` 转 `StateFlow`；Material 3 + 自有 tokens（Inter / JetBrains Mono），中英双语。
  - **常驻连接**：只要添加了主机，前台服务（`specialUse`）就保持进程与全部连接，通知静默显示连接的主机数与进行中的轮次、待决审批；通知上的“断开”放手直到用户回到应用。进程被系统结束时服务以 `START_STICKY` 重启并自行启动 core；重启设备或更新应用后，若上次在保持，则经 `BOOT_COMPLETED` / `MY_PACKAGE_REPLACED` 恢复。
  - 锁屏审批：应用不在前台时，经连接到达的审批发通知（每个请求一次，到期自动撤下，在任何地方决议或主机说它已不在等待时撤下）。通知 action → `BroadcastReceiver` 立即 enqueue WorkManager Expedited 任务（`OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST`）→ Worker 经 core（必要时由它启动）等到该主机的连接后发出决议 → 成功改通知为“已允许/已拒绝”，失败退避重试直至 `expires_at`。Android 16 Live Update（`ProgressStyle`）显示进行中的 turn。

## 10. desktop-tui（后期，与 collied 平级）
- 历史：直接以 `query_only` 打开 `sessions/<id>.db`，会话列表也由各会话日志归约而来（`index.db` 由 collied 启动时可能删除重建，只用于搜索，每次搜索重新以 `query_only` 打开）；实时：经 `run/workers/*.lock` 发现并直连各 worker IPC（非仲裁订阅，从已读到的最后一条持久事件续订）；Shell 窗格：进程内 term-vt + term-herdr。不经过 collied，collied 重启零中断。
- 进程 `collie-desktop --root <数据目录>`，通常由不带命令的 `collie` 启动：它运行自己旁边（同一版本目录）的 `collie-desktop`，不在 `PATH` 中查找，数据目录与其他命令相同（给出的，否则服务的，否则默认的），Unix 上以 exec 取代自己并传递版本钉，Windows 上启动并等待、退出码原样返回；没有终端时报错并给出用法。分层：`feed`（读主机、跟 worker）→ `model`（纯状态，按键与 feed 产出 Effect）→ `view`（只读 model 绘制）。审批以主机自己的 `DeviceId`（`<root>/host`）署名。
- ratatui + crossterm（Kitty keyboard 增强标志）；Agent 窗格消费 core-reducer：Markdown、折叠 Tool Call、tree-sitter 增量高亮、并排/内联 diff、结构化复制；审批走 worker 的 `(request_id, fence_epoch)` 仲裁。

## 阶段与验收

| 阶段 | 内容 | 验收 |
|---|---|---|
| P0 | worktree/分支、workspace 骨架、`rust-toolchain.toml` 与 `.zig-version` 同级锁定（CI 与本地用同一 Zig）、`xtask check-layers`、CI（Linux + Windows：test/clippy -D warnings/deny/check-layers + term-vt 的 Zig 构建；Android job 在 CI 内实际执行 cargo-ndk + `assembleDebug` + ktlint + Konsist，本地 Windows NDK 只用于开发） | CI 绿；故意加非法依赖时 CI 红 |
| P1 | core-schema（冻结 Hello / Reject、流式 const SCHEMA_HASH）、core-reducer、core-ports、testkit | proptest 全部不变量；改任一字段 schema_hash 黄金测试失败；自引用类型编译失败 |
| P2 | store-sqlite（分库、created/updated_seq、微批、FTS、reconcile、GC、炸弹防护） | 10 万 token 流后每消息 1 行且顺序正确；两 worker 并发写零 `SQLITE_BUSY`；GC 与写入竞争测试零误删 |
| P3 | ipc-local + 网络层与 Android 真机 spike（UniFFI callback、切网）。网络层原为 net-iroh，修订版 7 起由 P6 的 net-tailscale 取代 | 本机 IPC 只放行同一 OS 用户；版本失配显示升级提示 |
| P4 | term-herdr、term-vt | 快照/diff 黄金向量；积压丢帧后画面与权威屏幕逐格一致 |
| P5 | acp-worker（v2 优先协商、CanonicalEvent、v1→v2 升维适配层与 steering 状态机、fence 持久化、进程脱离、worktree、锁文件存活发现）、Coordination MCP | testkit 假 Agent 分别以 v2 与 v1 跑同一脚本，物化状态逐字段相等且零 `AdapterGap`；claude/codex/pi/dsh 各跑完整 turn + 审批 + steering（记录各自协商到的版本）；worker 崩溃重启后旧决议返回 Stale；Linux 与 Windows 上 kill -9 / 任务管理器结束 collied 后重启能重连全部存活 worker 并清理已死 worker |
| P6 | **net-tailscale**（冻结 Hello、4 通道 `ConnEpoch` 连接组、`WhoIs` 鉴权、`WatchIPNBus` 踢线、`Status` 路径、`PeerWelcome` 主机清单、Ch0 心跳）+ collied（index.db reconcile、拉起 worker、会话协作原语与无中心死锁检测、持有持久化与重启屏障、Host ↔ Host 与 Named repo）+ acp-worker v1 `terminal`（直连 term-herdr），内存全链路 e2e | check-layers 无任何 iroh / PKI 残留；契约刷新；deny / Linux / Windows / Android CI 全绿。net-tailscale（本机回环真实 TCP + 假 LocalAPI，另附真实 Windows / Linux LocalAPI 冒烟）：`WhoIs` 拒绝 `ShareeNode` 与未授权用户 / Tag；`VersionMismatch` 返回可读版本；4 通道归组正常，任一子流断开或 Ch0 心跳超时时其余连接被原子关闭；节点移出 1 s 内踢断全部连接；Bulk 连续传输大 Blob 期间 Ch0 与 Ch2 帧延迟不受拖累。双客户端并发审批仅一生效、另一端收到 Cancel；`index.db` 删库重建后 reconcile 完整恢复索引、FTS 与 `parent` 血缘；父工作区有未提交修改与未跟踪文件时 `session_spawn(Snapshot)`：父工作树 / 索引 / refs 零变化，子会话看到完整 WIP 且 `git diff HEAD~1` 正确，子会话改文件不影响父目录；双主机：A 以 Named repo 跨机 `session_spawn` → `session_send` → `session_wait` → `session_read`，跨机混合环经 Edge-Chasing 返回 `Deadlock{cycle}`，`SpawnBudget` 拦住跨机递归；真实进程：1 健康 + 1 IPC 挂起 worker，5 s 后健康者协调恢复、挂起者持有冻结不双授权、恢复响应后经退避探测回到健康 |
| P7 | mobile-ffi + Android 核心视图 + GPU 终端（字体、IME、降级、surface 围栏） | 中文/Emoji/Nerd Font 混排截图对照；强制 Vulkan 失败自动降级；反复旋转/切后台零崩溃；搜狗/Gboard 混输正确 |
| P8 | Ch3（Sunshine 只放行 Tailnet、Ch0 串流启停与 PIN 配对、只走直连） | Direct 下 60 fps 无黑屏、串流期间 Ch0 不受拖累；中继路径上拒绝开屏，串流中转为中继即停流；Ch0 断开后串流结束 |
| P9 | desktop-tui | collied 重启期间持续刷新 |
| P10 | 切换：删除旧目录，重写 README/PROTOCOL.md、release workflow（acp-worker/collied/collie × Win/Linux、签名 APK） | 全新机器从加入 Tailnet 到锁屏审批成功 |

## 关键复用来源（只移植逻辑，不保留代码）
- `host/src/herdr/core.ts` — hc 帧协议、credit 流控
- `host/src/screen/sunshine.ts` — Sunshine/Apollo REST、PIN 配对
- `host/src/service.ts`、`host/src/update.ts` — 服务安装、签名校验
- `host/src/workspace/git.ts` — worktree 细节
- `app/android/.../Agents.kt` — Live Update、通知 action
- `app/android/.../java/com/limelight/**`、`jni/moonlight-core` — 迁入 `:moonlight-bridge`
- `app/lib/ui/terminals/ghostty_painter.dart` — 盒绘字符、宽字符、Kitty 图像绘制细节
- `app/lib/l10n/app_{en,zh}.arb` — 文案

## 验证（端到端）
1. `cargo test --workspace`（Linux）+ Windows 侧经 pwsh.exe `cargo test`；`xtask check-layers`；`cargo deny check`。
2. `tests/e2e`（全内存）：建会话 → 流式输出（含中途 attach 走 LiveSnapshot）→ 审批竞争 → Cancel → 断线增量重连 → 版本失配断开 → 移出 Tailnet 踢线。
3. `contracts/` 黄金向量：Rust 生成，Kotlin 单测校验 Hello / Reject、帧与终端快照解码。
4. 实机（需要用户配合）：WSL Linux + Windows 两台主机 + 一台 Android（同一 Tailnet）：添加主机 → 双主机进 Inbox → 各起 claude/codex 会话 → 锁屏审批 → 其他设备通知被撤销 → 切网后只拉增量 → 终端缩放/接管/中文 IME/Emoji → 远程桌面在 Direct 下验收、在 DERP 下确认被拒 → 把一台客户端移出 Tailnet 后立即被踢。

## 实现记录

（每个阶段完成后由实现 agent 追加：日期 · 阶段 · 偏离设计之处及原因 · 遗留问题）

### 2026-12-03 · P0（完成）

偏离与补充：
- **ACP 策略变更（用户 2026-12-03 决定）**：改用 `agent-client-protocol` 5.6.1；CanonicalEvent 按 v2 思维定义；优先协商 v2，v1 Agent 经无损升维适配层接入。已改写 §P1 ACP 边界、事实校正表、§6 acp-worker、P5 验收与 e2e 描述。补充的约束：补丁只存在于 worker 进程内，持久化和线上仍是物化 Upsert，以保住 §2 的归约不变量；“无损”由 `AdapterGap` 与金样本判定。P0 未引入该 crate。
- **Android 版本**：AGP 9.5.3（内置 Kotlin）、Gradle 9.9.3、Kotlin 2.5.0、Compose BOM 2026.12.00。该 BOM 要求 compileSdk ≥ 37.1，因此 compileSdk = 37.2、targetSdk = 37、minSdk = 33；所有模块 Kotlin 警告即错误。
- **NDK 锁定**：新增 `.ndk-version`（28.2.13676358），与 `rust-toolchain.toml`、`.zig-version` 同级。`cargo xtask android-build` 只接受 `$ANDROID_HOME/ndk/<该版本>`，缺失即报错，不回退到已安装的其他 NDK。WSL 的 `~/Android/Sdk` 已装 NDK 28.2 与 android-37.2，Android 构建直接在 WSL 进行，不再需要 Windows 镜像。
- **Gradle 不调用 cargo**：`cargo xtask android-build` 用 cargo-ndk 产出 `apps/android/ffi/generated/{jniLibs,kotlin}`（UniFFI 库模式，包名 `dev.wianger.cockpit.ffi`）；`:ffi` 的 `preBuild` 在产物缺失时失败并提示命令。mobile-ffi 目前只导出 `core_version()`，用于在 P0 打通 UniFFI → JNA → Compose 全链路。
- **Android 模块图门禁**：除 Konsist 的 import 规则外，根 `build.gradle.kts` 声明允许的 project 依赖边（`ffi → core → feature-* → app`，`:moonlight-bridge` 仅 `:feature-screen` 可用），越界在配置阶段即失败。Konsist 规则另有一个针对违规样例文件的自测，证明规则确实会报错。
- **check-layers 细则**（文档未写到，按更严格一方实现）：L0 内只允许 `core-reducer → core-schema`；L0/L1 的直接外部依赖按白名单校验，且其 normal/build 传递闭包中不得出现 tokio、mio、socket2、rusqlite、libsqlite3-sys、getrandom、iroh、quinn；testkit 的 normal 依赖只能是 L0/L1，它只能作为 dev-dependency 被引用，自身的 dev-dependency 不受限（e2e 需要 L3）；`agent-client-protocol` 只能出现在 acp-worker，`libghostty-vt`/`libghostty-vt-sys` 只能出现在 term-vt（dev 依赖同样受限）；未登记层级的 workspace crate 直接报错。规则有单元测试，并已实测在 core-schema 加入 core-ports 依赖时失败。
- **libghostty-vt**：采用 `libghostty-vt` 0.2.2（内部用 Zig 从固定的 Ghostty 提交 a887df4 构建静态库，要求 Zig 0.15.2），`term-vt/tests/link.rs` 证明可构建、可链接、宽字符占两列（Linux 与 Windows 均已实测）；P4 之前它只是 dev-dependency，避免未使用依赖告警。本机经代理时 Zig 自带 HTTP 客户端拉依赖会失败（400 / HttpConnectionClosing），做法是用 curl/git 下载后 `zig fetch <本地路径>` 预热 Zig 全局缓存；CI 不受影响。
- **cargo deny**：`multiple-versions = "deny"`，每条例外必须写理由；目前只有 `syn@2`（仅经 uniffi_bindgen 这一构建期工具引入）。许可证白名单含 MPL-2.0（UniFFI）。
- **CI**：旧 `ci.yml` 整体替换为 rust（Linux + Windows：fmt/clippy/test/check-layers，按 `.zig-version` 装 Zig）、deny、android（按 `.ndk-version` 装 NDK → `cargo xtask android-build` → `assembleDebug ktlintCheck test`）。仅由 tag 或手动触发的旧发布 workflow 保留到 P10。
- **临时模块 `:keymint-probe`**：在 AndroidKeyStore 中分别以 TEE 和 StrongBox 生成 Ed25519 与 P-256 密钥，执行签名和验签，并报告 KeyInfo 安全级别，最后给出 VERDICT。结论记入本文档后，在 P1 删除该模块。

- **KeyMint 真机结果（2026-12-03）**：Pixel 10a（Tensor G4，Android 17 / SDK 37，`hardware_keystore` = 500，`strongbox_keystore` = 300）。
  - `ed25519-tee`：密钥级别 TRUSTED_ENVIRONMENT，设备上验签通过；签名另用 Python `cryptography` 离线复验通过。
  - `ed25519-strongbox`：不支持（`Unsupported StrongBox EC: ed25519`）。
  - `p256-tee`：TRUSTED_ENVIRONMENT；`p256-strongbox`：STRONGBOX。
  - 按 §4 规则定为 **Ed25519（TEE）**。代价是放弃 StrongBox（它只支持 P-256），这正是设计规则本身的取舍，不再讨论。
- 探针最初有两个误判，均已修复：Ed25519 私钥的算法名是 OID `1.3.101.112`，导致 KeyInfo 查询失败、被错判为 P-256；两种密钥都只在软件层时也会报 P-256，现在报 `NO_HARDWARE_KEYSTORE`。
- **Windows 工具链锁定**：CI 用 `windows-2022` runner（VS 2022 / MSVC 14.4x，与本机 Build Tools 14.44 一致），不用 `windows-latest`。原因：后者的 VS 18 / MSVC 14.52 STL 要求 Clang ≥ 22，而 Ghostty 锁定的 Zig 0.15.2 自带 Clang 20，simdutf 编译直接失败（STL1000）。等 Ghostty 升级到自带 Clang ≥ 22 的 Zig 后再一并升级。

遗留：
- GitHub CI 已全绿（run 46950774149：rust Linux / rust windows-2022 / deny / android）。`mlugg/setup-zig` 仍基于 Node 20，GitHub 只给出弃用提示，等上游发布新版本后更新 SHA。
- `:keymint-probe` 已在 P1 删除。

### 2026-12-03 · P1（完成）

偏离与补充：
- **证书分两种格式**：§P1 只列了 `DeviceCert`。实际定为 `AdminCert`（magic `CKA1`，188 字节，带 node_key（传输层密钥）与 signing_key（TEE 中的 Ed25519）两把公钥，由 Root 签）和 `DeviceCert`（`CKD1`，173 字节，role 为 Host/Client，由 Admin 的 signing_key 签）。两者都不过期，只由 CRL 撤销。cert ID 全零保留给 Root；label 最长 32 字节，零填充且填充必须规范。
- **CRL 改为只增并集**：原写法 `Crl{version, entries, sigs}`、“取最高版本”需要全局单调版本号，多个 Admin 并发撤销时会互相覆盖。现为 `CKR1` + 条目表，每条 `(cert_id, issuer, revoked_at, sig)` 由签发者单独签名（签名内容 `CKRE‖cert_id‖issuer‖revoked_at`），按 `(cert_id, issuer)` 严格排序，合并即取并集，没有版本号。签名由调用方验证（L0 不做密码学）。
- **Hello 中证书保持不透明**：外层帧只把证书当作长度前缀的字节串（单张 ≤ 1024）。schema_hash 一致后才用 `Hello::chain()` 解析，因此即使对端换了证书格式，版本校验仍然可用（测试 `hello_from_another_schema_still_decodes`）。`decode_partial` 区分“还不够”和“已无效”，用于流式读取。
- **Root 备份**：`CKB1`，133 字节，Argon2id 参数固定为 m=256 MiB、t=3、p=1，解码时只接受这一组参数；XChaCha20-Poly1305 的 AAD 覆盖密文之前的所有字节。
- **黄金向量由测试生成**：`contracts/` 下的文件由 `core-schema/tests/contracts.rs` 用真实密码学从固定输入（`SHA256("cockpit/test-vector/"‖label)`）重建并逐字节比对。`cargo xtask gen-contracts`（即 `COCKPIT_BLESS=1`）是改写它们的唯一途径。已实测：把字段 `as_of_seq` 改名后，schema_hash 与 hello.bin 的金样本测试同时失败。
- **SCHEMA_HASH 细节**：根类型为 `LiveFrame` 与 `TermFrame`。持久事件通过 `LiveBody::Event` 被覆盖，存储格式因此与线格式同源。深度上限 32 用 const panic 实现（compile_fail doctest：33 层失败、32 层通过）；自引用类型在 rustc 求 const 时即报循环错误 E0391（compile_fail doctest）。
- **fence epoch 是状态字段**：用 `StateField::FenceEpoch` 表示，按字段 LWW，归约器据此判定请求是否过期，不再单独设事件。
- **`LiveDelta` 带 `kind`**（Thinking/Text/Code{language}）：块尚不存在且 offset = 0 时，凭它可以新建块；已存在的块 kind 不符时要求快照。
- **PromptQueued 的消耗是视图层规则**：`TurnEnded(t)` 之后，`turn_target ≤ t` 的提示不再出现在队列中，但其条目保留为墓碑，不从状态里删除。若删除，同一提示的旧版本迟到时会重新出现。proptest 在初版实现里抓到了这个问题，已写成回归。
- **终端字段名**：`cols`/`rows`/`lines`，与文档中 `rows: Vec<Row>` 的同名冲突。`TermDiff` 另带 cursor、modes、新增样式与可选 images。样式 ID 一经定义不可改；diff 严格校验（行宽、未知或重定义的样式、光标越界、帧号必须前进），不合法即 `Rejected`，与“基帧不符 → `NeedSnapshot`”区分开。
- **core-ports**：异步方法统一写 `impl Future + Send`（静态分发，无 async-trait）。`Transport` 用 `open(Channel)`/`accept()` 加 `Channel::{Control, Live, Terminal(id), Sync, Blob}`，取代文档中的 `control()/live()/...` 多个方法，优先级在 `Channel` 上注明。另新增 `Duplex`（帧化的双向流）、`SessionMeta`、`WorkerListener`。L1 依赖为 core-schema + thiserror（`PortError`），没有用到 futures。
- **testkit**：只依赖 `futures`，与运行时无关；时间只经 `ManualClock::advance` 推进，随机数用固定种子的 `SeqRng`，`SoftSigner` 用软件 Ed25519 代替 Keystore。`MemEventStore` 与将来的 SQLite 实现遵守同一契约：整批原子写入，`updated_seq` 必须前进，`created_seq` 不可变。`FakeVtEngine` 是只支持纯文本的屏幕，保留 64 帧历史，用于 diff 测试。假 ACP Agent 留到 P5。
- proptest 覆盖 §2 的全部不变量：任意重复、乱序、截断重放后状态收敛；展示顺序只看 `created_seq`；Turn 与队列的偏序格；审批的吸收与过期；实时文本无重影且收敛（含多字节字符）；diff 只作用于自己的基帧。

- **`.gitattributes`**：`contracts/**` 标为 `-text`。Windows 检出时 `schema_hash.txt` 曾被转成 CRLF，导致金样本测试失败；金样本文件必须逐字节一致。

遗留：
- 无。GitHub CI 全绿（run 46958516169：rust Linux / rust windows-2022 / deny / android）。

### 2026-12-03 · P2（完成）

偏离与补充：
- **职责落点**：微批（`WriteBatcher`）、reconcile、GC 都放在 store-sqlite。`WriteBatcher` 是纯逻辑：时间由调用方传入，写库也由调用方执行。同一消息的待写版本只保留最新一份；其他事件（工具调用、审批、turn 结束等）连同积压一起立即写入，保证日志不会把实体顺序打乱。字节阈值按流式增长量计算，不按消息总长。
- **会话库表结构**：三张表，均为 STRICT。
  - `info`：一行，含 schema_hash、session、agent、worktree、created_at。
  - `meta`：一行，含 fence_epoch、next_seq、turn、updated_at。
  - `events`：主键 `key` = postcard(EventKey)，`updated_seq` UNIQUE；另有 `kind` 列便于诊断；WITHOUT ROWID。
  - 文档中的 `approvals` 表取消：审批本身就是事件，单独建表是冗余状态。
  - 版本：`PRAGMA user_version` 只表示表结构版本，另在 `info` 记录完整的 `SCHEMA_HASH`（事件体是 postcard 编码）。任一不符即拒绝打开，并提示 `cockpit reset-store`。
  - `index.db` 是派生数据，版本不符时直接删除重建，再由 reconcile 填充。
- **建库原子化**：新会话先建在私有草稿名下，关闭连接（WAL 随之并入主文件）后用 hard link 发布。hard link 在目标已存在时失败，因此 Linux 和 Windows 上都是排他创建。GC 竞争测试抓到了旧做法的问题：先用 `create_new` 占住最终文件名，再在原地建表。其他进程会看到 user_version = 0 的半成品，误判为“其他版本的库”，导致 GC 中止、启动被拒。
- **并发与持久性**：每个连接由一个专用线程持有，异步端口方法把任务交给它，不依赖任何 async runtime；store 被 drop 时会等线程关库后才返回（Windows 不允许移动或删除已打开的文件）。写事务一律 `BEGIN IMMEDIATE`（deferred 事务中途升级为写锁时可能直接报 BUSY，不会等待）；所有连接 `busy_timeout` 3 s；因为有微批，采用 `synchronous = FULL`。读端按设计用 READWRITE 加 `query_only`。
- **EventStore 契约收紧**（core-ports）：
  - 序号：`0 < created_seq ≤ updated_seq`；`updated_seq` 全库唯一，且必须小于 `meta.next_seq`；同一实体的 `updated_seq` 只能前进，`created_seq` 不可改。
  - meta：任何字段都不得回退；一次写入要么全部成功、要么全部不变。
  - 新增 `SessionOrigin`（建库时写入一次，用于从日志重建索引）和 `SessionMeta.updated_at`。
  - 契约测试 `testkit::contract::{event_store, index_store, blob_store}` 由内存实现与 SQLite/文件实现共同执行。
- **FTS**：FTS5 trigram 分词，中文无需分词，任意 ≥ 3 字符的子串都可检索。查询用 FTS 缩小候选，再用 `LIKE … ESCAPE` 落实统一语义：字面子串、仅 ASCII 大小写不敏感、`%` `_` `"` 按字面处理。1～2 字符的查询退化为扫描 `message_text`。会话文本按“每个文本块一行”拼接。
- **Blob**：
  - 存储：一律 zstd(3) 存储。4 KiB 阈值是调用方决定内联还是转为 blob 的界线，存储层不区分。`get` 要求解压后长度与 `BlobRef.size` 完全相等，不只是不超过。`decode_verified` 供拉取端复用，用于防御解压炸弹并校验 BLAKE3。
  - 端口：`BlobStore` 的 `list`/`remove` 改为单个 `sweep(marked, grace)`，安全性由实现自己保证。
  - 防误删：`blobs/.lock` 跨进程咨询锁（`std::fs::File::lock`）。`put` 在刷新 mtime 或写入期间持共享锁；sweep 删除单个文件前取排他锁，并重新检查文件年龄。另一种做法是先把文件改名到 trash、再检查 mtime，被否决：改名期间被保留的 blob 会短暂读不到。已实测去掉共享锁或去掉复查，竞争测试都会失败。
  - `tmp/` 的残留在排他锁下清理：此时没有进行中的 `put`，残留必然来自崩溃。
- **GC 标记**：`Event::blob_hashes`（core-schema）覆盖 `BlobRef`、消息与排队提示中的图片块、工具调用中的图片。任何一个会话库读取失败都会中止整轮 GC，绝不用不完整的标记执行 sweep；已删除的会话直接跳过。`grace` 覆盖“已 put、尚未写入引用”的窗口，因此 worker 每次引用 blob 前都必须先 `put`，即使它已经存在。
- **验收测试**：
  - `streaming`：10 万 token 混合中文、emoji 与多字节字符，跨 4 个 turn 与 40 条工具调用。结果为每条消息 1 行，展示顺序与生成顺序一致，事务数受时间与字节上界约束。
  - `concurrency`：2 个 worker 写入，同时 cockpitd 反复 reconcile 加 GC，客户端连续开库读取；零错误。把 busy_timeout 改为 0 时，5 次中有 4 次报 BUSY，说明测试能触发竞争。
  - `gc_race`：2 万轮“标记为旧 → 再次 put → 立即读取”，同时 GC 空转 sweep；零误删，且未被再次存储的垃圾确实被删除。
  - 并发测试是同一进程内的多连接，SQLite 在进程内模拟按连接的锁语义，与多进程等价；多进程实测留到 P5（真实 worker 进程）。
- **Windows**：`sync_dir` 合并为一个函数，用 `cfg!(unix)` 区分平台（Windows 无法打开目录来 flush；原先的 Windows 专用桩函数无条件返回 Ok，被 clippy 拒绝）。

遗留：
- 无。GitHub CI 全绿（run 46968810175：rust Linux / rust windows-2022 / deny / android），存储层全部测试在 Windows 上通过。

### 2026-12-03 · P3

偏离与补充：
- **线上类型纳入 SCHEMA_HASH**：`Channel`、`CloseReason`、`EnrollTicket`/`EnrollOffer`/`EnrollReply` 定义在 `core-schema::net`。`core-ports` 改为转出这些类型，不再自带 `Channel`。QUIC 关闭码就是 `CloseReason` 的变体序号，所以改动关闭语义会改变 hash，旧版本对端在握手阶段就会被拒。
- **帧**：每条流第一帧是 postcard 编码的 `Channel`，之后每帧为 `[len u32 BE][payload]`，`MAX_FRAME_LEN` = 8 MiB。发送端拒发超长帧，接收端读到超长长度前缀即判协议错误。内存 `MemDuplex` 执行同一上限。
- **握手（“finish 即裁决”）**：
  - 拨号方开一条双向流，发 Hello，但不 finish。
  - 接受方读取恰好一个 Hello。schema 不符时，回 `Reject`、finish、等待 3 s 让对端读到，再以 `VersionMismatch` 关闭。链校验失败以 `Untrusted` 关闭。校验通过则回自己的 Hello 并 finish。
  - 拨号方读到流尾后校验对方，通过才 finish 自己那一侧，这一 finish 就是它的裁决。接受方以 `read_to_end` 读到 0 字节视为对方接受。
  - 双方在各自裁决之前都不会上报连接。整个握手超时 10 s。
  - 等待对端开流时，每条流头的读取并发进行，各有 10 s 超时，一个沉默的对端不会挡住其他流。
- **吊销语义**（`TrustRing`，`Crl::is_revoked` 改为 `entries_for`，因为谁签的条目才决定它是否生效）：
  - AdminCert 只能被 Root 签发的条目吊销。
  - DeviceCert 可被 Root 或它自己的签发 Admin 吊销，其 Admin 被吊销时也一并失效。
  - 无权 Admin 签的条目保留在 CRL 中（便于 gossip），但永不匹配。
  - 合并是全有或全无：每条签名都要验证，非 Root 签名者的 AdminCert 必须随附或已知。已吊销 Admin 早先签发的吊销条目仍然有效。
- **吊销即时踢线**：节点登记表对连接持弱引用，锁序为 live → ring。`register` 在锁内重新验证信任，所以握手进行中落地的吊销也会被拦下。`merge_crl` 立即以 `Revoked` 关闭受影响的连接。实测 < 1 s，之后的重连被拒。
- **CRL 持久化**：文档写的是“写 index.db”，但 index.db 是派生数据，版本不符时会被删除重建（P2），CRL 不能放在那里。主机 CRL 改为独立的持久存储，具体在 P6 的 cockpitd 中落地。
- **入网协议**（ALPN `cockpit-enroll`，与业务连接分离）：
  - 主机显示 `EnrollTicket`（主机公钥、标签、relay、直连地址、32 字节一次性 token），文本形式为 `cockpit-enroll:` + postcard 字节的小写 hex，供二维码使用。
  - Admin 连接后发送 Hello 和带帧的 `EnrollOffer`（token、Root 公钥、HostCert、CRL、CRL 签名者），然后 finish。
  - 主机用常量时间比较 token，依次校验 Admin 链、HostCert（Host 角色、绑定本机公钥）、CRL。拒绝立即回复；只有成功的入网才消耗 token，同一 listener 上多次尝试并发处理。
  - **`Accepted` 延后到节点就绪**：校验通过后 `EnrollListener::next` 返回 `Enrolled`，但不回复。调用方持久化之后调用 `into_node`，在同一个 endpoint 上（设备只有一个 endpoint，§4）把 ALPN 切到 `cockpit` 并启动节点，然后才回 `Accepted`。所以 Admin 一收到 `Accepted` 就能拨号。真机经 relay 入网时曾出现竞态：手机比主机切 ALPN 更早拨入，被 TLS alert 120 拒绝。若调用方丢弃 `Enrolled`（持久化失败），Admin 看到的是连接错误，绝不是 `Accepted`。
  - 10 分钟有效期由 P6 的 `cockpit enroll` 计时。
- **net-iroh 公共 API 不暴露任何 iroh 类型**。`Network::internet(relays)` 使用私有 relay，n0 公共 relay 兜底，并开启 n0 DNS/pkarr 地址发现。没有 relay 时 `Endpoint::online()` 永不返回，所以改用 `reachable()`：有 relay 时等 relay，否则等出现一个直连地址。
- **iroh 版本**：文档写的是 iroh 1.0，实际采用当前的 1.6（基于 noq）。`set_priority` 按 `Channel::priority()` 设置。
- **未做本地 relay 测试**：在进程内起 relay 需要一个生产代码中跳过 TLS 校验的开关，dev 依赖还会带进大量重复 crate。relay 路径改由真机验证。
- **私有 relay**：`docs/relay.md`，`deploy/iroh-relay/{iroh-relay.toml, iroh-relay.service}`。
  - iroh-relay 版本与 workspace 中的 iroh 一致，强制 relay 协议 v3，metrics 只监听本机，systemd 采用 DynamicUser 并收紧到只保留 `CAP_NET_BIND_SERVICE`。
  - 配置已用真实的 `iroh-relay 1.6.0` 二进制启动验证（自签证书，四个端口全部监听）。
  - 访问控制为 `everyone` 加每客户端限速：relay 只看得到端到端密文，而 allowlist 每次入网都要改 relay 配置。
  - 目前没有 VPS，未实际部署。
- **ipc-local**：
  - 帧格式与网络相同。`finish` 不关闭写半边，而是发送长度头 `0xFFFF_FFFF`（任何帧都不可能有的长度）作为流尾：命名管道没有半关闭，tokio 的 `shutdown` 在管道上是空操作，对端永远读不到流尾（Windows 上契约测试因此挂起）。两个平台用同一套流尾标记，行为一致，Linux CI 也能覆盖它。`finish` 之后 `send` 返回 `Closed`，读到流尾后 `recv` 一直返回 `None`。这两条也加进了共享的 `Duplex` 契约。
  - Linux：
    - 目录必须为 0700 且属于本用户，socket 路径为绝对路径且 ≤ 107 字节。
    - 端点归属靠 `<socket>.lock` 上的排他锁判定。锁文件永不删除。不用“连一下试试”：试探连接会留在真监听者的 backlog 里，被当成一个真实客户端。
    - 两端都用 `SO_PEERCRED` 校验 UID。
  - Windows：
    - 显式 SDDL `D:P(A;;GA;;;OW)`，`reject_remote_clients`，`first_pipe_instance`。
    - 两端都按对端 PID 取用户 SID 比较。
    - 保持 8 个等待中的实例作为 backlog，与 Unix 一样允许客户端先于 accept 连入。
- **unsafe 白名单补充**：
  - `ipc-local` 的 Windows 模块（SDDL、进程令牌、SID，依赖中没有安全封装）。
  - `mobile-ffi` 的 JNI 入口。UniFFI 经 JNA 用 dlopen 加载库，`JNI_OnLoad` 不会执行，所以 Kotlin 端必须显式调用 `AndroidContext.install(context)`，为 iroh 的 DNS 与网卡探测初始化 ndk-context。
  - 两处都是模块级 `#![expect(unsafe_code, reason)]`，每个 unsafe 块都附 SAFETY 说明。
- **cargo-deny**：`[graph] targets` 只列出要交付的四个目标（x86_64 Linux/Windows，aarch64/x86_64 Android），避免 wasm 专用依赖引入的许可证误报。iroh 内部的重复依赖逐条列入 skip 并写明原因。新增许可证 CDLA-Permissive-2.0（webpki-roots 的 Mozilla 根证书数据）。
- **Android 构建**：`cargo xtask android-build` 只拷贝 `libmobile_ffi.so`。cargo-ndk 的 `-o` 会把依赖自带的 cdylib（iroh、iroh-relay，每个 ABI 约 260 MB）一并拷入，曾导致 CI 磁盘耗尽。
- **真机 spike**（`mobile-ffi::spike`，P7 由正式 core 取代）：
  - Admin 签名密钥在 TEE 内生成（Ed25519，AndroidKeyStore），Rust 通过 UniFFI 回调 `KeystoreSigner` 请求签名，并逐次验证返回的签名。
  - Root 每次启动在内存中重新生成，签发完 AdminCert 即丢弃；Root 备份与导入在 P7 实现。
  - 主机端为 `cargo run -p net-iroh --example spike_host [-- --mismatch]`，以 10 Hz 在 Ch1-Live 推送 tick，`RUST_LOG` 控制 iroh 日志（dev 依赖 tracing-subscriber）。手机端上报路径、丢失数与最长停顿，并写入 logcat（tag `CockpitSpike`），便于 adb 自动化。
  - **网络变化**：只监听默认网络不够。开着 VPN 时默认网络一直是 VPN，底层 Wi-Fi 的断开与恢复不会通知。因此另外用 `registerBestMatchingNetworkCallback` 跟踪最佳物理网络（`NetworkRequest` 默认排除 VPN），两个回调都调用 `networkChanged()`。
  - **`path_changes`** 只在路径种类或 `local_scope` 变化时上报；iroh 的路径事件对同一路径会重复触发。

验收（自动化，`cargo test -p net-iroh`，loopback 上的真实 iroh 连接）：
- 冒用证书（链密钥与连接密钥不符）、伪造 Root、错误签发者或签名、链长 3、角色不符、Admin 已吊销：全部被拒。
- 吊销后 1 s 内踢线，重连被拒。Admin 不能吊销非自己签发的证书。CRL 中有一条坏条目则整份拒收。
- 版本失配：双方都得到 `VersionMismatch`，拨号方拿到对端的 build 版本。
- transport 与 worker IPC 契约由内存实现与真实适配器共同执行。

真机验收（Pixel 10a，Android 17，TEE；主机 WSL2；校园 Wi-Fi，WPA2-Enterprise。没有 SIM 卡，Wi-Fi↔5G 改为下列三种切换）：

| 场景 | 结果 |
|---|---|
| 入网（TEE 签发 HostCert） | 签名在 Rust 端验证 10–18 ms；入网到首个 tick 约 170 ms；入网后立即拨号 30 ms 连上 |
| 直连 | LAN，RTT 7–10 ms |
| Wi-Fi 关 8 s 再开 | 同一连接，0 丢失，最长停顿 16 s（8 s 断网 + 企业 Wi-Fi 重新认证），恢复后积压一次送达 |
| VPN（FlClash）停止 | 默认网络切换约 2.5 s 内通知到 iroh；连接迁移到公网 IPv6 直连，0 丢失，约 0.4 s 延迟 |
| 主机 UDP 双向封锁（iptables，VPN 开） | 仅经 relay 入网 2.1 s；relay 连接 RTT 500–700 ms，连续运行 75 分钟，0 丢失 |
| 解除封锁 | 同一连接从 Relay 迁回直连（先公网 IPv6 14 ms，再 LAN 8 ms），0 丢失 |
| 版本失配（`--mismatch`） | 手机显示“主机 spike-host 运行 9.9.9-spike，协议版本不同，请同步升级两端。” |

后续阶段的发现：
- **P7 前台服务**：Android 会冻结后台（cached）应用，进程冻结后连接随之中断。实时会话期间需要前台服务。
- **P7/P8 国内私有 relay**：不开代理时，校园网到 n0 公共 relay 的 TCP 能连上，但 TLS 被切断。只封 UDP 且不开 VPN 时，连接 37 s 后丢失，没有 relay 可兜底。私有 relay 必须部署在国内可达的位置。
- **P8 非对称 UDP**：只封主机出站 UDP 时，主机能收到手机的 Initial，并沿同一路径回复，但回复被丢弃，握手挂起，没有回落到 relay。需要在握手阶段设置直连超时，然后改走 relay。
- 手机时钟比主机快约 2 s，只影响日志对照。


遗留：
- 已列入后续阶段：P7 前台服务与国内私有 relay，P8 非对称 UDP 下的直连超时。GitHub CI 全绿（run 47047316816：rust Linux / rust windows-2022 / deny / android），ipc-local 全部测试在 Windows 上通过。

### 2026-12-03 · P4（完成）

hc 协议依据：对 hc 0.1.23 实测，并对照其源码（`schema/README.md`、`events.rs`、`terminals.rs`、`addr.rs`），不移植旧 `core.ts`。

偏离与补充：
- **端口重塑**（`core-ports`）：
  - `TermAttachment` 只表达观看与输入：`next()` 依次给出 `Resized{cols,rows}`（第一个事件必为它）与 `Output(bytes)`，`None` 表示终端结束；`input` 从不改变尺寸；`resize` 是唯一改尺寸的入口。尺寸从 `TerminalRuntime` 挪到了附着上。
  - 退出信息为 `TermExit{code, signal, reason}`；`TermState` 为 `Live | Finished(TermExit)`；`wait` 返回 `Exited(TermExit) | Status(String)`。
  - 补齐 `send`、`keys`、`read(history)`、`label`（空值即删除）、`get`、`remove` 与 `events()`。事件流为 `TermEvent::{Reset(全部), Upsert(整条记录), Removed}`：hc 的增量事实在适配器内合并成整条记录，上层不需要知道 hc 的事件类型。
  - `VtEngine` 不再有 `take_replies`：终端查询由 hc 应答，引擎只读不写。`diff_since` 改为 `frame_since(sent) -> Option<TermFrame>`：没有新内容为 `None`，能补差则给 `Diff`，否则给 `Snapshot`。
- **term-herdr**：
  - 每个 `HerdrRuntime` 一条 `hc connect`（由它负责找到或启动 core）。握手要求 generation 1、framed、特性 `attach`/`events`/`resize_notifications`，缺一即拒绝并提示升级 herdr。
  - 读循环在把开流调用的回复交给调用方之前先登记通道，流的第一帧不会丢；调用方已超时的开流回复会被立即 CLOSE。
  - **一个附着 = 两条 hc 流**。观察流（`observe` + `resize_notifications`）喂给引擎：实测非观察者在别的 viewer 抢走尺寸时收不到任何通知，它的输出无法解释；观察者则先收到 RESIZE，再收到新尺寸下的完整重绘。键入流在第一次输入或改尺寸时才打开，按当前尺寸附着（hc 让最后键入的 viewer 决定尺寸），收到观察流的 RESIZE 时同步过去；它的输出由读循环直接回 credit 并丢弃。
  - credit 在帧交给调用方时才归还，读得慢的调用方让 hc 放慢，落后超过 4 MiB 时由 hc 丢弃积压并重绘。
  - 普通调用 20 s 无应答即视为连接失效，杀掉后下一次调用重建连接；`send`/`keys`/`wait` 由 hc 主动挂起，给 90 s。`wait` 每轮 60 s，`ended=false`（超时打卡或有人给等待方发消息）就继续等。
  - 错误映射：`not_found`、`machine_unknown` → `NotFound`；`unavailable`（终端丢失、等待新 shell）→ `Io`；其余（`finished`、`live`、`blocked` 等）→ `Refused`。
  - **地址**：hc 的终端号是从 1 开始的双射计数，首位 1–9，其后用 30 个不含元音的符号（`t19` 之后是 `t1b`，`t20` 是第 40 个）。`TermId` 即这个计数，编解码照搬 hc 并用 hc 自己的对照表测试。`TermId(0)` 不发往 hc 直接 `NotFound`：`t0` 在 hc 中是合法的终端名。其他机器上的终端（`box/t7`）不属于本机 Cockpit，一律滤掉。
  - 事件：按 `seq` 丢弃重复；`missed` 带来新快照，转成 `Reset`；`created`/`restarted` 整条替换；`finished`、`status`、`title`、`labels`、`size` 合并后发 `Upsert`；`lost`、`keep`、`turn`、`foreground`、文档事件与 `heartbeat` 不关心。事件行以换行结尾，可能跨帧。
  - `run` 固定带 `no_parent` 与 `no_notify`：Cockpit 的终端不随某个父进程结束，hc 也不往父 agent 里打字。
  - `HcCommand::isolated(program, session, root)` 让 core 的状态、socket 与配置都落在 `root` 下（HOME 与 `XDG_*`），这也是 hc 自己的测试做法，在 Windows 上同样生效。测试据此每个用例起一个私有 core，结束时 `server stop`，不会碰到用户自己的 session。
- **term-vt**（`GhosttyEngine`）：
  - 每行记 `changed_at` 帧号，另记一个 `cut_at`。resize 与样式表重编号都是“切口”。`frame_since(sent)` 在 `cut_at ≤ sent < frame_no` 时给出自 `sent` 以来所有变过的行，否则给快照。内存恒定，补差没有回溯深度上限（P1 的 `FakeVtEngine` 保留 64 帧历史，现已改成同一模型）。
  - 样式表：ID 0 为默认样式，新样式按出现顺序编号；超过 4096 个时整表重编号并切口，长期运行的终端样式表不会无限增长。
  - **diff 的样式**：携带变更行用到的全部样式，而不是文档写的“自 base 以来新增的样式”。后者要求接收方的样式表与发送方完全同步，重编号或丢帧后就会出错。`TermDiff.styles` 的注释已改为这一含义。
  - **字素簇**：hc 默认开启 mode 2027（字素簇宽度），RIS 后仍保持，只有显式 `?2027l` 才关闭；libghostty 默认关闭，RIS 也会把它复位。引擎在创建时以及每次 RIS 之后开启 2027（RIS 被拆在两次 feed 之间也能识别），宽度与 hc 的权威屏幕一致。
  - **终端画像**：单元格像素与字素簇模式由运行时端口给出（`TerminalRuntime::profile() -> TermProfile{cell_px, grapheme_clusters}`），term-vt 不含任何 hc 常量；hc 的画像是 `term_herdr::PROFILE`（10×20，2027 开）。
  - 行布局：宽字符只有紧跟 spacer tail 时才算宽，孤立的半个字符与 spacer 一律变成同样式的窄空格，每行宽度严格等于列数（备用屏幕不重排，缩窄会切掉边缘的宽字符，再放宽时会留下半个）。
  - 暂不承载：调色板改写、超链接、回滚区（`max_scrollback` 0，历史由 hc 的 `read` 提供）、图片（kitty 存储保持关闭，P7 与手机渲染一起做）。
- **testkit** 新增 `contract::terminal_runtime` 与 `contract::vt_engine`，内存假实现与真实适配器跑同一份契约；`FakeTerminalRuntime` 重写以符合新端口。

验收：
- **黄金向量**（`term-vt/tests/golden/*.txt`，`COCKPIT_BLESS=1` 重新生成，人工审阅；与 `contracts/` 一样在 `.gitattributes` 中标为 `-text`，Windows 检出不转换行尾）：纯文本、SGR、宽字符与字素簇、2027 切换（含跨 feed 的 RIS）、滚动区与擦除、模式与光标、resize 重排、备用屏幕切掉宽字符、hc 真实首帧。每步记录帧类型、postcard 线上字节与渲染后的屏幕，并断言接收方屏幕与引擎快照一致。
- **积压丢帧**（`term-vt/tests/backlog.rs`，proptest）：随机字节流（文本、CJK、emoji 簇、控制序列、SGR、滚动区、插删行列、模式、RIS、随机字节）在随机位置切开，穿插 resize、断线与重启；发送方随机跳过帧，只按 `frame_since(上次已发送)` 发送，接收方经 `core-reducer` 应用后逐格与引擎屏幕比较。默认 300 例；`PROPTEST_CASES=100000`（release）全部通过，用时 62 s。另有一例 6000 个真彩色单元，触发样式表重编号与切口。
- **真实 hc**（`term-herdr/tests/hc.rs`，私有 core）：运行时契约；3 MB 输出越过首个 256 KiB credit 窗口；事件合并成整条记录（标题、标签、尺寸）；core 停止后附着与事件流结束、下一次调用重建连接；第 20 个以上的终端编号往返。
- **端到端**（`testkit/tests/herdr_vt.rs`）：hc 观察流 → `GhosttyEngine`，引擎屏幕必须与 hc `terminal.read` 的结尾逐行一致；覆盖首帧、输入回显、本附着缩小、另一个 viewer 抢走尺寸。另一例让 viewer 在约 7 MB 输出期间完全不读：实际只收到不到 5 MiB（hc 丢弃积压并重绘），最终屏幕仍与 hc 一致。`terminal.read` 不是网格本身：它省略底部空行，再从历史补满一屏，所以比较的是“引擎屏幕为 hc 读数的结尾”。
- CI 安装固定版本 hc 0.1.23（releases.herdr.dev，sha256 校验），以 `COCKPIT_HC` 提供给测试；Linux 与 Windows 都跑真实 hc。本地 Windows（hc 0.1.23）上 term-herdr 全部测试通过。

P3 修正（P4 的 Windows CI 暴露）：主机丢弃 `Enrolled`（持久化失败）时，被丢弃的 QUIC 发送流会正常 finish，Admin 可能先读到一个干净的空流尾（报 “truncated frame”），而不是连接错误。现在未回复的 `Enrolled` 在 drop 时 reset 回复流并关闭连接，Admin 只会看到连接错误。该测试在本地 Windows 上连跑 20 次通过。

验收结论：GitHub CI 全绿（run 47066821454：rust Linux / rust windows-2022 / deny / android）。两个平台都对真实 hc 0.1.23 跑过运行时契约与端到端测试，包括 viewer 落后后的重绘收敛。


### 2026-12-03 · P5

ACP 依据：`agent-client-protocol` 5.6.1（schema 1.22.0），特性 `unstable_protocol_v2`、`unstable_agent_skills`、`unstable_end_turn_token_usage`、`unstable_speed_config_category`、`unstable_session_cursors`。四个真实 Agent 均实测，不移植旧 host 代码。

偏离与补充：
- **schema 修订**（`core-schema`，SCHEMA_HASH 与 WORKER_HASH 已重新生成）：
  - 计划按 `PlanId` 成实体，正文为 `Items | Markdown | Removed`（墓碑）。
  - `BlockContent` 为 Thinking、Text、Image、Audio、ResourceLink、Resource、Skill；没有任何来源产生的 Code 已删除。
  - `ToolCall` 增加 name；`ToolKind`、`ToolStatus`、`ApprovalKind` 都有 `Other`/`Unknown` 兜底；`ToolContent` = Content | Diff{changes, patch} | Terminal | Session。
  - 新实体 `TerminalUpsert`（Agent 自带的终端，输出尾部有上限）、`CompactionUpsert`、`Notice`（Agent 的通知与 `AdapterGap{raw}`）。
  - `StateField` = Title、Activity、Usage、Context、Commands、ConfigOptions、Agent{name, title, version, protocol}、FenceEpoch。模式与模型都归入 ConfigOptions，v1 的 modes 升维成其中一项。
  - `TurnEnded.stop` 是 `Option`：Agent 没说为什么结束时为 `None`。`ApprovalResolved.by_device` 是 `Option`：Agent 撤回问题或 turn 先结束时没有设备作答。
- **turn 与 prompt**：
  - TurnId 由 worker 分配，v2 也一样，因为 v2 线上没有 turn ID。v2 的 turn 边界只看 `state_update` 的 Running → Idle。
  - `PromptQueued{turn_target}`：Running 期间的 prompt 进队列，下一个 turn 一次性带上全部排队的 prompt。重发同一 `PromptId` 得到同样的回复。worker 重启后队列按入队顺序（`created_seq`）恢复。
  - Agent 掉线时，正在取消的 turn 以 `Cancelled` 结束，其余运行中的 turn 以 `Error(原因)` 结束。
  - v1 的 `session/prompt` 返回值、v2 的 `set_config` 回复与 prompt 失败都进入与通知同一条有序通道，线上顺序即折叠顺序。
- **v1 升维细节**：
  - SDK 回退到 v1 时会另开一条 Agent 连接（我们的 v1 initialize 参数与 v2 不同），所以假 Agent 在 v1 下看到的报价是 `[1, 2]`。
  - v1 的 Diff 只有新旧全文，升维时算出 git patch；缺消息 ID 的 v1 Agent 由适配层补发。
  - `session/load` 期间 Agent 回放的历史一律丢弃：worker 已经有这些历史。
  - Steering 默认“取消并合并”（`--v1-steering merge`），可选 `queue`。Draining 超时（5 s）只以替换 Agent 结束，不伪造 Idle。
- **进程脱离**：
  - Job Object 只用于绑定生命周期（`KILL_ON_JOB_CLOSE | DIE_ON_UNHANDLED_EXCEPTION`），worker 一死，Agent 随之终止。
  - Linux 用 `setsid` 脱离（不用 `systemd-run`，不依赖用户 systemd 会话）。Agent 在 stdin 读到 EOF 时退出，即随 worker 一同结束。
  - v1 的 `terminal` 能力暂不声明：worker 尚未接入 TerminalRuntime（P6 随 cockpitd 一起接），按“只声明真正实现的能力”处理。四个实测 Agent 都自带 shell，不受影响。
- **unsafe 白名单补充**：`acp-worker` 的 Windows detach 模块（Job Object，依赖中没有安全封装），模块级 `#![expect(unsafe_code, reason)]` 并逐块写 SAFETY。
- **存活发现**（`ipc-local::presence`）：
  - Windows 文件锁是强制锁，被锁住的文件别人读不了，所以 endpoint 不写在锁文件里，而写在旁边的 `<session>.worker`（postcard `WorkerRecord`，先写 `.partial` 再改名）。
  - `claim` 只拿锁，并删掉死去前任留下的记录；`publish` 在 worker 开始监听之后才写记录。这样，找到记录的人一定连得上。有锁无记录 = `Starting`。
  - 锁文件永不删除。扫描能拿到锁 = worker 已死：在锁内清理记录，报告 `Dead`。`claim` 最多等 1 s，让正在清理的扫描先放手。
  - 会话库由 worker 自己创建（首次 `run` 时），cockpitd 不碰。
- **WorkerIpc**：流必须能拆成独立的发送端与接收端（`SplitDuplex` → `FrameSink`/`FrameSource`）：`recv` 不是取消安全的，不能和发送放进同一个 select。回复可以乱序，按 `id` 对应。
- **Coordination**：
  - MCP 工具为 `claim`、`release`、`wait{resource | topic}`、`notify`。`wait{topic}` 映射为新增的 `CoordRequest::Listen`，由下一条 `notify` 以 `CoordOutcome::Message{from, message}` 唤醒。
  - cockpitd 的仲裁表只在内存里。worker 在新仲裁者订阅后发 `FromWorker::Holding{resources}` 报告自己持有的资源。首次扫描时存活的 worker 全部报到之前，所有请求都回 `Unavailable`（可重试），避免把别人持有的资源再发出去。
  - 成环的 wait 立即回 `Deadlock{cycle}`；worker 断开即释放其持有、撤销其等待，并把资源交给下一个等待者。
- **ACP 中会话以外的消息**：
  - `auth/status_update`：`unauthenticated` 转成一条“需要登录”的 Notice，其余状态不影响会话。账户信息（邮箱、组织）绝不写入会话日志。
  - `_` 开头的扩展通知按 ACP 扩展性规则忽略。
  - `cursor_update`（v1 与 v2）：只是供 fork、rewind 等方法使用的位置，Cockpit 不调用这些方法，因此显式忽略。
- **测试设施**：
  - testkit 假 Agent 同时讲 v1 与 v2，脚本步骤包括思考、说话、工具、编辑、审批、计划、标题、用量、等待取消、挂起，以及调用 Coordination MCP。`fake-acp-agent` 是它的进程版。
  - `cargo xtask e2e` 构建 `acp-worker`、`cockpitd`、`fake-acp-agent`，再运行需要真实进程的测试（CI 的 Linux 与 Windows 都跑）。`cargo xtask e2e --agent` 配合 `COCKPIT_AGENT`（可加 `COCKPIT_AGENT_MODE`、`COCKPIT_AGENT_ASKS=no`）驱动真实 Agent。

验收：
- **等价**（`acp-worker/tests/equivalence.rs`）：同一脚本分别以 v2 与 v1 跑完，物化状态逐字段相等（Agent 字段的协议版本除外），零 `AdapterGap`。连跑 30 次稳定。
- **崩溃 → Stale**（`acp-worker/tests/runtime.rs`，v1 与 v2 各一例）：worker 在审批悬而未决时崩溃；新 worker 接管会话，fence 前移，旧决议返回 `Stale`，悬着的 turn 以 `Error` 结束，Agent 被要求恢复原会话。另有 v2 原生 steering、v1 取消并合并、v1 Agent 不排空被替换三例。
- **真实进程**（`testkit/tests/workers.rs`，经 `cargo xtask e2e`）：
  - 两个 worker（v2、v1）在 cockpitd 下运行。A 的 Agent 通过 MCP → worker → cockpitd 拿到资源；B 停在一个审批上。
  - SIGKILL / `TerminateProcess` 同时结束 cockpitd 与 B。A 继续工作，此时协调回“不可用”。
  - cockpitd 重启：报告 A 存活、B 已死并清理；新的 C 去 claim 时得知资源仍归 A，说明持有关系在重启后从 worker 重新学到了。
  - B 的会话由新 worker 恢复，向死去的 worker 要的决议返回 `Stale`。
- **真实 Agent**（`testkit/tests/agents.rs`，2026-12-03 本机）：

  | Agent | 版本 | 协商 | 完整 turn | 审批 | steering |
  |---|---|---|---|---|---|
  | claude-agent-acp | 0.113.0 | v2 | 通过 | 通过（模式 `default`；默认的 `auto` 不询问） | 原生：`SteerAccepted`，并入运行中的 turn |
  | codex-acp | 2.12.1 | v2 | 通过 | 通过（模式 `read-only`；其余模式不询问写入） | 原生：`SteerAccepted` |
  | pi-acp | 0.0.35 | v1 | 通过 | 不适用：pi-acp 从不发 `session/request_permission` | 模拟：`SteerQueued`，turn 2 `Cancelled`，合并后的 turn 3 完成 |
  | dsh acp（deepseek-harness-acp） | 0.0.1 | v1 | 本机缺 DeepSeek 凭据，Agent 自己报错（`dsh headless` 同样失败）；worker 以 `TurnEnded(Error(原因))` 如实呈现 | 待配置凭据后补测 | 同左 |

  三个能跑的 Agent 均零 `AdapterGap`。

P5 修正（Windows CI 暴露）：worktree 测试的仓库显式设 `core.autocrlf=false`。Windows runner 全局开启了它，checkout 会转换行尾；行尾属于用户的选择，与该测试无关。

验收结论：GitHub CI 全绿（run 47087720353：rust Linux / rust windows-2022 / deny / android）。`cargo xtask e2e` 在两个平台都跑了真实进程：Linux 以 SIGKILL、Windows 以 `TerminateProcess` 结束 cockpitd 与一个 worker，重启后重连存活 worker、清理已死 worker。真实 Agent 中 claude、codex、pi 通过；dsh 待 DeepSeek 凭据后补测（不阻塞后续阶段）。

### 2026-12-03 · 修订版 5、6（用户）

用户在 P6 开始前给出的设计修订（修订版 6 取代当天早些时候的修订版 5），已写入正文：
- “安全边界”：完全信任 Agent Harness（见下方“边界收口”）。
- §P1：派生库删库重建，`host_trust.db`。
- §3：`SessionOrigin` 的 `parent: SessionRef`、`workspace`、`budget`；`index.db` 只放派生缓存；`host_trust.db`（含 `PeerDirectory`）。
- §4：Host ↔ Host 与 `PeerDirectory`；直连超时回落 Relay；Admin 吊销级联是有意识的边界。
- §6：v1 `terminal` 直连 term-herdr；会话协作原语（本机与跨机）、`Worktree` / `Snapshot`、`SpawnBudget`；无中心死锁检测（本机联合判环 + 跨机 Edge-Chasing）；持有持久化与重启屏障；`PUSH_SCHEMA_HASH`、`TokenInvalidated`、`ttl_secs`。
- §7：主机配置 `cockpit.toml`、Host ↔ Host。§8：路径 2/3 关闭 Sunshine 内层加密。阶段表 P6。

用户当场裁决：
- `ReadOnlyParent` 改为 `Snapshot`：共享父目录的子会话会与父互踩文件；Snapshot 给子会话自己的时间点副本。
- 重启屏障超时：不杀 worker，不静默重复授予，也不永久排除。`coord_claims` 是存活 worker 所报持有的缓存，因此 `index.db` 仍是可删库重建的派生库。
- 跨机 `Worktree` 的仓库：目标主机登记的别名（`HostCard` 只广播别名），否则目标主机上的绝对路径。`base` 缺省为目标仓库 `HEAD`，显式给出却解析不了即失败，不 fetch，不传仓库。

修订未写明、按“更严格、更简单”补定的：
- 不阻塞的 `claim` 在持有者经等待链已在等调用方时返回 `Deadlock{cycle}` 而非 `Busy`，否则“A 持 R1 等 B，B claim R1”的混合环无从检测；跨机时同样经探针判定。
- Edge-Chasing 探针带回答（`Cycle(path)` 或无环），最大 16 跳、每跳 2 s；超跳或超时按无环处理，宁可漏报不误报。
- `session_*` 只能作用于调用方自己的协作树（以 `SpawnBudget.root` 判定）。
- 配额：`SpawnBudget` 3 层；每台主机上同一根同时存活的会话最多 8 个（跨机的全局计数需要分布式计数，不做）；超限拒绝而不排队。
- `session_wait`：`until` = `Turn(t) | Idle`；目标 worker 死去返回 `Lost`。
- `session_cancel` 取消运行中的 turn 并清空队列，不结束会话。
- `session_send` 缺省不 steer。
- `final_reply` 取最后一个已结束 turn 中 Agent 最后一条消息。
- 主机配置合为一个严格解析的 `<root>/cockpit.toml`（Agent 登记、只读模式名、仓库别名）。
- 用户在现有目录建的根会话，`workspace.mode = Direct`。
- 快照目录的自动清理只针对 `Snapshot`；`Worktree` 目录从不自动删除。
- `ttl_secs` 的用法：手机以单调时钟的“收到时刻 + ttl_secs”为本地截止，主机仍是过期的权威。
- `session_read(diff)` 以 `workspace.base` 为基准，用临时索引计算，不碰目标的索引。

### 2026-12-03 · 边界收口（用户）

Cockpit 定位为多主机算力驾驶舱与移动端调度壳，完全信任 Agent Harness 自身的安全防护，执行安全由它负责。正文新增“安全边界”一节，删去全文中限制 Agent 的表述。代码随之收口：
- acp-worker 的 v1 `fs` 回调去掉 realpath 校验与“必须在 worktree 内、拒绝符号链接”的限制及其拒绝测试；绝对路径原样使用，相对路径按会话 cwd 解析。
- worktree 检出还原为标准 `git worktree add -b`（`.jj` 下为标准 `jj workspace add`）：不再清空 `core.hooksPath`、不覆盖 filter driver、不设 `GIT_LFS_SKIP_SMUDGE`、不分步 `--no-checkout`，依赖 LFS 或正常钩子与过滤器的仓库不再被误伤。测试改为验证标准检出：新分支、基准提交、主检出不受影响。
- `Snapshot`：目的限定为时间点一致性与工作区并发隔离；保留无侵入捕获（临时 `GIT_INDEX_FILE` + `write-tree` + `commit-tree -p HEAD`，不碰父工作树、索引与 refs，禁用 `git stash`），检出改为标准 `git worktree add --detach`。Cockpit 不再拦它的 `fs.writeTextFile`，只在 Agent 支持时透传只读或审查模式；不得合并或提交回分支，以及自动清理的规则保留。
- 留下的 `setsid` / Job Object 只做进程树生命周期清理；`SO_PEERCRED` / SDDL、Trust Ring 与 E2EE 推送只保护 Cockpit 自身控制面与链路；`SpawnBudget` 只是防死循环的工程保险丝。

### 2026-12-03 · P6 第一步：本机协作

本机的会话协作、持有持久化与重启屏障已实现并有端到端测试（`cargo xtask e2e`：真实 cockpitd、acp-worker 与假 Agent 进程）。跨机部分（Host ↔ Host、探针、`PeerDirectory`）在后续步骤。

实现：
- 新 L2 crate `vcs`（git 与 jj 的工作区、快照、diff），cockpitd 与 acp-worker 共用，两者之间不产生依赖边；acp-worker 自己的 worktree 模块与子命令删除。CI 安装固定版本、校验 SHA-256 的 jj 0.47.1，jj 路径与 git 路径同样有测试。
- `core-schema::collab`：`SessionRef`（文本形式 `<host hex>:<session hex>`，Agent 用它称呼会话）、`SpawnBudget`、`WorkspaceMode`、六个原语的请求与结果。`CoordRequest` 拆为 `Resource(ResourceRequest)` 与 `Session(SessionRequest)`，资源归仲裁者、会话归守护进程，两条路在类型上分开。`Deadlock.cycle` 改为 `Vec<SessionRef>`，为跨机环预留。
- `SessionOrigin` 增加 `workspace`、`parent`、`budget`，分库 `info` 表与 `index.db` 的 `sessions` 表用同一组列存放（`store-sqlite::lineage`），reconcile 由分库恢复血缘。分库布局版本 3，索引版本 2。`index.db` 新增 `coord_claims`。
- `host_trust.db` 先落地主机身份：Ed25519 私钥（主机的设备与 iroh 节点身份）。正文只说 `host_trust.db` 存 HostCert 等，没写主机私钥放哪；放在这里，因为它同样是不可重建的权威数据。Unix 上文件权限 0600；Windows 上继承用户配置目录的 ACL（只对本用户开放）。版本不符即报错，绝不重建。
- worker 新增 `Status`（会话现状）与 `Abort`（取消运行中的 turn 并清空队列；队列中的提示记为 `PromptDropped`，重启后不会复活。初版改为把队列等待的 turn 号记为 `Cancelled` 结束，2026-12-11 打磨时废除，见下）请求。`WORKER_HASH` 改为 `static`：协议变大后，常量求值在每个使用方 crate 都触发 rustc 的 `long_running_const_eval`，`static` 只在 core-schema 内求值一次。
- cockpitd 重写为 `daemon`：扫描与连接、仲裁、屏障、会话原语都在一个事件循环里，耗时工作（建工作区、查状态、读日志、算 diff）放到任务里，结果回到循环。

正文未写明、按“更严格、更简单”补定的：
- 工作区位置：`<root>/workspaces/worktrees/<session>` 与 `<root>/workspaces/snapshots/<session>`；分支名（jj 为工作区名）`cockpit-<session>`。`Direct` 子会话就在父会话的目录里工作，`base` 记派生时父目录的 `HEAD`（不是仓库则为空，`diff` 不可用）。
- `repo`、`base` 只能配 `Worktree`；给 `Direct` 或 `Snapshot` 即拒绝。
- 只读模式：`session_spawn` 显式给的 `mode` 是要求，Agent 没有模式即失败；`Snapshot` 用配置的 `read_only_mode` 只是提示，Agent 没有模式时跳过。
- `session_wait` 缺省 `wake_on_blocked = false`，`session_spawn` 缺省 `Worktree`，与正文一致；`Turn(None)` 指调用方最近一次投递所得的 turn，从未投递则拒绝。`Idle` 而目标从未结束过 turn 时，返回 `Ended{turn: 0, stop: None}`。
- `final_reply`：最后一个已结束 turn 中、在该 turn 开始与结束之间首次出现的最后一条 Agent 消息，取其文本块，以换行连接。`events{last}` 默认 20，上限 200，每个实体一行摘要。
- `session_send` 投递的 prompt 在目标会话里与用户 prompt 无异。
- 配额把正在启动的子会话也计入“同时存活”。
- worker 的任何一次（重新）连接，握手与持有上报合计 5 s 内完成，否则按 Unresponsive 处理，与屏障同一个超时。已健康的 worker 断开连接时，它的持有同样冻结，并立即重连；只有扫描发现锁已释放（`Dead`）才删除，与“只在 release 或 Dead 时删除”一致。Unresponsive 的探测间隔从 1 s 起翻倍，最长 60 s。
- `index.db` 在本次启动时新建（被删或版本不符）而又有 worker 无响应时，发诊断告警：它的持有未知，按不持有处理。
- 派生的 worker 由 cockpitd 启动后自行脱离；cockpitd 只回收这个子进程（`wait`），不持有其生命周期。它的 stderr 写到 `<root>/logs/workers/<session>.log`；启动 30 s 内没连上，或进程先退出，`session_spawn` 回答失败并指向这个日志。
- 测试中让 worker “挂死”：Linux 用 `SIGSTOP` / `SIGCONT`，Windows 逐个挂起 / 恢复它的线程。真实 worker 的锁与连接都还在，只是不再应答，两平台跑同一个测试。

### 2026-12-03 · P6：索引重建与 v1 `terminal`

- 验收“删 `index.db` 重建”：新测试删去 `index.db`（含 `-wal`、`-shm`）后重开，`was_recreated()` 为真；reconcile 从各分库恢复全部会话的 `workspace`、`parent`、`budget`；`coord_claims` 为空，等存活 worker 重新上报；`host_trust.db` 的字节不变，主机私钥原样读回。
- v1 `terminal` 能力由 acp-worker 直接交给 term-herdr，不经 cockpitd：`acp-worker run --hc <program>` 时才向 v1 Agent 声明 `terminal: true`，没有这个参数则不声明。cockpitd 启动的 worker 总带 `--hc`，取自 `cockpit.toml` 的 `[terminal] hc`，缺省为 `PATH` 上的 `hc`，连的是用户自己的 herdr 会话，所以 Agent 的终端和用户的终端出现在同一处。

正文未写明、按“更严格、更简单”补定的：
- Agent 只能操作自己创建的终端；别的 ID 与从未发给它的 ID 一样回答“未知终端”（`invalid_params`）。worker 重启后之前的 ID 也不再认得，终端本身仍留在 herdr 里，用户可见可收。
- 终端带标签 `cockpit.session`、`cockpit.agent`；大小 200×50，宽到命令输出很少折行。
- `terminal/output` 读屏幕连同 10 000 行历史的文本；`outputByteLimit` 在 worker 端从前截断，截在字符边界上。
- `terminal/wait_for_exit` 只在程序退出时返回，状态变化（idle 等）不算。`terminal/release` 先杀掉仍在运行的程序、等它退出，再让 herdr 忘掉这个终端。
- 退出码：Windows 的退出码是无符号的（含 NTSTATUS），按位原样转成 ACP 的 `u32`；常见信号报名字（`SIGKILL` 等），其余报编号。
- `cwd` 相对路径按会话 cwd 解析，与 `fs` 一致；不加任何限制。

### 2026-12-03 · libghostty-vt 越界修复

CI 上 term-vt 的 `backlog` proptest 偶发 SIGABRT：Ghostty（固定提交 a887df4）在交替屏幕变窄时不重排，切开的宽字符把头部留在新的最后一列；随后该行的 CSI `@`（ICH）清理“右边界的宽字符及其尾部”时越过行尾一格。Debug 构建是断言失败，主机的 Release 构建（ReleaseFast）则是越界写，主机上任何程序都能触发。上游已在 e6db5b633（2026-10-04）修复，但之后的上游要求 Zig 0.16 以上，`libghostty-vt` 也没有新版本。

处理：`vendor/libghostty-vt-sys` 原样携带 0.2.2，构建脚本只多一步：克隆固定提交后按名称顺序 `git apply` `patches/` 里的补丁（当前只有 e6db5b633 的回移植）。克隆强制 LF，补丁文件标为 `-text`，Windows 上照样逐字节应用；源码戳记包含提交与全部补丁，补丁一变即重新获取。根 `Cargo.toml` 以 `[patch.crates-io]` 指向它，`vendor/*` 不是 workspace 成员，不受本仓库的 lint 管辖。`term-vt/tests/resize.rs` 固定复现路径：4 列交替屏幕写入 `ab中`，缩到 3 列后宽字符整体清除，ICH 在行内右移。上游发布含此修复且仍支持 Zig 0.15 的版本时，删掉 vendor 与 patch 条目。

### 2026-12-03 · P6：Ch0 控制面、审批扇出与推送密封

- `host_trust.db`（布局版本 2）补齐：`ring`（Root 公钥、本机 `DeviceCert`、签发它的 `AdminCert`，入网时写一次，主机只入网一次，换环需要新身份）、`admins`（已知 `AdminCert`）、`crl`（合并后的 CRL；冻结格式的 CRL 没有版本号，是只增不减的集合，合并由 `TrustRing` 做，库里存结果）、`peers`（每台主机最新的 `HostCard`，只有更新的 `updated_at` 才替换）、`push`（推送注册）。`TokenInvalidated` 按“设备 + 该 token”删除，设备期间换了新 token 的注册保留。
- `core-schema::control`：Ch0 帧 `Control{Request{id, body} | Reply{id, body} | Notice}`，进入 `WIRE_ROOTS`，所以 `SCHEMA_HASH` 与 Hello 契约已刷新。`SCHEMA_HASH` 与 `WORKER_HASH` 一样改为 `static`（编译期哈希在每个使用方 crate 触发 `long_running_const_eval`）。推送明文 `PushMessage{Approval{approval, ttl_secs} | Cancel{host, request_id}}` 同属 `SCHEMA_HASH`：它是主机与手机之间的格式，`PUSH_SCHEMA_HASH` 只覆盖主机与 push-relay 之间的线。
- 新 L2 crate `push-seal`：RFC 9180 HPKE base 模式（X25519 / HKDF-SHA256 / ChaCha20Poly1305，单次），基于工作区已锁定的 curve25519-dalek 5、sha2 0.11、chacha20poly1305 0.11 自行实现，HMAC 也在其中：现成的 `hpke` 与 `hkdf` crate 会引入第二代摘要与曲线库，违反 `multiple-versions = "deny"`。以 RFC 9180 A.2.1 的密钥派生、密钥日程与首条密文以及 RFC 4231 的 HMAC 向量验证，并拒绝全零 DH 输出。推送密文 = 封装公钥 32 字节 ‖ 密文，`info = "cockpit-push-v1"`，`kid` 作为附加数据。cockpitd 封装，mobile-ffi（P7）解封。`deny.toml` 为 iroh 的 aes-gcm 0.10 留下的上一代 `aead` / `universal-hash` 加了与既有条目同类的跳过项。
- `PushSink` 端口：`SealedPush` 带 FCM token（relay 无状态，不认识设备），`send` 返回 `PushOutcome{Delivered | TokenInvalidated}`。
- `Transport::Stream` 要求 `SplitDuplex`，`IrohStream` 补上拆分：Ch0 要一边等帧一边发帧。
- cockpitd 的对端（`daemon/front.rs`）：每条连接一个 Ch0 泵，由拨号方打开 Ch0；其余通道暂时丢弃。审批：worker 的 `ApprovalRequested` → 通知所有已连客户端（`Client` 与 `Admin`），向所有注册设备发 `HIGH` 推送（ttl = 剩余时间）。决议：客户端 `Resolve` → worker，`Stale` 与 `AlreadyResolved` 都回 `Stale`。worker 的 `ApprovalResolved` → 向决议设备以外的客户端发 `Cancel`，并向其余注册设备发 `NORMAL` 推送（ttl = 剩余时间，已过期则不推）。`RegisterPush` 必须带设备密钥对“设备、token、推送公钥、kid”的签名（域分隔串 `cockpit-push-binding-v1`）。

正文未写明、按“更严格、更简单”补定的：
- cockpitd 重启后的待审批：worker 连上并开始实时推送后，再读它的日志，取“已请求、未决议”的审批（worker 日志的不变量：每个请求最终都有决议，worker 重启时取消旧请求）。实时流里先看到的决议会被记下，读日志的结果不会把它复活。读到的待审批只发给已连客户端，不重推：它们在发起时已推过。worker 死去时，它的待审批向客户端与设备发 `Cancel`。
- 客户端连上时收到全部待审批。
- 未配置 push-relay 时，cockpitd 的推送一律以“未配置”失败并记日志，不静默丢弃。

### 2026-12-03 · P6：cockpitd 上网（入网、对端、CRL 传播）

- cockpitd 的网络部分（`network.rs`）与守护核心并行运行：未入网或网络起不来时，本机的 worker 发现、协调与会话原语照常工作。未入网的主机打印 `enroll <ticket>` 等 Admin 扫码；入网结果先写入 `host_trust.db`，再告诉 Admin 已接受，所以两者之间死掉的主机回来时已入网。之后每次启动都从库里重建 `TrustRing`（Root 公钥 + 已知 Admin + 合并后的 CRL）与证书链并绑定节点，打印 `online <地址…>`。接受 `Admin`、`Client`、`Host` 三种角色。
- `cockpit.toml` 新增 `[network]`：`relays`、`public_relays`、`address_lookup`、`bind`、`label`，全部可选，缺省与 `Network::internet` 相同；`label` 缺省取机器名。测试的 cockpitd 一律只用回环直连，不碰公网。
- CRL 传播：任何已验证的对端都可以转来 CRL，因为每条记录自带签发者签名，来源无关紧要。带来新记录的列表会被持久化，转给其余所有对端，被吊销的对端立即放手；网络节点在合并时已用 `Revoked` 关掉它们的连接。对端连上时，只要列表非空就收到一份。`Node::merge_crl` 改为返回 `Merged{new, revoked}`，“有无新记录”决定是否继续传播，同一列表来回转发到此为止。守护核心只认 `Gate` 特征（合并 + 当前 ring），由网络节点实现；内存测试用 `Mutex<TrustRing>`。
- `EnrollError` 增加 `Closed`：监听端点关闭与连接失败分开，调用方不再比对错误文本。
- 端到端（`testkit/tests/network.rs`，真实 cockpitd 进程，回环 iroh）：打印票据 → Admin 入网 → 两个客户端连上并被服务 → Admin 发 CRL 吊销其一：它的连接立即以 `Revoked` 关闭，另一个收到转发的 CRL → 杀掉并重启 cockpitd：身份不变、不再要求入网，被吊销者握手被拒（`Untrusted`），另一个重连后先收到 CRL。
- 留给 P7 客户端的一点：主机进程被杀、新进程换了端口时，若客户端仍持有指向旧进程的半开连接，向同一节点 ID 的新拨号会超时，直到旧连接因空闲超时关闭。客户端重连前应先关闭旧连接（测试即如此）。

### 2026-12-04 · P6：推送线（`PUSH_SCHEMA_HASH`、push-client、push-relay）

- `core-schema::push`：ALPN `cockpit-push`，`PUSH_ROOTS = [PushRequest, PushReply]`，`PUSH_SCHEMA_HASH` 由此派生并锁进 `contracts/push_schema_hash.txt`。`PushRequest{Send(SealedPush) | Crl{crl, issuers}}`，`PushReply{Sent(PushOutcome) | Merged | Refused}`；线上 `SealedPush{token, priority, ttl_secs, kid, ct}` 不带设备 ID，relay 只认 token。`PushPriority` 与 `PushOutcome` 定义在这里，`core-ports` 直接复用，不再各写一份。
- 握手（正文只说“同样走 Hello + 证书校验”，按更严格的一侧补定）：主机拨号，发冻结 Hello（`PUSH_SCHEMA_HASH` + 主机证书链）后关闭发送端；relay 哈希不符回 Reject，证书链不能验证为本环的 `Host`（客户端、他环主机、被吊销者）即以 `Untrusted` 关闭，否则不写一个字节地关闭发送端，即为接受。**relay 不在 Trust Ring 里、不持任何证书**：主机按 `[push] relay` 配置的节点 ID 拨号，由 QUIC 握手证明对方持有该密钥。若给 relay 发主机证书，被攻破的 VPS 就能以主机身份连其他主机、跨机派生 Agent。之后每个请求独占一条流，一帧请求、一帧回复。
- net-iroh：`Node::connect_push` → `PushLink`；relay 侧 `PushListener` / `PushCaller` / `PushResponder`。Node 与 PushListener 共用新的内部 `Guard`（ring + 活连接表）：合并 CRL 时立即以 `Revoked` 关掉被吊销者，规则与 `Node` 完全一致。`net_iroh::Network` 直接作为配置表反序列化（缺省 = `internet([])`），cockpitd 与 push-relay 共用，L3 之间不互相引用；cockpitd 的票据名因此从 `[network]` 移到顶层 `label`。
- push-client（L2）：`PushClient<R: Relay>` 实现 `PushSink`。同一时刻只有一条链路，首个推送时拨号，链路断后重拨；复用中的链路调用失败（可能早已无声断开）时换新链路重试一次。relay 永远持有主机所知最新的 CRL：新链路先发 CRL，已开链路在 CRL 变化时立即发。L2 不能引用 net-iroh，所以拨号与调用由它自己定义的 `Relay` / `RelayLink` 特征表达，cockpitd（`push.rs`）用 `Node` 实现；单测用内存假 relay 覆盖复用、显式断开、无声断开、拨号失败四种情形。
- push-relay（L3）：`push-relay --root <dir>`，配置 `push-relay.toml`（`root_key`、`service_account`、可选 `fcm_url`、`[network]`）。目录里只有 `relay.key`（首次启动生成，Unix 下 0600）与 `crl.bin`（合并后的 CRL 加签发 Admin，原子替换写入），其余无状态。每个请求先按当前 CRL 复核调用方；`Crl` 请求合并后，有新记录才落盘。打印 `relay <节点 ID>` 与 `online <地址…>`，即主机 `[push]` 要填的内容。
- FCM HTTP v1：服务账号以 JWT bearer 授权（RS256，`ring` 签名，`kid` = `private_key_id`，有效期 3600 s），access token 提前 60 s 续期，被 401 拒绝即丢弃。消息为 data-only：`data = {kid, ct}`，两者都是无填充 URL-safe base64；`android.priority` 为 `HIGH` / `NORMAL`，`android.ttl` 为 `"<ttl_secs>s"`。只有 `UNREGISTERED` 映射为 `TokenInvalidated`，其余失败一律报错；错误与日志不含 token。HTTPS 用 rustls + ring + Mozilla 根证书（与 iroh 同一套 TLS 依赖，不引入 aws-lc）。APNs / UnifiedPush 仍是 relay 内 `Service` 的后续实现位，不写空壳。
- cockpitd：`cockpit.toml` 的 `[push]`（`relay`、`relays`、`direct`）。未配置时推送以“未配置”被拒并记日志。`HostGate` 取代直接把 `Node` 当 `Gate`：合并 CRL 有新记录时同时转告 relay；节点就绪时 relay 先收到当前 CRL。
- 测试：net-iroh `tests/push.rs`（主机被服务、客户端 / 他环主机 / 不同推送协议被拒、吊销立即断开且重连被拒）；push-client 单测；push-relay `tests/fcm.rs`（对本地 FCM 替身：断言签名用测试专用 RSA 密钥验证、token 复用、消息字段、`UNREGISTERED`、500、401 后换 token）；端到端 `testkit/tests/push.rs`：真实 cockpitd + 真实 push-relay + FCM 替身，Agent 请求审批 → 手机的推送以 HIGH 到达 FCM，手机解封得到该审批 → 手机经 Ch0 决议 → FCM 遗忘 token 后，下一次推送使主机删除注册 → Admin 发给主机的 CRL 经主机转到 relay 并落盘。FCM 替身（`testkit::FakeFcm`）供两处测试共用。

### 2026-12-04 · P6：Host ↔ Host、`PeerDirectory` 与跨机探针

- `PeerDirectory`：主机节点就绪后签自己的 `HostCard`。`label` 取证书（`DeviceCert`）上的名字而不是配置，`repos` 只列别名，`updated_at` 取 `max(现在, 上一张 + 1)`。卡片在每条新连接（客户端或主机）建立时整套发出，自己的卡变了也发。收到的卡逐张验证：链是本环未吊销的 `Host`、`card.host` 就是该证书的密钥、签名出自该密钥。只收比已知更新的卡，存入 `host_trust.db` 的 `peers`，再转给除来源外的所有对端。CRL 变化时、以及入网（`Joined`）时用当前 ring 复核整个目录，被吊销的主机立即被遗忘。
- 主机间连接（正文未定，取更简单的一侧）：不维持全连接网，只在调用需要时按对端卡片拨号（`Gate::dial`：生产用网络节点，测试用内存连接）。任一方向建立的连接两边都用。拨号期间调用排队；拨号失败或连接断开时，排队和在途的调用一律以 `Refused` 结束。主机对端只能发两种请求：`Session`，且只能替自己的会话发（`caller.host` 必须等于连接对端）；以及 `Probe`。
- 跨机原语：由目标会话所在主机执行（`spawn` 看 `target_host`，`list` 看 `host`）。转发时带上调用方和它的有效 `SpawnBudget`（根会话为 `ROOT_DEPTH`）。目标主机以 `budget.root` 判定协作树；派生的会话以调用方为 `parent`，预算减 1。被转发来的请求不再转发。不带 turn 的 `session_wait` 所需的“上次送达”记录在目标主机上，以调用方的 `SessionRef` 为键。
- 跨机派生只允许 `Worktree`，且仓库必须是目标主机上的仓库（别名或绝对路径）。`Direct`、`Snapshot` 以及不带 `repo` 的 `Worktree` 都会被拒：父会话的工作区在另一台主机上。这是比正文更严格的一侧。
- 死锁检测：
  - 等待图的顶点改为 `SessionRef`。一条边归等待者的主机所有：对他机会话的 `session_wait`，在转发出去的等待持续期间，是等待者主机图中的一条边；目标主机不记录它。
  - 新边入图之前由等待者的主机检查，包括本机等待、资源的 `claim` / `wait` 和跨机 `session_wait`。`Arbiter::chase` 从目标（或资源持有者）出发：本机就成环，立即返回 `Deadlock`；走出本机的路径各发一个探针。
  - 探针为 `Probe{origin, target, path, hops_left, settled_only}`：`path` 以 `origin` 开头、以 `target` 结尾，`hops_left` 从 16 起。收到探针的主机从 `target` 出发、避开 `path` 上已走过的会话继续走：成环就回答 `Cycle(path + 本机段)`，走出本机就转发，跳数减 1。
  - 每个探针的时限是 2 s 乘以它还可走的跳数，相当于每跳 2 s。超时、跳数用尽或连不上，一律按无环处理。
  - 全部无环后，请求只做本机检查再执行一次（等待期间状态可能已变）。准入中的边在探针在途期间登记为“提议”（见 Phase E-D 第二步），其后的漏报由后台重探补上。
- `Settings.worker`：acp-worker 的路径由进程入口给出（cockpitd 用自身旁边的那个），守护核心不再自己读 `current_exe`。这样测试里在进程内运行的守护进程也能拉起真实 worker。假 Agent 的脚本从 16 轮加到 64 轮，长会话不再跑出脚本。
- 测试：
  - arbiter 单测：`chase` 在跨机边处停下、跳过已探过的会话、能从远端起点找回环。
  - e2e `testkit/tests/hosts.rs`：两个守护进程在同一进程内，用内存连接互连，worker 都是真实进程。
    - 手机把两台主机的卡互相转交，双方 `host_trust.db` 落盘。
    - alpha 上的根会话按标签在 beta 派生（beta 的 `web` 仓库工作树），再 `send` → `wait` → `read`，并按 ID `list` beta；`direct` 跨机派生被拒。
    - 跨两台主机的环“R（alpha）持 `res` 等 beta 上的 D，D 等它派回 alpha 的 E，E `claim(res)`”：E 得到 `E → R → D → E`，耗时小于 2 s。
    - 跨机交替派生的链在第 4 层被预算拦下。
    - Admin 的 CRL 吊销 beta 后，alpha 遗忘 beta 的卡，再派生到 beta 即被拒。
  - network e2e 的手机读帧时跳过卡片 gossip。
- CI：`CARGO_PROFILE_DEV_DEBUG=line-tables-only`。97d1f3e 的 Ubuntu 作业链接时 `ld` 被 SIGBUS 杀死，典型的磁盘写满；改用行表调试信息后 `target/` 体积大减。

### 2026-12-04 · 修订版 7：架构切换到 Tailnet（用户）

用户拍板两项前提：完全信任个人 Tailnet（Android 端与 FlClash 共存已解决），完全信任 Agent Harness。据此删除 iroh 与 P2P 中继、整套自研 PKI（Root / Admin / Device 证书、CRL、Root 备份、入网 enroll、`HostCard` 与 `PeerDirectory` gossip、`HardwareSigner` 与 Keystore 签发流）、QUIC datagram 与 Ch3 回环桥，以及全部限制 Agent 的表述。正文 §P1、信任边界、§1、§3、§4、§6 推送、§7、§8、§9 与阶段表已按新架构重写。

- 未完成的 S5（iroh 直连超时回落 Relay）随 iroh 一并作废。结论留作记录：iroh 1.6 的新连接 Initial 发往全部已知路径，应答方把连接钉在第一个到达的路径上；单向 UDP 下，即使在同一 endpoint 上改为只走 Relay 重拨，同样挂起。最终方案（给 iroh 打补丁，加只走 Relay 的握手选项）未提交。
- 用户第二轮细化（同日）：连接改为 4 条常驻 TCP + `ConnEpoch` 原子归组（取代按需短连接）；`DeviceId` 在 L0 为不透明值，`StableNodeID` 的映射只在 net-tailscale；Ch0 首条业务消息 `PeerWelcome`；§8 增加 DERP 反压底线；威胁模型逐条写明。正文已按此再次修订。
- **Day 0 环境实测**（写 net-tailscale 之前）：
  - WSL2 起初**没有**独立的 `tailscaled`：WSL 里看到的 `eth5`（100.83.50.36）是镜像网络模式下 Windows 节点 `wiang-1` 的 Tailscale 网卡，两边共用一个身份（`StableID` `n1kUr58S1Y11CNTRL`），WSL 内也没有 LocalAPI socket。已向用户报告，用户决定在 WSL 内安装独立的 `tailscaled`，使 WSL 与 Windows 成为两台独立主机。三端互通与 WSL 侧 `WhoIs` 实测待安装后补记。
  - Windows LocalAPI：命名管道 `\\.\pipe\ProtectedPrefix\Administrators\Tailscale\tailscaled`，HTTP/1.0。以普通用户、`Identification` 或 `Impersonation` 级打开，`Status`、`WhoIs`（`addr=ip:port`）、`watch-ipn-bus` 均返回 200，**不需要** `Tailscale-Cap` 请求头；`Anonymous` 级返回 401（“Cannot open an anonymous level security token”）。取更窄的 `Identification`。tailscaled 1.104.5，`Tailscale-Cap: 148`。
- 正文未定、取更严格或更简单一侧的地方：
  - 端口固定为常量 `COCKPIT_PORT` / `PUSH_PORT`，不可配置：主机之间按 Tailnet 主机清单互拨，无需交换端口。
  - 角色只看 Tailscale 身份：主机与 push-relay 必须带配置的 Tag，客户端是配置的用户 ID 名下不带 Tag 的节点。主机清单也按主机 Tag 从 `Status` 取。
  - 手机拿不到 LocalAPI：它的 `Transport::path()` 只知道 `rtt`（来自心跳），路径种类由主机经 Ch0 下发。
  - 推送注册不再附设备签名：身份来自 `WhoIs`。
  - 关闭原因：`Untrusted` / `Revoked` 改为 `Unauthorized`（`WhoIs` 不通过）/ `Removed`（节点被移出 Tailnet 或授权失效）。

### 2026-12-04 · P6 net-tailscale 与切换完成

- **删除**：`net-iroh`、`deploy/iroh-relay`、`docs/relay.md`、`deny.toml` 中只为 iroh 的重复版本例外；mobile-ffi 的 spike 与 `jni-sys` / `ndk-context`；`AdminCert` / `DeviceCert` / `Crl` / `RootBackup` / `HostCard` 及其向量；`HardwareSigner`、TrustRing、CRL gossip、`host_trust.db`；Android 的 Keystore 签发、KeyMint 与 spike 界面；cockpitd 的 `daemon/ring.rs` 与 `ed25519-dalek` 依赖（工作区一并移除）。`feature-trust` 改名 `feature-hosts`。
- **net-tailscale（L2）**：冻结 Hello / Reject；每个对端 4 条 TCP 按 `ConnEpoch` 归组，组超时 5 s，任一连接断开、Ch0 心跳（15 s / 5 s）超时或显式关闭时 4 条一起关闭；帧 `[len u32 BE]` ≤ 8 MiB；监听只绑本机 Tailscale IP；每条入站连接都做 `WhoIs`；`WatchIPNBus` 加 5 s 轮询兜底，节点移出或失去角色后以 `Removed` 关闭其全部连接；push 单链路；`PathInfo` 为 Direct 或 Relay(region)。LocalAPI 隐藏在内部 trait 后面，有 Unix socket、Windows 命名管道、内存假实现三种，另有 `fake` 特性在 socket 或管道上提供假 LocalAPI，供跨进程 e2e 使用。
- **cockpitd**：
  - `cockpit.toml` 的 `[network]`、`[push]`、`label` 删除，新增 `[tailnet]`（`users`、`host_tag`、`push_tag`、`localapi`）。主机名称、push-relay 位置与其他主机全部取自 Tailnet。
  - 主机 ID 取自本节点的 `StableNodeID`，首次启动时写入 `<root>/host`。之后的启动先按该文件开 daemon，再并行接入 Tailnet，本地职责从不等网络。如果本节点 ID 与文件不符，就留在网外并报警：数据目录里的 `SessionRef` 属于原主机。
  - 每条 Ch0 先发 `PeerWelcome`，随后发 `Path`；对主机再发 `Repos`。roster 每次变化都会重发 `PeerWelcome`，并按 roster 中的客户端集合 `retain` `host_push.db`。
  - 跨机 `session_spawn` 若点名对方未公布的仓库别名（且不是绝对路径），在本机直接拒绝。
  - 主机按 `DeviceId` 或唯一 `label` 从 roster 解析；Host ↔ Host 按 roster 地址拨 `COCKPIT_PORT`。
- **推送**：push-client 的 `RelayLink` 在 cockpitd 里用 `PushStream` 实现，一问一答串行进行；任何错误都标记链路作废，下次推送重拨。relay 取 roster 中 ID 最小的 `Relay`。
- **mobile-ffi / Android**：`HostLink` 取代 spike：按 Tailscale IP 或 MagicDNS 名连接一台主机，报告 `PeerWelcome` 的设备清单、路径与 RTT、推送注册结果、版本不符。Android 的 `HostsController` 与 `HostsScreen` 是 P6 的主机 / Tailnet / 推送状态页，P7 由完整 core 取代；`ACCESS_NETWORK_STATE` 权限删除。
- **偏差与正文未定处的取舍**：
  - Windows 命名管道不需要 `unsafe`：tokio 的 `ClientOptions` 默认就是 `SECURITY_IDENTIFICATION`，所以没有 `#![expect(unsafe_code)]`。
  - 正文的“结束 = TCP 半关闭”改为带内显式 FIN（保留长度字 `0xFFFF_FFFC`）。裸 EOF 一律视为 `Lost`，这样对端崩溃与正常结束不会混淆。其余保留字：`0xFFFF_FFFF` 关闭 + 原因字节，`0xFFFF_FFFE` ping，`0xFFFF_FFFD` pong。
  - 关闭时 4 条连接都写关闭标记，再中止任务；结束 Control 流即以 `Normal` 关闭整条链路。在 sink 上 `finish` 之后的 `send` 与再次 `finish` 一律 `Closed`。
  - `PrimaryReady` 增加 `acceptor: DeviceId`，手机由此得知主机 ID（它拿不到 LocalAPI）。
  - 每通道每方向队列 2 帧：8 MiB 帧下，Bulk 不会把 Ch0 / Ch2 挤在本地缓冲里。实测 32 × 8 MiB 期间 Control / Terminal 回显最慢 < 100 ms。
  - 端口：`COCKPIT_PORT` 27310、`PUSH_PORT` 27311。最初定为 47310 / 47311，但本机 Windows 实测绑定失败（`WSAEADDRINUSE`）：WSL 镜像网络在 Windows 上为 WSL 保留一段临时端口（本机为 44620–48715），Windows 进程无法绑定其中的端口，CI 的 Windows 机器没有 WSL 所以没暴露。改到所有常见临时端口段（Linux 32768–60999、Windows 49152–65535、WSL 镜像段）之下。`TailnetConfig` 缺省 Tag 为 `tag:cockpit-host` / `tag:cockpit-push`，`localapi` 缺省取平台路径；`users` 为空即配置错误。
  - `PushOutcome` 增加 `Failed(String)`：FCM 的其他拒绝原样回传给主机记日志，不再混同于链路错误。
  - 存储版本：`INDEX_DB_VERSION` 3、`SESSION_DB_VERSION` 4（血缘里的主机 ID 改为 1–64 字节文本），`HOST_PUSH_DB_VERSION` 1。
  - 测试里每个节点使用独立的 `127.0.n.x`，拨号方把源地址绑定到自己的 IP，这样回环上的 `WhoIs` 能区分各节点。
- **验收**：
  - check-layers 无 iroh / PKI 残留，`cargo deny` 通过（剩下的 `CDLA-Permissive-2.0` 与 `getrandom@0.2` 例外都来自 push-relay 到 FCM 的 TLS），契约已刷新。
  - net-tailscale 23 个测试连跑 8 次稳定，覆盖：`WhoIs` 拒绝共享节点、其他用户、其他 Tag 与过期节点；`VersionMismatch` 返回对端版本；4 通道归组与不完整组以 `Protocol` 关闭；原子关闭；移出 1 s 内踢线；路径跟随网络；Bulk 不拖累 Ch0 / Ch2；push-relay 只接受主机。
  - 新增 `testkit/tests/tcp_link.rs`：真实 `TcpLink` 通过与内存实现相同的 `Transport` 契约。
  - e2e（`cargo xtask e2e`）全部通过，network / push / hosts / approvals 连跑 5 次稳定：
    - `network`：真实 cockpitd 跑在假 LocalAPI 上。首次启动从 Tailnet 取得并保存 ID；手机先收到 `PeerWelcome` 与 `Path`；节点移出 1 s 内断线并删除推送注册；重启后仍是原主机；ID 不符时留在网外。
    - `push`：真实 push-relay 按 Tag 找到，审批推送经它到 FCM，`TokenInvalidated` 清理 `host_push.db`。
    - `hosts`：双主机 Named repo 跨机 spawn / send / wait / read；未公布别名在本机拒绝；显式 base 不存在时立即失败；跨机死锁；`SpawnBudget`；主机离开 Tailnet 后不再可达。
    - `approvals`：双客户端仅一个决定生效；客户端离开 roster 即删除其推送注册。
  - 起初本机跑不了 Windows 与 Android（VS Build Tools 与 WSL 内的 Android SDK 都不在），工具链补装后两者都已在本机跑通，见下。
  - 真实 Windows LocalAPI 冒烟（`net-tailscale` 的 `real_localapi`，`--ignored` 手动跑）：通过本仓库的 HTTP 客户端走命名管道，`Status` 返回 Running 与 4 个对端（含 Pixel 10a），本节点地址的 `WhoIs` 返回本节点的 `StableID`，Tailnet 外地址的 `WhoIs` 为 `None`，IPN 总线立即收到第一条变化。实测时所有对端都经 DERP（`nue` / `sfo`）。
  - 本机工具链补装（用户要求）：Windows 用 winget 装 VS 2022 Build Tools（C++ 工作负载与 Windows 11 SDK）；按 CI 的 SHA-256 校验后，Zig 0.15.2 与 jj 0.47.1 放进 `%LOCALAPPDATA%\Programs`，不改全局 PATH，只在测试脚本里加入。WSL 用 Google 仓库清单里 SHA-1 校验过的 cmdline-tools 24.0 装到 `~/Android/Sdk`，再装 NDK 28.2 与 android-37.2。装好后本地 Android `assembleDebug ktlintCheck test` 通过，并据此修正了根 `build.gradle.kts` 模块图里遗留的 `:feature-trust`，以及 feature 模块误用 FFI 类型（改为 core 的 `TailnetDevice`）。
  - WSL 独立 `tailscaled`（用户执行，官方 apt 源，1.106.4，`--operator` 免 sudo、`--accept-dns=false` 保留 WSL DNS 隧道）：WSL 成为独立节点 `wsl`，`StableID` 与 Windows 不同。Linux `real_localapi` 冒烟通过（`Status` 5 个对端，`WhoIs` 自身与 Tailnet 外地址，IPN 总线）。
  - 三端实测（TCP 绑定各自 Tailscale 地址，接收端 `WhoIs` 来源 `ip:port`）：Windows → WSL、WSL → Windows、手机 → Windows、手机 → WSL 均连通，且每端 `WhoIs` 都认出对方节点。WSL ↔ Windows 只能走 DERP（两节点同机同出口，打洞不成），手机到两台主机均为局域网直连。
  - 实测发现两处环境问题，均不改代码：
    - WSL 镜像网络把 Windows 节点的 Tailscale 地址挂在 WSL 的 `eth5` 上，WSL 内核视其为本机地址：发往它的包走 `lo`，从 `tailscale0` 进来的同源包被当作 martian 丢弃，两向 TCP 都不通（`tailscale ping` 却正常）。修法是 systemd 单元 `wsl-tailnet-routes`（随 `tailscaled` 启停）：`ip rule pref 1 to 100.64.0.0/10 iif lo lookup 52`，并开启 `tailscale0` 的 `accept_local`。未改 NAT 模式，以免影响 WSL 其余网络。
    - 手机端的 Tailscale 节点是 FlClash 内 Mihomo 的 `tailscale` 出站，原配置只把 Windows 一个 `/32` 导入 Tailnet，新主机不可达。客户端前提因此写明：手机侧代理必须把 `100.64.0.0/10`、`fd7a:115c:a1e0::/48` 与 Tailnet 域名后缀整体交给 Tailscale。

### 2026-12-04 · P7 第一步：客户端数据面协议与 cockpitd 的 Ch0 客户端部分

P6 结束时，主机只对手机提供 Ch0 的审批与推送注册；Inbox、会话详情与终端所需的数据面（会话清单、Ch1 订阅、Ch2 终端、Bulk 同步）在 schema 与 cockpitd 中都不存在。正文 §4/§7/§9 只定了通道用途，未定消息，因此 P7 先补这一层，再做 mobile-ffi、Android 视图与 GPU 终端。拆分：① 协议 + cockpitd Ch0 客户端部分（本节）；② cockpitd 的 Ch1 / Bulk / Ch2；③ mobile-ffi `CockpitCore`；④ Android 核心视图与锁屏审批；⑤ GPU 终端；⑥ 真机验收。

- **协议**（全部进 `SCHEMA_HASH`）：
  - Ch0（`Control`）：主机对客户端在 `Welcome`、`Path` 之后依次发 `Agents`、`Repos`、`Sessions(全部 HostSession)`，之后每次变化发 `Session` / `SessionGone`。客户端请求 `Command{session, SessionCommand}`（Prompt / Steer / Cancel / Abort / SetConfig / Shutdown，Prompt / Steer 回 `Turn{turn, queued}`，其余回 `Done`；worker 的拒绝由主机映射为 `Refused`，worker IPC 的类型不上网络线）、`Create(NewSession)`（回 `Created`）、`Resume`、`Delete`（回 `Done`）、`Search`（回 `Hits`）。
  - Ch1：`LiveUp::{Watch{session, after}, Unwatch}`；`LiveDown::{Frame, CaughtUp{seq}, Ended{why}}`。只能订阅存活会话，历史一律走 Bulk；重新 Watch 即重新同步。
  - Ch2：`TermUp::{List, Run{id,…}, Attach, Detach, Input, Resize, Kill}`；`TermDown::{Terms, Ran{id, result}, Frame, Detached}`。Attach 不改尺寸（客户端缩放），Resize 才是接管重排。
  - Bulk：`BulkUp::{Sync{after, limit}, Blob{hash, size}, Put{mime, size}, PutChunk}`；`BulkDown{id, body: Page{events, more} | Chunk | BlobEnd | Stored | Failed}`。分块 1 MiB，单页 4 MiB 封顶。
- **`SCHEMA_HASH` 计算方式**：根类型增加后，单次常量求值走完整棵树会触发“常量求值耗时过长”。改为 `schema_hash!` 宏：每个根在各自的 inline `const` 块里求摘要（独立域前缀），再按顺序折叠。三个哈希（wire / worker / push）统一用它，`WIRE_ROOTS` 等常量删除。哈希定义变化，三份契约全部重新生成；push 哈希随之变化（尚无已部署的 push-relay）。
- 正文未定、取更严格或更简单一侧的地方：
  - Inbox 推送式：变化合并 250 ms 后发出，与上次发出的值相同则不发。存活状态取 daemon 自己对 worker 的判断；`running` / `ended` / `queued` 在 TurnStarted / TurnEnded / PromptQueued 时向 worker 取 `Status`，不靠事件推算；审批数取主机的待决集合。死会话在重启后不知道 `ended`（索引里没有），显示为空。
  - 客户端新建的会话是自己协作树的根：无父会话、整份预算。工作区只有 `Directory`（现有目录，原样）与 `Worktree`（仓库别名或绝对路径），`Snapshot` 只供 Agent 派生（它依附父会话）。新建不等启动屏障（根会话不持有资源、不计入任何树的配额）；恢复要等首次扫描（之前分不清死活）。
  - 删除只对已死会话：删日志、worker 日志与快照目录；`Worktree` 目录可能有用户的工作，不删；blob 交给下一次 GC。存活会话先 `Shutdown`。`StoreRoot::remove_session` 先删库文件再删 `-wal` / `-shm`。
  - `collab::start` / `send` 改为接收 `Vec<Block>`，空 prompt 不开 turn（`start` 返回 `Option<TurnId>`）；`Launch` 的父会话与预算改为可选。
- **补齐 cockpitd 原本缺的两项职责**（§3、§7 早有规定，此前未实现）：TurnEnded 时从分库重建该会话的索引条目与全文（`rebuild_session`），搜索才能找到新内容；blob GC 每小时一次、宽限 15 分钟，删除会话后也触发一次，同一时刻只跑一个。
- 测试：`support/phone.rs` 是共享的内存链路手机（四个通道）与进程内 daemon 启动器，审批测试改用它。新 e2e `inbox`：问候序列、未知 Agent / 不存在目录被拒、新建并跑完首轮、发第二轮、全文搜到、第二台手机拿到当前快照、存活时不可恢复或删除、Shutdown 后为 Dead、Resume 后日志完整、再次 Shutdown 后删除，两台手机都收到 `SessionGone`、库文件消失、用户目录保留。network e2e 改为逐帧断言完整的客户端问候序列。`cargo xtask e2e <测试名…>` 可只跑其中几个。

### 2026-12-04 · P7 第二步：cockpitd 的 Ch1 / Bulk / Ch2（front）

- **分层**：daemon 只留 Ch0。客户端链路的另外三个通道由新组件 `cockpitd::front` 服务：它不持有 daemon 状态，直接找 worker、读分库、读写 blob、驱动终端运行时，慢客户端拖不住 daemon 这个 actor。`Handle::with_front` 安装它；`Handle::serve` 对客户端把 Ch1 / Ch2 / Bulk 各转成一对有界管道（每向 16 帧，客户端不读则上游停）交给 front，front 不知道传输层是什么。Ch0 结束时由 daemon 关闭整条链路；任一通道违反协议，front 以 `CloseReason::Protocol` 关闭整条链路。
- **Ch1**：每个 Watch 是到该会话 worker 的独立连接，作为普通订阅者（非仲裁者）从客户端给的 `after` 订阅：先补日志里 `after` 之后的事件，再 `CaughtUp`，然后实时帧；worker 走了或不存活时发 `Ended{why}`。对同一会话再次 Watch 替换旧订阅。与 daemon 的仲裁连接共用 `link::open`（hello + 会话校验）。
- **Bulk**：请求逐个处理。页按读者身份打开分库，条数取 `limit` 与新增常量 `MAX_PAGE = 4096` 的较小者，字节超过 `PAGE_BYTES` 即截断（至少一条，大事件也能走），多读一条判断 `more`。Blob 整体读出、校验哈希与大小后按 `CHUNK` 分块，末尾 `BlobEnd`。上传：`Put` 宣告大小，新增常量 `MAX_UPLOAD = 32 MiB`，超过即违反协议；其后只能是同一上传的 `PutChunk`（非空、不超过 `CHUNK`、不越过宣告大小），收满后入库回 `Stored(hash)`。存储或读取失败回 `Failed`，不断链。
- **Ch2**：
  - 每个有人看的终端一个 `Screen`：运行时的 attachment 加一个跑在独立线程上的 VT 引擎（引擎不是 `Send`）；所有观看者共享，最后一个观看者离开即释放（detach）。
  - 每个观看者按客户端的接收速度、最快 60 Hz 发帧：取引擎 `frame_since(上次发出的帧号)`。客户端落后时中间帧被合并成一个 diff 或一个快照，不会收到无法应用的帧；客户端要重新同步就重新 Attach（从快照开始）。
  - 终端列表在第一次有客户端 `List` 时才开始跟随运行时事件（没人问的主机不碰 herdr）；运行时不可达时发新增的 `TermDown::Unavailable{why}`，并以 1 s 起、60 s 封顶的退避重试。
  - Input / Resize 需要先 Attach，否则回 `Detached`；尺寸 1–`MAX_DIM`(1000)、单帧输入至多 `MAX_INPUT`(1 MiB)，越界即违反协议。
  - 运行时取配置的 `terminal.hc`（herdr），引擎为 libghostty-vt；二者都由 `main` 注入，front 只依赖端口。
- **测试**：`support/phone.rs` 的进程内 daemon 现在带 front（终端指向一个不存在的 hc，绝不碰用户自己的）；`start_daemon_with` 可接私有 hc core。新 e2e `front`：
  - Ch1 从 0 订阅拿到日志与 `CaughtUp`，第二轮的事件实时到达，Shutdown 后 `Ended`，会话死后再订阅被拒；
  - Bulk 以每页 2 条翻完整个日志且有序、末尾等于会话 `max_seq`，不存在的会话回 `Failed`；两块的 blob 上传、哈希一致、分两块读回、错误大小被拒；不存在的上传块使整条链路以 Protocol 关闭；
  - Ch2 在私有 hc 上列出、运行（含中文输出）、Attach 后用 core-reducer 应用每一帧（全部 `Applied`）并画出程序写的内容、输入回显；第二台手机共享当前画面，它的 Resize 两边都看到；它 Detach 后的输入被拒且未打进终端；Kill 后观看者收到 `Detached`、列表显示结束原因；尺寸为 0 使链路以 Protocol 关闭。
- **修复：帧读取与发送赛跑导致流错位**（P6 起潜伏，第一步的 `ask_status` 使其在 CI 上显形）。`FrameSource::recv` 按端口约定不是 cancel-safe，而 daemon 与 worker 的仲裁连接、Ch0 泵、mobile-ffi 的主机链路三处都在 `select!` 里拿它与发送（或计时器）赛跑：发送分支先就绪时，读了一半的帧被丢弃，后续字节被当作帧头，表现为 `frame of 16782356 bytes exceeds MAX_FRAME_LEN`，daemon 放掉该 worker，其 Agent 的协作请求随即得到 “Coordination is unavailable”。第一步之后 daemon 在 TurnStarted / TurnEnded 时向 worker 发 `Status`，恰与事件流同时，CI 上 sessions / hosts e2e 因此失败；本机单核复现约 1/4。修法即端口约定的做法：三处都由独立任务读帧、经容量 1 的通道交给循环（通道的 `recv` 是 cancel-safe 的），循环结束即中止读任务。e2e 的 daemon 报告行同时写入 `cockpitd-reports.log`，测试失败时随其他日志打印。

### 2026-12-04 · P7 第三步：mobile-ffi 的 `CockpitCore` 与 `PushCore`

- **分层**：mobile-ffi 分成两层。`engine` 不知道 UniFFI：一个 actor 持有每个主机的链路、`hosts.db` 与 `mirror.db`，以 `Update` 报告变化；它对 `Dialer` 泛型，e2e 用内存传输驱动同一个引擎。其上 `core` / `views` / `push` 是 UniFFI 面：把 `Update` 转成不可变记录交给 `CoreListener`。P6 的轻链路 `HostLink` 删除，Android 的 `HostsController` 由 `core` 模块的 `Cockpit` 取代（多主机列表、移除、未连上的地址及原因）。
- **手机三库**（store-sqlite `phone`）：
  - `hosts.db` 为权威：用户加的地址（seed）、主机 welcome 里的 Tailnet 主机（替换式写入，客户端角色不存）、手机的推送密钥。版本不符拒绝打开。**偏差**：设计未说推送密钥放哪；放在 `hosts.db`，因为它与主机登记一同失效才有意义，且 `PushCore` 无需另开一库。
  - `mirror.db` 为派生：版本或 `SCHEMA_HASH` 不符即重建；同一事件 `updated_seq` 大者胜，重复写入无害。
  - `push_dedup.db` 为派生（**偏差**：设计只说去重，未说不符时怎么办；按派生库重建，代价只是一条推送可能再显示一次）。每条记录带过期时间，写入前先删过期的。
- **引擎**：
  - 每个目标（seed 地址，或 `hosts.db` 里已知主机的地址）一个拨号循环，失败按 1 s 起、60 s 封顶退避；同一主机已有链路时新链路挂起，等旧的结束再接管，不并存。版本不符单独报告（`VersionMismatch{peer_build}`），界面提示两端同步升级。（Phase K 起：已知主机以其全部地址为一个目标，IPv4 在前、上次连通的先试，名字每次重新解析、3 s 为限；拨号循环各有寿命号、每条留下的链路各有编号，两者不符的消息一概不收；链路在被留下后 10 s 内结束也算一次失败，退避各加减五分之一的随机量；增删主机先写 `hosts.db`，写不进则界面不变并告知原因，忘记主机以一次 `HostForgotten` 清去它的会话、并行运行与终端。）
  - 更新每 33 ms 合并一次推出，打开会话的视图与镜像写入（`spawn_blocking`）一起批处理。
  - 打开会话：先从 `mirror.db` 载入（`Loading`），链路在时 Bulk 分页补齐（`Syncing`，每页 512），再 Ch1 `Watch{after}`（`Live`）；`NeedSnapshot` 重新 Watch；worker 结束为 `Settled`，Ch0 的会话通知显示其复活时重新同步；主机不在为 `Offline`，仍显示镜像。
  - 终端：列表、运行票据、Attach 后由 core-reducer 的 `Terminal` 折叠帧；`NeedSnapshot` / `Rejected` 与重连后重新 Attach。画面交给第五步的 GPU 渲染器，此步 UniFFI 面不推送画面。
  - 推送 token 变化时向每个已连主机登记（HPKE 公钥 + kid），结果显示在主机卡片上。
- **UniFFI 面**：
  - `CockpitCore::start(data_dir, listener)` 进程内唯一（第二次 `AlreadyRunning`），自带 2 线程 tokio 运行时；调用立即返回，发起请求的调用返回票据，回答经 `on_answer(ticket, Answer)` 到达。ID 以文本过界：设备 ID 原样，会话 / 请求 / blob 为十六进制，格式错误为 `CoreError::Invalid`。
  - 打开的会话以差量 `SessionPatch` 告知：只带新增或变化的条目（以稳定 key 标识：消息 `m:<id>`，其他事件为其编码后的事件 key），顺序变了才带完整顺序；关闭后再打开从头完整告知。
  - 真实拨号器走 Tailnet：手机的 VPN 承载普通 TCP，地址解析后连 `COCKPIT_PORT`。
- **`PushCore`**（无需 `CockpitCore` 在跑）：`open_push(kid, ct)` 用 `hosts.db` 的密钥打开，kid 不符或解密失败为 `Sealed`；审批推送首次出现才显示，`ttl_secs = 0` 视为已过期；取消推送原样交出。`resolve_approval` 阻塞至多 20 s：有 `CockpitCore` 在跑就经它的链路（引擎新增 `ask_waiting`，回答直接交给等待者），主机未连则自己按 `hosts.db` 的地址逐个短连一次、只发这一个 Ch0 请求、得到回答即关闭；链路对端不是该主机即跳过。
- **测试**：store-sqlite 五个单元测试（版本拒绝 / 重建、镜像取大、去重过期等）；mobile-ffi 单元测试覆盖推送开启、重复、他人密钥、畸形输入、密钥持久，以及会话差量只带变化；新 e2e `engine`：主机问候、推送登记、创建并打开会话（历史后实时）、第二轮实时到达、3 MiB 上传哈希一致、Shutdown 后 `Settled`；断开主机后重启引擎从 `hosts.db` 认得主机、从 `mirror.db` 显示会话为 `Offline`；另一用例在私有 hc 上运行、Attach、输入回显并 Kill 终端。

### 2026-12-04 · 修复：块里的 blob 引用带上字节数；手机拉取 blob

- **问题**（P5 起潜伏）：`ImageRef`、`MediaRef` 与 `ResourceBody::Blob` 只有哈希，没有字节数。而 blob 存储按约定只交出与宣告大小完全一致的内容（炸弹防护），于是：worker 把提示里的附件读回给 Agent 时以上限 `MAX_ATTACHMENT` 作“大小”去取，必然失败，带图片的提示从未能送达 Agent；客户端也无从经 Bulk `Blob` 拉取 Agent 给的图片。没有测试走过这条路。
- **修法**（零兼容，契约已刷新）：三者都带 `size: u64`（解压后字节数，与 `BlobRef.size` 同名）；`ImageRef` 原来表示像素的 `size` 改名 `pixels`。worker 生成引用时记下字节数，读回附件时按引用的 `size` 精确取，超过 `MAX_ATTACHMENT` 直接拒绝而不读。
- **引擎**：新增 `fetch(host, ticket, hash, size)` → `Update::Fetched`：经 Bulk `Blob` 分块收齐，超出宣告大小即失败，收完核对大小与哈希；手机单个 blob 上限 64 MiB；链路断开时与上传一样回失败。UniFFI 面：`fetch_blob` / `on_blob`；`BlockView` 的图片、音频、内嵌资源带上 blob 与大小；`prompt` / `steer` / `create_session` 接受 `Attachment{blob, size, mime, name}`，按 MIME 成为图片、音频或内嵌文件块。
- **测试**：假 Agent 的 `echo` 把提示里的图片原样回显；e2e `engine` 上传 3 MiB → 以图片块提示 → Agent 收到并回显 → 会话里出现同一哈希与大小的图片 → 拉回的字节与上传的一致；以错误大小拉取被拒。

### 2026-12-04 · P7 第四步：Android 核心视图与锁屏审批

- **模块**：新增 `:ui`（设计系统，不依赖任何模块，也不做 I/O）：自有色彩 tokens（明暗两套，外加 Material 没有槽位的 live / dead / warning / diff 颜色）、Inter 与 JetBrains Mono（可变字体随包，OFL）、Lucide 图标（ISC，SVG 转 vector drawable，许可证随包于 `assets/licenses/`）、CommonMark（含 GFM 表格与删除线）渲染、代码块、审批卡片。根 `build.gradle.kts` 的模块图加入 `:ui`：feature 与 app 可依赖它。Compose 自带图标库已弃用，不引入。
- **`:core`**：仍是唯一接触 FFI 的模块，把 UniFFI 记录全部转成自己的 Kotlin 类型（`Host`、`SessionSummary`、`Approval`、`SessionState`、`Entry`、`Block`…），feature 看不到 FFI。`Cockpit` 进程单例：`hosts` / `inbox`（各主机会话按更新时间合并）/ `approvals` / `terminals` 为 `StateFlow`；发起请求的调用是挂起函数，按票据等待回答（回答先于登记到达时暂存，不丢）；打开的会话按引用计数，补丁按 key 折叠成整份 `SessionState`；blob 拉取带 32 MiB LRU 缓存。
- **视图**：底部导航三页（收件箱 / 终端 / 主机），会话页由收件箱或通知进入。
  - 收件箱：审批置顶（直接决定，Stale / 拒绝原因以 snackbar 告知），会话按存活、运行中、排队与待审批标注；跨所有已连主机搜索；新会话面板（主机、Agent、目录或新工作树 + 基准、首条提示）。
  - 会话：时间线倒序锚定底部；消息（用户气泡、Agent Markdown、来自其他会话）、思考折叠、工具调用（状态、输入、位置、内容、diff 着色）、计划清单、命令输出（只显示末 12 行，点开看全）、压缩、子 Agent、通知、图片（经 `fetch_blob` 拉取解码）与附件；阶段横幅（离线显示镜像、未运行可恢复、已删除、失败）。审批固定在输入框上方。输入框：图片 / 文件附件（先上传，全部完成才可发送，单个 32 MiB 上限）；运行中默认“引导”本轮，另有“排队为下一条”，并可停止本轮；菜单含中止、关闭 Agent、恢复、删除（二次确认）。
  - 终端：按主机列出、显示结束原因、新建与结束；打开终端的视图属第五步（GPU 终端），此步不放没有去处的入口。
  - 主机：添加 / 移除地址、路径与 RTT、Agent 与仓库、推送登记状态、未连上的地址与原因（版本不符提示两端升级）。
- **推送与锁屏审批**（全部在 `:core`）：
  - **偏差**：不用 google-services 插件与 `google-services.json`。Firebase 选项来自 Gradle 属性 `cockpit.firebase.{projectId, appId, apiKey, senderId}`（例如写在 `~/.gradle/gradle.properties`），编进 `BuildConfig`；四项缺任一即视为未配置：不初始化 Firebase、不登记推送，主机页说明此构建只能在应用打开时收到审批。理由：配置不进仓库，未配置的构建行为明确。
  - Firebase Messaging 26 弃用了 `getToken` / `onNewToken`，改用 `register()` 与 `onRegistered`：服务把最新 token 存在应用私有偏好里，`Cockpit` 启动时先交出已存的 token 再 `register()`；`onUnregistered` 清除并停止推送。
  - `PushService`：`kid` / `ct` 经 `PushCore.open_push` 打开（打不开只记日志）；审批推送首次出现才发通知（`setTimeoutAfter(ttl)`，锁屏仅显示私密版本），取消推送撤下对应通知。
  - 通知动作最多三个，按“允许一次、拒绝一次、总是允许、总是拒绝、其他”的顺序取；点击后 `DecisionReceiver` 立即把通知改为“正在发送”，并以唯一任务（同一请求重复点击保留先到的）入队 WorkManager Expedited 任务（`RUN_AS_NON_EXPEDITED_WORK_REQUEST`，需联网，指数退避 10 s 起）。`DecideWorker` 调 `PushCore.resolve_approval`：主机暂不可达则重试，过了 `expires_at` 即放弃并告知；成功、已在别处决定、被拒各自改写通知，10 s 后撤下。
  - 进行中的轮次：`Cockpit` 跟随收件箱，为每个运行中的会话发 promoted ongoing 通知（Android 16 起为 `ProgressStyle` Live Update），轮次结束即撤下；每条 10 分钟不刷新即超时，进程死后不会残留。
  - 首次启动请求通知权限；通知点开直达对应会话。
- **验证**：`assembleDebug ktlintCheck test`（含 Konsist 架构测试：feature 不碰存储、socket、HTTP）通过；警告即错误。真机验证见第六步。

### 2026-12-04 · 真机冒烟修复（Pixel 10a，WSL 主机）

- **主机名**：`PeerWelcome` 新增 `label`：主机报出 Tailnet 对它的称呼。此前欢迎只列“其他”主机，手机对直接连上的主机只能显示设备 ID。手机以主机自报的名称为准，地址仍沿用已知的或拨通的。协议改动，schema 哈希随之变化。
- **一台主机一条链路**：用户添加的地址若属于某台已知主机，该主机只经这个地址跟随，不再按欢迎里的地址另拨一路。此前同一主机会显示为“已连接”加一张一直“连接中”的地址卡。e2e `engine` 断线恢复后断言只有一台已连主机、没有未连上的地址；去掉修复后该断言超时失败。
- **键盘**：路径、命令与主机地址字段改用 `:ui` 的 `CodeKeyboard`（ASCII、不自动纠正、不自动大写），中文输入法打开时直接是拉丁布局，不会把路径拼成汉字。
- **布局**：底部导航只消费底部 inset，各页顶栏自行处理状态栏，标题不再压在状态栏下。
- **终端并入工具调用**：`EntryView::Terminal` 带上终端 ID。`:core` 的 `foldTerminals` 把被工具调用引用的终端移出时间线，按 ID 交给该工具调用，命令输出常显在卡片下方；没被引用的终端仍单独成行。此前同一条命令会显示两遍。单元测试 `FoldTerminalsTest`。
- **停止原因类型化**：`last_stop` 由字符串改为 `StopView` 枚举。正常结束（`EndTurn`）不再显示，其余各自本地化。
- **跟随最新条目**：时间线倒序，列表会钉住可见条目，新条目落在视野之外（键盘打开时最明显）。用户停在最新处时跟随新条目，滑走后不打扰，发送后回到最新处。
- **Agent 设置**：`SessionPatch.config` 携带会话的全部设置（模式、模型、思考强度、开关等，`ConfigView`），只在变化时发送。会话菜单的“Agent 设置”面板逐项修改（`set_choice` / `set_switch`），当前模式显示在副标题。没有这个入口，claude-agent-acp 默认的 `auto` 模式从不询问，手机上无法发起审批。单元测试覆盖“首次发送、未变不发、变化再发”。
- **审批记录说人话**：`PeerWelcome.you` 告诉对端它自己的设备 ID（又一次协议改动），引擎经 `on_hosts(…, me)` 交给应用。`EntryView::Decided` 改为 `choice`（Agent 给选项起的名字，从同一会话的 `ApprovalRequested` 查得）与 `kind`；无人选择时为空，显示“问题已撤回”。决定者显示为“本机”、主机名或“另一台设备”，不再显示裸设备 ID。e2e `engine` 断言手机得知自己的 ID；单元测试覆盖选项名与撤回。
- **横屏**：时间线、审批卡片、横幅与输入框的背景铺满两侧，内容避开刘海与侧边导航栏。
- **e2e 不再遗留进程**：Worker 按设计脱离 cockpitd 存活，测试结束时没有人关掉它们。本机累计了 570 个 `acp-worker` 与同数的假 Agent（约 185 MiB）。testkit 新增 `Scratch` 测试目录：析构时找出其下所有 `run/workers`，经 IPC 请每个存活 Worker 关闭并等到锁释放（Windows 上被锁的文件删不掉）；关不掉的 Worker 让测试失败。全部 e2e 用它；跑完一轮遗留为 0。
- **真机已验证**（Pixel 10a ↔ WSL 主机，直连约 10 ms）：添加主机；从应用新建 claude 会话；工具调用与输出；会话内切换模式到 Manual 后的允许与拒绝；主机停止后显示离线镜像，重启后 Worker 被重新发现、会话自动恢复；12 次旋转与 8 次切后台零崩溃。Firebase 锁屏推送待用户配置后验证；中英混输需人工验证（adb 注入的按键会被拼音输入法截走）。
- **待办**：存储 schema 不符时的提示 `cockpit reset-store` 尚无实现，`cockpit-cli` 仍是空壳。

### 2026-12-04 · P7 第五步：GPU 终端

- **新 L2 crate `term-render`**：把 `core_reducer::Screen` 画成像素，不知道 UniFFI 与 Android。`wgpu`、`vello_cpu`、`glifo`、`harfrust` 只许出现在它里面（`check-layers` 的受限表）。自带渲染线程 `term-render`：屏幕、预编辑、焦点、缩放与平移以消息进入，光标闪烁 600 ms，空闲时不出帧。
- **偏差：字体栈改为 `harfrust` 整形 + `vello_cpu`/`glifo` 光栅化**，不用 `rustybuzz` + `swash`。`swash` 0.2 只支持 COLRv0，画不出 Noto Color Emoji 的 COLRv1；它依赖的 `skrifa` 0.44 与 `glifo` 的 0.49 并存又违反 `multiple-versions = "deny"`。`harfrust` 是 rustybuzz 的后继（同一作者群，基于 `read-fonts`），锁 `=0.15.0` 与 `read-fonts =0.46.0` 对齐。轮廓、COLRv1、sbix 位图全部经 `glifo`；COLRv1 输出与无头 Edge 渲染逐像素对照一致。回退链与正文一致：JetBrains Mono（正体 / 斜体可变字体，`wght` 实例化 400 / 700，缺斜体字形时合成倾斜，缺粗体时 `FontEmbolden`）→ Symbols Nerd Font Mono（MIT，随包，许可证在 `assets/licenses/`）→ 系统字体。`FE0F` 要求彩色呈现时跳过随包字体。
- **系统字体**：Android 上 `AFontMatcher`（locale 取自 `LocaleList`，按粗细与斜体匹配 `monospace`），只接受能覆盖整个字素簇的结果；`AFont_getFontFilePath` + `AFont_getCollectionIndex` 交给 `read-fonts` 的 `from_index`，文件 `mmap`。整形与覆盖检查按字素簇进行，结果缓存。
- **单元格**：宽度由主机 `Cell.width` 决定；墨迹超出槽位 1 px 以上时等比缩小居中，否则只做平移对齐。框线：轻 / 重线、圆角、斜线、块元素、象限与 Powerline 分隔符（E0B0–E0B7）按单元格程序化绘制，保证相邻单元格无缝；双线与虚线交给字体。闪烁文字不做动画。
- **图集**：每种页面 `R8` 单色与 `RGBA` 彩色两类，按单元格宽度分档；空位 → 新页（上限取设备限制：边长至少 2048，单色 ≤ 4 页、彩色 ≤ 2 页）→ 淘汰本帧未用的最久未用槽位；本帧装不下的字形计为溢出并画成方框，诊断页显示统计。
- **“仅重绘脏行”的落实**：布局按行缓存（行内容与其用到的样式未变则不重建）；GPU 实例缓冲为每行固定一段区域，只改写变化的行与覆盖层（光标、预编辑）；CPU 路径只重画变化行所在的像素带。整帧仍提交（swapchain 无部分呈现可依赖），代价是一次实例化绘制。
- **视口**：矢量缩放时双指只改 GPU 变换，松手后按新字号重新光栅化；主机网格比视图宽时自动缩小字号直到放得下（最多放大到 3 倍、最小 4 px）；光标或预编辑移动时视口跟随。接管：`grid_for(视图尺寸)` 交给 `resize_terminal`（主机发 SIGWINCH）。
- **降级**：Vulkan → GLES → CPU。设备或 surface 创建失败、校验错误、未捕获错误或设备丢失都记为该后端失败并换下一个；运行中失败的后端在此视图内不再尝试，与设置里关闭的后端分开记，改字号不会让它复活。两者都不可用时渲染线程宣布 `Canvas`，应用改为显示它画出的整帧图片（预乘 RGBA），图集与布局与 GPU 完全相同。**偏差**：正文写“Compose Canvas 渲染器（同一 cell 数据）”；实际由同一 Rust 代码在 CPU 上光栅化后交给 Android `View` 绘制，保证三种后端像素一致，而不是在 Kotlin 里另写一套排版。测试 `the_gpu_draws_what_the_cpu_draws` 用无头适配器把同一屏（样式、颜色、下划线、框线、块、Powerline、Nerd 图标、中文、Emoji 含 ZWJ 家庭与国旗、光标）分别画在 GPU 与 CPU 上，逐像素差不超过 2；CI 的 Linux 任务装 Mesa lavapipe 并设 `COCKPIT_REQUIRE_GPU=1`，没有适配器即失败。
- **生命周期**：`detach_window` 阻塞到渲染线程丢弃 `wgpu::Surface`，`surfaceDestroyed` 里调用；回到前台只新建 surface，设备与图集页保留。`ANativeWindow` 经 JNI（`NativeWindows.acquire(Surface)`，mobile-ffi 唯一的 `unsafe`）取得，按 ID 交给 `TerminalView.attach_window`，未被接手的由 `release` 归还。
- **mobile-ffi**：`CockpitCore.open_terminal(host, term, settings, locales, listener)` 返回 `TerminalView`，同时附着终端；引擎的 `Update::Screen` 按 (主机, 终端) 路由给视图（core 只持有 `Weak`），屏幕不经 Kotlin。视图被关闭（Kotlin `close()`）即解除附着。随包字体由应用经 `set_terminal_fonts` 交一次。
- **按键**：`keys::encode` 按屏幕模式出字节：有传统序列的键用传统序列（应用光标键 SS3、带修饰的 `CSI 1;m X`、`CSI n ~`、F1–F12、Alt 前缀 ESC、Ctrl 控制字节）；开启 kitty“消歧”标志时，或传统序列表达不了的组合（Ctrl+Shift+字母、Ctrl+数字），改发 CSI u。**偏差**：正文写修饰键条“输出 CSI u”，实际仅在上述情况输出 CSI u，否则 bash / vim 等不认 kitty 协议的程序收不到 Ctrl+C。粘贴：换行转回车，去掉 ESC（粘贴内容无法提前结束括号），终端要求时加括号粘贴。
- **Android**：`:core` 的 `LiveTerminal` 包装视图（feature 仍看不到 FFI）；`:feature-terminal` 新增终端页，终端列表与新建后直接进入。`TerminalHostView`：`SurfaceView` 交给渲染器，降级到 CPU 时移除 `SurfaceView` 改画图片；自定义 `BaseInputConnection`（组合文本只显示为预编辑，提交才发送，编辑区只保存组合文本，无组合时的删除映射为退格 / Delete，硬件键经 `onKeyDown`），点按弹出键盘，双指缩放，拖动平移。键条：Esc、Tab、粘滞的 Ctrl / Alt / Shift（作用于下一个键）、方向键、Home / End / PgUp / PgDn、常用符号、粘贴。顶栏“接管”。“渲染”面板：后端、适配器、各后端失败原因、网格、单元格、图集与帧统计，字号（8–24 sp，持久化）与关闭 Vulkan / GLES 的开关（持久化，下次显示终端时生效）。主机解除附着的原因显示在终端上方。终端视图存放在 ViewModel 里，旋转不重新附着。`windowSoftInputMode=adjustResize`，键盘把键条顶起。
- **依赖**：`deny.toml` 为 gpu-allocator 的 `hashbrown` 0.16、naga 的 `rustc-hash` 1 与 `jni-sys` 0.3（只是转发到 0.4 的语义化版本兼容壳）加了带理由的跳过项；`flate2` 锁在 1.1.9，与 `png` 共用 `miniz_oxide` 0.8。
- **验证**：`term-render` 24 个测试、`mobile-ffi` 按键测试、workspace clippy（`-D warnings`）、`check-layers`、`cargo deny`、Android `assembleDebug ktlintCheck test`。真机验收见第六步。

### 2026-12-04 · P7 第六步：真机验收（Pixel 10a，Mali-G715，WSL 主机）

- **修复一：EGL surface 尺寸滞后**。GLES 上 EGL surface 要到下一次 swap 才采用新尺寸，附着或改尺寸后画的那一帧按旧尺寸上屏：键盘弹出时顶部出现 2 px 黑带，切换后端后终端空白。渲染器在附着与改尺寸后再补两帧（间隔 16 ms，`SETTLE_FRAMES`），补帧期间仍按需响应其他消息。Vulkan 与 CPU 不受影响，补帧只是多画两次。
- **修复二：键盘不请自来**。`TerminalHostView` 声明自己是文本编辑器，`adjustResize` 窗口每次重新获得焦点（关闭“渲染”面板、从后台回来）系统都会弹出键盘。现在只在用户点按终端或按 ⌨ 之后才算编辑器；窗口失去焦点时记下键盘当时是否开着，回来时照旧。
- **已验证**：
  - 混排：用户的 Powerline 提示符与 Nerd 图标、中文、Emoji（含国旗、`❤️`、ZWJ 家庭）、框线、块元素、粗体 / 斜体 / 波浪下划线 / 反色 / 暗淡 / 删除线、256 色与真彩色在 Vulkan、GLES、CPU 三种后端下画面一致。ZWJ 家庭显示为灰色剪影：与无头 Edge 用同一个 `NotoColorEmoji.ttf` 渲染的结果相同，是设备字体本身的设计。
  - 降级：关闭 Vulkan 后落到 GLES，两者都关闭后落到 CPU；“渲染”面板逐项写明原因；重新打开后回到 Vulkan。帧耗时（release 原生库）：Vulkan 约 1.7 ms，CPU 约 24.5 ms；debug 原生库的 CPU 帧约 165 ms，验收一律用 release 原生库。
  - 旋转与后台：在终端页旋转 12 次、切后台 8 次，进程不变，logcat 无崩溃；横屏布局正确。
  - 接管：网格按视图改为 63×50，字号随之放大，主机收到 SIGWINCH。
  - 输入（用户手动，adb 注入会被拼音输入法截走）：搜狗与 Gboard 中英混输、组合中与提交后的退格、粘滞 Ctrl + c 发出 `^C`、↑ 取历史、Esc / Tab、双指缩放与拖动平移，均正常。
- **观察**：主机上 herdr TUI 的镜像标签以 200×120 附着每个终端，手机新建的 80×24 终端随后显示为 200 列，手机自动缩小字号以放下整行。这是多客户端共享网格的预期行为，需要时用“接管”。
- **P7 遗留**：前台服务与国内私有 relay（见 P5/P6 记录）尚未实现；Firebase 锁屏推送待用户配置后验证；`cockpit reset-store` 尚无实现。

### 2026-12-05 · P7 收尾：前台服务、`cockpit reset-store`

- **国内私有 relay：不做**（用户决定）。P5/P6 记录里的这一项随之关闭；Tailnet 下的中继即 Tailscale DERP，是否自建由用户在 Tailnet 侧决定，Cockpit 不涉及。
- **前台服务 `LinkService`**（`:core` 的 `link` 包）：服务本身什么都不做，只让 Android 不冻结、不杀进程，core 的连接随之保持。何时保持由纯函数 `hold()` 决定（单元测试 `HoldTest`）：
  - 有轮次在活会话中进行，或有审批等待：一直保持。
  - 打开着会话或终端：应用在前台时保持；离开后再保持 30 分钟（通知倒计时），到时断开，回来时重连。
  - 没有主机、上述都不成立，或用户点了通知上的“断开”：不保持。“断开”持续到下次回到应用；从最近任务划掉应用视同“断开”。
  - 服务只在应用可见时启动（Android 不许后台启动前台服务）：需要保持的事一出现就启动，应用离开后继续运行。后台时才出现的需要被拒即记日志，由推送兜底。
  - 类型 `specialUse`（Android 14+，清单写明用途）：`dataSync` 在 Android 15 起有 24 小时内 6 小时的上限，`remoteMessaging` 不符合用途。通知渠道“主机连接”，系统把前台服务通知最低提到 LOW，静音、不弹出。
- **审批经自己的连接通知**（`LiveApprovals`）：应用不在前台时，经连接到达的审批按推送的同样样式发通知，所以未配置 Firebase 的构建在锁屏上也能审批；同一请求再经推送到达只替换、不再响铃；在任何地方决定后通知被撤下，从通知上决定的保留“发送中 / 已发送”的显示。主机页对未配置 Firebase 的说明随之改写。
- **`cockpitd` 独占数据目录**：启动时（碰任何库之前）取 `<root>/run/cockpitd.lock` 的 OS 锁（`ipc-local` 的 `RootLock`，与 worker 存活锁同一机制），第二个 cockpitd 或进行中的重置都会被拒。此前同一目录可以起两个 cockpitd。
- **`cockpit reset-store --root <dir> [--yes]`**（`cockpit-cli` 的第一个命令，二进制名 `cockpit`）：持有 `RootLock` 期间只读地找出本构建打不开的权威库（`StoreRoot::stale_stores`：版本或 schema 不符的 `sessions/<id>.db` 与 `host_push.db`），有 worker 仍在跑其中的会话则列出 pid 并拒绝；列出要删的库与原因，以及保留的工作区（worktree / snapshot 可能有未提交的工作），确认后（无终端时必须 `--yes`）连同 WAL 文件删除。`index.db` 是派生缓存，下次启动由 reconcile 去掉已删会话。没有过期库时什么都不做。会话日志的版本检查抽成 `check_build`，打开与只读探测共用。
- **手机端对应**：`hosts.db` 版本不符时 core 报 `CoreError::StaleHosts`，应用显示“数据来自另一个版本”页，说明会丢失的（已添加的主机、本机推送密钥）与不受影响的（主机上的会话与终端），用户点“重置并继续”才调用 `reset_hosts` 删除并重启 core。镜像库与推送去重库本就是派生数据，自动重建。
- **已验证**：真机上打开会话后服务启动，离开应用后通知显示倒计时；强制深度 Doze（`deviceidle force-idle`，模拟拔电）10 分钟，主机未见连接断开，服务仍在前台；“断开”立即停止服务并撤下通知，回到应用后重新启动；植入版本不符的 `hosts.db` 后显示重置页，重置后空白启动（测试前备份、测试后恢复了用户的主机列表）。测试：`HoldTest`、`RootLock` 互斥、`stale_stores` 只读列出与整体删除、`reset-store` 的删除 / 保留工作区 / cockpitd 运行时拒绝 / worker 运行时拒绝、`StaleHosts` 识别与重置。
- **用户已验证**：未配置 Firebase 的构建，Manual 模式下 claude 写文件的审批在应用退到后台后经连接送达，锁屏弹出带“允许 / 拒绝”的通知。

### 2026-12-05 · 去掉推送链路：常驻连接与心跳节奏

- **用户决定**：不用 Firebase 或任何第三方推送服务。别人下载发布的 APK 不需要自己配置任何推送凭据，代价是手机常驻一个前台服务通知。FCM、push-relay 与整条推送链路删除，正文 §0、§1、§3、§4、§6、§7、§9 与阶段表随之改写；上面各条记录里关于推送的内容保留为历史。
- **删除**：crate `push-relay`、`push-client`、`push-seal`；`core-schema::push`、`PUSH_SCHEMA_HASH` 与它的契约；`PushSink` 端口；`PeerRole::Relay`、`[tailnet] push_tag`（写了即按未知键报错）、`PUSH_PORT`；Ch0 的 `RegisterPush` 与 `Reply::Registered`；主机的 `host_push.db` 与 `StaleStore`（重置只剩会话分库，`Stale` 直接带 `session`）；手机的推送密钥、`push_dedup.db`、`PushCore`、引擎的 `ask_waiting`（只有推送用它）；Android 的 Firebase 依赖与 `BuildConfig` 字段、`PushService`、主机卡片的推送状态。`deny.toml` 去掉只因 FCM 的 TLS 栈存在的例外（`CDLA-Permissive-2.0`、`getrandom@0.2`、`jni-sys@0.3`），工作区去掉 `chacha20poly1305` 与 `curve25519-dalek`。`HOSTS_DB_VERSION` 升到 2（推送密钥表与主机清单的 `role` 列去掉），旧库走已有的“重置并继续”。
- **角色**：只剩 `Host` 与 `Client`。带主机 Tag 即为主机，不再有“两个 Tag 都带则无角色”的判定；其他 Tag 仍无角色。
- **常驻连接**（取代“有事才保持、离开 30 分钟后断开”）：`hold()` 只看有没有主机和用户是否点了“断开”。通知列出主机数，以及进行中的轮次与待决审批（有才显示）；没有倒计时。从最近任务划掉应用不再视同“断开”。
  - 服务 `START_STICKY`：系统结束进程后重启服务，服务自己 `Cockpit.boot`；`hosts.db` 来自旧版本时只能由应用重置，服务停下且不再恢复。服务一启动就先以“正在连接主机…”进入前台（Android 要求立即给通知；原实现在 hold 已结束时不调用 `startForeground` 就停，存在超时崩溃的风险），core 报告主机清单之后（`HostsState.loaded`）才决定保持或停止。
  - 重启设备与更新应用：`BootReceiver` 收 `BOOT_COMPLETED` / `MY_PACKAGE_REPLACED`（Android 允许从这两个广播启动前台服务，`specialUse` 不在 Android 15 的启动限制类型里），按应用私有偏好 `links.kept`（每次决定时写入）恢复，用户“断开”过则不恢复。
  - 应用显示的会话与终端计数（`Views`）只为旧的保持策略存在，随之删除；`LiveTerminal` 回到单参构造。
- **锁屏决议**：`DecideWorker` 经 `Cockpit.boot` 取得 core（进程不在时由它启动），至多等 20 s 该主机连上，再经 core 发出决议；等不到即 WorkManager 退避重试，直至过期。
- **偏差：待决审批随连接整体同步**。正文原先只有逐条的 `Approval` / `Cancel`，客户端连接断开即丢弃该主机的审批、重连后逐条重收。审批只经连接送达以后，这会让断线重连撤下锁屏通知再重新响铃。现在：主机在客户端连接时（`Sessions` 之后）发 `Notice::Approvals(全部待决)`；引擎断线时保留该主机的审批，收到 `Approvals` 时整体替换，只有不再跟随该主机时才丢弃。`LiveApprovals` 每个请求只发一次通知，到期由通知自己撤下，不再需要 `setOnlyAlertOnce`。
- **偏差：主机清单不变不重发 welcome**。原实现 roster 每变一次就向所有对端重发 `PeerWelcome`，所以一台手机离开时其他手机都会收到一次。改为只在主机清单变化时重发。network e2e 原本断言“其他手机什么都没收到”，但只看推送登记时顺带收集的通知，实际没生效；改成在 300 ms 内读不到任何帧。
- **心跳节奏**（选定方案时一并说定的“延长后台心跳”）：新保留长度字 `0xFFFF_FFFB` + u32 BE 毫秒（0 = 各用自己的），`Transport::pace(Option<Duration>)`。监督者收到本侧或对端的节奏后改用它，范围夹在本侧默认心跳与 `PACE_MAX`（300 s）之间：对端只能让本侧放慢，不能加快。引擎 `set_away`：应用不在前台时全部连接用 `AWAY_PACE`（120 s），之后新建的连接一建立就用；回到前台恢复默认。Kotlin 侧由 `Presences.visible` 驱动 `CockpitCore.set_foreground`。内存传输记录最近一次节奏供测试断言。
- **测试**：net-tailscale 新增节奏双向生效、上下限与恢复默认，wire 往返覆盖 pace（含超出 u32 毫秒）；新 testkit 测试 `phone_engine`（脚本化主机）：断线重连期间审批不变、重连后按主机清单替换（把旧逻辑放回时失败）；离开前台时现有与新建连接都被放慢、回来后恢复。删除推送相关测试：store 的推送注册与去重、net 的 relay、e2e `push`，approvals 与 network e2e 去掉推送断言。`HoldTest` 改为两例。
- **Android lint**：`app_name` 标为不翻译（品牌名），lint 由此无错误；缺应用图标与 `dataExtractionRules` 两条警告照旧。
- **真机已验证**（Pixel 10a ↔ WSL 主机）：
  - 旧版 `hosts.db` 显示重置页（重置前已备份），重置后重新添加主机，直连。
  - 静默常驻通知“保持与 1 台主机的连接”。
  - 后台 4 分钟以上连接不断，主机侧 `ss` 显示约每 120 s 才收到一次；回到前台恢复 15 s。
  - `kill -9` 进程后服务 5 s 内由 `START_STICKY` 重启，连接恢复，并沿用 120 s 节奏。
  - 应用关闭时覆盖安装，`MY_PACKAGE_REPLACED` 恢复服务与连接；点了“断开”后再覆盖安装则不恢复，打开应用即重连。
  - “断开”立即停止服务；约 35 s 后 Android 冻结缓存进程，连接由手机一侧关闭（主机记“closed by the peer”）。core 不另行主动断开，依赖系统冻结。
  - 锁屏审批出现后重启 cockpitd：重连后通知仍是同一条记录、`when` 不变（未撤下、未再响铃）；从锁屏“允许”后通知显示“已发送”并消失，会话日志记有该设备的 `ApprovalResolved`（allow-once），命令执行完成。
  - 未验证：真实重启手机后的 `BOOT_COMPLETED`（shell 发不了受保护广播；与 `MY_PACKAGE_REPLACED` 走同一接收器与同一判断）。

### 2026-12-05 · P8 第一步：屏幕协议、cockpitd 屏幕 actor、Sunshine 接入与 `cockpit screen setup`

- **用户决定：Sunshine + Virtual Display Driver（VDD）**，不用 Apollo。本机装的是 Sunshine 2026.914；Apollo 能建虚拟屏，但自 2025-08 起没有发布；Sunshine 活跃但自己不能建虚拟屏。VDD（VirtualDrivers/Virtual-Display-Driver，MIT，持续发布）提供虚拟显示器，cockpitd 按手机的尺寸与刷新率建一块、只显示它，结束即移除。正文 §8 的“Apollo/Sunshine REST 建虚拟屏”随之改为“VDD 建虚拟屏 + Sunshine 串流”。
- **偏差：远程桌面只在 Windows 主机**。Sunshine + VDD 只有 Windows 版；Linux 主机对屏幕请求回 `Refused`，说明原因。用户确认 Linux 主机没有桌面，不做 Linux 的远程桌面（若以后有，可走 Sunshine + wlroots headless 输出，手机端与 Ch0 不变）。
- **Ch0**：`ScreenStart{width, height, fps}` → `Reply::Screen{port}`（Sunshine 的 HTTP 端口）；`ScreenPair{pin}` → `Done`；`ScreenStop` → `Done`。同一时刻一块屏、属于启动它的客户端：别的客户端被拒、它的 `ScreenStop` 什么也不做；持有者再次 `ScreenStart` 即按新尺寸重建；持有者的连接断开即撤屏；cockpitd 启动时先撤掉上次留下的屏。PIN 由 cockpitd 先检查（四位数字）再交给 Sunshine。
- **`ScreenBackend` 端口**改为 `start(ScreenRequest) -> Screen{port}`、`pair(pin, name, addrs)`、`stop()`；原先的 `ScreenSession{id, https_port, rtsp_port, udp_ports}` 删除（一次一块屏，端口由手机按 Sunshine 的规则从基端口推出）。cockpitd 只经 `screen::Screens`（一个串行执行调用的 actor）碰后端，`Daemon::with_screen` 注入，daemon 不随后端泛型化。
- **配对按地址**：Sunshine 当前的 `POST /api/pin` 要求 `pairing_id`，`GET /api/pin` 列出待配对请求及其来源地址。cockpitd 只为来自请求手机 Tailscale 地址（含 IPv4 映射写法）的那条输入 PIN，最多等 20 s；不再取“最新一条”。程序发出的请求不带 `Origin` / `Referer`，Sunshine 不要求 CSRF 令牌。
- **`screen-sunshine`**：
  - HTTP/1.1 一次一连接，TLS **钉死 Sunshine 自己的证书**：Sunshine 的证书自签、不含主机名，任何 CA 或名称校验都过不了；这里只接受与 setup 复制来的证书逐字节相同、且能证明持有私钥的服务器，其余一律拒绝（不是关掉校验）。
  - TLS 用 rustls + aws-lc-rs：rustls 0.23.48 起 ring 提供者被标为弃用（无后量子），aws-lc-rs 是维护中的提供者，在 Windows MSVC 上无需额外工具即可构建，`cargo deny` 通过。
  - 虚拟屏抽象为 `VirtualScreen{show, hide}`；只有 Sunshine 以 Cockpit 的账户应答之后才建屏。
- **Sunshine 的端口**：`SUNSHINE_PORT` 27340（HTTP；HTTPS −5、Web +1、RTSP +21、UDP +9..+11）。Sunshine 的默认 47984–48010 落在本机 WSL 镜像网络为自己保留、却不出现在 `netsh … excludedportrange` 里的 44620–48715 中：Sunshine 启动即报 “Couldn't bind RTSP server to port [48010]”，Web API 也不应答。
- **`cockpit screen setup --root <dir>`**（Windows，管理员运行一次，重装 Sunshine 后再运行）：先写 `sunshine.conf`（`port`、`origin_web_ui_allowed = pc`；只替换这两个键、其余原样保留，无权限时在动任何东西之前失败）→ 停服务 → `sunshine --creds` 设一个随机密码的 `cockpit` 账户 → 把账户（Unix 下 0600）与 Sunshine 的公钥证书放进 `<root>/screen/` → 把 Sunshine 的两条防火墙规则收窄到 Tailnet（`100.64.0.0/10`、`fd7a:115c:a1e0::/48`）→ 启服务并等它以该账户应答（它会先花几分钟试编码器）。cockpitd 从不创建或改动 Sunshine 的账户与配置；没有 setup 留下的文件时，屏幕请求以“run `cockpit screen setup`”被拒。
- **测试**：e2e `screen`（真 cockpitd + 假后端）：一台持有、另一台被拒且停不掉、断线撤屏后另一台可用、重建、PIN 格式、未配对失败、无后端的主机拒绝；删掉断线撤屏的那行时失败。`screen-sunshine` 对真 TLS 上的假 Sunshine：钉死证书（换证书即拒、不发任何请求）、401 / 307 提示 setup、未 setup 不尝试、按地址选中配对且请求体正确、等不到与被拒绝。另有 HTTP 解析（长度、分块、读到关闭、各种损坏）与配置改写（就地替换、幂等、保留注释）的单元测试。
- **待做**：VDD 的 Windows 实现（等驱动装好后在真机上确认管道与显示拓扑的行为）、cockpitd 在 Windows 上装配后端、手机端 Moonlight 核心与界面、DERP 下的画质预设。

### 2026-12-10 · P8 第二步：虚拟显示器放在主机屏幕旁边（screen-vdd）、setup 让 Sunshine 只采集它

- **事故与教训**：第一版设想“虚拟屏成为唯一显示器”。在用户的笔记本（Intel UHD 驱动 2560x1440@240 内屏，RTX 4060 混合）上试 `SetDisplayConfig(SDC_TOPOLOGY_EXTERNAL)` 切到只有虚拟屏后，切回内屏的各种方式（`TOPOLOGY_INTERNAL`/`EXTEND`/`CLONE`/数据库当前）都返回 31，内屏黑屏；之后重启 Intel 适配器又使其停在 Code 43、内屏落到 Microsoft Basic Display（64 Hz），最终靠 Win+Ctrl+Shift+B 与重启恢复。
- **用户决定：串流时主机屏幕保持点亮**，虚拟显示器放在旁边（扩展），手机只看到虚拟显示器；需要远程操作的窗口由用户移到虚拟屏上。正文 §8 随之改写。
- **VDD 的实测行为**（驱动 26.12.3，24.12.24 同样）：
  - 管道命令 `SETDISPLAYCOUNT` / `RELOAD_DRIVER` 的“重载”方式是让 UMDF 宿主进程崩溃重启（系统日志 10111）；短时间内约 6 次后 Windows 禁用设备（10112）。故**不能每次会话增删显示器**：虚拟显示器常驻连接，平时不在桌面上。
  - 驱动只在启动时读 `C:\VirtualDisplayDriver\vdd_settings.xml` 的模式表（每个 `<resolution>` × 自身与全局刷新率）。手机尺寸不在表中时，cockpitd 在原文件上**只插入**这一项（注释与其余设置原样）并重载一次（崩溃一次，约 4 s 恢复）；之后同尺寸不再重载。
  - 重载后虚拟显示器的 GDI 名会变（DISPLAY9 → DISPLAY10 → DISPLAY11），每次按显示器设备路径中的硬件 ID `MTT1337` 重新找。
- **`screen-vdd`（L2）**：
  - 上桌：`QueryDisplayConfig(QDC_ALL_PATHS)`，现有活动路径**原样**传回，再加一条虚拟显示器的路径（空闲源、模式索引置无效），先 `SDC_VALIDATE` 通过才 `SDC_APPLY | SDC_SAVE_TO_DATABASE`。`ChangeDisplaySettingsEx` 不能让此显示器上桌（返回 -1）。
  - 尺寸、刷新率与下桌：只对虚拟显示器自己的 GDI 设备调用 `ChangeDisplaySettingsEx`。
  - 每次改动前后比较主机自己的屏幕（适配器、目标、分辨率、位置、刷新率）；任何不同即把虚拟显示器撤下并报错。不触碰任何其他显示器、不重启任何适配器。
  - `VirtualScreen` 端口移入 `core-ports`，`screen-sunshine` 与 `screen-vdd` 互不依赖，由 cockpitd（Windows）装配。
- **Sunshine 只采集虚拟显示器**：Sunshine 以稳定的 `device_id`（由 EDID 与设备实例 ID 生成）识别显示器，不随 GDI 名变化。没有列出显示器的 API，但 Sunshine 启动约 10 s 内把显示器列表写入日志。`cockpit screen setup` 因此：虚拟显示器上桌 → 启动 Sunshine、从日志读出 EDID 厂商为 `MTT` 的那一项 → 停 Sunshine、写 `output_name = {id}` → 虚拟显示器下桌（无论成败）。另写 `dd_configuration_option = disabled`，Sunshine 自己不改显示布局。不自行复算 Sunshine 的 id 算法，以免与其内部实现耦合。
- **真机验证**（用户笔记本，每一步后核对内屏仍为 2560x1440@240、缩放不变）：`screen-vdd` 的忽略测试（`cargo test -p screen-vdd -- --ignored`）在 1920x1080@60、2424x1080@60、新尺寸 2400x1080@120（触发一次重载）间切换后下桌，内屏全程不变；`cockpit screen setup` 全程通过，Sunshine 以 `output_name` 启动，在虚拟显示器不在桌面时仍找到 QSV 的 H.264/HEVC 编码器，约 30 s 就绪。
- **依赖**：`serde_json` 升到 1.0.157（RUSTSEC-2026-0649），`serde` 1.0.229 被撤回，锁到 1.0.230。
- **待做**：手机端 Moonlight 核心与界面；串流时 Sunshine 确实只采集虚拟显示器的端到端确认；DERP 下的画质预设。

### 2026-12-10 · P8 第三步：手机端 Moonlight 核心与远程桌面界面

- **`:moonlight-bridge`**：moonlight-common-c `ff76040`、enet（cgutman）`dc2b340`、nanors `a9b1636` 只引入构建用到的文件，逐字节与上游一致（`cpp/moonlight-common-c/UPSTREAM.md`）。旧应用的预编译 OpenSSL 换成源码构建的 TF-PSA-Crypto 1.3.0（moonlight-common-c 的 `USE_PSA_CRYPTO`），Opus 1.5.2 同样源码构建；AGP 用 CMake 4.1.2（CI 的 sdkmanager 一并安装）。上游与胶水都以 `-Werror` 编译。旧应用的 `com.limelight` Java 全部不要，JNI 胶水与 Kotlin 重写在 `dev.wianger.cockpit.moonlight` 下；配对不用 BouncyCastle（AndroidKeyStore 生成 RSA 2048 与自签证书），HTTP 不用 OkHttp。
- **许可**：链接 moonlight-common-c（GPL-3.0），`apps/android/` 因此以 GPL-3.0 分发（`apps/android/LICENSE`、`NOTICE`），同旧 `app/`。
- **协议**：`Welcome` 增加 `desktop`；手机 FFI 增加 `screen_start/pair/stop` 与 `Answer::Screen{port}`，主机卡片在 `linked && desktop` 时出现“桌面”。
- **与正文的偏离**：
  - 正文原写“向 Sunshine 下发无 FEC”：Sunshine 的 `fec_percentage` 是全局配置、只在启动时读，按会话改动意味着每次重启 Sunshine（并重跑约 30 s 的编码器探测），故不做；DERP 下只降帧率与码率。
  - 正文原写“RTT 飙升时通知客户端降档”：降档需要重新 launch，会断开画面；改为提示，由用户决定。
  - 输入只做触摸直通（不做鼠标模拟）：Windows 的触摸手势与手机的使用方式一致，也省去一套指针加速与手势状态机。主机不支持触摸事件时拒绝开始，而不是悄悄退化。
- **测试**：e2e `the_engine_asks_for_the_desktop`（手机引擎经真 cockpitd 到假屏幕后端的 start/pair/stop）；`PairingTest` 对一个实现 Sunshine 一侧的假主机走完整配对（正确 PIN、错误 PIN 后解除配对、冒充者签名、旧代际、忙）；`WireTest` 覆盖应答解析与按键映射。
- **真机验证**（Pixel 10a 经 FlClash tsnet 直连用户笔记本；Windows 节点由用户打上 `tag:cockpit-host`）：
  - 首次打开：手机生成 PIN、主机代填，配对完成；串流 HEVC 2424x1080@60（`c2.exynos.hevc.decoder`），连上后 800 ms 出第一帧。Sunshine 采集 2424x1080@60 的虚拟显示器（位于 x=2560），内屏始终 2560x1440@240。
  - 触摸点开开始菜单；拼音输入法候选上屏后“notepad”与“你好”原样到达主机搜索框（UTF-8 文本）；退格、Esc 作为按键生效；返回手势先收起键盘、不离开桌面。
  - 关闭、或按 Home 退到后台：停流、`/cancel`、虚拟显示器下桌，内屏不变。第二次打开无需配对，点按到出画 6.8 s，其中约 5 s 是 Sunshine 在 launch 时重新探测编码器。
  - 经中继的预设未在真机上走到（手机到主机始终直连），由单元测试覆盖路径到预设的选择。
- **真机上发现并修正**：
  - Android 默认禁止明文 HTTP，而配对与 HTTPS 端口发现只能走明文：`:moonlight-bridge` 的清单允许明文（网络安全配置无法按 Tailnet 地址段放行；应用其余流量都走 Rust 自己的套接字）。
  - TLS 1.3 下 Conscrypt 用 Keystore 密钥做 RSA-PSS 签名时，自己填充、再请密钥做裸 RSA：客户端密钥加上 `PURPOSE_DECRYPT` 与 `ENCRYPTION_PADDING_NONE`。
  - `HttpURLConnection` 把读完的连接留在 keep-alive 池里，而 Sunshine 的 HTTPS 一直服务这条闲置连接、不再接受新的，此后任何 HTTPS 握手都挂起（直到重启 Sunshine）：每个请求带 `Connection: close`。
  - 键盘改为覆盖画面底部（不再整体缩小画面），键盘按钮按输入法实际可见与否切换；错误页的“返回”在黑底上改为白色。

### 2026-12-10 · P8 收尾：桌面只走直连（用户决定）

- **实测 DERP 撑不住桌面**（用防火墙临时禁止 Windows 上 tailscaled 的 UDP，强制所有对端走 DERP，测完删除规则）：Windows ↔ WSL 经 DERP nue 吞吐约 10.8 KB/s；手机 ↔ 主机经 DERP sfo，4 Mbps 与 1.5 Mbps 都在关键帧上整段丢帧（`Waiting for IDR` 不止），600 kbps 时连 RTSP 握手都失败；串流期间 Ch0 往返从约 350 ms 升到 1349 ms，会拖慢审批。
- **用户决定：完全不使用中继，完全依赖 Tailscale**。正文 §8 与 P8 验收随之改写：
  - cockpitd 只对路径为 `Direct` 的客户端执行 `ScreenStart`（中继或未知都以“只走直连”拒绝）；`roster` 报告某客户端路径不再直连时，它持有的屏立即撤下。`Screens` 的调用在发出时就进入 actor 队列，撤屏不会被尚在途中的开屏越过。
  - 手机：主机卡片上的“桌面”在非直连时禁用并注明“桌面只在直连时可用”；打开前再确认一次路径；串流中路径转为中继即停流，显示中继承载不了画面、直连后可重试。中继预设与“经中继”提示删除。
  - 原“DERP 下切到无 FEC 低码率预设”的偏离记录作废。
- **测试**：e2e `the_screen_streams_over_a_direct_path_only`：中继与未知路径被拒且后端未被调用；直连开屏后路径转为中继即撤屏（去掉撤屏那行时失败）。其余 screen 与 engine e2e 改为给手机直连路径。
- **真机**（每次核对内屏 2560x1440@240）：
  - 串流中强杀应用：Ch0 断开，约 1 s 内虚拟显示器下桌。
  - 串流中把路径切到 DERP：手机停流并显示原因，虚拟显示器下桌；主机卡片“桌面”禁用、点按无反应。删除规则约 3 s 后恢复直连，再打开 700–800 ms 出第一帧。
  - 直连串流且画面持续变化时，Windows 到手机的 Tailscale 往返 6–23 ms（空闲时 8–103 ms），零丢帧：Ch0 不受拖累。
- **主机端测量脚本的教训**：虚拟显示器每次重载后 GDI 名会变（本次为 DISPLAY11 → DISPLAY13），核对显示器须枚举全部，不能写死名字。

### 2026-12-10 · P9 第一步：desktop-tui 的数据层、模型与界面骨架

- **worker 客户端共用**：hello、请求/回复配对与可取消安全的帧读取从 cockpitd 的 `link` 移入 `ipc_local::worker`；cockpitd 只留仲裁订阅与分拣，desktop-tui 用同一客户端。
- **主机 ID 文件归 `StoreRoot`**：`<root>/host` 的读写从 cockpitd 移到 store-sqlite（`StoreRoot::host` / `keep_host`），desktop-tui 读它为审批署名而不依赖 cockpitd；从未上过 Tailnet 的主机在桌面上审批会被说明原因并拒绝。
- **偏离：会话列表不读 `index.db`**。正文原写直接读 `index.db`，但 cockpitd 启动时遇到旧版本索引会删除重建，读它会让列表恰在 cockpitd 重启时清空，违背本阶段验收。改为每秒扫描 `sessions/` 与 `run/workers/`：新日志读全并归约，存活 worker 从已读到的最后一条持久事件续订，日志删除即移出；`index.db` 留给搜索。
- **feed**：worker 退出显示“stopped”，历史保留；实时文本对不上（`NeedSnapshot`）即重订阅，与手机一致；同一问题只报一次，下次扫描重试。
- **键位**：Tab 在会话/时间线/输入间轮转；输入框 Enter 发送（有运行中的 turn 时为 steer，Alt+Enter 排队为下一条 prompt）、Shift+Enter（支持 Kitty 键盘增强的终端）或 Ctrl+J 换行；Ctrl+C 停止运行中的 turn；有待审批时 Alt+1–9 决定，焦点不在输入框时数字键即可；时间线 Enter 展开/折叠工具调用、终端与思考，`y` 结构化复制（OSC 52，SSH 下也能进剪贴板）；Ctrl+Q 退出。
- **验收测试** `e2e desktop`（真 cockpitd、worker 与假 Agent）：桌面在 cockpitd 被杀期间照常提示、收到并决定审批；其间新起的会话照样出现并可操作；cockpitd 重启后桌面继续跟随；worker 被杀后历史仍在。另一例在没有 cockpitd 也没有 worker 时读出完整历史。连跑 80 次时曾见一例失败：首条 prompt 早于 Agent 就绪时 worker 正确地回 `PromptQueued`，测试改为两者都接受。
- **界面测试**（ratatui `TestBackend`）：审批面板与数字键/Alt 数字键、steer 与排队、空闲时 prompt、会话排序（待审批 → 运行中 → 最近活动）、工具调用折叠与结构化复制、实时文本失步即重订阅、宽字符按显示宽度换行。输入框按字素编辑、按显示宽度折行与上下移动。
- **真机冒烟**（WSL，tmux 中运行）：两个 worker、中文输入、审批经 Alt+1 决定后显示所选项的标签与决定者、worker 被杀后会话标为 stopped 且输入框说明无 worker。
- **P9 余下**：Markdown 渲染、tree-sitter 增量高亮、并排/内联 diff、Shell 窗格（进程内 term-vt + term-herdr）、搜索（只读 `index.db`）。

### 2026-12-10 · P9 第二步：Markdown、增量高亮与 diff

- **Markdown**（pulldown-cmark）：标题、强调、删除线、行内代码、链接（文字后附目标）、有序/无序/任务列表的悬挂缩进与嵌套、引用竖线、分隔线、表格（放得下按列对齐，放不下逐行折行）、围栏代码（语言标签 + 竖条、按字素硬折行、保留空白）。正文按词折行，断行处的空格丢弃。
- **tree-sitter 增量高亮**：15 种语言（Rust、Python、JavaScript、TypeScript、TSX、Go、Bash、JSON、TOML、YAML、C、C++、Java、HTML、CSS）的语法与高亮查询各编译一次；TypeScript 与 C++ 的查询按语法的设计叠加在 JavaScript 与 C 之上。Agent 流式写出的代码块以“消息/块/第几段代码”为键保留语法树，新文本以 `InputEdit` 告知旧树后增量重解析；测试逐字增长一段代码，结果与一次性解析完全相同。嵌套捕获取最内层、同范围取第一个模式（与 tree-sitter-highlight 一致）；颜色只用终端 16 色，随用户的配色。
- **偏离：Kotlin 不高亮**。兼容当前 tree-sitter 的 `tree-sitter-kotlin-ng` 不带高亮查询（上游仓库也没有），能带查询的 `tree-sitter-kotlin` 绑死 tree-sitter < 0.23；Kotlin 代码按纯文本显示，不自写查询。
- **diff**：解析统一格式补丁（有无 `diff --git` 头都可）；窄于 120 列内联、宽则并排；行号槽、增删底色；成对的删/增行按 Unicode 词比较，只突出变化的词（相似度低于 40% 视为重写，不逐词比较）；每个 hunk 的旧侧与新侧各自整体高亮后按行映射回去，跨行的语法结构也着色正确。
- **绘制缓存** `Painter`：每个时间线条目的版面按（条目本身、宽度、折叠状态）缓存，条目变化才重排；本帧未绘制的条目与代码块语法树随即丢弃。


### 2026-12-10 · P9 第三步：Shell 窗格

- **按键编码共用**：按键 + 修饰键 + 屏幕模式 → 字节的编码器从 mobile-ffi 移入 `core_reducer::keys`（连同测试）；mobile-ffi 只留 UniFFI 类型并转换，手机与桌面同一套编码。
- **终端窗格**：Ctrl+T 在 Agent 与终端之间切换。左栏列出 herdr 的全部终端（运行中/已结束及退出原因与退出码）与“新 shell”；Enter 观看所选终端或在当前目录起一个 shell。观看时除 Ctrl+] 外的按键全部交给程序（按其屏幕的光标键、括号粘贴、Kitty 模式编码），粘贴同样按括号粘贴模式。终端结束后窗格保留最后画面并注明原因，焦点回到列表；已结束的终端不能再观看。
- **分层**：`shells`（I/O）跟随 `TerminalRuntime::events`（断开后 1 s 起指数退避重试，最长 30 s），同一时刻附着一个终端，输入与改尺寸经其泵任务发出；`model` 只持有终端列表与当前屏幕的 `TermSnapshot`；`term-vt` 引擎不是 `Send`，留在主循环里，输出到达只喂给引擎，绘制前才取快照，主循环把事件合并到每帧（最多 60 帧/秒）。窗格尺寸变化时终端随之改尺寸。
- **偏离：hc 路径由桌面自读**。L3 之间不得互相依赖，桌面不能复用 cockpitd 的 `Config`；它只读 `<root>/cockpit.toml` 的 `[terminal] hc`（缺省 `PATH` 上的 `hc`），其余键不检查，严格校验仍归 cockpitd。两者因此连到同一 herdr 会话。
- **测试**：假运行时覆盖起 shell、输入、Ctrl+] 离开、终端结束；单元测试覆盖按屏幕模式编码与逐格绘制（宽字符、放不下即截断）；真 hc 测试从桌面的按键起 shell、输入命令、重新附着后画面完整。

### 2026-12-10 · P9 第四步：搜索；P9 完成

- **只读搜索 `index.db`**：`store_sqlite::search_index` 以读者身份（读写打开 + `query_only`，与 cockpitd 共享 WAL，不建文件）每次搜索重新打开索引：cockpitd 可能随时删库重建，常开的句柄会一直读到已删除的旧文件。没有索引或索引属于别的版本时如实说明“尚无索引，由 cockpitd 建立”，不自己建。语义与 cockpitd 的搜索相同（§附 FTS：trigram 缩小候选 + `LIKE` 落实字面、仅 ASCII 大小写不敏感）。
- **界面**：Ctrl+F 在右侧打开搜索框与结果；每次改动查询即重搜（在阻塞线程上），旧查询的迟到结果丢弃；结果显示会话标题与片段并标出命中；Enter 打开所在会话并把时间线光标放在该消息上；Esc 关闭。查询只有一行，粘贴的换行折成空格。
- **顺带修正**：终端窗格里 Ctrl+C 不再取消 Agent 会话的当前 turn（只在 Agent 窗格生效）。
- **验收**：e2e 中 cockpitd 被杀、重启期间桌面持续刷新并审批（第一步起即通过）；重启后的 cockpitd 写入索引，桌面不经 cockpitd 即可搜到新回答。P9 全部条目完成。

### 2026-12-10 · P10 第一步：`cockpit service`、`cockpit update`

- **`cockpit service install --root <dir>` / `uninstall` / `status`**（移植 `host/src/service.ts`，只留 Linux 与 Windows，不要管理员权限）：
  - Linux：systemd 用户单元 `cockpitd.service`，`Restart=on-failure`，`PATH` 取安装时的值（Agent 与 hc 要能找到）。**`KillMode=process`**：缺省的 `control-group` 停止或重启 cockpitd 时会连同 cgroup 里它拉起的 worker 与 Agent 一起杀掉（用临时单元对照验证：`process` 下子进程存活，`control-group` 下被杀），违背 §6“worker 独立于 cockpitd”。
  - Windows：按当前用户的计划任务 `cockpitd`，登录时启动，在 `conhost --headless` 里运行（无窗口），`--log <root>/logs/cockpitd.log`。触发器与主体都写明用户：不写用户的登录触发器要管理员（旧实现因此其实一直落到 HKCU Run 键）。**实测**：结束计划任务只结束它自己的进程 `conhost`，cockpitd 照常运行；任务的作业对象不许脱离（`CREATE_BREAKAWAY_FROM_JOB` 被拒），但结束任务也不杀作业里的进程。所以停止 cockpitd 要结束 cockpitd 本身：根锁旁新增 `run/cockpitd.holder`（`<pid> <程序名>`，Windows 的锁是强制锁，不能写进锁文件），只在锁仍被持有、持有者名为 cockpitd、且该 pid 的映像确是 `cockpitd.exe` 时结束它，再等锁释放；数据目录从任务的工作目录读回。真机：无管理员建任务、无窗口、重装即替换唯一的 cockpitd、卸载后不留进程，旁边运行的另一个 cockpitd 不受影响。
  - 根锁的取得改为与 worker 锁相同，最多等 1 s：询问持有者时会短暂持锁。
- **worker 在 Windows 上真正脱离 cockpitd**：cockpitd 以 `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB` 拉起 worker（acp-worker 的注释早已这样写，但 cockpitd 从未设置）；作业不许脱离时（计划任务下即如此）不带脱离标志再试。
- **`cockpitd --log <file>`**：行写入文件（UTC 时间戳），停止原因也写进去；启动时超过 8 MiB 的日志移为 `.old`。四个程序都有 `--version`。
- **`cockpit update [--check]`**（移植 `host/src/update.ts`，更严格）：
  - 只认标签 `cockpit-v<x.y.z>` 的正式发布（草稿、预发布不算）；资产为 `cockpitd|acp-worker|cockpit|cockpit-desktop-{linux,windows}-x86_64[.exe]`、`SHA256SUMS`、`SHA256SUMS.sig`。
  - 信任只来自编进程序的 Ed25519 公钥（沿用 `HOST_SIGNING_PRIVATE_KEY` 对应的那把）：没有签名即拒绝，**不做首次信任、不读环境变量里的钥匙**（旧实现两者都有）。`SHA256SUMS` 严格解析。下载地址必须在本仓库的 release 下。
  - 四个程序全部下载、核对摘要、写成 `<名>.new` 并以 `--version` 确认就是该版本之后，才逐个换上（运行中的程序可改名，换上不必先停）；旧程序留作 `<名>.<旧版本>.old`，下次更新时删掉不再运行的。任何一步失败都还原；换上后重启服务失败也还原并再次重启。
  - HTTPS 用 ureq + rustls（aws-lc-rs）+ 系统根证书（`rustls-native-certs`）；`webpki-roots` 的许可证不在允许表里，`rustls-platform-verifier` 会为 Android 带入第二个 `jni-sys`。遵循系统代理环境变量。
  - **偏离：自更新由命令触发**。§7 把自更新列为 cockpitd 的职责；守护进程自己定时联网换掉自己更难预料，改为用户运行 `cockpit update`（它替 cockpitd 完成全部步骤并重启服务）。正在运行的会话继续用启动时的 worker，直到结束。

### 2026-12-10 · P10 第二步：release workflow

- **`.github/workflows/release.yml`**：推送标签 `cockpit-v<x.y.z>` 即发布。先查：标签等于 `Cargo.toml` 的工作区版本、该提交的 CI 已通过、此版本尚未发布。然后并行构建 Linux / Windows（windows-2022，与 CI 同一 MSVC）x86_64 的四个程序（逐个以 `--version` 核对名字与版本）和签名 APK；`SHA256SUMS` 覆盖全部文件，由 `HOST_SIGNING_PRIVATE_KEY` 以 Ed25519 签成 `SHA256SUMS.sig`。签名前核对该私钥的公钥就是 `update::KEY`，签名后只凭公钥验一遍；所有文件另有 GitHub 构建来源证明。正式发布（不是预发布：`cockpit update` 不认预发布）。
- **干跑**：改动 release.yml 的分支推送会完整构建、签名、核对，产物留作 workflow artifact，不发布。签名格式另有固定测试向量（openssl `pkeyutl -sign -rawin` 的输出由 `update::verify` 验证）。
- **一个版本**：手机与主机在 Hello 里互相拒绝不同的 schema，同一次发布的两端才一定相合；Hello 也报出构建版本，故 APK 的版本取自工作区版本：`versionName = x.y.z`，`versionCode = x·10⁶ + y·10³ + z`（Gradle 读 `Cargo.toml`，不另写一份）。
- **APK 签名**：发布构建从环境变量 `COCKPIT_KEYSTORE…` 取发布钥匙（workflow 由仓库密钥写出、用后删除）；没有钥匙时发布构建失败，不产出未签名或调试签名的 APK。workflow 核对证书 SHA-256 为旧应用的同一把（`bdaba7b3…`），同一把钥匙只为延续发布者身份；包名已改为 `dev.wianger.cockpit`，它与旧应用是两个应用，旧应用需手动卸载。R8 不开（UniFFI 经 JNA 反射调用）。
- **新主机的安装**：`cockpit update` 在安装目录缺任何一个程序时不看版本，补齐全部四个；新主机只需下载 `cockpit` 运行 `cockpit update`，再 `cockpit service install --root <dir>`。
- CI：Windows runner 不再带 `unzip`，hc 与 jj 的 zip 改用 7-Zip 解压。

### 2026-12-10 · P10 第三步：删除旧代码、重写文档

- **删除**：`host/`、`app/`、`core/`（BayaQUIC 的 `baya-transport`）、`.orchestration/`；旧 workflow `app-release.yml`、`host-binaries.yml`、`moonlight-deps.yml`（新 `:moonlight-bridge` 由 CMake 按 SHA-256 从源码构建 TF-PSA-Crypto 与 Opus，不再需要预编译库的发布）；`scripts/` 全部（Flutter 构建 / 预览 / 发布脚本与旧 Moonlight 同步脚本）。
- **重写**：`README.md`（新主机从 Tailnet、Tag、`cockpit update`、`cockpit.toml`、`cockpit service install` 到手机与桌面的完整步骤）、`PROTOCOL.md`（信任模型、Hello / Reject、帧与保留长度字、四连接链路、各通道、远程桌面、主机内 IPC；以 `core-schema` 的类型为准，本页只作地图）、`docs/development.md`、`docs/releasing.md`（一个版本、标签 `cockpit-v`、资产表、密钥与 `cockpit update` 的信任规则）、根 `LICENSE` 的说明段（`apps/android/` 以外为 MIT）、`.gitignore`、`dependabot.yml`（cargo、`apps/android` 的 gradle、actions）。
- **偏离**：旧发布流程有“离线签名”模式（私钥不进 Actions，草稿发布后在本机签名）。新流程只用仓库密钥签名：§“阶段与验收”写明由 workflow 签名，离线模式另需一套本机脚本，按“更简单”取舍不做。密钥被盗用的风险由 CI 通过检查、标签与版本一致检查和构建来源证明部分缓解，但不能消除。
- **品牌图（用户决定：移植到 Cockpit）**：`branding/generate.py` 改为写入新应用：`:app` 的自适应启动图标（`mipmap-anydpi/ic_launcher.xml` 与前景、单色、白底三层），`:core` 的通知图标 `ic_cockpit` 由“驾驶舱窗口”换成单色织布鸟；清单加 `android:icon`，lint 的缺图标警告随之消失。几何不变。横幅（`banner.svg/png`，用随旧应用删除的 Pinyon Script 字体写 “Baya”）、启动屏的鸟与 Dart 几何不再生成，一并删除；SVG 去掉 `baya-` 前缀。
- **发布只从 `main`（用户决定）**：release workflow 拒绝不在 `main` 上的标签（`git merge-base --is-ancestor`）。何时发布第一版由用户决定；在此之前不打 `cockpit-v*` 标签，P10 的全新机器验收随之等待。

### 2026-12-10 · 改名 Collie，新标志（用户决定）

- **名称**：产品改名 **Collie**（牧羊犬，border collie），与 herdr（牧群）相呼应；不用 “Herdr”：herdr 已有同名手机应用 `dev.herdr.app`，其名称与标志也不在 Apache-2.0 授权内。改名覆盖整个产品，零兼容：
  - 程序：`cockpitd` → `collied`，`cockpit` → `collie`，`cockpit-desktop` → `collie-desktop`（`acp-worker` 不变）；crate `cockpitd` → `collied`、`cockpit-cli` → `collie-cli`。
  - 配置 `cockpit.toml` → `collie.toml`；根锁持有者 `run/collied.holder`；服务 `collied.service` / 计划任务 `collied`；环境变量 `COCKPIT_*` → `COLLIE_*`；Tailscale 缺省主机 Tag `tag:collie-host`；发布标签 `collie-v*` 与资产名随之改变。
  - Android：应用名 Collie，包名与 applicationId `dev.wianger.collie`，Gradle 约定插件 `collie.*`，通知图标 `ic_collie`。
  - 冻结 Hello 的魔数 `CKPT` / `CKPX` → `COLL` / `COLX`，schema 哈希的域分隔串随名改为 `collie/…`；契约已刷新。这是一次协议断代：旧构建与新构建互相拒绝。
  - 本文改名 `docs/design.md`；正文随名改写，“实现记录”保持当时的写法（其中的 Cockpit 即 Collie）。
  - 不改：仓库地址、分支 `rewrite/cockpit`、端口。
- **标志（用户决定：与 herdr 相同的侧面、配色与风格，并与 Gemini 讨论）**：照 herdr 标志画朝左侧面的边境牧羊犬：同样两色（`#303438` / `#F4F1E9`），同样是一大块被圆角底裁切的剪影，同样只有两处粗刻线：herdr 是羊角螺旋与 `>-` 眼，Collie 是立耳内侧的弧线（3.7 单位宽，同 herdr 角线）与 `>_` 眼（线宽 3.5、`>` 高 9.6，按 Gemini 对 herdr 标志的量测）。品种靠剪影表达：钝而深的口鼻、胸前两簇蓬毛、较低的颈背。
  - 与 Gemini（Antigravity，经 herdr 在相邻窗格中运行）讨论三轮：第一版用细线画白色鼻梁纹、嘴、颈毛与颈圈，被指出变成了线描、24 px 下消失、颈圈像肩缝；改为只留两处粗刻线。折耳在剪影里会闭合成帽子状的一团（试过三种画法），改为立耳加内侧刻线。单独一条颈圈弧线会读成项圈，不加。最后按 Gemini 的意见柔化胸毛、加凸起的肩线、眼睛下移 1.5、抹平额头到耳的切线；Gemini 对启动图标、主题单色层与 24 / 48 px 通知图标签字认可。
  - `branding/generate.py` 生成标志、启动图标（整个底板缩到启动器可见的 72 单位，遮罩像底板一样裁切）、单色主题层与通知图标（启动器的圆，白色）。单色层只能用镂空表现刻线：生成器把刻线展平、外扩成带圆头圆角的轮廓，以 even-odd 镂空，因此刻线不得接触外轮廓或彼此；路径因此超过 lint 的 800 字符（主体约 640），VectorDrawable 无法擦除、不能拆分，两处生成文件以 `tools:ignore="VectorPath"` 注明原因。
  - 先前的正面像（双眼合成 `>_`、橙色光标）因不是 herdr 的侧面而弃用；织布鸟标志删除。
- **对已装主机的影响**：数据目录里的 `cockpit.toml` 需改名为 `collie.toml`，服务需以 `collie service install` 重装，Windows 主机的 `collie screen setup` 需重跑一次（Sunshine 账户文件名随名改变）。

### 2026-12-11 · 标志改由 Gemini 绘制（用户决定）

- 用户认为几何构造的各版（含 Gemini 按图元构造的 geo-1、geo-2）都“丑”，要“帅一点的牧羊犬形象”，并要求“让 gemini 尝试画一下”。Gemini 用其图像生成工具（Nano Banana）画了四个方案，用户选定方案 1：朝左侧面的边境牧羊犬头肩像，一耳竖一耳折，长而有型的口鼻，蓬松颈毛上一道白色颈圈弧线，眼睛是 `>_`；保留 herdr 的侧面、两色与圆角底。
- 原图存为 `branding/concept.png`；用 vtracer（黑白、样条）描成矢量，烘焙到 108 单位底板上存为 `branding/collie.svg`（奶油色细节都是 even-odd 的洞）。`generate.py` 改为读取这份几何生成全部输出，不再自己画线。描边时把触到底板右、下边缘的墨色向外延伸，免得换成 Collie 自己的圆角后出现缝；两块落在底板外的边缘碎片舍弃。
- 前面几轮的折耳、立耳、几何构造与“两处刻线”的取舍都已弃用。Gemini 对描边结果的复核因其配额用尽待恢复后补做。

### 2026-12-11 · 会话界面改按 Gemini 的设计稿（用户要求“原生 + 干净”，交互要丝滑）

- 用户要求界面参考 OrZen 等同类产品与旧 Baya 的界面，保证“原生 + 干净”，交互达到其参考视频的丝滑度，并让 Gemini 来做设计。Gemini 出了会话（明、暗）与主机页的设计稿和一份动效规范（`CollieMotion`）；收件箱稿因其图像配额用尽待补。
- `:ui` 新增 `Motion.kt`：`CollieMotion`（Snappy 0.84/580、Standard 0.86/380、Gentle 0.90/260 三档弹簧；淡入淡出 120/180 ms；确认停留 420 ms，复制停留 1400 ms）、`Shimmer`（只改绘制、不改布局的扫光）、`BreathingDot`、`WaitingDots`、`RollingNumber`（只滚动变化的位，tabular 数字）。系统关闭动画时，循环动效静止。
- 会话时间线：
  - 连续完成的工具调用折成一行摘要（“读取 2 个文件 · 编辑 link.rs +4 −2 · 运行 cargo test ✓ ›”），点开逐个显示；折叠以 `fold()` 纯函数实现，并有单元测试。一段 run 以其第一个调用为键，增长时不重置展开状态。
  - 运行中的调用是一行：呼吸的状态点，加扫光的标题；它跑的终端仍在其下方实时显示。
  - 问题与其决定合成一行；尚待回答的问题不在时间线里重复，由停靠区显示。
  - 发出后、代理尚未回应时，显示三点等待；离开最新处时浮出“↓ 最新 / 新输出”。条目只做淡入淡出，不做位置动画，免得流式输出时旧条目每帧追赶。
- 停靠区：审批与输入框合成一张浮起的卡片（新颜色 token `raised`）。
  - 审批从输入框顶部展开。点选后，其余选项变暗，所选项依次显示“发送中…”（扫光）和“✓ 已允许”，停留 420 ms 后收起。主机拒绝时，该项抖动并给出 Reject 触感。多个审批时显示滚动的“1 / 2”，并横向切换。
  - 这需要知道每个回答的去向：`SessionViewModel.answers`（Sending / Sent / Failed）取代原先借用 `busy` 的做法。
  - 输入框改为无边框的药丸，用 `TextFieldState`。代理模式显示为输入框里的小片，点开代理设置。发送键在“运行中且无可发送内容”时变为停止键。
- 顶栏副标题改为“主机 · 代理 · 轮次”，空闲时不再写“空闲”。代码块的复制键原地变为“✓ 已复制”。
- 后续（同日）：Gemini 复核这次实现，指出若干问题，均已修正：
  - 应答后停留期间若下一个审批离开，已答的审批会永远留在停靠区。
  - 决定与问题按后进先出配对。
  - 运行中可以发出空白内容。
  - 暗色下扫光把文字压暗。
  - “最新”在每个新条目上闪现。
  - 他处终端输出或别的主机的往返时间会让每一行重绘。
  - Markdown 在主线程上随流式输出反复解析（改为首次同步、之后在后台解析）。
  - 高度动画嵌套三层（改为每层一个 `AnimatedVisibility`）。
  - 被拒的回答只在 snackbar 里说明（改为在回答下方说明）。
  - 刚结束的调用立即被折叠，看不到它的终端输出（运行中的回合里，最后结束的调用保持展开，直到有新条目跟上）。
- 收件箱照 Gemini 的稿子重做：
  - “按主机 | 最近”分段药丸，选中的胶囊以弹簧滑动（`:ui` 的 `SegmentedPill`）。
  - “等你处理 · N”数字滚动。审批卡左侧有琥珀色条，可在卡上直接“允许 / 拒绝”：发送中有扫光，另一个按钮变暗，成功或被拒都有触感。其余选项需打开会话。
  - 按主机分组，组头显示路径与往返时间；各会话是同一张浮起卡片上的行，结束的会话用空心圆点。
  - `ApprovalCard` 与 `ChoiceButton` 不再有使用者，已删除。
- Gemini 第二轮复核（同意上面三处取舍）。修正的问题：
  - Markdown 后台解析在流式输出中被反复取消，长回复会卡住不动：改为 `snapshotFlow` + `conflate`，一次只做一次解析，并总是解析最新文本。
  - 收件箱的快捷回答在审批离开前回弹成可点按钮；改为“发送中 / 已允许”保持到审批离开，并按“主机 + 请求 ID”区分。
  - 切换“按主机 / 最近”时行键随分组改变，行被替换而非滑动。
  - 往返时间初值为 0，1 ms 的主机永远显示 0 ms。
  - 每个动效各自注册一个系统设置观察者；改为主题里注册一个，经 `LocalReducedMotion` 读取。
  - 搜索结果不能滚动；改为占据列表位置，打开时自动聚焦。
  - 从标签页返回时横向滑动，底栏一帧内消失；改为淡入淡出，底栏随之收起。
  - 带终端的行仍随每个流式片段重绘（改为 `RowTerminals` 按值比较）。
  - 被拒说明在收起时变空。
  - “桌面”按钮被双重变暗。
  - 卡片透明度动画触发整卡重组。
  - `RollingNumber` 与外层同时做宽度动画。
  - 主机页与收件箱随每次往返时间更新重新分组（改为只取所需并去重）。
  - 列表滚动中不重排行（等手指离开）。
- 收件箱标题旁加入标志（`branding/generate.py` 新生成 `:ui` 的 `collie_mark`）。按主机分组的会话卡片补上逐行绘制的边线；运行中的会话圆点会呼吸；主机未能连接时写“未能连接”而非“连接中”。未采纳：主机页摘要里显示“本机：…”，`me` 是设备 ID 而非可读名称。

### 2026-12-11 · 打磨 Phase A：第二批正确性问题（与 Gemini 分别核实）

- **端口一时被占的主机永远不上线**：`network::run` 只 listen 一次，失败后主机自称在运行，却永远不在网上。现在从 1 s 起重试，每次翻倍，上限 60 s，每次都报 warning。数据属于另一节点时仍拒绝上线。e2e 先占住端口再放开；未修复时该测试失败。
- **Abort 写出顺序错乱的 `TurnEnded`**：有排队提示时，abort 先把 turn 号加一，再给一个从未开始的 turn 写 `TurnEnded(N+1, Cancelled)`。若 turn N 还在运行，归约器看到 `ended > started`，立刻把会话显示为空闲；随后 turn N 真正的 `TurnEnded` 也被忽略。现在 abort 为每个排队提示写 `PromptDropped(id)`，占据该提示的键：排队提示被丢弃，重启后不复活，附件可被回收，turn 号也不被占用。重发已丢弃的提示得 `Refused`。Gemini 建议用 `turn_target = TurnId(0)` 作墓碑，未采用：魔数不如显式事件。
- **`--log` 下 daemon 的记录丢失**：`daemon::log` 只写 stderr，Windows 服务没有 stderr。现在 main 把它接到日志文件，写成 `note <text>`，与其他行同一次写入追加，不会互相穿插。
- **身份不符的提示**指向 `collie reset-store`，而该命令只删其他构建写的存储。现在改为说明可行的两条路：以原主机身份重新登录，或把数据目录移走。
- **审批 e2e 永远不会失败**：它 sleep 之后检查的是从未读取过的通知。现在改为在窗口内把通道读空；故意破坏 winner 过滤时测试会失败。
- 顺带修了 `presence` 的偶发失败：并行测试 fork 出的子进程在 exec 前短暂共享锁文件。改为与相邻测试一样等它释放。
- **主机卡片的“移除”改为“忘记”**：phone 的已知主机由已连接主机的 Welcome 整体替换（Tailnet 名单），所以从别处得知的主机点“移除”什么也不做。没有采用手机端忽略名单：那样手机会与 Tailnet 不一致，还要多存一份状态。“忘记”删掉该主机的地址、已知条目、会话、镜像和审批；若它仍在 Tailnet 上，下一次 Welcome 会把它带回来。因此只对未连接的主机，以及唯一连接着的主机提供“忘记”（后者按 Gemini 的意见加入：否则手机无法离开一台在线主机）。
- **锁屏审批**：点了选项之后，下一次审批更新会把原通知重新贴回，盖住“发送中”。`Posted` 把已点选的审批单独记下，直到它不再等待。

### 2026-12-11 · 打磨 Phase A：第三批（Gemini 复审 round-0 剩余项，逐条核实）

- **协调等待被取消仍占资源**：agent 取消 `wait` 后，MCP 调用仍在等待，授予到达时资源被拿走，直到 worker 结束才释放。现在 MCP 服务器收到 `notifications/cancelled` 即中止该调用；worker 收到无人等待的授予时立即归还。
- **迟到的探测回复**带上发出时连接的 generation，与当前连接不符即丢弃。已结束的终端画面不再交给新的观看者；观看者对画面只持弱引用。
- **子 agent**：其会话级更新（命令、模式、标题等）不再当作主会话的；同一子 agent 无论由谁报告都是同一实体；v1 agent 同时请求两个审批时，要两个都答复后才显示为运行中。
- **v2 一轮多个提示**：其中一个被拒不再让整轮失败，全部被拒才失败，否则记一条警告。
- **会话消息的发送者**：先以无发送者的分块流入、后以整条消息给出发送者时，发送者被合并保留。
- **v1 恢复会话**：重放期间的状态更新（命令、模式、选项、标题、用量）不再随历史一起丢弃。
- **v1 未标号分块**：续写的消息按会话与说话方分开记录；用户的分块合为一条消息；每个 agent 用自己的命名空间生成消息 ID（每个 worker 随机起点，每启动一个 agent 加一），重启后的 agent 不再覆盖之前的消息。没有用 turn 号区分：同一 turn 内也可能换 agent。
- **v1 终端**：终端在 Collie（herdr）中运行，却从未写入会话记录。现在每次终端调用都记录所见：命令、目录、主机终端、输出、退出状态。
- **未采纳**：v2 字段为 `null` 时应忽略（规范明说 `null` 即清除）；worker 写到一半死掉会显示为“Starting”却持有资源（记录是原子写入的，只有旧版本 worker 才会如此）。

### 2026-12-11 · 打磨 Phase B：流式路径的性能（先测量）

- **基准**：`cargo xtask bench` 让假 agent 经真实 worker、collied 与手机引擎流式输出一段长回复，报告耗时、各进程 CPU 与视图次数；可调长度、速率、历史与是否跟随。只在 Linux 上运行，读 `/proc`。
- **worker 的平方复杂度**：每个分块都复制、比较并编码整条消息。现在消息原地增长，批处理只记下变化的实体与流入的字节数，写入时才各复制一次。32 000 + 32 000 分块的 worker CPU 从 7.6 s 降到 2.5 s，且呈线性。用户的提示消息因此不再等待 250 ms 批次。
- **delta 晚于包含它的写入**：订阅者每 4 KiB 就重新要快照并重新订阅（Gemini 审查发现，早已存在）。现在先发 live 帧再写入。
- **worker 单线程**：一个 worker 只服务一个会话，按核数开线程只会在每个分块上唤醒、挂起它们。改为 current_thread 后，按模型速率的 CPU 降低约三分之一。退出时等待各连接的发送任务（至多 2 s），否则最后的回复可能丢失（Windows CI 暴露）。
- **手机端增量视图**：reducer 为每个时间线条目及顺序记录最后变化的修订号，`changes_since(rev)` 只给出其后变化的条目；引擎只告诉 app 变化部分，FFI 层只转换这些条目，并记住每个审批的选项以便稍后的决定仍显示所选标签。delta 原地追加。有 201 轮历史时每帧从 1.1 ms 降到 0.4 ms。没有放在引擎里按 `updated_seq` 比较：快照可以把文本换成等长的不同文本，且桌面端以后也能复用 reducer 的做法。
- **增量索引**：回合结束时 collied 曾从整个日志重建该会话的搜索条目与文本，主机每 50 个短回合的 CPU 随历史从 180 ms 增长到第 250 回合的 840 ms。现在只读取条目之后新增的事件（每个持久化事件都是其实体完整的最新版本），先写文本再推进条目；没有条目或条目超前于日志时完整重建。同一会话的更新串行执行，期间再有回合结束则之后再跑一次。每 50 回合稳定在约 130 ms。
- **测过但未采用**：IPC 帧合并为一次写入、限制 collied 的运行时线程数，均无可测的变化。`synchronous = NORMAL` 与存储连接池也未采用：前者在断电时会丢失最后一批，而瓶颈不在 fsync；后者每个回合结束总共只约 1.2 ms。

### 2026-12-11 · 打磨 Phase C：安装与运维

- **`collie-config`**：`collie.toml` 的类型与严格解析从 collied 移出，`[tailnet]` 一并移入；net-tailscale 的 `TailnetConfig` 变为由 collied 填写的运行时值，collie-desktop 不再自带一份宽松的解析。
- **默认数据目录**：`~/.collie`，Windows 为 `%LOCALAPPDATA%\Collie`；所有程序的 `--root` 都变为可选，`collie` 在服务已安装时用服务的目录。不用 XDG：目录里既有用户手写的文件也有存储，拆开并不真正符合 XDG。
- **`run/status.json`**：持有目录锁的 collied 在启动及每次网络状态变化时整体替换写入（pid、版本、启动时间、agent、Tailnet 状态：joining / joined 名称与地址 / offline 原因）。只有当锁的持有者正是该 pid 时才可信，崩溃留下的文件因此不会误导。选文件而不选本地 socket：没有新协议和监听者，collied 事件循环卡住时也能读到。锁的持有者记录改为原子写入。离线成为独立的报告与日志行 `offline <原因>`。
- **`collie update`** 重启后最多等 30 s，等到 pid 或启动时间不同、版本为新版的 collied 持有目录，否则换回旧程序；再给它 10 s 上 Tailnet，并报告其状态。不在网络上只报告不回滚：旧程序修不好停掉的 tailscaled。
- **`collie init`**：从 tailscaled 的 status 找出本机能看到其自有设备（无 tag、非共享）的人，只有一人时即为 `users`，多人时由 `--user` 指定；在 `PATH` 上找已知的 ACP agent；从不覆盖已有文件；本机未打 host tag 时提示。`[tailnet].users` 仍为必填：主机都打了 tag，没有可作为默认值的所有者。
- **`collie doctor`**：逐行给出检查与修法：配置可读、各 agent 按 worker 的方式在服务的 `PATH` 上找得到、Tailscale 在运行、本机已打 tag 且能看到所配用户的设备、collied 是本目录的服务且以本版本运行，以及它的 Tailnet 名称。
- **`collie service start|stop|logs`**；systemd unit 以 `WorkingDirectory` 记录数据目录，与 Windows 计划任务一致。四个程序都有 `-h/--help`。
- **顺带修复**：同一节点经 `status` 得到的是主机名、经 `whois` 得到的是 MagicDNS 名，二者在重名时不同（`desk` 与 `desk-1`），现在都用 MagicDNS 名。Linux 服务原样保存 shell 的 `PATH`，其中 fnm 放在会话运行目录里的链接会随会话消失，现在安装时沿链接取其外部目标。

### 2026-12-11 · 打磨 Phase B 补记：剖析之后

- **剖析**（samply，release 带行号表，200 块/秒）：我们自己的折叠、映射和运行时合计不到 worker 的 5%；约三分之一是系统调用，其中每个块一次写往 collied 的 socket 占约五分之一；其余是 agent-client-protocol 的 actor 与两遍 JSON 解析，属于库本身，保留。
- **仲裁连接只收事件**：collied 到每个 worker 的仲裁订阅原本收到每个 delta 和快照再丢掉。`Subscribe` 增加 `live`，表示是否要尚未持久化的流式内容；仲裁者不要，显示会话的客户端要。无人跟随时 collied 与引擎从 270–310 ms 降到 30–40 ms。
- **流式内容合并**：相邻且衔接的 delta（同一消息、块、类型，下一个恰从上一个结束处开始）合并，第一个之后 16 ms 发出；发给跟随者的任何其他内容（持久化事件、快照、新订阅的追赶）之前先发出已合并的部分，因此 delta 仍总是接在接收方已有内容之后；合并超过 64 KiB 立即发出。有人跟随、200 块/秒时 worker 从 0.75 s 降到 0.30 s，collied 与引擎从 460 ms 降到 155 ms；全速时 1.15 s 降到 0.5 s。

### 2026-12-11 · 打磨 Phase D：手机端细节与共享高亮

每项先与 Gemini 讨论再实现。

- **Android lint 进 CI**：警告即失败；每条发现就地修复或带理由抑制（GameStream 配对的 AES-ECB 与固定证书信任是协议所定）。手机数据不进云备份、不随设备迁移：存储里有本机密钥。Robolectric 用 Android 36 绘制需要 Java 21，CI 与发布改用 JDK 21 运行 Gradle，字节码目标仍为 Java 17。
- **Markdown**：表格列宽按内容（48–220 dp，超出折行），保留 GFM 对齐；列表标记列按最宽标记取宽，任务列表画框；裸 URL 成链接；只有 http(s) 与 mailto 可点（相对路径与 file:// 指主机上的文件，点击会抛 ActivityNotFoundException）；图片从不拉取，以替代文字代之；引用竖条改为绘制，不再依赖固有尺寸测量（引用内含表格时会抛异常）；列表标记和代码块标题不进入选区。
- **会话页**：发送失败把文字还给输入框（为空则放回，否则放在新输入之上）；附件按提供方的显示名命名，提供方声明超过 32 MiB 的先拒绝；图片按屏幕解码（长边不超过 2048 px、窗口宽度两倍）；会丢弃排队提示时，中止先确认；空菜单不再出现。Diff 改为一段文本，先显示 40 行，可复制。Agent 回复结束后可整段复制其 Markdown 原文（页脚按钮：长按归文本选择）。
- **共享语法高亮**：高亮从 desktop-tui 移到新的 L2 crate `code-highlight`（tree-sitter；代码与语言提示进，按类别标注的字节区间出），桌面映射到终端 16 色，手机经 mobile-ffi 以 UTF-16 偏移取得，ui 模块只定义接口，由 app 注入实现。tree-sitter 只许 code-highlight 依赖。语法按实测体积取舍：加入 Kotlin（自写查询：kotlin-ng 不带查询，编辑器的查询针对另一套语法）与 Dockerfile（查询随附 MIT 许可证）；C++ 以 C 着色（省 3.3 MB）；SQL（13.1 MB）、Swift、Zig 不加入；diff 按行首字符着色，新增 Inserted / Deleted 两类。

### 2026-12-11 · 远程桌面改为原样串流主屏幕

- **用户报告**：远程桌面只看到桌面，看不到任何应用窗口，也没有壁纸。原因在设计本身：手机看到的是放在主机屏幕旁边的虚拟显示器，Windows 把窗口都开在笔记本内屏上，扩展屏上什么都没有；壁纸由 Wallpaper Engine 绘制，它不给新加入的显示器分配壁纸。
- **与 Gemini、GPT 讨论**，两者各自建议改为原样串流主屏幕（另两种方案：串流期间让虚拟屏成为主屏幕，会打乱用户布局，且已开的窗口仍留在内屏；手机端列出窗口、由主机移到虚拟屏，有 DPI、提权窗口与弹窗等问题，且仍从空屏开始）。
- **用户决定：原样串流主屏幕**，取代 2026-12-10 “虚拟显示器放在旁边、需要远程操作的窗口由用户移过去”的决定。手机看到的就是笔记本屏幕上的一切（窗口、任务栏、弹窗、壁纸）；笔记本屏幕上的内容也就出现在手机上。
- **删去 `screen-vdd` 与 `VirtualScreen` 端口**，连同驱动重载导致宿主崩溃、设备被禁用的风险。`ScreenStart` 不再带手机尺寸；主机回答主屏幕的像素尺寸（`EnumDisplaySettingsW`，取真实像素而非缩放后的尺寸：本机 2560x1440），手机按其形状取能显示的最大尺寸（2424x1080 的手机上为 1920x1080），串流开始前把画面表面改为这一尺寸，不拉伸、不在编码画面里留黑边。
- **停流仍由主机掌握**：没有虚拟屏可撤，`ScreenStop`、Ch0 断开或路径转为中继时，主机调用 Sunshine 的 `/api/apps/close`；Sunshine 在没有运行中的应用时通知客户端串流结束（该接口对不带 Origin/Referer 的非浏览器请求免 CSRF 令牌，已对照本机 Sunshine 2026.914 的源码确认）。
- **主机保留声音**：手机原先请求把声音只送到手机（`localAudioPlayMode=0`），Sunshine 于是把 Windows 的输出切到它的虚拟声卡，串流期间电脑无声（用户报告）。主机就是用户自己的屏幕，改为 1：Sunshine 直接采集默认输出设备，电脑照常出声，手机同时也收到声音（手机端静音按钮待做）。
- **需重新运行一次 `collie screen setup`**，清除 Sunshine 配置中指向虚拟显示器的 `output_name`。
- **待做**：手机端双指缩放与平移，便于看清小字（与触控板手势共存）。

### 2026-12-12 · 打磨 Phase D：开源许可页

- 与 Gemini 讨论后实现。APK 以 GPL-3.0 发布（链接了 moonlight-common-c），此前应用里看不到任何许可。
- **Rust**：`cargo xtask android-build` 同时生成 `rust.json`：以 `cargo tree -p mobile-ffi -e normal,no-proc-macro` 按 Android 目标取实际链接的 crate（`cargo metadata` 会合并整个 workspace 的特性，把只有 xtask 用到的 uniffi `cli` 依赖也算进来），再从 metadata 取许可表达式、仓库与 crate 自带的 LICENSE/COPYING/NOTICE 全文（Apache-2.0 要求转交 NOTICE），全文去重。154 个 crate、111 份全文。不附全文的 crate 只列表达式与仓库，不编造；`tree-sitter-dockerfile-updated` 用我们随查询文件一起存放的上游 MIT 全文。
- **JVM**：只用 AboutLibraries 的 Gradle 插件生成清单（`res/raw/aboutlibraries.json`），不用它的 UI 和 core，以平台自带的 `org.json` 解析。93 个库。
- **原生、字体与图标**：Opus、TF-PSA-Crypto 按固定哈希获取，其许可文件随仓库存放；moonlight-common-c、enet、nanors 的许可与应用自身的 GPL、NOTICE 由 Gradle 在构建时从源文件复制，不留副本。
- **页面**：主机页底部“Collie 0.1.0 · 开源许可”进入；先是应用自身（GPL-3.0 全文、声明、该版本标签 `collie-v<版本>` 的源代码链接），再按原生库、Rust 库、Android 库、字体与图标分组；点开看全文。许可文件按 80 列硬换行，手机上会每行折两次：显示时按段落重排，列表项保留独立成行。
- **测试**：两种清单的解析、重排，以及在 Robolectric 下读取 APK 实际携带的全部清单与文本（任一缺失即失败）。

### 2026-12-12 · 打磨 Phase D：远程桌面缩放

- 与 Gemini、GPT 讨论后实现，两者意见一致。
- **双指缩放**（1–4 倍，绕双指中点，同时随中点平移），两种模式都可用。触控板模式下双指手势在开始时判定一次：两指间距先变化超过触摸阈值即为缩放，中点先移动即为滚动；双指轻点仍是右键。缩放纯在手机端（SurfaceView 的 scale 与 translation），串流不变。
- **手机掌握指针位置**：触控板模式下每次移动都以绝对位置发送（`LiSendMousePositionEvent`，参照串流尺寸），不再发相对移动；放大后视图跟随指针，只在指针进入外侧 18% 时平移，瞄准时画面不晃。开始时位置未知，第一次移动从屏幕中央开始。放大后手指移动对应的指针距离随之缩小，可精确点选。
- **触控模式**：两指在手机端缩放与平移，先取消已发给主机的触摸，直到所有手指抬起；触点经缩放的逆变换映射到主机坐标。
- **控制条**：放大时出现“显示整个屏幕”按钮（同时表明已放大）；不用双击复位，双击属于主机。
- 测试：Viewport（映射、缩放中心不动、覆盖与居中、倍数范围、边缘跟随），触控板的缩放与滚动判定；真机确认绝对指针位置。

### 2026-12-12 · 打磨 Phase D：界面实测与流式输出

- 用户要求开始打磨界面。先实测再改（Pixel 120 Hz，每帧 8.3 ms；新增 `benchmark` 构建类型：release 用 debug 签名，可覆盖安装，`dumpsys gfxinfo` 量的是用户实际运行的代码）。冷启动约 180 ms；列表滑动、标签切换几乎无卡顿；打开新页面有 3–6% 慢帧。Gemini 与 GPT 猜测是底栏收起动画逐帧重排，A/B 证伪，暂记为新页面首次组合的成本。
- 主机加了测试 Agent（`fake-acp-agent`；新增 `write` 模式，按真实回复的形状逐词输出：标题、段落、列表、代码块、表格）。一段约 2000 词的单段回复流式输出时 35% 慢帧；纯文本 A/B 为 11%，即 Markdown 层与长文本重排各占一部分。与 Gemini、GPT 商定：
  - Markdown 按顶层块拆成 `Part`，以块的源文本加全文的链接定义判等；未变的块整块跳过，只有正在增长的块重组与重排。链接定义会改变前面的块，所以计入每个块的键；定义本身不再渲染成空行。
  - 流式输出中的回复不可选中，结束后才可选（选中随每个词重排的文本没有用，且选择容器每帧都要跟踪位置）。
  - 不做限频：一次重排超预算的帧照样掉帧。超长单段仍有约 5% 慢帧，作为压力测试保留。
- 结果：单段压力测试 35% → 4.6%（p99 26 → 17 ms）；真实形状的回复 0.76% → 0.54%。
- 同时修复：Windows 主机上 worker 无控制台，它启动的 Agent 与 `hc` 各自弹出一个空终端窗口；改为 `CREATE_NO_WINDOW`（git、jj 一并）。

### 2026-12-12 · 打磨 Phase D：输入框与回复页脚（参考 OrZen）

- 用户提出参考旧 Baya 的布局与 OrZen 的输入框，由三方讨论决定。结论：
  - 采用 OrZen 的输入框：一行药丸，模式改为安静的等宽小标签（点开会话设置），占位语显示模型或 Agent，发送/停止为 36 dp 圆钮（触控 48 dp）。草稿换行、有附件或可排队时变为两行：草稿占满宽度，控件在下方一行。两种布局由同一个 `Layout` 摆放同一组子项，一根弹簧插值各子项的位置，输入法不丢焦点；回到一行只在草稿清空时，避免宽度变化来回切换。卡片圆角在药丸 26 dp 与卡片 22 dp 间过渡。
  - 采用 OrZen 的回复页脚，有取舍：一轮结束后，在它最后一条回复下写“编辑了 N 个文件 +A −D”，复制在右。计数只来自 Agent 编辑工具报告的 diff（按路径去重），措辞是“编辑了”，不暗示这是本轮的全部改动（GPT 的意见）；shell 造成的改动不计。运行中的一轮不显示，免得页脚在回复间跳动。不做分叉按钮（Collie 不能分叉）。
  - 时间与耗时：事件目前没有时间，要加须改 schema、worker、store、FFI 各层（GPT 建议给 TurnStarted/TurnEnded 加主机时间与耗时）。另立一项。
  - 不采用旧 Baya 与 OrZen 的抽屉导航：手机上三个底部标签更快，左缘抽屉与系统返回手势冲突。平板的双栏布局以后可参考旧 Baya。
- Gemini 出了设计稿与尺寸规范，GPT 审阅；真机核对了一行、两行、运行中（停止）、运行中有字（排队）与页脚。
- 新会话面板改用 Collie 自己的控件（Gemini 的规范）：Agent 与仓库为药丸选项（`:ui` 的 `ChoicePill`），目录/新工作树用 `SegmentedPill`，输入框为色调框（`:ui` 的 `Field`：标签在上，聚焦时边框加深，出错时变为错误色），任何编辑都清除错误。原先改了路径后旧错误仍留着。
- 修复：Windows 主机上会话目录经 `canonicalize` 变成 `\\?\C:\…`，收件箱这样显示，Agent 也以它为工作目录（很多程序处理不了这种形式）。worker 改用 `dunce::canonicalize`，只在必要时保留该前缀。
- 回合时间（与 Gemini、GPT 讨论后）：`TurnStarted`/`TurnEnded` 带主机墙钟 `at`；`TurnEnded` 另带 `elapsed_ms`，由 worker 的单调钟量出（墙钟在回合中跳变不影响），重启后补记的回合结束为 `None`。worker 的 core 仍是纯状态机，时间以 `Now { wall, mono }` 从入口传入。`TurnEnded` 留在时间线里（reducer 照旧据它更新运行状态），手机经 `EntryView::TurnEnd` 收到、不画行，以它而非用户消息划分回合：插入运行中回合的提示属于该回合。回合末条回复的页脚为“结束时刻（不是今天则带日期）· 用时 · 编辑了 N 个文件 +A −D”。没有时间的回合（历史导入）只显示有的部分。schema 哈希随之变化，旧的主机会话日志须 `collie reset-store`。
- 拒绝带类型（与 Gemini、GPT 讨论后）：`Reply::Refused(Refusal { why: Refused, detail })`。`Refused` 是枚举，只在用户需要看到时带字段（Agent 名、路径、仓库、主机）；`detail` 是主机的英文说明，供日志使用，手机只在它就是全部可说的内容时显示（Agent 的原话、启动或远程桌面失败、`Other`）。手机由 `:core` 的 `Outcome.Refused.describe(resources)` 统一译成用户的语言；远程桌面的拒绝成为 `Desktop.Refused` 状态。主机之间的会话原语（`CoordOutcome::Refused`）面向 Agent，仍是英文字符串。
- 修复：询问被回答或撤回后，主机向所有客户端发 `Notice::Cancel`，回答者自己也收到。原先跳过回答者，而手机核心不会自己移除，于是在会话页回答后收件箱卡片与锁屏通知一直留着（真机复现）。手机的询问列表只跟随主机。
- 终端页按收件箱的样子重做（Gemini 设计、GPT 审阅）：同时跟随所有已连接主机，按主机分组；行标题依次取名称、程序设的标题（不只是程序名）、所在目录名、程序名，仍相同的加 `#n`；下方为“程序 · 路径”，尺寸去掉；结束终端改到 ••• 菜单并需确认，结果以主机的列表为准；新建改为底部面板。顶栏、卡片行、主机标题抽到 `:ui`，连通说明（直连 · 延迟）抽到 `:core`，收件箱与终端页共用。


### 2026-12-12 · Phase E-A：存储指纹与线协议解耦（三方决定）

- `SCHEMA_HASH` 改名 `WIRE_HASH`，只管网络各通道（Hello 校验）；新增 `EVENTS_HASH = schema_hash!(EventKey, Persisted)`，主机会话分库与手机 `mirror.db` 改记它而非线哈希。`WORKER_SCHEMA_HASH` 改名 `WORKER_HASH`。契约文件随之改为 `wire_hash.txt`、`events_hash.txt`、`worker_hash.txt`；`hello.bin` 与线哈希的值不变。
- 只改控制、实时、终端或 Bulk 消息，会话历史全部保留；改了持久事件或其键才拒绝打开并要求 `collie reset-store`。零兼容不变：不迁移、不读旧行。
- `Mirror::open` 不再由调用方传哈希，指纹由存储层自己决定。会话分库布局升到 5（`info.events_hash`），镜像升到 2（`meta.events_hash`）。
- 不做存储私有记录类型：那要镜像约 60 个事件类型与双向转换（约 1500 行），在零兼容下只多买到“线上改名不清历史”，删减冗余的原则更重。真正需要不同的存储语义时再引入。

### 2026-12-12 · Phase E-C：通道集合由对端角色决定（三方决定）

- 四条 TCP 保留（单连接复用有跨通道队头阻塞；QUIC 在 WireGuard 之上再加一层加密、证书与 UDP 经 DERP）。新增 `core_schema::net::LinkKind{ClientHost, HostHost}`：主机之间只开 Ch0。接受方按拨号方角色决定，经 `PrimaryReady.kind` 告知，拨号方照开，传输层之外无人决定通道。
- 主机间连接不再白开三条闲置 TCP、三次 `WhoIs`，也不等 5 s 归组。testkit 的 `MemTransport::pair` 同样带 `LinkKind`，两主机 e2e 走只有 Ch0 的内存连接。`WIRE_HASH` 与 `hello.bin` 随之更新；`EVENTS_HASH` 不变，会话历史保留。

### 2026-12-12 · Phase E-D 第一步：等待可带时限（三方决定）

- `session_wait`、资源 `wait` 与话题 `wait` 都可带 `timeout_s`（1 s 到一天，`WaitLimit`），用完即以 `CoordOutcome::TimedOut` 结束；不带则一直等（人工审批可能要几小时）。只结束等待：会话持有的资源原样保留。
- 时限由提供等待的主机执行：资源与话题等待在 arbiter（`withdraw` 只撤这一张票），会话等待在服务它的主机（转发的等待带着时限过去）。调用方主机另起一个晚 5 s 的保底计时，对方主机或链路卡住时照样结束；对方的迟到回答随即丢弃。worker 断开或重连时，它转发出去的等待一并作废。

### 2026-12-12 · Phase E-D 第二步：环在事后成形也能发现（三方决定）

- 准入：新等待（资源 `claim` / `wait`、跨机 `session_wait`）的探针在途期间，它在 arbiter 中登记为提议（`propose` / `settled`，按请求票据）。新等待的追踪（`Waits::All`）看得到提议，所以两条同时闭合同一环的边至少一条撞上另一条而拒绝自己；两条都可能被拒，因为都还没入图，拒绝不撤走任何东西。e2e：两台主机上的 R 与 D 同时互相等待，至少一方得到 `Deadlock`，另一方随之结束。
- 后台重探：本机每条已入图且等待链走出本机的等待，入图 2 s 后重探，此后间隔翻倍到 60 s，跳数从 16 翻倍到 255。重探的探针带 `settled_only`，各主机只沿已入图的等待走（`Waits::Made`）：准入中的等待由它自己的探针负责。补上的是连不上的主机、跳数不够和探针在途时闭合的环。
- 受害者：重探找到环时，环中最大的 `SessionRef` 让路，无论哪台主机先找到，都是同一个。它所在的主机结束它指向环中下一会话的全部等待（`Arbiter::edges_toward`），以 `Deadlock{cycle}` 回答，持有不变；其中转发出去的会话等待，经 `Notice::Withdraw{caller, target, cycle}` 在对方主机同样以 `Deadlock` 结束（对方的 `Wait` 为此记下 `caller`），迟到的回答由调用方丢弃。环跨机时，环上每条边的等待链都走出各自主机，所以受害者的主机自己也会重探到它。
- 给 Agent 的文字不再假定是在开始时拒绝：“Not waiting for …: sessions … would wait for each other forever. What this session holds, it still holds.”，工具说明也注明事后发现的死锁会结束等待。`WIRE_HASH` 与 `hello.bin` 随之更新，`EVENTS_HASH` 不变。

### 2026-12-12 · Phase E-B1 第一步：引擎保留历史并按行号供页（三方决定）

- hc 0.1.23 实测（隔离会话）：带 `history` 的 attach 以“软重置 + 清屏 + 按 SGR 重绘全部行”回放历史，软换行变硬换行，OSC 8 全部丢失；之后是原始 pty 输出。resize 后 hc 只重绘可见屏（同样以 CAN + DECSTR 开头），同尺寸 resize 不发任何东西；观察者不给 credit 时 hc 丢弃积压并重绘可见屏（打印 40 万行，到达约 9.5 万行）：慢消费者得到的是历史缺口，不是重复。
- Ghostty 在 shell 提示行（OSC 133）上收到整屏清除会把屏幕推进历史（这是用户 Ctrl+L 时应有的行为），所以 hc 每次重绘都会多出一屏重复历史。端口因此区分 `AttachEvent::Repaint`：“这些字节重画整屏，被替换的不是历史”；引擎先以 CAN、离开备用屏、回到左上、向下擦除（从不推进历史的擦除）清掉主屏，再喂入原字节。识别 hc 重绘（帧首的 CAN + DECSTR）是 term-herdr 的事（下一步）。
- 行号：给 vendored Ghostty 打补丁 0002，页表记录从顶部裁掉的行数 `pruned_rows` 与修订号 `history_revision`（reset、擦除历史、resize 时前进），经 `GHOSTTY_TERMINAL_DATA_PRIMARY_HISTORY` 读取主屏的这两个数与回滚行数；libghostty-vt 一并 vendored 以暴露 `Terminal::primary_history`。行号 = 自终端第一行起的序号，历史为 `first..top`。追踪 pin 无法区分裁剪与擦除，故不用。测试对照 2 万行裁剪中的实际文本。
- 线协议：快照与差分都带 `History{generation, first, top}`；`generation` 由引擎起始值（每个引擎唯一）加上 Ghostty 修订号的变化次数构成，resize、reset、擦除历史即换代。只有历史移动（滚动相同的行）也推进帧号。`Row` 增加 `links`（OSC 8，半开列区间，URI 内联，最长 2048 字节），`CellWidth::WrapPad` 表示宽字符换到下一行时留下的末列（复制时不计）。`TermModes::ALT_SCROLL`（1007）。`TermRows{generation, from, rows, styles}` 页自带样式表，与实时样式表的重编号无关；`RowsRefused::{Stale, Outside, Unavailable}` 带当前历史范围。
- `VtEngine` 增加 `repaint`、`watch`（不被观看时只解析，不构建行；重新观看时快照）与 `rows`：先吸收实时变化，再把视口滚到所求行、按页读取（最多 512 行、约 256 KiB，至少一行），滚回底部，再吸收一次（全部视为改变、实际无差异）。备用屏显示时拒绝。
- 测试：随机分块喂入、穿插历史读取的引擎，与只喂不读的对照引擎逐帧一致；重绘不增加历史而同样字节作为输出会增加；换代、越界、备用屏的拒绝；OSC 8 在屏上与历史中一致；宽字符换行留 WrapPad；不被观看时照样记录历史。Debug 构建的 Ghostty 每加一行都校验整张页表，历史越长越慢（只在 Debug 下），所以与历史无关的洪泛测试（hc 落后重绘）不留历史。

### 2026-12-12 · Phase E-B1 第三步：每个活终端一个引擎，VT 线程池，Bulk 供历史页

- collied 从启动起跟随终端列表，为每个活终端开一个屏幕（attach 带 1 万行 hc 历史作种子），不再只在有人观看时才开：之后滚出屏幕的行都由引擎自己记录，保留软换行与链接。观看者只负责开关 `watch`（第一个观看者到来时开，最后一个离开时关）；没人看时引擎只解析。列表不再“第一个客户端来要时才连运行时”。
- 引擎不再各占一个线程，改为固定的 VT 线程池（机器核数，至多 4），按轮转分配，引擎在自己的线程上创建、终生不迁。每个线程按轮次工作：先答各引擎被问的（帧、历史页、观看开关），再让每个引擎吸收至多 64 KiB 输入，一个终端刷屏不会饿死同线程的其他终端。
- 输入经每终端 8 帧的有界队列进入引擎，队列满时 pump 不再向 attachment 要下一帧；hc 的 credit 本来就在帧被交出时发放，所以“消费后才给 credit”不需要改 attachment 接口：引擎跟不上时 hc 积压、丢弃并重绘（B1 第二步已把重绘与输出区分开）。
- 引擎的历史代号起点由 collied 随机取（64 位），重启后同一终端的旧行号不会被误认；`[terminal] scrollback_mib` 配置每个终端保留的历史（缺省 8，1–1024）；`[terminal] copy_on_select = true` 让桌面端用鼠标选中的文字在松开时即复制（缺省不复制，按 `y` 复制）。
- Bulk 不再按序作答：`Rows{term, generation, from, count}` 立即由引擎作答（`Rows` 或带当前历史范围的 `RowsRefused`），会话页也一样；blob 逐块轮流发送，至多 4 个同时在途（超过则暂不收新请求），其间到达的请求在块与块之间作答；`Cancel{id}` 停止发送该 blob，此后不再有它的任何帧。上传仍要求块连续到达。
- 手机端归约器的屏幕保存 `history`，并拒绝自相矛盾的帧：历史尾在头之前、链接越出本行、重叠、乱序、地址为空或超过 2048 字节。
- 测试：线程池单测（同线程上刷屏时另一终端照常吸收与作答；池与引擎都放下后线程结束）；e2e 中手机经 Bulk 读到滚出屏幕的行（含 hc 种子之前的首行与之后的输入），旧代号被拒为 Stale；blob 发送中请求的会话页先于 blob 结束到达；取消的 blob 不再有帧。

### 2026-12-12 · Phase E-B2：手机上的历史、滚动与链接

- 手机的历史缓存是纯状态，放在 core-reducer 的 `backlog`（不在归约器的 `Screen` 里）：按 128 行对齐的页向主机要，视野上下各 1024 行内的页取来并保留，更远的放掉；主机按字节上限截短的页从截断处补要；帧里的历史范围变化时跟随（换代或换宽度清空，顶部裁掉的行忘掉）；自相矛盾的页（行宽不符、样式缺失、链接越界或重叠）丢弃且视野移动前不再要；链路断开后未答的请求可再要。mobile-ffi 只做收发：`Engine::look` 给出视野，答复经 Bulk 路由回来，屏幕刷新时一并推送 `Update::Backlog`。
- 渲染器的竖直位置统一为一列行：历史自首个保留行起，然后是屏幕；视野顶部是带小数的绝对行号，`None` 表示跟随屏幕底部。滚动在调用线程上同步作答（返回实际移动的像素，未受边界限制时恰好等于所求），所以平台的惯性滑动能在边缘停下；放大后高于视野的屏幕也是这列的一部分，不再另有竖直平移。读历史时新输出不移动视野，回到底部即恢复跟随；换代时回到底部；光标跟随只在没有读历史时发生；打字、粘贴回到底部。
- 布局不再直接读屏幕：渲染器把视野内的行（历史行带各自页的样式表，尚未取到的为空行）与屏幕行合成一张网格，光标按位置换算或不在其中；首行的部分高度由绘制偏移给出。像素测试：回滚三行后的画面与一张以这三行历史为内容、光标不可见的屏幕逐像素相同。
- 备用屏上没有历史：屏幕放得下时滚动不移动画面，剩余量按行折算成滚轮发给程序（程序报告鼠标时为滚轮按键，SGR 或旧格式，坐标取屏幕中央；否则开了 1007 时为方向键，跟随应用光标键模式；都没有则不发），并算作已移动，惯性滑动因此继续滚动程序。
- 链接：OSC 8 来自行内，普通 `http(s)` 地址由 core-reducer 的 `links` 在逻辑行（按软换行连起来的行，至多 16 行）上查找，跨行的地址每行一段；句末标点与不配对的右括号不算地址，中文与全角标点终止地址；程序标记的链接优先。点按链接用系统浏览器打开（无可打开的应用时同点按别处：唤出键盘），别处仍唤出键盘。
- Android：拖动经 `pan` 同时处理横向平移与历史滚动；松手的惯性由 `OverScroller`（与列表相同的物理）逐帧喂给 `pan`，遇到边缘即停，按下即止。
- 测试：缓存的取页、补页、换代、裁剪、丢弃与拒绝；滚动模型的两端、跟随、备用屏与“恰好等于所求”；滚轮编码；地址查找（标点、括号、中文、跨行、宽字符与 WrapPad）；归约器拒绝自相矛盾的链接与历史；e2e 中手机引擎经真实主机与 hc 取回滚出屏幕的全部行。


### 2026-12-12 · Phase E-B3：选择与复制

- 选择是纯逻辑，放在 core-reducer 的 `selection`：端点是单元格之间的边界（行号 + 列），所以选中零个、一个或跨行的单元格都无歧义；长按取词时先看链接（程序标记的或普通地址），否则取词（跨软换行与 WrapPad，分隔符为空白与 `()[]{}<>"'\`|,;`），都不是时取单个单元格；取文本时软换行的行直接相接，硬换行处去掉行尾空白，WrapPad 复制为空。
- 选择期间画面冻结在开始时的屏幕上（不画光标），新输出照常进入归约器但不显示，所以选区下的文字不会变；结束后恢复跟随。选区里的历史行在缓存放掉它们之前钉在视图里，所以拖到远处再复制仍完整；仍有行没到时复制先要这些行，提示稍后再复制。
- 渲染器按行把选中的列画成半透明的光标色（在文字之上、光标之下），CPU 与 GPU 同样混合；`point_at` 把像素换算成最近的边界，`place_of` 把边界换算成视图像素，供手柄定位。
- Android：长按选词并震动，系统的浮动工具栏给出“复制”（Android 13 起系统自己提示已复制，不另弹提示）；两端用主题的 `textSelectHandleLeft/Right`，拖动瞄准手柄上方那一行的中间，按在视野上下边缘一行内时按深度自动滚动；点按别处、打字、按键、粘贴都结束选择。粘贴改经视图发出，以便结束选择。
- 顺带修正：VT 池里引擎与输入端被放掉时先响铃再丢发送端，线程可能在发送端还在时醒来、看到“仍活着”后睡去，这个引擎就不再被放掉（工作区测试在高负载下偶发超时）。响铃改为字段声明在发送端之后的 `Ringer`，发送端先没、铃后响；新测试连续开放 500 个引擎，引回旧顺序时三次中两次失败。
- 测试：选词（链接、跨行的词、单个单元格）与取文本；渲染器冻结后新屏幕不改变画面、选区内外逐单元格的颜色、解冻后画出新屏幕。

### 2026-12-12 · 同一台电脑上的 Windows 主机与 WSL 主机

- 部署时发现：WSL 用镜像网络时与 Windows 共用一张端口表，两边的 collied 虽各自只监听自己的 Tailscale 地址，后启动的一方仍在 27310 上得到 `AddrInUse`（登录时谁先起谁赢）。三方讨论（Claude、Gemini、GPT）一致决定：**端口仍是所有主机共用的常量 27310**，在造成冲突的那一层解决——Windows 的 `%UserProfile%\.wslconfig` 里 `[experimental] ignoredPorts=27310`（WSL 3.0.5 源码：被忽略的端口不经 Windows 分配，两种启动顺序都成立；WSL 自己的 tailscaled 经它自己的 TUN 收包）。否决的方案：端口池加并发拨号（每台主机的每次连接永远多一次竞速，主机的端口取决于启动顺序，ACL 要放一段端口）、在 Tailscale 状态里宣告端口（`PeerStatus` 没有应用可用的字段，Tailscale Services 要管理员逐台配置）、手机上手填端口（主机之间互拨仍无从得知）、由 Windows 主机代为宣告（两台独立主机互相依赖）。
- Collie 从不改 `.wslconfig`，也从不执行 `wsl --shutdown`（它结束所有 WSL 发行版）：端口被占时 collied 的状态是新的 `PortTaken { port }`（不再只是一行日志），照旧按倍增的间隔重试；`collie doctor` 据此说明，在镜像模式的 WSL 里（`wslinfo --networking-mode`）或 `.wslconfig` 设了镜像的 Windows 上，给出要写的那一行，保留文件里已有的 `ignoredPorts`；读不到文件时提醒手动保留；端口已被忽略仍被占时指向别的程序。两侧都给建议，因为两种启动顺序各会让一侧失败。
- 27311 原是推送中继的端口，推送中继删除后已无用处，不再保留。
- 测试：`.wslconfig` 的读取（大小写、注释、节）与建议的几种情形；e2e 中端口被占时状态为 `PortTaken`，放开后自己上线、状态为 `Joined`。实机验证（WSL 3.0.5，设置后 `wsl --shutdown` 一次）：Windows 主机在先、WSL 主机后起，与 WSL 主机在先、Windows 主机后起，两种顺序都在 27310 上线；手机对两台主机各保持 4 条连接；两台主机互相能连上对方的端口（主机之间只在跨主机调用时才拨，没有常驻连接）。

### 2026-12-12 · 第一轮审计的遗留项

- 三方讨论（Claude、Gemini、GPT）定案，细节见 `docs/polish.md`：远程桌面不设画质档位（只走直连、桌面多为静止画面、Moonlight 每次串流锁定码率）；加静音（只在手机上静音，按主机记住，首个采样之前生效）；画面避开摄像头挖孔，居中并只在必要时移动，串流分辨率取同一安全区域；终端按键栏改为一行放得下的 Esc Tab Ctrl ← ↓ ↑ →，⋯ 打开其余按键（含 F1–F12），方向键按住连发；键盘弹出只缩小视图，不改程序的网格。
- 终端视图的竖直位置从 `Option<f64>` 改为三种状态：跟随屏幕底部、光标所定（相对屏幕首行，随输出滚动一起移动）、阅读者所定（按历史行号，输出不移动它）。之前光标在矮视图里被定位后，一次滚出两行以上就被当作“在读历史”而不再跟随。

### 2026-12-13 · Phase F：安装布局与更新

- 起因：旧的 `collie update` 把四个程序逐个改名替换，中途被打断时目录里新旧混杂；`collie` 本身也在被替换之列，Windows 上 PATH 与服务短暂找不到入口。三方讨论（Claude、GPT 两轮反驳，Gemini 网页版此前建议同一方向）定案为**不可变的版本目录 + 一份原子替换的记录 + 永不替换的启动器**，细节见 `collie_config::install`：
  - `<dir>/versions/<x.y.z>/` 放一个版本的五个程序（collied、acp-worker、collie、collie-desktop 与启动器 collie-launch），在 `versions/.<x.y.z>.partial` 下载、校验摘要、逐个 `--version` 之后一次改名到位，此后不再改动；已有的同名目录摘要不符即视为损坏，无进程使用时重新取。
  - `<dir>/active.json` = `{version, previous, proven}`，写临时文件、fsync、改名替换。`<dir>/install.lock` 由更新独占持有，同时只有一个更新。
  - `<dir>/collie`、`collied`、`collie-desktop` 是同一个启动器，首次安装时放下（替换用户下载的那个 `collie`），之后只补缺失的，从不替换：它的约定（读记录、钉住、运行）是永久的。启动器按自己的文件名找到该运行的版本：新版本试运行期间只有 collied 用新版本，`collie` 与 `collie-desktop` 仍用旧版本，所以决定去留的始终是旧的 `collie`。服务单元与计划任务指向 `<dir>/collied`，跨更新不变。
  - 钉住：每个从版本目录运行的进程（四个程序都是）持有该目录 `.pin` 的共享锁；启动器先钉住再确认记录未变才运行，Linux 上把锁的描述符留过 exec（systemd 看到的仍是 collied 本身），Windows 上运行并等待、传回退出码，并忽略 Ctrl+C 交给程序处理。清理只删能独占锁住的旧版本，所以仍在运行的 worker 与它的 MCP 命令所在的目录不会被删。
  - 试运行与回退：写入 `{新, 旧, false}` 后重启服务并等待（含 `stopped.json`）：起来了，或只因旧版本写的库而停下（新版本的 reset-store 用来删它们），记为 proven；否则记录回到 `{旧, None, true}` 并再次重启。没有服务时（首次安装在 `collie service install` 之前）直接 proven，安装服务时再等它起来。`collie update` 若在决定前被打断，下次运行先按同样方式把它决定掉；`collie doctor` 报告未决定的更新。
  - `collie reset-store` 只在运行的就是已安装且 proven 的版本时执行：直接运行旧版本目录里的 `collie` 会被拒绝，并指向该运行的那个。
  - 偏离 GPT 的一点：启动器不记录"当前钉住的描述符"去关闭它，collied 经 exec 继承的锁会传给它的子进程，同一版本的目录因此可能比必要的多留一会儿；只影响清理的时机，不影响正确性。
  - `collie update --check` 在尚无发布时如实说明，不再说"已是最新"。
- 测试：记录的读写与试运行期间各程序的版本；解析时钉住；更新的安装、清理、被钉住的旧版本保留到进程结束、同一时间只有一个更新、损坏的版本重新取、回退（未起来、因其他原因停下）、因旧库停下仍保留新版本、中途打断后由下一次完成或回退、首次安装（替换下载的 `collie`，没有服务即 proven）；启动器的真实二进制测试：试运行期间 collied 与 collie 各自运行的版本、参数原样传递、退出码、运行中目录确实被钉住（去掉描述符继承时该测试失败）。


### 2026-12-13 · Phase F：其余各项（GPT 审计的发现，逐项先证后改）

- 协调：
  - worker 的回复（Prompt、Steer、Cancel、Abort、Resolve）在其事件写盘之后才发出；写不进时回复 `Refused` 并停止 worker。
  - 仲裁：同一会话对同一资源只排一次队；释放交接给下一个等待者后，再次查环，由交接关闭环的那次等待以 Deadlock 结束。
  - `Ticket` 带上 worker 的连接代次：发给已被替换的 worker 的答复丢弃，不会落到接替它的 worker 上。
  - 后台重探只结束它确实找到的那些边（`Msg::Reprobed{ticket, known, cycle}`）；`Request::Session.asked` 与 `Notice::Withdraw{asked}` 让撤回只针对那一次请求。
  - 取消：调用方连接关闭时，worker 以 `FromWorker::Withdraw{id}` 撤回仍在等的 MCP 调用；collied 把它从资源队列、会话等待、准入以及转发到的主机（`Notice::CancelWait{caller, asked}`）中一并移除，答复 Cancelled。此前被取消的等待仍在队列与等待图里，造成假死锁，并把同一会话的下一次等待当成重复拒绝。
  - 等待检查分清"未完"与"读不出"（`Checked::Unreadable`）：目标仍活时每秒重查，目标已去即拒绝；此前读不出日志的已死会话被永远等待。等待的时限从 collied 收到请求时算起，包括探测所用的时间。
- 实时：`LiveDown::Ended{ending}` 区分 `Stopped` 与 `Failed(why)`（主机在 watch 结束时探测 worker）；手机把失败的 watch 显示为同步中，1 秒后重看，每次翻倍至 30 秒。此前任何结束都显示为已停止，并对仍在运行的 worker 提供"恢复"。
- 附件：`BlobStore::keep` 刷新仍在的 blob 的时间并报告是否还在；worker 接受 prompt 或 steer 之前保住它引用的每个 blob，已被回收的拒绝（"重新附加"）。此前草稿中等待的上传可能在发送前被回收，prompt 不带附件发出。
- 网络线：`Reply::Worker` 去掉，命令的结果为 `Reply::Turn{turn, queued}` 或 `Done`，worker 的拒绝由主机映射为 `Refused`；worker IPC 的变化不再改变 `WIRE_HASH`。
- 终端：`TermUp::Kill{id}` 由 `TermDown::Killed{id, result}` 答复，手机的确认框显示主机的拒绝理由；手机把超过 `MAX_INPUT` 的粘贴分帧发送（此前整条链路被主机关闭）。冻结的选择保留其冻结代次的历史，直到选择结束（缩放后的重排不再顶掉它的行）。
- Bulk：发送中的 blob 不再让主机停止读取请求：超过四个的 blob 排队，排队中的也可 `Cancel`；手机在应用不再等待（图像滑出屏幕）或主机超发时发送 `Cancel`。
- 远程桌面：每次 `ScreenStart` 返回一个 hold，`ScreenPair` 与 `ScreenStop` 指明它；快速关闭再打开时，旧视图迟到的停止不再结束新的串流。
- 手机：选中的文件立即列出（上传中），读取期间不能发送；发送只清除它带走的文件。锁屏决定遇到会过去的拒绝（链路断开、主机或会话启动中、worker 不在）时重试至过期；可能已送达的不说成"已在别处决定"。
- collie-desktop：被拒绝的 prompt 回到输入框（在其后输入的内容之前）；一批事件在帧到期时即结束，持续输出不再饿死绘制；每次扫描读取在未跟随 worker 期间变化的日志（日志与 WAL 的时间和大小），会话在两次扫描之间开始又结束也能看到。
- 存储与 vcs：完整重建索引时先以序号 0 写入条目、再写文本、最后写真实序号，中途停下由下一次 reconcile 重建；jj 快照取 jj 报告中以 `templates.commit_summary` 标出的副本，而不是最新的兄弟提交。
- CLI：`collie screen setup` 在 Sunshine 停止后某步失败时，若它之前在运行就重新启动并说明；Windows 上 doctor 从注册表读取登录时的 PATH（系统的在前、用户的在后、展开变量），并检查已安装版本旁的 acp-worker 与服务 PATH 上的 hc。
- 测试：每项都有在旧代码上失败的测试（单元或 e2e），例外如下：后台重探的放弃路径与 Android 视图模型（依赖原生核心）没有自动测试，后者留待真机验收。CI 上偶发的 worker 测试失败是测试自身的竞态（写失败开得过早，打到 agent 启动事件的批量写），改为只让 prompt 的写失败。

### 2026-12-13 · Phase G-1：导入 Agent 自己保存的会话（与 GPT、Gemini 讨论后）

- 消息标识：ACP v2 的用户消息、Agent 消息与思考各有一套 ID，worker 以（种类，ID）为键；思考是独立的消息。v1 同样按种类区分。
- v2 只在 Agent 声明 stdio MCP 时提供 MCP 服务器；v1 与 v2 都在会话打开期间收到的内容折叠后才发 `Ready`。
- 列出：`acp-worker list` 在一个 Agent 进程内跟完所有分页（至多 2,000 个或 30 秒）。偏离 GPT 的分页 worker：ACP 的游标不必在进程之外有意义。
- 导入：`acp-worker import` 以重放打开 Agent 的会话（v2 `replayFrom: start`，v1 `session/load` 并保留重放），按 worker 的方式折叠，但不含轮次与审批；历史中未结束的工具调用标为取消。日志在草稿中建好后整体发布（`SqliteEventStore::import`），失败不留任何东西。之后由普通 worker 接手（v2 不重放地 resume，v1 优先 `session/resume`）。
- 工作区带上 Agent 的附加目录（`Workspace.dirs`），每次打开会话都提供给 Agent（v1 仅在其声明支持时）。
- collied：`Request::Import` 以主机上 Agent 自己的列表为准（目录、标题、附加目录不取自客户端）；写入索引后才答复，同一会话同时只导入一次，已导入的直接返回原会话。偏离：没有跨进程预约，因为只有 collied 导入（collie-desktop 不创建会话），因此 collie-desktop 也没有导入界面。
- 已绑定的会话不再悄悄新开 Agent 会话：Agent 明确拒绝重新打开时（`ResourceNotFound`、`MethodNotFound`、`InvalidParams`、不能重开会话；或 `AuthRequired`），worker 记下 `StateField::Unopened{why, gone}` 后停止，排队的提示保留；其余错误照旧退避重试。手机在 `gone` 时提供"在此新建会话"（同一 Agent、同一目录），否则提供恢复。不提供改绑：一份日志只绑定一个 Agent 会话。

### 2026-12-13 · Phase G-2：会话的改动、合入与丢弃（与 GPT、Gemini 讨论后）

- 工作树记下来源仓库与出发的分支（jj：书签），`Workspace.source`；快照没有来源。Direct 会话的基点用各自后端的 head（jj 为 `@-`）。
- 改动：`Request::Changes` 在 Ch0 上分页答复（每页至多 512 个文件、1 MiB 路径），一次列举的各页都是首页所取的状态（git 为临时索引写出的树，jj 为 `@` 的提交）；单个文件的补丁走 Bulk（`BulkUp::Patch`，至多 4 MiB，超出则截断并标明）。
- 合入：`Request::Land{session, at, message, integrate}`。只在会话自己的 `collie-<id>` 分支上提交，`at` 必须仍是审阅时的状态。整合不碰任何检出：已包含 → 检出中（Collie 不改它）→ 快进或 `merge-tree` 合并提交，按比较并交换移动分支。只有已包含、快进、合并会关闭会话；其余结果把提交留在会话分支上，会话仍可恢复，之后再合入会找到同一提交。jj 的合并以会话工作区的 `@` 生成，冲突时撤回。
- 丢弃：`Request::Discard{session, accept}`。不带 `accept` 时什么都不做，答复 `Reply::AtRisk`：会丢失的改动与新文件、未合入的提交、被忽略的文件（如 `.env`），以及一个 token（文件状态、head 与上述清单的摘要）。带上这个 token 才会丢弃，且只在工作树仍是用户看到的样子时；否则 `Refused::WorkspaceChanged`，手机重新取清单并说明已变化。手机总是确认，即使没有可丢失的东西。jj 只遗忘工作区，保留它的变更并报告。顺序为先标记、后删除，删除失败时再丢弃一次只做清理；合入的顺序为整合、标记、尽力清理（再检查干净，不强删）。偏离最初的 `force`（GPT 指出：强制跳过复查，警告之后写入的文件会不经展示就丢失）。
- 标记：`StateField::Closed(Landed{commit, into} | Discarded{kept})` 由一次性的 `acp-worker close` 写入（日志仍只有 worker 写），排队的提示被丢弃并写一条通知。worker 发现会话已关闭便不运行；collied 把这样的恢复答复为 `Refused::SessionClosed`。合入、丢弃、恢复、删除同一会话互斥（`SessionBusy`），同一工作区内还有会话在运行时拒绝（`WorkspaceShared`）。
- 合入后的改动从仓库读取：基点到合入的提交；丢弃后不再有改动可读。
- 关闭后 collied 把 `acp-worker close` 写下的事件送进收件箱（`max_seq` 前进、排队数清零），手机上已打开但已停止的会话在行的 `max_seq` 超过自己的镜像时重新同步，因此关闭在打开着的页面上即时出现。
- 手机：改动页底部在会话为工作树、未关闭时提供"丢弃"与"合入 <分支>"（运行中则提供关闭）；合入在底部表单中写提交说明（默认会话标题，失败后保留），开关决定并入或只提交；未关闭的结果以卡片说明下一步（检出中、冲突、分支移动、无分支、钩子改动），ID 与路径可复制。会话页：关闭优先于"无法重新打开"，不再提供恢复，丢弃的会话不再提供改动。会话行带上工作区模式（枚举）与将要合入的分支。
- collie-desktop：Ctrl+G 打开所选会话的改动，左侧是文件与行数，右侧是光标所在文件的补丁（与时间线中的 diff 同一渲染）；`r` 重新列举。它在主机上直接读仓库，规则与 collied 相同（`Workspace::changes_source`：工作区从基点到当前状态，合入后从仓库读到合入的提交，丢弃后没有可读的）。它不提供合入与丢弃：那需要互斥，只有 collied 能保证。
- 偏离：没有把关闭状态放进索引与会话列表（collied 在需要时读日志，手机从会话日志得知）。
- 后来发现（CI 上偶发）：打开着的会话在实时流结束前就收到了"日志前进"的行，于是不重新同步，此后也不再检查。现在会话进入"已停止"时也比较行的 `max_seq`，二者谁先到都会同步。

### 2026-12-13 · Phase G-3：并行运行（与 GPT、Gemini 讨论后）

- 一次运行把同一 prompt 交给几个 Agent（同一 Agent 可多次，作为多个样本），每个成员是同一仓库、同一提交出发的工作树会话。至多 8 个成员（`run::MAX_MEMBERS`）。
- `Request::CreateRun(NewRun{run, agents: [{agent, count, mode}], repo, base, prompt})`。`RunId` 由客户端选定：同样的参数再问一次得到同样的答复（指纹为请求编码的 BLAKE3），不同的参数被拒（`RunDiffers`）。未知 Agent、成员数为 0 或超过上限、基点解析不到（`NoSuchBase`，不 fetch）在保存前拒绝。
- 基点只解析一次（`vcs::start_point`：提交与命名它的分支），每个成员的工作树都从它出发并合入同一分支。顺带修正：原先 `vcs::worktree` 内部解析基点，传入已解析的提交会丢失分支；现在解析与建工作树分开，Create 与 spawn 也走同一条路。
- 运行保存在 `records.db`（collied 唯一写者），整条记录以 postcard 存放，由 `RECORDS_HASH`（`Run` 与 `KeptCleanup` 类型的 schema 哈希）与布局版本把关：别的构建写的文件让 collied 拒绝启动，`collie reset-store` 删除它（成员的会话保留）。不放进 `index.db`：索引可重建，运行的意图不能（从未启动的成员没有日志）。成员的会话也在来源中记下所属运行与序号（`SessionOrigin.run`，会话日志与索引的列），会话行带上它。
- 删除会话时对其伴随终端的处理（`KeptCleanup`：要停止的终端标签，各次尝试的累计结果）在会话删除之前写入 `records.db` 的 `cleanups` 表（布局 3）。主机重启后继续未完成的处理；会话仍在的记录说明删除没有发生，丢弃；已完成的保留 30 天，用来答复重复的 Delete 与 RetryShellCleanup。不知道的处理一律拒绝。
- 先保存再答复（`Reply::Run`），此时每个成员的 `SessionId` 已经定好；之后成员的进展以 `Notice::Run` 告知所有客户端，新连上的客户端在 `Notice::Sessions` 之后收到 `Notice::Runs`。工作树一个接一个地建（仓库锁），每建好一个就启动它的 worker，不等前一个 Agent 就绪。
- 成员阶段：`Waiting → Started（会话已存在）→ Prompted`，或 `Failed{why, started}`、`Cancelled`。没有会话的成员在报告为结束之前先扔掉它的工作树（先清理，后报告）。
- `CancelRun`：尚未建工作树的成员不再启动；已建好但未启动的扔掉工作树；已启动的照常作为会话继续。`ForgetRun` 只针对所有成员都已结束且没有任何会话的运行（例如全部在建工作树时失败）；有会话的运行在最后一个成员会话被删除时自行消失。
- 主机中途停止：重启时尚未启动的成员标为失败（"主机在它启动前停止"），已启动但 prompt 未送达的也标为失败但保留会话；从不擅自继续，以免未经同意消耗 Agent。
- `WIRE_HASH` 的 `Control` 树已超过 rustc 默认的常量求值步数，`long_running_const_eval` 在该 static 上放行（遍历与树大小成线性，必然结束）。
- 比较：`Request::RunSummary{run}` 按需读取，不在 collied 的主循环上，每个成员一个任务：最后结束的那一轮如何停止、该轮 Agent 的最后一条消息（前 600 个字符，标明是否截断，与 `session_read` 的最终回复同一规则）、是否已关闭，以及改动的文件数与行数（与 Changes 请求同一读法：合入后从仓库读，丢弃后为 `Discarded`，读不到时说明原因）。没有会话的成员没有比较项。状态与活动取自会话行，不重复。偏离 Gemini 的"在每个收件箱行上带最后回复"：重启后需读日志才能重建，且让每一行变大。
- 手机：mobile-ffi 按主机保存运行（`CoreListener::on_runs` 增删），会话行带 `run: RunMemberRef`；`create_run/cancel_run/forget_run/run_summary` 直通请求，成员上限由 `max_run_members()` 给出，不在 Kotlin 里写死。新会话面板多一个“并行”来源：每个 Agent 一个计数胶囊（点名字加一、点减号减一），共享工作树的仓库与基点字段；`RunId` 随参数变化才换新，所以同样的请求重试是同一次运行。收件箱把已知运行的成员会话收成一行（标题为 prompt 的首个非空行，副标题为 Agent 数、仓库与启动中/运行中/失败的计数，审批数合计），未知运行的成员仍单独列出。运行页从上到下排列成员：Agent、状态、`+增 −删 N 个文件`（点开该成员的改动页）、最后回复的前两行；点卡片打开会话。成员任一会话行变化或阶段变化时重新请求摘要。顶栏：未全部结束时“取消”，全部结束且没有会话时“移除”。合入与丢弃仍在各成员自己的改动页逐个进行。
- 桌面端：运行成员在会话列表第二行标出 `run <ID 前 6 位>/<第几个样本>`，同一运行的成员一眼可辨；比较与合入仍在各自会话中进行。
- 顺带修正：离开终端页后输入法仍可能调用 `finishComposingText`，打到已释放的 `TerminalView` 上崩溃（手机崩溃日志里的全部 7 次）；`LiveTerminal` 关闭后所有调用变为空操作。

### 2026-12-14 · Phase G-4：@ 文件提及与查看主机文件（与 GPT、Gemini 讨论后）

- 新 L2 crate `host-files`，collied 与 collie-desktop 共用：会话的根（0 为工作区，其后为额外目录，标签取能区分彼此的最短父路径）、一次遍历（遵守 `.gitignore`、`.ignore`、git 全局排除，跳过 `.git`/`.jj`，保留隐藏文件；有界：10 万项或 2 秒，超出后仍可按子目录或确切路径找到）、fzy 式模糊排序（文件名内匹配优先，返回匹配位置）、每个根一份列表供并发调用共享直到被遗忘、主机侧构造 `file:` URI（Windows 盘符、UNC、空格与 `#`）。不用 `git ls-files`（列出已删除与冲突重复项）与 `jj file list`（要么快照工作副本，要么看不到新文件）。
- 提示词改为有序的 `prompt::Part`（`Block(BlockContent)` 或 `Mention(FileRef)`，`FileRef` 为 `Workspace{root, path}` 或 `Absolute`），`SessionCommand::Prompt/Steer`、`WorkerRequest::Prompt/Steer`、`NewSession.prompt`、`NewRun.prompt` 都用它；块号由 worker 在解析后编排。运行成员的提及在各自工作树中解析。`Run.prompt` 为纯文本（`prompt::plain`：提及与附件显示为 `@名称`）。
- worker 收到提示词时解析提及（`acp_worker::mention`，在阻塞线程上读文件）：Agent 支持嵌入上下文（v1 `promptCapabilities.embeddedContext`，v2 `session.prompt.embeddedContext`）时，不超过 32 KiB 的 UTF-8 文本文件在原位置嵌入为 `Resource{text}`（此刻的内容，排队的提示词保留它），每个文件只嵌入一次，整条提示词至多 128 KiB；其余（大文件、二进制、目录、不支持的 Agent、Agent 尚未声明能力时）为带大小与 MIME 的 `ResourceLink`。不存在的路径、越出根、相对的绝对路径、设备/套接字/管道都拒绝整条提示词（`WorkerError::Refused`），不再静默丢弃。Agent 不接受的附件（图像、音频、嵌入文件）同样拒绝，取代原先的“附件未能发送”通知。
- `AgentInfo.prompt: PromptSupport{image, audio, embedded}` 记入日志，重启后仍知道 Agent 接受什么。`Resource` 新增 `name`（提及的路径；Agent 自己的资源没有），手机以它显示。测试用的假 Agent 默认声明全部提示词能力，`text_only` 时一项不声明。
- 草稿是结构化的：文本加提及范围（手机为 UTF-16 偏移，桌面为字节偏移），经 prompt、steer、排队与发送失败的回填（失败的草稿连同提及回到输入框，置于其后输入的内容之前）。手机在 `InputTransformation` 中按每次编辑的变化表移动提及：在边缘被删短（退格、向前删除，或输入法把整词改短一字）即整段删除并轻振，在内部编辑即降为纯文本；提及以 `OutputTransformation` 的样式画为文本背后的着色范围，不是行内控件。桌面编辑器的光标与删除把提及当作一个整体。`mobile-ffi` 的 `prompt`/`steer` 接受 `MentionArg{start, end, file}` 并校验范围落在字符边界、不重叠。
- 桌面保存的状态（`Kept`）还包括新会话表单（打开的或搁置的）和每个未确认启动的 Start（表单、所发请求、失败原因）。Start 只在包含它的副本写入之后才发出；写不了就留在失败的启动中并说明原因，被它的编辑替换的那个 Start 恢复原状。重开的桌面把 Start 视为未答复，可按原样（同一会话与提示 ID、同一终端尺寸）重发，由 collied 按日志答复。
- `@` 选择器：仅当 `@` 位于开头、空白或开括号/引号之后时触发（`a@b.com` 不会）。新请求 `Request::Files{session, query, limit}` → `Reply::Files(FilesFound{roots, hits, complete})`，collied 用 `host_files::Finder`，每个根的列表在会话一轮结束时遗忘；桌面直接在本机用同一个 Finder。手机先显示“本会话涉及”（工具调用的位置，最近的在前），再显示工作区文件；主机未答时以上次的结果在本地按子序列收窄，过期的回答按代次丢弃，等待超过 120 ms 才出现细进度条。行内显示类型图标、匹配字母着色的文件名、从开头省略的父路径。桌面是光标处的带边框弹层，↑/↓ 或 Ctrl-N/P 移动，Tab/Enter 选取，Esc 关闭（同一个 `@` 不再自动打开）。
- 与约定的出入：“涉及的文件”只取工具调用的位置，未另取 Changes（编辑本就是带位置的工具调用，另取会多一次分页请求）；行尾的预览按钮随查看器（G-4 第 5 项）一起加入。工具调用的位置从此是结构化的 `LocationView{path, line}`，不再拼成 `path:line` 再在手机上拆开（Windows 路径含冒号）。
- 查看文件（G-4 第 5 项，主机侧）：`BulkUp::File{id, source, around}`，`FileSource` 为 `Workspace{session, root, path}`、`Absolute{path}`、`Revision{session, at, path}`（Changes 审阅时的状态；删除的文件读 `base`；已落地的会话读落地提交，`base` 不变；状态已不保存时明说）。手机上嵌入的副本（Captured）不经主机。每个文件由一个任务读取，经容量为 1 的通道交给连接，连接慢则读取随之放慢；取消或客户端离开即停止；每个客户端同时至多 4 个。设备、套接字、管道在打开之前拒绝；目录、越出根的路径、以绝对路径之名给出的相对路径都拒绝。文本至多 2 MiB，截在行尾（单行过长时截在字符边界）；所求的行在其后时，从该行之前至多 200 行（且不超过窗口的三分之一）读起，`first_line` 说明窗口从哪行开始；前 8 KiB 含 NUL 或不是 UTF-8 即为二进制，只说明类型与大小；图片至多 16 MiB 整个发送，更大的按二进制说明。读取前后大小或修改时间不同则标记 `changed`。读修订用 `vcs::file_at`（git `cat-file blob`，jj `file show`），流式读取，提前丢弃即终止子进程。
- 发现 `cargo xtask e2e` 的清单漏了 `changes`、`landing`、`import`、`runs` 四个需要二进制的测试文件，CI 从未运行过它们；已补上。
- 查看文件（手机侧）：`ViewerScreen` 一行一个惰性项，行号栏固定（不换行时随横向滚动反向偏移，看起来不动），整体一个横向滚动、宽度按最宽行的单元格数估算（宽字符两格、制表符四格）；整段文本在后台线程高亮一次再按行切分（跨行的字符串与注释正确）；换行按扩展名记住，Markdown、log、txt 默认换行；查找显示“第 n 处，共 m 处”（至多一万处）及上一处/下一处；跳到行；指定行显示在三分之一高处并着色，越出窗口时按该行重新读取；长按选行后可复制或“在提示词中提及”（以 `@文件 (第 a–b 行)` 加入该会话的输入框，经 `Collie.addToComposer`）；Markdown 默认渲染、可切换源码；图片在中性底色上，双指缩放、拖动、双击放大；二进制只说明类型与大小。入口：工具调用的位置（带行号）、`file:` 链接、嵌入的副本（“打开”显示随提示词发出的内容，菜单里可打开当前文件）、Changes 中的“查看整个文件”（按审阅时的状态，删除的文件看 base）、`@` 选择器每行的预览按钮。查看器的来源编码在路由参数里，嵌入副本只存在内存中（进程重启后说明已不可用）。
- Ghostty 1.1.0（G-5a）：libghostty-vt 换成 1.1.0 发布版（tag `vt-1.1.0`，C ABI 自 1.0 起稳定），Rust 封装取自 libghostty-rs 0d92d01e，Zig 0.17.1。构建脚本按发布的 `SHA256SUMS` 校验源码包和 Zig 依赖包，打补丁后离线构建（不再走 Zig 自己的下载，它在代理后会失败）。补丁：0001 主屏历史计数改为独立的 `ghostty_terminal_primary_history`（旧的数据标签 33 已被上游占用；`grow` 与新的 `Limits.enforce` 两处裁剪都计数）；0002 同时给出列数和行数的 Kitty 放置保持宽高比并居中（Kitty 规范如此，Ghostty 原本拉伸）。旧补丁“不重排的 resize 清掉被截断的宽字符”已在上游，删除，回归测试保留。mode 2027 改用 `set_default_mode`，RIS 后由 Ghostty 自己恢复，删掉了手写的 RIS 扫描。引擎创建与每次 resize 都按 hc 报给程序的 10×20 像素单元格。`crates/term-vt/tests/kitty.rs` 逐条验证旧版的缺陷均已修好（相对放置、重传、`d=r`、上传中途删除、RIS 后的存储上限、正好满额的淘汰、裁掉的行不再画在原点）、补丁 0002、hc 重绘（已滚入历史的直接放置保留，屏上的随清屏删除）、占位符解析为虚拟放置，以及动画不 tick 时停在当前帧。另：工作区的 `exclude = ["vendor/*"]` 实际不生效（cargo 不支持通配），改为 `["vendor"]`；check-layers 把工作区外的路径依赖当作外部依赖。
- 终端图像投影（G-5b）：每个窗口（屏幕、每页历史）一份绘制列表 `ImageDraw{key, image_width/height, source, x, y, width, height, clip: CellRect, layer}`，坐标为主机像素（`TermSnapshot.cell_px` 声明 10×20），从窗口首行左上角起算，可为负。列表顺序即绘制顺序（layer、z、图像、放置、行、列），层内按序画；直接放置至多 256 个、占位符行段至多 1024 个，超出时保留最上层。占位符放置由补丁 0003 给出行段在虚拟网格中的位置，term-vt 据此算出整个放置的一个统一矩形（与 0002 相同的取整：居中、保持宽高比），各行段只是不同的 `clip`，拼接处没有缝；占位符单元格以空白发送，只保留背景色。`ImageKey` = BLAKE3(宽, 高, 像素格式, 像素)，按 Ghostty 的图像 generation 只算一次（同一张图在任何终端、任何 ID 下同一个 key）。`TermDiff.images` 只在列表变化时携带（最后一张消失时为 `Some([])`）。历史页 `TermRows` 带自己的 `images` 和读取时的 `image_rev`；`History.image_rev` 在主屏图像存储变化且“影响历史的放置”（起点在历史中的放置、全部虚拟放置）的指纹变化时前进，纯输出从不改变它。手机端 `Backlog` 对 `image_rev` 不符的页保留行、隐藏图像并重新请求；页可能先于帧到达，所以修订号随页带回而不是由客户端推断。Ghostty 只接受直接传输（文件、临时文件、共享内存一律关闭），每屏 64 MiB，分块上传计入同一上限；PNG 解码器在任何 Ghostty 调用前全局安装（`term_vt::ghostty_ready`），按 Ghostty 的分配器限额先分配再解码。实测（真 hc）：程序在附着期间写出的图像随输出到达；hc 的重绘（他人 resize、附着、积压丢弃）清屏时，屏上的直接放置随之删除，占位符放置随 hc 重绘的单元格回来。
- 终端图像经 Bulk（G-5c）：`BulkUp::TermImage{id, term, key}` 的回答是 PNG 分块加 `ImageEnd`，或 `ImageRefused::{Gone, TooLarge}`（解码后超过 `MAX_TERM_IMAGE` = 32 MiB）。引擎为图像算 key 时就把像素拷一份交出（`VtEngine::captured`），VT 线程每轮把它们放进主机的图像库；库里像素和 PNG 合计 64 MiB，按最近使用淘汰，10 秒内用过的在两倍预算以内不淘汰，所以拉取与图像被删除赛跑时仍能拿到。库里没有时再问该终端的引擎（图像还在就重新拷出），都没有才是 `Gone`；按终端取，别的终端画过的同一张图不算数。PNG 在阻塞线程上编码（Fast 压缩、Sub 滤波），全主机同时最多 2 个，编码一次后库里改存 PNG。每个客户端同时最多 8 个图像任务，`Cancel` 中止任务，连接断开时全部停止；文件读取与图像拉取共用这套按请求的任务表。三方讨论后决定不在 hc 重绘后恢复直接放置（见 polish G-5 “Decided against”）。
- 手机上的终端图像（G-5d）：渲染器每帧把视野内各窗口（屏幕、每页历史）的图像放到网格上，按轴把主机像素换成本机格子像素（程序是按格子排版图像的，所以跟着格子走，格子比例不同时图像随之略变形，而不是和文字错位），再裁到它的格子、它的窗口和网格；纹理坐标用线上的图像尺寸算，与解码尺寸无关。它向引擎要视野内的图像和上下各一屏的图像（视野内的排在前），引擎按“每个视图的第一张、再第二张……”的顺序取，每个终端同时 2 张、全手机 4 张，已不被任何视图需要的取消（甩远了），多个视图要同一张只取一次。PNG 在阻塞线程上解码：先读头部检查尺寸（每边 16384、解码后 32 MiB），按视图长边的两倍缩小，预乘后再逐级减半成 mip 链；解码结果在引擎里按最近使用保留 96 MiB，GPU 纹理另有 64 MiB 预算。主机说某终端已没有的图像记住不再问；其他失败在视图重新需要时再试。绘制顺序 GPU 与 CPU 一致：背景下图像、单元格背景、文字下图像、文字、文字上图像、覆盖层；为此每行的实例缓冲分成背景段和前景段。取样层级使屏幕上每一步缩小不到两倍，放大超过两倍时用最近邻，保持小图清晰；CPU 的双线性与 GPU 采样器同式，等价测试含三层图像。图像 150 ms 内未到才画一块淡色方块，失败则保持格子原样。长按图像在查看器打开主机上的原图（PNG），查看器对所有图片新增保存（系统文件选择器）和分享（FileProvider，只保留最后分享的一份副本）；轻点仍归程序。
- 桌面端的终端图像（G-5e）：开始读键之前向外层终端发一次 Kitty 图形查询、XTVERSION 和 DA1，最多等 200 ms，以 DA1 的回答为结束，其间的输入一并丢弃；Windows 控制台不问。只有回答了图形查询且名字是 kitty 或 ghostty 的才走图像（只有它们画占位符单元格；WezTerm 等能画图但没有占位符，在面板里会盖住桌面自己的文字，所以算作文字）。这时每张图编码成 PNG（在阻塞线程上）只发一次（`a=t,f=100,q=2`，24 位 ID，按 4096 字节分块），每个尺寸和源矩形一个虚拟放置（`a=p,U=1`），单元格画占位符：前景色是图像 ID，下划线色是放置 ID，两个变音符号是行列（Ghostty 列出的 297 个，超出的图改为标签）。只占程序留空的格子。其他终端在留空的格子上画暗色的 `[img 800×600]`，放得下时加框。10 秒没画到的图从外层终端删掉，换看别的终端时全删；退出和 panic 时（在离开备用屏幕之前）删掉发过的每一张。测试把桌面发出的字节和画出的格子喂给作为外层终端的 Ghostty，它在预期的格子上画出了同样的像素；真实 Kitty、Ghostty 和 Windows Terminal 中的手动检查尚未做。
- 终端里手动启动的 Agent（G-6）：三方曾提议在收件箱里把它们列为可打开终端的条目，做完后用户决定收件箱只显示 Collie 会话，因此撤回；它们经 Import（关闭后）进入 Collie。保留的是 hc 报告的终端前台程序（`TermInfo.pid`、`foreground`；hc 读不到目录时 Linux 上从 `/proc` 读该终端会话的前台进程组），桌面端的终端列表以它开头显示正在运行的程序。
- 主机卡片不再重复：手机记住每个用户添加的地址到过哪台主机，此后该地址只以那台主机出现，不再在它旁边另列一张“未到达”卡片；每个拨号目标（用户添加的地址和主机告知的地址）最后一次失败的原因都保留，主机未连接时它自己的卡片显示原因，协议不同（一端需要升级）优先。此前只有用户添加的地址记录失败，主机升级到新协议的过程中会短暂出现一张“另一协议”的重复卡片。
- 终端图像的限制与手机解码（H-7、H-2）：主机与手机用同一组限制（`core-schema` 的 `MAX_IMAGE_SIDE` 16384、`MAX_IMAGE_PIXELS` 2^24 像素，按像素数而非字节，与格式无关）。手机逐行解码非隔行 PNG，预乘后直接面积平均到目标尺寸，峰值只有目标位图加两行累加；隔行 PNG 先整帧读出。视图要图时带上主机上的尺寸，引擎在发出请求前就为它预留 PNG 上限与解码后位图的内存，合计不超过 96 MiB（单张超出的独自进行），满了就按优先级等待；到达时已无视图要的图不再解码；PNG 超过按尺寸算出的上限即取消。
- 手机的主机存储（H-5、H-6）：`hosts.db` 升到第 3 版，用户添加的地址在主机应答之前是待定的，之后归那台主机所有（`seed.host`，重启后仍在，换了主机就改绑）。绑定发生在判断重复链路之前，所以一个指向已连接主机的别名地址也会被记下；忘记主机时在一个事务里删去它、它应答过的所有地址和它被告知或到达过的地址，并停止这些地址的拨号。旧版的 `hosts.db` 按既定规则被拒绝，App 提示重置后重新添加主机。偏离 Gemini 的提议：没有把已知主机与地址并成一张表，因为已知主机是 Tailnet 每次整体告知的、可整体替换的事实，地址是用户的；两者通过 `seed.host` 关联，各自只有一个来源。
- 图像查看器（H-12、H-14、H-15）：主机只有在读出文件头里的尺寸后才把文件当图像（PNG、JPEG、GIF、WebP，类型以文件头为准而非扩展名），否则当二进制描述。从终端长按打开的图先显示终端里已经画好的那份（渲染器记下每张画出的图所用的位图，经 `TerminalView::image_preview` 给出），原图到达后淡入，同一个缩放与平移落在同一处，加载时顶部一条细进度线；原图读取失败时保留副本并安静地说明，可重试。没有副本时原图解码失败就直说无法显示，保存仍可用。缩放围绕双指中心，双击在 1× 与 2.5× 之间以弹簧切换，窄于视图的一轴保持居中，平移不出图像，松手后惯性滑动；原图最多解码到屏幕长边的三倍、1600 万像素。
- 落地与丢弃的保护（I-1 至 I-4）：落地前检查工作树在它自己的分支上、该分支没有在别处检出、没有进行中的合并/变基/拣选/回退、没有未合并的路径、没有与提交和文件都不同的暂存内容（提交文件会丢掉它）；jj 检查从目标书签（无则根）到 `@` 之间有冲突的变更。任何一项不满足就拒绝并说出路径，什么都不动。丢弃只针对会话自己的分支：工作树切离它或它在别处检出就拒绝，确认令牌包含该分支的提交，删除时比较并交换。不在版本控制中的文件（未跟踪的逐个列出，忽略的目录作为一项；jj 也会列出与被跟踪文件同目录的忽略文件）连同目录内每个文件的大小和修改时间都进入令牌，读不了就拒绝。落地后若工作树还有这些文件就保留它，清理由用户确认的丢弃完成。

