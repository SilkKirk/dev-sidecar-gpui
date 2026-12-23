# RFC 4.5：HTTP/2 与 HTTP/3 预研及依赖门

- 状态：预研完成，**暂缓实现（No-Go for now）**
- 日期：2026-12-23
- 范围：只做设计、依赖与安全评估；不新增 crate、配置字段、UI、ALPN 或协议处理代码，不改变默认 HTTP/1.1 行为。
- 结论：保留现有 HTTP/1.1 转发、按需 HTTPS MITM 与不透明 CONNECT 隧道。**不引入 `h2`、`hyper`、`quinn`、`h3` 或 `h3-quinn`**。若未来出现明确需求，先以独立 RFC/原型推进“仅下游 h2 终止、上游仍为 HTTP/1.1”的最小范围，并满足本文件列出的门槛；HTTP/3 需要单独方案，不能当作 HTTP/2 的自然延伸。

## 1. 现状与问题

当前代理模型是有意简化的 HTTP/1.1：

- 单 TCP 端口同时接受普通 HTTP 代理请求与 `CONNECT`。
- 命中启用规则且 `server.intercept = true` 的 HTTPS CONNECT 才做本地 MITM，内层只解析 HTTP/1.1；未命中的 CONNECT 是不透明 TCP 字节隧道。
- [ca.rs](../crates/ds-core/src/ca.rs) 的 `server_config` 只配置证书，没有设置 ALPN；[proxy.rs](../crates/ds-core/src/proxy.rs) 的上游 `ClientConfig` 也没有设置 ALPN。因此 MITM 内层不会协商 h2，上游只按 HTTP/1.1 发送。
- 响应头跨首读复用、上游 keep-alive 池、请求体流式转发、WebSocket 101 隧道和空闲超时都建立在 HTTP/1.1 framing 之上。

需要区分三种“支持”：

1. **不透明 CONNECT 承载 h2**：客户端在 CONNECT 建立的 TCP 隧道内与目标自行 TLS 协商 ALPN h2；代理不解析，当前已经可行，不属于本 RFC 的“实现 HTTP/2”。
2. **MITM 内层 h2 终止**：代理作为 TLS 服务端向客户端广告 `h2`，解析 HTTP/2 帧/HPACK/流控，再把请求映射到现有规则与上游。当前**不支持**，是候选工作的主体。
3. **代理出站使用 h2 或 h3**：代理作为 HTTP/2 或 HTTP/3 客户端连接目标。它与“下游 h2 终止”可以分阶段，但会增加多路复用、连接管理和协议转换复杂度。

**必须纠正的旧表述**：HTTP/3 运行在 QUIC/UDP 上，不能被当前基于 TCP 的 `CONNECT` 隧道“天然承载”。当前应用没有 UDP/QUIC 监听，也没有 MASQUE CONNECT-UDP。浏览器通过 TCP HTTP 代理访问 h3 源站时通常回退到 TCP（h2 或 h1）；不要承诺透明的 h3 上游访问。HTTP/2 可以在 CONNECT 的 TCP 隧道内由客户端与目标直接协商，但仍只是不透明透传。

## 2. 目标与非目标

### 2.1 若未来推进，目标

- 在明确的 opt-in 开关下支持某个可验证的协议子集，默认保持关闭；旧配置与 HTTP/1.1 路径不变。
- 保持现有安全边界：按需 MITM、默认校验上游 TLS、不记录头/正文/查询串、单请求单条流量记录、所有既有资源上限与超时。
- 对不支持的能力确定性拒绝或降级，不能静默改写协议语义。

### 2.2 非目标（本轮及首版候选）

- 不把代理改造成通用反向代理、CDN、HTTP/3 边缘网关或 MASQUE 服务器。
- 不实现浏览器 HTTP/3 代理发现（Alt-Svc、HTTPS DNS/SVCB 等）、QUIC 0-RTT、连接迁移、多路径或 UDP 转发。
- 不承诺 HTTP/2 服务器推送；推送对正向代理无必要且会增加缓存/权限边界。
- 不因引入库而放宽 `max_header_bytes`、`max_request_body_bytes`、`default_timeout_ms`、TLS 校验或 WebSocket 安全规则。

## 3. 方案空间评估

### 3.1 下游 h2 终止（MITM 内层）

