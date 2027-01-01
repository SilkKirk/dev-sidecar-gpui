# 剩余功能迁移与功能调整方案

> 复核日期：2026-12-26
> 审查基线：本地 `docs/progress-fup19c`（`9b2bdbe`），能力内容与 GitHub `main`（`803cb2b`，PR #66 合并后）等价；最新正式发布为 `v0.8.0`（包含 `v0.7.1` 的可靠性修复与 `v0.7.1` 后合并的功能/可靠性增量，Windows x64 未签名单文件 exe；历史版本保留用于追溯）。
> 文档定位：这是**后续执行计划**，不是新的完成度声明。它补齐现有迁移台账中尚未完成、仍为子集、只经过源码审查或需要继续调整的项；实际状态仍应以合并后的源码、真实 CI 与用户实机记录为准。

本轮只读核对了 `ds-core`、`ds-gpui`、CI 配置、迁移/配置/安全文档及 GitHub 合并状态；没有在本地编译、运行可执行文件、修改系统代理或证书。本文中的“已合并”不等于“已发布”或“已实机验证”。

> **实施状态（2026-12-26）**：W01–W03 首轮已合并 `main`（`d7d8bff`）；W01 的 Ubuntu portable core 门禁成立，macOS 托管 runner 连续三轮无法启动，已从必需 matrix 移除并保留为外部阻塞，不代表 macOS 已验证；W03 共享私有原子写入与 Windows ACL/Unix 0600 已合并且仍不等同于跨用户 ACL 实机验收；CA 两文件提交崩溃恢复已由 PR #84 补齐（私有提交意图与下次加载恢复），操作跨进程锁由 PR #87 补齐（私有 `.operations.lock`），仍不等同于真实断电/硬件损坏或系统 store 原子性；W02 已同步当前状态。W04 首步已合并为 `main` `49a6f617`，完成状态类型化与失败可见；Windows/GNOME 完整受管字段观察与 v3 归属记录由 PR #85 补齐（run `51921130146` Windows 279 / Ubuntu 280 passed，新增 4 项测试），外部修改 ProxyEnable/ProxyOverride 或 HTTPS/ignore-hosts 可拒绝覆盖，v1/v2 与 macOS 保持端点回退；持久补偿进度、完整逐项回滚、macOS 原值与 GPUI 异步取消仍待后续。**W05 已合并为 `main` `75f2edbf`（run `51749402250` 合并后全绿）**：自启读取 NotFound 边界、退出恢复缺失结果判失败及生产统一 `RecoveryOutcome` 完成，实机注册表/登录/弹窗仍待用户验证。**W07 首阶段已合并为 `main` `98f91ec3`（run `51752849044` 合并后全绿）**：缓冲请求体总期限、framing 错误脱敏、响应头/写回期限与 WebSocket 单向错误取消完成；run `51751278607` Windows 228 / Ubuntu 227 passed，每目标配额、隧道总寿命和统一剩余总预算尚待后续（每目标配额后由 PR #82 补齐，见下）。**W08 已合并为 `main` `f12c07ed`（run `51761146520` 合并后全绿）**：流量 JSONL 有界轮转/保留、进程内串行写入、活动文件私有权限与写失败健康告警完成，run `51759595747` Windows 233 / Ubuntu 234 passed；无跨进程锁，真实磁盘满/只读挂载/ACL 拒绝与长跑仍待实机验证。**W10（PR #74）**完成工具链私有意图、目标同目录原子替换与启动/首次触碰恢复，run `51811730497` Windows 241 / Ubuntu 242 passed；断电/硬件损坏绝对持久性、其他工具并发写同一配置及真实工具/GPUI 实机仍待验证。**v0.7.1 已正式发布**（Windows x64 未签名单文件，tag 指向 `e29f6cdf`；run `51815775664` Windows 241 / Ubuntu 242 passed），详见 FUP 第 18 节。**W11 首增量（PR #76，v0.7.1 后未发布）**完成 npm/pip POSIX shell 包源临时片段与单引号转义，run `51817627107` Windows 242 / Ubuntu 243 passed；只复制文本、未运行真实 shell/GUI，Yarn/Berry、更多预设与 Git no-proxy 仍待后续。**W12（PR #77，v0.7.1 后未发布）**完成规则包 1024 条/4 MiB 限额对齐、导出序列化字节检查和最大规模/精确边界测试，run `51820455196` Windows 245 / Ubuntu 246 passed；超大字段导致序列化超过 4 MiB 的合法配置仍会被导出拒绝，真实大包剪贴板/GUI 未实机验证。**默认数据目录隔离（PR #79，v0.7.1 后未发布）**将 `APP_DIR_NAME` 改为 `.dev-sidecar-gpui`、`DEVSIDECAR_HOME` 保持最优先并新增 `home_from` 单测，run `51823159771` Windows 246 / Ubuntu 247 passed；不自动迁移或删除旧 `.dev-sidecar`，现有 `v0.7.1` 附件仍使用旧目录，真实 GUI/迁移未实机验证。**W06 剩余（PR #81，v0.7.1 后未发布）**新增 `ds_core::certutil` 有界执行器（变更 300 秒、查询 15 秒、4 MiB 输出）并统一安装/预览/移除，run `51901533128` Windows 259 / Ubuntu 260 passed；Root 列表截断报无法确认，真实 Windows certutil/Root 交互与 GUI 重复点击仍待实机验证。**W07 每目标并发配额（PR #82，v0.7.1 后未发布）**新增 `server.max_concurrent_per_target`（默认 32，允许 1–512，旧配置兼容），按协议/规范化上游主机/端口/有效 SNI 限制在途 HTTP/WebSocket 交换与不透明 CONNECT 隧道，超限在读取/转发请求体、连接上游或写成功响应头前返回 503/Failed 不排队，结束/失败自动释放；本地动作不占额度、MITM 外层不单独计数、空闲池不计，仍无隧道总寿命与统一剩余总预算。run `51904149592` Windows 264 / Ubuntu 265 passed，新增 5 项测试；真实公网/TLS MITM 长连接与 GUI 仍待实机验证。**W07 隧道可选空闲/总寿命（PR #83，v0.7.1 后未发布）**新增 `server.opaque_connect_idle_timeout_secs`（默认 0 关闭，允许 0 或 1–3600 秒，仅不透明 CONNECT）与 `server.tunnel_total_timeout_secs`（默认 0 关闭，允许 0 或 1–86400 秒，不透明 CONNECT 与确认 WebSocket 101），默认 0 保持既有 `copy_bidirectional` 无限长；到期取消并关闭两侧、记 Failed/200 或 Failed/101，不合成 Close 帧、不重试，本地期限不淘汰 DNS 路由。run `51907313771` Windows 270 / Ubuntu 271 passed，新增 6 项测试；真实公网/TLS MITM 长连接、浏览器/GUI 与统一剩余总预算仍待后续或实机验证。**CA 根证书对提交崩溃恢复（PR #84，v0.7.1 后未发布）**新增私有严格 JSON 意图 `ca/root-ca-pair.intent.json`（v1、上限 256 KiB、含新私钥副本），在替换证书/私钥前记录上一 SHA-256/缺失状态与新 PEM；`ensure`/`reset` 先校验并补齐未完成提交，同步写入失败回滚旧对并仅双恢复成功才清意图，外部修改/损坏/超限/非普通文件拒绝覆盖并保留证据。run `51911851778` Windows 275 / Ubuntu 276 passed，新增 5 项测试；不含跨进程 CA 锁、真实断电/硬件损坏与系统 store 原子性，Windows ACL 拒绝与 GUI 并发操作仍需实机验证。**W04 完整字段归属（PR #85，v0.7.1 后未发布）**为 `SystemProxyStatus` 新增 Windows/GNOME 原始观察 `observed`，`ownership.json` 升级 v3 保存预期 `applied` 并完整比对，外部改 Windows ProxyEnable/ProxyOverride 或 GNOME HTTPS/ignore-hosts 等会拒绝恢复覆盖；v1/v2 与 macOS 回退端点匹配，bypass 统一规范化。run `51921130146` Windows 279 / Ubuntu 280 passed，新增 4 项测试；真实注册表/gsettings、macOS 原值/恢复、GNOME 非 manual 完整观察、持久进度/异步取消仍需实机或后续。**W08 日志跨进程锁（PR #86，v0.7.1 后未发布）**新增私有 `traffic.jsonl.lock` 与标准库独占 OS 文件锁，覆盖清理/轮转/追加/flush，500 ms 有界等待超时只使该日志行进入健康告警且不阻塞代理；各实例 seq 独立、外部工具绕过/删锁与真机多进程压力仍待验证。run `51924118289` Windows 281 / Ubuntu 283 passed，新增 3 项测试。**CA 操作跨进程锁（PR #87，v0.7.1 后未发布）**为公共 `ensure/reset` 增加私有 `ca/.operations.lock` 独占 OS 锁（5 秒有界等待），覆盖意图恢复/读取/生成/提交，锁错误在修改前报错；run `51926340189` Windows 283 / Ubuntu 285 passed，新增 2 项测试；外部工具绕过/删锁、真实多进程压力与断电仍待验证。**W04 macOS 逐服务原值（PR #88，v0.7.1 后未发布）**新增 `MacOsOriginalProxy`/`MacOsServiceProxy`/`MacOsProxyEndpoint` 与 `ObservedSystemProxy::Macos`；macOS `status()` 读取全部启用服务的 HTTP/HTTPS 有效状态/端点与 bypass，启用前保存逐服务快照，完整字段相等才允许恢复；空 bypass 以 `Empty` 清除，服务列表变化或启用认证的代理拒绝覆盖，单平台快照校验拒绝混用；run `51930474409` Windows 287 / Ubuntu 289 passed，新增 4 项测试，真实 macOS 命令、认证代理/服务列表变化与 GUI 仍待实机。**W04 GNOME 非 manual 观察（PR #89，v0.7.1 后未发布）**GNOME `status()` 始终读取并校验 `mode`、HTTP/HTTPS host/port 与 ignore-hosts 六字段，仅 `mode=manual` 时 `enabled=true`/展示端点，非 manual 返回 `enabled=false`/`server=None` 但 `observed` 保留完整六字段；移除未用 `supported_status`；run `51932236809` Windows 288 / Ubuntu 290 passed，新增 1 项测试，真实 GNOME 与 GUI 仍待实机。**W11 Yarn Classic 代理（PR #90，v0.7.1 后未发布）**新增 `Tool::YarnClassic` 与用户级 `~/.yarnrc` 管理，只按 Classic 的 `key "value"` 语法规整 `proxy`/`https-proxy`，保留注释/其他项/换行并复用私有快照、意图、跨进程锁、外部修改拒绝与崩溃恢复；Yarn Classic 不适用于 Berry `.yarnrc.yml`，环境变量片段仍拒绝（包源后续由 PR #93 补齐）；run `51934157921` Windows 291 / Ubuntu 293 passed，新增 3 项测试，真实 Yarn/CLI、Yarn Berry、更多预设与 Git no-proxy 仍待后续。**W11 Yarn Berry 代理（PR #91，v0.7.1 后未发布）**新增 `Tool::YarnBerry` 与用户主目录 `~/.yarnrc.yml` 管理，只对零缩进顶层 `httpProxy`/`httpsProxy`（含引号键）按 YAML `key: "value"` 规整，保留嵌套 `networkSettings`、注释、其他配置与换行并复用私有快照/意图/跨进程锁/冲突/崩溃恢复；不改项目级 `.yarnrc.yml`（可能覆盖），环境变量片段仍拒绝（包源后续由 PR #93 补齐）；run `51936326267` Windows 294 / Ubuntu 296 passed，新增 3 项测试，真实 Yarn Berry CLI/项目 rc 覆盖/更多预设/Git no-proxy 仍待后续。**W11 更多包源预设（PR #92，v0.7.1 后未发布）**将 npm/pip 预设集中到 `ds-core::package_source_presets`，新增经 HTTPS 真实包索引端点核验的腾讯云/华为云 npm 与阿里云/腾讯云/华为云 PyPI 预设（共 npm 4 个、pip 5 个），UI 移除本地副本；新增 1 项纯函数测试校验唯一性与三 shell 片段可用性；run `51938627886` Windows 295 / Ubuntu 297 passed，静态预设不代表可用性/完整性背书，真实镜像下载与剪贴板/GUI 仍待用户实机确认。**W11 Yarn 包源（PR #93，v0.7.1 后未发布）**为 Yarn Classic `registry` 与 Berry 顶层 `npmRegistryServer` 增加显式 HTTPS 包源预设（复用 npm 预设表）、共享代理/包源快照、任意顺序应用、clear 保留包源、只读脱敏观察与不安全 URL 拒绝；Yarn 仍不生成环境变量片段，Berry 项目级 rc 覆盖边界不变；run `51940829348` Windows 298 / Ubuntu 300 passed，新增 3 项测试，真实 Yarn CLI/镜像下载/GUI 仍待实机。**W11 Git no-proxy（PR #94，v0.7.1 后未发布）**新增 `toolchain.git_no_proxy`（默认空，最多 64 个 ASCII 精确主机/组件级 `*` 模式）并在 Git 应用代理时写 `http.<scheme>://<pattern>/.proxy` 空值覆盖；重应用清理上一快照旧覆盖，恢复/clear 整体还原；配置/快照/意图校验拒绝未规范化、非 Git 携带或篡改值；run `51947073527` Windows 302 / Ubuntu 304 passed，新增 4 项测试，真实远程 Git 网络与 GUI 仍待实机。以下工作包和设计门保持有效。

