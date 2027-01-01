# 从 dev-sidecar 到 Rust + GPUI 的迁移说明

> **2026-12-25 复核提示**：本页“功能状态”按当前源码更新；下方阶段路线图保留为历史规划快照，不再逐项回写。当前剩余工作与执行顺序见[剩余迁移与调整方案](REMAINING-MIGRATION-PLAN.md)，原始审查与逐项进展见[后续迁移开发文档](MIGRATION-FOLLOWUP.md)；冲突时以当前源码、真实 CI 与用户实机记录为准。

## 对照的上游版本

本项目的设计对照了以下公开源码（调研时间：2026-12-21）：

- `docmirror/dev-sidecar`：GUI 包版本 2.3.5，提交 `052a695e580fd15beba179a390be421bafb85e25`；
- `Blue-Frontier/ds-core`（功能对照提交）：提交 `044117f9cf615398f9ce42db8b14dea5e23f5e4c`，core 包版本 2.3.2；
- 说明：GUI 提交 `052a695…` 中 `vendor/ds-core` gitlink 实际为 `a3aacb786a42ef87af2b903e4f6e398f22ae13ab`，与上面用于枚举功能/插件的 core 提交不同；升级核对时应分别记录子模块指针和功能对照基线。
- `zed-industries/gpui`：`main` 分支提交 `a923622dad256b17ee2b95f64d7d847f510754cd`，crates.io 最新稳定版 `gpui 0.3.0` / `gpui_platform 0.3.0`。

上游默认端口为 `31181`，本重写保持该端口约定。上游用户目录为 `~/.dev-sidecar/`；本重写改用独立的 `~/.dev-sidecar-gpui/` 默认数据目录，不读取也不写入上游目录，避免与 Electron 版的配置、证书和日志互相覆盖。需要沿用上游配置时，可手动复制 `config.json5` 与 `ca/`，或设置 `DEVSIDECAR_HOME`。

## 架构映射

| 上游 | 本项目 | 说明 |
|---|---|---|
| `packages/gui`（Electron 主进程 + Vue 渲染进程） | `crates/ds-gpui` | 一个原生进程：GPUI 渲染 + 直接调用 Rust 核心 |
| `packages/core`（配置、插件、系统集成） | `crates/ds-core` 的 `config`、`rules`、`stats`、`system_proxy` | 去掉 Node 运行时与 Electron IPC |
| `packages/mitmproxy`（假 TLS 服务、请求处理、上游传输） | `crates/ds-core/src/proxy.rs`、`ca.rs` | Tokio + rustls + rcgen 的独立实现 |
| Node `http-proxy` / `request` | `httparse` + Tokio TCP/TLS | 仅 HTTP/1.1；默认每个转发请求独立上游连接，符合条件的无请求体安全方法（GET/HEAD/OPTIONS/TRACE）在完整无多余字节定长或干净 chunked 响应（HEAD 无正文）后可使用有界 keep-alive 上游空闲池，客户端是否允许 keep-alive 不影响该资格；chunked 请求体有界解码后以 `Content-Length` 转发；可选 `server.stream_request_body`（默认关闭）对正数固定 Content-Length 或唯一精确 chunked 的转发请求体进行有界流式上传（chunked 保留分块 framing、trailer 不转发）；客户端可顺序复用本地/定长/chunked/close-delimited 重分帧响应连接 |
| `node-forge` / 自签证书中心 | `rcgen`（ring） | ECDSA P-256 根证书，按主机签发叶证书 |
| `sysproxy.exe` / `winreg` | `winreg` + WinINet `InternetSetOptionW` | 当前用户代理；不含 UAC 或服务模式 |
| `log4js` 与流量监控 | `stats.rs` | 内存环形缓冲 + JSONL |
| 上游 `git` / `node` / `pip` / Yarn 插件 | `ds-core::toolchain` + `ds-gpui` 开发工具页 | 实现 Git、npm、pip、Yarn Classic 与 Yarn Berry 用户级**代理配置**及 npm/pip/Yarn HTTPS **包源预设**的显式应用、共享快照恢复与只读脱敏观察；Git 可按配置 `toolchain.git_no_proxy` 添加 URL 级空代理覆盖（精确主机/组件级 `*`）；不写持久环境变量，不等价于上游插件全部能力 |
| 上游 `free-eye` 分层检查思路 | `ds-core::diagnostics`、`ds-core::dns_routing` + `ds-gpui` 网络诊断页 | 手动触发的只读单目标诊断：系统 DNS → DoH → TCP → TLS → HTTP；另有默认关闭的 opt-in DNS 优选与用户态上游 IP 路由，不改系统 DNS/hosts |

## 功能状态

