# 从 dev-sidecar 到 Rust + GPUI 的迁移说明

## 对照的上游版本

本项目的设计对照了以下公开源码（调研时间：2026-12-21）：

- `docmirror/dev-sidecar`：GUI 包版本 2.3.5，提交 `052a695e580fd15beba179a390be421bafb85e25`；
- `Blue-Frontier/ds-core`（上游 `vendor/ds-core` 子模块）：提交 `044117f9cf615398f9ce42db8b14dea5e23f5e4c`，core 包版本 2.3.2；
- `zed-industries/gpui`：`main` 分支提交 `a923622dad256b17ee2b95f64d7d847f510754cd`，crates.io 最新稳定版 `gpui 0.3.0` / `gpui_platform 0.3.0`。

上游默认端口为 `31181`，用户目录为 `~/.dev-sidecar/`，本重写保持这两个约定，便于迁移配置与使用习惯。

## 架构映射

| 上游 | 本项目 | 说明 |
|---|---|---|
| `packages/gui`（Electron 主进程 + Vue 渲染进程） | `crates/ds-gpui` | 一个原生进程：GPUI 渲染 + 直接调用 Rust 核心 |
| `packages/core`（配置、插件、系统集成） | `crates/ds-core` 的 `config`、`rules`、`stats`、`system_proxy` | 去掉 Node 运行时与 Electron IPC |
| `packages/mitmproxy`（假 TLS 服务、请求处理、上游传输） | `crates/ds-core/src/proxy.rs`、`ca.rs` | Tokio + rustls + rcgen 的独立实现 |
| Node `http-proxy` / `request` | `httparse` + Tokio TCP/TLS | 仅 HTTP/1.1；默认每个转发请求独立上游连接，符合条件的 GET 定长或干净 chunked 响应可使用有界 keep-alive 上游空闲池；chunked 请求体有界解码后以 `Content-Length` 转发；客户端可顺序复用本地/定长/chunked/close-delimited 重分帧响应连接 |
| `node-forge` / 自签证书中心 | `rcgen`（ring） | ECDSA P-256 根证书，按主机签发叶证书 |
| `sysproxy.exe` / `winreg` | `winreg` + WinINet `InternetSetOptionW` | 当前用户代理；不含 UAC 或服务模式 |
| `log4js` 与流量监控 | `stats.rs` | 内存环形缓冲 + JSONL |
| 上游 `git` / `node` / `pip` 插件 | `ds-core::toolchain` + `ds-gpui` 开发工具页 | 实现 Git、npm、pip 用户级**代理配置**与 npm/pip HTTPS **包源预设**的显式应用与共享快照恢复；不写持久环境变量，不等价于上游插件全部能力 |
| 上游 `free-eye` 分层检查思路 | `ds-core::diagnostics` + `ds-gpui` 网络诊断页 | 只实现手动触发的只读诊断：系统 DNS → DoH → TCP → TLS → HTTP；不自动选路或改写 DNS |

## 功能状态