> **W17 PAC 尾点修复（2026-12-26）**：W03 列表中的 PAC 尾点缺口已由 PR #96 修复（run `51957060903` Windows `ds-core` 305/`ds-gpui` 3、Ubuntu 307 passed），非正则规则/PAC 主机模式共用归一化；该 PR 仍只读预览，后续 PR #98 补本地剪贴板来源抽取，系统 PAC 与 Overwall 未实现。

> **W17 主机模式消费点一致性（2026-12-26）**：PR #97 将同一非正则归一化用于规则审计证明/全主机警告、拦截主机展示、模板去重与规则包同语义比较（run `51960560602` Windows `ds-core` 308/`ds-gpui` 3、Ubuntu 310 passed，新增 3 项测试）；正则原文保留，审计仍为保守只读启发式。

> **W17 本地 PAC 域名源导入（2026-12-26）**：PR #98 实现明文/标准 base64 GFWList 与简单 ABP 域名行的剪贴板导入（仅内存、固定语法、原/解码各 1 MiB、最多 2048 模式、错误不回显输入；run `51963319844` Windows `ds-core` 313/`ds-gpui` 4、Ubuntu 315 passed，新增 6 项测试）；后续 PR #99 补显式本地文件选择与有界读取（run `51965981643` Windows `ds-core` 313/`ds-gpui` 5、Ubuntu 315 passed）；不自动读取/下载更新、不修改规则或系统设置，不是完整 ABP 引擎或 Overwall。

> **W04/FUP-11 快照上限与 bypass 配置校验（2026-12-27）**：PR #104（run `52067546875` Windows `ds-core` 316 / `ds-gpui` 6、Ubuntu portable core 318 passed）将 Windows `ProxyOverride` 快照上限按字段放宽到 256 KiB（`ProxyServer` 仍 8 KiB），接受旧版 dev-sidecar 约 19 KiB 绕过列表与最大合法配置（128 × 1024 字节），并让 `Config::validate` 在加载/保存时调用共享 `validate_bypass`（超过 128 项、单项超过 1024 字节或含控制字符即拒绝）；持久补偿/逐项回滚、UI 异步取消与统一剩余总预算仍待后续。

> **W07 统一剩余总预算（2026-12-27）**：PR #105（run `52072795399` Windows `ds-core` 320 / `ds-gpui` 6、Ubuntu portable core 322 passed）引入 `TransferBudget`（`started + transfer_total_timeout_ms` 截止、`min(default_timeout_ms, 剩余)`），覆盖请求体读取、上游连接/TLS、上游请求写/flush、响应头读取/聚合、响应头/正文写回、流式中继与收尾 flush/shutdown、CONNECT 200 写回/TLS 接受/解密首头读取；本地状态/错误响应仍以 `default_timeout_ms` 为整次上限；流式上传整体由剩余预算包裹映射 504，内部单次空闲读仍为 400；隧道建立后的中继不变。真实公网/TLS MITM 长连接与 GUI 仍待实机验证。

> **W04 系统代理失败补偿进度与逐字段回滚（2026-12-27）**：PR #106（run `52079875850` Windows `ds-core` 325 / `ds-gpui` 6、Ubuntu portable core 327 passed）新增私有 `system_proxy/compensation.json`（严格 JSON v1、`deny_unknown_fields`、共享私有原子写入器），在启用失败且记录带 `applied` 时先保存原值/应用后快照、已恢复字段标签与固定原因类别；`recover_compensation` 按受管字段比较当前观察，冲突时拒绝覆盖并保留补偿与归属记录（只报告字段标签），全部等于原值才清理，仍有待恢复字段则保存进度供重试；`enable_owned`/`disable_owned` 与 GPUI 启动先处理遗留补偿记录。GPUI 的手动系统代理操作、状态读取、停止/退出/重试恢复、启动对账与开发工具配置操作（应用代理/切换包源/恢复）均已后台化；仍缺平台级单步原子回滚、命令取消/共享总预算与目标平台实机验证。

> **W04 GPUI 系统代理操作异步化（2026-12-27）**：PR #107（run `52082726995` Windows `ds-core` 325 / `ds-gpui` 8、Ubuntu portable core 327 passed，新增 2 项 UI 纯逻辑测试）新增 `SystemProxyUi` 与 `SystemProxySlot`：设为系统代理/恢复直连、启动后自动设置与状态读取改由后台线程执行、800 ms UI tick 应用结果；同一时刻至多一个在途操作（重复点击只提示），只接受最新状态读取（旧结果丢弃），归属标记/状态/提示仅在操作 ID 仍匹配时更新。启动对账仍同步调用；无操作取消与跨命令共享总预算。

> **W04 GPUI 停止/退出/重试恢复后台化（2026-12-27）**：PR #108（run `52085182724` Windows `ds-core` 325 / `ds-gpui` 10、Ubuntu portable core 327 passed，新增 2 项 UI 纯逻辑测试）新增 `RestoreTrigger`/`RestoreReport`/`RestoreCompletion`/`RestoreSlot`：停止代理、窗口退出与“重试恢复”的归属状态恢复改由后台线程 `ds-restore-owned` 执行并由 UI tick 应用；窗口关闭时先保持打开、成功后才退出、失败显示阻塞恢复面板；`exit_requested`/`restore_cancelled` 处理恢复期间再次退出与取消；恢复期间阻止启停代理、系统代理与开发工具操作。启动对账仍同步，无操作取消/共享总预算。

> **W04 GPUI 启动系统代理对账后台化（2026-12-27）**：PR #109（run `52088193217` Windows `ds-core` 325 / `ds-gpui` 11、Ubuntu portable core 327 passed，新增 1 项 UI 纯逻辑测试）新增 `SystemProxyStartupReport`/`SystemProxyCompletion::Startup` 与 `ds-system-proxy-startup` 线程：启动补偿恢复、状态读取与遗留归属识别改由后台执行、UI tick 应用；读取期间系统页显示“读取中”，启停代理、系统代理按钮与窗口关闭等待（关闭请求记录 `exit_requested`），线程创建失败回退同步。无操作取消/共享总预算。

> **W04 GPUI 开发工具配置操作后台化（2026-12-27）**：PR #110（run `52090907820` Windows `ds-core` 325 / `ds-gpui` 12、Ubuntu portable core 327 passed，新增 1 项 UI 纯逻辑测试）新增 `ToolchainCompletion`/`ToolchainSlot`/`ToolchainUi` 与 `ds-toolchain` 线程：应用代理、切换包源、恢复开发工具配置改由后台执行、UI tick 按操作 ID 应用（单在途、未知/过期结果丢弃、线程启动失败报错并释放操作槽，执行期间页面提示）；核心层锁/快照/意图/回滚语义与恢复路径清理不变。无操作取消/共享总预算。

> **W06/W04 GPUI CA 准备与重新生成后台化（2026-12-27）**：PR #111（run `52093784430` Windows `ds-core` 325 / `ds-gpui` 13、Ubuntu portable core 327 passed，新增 1 项 UI 纯逻辑测试）启动 `ensure` 改由 `ds-ca-init` 线程（失败回退同步）、重新生成改由 `ds-ca-reset` 线程，`CaCompletion` 由 UI tick 应用；准备期间显示“准备中”并拒绝并发证书操作，重新生成单在途、过期结果丢弃、线程启动失败报错；安装/移除流程内的 `ensure` 仍同步。无操作取消/总预算。

