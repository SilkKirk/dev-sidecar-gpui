# 配置参考

## 位置与加载

默认数据目录：

```text
%USERPROFILE%\.dev-sidecar-gpui\
├─ config.json5          # 用户配置（JSON5）
├─ config.json5.bak      # 最近一次覆盖保存前的完整配置（仅后续保存时存在）
├─ ca\
│  ├─ root-ca.crt        # 本地根证书（PEM）
│  ├─ root-ca.key        # 根证书私钥（PEM，仅本机）
│  ├─ root-ca-pair.intent.json  # 提交中的根证书/私钥新值，仅提交或恢复期间存在（含私钥，本机私有）
│  └─ .operations.lock   # CA 操作跨进程私有 OS 锁（空文件，长期保留）
├─ logs\
│  └─ traffic.jsonl      # 每次请求一行 JSON
├─ system_proxy\
│  └─ ownership.json     # 系统代理归属记录：endpoint、原值快照与 v3 applied 预期受管字段（仅应用后存在）
└─ toolchain\
   ├─ git.json           # Git 配置的应用前快照（仅应用后存在）
   ├─ npm.json           # npm 配置的应用前快照
   └─ pip.json           # pip 配置的应用前快照
```

设置环境变量 `DEVSIDECAR_HOME` 可以整体替换本应用数据目录（包括 `toolchain/` 快照），适合测试或多实例；它不会改变 Git、npm、pip、Yarn Classic、Yarn Berry 的用户级配置文件路径。默认目录是独立的 `%USERPROFILE%\.dev-sidecar-gpui\`，不再读写上游 Electron 版使用的 `%USERPROFILE%\.dev-sidecar\`；需要沿用旧目录或迁移旧配置时，可设置 `DEVSIDECAR_HOME`，或手动复制 `config.json5` 与 `ca/`。该默认目录隔离从 `v0.8.0` 起正式发布；`v0.7.1` 及更早附件仍使用旧 `.dev-sidecar` 目录。

首次启动时，如果 `config.json5` 不存在，会把内置默认配置写入该路径。若已有文件但解析/校验失败，界面会显示错误，并通过与正常加载相同的有界普通文件读取和共享私有原子写入器把原文件备份为 `config.invalid.json5`（Unix 0600 / Windows 受保护 DACL），再临时使用内置默认配置；修复配置后重启即可。读取现有 `config.json5`（启动加载与保存前备份）会先检查普通文件并按 8 MiB 上限有界读取（`MAX_CONFIG_FILE_BYTES`）；超限、非普通文件或非 UTF-8 配置会报错且不覆盖原文件。`version` 当前仅接受 `1`；未知版本会明确拒绝，不静默按旧结构加载或覆盖。

界面中的规则开关、端口和设置修改会以普通 JSON 写回 `config.json5`（JSON5 的超集），手工写的注释不会保留。保存先校验并取得保存锁（`.config.json5.lock` 经共享私有锁原语创建，Unix 0600、Windows 受保护 DACL），再通过共享私有原子写入器提交上一份完整文件到 `config.json5.bak` 和新配置；两者都使用同目录唯一临时文件、同步后替换，Unix 从创建起 0600，Windows 使用受保护 DACL，失败保留旧文件并清理临时文件。写入失败不会截断旧配置。界面修改若保存失败会回滚对应内存开关/端口/规则，并在运行中重载旧规则集合；规则开关、修复、模板、JSON5 导入与规则包应用在编译、热更新或保存失败后都会尝试把回滚后的规则加载回运行中代理，若热表回滚也失败会同时报告两个错误并提示运行中规则可能与内存配置不一致、需停止并重启代理。也可以直接编辑文件后重启应用。

本地 CA 的根证书与私钥位于 `ca/root-ca.crt`、`ca/root-ca.key`。读取这些文件与回滚副本要求普通文件并按 1 MiB PEM 上限有界读取；`root-ca-pair.intent.json` 读取（metadata 与 `take(上限+1)` 二次校验）上限 256 KiB；超限/非普通/非 UTF-8 报错且不覆盖或删除证据。两文件提交前先用私有原子写入器保存 `ca/root-ca-pair.intent.json`（严格 JSON v1、上限 256 KiB），其中含上一文件指纹/缺失状态与待提交的新证书和私钥；提交完成、回滚成功或下次恢复补齐后删除。下次加载/重置先恢复未完成意图：现有文件仍是旧状态或已是新值时补齐到新证书对；若文件被外部改为其他内容、意图损坏/未知版本/超限，则报错并保留目标与意图证据。意图包含私钥副本，Unix 为 0600、Windows 为受保护 DACL，需与私钥同样保护。该恢复与生成由 `ca/.operations.lock` 私有独占 OS 文件锁串行（标准库 `File::try_lock`，Unix 0600/Windows 受保护 DACL，不删除；最多等待 5 秒、10 ms 重试），超时/锁错误在修改任何 CA 文件前报错；只防协作的本应用实例，外部工具绕过锁或删改锁/CA 文件不在保证内，界面仍阻止并发证书操作。叶证书只存在内存缓存中，有效期 365 天，并在到期前 1 天进入续签窗口；缓存最多保留 256 个主机条目，超出时淘汰最久未使用项（已持有 `ServerConfig` 的活跃连接不受缓存淘汰影响）。重新生成根证书不会自动从系统信任存储移除旧证书，界面会提示先移除旧根再信任新根。Windows 的“安装到当前用户”启动 `certutil` 安装流程并在后台等待退出（最多 300 秒，超时会结束子进程），成功退出后以 `certutil -hashfile` 的 SHA-1 指纹核对 `certutil -user -store Root` 列表是否包含该证书：命中显示成功提示，未命中显示警告，核验命令失败显示错误。该列表命中检查不等同于验证系统策略或浏览器实际信任；Windows 还可显式准备移除当前根证书信任：后台计算当前文件 SHA-1 并只读检查当前用户 Root 列表，包含时显示完整指纹与待确认，用户确认后才 `certutil -user -delstore Root <40位SHA1>`，执行前复核当前文件指纹，300 秒超时则 kill/wait 报错，退出后重新列出 store 验证目标指纹已不存在才成功、仍存在为警告。移除只影响该指纹的当前用户 Root 信任，不删本地证书、不自动清理其他/未知旧根；不能从界面取消正在进行的 certutil 调用。其他平台只显示手动信任指引，不会自动安装或移除。GPUI 启动时在后端线程准备 CA 材料（`ensure`），页面先显示“准备中”，期间拒绝安装、移除预览/确认与重新生成；点击“重新生成根证书”也在后台线程执行 `reset`（`ds-ca-reset`），由 UI tick 应用结果，同一时刻至多一个重新生成在途（未知/过期结果丢弃），线程启动失败立即报错，成功后更新指纹并提示移除旧根。Windows 安装/移除流程中的 `ensure` 也移入各自后台线程（成功后经 `CaCompletion::Fingerprint` 更新指纹，可能等待 CA 文件锁但不阻塞界面）；非 Windows 安装提示分支的 `ensure` 也在后台线程 `ds-ca-guide` 执行并显示手动信任指引（线程创建失败回退同步）。

### 完整配置备份（本地剪贴板）

“系统与设置”页提供完整配置备份导出、校验预览与显式确认恢复；只在用户点击时读取/写入剪贴板，不联网、不写额外文件。备份格式为严格 JSON，`format = "dev-sidecar-gpui.config-backup"`、`version = 1`，包含 `created_unix`、`checksum_sha256` 和完整 `config` 对象（全部规则及 `server`/`system_proxy`/`dns_routing`/`autostart` 等字段）。`checksum_sha256` 对当前完整 schema 的 `config` 规范化 JSON 计算 SHA-256，同时兼容按备份中原始 `config` 紧凑对象计算的校验和（保留字段顺序）；因此旧版导出后来才新增且有默认值的字段时，只要原对象未改动仍可校验并取默认值，字段缺失、重排或任何值改动均可能导致不匹配。导出与解析上限均为 16 MiB（配置加载上限 8 MiB 的两倍，覆盖完整配置及 JSON 元数据/格式化开销），导出超限会拒绝而不是生成无法恢复的文本，并拒绝未知嵌套字段、格式/版本不符、校验和不匹配或无法通过 `Config::validate` 的配置。备份可能含规则中的静态敏感头或镜像 URL，必须按敏感配置处理；不包含 `ca/root-ca.key`、`ca/root-ca.crt`、`toolchain/*.json` 快照、系统代理归属标记或 `logs/traffic.jsonl`。

- 按钮 `config-backup-copy` 只把带校验和的备份复制到剪贴板，不写文件。“校验剪贴板配置备份”（`config-backup-inspect`）只解析并预览规则数、创建时间、校验和前缀以及是否与当前一致；不会修改任何配置。
- 预览后点击“恢复配置…”（`config-backup-restore`）只进入待确认状态，必须先停止代理；再点“确认恢复配置”（`config-backup-confirm`）才用候选配置覆盖内存并原子保存，保存前自动备份当前配置到 `config.json5.bak`；保存失败回滚内存。点“取消”（`config-backup-cancel`）不修改配置。
- 恢复只写 `config.json5`，**不会执行系统副作用**：不改系统代理、DNS、hosts、工具链文件、CA 信任、监听端口（下次启动生效）或开机自启注册表。`autostart` 是系统 Run 项的真实镜像，因此恢复时忽略备份中的该字段并保留当前值，避免配置与注册表不一致；如备份的 autostart 与当前不同，预览会明确提示。restore 不包含 CA/工具链恢复，完整跨机迁移仍需分别处理这些本机状态。

## 顶层结构

```json5
{
  version: 1,
  server: { /* ... */ },
  system_proxy: { /* ... */ },
  toolchain: { git_no_proxy: [] },
  dns_routing: { /* ... */ },
  logs: { /* ... */ },
  autostart: false,
  rules: [ /* ... */ ],
}
```

### `server`

| 字段 | 默认值 | 说明 |
|---|---:|---|
| `host` | `"127.0.0.1"` | 监听 IP，仅接受回环 IP 字面量（如 `127.0.0.1`、`::1`）。当前版本没有代理认证或来源白名单，配置校验会拒绝 `0.0.0.0`、`::` 或局域网/公网地址并给出可操作错误；系统代理仍指向回环地址。 |
| `port` | `31181` | 与上游一致的默认端口，范围 1024–65535（界面限制；配置校验只要求非 0）。 |
| `intercept` | `true` | 是否对命中启用非 `pass` 规则的 HTTPS 主机做 MITM。关闭后 HTTPS 只做隧道转发，HTTPS 上的规则动作不生效。 |
| `verify_upstream_tls` | `true` | 校验上游 TLS 证书。关闭会接受任意上游证书，仅建议排障时使用。 |
| `default_timeout_ms` | `20000` | 超时（毫秒），允许 100–86400000；上游 TCP 连接、TLS 握手、首次读取上游响应头、响应头跨首读聚合阶段后续读取的完成截止时间，以及 `stream_request_body` 开启时请求体每次读取/写入/flush 的时限（毫秒）。缓冲请求体（含 `Expect: 100-continue` 写）从开始读取到完整缓冲共享 `min(default_timeout_ms, 剩余总预算)` 的期限，超时返回 400/Failed、释放并发额度且不连上游；带响应头编辑的收集使用 `min(default_timeout_ms, 剩余总预算)`，超时在写客户端前返回 504/Failed（其他读取/改写错误为 502）。普通转发响应的客户端响应头/已读正文前缀写入与正文流式中继（定长、chunked、close-delimited 重分帧及未改写响应）同样对每次客户端写入/上游读取应用该无进展时限；超时在已写部分后只记 Failed 并关闭连接，不伪造新状态或终止块。本地 Redirect/Block/Mock 响应、本地错误响应及 `100 Continue` 的整次写入也受该毫秒数上限（整次完成时限，非分段无进展重置）；超时按写失败处理，不进入本地 keep-alive。CONNECT 200 回复、上游请求写/flush 与失败收尾的 flush/shutdown 也有期限。错误日志不拼接原始 Content-Length、Transfer-Encoding、chunk 长度或行文本。不透明 CONNECT、WebSocket 升级隧道与不缓存正文的整体响应不受该毫秒数作为隧道总寿命约束；可选空闲/总寿命见 `opaque_connect_idle_timeout_secs`、`websocket_idle_timeout_secs` 与 `tunnel_total_timeout_secs`。普通转发请求的所有阶段 I/O（请求体读取、上游 TCP/TLS 连接、上游请求写入/flush、响应头读取/聚合、响应头与正文写回、流式中继、收尾 flush/shutdown）统一使用 `min(default_timeout_ms, 剩余总预算)`，预算从进入请求处理起按 `transfer_total_timeout_ms` 扣减。 |
| `max_request_body_bytes` | `33554432` | 单请求体上限（32 MiB），允许 1–268435456（256 MiB）。 |
| `max_header_bytes` | `65536` | 请求头上限，以及需完整收集的转发响应头上限（64 KiB），允许 256–1048576（1 MiB）。 |
| `max_connections` | `512` | 同时接受的客户端连接总数上限，允许 1–4096；包含握手、普通请求、keep-alive 与不透明 CONNECT 隧道。超限连接不进入处理任务，立即尝试返回 `503 Service Unavailable` 并关闭。每目标并发另由 `max_concurrent_per_target` 限制；请求速率、总墙钟、流式上传与缓冲请求体并发另有以下上限。 |
| `max_concurrent_per_target` | `32` | 每个目的地在途转发交换或不透明 CONNECT 隧道上限，允许 1–512，旧配置缺字段取默认值。键为 `(协议, 规范化上游主机, 上游端口, 有效 SNI)`：HTTP/HTTPS/WS/WSS 使用实际协议，HTTPS/WSS 的有效 SNI 取 `rewrite_host.sni` 或上游主机，HTTP/WS 忽略 SNI；不透明 CONNECT 使用 `connect` 协议键。本地 Redirect/Block/Mock 不占额度；MITM 外层 CONNECT 不单独计数，按内层每个请求的实际目标计数；上游池空闲连接不计，只计在途 HTTP 交换、WebSocket 隧道或 CONNECT 隧道。许可在读取/转发请求体、连接上游或写成功响应头前非排队获取，覆盖整个交换/隧道并在结束或失败后自动释放；超限在成功响应头前返回 `503 Service Unavailable`/Failed，不排队、不重试。该配额不是隧道或下载总寿命限制。 |
| `max_concurrent_stream_uploads` | `4` | 同时处于流式请求体转发的数量上限，允许 1–64，旧配置缺字段取默认值。只对启用 `stream_request_body` 后实际进入固定长度/精确 chunked 流式路径的转发请求生效；额度在向上游发送正文（或失败）后立即释放，不覆盖后续响应下载。额满时在发送 `100 Continue`、读取正文或连接上游前返回 `503 Service Unavailable` 并记 Failed，不排队等待。 |
| `max_concurrent_buffered_request_bodies` | `8` | 同时缓冲的非流式转发请求体数量上限，允许 1–64，旧配置缺字段取默认值。适用于未进入流式上传、但声明了 `Content-Length` 或 `Transfer-Encoding` 的转发请求（本地 Redirect/Block/Mock 不读取正文、不占额度）；在读取正文前取额度，额满返回 `503 Service Unavailable`/Failed，不读取正文、不连接上游、不排队。正文发送完成或失败并读完首段响应后释放，同时丢弃原始缓冲与发送副本。每个请求体仍受 `max_request_body_bytes` 限制；默认最坏保守估算约 `2 × 32 MiB × 8 = 512 MiB`（原缓冲与发送副本，另加解析/头开销）。该缓冲并发与 `max_concurrent_per_target` 相互独立。 |
| `transfer_total_timeout_ms` | `300000` | 单个普通转发请求（含缓冲/流式请求体读取、上游连接与 TLS、上游请求写入/flush、响应头读取/聚合、响应头与正文写回、流式中继、收尾 flush/shutdown、CONNECT 200 写回与 TLS 接受/解密首头读取）共享的总墙钟预算，允许 100–86400000，旧配置缺字段取默认值。从进入请求处理（请求头读取完成后）开始计时，所有阶段 I/O 使用 `min(default_timeout_ms, 剩余总预算)`：即使上游/客户端持续滴速也可在预算耗尽后记 Failed；流式上传返回 504/Failed 并关闭上游，不重试、不放池（流式上传内部单次读写使用 `default_timeout_ms` 空闲上限、客户端读空闲超时仍为 400/Failed，整体由剩余预算包裹）；预算耗尽发生在已写响应头之后时只记 Failed 并关闭、不伪造终止块。本地生成的状态/错误响应（Redirect/Block/Mock 与 400/429/502/503/504）仍以 `default_timeout_ms` 为整次完成上限，预算耗尽后也能返回映射状态。不覆盖不透明 CONNECT 与 WebSocket 隧道建立后的中继（由 `opaque_connect_idle_timeout_secs`/`websocket_idle_timeout_secs`/`tunnel_total_timeout_secs` 单独控制）。 |
| `max_requests_per_second` | `1000` | 全进程令牌桶请求速率上限（`CONNECT` 计一次，普通 HTTP 请求在解析目标后计一次），允许 0–100000，0 表示关闭限速；突发容量等于该速率。桶空时在进入规则/建立上游前返回 `429 Too Many Requests` 并记 `Failed`/429，不排队、不重试；默认配置与旧配置兼容。该限制不区分客户端/目标，不是每 IP 或每主机配额。 |
| `stream_request_body` | `false` | 是否对将被转发的正数固定 `Content-Length` 或唯一精确 `Transfer-Encoding: chunked` 请求体启用有界流式上传。默认关闭；开启后仍受 `max_request_body_bytes` 与 `default_timeout_ms` 限制，不进入上游池、不重试。chunked 流式路径保留分块 framing（trailer 不转发），零长度与无体请求仍走原有缓冲/无体路径。需要重启代理生效。 |
| `websocket_idle_timeout_secs` | `0` | 已确认 WebSocket `101` 隧道的可选空闲超时（秒）。`0` 关闭并保持既有无限长原始双向复制；`1..=3600` 开启，双向均无原始字节活动达到该秒数后关闭隧道并记 Failed/101。不解析帧、本字段不按总寿命截断（总寿命由 `tunnel_total_timeout_secs` 单独控制）、不合成 Close 帧；仅配置文件设置，重启生效。 |
| `opaque_connect_idle_timeout_secs` | `0` | 不透明 CONNECT 隧道可选空闲超时（秒）。`0` 关闭并保持既有无限长原始双向复制；`1..=3600` 开启，双向均无原始字节活动达到该秒数后取消中继、关闭两侧并记 Failed/200，错误信息含 `CONNECT 空闲超时`。仅作用于不透明 CONNECT（含 `wss://` 透传），不作用于 MITM 外层 TLS 会话、WebSocket `101` 或普通响应；不解析帧、不合成额外载荷；仅配置文件设置，重启生效。 |
| `tunnel_total_timeout_secs` | `0` | 不透明 CONNECT 与已确认 WebSocket `101` 隧道（转发路径及 MITM 内层）的可选总寿命（秒）。`0` 关闭并保持无限寿命；`1..=86400` 开启，从隧道建立（写回 CONNECT `200` 或 WebSocket `101` 后进入中继）起一次性计时，活动不延长；到期立即取消中继、关闭两侧并记 Failed（CONNECT status `200`，WebSocket status `101`），错误信息分别含 `CONNECT 隧道总寿命超时` / `WebSocket 隧道总寿命超时`。不合成 Close 帧、不重试；本地超时不淘汰 DNS 路由。不作用于 MITM 外层 CONNECT、普通 HTTP 响应或 `transfer_total_timeout_ms` 的转发响应体/流式上传预算；仅配置文件设置，重启生效。 |