| 能力 | 状态 | 备注 |
|---|---|---|
| 默认配置 / 用户配置加载 | ✅ 已实现 | JSON5；独立 `~/.dev-sidecar-gpui/config.json5`（不读写上游 `~/.dev-sidecar`）；现有配置以普通文件 + 8 MiB 有界读取，超限拒绝且不覆盖 |
| 主机与路径规则匹配 | ✅ 已实现 | 精确、通配、正则；路径正则；首个启用规则；非正则精确/通配 host 模式与请求 host 共用 trim/小写/去尾点归一化，正则保留原文；审计警告/主机展示/模板与规则包去重复用同一归一化 |
| GitHub Release / archive / raw 镜像重定向 | ✅ 已实现 | 使用可替换的 `ghfast.top` 前缀 |
| Google Fonts / AJAX / reCAPTCHA 改写 | ✅ 已实现 | 三个独立的 `rewrite_host` 规则 |
| 阻断 / Mock / 直连放行 | ✅ 已实现 | `block` / `mock` / `pass` |
| 本地 CA 与叶证书 | ✅ 已实现 | 只对命中规则的主机签发；CA PEM 与提交意图读取有 1 MiB/256 KiB 有界上限；GPUI 启动 CA 准备与“重新生成根证书”已后台化（单在途、过期结果丢弃），Windows 安装/移除流程中的 `ensure` 也已移入后台线程；非 Windows 安装提示分支的 `ensure` 同样后台执行（线程创建失败回退同步） |
| HTTPS MITM | ✅ 已实现（按需） | 与上游默认“广泛拦截”不同 |
| HTTP/HTTPS 单端口代理 | ✅ 已实现 | 默认 `127.0.0.1:31181`；GPUI 启动代理在后台线程 `ds-proxy-start` 执行（启动期间提示/等待，线程启动失败报错且不启动） |
| 规则热更新 | ✅ 已实现 | 切换开关时原子替换规则表；保存/热更新失败回滚内存并尝试恢复旧运行表，热表回滚失败时同时报告两个错误并提示重启代理 |
| 流量统计 / 最近请求 / JSONL 日志 | ✅ 已实现；可靠性待补 | 查询串与请求头不落盘；默认 16 MiB/保留 4 份轮转、私有权限、跨进程 OS 文件锁与写失败健康告警（W08）已实现；真实磁盘满/只读挂载/ACL 拒绝与多进程长跑仍待实机验证 |
| 原生桌面 UI | ✅ 已实现 | 八个页面；无 Vue/WebView |
| 只读当前生效概览 | ✅ 已实现（只读，未实机验证） | 关于页展示配置来源（现有文件/首次生成/失败回退默认）、已保存与运行中实际监听、当前内存行为配置（含 DNS 路由目标数量与系统代理协议范围）、规则启用数、工具链 Applied/Modified/Invalid 计数、系统代理能力/读取状态/归属标记及未验证边界；不编辑 JSON5、不写配置。首批 `ds-gpui` 纯逻辑测试覆盖来源与监听/健康摘要，不测渲染细节 |
| Windows 当前用户系统代理 | ✅ 已实现（老版本可恢复性仍有边界） | 启动自动/手动设置，停止/退出恢复；启用/恢复先写 `ProxyServer`/`ProxyOverride` 最后写 `ProxyEnable`；可在注册表字段写入前取消，完整快照恢复开始前先保存补偿记录、成功后清理，取消时更新原因；原值快照/恢复仅 fake 与静态核对，真实注册表重启仍待用户实机；状态读取/解析失败已改为可观察错误，不再伪装未开启，完整事务见新方案 W04；Windows 快照按字段限长（`ProxyServer` 8 KiB、`ProxyOverride` 原值与 `applied` 256 KiB），`system_proxy.bypass` 在配置加载/保存时即按共享规则校验；`system_proxy.protocols` 默认 `http_and_https`，可显式 `https_only`（`ProxyServer=https=endpoint`） |
| Git / npm / pip / Yarn Classic / Yarn Berry 本地代理配置 | ✅ 已实现（工具链迁移增量） | 显式应用、状态检查与快照恢复；代理动作只写用户级代理键，不关闭 TLS 校验、不写环境变量（包源有独立显式预设，Yarn Classic 使用 `npm_config_registry`、Yarn Berry 使用 `YARN_NPM_REGISTRY_SERVER` 生成当前 shell 临时片段）；Yarn Classic 支持 `~/.yarnrc` 的 `proxy`/`https-proxy`/`registry`，Yarn Berry 支持用户主目录 `~/.yarnrc.yml` 顶层 `httpProxy`/`httpsProxy`/`npmRegistryServer`（不改项目级 rc，可能被更近层配置覆盖），两者复用快照与脱敏展示；Git 可按 `toolchain.git_no_proxy` 写入精确主机/单标签 `*` 的 URL 级空代理覆盖并随快照清理旧覆盖；应用私有快照用原子私有写入，目标配置/快照/意图读取有 4 MiB/64 MiB 有界上限，Windows ACL 已实现但真实工具配置/崩溃恢复仍见新方案 W10；GPUI 应用代理/切换包源/恢复动作已后台化（单在途、过期结果丢弃，线程启动失败报错）；启动时的工具链恢复/状态检查也已后台化（`ds-toolchain-startup`，线程启动失败回退同步） |
| npm / pip / Yarn HTTPS 包源预设切换 | ✅ 已实现（工具链迁移增量） | npm 官方/npmmirror/腾讯云/华为云（registry）、pip 官方/清华/阿里云/腾讯云/华为云（[global] index-url）；Yarn Classic 复用 npm 预设写 `registry`，Yarn Berry 写顶层 `npmRegistryServer`；预设表由 core `package_source_presets` 统一提供并测试校验；显式按钮、HTTPS-only、与代理共用原文快照；仅管理 `registry`/`[global] index-url`，不清理其他范围或 extra 源；代理停止/退出只清除代理，显式包源持久保留至手动整体恢复；开发工具卡片只读脱敏展示当前文件实际源（区别于已应用快照） |
| DoH 解析、候选 IP 延迟测速、GitHub 分层诊断 | ✅ 已实现（只读诊断） | 固定 `github.com:443`，手动触发；系统 DNS + DoH A/AAAA 记录（每个解析器并行查询 A 与 AAAA，IPv4 优先；AliDNS / DNSPod / 360 地区优先，Google / Cloudflare 国际回退）+ 最多 4 个候选 TCP 延迟 + TLS + HTTP；结果仅存内存 |
| GitHub Actions 格式化/检查/测试/构建 | ✅ 已实现 | Windows fmt/clippy/test/build；另有 Ubuntu `ds-core` portable clippy/test（仅 fake/回环）；macOS 因托管 runner 排队不列当前必需门禁，本地不安装 Rust |
| 自动 DNS 优选与上游路由切换 | ✅ 已实现（opt-in，默认关闭） | 默认 7 个 GitHub 目标，可通过 `dns_routing.targets` 配置最多 16 个公开 DNS 域名（拒绝 IP、单标签、本地/保留域名）；系统 DNS + DoH 候选、逐候选 TCP + 可信 TLS + 最小 HTTP `HEAD /` 响应校验、30 分钟内存缓存；显式“应用最快 IP”后仅用于未被 `rewrite_host` 改写的原始目标，保留 Host/SNI 与证书校验；失败淘汰并回退一次系统 DNS；自动刷新仅在显式开启且代理运行时生效；不改系统 DNS/hosts |
| 远程配置拉取与合并 | ❌ 未迁移 | 不自动信任远程规则 |
| Tampermonkey / 响应脚本注入 | ❌ 未迁移 | 不做 JS 执行 |
| npm 镜像环境变量自动化与 xget / free-eye 等插件 | 🟡 部分已迁移 | npm/pip/Yarn 的 PowerShell/cmd/POSIX 临时包源环境片段安全导出已完成（仅复制，不落盘不执行），Xget GitHub Release/archive 静态规则模板已完成（默认停用）；持久环境变量自动化、free-eye、远程插件/脚本与 Node 运行时未实现 |
| P2P / 共享节点 | ❌ 未迁移（当前不立项） | 上游已有受解锁门控的完整子系统；本地缺少鉴权、密钥库、滥用治理与合规评估 |
| ECH / Cloudflare 优选路由 | ❌ 未迁移 | 依赖较新的 TLS 扩展与网络探测；DNS 扩展边界见新方案 W18 |
| 增强/Overwall 模式、PAC | 🚧 部分迁移 | 静态 PAC host 级只读预览/复制，可从剪贴板或显式选择的本地 UTF-8 文件导入明文/base64 GFWList 或 ABP 简单域名行（`||域名^`/无尾 `||域名` 与裸域名；仅内存、固定语法、1 MiB 有界读取、限额与计数，非完整引擎）；非正则精确/通配主机模式与规则匹配共用尾点归一化；不自动读取/下载/更新、不写系统设置、不驱动 Overwall |
| macOS / Linux 自动系统代理 | 🚧 部分迁移（未实机验证） | 已有 networksetup/GNOME gsettings 命令后端与 fake runner 测试；状态读取/解析失败返回错误并显示为未知，不回落关闭；GNOME 保存/恢复六字段并比对完整受管字段，非 manual 时仍返回完整六字段观察但按禁用投影；macOS 保存/恢复每个启用服务的 HTTP/HTTPS 启用状态、端点与 bypass，启用/恢复先写全部启用服务的端点与绕过列表再统一切换状态，服务列表变化时拒绝恢复，禁用服务不触碰；已加入私有 `system_proxy/compensation.json` 持久补偿进度（归属/补偿记录读取为普通文件 + 1 MiB 有界读取）与按受管字段核验、外部冲突拒绝与可重试恢复，支持默认 HTTP+HTTPS 与显式仅 HTTPS（macOS 关闭 web 状态、GNOME 清空 HTTP host/port 并只写 HTTPS），GPUI 的设为系统代理/恢复原配置与状态读取已后台化并丢弃过期结果；停止/退出/重试恢复与启动对账也已后台化；portable 多命令操作已有 60 秒共享总预算（每条命令 `min(15 秒, 剩余)`）；系统页的设置和恢复支持在命令之间取消，已运行的命令不会被打断；仍缺平台级单步原子回滚与目标平台实机验证；非 GNOME 桌面按运行时会话识别为不支持。 |
| 开机自启 | ✅ 已实现（Windows 用户级，未实机验证） | 只管理 HKCU Run 的 `DevSidecarGPUI` 显式开关；非 Windows、托盘与登录后自动启代理未实现 |
| 托盘、自动更新、安装包签名 | ❌ 未迁移 | 当前产物为单个未签名 `.exe`；Windows 用户级开机自启见上一行 |
| HTTP/2、HTTP/3 | ❌ 未实现（RFC 4.5 预研完成，暂缓实现） | CONNECT 不透明 TCP 隧道可承载客户端到目标的 h2（不解析）；h3 为 QUIC/UDP，不能由当前 TCP CONNECT 承载。MITM 内层只解析 HTTP/1.1；未引入 h2/hyper/quinn，未广告 ALPN h2/h3。详见 `docs/RFC-4.5-HTTP2-HTTP3.md` |
| WebSocket 升级穿透（HTTP/1.1 Upgrade） | ✅ 已实现；可选空闲超时 | 仅标准无请求体 `GET` + `Connection: Upgrade` + 唯一 `Upgrade: websocket`；上游受控升级头，`101` 后双向原始字节，非 101 按普通响应；`server.websocket_idle_timeout_secs` 默认 0，开启仅按双向原始字节活动计时；可选 `server.tunnel_total_timeout_secs`（默认 0 关闭）为确认的 WebSocket `101` 与不透明 CONNECT 提供建立后一次性总寿命；不解析帧、不做消息大小/速率限制，未新增握手审计元数据 |
| 分块请求体（`Transfer-Encoding: chunked`） | ✅ 已实现（有界缓冲） | 支持分块扩展与 trailers；解码后的正文受 `max_request_body_bytes` 限制，向上游改发准确 `Content-Length`；其他传输编码与 TE+CL 冲突明确拒绝 |
| `rewrite_host` 请求/响应头编辑 | ✅ 已实现（静态键值） | `request_headers` / `response_headers` 可设置或删除头；拒绝 Host、Content-Length、Transfer-Encoding、Connection、Expect、Content-Encoding 等受保护头；响应正文仍流式转发 |
| 本地动作静态响应头 | ✅ 已实现（静态键值） | `redirect`/`block`/`mock` 的 `headers` 可补充 CORS/Cache-Control/Retry-After 等；拒绝 Content-Type、帧/逐跳/编码/升级/WebSocket 握手头，Redirect 另禁 Location；Content-Length 始终由实际正文生成 |
| 规则安全审计（只读） | ✅ 已实现（规则生态第一增量） | 提示明确全主机模式触发宽泛 TLS 拦截、`rewrite_host.insecure`、静态敏感认证请求头、`redirect.to` URL 用户信息与可证明的同范围后项遮蔽；凭据提示不回显值，不修改规则，不做完整正则重叠/语言包含分析 |
| 规则模板库（本地静态） | ✅ 已实现（规则生态第二增量，后扩展 Xget 示例） | “代理规则”页现有 11 个内置静态模板：原 9 个（GitHub Release/archive/raw、Google Fonts/AJAX、reCAPTCHA、遥测 Mock、阻断示例、HuggingFace 示例）加 5.3 的 Xget GitHub Release/archive 两个示例。展示 host/path/动作详情；不联网、不执行脚本；语义相同（host/path/action）已有规则显示“已存在”；添加即生成默认停用且唯一 ID（已占用则 `-2`/`-3`）的规则，编译/热更新/保存失败回滚；默认配置仍只含原 9 条规则，两个 Xget 示例需用户显式添加且默认停用。另有本地 JSON5 安全导入与保守重叠/可达性审计；仍不是上游全量规则目录、完整重叠证明或模板自动应用 |
| 客户端顺序 keep-alive | ✅ 已实现（本地、定长、chunked 与 close-delimited 重分帧转发响应） | Redirect/Block/Mock 成功响应，完整响应头（可跨首读有界聚合）、单一定长 Content-Length、无 TE 的转发响应，完整头、唯一 `Transfer-Encoding: chunked`、无 CL 的 200–599 转发响应，以及完整头、无 CL/TE 的 HTTP/1.1 200–599（非 204/205/304）close-delimited 转发响应可复用同一客户端连接；chunked 原样流式转发帧/扩展/trailer 并有界校验边界；close-delimited 响应重写为 chunked 分帧并按读取块流式转发，上游干净 EOF 后写终止块；无流水线，不符合条件仍关闭；跨首读聚合超限/提前 EOF/畸形按 502/Failed 关闭；上游池资格与客户端复用解耦：非 WebSocket、未命中 DNS 路由且无请求体 framing 的 HTTP/1.1 上游安全无体方法 GET/HEAD/OPTIONS/TRACE 在完整无多余字节定长/chunked（或 HEAD 无正文头）响应后可将上游连接放回空闲池，即使客户端 Connection: close 或 HTTP/1.0；POST/PUT/PATCH/DELETE、带请求体或非安全方法仍不池化 |
| 上游连接池与 keep-alive | ✅ 已实现（上游池资格已与客户端复用解耦） | 仅对非 WebSocket、未命中 DNS 路由、无 Content-Length/Transfer-Encoding/Expect/Upgrade 的 HTTP/1.1 上游安全无体方法 GET/HEAD/OPTIONS/TRACE 发送 `Connection: keep-alive`，即使客户端 Connection: close 或 HTTP/1.0；POST/PUT/PATCH/DELETE、带请求体/Expect/Upgrade/非幂等请求仍发送 close 且不池化、不重试。HTTP/1.1、Connection/Proxy-Connection token 仅 keep-alive 或缺失、响应为完整无多余字节的定长或合法 chunked（HEAD 无正文且头后无额外字节）时放入有界池（30 秒、每 key 4 条、总量 16；key 含 scheme/host/port/有效 SNI/insecure）。池中陈旧连接失败只丢弃并仅对同一安全无体请求重试一次新连接；close-delimited、多余字节、错误或非安全/带体请求不池化，不实现 HTTP/2、后台清理或预建连接。非复用客户端的可池化定长/chunked/HEAD 响应强制 Connection: close 并关闭 |