> **W06/W04 GPUI 证书安装/移除流程 `ensure` 后台化（2026-12-28）**：PR #112（run `52209493693` Windows `ds-core` 325 / `ds-gpui` 13、Ubuntu portable core 327 passed）新增 `CaCompletion::Fingerprint`：Windows 安装、移除预览与移除确认的 certutil 工作线程先执行 `ensure`，成功后回传指纹，失败作为操作错误返回（不产生待确认、不执行删除、不显示假成功）；原有线程创建失败保护与非 Windows 同步指引分支保持并记录为边界。

> **W04 portable 系统代理共享总预算（2026-12-28）**：PR #113（run `52212556969` Windows `ds-core` 329 / `ds-gpui` 13、Ubuntu portable core 331 passed，新增 4 项测试）为 macOS `networksetup` / Linux GNOME `gsettings` 命令加入 60 秒共享总预算：`OperationBudget` 通过线程局部作用域覆盖嵌套入口，每条命令超时取 `min(15 秒, 剩余预算)`，预算耗尽在启动后续命令前报错；Windows 注册表路径不变，仍无操作取消/中断与真实平台实机记录。

> **W09 规则热表回滚失败提示真实性（2026-12-28）**：PR #114（run `52216173993` Windows `ds-core` 329 / `ds-gpui` 14、Ubuntu portable core 331 passed，新增 1 项 UI 纯逻辑测试）新增 `rule_rollback_notice` 并接入规则开关、修复、模板、JSON5 导入与规则包应用：回滚内存后尝试重载运行中旧规则，重载失败同时报告原始/重载错误并提示运行中规则可能与内存不一致、需停止并重启代理，不再忽略该错误或误报已回滚运行中规则。

> **W09/安全：JSON5 本地规则文件有界读取（2026-12-28）**：PR #115（run `52219123651` Windows `ds-core` 329 / `ds-gpui` 15、Ubuntu portable core 331 passed，新增 1 项 UI 纯逻辑测试）新增 `read_rule_import_file`：本地 JSON5 规则文件只读普通文件并按 512 KiB 上限有界读取，拒绝超大文件/非 UTF-8/读取失败且错误不回显路径；不再无界 `read_to_string` 整体载入内存或吞错，读取失败保留现有预览与配置。

> **W17 本地 PAC 无尾域锚导入（2026-12-28）**：PR #116（run `52223899009` Windows `ds-core` 330 / `ds-gpui` 15、Ubuntu portable core 332 passed，新增 1 项 core 测试）让本地 GFWList/ABP 域名导入同时接受 `||domain^` 与无尾 `||domain`，均保守生成精确域名 + `*.domain`；路径/选项/通配符/例外/非法行仍跳过并计数，仍只读预览、不完整 ABP 引擎、无实机/线上样本验证。

> **W03/W09 配置读取有界上限（2026-12-28）**：PR #117（run `52227705934` Windows `ds-core` 331 / `ds-gpui` 15、Ubuntu portable core 333 passed，新增 1 项 core 测试）新增 `MAX_CONFIG_FILE_BYTES`（8 MiB）与 `read_config_file_bounded`：`config.json5` 加载与保存前备份读取先确认普通文件并按 8 MiB 有界读取；超限/非普通文件/非 UTF-8 拒绝且不覆盖原文件、不生成新 `.bak`。未做真实磁盘满/只读挂载实机。

> **W03/W04 归属与补偿记录有界读取（2026-12-28）**：PR #118（run `52231131055` Windows `ds-core` 332 / `ds-gpui` 15、Ubuntu portable core 334 passed，新增 1 项 core 测试）新增 `MAX_SYSTEM_PROXY_STATE_BYTES`（1 MiB）与 `read_bounded_state`：`ownership.json`/`compensation.json` 加载要求普通文件并按 1 MiB 有界读取；超限/非普通/非 UTF-8 报错且保留证据，不改变字段校验、原子写入或补偿语义。

> **W03/W06 CA 文件与提交意图有界读取（2026-12-28）**：PR #119（run `52239248998` Windows `ds-core` 333 / `ds-gpui` 15、Ubuntu portable core 335 passed，新增 1 项 core 测试）新增 `MAX_CA_PEM_FILE_BYTES`（1 MiB）与 `read_bounded_from_file`：CA 根证书/私钥、回滚副本与 `root-ca-pair.intent.json` 均要求普通文件并有界读取（PEM 1 MiB、intent metadata+二次校验 256 KiB）；超限/非普通/非 UTF-8 报错保留证据，不改变 CA 生成/恢复/锁与证书 store 语义。

> **W03/W10 工具链目标配置、快照与意图有界读取（2026-12-28）**：PR #120（run `52242573091` Windows `ds-core` 334 / `ds-gpui` 15、Ubuntu portable core 336 passed，新增 1 项 core 测试）新增 `MAX_TOOL_CONFIG_BYTES`（4 MiB）/`MAX_TOOL_STATE_BYTES`（64 MiB）与 `read_bounded_text`：目标配置、快照与事务意图读取要求普通文件并有界读取，超限/非普通/非 UTF-8 报错保留证据；不改变 v1/v2 快照兼容、崩溃事务、跨进程锁与目标格式语义。

> **W04 启动时工具链恢复与状态检查后台化（2026-12-28）**：PR #121（run `52246291169` Windows `ds-core` 334 / `ds-gpui` 16、Ubuntu portable core 336 passed，新增 1 项 UI 纯逻辑测试）新增 `ToolchainCompletion::Startup` 与 `ds-toolchain-startup` 线程：启动时的 `recover_pending_all`/`inspect_all` 移到后台线程（线程启动失败回退同步），UI tick 应用状态与合并后的恢复错误提示；检查期间开发工具页提示并拒绝开发工具配置操作。`Drop` 仍为尽力同步清理，无操作取消/共享总预算。

> **W04 本地代理启动后台化（2026-12-28）**：PR #122（最终 run `52259250811` Windows `ds-core` 334 / `ds-gpui` 17、Ubuntu portable core 336 passed，新增 1 项 UI 纯逻辑测试）新增 `ProxyStartSlot` 与 `ds-proxy-start` 线程：`start_proxy` 的绑定监听、CA `ensure`、Tokio 运行时创建移到后台线程并由 UI tick 应用结果；启动期间重复启动/停止与重新生成 CA 被拒绝或提示、窗口关闭等待并在完成后继续退出；线程启动失败报错且不启动代理。另为 8 个测试文件的时间戳临时目录追加进程内原子序号，修复 Windows 并行测试撞名；`RunningProxy` 自身语义不变。

> **W04 系统代理写入顺序（2026-12-28）**：PR #123（最终 run `52267419455` Windows `ds-core` 339 / `ds-gpui` 17、Ubuntu portable core 341 passed，新增 5 项 core 测试）统一写入顺序：Windows 启用/恢复先写 `ProxyServer`/`ProxyOverride` 最后写/恢复或删除 `ProxyEnable`，macOS 启用先为全部启用服务写端点与绕过列表再统一切换 HTTP/HTTPS 状态、恢复先恢复全部绕过与已启用端点再恢复状态；中途字段写入失败不会提前激活任意服务。仍是多步平台写入，不宣称单步原子事务。

> **W04/W09 退出判断等待后台任务并去掉 UI 线程工具链扫描（2026-12-29）**：PR #124（最终 run `52429584959` Windows `ds-core` 339 / `ds-gpui` 18、Ubuntu portable core 341 passed，新增 1 项 UI 纯逻辑测试）新增 `ExitBackground`：窗口关闭等待系统代理/工具链启动对账、本地代理启动、恢复在途及系统代理/工具链动作在途，完成后基于缓存 `toolchain_statuses` 与系统代理归属决定退出或后台恢复；`begin_guarded_exit` 不再在 UI 线程同步 `inspect_all`，恢复线程仍重新检查实际状态；`Drop` 直接调用清理 helper。恢复/阻塞/取消退出语义不变。

> **W04 系统代理操作协作取消（2026-12-29）**：PR #125（[CI 52439405424](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52439405424)，Windows 核心 346 / 界面 19、Ubuntu 核心 348，通过）支持在命令或字段写入前取消。启用失败仍尝试补偿，完整快照恢复中途取消可保留重试记录；外部冲突拒绝覆盖。运行中的命令不强制中断，目标平台实机未测。

> **W04 恢复失败补偿、Linux GNOME 检测与备份上限（2026-12-29，PR #126，CI run 52691097546 通过）**：完整快照恢复开始前先保存 `reason = "restore_failed"` 的私有补偿记录，成功后清理；恢复中取消时更新为 `restore_cancelled`，重试继续按逐字段冲突检查；Linux 按桌面会话环境变量识别 GNOME，非 GNOME 返回不支持且不执行 `gsettings`；系统代理界面文案改为“恢复原配置”；规则包与完整配置备份上限提升到 16 MiB（`MAX_CONFIG_FILE_BYTES * 2`），导出与导入统一校验。仍需目标平台实机验证与 CI 结果。

> **W11 Yarn 包源环境片段（2026-12-29，PR #126，CI run 52691097546 通过）**：`package_source_environment_snippet` 增加 Yarn Classic `npm_config_registry`（Yarn 1 的 npm 配置兼容环境变量）与 Yarn Berry `YARN_NPM_REGISTRY_SERVER`，复用同一 HTTPS/无凭据/无查询/ASCII 白名单与三种 shell 格式；UI 工具链导出源允许 Yarn，三种 shell 均可生成。真实 Yarn CLI 与目标平台仍待实机验证。

> **W06 非 Windows 安装指引后台化（2026-12-29，PR #126，CI run 52691097546 通过）**：非 Windows 点击“安装证书”时 `CertificateAuthority::ensure` 改由后台线程 `ds-ca-guide` 执行，经 `CaCompletion::InstallGuide` 由 UI tick 显示手动信任指引/错误；线程创建失败回退同步；准备期间沿用 `cert_install_running` 拒绝并发证书操作。GPUI 非 Windows 平台仍未构建验证，真实平台指引需实机确认。

> **W10 Git 配置命令有界等待（2026-12-30，PR #126，CI run 52691097546 通过）**：工具链写入/清理 Git 配置的 `git config --file` 改经 `run_git_config_bounded` 执行：stdin 置空、stdout/stderr 独立线程排空且各仅保留 1 MiB、15 秒超时后 kill/wait 直接子进程并报错；新增超时终止测试。不承诺终止 Git 派生后代进程，不改变 Git 目标事务与冲突语义。

> **W03/W09 无效配置备份私有化（2026-12-30，PR #126，CI run 52693511744 通过）**：`ConfigStore::backup_invalid_config` 复用有界普通文件读取与共享私有原子写入器，UI 不再使用无界 `std::fs::copy`；超限/非普通文件不生成备份，Unix 0600/Windows 受保护 DACL。新增边界与权限测试。