### `toolchain`

| 字段 | 默认值 | 说明 |
|---|---|---|
| `git_no_proxy` | `[]` | 应用 Git 本地代理时要按 Git URL 匹配跳过的显式主机模式列表，最多 64 项。每个点分隔标签必须是 ASCII 字母/数字/连字符组成的精确标签（如 `example.com`、`127.0.0.1`），或整个标签 `*`（如 `*.example.com`）。首尾空白、末尾点与重复项由工具链规范化/去重；不允许部分通配 `foo*`、路径、端口、IPv6 冒号、空白或控制字符。应用时对每个模式为 `http://` 与 `https://` 写入空的 `http.<url>.proxy` 覆盖；Git 的 `*` 只匹配一个主机标签，`*.example.com` 不匹配多层子域。仅匹配该主机默认端口的仓库 URL，不继承 `NO_PROXY` 的 IP/CIDR/部分通配语义；不读取或修改项目 `.git/config`，不写环境变量。重启不影响：下次应用代理时读取当前配置。修改该列表后再次点击 Git“应用本地代理”会先清理上一快照记录的旧 URL 覆盖再写新列表；恢复应用前配置或 `clear_proxy` 会整体还原原文。 |

### `dns_routing`

默认关闭的显式 opt-in 配置；只影响本进程代理自身对配置的公开域名白名单目标的上游连接，不修改系统 DNS、hosts、注册表、浏览器设置或系统代理。旧配置缺少整个对象时使用下列默认值。

| 字段 | 默认值 | 说明 |
|---|---:|---|
| `enabled` | `false` | 是否允许“应用最快 IP”并在代理出站时使用内存路由。关闭会立即清空路由；默认不探测。 |
| `auto_refresh` | `false` | 是否在 `enabled = true` 且本地代理运行时周期性探测。默认不进行任何后台外部探测。 |
| `refresh_interval_secs` | `900` | 自动刷新间隔（秒），允许 60–86400。 |
| `probe_timeout_ms` | `3000` | DNS/DoH/TCP/TLS 每一步的超时（毫秒），允许 500–10000。 |
| `max_concurrent_targets` | `2` | 同时探测的白名单目标数，允许 1–4。 |
| `targets` | 7 个 GitHub 目标（见下） | 允许探测和路由的公开 DNS 域名白名单，最多 16 项。默认 `github.com`、`api.github.com`、`github.githubassets.com`、`avatars.githubusercontent.com`、`raw.githubusercontent.com`、`objects.githubusercontent.com`、`codeload.github.com`。校验时去空白、转小写并去尾点；拒绝空列表、重复目标、IP 字面量、单标签域名、空/超长标签、非 ASCII/非法字符，以及 `.localhost`/`.local`/`.internal`/`.lan`/`.home.arpa`/`.arpa`/`.invalid`/`.test`/`.example` 等本地或保留后缀。 |

白名单与端口：所有目标固定使用 `443`，只接受公开 DNS 主机名；配置不能指定 IP、端口、URL、通配符或本地/保留域名。修改 `targets` 后需重新测速并显式“应用最快 IP”，旧目标的报告和路由不会自动迁移；当前配置的目标可在“网络诊断”页查看。默认仍是原 7 个 GitHub 目标，默认不探测。

行为边界：

- “测速”由用户显式点击，在后台线程对每个目标使用系统 DNS 与内置 5 个 DoH 解析器（顺序与网络诊断相同）。先取首个成功解析器的 A 记录并叠加系统 DNS，合并去重、IPv4 优先、最多 4 个候选；只有这些候选全部未通过 TLS 与 HTTP 校验且候选名额未满时，才按同一顺序继续询问后续 DoH 解析器并用剩余名额补测其不同地址（各来源共享最多 4 个候选的总额度）；任一候选通过校验后即停止后续解析器查询。每个候选分别做 TCP 连接、带原目标 SNI 的可信 TLS 校验，成功后在同一连接发送带原目标 Host 的最小 HTTP/1.1 `HEAD /` 并要求在超时内收到 2xx–5xx 最终响应头（只读、有字节上限，不发送 Cookie/认证/规则/查询串）。只有同时通过 TLS 与 HTTP 响应校验的候选才可能被应用；单独 TLS 握手成功不算可用。结果按目标保存在进程内存，30 分钟后过期；不写入配置或 `traffic.jsonl`。
- “应用最快 IP”要求 `enabled = true` 且存在未过期、同时通过 TLS 与 HTTP 响应校验的结果，把每个白名单目标已校验候选里 TLS 延迟最小的 IP 写入内存路由表。没有有效结果的目标不会应用；之前的路由会在重新应用时被替换，不会把仅 TCP 可达、TLS 失败或 TLS 成功但 HTTP 无响应的候选显示为已应用。每条已应用路由携带验证时间，超过 30 分钟即视为过期：`route_for`/快照不再返回它，代理自动回退系统 DNS，即使自动刷新尚未运行。
- 代理只有在原始请求主机属于白名单、`enabled = true`，且规则没有用 `rewrite_host` 改写主机/端口/SNI 时才使用路由 IP。出站 TLS 仍以原目标主机作为 SNI 并继续按 `verify_upstream_tls` 与内置可信根校验证书，不因使用 IP 而放宽校验；`rewrite_host` 改写后的其他目标不会继承原目标的路由。路由命中时该请求不使用上游 keep-alive 空闲池。
- 路由 TCP 连接失败/超时，或 MITM 上游 TLS 握手/证书校验失败时，立即淘汰该 IP、记录界面可见回退事件，并用系统 DNS 透明重试一次；系统重试仍失败则返回 502/504。不透明 CONNECT 无法检查隧道内 TLS：建立后若中断，只淘汰路由供后续连接回退，不重放已传输的隧道。
- 自动刷新只在 `enabled = true`、`auto_refresh = true` 且本地代理运行时由代理运行时任务执行；只刷新测速缓存和用户已手动应用过的目标，不会自动应用从未点击过“应用最快 IP”的目标。手动应用时记录本轮已应用目标的授权意图；该意图在连接失败淘汰或自动刷新撤下后保留（“恢复系统 DNS”、关闭路由开关、再次手动应用未包含该目标或重启应用会清除/替换），后续自动刷新一旦找到通过 TLS 与 HTTP 校验的候选，会自动重新应用到这些目标，即使中间曾回退系统 DNS。关闭任一开关、停止代理或退出应用会取消等待中的刷新并丢弃在途探测结果。刷新返回的新报告若某已应用目标没有同时通过 TLS 与 HTTP 校验的候选，或整轮探测失败/未返回该目标结果，则撤下该目标旧路由并记录界面可见回退事件，绝不继续把旧 IP 显示为“已验证”；探测失败时撤下全部活动路由，已授权目标保留到后续刷新重试。
- 配置错误在加载/保存时由 `Config::validate` 拒绝。测试只使用内存或回环 fake resolver/连接器，不访问公网；用户态路由不保证绕过整条直连路径的封锁，也不是 VPN。

### `logs`

流量日志 `logs/traffic.jsonl` 的有界轮转与保留策略。代理启动时读取；旧配置缺少 `logs` 对象或其中字段时使用默认值，修改后需重启应用生效。本策略不改变既有 JSONL 字段及脱敏范围。

| 字段 | 默认值 | 说明 |
|---|---:|---|
| `max_file_bytes` | `16777216` | 活动文件轮转阈值（字节），允许 1024–1073741824。活动文件非空且追加本条 JSON 行及换行后会超过阈值时，先轮转再写。单条记录不会拆分；若一条记录自身超过阈值，仍完整写入空活动文件，该文件可因此由这一条记录超过阈值，下一次写入前先轮转。 |
| `max_archived_files` | `4` | 保留的历史归档份数，允许 0–32。轮转顺序为活动文件 `traffic.jsonl` → `traffic.jsonl.1` → … → `traffic.jsonl.N`，编号越小越新；超出范围的数字后缀归档在写入前清理。`0` 表示不保留历史：轮转时清空活动文件后只写入最新记录。 |