| 能力 | 状态 | 备注 |
|---|---|---|
| 默认配置 / 用户配置加载 | ✅ 已实现 | JSON5；沿用 `~/.dev-sidecar/config.json5` |
| 主机与路径规则匹配 | ✅ 已实现 | 精确、通配、正则；路径正则；首个启用规则 |
| GitHub Release / archive / raw 镜像重定向 | ✅ 已实现 | 使用可替换的 `ghfast.top` 前缀 |
| Google Fonts / AJAX / reCAPTCHA 改写 | ✅ 已实现 | 三个独立的 `rewrite_host` 规则 |
| 阻断 / Mock / 直连放行 | ✅ 已实现 | `block` / `mock` / `pass` |
| 本地 CA 与叶证书 | ✅ 已实现 | 只对命中规则的主机签发 |
| HTTPS MITM | ✅ 已实现（按需） | 与上游默认“广泛拦截”不同 |
| HTTP/HTTPS 单端口代理 | ✅ 已实现 | 默认 `127.0.0.1:31181` |
| 规则热更新 | ✅ 已实现 | 切换开关时原子替换规则表 |
| 流量统计 / 最近请求 / JSONL 日志 | ✅ 已实现 | 查询串与请求头不落盘 |
| 原生桌面 UI | ✅ 已实现 | 八个页面；无 Vue/WebView |
| Windows 当前用户系统代理 | ✅ 已实现 | 启动自动/手动设置，停止/退出恢复 |
| Git / npm / pip 本地代理配置 | ✅ 已实现（工具链迁移第一增量） | 显式应用、状态检查与快照恢复；代理动作只写用户级代理键，不关闭 TLS 校验、不写环境变量或包源（包源有独立显式预设） |
| npm / pip HTTPS 包源预设切换 | ✅ 已实现（工具链迁移第二增量） | 官方/npmmirror（npm）、官方/清华（pip）；显式按钮、HTTPS-only、与代理共用原文快照；仅管理 `registry`/`[global] index-url`，不清理其他范围或 extra 源；代理停止/退出只清除代理，显式包源持久保留至手动整体恢复；开发工具卡片只读脱敏展示当前文件实际源（区别于已应用快照） |
| DoH 解析、候选 IP 延迟测速、GitHub 分层诊断 | ✅ 已实现（只读诊断） | 固定 `github.com:443`，手动触发；系统 DNS + DoH A 记录（AliDNS / DNSPod / 360 地区优先，Google / Cloudflare 国际回退）+ 最多 4 个候选 TCP 延迟 + TLS + HTTP；结果仅存内存 |
| GitHub Actions 格式化/检查/测试/构建 | ✅ 已实现 | 本地不安装 Rust |
| 自动 DNS 优选与上游路由切换 | ❌ 未迁移 | 诊断只展示本次观测；不会自动改写系统 DNS、应用规则或选择上游 IP |
| 远程配置拉取与合并 | ❌ 未迁移 | 不自动信任远程规则 |
| Tampermonkey / 响应脚本注入 | ❌ 未迁移 | 不做 JS 执行 |
| npm 镜像环境变量自动化与 xget / free-eye 等插件 | ❌ 未迁移 | 涉及持久环境变量和更多工具链；当前不会自动写入环境变量，包源仅支持开发工具页的显式预设 |
| P2P / 共享节点 | ❌ 未迁移 | 上游也处于受控发布状态 |
| ECH / Cloudflare 优选路由 | ❌ 未迁移 | 依赖较新的 TLS 扩展与网络探测 |
| 增强/Overwall 模式、PAC | ❌ 未迁移 | 可基于规则引擎扩展 |
| macOS / Linux 自动系统代理 | ❌ 未迁移 | 核心仍可跨平台编译，系统集成为 Windows |
| 托盘、开机自启、自动更新、安装包签名 | ❌ 未迁移 | 当前产物为单个未签名 `.exe` |
| HTTP/2、HTTP/3 | ❌ 未实现 | CONNECT 隧道本身可承载任意上层协议；MITM 内部只解析 HTTP/1.1，不支持 h2/h3 或 Extended CONNECT |
| WebSocket 升级穿透（HTTP/1.1 Upgrade） | ✅ 已实现（按需 MITM 与转发路径） | 仅标准无请求体 `GET` + `Connection: Upgrade` + 唯一 `Upgrade: websocket`；上游受控升级头，`101` 后双向原始字节，非 101 按普通响应；不解析帧或限制长连接 |
| 分块请求体（`Transfer-Encoding: chunked`） | ✅ 已实现（有界缓冲） | 支持分块扩展与 trailers；解码后的正文受 `max_request_body_bytes` 限制，向上游改发准确 `Content-Length`；其他传输编码与 TE+CL 冲突明确拒绝 |
| `rewrite_host` 请求/响应头编辑 | ✅ 已实现（静态键值） | `request_headers` / `response_headers` 可设置或删除头；拒绝 Host、Content-Length、Transfer-Encoding、Connection、Expect、Content-Encoding 等受保护头；响应正文仍流式转发 |
| 本地动作静态响应头 | ✅ 已实现（静态键值） | `redirect`/`block`/`mock` 的 `headers` 可补充 CORS/Cache-Control/Retry-After 等；拒绝 Content-Type、帧/逐跳/编码/升级/WebSocket 握手头，Redirect 另禁 Location；Content-Length 始终由实际正文生成 |
| 规则安全审计（只读） | ✅ 已实现（规则生态第一增量） | 提示明确全主机模式触发宽泛 TLS 拦截、`rewrite_host.insecure`、静态敏感认证请求头、`redirect.to` URL 用户信息与可证明的同范围后项遮蔽；凭据提示不回显值，不修改规则，不做完整正则重叠/语言包含分析 |
| 客户端顺序 keep-alive | ✅ 已实现（本地、定长、chunked 与 close-delimited 重分帧转发响应） | Redirect/Block/Mock 成功响应，上游首读完整头、单一定长 Content-Length、无 TE 的转发响应，首读完整头、唯一 `Transfer-Encoding: chunked`、无 CL 的 200–599 转发响应，以及首读完整头、无 CL/TE 的 HTTP/1.1 200–599（非 204/205/304）close-delimited 转发响应可复用同一客户端连接；chunked 原样流式转发帧/扩展/trailer 并有界校验边界；close-delimited 响应重写为 chunked 分帧并按读取块流式转发，上游干净 EOF 后写终止块；无流水线，响应头跨首读或不符合条件仍关闭；符合条件且上游为持久 HTTP/1.1 定长响应的转发 GET 可同时复用上游空闲连接，其余仍用新上游连接 |
| 上游连接池与 keep-alive | ✅ 已实现（限定：符合条件的 GET 定长与干净 chunked 响应） | 仅对满足客户端复用条件、非 WebSocket 的转发 GET 发送上游 `Connection: keep-alive`；HTTP/1.1 且 Connection/Proxy-Connection token 仅 keep-alive（或缺失）、响应为定长 framing 或完整合法且终止块后无多余字节的 chunked framing 时将上游连接放入有界空闲池（30 秒、每 key 4 条、总量 16 条；key 含 scheme/host/port/有效 SNI/insecure）。池中陈旧连接失败丢弃并最多重试一次新连接；close-delimited、存在终止块后多余字节的 chunked、其他方法或响应仍每请求新连接并关闭，不实现 HTTP/2、后台清理或预建连接 |