> **W03 锁文件私有化与输入上限校验（2026-12-30，PR #126，CI run 52691097546 通过）**：`.config.json5.lock` 与 `toolchain/.operations.lock` 改由共享私有锁原语 `state_file::open_private_lock` 创建（Unix 从创建起 0600、Windows 受保护 DACL），并补 Unix 0600 测试；不再先以默认权限打开再补权限。工具链目标配置写前临时文件在 Unix 从创建起 0600，新建目标为 0600，已有目标替换前恢复原权限（不修改 ACL）。`Config::validate` 新增 `server.max_header_bytes`（256..=1048576）、`server.max_request_body_bytes`（1..=268435456）与 `server.default_timeout_ms` 上限（≤86400000）范围校验，拒绝 0、过小或超出上限的配置。锁文件仍为空文件、只用于跨进程串行。

## 1. 结论与执行顺序

1. **项目不是“主要功能还没写”。** `v0.7.1` 已累积发布 `v0.7.0` 之后合并的可靠性修复：系统代理归属与 Windows/GNOME 原值恢复、状态读取失败可见与未知值失败关闭、证书安装核验和 Windows 当前用户 Root 移除、配置备份/规则包应用、连接与请求速率上限、流式传输总时限、日志轮转与健康告警、跨进程日志文件锁、工具链跨进程锁/私有快照/崩溃事务等。不能重新计作待迁移，也不能直接拿旧版 `v0.7.0` 的二进制验证这些修复；仍应按本文保留可选隧道期限默认关闭与真实长连接待实机验证、统一剩余总预算、macOS 逐服务原值恢复的实机验证、CA 真实断电/系统 store 原子性边界与真实实机项等边界。
2. **最先要补的是“可信基线”，不是扩充插件。** 跨平台测试修复与 Ubuntu `ds-core` 门禁已落地（macOS 托管 runner 仍为外部阻塞）；系统代理归属文件、CA 私钥和工具链快照的本机敏感数据/崩溃一致性缺口已由 W03/W10 与后续 PR 补齐；请求体读取、响应头/握手与收尾 I/O 的超时旁路及原始头值入错误日志问题已由 W07 修复；恢复失败补偿已改为恢复前持久化。
3. **第二批是完整事务和可恢复性。** 系统代理已有 Windows/GNOME/macOS 原值快照、状态未知失败关闭、完整受管字段归属比对与失败后的私有补偿进度（`system_proxy/compensation.json`：按字段核验、外部冲突拒绝、可重试恢复），portable 多命令操作已有 60 秒共享总预算；仍缺平台级单步原子回滚与强制中断正在运行的子进程/写入（已支持命令/字段间协作取消）；工具链目标/快照崩溃恢复已完成，CA 两文件进程中断恢复已由 PR #84 补齐，仍不等同真实断电/系统 store 原子性；Unix 系统代理的手动操作、状态读取、停止/退出/重试恢复与启动对账均已后台化。
4. **高级能力按价值与设计门推进，不把它们混入可靠性修复。** 自定 TLS 根/系统根/mTLS、镜像 failover、工具链扩展、系统 PAC 各有独立威胁模型；父代理、代理环境变量/CA bundle、HTTP/2/3、ECH、Overwall、远程脚本、P2P 等不能因“剩余功能”一词被解释为已承诺实现。
5. **建议顺序：** `W01–W03`（可信合并与危险写入）→ `W04–W10`（事务、超时、隐私、日志、验收）→ 按产品选择 `W11–W19` → `W20` 交付工程。每个工作包独立提交、独立回滚，不以一个大版本一次性推进。

## 2. 当前基线与已完成边界

### 2.1 证据状态

| 项目 | 本轮核实 |
|---|---|
| 最新发布 | `v0.8.0`（2026-12-27）的 Windows x64 未签名单文件 exe；保留 `v0.7.1` 的可靠性修复，并包含默认目录隔离、系统代理完整字段观察、`certutil`/CA 恢复与锁、每目标配额/可选隧道寿命、日志跨进程锁、Yarn/包源/Git no-proxy、只读生效概览、PAC 本地域名源导入与保存回滚等增量；主 CI run `51973228916`、Release ID `498609391`；仍不含系统 PAC 自动写入、持久环境变量自动化、统一剩余总预算与目标平台实机验证。 |
| 源码 | 当前分支 `feat/system-proxy-cancel` 基于本地 `main`（PR #120 基线），包含 #121–#125 与 2026-12-29 本分支未提交修改；未合入/未发布，实际完成度以源码、CI 与用户实机记录为准。 |
| 跨平台门禁 | Windows 运行 fmt/clippy/test/build；Ubuntu `core-portability` 运行 `ds-core` clippy/test。macOS 托管 runner 仍因排队/启动问题未列入必需 matrix，不能视为已实机验证。 |
| 验证边界 | CI 与源码只能证明构造和核心测试通过；真实注册表、`networksetup`、`gsettings`、`certutil`、剪贴板、文件对话框和代理生效均需用户实机确认。 |

### 2.2 已合并、无需重新立项

- **P0 收口类：** FUP-01 的基线文档/“关于与迁移”主修正、FUP-02 的归属文件与启动认领、FUP-04 的错误路径原始 target 脱敏、FUP-12 的自启删除错误传播、FUP-13 的配置原子写/保存回滚、FUP-14 的 IPv6 绑定、FUP-15 的规则审计截断、FUP-22 的只允许回环监听。
- **功能类：** FUP-16 的 DNS 路由过期/失败撤下与全候选诊断、FUP-17 的规则包合并/替换/确认回滚、FUP-18 的本地完整配置备份、PR #28/#51/#55/#65 的叶证书缓存及 Windows 根证书安装核验/显式移除。
- **部分交付：** FUP-11 已有 Windows 三值和 GNOME 六字段快照；FUP-19 已有叶证书缓存、Windows store 成员核验与当前指纹移除；FUP-20 已有工具链跨进程锁、私有临时文件和原子快照；FUP-21 已有总连接、缓冲请求体、流式上传并发、全进程速率、响应体及流式传输总时限等增量。

这些成果只关闭了对应验收中已覆盖的路径。下面列出的 FUP-11、FUP-19、FUP-20、FUP-21 剩余项仍然成立；本轮还发现了几项旧台账没有单列或描述不够准确的具体缺口。

## 3. 本轮新增确认的调整项

这些是“需要修改调整”的优先证据，不只是文档里的未来功能清单。

| 问题 | 当前证据 | 影响与处理方向 |
|---|---|---|
| 系统代理归属文件替换有失档窗口 | `system_proxy/ownership.rs:125-143` 先写临时文件，随后删除旧文件再 rename；未 `sync_all`，Unix 未从创建起设私有权限 | 崩溃/rename 失败可能丢失唯一归属记录；Windows 旧记录也可能不再存在。改为不先删旧文件的原子替换、唯一临时名、同步与私有权限，失败注入测试覆盖每个阶段。 |
| CA 生成/重置非事务、私钥权限有窗口 | `ca.rs:85-95` reset 先删旧证书/私钥再生成；`:128-132` 先普通写私钥再 chmod，忽略 chmod 结果，Windows 无 ACL | 生成失败会毁掉旧根；Unix 创建时可能短时按默认权限可读，Windows 无额外限制。先写新版本到私有临时文件、校验、原子提交，失败保留旧根；纳入 Windows 当前用户 ACL。 |
| 请求体读取仍未受超时约束 | `proxy.rs:1752` 的 `read_request_body(...).await`；`:3783-3788`、`:3921-3950` 内部读取直接 await | 首头后停发或慢滴的定长/chunked 请求可长期占用连接/缓冲许可。整个正文读与 100 Continue 写共享剩余总期限，失败 400/Failed、不连上游、释放许可。 |
| 超时存在旁路或不共享剩余预算 | `proxy.rs:2317-2323` 调用的 `read_rewritten_response_head` 在 `:3612` 直接 await；CONNECT 握手/写回与若干 flush/shutdown 也无期限；部分流式复制每次使用完整 `default_timeout_ms` | 实际可超过承诺的单次/总墙钟上限。统一 `min(单次超时, 剩余总预算)`，头已发出后不改状态、记 Failed 并关闭、不得伪造终止块。 |
| 错误文本可能把原始头值带入日志 | `proxy.rs:3836/3840/3931-3936` 把 Content-Length、chunk 长度原文拼进错误，随后经 `:1757` 等路径写入 `TrafficRecord.error`/JSONL | 违背“不记录请求头/正文元数据”的隐私边界。客户端响应和日志只写稳定类别、上限或安全数字；用哨兵值验证响应、内存记录、JSONL 均不泄露。 |
| 工具链“目标文件已改、快照尚未写”无崩溃恢复 | `toolchain.rs:322-356` 先改目标文件，再读回，最后 `save_state`；运行时失败可回滚，但进程崩溃会留下已改配置而无快照 | 升级/后续恢复会把应用改动误认为原始配置。引入写前恢复意图记录，启动时按目标哈希与意图推进或回滚；外部冲突仍拒绝覆盖。 |
| 启停/退出检查仍可能把“不知道”当“没有” | `autostart.rs:127-131` 用 `.ok()` 吞读取错误；`exit_guard.rs:77-89` 把缺失恢复结果当成功；`system_proxy.rs:70-88` 默认化读取失败 | 注册表权限错误、恢复任务未上报结果、系统代理状态读取失败时可能错误显示关闭或放行退出。改为错误可见、缺失结果失败关闭（fail-closed），未知不得等同 Disabled。 |
| 便携后端/命令和 CA 辅助命令仍有边界外调用 | `system_proxy/portable.rs` 的单命令超时不等于整次操作截止；UI 仍同步调用；CA 安装/移除的 hash/list 辅助调用无同等可取消保证 | 单条命令 15 秒不能阻止多服务/多步操作长时间占住界面。命令全部离开 UI 线程，增加操作 ID、整次期限与取消；界面不能因结果过期而乱序更新。 |
| 配置保存缺保存锁、唯一临时名和目录同步 | `config.rs:360-362` 临时名仅含 PID；`:372-376` 文件同步后 rename，未同步父目录，也无进程内/跨进程保存锁 | 并发保存或保留旧备份的竞争可能互相覆盖/留下不一致。统一原子写策略，失败保留旧文件并显式报告；配置备份与 v1 兼容测试保持。 |
| PAC 预览存在尾点漏覆盖 | `pac.rs:59` 保留 host 尾点，而生成脚本 `:141-143` 移除尾点；精确/通配条件由前者生成 | 规则 `example.com.` 可生成浏览器 host 永不命中的条件，与“宁可多代理不得漏规则”的承诺冲突。复用规则归一化语义并补尾点/通配测试；仍只读预览。 |
| 规则包上限与合法配置不一致 | `rule_bundle.rs:16/66` 最多 256 条；`config.rs:16` 合法配置允许 1024 条 | 合法大配置无法完整导出/往返，现有“完整配置备份”不能替代规则包语义。统一限额并校准字节上限，保持旧 v1 包兼容。 |
| 旧台账与当前事实漂移 | `MIGRATION.md:57/83/149/184` 仍有“GNOME 不还原/规则包无应用/完整备份未实现”；`SECURITY.md:44/48` 仍称 macOS/Linux 均不还原原值；`MIGRATION-FOLLOWUP.md:3/167` 把 FUP-03 写成已实现且总体仍“待排期” | 用户会按旧说明操作或误判支持范围。以一次独立文档提交统一状态源，历史章节保留为时间点快照；先修事实，再开发新功能。 |