- 写入依次检查归档数量与活动文件大小、按需轮转、一次追加完整 JSON 行及换行并 flush。带日志的进程内 `Stats::record` 先由写入互斥量串行化，随后在归档清理/轮转/追加/flush 的整个阶段持有同目录 `traffic.jsonl.lock` 的独占 OS 文件锁；多个协作的本应用实例共享同一数据目录时也会串行，不交叉行或争抢归档重命名。锁文件为空、私有（Unix 0600/Windows 受保护 DACL）、绑定期间不删除，drop 释放；等待最多 500 ms（5 ms 重试），超时/锁错误只使本次日志行失败并进入健康告警，不阻塞代理主路径、不重试也不丢弃内存统计。每个实例的 `seq` 仍独立，跨实例不保证全局唯一/单调；外部工具绕过锁或手工删除/替换锁文件不在保证内。自动化中的“只读/失败恢复”通过目录占位、无写权限文件和人为持锁制造 I/O 错误，不等于真实磁盘满、只读挂载、多进程长跑或长期运行实机验证。
- 常规记录远小于阈值时，活动文件和归档最多 N+1 份、每份约受阈值约束；单条超阈值记录不拆分意味着磁盘用量不能仅按 `(N + 1) × max_file_bytes` 宣称为绝对上限。不匹配的前缀文件不会被清理；外部手动复制或归档的日志不受本策略管理。
- 新建活动文件在 Unix 从创建起为 0600，在 Windows 写入前设置仅当前所有者与 LocalSystem 的受保护 DACL；既有活动文件打开时也会收紧权限，轮转改名保留该保护。日志目录本身及用户另行复制的文件不由此保证，仍应按本机私密数据保护。
- `StatsSnapshot` 的 `log_enabled` 表示是否配置了持久化路径，不表示每次写入成功；`log_write_failures` 累计写入/轮转失败次数，`last_log_error` 保存最近失败并在下一次成功写入后清除（累计次数保留）。失败仍保留内存统计且不阻塞代理主路径；流量页在 `last_log_error` 存在时显示非阻断警告及检查权限/空间指引。Open/写入/flush/清理/轮转错误都会进入该状态，无法确认完整写入时不能把日志视为完整。

### 请求体与 `Expect: 100-continue`

`max_request_body_bytes` 限制的是解码后的请求正文字节数：带 `Content-Length` 的请求按声明长度检查；`Transfer-Encoding: chunked` 请求在解码过程中累计实际正文，超过上限立即以 400 拒绝且不会连接上游。默认 `stream_request_body = false` 时，请求体（包括 chunked 解码结果）会整块缓冲在内存中后再转发，不支持客户端 keep-alive 复用。开启可选的有界流式上传时见下文。

- **可选有界请求体流式上传（`server.stream_request_body = true`，默认关闭）**：对将被转发且非 WebSocket 的已知正数 `Content-Length` 请求体或唯一精确 `Transfer-Encoding: chunked` 请求体生效；`Content-Length > max_request_body_bytes`、非法/冲突 framing 仍在连接上游前返回 400/Failed。代理先发送由统一头构造器生成的上游头：移除原逐跳头和原 `Content-Length`/`Transfer-Encoding`/`Trailer`/`Expect`，定长重建单个等于声明长度的 `Content-Length`，chunked 重建唯一 `Transfer-Encoding: chunked` 且不带 CL，强制上游 `Connection: close`，再应用静态 `request_headers` 编辑。**定长流式**：随请求头读到的正文前缀及后续正文按每次最多 16 KiB 从客户端写入上游，不整体缓冲、不多发超过声明长度的字节。**chunked 流式**：长度行（含扩展）与数据块字节原样增量转发；长度行单行上限 8 KiB，数据块后必须 CRLF；向上游声明每个新块前累计解码字节数不得超过 `max_request_body_bytes`，超限返回 400/Failed 并立即丢弃上游（先前已发送块无法撤回）；零长度块后的 trailer 逐行有界读取校验（单行 8 KiB、总量 64 KiB）但不转发，由代理写空 trailer 终止段。两种路径每次客户端读取、上游写入/flush 与等待响应均受 `default_timeout_ms` 限制；客户端提前 EOF/读超时/读错/畸形分块返回 400/Failed，上游写失败返回 502/Failed，写/flush 超时返回 504/Failed，发生正文流式错误后立即丢弃上游连接且绝不重试。流式请求不取用/放回上游池，也不启用客户端 keep-alive；响应沿用既有非复用/关闭路径。`Content-Length: 0` 与无体请求仍走原路径。
- 带 `Content-Length` 的转发请求保留原正文，并以同一长度重新生成上游 `Content-Length`；重复且冲突的 `Content-Length` 会被拒绝。
- `Transfer-Encoding: chunked` 必须是唯一传输编码（`identity` 可忽略）。支持分块扩展（`;ext=...`，忽略内容）和 trailer 段；trailer 会被读取但不转发。分块长度行或 trailer 单行上限 8 KiB，trailer 总计上限 64 KiB，畸形长度、缺少分块末尾 CRLF、提前 EOF 都返回 400。
- 请求同时带 `Transfer-Encoding: chunked` 与 `Content-Length`、携带多个未知/嵌套传输编码（如 `gzip, chunked`）时明确拒绝。上游发送解码后的正文，移除 `Transfer-Encoding`、`Trailer` 与 `Expect`，并改发准确的 `Content-Length`。
- 对将被转发的非空请求（含 chunked 与固定长度流式上传），若客户端发送 `Expect: 100-continue`，代理先回复 `HTTP/1.1 100 Continue`，再读取并转发。重定向、阻断、Mock 等本地动作直接返回最终响应，不读取请求体。缓冲路径发送已解码的缓冲正文，流式路径发送增量正文；两者都不会把 `Expect` 头转发给上游。
- 默认/缓冲路径的请求方向 `Transfer-Encoding: chunked` 会被解码并按实际字节数重写为 `Content-Length`；`stream_request_body = true` 时 chunked 流式路径改为保留分块 framing 向上游发送 `Transfer-Encoding: chunked`（trailer 字段不转发）；响应方向的 `chunked` 不重写分块，只在满足 keep-alive 条件时原样流式复制并跟踪分块边界（见下节）；无 `Content-Length`/`Transfer-Encoding` 的 close-delimited 响应在满足条件时会被重新分帧为 `chunked`，其余情况仍按关闭定界流式复制。请求与响应均未实现 gzip/deflate 自动解压；HTTPS 内的同样请求体规则仅进入按需 MITM 的流量，未命中规则的 CONNECT 隧道保持原样透传。

### WebSocket 升级（HTTP/1.1 Upgrade）

该行为适用于会被转发的 `ws://` 请求，以及进入按需 MITM 的 HTTPS 连接内层 HTTP/1.1 请求（`server.intercept = true` 且主机命中启用的非 `pass` 规则）；未命中规则的外层 CONNECT 本来就是不透明双向隧道，自然可承载 `wss://`。Redirect/Block/Mock 等本地动作仍在读取升级前直接返回自身响应，不建立上游隧道。可选 `server.websocket_idle_timeout_secs` 与 `server.tunnel_total_timeout_secs` 默认均为 `0` 关闭；`websocket_idle_timeout_secs` 仅对确认的 `101` WebSocket 隧道生效，`tunnel_total_timeout_secs` 另作用于不透明 CONNECT，详见下文；不透明 CONNECT 的空闲超时由 `opaque_connect_idle_timeout_secs` 单独控制。

满足以下全部条件才识别为标准 WebSocket 升级，否则沿用普通请求处理并移除 `Connection`/`Upgrade` 等逐跳头：

- 方法为 `GET`，且请求不带 `Content-Length` 或 `Transfer-Encoding`；
- 所有 `Connection` 头按逗号拆 token 后包含 `upgrade`（不区分大小写）；
- 恰好一个 `Upgrade` 头，其值为 `websocket`（不区分大小写）。

启用后，上游请求由代理重新生成 `Connection: Upgrade` 与 `Upgrade: websocket`；`Host` 指向改写后的目标，保留 `Sec-WebSocket-Key`、`Sec-WebSocket-Version`、`Sec-WebSocket-Protocol`、`Sec-WebSocket-Extensions` 等握手头，`rewrite_host.request_headers` 仍可设置/删除非受保护头。代理不解析或改写 WebSocket 帧、掩码、压缩扩展或关闭握手；`permessage-deflate` 等协商后的扩展按原始字节端到端传递。

- 请求头结束后若客户端已经附带后续字节（例如提前发送的帧），在等待上游响应前原样转发给上游；`read_head` 的多余缓冲不会丢失。
- 上游状态为 `101 Switching Protocols` 时，将响应头（若规则配置 `response_headers`，先按同一受保护头规则编辑）和已经读取到的响应缓冲字节写给客户端，随后客户端与上游之间进行原始字节双向转发，直到任一侧 EOF、出错或已开启的空闲/总寿命期限到期。`websocket_idle_timeout_secs = 0` 且 `tunnel_total_timeout_secs = 0` 时使用 `copy_bidirectional`；开启任一限制时使用不解析帧的原始双向中继，总寿命从 `101` 写回后进入中继时开始计时，任何活动都不延长。`Connection`、`Upgrade` 与全部 `Sec-WebSocket-*` 握手头列为受保护头，头编辑不能破坏升级语义。
- 上游返回任何非 101 状态（如 403）时，不进入隧道，按普通的一次性 HTTP 响应把完整结果返回客户端；连接仍按 `Connection: close` 结束。
- `default_timeout_ms` 仍约束 TCP 连接、TLS 握手与首次读取上游响应；升级为 101 后默认隧道是不受该读超时或 `max_request_body_bytes` 限制的长连接。显式设置 `server.websocket_idle_timeout_secs` 为 `1..=3600` 时，只有双向均无任何原始字节移动达到该秒数才关闭；任一方向的数据（包括任意非帧字节或控制帧）都会重置共享空闲期限。默认 `server.tunnel_total_timeout_secs = 0` 不按总寿命截断；显式设置为 `1..=86400` 时，即使活动持续也在从 `101` 写回后进入中继起该秒数到期关闭，空闲与总寿命同时开启时先到期者生效。超时不发送 WebSocket Close 帧、不自动重连；停止代理/退出应用仍会关闭运行时与连接（短 grace period）。隧道期间不解析业务流量，也不写请求/响应内容日志；正常/半关闭完成只记一条 `TrafficRecord`（状态 101、`Forwarded`，字节数包含握手/缓冲与双向隧道字节），空闲超时或总寿命到期记 `Failed`/101，错误信息分别含 `WebSocket 空闲超时` / `WebSocket 隧道总寿命超时`，其他中断仍按原失败记录。
- 不支持 HTTP/2 Extended CONNECT、非 HTTP/1.1 的升级、`h2c` 等其他 Upgrade 协议，也不对 WebSocket 消息做内容过滤、消息大小/速率限制或自动重连。空闲与总寿命期限只检查原始字节活动/墙钟，不解析帧、不识别 ping/pong 或关闭握手；不新增握手审计字段。

### 客户端 keep-alive（本地响应、定长、chunked 与 close-delimited 重分帧转发响应）

没有新增配置字段。普通 HTTP 代理连接以及按需 MITM 的 TLS 内层连接可以在**成功的本地 Redirect / Block / Mock 响应或符合条件的定长/chunked/close-delimited 重分帧转发响应之后**顺序处理下一个请求；这是客户端到本应用的复用，它与下节的上游连接复用是两套独立生命周期。首先请求必须同时满足以下条件，否则响应仍带 `Connection: close`：

- 请求行版本为 HTTP/1.1，方法为 `GET`；
- 不含 `Content-Length`、`Transfer-Encoding`、`Expect` 或 `Upgrade` 头；
- 任一 `Connection` / `Proxy-Connection` 头按逗号拆分后的 token 都不为 `close`（不区分大小写）；只要任一 token 为 `close` 就关闭；
- 本次读取请求头时客户端还没有附带后续字节（`rest` 为空）。若已收到流水线数据，不尝试复用，避免丢失或错配这些字节。

满足请求条件时：

- **本地成功响应**使用 `Connection: keep-alive` 并仍带准确 `Content-Length`。
- **跨首读完整响应头（阶段 4.1）**：当请求满足上述客户端复用条件，或虽不复用客户端但满足下一节上游池资格的安全无体请求（均非 WebSocket）时，如果首次上游读取未包含空行结束的完整头，代理在 `max_header_bytes` 内继续读取；首次读取受 `default_timeout_ms` 限制，后续读取共享一个不超过 `default_timeout_ms` 的完成截止时间。只缓存有界响应头及随读取带入的正文前缀，不整体缓存正文；取得完整头后再按定长/chunked/close-delimited 条件判断并应用 `response_header_edits`（不满足复用条件时继续原关闭路径）。聚合阶段超限、提前 EOF、读错或畸形头会在向客户端写任何字节前记录 `Failed`、返回 502 并关闭连接；超时返回 504/Failed。
- **定长转发响应**（`rewrite_host`、`pass` 或未命中规则的直连转发）还必须满足：完整响应头已取得（允许跨首读聚合）；状态为 200–599 且非 101；没有任何 `Transfer-Encoding`；`204`/`205`/`304` 无正文响应按 0 字节处理；其他状态必须恰有一个仅含 ASCII 数字的非空 `Content-Length` 头并可解析为整数。缺失/重复/非法长度、任何 TE、1xx/101、WebSocket 请求路径都继续走原有关闭路径。
- **chunked 转发响应**（同样适用于 `rewrite_host`、`pass` 或未命中规则的直连转发）还必须满足：完整响应头已取得（允许跨首读聚合）且为 HTTP/1.1；状态为 200–599 且不是 `204`/`205`/`304`；恰有一个 `Transfer-Encoding` 头，其值忽略大小写和首尾空白后恰为 `chunked`；没有任何 `Content-Length`。多 TE 头、`gzip, chunked` 等其他编码、缺少 TE、TE 与 CL 共存、`204`/`205`/`304` 带 TE、HTTP/1.0、1xx/101、WebSocket 请求路径都继续走原有关闭路径。
- **close-delimited 重分帧转发响应**（同样适用于 `rewrite_host`、`pass` 或未命中规则的直连转发）还必须满足：完整响应头已取得（允许跨首读聚合）且为 HTTP/1.1；状态为 200–599 且不是 `204`/`205`/`304`；没有任何 `Content-Length` 或 `Transfer-Encoding` 头。HTTP/1.0、任何 TE（包括 `identity`）、存在 CL、包括 204/205/304 在内的无正文状态、1xx/101、WebSocket 请求路径都继续走原有关闭路径。该模式以 `Connection: close` 的上游响应结束作为正文边界：上游正常 EOF 表示响应完成；若上游读取出错则失败关闭。
- 对可复用的转发响应，代理先按用户的 `response_headers` 编辑头：定长与 chunked 模式强制只发送一个 `Connection: keep-alive` 并移除 `Proxy-Connection`；close-delimited 重分帧模式另外写入 `Transfer-Encoding: chunked` 并移除上游 `Trailer` 头，避免声明不存在的 trailer 字段。上游原有的 `Connection: close` 不会转给客户端，`Content-Length`、`Transfer-Encoding` 等帧边界头不能被用户头编辑修改。符合客户端复用条件且非 WebSocket 的转发 GET 向上游请求发送 `Connection: keep-alive`（其完整无多余字节的定长或 chunked 响应可能按下一节进入空闲池），其余请求仍发送 `Connection: close`：定长响应只把响应头及精确的 `Content-Length` 字节（已经读到的前缀 + 后续流式读取）写给客户端；chunked 响应原样流式转发分块长度行（含扩展）、数据块、CRLF 与 trailer，直到最末零长度块后的空 trailer 行；close-delimited 重分帧模式把已读取的正文前缀与后续每次上游读取（最多 16 KiB）各编码为一个十六进制长度的 chunk，上游正常 EOF 后写入 `0\r\n\r\n`，完成后丢弃上游连接。三种模式都不会整体缓冲响应体；定长超出声明长度、chunked 终止块之后或 close-delimited EOF 之后的上游多余字节不会被转发。对客户端不复用但满足上游池资格的安全无体请求，定长/chunked/HEAD 响应不改写为 keep-alive：应用用户 response_headers 后强制单个 Connection: close、移除 Proxy-Connection 并关闭客户端；上游连接仍可按 clean 判定放回池。
- 若上游在声明长度或 chunked 终止块/空 trailer 行之前 EOF/读错、向客户端写出错，或分块长度非 ASCII 十六进制/数值溢出、数据块后缺少 CRLF、长度行/trailer 单行超过 8 KiB、trailer 总量超过 64 KiB，则记录 `Failed` 并关闭客户端（不置为可复用）；错误消息不回显分块内容或正文。close-delimited 重分帧路径若上游读取或客户端写出错，同样记录 `Failed` 并关闭客户端，且不会写出 `0\r\n\r\n` 终止块，客户端因此能识别响应被截断。绝不把截断或畸形分块响应当完整响应复用；close-delimited 的干净 EOF 按协议即正文结束，无法与网络层干净提前 FIN 区分。
- 满足响应条件后，代理在同一客户端连接上等待下一个请求头，每一轮都重新受 `max_header_bytes` 限制、重新匹配规则并单独记录一条流量；两次请求之间的空闲读超时是 `default_timeout_ms`。客户端 EOF、空闲超时、后续请求头格式错误或读取失败都会安静关闭该连接（单条请求本身的错误仍按普通流程处理）。