代理的 `TlsAcceptor` 需要为 MITM 叶证书配置 ALPN `["h2", "http/1.1"]`（或仅原型开关下如此），握手后按协商结果分流。CONNECT 外层仍是 HTTP/1.1；TLS 内层才可能变为 h2。未命中规则的 CONNECT 继续不透明透传，不参与 ALPN 选择。

最小可行子集是把每个 h2 stream 映射成一次现有转发/本地动作，**上游仍只使用 HTTP/1.1**：

- 优点：不触碰上游 keep-alive 池和上游 ALPN；可以复用规则匹配、本地响应、DNS 路由、上游 TLS 校验、单请求统计等既有逻辑；失败可只影响 h2 下游终止。
- 代价：需要新的 h2 服务端事件循环、HPACK/头限制、流控与背压、h2 到 h1 的 framing 转换、本地响应生成、请求体流式/Expect 映射、错误码映射；同时要保证 h2 多路并发不会放大现有每连接资源消耗。
- 仍需评估的边界：`rewrite_host` 的逐跳/受保护头在 h2 中如何映射；h2 禁止 `Connection`/`Upgrade`/`TE`（除 `trailers`）；`Host` 由 `:authority` 表达；Cookie 字段合并/拆分；`Expect: 100-continue` 是 HTTP/1.1 语义，h2 使用 `100` informational response 与 `Expect` 的兼容规则需原型验证；HTTP/1.1 chunked 在 h2 中不存在，必须用 DATA 帧 + `END_STREAM` 映射并正确产生/消费 trailer。

### 3.2 上游 h2 客户端

需要在上游 TLS `ClientConfig` 中提供 ALPN `h2`，并将同一目标的多请求复用到 h2 连接。它与现有上游池的差异很大：

- 现有池是仅安全无体请求、单请求串行复用、`Connection: close` 关闭语义、30 秒/每 key 4/总量 16 的简单空闲队列；h2 是单 TLS 连接上并发多 stream，不能直接塞入该池。
- 需要独立的 h2 连接管理器：按 scheme/host/port/有效 SNI/insecure/DNS 路由隔离；限制每连接并发 stream、每连接内存、流控窗口、GOAWAY/RST、连接寿命与空闲回收；DNS 路由回退时不能跨 IP 复用。
- 现有 `max_request_body_bytes`、请求体流式上传、`Expect`、请求头编辑、响应头聚合/编辑、close-delimited 响应和 WebSocket Upgrade 都需重新定义 h2 语义。尤其 h2 下不能使用 HTTP/1.1 `Upgrade: websocket`；WebSocket 需要 RFC 8441 Extended CONNECT，当前没有该能力。
- 若先实现 3.1，上游仍为 h1，可以把这部分推迟到独立阶段；不要在首版同时做双向 h2。

### 3.3 h2c（明文 HTTP/2）

普通 `http://` 代理请求默认仍是 h1。HTTP/1.1 `Upgrade: h2c` 需要 Upgrade/HTTP2-Settings 语义，和当前 Upgrade 白名单（仅标准 WebSocket）冲突，且容易被误用为绕过逐跳头/规则边界。建议**不支持 h2c**，除非未来有单独 RFC 证明需求与安全模型。HTTPS 内的 h2 只能经 TLS ALPN 协商。

### 3.4 HTTP/3 / QUIC

HTTP/3 需要独立的 UDP/QUIC 服务端能力与 QUIC 客户端能力，不是把 TCP socket 换成另一个 HTTP 库即可：

- 当前本地代理 URL/系统代理配置只描述 TCP HTTP 代理；浏览器不会仅因同端口开放 UDP 就自动使用 HTTP/3 代理。若做正向 h3 代理，还需明确客户端如何发现和连接代理，或实现 MASQUE/Extended CONNECT 的 UDP 隧道，工作量与威胁模型都显著扩大。
- QUIC 只支持 TLS 1.3；证书、ALPN `h3`、ClientHello/Retry、放大攻击限制、连接 ID、路径验证、UDP 反射、0-RTT 重放都要单独评审。默认应禁用 0-RTT；不能把现有“上游 insecure”开关草率扩展到 QUIC。
- 依赖候选 `quinn` 0.11.12 是 MIT OR Apache-2.0、`rust-version = 1.85`，默认 feature 含 `platform-verifier`、`runtime-tokio`、`rustls-ring`、`bloom` 等；`h3` 0.0.9 和 `h3-quinn` 0.0.12 仍为 `0.0.x`（MIT，`rust-version` 1.74），API 稳定性与版本配套风险高。仅列出候选，**不在本轮加入依赖或锁定版本**。