## 4. P0：先建立可信基线

### W01 跨平台核心测试门（FUP-03；S）

- **现状：** 测试仍可能把 macOS/Linux 的 `is_supported()` 断言成与 Windows 相同，其他 Unix 测试也可能走到真实 `gsettings`/`networksetup`；PR #18 未合并。CI 只有 Windows。
- **修改：** 将“测试断言/fake 隔离修复”和“Ubuntu/macOS `ds-core` clippy/test”分开推进；Ubuntu 作为可立即落地的门禁，macOS 受 runner 排队影响时保留独立状态，不把它写成代码失败或实机验证。只测试 portable core，不声称 GPUI 在 Linux/macOS 已可构建。
- **验收：** Windows 与 Ubuntu 的核心检查均绿；macOS 成功后补记 run；所有会写系统设置的测试只用 fake；不再以源码存在或 Windows 编译替代平台支持验证。

### W02 单一口径与文档同步（FUP-01 持续项；S）

- **修改：** 以“能力 × 状态（已合并/仅发布/仅实机待验/部分/未做/门槛/不做）× 证据 × 下一步”维护一份当前状态；本轮方案只作为执行计划，不另造第三套完成度。更新 `MIGRATION.md` 当前状态、`SECURITY.md` 的 GNOME/macOS 差异、README 架构和限制、UI“关于与迁移”及 FUP 顶部时间点说明；历史发布记录不回写为今天的事实。
- **验收：** 全仓搜索不再出现与源码相反的“未实现/不还原”断言；每项能力只标注一种现状；v0.7.0 发布记录明确保留“当时快照”，新候选另建记录。

### W03 本机敏感状态的原子、私有写入（本轮新增；M）

- **范围：** `system_proxy/ownership.json`、`ca/root-ca.key` 与证书对、`toolchain/*.json`、配置文件及其 `.bak`；只保护应用自己的状态文件，不改变 Git/npm/pip 目标文件的权限。
- **修改：**
  - 抽出一致的安全文件写入语义：同目录唯一临时文件、创建即私有、内容写入并同步、原子替换、失败清理且保留旧版本；不采用“先删旧文件再改名”的 Windows 兼容写法。
  - Windows 对 CA 私钥、工具链快照和归属记录收紧到当前用户，先限制目录/文件再写入敏感内容；Unix 从创建起即以 0600 打开并检查实际结果，不能只做 best-effort chmod。
  - CA 生成先写新证书/私钥并自校验，再提交；reset 未成功前保留旧对，避免毁掉已信任的根。进程中断恢复进一步由 PR #84 的私有 `ca/root-ca-pair.intent.json` 补齐：下次 `ensure`/`reset` 校验并前向补齐或拒绝覆盖外部变化，同步失败仍回滚旧对。
  - 配置保存补唯一临时名、保存互斥与父目录持久化；保留 `.bak` 和旧备份校验兼容。
- **验收：** 在临时写入、同步、替换各点注入失败，文件始终是完整旧版或完整新版，归属记录绝不消失；Unix 权限测试、Windows ACL 构造测试不触碰真实用户目录；CA 重置失败后旧证书/私钥仍能加载。不得输出私钥或原始快照到日志。
- **实施状态（2026-12-28）：** `config.json5` 加载与保存前备份读取已由 PR #117 增加普通文件校验与 8 MiB 有界上限（`MAX_CONFIG_FILE_BYTES`/`read_config_file_bounded`），超限/非 UTF-8/非普通文件报错且不覆盖原文件、不生成新 `.bak`。PR #118 进一步为 `system_proxy/ownership.json` 与 `compensation.json` 加载加入普通文件 + 1 MiB 有界读取（`read_bounded_state`），超限/非普通/非 UTF-8 报错且保留证据。PR #119 为 CA PEM/私钥/回滚副本读取加入普通文件 + 1 MiB 上限，并为 root-ca-pair.intent.json 的 metadata 后读取加入 256 KiB 二次有界校验，超限/非普通/非 UTF-8 报错保留证据。PR #120 为工具链目标配置（4 MiB）、快照与事务意图（64 MiB）读取加入普通文件 + 有界上限与 UTF-8 校验，超限/非普通/非 UTF-8 报错保留证据；其余本机状态写入边界不变。

## 5. P1：可靠性收口后再扩展功能

### W04 系统代理完整事务与跨平台收口（FUP-11；L）

- **问题：** `SystemProxyStatus` 只有 enabled/server 布尔投影；真实读取失败被默认成未开启；GNOME 只按 mode 与 HTTP host/port 判归属；macOS 无原值快照；操作是同步命令。
- **修改分四步：**
  1. **可观察状态：** `status()` 返回可区分 Known/Enabled/Disabled/Unavailable(reason) 或等价结果；所有后端读取错误上抛/可见，绝不因读取失败跳过原值恢复。
  2. **完整快照和冲突：** 为每个被管理字段建立可比较基线；Windows 含空绕过删除、GNOME 的 HTTPS 与 ignore-hosts 任一变化也能发现；macOS 按每个可管理网络服务保存 HTTP/HTTPS 端点、启用状态与 bypass，处理禁用服务、空列表和网络服务变化。
  3. **可补偿事务：** 非活动字段先写、启用最后；每步记录进度与补偿信息。失败先按已完成步骤回滚，回滚失败保留归属/事务和可操作提示，不清标记、不报成功。启动时仍只认“当前状态是本应用写入”的遗留，不覆盖用户之后的手动选择。
  4. **界面不阻塞：** 真实命令离开 GPUI 主线程；增加操作 ID、整次总预算、取消及过期结果丢弃；不把单条命令 15 秒写成整次操作保证。Linux 检查实际 GNOME/`gsettings` 能力，非 GNOME 明确不支持而非伪成功。
- **验收：** fake 后端覆盖读取错误、外部仅改 HTTPS/bypass、空 bypass、逐项写入失败、逐项恢复失败、取消、重复应用幂等与 v1/v2 兼容；Windows、macOS、Ubuntu GNOME 分别有用户实机记录。仅能在 W01、W03 后合并。
- **实施状态（2026-12-26）：** 可观察状态/未知值失败关闭已由早期 W04/W05 落地；PR #85 完成 Windows/GNOME 完整受管字段观察、v3 `applied` 预期与完整匹配、陈旧 v1/v2 端点回退及 bypass 统一规范化（run `51921130146` Windows 279 / Ubuntu 280 passed，新增 4 项测试）；PR #88 补 macOS 逐启用服务的 HTTP/HTTPS 有效状态、端点与 bypass 观察/原值快照及恢复，含空 bypass `Empty` 清除、服务列表变化/启用认证代理拒绝与单平台快照校验（run `51930474409` Windows 287 / Ubuntu 289 passed，新增 4 项测试）；PR #89 使 GNOME `status()` 在非 manual 模式也读取并校验全部六字段并返回完整 `observed`，同时保持 `enabled=false`/`server=None`（run `51932236809` Windows 288 / Ubuntu 290 passed，新增 1 项测试）。PR #106（run `52079875850` Windows `ds-core` 325 / `ds-gpui` 6、Ubuntu 327 passed，新增 5 项测试）补齐启用失败后的私有 `system_proxy/compensation.json` 持久补偿进度、按受管字段核验、外部冲突拒绝与可重试恢复；PR #107/#108/#109 已把手动系统代理操作、状态读取、停止/退出/重试恢复与启动对账后台化（含操作 ID/过期结果丢弃、exit_requested/restore_cancelled 语义）；PR #113 为 portable 命令加入 60 秒共享总预算（每条命令 `min(15 秒, 剩余)`，嵌套入口复用外层截止，预算耗尽在启动后续命令前报错）；PR #121 把启动时的工具链恢复与状态检查移到后台线程 `ds-toolchain-startup`（线程启动失败回退同步，检查期间提示并拒绝操作）；PR #122 把本地代理启动（绑定监听、CA ensure、Tokio 运行时创建）移到后台线程 `ds-proxy-start`（启动期间提示/等待，线程启动失败报错）；仍缺平台级单步原子回滚、运行中命令的强制中断与真实平台实机记录；完整匹配依赖后端观察，不能把 fake 测试当作实机验证。PR #123（run `52267419455`，新增 5 项 core 测试）统一系统代理写入顺序：Windows 启用/恢复先写 `ProxyServer`/`ProxyOverride` 最后写、恢复或删除 `ProxyEnable`；macOS 启用先写全部启用服务的端点与绕过列表再统一切换状态，恢复先恢复全部绕过与已启用端点再恢复状态；仍是多步平台写入，不等于单步原子事务。PR #124（run `52429584959`，新增 1 项 UI 纯逻辑测试）让窗口关闭等待系统代理/工具链启动对账、本地代理启动及在途系统代理/工具链后台任务完成后，基于缓存 `toolchain_statuses` 决定退出或后台恢复，不在 UI 线程同步 `inspect_all`；`Drop` 直接调用清理 helper；恢复线程仍重新检查实际状态。PR #125（源码 run `52439405424`，新增 7 项 core 与 1 项 UI 纯逻辑测试）新增系统代理操作协作取消：portable 在每条命令前、Windows 在每个注册表字段写入前检查取消并停止后续步骤，当前运行中的子进程/写入不被打断；启用失败后的补偿/回滚在抑制取消作用域内执行；GPUI 保存活动取消控制并提供“取消系统代理操作”按钮，实际取消才警告，普通错误和补偿失败仍报错。完整快照恢复中途取消会尝试保留 `restore_cancelled` 记录供重试；不强制中断运行中的命令。