以下路径不复用并关闭连接：参数/请求体错误、上游失败、`HEAD`/`POST` 等非 GET 方法、HTTP/1.0、带 Upgrade 的请求、客户端显式 `Connection: close`，以及不符合上述定长、chunked 或 close-delimited 重分帧条件的转发响应（包括未知/多重 TE、TE 与 CL 共存，以及 HTTP/1.0 或无正文状态上出现无长度响应头）。WebSocket `101` 仍使用上节的双向隧道，不受此顺序 keep-alive 限制。当前不支持 HTTP 流水线、响应解压或请求/响应全双工复用；上游连接复用仅限下一节所述安全无体请求，与客户端是否复用无关；其他请求仍使用独立上游连接。

### 上游连接 keep-alive（限定复用）

上游连接池资格与客户端 keep-alive 独立：只有满足以下条件的转发请求才向上游发送 `Connection: keep-alive`、取用池连接，并在完整无多余字节的定长或 chunked 响应（或无可读正文的 HEAD 响应）后尝试放回空闲池；其余请求仍发送 `Connection: close` 并在每次请求后关闭上游连接。客户端自身 HTTP/1.0、Connection: close 或不满足客户端复用条件不排除上游池资格；对这类非复用客户端，响应强制 Connection: close 后关闭，不把上游 keep-alive 意向转给客户端。

- 转发到上游的请求为 HTTP/1.1（客户端自身可以是 HTTP/1.0 或带 Connection: close），方法仅为无请求体的安全方法 `GET`、`HEAD`、`OPTIONS`、`TRACE`，且原始请求没有任何 `Content-Length`/`Transfer-Encoding`/`Expect`/`Upgrade` 头（即使 `Content-Length: 0` 或 chunked 空体也不池化）；非 WebSocket，且未命中用户态 DNS 路由；
- 完整 HTTP/1.1 响应头已取得（允许在 max_header_bytes 内跨首读聚合），状态为 200–599，且响应满足：`GET`/`OPTIONS`/`TRACE` 为定长（无任何 `Transfer-Encoding`；`204`/`205`/`304` 按零正文，其他状态恰有一个仅含 ASCII 数字的非空 `Content-Length`）或合法 chunked（唯一 `Transfer-Encoding: chunked`、无 `Content-Length`、非 `204`/`205`/`304`，分块长度/扩展/数据 CRLF/trailer 均通过有界校验并到达终止块与空 trailer 行）；`HEAD` 按无消息体处理，响应不得含 `Transfer-Encoding`，若有 `Content-Length` 须为唯一纯 ASCII 数字，且头后不得已预读任何额外字节；
- 响应头中的 `Connection`/`Proxy-Connection`（若有）按逗号拆分后的非空 token 仅允许 `keep-alive`（缺失连接头按 HTTP/1.1 默认保持连接）；出现 `close`、`Upgrade`、未知 token 或无法解析的头值时不放回池；
- 定长正文已按准确长度、或 chunked 已到终止块与空 trailer 行完整写给客户端（或在 HEAD 情况下仅响应头且无额外正文前缀），并且已读取的正文前缀与后续每次上游读取都未发现超出声明长度/终止块之后的额外字节；请求、上游响应或向客户端写出任一步失败均不放回。

池的边界与生命周期：

- key 为 `scheme + 上游 host + port + 有效 TLS SNI + insecure`；HTTP 忽略 SNI/insecure，HTTPS 的有效 SNI 默认与上游 host 相同。不同 key 绝不混用连接。
- 空闲超时 30 秒；每个 key 最多 4 条空闲连接；整个池最多 16 条。某个 key 已有 4 条时移除该 key 最旧的一条再放入当前连接；整个池已有 16 条时丢弃当前新连接。存取时清理过期条目，不设独立清理线程。不预建连接、不在启动时连接外部主机。
- 从池中取出的连接若在写请求、flush 或首次读取响应时失败（包括空响应/超时），代理丢弃该陈旧连接，并对同一安全无体请求（GET/HEAD/OPTIONS/TRACE）最多重试一次**新**连接；新连接仍失败则按原 502/504 失败路径返回并记录 Failed。重试不产生额外流量统计；POST/PUT/PATCH/DELETE、带请求体或非幂等请求从不使用上游 keep-alive 或重试。
- 符合条件的定长、干净 chunked 与无正文 HEAD 响应均可放回池；chunked 仅当整个分帧校验成功、到达终止块且该次读取缓冲中没有终止块后的多余字节（clean=true）才放回，HEAD 仅当头后没有已预读的额外字节才放回。存在多余字节、畸形、截断、响应 Connection 不允许保持等则不放回；close-delimited 响应依赖 EOF 结束，不放回池。非复用客户端关闭连接不影响上游连接在 clean 写入后放回池。不实现 HTTP/2、连接预建、健康检查或客户端流水线。
- 停止代理/退出应用时 runtime 关闭会丢弃整个池，不发送 HTTP 关闭握手；仍在空闲池中的连接随运行终止关闭。

### `system_proxy`

| 字段 | 默认值 | 说明 |
|---|---|---|
| `auto_enable` | `true` | 启动代理成功后自动设置当前用户系统代理。关闭时可在“系统与设置”页手动设置。 |
| `protocols` | `"http_and_https"` | 系统代理覆盖的浏览器协议：`"http_and_https"`（默认，保持历史行为）或 `"https_only"`（只覆盖 HTTPS，HTTP 保持直连）。下次设为系统代理或自动设置时生效；已写入的代理需重新应用。Windows 写 `ProxyServer=https=host:port`；macOS 关闭 web 状态并启用 secure；GNOME 清空 HTTP host/port 并设置 HTTPS。 |
| `bypass` | `["localhost", "127.*", "10.*", "172.16.*", "192.168.*", "<local>"]` | 系统代理绕过项；Windows 用 `;` 写入 `ProxyOverride`，macOS 传给 `-setproxybypassdomains`，GNOME 仅在非空时写入 `ignore-hosts`。各平台原生绕过语法不同，Windows 风格条目不保证在其他平台生效。加载/保存配置时即按共享规则校验：最多 128 项、每项最多 1024 字节、去首尾空白并丢弃空项、拒绝控制字符；非法值在配置校验阶段拒绝，不会等到启用系统代理才失败。 |

应用设置系统代理前会在 `<数据目录>/system_proxy/ownership.json` 写入归属记录，关闭或恢复成功后才删除。读取归属记录与补偿记录时先确认普通文件并按 1 MiB 上限有界读取（metadata 预检 + `take(上限+1)` 再校验），超限/非普通文件/非 UTF-8 报错且不覆盖或删除证据。当前版本 3 记录 endpoint、平台原值与应用后受管字段快照 `applied`：Windows 上应用前与应用后的 `ProxyEnable`/`ProxyServer`/`ProxyOverride`（前值是原配置，`applied` 是写入后的预期原始字段：启用值为 1、地址为 endpoint（仅 HTTPS 时为 `https=endpoint`）、非空 bypass 的分号列表或空时缺失；字段不存在时省略，旧记录中的 `null` 仍可读取），Linux GNOME 上应用前的 `mode`、HTTP/HTTPS `host`/`port` 与 `ignore-hosts`，`applied` 为 `mode=manual`、默认 HTTP/HTTPS 同 endpoint（仅 HTTPS 时 HTTP host 为空且 port 为 0）、非空 bypass 替换绕过列表或空时保留原绕过列表；macOS 为每个启用网络服务保存 HTTP/HTTPS 启用状态、端点与 `bypass_domains`，`applied` 为两端点同为 endpoint（仅 HTTPS 时 web 为禁用空端点、secure 为 endpoint）、非空 bypass 替换各服务绕过列表、空则保留原列表；这些快照可能含用户原代理地址，应按本机私密数据处理。归属快照按字段限长：Windows `ProxyServer` 最多 8 KiB，`ProxyOverride`（原值与 `applied`）最多 256 KiB，均拒绝控制字符；旧版 dev-sidecar 约 19 KiB 的 `ProxyOverride` 与配置允许的最大 bypass 列表仍可保存、加载和恢复。归属文件使用共享私有原子写入器（Unix 创建起 0600，Windows 受保护 DACL），先写并同步临时文件，再替换现有记录；失败时保留完整旧记录，不采用“先删除再改名”。旧版 v1 仅含 endpoint、旧版 v2 无 `applied` 的记录仍可读取；v1 与无观察的旧 macOS 记录走“关闭为直连”/端点回退，v2 保留原值快照但无字段观察时仍按端点匹配；旧版本带 `applied`、仅含其他平台快照或字段无效/超限时必须报错并保留当前设置，不得猜测或清空。系统代理状态读取使用类型化结果：支持后端读取/解析失败时“系统与设置”页显示“状态未知”，绝不显示为“未开启”；未知状态下不自动判断归属、不覆盖当前代理、不在失败的启用操作后清除可能存在的归属记录。启动时只有当前系统状态仍启用并指向该 endpoint 才认作可恢复遗留并提示；没有记录、记录损坏或当前值为其他代理时不会静默覆盖。Windows 启用前先读取并保存原值；Linux GNOME 先读取全部六个原键并校验，任一读取/解析失败不修改；macOS 先读取全部启用服务的 HTTP/HTTPS 状态与绕过列表并校验，任一读取/解析失败不修改。若启用中途失败，会尝试用同一平台恢复原值，恢复成功才清除标记，恢复失败则保留标记并报告组合错误。正常关闭时，若存在适用快照且系统代理仍匹配本应用 endpoint：Windows 恢复原三值（空 `bypass` 时删除 `ProxyOverride`）；Linux GNOME 依次恢复 `ignore-hosts`、HTTP/HTTPS host/port，最后恢复 mode，避免半恢复时提前激活；macOS 逐启用服务恢复原 bypass（空列表用 `Empty` 清除）、HTTP/HTTPS 端点与启用状态，禁用服务不触碰，网络服务列表变化时拒绝覆盖并保留记录。匹配先要求实时状态 `supported/enabled/server == endpoint`；v3 且记录 `applied` 与实时 `observed` 同时存在时还必须完整相等：Windows 读取原始三字段，任一 `ProxyEnable` 数值变化、`ProxyServer` 变化或 `ProxyOverride` 缺失/内容变化均判不匹配；Linux GNOME `status()` 始终读取并校验 `mode`、HTTP/HTTPS host/port 与 `ignore-hosts` 全部六字段并返回 `observed`，仅在 `mode=manual` 时顶层 `enabled=true`/展示端点（HTTP 为空时展示 HTTPS 端点），非 manual 返回 `enabled=false`/`server=None`；手动模式下外部仅改 HTTPS 或绕过列表也会判不匹配并拒绝恢复覆盖、保留记录；macOS `status()` 返回全部启用服务的完整逐服务观察，任一服务 HTTP/HTTPS 状态、端点或 bypass 变化同样拒绝覆盖并保留记录；旧 v1/v2 无完整观察时仅回退端点匹配，仍可能无法发现未观察字段变化。Windows/GNOME 的 bypass 在启用前按共享规则校验/去空白/丢弃空项（最多 128 项、每项 1024 字节、拒绝控制字符）；空 bypass 在 Windows 删除 `ProxyOverride`、在 GNOME 保留原 `ignore-hosts`、在 macOS 恢复时以 `Empty` 清除各服务原 bypass。macOS/Linux 的真实命令执行器使用参数数组、stdin 为空、stdout/stderr 各由独立线程排空且每流最多保留 64 KiB 前缀，以 20 ms（且不超过超时/4）轮询子进程，单条命令超过 15 秒会 `kill`/`wait` 直接子进程并报告错误；超时或等待错误时输出线程不 join，因后代进程可能继承管道，不承诺终止整个进程树。GPUI 的“设为系统代理”“恢复原配置”、启动后自动设置与状态读取在后台线程执行并由 UI tick 应用结果：同一时刻至多一个在途操作（重复点击只提示），只接受最新一次状态刷新（过期结果丢弃）；停止代理/退出/重试恢复也在后台线程 `ds-restore-owned` 执行（同一时刻至多一个恢复在途；窗口关闭后保持等待，成功才退出，失败显示阻塞面板；恢复期间阻止启停代理、系统代理与开发工具操作），启动对账（补偿恢复、状态读取与遗留归属识别）也在后台线程 `ds-system-proxy-startup` 执行、由 UI tick 应用，读取期间系统页显示“读取中”且启停代理、系统代理操作与退出会等待（线程启动失败才回退同步）；开发工具配置操作（应用代理、切换包源、恢复）在后台线程 `ds-toolchain` 执行，结果经 `ToolchainCompletion` 由 UI tick 应用（同一时刻至多一个在途操作，重复点击提示，未知/过期操作 ID 的结果丢弃，线程启动失败报错并释放操作槽，执行期间页面显示后台执行提示）；portable 系统代理后端为一次用户操作共享 60 秒总预算（嵌套调用复用外层截止，每条命令超时取 `min(15 秒, 剩余预算)`，预算耗尽在启动后续命令前报错；Windows 注册表路径不在该预算内），启动时的工具链恢复与状态检查也在后台线程 `ds-toolchain-startup` 执行（线程创建失败回退同步），由 UI tick 应用结果；检查期间开发工具页显示提示并拒绝开发工具配置操作。本地代理启动（绑定监听、加载/生成 CA、创建 Tokio 运行时）在后台线程 `ds-proxy-start` 执行并由 UI tick 应用结果；启动期间按钮显示“正在启动…”，停止代理与重新生成根证书提示稍候，窗口关闭等待启动完成后继续退出流程；线程创建失败报错且不启动代理。系统代理设置和恢复支持在步骤之间请求取消，具体限制见下文。
- **失败补偿记录（`system_proxy/compensation.json`）**：启用系统代理失败且归属记录带 `applied` 观察时，在尝试回滚前以共享私有原子写入器保存严格 JSON v1（`deny_unknown_fields`，Unix 0600/Windows 受保护 DACL），记录 `endpoint`、`original`、`applied`、`restored_fields`（已核验等于原值的受管字段标签，最多 128 个、每个最多 2048 字节、拒绝控制字符）与原因类别（启用失败 `enable_failed`，完整快照恢复开始前 `restore_failed`（成功后清理），恢复中取消更新为 `restore_cancelled`）；不记录原值内容之外的日志。`recover_compensation` 逐字段比较当前观察：等于原值为已恢复、等于 `applied` 为待恢复、其他为外部冲突。存在冲突时拒绝覆盖、保留补偿与归属记录并只报告字段标签；全部等于原值才删除补偿与归属记录；仍有待恢复字段时调用平台恢复并重新读取核验，更新 `restored_fields` 后保留记录以便重试；恢复命令失败但核验已全部为原值时仍可清理。`enable_owned` 与 `disable_owned` 开始前先完成遗留补偿记录；应用启动时也会调用 `recover_compensation` 并把失败显示为错误提示。旧版无 `applied` 的记录继续使用整体恢复路径。该文件可能仍含原代理地址等本机私密数据，应按与 `ownership.json` 相同的私密级别保护；损坏、未知版本、平台不一致或字段越界时显式报错并原样保留，不猜测或覆盖。