## 有意为之的设计差异

1. **按需 MITM，而非全量 MITM**：`should_intercept` 只对存在启用非 `pass` 规则的主机返回 true。这样证书泄露面更小，普通 HTTPS 浏览不会因未安装证书而失败；代价是必须为目标主机配置规则，且规则动作只对匹配主机生效。
2. **不自动拉取远程配置**：上游的远程配置可更新镜像和脚本；本重写默认完全离线地使用内置配置，避免远程内容在用户不知情时改变流量去向。
3. **不执行远程脚本**：上游的油猴脚本/响应脚本注入能实现更丰富的 GitHub 页面增强；本项目不在代理中执行 JS，因此这部分功能不在当前范围。
4. **默认镜像只是示例**：上游的镜像地址随远程配置变化；本项目内置 `ghfast.top` 等公共地址作为可编辑的起点，不能保证长期可用。
5. **HTTP/1.1 简化传输**：为了在无 Node 生态依赖的情况下获得可审计的核心，默认每个普通转发请求仍使用独立上游连接并在上游请求中强制 `Connection: close`；不使用 HTTP/2。大文件响应按块流式转发，不整体缓存在内存；请求体（包括 chunked 解码后）则按上限整块缓冲，以保证请求头上限、正文上限和上游 `Content-Length` 一致。上游连接复用仅限符合客户端复用条件且非 WebSocket 的转发 GET：向上游发送 `Connection: keep-alive`，只有 HTTP/1.1、Connection/Proxy-Connection token 仅 keep-alive（或缺失）、且响应为完整无多余字节的定长正文或完整合法且终止块后无多余字节的 chunked 响应，才把连接放入有界空闲池（30 秒、每 key 4 条、总 16 条，key 含 scheme/host/port/有效 SNI/insecure）；池中陈旧连接失败只丢弃并重试一次新连接；close-delimited 及存在终止块后多余字节的 chunked 上游连接不放回池。客户端侧受控顺序复用包括：成功的本地 Redirect/Block/Mock；上游首读已含完整头、恰有单一定长 `Content-Length` 且无 TE 的转发 GET；上游首读已含完整头、恰有唯一 `Transfer-Encoding: chunked` 且无 CL、状态 200–599（不含 204/205/304）的转发 GET；以及上游首读已含完整 HTTP/1.1 头、无 CL 且无 TE、状态 200–599（不含 204/205/304）的 close-delimited 转发 GET。定长路径重写客户端 Connection 为 keep-alive、只复制精确长度；满足上游池条件时连接返回空闲池，否则丢弃上游，截断则失败关闭；chunked 路径保留原始分块帧/扩展/trailer 流式转发，跟踪有界分块边界直到终止块与空 trailer 行；`clean` 且响应可保持时上游连接返回空闲池，存在终止块后多余字节或响应不允许保持时丢弃上游，畸形/截断/超限按旧路径失败关闭且不回显分块内容；close-delimited 路径增加 `Transfer-Encoding: chunked`、移除 `Trailer`，把首读前缀及后续每次上游读取编码为分块，在干净 EOF 写入终止块后复用客户端连接并丢弃上游，读写出错不写终止块并失败关闭。每轮重新匹配并受空闲超时限制，不支持流水线，响应头跨首读、HTTP/1.0、未知或多重 TE 等转发仍关闭。标准 WebSocket 升级在上游返回 `101` 后同一连接退出请求生命周期，转为双向原始字节隧道，以便长连接帧持续通行。
6. **工具链集成必须显式且可恢复**：应用不会在启动代理时自动改动 Git、npm 或 pip 配置，也不会关闭 `http.sslVerify` / `strict-ssl` 或修改工具信任库。用户点击代理“应用”或 npm/pip 包源预设后才写入用户级键并保存原文快照；代理与包源共用第一份原文快照，可任意顺序更新并整体恢复。正常停止代理或退出应用只清除本地代理键，显式包源作为持久设置保留（`clear_proxy` 若同时有包源会从原文重建仅含包源的内容并保留快照），直到用户点击“恢复应用前配置”才整体还原。若文件在应用后被外部修改，自动清理/恢复与任何新的写入都会拒绝覆盖并提示检查。包源仅接受 HTTPS，不自动探测镜像，不清理作用域 registry、extra-index-url 或 trusted-host。
7. **网络诊断只读且有固定边界**：只有用户点击按钮才向固定目标 `github.com:443` 与内置 DoH 服务发起请求；不接受任意主机/端口输入，不经过本地代理，不携带本地配置或流量内容，不写 `traffic.jsonl`，也不自动修改 DNS、系统代理或规则。所有 TLS 连接使用可信根校验证书，不提供“忽略证书错误”的诊断开关。
8. **头编辑只做静态、经过校验的替换**：只有 `rewrite_host` 动作支持 `request_headers` / `response_headers`（写死 ASCII 文本或 `null` 删除），本地 `redirect`/`block`/`mock` 支持只追加的静态 `headers`（写死文本）；不支持模板、变量、正则或脚本，不允许修改影响消息帧、连接语义、内容编码或升级握手的受保护头，本地动作另禁止用 `headers` 覆盖 `Content-Type`，Redirect 还禁止覆盖生成的 `Location`。用户配置删除/覆盖何种非受保护头由其自己负责，默认规则不携带任何头编辑。