### W05 自启与退出保护的“未知值”处理（FUP-12 后续；S）

- **修改：** `AutostartRegistry::read` 只把明确的 NotFound 当不存在，权限/解码错误返回上下文；`evaluate_recovery` 中已拥有资源缺恢复结果时判失败，不再当成功。生产调用只保留一条状态转换路径，避免测试状态机与界面各自汇总产生偏差。
- **验收：** fake 注册表/资源恢复注入“缺结果、权限拒绝、损坏值”；UI 不得显示为已关闭/已恢复；强制退出仍只能由用户确认。真实 Windows 登录启动和恢复回归由用户执行。

### W06 CA 生命周期闭环（FUP-19 剩余；M，部分需门槛）

- **本轮修改：** W03 的事务/权限与 reset 修复；为证书安装/移除及 hash/list 辅助命令统一有界等待、超时回收与可见状态，避免旧根被删却新根未成；界面在运行中重复点击只产生一个操作结果。Windows store 核验继续只声称“当前用户 Root 列表成员”，不声称系统策略/浏览器信任。
- **保留边界：** 保留当前指纹两步移除、未知/旧根不静默清理；重置后的旧根仍由用户按指纹处理。非 Windows 自动安装/移除、链构建/浏览器信任验证是独立平台门，不在本工作包中偷偷加入。
- **验收：** reset 故障注入保留旧根；命令超时/非零/部分匹配与重复点击均有结果；真实 Windows certutil 与 store 交互由用户确认，不在 CI 修改系统证书。
- **实施状态（2026-12-26）：** certutil 有界执行/Root 列表核验与显式移除由 PR #81 补齐；两文件提交的私有意图与进程中断恢复由 PR #84 补齐（run `51911851778` Windows 275 / Ubuntu 276 passed，新增 5 项测试），仍不等同于真实断电/硬件损坏绝对持久性或系统证书 store 原子性。PR #87 新增公共 `ensure/reset` 的私有 `ca/.operations.lock` 独占 OS 锁（5 秒有界等待，覆盖恢复/读取/生成/提交；run `51926340189` Windows 283 / Ubuntu 285 passed，新增 2 项测试），协作本应用实例不再并发生成/重置 CA；锁不防外部工具绕过或删改锁/CA 文件，PR #111（run `52093784430` Windows `ds-core` 325 / `ds-gpui` 13、Ubuntu portable core 327 passed，新增 1 项 UI 纯逻辑测试）把 GPUI 启动 CA 准备与“重新生成根证书”移到后台线程（`ds-ca-init`/`ds-ca-reset`），UI tick 应用结果，单在途与过期结果丢弃、线程启动失败报错；Windows 安装/移除流程的 `ensure` 后续由 PR #112 移入后台线程；2026-12-29 修改将非 Windows 安装提示分支的 `ensure` 也移入后台线程 `ds-ca-guide`（线程创建失败回退同步，经 `CaCompletion::InstallGuide` 由 UI tick 显示手动信任指引）。仍缺非 Windows 自动安装/完整信任验证及真实多进程压力/断电实机确认。

### W07 传输时限、取消与剩余资源边界（FUP-21/36；L）

- **必须修复（本次审计新增）：**
  - 定长/chunked 请求体从首头/100 Continue 到完整读取使用一个总期限，每次 I/O 用剩余时间；超时/早退/读错明确映射 400/Failed，许可释放。
  - 所有响应头读取、CONNECT 握手/写回、flush/shutdown 与流式复制都使用单次时限与总预算的较小值；超时后若已写头只记 Failed/关闭，不补假终止块，绝不重试带体请求。
  - 单方向 WebSocket 中继出错立即取消双向，不等另一方向自然结束；保留正常 EOF 的半关闭语义与单条统计。
  - 原始 Content-Length、块长、行文本等不受信输入不得进入响应/日志错误；以稳定类别替代。
- **资源增强：** 在全局上限之外增加每目标/每目的地并发配额，键至少含协议、主机、端口、有效 SNI；超限在写成功响应头前返回明确 503 并不排队。评估不透明 CONNECT 与默认 WebSocket 的可选空闲/总寿命上限，先定默认值、对长下载/长连接的影响及取消语义；不把有限全局 permit 当作无限隧道已有总寿命。（实施状态：每目标配额已由 PR #82 落地；可选 CONNECT 空闲与不透明 CONNECT/WebSocket 101 总寿命已由 PR #83 落地且默认关闭；统一剩余总预算已落地（见 2026-12-27 状态）；真实长连接/公网实机验证仍待后续。）
- **明确不做：** 流式上传速率整形、带体请求重试/池化、WebSocket 帧解析、HTTP/2 或 3 不在本包顺手加入；需流量证据与独立威胁模型。
- **验收：** 回环覆盖慢滴请求体/响应头、头后停写、CONNECT 握手失败、flush 超时、单向 WS 错误、配额占满/释放/路由回退、超限不排队；跨首读/流式分块与 trailer 边界回归保持，未发头映射 502/504，已发头只关闭和 Failed。

### W08 流量日志健康与轮转（FUP-37；M）

- **修改：** 每条记录目前独立 open/append 且写失败静默。改为有界单写者（或多任务安全写入），保留稳定 JSONL 字段和现有隐私脱敏；增加大小/保留策略，写入失败记录健康状态并以非阻断警告显示；不因日志目录只读、磁盘满或损坏而拖垮代理。日志文件同样按本机数据保护，历史加载/清理只使用安全字段。
- **验收：** 并发写入不交叉、不产生半行；轮转不拆记录；只读/磁盘满时可观察；长期运行文件量有上限；查询串/头/正文及 W07 的原始头值均不落盘。默认轮转参数在实现 PR 中明确并迁移文档。
- **实施状态（2026-12-26）：** 进程内有界轮转/私有权限/健康告警已由 PR #73 完成；PR #86 新增同目录私有 `traffic.jsonl.lock` 的独占 OS 文件锁与 500 ms 有界等待，轮转/追加全程串行，超时只影响该日志行并进入健康状态（run `51924118289` Windows 281 / Ubuntu 283 passed，新增 3 项测试）。仍缺真正多进程长跑压力与真实磁盘满/只读挂载/Windows ACL 拒绝实机验证；各实例 seq 独立、外部工具绕过锁或删锁不在保证内。

### W09 失败路径自动化与实机验收清单（贯穿项；M）

- **修改：** `ds-gpui` 已有纯逻辑测试但覆盖仍有限。继续把弹窗/保存/恢复决策提取为可测纯逻辑，覆盖“热更新失败、证书任务完成乱序、剪贴板/文件失败、退出被阻塞、命令取消”，并持续维护用户可执行的实机清单，按 Windows、macOS、Ubuntu GNOME 分平台记录环境、候选 commit/run、产物、通过/失败/未测；不为渲染细节造假测试。
- **验收：** 新功能同时有核心失败注入与 UI 状态测试（能自动化的部分）；每个发布候选明确哪些是 CI、哪些是用户实机、哪些仍未验证；不得用“编译通过”填写实机结果。
- **实施状态（2026-12-26）：** 首批 `ds-gpui` 3 项纯逻辑测试已随 PR #95 加入（配置来源/失败回退、停止/运行监听与 IPv6 等价、工具链 Applied/Modified/Invalid 计数；run `51952003529` Windows `ds-gpui` 3 passed）；此后 PAC 导入摘要/有界文件读取测试添加到 `ds-gpui` 5 项。PR #100 抽取并接入 `rollback_on_save_error`，保存失败回滚旧值、成功保留新值并透传错误（run `51968562320` Windows `ds-core` 313/`ds-gpui` 6、Ubuntu 315 passed，新增 1 项测试），并新增 [docs/MANUAL-ACCEPTANCE.md](MANUAL-ACCEPTANCE.md) 分平台清单模板（全部初始未测）。PR #114（run `52216173993` Windows `ds-core` 329 / `ds-gpui` 14、Ubuntu portable core 331 passed，新增 1 项 UI 纯逻辑测试）新增 `rule_rollback_notice` 并接入规则开关/修复/模板/JSON5 导入/规则包应用：回滚内存后尝试重载运行中旧规则，热表回滚失败同时报告两错误并提示运行中规则可能与内存不一致、需停止并重启代理。PR #115（run `52219123651` Windows `ds-core` 329 / `ds-gpui` 15、Ubuntu portable core 331 passed，新增 1 项 UI 纯逻辑测试）修复 JSON5 本地规则文件导入的无界读取：普通文件检查 + 512 KiB 有界读取 + UTF-8 校验，错误稳定可见且不回显路径。PR #124 新增 `ExitBackground` 纯逻辑测试 `exit_waits_for_all_background_checks_and_actions` 并让退出等待六类后台任务；PR #125 覆盖命令间取消与普通错误并发、Windows 字段边界、补偿失败、部分恢复后的外部冲突及安全重试，新增 7 项 core 和 1 项 UI 测试。证书任务完成乱序、真实 GUI 操作及目标平台验证仍待后续，见实机清单 GEN-11。

### W10 工具链崩溃事务与兼容（FUP-20 后续；M）

- **修改：** 在写目标文件前保存“待完成意图”（原内容、预期新内容哈希、阶段）；启动第一次触碰工具前恢复：目标已是预期则补齐快照，仍是原文则清理意图，其他内容视为外部冲突并保留证据。保持跨进程锁覆盖意图→目标→快照全过程；目标文本优先同目录临时写入/原子替换，失败回滚；快照沿用私有原子写和 Unix 0600，Windows 按 W03 保护。
- **保留：** 不覆盖外部修改、不把快照写入配置目录、不读真实用户工具配置于测试；默认仍不自动改工具配置，软件源只在正常停止代理时按既定规则保留。
- **验收：** 在目标写入后、快照提交前等位置注入崩溃/重启；最终“目标、快照、哈希、状态”自洽且无丢更新；并发锁、外部修改拒绝、回滚与 v1/v2 快照兼容继续通过。

## 6. P2：按需求和设计门补齐能力

以下不等同于下一版全部必做。除已标为低风险调整的项外，每项先写设计说明/安全边界，再拆最小增量；无明确需求时保持未实现，不占近期承诺。

### W11 工具链扩展与跨平台片段（FUP-34；FUP-36；M）