跨平台后端（阶段 5.1 首增量）：

- **Windows** 通过 HKCU `Internet Settings` 写入 `ProxyEnable`、`ProxyServer`、可选 `ProxyOverride`（`bypass` 用 `;` 连接）并调用 WinINet 通知刷新；默认 `ProxyServer=endpoint`，仅 HTTPS 时写 `ProxyServer=https=endpoint`。启用和恢复都先写 `ProxyServer` 与 `ProxyOverride`（空 bypass 为删除），最后写或恢复/删除 `ProxyEnable`，字段写入失败不会提前激活新端点。
- **macOS** 通过参数数组调用 `networksetup -listallnetworkservices`，仅处理未标 `*` 的已启用网络服务；`status()` 读取每个启用服务的 HTTP/HTTPS 状态与绕过列表，启用前保存逐服务快照，`bypass` 非空时传给 `-setproxybypassdomains`、空时保留原值；原代理启用认证时读取即报错并在修改前拒绝自动捕获/恢复。启用时先为全部启用服务写端点与绕过列表，再统一写各服务 HTTP/HTTPS `on` 状态；仅 HTTPS 时不写 web 端点、只写 secure 端点，最后把 web 状态设为 `off`、secure 设为 `on`。正常归属关闭或启用失败时先恢复全部原绕过列表（空用 `Empty` 清除）与端点，最后统一恢复各服务 HTTP/HTTPS 启用/禁用状态；服务列表变化时拒绝恢复。普通关闭仍可对列出的服务关闭 web/secure 代理状态，个别失败继续处理其余服务后报告错误。
- **Linux（首版仅 GNOME）** 通过参数数组调用 `gsettings`：设置 `org.gnome.system.proxy.http/https` 的 `host`/`port`，`bypass` 转成 GVariant 字符串数组写入 `org.gnome.system.proxy ignore-hosts`（仅非空时），最后写入 `mode` 为 `manual`；仅 HTTPS 时把 HTTP host 置空、port 置 0，避免 manual 模式继续使用旧 HTTP 代理；关闭只把 `org.gnome.system.proxy mode` 设为 `none`。需系统提供 `gsettings` 与对应 schema；启动时按 `XDG_CURRENT_DESKTOP`/`XDG_SESSION_DESKTOP`/`DESKTOP_SESSION`/`GNOME_DESKTOP_SESSION_ID` 识别 GNOME 会话，非 GNOME 桌面返回不支持且不执行 `gsettings`，KDE/环境变量属于后续子项。
- 所有后端都只由现有“设为系统代理/恢复原配置”按钮和自动设置开关触发；`system_proxy.protocols` 只选择覆盖协议，不改变代理地址、绕过项或其他系统设置。Unix 后端不调用 shell/sudo/管理员权限，只启动固定程序并传参数数组。代理地址只接受 ASCII 主机名/IP 与 1..=65535 端口（IPv6 必须方括号），绕过项去除首尾空白、拒绝控制字符且上限 128 项（配置加载/保存时同样按共享规则校验）。
- `bypass` 是跨平台共享字段，条目会按各平台原样传入；Windows 的 `127.*`、`<local>` 等写法在其他平台的原生匹配语义未保证，实机使用时应按平台语法检查或调整。Windows 上正常关闭会恢复应用前保存的代理三值；Linux GNOME 有完整原值快照且归属仍匹配时恢复原六字段；macOS 有逐启用服务原值快照且服务列表与完整字段仍匹配时恢复 HTTP/HTTPS 状态、端点与绕过列表。持久补偿不等于平台级原子事务或系统策略级核验。
- macOS 与 GNOME 后端只在目标平台编译真实 runner；CI 在 Windows/Ubuntu 的 `ds-core` 测试中通过 fake runner 验证参数构造、状态解析/完整观察、原值恢复、服务列表变化拒绝、失败处理与输入校验，不执行真实 `networksetup`/`gsettings`，**尚未在 macOS/Linux 实机验证**。macOS 修改网络服务可能受系统授权限制；`gsettings` 只覆盖当前桌面用户的 GNOME 代理设置，不会修改环境变量或系统级配置。

**取消系统代理操作**

“系统与设置”页在手动设置、启动后的自动设置或手动恢复期间提供“取消系统代理操作”。点击后请等最终提示和状态刷新；当前命令或注册表写入不会被强制终止。若已经完成最后一步，以实际结果为准。取消不会停止本地代理，也不用于取消启动对账、停止或退出时的保护性恢复。

- Windows 在各注册表字段写入前、macOS 和 GNOME 在各命令前检查取消。启用中途取消仍会尝试回滚，回滚失败会报错。
- 若恢复已通过完整快照比对，应用会在恢复开始前保存同一 v1 补偿记录（初值 `reason = "restore_failed"`），成功后清理；恢复过程中取消会更新为 `reason = "restore_cancelled"`。再次恢复或下次启动时逐字段核对；外部冲突时拒绝写入。无完整观察的旧记录或补偿写入失败时，请手工检查；不要把“已取消”当成“已恢复”。

### `autostart`

| 字段 | 默认值 | 说明 |
|---|---|---|
| `autostart` | `false` | 是否登记当前用户登录自启。开启后仅在 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 写入名为 `DevSidecarGPUI` 的值（无管理员/UAC/服务）；关闭时仅删除该值。只有用户在“系统与设置”页显式点击开关才会写入或删除；已有指向其他路径的同名值不会被静默覆盖，会在提示中报告旧路径。非 Windows 平台返回可操作错误。 |

## 开发工具代理与包源配置

“开发工具”页管理 Git、npm、pip、Yarn Classic、Yarn Berry 的**用户级配置**，分为两组显式按钮：一是在代理运行中将工具指向本地代理；二是为 npm / pip / Yarn Classic / Yarn Berry 切换 HTTPS 包源预设。启动代理不会自动写配置，只有点击对应按钮才写入；操作会保存原文快照。停止代理或退出应用只自动清除本地代理键，显式应用的包源作为持久设置保留，直到点击“恢复应用前配置”才整体还原原文。

| 工具 | 用户级配置文件 | 代理键 | 可选包源键 | 说明 |
|---|---|---|---|---|
| Git | Windows `%USERPROFILE%\.gitconfig`；其他平台 `~/.gitconfig` | `http.proxy`、`https.proxy` | 不支持 | 通过参数数组调用 `git config --file`，需要 `git` 命令在 PATH 中；保留其他 Git 配置，不修改 `http.sslVerify` |
| npm | Windows `%USERPROFILE%\.npmrc`；其他平台 `~/.npmrc` | `proxy`、`https-proxy` | `registry`（预设按钮） | 直接编辑文本，保留其他键、注释与既有换行风格；不修改 `strict-ssl`、`cafile` 或其他 `@scope:registry` |
| pip | Windows `%APPDATA%\pip\pip.ini`；其他平台 `$XDG_CONFIG_HOME/pip/pip.conf` 或 `~/.config/pip/pip.conf` | `[global]` 段的 `proxy` | `[global]` 段的 `index-url`（预设按钮） | 直接编辑文本，保留其他段与键；不修改 `trusted-host`、`extra-index-url` |
| Yarn 1.x Classic | Windows `%USERPROFILE%\.yarnrc`；其他平台 `~/.yarnrc` | `proxy`、`https-proxy` | `registry`（复用 npm 预设） | 按 Classic 的 `key "value"` 语法直接编辑文本，保留注释、其他配置项与既有换行；不适用于 Yarn Berry `.yarnrc.yml`，不写其他 Yarn 键，不关闭或修改 TLS 校验 |
| Yarn 2+ Berry | Windows `%USERPROFILE%\.yarnrc.yml`；其他平台 `~/.yarnrc.yml` | 顶层 `httpProxy`、`httpsProxy` | 顶层 `npmRegistryServer`（复用 npm 预设） | 按顶层 YAML 映射直接编辑，仅匹配零缩进受管键/带引号键并保留嵌套 `networkSettings`、注释、其他配置与换行；不修改项目级 `.yarnrc.yml`（项目或更近层 rc 可能覆盖用户级设置），不写其他 Berry 键，不关闭或修改 TLS 校验 |

代理写入的值为 `http://<server.client_address>`，默认是 `http://127.0.0.1:31181`；只接受不含凭据、路径、查询串和片段的 HTTP 地址。应用不会修改系统环境变量（如 `HTTP_PROXY`、`NPM_CONFIG_REGISTRY`、`NODE_EXTRA_CA_CERTS`）、Windows 注册表、项目级配置或任何工具信任库。上表是默认路径：当前不跟随 `GIT_CONFIG_GLOBAL`、`NPM_CONFIG_USERCONFIG`、`PIP_CONFIG_FILE` 等覆盖变量；pip 在非 Windows 上读取 `XDG_CONFIG_HOME`。Yarn Classic 集成不读取项目目录 `.yarnrc`；Yarn Berry 集成只写用户主目录 `.yarnrc.yml`，不读取或修改项目级/子目录 `.yarnrc.yml`，这些更近层配置可能覆盖该代理设置，需由用户自行检查。

包源预设固定为：

| 工具 | 预设按钮 | 写入值 |
|---|---|---|
| npm | `npm 官方源` | `https://registry.npmjs.org/` |
| npm | `npmmirror 镜像` | `https://registry.npmmirror.com/` |
| npm | `腾讯云 npm 镜像` | `https://mirrors.cloud.tencent.com/npm/` |
| npm | `华为云 npm 镜像` | `https://repo.huaweicloud.com/repository/npm/` |
| pip | `PyPI 官方源` | `https://pypi.org/simple/` |
| pip | `清华 PyPI 镜像` | `https://pypi.tuna.tsinghua.edu.cn/simple/` |
| pip | `阿里云 PyPI 镜像` | `https://mirrors.aliyun.com/pypi/simple/` |
| pip | `腾讯云 PyPI 镜像` | `https://mirrors.cloud.tencent.com/pypi/simple/` |
| pip | `华为云 PyPI 镜像` | `https://repo.huaweicloud.com/repository/pypi/simple/` |

以上预设表由 `ds-core::package_source_presets` 统一提供，UI 不再另维护副本；Yarn Classic/Berry 复用 npm 同一 HTTPS 预设表并分别写入 `registry`/`npmRegistryServer`；core 测试逐条校验预设 URL 通过 HTTPS/无凭据/无查询串校验、标签/slug/URL 唯一且可生成 PowerShell/cmd/POSIX 临时片段（片段入口仍仅 npm/pip）。预设只表示静态地址选择，不代表本应用对镜像当前可用性、内容完整性或长期存续作保证。

包源只接受 HTTPS URL，拒绝内嵌凭据、查询串、片段、空白或控制字符。npm 只编辑默认 `registry` 键，已有 `@scope:registry` 更具体范围仍可能优先；pip 只编辑 `[global] index-url`，保留的 `extra-index-url`/`trusted-host` 仍会生效；Yarn Classic 只编辑 `registry`（复用 npm 预设），Yarn Berry 只编辑顶层 `npmRegistryServer`（复用 npm 预设，项目级 `.yarnrc.yml` 仍可能覆盖）。预设不会清理这些其他自定义源，切换前应自行审计。包源切换不要求本地代理已启动；它和代理配置共用同一快照。包源不会随代理停止或应用退出自动撤销。

