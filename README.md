# DevSidecar GPUI

[![CI](https://github.com/SilkKirk/dev-sidecar-gpui/actions/workflows/ci.yml/badge.svg)](https://github.com/SilkKirk/dev-sidecar-gpui/actions/workflows/ci.yml)

用 **Rust + [GPUI](https://github.com/zed-industries/gpui)** 重写的 [dev-sidecar（开发者边车）](https://github.com/docmirror/dev-sidecar) 原生桌面应用。

它保留了开发者边车最核心的工作方式：在本机监听一个 HTTP/HTTPS 代理端口，按规则拦截请求，把 GitHub 下载重定向到镜像、把部分海外静态资源改写到可达的上游，并用原生界面展示代理状态、规则、证书和流量。

> 这是一个可编译、可运行、可持续演进的**原生重写基线（MVP）**，不是对上游所有插件和平台能力的逐行等价移植。完整的迁移对照与边界见[迁移说明](docs/MIGRATION.md)。
>
> 下面描述的是 `main` 分支的最新源码，已包含 `v0.6.0` 的全部能力（另含 `v0.6.0` 之后尚未发布的 DNS 路由设计门文档，仅设计边界、无运行时实现）；最新发布 `v0.6.0` 从发布提交 `8514f9895f210defe9677da53c8654fc639cdc21` 构建，包含 chunked/close-delimited 转发客户端 keep-alive、有界上游空闲池、本地静态规则模板库、本地 JSON5 规则安全导入预览、规则重叠/可达性分析与交互式修复、退出/停止恢复保护、用户级开机自启、应用图标与版本元数据等；未迁移项仍以本文和迁移说明为准。

## 为什么是 Rust + GPUI

| | 上游 Electron 版 | 本项目 |
|---|---|---|
| 桌面界面 | Electron + Vue | GPUI 0.3.0，原生 GPU 渲染 |
| 代理内核 | Node.js + 第三方 MITM 库 | Rust：Tokio + rustls + rcgen + httparse |
| 配置 | JSON5 | JSON5（沿用 `~/.dev-sidecar/config.json5`） |
| 默认端口 | 31181 | 31181 |
| 运行形态 | Node/Electron 多进程 | 单个原生可执行文件 |
| 构建 | 本地/CI 的 Node 工具链 | **只在 GitHub Actions 编译，本地不安装 Rust 工具链** |

## 已实现的能力

- **规则引擎与安全审计**：精确、通配（`*.example.com`）和正则主机匹配；路径正则；按配置顺序首个命中的启用规则生效；规则可在界面中开关并即时热更新。“代理规则”页只读提示全主机非 `pass` 规则的宽泛 TLS 拦截风险、`rewrite_host.insecure = true` 的上游校验关闭、静态明文写入的敏感请求头、`redirect.to` URL 内嵌凭据，以及被更靠前同范围规则遮蔽的不可达规则；另以保守集合证明提示部分重叠与需人工审查的规则对（复杂正则路径默认不提示，避免误报，且有规模上限），全部只读、不改规则顺序/开关。对可证明不可达的“被遮蔽”规则，界面提供用户显式点击的“修复”（停用该规则，执行前显示待确认预览、确认后写入、失败回滚、可随时重新启用）与“复制建议”（仅写剪贴板）；无静默自动修复。同页还提供 9 个本地静态规则模板（镜像/改写/Mock/阻断示例），显示 host、path 与动作预览；添加后默认停用并生成唯一 ID，不联网、不执行脚本，编译/热更新/保存失败会回滚。另提供本地 JSON5 规则安全导入：从本地文件或剪贴板读取上游 `server.intercepts`，在专用大栈线程解析（有大小/数量上限），仅把静态可验证的 `redirect`/`proxy` 转成停用规则；脚本、SNI 改写、关闭证书校验、动态占位符、头/内容替换及未知字段逐项拒绝且不回显值；生成差异预览，用户确认后写入，编译/热更新/保存失败回滚，确认前零写入。
- **本地代理**：单端口同时处理普通 HTTP 代理请求与 HTTPS `CONNECT`；上游超时、错误映射与响应流式转发。客户端 keep-alive 覆盖四类顺序 GET：成功的本地 Redirect/Block/Mock 响应；上游响应头完整（可跨首读聚合）、恰有单一定长 `Content-Length` 且无 `Transfer-Encoding` 的转发响应；完整 HTTP/1.1 200–599 响应头（可跨首读聚合）、恰有一个 `Transfer-Encoding: chunked` 且无 `Content-Length` 的转发响应；以及完整 HTTP/1.1 200–599（非 204/205/304）响应头（可跨首读聚合）、无 `Content-Length` 且无 `Transfer-Encoding` 的 close-delimited 转发响应（后三者均含 `rewrite_host.response_headers` 编辑）。定长响应按声明字节转发；chunked 响应原样流式转发分块帧、扩展与 trailer，直到终止块并校验分块边界；close-delimited 响应由代理改写为单个 `Connection: keep-alive` 与 `Transfer-Encoding: chunked`，移除 `Proxy-Connection`/`Trailer`，按读取块重新分块并在上游干净 EOF 后写入终止块。复用有严格条件与空闲读超时；对符合条件的非 WebSocket 转发，响应头若跨首读分块，代理会在 max_header_bytes 与聚合截止时间内读取完整后再判断，超限、提前 EOF、读错或畸形头在写客户端前返回 502/Failed 并关闭，超时返回 504/Failed，且不整体缓存正文。HTTP/1.0、不符合条件的无长度响应、多层或未知 TE、截断或畸形分块、读写错误与 Upgrade 路径仍关闭连接，重分帧路径出错时不写终止块。上游连接池资格与客户端复用解耦：对非 WebSocket、未命中用户态 DNS 路由、无任何 Content-Length/Transfer-Encoding/Expect/Upgrade 的 HTTP/1.1 上游安全无体请求（GET/HEAD/OPTIONS/TRACE），代理向上游发送 Connection: keep-alive，即使客户端使用 Connection: close 或 HTTP/1.0；POST/PUT/PATCH/DELETE、任何带请求体/非安全方法仍发送 Connection: close 且不池化、不重试。非复用客户端的定长/chunked/HEAD 响应会强制 Connection: close、移除 Proxy-Connection 后关闭客户端；HEAD 按无消息体转发。上游 HTTP/1.1 定长或 chunked 响应完整、无多余字节且连接头仅允许保持时将该连接放入有界空闲池（30 秒空闲超时、每目的地键最多 4 条、总计最多 16 条）；池中陈旧连接失败时丢弃并最多重试一次新连接，close-delimited 上游连接仍不放回池。
- **可选有界请求体流式转发（默认关闭）**：`server.stream_request_body = false` 默认保持既有整块缓冲；显式开启后，对将被转发的已知正数 `Content-Length` 请求体或唯一精确 `Transfer-Encoding: chunked`（无 CL；非 WebSocket）按块流式上传，不整体缓存。定长请求重建单个 `Content-Length` 并按声明字节数、每次最多 16 KiB 转发；chunked 请求重建 `Transfer-Encoding: chunked`，原样转发长度行（含扩展）与数据字节，分块长度行/trailer 各有界校验，trailer 字段不转发并写空 trailer 段终止；每声明新块前累计检查解码字节数不超过 `max_request_body_bytes`。均移除原逐跳/framing 头后应用 `request_headers` 编辑，`Expect: 100-continue` 由代理本地应答后不向上游转发；强制上游 `Connection: close`，不使用上游池、不重试。`Content-Length: 0` 与无体请求仍走原有路径。系统设置页提供开关 `toggle-stream-request-body`，运行中锁定。
- **有界 chunked 请求体**：普通 HTTP 或按需解密的 HTTPS 转发请求支持 `Transfer-Encoding: chunked`（含分块扩展与 trailers），解码后受 `max_request_body_bytes` 限制并向上游改发准确的 `Content-Length`；支持转发请求的 `Expect: 100-continue`。
- **`rewrite_host` 请求/响应头改写**：可选静态映射设置新值或删除已有头值，支持覆盖用户代理、补充自定义头或移除敏感请求头；头名/值经过 token 与 CR/LF 注入校验，Host、Content-Length、Transfer-Encoding、Connection 等帧/逐跳头不可修改，响应正文继续流式转发。
- **WebSocket 升级穿透**：对转发路径以及按需解密的 HTTPS 请求，标准 `GET` + `Connection: Upgrade` + `Upgrade: websocket` 握手会以受控升级头发往上游；收到 `101 Switching Protocols` 后切为双向原始字节隧道，透传 WebSocket 帧、扩展协商与长连接通信。非 101 仍按普通一次性 HTTP 响应返回。
- **按需 HTTPS MITM**：只对存在启用拦截规则的主机终止 TLS，其余 `CONNECT` 保持不透明隧道，不签发叶证书。
- **证书中心**：首次启动生成 ECDSA P-256 本地根证书；按主机签发并缓存叶证书；显示指纹与路径；Windows 一键调用 `certutil` 安装到当前用户。
- **拦截动作**：`redirect`（302 镜像前缀）、`rewrite_host`（改写上游主机，可覆盖端口、SNI、是否校验上游证书）、`block`、`mock`、`pass`。
- **本地动作静态响应头**：`redirect`、`block`、`mock` 的 `headers` 可补充经校验的 CORS/Cache-Control/Retry-After 等响应头；头名/值/重复校验严格，禁止覆盖 Content-Type、Location 及帧/逐跳/编码/升级/WebSocket 握手头，正文长度与连接头仍由响应生成器决定。
- **系统代理**：Windows 当前用户 Internet Settings 的设置/恢复与 WinINet 刷新；启动时可选自动设置，停止与退出时尝试恢复。
- **流量可观测性**：累计计数、最近 300 条请求、耗时/状态/字节数；`logs/traffic.jsonl` 持久化日志，不记录查询串、请求头和请求体。
- **开发工具代理配置**：在“开发工具”页显式把 Git、npm、pip 的用户级配置指向本地代理；保存原文快照，可手动恢复，停止代理或退出应用时只自动清除本地代理键。不关闭 TLS 校验，不写环境变量；包源切换是另一组显式按钮（见下条）。
- **npm / pip 包源预设**：在“开发工具”页为 npm 选择官方 registry 或 npmmirror 镜像，为 pip 选择官方 PyPI 或清华镜像；只接受 HTTPS，显式点击切换。包源作为显式持久设置，停止代理或退出应用后仍保留，直到点击“恢复应用前配置”才与代理快照一起整体还原。卡片还只读显示当前文件中的包源（即使不是本应用应用），并隐藏其中内嵌凭据、查询串和片段。不写环境变量或工具信任库。
- **GitHub 分层网络诊断**：在“网络诊断”页按需检查系统 DNS、DoH A 记录、候选 IP 的 TCP 连接延迟、TLS 握手与 HTTP 响应；只读、固定目标、不自动改 DNS 或路由，也不写入流量日志。
- **自动 DNS 优选与用户态上游路由（opt-in）**：在“网络诊断”页对固定 GitHub 白名单目标做 DoH/系统 DNS 候选测速，逐候选检查可信 TLS 与最小 HTTP `HEAD /` 响应（排除能握手但不回包的 IP）；只有用户显式开启并点击“应用最快 IP”后，代理才对未改写的主站/资源目标使用已通过双重校验的 IP，保留原 Host/SNI 与证书校验，失败时淘汰并回退系统 DNS。默认关闭，不改系统 DNS/hosts；自动刷新默认关闭，仅在显式开启且代理运行时按有界间隔刷新已应用路由。
- **原生桌面界面**：总览、代理规则、流量日志、证书中心、系统与设置、开发工具、网络诊断、关于与迁移八个页面。
- **CI 交付**：GitHub Actions 上完成 `cargo fmt`、`clippy -D warnings`、`cargo test --workspace`、release 构建，并上传 Windows 可执行文件与解析后的 `Cargo.lock`。

### 尚未迁移

远程配置同步、脚本注入、npm 镜像环境变量自动化、xget/free-eye 等扩展插件、P2P 共享、ECH、macOS/Linux 自动系统代理、托盘和自动更新尚未实现。普通 HTTP 转发仍是 HTTP/1.1，默认请求体整块缓冲；显式开启 `server.stream_request_body` 后，正数固定 Content-Length 或唯一精确 chunked 的转发请求体按有界流式上传（chunked 保留分块 framing、trailer 不转发），零长度/无体仍走原路径。未实现独立总上传墙钟上限、速率/并发配额、响应解压或 HTTP/2/HTTP/3。上游连接复用已与客户端 keep-alive 解耦：仅对非 WebSocket、未命中 DNS 路由且无请求体 framing 的 HTTP/1.1 上游安全方法 GET/HEAD/OPTIONS/TRACE 使用 keep-alive，并在完整无多余字节的 HTTP/1.1 定长或 chunked 响应（HEAD 仅无正文头）后放入有界空闲池；客户端 Connection: close 或 HTTP/1.0 也可受益。POST/PUT/PATCH/DELETE、带请求体/Expect/Upgrade、close-delimited 响应及不符合条件者仍每请求新连接并关闭且不重试，未实现广谱池或跨协议复用。客户端侧顺序 keep-alive 支持本地成功 GET、上述单一定长 Content-Length 的转发 GET、恰有一个 Transfer-Encoding: chunked 且完整响应头可跨首读聚合的转发 GET，以及完整 HTTP/1.1 头（同样支持跨首读聚合）、无 Content-Length 且无 Transfer-Encoding 的 close-delimited 转发 GET（重新分帧为 chunked）；HTTP/1.0 等不符合条件的转发响应仍关闭，跨首读聚合超限/提前 EOF/畸形在写客户端前按 502/Failed 关闭且不整体缓存正文，且不支持流水线。升级后的 WebSocket 连接可双向持续通信，但握手仍限定 HTTP/1.1 `Upgrade`，不支持 HTTP/2 Extended CONNECT。`Transfer-Encoding` 仅支持 `chunked`，其他传输编码会被明确拒绝。头改写仅支持 `rewrite_host` 的静态键值，不含模板、脚本或动态变量。详见[迁移说明](docs/MIGRATION.md)的[后续完整开发计划](docs/MIGRATION.md#后续完整开发计划)，其中列出所有未迁移项的优先级、验收标准、设计门与当前不实施项。

## 界面

应用采用深色三栏工作台：左侧导航，顶部显示运行状态和启动/停止按钮，右侧是可滚动的页面内容。

- **总览**：运行状态、监听地址、已启用规则数、请求计数、最近 5 条流量和核心能力说明。
- **代理规则**：查看每条规则的 host/path、动作详情和启用状态，点击开关即时生效；存在全主机拦截、不安全上游、敏感请求头、凭据风险或规则遮蔽时显示只读审计面板与对应规则 ID；顶部“规则模板库”展示本地静态模板预览，可将缺失模板添加为默认停用的规则（语义已存在则显示“已存在”且不重复添加）。
- **流量日志**：按时间倒序展示方法、主机、路径、动作、状态码、耗时和流量，可清空列表或打开日志目录。
- **证书中心**：根证书状态与指纹、证书/私钥路径、安装/重新生成/打开目录，以及“可能被解密的 HTTPS 主机模式”列表。
- **系统与设置**：系统代理状态与设置/恢复按钮，监听端口步进器，HTTPS 解密、上游证书校验、自动系统代理开关，绕过列表。
- **开发工具**：Git、npm、pip 的本地代理应用/恢复按钮，npm / pip 包源预设切换按钮，工具级状态、受管配置路径与外部修改冲突提示。
- **网络诊断**：GitHub 连通性一键分层探测，展示系统 DNS、DoH、TCP 候选 IP 延迟、TLS 与 HTTP 的状态、耗时和详情。
- **关于与迁移**：项目来源、实现范围、未迁移项、许可证与仓库链接。

## 架构

```text
┌──────────────────────────────┐
│  ds-gpui  (GPUI 0.3.0)       │  原生窗口、八个页面、定时刷新统计
│  app.rs / theme.rs / main.rs │  启停、规则热更新、证书/系统代理/工具链/诊断操作
└──────────────┬───────────────┘
               │ 直接调用（同一进程）
┌──────────────▼───────────────┐
│  ds-core  (无 UI 依赖)       │
│                              │
│  config  ── JSON5 + 校验     │
│  rules   ── HostMatcher/Regex│
│  proxy   ── Tokio + rustls   │
│  ca      ── rcgen 根/叶证书  │
│  stats   ── 内存环形缓冲+JSONL│
│  system_proxy ── Windows 注册表│
│  toolchain ── Git/npm/pip 用户配置│
│  diagnostics ─ GitHub 分层只读探测│
└──────────────┬───────────────┘
               │ 127.0.0.1:31181
        本地应用 / 浏览器 / Git
```

一次 HTTPS 请求的路径：

1. 客户端向 `127.0.0.1:31181` 发送 `CONNECT host:443`。
2. 代理在规则表中查找 `host`。没有启用的非 `pass` 规则时，直接建立到上游的 TCP 隧道。
3. 命中规则且 `server.intercept = true` 时，代理用本地 CA 为 `host` 签发叶证书并完成客户端 TLS 握手。
4. 读取解密后的 HTTP 请求，匹配 `host` 与 `path?query`，执行重定向/阻断/Mock，或按 `rewrite_host`/原主机转发。
5. 向上游发起 HTTP 或 TLS 连接；默认以 `Connection: close` 转发，仅符合条件的 HTTP/1.1 上游无请求体安全方法（GET/HEAD/OPTIONS/TRACE）使用 `Connection: keep-alive`，并将完整无多余字节的定长或干净 chunked 响应（HEAD 仅无正文头）放入有界上游 keep-alive 空闲池供后续同 key 请求复用，客户端是否允许 keep-alive 不影响该上游池资格；POST/PUT/PATCH/DELETE、带请求体或非安全方法仍使用 close，并将结果写入统计与日志。

核心不依赖 GPUI，可独立进行单元测试；桌面层只负责状态编排与渲染。

## 下载已发布版本

最新版本：[**DevSidecar GPUI v0.6.0 · Windows x64（规则生态 / 恢复保护 / 开机自启 / 应用图标）**](https://github.com/SilkKirk/dev-sidecar-gpui/releases/tag/v0.6.0)。

直接下载：[`dev-sidecar-gpui-windows-x64.exe`](https://github.com/SilkKirk/dev-sidecar-gpui/releases/download/v0.6.0/dev-sidecar-gpui-windows-x64.exe)（**18,183,168 字节**，无需安装 Rust 或 Node.js，也无需 GitHub 登录）。

`v0.6.0` 累积发布 `v0.4.0` 后的功能：chunked 与 close-delimited 转发响应的客户端 keep-alive 复用、有界上游 keep-alive 空闲池（定长与干净 chunked 响应）；9 个本地静态规则模板；本地 JSON5 规则安全导入（仅映射静态 redirect/proxy，预览确认后写入）；规则重叠/可达性只读分析增强（不可达/部分重叠/需人工审查）；仅用户确认的交互式修复（停用被遮蔽规则、复制建议）；退出/停止恢复保护（恢复失败阻塞提示、重试/取消/强制退出）；Windows 用户级开机自启；应用图标与版本元数据（窗口标题/关于页显示版本、PE 资源嵌入与校验）。同时保留 `v0.4.0` 的 WebSocket 升级穿透、npm/pip 包源预设与持久化、规则安全审计、静态响应头、本地/定长转发客户端 keep-alive、地区优先 DoH 诊断、开发工具代理配置、chunked/`Expect`、`rewrite_host` 头编辑与按需 HTTPS MITM。旧版本继续保留用于追溯，Windows 用户请下载 `v0.6.0`。

`v0.6.0` SHA-256：`9d33b5875af97ae314dfaf037e9dea0ba21fdee319a17922743ed074ffd32758`。

> 仓库为公开仓库，Release 附件可直接下载。可执行文件未做代码签名，Windows SmartScreen 可能提示未知发布者；请核对下文 SHA-256。

## 获取构建产物

本仓库的构建只发生在 GitHub Actions，本地目录不要求存在 `cargo`、`rustc` 或 `rustup`。

1. 打开 [Actions · CI](https://github.com/SilkKirk/dev-sidecar-gpui/actions/workflows/ci.yml)。
2. 选择最近一次 `main` 分支的成功运行。
3. 在 Artifacts 中下载 `dev-sidecar-gpui-windows-x64`，解压得到 `dev-sidecar-gpui.exe`。
4. 运行可执行文件。首次启动会在 `%USERPROFILE%\.dev-sidecar\` 生成 `config.json5` 与 `ca/`。

也可以点击 Actions 页面的 **Run workflow** 手动触发构建。仓库根目录的 `Cargo.lock` 来自成功构建上传的 `cargo-lock` 产物，已回写到源码仓库，后续 CI 使用它进行可复现的依赖解析。

### 第一次使用

1. 打开 **证书中心**，点击 **安装到当前用户**，在 Windows 弹出的证书向导中确认，然后重启浏览器。
2. 回到 **总览** 点击 **启动代理**。默认 `system_proxy.auto_enable = true`，启动成功后会尝试把当前用户系统代理设为 `127.0.0.1:31181`。
3. 如需让 Git、npm 或 pip 经本地代理访问网络，打开 **开发工具** 页，在代理运行中按需点击 **应用本地代理**；停止或退出时尝试恢复。需要切换 npm / pip 下载源时，在同一页显式点击包源预设。详见[开发工具代理与包源配置](#开发工具代理与包源配置)。
4. 访问 GitHub Release 下载地址，命中规则的请求会在 **流量日志** 中显示为“重定向镜像”；其他 HTTPS 主机只显示为 `CONNECT 隧道`。
5. 不用时点击 **停止代理**；应用也会在退出时尝试恢复系统代理和已应用的工具配置。若异常退出导致无法上网，请在 Windows 设置中关闭手动代理，或重新打开应用点击 **恢复直连** 并检查 **开发工具** 页。

> 默认镜像前缀是公共第三方服务 `https://ghfast.top/`，仅作为开箱即用的示例，可用性、速度和隐私策略不由本项目保证。你可以在配置中替换成自己的镜像或关闭对应规则。涉及登录凭据的请求不建议走第三方镜像。

## 配置

配置文件：`%USERPROFILE%\.dev-sidecar\config.json5`（可用环境变量 `DEVSIDECAR_HOME` 覆盖数据目录）。首次启动从内置默认配置生成；之后界面修改会写回该文件，也可以手工编辑后重启应用。

最小结构：

```json5
{
  version: 1,
  server: {
    host: "127.0.0.1",
    port: 31181,
    intercept: true,
    verify_upstream_tls: true,
    default_timeout_ms: 20000,
  },
  system_proxy: {
    auto_enable: true,
    bypass: ["localhost", "127.*", "<local>"],
  },
  rules: [
    {
      id: "github-release-mirror",
      name: "GitHub Release 下载镜像",
      enabled: true,
      host: "github.com",
      path: "^/[^/]+/[^/]+/releases/download/.+",
      action: {
        type: "redirect",
        to: "https://ghfast.top/https://github.com",
        status: 302,
      },
    },
  ],
}
```

规则动作：

| `action.type` | 字段 | 行为 |
|---|---|---|
| `redirect` | `to`、`status`（默认 302） | 返回 3xx，`Location = to + 原 path?query`。`to` 是 URL 前缀，不是完整目标 URL。 |
| `rewrite_host` | `host`、可选 `port`、`sni`、`insecure`（默认 false）、`request_headers`、`response_headers` | 把上游连接改到另一个主机/端口；可选覆盖出站 TLS SNI、跳过证书校验，并静态设置或删除请求/响应头（值为 `null` 表示删除）。 |
| `block` | `status`（默认 403）、可选 `body` | 本地拒绝请求。 |
| `mock` | `status`（默认 200）、`content_type`、`body` | 不访问上游，直接返回合成响应。 |
| `pass` | 无 | 显式直连转发；因为它是首个命中规则，会覆盖后面的规则。 |

`host` 支持：精确主机名、`*` / `?` 通配、以 `^` 开头或包含正则元字符的正则。`path` 是对 `path?query` 匹配的 Rust 正则。完整说明和默认规则清单见[配置参考](docs/CONFIGURATION.md)。

### 开发工具代理配置

启动代理后，在**开发工具**页可分别把 Git（`http.proxy`、`https.proxy`）、npm（`proxy`、`https-proxy`）或 pip（`[global] proxy`）的默认用户级配置指向 `http://127.0.0.1:<端口>`。同一页还可为 npm 显式选择官方 registry 或 npmmirror 镜像，为 pip 选择官方 PyPI 或清华镜像；包源只接受 HTTPS，不需要本地代理已启动，也不写环境变量。代理和包源共用 `toolchain/` 中的第一份原文快照，可任意顺序更新。停止代理或退出应用只清除本应用写入且未被外部修改的本地代理键，显式应用的包源会继续保留；点击“恢复应用前配置”才把整个文件还原到第一次操作前。如果应用后手工改过受管文件，自动清理和手动恢复都会拒绝覆盖并提示检查。该功能不会关闭 `sslVerify` / `strict-ssl`，不会自动安装根证书；第三方镜像的可用性与隐私策略需自行评估。路径、冲突处理和限制见[配置参考](docs/CONFIGURATION.md#开发工具代理与包源配置)。

### GitHub 连通性诊断

打开**网络诊断**页并点击“开始 GitHub 诊断”，应用会在后台线程依次检查固定目标 `github.com:443`：系统 DNS 解析、DoH A 记录（地区优先：阿里云 `dns.alidns.com` → DNSPod `doh.pub` → 360 `doh.360.cn`，随后国际回退 `dns.google` → `cloudflare-dns.com`，任一成功即停止）、候选 IP 的 TCP 连接延迟（去重并优先 IPv4，最多 4 个）、最快可达地址的 TLS 握手（校验证书）以及 `HEAD /` 的 HTTP 响应。结果只保存在本次运行内存中，不写入 `traffic.jsonl`、不携带本地规则/Cookie/查询串，也不会自动修改 DNS、系统代理、规则或上游路由。完整边界见[配置参考](docs/CONFIGURATION.md#网络诊断只读)。

### 自动 DNS 优选与用户态上游路由

“网络诊断”页下方的“DNS 优选与用户态路由”默认关闭。点击“测速”会按固定白名单（`github.com`、`api.github.com`、`github.githubassets.com`、`avatars.githubusercontent.com`、`raw.githubusercontent.com`、`objects.githubusercontent.com`、`codeload.github.com`）分别解析系统 DNS 与 DoH 候选，并对最多 4 个去重、IPv4 优先的候选逐个做 TCP、可信 TLS 与带原目标 Host 的最小 HTTP/1.1 `HEAD /` 响应校验；只有 TLS 校验通过且在超时内收到 2xx–5xx 最终响应的候选才可用。测速缓存只在本次进程内存保留 30 分钟，不写入 `traffic.jsonl`。

打开“启用 DNS 路由”后点击“应用最快 IP”，只有同时通过 TLS 与 HTTP 响应校验且未过期的目标才会进入内存路由表。代理连接原始白名单目标时改用该 IP，但仍发送原 Host/SNI 并按原主机名校验证书；被 `rewrite_host` 改写后的目标不受影响。连接失败、超时或上游 TLS/证书失败会淘汰该 IP 并透明回退一次系统 DNS；“恢复系统 DNS”只清空内存路由，不修改 Windows DNS。默认不会在启动或后台自动探测；只有显式打开“自动刷新”且代理运行时才按配置间隔刷新缓存和已应用路由。完整边界见[安全说明](docs/SECURITY.md#dns-优选与用户态上游路由dns_routing)。

## 本地源码与 GitHub 构建

本工作区的约束是**本地不安装任何 Rust 工具**，只保留源代码：

```text
E:\github\dev-sidecar-gpui
├─ .github/workflows/ci.yml
├─ AGENTS.md                   # 开发规范（贡献者与编码代理必读）
├─ Cargo.toml                 # workspace
├─ crates/ds-core              # 可独立测试的 Rust 核心
├─ crates/ds-gpui              # GPUI 桌面应用
├─ docs/                       # 迁移、配置、安全说明
└─ README.md
```

参与开发或让编码代理修改本仓库前，请先阅读 [AGENTS.md](AGENTS.md)：其中规定了本地无 Rust 工具链的源码工作流、CI 门禁、分层边界、代理/证书安全不变量、测试与发布要求。

CI 在 `windows-latest` 上执行：

1. `cargo fmt --all`（没有本地 Rust 时由 runner 作为格式化权威）；
2. `cargo clippy --workspace --all-targets -- -D warnings`；
3. `cargo test --workspace`；
4. `cargo build --release -p ds-gpui`；
5. 上传 `dev-sidecar-gpui-windows-x64` 与 `cargo-lock` 产物。

GPUI 依赖通过 crates.io 的 `gpui = "0.3.0"` 与 `gpui_platform = "0.3.0"` 引入，跟随 [zed-industries/gpui](https://github.com/zed-industries/gpui) 的最新稳定版本；GPUI 仍处于 1.0 之前，升级时可能遇到 API 变化。

## 安全

- 根证书私钥只写入本机 `ca/root-ca.key`，不会上传，也不会发送到网络。
- 只有命中启用规则的主机才会进入 MITM；未命中主机保持 TLS 隧道。`pass` 规则不触发解密。
- 根证书是本地自签的，安装到系统信任存储意味着本机上的这个私钥可以解密对应流量；请保护数据目录，不再使用时从系统证书管理器删除 `DevSidecar Rust Local Root CA`。
- `toolchain/` 中的应用前配置快照可能含有原有代理地址的凭据，应与 `ca/root-ca.key` 一样视为本机私密数据，不要分享数据目录。
- “网络诊断”只在手动点击后直接访问固定目标 `github.com:443` 和固定 DoH 服务（`dns.alidns.com`、`doh.pub`、`doh.360.cn`、`dns.google`、`cloudflare-dns.com`），TLS 证书使用内置可信根校验；不修改 DNS/代理设置、不扫描任意主机、不写日志或持久化结果。实际使用的 DoH 服务会看到本机对固定域名 `github.com` 的解析请求，请自行判断是否点击。
- 日志不包含查询串、请求头和请求体，但会记录主机与路径；在共享日志前仍应自行检查。
- 第三方镜像会看到被重定向的 URL 和流量内容。不要在公共镜像上传输凭据或私密数据。

更多见[安全说明](docs/SECURITY.md)。

## 测试

核心测试覆盖：

- 默认配置可解析并通过校验；非法端口、重复规则 ID 被拒绝；
- 本地动作静态响应头：Mock 旧配置缺 `headers` 默认空映射且详情不变；合法 CORS/Cache-Control 头在真实本地响应中各发送一次并保留 Content-Type/Content-Length/Connection 帧边界；拒绝 Content-Type 及帧/逐跳/编码/升级受保护头、非法头名/值注入与大小写重复。Redirect/Block 同样覆盖旧配置缺省、详情计数、静态头回环发送、由 `redirect.to` 生成唯一 Location、固定 Content-Type 与准确正文长度，并拒绝 Location/Content-Type/帧头及非法重复字段。
- 主机通配/正则、路径匹配、规则顺序、停用规则；
- 规则审计：默认规则零误报；通配全主机与常见全匹配正则仅对启用的非 `pass` 动作报警；`pass`/停用/限定子域不误报；`rewrite_host.insecure` 报警；静态 `Authorization`/`Cookie`/`X-API-Key`/`X-Auth-Token` 非空设置仅按头名报警且消息不泄露任何值，删除头与非敏感头不误报；`redirect.to` 内嵌用户名/密码触发凭据风险且消息不含凭据，普通查询参数不误报；仅更晚且同 host、同路径范围的启用重复规则被标为遮蔽，停用前项、不同路径或仅近似正则不误报，运行时仍由首条规则命中。重叠/可达性分析：精确/通配 host 与路径前缀/子串的包含被证明为不可达或部分重叠，宿主正则无法证明但路径可证明重叠时标记需人工审查，复杂正则路径与不相交集合不提示；含规模上限测试。交互式修复：只从只读提示生成计划，仅 `Shadowed` 可规划“停用”，应用/撤销是纯内存变更且幂等，缺失/已停用规则不产生修改，复制建议不改配置。
- 退出/停止恢复保护：跟踪本应用拥有的系统代理与已应用工具链代理状态；停止/退出前尝试恢复，恢复失败或仍有归属时显示阻塞式可操作面板（失败原因、重试恢复、手工恢复指引、明确强制退出），不静默退出或假成功；窗口关闭被拦截直到用户决策。状态机纯逻辑测试（无需恢复/成功/失败/重试/取消/强制退出/幂等），恢复结果可注入 fake，不触碰真实注册表或工具链配置。
- 开机自启：仅在 Windows 当前用户 `HKCU\...\Run` 写 `DevSidecarGPUI` 值（无管理员/UAC/服务），默认关闭；设置页开关显式触发、成功/失败提示；保存前校验可执行路径与参数，删除只删本应用值，检测指向其他路径的同名旧项并提示而不静默覆盖；注册表经可注入后端，测试用内存 fake，不触碰真实注册表。
- 应用图标与版本元数据：Windows release 构建通过 `crates/ds-gpui/build.rs` + `winresource` 嵌入 ICO 图标（用户提供的插画裁剪为 360×360 源图，圆角蒙版导出 16–256 多尺寸）与 VERSIONINFO（FileVersion/ProductVersion 取工作区版本 `0.4.0`，FileDescription/ProductName 为 `DevSidecar GPUI`，OriginalFilename 为 `dev-sidecar-gpui.exe`）；窗口标题与“关于与迁移”页显示版本。CI 在 release 构建后读取 `FileVersionInfo` 校验版本与描述字段，并解析 PE 资源目录确认 `RT_ICON`、`RT_GROUP_ICON`、`RT_VERSION` 存在。图标/版本资源是构建期静态资产，不联网、不改运行时权限。
- 规则模板库：9 个内置静态模板 key/id 唯一、默认停用，可逐一单独编译并在启用状态下通过规则审计零发现；语义匹配按 host/path/action 识别已有规则（忽略 id、名称、描述与启用状态），同 ID 不同规则不误判；实例化对已占用 ID 生成 `-2`、`-3` 唯一后缀并保持停用与动作不变。
- 本地 JSON5 规则安全导入：合法 `server.intercepts` 中的静态 `redirect`/`proxy` 转为默认停用规则（`redirect` 缺 scheme 时补 `https://` 并解析校验，拒绝内嵌凭据；`proxy` 仅允许静态主机+可选端口，拒绝路径/查询/片段/凭据）；脚本、`tampermonkeyScript`、`sni`、`unVerifySsl`/`rejectUnauthorized`、头/内容替换、`exclusions` 等未知字段与动态 `${...}`/空白/换行一律拒绝且原因不回显值；畸形 JSON5、超过 512 KiB 或超过 256 条规则终止导入、零写入；生成的规则 ID 与既有规则去重（`-2`/`-3`…），非规则段逐项标记为已跳过；6 项单元测试用哨兵值确认拒绝原因不泄露脚本 URL/凭据。
- CA 生成、持久化重载、指纹稳定性、叶证书缓存与重置；
- 统计计数与 JSONL 落盘；
- 通过真实本地监听端口验证 HTTP 重定向、Mock、上游主机改写和流量记录；
- 系统代理在非 Windows 平台返回可操作错误。
- 开发工具配置：npm/pip 保留其他键与换行并精确恢复、缺失 pip 文件创建后删除、重复应用更新端口、外部修改冲突不覆盖、非法代理地址拒绝、损坏快照报告、Git 临时配置往返；所有测试使用临时路径，不读写真实用户工具配置。
- 网络诊断：DoH JSON 正常/错误/空答案解析、解析器地区优先/国际回退顺序、候选 IP 去重与 IPv4 优先、TCP 成功探测和最快候选汇总、HTTP `Content-Length` 与 chunked 读取及截断检测、HEAD 仅读响应头、报告可达性判定；测试使用内存流和本地回环监听，不访问外部网络。
- chunked 请求体：碎片化分块与扩展/trailers 解码、超限/非法长度/缺 CRLF/提前 EOF 拒绝、TE+Content-Length 冲突与未知编码拒绝、`Expect: 100-continue` 中间响应；通过真实本地 HTTP 上游验证正文解码、`Content-Length: 9` 重写、移除 `Transfer-Encoding`/`Expect` 与转发统计。
- `rewrite_host` 头改写：旧配置默认空编辑与显示详情、请求/响应头设置与删除、受保护帧/逐跳头拒绝、非法头名/头值注入/大小写重复拒绝；真实本地上游验证客户端请求头在到达上游前被覆盖/新增/删除，响应头对客户端生效且正文与 `Content-Length` 保持完整。
- npm / pip 包源与代理独立清理：仓库未跟踪文件应用包源、与代理任意先后组合且恢复首次原文、重复切换仅保留一个目标键、旧 v1 代理快照兼容迁移、非法/HTTP/内嵌凭据/查询串/换行 URL 拒绝、Git 不支持包源；停止/退出调用的 `clear_proxy` 在无包源时还原原文，在组合状态只移除本地代理键并保留显式包源与原文快照，后续全量恢复仍还原首次原文，外部修改时拒绝清理，仅包源状态重复清理无操作；所有测试只写临时配置。
- 当前包源只读观察：已有 npm `.npmrc` registry（带引号/空格）与 pip `[global]` 的 `index-url`/`index_url` 可在未应用状态读取，观察过程不改文件；内嵌用户名/密码、查询串、片段被替换为脱敏提示，非 HTTP(S) 或无法解析的环境变量占位值不展示，Git 不展示；应用/切换/清除代理/全量恢复后 observed_source 同步反映实际值，并保留原文中的自定义源。
- WebSocket 升级：仅识别无请求体帧的标准 GET 握手（Connection token、唯一 Upgrade: websocket）；真实本地 HTTP 上游完成 101 握手与双向帧回显，验证初始缓冲字节不丢失、后续双向数据、受控 `Connection: Upgrade`/`Upgrade: websocket`、Sec-WebSocket-* 保留、统计 status=101；非 101（403）按普通响应返回且不进入隧道。
- 本地响应 keep-alive：仅 HTTP/1.1 无请求体/Upgrade 且未要求关闭的顺序 GET 符合复用条件；真实本地客户端在同一 TCP 连接上先收到 Mock 200，再发送 Redirect 请求收到 302，两条记录分别计数；HTTP/1.0、非 GET、Content-Length/Transfer-Encoding/Expect/Upgrade、Connection/Proxy-Connection close 与已缓冲额外字节均拒绝复用。
- 定长转发响应 keep-alive：单一定长 Content-Length 的解析接受 204/304 等无正文状态并拒绝重复长度、Transfer-Encoding、非法数字、缺少长度与 1xx；回环上游返回 `Connection: close` + Content-Length 时客户端收到改写后的 `Connection: keep-alive`、保留用户响应头编辑，同一客户端连接随后再请求本地 Mock 成功，上游请求在该符合条件的 GET 上为 `Connection: keep-alive`，两条流量分别计数。
- chunked 转发响应 keep-alive：判定要求 HTTP/1.1、状态 200–599（204/205/304 除外）、无 Content-Length、恰有一个值为 `chunked` 的 Transfer-Encoding，拒绝重复/组合/未知 TE、CL+TE、HTTP/1.0、1xx 与不完整响应头；单元测试以不同分片边界验证原样流式分块继电器（含扩展、trailer、零长度终止块）以及非法十六进制/溢出长度、缺 CRLF、提前 EOF、超长长度行与超长 trailer（单行 8 KiB / 总量 64 KiB），失败时返回已写字节数与不回显分块内容的错误；回环上游分两次发送 `Connection: close` 的 chunked 响应时，客户端收到经响应头编辑后的唯一 `Connection: keep-alive`、保留 `Transfer-Encoding: chunked` 及原始分块帧/扩展/trailer，上游请求在该符合条件的 GET 上为 `Connection: keep-alive`，同一客户端连接随后再请求本地 Mock 成功并产生两条独立统计。
- close-delimited 转发响应重分帧 keep-alive：判定要求 HTTP/1.1、状态 200–599（204/205/304 除外）、无 Content-Length 与 Transfer-Encoding，拒绝 HTTP/1.0、任何 TE（含 identity/chunked）、CL、204/205/304、101 与不完整响应头；单元测试覆盖空/文本/二进制正文在多种分片边界下的流式分帧，解码后正文与终止块一致，并验证上游读错或客户端写错时不写终止块且返回已写字节数；回环上游返回带 `Trailer` 与 `Connection: close` 的无长度响应时，客户端收到用户响应头编辑后的唯一 `Connection: keep-alive`、唯一 `Transfer-Encoding: chunked`、无 `Trailer`，重分帧正文解码一致，上游请求在该符合条件的 GET 上为 `Connection: keep-alive`，同一客户端连接随后再请求本地 Mock 成功并产生两条独立统计。

- 上游 keep-alive 连接池：响应可复用判定要求 HTTP/1.1、状态 200–599，Connection/Proxy-Connection 头只含 keep-alive 或缺失，拒绝 HTTP/1.0、close/Upgrade/未知 token、1xx 与不完整头；池单测验证按目的地/TLS 参数隔离 key、30 秒过期、每键 4 条与总计 16 条上限；回环上游在同一 TCP 连接上顺序收到两个符合条件的 GET 并返回无 Connection: close 的定长响应，客户端收到两个正文分别正确的响应，三个既有客户端复用测试中的上游请求均为 Connection: keep-alive；另验证池中陈旧已关闭连接被丢弃并仅重试一次新连接成功，总失败计数为 0。随后扩展覆盖 chunked 上游响应：终止块后多余字节使继电器 clean=false 且不转发多余字节，回环上游在同一 TCP 连接顺序服务两个 chunked GET（第二个带 Connection: close）并验证原始分块帧/扩展/trailer 透传与池化复用。

CI 日志是测试结果的权威来源。

### 构建验证记录

- **2026-12-23 · chunked 请求体有界流式转发（路线图阶段 4.3 完成增量，未发布）**：实现源码提交 `7969668f8751e0b25a14198fa192fd362b501cca`（格式化提交 `c6cce44f592a55d5f3c88b014ccb15603a94e9f9`）的 GitHub Actions run [`51232836490`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51232836490) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **142 passed / 0 failed**，本轮新增 2 项；其他目标 0 项）、release 构建、PE 子系统与图标/版本资源校验、产物上传。开发期间 run `51231901039` 因 `ClientChunkedUploadReader::new` 返回类型缺少显式生命周期失败，run `51232448110` 因 `build_upstream_request_head` 增加到 8 个参数触发 `too_many_arguments`，修复后通过。该轮 `formatted-source`（Artifact ID `17621431544`，归档 692,703 字节，SHA-256 `7800989ba310b8b9de2e2b6a0de3afa25e408ef46bf7f6d7fc35307363bdf9ed`）与本地相比仅 `proxy.rs` 的 rustfmt 排版不同，已回写为格式化提交并保留 CRLF；`cargo-lock`（Artifact ID `17619539238`，归档 42,559 字节，SHA-256 `d3a94ebc615e4b0b0491237d95a80507bb480a2a79bdd62f309e99b71b3967b4`）解压后的 `Cargo.lock`（183,405 字节，SHA-256 `0f1f1dec3f086991c6049deb45cdb53c73f51d3e398e5a248364a55883649cbf`）规范化换行后与仓库一致，无需锁文件变更；`dev-sidecar-gpui-windows-x64` 产物（Artifact ID `17620507541`，归档 7,351,781 字节）由同轮 release 构建及 PE/资源门禁产出。新增测试覆盖：计划函数接受唯一精确 chunked（仍拒绝 CL+TE 等冲突/非法 framing）；真实回环证明客户端只发首块时上游已收到首块大小行（含扩展）与数据（整块缓冲会超时），随后转发第二块、剥离 `X-Trailer` 字段并写空 trailer 终止块，上游头为重建的 `Transfer-Encoding: chunked`、`Connection: close`、用户头编辑、无 CL/Trailer；另一回环在 `max_request_body_bytes = 10` 时首块 5 字节已转发、第二个 6 字节块在声明前被拒，客户端收 400、上游只收到 `5\r\nhello\r\n` 且无终止块，统计 Failed=1/Forwarded=0。未在本机运行 exe 或对真实公网/大型上传实测；未新增 trailer 超限/畸形 chunk 的流式专项回环测试，实际网络兼容性与大文件行为由用户实机验证。
- **2026-12-22 · 可选固定长度请求体流式转发（路线图阶段 4.3 首增量，未发布）**：实现源码提交 `2375b204e11aa917aef4edc37eef0a96e352f39f`（格式化提交 `592e8ce7038cdecfead26f65bea63707d118381c`）的 GitHub Actions run [`51025559524`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51025559524) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **140 passed / 0 failed**，本轮新增 4 项；其他目标 0 项）、release 构建、PE 子系统与图标/版本资源校验、产物上传。开发期间 run `51024489978` 因缺少 `request_expects_continue` helper 编译失败，run `51024972745` 因流式 sender 的 `too_many_arguments` 被 Clippy 拒绝，分别修复后通过。该轮 `formatted-source`（Artifact ID `17532796819`，归档 690,086 字节，SHA-256 `ec3d6ee4b6ed0aaf55acc857c28b8ca064ab44d3491f045e3549068a6102414e`）与本地相比仅 `config.rs`/`proxy.rs` 的 rustfmt 排版不同，已回写为格式化提交并保留 CRLF；`cargo-lock`（Artifact ID `17533600990`，归档 42,559 字节，SHA-256 `6e003fb454a3cbb7467d32fca6a65ae8a34d7d63acf9399d147b45744b094cfc`）解压后的 `Cargo.lock`（183,405 字节，SHA-256 `0f1f1dec3f086991c6049deb45cdb53c73f51d3e398e5a248364a55883649cbf`）规范化换行后与仓库一致，无需锁文件变更；`dev-sidecar-gpui-windows-x64` 产物（Artifact ID `17533038257`，归档 7,341,556 字节）由同轮 release 构建及 PE/资源门禁产出。测试覆盖：`stream_request_body` 默认关闭且旧配置兼容；计划函数对正数 CL/上限边界接受，对零长度、缺失、chunked、chunked+CL、非法 CL 的处理，以及 identity 兼容；回环证明客户端只发前半 `hello` 时上游已收到该前半（缓冲实现会超时），随后收到完整 `helloworld`，上游头含重建的 `Content-Length: 10`、`Connection: close` 与 `request_headers` 用户编辑、无 TE；`Expect: 100-continue` 下客户端先收到本地 100 后再上传，上游收到完整正文且无 Expect。本增量只完成固定长度首版；chunked（含 trailer）流式化、总上传时间上限/更细速率与并发治理仍留待独立设计评审，因此阶段 4.3 仅标部分完成。未在本机运行 exe 或对真实公网/大型上传实测；实际网络兼容性与大文件行为由用户实机验证。
- **2026-12-22 · 上游连接池资格解耦（路线图阶段 4.2，未发布）**：实现源码提交 `b0b988dda73250a014c60a679c52b259ab7111c1`（格式化提交 `8e921d082a88903e20a1e4905686b812a43d32d5`）的 GitHub Actions run [`51018930810`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51018930810) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **136 passed / 0 failed**，本轮新增 5 项；其他目标 0 项）、release 构建、PE 子系统校验与图标/版本资源校验、产物上传。该轮 `formatted-source`（Artifact ID `17530880595`，归档 687,272 字节，SHA-256 `e5f00bd0ae59471d429e19d44b2f5429fbc81c78b4a2c9d806cfb4752a0e7ca2`）与本地相比仅 `proxy.rs` 的 rustfmt 排版不同，已回写为格式化提交；`cargo-lock`（Artifact ID `17530717000`，归档 42,559 字节，SHA-256 `f1e4763e3a8241ed61e462e4b12a6300bd6434f1315c7c5ae2e58ac8b4aaaa52`）解压后的 `Cargo.lock`（183,405 字节，SHA-256 `0f1f1dec3f086991c6049deb45cdb53c73f51d3e398e5a248364a55883649cbf`）规范化换行后与仓库一致，无需锁文件变更；`dev-sidecar-gpui-windows-x64` 产物（Artifact ID `17530312956`，归档 7,320,409 字节）由同轮 release 构建与 PE/资源门禁产出。测试覆盖：HTTP/1.1 无体安全方法的池资格不受客户端 HTTP/1.0、Connection: close 影响，POST/PUT/PATCH/DELETE/未知方法、带 CL/TE/Expect/Upgrade（含零长度 CL）被拒；固定/chunked/HEAD 响应模式与非法 HEAD framing 被拒；回环验证关闭客户端后的定长复用、OPTIONS 后 chunked 复用、HEAD 后 GET 复用（不消费下一响应），POST 和带体 GET 保持上游 Connection: close；每个非复用客户端响应只含一个 Connection: close 且正确结束。未在本机运行 exe 或对真实持久连接上游实测；实际网络兼容性由用户实机验证。
- **2026-12-22 · 响应头跨首读分块复用（路线图阶段 4.1，未发布）**：实现源码提交 `b6fda0d771c70fce9fe5e64355d27d0a61a799af` 的 GitHub Actions run [`51013725671`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51013725671) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **131 passed / 0 failed**，本轮新增 6 项；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）、图标/版本资源校验与产物上传。开发首轮 run `51013206814` 因 `collected_response` 初始空 Vec 赋值未被读取的 `unused_assignments` 被 Clippy 拒绝，改为 `Option<Vec<u8>>` 后通过。该轮 `formatted-source`（Artifact ID `17526689475`，归档 684,443 字节，SHA-256 `6bebac368454d1d4b9cf98032a93ba111b419932cd96899f121d0b657f24cc76`）与本地相比仅 `proxy.rs` 的 rustfmt 排版不同，已回写为提交 `d04f5cec121d7848c799cadc7201a7fd14d25651`（保留仓库既有 CRLF 行尾，无换行噪音）；`cargo-lock`（Artifact ID `17528395946`，归档 42,559 字节，SHA-256 `3d085fd6100d77db75bc5d48e3744231686e7f41996b43dc4af3284c14e5a79c`）解压后的 `Cargo.lock`（183,405 字节，SHA-256 `0f1f1dec3f086991c6049deb45cdb53c73f51d3e398e5a248364a55883649cbf`）规范化换行后与仓库一致，无需锁文件变更；`dev-sidecar-gpui-windows-x64` 产物（Artifact ID `17528440888`，归档 7,315,532 字节）由同轮 release 构建与 PE/资源门禁产出。测试覆盖：纯单元分片读取（逐字节/小步长、多种首段切分）、响应头恰在 max_header_bytes 临界、正文前缀保留、超限/提前 EOF/畸形/超时的 502 或 504；回环定长（含 response_headers 编辑）、chunked、close-delimited 三种响应在头部跨两次发送时仍复用客户端连接并成功发送第二个本地 Mock 请求，统计 Forwarded/Mocked 各一次；聚合失败时客户端收到 502、Connection: close，记录 Failed 且无 Forwarded。未在本机运行 exe 或公网真实分片上游；实际网络兼容性由用户实机验证。
- **2026-12-22 · DNS 优选与用户态上游路由（路线图阶段 3.1–3.5，未发布）**：实现源码提交 `f0698316273a5253d65e542982520b2bb4040be7`（之后仅回写 runner 格式化为 `05d10f5298bbf818cd72d6849a03d800d2d319c9`）的 GitHub Actions run [`51006005395`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51006005395) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **125 passed / 0 failed**，本轮新增 14 项；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）、图标/版本资源校验与产物上传。开发期间首轮 run `50996400097` 的编译错误和 run `50996894463` 的 Clippy 反馈均按真实日志修复；run `51003071614` 因自动刷新时间断言的单调时钟竞态失败 1 项，改为不依赖精确纳秒后 run `51003838732` 全绿（124 passed）。本提交另加候选 TLS 成功后最小 `HEAD /` HTTP 响应校验，run `51006005395` 的 125 passed 包含该测试。该轮 `formatted-source`（Artifact ID `17524563409`，归档 682,198 字节，SHA-256 `b65276770eda40c0a3b804eb66ab22307c04330ab2a2b4e1fb4ab5c375ece84d`）与本地相比仅 `dns_routing.rs` 有 rustfmt 排版差异，已回写为提交 `05d10f5`；`cargo-lock`（Artifact ID `17524942875`，归档 42,559 字节，SHA-256 `b78da64a6ba22ae9a76481fac30b7bf8833435461620b92e1adf902e41e7645d`）解压后 `Cargo.lock`（183,405 字节，SHA-256 `0f1f1dec3f086991c6049deb45cdb53c73f51d3e398e5a248364a55883649cbf`）规范化换行后与仓库一致，无需锁文件变更；`dev-sidecar-gpui-windows-x64` 产物（Artifact ID `17524702239`，归档 7,309,660 字节）由同轮 release 构建与 PE/资源门禁产出。自动化测试覆盖：默认关闭与旧配置兼容、参数校验、白名单精确匹配、仅 TCP/TLS 或 TLS 成功但 HTTP 超时不得应用、过期报告跳过、禁用清空路由、回退淘汰只触发一次并记录事件、自动刷新仅更新既有路由、回环上游优选 IP 透传 CONNECT 以及 `rewrite_host` 改写目标不继承原白名单路由。未在本机运行该 exe 或做真实 GUI 点击/公网连通性验收；Windows 网络可达性受线路影响，测速、应用到 `github.com` 的实际效果以及自动刷新生命周期需用户下载新构建后实机确认。

- **2026-12-22 · v0.6.0**：构建源码提交 `8514f9895f210defe9677da53c8654fc639cdc21`（标签 `v0.6.0`）的 GitHub Actions run [`50995888158`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50995888158) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **111 passed / 0 failed**；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）、图标/版本资源校验（`Expected version = 0.6.0`；`FileVersion=0.6.0; ProductVersion=0.6.0; FileDescription=DevSidecar GPUI; ProductName=DevSidecar GPUI; OriginalFilename=dev-sidecar-gpui.exe`；`Resource types = 3, 14, 16, 24`）与产物上传。父提交 `d5f9e7ccfff554e4a408f203c9a99897758e1d15` 将工作区版本升至 `0.6.0`，其 run `50995023127` 全绿；该轮 `cargo-lock` 产物把 `ds-core`/`ds-gpui` 版本字段更新为 `0.6.0`，已回写为当前构建提交。Release `v0.6.0`（Release id `492419278`）附件 `dev-sidecar-gpui-windows-x64.exe`（附件 id `920241090`）来自本成功运行的 `dev-sidecar-gpui-windows-x64` 产物（Actions 归档 **7,221,976 字节**，SHA-256 `468b02f1514a359e2ca3f66cf509507a7a7babf7478cf8769e917880798422d5`），解压后原样上传并重命名为 `dev-sidecar-gpui-windows-x64.exe`：**18,183,168 字节**，`MZ=0x5A4D`、PE 签名有效、optional-header magic `0x20B`、`subsystem=2`，`FileVersion/ProductVersion=0.6.0`、`FileDescription/ProductName=DevSidecar GPUI`、`OriginalFilename=dev-sidecar-gpui.exe`，SHA-256 **`9d33b5875af97ae314dfaf037e9dea0ba21fdee319a17922743ed074ffd32758`**。GitHub Release API 报告附件状态 `uploaded`、大小与 `sha256` 摘要一致，Release 已非草稿正式发布；公开下载/实机运行由用户完成。同轮 `formatted-source`（Artifact ID `17519978738`，归档 665,932 字节，SHA-256 `70602aea54cb279954464e6be291d6eadf3ab1f769a46b99680371ed98af48eb`）与构建提交树 `de6a8e7ff5db16475b1fe02543d6c78ed81cc933` 的 18 个 `.rs` 文件逐一比较无差异；`cargo-lock`（Artifact ID `17521510248`，归档 42,559 字节，SHA-256 `5624f708e9474079293c8264eb50fe35ecb1103e9468542a281a0ef1ee397574`）解压后的 `Cargo.lock` 规范化换行后与仓库一致（183,405 字节，SHA-256 `0f1f1dec3f086991c6049deb45cdb53c73f51d3e398e5a248364a55883649cbf`）。本版自 `v0.4.0` 后累积：chunked/close-delimited 客户端 keep-alive 与有界上游空闲池、9 个静态规则模板、本地 JSON5 规则安全导入、规则重叠/可达性分析与交互式修复、退出/停止恢复保护、开机自启、应用图标（用户提供插画裁剪）与版本元数据；另含 DNS 路由设计门文档（无运行时实现）。自动化测试 111 项来自该发布提交 CI；未在本机运行 exe、安装证书或修改系统设置，真实浏览器/工具交互、窗口与图标显示、系统代理/工具链恢复、开机自启与镜像可用性由下载者验证。

- **2026-12-22 · main 应用图标与版本元数据（路线图阶段 2.3，未发布）**：源码提交 `0e3ae0352ce51f1c95f47af20af48e5f25702c9b` 的 GitHub Actions run [`50990336567`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50990336567) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **111 passed / 0 failed**；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2`，optional-header magic `0x20B`）、图标/版本资源校验（`Expected version = 0.4.0`；`FileVersion=0.4.0; ProductVersion=0.4.0; FileDescription=DevSidecar GPUI; ProductName=DevSidecar GPUI; OriginalFilename=dev-sidecar-gpui.exe`；`Resource types = 3, 14, 16, 24`，即 RT_ICON/RT_GROUP_ICON/RT_VERSION/RT_MANIFEST）与产物上传。首次实现提交 `254d8c94` 的 run `50988622433` 同样全绿；其 `cargo-lock` 产物（Artifact ID `17517174286`）回写了新增的 `winresource 0.1.34` 依赖为提交 `6944e05`（随后 run 因并发取消，最终以 `0e3ae03` 的 run 验证）。最终 run 的 `formatted-source`（Artifact ID `17517738235`，归档 665,934 字节，SHA-256 `4d4cb711f5f216144e60f6288d2d3ed61791f6047920cf846e6cf3e1017d72d7`）中 `crates/**/*.rs` 与 `assets/` 均与仓库一致（rustfmt 无差异）；`cargo-lock`（Artifact ID `17518817418`，归档 42,561 字节，SHA-256 `f3aaf76f18e4d7e10565e841f915d2e1506ac272959189745dc5711236dad659`）与仓库 `Cargo.lock` 一致；`dev-sidecar-gpui-windows-x64` 产物（Artifact ID `17518327743`，归档 7,221,719 字节，SHA-256 `3ce59d0f3a2e69df0a11a3ec43115818d5f822cc0be2d9fe0259b65540871808`）解压后的 `dev-sidecar-gpui.exe` 为 18,178,560 字节、SHA-256 `da0afa5e9cb67516add93174f73183341f5eaefa880f1d917d2865cc91783c57`，其 `FileVersion/ProductVersion` 均为 `0.4.0`、`FileDescription` 为 `DevSidecar GPUI`。图标为用户提供的插画裁剪（`assets/app-source.png` 360×360 加圆角蒙版，非上游商标），`scripts/generate_app_icon.py` 可复现导出 16–256 多尺寸 ICO；窗口标题与“关于与迁移”页显示版本。未在本机运行 exe 或查看资源管理器图标，实际窗口标题与任务栏图标显示需用户实机确认；该增量仍在 `main` 开发中，不在已发布的 `v0.4.0` 下载包内。

- **2026-12-22 · main 开机自启（路线图阶段 2.2，未发布）**：源码提交 `86e63df72d30c16cbee80ec7095066aa739a0ddb` 的 GitHub Actions run [`50978717480`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50978717480) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **111 passed / 0 failed**，本轮新增 5 项；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（Artifact ID `17514306430`）中 `autostart.rs` 与 `app.rs` 的 rustfmt 差异已回写为提交 `3652bd6bac124ece3a16cdd739a698ad1d73a346`；同轮 `cargo-lock` 产物（Artifact ID `17514306896`）解压后的 `Cargo.lock` 与仓库一致，无需锁文件变更。开发期间首轮因 `ds-core` 未导出 `autostart` 的 `registry`/`is_supported` 导致 `ds-gpui` 编译失败，按真实日志修正导出与导入后全绿。测试验证：`command_line` 引号与非法输入、`classify`/`plan` 启用/禁用/旧路径、`apply` 可逆幂等（内存 fake）。真实 Windows 注册表写入/删除与登录启动需用户实机验证；该增量仍在 `main` 开发中，不在已发布的 `v0.4.0` 下载包内。

- **2026-12-22 · main 退出/停止恢复保护（路线图阶段 2.1，未发布）**：源码提交 `6375f1e21adeb10662075678de23d789dbbafe84` 的 GitHub Actions run [`50973938081`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50973938081) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **106 passed / 0 failed**，本轮新增 6 项；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（Artifact ID `17511878117`，归档 164,054 字节）中 `exit_guard.rs` 与 `app.rs` 的 rustfmt 差异已回写为提交 `202365527274fed138dcbb2899ce32dff57a4759`；同轮 `cargo-lock` 产物（Artifact ID `17511298985`）解压后的 `Cargo.lock` 与仓库一致，无需锁文件变更。开发期间首轮因 `ds-core` 未导出 `exit_guard` 类型导致 `ds-gpui` 编译失败，按真实日志补导出后全绿。测试验证：`evaluate_recovery` 覆盖无需恢复/成功/失败/缺失结果，`apply_decision` 覆盖重试累加/取消/强制退出/空闲不退出，`blocked_message` 可操作且只透传供给的原因文本。真实 Windows 系统代理/工具链恢复与窗口关闭交互需用户实机验证；该增量仍在 `main` 开发中，不在已发布的 `v0.4.0` 下载包内。

- **2026-12-22 · main 交互式规则审计修复动作（路线图阶段 1.4，未发布）**：源码提交 `8147a8c376b3e624116d245b7d4c70865c3aff17` 的 GitHub Actions run [`50967559433`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50967559433) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **100 passed / 0 failed**，本轮新增 3 项；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（Artifact ID `17508977461`，归档 159,314 字节）中 `rule_repair.rs` 与 `app.rs` 的 rustfmt 差异已回写为提交 `68684cefc993e15db17f7e804dd3269f01ad3a43`；同轮 `cargo-lock` 产物（Artifact ID `17509143981`，归档 42,492 字节）解压后的 `Cargo.lock` 与仓库一致，无需锁文件变更。开发期间首轮因 `undo_plan` 未导入导致 `ds-gpui` 编译失败，按真实日志补导入后全绿。测试验证：只从 `Shadowed` 提示生成停用计划，应用/撤销幂等、缺失与已停用规则不产生修改，复制建议仅写剪贴板。UI 修复按钮与确认预览需用户实机确认；该增量仍在 `main` 开发中，不在已发布的 `v0.4.0` 下载包内。

- **2026-12-22 · main 规则重叠/可达性分析增强（路线图阶段 1.3，未发布）**：源码提交 `f32183dc8f5e8f020b86170921ee36f9b58d9a9d` 的 GitHub Actions run [`50963315239`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50963315239) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **97 passed / 0 failed**，本轮新增 5 项；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（Artifact ID `17507227078`，归档 156,003 字节，SHA-256 `6e83ace37508da22eccb2673bdba7e866904bcb212e0a7725838928df4794e9b`）中 `rule_audit.rs` 的 rustfmt 差异已回写为提交 `3f55b74986a0c86ae6aff5345d0876e2ecdc6671`；同轮 `cargo-lock` 产物（Artifact ID `17508056370`，归档 42,492 字节，SHA-256 `b191ce1de4c2371b156e601d5d6fadcb8d0be4dff3381df2497d7a83ee584ce3`）解压后的 `Cargo.lock` 与仓库一致，无需锁文件变更。开发期间首轮因 Clippy `assertions_on_constants` 失败，后续两轮因路径包含/重叠测试预期写错失败，均按真实日志修正测试与保守化证明逻辑后全绿。测试验证：精确/通配 host 与路径前缀/子串的包含判为不可达、部分重叠判为需人工审查，复杂正则路径与不相交集合零提示；默认 9 条规则审计零发现。分析有规模上限（500 条/10,000 对/256 字符），纯只读、无网络、无自动修复。未在本机运行 exe/GUI，新增审计分类的界面配色需用户实机确认；该增量仍在 `main` 开发中，不在已发布的 `v0.4.0` 下载包内。

- **2026-12-22 · main 本地 JSON5 规则安全导入（路线图阶段 1.2，未发布）**：源码提交 `e303bfb7238661a4130fba061e3489b5ce217912` 的 GitHub Actions run [`50954712243`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50954712243) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **92 passed / 0 failed**，本轮新增 6 项；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（Artifact ID `17503023471`，归档 150,979 字节，SHA-256 `def0fa4ec36dfa5beaa759305c3f08036ff9d4dd2ed37a664c7b915791d160e1`）中 `rule_import.rs` 与 `app.rs` 的 rustfmt 差异已回写为提交 `da804c16b286165e833f93ee7fa68a1376aaed15`；同轮 `cargo-lock` 产物（Artifact ID `17503616903`，归档 42,492 字节，SHA-256 `5be495fa1bb04b49c5ef2cb4edebca6b3c239945bf2d53cd96c36eac665d0d5b`）解压后的 `Cargo.lock` 规范化换行后与仓库一致，无需锁文件变更。开发期间两轮 test 失败均由本模块 ID 预期写错造成（真实 ID 为 `import-github-com----2`），修正测试断言后全绿；未在本机运行 exe/GUI 或点击导入面板，文件选择对话框、剪贴板导入与预览交互需用户实机确认；该增量仍在 `main` 开发中，不在已发布的 `v0.4.0` 下载包内。

- **2026-12-22 · main 本地静态规则模板库（路线图阶段 1.1，未发布）**：源码提交 `1f2f699230e715630e18d9fa542566a7bb3e1736` 的 GitHub Actions run [`50855656139`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50855656139) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **86 passed / 0 failed**，本轮新增 1 项；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（Artifact ID `17460313351`，归档 142,868 字节，SHA-256 `b1961989abb06c078f20e52b0b032748df6a09c2a28019ed6b0a92c9bafe7f31`）中 `crates` 源码经换行规范化后与仓库源码一致，其中 `rules.rs` 与 `app.rs` 的 rustfmt 差异（仅换行与排版）已回写为提交 `31f3345726ccb118df45f533c30e66b4b2c4e7c7`；同轮 `cargo-lock` 产物（Artifact ID `17461134954`，归档 42,492 字节，SHA-256 `fdb291bdc504e299fc46241cd0a8b5fac623962f694c229270b706533af0ba40`）解压后的 `Cargo.lock` 为 183,119 字节、SHA-256 `05f117117dc3b76ca2eb39c1b710fa02aba4af1dafe92703a22a003374ddd113`，规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。测试验证：`rule_templates()` 的 9 个模板逐一可编译、启用后审计零发现；实例化生成停用且带 `-2`/`-3` 唯一 ID 的规则，按语义识别已有规则且不因 ID 冲突误判。未在本机运行 exe/GUI 或点击新模板面板，实际界面排版与添加按钮交互需用户实机确认；该增量仍在 `main` 开发中，不在已发布的 `v0.4.0` 下载包内。

- **2026-12-22 · main chunked 上游响应接入有界连接池（未发布）**：源码提交 `5defbb03cfbc52f107b455eb948203b3a2524b6c` 的 GitHub Actions run [`50850349789`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50850349789) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **85 passed / 0 failed**，本轮新增 2 项；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（Artifact ID `17458869094`，归档 139,659 字节，SHA-256 `a9e923e7c74fe502d63668d32c2c4f2c17bff671f8001ef11607965718461a5f`）中 `crates` 源码经换行规范化后与仓库源码一致，其中 `proxy.rs` 的 rustfmt 差异（仅换行与排版）已回写为提交 `87252a9b12df4c08fcabadbbbf0fb43b13964c62`；同轮 `cargo-lock` 产物（Artifact ID `17460006269`，归档 42,492 字节，SHA-256 `12a64d24a814686258e69a705a8fdbf72e24cc80b7d41b4e25ca26ebcce785f9`）解压后的 `Cargo.lock` 为 183,119 字节、SHA-256 `05f117117dc3b76ca2eb39c1b710fa02aba4af1dafe92703a22a003374ddd113`，规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。测试验证：`write_chunked_response_body` 在干净终止块后返回 `clean=true`，若终止块后的同一缓冲中还有多余字节则返回 `clean=false` 且只向客户端转发到终止块；回环上游在同一 TCP 连接上顺序服务两个符合条件的 chunked 转发 GET（首个无 Connection: close，第二个 Connection: close），客户端收到唯一 `Connection: keep-alive` 与原始分块帧/扩展/trailer，两个请求均向上游发送 `Connection: keep-alive`，统计 Forwarded=2/Failed=0；池化仅在 `clean` 为真且响应 HTTP/1.1 可保持时发生，畸形/截断/超限仍按旧路径失败关闭，close-delimited 上游连接仍不放回池。未在本机运行可执行文件、浏览器或真实上游站点；功能仍在 `main` 开发中，不在已发布的 `v0.4.0` 下载包内。

- **2026-12-22 · main 上游 keep-alive 连接池（未发布）**：源码提交 `1420f9ab28b798f4acfb84a3a3a48da6c94dde07` 的 GitHub Actions run [`50846544005`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50846544005) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **83 passed / 0 failed**，本轮新增 4 项；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（Artifact ID `17457443867`，归档 139,368 字节，SHA-256 `23e6d499c02839a8b92e945abe18f2b19dd8944a827dd38a16f121c1b95949b2`）中 `crates` 源码经换行规范化后与仓库源码一致，其中 `proxy.rs` 的 rustfmt 差异（仅换行与排版）已回写为提交 `cae92c97c72c9e6bf1f3edd7a2ae8cc7f8f4e5aa`；同轮 `cargo-lock` 产物（Artifact ID `17458865121`，归档 42,492 字节，SHA-256 `970d02e18c2d2f41debdbbf61fb6537bed90b84fad4134136496dd603c0429d0`）解压后的 `Cargo.lock` 为 183,119 字节、SHA-256 `05f117117dc3b76ca2eb39c1b710fa02aba4af1dafe92703a22a003374ddd113`，规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。开发期间首轮 run `50845745609` 因 Clippy `too_many_arguments`（8/7）失败，修复后的 run `50846152031` 因重构遗漏 `websocket_upgrade` 引用编译失败；分别由提交 `aba4bd1f8fad5cc94da08e5ded85bd2e2a0336c0` 与 `1420f9ab28b798f4acfb84a3a3a48da6c94dde07` 修复并通过 CI。测试验证：HTTP/1.1 且 Connection/Proxy-Connection 仅 keep-alive 或缺席的定长响应可放回池，HTTP/1.0、close/Upgrade/未知 token、1xx 与不完整头拒绝；连接池按 scheme/host/port/SNI/insecure key 隔离，30 秒过期、每键 4 条、总计 16 条；真实回环上游在同一 TCP 连接上顺序处理两个转发 GET，客户端分别收到正确正文，池中陈旧已关闭连接被丢弃后仅重试一次新连接并成功。未在本机运行可执行文件、浏览器或真实上游站点；上游复用仅覆盖符合条件 GET 的完整无多余字节定长响应，chunked/close-delimited 与其他请求仍关闭上游连接，该功能仍在 `main` 开发中，不在已发布的 `v0.4.0` 下载包内。

- **2026-12-21 · main close-delimited 转发响应重分帧客户端 keep-alive（未发布）**：源码提交 `9e24556a4b90617f83d4199739c80584d21baec8` 的 GitHub Actions run [`50841765736`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50841765736) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **79 passed / 0 failed**，本轮新增 4 项；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（Artifact ID `17454953201`，归档 136,790 字节，SHA-256 `d82db71fc7f8c4fb6a2b2944f4ca606e8b6c38be489eff0104561b797e396c56`）中 `crates` 源码经换行规范化后与仓库源码一致，其中 `proxy.rs` 的 rustfmt 差异（仅换行与排版）已回写为提交 `b88e8527bb87d9030db39f46a67e023e48e199c6`；同轮 `cargo-lock` 产物（Artifact ID `17456350404`，归档 42,492 字节，SHA-256 `fcc66bac4becd26156da0149982ebd9e3516f81e338262fa4000d74eb605cdf2`）解压后的 `Cargo.lock` 为 183,119 字节、SHA-256 `05f117117dc3b76ca2eb39c1b710fa02aba4af1dafe92703a22a003374ddd113`，规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。测试验证：HTTP/1.1、200–599（非 204/205/304）、无 CL/TE 的 close-delimited 响应可复用，HTTP/1.0、TE（含 identity/chunked）、CL、CL+TE、204/205/304、101 与不完整头被拒绝；空/文本/二进制正文在不同分片边界下原样重新分帧并写出终止块，上游读错或客户端写错时不写终止块并记录失败；回环上游返回带 `Trailer` 与 `Connection: close` 的无长度响应时，客户端收到经响应头编辑的唯一 `Connection: keep-alive` 与 `Transfer-Encoding: chunked`、保留 `X-Origin`/补充 `X-Rewritten` 并移除 `Trailer`，重分帧正文解码为原文，同一客户端连接随后请求本地 Mock 成功，两条流量分别计入 Forwarded/Mocked，上游请求仍为 `Connection: close`。close-delimited 的干净 EOF 按协议视为正文完成，无法与网络层干净提前 FIN 区分；未在本机运行可执行文件、浏览器或真实上游站点，该功能仍在 `main` 开发中，不在已发布的 `v0.4.0` 下载包内。

- **2026-12-21 · main chunked 转发响应客户端 keep-alive（未发布）**：源码提交 `118815dac011b9b691ab9af4ce7ae63fada4064b` 的 GitHub Actions run [`50837134709`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50837134709) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **75 passed / 0 failed**，本轮新增 4 项；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（Artifact ID `17454025402`，归档 135,110 字节，SHA-256 `3d8b5eee7f7a77e1831df76e576c82ff1f8221e6e11d16ae7486771ca66cf54c`）中 `crates` 源码经换行规范化后与仓库源码一致，其中 `proxy.rs` 的 rustfmt 差异（仅换行与排版）已回写为提交 `1ce5036420598d76a0fc7d1822de0f086335ef5f`；同轮 `cargo-lock` 产物（Artifact ID `17453556418`，归档 42,492 字节，SHA-256 `e41e86de6a04a51c8b47fbb946d4208c4f63c8350b1420ac4b694266f8fa1ee6`）解压后的 `Cargo.lock` 为 183,119 字节、SHA-256 `05f117117dc3b76ca2eb39c1b710fa02aba4af1dafe92703a22a003374ddd113`，规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。测试验证：单 `Transfer-Encoding: chunked` 响应（HTTP/1.1、200–599 且非 204/205/304、无 Content-Length）可复用客户端连接，其它 TE/CL/状态/版本/不完整头拒绝；增量继电器在多种分片边界原样流式转发分块帧、扩展与 trailer，并在非法/溢出长度、缺 CRLF、提前 EOF、超长长度行（8 KiB）与超长 trailer（64 KiB）时报错且不回显分块内容；回环上游分两次发送带扩展/trailer 的 chunked 响应时，客户端收到改写后的唯一 `Connection: keep-alive` 并保留原始分块帧，随后同一连接请求本地 Mock 成功，两条流量分别计入 Forwarded/Mocked，上游请求仍为 `Connection: close`。未在本机运行可执行文件、浏览器或真实上游站点；该功能仍在 `main` 开发中，不在已发布的 `v0.4.0` 下载包内。

- **2026-12-21 · v0.4.0**：构建源码提交 `7ed40516d6221b48b503c5a05c7c60e08f8ecaba`（标签 `v0.4.0`）的 GitHub Actions run [`50832071773`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50832071773) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **71 passed / 0 failed**；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。父提交 `80fea2da9188b57b1fa446dc145bb341ee4d2ef3` 将工作区版本升至 `0.4.0`，其 run [`50831300128`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50831300128) 全绿；该轮 `cargo-lock` 归档 42,251 字节（SHA-256 `b4dc9a2c2fd25c336d63a88fff0e6c489c9c00cd78f6303fa4ab0a26d0e351d7`）仅把 `ds-core`/`ds-gpui` 版本更新为 `0.4.0`，已回写为当前构建提交。Release `v0.4.0` 附件（Release id `491421102`，附件 id `916504516`）来自最终成功运行的 `dev-sidecar-gpui-windows-x64` 产物（Actions 归档 **6,933,919 字节**，SHA-256 `2cff04b71e10654903d024a657f720f870761c84d95fc8699ba26a863793c4ec`）解压后原样上传并重命名为 `dev-sidecar-gpui-windows-x64.exe`：**17,615,872 字节**，`MZ=0x5A4D`、PE 签名有效、optional-header magic `0x20B`、`subsystem=2`，SHA-256 **`47050840672f3cde790f0490488e8f2bb45e8a3596120474309031b9952e97b1`**。GitHub Release API 报告附件状态 `uploaded`、大小与 `sha256` 摘要一致，Release 已非草稿正式发布；公开下载/实机运行由用户完成。同轮 `formatted-source`（归档 132,098 字节，SHA-256 `842edfa8242b40106012c51b70bff91215c522febf62341d476829323fd92953`）规范化换行后与仓库源码一致；`cargo-lock` 归档（42,492 字节，SHA-256 `323cc934f52747fa7dba172a8bc33656f30b4398953b3b0bfdaeb83fc1cc3155`）规范化换行后与仓库 `Cargo.lock` 一致（183,119 字节，SHA-256 `05f117117dc3b76ca2eb39c1b710fa02aba4af1dafe92703a22a003374ddd113`）。本版包含 WebSocket 101 双向隧道、npm/pip 包源预设与持久化/脱敏观察、规则安全与凭据风险审计、本地动作静态响应头、本地与定长转发客户端 keep-alive，以及保留的 DoH 地区回退、chunked/Expect、头编辑和工具链代理配置。71 项自动化测试均来自该发布提交 CI；未在本机运行打包后的 v0.4.0 exe、未安装证书或修改系统设置，真实浏览器/工具交互、网络与镜像可用性、CORS/WebSocket/keep-alive 实机行为由下载者验证。
- **2026-12-21 · main 定长转发响应客户端 keep-alive（未发布）**：源码提交 `8cf65f718748dba7b761569a0b24247f9416c106` 的 GitHub Actions run [`50828540597`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50828540597) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **71 passed / 0 failed**，本轮新增 2 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（归档 131,959 字节，SHA-256 `9a2b8f374feefab543a55439b04034e03017225b6681c9cab1e36caca29a6a60`）已回写到提交 `ee58c6d60e24b19f60027f13fdf9c5e132235b0f`；同轮 `cargo-lock` 产物（归档 SHA-256 `594a86cc01247061691443c267f4af49a6e465a24854946ec17472754987ad1e`）规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。回环上游返回 `Connection: close`、单一定长 Content-Length 的响应时，客户端收到仅一个 `Connection: keep-alive` 且保留用户响应头编辑；代理按准确长度流式复制后丢弃上游，同一客户端连接随后请求本地 Mock 成功，上游请求仍为 `Connection: close`，两条流量独立计数。纯测试覆盖重复/非法/缺失长度、TE、1xx 与 204/205/304 无正文边界。未在本机运行 exe 或真实浏览器实测，分块/跨首读响应仍关闭；功能仍在 `main` 开发中，不在已发布的 `v0.3.1` 下载包内。
- **2026-12-21 · main 规则凭据风险静态审计（未发布）**：源码提交 `266129b6982619567357c7ff7af3e788a5a39dda` 的 GitHub Actions run [`50825751857`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50825751857) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **69 passed / 0 failed**，本轮新增 2 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（归档 130,431 字节，SHA-256 `4aa13ffe83f71c1d9c954c6993b1790641a14f721260e217d95dddb450cd1645`）已回写到提交 `8b92b9f283a49d673af2aa4123a027e1b24b5c63`；同轮 `cargo-lock` 产物（归档 SHA-256 `1394da37d6ec7d61355e921d7d6d93b38c2aa3cb930519eb928fb18132b0829c`）规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。测试用哨兵值确认非空 Authorization/Cookie/X-API-Key/X-Auth-Token 静态编辑只报告头名且审计消息不含值、Bearer 前缀或 Cookie 内容，删除头/普通头不误报；Redirect URL 内嵌 userinfo 触发凭据风险且消息不含用户名/密码，普通查询参数不误报。未在本机运行新界面或对真实敏感配置做验证，审计仅启发式，仍需用户自行轮换已泄露凭据；功能仍在 `main` 开发中，不在已发布的 `v0.3.1` 下载包内。
- **2026-12-21 · main 当前包源只读展示（未发布）**：源码提交 `8a3590f1be25ce652b8c8388aaaae317de9154e4` 的 GitHub Actions run [`50823219394`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50823219394) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **67 passed / 0 failed**，本轮新增 2 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（归档 129,233 字节，SHA-256 `78d1281ecb6574de4a74e5e67399e1c00ef4aa25e86177fdf2db836577260549`）已回写到提交 `47a039ea4826979ca33c4a8c1971d2755d900a2a`；同轮 `cargo-lock` 产物（归档 SHA-256 `4b3632cd015d7ca62c701b3ef413dee077dbd848257f6e94218a8b4679fa54ec`）规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。测试验证未应用 npm/pip 自定义源可只读观察且不改文件，带引号 npm registry、pip `index_url`、HTTP 自定义源可识别；内嵌用户名/密码/查询串/片段被脱敏且不泄露原值，环境变量占位与非 HTTP(S) 不展示，Git 不展示；应用/切换/清除代理/全量恢复后观察值同步实际文件。未在本机运行 exe 或核查真实用户配置文件，界面脱敏展示需实机确认；功能仍在 `main` 开发中，不在已发布的 `v0.3.1` 下载包内。
- **2026-12-21 · main 包源持久化与代理独立清理（未发布）**：源码提交 `e89e80842da292ff7ed4a1c8371e700df414c678` 的 GitHub Actions run [`50820594519`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50820594519) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **65 passed / 0 failed**，本轮新增 3 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（归档 128,072 字节，SHA-256 `269d6a101624a36a5ca9a9861b8e270c0d2ea6955640bf587937efffa7f287f1`）规范化后与仓库源码一致，无需格式回写提交；同轮 `cargo-lock` 产物（归档 SHA-256 `3b46f2522bfb1177371529b3ce2acdcca76e76c85ba895888ccc5c71d33882f7`）规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。核心测试验证：无包源时代理清理精确还原原文并删除快照；代理+包源组合清理后只保留显式包源和原快照，状态为 Applied 且 applied_proxy 为空，手动全量恢复仍回首次原文；外部修改时清理拒绝覆盖，仅包源状态清理无操作。UI 自动停止/退出改用代理独立清理，显式包源作为持久设置保留。未在本机运行 exe 或实际停止/退出应用，生命周期行为需实机确认；功能仍在 `main` 开发中，不在已发布的 `v0.3.1` 下载包内。
- **2026-12-21 · main Redirect/Block 静态响应头迁移（未发布）**：源码提交 `9c1aac076894c8dd307ba755efe8300ec9edaa72` 的 GitHub Actions run [`50817405697`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50817405697) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **62 passed / 0 failed**，本轮新增 3 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（归档 127,039 字节，SHA-256 `b30dd33d005ec0b7cfd578dce831c6adb299accc79161738dddee9fe136102f9`）已回写到提交 `cc6fd7a4a80d6c03e427639c45d978a80a27a6ef`；同轮 `cargo-lock` 产物（归档 SHA-256 `3147fa2441f730229e8dcb491d04cd7d6971322dc18c228d0a83cadce3716051`）规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。回环验证 Redirect 带查询串仍生成唯一 `Location` 并追加 Cache-Control/X-Local，Block 追加 Retry-After/X-Local 且正文长度准确；单元测试覆盖缺省空映射旧配置、详情计数、拒绝 Content-Type/Location/帧/逐跳/编码/升级/握手头及非法名值/大小写重复。期间修复了共享校验宏导入与测试路径正则未覆盖查询串的问题，均由真实 CI 日志确认。功能仍在 `main` 开发中，不在已发布的 `v0.3.1` 下载包内，未在本机运行 exe 或浏览器。
- **2026-12-21 · main Mock 静态响应头迁移（未发布）**：源码提交 `3938aa4c052c41c8f142be696e0cd0b057b2ea93` 的 GitHub Actions run [`50814014437`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50814014437) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **59 passed / 0 failed**，本轮新增 3 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（归档 125,894 字节，SHA-256 `c15fad9f0bc655f019a7e3d7195bb650c124204d8fe2fcccebd4fc3557c9ee15`）已回写到提交 `041e0c1deedef3c56400b1a2e17ea856b6f24f11`；同轮 `cargo-lock` 产物（归档 SHA-256 `edd0e247d749c712a702fd71e326ae23fd2da7513ad28efad97c79ffaf2523c9`）规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。回环本地响应验证 CORS/Cache-Control/X-Mock 等静态头各发送一次，Content-Type、由实际正文生成的 Content-Length 与 Connection: close 帧边界保持唯一；校验测试覆盖缺省空映射旧 JSON、Content-Type/帧/逐跳/编码/升级/WebSocket 握手受保护头及非法名值、CR/LF 注入、大小写重复拒绝。功能仍在 `main` 开发中，不在已发布的 `v0.3.1` 下载包内，未在本机运行 exe 或验证真实浏览器/CORS 行为。
- **2026-12-21 · main 本地响应客户端 keep-alive 迁移（未发布）**：源码提交 `31566c141fefe1fed863f9815668a536c455d745` 的 GitHub Actions run [`50811160269`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50811160269) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **56 passed / 0 failed**，本轮新增 2 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（归档 124,740 字节，SHA-256 `4819f0258634c361f759ef6b4bfd95d4a3d45f3348db887783e47026ee6583b0`）已回写到提交 `13ceb00dd02c8935c0464a2e303be6120873bdcd`；同轮 `cargo-lock` 产物（归档 SHA-256 `c286ba23fa2200fa6186bb50886e100ffe678b8219cec1434b10947ef623e88a`）规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。回环客户端在同一 TCP 连接上先收到 Mock 200 再发送 Redirect 请求收到 302，两个 TrafficRecord 分别计数；条件测试覆盖 HTTP/1.0、非 GET、请求体帧头、Upgrade、Connection/Proxy-Connection close 与已缓冲额外字节均禁止复用。未在本机运行 exe 或真实浏览器实测；功能仍在 `main` 开发中，不在已发布的 `v0.3.1` 下载包内。
- **2026-12-21 · main 规则安全审计迁移（未发布）**：源码提交 `7727d15016ca9c9598645518b9f547be4a7626cc` 的 GitHub Actions run [`50808588826`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50808588826) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **54 passed / 0 failed**，本轮新增 4 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（归档 123,456 字节，SHA-256 `c991311ca33f7754a37985b481cc3f33498ad978a18dd9f164521d7c10451c94`）已回写到提交 `3fb3f379d6ef5e979b39ab3a5b6258f9fc108756`；同轮 `cargo-lock` 产物（归档 SHA-256 `adc4c8ef018755bf9fff61f24a671a1003da55f733d57d979cb87cf278cd14d3`）规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。单元测试确认内置默认规则零误报，全主机通配/常见全匹配正则只在启用的非 `pass` 动作上报警，`rewrite_host.insecure` 被提示，仅可证明同范围的更晚启用规则被标为遮蔽且匹配行为不变；未在本机运行新界面，仅验证 CI 编译测试。
- **2026-12-21 · main npm/pip 包源预设迁移（未发布）**：源码提交 `99f8775b1d4376391581867fb726304d23760ed0` 的 GitHub Actions run [`50806318812`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50806318812) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **50 passed / 0 failed**，本轮新增 4 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。首轮 run `50805785611` 仅因旧快照迁移结构体字段未读取被 Clippy `-D warnings` 拒绝，随后在迁移时显式校验 v1 版本修复。该成功运行生成的 `formatted-source`（归档 120,626 字节，SHA-256 `58faf12cf8c6841b7c331efc6817708ec62655c1d7d7981be2585feed749e252`）已回写到提交 `4b963812457e5309316a478c27a234895e72fc36`；同轮 `cargo-lock` 产物（归档 SHA-256 `8fb26b942097fbef47c815e30f08e0775dd94e8926f6e496fc1ba732c29ee05f`）规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。临时配置测试覆盖 npm/pip 包源与代理任意顺序共用快照、重复切换、缺失文件创建/恢复、v1 快照迁移及非法 URL 拒绝，均不访问真实用户配置或公网镜像；功能仍在 `main` 开发中，不在已发布的 `v0.3.1` 下载包内，未在本机运行新界面或实测真实 npm/pip 下载。
- **2026-12-21 · main WebSocket 升级穿透迁移（未发布）**：源码提交 `832400063cabe4a8bd2fa1a8fd711390d4eaff43` 的 GitHub Actions run [`50803322944`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50803322944) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **46 passed / 0 failed**，其中新增 WebSocket 识别/101 回显/非 101 回退测试 3 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（归档 118,224 字节，SHA-256 `f0deec28dc8f2dc6906e16b45f2b973dd23204e94b9e48ac774eec2b4732df38`）已回写到提交 `35c96d7be299252dde69680a94d24671ce782a9c`；同轮 `cargo-lock` 产物（归档 SHA-256 `949c4ea2f23b8357349877992eee18e4531de8f3a65dcc9b59ed86b4e2817b18`）规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。真实本地回环 HTTP 上游验证了升级请求头重建、101 后初始缓冲与双向帧回显、单条 101/Forwarded 统计，以及上游 403 时按普通响应关闭；功能仍在 `main` 开发中，不在已发布的 `v0.3.1` 下载包内，未在本机运行 exe 或对真实 WebSocket 站点实测。
- **2026-12-21 · v0.3.1**：构建源码提交 `1779ee328112ea1c89ce8fd9b8b09771e0b42763`（标签 `v0.3.1`）的 GitHub Actions run [`50799252499`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50799252499) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **43 passed / 0 failed**，新增 DoH 解析器顺序/固定查询测试 1 项；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。父提交 `846e67d88cf5351cb29fac200b638696543c08a8` 将工作区版本升至 `0.3.1` 并同步地区 DoH 文档，其 run [`50798408052`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50798408052) 全绿；其 `cargo-lock` 产物仅更新 `ds-core`、`ds-gpui` 版本字段并回写为当前构建提交。修复源码提交 `ec8ac678b12cd3d9c8238cbd2ef7f6885dc2b12c` 的 run `50797573132` 也全绿（43 项测试）。Release `v0.3.1` 附件由本次成功运行的 `dev-sidecar-gpui-windows-x64` 产物（Actions 归档 6,860,635 字节，SHA-256 `7f2af010252c6c4655523dbd20fc9b3668feac041ae8be9a3f7e4ef070d3bded`）解压后原样上传并重命名为 `dev-sidecar-gpui-windows-x64.exe`：**17,394,688 字节**，`MZ=0x5A4D`、PE 签名有效、optional-header magic `0x20B`、`subsystem=2`，SHA-256 **`84730dbb832d62e738cf4b75efe8dc128939c0391194a3a1fad81950c433a8f0`**。GitHub Release API 报告附件状态 `uploaded`、大小与 `sha256` 摘要一致；同轮 `formatted-source`（归档 116,702 字节，SHA-256 `e805dd85fe2c134c8a5e9ba1ea1e261b7aa0a908f53179cb09a9ec92224b0d89`）规范化换行后与仓库源码一致，`cargo-lock` 产物规范化换行后与仓库 `Cargo.lock` 一致。修复依据为 v0.3.0 用户实机截图暴露的 Google/Cloudflare DoH 不可达；开发机已直接探测阿里云 `dns.alidns.com`、`doh.pub`、`doh.360.cn` 三个 HTTPS JSON 端点均返回 HTTP 200 与有效响应，TLS 证书分别由 GlobalSign、TrustAsia、WoTrus 签发。用户随后下载并实机运行 v0.3.1 确认修复生效：界面显示 `Rust core v0.3.1`，网络诊断五层全部通过——系统 DNS 2042 ms（`57.155.223.240`）、阿里云公共 DNS DoH 205 ms（`20.205.243.166`）、TCP 2/2 可达（最快 `20.205.243.166` 74 ms；另一地址 106 ms）、TLS 123 ms、GitHub HTTP 200 65 ms，总耗时 2686 ms、整体可达。
- **2026-12-21 · v0.3.0**：构建源码提交 `cfe28e3839a723738b601e57c34104d634f7381a`（标签 `v0.3.0`）的 GitHub Actions run [`50793695119`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50793695119) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` **42 passed / 0 failed**；其他目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。父提交 `eb67715abd2b3464d647d9a1bb266d132f037fc4` 将工作区版本升至 `0.3.0`，其 run [`50793026944`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50793026944) 全绿；由此生成的 `cargo-lock` 产物仅将 `ds-core`、`ds-gpui` 的版本字段更新为 `0.3.0`，已回写为当前构建提交。Release `v0.3.0` 附件由本次成功运行的 `dev-sidecar-gpui-windows-x64` 产物（Actions 归档 6,860,696 字节，SHA-256 `da3ad2d26aaccca8b9caaee9bed12a679ad9b0add8c07c7c6d11790e6fc0af6d`）解压后原样上传并重命名为 `dev-sidecar-gpui-windows-x64.exe`：**17,394,688 字节**，`MZ=0x5A4D`、PE 签名有效、optional-header magic `0x20B`、`subsystem=2`，SHA-256 **`c9f2bfa8d13b43354f443e000cbe0fd7666b5fae3a4310a5f463d921b9b1a658`**。GitHub Release API 报告附件状态 `uploaded`、大小与 `sha256` 摘要一致；同轮 `formatted-source`（归档 116,415 字节，SHA-256 `238886f23175bc96e1a17d98ab56b64b88bb3bffa203698d9a5f5b22ed5013b8`）规范化换行后与仓库源码一致，`cargo-lock` 产物规范化换行后与仓库 `Cargo.lock` 一致。用户随后下载并实际运行了 `v0.3.0`：界面显示 `Rust core v0.3.0`，网络诊断得到“整体可达”；系统 DNS（16 ms）、TCP 候选（1/1，最快 89 ms）、TLS（119 ms）与 GitHub HTTP（64 ms）通过，但内置 DoH 的 Google 超时（3000 ms）且 Cloudflare 被重置（3107 ms 阶段失败）。这证明新增页面已可运行，同时暴露当前内置 DoH 端点在部分网络不可用，后续需补充可达的备用解析器。
- **2026-12-21 · main rewrite_host 头改写迁移（未发布）**：源码提交 `6adc7ad0bc38c4e82b88af9994a025f8e95d417a` 的 GitHub Actions run [`50791224183`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50791224183) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` 42 passed / 0 failed，其中新增头改写校验/回环测试 4 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（归档 116,217 字节，SHA-256 `a43b54b3d4be19f949dd9fd583ffbd6e63e483f9000e0bfce7415cc9cc445efa`）已回写到提交 `7583c1458af9465ee5c9f5b727100da0fa4a5620`；同轮 `cargo-lock` 产物规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。该功能仍在 `main` 开发中，不在已发布的 `v0.2.0` 下载包内；未在本机运行可执行文件或通过真实外部站点验证头改写。
- **2026-12-21 · main chunked 请求体迁移（未发布）**：源码提交 `992007244766f37e1dc0a0abb69e8f48afab11ee` 的 GitHub Actions run [`50787875209`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50787875209) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` 38 passed / 0 failed，其中新增 chunked/Expect 测试 5 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（归档 113,327 字节，SHA-256 `7742a74c78304d9658f69dca95cf70fc604755c28b544d051010742c90484cfa`）已回写到提交 `8cd9178200b3e1b8eb2fb4dae7eeb11249c8b9fc`；同轮 `cargo-lock` 产物规范化换行后与仓库 `Cargo.lock` 一致，无需锁文件变更。该功能仍在 `main` 开发中，不在已发布的 `v0.2.0` 下载包内；未在本机运行可执行文件或对真实外部站点进行 chunked 上传。
- **2026-12-21 · main 网络诊断迁移（未发布）**：UI 源码提交 `7dcdb24f839c7ec9ea002e93dead49c462612814` 的 GitHub Actions run [`50783818276`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50783818276) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` 33 passed / 0 failed，其中新增网络诊断测试 9 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source`（归档 110,404 字节，SHA-256 `298dad03ff85a119c456a5f3a209a88a9a23774c0182c39a61af300678534415`）已回写为提交 `03907dc2ced7b76fb0e72977ecad7db8552e8572`；同轮 `cargo-lock` 产物规范化换行后与仓库 `Cargo.lock` 一致，无需提交锁文件变更。本功能尚在 `main` 开发中，不在已发布的 `v0.2.0` 下载包内；未在本机运行对应可执行文件或发起真实网络诊断。
- **2026-12-21 · v0.2.0**：构建源码提交 `f1ed1920a9add27f3753968037f5a934f9d121e7`（标签 `v0.2.0`）的 GitHub Actions run [`50778741646`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50778741646) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` 24 passed / 0 failed，其中新增工具链测试 8 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。父提交 `302f1eb08401e3ce10f8f54b237abf8ef90f3c50` 将工作区版本升至 `0.2.0`，其 run `50778113166` 全绿；由此产生的 `cargo-lock` 产物仅将 `ds-core`、`ds-gpui` 的版本字段更新为 `0.2.0` 并回写为当前构建提交。Release `v0.2.0` 附件由本次成功运行的 `dev-sidecar-gpui-windows-x64` 产物（Actions 归档 6,710,809 字节，SHA-256 `0f612e9c7e6bb42a17b570e9f576d20c426c72ca4dae8b168e2ea96abf6a89fb`）解压后原样上传并重命名为 `dev-sidecar-gpui-windows-x64.exe`：**16,996,864 字节**，`MZ=0x5A4D`、PE 签名有效、optional-header magic `0x20B`、`subsystem=2`，SHA-256 **`f2f0bd98488b783d6ba2aea609a82fe196de5092328a1342f5033b832ca92002`**。GitHub Release API 报告附件状态 `uploaded`、大小与 `sha256` 摘要一致；发布后不带认证凭据从公开下载链接取得同一文件，大小和 SHA-256 复核一致。同轮 `formatted-source`（归档 99,213 字节，SHA-256 `03ae0dc040589646622e32a41bc443fa903f212d51976a96ca6fc6955570c2b2`）规范化换行后与仓库源码一致，`cargo-lock` 产物规范化换行后与仓库 `Cargo.lock` 一致。按用户要求未在本机运行可执行文件或修改系统设置，下载与实机测试由用户自行完成。
- **2026-12-21 · v0.2.0 开发阶段**：工具链功能源码提交 `3423380a07f7d958bf5984ed7b8d6ea5c9504470` 的 GitHub Actions run [`50771735127`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50771735127) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（`ds-core` 24 passed / 0 failed，其中新增工具链测试 8 项；其余目标 0 项）、release 构建、PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。该运行生成的 `formatted-source` 产物（99,100 字节，SHA-256 `a6b31d9d4c774b90814a7dc72d8921e68c2a0dc973bc87a672a7d7e4ea084a5b`）已由 runner 的 `cargo fmt --all` 格式化并回写本地，相关提交为 `f3ef7fa8d2da8d456f06c6eb3ee3d1515b5537e6`；同轮 `cargo-lock` 产物解压后与仓库 `Cargo.lock` 在 CRLF 归一化后逐字节一致，无需提交锁文件差异。对应 Windows 可执行文件仅下载至临时目录做静态检查：16,997,376 字节，SHA-256 `f8396bcadac5cdba647089f9b8345eb7ef694b8f9fe7a0e22c6e6129e254b5f5`，`MZ=0x5A4D`、PE 签名有效、`subsystem=2`；未在本机运行。该开发阶段产物未作为 Release 上传，正式附件来自上方 run `50778741646`。
- **2026-12-21 · v0.1.1**：构建源码提交 `1a6e4d1d0c29a23d8158f4d58b5585f2d23a30ab` 的 GitHub Actions run [`50766433752`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50766433752) 全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（16 passed / 0 failed）、release 构建、新增 PE 子系统校验（`PE subsystem = 2 (Windows GUI)`，optional-header magic `0x20B`）与产物上传。
- Release `v0.1.1` 附件由该成功运行的 `dev-sidecar-gpui-windows-x64` 产物解压后原样上传：16,830,464 字节，PE 头 `4D 5A`，SHA-256：`379092fa16baa093898c3f63219b72ae4bc9eb096eb1378e8d67cdcc48bc2d0f`；GitHub Release API 报告状态 `uploaded`，附件 `sha256` 摘要与上传前文件一致。后续 `main` 提交 `27876ca9a9f6a6de93b8a50eaae164f3d633a768` 仅同步 CI 生成的 `Cargo.lock` 版本为 `0.1.1`，对应 CI 同样成功。本版按用户要求未再做发布后的下载校验，由用户自行下载运行验证。
- **v0.1.0（历史）**：以下为上一版记录，其可执行文件启动时会出现黑色控制台窗口。
- **2026-12-21**，最终源码提交 `96984bb2fc948dbe294783e3bee5399499832c5b` 的 GitHub Actions run [`50758535968`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/50758535968) 在 `windows-latest` 上全绿：格式、`clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（16 项全部通过，0 失败；含 HTTPS MITM 端到端测试）、release 构建、产物上传。
- Release `v0.1.0` 附件为本次成功构建上传的 Actions 产物，重命名为 `dev-sidecar-gpui-windows-x64.exe`：16,830,464 字节，PE 头 `4D 5A`，SHA-256：`afc0b5c6b33eabe60482fd793d36650fe5ea98cc56f82d659928894bfebe48b1`。GitHub Release API 报告的附件状态为 `uploaded`，其 `sha256` 摘要与上传前从 CI 产物解压后计算的值一致。
- Actions 归档 `dev-sidecar-gpui-windows-x64`：6,662,325 字节，SHA-256：`16a176247749db61cfcc55910a0799496e94cb6c1a312fa268fa840ea3330cb8`。
- 根目录 `Cargo.lock` 来自同一成功构建的 `cargo-lock` 产物，175,917 字节，SHA-256：`be3676e9a0a94278017c76508147636e3e633ee021cfa73ffa65965bbf67ced5`。
- 可执行文件未做代码签名，且未在本机启动；本地下载后的运行与功能测试由用户自行完成。

## 许可证与致谢

- 本项目沿用上游 dev-sidecar 的 **MPL-2.0** 许可证，见 [LICENSE](LICENSE)。
- [GPUI](https://github.com/zed-industries/gpui) 使用 Apache-2.0。
- 感谢 [docmirror/dev-sidecar](https://github.com/docmirror/dev-sidecar)、[Blue-Frontier/ds-core](https://github.com/Blue-Frontier/ds-core) 与 GPUI 社区的工作。

本项目是独立重写实现，不代表上游官方；上游的名称、图标与商标不属于本项目。