## 建议的后续里程碑

1. **补齐上游工具链集成（前两增量已完成）**：Git、npm、pip 的用户级代理配置已支持显式应用、状态检查与快照恢复；npm/pip 已支持显式 HTTPS 包源预设及共享快照，代理清理不撤销已显式应用的持久包源。npm 镜像环境变量自动化、更广的环境变量集成以及 xget / free-eye 仍待后续。
2. **DNS 与连通性诊断（只读第一增量已完成）**：已实现手动触发的系统 DNS、DoH A 记录、候选 IP TCP 延迟测速、TLS 握手与 GitHub HTTP 响应分层检查；自动 DNS 优选、上游路由切换与持续探测仍待后续。
3. **多平台系统代理**：macOS `networksetup`/SCNetworkConfiguration，Linux GNOME/KDE 与 `http_proxy` 环境变量；抽象为平台 trait。
4. **传输层增强（前四个增量已完成，并补充本地静态响应头、定长/chunked/close-delimited 转发复用与限定上游连接池）**：`Transfer-Encoding: chunked` 请求体、`Expect: 100-continue`、`rewrite_host` 静态请求/响应头编辑、本地动作经校验的静态响应头、按需 MITM WebSocket `101` 双向隧道、本地成功响应、单一定长 Content-Length 转发响应、单 `Transfer-Encoding: chunked` 转发响应与 close-delimited 重分帧转发响应的客户端顺序 keep-alive、以及符合条件的 GET 完整无多余字节 HTTP/1.1 定长与干净 chunked 响应的有界上游 keep-alive 连接复用已实现；更广谱上游复用（close-delimited 上游连接、上游连接预建或健康检查、请求/响应流式复用）、响应头跨首读分块的客户端复用、客户端流水线、HTTP/2/3 Extended CONNECT、WebSocket 帧级检查/空闲超时、跨更多动作的动态/模板头改写仍待后续。
5. **桌面产品化**：托盘、开机自启、退出确认与系统代理恢复保护、应用图标、代码签名安装包、自动更新（签名校验）。
6. **规则生态（第一增量已完成）**：已实现“代理规则”页的只读安全审计，对宽泛全主机 TLS 拦截、`rewrite_host.insecure` 与明确遮蔽给出建议；导入上游 JSON5 规则的安全转换器（拒绝脚本/SNI 等高风险动作）、复杂选择器的重叠/可达性分析、自动修复或规则模板仍待后续。

## 非目标与声明

本项目不声称与上游行为完全一致，也不代表上游官方。迁移时应以本项目的规则 schema 重写配置，而不是直接把上游 `remote_config.json5` 交给本程序；两者结构不同，本项目不会执行其中的脚本、远程 URL 或插件配置。