**当前包源只读观察**：工具卡片除显示本应用写入的 `applied_source` 外，还会从当前实际配置文件读取 `observed_source`，以便区分快照状态与文件现有内容。npm 取首个非注释的 `registry = ...`（允许引号和键两侧空白）；不把 `@scope:registry` 当默认源。pip 取 `[global]` 段的首个 `index-url` 或 `index_url`（兼容常见的 `=`/`:` 分隔）；Yarn Classic 取首个非注释 `registry`（支持 `key "value"` 与 `key=value`），Yarn Berry 取零缩进顶层 `npmRegistryServer` 的引号/普通标量值（不匹配嵌套键）。只展示可解析的 HTTP(S) 绝对 URL 的 scheme、主机、显式端口和路径；若原值含内嵌用户名/密码、查询串或片段，这些部分一律不显示，并以“（已隐藏凭据/参数）”标记。非 HTTP(S)、环境变量占位、带空白/控制字符或无法解析的值不展示，不输出原值。观察不修改文件、不联网、不写日志，也不把已有 HTTP 自定义源当作本应用的 HTTPS 预设；`observed_source` 可能在未应用或外部修改状态存在，其值与 `applied_source` 不同时卡片会单独显示。Yarn Classic 与 Yarn Berry 也支持显式包源并复用 npm 预设；其 `observed_source` 只经统一脱敏函数展示，不生成包源环境变量片段。

**临时包源环境片段（只复制，不自动设置环境变量）**：npm/pip/Yarn 工具卡片会在状态为“已应用”且存在 `applied_source` 时，或未应用但当前配置中识别到内置预设/没有自定义源时，显示对应 PowerShell、cmd 与 POSIX shell 临时片段及复制按钮；`applied_source` 缺失时使用官方默认源。npm 片段只设置 `NPM_CONFIG_REGISTRY`，pip 只设置 `PIP_INDEX_URL`，Yarn Classic 使用 `npm_config_registry`（Yarn 1 的 npm 配置兼容环境变量），Yarn Berry 使用 `YARN_NPM_REGISTRY_SERVER`，不包含代理变量；Yarn Classic/Berry 的官方默认源片段使用 `https://registry.yarnpkg.com/`，显式预设仍复用 npm 预设表。PowerShell 形式为 `$env:VAR = '...'`，cmd 形式为 `set "VAR=..."`，POSIX shell（sh/bash/zsh 等）形式为 `export VAR='...'`，单引号值按 `'` → `'\''` 转义（当前 ASCII 白名单本身拒绝引号，转义作为纵深防御）；对应复制按钮稳定 id 为 `toolchain-env-powershell-<tool>`、`toolchain-env-cmd-<tool>`、`toolchain-env-posix-<tool>`。生成前复用包源 HTTPS、无内嵌凭据、无查询串/片段的校验，并额外只允许 ASCII 安全字符 `[A-Za-z0-9:/._~+-]`、长度不超过 2048。按钮只把文本写入剪贴板并提示“仅当前 shell 生效”；应用不执行片段、不写脚本、不设置用户/系统环境变量、不写注册表，关闭该 shell 后临时变量自然失效。配置被外部修改（Modified）、状态异常或 `observed_source` 是无法识别的自定义源时不生成片段，避免导出错误地址。该安全导出不等同于持久环境变量自动化，也不替代工具配置文件与快照。

行为与边界：

- **首次操作**保存目标文件的完整原文（文件原本不存在则记为“不存在”），再写入代理键或包源键。之后可在任意顺序更新代理或切换 npm/pip/Yarn Classic/Yarn Berry 包源：写入当前设置时保留另一组及其他键，仅当文件仍等于上次写入的内容或已经回到原文才允许；原始快照始终保持第一次操作前的状态。重复的受管键会规整为一个，例如 npm `registry` 或 pip `[global]` 的 `index-url`/`proxy`；Yarn Classic 将 `proxy`/`https-proxy` 与显式包源 `registry` 的首个非注释 `key "value"` 或 `key=value` 规范化为带引号的单条 `key "value"` 行并移除后置重复项，其他 Yarn 配置与注释原样保留；Yarn Berry 只匹配顶层零缩进的 `httpProxy`/`httpsProxy` 与显式包源 `npmRegistryServer`（含引号键）并写为 `key: "value"`，保留缩进嵌套设置、注释、文档标记与其他 YAML 行，规整重复顶层键。两种 Yarn 当前均支持包源与只读脱敏观察，但仍拒绝包源环境变量片段。
- **崩溃事务与恢复**：每次写入目标前，先在 `<数据目录>/toolchain/<tool>.intent.json` 保存私有原子意图记录，包含操作前目标内容、首次原文基线、预期新内容哈希、下一快照字段与 `prepared`/`target_written` 阶段；目标文本先写入同目录唯一临时文件并同步，再原子替换目标（保留既有权限并跟随已有符号链接），Git 也先在临时副本生成结果；快照提交或清理完成后才删除意图。应用启动在后台线程（`ds-toolchain-startup`，线程创建失败回退同步）以及每次 apply/restore/clear 在进程内与跨进程锁下先恢复遗留意图：目标哈希等于预期则补齐或清理快照，等于操作前内容则只删除意图，其他内容视为外部冲突，原样保留目标、快照和意图证据并报错，后续写入被阻断直到人工处理；`inspect` 保持只读，检测到待完成或损坏意图时显示 Invalid。同步错误会尝试回滚目标并删除意图，回滚失败保留证据供下次恢复。该保证覆盖协作实例的锁与普通崩溃窗口，不等同于断电/硬件损坏下绝对持久性，也不防止其他工具同时写同一配置；目标文件权限沿用原值（Unix 写前临时文件从创建起 0600，替换前恢复原权限），不修改其 ACL；Unix 上新建目标文件以 0600 创建。

- **手动恢复**仅在当前文件仍等于本应用写入的完整内容时写回原文；如果原文是“文件不存在”，则删除由本应用创建的文件。它总是还原第一份原文，包括撤销已应用的包源。若文件在应用后被外部编辑，状态会显示“配置已被外部修改”，恢复、重新应用代理和切换包源都会拒绝覆盖并提示检查。要恢复之前手工自定义的源，使用“恢复应用前配置”；单独点官方源只会写入官方 URL，不等同于恢复原文件。
- **自动清理代理**在正常停止代理或退出应用时只调用 `clear_proxy`：若同时有已应用包源，从首次原文重新生成“仅含包源受管键”的配置，移除本应用写入的本地代理键并保留包源及原快照，状态仍为“已应用”但 `applied_proxy` 为空、`applied_source` 有值；若没有包源，则还原首次原文并删除快照。仅包源已应用时清理代理是无操作，不会撤销包源。文件被外部修改时只报告并保留原文件，不自动覆盖；之后可在界面手动恢复或清理。进程异常退出可能留下本地代理键（包源本来就是持久设置）；重新打开应用后在“开发工具”页清除代理或手动移除对应键。
- 快照位于本应用数据目录的 `toolchain/`（受 `DEVSIDECAR_HOME` 控制），不会写入项目目录。旧版 v1 仅含 `proxy_url` 的代理快照可被读取并自动按 v2 写回；v2 记录代理 URL、包源 URL（可选）与 Git 专用 `git_no_proxy`（可选，旧记录缺省空表）。读取目标配置、快照与事务意图时要求普通文件并有界读取：目标配置最多 4 MiB，快照与意图最多 64 MiB（metadata 预检 + `take(上限+1)` 二次校验），超限/非普通/非 UTF-8 报错并保留原证据。快照包含应用前配置的原文，可能含有原本就存在的带凭据代理地址或自定义源，应按本机私密数据处理。应用/恢复/清理代理在完整读-检查-写事务期间持有 `toolchain/.operations.lock` 跨进程文件锁（协作的本应用实例间串行；锁文件经共享私有锁原语创建，Unix 0600、Windows 受保护 DACL）；快照、CA 材料、应用配置/备份和归属记录使用共享私有原子写入器：同目录唯一临时文件、Unix 创建时即 0600、Windows 在写敏感内容前设置仅保留当前对象所有者与 LocalSystem 的受保护 DACL、`sync_all` 后替换，失败清理临时文件并保留旧版。目录同步在支持的 Unix 上尽力而为；目标 Git/npm/pip/Yarn Classic/Yarn Berry 配置文件保留已有权限且不修改其 ACL；Unix 新建目标与写前临时文件以 0600 创建，已有目标在替换前恢复原权限。Windows ACL 已由 core 测试覆盖文件可继续读写与原子替换，但未以另一个本机用户做访问拒绝实机验证，也不能替代磁盘加密。Git 配置写入/清理调用 `git config --file` 经有界执行器：stdin 置空、stdout/stderr 独立排空并各仅保留 1 MiB 前缀、单次 15 秒超时后 kill/wait 直接子进程并报错，不阻塞工具链后台线程或永久占用操作锁；不承诺终止 Git 派生的后代进程。
- 代理设置只解决“工具走哪个 HTTP 代理”，包源设置只决定“从哪里下载包”。本应用不会关闭 `http.sslVerify`、npm 的 `strict-ssl` 或 pip 的证书校验，也不会自动安装本地根证书；如果工具的请求命中 HTTPS 拦截规则，需要自行把 `ca/root-ca.crt` 加入其信任库。未命中拦截规则的请求仍是不透明隧道，无需导入证书。
- 包源是第三方服务选择，不等于完整性或可信来源背书：HTTPS 保护传输，但镜像可能记录请求/来源 IP、内容更新滞后或不可用；本应用不探测这些镜像或校验包内容，包签名/哈希校验仍由 npm / pip / Yarn 等客户端完成。

## 网络诊断（只读）

“网络诊断”页在用户点击“开始 GitHub 诊断”后，只检查固定目标 `github.com:443`。本功能没有新增 `config.json5` 字段，不保存报告，也不修改任何配置项。诊断在后台线程运行，单步超时默认 3 秒；它直接发起网络连接，不经过本应用的本地代理。

分层检查顺序：

1. **系统 DNS**：通过操作系统解析器获取 `github.com:443` 的 A/AAAA 地址并去重，IPv4 排在 IPv6 前。
2. **DoH**：使用 HTTPS 请求 JSON API（`Accept: application/dns-json`），按顺序尝试并采用首个成功结果：阿里云 `https://dns.alidns.com/resolve?name=github.com&type=A` → DNSPod `https://doh.pub/dns-query?name=github.com&type=A` → 360 `https://doh.360.cn/resolve?name=github.com&type=A` → Google `https://dns.google/resolve?name=github.com&type=A` → Cloudflare `https://cloudflare-dns.com/dns-query?name=github.com&type=A`。地区解析器优先是为了适配部分网络对国际 DoH 的阻断（v0.3.0 实机曾出现 Google 超时、Cloudflare 被重置），同时保留国际回退。只接受状态码为 0 的 JSON 中的 A/AAAA 记录；若内置解析器都失败，仍保留系统 DNS 结果继续后续步骤。
3. **TCP 连接与候选 IP 延迟**：合并 DoH 地址与系统 DNS 地址，去重、IPv4 优先、最多 4 个，依次对 `:443` 建立 TCP 连接并记录建连耗时；汇总显示最快可达地址，失败地址显示错误。这里的毫秒数是测得的 TCP 建连耗时，不是下载带宽。
4. **逐候选 TLS 握手**：对所有 TCP 可达候选按建连耗时依次用 SNI `github.com` 进行 TLS 握手，使用内置 `webpki-roots` 可信根校验服务器证书；没有跳过校验的选项。每个候选的 TLS 结果分别记录，TLS 失败不会中断其他候选的检查。
5. **逐候选 GitHub HTTP 响应**：在每个 TLS 连接发送 `HEAD /`（HTTP/1.1），读取响应头；2xx/3xx 视为该候选 HTTP 通过。不会下载页面正文。TLS 未建立时该候选 HTTP 阶段标记为跳过。面板分别展示每个候选的 TLS/HTTP 结果与错误摘要；顶层 TLS/HTTP 汇总在任一候选通过时记为通过，整体可达要求至少一个候选的 HTTP 通过。

报告仅保存在本次应用运行的内存中，不写入 `logs/traffic.jsonl` 或其他日志；重新启动应用后不会保留。诊断结果不会自动修改系统 DNS、系统代理、监听端口、规则表或上游路由。DoH 请求会直接发送给上述第三方解析器；实际成功或尝试过的服务能看到本机对固定域名 `github.com` 的解析请求，详见[安全说明](SECURITY.md)。