## 有意为之的设计差异

1. **按需 MITM，而非全量 MITM**：`should_intercept` 只对存在启用非 `pass` 规则的主机返回 true。这样证书泄露面更小，普通 HTTPS 浏览不会因未安装证书而失败；代价是必须为目标主机配置规则，且规则动作只对匹配主机生效。
2. **不自动拉取远程配置**：上游的远程配置可更新镜像和脚本；本重写默认完全离线地使用内置配置，避免远程内容在用户不知情时改变流量去向。
3. **不执行远程脚本**：上游的油猴脚本/响应脚本注入能实现更丰富的 GitHub 页面增强；本项目不在代理中执行 JS，因此这部分功能不在当前范围。
4. **默认镜像只是示例**：上游的镜像地址随远程配置变化；本项目内置 `ghfast.top` 等公共地址作为可编辑的起点，不能保证长期可用。
5. **HTTP/1.1 简化传输**：为了在无 Node 生态依赖的情况下获得可审计的核心，默认每个普通转发请求仍使用独立上游连接并在上游请求中强制 `Connection: close`；不使用 HTTP/2。大文件响应按块流式转发，不整体缓存在内存；请求体默认按上限整块缓冲（chunked 解码后重写 `Content-Length`），以保证请求头上限、正文上限和上游 `Content-Length` 一致；显式开启 `server.stream_request_body` 后，已知正数固定 `Content-Length` 或唯一精确 `chunked` 的转发请求体改为有界流式上传（不整体缓存、仍受 `max_request_body_bytes` 约束）；chunked 流式保留 `Transfer-Encoding: chunked`、原样转发长度行/数据并剥离 trailer。上游连接池资格与客户端 keep-alive 解耦：仅非 WebSocket、未命中 DNS 路由、无 Content-Length/Transfer-Encoding/Expect/Upgrade 的 HTTP/1.1 上游安全无体请求（GET/HEAD/OPTIONS/TRACE）向上游发送 Connection: keep-alive，且只有 HTTP/1.1、Connection/Proxy-Connection token 仅 keep-alive（或缺失）、且响应为完整无多余字节的定长正文、完整合法且终止块后无多余字节的 chunked 响应（或 HEAD 无消息体且头后无额外字节）才把连接放入有界空闲池（30 秒、每 key 4 条、总 16 条，key 含 scheme/host/port/有效 SNI/insecure）；池中陈旧连接失败只丢弃并仅对同一安全无体请求重试一次新连接；客户端 Connection: close 或 HTTP/1.0 不排除上游池资格，非复用客户端的可池化定长/chunked/HEAD 响应改写为 Connection: close 并关闭；close-delimited 及存在终止块后多余字节的 chunked 上游连接不放回池。客户端侧受控顺序复用包括：成功的本地 Redirect/Block/Mock；完整上游响应头（可跨首读有界聚合）、恰有单一定长 `Content-Length` 且无 TE 的转发 GET；完整上游响应头（可跨首读有界聚合）、恰有唯一 `Transfer-Encoding: chunked` 且无 CL、状态 200–599（不含 204/205/304）的转发 GET；以及完整 HTTP/1.1 头（可跨首读有界聚合）、无 CL 且无 TE、状态 200–599（不含 204/205/304）的 close-delimited 转发 GET。定长路径重写客户端 Connection 为 keep-alive、只复制精确长度；满足上游池条件时连接返回空闲池，否则丢弃上游，截断则失败关闭；chunked 路径保留原始分块帧/扩展/trailer 流式转发，跟踪有界分块边界直到终止块与空 trailer 行；`clean` 且响应可保持时上游连接返回空闲池，存在终止块后多余字节或响应不允许保持时丢弃上游，畸形/截断/超限按旧路径失败关闭且不回显分块内容；close-delimited 路径增加 `Transfer-Encoding: chunked`、移除 `Trailer`，把已读取的正文前缀及后续每次上游读取编码为分块，在干净 EOF 写入终止块后复用客户端连接并丢弃上游，读写出错不写终止块并失败关闭。每轮重新匹配并受空闲超时限制，不支持流水线，HTTP/1.0、未知或多重 TE 等不符合条件的转发仍关闭；跨首读聚合超限/提前 EOF/畸形在写客户端前按 502/Failed 关闭，超时按 504/Failed。标准 WebSocket 升级在上游返回 `101` 后同一连接退出请求生命周期，转为双向原始字节隧道，以便长连接帧持续通行。
6. **工具链集成必须显式且可恢复**：应用不会在启动代理时自动改动 Git、npm、pip、Yarn Classic 或 Yarn Berry 配置，也不会关闭 `http.sslVerify` / `strict-ssl` 或修改工具信任库。用户点击代理“应用”或 npm/pip 包源预设后才写入用户级键并保存原文快照；代理与包源共用第一份原文快照，可任意顺序更新并整体恢复。正常停止代理或退出应用只清除本地代理键，显式包源作为持久设置保留（`clear_proxy` 若同时有包源会从原文重建仅含包源的内容并保留快照），直到用户点击“恢复应用前配置”才整体还原。若文件在应用后被外部修改，自动清理/恢复与任何新的写入都会拒绝覆盖并提示检查。包源仅接受 HTTPS，不自动探测镜像，不清理作用域 registry、extra-index-url 或 trusted-host。
7. **网络诊断只读且有固定边界**：只有用户点击按钮才向固定目标 `github.com:443` 与内置 DoH 服务发起请求；不接受任意主机/端口输入，不经过本地代理，不携带本地配置或流量内容，不写 `traffic.jsonl`，也不自动修改 DNS、系统代理或规则。所有 TLS 连接使用可信根校验证书，不提供“忽略证书错误”的诊断开关。
8. **头编辑只做静态、经过校验的替换**：只有 `rewrite_host` 动作支持 `request_headers` / `response_headers`（写死 ASCII 文本或 `null` 删除），本地 `redirect`/`block`/`mock` 支持只追加的静态 `headers`（写死文本）；不支持模板、变量、正则或脚本，不允许修改影响消息帧、连接语义、内容编码或升级握手的受保护头，本地动作另禁止用 `headers` 覆盖 `Content-Type`，Redirect 还禁止覆盖生成的 `Location`。用户配置删除/覆盖何种非受保护头由其自己负责，默认规则不携带任何头编辑。