因此 HTTP/3 当前结论是 **No-Go**；如确有需求，另立 RFC，先证明代理发现方式（MASQUE/其他）与 UDP 安全边界，再谈库选型。

## 4. 依赖与供应链评估

以下为 2026-12-23 通过 crates.io API 查到的候选 crate 元数据快照，仅用于预研，不是安装决定。当前仓库锁文件中的相关版本是 `rustls 0.23.49`、`ring 0.17.14`、`tokio 1.55.0`、`tokio-rustls 0.26.6`，CI 工具链为 stable（本轮 CI 为 1.100.1）。候选库是否能与现有 `ring` provider、rustls 0.23、Tokio features 和无额外系统库约束干净整合，必须由未来原型 CI 证明。

| 候选 | 最新版本（快照） | 许可证 | 声明的 rust-version | 用途/风险 |
|---|---:|---|---:|---|
| `h2` | 0.4.21 | MIT | 1.63 | 底层 HTTP/2 客户端/服务端；体积/API 比 hyper 低层，需自己处理连接、流与 body；当前未引入。 |
| `hyper` | 1.13.1 | MIT | 1.63 | 高层 HTTP 库；`http2` feature 依赖 `h2`；`default` 为空，需要显式选择 `client`/`server`/`http2` 等 feature。可能替代部分现有 HTTP/1.1 状态机，回归面大。 |
| `quinn` | 0.11.12 | MIT OR Apache-2.0 | 1.85 | QUIC 传输；默认 feature 包含 platform verifier、Tokio runtime、rustls-ring、bloom 等；需要最小化 features 并核对依赖图。 |
| `h3` | 0.0.9 | MIT | 1.74 | HTTP/3 状态机；仍为 0.0.x，API 可能变动。 |
| `h3-quinn` | 0.0.12 | MIT | 1.74 | h3 的 Quinn 适配层；仍为 0.0.x，需要与 h3/quinn 精确配套。 |

许可证均为宽松许可（MIT / Apache-2.0），与本项目 MPL-2.0 的依赖使用方式不冲突；仍需未来原型运行 `cargo tree`、许可证/公告审计并确认没有引入第二个 crypto provider 或重复大依赖。不得在本轮手改 `Cargo.lock`。

## 5. 安全与正确性门槛（若未来实施）

### 5.1 头部与 HPACK

- `max_header_bytes` 当前限制 HTTP/1.1 原始头文本；h2 必须同时限制解压后的 header list 大小、字段数量、单字段大小、动态表与 CONTINUATION 累积，防止 HPACK bomb/CONTINUATION flood。不能只依赖库默认值或对端 SETTINGS。
- 需要明确伪头（`:method`、`:scheme`、`:authority`、`:path`）校验、重复/非法伪头拒绝、CONNECT/Extended CONNECT 识别、禁止 h2 中的逐跳头、Cookie 处理及 trailer 头边界。错误不得回显头部内容或查询串。
- `rewrite_host` 的静态头编辑只允许可映射的普通头；受保护的 framing/逐跳/WebSocket 头仍不可改。响应头编辑、跨首读逻辑在 h2 中需改为有界 header list，不得继续套用 h1 原始字节头解析器。

### 5.2 流、流控与资源上限

- 必须设置并验证 `MAX_CONCURRENT_STREAMS`、初始流控窗口、连接/流接收窗口、最大帧大小、最大 send buffer、header table 等；每个 stream 的请求体仍受 `max_request_body_bytes` 限制，每个读写/flush/等待仍受 `default_timeout_ms` 约束，不能因多路复用绕过限制。
- 不得把整个 h2 连接或大量 stream body 无界缓存在内存；需要每连接/每 stream 内存预算、背压、慢读端隔离、RST/GOAWAY/超时清理，避免一个 stream 拖死其他 stream 或造成连接级资源耗尽。
- 本地 Redirect/Block/Mock 在 h2 下的响应必须仍由代理生成准确长度/帧，并保持统计；不能把 h1 的 `Connection: keep-alive` 逻辑直接复制到 h2。

### 5.3 语义映射