以上单目标分层诊断保持只读；同页下方的“DNS 优选与用户态路由”是独立、默认关闭的 opt-in 功能，字段与边界见 [`dns_routing`](#dns_routing)。

## 规则

```json5
{
  id: "github-release-mirror",       // 必填、唯一
  name: "GitHub Release 下载镜像",     // 必填
  description: "可选的界面说明",
  enabled: true,                      // 默认 true
  host: "github.com",                // 必填，主机模式
  path: "^/[^/]+/[^/]+/releases/download/.+", // 默认 ".*"
  action: { type: "redirect", to: "https://mirror.example/https://github.com", status: 302 },
}
```

匹配顺序是数组顺序，**首个同时命中 `host` 与 `path` 的启用规则生效**。停用规则会被完全忽略；`pass` 也参与匹配，可用来覆盖后面的规则。

### `host` 模式

- 不含 `*`、`?` 和正则元字符：精确匹配，不区分大小写。`github.com` 不匹配 `api.github.com`。
- 含 `*` 或 `?`：通配，不区分大小写。`*.example.com` 匹配 `api.example.com`，**不匹配** `example.com`；`*github*.com` 匹配 `github.com` 与 `api.github.com`。
- 以 `^` 开头、以 `$` 结尾，或包含 `(`、`[`、`|`、`\` 之一：按 Rust 正则处理，不区分大小写，建议自行加 `^...$` 锚点。
- 精确与通配规则主机模式在编译时按请求 host 的同一规则归一化（trim、小写、去尾点），因此 `Example.COM.` 视为 `example.com`；归一化为空（如纯 `.`）会因主机规则为空被拒绝。正则主机模式保留原文不归一化。规则审计的主机集合证明/宽泛拦截警告、证书页主机展示、模板语义去重和规则包“同语义”比较也使用同一非正则归一化；原始配置文本仍按用户输入保留。

### `path`

对请求的 `path?query` 做区分大小写的 Rust 正则匹配，例如 `/recaptcha/.*`、`^/github/collect(\?.*)?$`。查询串参与匹配，但**不写入流量日志**。

### 规则模板库（本地静态、默认停用）

“代理规则”页顶部提供 11 个内置静态模板，均为编译进程序的固定 `host` / `path` / `action` 定义，不访问网络、不下载规则/镜像、不执行脚本或模板求值：

| 模板 key（默认规则 ID） | 名称 | 动作摘要 |
|---|---|---|
| `github-release-mirror` | GitHub Release 下载镜像 | Release 附件路径（含 `releases/latest/download`）`redirect` 到 `ghfast.top` 前缀，302 |
| `github-archive-mirror` | GitHub 源码归档镜像 | `archive/.+\.(zip 或 tar\.gz)$` 重定向到 `ghfast.top` |
| `github-raw-mirror` | GitHub Raw 文件镜像 | `raw.githubusercontent.com` 重定向到 `ghfast.top` |
| `xget-github-release-example` | Xget GitHub Release 加速（示例） | `github.com` Release 附件路径（含 `releases/latest/download`）302 → `https://xget.xi-xu.me/gh` |
| `xget-github-archive-example` | Xget GitHub 源码归档加速（示例） | `github.com` archive zip/tar.gz 路径 302 → `https://xget.xi-xu.me/gh` |
| `google-fonts-cn` | Google Fonts 国内镜像 | `rewrite_host` → `fonts.googleapis.cn` |
| `google-ajax-ustc` | Google AJAX 镜像（中科大） | `rewrite_host` → `ajax.proxy.ustclug.org` |
| `recaptcha-mirror` | reCAPTCHA 国内镜像 | `/recaptcha/` → `rewrite_host` `www.recaptcha.net` |
| `github-collector-mock` | GitHub 遥测快速成功 | `mock` 204 空正文 |
| `block-google-location-history` | 阻断位置历史遥测（示例） | `block` 403，`*.googleapis.com/v1/locationhistory*` |
| `huggingface-mirror-example` | Hugging Face 镜像（示例） | `rewrite_host` → `hf-mirror.com` |

行为与安全边界：

- 模板只包含本地静态文本与现有 `Action`；第三方镜像地址（`ghfast.top`、`xget.xi-xu.me`、`fonts.googleapis.cn`、`ajax.proxy.ustclug.org`、`www.recaptcha.net`、`hf-mirror.com`）仍是可被用户替换的示例，可用性、内容与隐私策略不由本项目保证。
- 卡片展示名称、动作、说明、`host`、`path`、动作详情和启用风险提示；“添加模板”按钮具有稳定控件 id `rule-template-add-<key>`。
- 是否已存在按语义判断：`host`、`path`、`action` 完全相同（忽略 `id`、名称、描述与启用状态）即视为已有，显示“已存在 · <规则 id>”且不提供添加按钮。默认配置仍包含原有的 9 条可替换规则，不包含两个 Xget 示例；因此开箱时原有 9 个模板显示“已存在”，两个 Xget 模板可显式添加且默认停用。Xget 公共预部署实例在官方 README 中注明仅评估/试用，生产应自托管；模板不探测其可用性，第三方会看到仓库/文件请求与来源 IP。
- 点击“添加模板”只追加一条 **默认停用**（`enabled = false`）的新规则，位置在规则数组末尾；若模板基础 ID 已被其他规则占用则依次追加 `-2`、`-3` 等唯一后缀。新增后仍需用户在列表中手动启用；不自动启用、不自动联网或更换镜像。
- 添加过程先写内存并 `RuleSet::compile`，代理运行中再原子热更新；任一步或最终配置保存失败时移除新增规则并尝试重新加载旧规则，界面显示错误 `Notice`，不静默吞错或假装成功。无新增配置字段，旧配置无需迁移。
- 内置模板在独立编译和启用状态下均通过当前只读规则审计；若用户修改模板镜像地址、路径或动作，仍以修改后的规则重新接受审计与校验为准。

### 规则安全导入（本地 JSON5，默认停用）

“代理规则”页提供本地 JSON5 规则导入：点击“从本地文件读取”选择磁盘文件，或点击“从剪贴板读取”粘贴文本。导入只读取用户当场提供的本地内容，**不访问网络、不执行脚本、不拉取远程配置**；文本先在严格 JSON 失败时交由 JSON5 解析（专用 64 MiB 栈线程），超过 512 KiB 或超过 256 条规则时终止，不写入任何配置。

导入源为上游 `server.intercepts` 的 host → path → action 表，只有能静态验证的字段会被转换：

| 上游字段 | 转换结果 | 限制 |
|---|---|---|
| `redirect: "前缀"` | `Action::Redirect`（302，`to` 为 `前缀 + path?query`） | 缺 scheme 时补 `https://`；必须是可解析 HTTP(S) URL；拒绝 `${...}` 动态占位符、空白/换行与内嵌用户名/密码 |
| `proxy: "主机[:端口]"` | `Action::RewriteHost` | 仅允许静态主机与可选端口，拒绝路径/查询/片段/凭据、动态占位符与空白/换行；`sni` 保持 `null`、`insecure` 保持 `false` |
| `desc` | 截断到 200 字符并去掉换行的说明文字 | 仅用于生成描述，不参与匹配；写入前仍受配置校验 |

以下内容一律**拒绝**，不做静默丢弃，预览中逐条列出“已拒绝 + 原因”，且原因只写字段名/类别、不回显任何值：`script`、`tampermonkeyScript`、`sni`、`unVerifySsl`/`rejectUnauthorized`、`replace`/`requestReplace`/`responseReplace`、`exclusions`/`cache`/`success`/`abort`/`reject`、任何未知字段、同时含 `redirect` 与 `proxy`、无可用动作、值含动态占位符或空白/换行。非 `server.intercepts` 的配置段（如 `dns`、`proxy.excludeIpList`、`plugin`）标记为“已跳过”，不导入。

行为与安全边界：

- 生成的规则 ID 为 `import-<host>-<path>` 的 slug，若与既有或本批次已生成规则冲突则追加 `-2`、`-3` 等唯一后缀；所有规则 `enabled = false`，必须在列表中经用户审查后手动启用。
- 本地文件导入只接受普通文件，UI 先检查大小并最多读取 512 KiB（与解析上限一致）；过大、非普通文件、非 UTF-8 或读取失败显示错误并保留现有预览/配置，不会先把整个超大文件读入内存。
- 每条规则先单独 `RuleSet::compile` 验证；生成预览后用户点“应用导入”才写内存、热更新并保存。任一步失败都回滚内存规则并尝试重载运行中旧规则并报告错误（热表回滚失败时同时报告两个错误并提示需停止重启代理），确认前零写入。
- 预览只显示 host、path 与原因，不显示原始 JSON5 全文；拒绝/跳过原因不含脚本 URL、凭据等敏感值。
- 导入不新增配置字段，也不改变默认监听地址、TLS 校验或 MITM 范围；第三方镜像前缀/主机仍由用户自行审查可用性、内容与隐私策略。

### 规则安全审计（只读）

“代理规则”页对当前配置调用 `RuleSet::audit_report()`，对已启用规则给出配置风险提示与工作预算元数据；没有新增配置字段。审计不执行任何请求、不修改规则/顺序/开关，也不会阻止保存、热更新或启动代理。它只帮助发现以下常见模式，不代表形式化证明或穷尽审计。重叠/可达性分析在 `rule_audit` 模块中以保守集合证明完成，最多对前 500 条启用规则成对比较、最多 10,000 对规则、单条模式 256 字符；达到任一预算即停止后续成对分析并返回 `truncated_by_rules`/`truncated_by_pairs`，界面显示“结果不完整”和已启用/已进入分析/已比较数量，不把截断的零发现呈现为干净审计。复杂正则路径默认不提示，避免误报：

- **全主机拦截**：启用且动作不是 `pass` 的规则，若 `host` 是明显的全主机模式，会提示 TLS 解密范围过宽。当前明确识别仅由 `*`/`?` 组成且至少含一个 `*` 的通配（如 `*`、`**`、`?*`），以及文本恰好为 `^.*$`、`^.*`、`^.+$`、`^.+`、`^(.+)$`、`^(.*)$` 的常见全匹配正则。TLS 拦截判定 `should_intercept` 只看启用的非 `pass` 规则是否匹配主机，不看 `path`，所以即使规则路径很窄，全主机 host 仍可能让任意 HTTPS 主机进入本地 CA 解密。`pass` 规则、停用规则和限定范围如 `*.example.com` 不触发该提示；其他写法（例如能匹配全部主机的复杂交替正则）不保证被识别。
- **关闭上游校验**：启用 `rewrite_host` 且 `insecure = true` 时提示：若用于 HTTPS，上游证书异常不会被发现。审计不会替用户关闭或改写该选项。
- **静态敏感请求头**：启用的 `rewrite_host.request_headers` 若为非空的 `Authorization`、`Cookie`、`X-API-Key` 或 `X-Auth-Token`（头名不区分大小写）设置值，会提示这些值以明文保存在本机配置并发送到改写后的上游，应移除或限制配置权限。提示只列出头名，绝不显示、记录或拼接具体值；删除头（`null`）、空值和其他自定义头不触发，其他命名风格的令牌头需自行审查。
- **重定向含凭据**：启用的 `redirect` 若 `to` 可解析为带非空用户名或密码的 HTTP(S) URL，会提示生成的 `Location` 会把用户信息发送给客户端。消息只说明风险，不输出 URL 中的用户名/密码；普通查询参数（可能含静态令牌）不在此规则检测范围内，仍应自行审查。
- **规则被遮蔽 / 部分重叠 / 需人工审查**：对每条启用规则与更靠前的启用规则做保守集合比较（首个同时命中 host 和 path 的规则生效）。若前项的 host/path 集合可证明包含后项（`Unreachable`，例如精确 host 相同且 `redirect` 路径前缀 `/api` 包含 `/api/v1`，或通配 host `*.example.com` 覆盖 `a.example.com`），提示后项被遮蔽、不会命中任何请求。若两集合可证明存在交集但互不包含（`PartialOverlap`，例如路径前缀 `^/api` 与子串 `v1`），提示两规则可能按请求交替命中、需确认优先级。若 host 是正则无法证明、但路径可证明重叠（`NeedsReview`），提示人工检查表达式与优先级，且不表示一定冲突。两个 anchored glob 之间的交集需真正的语言交集证明，当前不会仅因共享后缀就把 `a*.example.com` 与 `b*.example.com` 判为相交。复杂正则路径（如 `^/a/.*`）、不相交集合（不同精确 host 或无公共子串的路径）与停用规则均不提示；分析只给规则 ID、分类与建议，不修改开关/顺序，也不自动修复。

界面按规则顺序列出分类、规则 ID 和修正方向；有安全风险时使用红色强调，遮蔽/重叠/需人工审查提示使用中性色；预算耗尽时即使没有单条提示也显示黄色“结果不完整”和计数，避免把未覆盖组合误读为零风险。审计不读取实际流量，也不评价第三方镜像信誉、重定向查询参数/目标隐私策略或规则动作本身是否可信；凭据类提示只覆盖上述有限的头名与 URL 用户信息模式。

**交互式修复动作（仅用户显式点击）**：每条提示提供“复制建议”（把规则 ID 与说明写入剪贴板，不改配置）；只有可证明不可达的“规则被遮蔽”提示额外提供“修复”。点击“修复”只生成待确认预览（显示将停用哪条规则），**此时配置未修改**；用户点“确认修复”后才把该规则设为停用，走与规则开关相同的编译、热更新与保存流程，任一步失败都回滚内存规则并重新加载旧规则，用户也可在规则列表中随时重新启用。点“取消”丢弃预览、不修改任何配置。核心 `rule_repair` 模块只做纯内存规划/应用/撤销，不读写文件、不发流量；不存在静默自动修复、自动调整规则字段或扩大动作范围。

### 本地规则包导出、差异预览与显式确认应用

“代理规则”页提供当前规则的本地严格 JSON 规则包复制、校验预览，以及用户显式确认后的合并/替换应用；不拉取远程配置、不自动应用。

- **导出到剪贴板**（按钮 id `rule-bundle-copy`）：格式标识 `dev-sidecar-gpui.rules`、版本 `1`，包含当前全部 `Rule` 的完整静态字段（ID、名称、描述、启用状态、host、path、action 及头编辑值）。最多 1024 条（与配置规则上限对齐），序列化结果超过 16 MiB 时拒绝导出；空/重复 ID 或无法通过 `RuleSet::compile` 的规则不会导出。只写剪贴板并提示可能含敏感头或 URL；不脱敏、不写文件/配置、不联网。包内的启用状态、头值或镜像 URL 可能敏感，请仅在可信环境复制或保存。
- **从剪贴板校验与差异预览**（按钮 id `rule-bundle-inspect`）：只接受严格 JSON，最大 16 MiB、最多 1024 条；校验格式/版本、空或重复 ID、未知顶层/规则/动作/嵌套字段、非法正则与动作/受保护头等。未知字段通过与规范化已知结构逐键比较拒绝；错误不回显规则值。
- **差异分类仅返回规则 ID/数量**：完全相同（当前存在同 ID 且整个规则对象相等，含启用状态与动作）、同 ID 不同、新 ID、包中不存在的当前 ID，以及新 ID 中与当前某条规则 `host`+`path`+`action` 语义相同的项（非正则 host 先按规则匹配同样的 trim/小写/去尾点归一化再比较，正则原文比较）。不返回描述或头值，预览不修改当前规则。
- **显式确认后应用**：预览下方提供“按合并方式应用…”（按钮 id `rule-bundle-merge`）和“按替换方式应用…”（`rule-bundle-replace`）。点击只生成待确认提示，尚未写配置；必须再点“确认应用规则包”（`rule-bundle-confirm`）才执行，点“取消”（`rule-bundle-cancel`）丢弃待确认状态。**合并**：同 ID 规则用包内版本更新，包中不存在的当前规则保留原样，新 ID 按包内顺序追加；**替换**：最终规则只来自包内顺序，包中不存在的当前规则被移除。两种模式中新出现的规则 ID 一律强制 `enabled = false`（不自动启用新规则）；已有同 ID 规则保留包内启用状态。应用后的规则数不得超过配置上限 1024，候选先通过 `RuleSet::compile`；运行中代理热更新，再原子保存配置（覆盖前备份到 `config.json5.bak`）。编译、热更新或保存任一步失败都回滚内存规则并重载旧规则。不绕过规则审计，不联网；包内含敏感头/URL，剪贴板实际交互需用户实机验证。
- 该应用仅针对本地规则包，不等同完整配置备份/恢复；本地完整配置备份/恢复已单独实现，远程 URL 拉取、签名/信任与跨机凭据迁移仍未实现。

### 静态 PAC 预览（只读，不写入系统设置）

“代理规则”页根据当前启用规则生成静态 PAC JavaScript 文本，供用户预览与复制；不新增配置字段，不写文件、不写 Windows `AutoConfigURL`/注册表、不联网，也不执行脚本。PAC 写入系统设置与 Overwall/增强模式仍是后续独立设计门，当前未实现。

- 生成函数只支持精确 host 与 `*`/`?` 通配模式：在正则判定后按规则语义 trim/小写/去尾点归一化并转换为 JS 条件（与代理对请求 host 的归一化一致），因此 `example.com.` 不会生成永不命中的条件；停用规则忽略，重复 host 模式与相同 JS 条件去重；`path` 粒度有意不参与 PAC，因此是保守的 host 级 over-approximation（可能比规则多路由，但不会漏掉启用规则的 host）。代理仍会对到达的请求执行完整 host+path 规则。
- 可从剪贴板或用户显式选择的本地 UTF-8 文件导入 GFWList（明文或标准 base64）或 ABP 风格文本，只读抽取 `||域名^` 与无尾 `^` 的 `||域名` 为精确域名与 `*.域名` 两个模式（无尾形式按保守子集处理，不模拟 ABP URL 前缀匹配），裸域名只生成精确 host；`!` 注释与 `[...]` 元数据忽略，`@@` 例外、路径、选项、通配符、正则、IP、非法/单标签行跳过并计数。本地文件读取先检查 metadata 大小，再以有限读取长度二次校验；仅普通文件，错误不含路径/文件名/内容。原文本与解码文本各限 1 MiB、去重 host 模式最多 2048 个；错误/报告只包含稳定类别、计数和规范化模式，不回显原文或跳过行。解析结果仅保存内存到“清除导入”或应用退出，不写规则/配置/日志、不写入系统设置，也不下载、更新、自动读取剪贴板或扫描文件。该固定语法不是完整 GFWList/ABP 引擎，未迁移的例外/高级语法可能使覆盖少于原列表。
- 所有启用规则（包括 `pass`）都视为需要走代理；命中返回单个 `PROXY <server.client_address()>`，不附加 `DIRECT` 回退；未命中返回 `DIRECT`；没有启用规则时所有 URL 返回 `DIRECT`。该选择不等同于“全部流量走系统代理”，也不是 path 精确匹配。
- 若任一启用规则的 host 属于正则（`^`/`$`/`(`/`[`/`|`/`\`，原文不归一化）或含无法安全表示的非 ASCII/元字符，或非正则模式归一化为空，整个 PAC 回退为所有 URL 返回 `PROXY`，界面列出触发回退的规则 ID；避免对可能命中规则的主机错误返回 DIRECT。
- 代理地址来自本地监听 `server.client_address()`，仅允许 ASCII 字母数字与 `.`/`:`/`-`/`[`/`]`、无空白/控制字符且不超过 255 字节；IPv6 方括号可用于 `PROXY [::1]:port`。
- 预览脚本控件 id `pac-preview-script`；按钮 `pac-copy-script` 只把脚本写入剪贴板并提示未写入系统设置，不修改规则/配置。


## 动作

### `redirect`

```json5
action: {
  type: "redirect",
  to: "https://ghfast.top/https://github.com",
  status: 302,
  headers: { "Cache-Control": "no-store", "X-Mirror": "github-release" },
}
```

`to` 必须是 `http://` 或 `https://` 开头的 URL 前缀，`status` 必须在 300–399。响应 `Location = to.trim_end_matches('/') + path?query`。例如 `/o/r/releases/download/v1/a.zip?x=1` 会跳到 `https://ghfast.top/https://github.com/o/r/releases/download/v1/a.zip?x=1`。只适用于不需要先读取正文的 GET/HEAD 类下载；登录、上传等敏感请求不要配置到第三方镜像。

`headers` 可选（默认空映射），在自动生成的 `Location` 与固定 `Content-Type: text/plain; charset=utf-8` 之后追加静态响应头。名称/值/大小写重复校验与[本地响应头安全边界](#mock)相同；除响应帧/逐跳/编码/升级/WebSocket 握手受保护头外，`Location` 与 `Content-Type` 由动作生成，禁止通过 `headers` 覆盖。`Content-Length` 仍按完整跳转说明正文长度生成。

### `rewrite_host`

```json5
action: {
  type: "rewrite_host",
  host: "fonts.googleapis.cn",
  port: 443,           // 可选；默认沿用原目标端口
  sni: "fonts.googleapis.cn", // 可选；出站 TLS ServerName，默认使用 host
  insecure: false,     // 可选；跳过该规则的上游证书校验
  request_headers: {   // 可选；发往改写后上游前的静态请求头编辑
    "X-Custom": "value", // 设置或覆盖（同名已有值全部替换为一个）
    "Authorization": null, // null 表示删除已有请求头
  },
  response_headers: {  // 可选；上游响应头到齐后对客户端响应做的静态编辑
    "Server": "dev-sidecar-upstream",
    "X-Frame-Options": "DENY",
    "X-Remove-Me": null,
  },
}
```

TCP 连接到改写后的 `host:port`，Host 头随之改写，出站 TLS 使用 `sni`（或 `host`）作为 ServerName。原规则 host 只用于匹配。

`request_headers` 与 `response_headers` 是可选的静态映射，键为头名，值为字符串（设置/覆盖）或 `null`（删除）。头名按不区分大小写匹配，同一映射里不允许仅大小写不同的重复键；设置一个已存在的头会移除它的所有原值并追加一个新值，`null` 会移除所有同名头，未提及的头原样保留。只有 `rewrite_host` 支持上游请求/响应头编辑；本地 `redirect`/`block`/`mock` 使用另一组只追加的 `headers` 字段（不能删除或编辑上游帧），任何形式都不支持模板、变量、正则或脚本。被头编辑命中的原始请求头不会再复制，因此可以覆盖 `User-Agent`，也可删除 `Authorization`/`Cookie` 等敏感头；这些静态值会随配置以明文保存，不要写入长期凭据。

头名必须是合法 HTTP token，值只能是可见 ASCII（`0x20`–`0x7E`）或制表符，不能包含 CR/LF 或其他控制字符；否则规则校验失败并报告规则 ID。以下影响消息帧、连接语义、内容编码或代理协议的头禁止出现在请求或响应映射中，尝试设置/删除都会被拒绝：

- 请求：`Host`、`Content-Length`、`Transfer-Encoding`、`Connection`、`Proxy-Connection`、`Proxy-Authorization`、`Proxy-Authenticate`、`Keep-Alive`、`TE`、`Trailer`、`Upgrade`、`Expect`、`HTTP2-Settings`、`Content-Encoding`、`Sec-WebSocket-Key`、`Sec-WebSocket-Version`、`Sec-WebSocket-Protocol`、`Sec-WebSocket-Extensions`、`Sec-WebSocket-Accept`。
- 响应：`Content-Length`、`Transfer-Encoding`、`Connection`、`Proxy-Connection`、`Proxy-Authorization`、`Proxy-Authenticate`、`Keep-Alive`、`TE`、`Trailer`、`Upgrade`、`HTTP2-Settings`、`Content-Encoding`、`Sec-WebSocket-Accept`、`Sec-WebSocket-Protocol`、`Sec-WebSocket-Extensions`、`Sec-WebSocket-Key`、`Sec-WebSocket-Version`。

请求头编辑发生在剥离客户端逐跳头/`Expect`、完成 chunked 解码并重写 `Content-Length`（流式路径则按前文重建 framing）之后；即使设置 `Connection` 为自定义值也已被校验阻止，上游 `Connection` 由客户端复用/上游 keep-alive 规则决定（符合条件时 `keep-alive`，其余 `close`）。响应编辑只有在收到完整上游响应头后才进行，保留原始状态行、其余未修改头与 `Content-Length`/`Transfer-Encoding` 帧边界；正文仍按原流程流式复制，不会为头改写而整体缓冲。启用响应头编辑时，若上游响应头超过 `max_header_bytes` 或在完成前关闭，则记录失败并返回 502。对符合客户端复用条件的非 WebSocket 转发，即使没有响应头编辑，也会在相同 max_header_bytes 上限内跨首读聚合完整响应头（见前文）；正文前缀继续流式转发，聚合失败按 502/504 Failed 处理。

### `block`

```json5
action: {
  type: "block",
  status: 403,
  body: "Blocked by dev-sidecar-gpui",
  headers: { "Retry-After": "60", "X-Mirror": "blocked" },
}
```

`body` 可选；默认返回一行说明。`status` 默认 403。`headers` 可选（默认空映射），在固定 `Content-Type: text/plain; charset=utf-8` 之后追加静态响应头；与 Redirect/Mock 一样拒绝 `Content-Type` 及帧/逐跳/编码/升级/WebSocket 握手受保护头，`Content-Length` 仍由实际正文生成。

### `mock`

```json5
action: {
  type: "mock",
  status: 200,
  content_type: "application/json",
  body: "{\"ok\":true}",
  headers: {
    "Access-Control-Allow-Origin": "*",
    "Cache-Control": "no-store",
    "X-Mock": "yes",
  },
}
```

不连接上游，直接返回 `status`、`content_type`、`body` 与可选静态 `headers`。`status` 默认 200，`content_type` 默认 `text/plain; charset=utf-8`，`headers` 默认空映射（旧配置无需修改）。自定义头适合补充 CORS、缓存策略或调试标记；值在配置中写死，不支持模板、变量、正则或脚本。

`redirect`、`block`、`mock` 的 `headers` 共用同一套校验：名称必须是有效 HTTP token，值仅允许可见 ASCII/HTAB；按大小写不区分检查重复。以下头由本地响应生成器保留，不能出现在 `headers` 中：`Content-Type`（Mock 请使用单独的 `content_type`；Redirect/Block 固定为 `text/plain; charset=utf-8`）、`Content-Length`、`Transfer-Encoding`、`Connection`、`Proxy-Connection`、`Proxy-Authenticate`、`Keep-Alive`、`TE`、`Trailer`、`Upgrade`、`HTTP2-Settings`、`Content-Encoding` 及 `Sec-WebSocket-*`；Redirect 还禁止 `Location`。`Content-Length` 始终由实际正文/跳转说明字节数生成，`Connection` 由本地响应 keep-alive 条件决定，Location（Redirect）由 `to` 自动生成，因此自定义头不能改变这些字段或帧边界。`mock` 仍不读取请求体；若它是启用的全主机非 `pass` 规则，规则审计的宽泛 TLS 拦截提示同样适用。

### `pass`

```json5
action: { type: "pass" }
```

显式直连转发，不修改请求；因为命中后立即结束规则查找，可以覆盖其后的规则。`pass` 不会触发 TLS 解密。

## 内置默认规则

| ID | 主机 / 路径 | 动作 | 默认 |
|---|---|---|---|
| `github-release-mirror` | `github.com` 的 Release 附件路径 | `redirect` 到 `ghfast.top` 前缀 | 开 |
| `github-archive-mirror` | `github.com` 的 archive zip/tar.gz | `redirect` 到 `ghfast.top` 前缀 | 开 |
| `github-raw-mirror` | `raw.githubusercontent.com` 全部路径 | `redirect` 到 `ghfast.top` 前缀 | 开 |
| `google-fonts-cn` | `fonts.googleapis.com` | `rewrite_host` → `fonts.googleapis.cn` | 开 |
| `google-ajax-ustc` | `ajax.googleapis.com` | `rewrite_host` → `ajax.proxy.ustclug.org` | 开 |
| `recaptcha-mirror` | `www.gstatic.com/recaptcha/...` | `rewrite_host` → `www.recaptcha.net` | 开 |
| `github-collector-mock` | `collector.github.com/github/collect` | `mock 204` | 开 |
| `block-google-location-history` | `*.googleapis.com` 的位置历史路径 | `block 403` | 关 |
| `huggingface-mirror-example` | `huggingface.co` | `rewrite_host` → `hf-mirror.com` | 关 |

`ghfast.top`、`fonts.googleapis.cn`、`ajax.proxy.ustclug.org`、`www.recaptcha.net`、`hf-mirror.com` 都是第三方服务，可用性、内容与隐私策略不由本项目保证。默认规则只是可修改的起点，不是对任何地区、网络或时间的可用性承诺。请按自己的网络环境替换或停用。

## 热更新与重启

- 在规则页切换规则开关：立即编译新规则表，运行中的代理原子替换；失败会回滚并提示。
- 端口、`intercept`、`verify_upstream_tls`、`auto_enable`：写入配置，下次启动生效（界面运行中会锁定前两项）。
- 开发工具代理配置在“开发工具”页即时应用或恢复；它们不会随配置重启自动重新应用。修改端口后请先停止代理（触发恢复），重启并重新应用。
- 手工编辑 `config.json5`：重启应用后加载。

## 日志

`logs/traffic.jsonl` 每行一个 JSON 对象，字段包括：`seq`、`at`、`method`、`host`、`path`、`action`、`outcome`、`rule_id`、`status`、`latency_ms`、`bytes`、`error`。`path` 不含查询串；不记录请求头、响应头、Cookie、Authorization、请求体或响应体，也不保存 W07 已脱敏的原始 framing 值。

日志会自动轮转并只保留配置数量的归档，不再无限追加；大小/保留策略见 [`logs`](#logs)。写入或轮转失败不会把原始请求细节补进错误文本，只会显示有界的可操作错误与失败计数。需要长期汇总时请在外部只读复制归档，并自行保护副本。