## 后续完整开发计划

> **历史规划快照（2026-12-23）**：以下阶段、版本标签、测试计数与“未实现”描述记录的是当时状态，不能作为当前完成度。当前执行以[剩余迁移与调整方案](REMAINING-MIGRATION-PLAN.md)及[后续迁移开发文档](MIGRATION-FOLLOWUP.md)的合并/CI 记录为准。

> 基线（2026-12-27）：当前最近发布 **`v0.8.0`**（tag `v0.8.0`），Windows x64 未签名单文件 exe；发布说明与验证证据见 [GitHub Release v0.8.0](https://github.com/SilkKirk/dev-sidecar-gpui/releases/tag/v0.8.0) 和[后续迁移开发文档](MIGRATION-FOLLOWUP.md)。`v0.8.0` 保留 `v0.7.1` 及此前全部已发布能力，并累积 `v0.7.1` 之后合并的增量：默认数据目录隔离为 `~/.dev-sidecar-gpui`、系统代理完整受管字段归属与 macOS/GNOME 完整观察、`certutil` 有界执行/CA 提交恢复与跨进程锁、每目标并发配额/可选隧道空闲与总寿命、日志跨进程写锁、Yarn Classic/Berry 与扩展包源、Git URL 级 `git_no_proxy`、规则包限额对齐、只读当前生效概览、规则/PAC 主机归一化与本地剪贴板/文件域名源导入、保存失败回滚纯状态与实机验收模板。未完成项与设计门仍以本表、[剩余迁移与调整方案](REMAINING-MIGRATION-PLAN.md)及实机记录为准；下表把“功能状态”中的 ❌ 未迁移/未实现项与剩余工程缺口继续纳入，区分当前安全约束内可实施、需设计门和当前非目标；建议版本号是滚动路线图标签，不表示 `v0.8.0` 已覆盖全部阶段。`v0.8.0` 首次将默认数据目录独立为 `~/.dev-sidecar-gpui`（不读写上游 Electron 的 `~/.dev-sidecar`）；`v0.7.1` 及更早附件仍使用旧 `.dev-sidecar` 目录。沿用旧配置可手动复制 `config.json5` 与 `ca/`，或设置 `DEVSIDECAR_HOME`。

### 计划原则与统一验收

- 每个工作包拆成可独立提交、独立回滚的小增量：先核心（`ds-core`）与测试，再 UI/配置，再同步 README、配置参考、迁移说明、安全说明与 `AGENTS.md`；一次提交只含一个逻辑改动。
- CI（GitHub Actions `windows-latest`）是唯一编译、格式、Clippy、测试与构建权威；本机只编辑源码，不安装 Rust 工具链，不在仓库留下 `target/`、exe、证书、日志或凭据。成功运行后回写 `formatted-source` 与 `cargo-lock`，只有相关 run 全绿才可发布。
- 安全底线不作默认放宽：默认仅监听 `127.0.0.1:31181`；默认校验证书；HTTPS 按需 MITM，只有启用且命中非 `pass` 规则的主机才签发证书；不执行远程脚本，不自动信任远程配置，不记录查询串/头/正文，不加入遥测；系统代理、工具链、注册表、环境变量、PAC 等只允许显式用户操作、可恢复且有失败提示。
- 任何需要改变上述边界的项目（自动拉取配置、JS、P2P、自动写环境变量、PAC/自动 DNS、自动更新等）先做“设计门”：更新 `AGENTS.md` 与 `docs/SECURITY.md` 的威胁模型和恢复方案，明确默认关闭、权限范围、超时/上限和测试，再写代码；设计门未通过则保持非目标。
- 每个增量验收至少包含：正常路径与拒绝/失败路径测试；失败不吞错、不误计 `TrafficRecord`；升级/旧配置兼容；文档与真实代码一致；不依赖公网（网络测试只用回环/内存流）；UI 操作有稳定 `id` 与成功/失败 `Notice`。

### 路线图总览

| 阶段 | 主题 | 建议里程碑 | 主要工作包 | 规模 |
|---|---|---|---|---|
| 0 | 当前 `main` 收口 | `v0.5.0` | 实机回归清单、版本与发布记录 | S |
| 1 | 规则生态与配置迁移 | `v0.6.0` | 规则模板库、上游 JSON5 安全转换、重叠/可达性分析增强 | M |
| 2 | 桌面可靠性与基础产品化 | `v0.7.0` | 退出/停止恢复保护、开机自启、图标与版本信息、托盘预研 | M/L |
| 3 | 自动 DNS 优选与上游路由（opt-in） | `v0.8.0` | 诊断目标白名单、候选缓存、用户态最快 IP 路由、自动刷新开关、ECH 预研 | L |
| 4 | 传输层深化与协议 | `v0.9.0+` | 跨首读响应头复用、上游池资格解耦、流式上传评估、WebSocket 收敛、HTTP/2/3 预研 | M/L/XL |
| 5 | 跨平台、PAC 与工具链扩展 | `v0.9.0+` | macOS/Linux 系统代理、PAC/Overwall 预研、xget/free-eye 静态规则模板、环境变量导出 | M/L |
| 6 | 交付工程 | `v1.0` 候选 | 安装包、代码签名、签名校验自动更新 | L/XL |
| G | 设计门/非目标 | — | 远程配置自动拉取、Tampermonkey/JS、P2P、自动写环境变量、动态头模板 | 见文末 |

### 阶段 0：当前 `main` 收口 → `v0.5.0`（先做）

- **0.1 实机回归清单（用户执行运行/GUI/系统设置）**：覆盖本地 Mock/Redirect/Block、HTTP/HTTPS 上游转发、按需 MITM、WebSocket `101`、三类客户端复用（定长/chunked/close-delimited）、上游连接池命中与陈旧重试、停止/退出后的系统代理与工具链恢复、流量记录条数/字节数。把结果与已知限制写入发布记录；发现缺陷按独立修复提交并重跑 CI，不与新功能混合。
- **0.2 版本与发布**：仅在目标提交的 CI 全绿后按根 `Cargo.toml` 升版、同步 `Cargo.lock`（由 CI `cargo-lock` 产物回写）、打 `v0.5.0` 标签并上传同 run 的 exe 附件；记录 run ID、提交、大小、SHA-256 和已知限制。按仓库规则，未签名提示与用户自测项照实保留。
- **退出条件**：用户确认当前 main 的主要链路可用；`v0.5.0` 的发布记录与实际 CI/附件一致。

### 阶段 1：规则生态与配置迁移（`v0.6.0`，P1，1.1–1.4 全部完成，已随 `v0.6.0` 发布）

- **1.1 规则模板库（S/M，✅ 已完成）**：在“代理规则”页提供 11 个内置静态模板（GitHub Release/archive/raw、Google Fonts/AJAX、reCAPTCHA、遥测 Mock、阻断示例、HuggingFace 示例及 Xget Release/archive 示例），展示 host/path/action 与说明预览；新模板一律添加为停用规则，绝不自动改变正在运行的规则。添加前按 host/path/action 语义去重，已占用 ID 追加唯一后缀；保存/热更新/编译失败回滚并显示错误，稳定控件 id `rule-template-add-<key>`。
- **1.2 上游 JSON5 规则安全转换器（M，✅ 已完成）**：只从本地文件或剪贴板读取（不访问网络、不执行其中内容；本地文件仅限普通文件并先检查大小、最多读取 512 KiB 后解析）；在专用 64 MiB 栈线程解析 JSON5（512 KiB/256 条上限）；仅映射 `server.intercepts` 中静态可验证的 `redirect` → `Action::Redirect` 与 `proxy` → `Action::RewriteHost`（`sni = null`、`insecure = false`）；对脚本/油猴、SNI、关闭证书校验、动态 `${...}`、头/内容替换、未知字段逐项拒绝并说明原因（只写类别不回显值）；生成规则 ID 去重后的差异预览（接受/拒绝/跳过），用户确认后才写配置，编译/热更新/保存失败回滚。6 项单元测试用哨兵值覆盖合法转换、拒绝项、ID 冲突、畸形 JSON5、超限与确认前零写入；未在本机运行 GUI，文件/剪贴板交互需实机确认。
- **1.3 规则重叠/可达性分析增强（M，✅ 已完成）**：在现有只读 `RuleSet::audit` 上扩展保守集合证明：精确/通配 host 与路径前缀/子串的包含（`Unreachable`）、可证交集但互不包含（`PartialOverlap`）、host 正则无法证明但路径可证重叠（`NeedsReview`）；复杂正则路径与不相交集合不提示以避免误报。分析有规模上限（500 条/10,000 对/256 字符）、无网络、无自动修复；结果只显示规则 ID、分类与建议，不修改开关/顺序。`rule_audit` 模块随提交 `0698bc6` 落地，5 项单元测试覆盖精确/通配子集、前缀/子串包含、部分重叠、需人工审查、停用与默认零误报；CI run `50963315239` 全绿（97 passed）。
- **1.4 交互式修复动作（S，✅ 已完成）**：审计面板为每条提示提供“复制建议”（仅写剪贴板），仅为可证明不可达的 `Shadowed` 提示提供“修复”（停用该规则）。`rule_repair` 核心模块只做纯内存规划/应用/撤销（幂等，缺失/已停用规则不改），UI 点击后先显示待确认预览、确认后才写配置，编译/热更新/保存失败回滚，用户可随时重新启用。3 项单元测试覆盖规划来源、应用/撤销幂等、缺失规则处理；CI run `50967559433` 全绿（100 passed）。无静默自动修复、无自动调整字段、无联网。
- **验收**：不联网、不更改现有配置除非显式确认；默认配置零误报；上游导入不能静默丢弃无法映射项；UI 可撤销；相关文档更新。

### 阶段 2：桌面可靠性与基础产品化（2.1–2.3 已随 `v0.6.0` 发布；2.4 托盘待预研）

- **2.1 退出/停止恢复保护（M，✅ 已完成）**：跟踪本应用拥有的系统代理与已应用工具链代理状态；停止/退出前尝试恢复，恢复失败或仍有归属时显示阻塞式可操作面板（失败原因、重试恢复、手工恢复指引、明确强制退出），不静默退出或假成功；GPUI `on_window_should_close` 拦截关闭直到用户决策，窗口关闭会等待启动对账、代理启动与在途系统代理/工具链后台操作后基于缓存状态决定是否恢复（不在 UI 线程同步扫描工具链）；`Drop` 只做尽力清理。`exit_guard` 状态机纯逻辑、恢复结果可注入 fake（`evaluate_recovery`/`apply_decision`/`blocked_message`），不读写真实注册表；6 项单元测试覆盖无需恢复/成功/失败/缺失结果/重试/取消/强制退出。CI run `50973938081` 全绿（106 passed）。真实 Windows 恢复与窗口交互需用户实机验证。
- **2.2 开机自启（S/M，✅ 已完成）**：只写 `HKCU\...\Run` 的 `DevSidecarGPUI` 用户级项（无管理员/UAC/服务），默认关闭；设置页开关显式触发并显示成功/失败；`command_line` 保存前校验可执行路径与参数（非空、无控制字符、Windows 须 .exe、参数不含双引号），删除只删本应用值；`plan` 检测指向其他路径的同名旧项并提示、不静默覆盖。配置新增 `autostart: bool` 默认 false；注册表经 `AutostartRegistry` trait 注入、测试用内存 fake，不触碰真实注册表。5 项单元测试覆盖引号/非法输入、classify/plan、apply 可逆幂等；CI run `50978717480` 全绿（111 passed）。真实 Windows 写入/删除与登录启动由用户实机验证。
- **2.3 应用图标与版本元数据（S，✅ 已完成）**：图标为用户提供的插画裁剪（`assets/app-source.png` 360×360，经 `scripts/generate_app_icon.py` 圆角蒙版导出 16–256 多尺寸 `app.ico`，非上游商标，授权由用户自行确认）；Windows 构建经 `build.rs` + `winresource`（仅 `cfg(windows)` build-dependency）嵌入图标与 VERSIONINFO，版本取 `CARGO_PKG_VERSION`（0.4.0），FileDescription/ProductName 为 `DevSidecar GPUI`。窗口标题与关于页显示版本。CI 在 release 构建后校验 `FileVersionInfo`（FileVersion=ProductVersion=0.4.0）并解析 PE 资源目录确认 `RT_ICON(3)`、`RT_GROUP_ICON(14)`、`RT_VERSION(16)`、`RT_MANIFEST(24)`。`Cargo.lock` 经 CI 产物回写（新增 winresource 0.1.34）。无运行时网络/权限变化。CI run `50988622433`（首次实现）与 `50990336567`（裁剪版图标）均全绿（111 passed，PE 资源与版本字段校验通过，`Resource types = 3, 14, 16, 24`）；`Cargo.lock` 新增 `winresource 0.1.34` 已由 CI 产物回写。
- **2.4 托盘与最小化到托盘（L，预研门）**：先对 GPUI 0.3.0 的窗口/托盘能力做最小验证；若只能经 Win32 `Shell_NotifyIconW` 实现，评估消息循环与退出清理复杂度，确认可行后再排期。行为必须是“关闭到托盘仍保持代理/系统代理归属可解释”，托盘菜单提供显示、启停、退出，真正退出仍执行 2.1 的恢复保护并释放资源；不做无提示后台驻留。
- **验收**：恢复失败可见且可重试；自启可逆；图标/版本实际出现在 PE/窗口；托盘若预研不通过，记录结论并保留为未实现，不交付半成品。

### 阶段 3：自动 DNS 优选与用户态上游路由（`v0.8.0`，P2，opt-in 设计门已通过）

- **3.1 诊断目标白名单扩展（S/M，✅ 已完成）**：保留原 `github.com:443` 单目标分层诊断，并新增默认 7 目标测速白名单（可通过 `dns_routing.targets` 配置最多 16 个公开 DNS 域名）：`github.com`、`api.github.com`、`github.githubassets.com`、`avatars.githubusercontent.com`、`raw.githubusercontent.com`、`objects.githubusercontent.com`、`codeload.github.com`；只允许公开域名白名单，不接受 IP、端口、URL 或本地/保留域名；每个目标独立超时、候选去重、IPv4 优先、各来源共享最多 4 个候选；首个成功 DoH 与系统 DNS 的候选全部未通过 TLS/HTTP 校验且名额未满时，按固定顺序继续查询后续 DoH 解析器并用剩余名额补测不同地址，任一候选通过即停止。默认不探测。
- **3.2 候选测速结果缓存（M，✅ 已完成）**：每个目标在内存保存一份报告（时间戳、系统 DNS/DoH 摘要、每个候选的 TCP 延迟/错误、TLS 结果、最小 HTTP `HEAD /` 的响应状态/延迟/错误与最快可用 IP）；30 分钟过期，不落盘、不写 `traffic.jsonl`；新的“测速”覆盖缓存，重启进程清空。
- **3.3 用户态上游 IP 路由（L，核心交付，✅ 已完成）**：新增默认关闭的 `dns_routing` 配置（`enabled`、`auto_refresh` 默认 false；`refresh_interval_secs` 60–86400 默认 900；`probe_timeout_ms` 500–10000 默认 3000；`max_concurrent_targets` 1–4 默认 2；`targets` 默认 7 个 GitHub 目标，最多 16 个公开 DNS 域名并拒绝 IP、单标签及本地/保留域名）。用户显式开启并点击“应用最快 IP”后，只把未过期且同时通过 TLS 与 HTTP 响应校验的候选写入内存路由表；代理仅对未被 `rewrite_host` 改写的白名单原始目标连接选定 IP，保留原 Host/SNI 并继续使用内置可信根按原主机名校验证书；路由命中不使用上游 keep-alive 池。TCP 连接失败/超时或 MITM 上游 TLS/证书失败会淘汰该 IP、显示回退事件并透明回退一次系统 DNS；不透明 CONNECT 隧道中断时只淘汰路由供后续连接回退，不重放已传输数据。关闭路由开关、点击“恢复系统 DNS”或重启应用后回到系统 DNS；不修改系统设置。
- **3.4 自动刷新开关（M，设计门通过，✅ 已完成）**：先更新 `docs/SECURITY.md`、`AGENTS.md` 与 README 设计门，再实现。仅当 `enabled = true`、`auto_refresh = true` 且本地代理运行时，代理运行时任务按 `refresh_interval_secs` 对白名单做有界并发探测；只更新缓存与用户已手动应用过的路由，不自动应用未点击过的目标；手动应用的目标保留授权意图，连接失败淘汰、自动刷新撤下或整轮探测失败只撤下活动路由，后续刷新找到通过 TLS 与 HTTP 校验的候选会自动恢复这些目标，“恢复系统 DNS”、关闭路由开关、再次手动应用未包含该目标或重启应用则清除/替换意图；配置变更/关闭开关/停止代理/退出应用通过 watch 取消等待或中止在途探测并丢弃结果。默认安装与启动零外部探测。
- **3.5 网络诊断/设置 UI（M，✅ 已完成）**：网络诊断页新增“DNS 优选与用户态路由”面板，展示 7 个目标各自的系统 DNS/DoH 摘要、候选 TCP 延迟、TLS 与 HTTP 响应校验状态、最快可用 IP、当前选用 IP 与最近回退；提供“测速”“应用最快 IP”“恢复系统 DNS”“启用 DNS 优选路由”“自动刷新”控件，稳定 id 为 `dns-routing-probe`、`dns-routing-apply`、`dns-routing-clear`、`toggle-dns-routing`、`toggle-dns-auto-refresh`；每次操作有成功/失败 `Notice`，仅 TLS 与 HTTP 响应校验均通过且未过期的结果可应用。
- **3.6 ECH / Cloudflare 优选（XL，独立预研门）**：先验证当前 rustls 0.23/Tokio 栈是否支持 ECH（ESNI/ECHConfig、DNS HTTPS/SVCB 解析、失败回退）；若不支持或需要不安全降级，记录为“不实现”而非假装支持。若支持，必须默认关闭、仅白名单目标、证书校验不降级、ECH 失败明确回退 TLS 且不泄露敏感信息，另行安全评估后立项。
- **验收**：默认零外部探测、零系统网络设置修改；用户态路由失败回退且不误报成功；全部测试使用内存/回环 fake resolver 与连接器，不访问公网；用户实机验证由用户执行。

### 阶段 4：传输层深化与协议（P2/P3，可与阶段 3 并行部分工作）

- **4.1 客户端响应头跨首读分块复用（M，✅ 已完成）**：对满足客户端复用请求条件且非 WebSocket 的转发，若首次上游读取未包含完整响应头，在 `max_header_bytes` 内继续读取；首次读取受 `default_timeout_ms` 约束，后续读取共享一个不超过 `default_timeout_ms` 的完成截止时间。只有完整头到达后才按定长/chunked/close-delimited 判定并应用 `response_header_edits`，不满足复用条件时保留原关闭路径；已读取正文只作为前缀交给流式继电器，不整体缓存正文。超限、提前 EOF、读错、畸形头在向客户端写任何字节前返回 502/Failed 并关闭，超时返回 504/Failed；错误文本不回显头内容。6 项新增测试覆盖纯单元逐字节/分片响应头、恰在 `max_header_bytes` 边界、正文前缀保留、超限/EOF/畸形/超时，以及回环定长（含响应头编辑）/chunked/close-delimited 跨首读复用与 502/Failed 关闭；CI run `51013725671` 全绿（`ds-core` 131 passed / 0 failed）。
- **4.2 上游连接池资格解耦（M，✅ 已完成）**：上游池资格改为独立于客户端复用：非 WebSocket、未命中 DNS 路由、无 Content-Length/Transfer-Encoding/Expect/Upgrade（包括零长度 CL/chunked 空体）的 HTTP/1.1 上游安全无体方法 GET/HEAD/OPTIONS/TRACE 发送 `Connection: keep-alive` 并取用/放回池；客户端 HTTP/1.0/Connection: close 不排除。POST/PUT/PATCH/DELETE/未知方法、带请求体、Expect/Upgrade 仍发送 `Connection: close` 且不池化不重试。非复用客户端的可池化定长/chunked/HEAD 响应强制 `Connection: close`、移除 `Proxy-Connection` 并应用 `response_headers` 后关闭；HEAD 按无消息体处理且只有头后无已预读额外字节才池化。沿用 key、30 秒/每 key 4/总 16、陈旧连接丢弃并仅同一安全无体请求重试一次等安全条件；池化响应仍要求 HTTP/1.1 200–599、Connection token 仅 keep-alive/缺失、完整 clean 定长/chunked（HEAD 另行约束）。5 项新增测试含资格/响应模式纯单元、关闭客户端后定长复用、OPTIONS 后 chunked 复用、HEAD 后 GET 复用及 POST/带体 GET 不池化；CI run `51018930810` 全绿（`ds-core` 136 passed / 0 failed）。
- **4.3 请求体流式上传（L，✅ 已完成，opt-in 默认关闭）**：新增 `server.stream_request_body`（默认 false、旧配置兼容、启动读取/运行中锁定），UI 系统设置提供 `toggle-stream-request-body`。开启后对将被转发、非 WebSocket 的已知正数 `Content-Length` 或唯一精确 `Transfer-Encoding: chunked` 请求体启用有界流式：定长重建单个 `Content-Length`，按声明字节数每次最多 16 KiB 写入上游；chunked 重建 `Transfer-Encoding: chunked`（无 CL/Trailer），原样增量转发长度行（含扩展、单行 8 KiB 上限）与数据字节，逐块校验 CRLF，在声明每个新块前检查累计解码字节不超过 `max_request_body_bytes`，超限在该块发给上游前 400/Failed（先前块无法撤回、立即丢弃上游）；零长度块后的 trailer 单行 8 KiB/总量 64 KiB 有界校验但不转发，写空 trailer 终止段。均移除原逐跳/framing/Expect 头、强制上游 `Connection: close`、应用 `request_headers` 编辑；`Expect: 100-continue` 由代理本地回 100；每次读写/flush/等待响应受 `default_timeout_ms` 限制。流式请求不进入上游池、不自动重试、不启用客户端 keep-alive；错误映射 400/502/504 Failed，单条 TrafficRecord。`Content-Length: 0` 与无体请求仍走原路径。总上传墙钟时限、速率/并发配额未实现，不是公网加固上传网关。测试新增 6 项（固定长度 4 + chunked 2），覆盖默认/旧配置、计划函数、真实回环“前半/首块已到上游再发后半”、请求头编辑、Expect、chunked trailer 剥离与第二块超限；固定长度 run `51025559524`（140 passed），chunked run `51232836490` 全绿（`ds-core` 142 passed / 0 failed）。
- **4.4 WebSocket 加固（M，✅ 可选空闲超时已完成；未新增握手审计元数据）**：保留 101 后原始双工透传，不解析帧、不按总寿命截断、不合成 Close 帧。新增 `server.websocket_idle_timeout_secs`（默认 `0` 关闭且旧配置兼容，合法 `0` 或 `1..=3600` 秒，启动读取/重启生效；配置文件高级选项，无新增 UI）。默认 `0` 仍走既有 `copy_bidirectional`；非 0 仅对确认的 WebSocket 101 隧道启用原始字节双向中继：任一方向读/写任意原始字节（不识别 opcode/ping/pong/掩码/消息）都会重置共享空闲期限，每方向读取缓冲 16 KiB，正常 EOF 保留半关闭语义。双向均无活动达到配置秒数时取消中继并关闭连接，不发送额外 Close 帧、不自动重连；仍只记单条 `TrafficRecord`，超时记 `Failed`/status 101 且错误含 `WebSocket 空闲超时`。不透明 CONNECT、非 101 响应与其他 Upgrade 不受影响；`default_timeout_ms`/`max_request_body_bytes` 不替代该超时。未实现握手审计元数据、消息内容检查、消息大小/速率/并发限制或协议级限流。新增 2 项测试：配置默认/旧配置兼容/范围校验；回环以非帧原始字节持续活动 1.25 秒（超时 1 秒）仍双向回显，停止后约 1 秒关闭、上游收到全部 5 字节、统计 Failed/101/空闲超时。run `51237467462` 全绿（`ds-core` 144 passed / 0 failed）。
- **4.5 HTTP/2 与 HTTP/3（XL，🧭 预研/RFC 已完成，暂缓实现）**：新增 [RFC 4.5](RFC-4.5-HTTP2-HTTP3.md)，评估 `h2`/`hyper` 与 `quinn`/`h3`/`h3-quinn` 的版本/许可证/rust-version、ALPN、HPACK/头部上限、流控与背压、上游池交互、MITM 下 h2 终止、Extended CONNECT、降级、QUIC/UDP/0-RTT/重放风险。结论：本轮不引入任何依赖、不广告 ALPN h2/h3、不改变默认 HTTP/1.1；不透明 CONNECT 内的 h2 仅是 TCP 透传，h3（QUIC/UDP）不能由当前 CONNECT 承载。若未来有明确需求，先做默认关闭的“下游 h2 MITM + 上游 h1”独立原型并过 G1 门槛；HTTP/3 需独立 RFC 与 MASQUE/UDP 方案。
- **4.6 动态/模板头改写（默认不实施）**：当前头编辑有意只做静态、经校验的键值；任意模板/变量/正则/脚本不进入默认计划。若未来确需有限动态字段，必须先改 `AGENTS.md`/安全文档，限定封闭变量集合、严格注入校验与回滚，不支持任意 JS/表达式。

### 阶段 5：跨平台、PAC 与工具链扩展（P2/P3）

- **5.1 macOS/Linux 自动系统代理（L，🚧 部分完成：命令后端/fake runner 首增量；未实机验证）**：保留 Windows HKCU `Internet Settings`/WinINet 现有实现。新增 `system_proxy/portable.rs`：macOS 通过参数数组调用 `networksetup`，对 `-listallnetworkservices` 返回的未禁用服务设置/关闭 HTTP 与 HTTPS 手动代理并传绕过域；关闭时持续处理其余服务后报告首个错误。Linux 首版仅 GNOME `gsettings`，设置 HTTP/HTTPS host/port、非空 `ignore-hosts`，最后设 `mode` 为 `manual`；关闭仅设 `none`。所有命令不使用 shell/sudo；地址作为 ASCII 主机/IP+有效端口（IPv6 必须方括号）校验，绕过项去空白/拒绝控制字符/最多 128 项。状态解析 gsettings GVariant 与 networksetup `Enabled/Server/Port`，错误返回可见。`is_supported` 扩展到 macOS/Linux，UI 按平台显示实现说明与未实机验证提示；其他 Unix 仍手配。新增 6 项 fake runner 测试：GNOME 参数/转义/顺序、状态解析/关闭、部分失败不激活 mode、macOS 启用服务过滤/绕过/状态/关闭尽力处理、地址/绕过校验；原 150 项保持通过，CI run `51266869010` 全绿（`ds-core` 156 passed / 0 failed）。限制：无 macOS/Linux 真实命令执行/授权/权限/网络生效验证；不保存/恢复应用前原生代理端点或绕过列表，关闭仅恢复直连状态；平台原生 bypass 语义未保证；KDE/环境变量与其他变量未实现。
- **5.2 PAC 生成与增强/Overwall 模式（M/L，设计门；🧭 静态预览/复制首增量已完成，系统写入/Overwall 未实现）**：新增纯函数 `generate_pac_preview` 与代理规则页只读预览/复制（`pac-preview-script`、`pac-copy-script`）。PAC 按启用规则（含 pass）的精确 host 或 `*`/`?` 通配做 host 级保守选择，忽略 path 粒度（可能多路由但不会漏路由）；命中返回单个 `PROXY <client_address>`、不附 DIRECT 回退；未命中 DIRECT；无启用规则全部 DIRECT。启用 host 正则/无法安全表示模式时整个 PAC 回退为全 PROXY 并报告规则 ID；停用规则忽略、重复模式去重。代理 endpoint 仅允许受限 ASCII host/port 字符并拒绝空白/控制/超长输入（IPv6 方括号可用）。按钮只写剪贴板，不写文件、Windows AutoConfigURL/注册表、不执行脚本、不新增配置字段；不读取远程脚本。新增 3 项纯函数测试，CI run `51247509616` 全绿（`ds-core` 149 passed / 0 failed）；未在本机运行 GUI/浏览器 PAC 引擎或写真实 AutoConfigURL。将 PAC 写入系统设置、Overwall/增强模式、远程脚本仍为后续独立设计门，当前不得描述为已实现。
- **5.3 xget / free-eye 类扩展（M，🚧 部分完成：Xget GitHub 下载静态模板）**：新增 `xget-github-release-example` 与 `xget-github-archive-example` 两个内置静态模板，仅对 `github.com` 的 Release `/owner/repo/releases/download/...`、`/owner/repo/releases/latest/download/...` 与 archive zip/tar.gz 路径以 302 重定向到公共 Xget 实例前缀 `https://xget.xi-xu.me/gh`；不覆盖 raw host 或普通仓库路径，不自动启用，不下载/执行远程规则、脚本或 Node 插件，不探测镜像。模板说明与 SECURITY 明确 Xget 官方 README 标注预部署公共实例仅评估/试用、生产应自托管，第三方会看到仓库/文件请求与来源 IP，可用性与隐私不保证。新增 1 项测试验证默认停用、host/path/302 前缀、命中的下载路径及不匹配 issues/raw host；CI run `51251400429` 全绿（`ds-core` 150 passed / 0 failed）。未在本机运行 GUI 或访问镜像验证可用性；free-eye 未核实可静态表达的公开语义，本轮未添加；不引入远程插件或脚本。后续 2027-01-01 增量将 `github-release-mirror` 与 `xget-github-release-example` 扩展为同时匹配 `releases/latest/download/...`，新增 1 项回归测试（PR #126，CI run 53141503957 通过）。
- **5.4 npm 镜像环境变量自动化（设计门；🧭 安全导出已完成，持久自动化设计门完成但暂缓实现）**：新增纯函数 `package_source_environment_snippet` 与工具链卡片预览/复制，仅对 npm/pip 生成 PowerShell `$env:NPM_CONFIG_REGISTRY = '...'`/`$env:PIP_INDEX_URL = '...'` 或 cmd `set "VAR=..."` 临时包源片段。URL 复用 HTTPS、无内嵌凭据、无查询串/片段校验，并额外限定 ASCII 安全字符 `[A-Za-z0-9:/._~+-]` 与 2048 字节上限；只输出包源变量，不含代理变量。UI 仅在 Applied 的 `applied_source`（或官方默认）及 NotApplied 的已识别内置预设/官方默认显示片段；Modified、Invalid 或无法识别的自定义 `observed_source` 不生成，避免错误导出。按钮 id `toolchain-env-powershell-<tool>`/`toolchain-env-cmd-<tool>`，只写剪贴板并提示仅当前 shell 生效；不落盘、不执行、不写环境变量/注册表，不读取剪贴板，不新增配置字段。新增 2 项纯函数测试（四种 npm/pip × PowerShell/cmd 精确输出、Git 拒绝、危险 URL/字符拒绝）；CI run `51243960287` 全绿（`ds-core` 146 passed / 0 failed）。未在本机运行 GUI/真实 shell；完整持久环境变量自动化、快照/应用/恢复/外部修改冲突检测仍为后续独立设计门，不得描述为已实现。 设计门新增 [RFC 5.4](RFC-5.4-ENV-AUTOMATION.md)：评估仅 Windows 当前用户 `HKCU\Environment` 的两个固定变量、原文快照/值类型保留、Applied/Modified/Invalid 状态机、应用/恢复冲突拒绝、部分失败回滚、`WM_SETTINGCHANGE` 广播局限、原始值敏感性与 fake backend 测试门槛；当前结论 No-Go for now，继续只提供临时复制片段，不实现持久写入/自动恢复。
- **5.5 远程配置拉取与合并（当前非目标；本地规则包导出/预览及显式确认合并/替换已实现）**：默认继续离线，不自动拉取远程规则，远程 URL 拉取/合并仍需先决定信任、签名、来源与回滚模型，当前不做。首增量新增 `rule_bundle`：`export_rule_bundle` 将当前全部规则导出为严格 JSON（格式 `dev-sidecar-gpui.rules`、版本 1，≤256 条）到剪贴板，保留完整静态字段（可能含敏感头/URL，明确警告且不脱敏）；`preview_rule_bundle` 从剪贴板严格校验格式/版本、≤512 KiB、空/重复 ID、未知嵌套字段（逐键对照规范化结构和编译校验），返回相同、同 ID 不同、新 ID、新 ID 同语义（host+path+action）、包中不存在的当前 ID 的规则 ID/计数，不返回值/描述。UI id `rule-bundle-copy`/`rule-bundle-inspect`；预览本身只读。后续增量新增 `parse_rule_bundle`/`plan_rule_bundle_apply`（合并/替换、新 ID 强制停用、结果≤1024 并编译）与 UI id `rule-bundle-merge`/`rule-bundle-replace`/`rule-bundle-confirm`/`rule-bundle-cancel`：策略选择只生成待确认状态，确认后才编译、热更新、原子保存并备份 `config.json5.bak`，任一步失败回滚内存与热表。远程 URL 拉取/签名信任、完整配置备份与跨机恢复仍未实现；剪贴板实际交互需用户实机验证。
- **5.6 Tampermonkey / 响应脚本注入（长期非目标）**：不在代理进程内执行 JS、不下载油猴脚本；保留 `mock`/`redirect`/静态头等声明式能力作为替代。不将“未迁移”误写成“计划实现”。
- **5.7 P2P / 共享节点（长期非目标/阻塞）**：上游本身处于受控发布状态，本重写缺少鉴权、端到端加密、滥用控制与合规评估；除非用户明确变更产品目标，不立项。

### 阶段 6：交付工程（`v1.0` 候选）

- **6.1 Windows 安装包（L）**：评估并选定打包方式（如 MSIX/Inno Setup/NSIS 之一，需评估维护成本、CI 安装、卸载与用户配置保留策略），在 CI runner 上构建安装包并验证文件布局、快捷方式/卸载、用户数据位于 `%USERPROFILE%\.dev-sidecar-gpui` 不被升级覆盖；默认当前用户安装，不要求管理员。
- **6.2 代码签名（M，外部条件）**：需要有效的签名证书/密钥与 CI secrets 管理（不写仓库、不输出令牌）；CI 对产物签名并用 `signtool`/等价工具验证，Release 记录签名策略与指纹；无私钥环境继续明确“未签名”，不得把未签名描述为已签名。
- **6.3 自动更新（L，依赖签名）**：只有在 6.2 完成后实现：HTTPS 签名更新清单、内嵌公钥验签、版本递增/回滚保护、代理运行/系统代理恢复保护下暂缓安装、用户确认后再替换；校验失败/网络失败保持旧版本并提示。更新源、隐私与失败恢复写入安全文档，不做静默后台自更新。
- **6.4 发布与验证门**：每个版本（含 v1.0 候选）必须 main 对应 CI 全绿、附件来自同 run、记录大小与 SHA-256；实机运行由用户执行并在记录中标注未验证项。

### 设计门、非目标与决策记录

| 项目 | 当前处置 | 理由/前置条件 |
|---|---|---|
| 远程配置自动拉取/合并 | 不作为默认目标 | 与不自动信任远程内容冲突；只做本地配置导入/导出；远程信任模型需安全评审 |
| Tampermonkey/响应脚本注入 | 不实施 | 不在代理执行远程 JS，替代为声明式动作与模板 |
| P2P/共享节点 | 不实施/阻塞 | 上游受控发布、缺鉴权/滥用/合规模块 |
| 自动持久写环境变量 | 默认不做 | 先做显式导出/复制；完整自动化需新策略与快照恢复设计门 |
| 自动改写系统 DNS/hosts | 不实施 | 阶段 3 只做进程内上游 IP 路由，不改系统设置 |
| 动态/模板/正则头改写 | 不实施 | 保持静态键值安全边界；需设计门 |
| 响应自动解压 | 不实施 | 会改变载荷/编码/长度与上游语义，保持透明转发 |
| PAC/Overwall、自动 DNS 刷新、ECH、HTTP/2/3、托盘/签名/更新 | 需设计门或预研 | 分别见 5.2、3.3/3.4、3.6、4.5、2.4、6.2/6.3；HTTP/2/3 的 4.5 预研结论为暂缓实现（No-Go for now），不通过 G1 则保持未实现 |

### 建议执行顺序（第一批可立即开工的独立增量）

1. 阶段 0：完成 `main` 实机回归并发布 `v0.5.0`，冻结基线。
2. 阶段 1：规则模板库（1.1，已完成）→ 上游 JSON5 安全转换器（1.2，已完成）→ 重叠/可达性分析（1.3，已完成）→ 交互式修复动作（1.4，已完成），阶段 1 全部完成，发布 `v0.6.0`。
3. 阶段 2：退出/停止恢复保护（2.1，已完成）→ 开机自启（2.2，已完成）→ 图标/版本元数据（2.3，已完成）；2.4 托盘先做独立 spike，再决定是否纳入 `v0.7.0`。
4. 阶段 3：诊断白名单（3.1，已完成）→ 候选缓存与用户态路由（3.2/3.3，已完成）→ UI（3.5，已完成）→ 显式 opt-in 自动刷新（3.4，已完成）；ECH 单独立项，不在首版承诺。
5. 阶段 4：4.1 跨首读头复用、4.2 上游池资格解耦、4.3 可选请求体流式上传、4.4 可选 WebSocket 空闲超时均已完成；4.5 HTTP/2/HTTP/3 预研/RFC 已完成，结论为暂缓实现（No-Go for now），不引入依赖、不改变默认 HTTP/1.1；未来需独立 G1 原型/评审。
6. 阶段 5：5.4 安全导出、5.2 静态 PAC 预览、5.3 Xget 静态模板、5.4 持久自动化设计门（No-Go）、5.5 本地规则包只读校验预览、5.1 macOS/Linux GNOME 命令后端首增量均已完成；原系统代理配置快照恢复/KDE、5.2 系统 PAC 写入/Overwall、free-eye/其他扩展、规则包显式应用/完整配置备份/远程同步、5.4 持久实现、5.5+ 其余需设计门/外部条件。

### 每项工作包的跟踪方式

- 每进入一个阶段，在 timeline 建立独立树：根节点为阶段目标，叶节点拆为“实现 / 测试 / 文档 / CI 回写”四个可验收任务；每次提交后记录真实 run ID、测试计数与产物摘要，CI 失败时只按真实诊断修复。
- 每个子项完成后更新 `docs/MIGRATION.md` 状态表（✅/部分/未迁移/非目标）与风险边界；`README.md` 的“已实现/尚未迁移”摘要不得早于 CI 与文档更新宣称完成。
- 本计划的优先级顺序是建议：如用户指定先做某一项，先确认其是否触及设计门，再按同一 DoD 执行。


## 非目标与声明

本项目不声称与上游行为完全一致，也不代表上游官方。迁移时应以本项目的规则 schema 重写配置，而不是直接把上游 `remote_config.json5` 交给本程序；两者结构不同，本项目不会执行其中的脚本、远程 URL 或插件配置。