- **先做低风险：** npm/pip 的 POSIX shell 临时片段，沿用 HTTPS/无凭据/无查询与字符白名单，正确单引号转义，只复制当前 shell、不写环境。
- **再做明确适配：** Yarn（区分 Classic 与 Berry 配置格式，不能套用 npm 文件规则）、更多经核验的 HTTPS npm/pip 预设、Git 按 URL 的主机/域级 no-proxy；每个工具独立快照/冲突测试，共用快照不互相回退。
- **不迁：** `trusted-host`/关闭 TLS 校验/自动写工具信任库；npm/pip 持久环境变量写入继续按 RFC 5.4 冻结，Git no-proxy 也不等于允许写全局代理环境。
- **实施状态（2026-12-26）：** POSIX shell 包源片段由 PR #76 完成；Yarn 1.x Classic 用户级代理配置（`~/.yarnrc` 的 `proxy`/`https-proxy`，独立 Classic 语法，复用现有快照/意图/跨进程锁/冲突/崩溃恢复）由 PR #90 完成（run `51934157921` Windows 291 / Ubuntu 293 passed，新增 3 项）；Yarn Berry 用户主目录 `~/.yarnrc.yml` 顶层 `httpProxy`/`httpsProxy` 适配由 PR #91 完成（独立顶层 YAML 行编辑，保留嵌套设置/注释/其他键，run `51936326267` Windows 294 / Ubuntu 296 passed，新增 3 项）。Yarn 包源与脱敏观察由 PR #93 补齐（run `51940829348` Windows 298 / Ubuntu 300 passed，新增 3 项）；Yarn 环境变量片段由 2026-12-29 修改补齐（Classic `npm_config_registry`、Berry `YARN_NPM_REGISTRY_SERVER`，CI run 52691097546 通过，实机验证待做），Berry 不修改项目级 rc，项目/更近层 `.yarnrc.yml` 可能覆盖用户级设置。更多经核验的 npm/pip 预设已由 PR #92 扩展并集中到 core（npm 官方/npmmirror/腾讯云/华为云，pip 官方/清华/阿里云/腾讯云/华为云；run `51938627886` Windows 295 / Ubuntu 297 passed，新增 1 项；静态 URL 校验与镜像当前可用性/完整性背书不同）；Git 按 URL 的主机/域级 no-proxy 已由 PR #94 提供显式 `toolchain.git_no_proxy`（run `51947073527` Windows 302 / Ubuntu 304 passed，新增配置与 Git 行为/恢复/篡改 4 项测试；真实远程 Git 网络与 GUI 未实机验证）；真实 Yarn 1.x/Berry CLI、项目 rc 覆盖、镜像下载与 GPUI 交互未实机验证。

### W12 规则包限额与一致性（FUP-17 剩余；S）

- 对齐规则包与配置上限（支持完整 1024 条合法配置的导出/回读）并校准 16 MiB/字节限制（覆盖 8 MiB 配置加载上限与 JSON 元数据/格式化开销）；保留 v1 格式兼容。明确新 ID 默认停用、同 ID 替换、替换模式移除包外规则的既有语义；在最大规模、空/重复/同义、大小边界及回滚上补测试。此包不改规则匹配语义、不做远程规则信任。

### W13 出站 TLS 信任配置（FUP-30；L，先设计门）

- **设计门先回答：** 额外根从哪里来、作用哪些主机、系统根是否 opt-in、是否允许仅主机例外、mTLS 私钥/口令如何存储、热更新还是重启、失败怎样提示、如何证明不会放宽默认严格校验。
- **建议分期：** ① 本地显式额外 PEM 根，按主机/profile 限定，默认仍严格校验；② 用户显式选择系统根，限主机范围。上游确有自定根与系统根能力；**mTLS 未得到独立的上游证据**，应作为本地扩展需求另行确认，不能计作上游迁移；若要做，再与系统密钥库整合，不在普通配置/日志中保存私钥或口令。禁止把全局 `insecure` 当作实现捷径。
- **验收：** 只用本地测试 CA/证书和回环 TLS 验证成功、错误链、主机不匹配、过期、额外根未命中、系统根开关与 mTLS 失败；测试不访问公网、不安装系统根；不把该能力自动推广到 Git/npm/pip 信任库。

### W14 高级镜像规则：先做可验证 failover（FUP-31；L/XL，门）

- **先写语义矩阵：** 静态候选列表、健康检查 URL/方法、哪些方法可切换、何时不允许重试、错误映射、候选耗尽、重定向循环、审计与恢复。健康检查默认关闭且不能成为任意内网扫描器。
- **最小候选：** 仅显式启用的静态 backup/test 列表，对安全的无体请求或未向目标发送数据的失败点做一次候选切换，限次数/超时/总时限并记录稳定类别；不在失败后重放 POST/流式上传。默认不启用公共候选。
- **分开评审：** `cacheDays`/OPTIONS 缓存、`replace` 请求/响应正文、解压重写各需单独 RFC（隐私、磁盘、编码、长度、缓存投毒、注入）。动态模板/脚本仍不做。不得把“做了 failover”写成完整高级规则迁移。
- **实施状态（2027-01-01，PR #126，设计草案）：** 已新增 [`docs/RFC-W14-FAILOVER.md`](RFC-W14-FAILOVER.md)，给出配置草案、方法与失败点矩阵、超时预算、Host/SNI/TLS、健康检查、审计隐私、兼容与测试计划。尚未修改运行时代码；实现前需确认 RFC 第 10 节的配置形态、Host/SNI、TLS 失败可重试性、健康检查范围、尝试次数/超时、流量记录字段与 backup 地址边界等决策。

### W15 系统代理协议覆盖模式（FUP-41 的可做子项；M）

- 在 W04 的全字段事务稳定后，评估/实现显式协议模式（例如默认 HTTP+HTTPS，可显式只覆盖 HTTPS），同时调整 Windows 的每协议地址写法、macOS 各服务开关和 GNOME 各协议字段及原值快照。配置默认保持现行为，切换必须有迁移、冲突拒绝和完整恢复测试。
- **单独立门：** 代理环境变量与系统 CA bundle 不属于本包，也不能援引 RFC 5.4；它们要列出变量清单、原值快照、广播/新进程生效、系统根合并与回滚后再议。国内域名 bypass 不后台自动更新。
- **实施状态（2026-12-31，PR #126，CI run 52906750393 通过）：** 新增 `system_proxy.protocols`（默认 `http_and_https`，可选 `https_only`）及系统页开关。Windows 仅 HTTPS 写 `ProxyServer=https=endpoint` 并在状态展示时归一化端点；macOS 仅 HTTPS 不写 web 端点、只写 secure 端点并关闭 web 状态；GNOME 仅 HTTPS 清空 HTTP host/port 并写 HTTPS 字段。归属记录继续保存 endpoint 与完整 `applied` 观察，按后端分别预测协议字段并保持冲突拒绝/完整恢复；新增 Windows 每协议写法、GNOME/macOS 启用命令、HTTPS-only 状态与 `applied` 归属测试。默认配置、旧配置缺省与文档已同步；目标平台实机验证仍待做。

### W16 GUI 可用性：帮助、当前生效值与受控配置编辑（FUP-39；M）

- **先做只读：** 帮助/运行诊断/当前生效配置，展示配置来源、实际监听、平台能力、已应用原值/冲突和未验证项；不能把“当前生效”显示成默认值。
- **有条件的 JSON5 编辑：** 先确定未知字段保留或明确拒绝策略、版本/schema 校验、字符编码/大小上限、保存前差异预览、原子备份与热更新失败回滚；没有这些保护不交付全量编辑器。
- 服务分组、默认模式、插件专属页只在相应能力实际存在后增加，不以页面数量代替等价。控件稳定 id、键盘可达、错误可操作。
- **实施状态（2026-12-26）：** 只读“当前生效概览”已由 PR #95 实现（PR 初始源码 run `51952003529` Windows `ds-core` 302/`ds-gpui` 3、Ubuntu portable core 304 passed）：关于页展示配置来源与警示回退、保存/实际监听差异、当前内存行为配置、规则数、工具链健康计数、系统代理能力/读取状态/归属标记与未验证边界。受控 JSON5 编辑、未知字段策略、保存前差异、完整备份/回滚保护及真实 GUI 实机验收未交付。
- **实施状态（2027-01-01，PR #126，待 CI）：** “当前生效概览”的内存行为配置补充 DNS 路由目标数量与系统代理协议范围；仍为只读，不提供 JSON5 编辑或写配置。

### W17 PAC 仅本地系统应用与上游引擎分开（FUP-33；XL，门）

- **先修 W03 列表中的 PAC 尾点缺口（已由 PR #96 修复）。** 仅预览状态不因修复变成系统应用。
- **低风险离线增量：** 可先评估从本地文件/剪贴板读取并解析 GFWList/base64 或 ABP 域名规则，只把可静态证明的域名并入现有只读 PAC 预览；不自动下载/更新、不驱动代理、不写系统设置，以固定 fixture 和隐私边界测试验收。这只是规则来源扩展，不等于 Overwall 或上游引擎。剪贴板与显式本地文件选择已分别由 PR #98/#99 实现（仅简单固定语法、仅内存、文件有界读取）；更完整解析未实现。
- **本地新能力另立设计：** 若决定做系统 PAC，再选 loopback PAC 文件/URL 托管方案，明确浏览器兼容、代理与 PAC 互斥、原 AutoConfigURL/WPAD 快照、崩溃恢复与回滚、权限范围；Windows 先做，其他平台随后。没有可靠还原就不写系统设置。
- **上游迁移线不混算：** GFWList/ABP 解析、更新缓存、域名匹配、多服务器 Overwall 等仍为独立增强模式门；静态 PAC 预览不是它们的部分实现。当前不实施 Overwall。
- **实施状态（2026-12-26）：** 尾点修复已完成：`HostMatcher::compile` 与 `generate_pac_preview` 对非正则精确/通配 host 模式在正则判定后复用 `normalize_host`（trim/小写/去尾点），纯尾点模式规则拒绝/PAC 回退，PAC 条件去重，正则模式原文保留且全代理回退；PR #96 的 run `51957060903` Windows `ds-core` 305/`ds-gpui` 3、Ubuntu portable core 307 passed，新增 3 项纯函数测试。PR #97 补齐同一归一化在审计主机集合证明、全主机拦截警告、证书页拦截主机展示、模板去重与规则包同语义比较中的一致性（run `51960560602` Windows 308/`ds-gpui` 3、Ubuntu 310 passed，新增 3 项测试）；正则原文保留、审计仍为保守只读启发式。PR #98 实现本地剪贴板 GFWList/base64 与简单 ABP 域名行抽取并只读合并 PAC 预览（仅内存、固定语法、1 MiB、2048 模式、错误不回显输入；run `51963319844` Windows `ds-core` 313/`ds-gpui` 4、Ubuntu 315 passed，新增 6 项测试）；PR #99 补显式本地文件选择、metadata+有界读取双重 1 MiB 校验、UTF-8 校验与不回显路径/文件名的错误（run `51965981643` Windows `ds-core` 313/`ds-gpui` 5、Ubuntu 315 passed，新增 1 项测试）；PR #116 进一步接受无尾 `||domain`（保守子集，与 `||domain^` 均生成精确域 + `*.domain`）；未做自动读取/下载/更新/缓存、完整 ABP 语义、系统 PAC 托管与 Overwall；无真实文件对话框/剪贴板、浏览器 PAC 引擎或 AutoConfigURL 实机验证。