- 请求体：固定 `Content-Length`、h1 chunked 缓冲/流式、`Expect: 100-continue`、trailer 规则必须在 h2 DATA/END_STREAM/trailer 下重新证明；默认关闭前必须保持现有 h1 路径完全不变。
- 响应：h1 定长/chunked/close-delimited 到 h2 DATA/END_STREAM 的转换要正确保留错误/截断语义，不能把 close-delimited 误当成功完整响应；流式上传的“不池化、不重试”边界仍须保持。
- 上游连接池：若上游仍 h1，可按现有策略继续；若未来上游 h2，必须独立连接管理器，不把多路复用连接塞入当前单请求池，也不得跨 DNS 路由/SNI/insecure key 复用。
- WebSocket：h2 不能使用 h1 Upgrade。若支持 RFC 8441 Extended CONNECT，必须有独立握手/隧道/空闲超时/统计设计；否则对 h2 客户端明确拒绝，不能静默降级或错误转发。HTTP/3 的 WebSocket（Extended CONNECT over h3）不在首版范围。
- 统计/日志：每个 stream 至多一条 `TrafficRecord`；连接级错误不能重复计数或吞掉 stream 失败；不得新增头/正文日志。`101` 等 HTTP/1.1 状态在 h2 无直接等价物，需定义明确的失败/升级语义。

### 5.4 TLS / QUIC 与回退

- h2 ALPN 只能在明确 opt-in 且证书/验证路径正确时广告；`verify_upstream_tls` 的默认严格校验不能因 h2/h3 降级。`rewrite_host.insecure` 的已知例外仅对明确规则生效。
- HTTP/1.1 回退必须可验证：客户端不支持/未选择 h2 时仍使用当前 h1；不能把 ALPN 失败或 h2 解析失败误报为成功或自动跨协议重试带体/非幂等请求。
- HTTP/3 若未来研究，必须单独处理 QUIC 证书验证、0-RTT 重放、放大/反射、UDP 监听与 MASQUE；当前没有 UDP 监听，不得对外宣称支持。

## 6. 建议的阶段与 Go/No-Go 条件

### G0（本轮）：预研完成，暂缓实现

结论：不加入依赖、不改变 ALPN、不改默认行为、不新增配置/UI。HTTP/2/HTTP/3 继续标记未实现；CONNECT 不透明隧道内的 h2 仅作为透传能力说明，h3 不作承载承诺。

### G1（未来可选）：下游 h2 MITM 原型

仅当有明确用户需求、可复现目标站点/客户端场景且维护者同意引入依赖时，另开 RFC/分支：

- 新模块隔离 h2，不重写现有 HTTP/1.1 状态机；默认关闭，旧配置兼容，关闭时不广告 h2。
- 先只支持下游 h2 + 上游 h1，列出支持的 h2 特性/拒绝清单；Extended CONNECT/WebSocket 首版可明确拒绝。
- 必须通过回环测试：h2 多 stream 顺序/并发、HPACK/头部上限、CONTINUATION/GOAWAY/RST、流控背压、请求体上限、流式上传/超时、错误映射、单 stream 单条统计、ALPN 回退到 h1、未命中 CONNECT 不透明不受影响。
- 必须给出依赖审计、内存/并发上限与性能/体积测量；未达标保持 No-Go。

### G2（更晚）：上游 h2 / h3

- 上游 h2 需独立连接管理器与池安全评估，不能复用当前 HTTP/1.1 池；通过后再讨论上游 ALPN。
- HTTP/3 需独立 RFC，先确定代理发现方式与 MASQUE/UDP 模型；没有这些前提不进入实现。

## 7. 参考与证据

- 本仓库 [docs/MIGRATION.md](MIGRATION.md) 路线图 4.5、[docs/SECURITY.md](SECURITY.md) 的传输/隧道边界、[AGENTS.md](../AGENTS.md) 的默认 HTTP/1.1 与测试约束。
- crates.io API 元数据（2026-12-23 查询）：[h2](https://crates.io/api/v1/crates/h2)、[hyper](https://crates.io/api/v1/crates/hyper)、[quinn](https://crates.io/api/v1/crates/quinn)、[h3](https://crates.io/api/v1/crates/h3)、[h3-quinn](https://crates.io/api/v1/crates/h3-quinn)。
- HTTP/2（RFC 9113）、HTTP/3（RFC 9114）、QUIC（RFC 9000/9001/9002）、WebSocket over HTTP/2 Extended CONNECT（RFC 8441）、CONNECT-UDP（RFC 9298）与 MASQUE（RFC 9297）的规范边界需在进入 G1/G2 前由实现者逐项核对；本文件不把候选 crate 的 API 或版本兼容性当作已验证事实。