### W18 DNS 优选扩展（FUP-35；L，门）

- **可评估增量：** 用户显式配置的域名白名单、AAAA/IPv6 与多候选稳定性、多 DoH/DoT provider 的顺序/超时/隐私；仍默认零探测、显式应用、仅进程内、失败撤下并回退，不改系统 DNS/hosts。
- **分开预研：** ECH、NAT64、Cloudflare 特定优选、Cloudflare/ECH 生态依赖和安全降级；未验证前保持未实现。每扩展一个外部端点都记录目的、地区可达性、隐私影响和测试 fake。
- **实施状态（2027-01-01，PR #126，CI run 53139973879 通过）：** 新增 `dns_routing.targets`，默认保持 7 个 GitHub 目标，允许最多 16 个公开 DNS 域名；校验拒绝空列表、重复项、IP 字面量、单标签、空/超长标签、非法字符及本地/保留后缀。`DnsRouter`、测速 API、自动刷新、代理路由查表与网络诊断页均使用当前配置目标；新增配置与路由目标测试。多 DoH/DoT provider、ECH/NAT64 等仍未实现；目标平台实机验证待做。
- **实施状态（2027-01-01，PR #126，CI run 53144113571 通过）：** DoH 探测同时并行查询 A 与 AAAA，合并去重并保持 IPv4 优先；AAAA 查询失败不遮蔽 A 结果，候选总数仍受 4 个上限约束。系统 DNS 与候选选择继续支持 IPv6；新增查询路径与合并降级测试。多 DoH/DoT provider、ECH/NAT64 等仍未实现。

### W19 Xget、free-eye 与其他插件（FUP-32；FUP-40；研究/按需）

- **Xget：** 当前只有两个默认停用的静态 302 示例，不能叫插件级等价。可评估更多逐条审查的静态模板或用户自托管实例 URL；透明 proxy/replace、动态路径/变量、认证头、secret 存储必须分别过门，不追求 84 个键的表面覆盖。
- **实施状态（2027-01-01，PR #126，CI run 53141503957 通过）：** 现有 `github-release-mirror` 与 `xget-github-release-example` 两个静态 Release 模板扩展为同时覆盖 `releases/latest/download/...` 路径，新增 1 项测试验证两条模板；未新增模板数量、远程规则、脚本、动态变量或自托管实例 URL。free-eye 与其他插件仍未实现。
- **free-eye：** 与本地 GitHub 诊断分开登记；先确认用户需求和探测隐私/合规边界。若获准，只能手动、固定或显式白名单、不自动探测、结果仅内存/无外网 CI；不在本期承诺规避测试或写近期路线图。

## 7. P3：交付工程（FUP-38）

### W20 托盘、安装卸载、签名与更新（L/XL）

- **托盘 spike（可独立先做）：** 验证 GPUI 0.3 窗口能力；必要时用平台托盘 API。必须能解释后台归属、显示/启停/退出，关闭到托盘仍遵守退出恢复保护，不做无提示常驻。No-Go 就记录不交付半成品。
- **自启行为：** 目前自启只打开窗口，不自动启代理。若增加“登录后启动代理/后台”，必须默认关闭、明确提示系统代理将被设置，并复用 W04 归属/恢复；不能改变现有自启开关的隐藏语义。
- **安装包：** 优先 Windows 当前用户安装/卸载，不要求管理员，明确卸载保留还是删除 `%USERPROFILE%\.dev-sidecar-gpui`；构建在 CI 做格式/内容校验。macOS/Linux 安装包在 W01/W04 实机支持成立后再做。
- **签名：** 依赖真实证书与 CI secret 管理；无私钥就继续标注未签名，不把外部阻塞伪装成代码待办。
- **自动更新：** 必须在签名和安装器之后；HTTPS 清单、嵌入公钥验签、单调版本/回滚保护、更新前处理代理恢复、用户确认替换、失败保留旧版。严禁用未签名通道先做静默自更新。

## 8. 设计门与明确不做

| 项目 | 当前处置 | 重开/实施前提 |
|---|---|---|
| 父代理/代理链（FUP-42） | 不排期 | 独立出站适配器 RFC：HTTP/SOCKS、认证、407、主机排除、路由/池/不重试边界与秘密存储；默认关闭、严格校验证书。 |
| 持久 npm/pip 环境变量 | No-Go for now | RFC 5.4；需用户明确要求并接受固定变量、敏感原值、类型保留、应用/恢复、冲突拒绝、失败回滚与 fake backend。临时片段不等于持久设置。 |
| 代理环境变量、系统 CA bundle、自动域名 bypass | 未批准 | 不能借 RFC 5.4 授权；另立完整变量/根合并/广播/回滚设计，默认关闭、可恢复。 |
| 远程配置自动拉取/合并 | 默认不做 | 明确需求 + 签名清单、固定 schema、来源权限、差异预览、显式应用和回滚 RFC；不得在代理执行远程 JS。 |
| Tampermonkey/响应脚本、动态头模板、缓存/正文 replace | 不做或另立 RFC | 当前静态校验/声明式动作边界不放宽；正文缓存、解压、替换各需编码/长度/隐私/投毒评审。 |
| P2P/共享节点、Overwall | 暂不立项/不实施 | 先有产品目标变更，并完成认证、端到端安全、配额/滥用、秘密存储、合规与 PAC/系统恢复设计。 |
| HTTP/2、HTTP/3、ECH、NAT64、Cloudflare 优选 | No-Go/独立预研 | HTTP/2 仅可能按 RFC 4.5 做默认关闭 G1 原型；HTTP/3 需 UDP/MASQUE 另行设计；不得只凭功能清单引入依赖或广告 ALPN。 |
| 非回环监听、代理认证/来源过滤 | 当前拒绝非回环 | 先完成认证或来源白名单设计、默认回环、凭据不落日志和回环/fake 测试，不再开放裸监听。 |
| 自动改系统 DNS/hosts、遥测、自动上传配置 | 不做 | 除非产品安全定位改变，不与 DNS 优选/PAC 工作混为一谈。 |

## 9. 推荐里程碑与第一批可执行增量

以下是建议顺序与验收批次，不是已批准日期；只有相关 CI 全绿、用户实机项单独记录、文档同步后才能发布。

1. **可信候选（`v0.7.1`，已发布）**：W01、W02、W03、W05；同时纳入 W04 的状态基础、W07 首阶段的硬超时/隐私修复、W08 的日志健康告警、W10 工具链崩溃事务，以及此前合并的系统代理/证书/配置/规则包/传输限额修复。实机验收应使用该候选的 CI 产物，不能用 `v0.7.0` 的 exe 代替。
2. **可恢复批次**：W04 持久补偿/逐项事务与 macOS 实机验证、W06 CA 生命周期（当前已包含 Windows certutil/Root 列表核验与显式移除、PR #84 两文件提交恢复，仍缺跨平台自动安装/更完整链信任与真实断电验收）、W07 统一剩余总预算与真实长连接验证（每目标并发配额已由 PR #82、可选隧道空闲/总寿命已由 PR #83 补齐，隧道期限默认关闭）；由 W09 覆盖失败路径和实机记录。
3. **按需求选择的能力批次**：W11、W12、W13、W14 的过门子集、W15、W16、W17、W18、W19；每项独立设计/实现/回滚，不相互计作完成。
4. **交付批次（`v1.0` 候选）**：W20 的托盘 spike → Windows 安装器 → 签名 → 签名更新；macOS/Linux 交付以对应实机支持先成立。

第一批建议拆成以下小提交，便于审查和回滚：

1. `fix(core): correct portable proxy test assumptions` + `ci: add Linux/macOS ds-core checks`（拆分 PR #18，避免 macOS 排队阻塞 Linux 门禁）。
2. `fix(state): atomically and privately persist ownership records`（含失败注入、权限测试）。
3. `fix(ca): stage CA material and preserve old root on reset failure`。
4. `fix(system-proxy): expose typed observations and read failures`。
5. `fix(ui): run portable proxy operations off the main thread`（先做可用取消/过期结果丢弃的最小闭环）。
6. `fix(proxy): bound buffered body reads and sanitize framing errors`。
7. `fix(stats): surface log write failures and bound log growth`。
8. `docs: reconcile current migration status and manual verification checklist`。

## 10. 统一完成定义

- **源码与构建：** 遵守 `AGENTS.md` 的源码-only 规则；本地只读审查/编辑，编译、格式化、Clippy、测试、构建只在 GitHub Actions。每次成功运行后按现行流程回写 runner 格式化结果与 `Cargo.lock`；不能把本机“应该能编译”写入验证。
- **失败与隐私：** 每个新增路径有正常、拒绝、失败、超时/取消测试；无原始 URL、查询串、头、Cookie、正文、凭据或敏感原值进入日志/错误；保存、热更新、系统写入失败不显示假成功，原状态可恢复或明确阻塞。
- **平台边界：** 核心测试只用 fake/回环；任何系统设置/证书/注册表/剪贴板/浏览器行为由用户在目标平台实际验证，记录环境与结果。CI 通过不替代“已支持”声明。
- **配置与兼容：** 新字段有默认值、`Config::validate`、默认配置/文档/旧配置测试；版本不静默接受；配置备份、规则包、工具链 v1/v2 快照的兼容矩阵随改动更新；不把只读预览说成已应用。
- **文档与证据：** 每个 PR 同步当前状态、配置参考、安全说明、README/关于页之一，并在对应 FUP 行回写真实 PR/commit/run；没有实机就写“未实机”。报告必须区分已合并、已发布、CI 验证、用户实机、仍缺与明确不做。

按以上顺序推进，剩余工作可以概括为：**先把“本机状态不丢、权限不越界、请求不无限占用、退出不假成功”做可信，再补事务/平台能力，最后按设计门决定高级迁移和交付工程；不以“上游全量等价”作为未经批准的口号。**
