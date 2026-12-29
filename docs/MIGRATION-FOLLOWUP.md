# DevSidecar GPUI 后续迁移开发文档

> 审查基线：`v0.7.0`（2026-12-23）
> 文档状态：历史审查 + 实施台账；当前执行计划与未完成项以[剩余迁移与调整方案](REMAINING-MIGRATION-PLAN.md)为准
> 关联文档：[迁移说明](MIGRATION.md)、[配置参考](CONFIGURATION.md)、[安全说明](SECURITY.md)、[HTTP/2 与 HTTP/3 RFC](RFC-4.5-HTTP2-HTTP3.md)、[持久环境变量 RFC](RFC-5.4-ENV-AUTOMATION.md)

本文是 `v0.7.0` 之后的**审查结论与执行台账**。历史路线图及版本记录仍保留在 [MIGRATION.md](MIGRATION.md) 和 [README.md](../README.md)；两者与本文冲突时，状态以本文及当前源码/CI 为准，本文没有取代仓库的开发规范或安全底线。

最新剩余工作、依赖顺序与验收口径见 [剩余功能迁移与功能调整方案](REMAINING-MIGRATION-PLAN.md)（2026-12-25 复核）；本文保留原始审查与本轮进展记录，二者对计划范围冲突时以新方案为准，实际完成状态仍须以当前源码、CI 与实机记录核实。

本次只做只读审查与文档交付，**没有修改业务源码、没有在本地编译或运行可执行文件**。

## 1. 执行摘要

1. **`v0.7.0` 的发布是真实的。** GitHub Release、tag、成功 CI run、附件大小与 SHA-256 均可核实；原生 HTTP/HTTPS 代理、规则、证书、DNS 白名单路由、keep-alive、流式上传、工具链等确有源码和核心测试支撑。
2. **但“已实现”不等于“已完成上游等价迁移”。** 本地是安全边界更窄的原生重写：不少功能是自研子集或安全替代，例如仅 7 个 GitHub 主机的进程内 DNS 路由、仅两种静态 Xget 模板、仅复制临时环境片段；不能把它们概括为完整 DNS 优选、完整 Xget 插件或 npm 镜像自动化。
3. **当前最紧急的不是继续铺新功能，而是先修复基线可信度。** 已发现发布包“关于与迁移”页面仍在说 DNS 路由、macOS/Linux 代理、开机自启未实现；旧文档自相矛盾；默认开启的系统代理在崩溃/重启后不会识别遗留状态；跨平台支持测试与真实支持矩阵冲突；异常 URL 的错误日志可能写入查询串。以上应在任何新迁移功能之前处理。
4. **下一步最有价值的补全顺序**是：先做 `v0.7.1` 级别的状态口径/安全/可靠性收口 → 再做系统代理原状态恢复与事务、规则包显式应用与完整配置备份、CA 信任生命周期 → 再按设计门选择高级规则、PAC 系统应用、工具链插件覆盖、传输加固 → 最后做安装包、签名、自动更新和托盘。
5. **远程配置自动拉取、脚本注入、P2P、HTTP/3、ECH、动态头模板、持久环境变量自动写入**仍不是当前承诺；必须作为有重开条件的设计门或非目标，不能在日常开发中被悄悄实现，也不能在文案中暗指已支持。

## 2. 基线与证据

### 2.1 已验证的发布事实

| 项目 | 核验结果 |
|---|---|
| 本地工作树 | 审查开始时 `main` 为 `33004e4…` 且工作树干净；其 tree 为 `bcce70d11556254c78d5935519c29c0ce83a0e27`，与 GitHub 当前 `main` `56012933…` 的 tree 相同。本地 `origin/main` 引用较旧，判断以 GitHub API 为准。交付态仅新增本文并给 MIGRATION 加提示，未改业务源码。 |
| 发布 tag | 远端 `v0.7.0` 指向提交 `d19f7dcdbf847c2b4180a0e3fe24017c03c33fc8`，Release 的 target 同值。 |
| CI | run `51275672653` 为 `completed/success`，head SHA 为 `d19f7dc…`，Windows job 的 fmt、lint、test、release build、PE GUI 子系统、图标/版本资源、产物上传步骤均成功；最新 docs run `51278293847` 也成功。 |
| Release 资产 | asset ID `926533450`，名称 `dev-sidecar-gpui-windows-x64.exe`，`state=uploaded`，大小 **18,842,112 字节**，digest 为 `sha256:9c599da190f0cfcd3faa67ea35c197016a61d26ca375048e8a023824f53e127d`。 |
| 测试证据 | Release 记录与提交说明为 `ds-core` 159 passed；源码中测试属性在 Windows 上有效计数为 159（总数 160，其中 1 项仅在非 Windows 运行）。Actions 日志原文接口返回 403，故“159 passed”由发布记录、测试步骤成功和源码计数交叉印证，未直接读取日志行。`ds-gpui` 没有自动化测试。 |

### 2.2 对照基线与证据限制

- 上游 GUI：`docmirror/dev-sidecar@052a695e580fd15beba179a390be421bafb85e25`（GUI 2.3.5）。
- 上游 core：按旧文档声明采用 `Blue-Frontier/ds-core@044117f9cf615398f9ce42db8b14dea5e23f5e4c`（2.3.2）枚举插件与能力。**注意：GUI 提交中的 `vendor/ds-core` gitlink 实际为 `a3aacb786a42ef87af2b903e4f6e398f22ae13ab`，不是旧文档所写的 `044117…`。** 这是上游基线可追溯性错误，必须修正或在文档中解释“功能对照提交”和“子模块实际指向”的区别。
- 证据等级：**E1** 为直接读取源码/配置/GitHub API 核实；**E2** 为由源码静态推导、尚未实跑复现；**E3** 为仅文档/提交信息声称或需用户实机验证。
- 本次没有启动代理、安装证书、修改系统代理或注册表，也没有运行 GUI、真实 macOS/Linux 命令或浏览器 PAC 引擎。`ds-gpui` 为 0 个自动化测试，CI 也只在 `windows-latest` 运行，所以“编译通过/存在控件”不等于实机可用。

## 3. 完成度总览

| 领域 | 已核实落地 | 未完成、仅为子集或未验证的边界 |
|---|---|---|
| HTTP/HTTPS 代理与证书 | 单端口 HTTP 代理、CONNECT、按需 MITM、ECDSA CA、叶证书缓存；核心有 52 个代理测试 | 仅 HTTP/1.1；无 HTTP/2/3、ECH、NAT64、Cloudflare 路由、上游父代理/mTLS/自定义额外 CA；CA 安装结果未核验、无卸载，macOS/Linux 不自动安装 |
| 传输增强 | chunked 请求体、头编辑；客户端顺序 keep-alive；有界上游池；跨首读响应聚合；可选固定/chunked 流式请求；可选 WebSocket 空闲超时 | 响应无总字节/总墙钟/慢读硬上限，连接和主机并发无上限；流式上传无总墙钟、速率/并发配额；WebSocket 无帧级限制或握手审计；上游池只覆盖安全无体 HTTP/1.1 方法 |
| 规则与配置 | JSON5 配置、精确/通配/正则 host、path 正则、5 种动作、静态头校验、规则审计、11 个本地模板、JSON5 静态导入、有限修复、规则包预览、配置热更新 | 只有少量默认规则，不是上游全量规则目录；缺多镜像 backup/test/failover/retry、`cacheDays`/OPTIONS 缓存、`replace`/请求响应替换等；规则审计规模承诺不实且截断不提示；规则包不能应用/恢复；配置保存非原子且无版本迁移 |
| DNS 与诊断 | 固定 7 个 GitHub 目标的显式 opt-in A 记录测速、TLS+HEAD 校验、进程内最快 IP 路由、30 分钟报告缓存；固定 GitHub 分层诊断 | 是窄范围自研替代，不是上游 DNS 优选：不支持用户配置域名/多 DNS provider/DoT/IPv6 family/ECH/NAT64/Cloudflare；自动刷新失败时旧路由仍保留；诊断只对最快 TCP 候选做 TLS/HTTP |
| 系统集成与桌面 | Windows HKCU/WinINet；macOS networksetup/Linux GNOME 的 fake-runner 后端；退出/停止恢复保护；Windows 用户级开机自启；图标与版本元数据 | 默认自动设置的系统代理没有持久归属；无原设置快照/真正恢复；Unix 状态读取错误被吞、同步命令无超时、无目标平台验证；无托盘、更新器；macOS/Linux 其他桌面/自动旁路/环境变量/自定义 CA 信任未迁 |
| 工具链与插件 | Git/npm/pip 显式代理、npm/pip 少量 HTTPS 包源预设、共享原文快照/恢复、只读观察、临时 PowerShell/cmd 片段 | 仅 npm 官方/npmmirror、pip 官方/清华；无 Yarn、更多镜像、二进制下载镜像持久变量；Windows 快照无 ACL、无跨进程锁；包源变量自动化 RFC 结论 No-Go；free-eye 未迁移；Xget 仅两个 GitHub 静态示例，不是全平台插件 |
| PAC / 增强模式 / P2P / 脚本 | 静态 PAC host 级保守预览/复制；可从剪贴板或显式选择的有界本地 UTF-8 文件导入明文/base64 GFWList 或简单 ABP 域名行（仅内存、固定语法、限额）；脚本、远程配置、P2P 均未迁移或明确不实施 | PAC 不写系统设置、不自动读取/下载/更新规则，不完整解析 ABP 例外/高级语法，不驱动 Overwall；Overwall 是多服务器/凭据/远程 PAC 子系统，未迁移；P2P/share 完整子系统未迁移；远程配置范围远大于“镜像与脚本” |
| 发布交付 | Windows 单个未签名 exe，CI 做 PE/图标校验 | 无 Windows 安装包/卸载器、macOS/Linux 安装包、代码签名、签名自动更新；无托盘；无完整配置迁移助手 |

## 4. P0：先修基线，再开发新迁移项

| ID | 问题与证据 | 必须采取的动作 | 完成标准 |
|---|---|---|---|
| **FUP-01** | **状态和上游基线口径失真。** [app.rs](../crates/ds-gpui/src/app.rs) 的“关于与迁移”约 4481–4497 行仍称 DNS 路由、macOS/Linux 系统代理、自启动未实现；“已实现”列表也缺少多项新能力。[MIGRATION.md](MIGRATION.md#L56-L59) 将已实现的自启及已有首增量的跨平台代理/PAC 标成未迁移，和同文后续段、源码相反；[SECURITY.md](SECURITY.md#L44) 仍称系统代理仅 Windows、188 行仍描述旧遮蔽算法；[README.md](../README.md#L243-L249) 仍有 `0.4.0`、9 个模板、非 Windows 返回错误等旧测试说明；[CONFIGURATION.md](CONFIGURATION.md#L29-L36) 顶层样例漏 `autostart`；[AGENTS.md](../AGENTS.md#L382) 仍以 `v0.6.0`/111 项为“当前”基线；[MIGRATION.md](MIGRATION.md#L9-L10) 的 core 子模块指针不实。 | 由单一状态表维护完成度；同一次提交修正 UI 静态文案和迁移/安全/README/配置/规范中的过时条目；分开写“已实现/部分实现（未实机）”“未实现”“当前不做”；对上游基线标明实际 gitlink 与功能对照 commit。 | 仓库检索不再出现上述错误断言；打包出的 UI 与源码能力一致；基线记录可回溯到具体 commit、run 与资产；以后每个增量同时更新状态来源。 |
| **FUP-02** | **默认自动设置的系统代理没有持久归属，崩溃/重启后无法识别自己留下的代理。** 默认 `system_proxy.auto_enable=true`（[default-config.json](../crates/ds-core/resources/default-config.json#L14-L16)），归属仅存在进程内 `AtomicBool`（[main.rs](../crates/ds-gpui/src/main.rs#L22)），启动恒为 false；只有设置成功后写标志，恢复只在标志为真时执行（[app.rs](../crates/ds-gpui/src/app.rs#L287-L300)）。另外 Windows `enable` 先写 `ProxyEnable=1` 再写地址等，后续失败不回滚，而 UI 只有整体成功才标记归属（[system_proxy.rs](../crates/ds-core/src/system_proxy.rs#L56-L79)）。 | 写入前持久化版本化事务：后端、目标地址、阶段、所有权 token；先写非活动字段、最后启用；写入/恢复后可重读确认。启动时只读对账：仅当当前配置仍等于本应用写入的地址且事务未清除时提示/允许恢复，不能覆盖用户后来改的值。 | fake 后端覆盖“写一半失败/重启后检测/恢复成功/恢复失败保留事务/用户已改不覆盖”；字符串或 token 不写日志；默认首启或崩溃后的用户路径有明确提示和手动兜底。 |
| **FUP-03** | **跨平台测试与支持声明相矛盾，且 CI 永远发现不了。** `is_supported()` 在 macOS/Linux 为 true（[system_proxy.rs](../crates/ds-core/src/system_proxy.rs#L19-L21)），单测却断言其等于 `cfg!(windows)`；`#[cfg(not(windows))]` 的“应返回错误”测试在 mac/Linux 可能走到真实 `gsettings/networksetup`。CI 只在 windows-latest 做 fmt/clippy/test/build（[ci.yml](../.github/workflows/ci.yml#L17-L19)）。 | 先修断言与 cfg；所有会写系统设置的测试只用 fake；增加 macOS/Linux 至少 `ds-core` 的 compile、clippy、test job（GUI 能否跨平台构建另行验证），并明确所有真实系统修改仍由用户实机验证；把真实 Unix runner 改成有超时/取消的后台任务前不宣称可安全交付。 | 目标平台测试不再把“支持”断言为 false、不运行真实写命令；矩阵全绿后才能保留“macOS/Linux 支持”文案；实机验证清单独立留痕。 |
| **FUP-04** | **隐私底线缺口：解析失败的错误可能把查询串写入日志。** `parse_request_target` 对绝对 URL 解析失败时用原 `head.target` 拼错误（[proxy.rs](../crates/ds-core/src/proxy.rs#L3536-L3538)），不支持的请求目标同样包含原值（约 3561）；调用方把整条错误写入 `TrafficRecord.error`，再进 `traffic.jsonl`。正常路径会在 1307 行去查询串，但错误分支没有。 | 所有日志/错误仅写稳定的错误类别与安全字段；日志中禁止拼接原始 target/URL/查询。客户端响应也不应回显凭据类原文。 | 回环发送含哨兵查询串的畸形绝对 URL 及不支持目标，断言响应、内存记录/JSONL 均不含哨兵；为正常、重定向、坏 URL、上游错误路径补隐私回归。 |

## 5. P1：下一版本应完成的迁移补全与可靠性收口

以下项目有明确缺口、实现路径较清楚；建议拆成可独立回滚的小提交，不要与 P0 混成一个大改动。

| ID | 当前缺口与证据 | 实施方案 | 验收 / 依赖 |
|---|---|---|---|
| **FUP-11** | **系统代理只恢复“直连”，不恢复原设置；状态错误被吞；非事务。** Windows 覆盖原 ProxyEnable/ProxyServer/Override 后只 `ProxyEnable=0`；GNOME/macOS 关闭只设 none/off，原手动代理与绕过列表不还原；bypass 为空不写，旧绕过项残留；GNOME/macOS 状态读取错误被 `unwrap_or_else` 当“未开启”；Unix 命令同步执行无超时。 | 各后端先快照本应用会改的字段（Windows 原三值；GNOME 原 mode/http/https/ignore-hosts；macOS 每服务各自状态），区分“恢复应用前配置”和“关闭代理”。写前比对、失败逐项回滚；状态返回 `Enabled/Disabled/Unknown(reason)`；Unix 命令离开 UI 线程并有超时/取消。 | fake 后端测试：原手动代理、空 bypass、部分失败回滚、外部修改拒绝覆盖、读取失败可见。依赖 FUP-02、FUP-03。 |
| **FUP-12** | **开机自启删除吞错，注册表与配置不一致。** `delete_value` 把 `Ok(())` 和 `Err(_)` 都返回为 `Ok(())`，把权限等错误全当成功；UI 随后显示已关闭；注册表改变而配置保存失败时不回滚。 | 只把 NotFound 当可忽略；其余错误上抛。设计先保存期望或可补偿的顺序，写/删后重读确认，配置保存失败恢复原 Run 值。 | 注入 fake 删除/写入/保存失败，界面不得显示成功；真实自启写入/删除与登录启动仍由用户验证。 |
| **FUP-13** | **设置保存失败不回滚；配置写入非原子、无版本迁移。** 规则开关的编译/热更新失败会回滚，但 `store.save` 失败只报 Notice，内存/运行规则已改；若干设置 toggle 与端口同样。[CONFIGURATION.md](CONFIGURATION.md#L431-L436) 却称失败会回滚。`Config::save` 是直接写文件；只校验 `version != 0`，无明确支持版本或 schema 迁移。 | 统一“候选配置→校验/编译→原子写（临时文件+替换，保留上一版）→热更新→发布 UI 状态”事务；保存失败恢复内存/热表；声明支持版本并提供迁移入口。 | 注入磁盘写失败、热更新失败、损坏快照；最终 UI/运行/磁盘一致；版本未知拒绝而非静默默认；配置写一半不截断原文件。 |
| **FUP-14** | **合法 IPv6 监听配置启动失败。** `validate` 接受任意 `IpAddr`，`client_address()` 会给 IPv6 加方括号，但启动用 `format!("{}:{}", host, port).parse()`，`::1` 变成非法字符串。 | 使用 `SocketAddr::new(host, port)` 或统一格式化器；补 `[::1]:0`/回环绑定、client_address 与系统代理/PAC 一致性测试。 | Windows CI 回环测试通过；无效 host 仍被拒绝。 |
| **FUP-15** | **规则审计规模声明不实且截断不可见。** `MAX_AUDIT_RULES=500` 全仓未用；实际仅以 10,000 对预算截断内层循环，无 `truncated` 状态；配置可允许 1024 条。源码已确认两 anchored glob 仅共享后缀就被判可证相交，`a*.example.com` 与 `b*.example.com` 同类输入会误报（回归测试待补）。 | 明确 500 条/10,000 对预算语义：要么真正限制并返回截断信息，要么提高上限并测试能覆盖的规模；审计结果增加 `complete/truncated` 与检查数量，UI 不得把截断显示成“零问题”；修正 glob 相交证明或移除过强结论。 | 超过规则/配对预算的配置出现明确“不完整”提示；上述反例不再误报；默认配置仍零误报。 |
| **FUP-16** | **DNS 路由过期/失败策略与诊断语义不一致。** 自动刷新只有发现新 `best` 才替换旧路由；探测失败/无可用候选时旧 route 不清，`route_for` 不检查 TTL；手动 apply 则会清掉未验证目标。诊断只对 TCP 最快的单个候选做 TLS/HTTP，失败不尝试其余候选。 | 给路由记录加验证时间/时限或明确降级策略；自动刷新失败时按策略撤下/标过期，避免显示旧 IP 仍“已验证”；诊断对最多 4 个候选分别有界校验并汇总每候选阶段结果。 | fake 时钟/回环测试自动刷新失败后的路由状态与 UI 一致；手动/自动/过期三条路径规则一致；不新增公网测试。 |
| **FUP-17** | **本地规则包只有导出和只读差异，不能应用/恢复。** 无 merge/replace、删除项预览、字段级差异、备份、确认后回滚；`Config` 允许 1024 条而 bundle 限 256 条，合法大配置无法完整导出。 | 先实现事务式“应用/合并”：显式选择策略，预览新增/修改/删除/优先级/启用状态；候选先编译；备份当前规则；用户确认后才写，热更新或保存失败回滚。统一或明确分层限额，备份必须覆盖合法最大配置。 | 往返恢复、同 ID 冲突、删除/停用、外部修改、超限、写失败/热更新失败回滚均有测试；不自动启用新规则、不绕过审计；敏感值不回显到日志。依赖 FUP-13。 |
| **FUP-18** | **没有完整配置备份/恢复。** 规则包不含 server/system_proxy/dns_routing/autostart 等；无版本/校验和/来源信息。 | 明确区分“规则包”与“完整配置备份”；备份可恢复非秘密配置，不包含 CA 私钥、toolchain 原文快照等秘密；带 schema 版本、校验和与格式校验；恢复走预览+显式确认+当前版本自动备份。 | 能恢复全部非秘密配置并保留私钥不动；不兼容版本/校验失败拒绝；不把备份称为跨机凭据迁移。 |
| **FUP-19** | **CA 信任生命周期与叶证书缓存未闭环。** Windows `certutil` 只 `spawn()` 后立即按成功提示，不等待/核验安装；非 Windows 用 `Notice::ok` 提示“不会自动安装”；无移除信任；重置 CA 只删文件不提示移除旧根。叶证书约 365 天但缓存命中不检查到期、无 LRU/上限，宽主机规则可使其增长。 | Windows 等待进程退出并核验证书 store 中确为本应用根、支持按指纹移除；非 Windows 用中性信息文案并给平台指引，别用“成功”样式；重置前明确提示先移除旧信任。缓存加到期前重签、TTL/LRU 上限，根轮换前提醒；Windows 私钥目录收紧当前用户 ACL。跨平台自动安装另列设计门。 | 安装取消/失败/成功路径不同提示；重置前提醒；可注入时钟测试叶到期重签，缓存限界不驱逐活跃任务；文档与实际一致。若做真实 store 修改只由用户实机执行，CI 不触碰系统证书。 |
| **FUP-20** | **工具链导出会给出与实际不符的官方源片段；快照敏感且保护不足。** `Applied` 但 `applied_source` 为空（例如只应用代理）时直接回落官方片段，即使原文件已有自定义/隐藏源；[SECURITY.md](SECURITY.md#L70) 的承诺与该边界不一致。快照原文明文，Windows 无 ACL 收紧，进程内锁不能防多进程竞态。 | 仅在 `applied_source` 存在，或确知当前源就是官方默认时才导出；否则不生成。把凭据快照加密或至少收紧当前用户 ACL，并加入跨进程文件锁/条件重写；敏感原文不进日志。 | 针对“应用代理+原自定义源”的回归：不显示/不复制官方错误片段；错误/冲突路径无原文泄露；并发幂等写最终配置/快照/hash 自洽、无丢更新或撕裂，过期前置状态的写入才拒绝；做并发/重启故障注入。 |
| **FUP-21** | **传输资源边界未形成统一硬上限。** `default_timeout_ms` 只管建连/首次读/若干流式操作，响应流式复制与固定长度读取无超时；accept 每连接无限 spawn；无连接/每目标并发；`max_header_bytes` 仅在可复用/池候选/有头编辑路径完整收头，普通非复用响应直接透传首读缓冲；不透明 CONNECT 直接永久双向复制，不受 WebSocket 空闲超时约束。 | 统一响应头/正文的有界读取与超时策略，明确慢读/大文件是否允许长下载；加总连接、每目标、正在上传并发上限；为流式上传定义总墙钟/速率/并发上限；为不透明 CONNECT 评估可选空闲/总寿命/字节速率上限并确保停止可取消。 | 回环测试慢读/半开/超限/永久隧道：未写响应头时按类别映射（上游类 502/504、客户端请求体类 400）；响应头已发出后不得改状态，只能记 Failed、关闭连接并取消任务；默认大文件仍流式不整缓存；配置兼容与文档一致。 |
| **FUP-22** | **非回环监听可配置但无认证或来源白名单。** `Config::validate` 接受任意 IP，启动直接绑定且代理没有鉴权；用户手改 `0.0.0.0` 会成为局域网开放的转发/MITM 入口（当前 SECURITY 已警告，但产品层没有强制门）。 | 默认继续只监听回环。非回环监听必须显式高风险 opt-in，并在开放前至少具备代理认证或来源地址过滤之一；配置加载时校验/警告，避免静默绑到局域网；凭据不写日志。 | 默认配置和非回环缺确认/缺认证时拒绝启动并给可操作错误；显式启用后的认证/来源过滤有回环及 fake 来源测试；文档/UI 明示风险。 |

### 5.1 已证实但可并入上述修复的小项

- `CONFIGURATION.md:139` 称上游池超限“新连接丢弃”，实际每 key 满时淘汰最旧再放新；需改文案或实现并测试明确策略。
- `exit_guard::evaluate_recovery` 有单测但生产路径未使用，实际由 UI 自己汇总失败；停止场景仍显示“退出前恢复失败”文案。应统一接入或删去误导性“完整状态机已接入”表述。
- `exit_guard` 的普通 Drop 只有 `let _=` 级别尽力清理；真正的崩溃恢复需要 FUP-02，不可把优雅退出保护说成异常退出保护。
- 系统设置页绕过说明仍写“写入 Windows ProxyOverride”，与 macOS/Linux 原生绕过不同。
- `README.md` 的历史验证记录较长；新改动只需追加新记录，不应为了格式重写历史。历史条目标题“未发布”是时间点记录，不必删除。

## 6. P2：能力补齐与待通过设计门的迁移项

这些项不再阻塞基线收口；按用户价值、外部条件和评审结果选择，不建议一次全做。

| ID | 目标与上游差距 | 建议方案/边界 | 依赖或门槛 |
|---|---|---|---|
| **FUP-30** | **CA/企业网络 TLS 信任不完整。** 上游支持自定义 PEM 证书等；本地只有内置 webpki 根或危险地关闭校验，无系统根、自定义额外根或 mTLS。 | 做显式 TLS profile：额外根（PEM 路径/内容校验）、系统根 opt-in、客户端证书、仅指定主机覆盖；默认保持严格校验。凭据不明文展示/不写日志。 | 先设计门：信任来源、私钥存储/ACL、热更新/重启语义、失败提示；测试只用回环/测试证书。 |
| **FUP-31** | **上游高级拦截规则未迁移。** 上游有镜像 `backup/test` 自动切换、缓存 `cacheDays`/OPTIONS、`replace`/请求响应替换、重试等；本地只有单一静态动作与头。 | 先做“静态、可验证”的镜像候选/健康检查/失败切换原型，限制次数、超时、重定向循环、审计与可回退；缓存与正文替换单独立 RFC（隐私、磁盘、编码、长度、缓存中毒）。禁止脚本/模板求值混入。 | 先给语义矩阵，分“可安全静态化/需设计/永不做”；从多镜像 failover 最小增量开始，必须有回退与上限测试。 |
| **FUP-32** | **Xget 仅为两个 GitHub 下载 302 模板，不是插件。** 上游文件头注释自述 overlay 覆盖 84 个平台键（按该注释口径，未独立核验域名数），覆盖 gh/raw/gist/gitlab/codeberg/hf/包源/容器/AI API 等；主要采用透明 `proxy`/`replace` 与动态路径变量，支持自选实例及 CF Access secret。本地两个模板是 **302 `redirect`**，地址栏与请求语义不同，不能承载大多数上游行为。 | 不照搬动态 overlay。先整理经评估的静态模板包与“自托管实例 URL”配置；新增同类模板前逐条决定是否允许透明代理及动态路径；仅允许明确固定语义；如需认证头，先做系统密钥库/秘密存储，默认不开启第三方公共实例。 | 模板逐条独立编译、默认停用、风险/域名说明；凭据不进普通配置；全量 84 键不是近期承诺，也不把 302 示例计为插件级迁移。 |
| **FUP-33** | **上游 PAC/Overwall 规则引擎未迁移，本地只有另一种静态预览。** 上游用 GFWList/ABP 解析、更新/缓存与域名匹配，决定是否进入 **Overwall 增强转发**；没有证据表明上游写系统 AutoConfigURL。本地已有静态 PAC 文本预览与剪贴板/显式本地文件导入的简单 GFWList/base64/ABP 域名抽取（固定语法、仅内存、限额、原始文本/文件名不回显），但无自动下载/更新/缓存、完整 ABP 语义、多服务器或系统 AutoConfigURL/文件写入；当前 host 级 over-approx 忽略 path、host 正则时全 PROXY。 | 分开两条线：① 上游迁移线——GFWList/ABP 解析、更新、匹配与 Overwall，另走增强模式设计门；② 本地新目标——loopback PAC URL/文件托管、写系统 AutoConfigURL、与手动代理/WPAD 互斥、恢复原设置、浏览器引擎兼容验证，单独评审。 | 两线不能相互计作完成；系统写入依赖 FUP-02/11 的事务与原值恢复，浏览器/平台实机由用户验收；未通过前保持“仅预览”。 |
| **FUP-34** | **工具链插件覆盖是子集，且并非每个本地能力都来自上游迁移。** 本地无 Yarn、更多 npm/pip 镜像、Git URL 级 no-proxy、自动启停；npm 上游还管理多个二进制镜像持久环境变量及自定义 npm/pip 命令。上游 pip 的 `setProxy/unsetProxy` 实际为空，**本地 pip 代理是本地扩展**；上游 `trusted-host` 默认放宽 pip 证书校验，属于有意不迁的安全降级，不应作为普通覆盖缺口。 | 在显式操作、可恢复前提下扩展：Yarn registry/代理、更多经过验证的 HTTPS 预设、npm/pip 证书信任只读诊断、Git 分域不代理。**不迁移 `trusted-host`、关闭 TLS 校验、自动写 `cafile`/`NODE_EXTRA_CA_CERTS`**；证书信任只用 FUP-30 的显式 profile。持久二进制变量与 FUP-36 一起走 RFC；自定义命令先做安全分诊，不能默认放行。 | 每个工具单独适配/冲突测试；快照共享规则不回退；第三方面源风险说明同步；能力表区分“上游迁移”“本地扩展”“不迁移的 TLS 降级”。 |
| **FUP-35** | **DNS 优选是仅 7 个 GitHub 主机的窄替代。** 上游有用户配置域名映射、多 DNS provider（UDP/TCP/TLS/HTTPS）、IPv4/IPv6 family、周期测速、NAT64、Cloudflare/ECH。 | 不直接开放任意目标。先扩展白名单与用户显式配置的可选固定目标集合，补 AAAA/DoT/多候选实测与稳定性，保留进程内、可丢弃、失败回退。ECH/NAT64/Cloudflare 各自预研门，不承诺与 DNS 路由同版；本地 hosts 不改。 | 默认零探测、不改系统 DNS 的红线；每个新外部端点记录隐私原因、顺序、超时、上限与回环 fake 测试。 |
| **FUP-36** | **其他环境自动化与传输增强。** 环境变量写入已有 RFC No-Go；WebSocket 无帧级配额/握手审计；上游池只限安全无体 GET/HEAD/OPTIONS/TRACE。 | 环境自动写保持冻结（见第 7 节），若重开仅按 RFC 5.4。可先补 POSIX shell 只复制片段。WebSocket 帧级检查/总 TTL、带体请求重试/池化需单独威胁模型；没有流量证据不得放宽不重试边界。 | RFC 5.4 明确重开条件；传输改动先有性能/命中率测量及安全边界测试。 |
| **FUP-37** | **可观测性有限。** 日志无轮转/大小限制，写失败静默；无进程归因、阶段耗时、历史加载。 | 先做日志健康检查与可见告警、大小/日期轮转、保留策略，保持现有隐私字段；阶段耗时可按不含敏感内容的最小元数据评估。进程归因涉及系统权限/隐私，单独 opt-in 设计。 | 长跑/磁盘满/损坏日志不拖垮代理；schema 兼容测试；保持查询串/头/正文不落盘。 |
| **FUP-38** | **桌面/交付缺整条链路。** 无托盘、无 Windows/macOS/Linux 安装包、无签名、无自动更新；Windows 自启只打开窗口，不自动启代理。 | 先做 GPUI 托盘最小 spike（Shell_NotifyIcon/平台等价）验证关闭到托盘与退出恢复保护；再做安装包/卸载保留数据；代码签名需真实证书/密钥库；最后才有签名更新的清单/验签/回滚/安装前恢复。 | 托盘 spike 可 No-Go；签名依赖外部证书；自动更新必须晚于签名/安装器。不要将托盘实现为无提示后台驻留。 |
| **FUP-39** | **GUI 功能仍不等价。** 无帮助中心、完整配置 JSON 编辑器、服务分组/安全/默认模式切换、插件专属页。 | 优先做只读“运行诊断/帮助/当前生效值”，完整 JSON 编辑器必须与保存校验/回滚/未知字段策略配套；模式切换只在能力成熟后引入。 | 每个 UI 控件稳定 id、可键盘访问、错误可操作；不以 UI 页面数量宣称功能等价。 |
| **FUP-40** | **free-eye 没有迁移，不是本地诊断的一部分。** 上游按需做 Route/DNS 污染/TCP/TLS（无 SNI/允许 SNI/被阻 SNI、TLS record/ClientHello 分片规避）对照测试，运行后保留最近一次进程内结果并上报日志/状态（未确认报告持久化）；本地只有固定 GitHub 的 DNS→TCP→TLS→HTTP 连通性分层诊断。 | 作为独立研究项：若做，只能手动触发、固定/显式白名单、默认零探测、结果仅内存、无外网 CI；不自动提供规避方案或执行远端测试。 | 先确认用户需求和网络探测隐私边界；不能写入近期承诺；本地现有 GitHub 诊断不应标为 free-eye 的“部分迁移”。 |
| **FUP-41** | **系统代理周边模式未迁移。** 上游 `proxyHttp=false` 时系统代理只覆盖 HTTPS，`true` 时同时覆盖 HTTP/HTTPS；本地当前始终同时设置 HTTP/HTTPS。上游还管理 `setEnv` 代理环境变量及由系统根和 DS CA 组成的 CA bundle、更新国内域名 bypass 列表、回环豁免；本地只写手动代理与静态 bypass。 | 逐项评估：HTTPS-only/双协议模式可做显式配置。**代理环境变量与 CA bundle 不能援引 RFC 5.4 作为范围或批准依据**（该 RFC 明确排除它们），必须另立设计门，覆盖完整变量清单、原值备份、跨进程通知、系统根合并、失败回滚与未覆盖环境；域名 bypass 不后台下载，最多固定/手动更新；回环豁免需独立提权/回滚设计。 | 不能用自动写入扩大全局影响；每项有默认关闭、恢复与边界说明；未获准前保持未实现。 |
| **FUP-42** | **出站父代理/代理链未迁移。** 当前只直连目标；企业网、上游认证代理或网络隔离场景不可用。这与 TLS profile 是不同协议/认证层问题。 | 单独设计出站适配器：显式 HTTP/SOCKS 父代理 URL、认证、407、按主机排除、DNS/路由与不重试边界；凭据走安全存储，默认关闭；涉及 TLS 握手仍坚持严格校验，除非用户显式规则例外。 | 独立设计门后另立项；回环 fake 父代理测认证/407/不重试带体/路由排除；不与 FUP-30 混在一个提交。 |

## 7. 当前非目标、冻结项与重开条件

| 项目 | 当前结论与理由 | 重开条件 |
|---|---|---|
| 远程配置自动拉取/合并 | **不做默认能力。** 上游远程配置不仅改镜像/脚本，还能改 intercept、SNI、DNS/ECH、预设 IP、插件；自动信任会扩大流量控制面。 | 用户明确要求且接受签名清单、固定 schema、来源/权限、差异预览、显式应用与回滚；先 RFC/安全评审，绝不在代理进程执行远程 JS。 |
| Tampermonkey/脚本注入、响应正文脚本、自动解压重写 | **长期不做。** 不在代理进程执行 JS，不自动解压/改码；声明式 `mock/redirect/block` 不能冒充等价。 | 若未来只做有限声明式内容规则，单独 RFC 讨论编码/长度/缓存/注入边界；任意脚本仍保持不做。 |
| P2P / 共享节点 | **暂不立项。** 上游确有完整实现（TLS1.3+CONNECT、节点令牌/密钥库/UPnP/STUN/配额，受解锁门控），但本地缺身份/鉴权/滥用治理/合规评估。不能写成“上游没有”。 | 产品目标明确变更，且完成认证、端到端安全、滥用/配额/密钥存储与合规设计门。 |
| Overwall 增强模式 | **不实施。** 依赖多远程代理服务器/凭据和动态 PAC/GFWList，当前本地既无服务器信任模型也无 PAC 写入。 | 完成服务器认证/传输加密/秘密存储/目标范围/故障切换/系统配置恢复的独立设计门；在此之前 PAC 仅预览。 |
| npm/pip 持久环境变量自动化 | **No-Go for now，按 RFC 5.4。** 只保留临时片段复制；变量会影响用户所有后续进程，原值可能敏感。 | 用户明确要求持久自动化并接受 RFC 5.4 的仅 Windows 两变量、显式应用/恢复、值类型保留、冲突拒绝、回滚与 fake backend 验收。 |
| 动态/模板化头字段，任意正则求值 | **不做默认能力。** 静态可验证头是安全边界。 | 需封闭变量集、上下文校验、注入与长度上限、审计与回滚的独立 RFC；不带任意 JS。 |
| HTTP/2、HTTP/3、ECH、NAT64、Cloudflare 优选、其他实验性加速 | **当前不实现。** HTTP/2 可未来做默认关闭的“下游 h2 MITM、上游 h1”G1 原型；HTTP/3/QUIC 需另行 RFC，不能由 TCP CONNECT 承载；ECH 等需单独评估。 | 明确用户需求 + 独立 RFC/原型 + 回环安全/性能/体积门槛；HTTP/3 另需 MASQUE/UDP 方案。 |
| 自动修改系统 DNS/hosts、遥测、自动上传配置 | **不实施。** 已有进程内、opt-in、可清空路由已足够；遥测违背本地隐私定位。 | 不重开；若产品目标改变另行评审。 |

## 8. 建议顺序与里程碑

> 以下是执行顺序建议，不是已批准日期。每个里程碑只在所有相关 CI 成功、文档一致且用户实机项单独记录后才能发布。

1. **`v0.7.1`「可信基线」**：FUP-01、FUP-02、FUP-03、FUP-04，加上 FUP-11、FUP-12、FUP-13、FUP-14、FUP-19。目标是以小修复消除误导、隐私泄漏和默认系统代理的恢复风险，**不加新迁移大功能**。
2. **`v0.8.0`「可恢复、可携带」**：FUP-11（若未在上批完成）、FUP-15、FUP-16、FUP-17、FUP-18、FUP-20、FUP-21、FUP-22。优先完成规则包应用/完整配置备份、系统代理原状态恢复和传输硬边界。
3. **`v0.8.x / v0.9`「按门补齐」**：FUP-30/31/32/33/34/35/37/39/41/42 中需求明确且评审通过的子集。每项单独设计门/增量，不同时引入缓存、动态模板和外部探测这类复合风险。
4. **`v1.0` 候选「交付工程」**：FUP-38 的托盘 spike（可提前独立做）、安装包、代码签名与签名自动更新；没有签名证书就继续标注未签名，不先用未签名通道做静默自更新。
5. **持续研究门**：FUP-36 的协议/传输长期项、FUP-40 的独立网络审查诊断、HTTP/2 G1、HTTP/3/ECH、Overwall；P2P/远程脚本保持非目标。

依赖要点：FUP-02 → FUP-11/FUP-33；FUP-13 → FUP-17/FUP-18；FUP-03 → 所有 macOS/Linux 声明；FUP-38 安装器 → 代码签名 → 自动更新；HTTP/2 G1 独立于 1.0，不阻塞 Windows 交付。

## 9. 统一验收与文档治理

### 9.1 每个增量的 Definition of Done

- 遵循 [AGENTS.md](../AGENTS.md)：本地只编辑源码，编译/格式化/Clippy/测试/构建只在 GitHub Actions runner；不得把本机“应该能编”当验证，不能把测试成功说成用户实机通过。
- `ds-core` 先加纯逻辑/失败注入测试，再接入 `ds-gpui`；涉及网络用回环和 fake，禁止公网/真实注册表/系统代理/证书；新控件有稳定 id、成功/失败 Notice；保存/热更新失败要回滚，不显示与实际相反的提示。
- 涉及安全边界先更新 `AGENTS.md`、SECURITY 对应威胁模型与恢复方案；不降低默认校验/监听/日志隐私。
- 跑完整 CI；相关平台矩阵全绿；从成功 run 回写格式化结果/锁文件；发布记录写清 commit、run、资产大小/哈希、未验证项。
- 行为变化同步更新状态表/README/CONFIG/SECURITY；把本轮实际完成状态改为已核实结果，不能仅依据提交说明。

### 9.2 本次建议先交的文档修复单

- 先修 FUP-01 的 UI/README/MIGRATION/SECURITY 矛盾与子模块基线；保留历史章节时，对历史数字加时间点语义，当前摘要引用新的单一状态表。
- 给每个未实机项统一标签：`已实现（CI/源码验证）`、`部分实现（未实机验证）`、`未实现`、`暂缓（No-Go）`、`不做（非目标）`。避免把“已有后端/fake 测试”写成平台能力已完成。
- 将 `docs/MIGRATION.md` 开头指向本文作为后续执行入口；后续里程碑完成时先更新本文工作项状态，再改 README 摘要。

## 10. 实施进展（2026-12-23）

| 工作项 | 状态 | 落地与验证 | 仍剩余 |
|---|---|---|---|
| FUP-01 | 已修复 | PR #16，合并提交 `78904c9`；run `51289924897` 全绿。修正关于页、README/MIGRATION/SECURITY/CONFIG/AGENTS 状态与基线，回写 rustfmt。 | 后续增量按单一状态表持续同步。 |
| FUP-04 | 已修复 | PR #17，合并提交 `2ee6314`；run `51289241057` 全绿（原有 159 项 + 新哨兵回归）。畸形绝对 URL/不支持目标/CONNECT 错误不再把原 target 写入错误响应或 JSONL。 | 其他错误文本继续按同一不泄露原则审查。 |
| FUP-02 | 已实现（核心与启动对账） | PR #19，合并提交 `a7f2d428`；run `51295043954` 全绿。写前持久化 `system_proxy/ownership.json`、启动仅精确匹配实时 endpoint 才认领、失败保留标记、仅成功关闭后清除；含 4 个注入后端/临时文件测试。 | 真实系统代理启停与 Windows 重启仍由用户实机验证；应用前原始代理快照/事务回滚仍属 FUP-11，不在本次范围。 |
| FUP-11 | 部分修复（Windows 原值快照/恢复；Linux GNOME 原值快照/fake 验证；Unix 单命令超时有界） | PR #59，合并提交 `05f4068e`，run `51552379857` 全绿（rustfmt 回写、cargo-lock 一致）。`ownership.json` 升级 v2，记录 endpoint 与可空的 Windows 原 `ProxyEnable`/`ProxyServer`/`ProxyOverride`；旧 v1 仍走关闭为直连兼容。Windows 启用前捕获原值，空 bypass 删除旧 `ProxyOverride`；启用失败尝试恢复原值，恢复成功才清标记，恢复失败保留标记并报告组合错误。正常关闭仅在当前仍启用且服务器等于记录 endpoint 时恢复原三值并清标记；外部改为其他代理则拒绝覆盖并保留快照；已有仍匹配归属时重试不把本应用 endpoint 当原值重捕获。新增 fake backend 测试覆盖原值往返/恢复、部分失败回滚、恢复失败标记保留、外部修改拒绝、v1 fallback、快照校验与重试不重捕获。PR #61（合并提交 `05fec3ac`，run `51557595806` 全绿，rustfmt 回写/lock 一致）为便携 `SystemCommandRunner` 增加有界子进程执行：stdin 置空、stdout/stderr 独立线程排空且各保留最多 64 KiB、20 ms（不超过超时/4）轮询 `try_wait`，单命令 15 秒 `kill`/`wait` 直接子进程；超时/等待错误不 join 输出线程，后代继承管道时立即返回错误但不承诺进程树终止；正常退出可 join。Windows 子进程测试覆盖状态/双流、超时返回时限与输出截断。PR #63（合并提交 `db1362b0`，run `51714140916` 全绿，formatted-source 无 diff、cargo-lock 一致）在 v2 可选原配置中新增 GNOME `mode`、HTTP/HTTPS host/port、`ignore-hosts`；Linux 启用前读取并严格解析/校验六字段，失败不修改；正常归属关闭时按 ignore-hosts、两端点 host/port、mode 最后顺序恢复，启用失败走同一恢复；fake runner 覆盖读取/转义数组/拒绝畸形与超长/恢复顺序及 ownership JSON 往返，Windows 原字段无值时省略但旧 null 仍可读。 | 真实 Windows 注册表/退出/重启与 macOS/Linux 实机未验证。Linux GNOME 外部修改判断原先仅看实时 mode 与 HTTP host/port；PR #85（v0.7.1 后未发布）升级 ownership v3，Windows/GNOME `status()` 返回完整原始 `observed`，记录预期 `applied` 并与实时字段完整比对，可发现仅改 HTTPS、ignore-hosts、ProxyEnable 或 ProxyOverride 的变化并拒绝覆盖；旧 v1/v2 与 macOS 仍端点回退。部分恢复失败只保留标记但可能已有字段变更，不保证自动回滚。macOS 仍未保存/恢复原服务端点/绕过列表；Unix 调用仍同步阻塞 UI、无整次取消/总预算/进程树终止保证或状态错误类型化；Linux 真 `cfg` 接线未在 Windows CI 类型检查，各平台完整原值事务尚未完成。 |
| FUP-12 | 已修复（待实机） | PR #20，合并提交 `2fe53f38`；run `51298096245` 全绿。开机自启删除只忽略 NotFound，权限错误上抛；保存配置失败尝试回滚原 Run 值并明确报告。 | 真实 Windows 注册表权限失败/登录启动由用户验证。 |
| FUP-14 | 已修复 | PR #20。监听地址改为经校验的 IP + `SocketAddr::new`，`::1` 等合法 IPv6 不再因字符串拼接启动失败；补 v4/v6 与非法 host 单测。 | 真实 IPv6 网络环境由用户实机验证。 |
| FUP-15 | 已修复 | PR #22，合并提交 `e8d7303`；run `51303020058` 全绿。`audit_report` 暴露启用数/已进入规则数/已比较对数/规则与配对截断标志；UI 对预算耗尽即使零 finding 也显示“结果不完整”和计数；移除两个 anchored glob 仅凭共享后缀判相交的误报，新增预算与反例测试。 | 仍为保守启发式，无法证明的表达式继续不提示；不代表完整形式化证明。 |
| FUP-16 | 已修复 | PR #26，合并提交 `ec0f9d0`；run `51312599534` 全绿（ds-core 175 passed）。`AppliedRoute` 记录 `verified_at`，`route_for`/快照按 30 分钟 TTL 过滤过期路由；自动刷新无可用候选、缺目标或整轮失败会撤下旧路由并记录可见回退事件；诊断对全部 TCP 可达候选（最多 4 个）分别做有界 TLS/HTTP 并展示逐候选结果，不再只检查最快 TCP 候选。新增 5 项 fake 时钟/纯聚合测试，runner rustfmt 已回写。 | 真实公网诊断/路由效果与 UI 面板视觉需用户实机确认；诊断总耗时随候选数增加，但每步仍独立受 `timeout` 限制。 |
| FUP-17 | 已实现（本地规则包合并/替换） | PR #31，合并提交 `91291d35`；run `51487991578` 全绿。新增 `removed_ids` 预览、`parse_rule_bundle` 与纯内存 `plan_rule_bundle_apply`：同 ID 用包内版本，合并保留包外当前规则、替换移除，新 ID 强制停用；结果须≤1024 条且通过编译。UI 策略按钮只进入待确认状态，确认后编译/热更新/原子保存，失败回滚内存与热表并备份 `config.json5.bak`；新增 3 项 tests。 | 仍不拉取远程规则、不做签名信任/跨机恢复；UI 保存失败/热更新失败回滚为状态编排审查 + CI 编译，无 GPUI 故障注入自动化；真实剪贴板需用户实机确认。 |
| FUP-18 | 已实现（本地完整配置备份） | PR #33（合并提交 `09add2ec`，run `51491050638` 全绿）新增严格 JSON `config_backup` v1：完整 Config、创建时间、校验和、4 MiB 上限，拒绝未知嵌套字段/格式/版本/校验和/配置校验失败；不含 CA 私钥/证书、toolchain 快照、ownership 与日志。系统与设置页 `config-backup-copy`/`config-backup-inspect` 只导出/预览；`config-backup-restore` 只进入待确认，代理停止后 `config-backup-confirm` 才原子保存并保留 `.bak`，失败回滚；取消不改配置。PR #47（合并提交 `61b42e27`，run `51520024312` 全绿）启用 `serde_json/preserve_order`，校验和同时接受当前规范化 Config 与备份原始紧凑 config 对象（保持字段顺序），兼容新增默认字段前的旧备份并取默认值，重排/缺字段后改值仍拒绝；新增旧 schema 与篡改回归、rustfmt 回写、cargo-lock 核对一致。 | 仅本地剪贴板明文 JSON，不加密/不签名，不做跨机凭据/CA/工具链迁移；兼容校验要求旧备份的原始 config 对象未经字段重排或改写；恢复只写配置无系统副作用，`autostart` 保留当前注册表镜像值并提示差异；UI 无故障注入/剪贴板自动化，需用户实机确认。 |
| FUP-19 | 部分修复 | PR #28（合并提交 `2805a00`，run `51479023231` 全绿，ds-core 177 passed）叶证书缓存 365 天有效、到期前 1 天续签、最多 256 条 LRU 且不驱逐活跃 Arc；`Notice` 信息/警告、非 Windows 中性手动指引、重新生成提醒移旧根。PR #51（合并提交 `bef33d2f`，run `51526688279` 全绿）Windows certutil 后台最多等 300 秒，超时 kill/wait，经 UI tick slot 报告退出状态并禁止重复安装。PR #55（合并提交 `fc0bd1fb`，run `51535086546` 全绿；runner rustfmt 已回写、cargo-lock 一致）新增 ds-core `trust_store` 纯解析：退出码 0 后用 `certutil -hashfile <证书> SHA1` 与 `certutil -user -store Root` 的完整 40 位十六进制 token 精确核对；命中成功提示、未命中警告、核验命令失败错误，补独立指纹/前缀/41位扩展串回归测试。PR #65（合并提交 `4a8f22a6`，run `51728173182` 全绿，runner rustfmt 回写、cargo-lock 一致）新增 Windows 当前根证书显式两步移除：后台计算当前文件 SHA-1 并只读检查当前用户 Root 列表，仅命中时显示完整指纹待确认；确认后复核当前文件指纹，以参数数组运行 `certutil -user -delstore Root <40位SHA1>` 并最多等 300 秒（超时 kill/wait 直接子进程），退出后重查列表，仅目标指纹消失才成功，仍存在警告、失败错误；不删除本地证书、不清理其他/未知旧根；安装、移除预览、待确认、运行中拒绝重新生成或另一证书操作，新增稳定 UI id，文档同步。<br>边界：真实 certutil/界面点击/提权与环境策略未实机，只做编译与状态编排验证。 | store 核验和移除仅操作当前用户 Root 列表成员，不验证系统策略、链构建或浏览器实际信任；只支持移除当前文件对应指纹，重置后的旧根仍须手动按指纹移除。Windows 私钥 ACL 已由 2026-12-25 W03/PR #67 补齐，跨平台自动安装/移除未实现；GUI/certutil 交互未实机自动化，运行中移除不可从界面取消，等待与提示仅编译和静态逻辑验证。 |
| FUP-22 | 已修复（采用拒绝策略） | PR #29，合并提交 `0a1e613`；run `51480731613` 全绿。`Config::validate` 只接受回环 IP（`127.0.0.0/8`、`::1` 等），`0.0.0.0`、`::`、局域网/公网地址在绑定前被拒绝并说明当前没有代理认证/来源白名单；新增 1 项回环/非回环校验测试。 | 未新增代理认证或来源过滤，因此不提供非回环监听；如未来需要局域网共享，须另过认证/来源过滤设计门。 |
| FUP-13 | 核心与 UI 回滚已实现 | PR #23 原子写/备份/未知版本门（合并提交 `e6e5925`，run `51305633236` 全绿，新增 2 个临时目录测试）；PR #24 保存失败回滚规则/端口/HTTPS 解密/上游校验/请求流式/系统代理自动开关并重载旧规则（合并提交 `f236a1d`，run `51306666777` 全绿）。 | UI 失败路径是状态编排代码审查 + CI 编译通过，尚无 GPUI 失败注入自动化；真实只读磁盘/写失败由用户实机验证。 |
| FUP-20 | 部分修复 | PR #20 修复 Applied 但无 `applied_source` 时对自定义/脱敏 `observed_source` 错导出官方片段的问题。PR #35（合并提交 `91c62f29`，run `51496409129` 全绿）为 `toolchain` 快照读-检查-写事务加 `.operations.lock` 跨进程锁，快照改用同目录私有临时文件+同步+原子 rename，Unix 从创建起 0600，失败清理临时文件；新增 2 项锁阻塞/原子写测试。 | Windows ACL 收紧已由 [剩余方案 W03/PR #67](REMAINING-MIGRATION-PLAN.md) 补齐并接入共享私有写入器；快照加密仍未实现；跨进程锁只串行协作的本应用实例，外部工具直接修改目标文件仍由既有哈希冲突检查拒绝覆盖。 |
| FUP-21 | 部分修复 | PR #37（合并提交 `d4c3a0ad`，run `51500782087` 全绿）新增 `server.max_connections`（默认 512，允许 1–4096，旧配置/默认配置兼容）；accept 以 Semaphore 限制同时活动客户端连接，超限 socket 非阻塞尝试 503 后关闭且不 spawn 任务；初始请求头读取受 `default_timeout_ms` 限制；新增配置边界测试与回环集成测试。PR #39（合并提交 `22bcea07`，run `51506451809` 全绿）为响应体读写应用无进展时限；PR #41（合并提交 `00c46726`，run `51509629135` 全绿）将普通转发客户端响应头/前缀及上游池 HEAD 写入也纳入同一时限，补停滞/阻塞回归。PR #43（合并提交 `784b57b0`，run `51513654792` 全绿）新增 `server.max_concurrent_stream_uploads`（默认 4，允许 1–64，旧配置兼容）Semaphore：仅实际进入流式正文转发的请求在发100/连上游前 `try_acquire_owned`，额满 503/Failed 不排队；正文发送/失败结束即释放，不占响应下载，补配置边界与暂停上传503/释放恢复回环测试。PR #45（合并提交 `9ded40de`，run `51516775478` 全绿）将本地 Redirect/Block/Mock、本地错误响应及 100 Continue 的整次写入纳入 `default_timeout_ms` 总完成时限，写超时按失败处理且不进入本地 keep-alive，扩展阻塞客户端本地响应回归。PR #49（合并提交 `de01f225`，run `51523955272` 全绿）新增 `server.transfer_total_timeout_ms`（默认 300000 ms，允许 100–86400000）为普通转发响应体流式中继及流式上传设置总墙钟截止，慢滴速也会失败；新增配置边界、慢滴速响应、暂停上传 504/Failed 单条统计测试；runner rustfmt 已回写、cargo-lock 一致。PR #53（合并提交 `7bc0bc59`，run `51529083767` 全绿，格式无 diff、cargo-lock 一致）新增 `server.max_requests_per_second`（默认 1000 次/秒，0 关闭，允许 0–100000）全进程令牌桶：CONNECT/有效 HTTP 各计一次，桶空在规则/上游前返回 429/Failed，不排队重试；补配置边界与确定性突发/补充测试。PR #57（合并提交 `c183425f`，run `51542677325` 全绿；rustfmt 回写、cargo-lock 一致）新增 `server.max_concurrent_buffered_request_bodies`（默认 8，允许 1–64，旧配置兼容）Semaphore：未进入流式上传且声明 Content-Length/Transfer-Encoding 的转发请求在读正文前取许可，额满 503/Failed 不读正文/不连上游/不排队；构造 outbound 后丢弃原 body，发送完成/失败并读完首段响应后释放并丢弃 outbound；补配置边界与暂停缓冲请求503/完成释放回环测试，文档保守最坏约 2×32MiB×8=512MiB。 | 仍无非流式请求体总字节预算（仅并发许可上限）；限速为全进程而非按客户端/IP/目标；PR #82（v0.7.1 后未发布）新增 `server.max_concurrent_per_target`（默认 32，允许 1–512，旧配置兼容），键含协议、规范化上游主机、端口与 HTTPS/WSS 有效 SNI，按在途 HTTP/WebSocket 交换或不透明 CONNECT 隧道计数，超限在读取/转发请求体、连接上游或写成功响应头前返回 503/Failed 不排队，结束/失败自动释放；本地动作不占额度、MITM 外层不单独计数、空闲池不计。PR #83（v0.7.1 后未发布）新增可选 `server.opaque_connect_idle_timeout_secs`（默认 0 关闭，允许 0 或 1–3600 秒，仅不透明 CONNECT）与 `server.tunnel_total_timeout_secs`（默认 0 关闭，允许 0 或 1–86400 秒，不透明 CONNECT 与确认 WebSocket 101）：默认 0 保持既有无限长 `copy_bidirectional`；开启空闲按双向原始字节活动重置，开启总寿命从写回 200/101 后进入中继一次性计时、活动不延长，到期取消并关闭两侧，不合成 Close 帧、不重试，记单条 Failed/200 或 Failed/101，本地期限不淘汰 DNS 路由。仍无统一剩余总预算或默认开启的隧道寿命限制（两字段默认 0，长期占用 permit 的连接仍由用户显式配置约束）；本地响应为整次完成时限而非分段重置，总连接、流式上传、缓冲请求体与每目标配额额满只报错/503，不能承诺优雅排队。 |
| FUP-03 | 待合入，不能计入当前 `main` | PR #18（open）准备了 `is_supported` 断言、Unix fake 隔离与跨平台 CI 修正。该分支未合入；当前 `main` 仍只有 Windows CI。新一轮 `feat/w01-w03`/PR #67 从最新 `main` 重放测试修复并加入 `core-portability` 矩阵；是否通过以该 PR 的 CI 为准。 | 若 `macos-latest` 仍因托管 runner 排队被取消，拆出/合并 Ubuntu 门禁并单独记录 macOS 阻塞；不得把排队写成代码失败或实机验证。 |

其他 P0/P1/P2 项仍按第 4–7 节状态执行；本表只记录已有合并提交或 PR 证据的进展，不把“下一步计划”写成已完成。

## 11. 结论

`v0.7.0` 是一个真实可发布的原生重写基线，不是空壳；核心代理、规则/证书、传输增强、工具链与规则安全功能有大量可定位实现。剩下的工作分两类：

- **必须尽快收口**：状态口径、隐私日志、默认系统代理遗留恢复、跨平台测试、保存/删除失败回滚、CA 信任、规则包应用、传输资源上限等；这些直接关系用户是否相信“已完成”和是否会被留在断网/错误配置中。
- **可以有计划延后**：高级规则能力、完整 Xget/free-eye 插件等价、PAC 系统应用、Overwall、HTTP/2/3/ECH、桌面安装与更新等；逐项过设计门或明确不实施，不能以模糊的“部分完成”掩盖范围。

按第 4→5→6 节执行，即可把“还差哪些功能”的审查结果转成可验收、可回滚、可追溯的后续迁移开发路线。

## 12. 2026-12-25 实施进展：W01–W03 首轮

- PR [#67](https://github.com/SilkKirk/dev-sidecar-gpui/pull/67) 的 run `51739844347` 全绿：Windows job 的 fmt/clippy/test（`ds-core` 219 passed，其他目标 0）/release/PE/图标版本/上传全部成功；Ubuntu `core-portability` 的 clippy/test 为 218 passed（一项 Windows 条件测试不计入）。macOS runner 多次只排队未开始，已从必需 matrix 移除并记录为环境阻塞，不代表 macOS 已验证。
- W01：修正 `is_supported` 断言和测试对 hash map 顺序的依赖，加入 Ubuntu `ds-core` 门禁；GPUI 仍只在 Windows 构建，真实系统命令仍只在用户实机执行。
- W03：新增共享私有原子写入器，接入系统代理归属、CA 证书/私钥、配置/备份、工具链快照。Unix 创建即 0600；Windows 写入敏感内容前设置仅当前对象所有者与 LocalSystem 的受保护 DACL；临时文件同步后替换，失败保留旧文件并清理临时文件。新增失败注入、并发保存、CA 回滚与 Unix 权限测试；真实另一个本机用户访问拒绝与 CA 两文件之间的崩溃事务未实机验证，快照加密仍未实现。
- W02：README、AGENTS、MIGRATION、SECURITY、CONFIGURATION、本台账与[剩余方案](REMAINING-MIGRATION-PLAN.md)已同步当前事实与未验证边界。该实现尚未发布，`v0.7.0` exe 不包含这些改动。

## 13. 2026-12-25 W04 首步：系统代理状态可观察化

- PR [#69](https://github.com/SilkKirk/dev-sidecar-gpui/pull/69)（待合并）把 `system_proxy::status()` 改为 `Result<SystemProxyStatus>`。Windows 仅把明确的 NotFound 当缺失，其余注册表读取错误上抛；GNOME host/port 解析错误上抛；macOS `networksetup` 的 Enabled/Server/Port 缺失、非法值或已启用 Port 0 返回错误。不支持平台仍为 `Ok(supported=false)`，不与支持后端读取失败混同。
- 归属记录、启动认领、启用失败后的清理、禁用恢复均以类型化结果判断：状态未知时保留归属记录并报告“无法确认”，不再把未知当关闭/非归属。UI 显示“状态未知/归属记录待确认”及可操作提示，不显示“未开启”。
- 分支提交 `c174cab8dccaad3064b96a6d198d20428bb857c0` 的 run [`51744488591`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51744488591) 全绿：Windows `ds-core` 223 passed（新增 4 项；其他目标 0），Ubuntu portable core 222 passed；release/PE/图标/版本/上传成功。`formatted-source`（`17832531488`）与源码一致，`cargo-lock`（`17832970440`）与仓库一致。
- 边界：W04 尚未完成完整原字段冲突比较、持久补偿日志、macOS 逐服务原值快照、Windows 写入顺序与 GPUI 异步化/取消；本轮也不包含真实系统代理实机验证。

## 14. 2026-12-25 W05：自启与退出恢复的未知值失败关闭

- PR [#71](https://github.com/SilkKirk/dev-sidecar-gpui/pull/71)（已合并为 `main` `75f2edbf`，合并后 run `51749402250` 全绿）修复 Windows `AutostartRegistry::read`：仅 Run 项/值 NotFound 视为未设置，权限/解码等读取错误上抛，UI 已有错误路径不会再把它当已关闭；新增 `check_read_result` 纯 helper 与 NotFound/PermissionDenied/InvalidData 测试。
- `evaluate_recovery` 对每个已拥有资源要求明确恢复结果：缺失结果记录 `未返回结果，无法确认已恢复` 并返回 Failed，不再判 Restored。GPUI `restore_owned_state` 改用统一 `RecoveryOutcome` + `evaluate_recovery`，停止/重试/退出不再各自汇总 reasons；无效工具链快照按需恢复处理，重试失败保留最新原因与实际 attempts。
- 分支提交 `0eb2d337052313309d8d41d5b9b3ed2f50638637` 的 run [`51748037712`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51748037712) 全绿：Windows `ds-core` 224 passed（新增 1 项；其他目标 0），Ubuntu portable core 223 passed；release/PE/图标/版本/上传成功。`formatted-source`（`17833902674`）与源码一致，`cargo-lock`（`17832934988`）与仓库一致。
- 边界：真实 HKCU Run 权限错误、登录启动以及 GPUI 弹窗重试/强制退出仍由用户实机验证；未改变自启仅启动窗口、不自动启动代理的现状。

## 15. 2026-12-25 W07 首阶段：传输硬期限、隐私错误与中继取消

- PR [#72](https://github.com/SilkKirk/dev-sidecar-gpui/pull/72) 将缓冲固定长度/精确 chunked 请求体（含 `Expect: 100-continue` 写）由 `read_buffered_body_with_deadline` 用 `default_timeout_ms` 包裹整次读取，超时返回 400/Failed，缓冲额度随失败返回释放且不连上游。请求 framing 错误不再拼接原始 Content-Length、Transfer-Encoding、chunk 长度或行文本，只输出稳定类别/安全上限。
- 带响应头编辑的 `read_rewritten_response_head` 使用 `min(default_timeout_ms, transfer_total_timeout_ms)`；超时在写客户端前映射 504/Gateway Timeout，其他读取/改写失败仍为 502。新增 `write_and_flush_with_timeout` 接入 CONNECT 200 回复、上游请求发送与 WebSocket 升级初始字节；失败收尾的客户端 flush/shutdown 也受期限约束。
- WebSocket 空闲中继由 `join!` 改为 `try_join!`，任一方向错误立即取消另一方向；双向正常 EOF/半关闭仍等待双方完成后返回。新增内存双工停读、哨兵不泄露、写/flush 超时、单向错误即时取消 4 项测试。
- 分支提交 `c7179c9b9ab8c45d95155dfbacc3e6a8d22d5118` 的 run [`51751278607`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51751278607) 全绿：Windows `ds-core` 228 passed（新增 4 项；其他目标 0），Ubuntu 227 passed；release/PE/图标/版本/上传成功。`formatted-source`（`17834898793`）与源码一致，`cargo-lock`（`17835685897`）与仓库一致。
- 边界：每目标并发配额、不透明 CONNECT/默认关闭空闲超时 WebSocket 的总寿命未在本增量实现；部分收尾/清理期限使用 `min(default_timeout_ms, transfer_total_timeout_ms)`，尚未统一改为从请求开始扣减的剩余总预算。真实公网、真实 TLS MITM 长连接与 GUI 仍需实机/专项验证。

## 16. 2026-12-25 W08：流量日志有界轮转、并发写入与健康告警

- PR [#73](https://github.com/SilkKirk/dev-sidecar-gpui/pull/73) 为既有 `logs/traffic.jsonl` 增加可选策略：`Config.logs.max_file_bytes` 默认 16 MiB、允许 1024–1073741824，`max_archived_files` 默认 4、允许 0–32；旧配置缺少整个对象或字段时取默认值，`Config::validate` 拒绝越界，内置默认配置和 `ds-gpui` 启动初始化同步。`Stats::with_logging` 保留 `Stats::new` 的旧接口；活动文件非空且追加本条 JSON 行及换行会超阈值时先轮转，单条 JSON 不拆分，自身超阈值的记录仍完整写入空活动文件直到下一次写入。归档只保留规范命名的 `.1`…`.N`，清理越界/溢出/前导零等非规范数字归档；`N=0` 轮转时清空活动文件，仅保留最新记录所在的单个文件。原 JSONL 字段及查询串/头/正文不记录的边界不变。
- 首轮 Ubuntu run `51758567832` 的 `stats::tests::concurrent_records_produce_only_complete_lines_and_bounded_files` 失败，日志报告较新归档的序号不递增。根因是初版只序列化内存计数，释放锁后才并发执行大小检查/轮转/追加，可能在归档重命名间竞争。修复提交 `5c377e7` 为带日志的 `Stats::record` 增加独立 `log_writer`，持有范围覆盖序号分配、内存统计、大小检查/轮转/完整行追加/flush 与健康更新；正常并发下记录顺序与序号一致，不会交叉写同一行。新增共享 `state_file::open_private_append`：Unix 从创建起 0600，Windows 打开后写入前收紧为仅所有者与 LocalSystem 的受保护 DACL，既有活动文件打开时同样收紧；轮转改名继承权限。
- `StatsSnapshot` 新增 `log_enabled`、累计 `log_write_failures`、`last_log_error`；失败递增计数并保存最近错误，后续成功追加清除 `last_log_error` 但保留累计次数。写入/轮转/权限/清理错误不再静默，也不影响代理返回或内存计数；流量页在 `last_log_error` 存在时显示累计次数、错误、检查权限/空间及轮转文件的非阻断警告。健康字段不写入 JSONL，错误不回显原始请求 framing。新增配置默认/兼容/边界测试、满额轮转、零归档、目录占位失败后恢复、Unix 只读日志失败及权限恢复、8 线程 ×40 条完整 JSONL 与有界归档测试。
- 分支提交 `6db18445966f8517df5cad64fa7ed464f8139373` 的 run [`51759595747`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51759595747) 全绿：Windows `ds-core` **233 passed**（新增 5 项；Unix 专属 2 项不在 Windows 编译，其他目标 0），Ubuntu portable core **234 passed**（新增 7 项）；release/PE/GUI 子系统/图标/版本校验与上传成功。`formatted-source`（`17838007328`）全部 26 个 Rust 文件与本地一致，`cargo-lock`（`17837728303`）与仓库一致。
- 边界：写入互斥只覆盖进程内同一 `Stats`，没有跨进程文件锁，多个应用实例并发写同一目录不在保证内；单条超阈值记录不拆分，因此不能把磁盘上限宣称为严格 `(N+1) × max_file_bytes`；真实磁盘满/只读挂载、Windows ACL 拒绝、长时间轮转及 GPUI 警告交互需用户实机确认；自动化用目录占位和 Unix 只读文件模拟 I/O 拒绝，不等于真实 ENOSPC 部分写测试。日志目录与外部复制的归档不由文件权限逻辑保护。

## 17. 2026-12-25 W10：工具链跨文件崩溃事务与启动恢复

- PR [#74](https://github.com/SilkKirk/dev-sidecar-gpui/pull/74) 为工具链目标配置与快照增加私有待完成意图 `<数据目录>/toolchain/<tool>.intent.json`（v1，`deny_unknown_fields`）：保存操作前目标内容 `before`、首次原文基线 `original`、预期新内容哈希、下一快照的代理/包源字段、是否提交或清理快照及 `prepared`/`target_written` 阶段。意图在目标写入前经共享私有原子写入器提交（Unix 0600/Windows 受保护 DACL），正常快照提交或清理完成后删除。`inspect` 保持只读；检测到待完成、无法读取或损坏的意图时返回 `Invalid`，不把中间状态显示为 Applied/NotApplied。
- `apply_setting`/`restore`/`clear_proxy` 在进程内锁与 `.operations.lock` 双锁下先调用 `recover_pending_locked`。恢复按目标哈希三分支：等于预期新内容则补齐/清理快照并删除意图；等于操作前内容则仅删除意图；其他内容视为外部冲突，不改动目标或快照，保留意图证据并报错阻断后续 apply/restore/clear。新增公开 `recover_pending(tool)` 与 `recover_pending_all()`；UI 启动时调用后者并把失败合并到非阻断错误提示，随后只读刷新工具状态。恢复只完成或撤销用户先前明确发起的操作，不自动应用新设置。
- 目标配置文本不再直接 `fs::write` 或直接让 `git config` 修改目标：所有工具先生成完整新文本（Git 通过参数数组在目标目录唯一临时副本上执行 `git config --file` 后读取结果），再写同目录唯一临时文件、同步后原子替换目标并保留既有权限，Unix 跟随已有符号链接后替换真实目标；正常/失败路径清理临时文件。同步错误尝试回滚目标并删除意图；回滚失败保留意图，下次按目标内容完成快照或报告外部冲突。旧 v1/v2 快照格式未改变，原有迁移与兼容测试继续通过。
- 新增 8 项测试：测试专用线程局部阶段崩溃点注入 apply 的 `target_written`/`stage_saved`/`snapshot_saved` 并验证恢复后 Applied 且可 restore；`intent_saved` 崩溃保留上次 Applied 与旧目标；restore 在目标写入后/快照清理后恢复原文并删快照；clear 无包源恢复原文并删快照；clear 保留包源时恢复仅包源快照、applied hash/代理/源字段与原基线自洽且可再次全量恢复；外部修改冲突时目标、快照与意图字节均保持不变且后续写入被阻断；损坏意图原样保留并阻断 apply；原子替换保留 Unix 目标权限且无临时文件残留。全部测试只用临时路径，不读写真实用户工具配置或快照。
- 分支提交 `4794635f944789ee0ef8428a1d0281739cf4c727` 的 run [`51811730497`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51811730497) 全绿：Windows `ds-core` **241 passed**（新增 8 项；其他目标 0），Ubuntu portable core **242 passed**（新增 8 项）；release/PE GUI 子系统/图标/版本校验与上传成功。`formatted-source`（`17858432697`）全部 26 个 Rust 文件与本地一致，`cargo-lock`（`17859280871`）与仓库一致。期间 run `51811198804` 的 Ubuntu Clippy 因测试线程局部初始化可 const 失败，修复后通过；runner rustfmt 差异已回写。
- 边界：意图与目标原子替换覆盖协作实例锁下的普通崩溃窗口，但不保证断电/硬件损坏下绝对持久性，也不防止其他工具并发写同一配置；目标文件沿用既有权限，不修改其 ACL。测试只注入进程内阶段错误并用临时目录，未在真实进程强杀/断电、真实 Git/npm/pip 或 GPUI 启动弹窗上实机验证；Windows ACL 拒绝、只读目录、磁盘满与恢复失败后的手工处理仍由用户实机确认。

## 18. 2026-12-26 v0.7.1 Windows x64 正式发布

- 发布版本：`v0.7.1`，Windows x64 未签名单文件 exe，正式 Release（非草稿、非预发布），tag `v0.7.1` 指向合并后的 `main` 构建提交 `e29f6cdf40ca8f6cc5a4964e43825df86f5c27b2`；旧 `v0.7.0` 标签与 Release 保留不变。发布内容累积 `v0.7.0` 之后合并的 57 个提交：系统代理归属与 Windows/GNOME 原值恢复、Unix 命令有界执行、状态读取失败可见与未知值失败关闭、证书叶缓存 TTL/LRU、Windows `certutil` 有界等待与 Root 列表成员核验/显式移除、CA reset 回滚、配置原子保存与保存失败回滚、完整配置备份显式恢复、规则包显式应用/替换、规则审计预算与误报修复、全进程连接/速率/流式并发与传输总预算/各 I/O 期限、framing 错误脱敏、W05 自启/退出恢复失败关闭、W07 首阶段、W08 日志轮转与健康告警、W10 工具链崩溃事务；同时保留 `v0.7.0` 的 DNS 优选、流式请求体、WebSocket 空闲超时、PAC/规则包、macOS/Linux GNOME 命令后端等能力。仍不包含每目标并发配额、CONNECT/默认 WebSocket 总寿命、统一剩余总预算、完整 macOS 原值、托盘/签名/自动更新等后续项。
- 版本升级：`Cargo.toml` 工作区版本 `0.7.0 → 0.7.1`（提交 `32919a083b5a88aeef175a3d3c13993f32927e3d`）；版本升级 run `51814218429` 全绿，下载其 `cargo-lock`（Artifact ID `17858914780`）回写，仅 `ds-core`/`ds-gpui` 包版本变化，`formatted-source`（`17859780946`）26 个 Rust 文件一致；锁文件提交 `136b2c5f6db3ed3f576ac6d6a15baf242f2498a3`。发布 PR [#75](https://github.com/SilkKirk/dev-sidecar-gpui/pull/75) 加入 `v0.7.1` 版本引用/说明，run `51815219003` Windows + Ubuntu 全绿后 squash 合并为 `e29f6cdf40ca8f6cc5a4964e43825df86f5c27b2`。
- 最终构建验证：合并后 `main` run [`51815775664`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51815775664) 全绿：Windows fmt/clippy/test（`ds-core` **241 passed / 0 failed**，其他目标 0）、Ubuntu portable core **242 passed / 0 failed**、release 构建、PE GUI 子系统（无控制台窗口）、图标/版本资源校验与上传成功。`formatted-source`（`17859814958`）26 个 Rust 文件与仓库一致，`cargo-lock`（`17860552144`）与仓库一致。
- Release 记录：Release ID `497519942`，[v0.7.1](https://github.com/SilkKirk/dev-sidecar-gpui/releases/tag/v0.7.1)，附件 `dev-sidecar-gpui-windows-x64.exe`（asset ID `941654240`，`state=uploaded`，API digest `sha256:e8bdf4b4192d8f84a4160f29dfb231767fd13070d03fb2edbdca1a2b1db18c6f`）。附件来自 run `51815775664` 的 `dev-sidecar-gpui-windows-x64` 产物（Artifact ID `17859374753`，Actions 归档 **7,594,096 字节**，SHA-256 `DF87A157114929274E8911F35BAD9F21F0FF6A9D6A8004644A0B3342565D1D34`），解压后原样上传并重命名为 `dev-sidecar-gpui-windows-x64.exe`：**19,383,808 字节**，SHA-256 **`E8BDF4B4192D8F84A4160F29DFB231767FD13070D03FB2EDBDCA1A2B1DB18C6F`**；本地静态检查 PE 魔数 `4D5A`、`FileVersion/ProductVersion=0.7.1`、`FileDescription/ProductName=DevSidecar GPUI`、`OriginalFilename=dev-sidecar-gpui.exe`，与 GitHub Release API 返回的大小、state、digest 及 tag 目标提交一致。
- 发布边界：未在本机运行 exe、安装证书或修改系统设置；真实系统代理/工具链恢复、真实 Git/npm/pip、真实磁盘满/ACL 拒绝、GUI 交互、公网代理/TLS MITM 长连接及 macOS/Linux 后端仍由下载者实机验证。未签名 exe 可能触发 SmartScreen；日志无跨进程锁、工具链事务不保证断电/硬件损坏绝对持久性、每目标配额/隧道总寿命等后续项未包含在本版本。

## 19. 2026-12-26 W11 首增量：POSIX shell 包源临时片段（v0.7.1 后，未发布）

- PR [#76](https://github.com/SilkKirk/dev-sidecar-gpui/pull/76) 为 `ShellFlavor` 新增 `Posix`（标签 `POSIX`），`package_source_environment_snippet` 对 npm/pip 输出 `export NPM_CONFIG_REGISTRY='...'` / `export PIP_INDEX_URL='...'`；新增 `posix_single_quoted` 对值中 `'` 按 `'\''` 转义。公开入口继续复用 HTTPS、无内嵌凭据、无查询串/片段、2048 字节上限与 `[A-Za-z0-9:/._~+-]` ASCII 白名单（白名单本身拒绝引号，转义为纵深防御），仅输出包源变量，不包含代理变量。
- 工具卡片片段循环加入 POSIX，复制按钮稳定 id `toolchain-env-posix-<tool>`，只写剪贴板并提示仅当前 shell 生效；不执行 shell、不写脚本/文件/用户或系统环境变量/注册表，持久环境变量自动化继续按 RFC 5.4 冻结。README、AGENTS、CONFIGURATION、SECURITY 已同步 POSIX 形式与边界。
- 新增测试覆盖 npm/pip POSIX 精确输出、`POSIX` 标签、危险 URL 拒绝，以及单引号值转义与 `$`/反引号/`$()` 在单引号内不展开的单元测试；原有 PowerShell/cmd 精确输出和拒绝测试保持通过。测试只调用纯格式化函数，不运行真实 shell、不写真实环境。
- 分支提交 `093e6758f69f18404bc968ed952f24632517ca18` 的 run [`51817627107`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51817627107) 全绿：Windows `ds-core` **242 passed**（新增 1 项；其他目标 0），Ubuntu portable core **243 passed**（新增 1 项）；release/PE/图标/版本资源校验与上传成功。`formatted-source`（`17860134398`）26 个 Rust 文件与本地一致，`cargo-lock`（`17860174724`）与仓库一致。
- 边界：仅生成并复制文本；未在本机运行真实 sh/bash/zsh 或验证 GPUI 按钮/剪贴板，真实 POSIX shell 行为由用户实机确认；本增量未实现 Yarn Classic/Berry、更多预设或 Git no-proxy，也不写入持久环境变量。该增量在 `v0.7.1` 正式发布之后合并，包含于后续版本而非 `v0.7.1` 附件。

## 20. 2026-12-26 W12：规则包限额与配置对齐（v0.7.1 后，未发布）

- PR [#77](https://github.com/SilkKirk/dev-sidecar-gpui/pull/77) 将 `RULE_BUNDLE_MAX_RULES` 从 256 调整为引用 `crate::config::MAX_CONFIG_RULES`（1024），`RULE_BUNDLE_MAX_BYTES` 从 512 KiB 校准为 4 MiB，与完整配置备份上限一致；`dev-sidecar-gpui.rules` v1 严格 JSON 字段、导出格式、同 ID 替换、新 ID 默认停用、替换模式移除包外规则等既有语义不变。`export_rule_bundle` 在序列化后检查字节上限，超过 4 MiB 时拒绝导出，避免产生无法被 `parse_rule_bundle`/`preview_rule_bundle` 回读的文本。
- 新增 3 项测试并扩展现有 apply 边界测试：1024 条含描述/启用状态差异的规则导出、严格解析回读、全部 ID 预览为相同且 Merge 后保持 1024 条；1025 条在导出与导入两端均以“最多允许 1024”拒绝；单条超大描述导致序列化超过 4 MiB 时导出拒绝；合法 JSON 加尾随空白到精确 4 MiB 可解析、再加 1 字节拒绝；超限合并失败后 current/incoming 未改变，1024 条配置更新同 ID 仍保持 1024 条。既有空/重复 ID、同语义别名、未知字段、v1 版本和编译校验保持通过。
- 工具卡片规则包说明、README、AGENTS、CONFIGURATION、SECURITY 已同步为 1024 条 / 4 MiB，并明确导出序列化超限拒绝。未改动规则匹配、审计、远程信任或配置规则数量上限。
- 分支提交 `a2dc3ebbbd7b33afe1aac83739f14140267dec64` 的 run [`51820455196`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51820455196) 全绿：Windows `ds-core` **245 passed**（新增 3 项；其他目标 0），Ubuntu portable core **246 passed**（新增 3 项）；release/PE/图标/版本资源校验与上传成功。`formatted-source`（`17860859810`）26 个 Rust 文件与本地一致，`cargo-lock`（`17862615389`）与仓库一致。开发期间首轮 run `51820064701` 的格式化产物仅 `rule_bundle.rs` 有一处排版差异，已回写为提交 `0af3460`/远端 `a2dc3eb` 后全绿。
- 边界：4 MiB 是规则包文本上限而非配置字段上限；一个合法的 1024 条配置若因超大描述/头值序列化后超过 4 MiB，导出会被明确拒绝，不承诺任意合法配置均可装入规则包。真实大包剪贴板复制/粘贴与 GPUI 提示需用户实机验证；本增量在 `v0.7.1` 正式发布之后合并，不包含在 `v0.7.1` 附件中。

## 21. 2026-12-26 默认数据目录隔离为 `.dev-sidecar-gpui`（v0.7.1 后，未发布）

- PR [#79](https://github.com/SilkKirk/dev-sidecar-gpui/pull/79) 将 `config.rs` 的 `APP_DIR_NAME` 从 `.dev-sidecar` 改为 `.dev-sidecar-gpui`，使 DevSidecar GPUI 的默认配置、CA、日志、工具链快照与系统代理归属目录独立于上游 Electron 版 `~/.dev-sidecar`，避免两个应用共用目录时互相覆盖。默认数据目录为 `%USERPROFILE%\.dev-sidecar-gpui`（Unix 为 `$HOME/.dev-sidecar-gpui`）。
- 环境解析抽为纯函数 `home_from(custom, user_profile, home)`：`DEVSIDECAR_HOME` 仍最优先且整体覆盖数据目录；否则使用 `USERPROFILE` 或 `HOME` 加 `APP_DIR_NAME`；均缺失时回退 `./.dev-sidecar-gpui`。新增 `default_home_is_app_specific_and_can_be_overridden` 单测覆盖应用目录常量、USERPROFILE、HOME、自定义覆盖及最末回退，不读写真实用户目录。
- 应用不会自动迁移、读取、写入或删除旧 `.dev-sidecar` 目录；已有用户需要沿用旧配置时可手动复制 `config.json5` 与 `ca/`，或设置 `DEVSIDECAR_HOME` 指向旧目录。旧目录中的证书不会自动被新目录信任，需按证书中心说明重新安装或显式使用旧目录。设置页“关于与迁移”、README、AGENTS、CONFIGURATION、SECURITY、MIGRATION 与剩余方案文案同步为独立目录及发布边界。
- 分支提交 `851556a824a0c3a8b957ab9ff4f9d8486bc22bfb` 的 run [`51823159771`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51823159771) 全绿：Windows `ds-core` **246 passed**（新增 1 项；其他目标 0），Ubuntu portable core **247 passed**（新增 1 项）；release/PE GUI 子系统/图标/版本校验与上传成功。`formatted-source`（`17863192933`）26 个 Rust 文件与本地一致，`cargo-lock`（`17863193524`）与仓库一致。
- 边界：该变更是行为/目录默认值变更，但 `Cargo.toml` 工作区版本仍为 `0.7.1` 且未重打或修改 `v0.7.1` tag/Release；现有 `v0.7.1` 附件仍使用旧 `.dev-sidecar`，包含独立目录的构建有待后续版本发布。未在本机运行 exe/GUI 或执行真实旧目录迁移；界面路径显示、旧配置复制、证书重新安装与 `DEVSIDECAR_HOME` 覆盖由用户实机确认。

## 22. 2026-12-26 W06 剩余：certutil 辅助命令有界执行与截断可见（v0.7.1 后，未发布）

- PR [#81](https://github.com/SilkKirk/dev-sidecar-gpui/pull/81) 新增 `ds-core::certutil`：`CertutilRunner` 可注入执行器与 `SystemCertutilRunner` 真实实现。真实执行器以参数数组启动 `certutil`，stdin 置空、stdout/stderr 独立线程持续排空并各保留最多 4 MiB（超限标记 stdout 截断）；20 ms 轮询 `try_wait`，addstore/delstore 变更命令最多 300 秒、`-hashfile` 与 `-user -store Root` 查询最多 15 秒，超时 `kill`/`wait` 直接子进程并报“已终止”，不承诺清理继承管道的后代。非零退出包含退出码与有界错误文本。
- 编排统一：`install_certutil_root` 执行 addstore 成功后以 `certutil_sha1` + `certutil_root_contains` 核对当前用户 Root 列表成员；`prepare_certutil_removal` 只读返回 `(sha1, present)`；`remove_certutil_root` 先复核当前文件指纹与待确认值一致且 store 确有该指纹，不存在则直接返回成功且不执行删除，存在才以精确参数 `-user -delstore Root <SHA1>` 删除并在退出后重新列出 store 核验。Root 列表输出被截断时必须报“无法确认指纹”，不得当作未安装/不存在。
- `ds-gpui` 移除本地无界 `.output()` 的 `certutil_sha1`/`certutil_root_contains`/`verify_certutil_install`/`remove_certutil_root` 与手工安装轮询，安装、移除预览、移除确认全部调用 `ds_core::certutil`；原有运行标志与两步确认/待确认状态不变，一次流程只产生一个结果。AGENTS 与 SECURITY 同步有界执行、截断语义和实机边界。
- 测试：fake runner 覆盖安装精确参数（addstore 300s、hashfile/store 15s）、命中与未命中、非零退出、hash 解析失败、Root 列表截断报无法确认、超时；移除覆盖指纹变化拒绝且不删除、不在 store 时直接成功且仅两次查询、存在时精确 delstore 后再 list、仍存在返回 false、删除失败/超时不再复查。真实有界执行器在 Windows `cmd` 与 Unix `sh` 上分别测试非零退出/双流捕获/超时返回；另有 4 MiB 输出截断且持续排空的纯测试。
- 分支提交 `67e52a31f41c185ac6153022402d229a8a024b32` 的 run [`51901533128`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51901533128) 全绿：Windows `ds-core` **259 passed**（新增 5 项；其他目标 0），Ubuntu portable core **260 passed**（新增 5 项）；release/PE/图标/版本资源校验与上传成功。`formatted-source`（`17893299598`）27 个 Rust 文件与本地一致，`cargo-lock`（`17894021261`）与仓库一致。首轮 run `51901199697` 的 rustfmt 差异已回写为提交 `dfc294e`/远端 `67e52a3` 后全绿。
- 边界：真实 Windows `certutil -addstore`/`-delstore`/当前用户 Root 列表、系统确认窗口和 GPUI 重复点击由用户实机验证，CI 不执行真实证书写入；测试中的 `cmd`/`sh` 仅验证有界子进程行为。Root 列表超过 4 MiB 会报无法确认而非自动扩大输出；不包含非 Windows 自动信任安装、链构建/浏览器实际信任验证，也不承诺超时后清理所有继承管道的后代进程。

## 23. 2026-12-26 W07 每目标并发配额（v0.7.1 后，未发布）

- PR [#82](https://github.com/SilkKirk/dev-sidecar-gpui/pull/82) 新增 `server.max_concurrent_per_target`：默认 `32`，允许 `1..=512`，旧配置缺字段取默认值；`Config::validate` 拒绝 0/513，内置 `default-config.json` 同步，新增默认值、旧配置兼容与边界测试。
- 新增 `TargetQuotaKey` 与 `TargetConcurrencyLimit`/`TargetPermit`：键为 `(协议, 规范化上游主机, 上游端口, 有效 SNI)`；HTTP/HTTPS/WS/WSS 使用实际协议，HTTPS/WSS 的有效 SNI 取 `rewrite_host.sni` 或上游主机并归一化，HTTP/WS 忽略 SNI；不透明 CONNECT 使用 `connect` 协议键。`try_acquire` 非排队计数，超限返回 None；许可 Drop 递减计数，归零移除 key，poisoned lock 恢复内部值。
- HTTP/WebSocket 交换在规则动作之后、读取/流式转发请求体、取得流式/缓冲许可、连接上游与写成功响应头之前取得许可，持有到该次交换或 WebSocket 隧道结束/失败；本地 Redirect/Block/Mock 在取得许可前已返回，不计配额；MITM 外层 CONNECT 不单独计数，内层每个请求按实际改写后的上游目标计数；池中空闲上游 socket 不计，只计在途交换/隧道。不透明 CONNECT 在连接上游与写 200 前取得 `connect` 键许可，持有到 `copy_bidirectional` 隧道结束/失败。超限返回 `503 Service Unavailable` 并记录单条 Failed（HTTP 为“目标并发限制”，CONNECT 为“CONNECT 目标并发限制”），不读取/转发请求体、不触达上游、不排队不重试。该配额不是不透明 CONNECT、WebSocket 或下载的总寿命限制。
- 新增 5 项测试：配额键归一化及协议/主机/端口/SNI 区分纯测试；`TargetConcurrencyLimit` 上限、不同 key 独立、Drop 恢复与全部释放后 map 清空；回环 HTTP 在首请求占满 `1` 时同目标第二请求 503 且 origin 只收到首请求，另一目标同时仍 200，释放首响应后第三请求恢复 200 并核对 origin 路径与 total/forwarded/failed；回环 CONNECT 首隧道 200 并收发数据，同目标第二 CONNECT 503，关闭首隧道后重试恢复 200 并再次收发数据，核对两条成功隧道与全部拒绝记录。
- 分支提交 `fac07c2426d8eb037ab1072c890c97a37322fc40` 的 run [`51904149592`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51904149592) 全绿：Windows `ds-core` **264 passed**（新增 5 项；其他目标 0），Ubuntu portable core **265 passed**（新增 5 项）；release/PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（`17894573687`）27 个 Rust 文件与本地一致，`cargo-lock`（`17895077000`）与仓库一致。首轮 run `51903879028` 的 Ubuntu 编译因测试统计变量 `usize` 与 `StatsSnapshot` 的 `u64` 类型不匹配失败；修复为 `u64` 并回写该轮 `formatted-source` 的 rustfmt 排版为本地提交 `dab5c86`/远端分支提交 `fac07c24` 后全绿。
- AGENTS、CONFIGURATION、SECURITY、README 已同步字段默认/范围、键组成、许可生命周期、超限 503/Failed、本地动作不占额度、MITM 内层计数、空闲池不计及不构成隧道总寿命的边界；FUP-21 行与剩余方案状态同步。边界：自动化只用回环 socket，不验证真实公网/TLS MITM 长连接、GUI 或系统代理；本增量当时未包含可选隧道空闲/总寿命（由第 24 节补齐），统一剩余总预算、响应解压与 HTTP/2/3 仍待后续；本增量在 `v0.7.1` 正式发布之后合并，不包含在 `v0.7.1` 附件中。

## 24. 2026-12-26 W07 隧道可选空闲与总寿命上限（v0.7.1 后，未发布）

- PR [#83](https://github.com/SilkKirk/dev-sidecar-gpui/pull/83) 新增 `server.opaque_connect_idle_timeout_secs`：默认 `0` 关闭，合法 `0` 或 `1..=3600` 秒，仅作用于不透明 CONNECT（含 `wss://` 透传），按双向共享的原始字节活动重置空闲期限。新增 `server.tunnel_total_timeout_secs`：默认 `0` 关闭，合法 `0` 或 `1..=86400` 秒，作用于不透明 CONNECT 与确认的 WebSocket `101`（转发路径及 MITM 内层），从写回 `200`/`101` 后进入中继时一次性计时，任何活动都不延长。旧配置缺字段兼容为 `0`，代理启动读取、修改需重启，不新增 UI 控件。
- `proxy.rs` 将空闲中继泛化为 `copy_bidirectional_with_tunnel_limits`：支持可选共享空闲期限与一次性总寿命期限；默认两限制均未开启时继续走既有 `tokio::io::copy_bidirectional`，保持无限长透传语义。空闲任一方向读取/写入原始字节都会通知重置；总寿命独立固定，活动持续也会到期；两者同时开启时先到期者生效。到期或单向 I/O 错误立即取消并丢弃双向中继，正常 EOF/半关闭仍按原语义完成；不解析 WebSocket 帧、不合成 Close 帧、不发送额外载荷、不自动重连/重试。
- 统计与路由：不透明 CONNECT 到期记单条 `Failed`/status `200`，错误信息含 `CONNECT 空闲超时` 或 `CONNECT 隧道总寿命超时`；WebSocket 到期记 `Failed`/status `101`，错误信息含 `WebSocket 空闲超时` 或 `WebSocket 隧道总寿命超时`；正常完成仍为 `Forwarded`。本地空闲/总寿命期限不是 DNS 路由失败：不透明 CONNECT 因本地期限关闭时不调用路由淘汰/回退，真实 I/O 错误仍按原路径处理；到期随任务释放每目标配额与全局连接 permit。
- 新增 6 项测试：2 项配置默认/旧配置兼容/合法边界/非法值；1 项内存双工中继证明长空闲期限下持续活动仍由短总寿命取消；3 项回环分别覆盖 CONNECT 空闲活动重置/静默关闭、CONNECT 总寿命活动关闭且已应用 DNS 路由不被误淘汰、WebSocket 总寿命活动关闭并记 `Failed`/101/稳定错误。既有 WebSocket 空闲测试与默认关闭路径保持通过。
- 分支提交 `26a0dcc33df7fb1a058a5257a98ef4d47c46a35a` 的 run [`51907313771`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51907313771) 全绿：Windows `ds-core` **270 passed**（新增 6 项；其他目标 0），Ubuntu portable core **271 passed**（新增 6 项）；release/PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（`17896261753`）27 个 Rust 文件与本地一致，`cargo-lock`（`17896257307`）与仓库一致。首轮 run `51907017441` 的 Ubuntu 已 271 passed，runner rustfmt 差异回写为本地提交 `53f0246`/远端 `26a0dcc3` 后全绿。
- AGENTS、CONFIGURATION、SECURITY、README、FUP-21 行与剩余方案状态同步字段范围、计时起点、取消/统计语义、默认无限长影响、MITM/普通响应边界及剩余统一预算限制。边界：自动化只用回环 socket/内存双工，不验证真实公网/TLS MITM 长连接、浏览器或 GUI；两字段默认 `0` 保持无限长，显式开启后的长连接行为需用户实机确认；不作用于 MITM 外层 CONNECT、普通 HTTP 响应或 `transfer_total_timeout_ms` 的转发响应体/流式上传预算；统一剩余总预算、响应解压与 HTTP/2/3 仍待后续；本增量在 `v0.7.1` 正式发布之后合并，不包含在 `v0.7.1` 附件中。

## 25. 2026-12-26 W06 剩余：CA 根证书对提交崩溃恢复（v0.7.1 后，未发布）

- PR [#84](https://github.com/SilkKirk/dev-sidecar-gpui/pull/84) 为本机 CA 的 `ca/root-ca.crt` 与 `ca/root-ca.key` 两文件提交新增私有严格 JSON 提交意图 `ca/root-ca-pair.intent.json`（`version=1`、`deny_unknown_fields`、读取上限 256 KiB）：记录上一证书/私钥的 SHA-256 或缺失状态、待提交的新证书与私钥 PEM；在替换任一目标前经共享私有原子写入器保存（Unix 从创建起 0600，Windows 受保护 DACL；含新私钥副本，提交/回滚/恢复完成后删除）。
- `CertificateAuthority::ensure` 与 `reset` 先读取并恢复未完成意图：新证书对先经 `from_pem` 自校验；现有目标等于待提交值或仍保持意图记录的上一 SHA-256/缺失状态时，经私有原子写入补齐新私钥/证书后删除意图；任一目标被外部改为既非上一状态也非新值，或意图损坏/未知版本/超限/不是普通文件时返回错误并原样保留目标与意图证据，不猜测、不覆盖、不自动删除。`reset` 先恢复上次未完成提交再生成新根；常规提交错误先恢复旧证书与旧私钥，只有两者恢复成功才清理意图，否则保留意图并报告组合错误。
- 新增 5 项临时目录测试：reset 在意图保存/私钥写入/证书写入/意图删除四阶段被注入 panic 中断后由下次 `ensure` 前向完成并校验精确候选 PEM/可加载证书对；首次生成在私钥写入后中断仍恢复有效根；同步写入错误在三个提交阶段回滚旧证书对并清意图；外部修改证书目标时拒绝覆盖且保留证书、私钥与意图字节，恢复原证书后可继续完成；损坏与超过 256 KiB 的意图被拒绝且目标与意图字节不变。原预检失败用例更名并确认不留下意图、不触碰旧私钥。
- 分支提交 `8fffa7d23022e0a5a6264a9bf297d5ada66c7203` 的 run [`51911851778`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51911851778) 全绿：Windows `ds-core` **275 passed**（新增 5 项；其他目标 0），Ubuntu portable core **276 passed**（新增 5 项）；release/PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（`17898121482`）27 个 Rust 文件与本地一致，`cargo-lock`（`17898430777`）与仓库一致。首轮 run `51911612524` 的 Ubuntu 276 passed 后生成格式化产物，runner rustfmt 差异回写为本地提交 `c1925af`/远端 `8fffa7d2` 后全绿。
- AGENTS、CONFIGURATION、SECURITY、README 同步意图路径/格式/上限/权限、前向恢复与冲突保留语义及边界。边界：自动化只用临时目录与进程内 panic/错误注入，未验证真实断电、磁盘硬件损坏、其他进程并发 CA 操作或系统证书 store 原子性；不提供跨进程 CA 锁，UI 仍需阻止并发安装/重置且只在代理停止时重置；Windows ACL 拒绝与 GPUI 提示需用户实机确认；本增量在 `v0.7.1` 正式发布之后合并，不包含在 `v0.7.1` 附件中。

## 26. 2026-12-26 W04 增量：系统代理完整受管字段归属比对（v0.7.1 后，未发布）

- PR [#85](https://github.com/SilkKirk/dev-sidecar-gpui/pull/85) 为 `SystemProxyStatus` 新增 `observed: Option<ObservedSystemProxy>`：Windows 变体保留 `ProxyEnable` 原始数值、`ProxyServer` 原始字符串与 `ProxyOverride`（含缺失/空值）；GNOME 在 `mode=manual` 时读取并校验全部六字段、返回 `ObservedSystemProxy::Gnome`，非 manual/macOS 返回 `None`。`status()` 读取/类型/解析失败仍返回错误，不回落为禁用。
- `ownership.json` 升级 v3（仍接受 v1/v2），新增可选 `applied` 预期受管字段：Windows 预期 `ProxyEnable=1`、`ProxyServer=endpoint`、非空 bypass 分号列表或缺失；GNOME 预期 `mode=manual`、HTTP/HTTPS 同 endpoint、非空 bypass 替换 ignore-hosts 或保留原 ignore-hosts。`ownership_matches` 先要求 `supported/enabled/server == endpoint`，当记录 `applied` 与实时 `observed` 同时存在时再要求完全相等，否则不匹配并拒绝恢复覆盖、保留记录；v1/v2 无 `applied` 或 macOS/其他无观察情形回退端点匹配。旧版本带 `applied`、未知版本、观察快照越界/控制字符等仍报错并保留文件；归属记录继续用共享私有原子写入器。
- 共享 `proxy_host_port`/`validate_bypass` 移至公共模块；Windows、GNOME、macOS 统一地址校验与 bypass 规范化（最多 128 项、每项 1024 字节、去首尾空白、丢弃空项、拒绝控制字符），Windows 空 bypass 删除 `ProxyOverride`、GNOME 空 bypass 保留 `ignore-hosts`。
- 新增 4 项测试：Windows `ProxyEnable`/`ProxyOverride` 与 GNOME `https_port`/`ignore_hosts` 变化破坏归属，无观察状态与旧 v2 保持端点回退，v3 序列化含 `applied`；预期字段覆盖 Windows/GNOME bypass 规范化、空 bypass 保留 GNOME 原绕过与畸形地址拒绝；控制字符/超长观察快照在持久化前拒绝；禁用流程在 GNOME HTTPS 或 bypass 被外部修改时拒绝覆盖并保留记录，字段恢复匹配后正常恢复原六字段并清除记录。GNOME fake status 输入更新为六字段并校验观察结果；原读取失败/启用恢复顺序/legacy/部分失败测试保持通过。
- 分支提交 `475081a2fa476572d56980b09efa736e5b982a11` 的 run [`51921130146`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51921130146) 全绿：Windows `ds-core` **279 passed**（新增 4 项；其他目标 0），Ubuntu portable core **280 passed**（新增 4 项）；release/PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（`17901269304`）27 个 Rust 文件与本地一致，`cargo-lock`（`17901936450`）与仓库一致。首轮 run `51920844318` 的 Ubuntu 280 passed 后回写 runner rustfmt 为本地提交 `cc89ba9`/远端 `475081a2` 后全绿。
- AGENTS、CONFIGURATION、SECURITY、README、FUP-11 行与方案状态同步 v3 字段/权限/兼容与拒绝语义。边界：自动化只用纯状态函数、fake 后端与临时目录，未调用真实 Windows 注册表、GNOME gsettings 或 macOS networksetup，也未修改系统代理；Windows/GNOME 实机读写与 ACL/UI 提示仍需验证。macOS 原值快照/恢复、GNOME 非 manual 完整观察、持久补偿进度、逐项回滚保证及 GPUI 异步/取消仍未实现；v1/v2 与 macOS 仅端点回退，不检测未观察字段；本增量在 `v0.7.1` 正式发布之后合并，不包含在 `v0.7.1` 附件中。

## 27. 2026-12-26 W08 剩余：流量日志跨进程写锁（v0.7.1 后，未发布）

- PR [#86](https://github.com/SilkKirk/dev-sidecar-gpui/pull/86) 新增 `state_file::open_private_lock`：通过 read/write/create 打开应用私有锁文件（Unix 从创建起 0600、既有文件收紧 0600；Windows 打开后设置受保护 DACL），返回句柄仅用于 OS 锁。
- `stats.rs` 在 `append_bounded_line` 的进程内互斥量下，于 `create_dir_all` 后获取 `traffic.jsonl.lock`（日志同路径追加 `.lock`）的独占标准库文件锁，覆盖归档清理、大小检查、轮转、完整 JSON 行追加/flush，函数返回/drop 释放。等待最多 500 ms（5 ms 重试）；`WouldBlock` 超时或其他 OS 锁错误只让本次日志行失败，不阻塞代理主路径，由现有 `log_write_failures`/`last_log_error` 健康状态暴露并在后续成功后清除最近错误；内存统计仍更新。锁文件不删除，归档清理仅处理数字后缀而忽略 `.lock`。
- 每个 `Stats` 实例的 `seq` 仍独立，跨实例不保证全局唯一/单调；锁只保证协作实例的清理/轮转/完整行不交叉与有界归档。外部工具绕过锁、手工删除/替换锁文件、真实磁盘满/只读挂载或部分写不在保证内。
- 新增 3 项测试并调整零归档文件计数：人为持锁 500 ms 超时后健康失败可见、未加锁不写行、释放后下一次成功并清最近错误；两个独立 `Stats` 句柄共 4 线程、每轮 barrier 对齐并高频轮转，每个保留行均完整可解析、两实例均有保留记录、健康无失败、归档数量有界；Unix 锁文件为私有 0600 且轮转后仍保留锁文件与归档。零归档只留下活动日志和锁文件。
- 分支提交 `b13ba228b66f0275682b0a8ff2a22023d7c58a86` 的 run [`51924118289`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51924118289) 全绿：Windows `ds-core` **281 passed**（新增 2 项，Unix 专属 1 项不编译；其他目标 0），Ubuntu portable core **283 passed**（新增 3 项）；release/PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（`17903011386`）27 个 Rust 文件与本地一致，`cargo-lock`（`17902377971`）与仓库一致，无需格式化回写提交。
- AGENTS、CONFIGURATION、SECURITY、README、方案状态同步锁文件路径/权限、有界等待、健康失败、独立 seq、协作实例与外部绕过边界。边界：测试只使用临时目录与独立句柄，未在目标机长时间运行两个真实进程；真实磁盘满/只读挂载、Windows ACL 拒绝及 GUI 告警仍由用户实机确认。本增量在 `v0.7.1` 正式发布之后合并，不包含在 `v0.7.1` 附件中。

## 28. 2026-12-26 W06 剩余：CA 操作跨进程锁（v0.7.1 后，未发布）

- PR [#87](https://github.com/SilkKirk/dev-sidecar-gpui/pull/87) 为本地 CA 的公共 `ensure`/`reset` 增加私有 `ca/.operations.lock` 操作锁（经共享 `state_file::open_private_lock`，Unix 从创建起 0600/Windows 受保护 DACL，不删除）。锁用标准库 `File::try_lock`（Unix flock / Windows LockFileEx），最多等待 5 秒、10 ms 重试；超时或 OS 锁错误在修改任何 CA 文件前返回错误。
- 锁在读取/恢复提交意图、读取常规根证书对或继续生成前获取，覆盖意图恢复/根证书读取/生成/提交全过程；持锁句柄随公共函数返回或 panic unwinding drop，进程退出/崩溃由 OS 释放。`ensure`/`reset` 统一走持锁路径，私有 `generate` 只由持锁公共路径调用；不防外部工具绕过锁、手工删除/替换锁或 CA 文件及硬件损坏。
- 新增 2 项测试并扩展既有 Unix 权限测试：双线程 barrier 并发 `ensure` 空目录两实例均成功、返回同一根指纹且最终可加载同一根；人为持有操作锁句柄后，`ensure_with_lock_wait`/`reset_with_lock_wait` 在短有界等待内返回“等待另一实例释放根证书操作锁超时”，证书/私钥字节与旧根不变且不产生提交意图，释放后 `ensure` 读取旧根并保留锁文件；Unix 断言 `.operations.lock` 0600。既有 CA 提交崩溃/冲突/权限测试保持通过。
- 分支提交 `bcaa0e6323f0bf6abfc8fd87ee5dd21803d6c981` 的 run [`51926340189`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51926340189) 全绿：Windows `ds-core` **283 passed**（新增 2 项；其他目标 0），Ubuntu portable core **285 passed**（新增 2 项）；release/PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（`17903995419`）27 个 Rust 文件与本地一致，`cargo-lock`（`17902814203`）与仓库一致，无需回写。首轮 run `51926219232` 的 Ubuntu Clippy 报 `operation_lock_path` 仅测试使用而 dead_code（`-D warnings`），改为生产 `acquire_ca_operation_lock` 复用该路径 helper（本地提交 `ff45991`/远端 `bcaa0e63`）后全绿。
- AGENTS、CONFIGURATION、SECURITY、README、方案状态同步锁文件路径/权限、有界等待、覆盖生命周期、释放条件与外部绕过边界。边界：测试仅用临时目录与进程内双线程/独立锁句柄，未做真实多进程长跑、断电/硬件损坏、Windows ACL 拒绝或 GUI 并发提示实机验证；本增量在 `v0.7.1` 正式发布之后合并，不包含在 `v0.7.1` 附件中。

## 29. 2026-12-26 W04 增量：macOS 逐服务原值快照与恢复（v0.7.1 后，未发布）

- PR [#88](https://github.com/SilkKirk/dev-sidecar-gpui/pull/88) 为 macOS `networksetup` 后端新增 `MacOsOriginalProxy`、`MacOsServiceProxy` 与 `MacOsProxyEndpoint`：按 `-listallnetworkservices` 中未标 `*` 的启用服务保存 HTTP/HTTPS 启用状态、有效端点与 `bypass_domains`，禁用服务忽略且不触碰；`ObservedSystemProxy` 新增 `Macos`，`OriginalSystemProxy` 新增可选 `macos` 原值快照，`ownership.json` v3 同时保存预期 `applied`。只含多个平台原值字段的混合快照在持久化前拒绝。
- `status()` 读取全部启用服务的 `-getwebproxy`、`-getsecurewebproxy` 与 `-getproxybypassdomains`：校验 Enabled/Server/Port 与绕过输出，已启用但 port 0/缺失、认证代理或读取失败均报错而不回落“未开启”。`enable_owned` 前保存逐服务原值及预期 `applied`（两端点同 endpoint，非空 bypass 替换各服务 bypass，空则保留）；`ownership_matches` 要求服务、端点、启用状态与 bypass 完整一致，外部修改任一服务或字段时拒绝恢复并保留记录。旧 v1/v2 与无 `macos` 观察的旧记录保持端点回退。
- `restore_original` 对空绕过列表使用 `-setproxybypassdomains <service> Empty` 清除，逐服务恢复 HTTP/HTTPS 有效端点/启用状态；网络服务集合发生变化或原代理启用认证时在修改前拒绝，避免盲目覆盖。CI 仅用 fake runner，不调用真实 `networksetup`。
- 新增 4 项测试：完整 macOS 状态/捕获解析（跳过 `*` 禁用服务、解析空绕过提示与转义）、逐服务恢复参数顺序与空 bypass 清除、服务列表变化拒绝及快照非法字段拒绝、ownership macOS 原值往返/预期 `applied`/外部修改与单平台约束；原 Windows/GNOME/legacy 回归保持通过。
- 分支功能与修复提交 `8de692b12ece05c39fbebf917c3ed60853e1108f` 的 run [`51930474409`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51930474409) **全绿**：Windows `ds-core` **287 passed**（新增 4 项；其他目标 0 项），Ubuntu portable core **289 passed**（新增 4 项）；release、PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（Artifact ID `17905168347`）仅 `system_proxy/portable.rs` 有 rustfmt 差异，已回写；`cargo-lock`（`17905337993`）与仓库一致。下载 Windows 产物静态核验：`19,548,160` 字节、PE 魔数 `4D 5A`、SHA-256 `2C5212611C61CABD98BA05F307A6A993B4CB18E2427FC2EDA79EA64C4D2B837A`，未在本机运行。
- AGENTS、README、CONFIGURATION、SECURITY、MIGRATION、FUP 与方案状态同步逐服务字段、权限/回退、空 bypass `Empty`、认证代理/服务列表变化拒绝与实机边界；历史增量记录不回写。边界：真实 macOS `networksetup` 权限/输出/多服务生效、认证代理检测、网络服务列表变化与 GPUI 提示仍未实机验证；持久补偿/逐项事务回滚、GNOME 非 manual 完整观察、命令异步化/整次取消与共享预算仍未实现。本增量在 `v0.7.1` 正式发布之后合并，不包含在现有 `v0.7.1` 附件中。

## 30. 2026-12-26 W04 增量：GNOME 非 manual 模式完整观察（v0.7.1 后，未发布）

- PR [#89](https://github.com/SilkKirk/dev-sidecar-gpui/pull/89) 调整 Linux GNOME `status()`：无论 `mode` 为 `manual`、`none` 或 `auto`，均读取并校验 `mode`、HTTP/HTTPS `host`/`port` 与 `ignore-hosts` 全部六字段并返回 `ObservedSystemProxy::Gnome`；仅 `mode=manual` 时顶层 `enabled=true` 且在有 HTTP host 时展示 `server`，非 manual 保持 `enabled=false`、`server=None`，但仍携带真实完整 `observed`。
- 移除了不再使用的 `supported_status` helper；`ownership_matches` 仍先要求 `supported && enabled && server == endpoint`，因此非 manual 的完整观察不会被误判为本应用已启用归属或触发自动恢复，旧 v1/v2 无观察记录仍走端点回退。
- 更新既有 GNOME 状态测试为非 manual 提供完整六字段并断言完整观察；新增 1 项测试覆盖 `none`/`auto` 完整观察、禁用投影、读取顺序，以及非 manual 模式下 HTTPS 端口畸形仍返回错误而非静默禁用。
- 分支提交 `87e8aa86c99147adfb7033982e2cfb7327420901` 的 run [`51932236809`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51932236809) **全绿**：Windows `ds-core` **288 passed**（新增 1 项；其他目标 0 项），Ubuntu portable core **290 passed**（新增 1 项）；release、PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（Artifact ID `17906400881`）与本地源码 0 差异，`cargo-lock`（`17906057732`）与仓库一致。下载 Windows 产物静态核验：`19,548,160` 字节、PE 魔数 `4D 5A`、SHA-256 `AF88E36878C3A0E05371E732EB382A345C0B75983D20846EE2D8EDB9232B2C85`，未在本机运行。
- AGENTS、README、CONFIGURATION、SECURITY、MIGRATION、FUP 与方案状态同步非 manual 完整观察与禁用投影边界；历史增量记录不回写。边界：仅 fake runner/纯状态测试，真实 GNOME `gsettings` 非 manual 读取、权限/输出、GUI 提示与服务生效仍未实机验证；持久补偿/逐项事务回滚、命令异步化/整次取消与共享预算仍未实现。本增量在 `v0.7.1` 正式发布之后合并，不包含在现有 `v0.7.1` 附件中。

## 31. 2026-12-26 W11 增量：Yarn Classic 用户级代理配置（v0.7.1 后，未发布）

- PR [#90](https://github.com/SilkKirk/dev-sidecar-gpui/pull/90) 新增 `Tool::YarnClassic`（状态 key `yarn-classic`）与用户级 `~/.yarnrc` 路径，接入现有代理应用/恢复/清理、只读检查、v1/v2 快照读取、私有原子意图、`.operations.lock` 跨进程锁、目标原子替换和崩溃恢复事务；状态文件为 `toolchain/yarn-classic.json`。
- 新增独立的 `set_yarnrc_proxy`/`set_yarnrc_values`/`yarnrc_quoted`：只规整 Yarn Classic `proxy` 与 `https-proxy`（含 `key=value` 变体）为 `key "value"` 规范行，保留注释、其他键、行尾与换行风格，后置重复受管键被移除；不套用 npm 的 `.npmrc` 文件规则，也不读写 Yarn Berry `.yarnrc.yml`。
- Yarn Classic 当前只管理本地代理：拒绝 `set_package_source` 与包源环境片段，`observed_source` 返回 `None`，不写 `registry`、不适用于 Yarn Berry。UI 新增“Yarn Classic”卡片，显示 `~/.yarnrc`、受管键与 Classic 边界。
- 新增 3 项临时路径测试：`.yarnrc` 保留注释/其他项/CRLF、规整重复代理键并精确恢复；拒绝包源/环境片段、外部修改后 restore/clear 拒绝覆盖并保留修改与快照；目标写入后注入崩溃，进入 `recover_pending` 后达到 Applied，再 `clear_proxy` 还原首次原文并删除快照。
- 分支提交 `64c16a54c24e7954ab8fedd71782da6f8d1e576c` 的 run [`51934157921`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51934157921) **全绿**：Windows `ds-core` **291 passed**（新增 3 项；其他目标 0 项），Ubuntu portable core **293 passed**（新增 3 项）；release、PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（Artifact ID `17907245315`）仅 `toolchain.rs` 有 rustfmt 差异，已回写；`cargo-lock`（`17906781991`）与仓库一致。下载 Windows 产物静态核验：`19,607,040` 字节、PE 魔数 `4D 5A`、SHA-256 `FAD014CAA74FC18193A6E57ED5E7872876AF0B95107A4092B889E22248A04E34`，未在本机运行。
- AGENTS、README、CONFIGURATION、SECURITY、MIGRATION、FUP 与方案状态同步 Yarn Classic 文件格式、代理键、快照/崩溃恢复、拒绝包源与 Berry 边界；历史记录不回写。边界：未运行真实 Yarn 1.x CLI 或验证其配置解析/网络生效，未在目标平台验证 GUI/文件权限；Yarn Berry、Yarn 包源、更多 npm/pip 预设与 Git 按 URL 的主机/域级 no-proxy 仍未实现。本增量在 `v0.7.1` 之后合并，不包含在现有 `v0.7.1` 附件中。

## 32. 2026-12-26 W11 增量：Yarn Berry 用户级代理配置（v0.7.1 后，未发布）

- PR [#91](https://github.com/SilkKirk/dev-sidecar-gpui/pull/91) 新增 `Tool::YarnBerry`（状态 key `yarn-berry`）、用户主目录 `~/.yarnrc.yml` 路径与 `toolchain/yarn-berry.json` 快照，接入现有代理应用/恢复/清理、只读检查、v1/v2 快照、私有原子意图、`.operations.lock` 跨进程锁、目标原子替换和崩溃恢复事务。
- 新增独立的 `set_yarn_berry_proxy`/`set_yarn_berry_values`/`yaml_top_level_key`：只匹配零缩进的 YAML 顶层 `httpProxy`/`httpsProxy`（含带引号键），写成 `key: "value"` 规范行；保留缩进嵌套设置（如 `networkSettings`）、注释、其他顶层键/文档标记与换行，移除后置重复顶层受管键。不整体反序列化/重写 YAML，也不套用 Classic `.yarnrc` 或 npm `.npmrc` 规则。
- Yarn Berry 当前只管理本地代理：拒绝 `set_package_source` 与包源环境片段，`observed_source=None`，不写 `npmRegistryServer`/其他 Berry 配置。只修改用户主目录 `.yarnrc.yml`，不读取/改写项目级或更近层 `.yarnrc.yml`；Yarn 的父目录查找与项目级覆盖行为需由用户注意。UI 新增“Yarn Berry”卡片并显示边界。
- 新增 3 项临时路径测试：顶层受管键/带引号键与重复键规整，保留嵌套 `networkSettings`/注释/其他键/CRLF 并精确恢复且状态文件为 `yarn-berry.json`；拒绝包源/环境片段、外部修改后 restore/clear 拒绝覆盖并保留修改与快照；目标写入后注入崩溃，`recover_pending` 后达到 Applied，再 `clear_proxy` 还原首次原文。
- 分支提交 `4d909209fb4f7c6c5b5949f95dff09b376682769` 的 run [`51936326267`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51936326267) **全绿**：Windows `ds-core` **294 passed**（新增 3 项；其他目标 0 项），Ubuntu portable core **296 passed**（新增 3 项）；release、PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（Artifact ID `17907586544`）仅 `toolchain.rs` 有 rustfmt 差异，已回写；`cargo-lock`（`17907407907`）与仓库一致。下载 Windows 产物静态核验：`19,610,624` 字节、PE 魔数 `4D 5A`、SHA-256 `D2B0B14F42DE2905DDF386B51D20875BEAD831C1AAB94F09E06046A33382B03E`，未在本机运行。
- AGENTS、README、CONFIGURATION、SECURITY、MIGRATION、FUP 与方案状态同步 Berry 顶层键、YAML 保留边界、项目级 rc 覆盖、拒绝包源及快照/崩溃恢复语义；历史记录不回写。边界：未运行真实 Yarn Berry CLI 或验证项目级 `.yarnrc.yml` 覆盖/代理生效，未在目标平台验证 GUI/文件权限；Yarn 包源、更多 npm/pip 预设与 Git 按 URL 的主机/域级 no-proxy 仍未实现。本增量在 `v0.7.1` 之后合并，不包含在现有 `v0.7.1` 附件中。

## 33. 2026-12-26 W11 增量：经核验的 npm/pip 包源预设扩展（v0.7.1 后，未发布）

- PR [#92](https://github.com/SilkKirk/dev-sidecar-gpui/pull/92) 将包源预设集中到 `ds-core::toolchain`，新增/导出 `PackageSourcePreset`、`NPM_SOURCE_PRESETS`、`PIP_SOURCE_PRESETS` 与 `package_source_presets(tool)`；Git、Yarn Classic、Yarn Berry 返回空表。`ds-gpui` 删除本地预设常量，改为消费 core 单一来源。
- npm 新增腾讯云 `https://mirrors.cloud.tencent.com/npm/` 与华为云 `https://repo.huaweicloud.com/repository/npm/`（共 4 个预设）；pip 新增阿里云 `https://mirrors.aliyun.com/pypi/simple/`、腾讯云 `https://mirrors.cloud.tencent.com/pypi/simple/` 与华为云 `https://repo.huaweicloud.com/repository/pypi/simple/`（共 5 个预设）。开发机已对各主机真实包索引端点做 HTTPS GET 核对并返回 200；中科大候选 `https://mirrors.ustc.edu.cn/pypi/simple/pip/` 实测 403，因此未加入。
- 新增 1 项纯函数测试：遍历 npm/pip 预设，断言标签/slug/URL 唯一且非空，每条 URL 通过现有 HTTPS/无凭据/无查询串校验，并可生成三种 shell 的包源环境片段；断言总表长度与其他 Tool 空表。该测试只验证静态格式，不做网络请求，也不证明镜像当前可用性、内容完整性或长期存续。
- 分支提交 `6509a38bfe23a07ca8590a6990477302bc896155` 的 run [`51938627886`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51938627886) **全绿**：Windows `ds-core` **295 passed**（新增 1 项；其他目标 0 项），Ubuntu portable core **297 passed**（新增 1 项）；release、PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（Artifact ID `17908272813`）仅 `toolchain.rs` 与 `app.rs` 有 rustfmt 差异，已回写；`cargo-lock`（`17908831631`）与仓库一致。下载 Windows 产物静态核验：`19,611,136` 字节、PE 魔数 `4D 5A`、SHA-256 `112076229A1955DC5CA8A7FC21F049CE9A70F79F599A8E283A23AC51A03E02E1`，未在本机运行。
- AGENTS、README、CONFIGURATION、SECURITY、MIGRATION、FUP 与方案状态同步预设清单、core 单一来源、测试口径与第三方镜像风险；历史记录不回写。边界：未用真实 npm/pip 客户端切换并下载包，未实机验证镜像长期可用性/内容/延迟、剪贴板/GUI；包源持久自动化、Yarn 包源与 Git 按 URL 的主机/域级 no-proxy 仍未实现。本增量在 `v0.7.1` 之后合并，不包含在现有 `v0.7.1` 附件中。

## 34. 2026-12-26 W11 增量：Yarn Classic/Berry 包源与脱敏观察（v0.7.1 后，未发布）

- PR [#93](https://github.com/SilkKirk/dev-sidecar-gpui/pull/93) 为 Yarn Classic 的 `registry` 与 Yarn Berry 顶层 `npmRegistryServer` 增加显式包源支持：`set_package_source` 仅拒绝 Git，Yarn 继续通过同一 HTTPS/无凭据/无查询串校验；Classic 使用 `key "value"` 规范行、Berry 使用顶层 `key: "value"` YAML 行，分别处理（含 `key=value`/带引号键及重复受管键），与各自代理键共用原文快照、意图、跨进程锁、任意顺序更新、`clear_proxy` 保留包源和整体恢复。
- `package_source_presets` 让 Yarn Classic/Berry 复用 npm 预设（官方/npmmirror/腾讯云/华为云）；包源环境变量片段入口仍仅支持 npm/pip，Yarn Classic/Berry 明确报错。`observe_package_source` 解析 Classic 首个非注释 `registry` 与 Berry 零缩进顶层 `npmRegistryServer` 的引号/普通标量，仍经统一 `display_package_source` 脱敏凭据、查询串和片段；UI Yarn 卡片显示包源键与可选预设。
- 新增/调整 3 项测试：Classic 与 Berry 分别覆盖包源写入、脱敏观察、非法/HTTP URL 拒绝、先包源后代理共享快照、`clear_proxy` 仅移除代理并保留包源、重复清理无操作与整体恢复原文；另一项用哨兵凭据/查询串/片段验证两种 Yarn 只读观察不泄露；既有外部修改/崩溃恢复与预设测试保持通过并调整为 Yarn 预设不生成环境片段。
- 首轮 run `51940499373` 的 Ubuntu 测试因旧预设测试仍对 Yarn 调用环境片段而失败；调整测试预期（Yarn 仍拒绝片段）并推送提交 `9f9ebf9f363813362a4d4b82f83d6773accaa8e0`。该提交的 run [`51940829348`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51940829348) **全绿**：Windows `ds-core` **298 passed**（新增 3 项；其他目标 0 项），Ubuntu portable core **300 passed**（新增 3 项）；release、PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（Artifact ID `17908937647`）仅 `toolchain.rs` 有 rustfmt 差异，已回写；`cargo-lock`（`17909731388`）与仓库一致。下载 Windows 产物静态核验：`19,628,544` 字节、PE 魔数 `4D 5A`、SHA-256 `37F60C4330957C1069C782586F79F95598F8B09AEE0A9CEB223FDAD6B78CED52`，未在本机运行。
- AGENTS、README、CONFIGURATION、SECURITY、MIGRATION、FUP 与方案状态同步 Yarn 包源键、共享快照/清理/观察、环境片段仍拒绝及项目级 rc 覆盖边界；历史增量记录不回写。边界：未运行真实 Yarn 1.x/Berry CLI 或验证对应包源切换、项目 rc 覆盖与网络下载生效，未在目标平台验证 GUI/文件权限；Git 按 URL 的主机/域级 no-proxy 与 npm/pip 持久环境变量自动化仍未实现。本增量在 `v0.7.1` 之后合并，不包含在现有 `v0.7.1` 附件中。

## 35. 2026-12-26 W11 增量：Git URL 级 no-proxy 覆盖（v0.7.1 后，未发布）

- PR [#94](https://github.com/SilkKirk/dev-sidecar-gpui/pull/94) 新增 `toolchain.git_no_proxy` 配置（默认空列表、旧配置缺字段兼容），`Config::validate` 与 `normalize_git_no_proxy` 限制最多 64 个 ASCII 主机模式：每个点分隔标签为精确 DNS/IPv4 标签或整段 `*`，允许 trim/小写/去尾点/去重；拒绝部分通配、端口、路径、IPv6 冒号、空白/控制字符和空标签。配置文件最小结构与默认 JSON 同步，配置版本仍为 1。
- 新增 `ToolchainManager::apply_git`，在原有锁/意图/快照事务中保存规范化 `git_no_proxy`（v2 状态与意图可选字段；旧快照/旧意图缺省空表，读取时拒绝非 Git 携带或未规范化/篡改值）。`render_git_target` 在临时 Git 配置写全局 `http.proxy`/`https.proxy` 后，先清理上一快照记录的旧 `http.<scheme>://<pattern>/.proxy`，再为当前列表写 HTTP/HTTPS 两个空值 URL 覆盖；`restore` 与 `clear_proxy` 仍从首次原文完整恢复。
- 依据 Git `urlmatch` 实现确认 `*` 仅作为完整主机标签匹配一个标签层级（`*.internal.test` 命中 `api.internal.test`，不命中 `deep.api.internal.test`），精确匹配为主机默认端口；本应用不把这些规则解释为 `NO_PROXY` 的 IP/CIDR/部分通配语义。不在项目 `.git/config` 写入，不写环境变量；修改 `git_no_proxy` 后需再次点击 Git“应用本地代理”，UI 才清理旧覆盖并写新列表。
- UI Git 卡片显示配置的主机模式，应用时传 `config.toolchain.git_no_proxy` 并在成功提示说明数量；配置通常在 `config.json5` 中修改。
- 新增 4 项测试：配置默认/旧配置兼容/合法模式/非法模式与 65 项上限；用隔离 `.gitconfig` 与 `git config --get-urlmatch` 验证精确主机、单标签 `*`、多层级不匹配、HTTP/HTTPS 空覆盖、非法模式不写文件，以及改列表重应用清理旧覆盖；目标写入后崩溃恢复保留列表并在 `clear_proxy` 还原原文；篡改快照中非法 Git 模式在 inspect/restore 时拒绝并保留目标。
- 分支提交 `49979857875ef2f82c47d6ceb1b245e45e8ed439` 的 run [`51947073527`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51947073527) **全绿**：Windows `ds-core` **302 passed**（新增 4 项；其他目标 0 项），Ubuntu portable core **304 passed**（新增 4 项）；release、PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（Artifact ID `17911448382`）仅 `toolchain.rs` 有 rustfmt 差异，已回写；`cargo-lock`（`17912220178`）与仓库一致。下载 Windows 产物静态核验：`19,637,248` 字节、PE 魔数 `4D 5A`、SHA-256 `45C2CCBD43BB78AE03180112041C87E1221DA85F5C917F244988F34CA9C67DE3`，未在本机运行。
- AGENTS、README、CONFIGURATION、SECURITY、MIGRATION、FUP 与方案状态同步配置结构、Git URL 匹配语义、重应用/恢复、快照校验与边界；历史记录不回写。边界：未执行真实 `git clone/fetch/push` 网络验证，只以本机 Git URL 配置匹配和临时文件验证；仅默认端口主机模式，不支持自定义端口/路径、多标签递归通配、IPv6 字面量、项目级配置或环境变量自动化。本增量在 `v0.7.1` 之后合并，不包含在现有 `v0.7.1` 附件中。

## 36. 2026-12-26 W16/W09 增量：只读当前生效概览（v0.7.1 后，未发布）

- PR [#95](https://github.com/SilkKirk/dev-sidecar-gpui/pull/95) 在“关于与迁移”页新增只读“当前生效概览”，不提供 JSON5 编辑器、不写配置，也不宣称逐项运行态或目标平台实机验证。
- `DevSidecarApp` 在 `load_or_init` 前记录配置文件是否存在并保存 `ConfigOrigin`：成功读取现有文件、首次生成默认文件、加载或首次写入失败回退默认三种来源分开显示；回退使用警示色并保留原文件不被覆盖的说明。`config_origin_for` 纯逻辑覆盖四种存在/成功组合。
- 监听信息由 `RunningProxy::local_addr()` 提供实际监听，未启动时明确“没有监听”；保存地址和实际地址不同会分别展示并提示停止后重启，IPv6 等价文本按 `SocketAddr` 解析比较，不以保存值冒充已绑定。
- 概览还显示当前内存中的 HTTPS 拦截、上游校验、请求体流式、DNS 路由、自动系统代理与自启配置，并注明部分选项的重启/应用条件；显示规则启用/总数、工具链 Applied/Modified/Invalid 计数（不把修改/异常显示成未应用）、Git no-proxy 项数、`system_proxy::is_supported()`、系统代理读取状态及本次运行归属标记。系统代理读取失败显示为未知，不显示为未开启；归属标记不等同于系统代理未开启。
- 新增首批 3 项 `ds-gpui` 纯逻辑单元测试覆盖配置来源/失败回退、监听停止/运行状态与 IPv6/地址不一致、工具链健康计数；不测试 GPUI 渲染细节。测试目标由 Windows Windows job 的 `cargo test --workspace` 实际运行，不证明 Ubuntu GPUI 构建。
- 源码提交 `bd13bae7a58c7b373e145170bad03703be05eed5` 的 run [`51952003529`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51952003529) **全绿**：Windows `ds-core` **302 passed**、`ds-gpui` **3 passed**（本轮新增 3 项），文档测试 0；Ubuntu portable core **304 passed**，文档测试 0；release、PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（`17914235255`）仅 `app.rs` 有 rustfmt 差异，已按仓库 CRLF 回写；`cargo-lock`（`17913991723`）与仓库一致。下载 Windows 可执行产物静态核验：`19,659,776` 字节、PE 魔数 `4D 5A`、SHA-256 `2832B0A21F74D82F352390AC17A35D9CE2AEE4D10A966F8C8C05F8AC0420C377`，未在本机运行。
- AGENTS、README、MIGRATION、FUP 与方案状态同步只读概览、来源/监听判定、实机边界和首批测试。未交付完整 JSON5 编辑器、未知字段保留策略、差异预览、原子备份与热更新失败回滚等受控编辑能力；未在目标平台实机验证 GUI 布局、实际系统代理/工具链/证书、剪贴板/文件对话框与网络行为。本增量在 `v0.7.1` 之后合并，不包含在现有 `v0.7.1` 附件中。

## 37. 2026-12-26 W17 增量：规则与 PAC 主机尾点归一化（v0.7.1 后，未发布）

- PR [#96](https://github.com/SilkKirk/dev-sidecar-gpui/pull/96) 修复 W03 列表中的 PAC 尾点缺口：`HostMatcher::compile` 对非正则精确/通配 host 模式在正则判定后调用与请求 host 相同的 `normalize_host`（trim、小写、去尾点），`example.com.` 与请求 host `example.com` 可以匹配；归一化为空（如纯 `.`）的主机模式按空规则拒绝。正则主机模式保持原文不归一化。
- `generate_pac_preview` 对非正则精确/通配模式执行同一归一化，避免 `example.com.` 与生成脚本先去除浏览器 host 尾点的行为冲突；归一化后的精确/通配条件继续按模式与条件去重。启用正则主机（含带尾点正则）或无法安全转换/归一化为空的模式仍使整个脚本回退为全 `PROXY` 并报告 `unsupported_rule_ids`。未新增配置字段，未写文件/系统 PAC/AutoConfigURL/注册表，未改变 path 忽略和 host 级保守多路由语义。
- 新增 3 项纯函数测试：带空白/大小写/尾点的精确与通配规则模式匹配归一化请求 host，且相关通配不匹配裸域、纯尾点模式编译失败；PAC 将带尾点精确/通配模式输出为归一化条件并去重、脚本不含尾点精确条件；带尾点的正则主机仍安全回退全 `PROXY` 并返回规则 ID。
- 首轮 run `51956784689` 的 Ubuntu core 测试为 306 passed / 1 failed；失败来自新增测试把 `*.api.example.com` 误用于裸域 `api.example.com`，实现输出符合通配语义。修正测试目标为 `sub.api.example.com` 并保留对裸域的拒绝断言，修复提交 `53e1a7b92f98e136d601a444f70da13fc181196f`。
- 修复 run [`51957060903`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51957060903) **全绿**：Windows `ds-core` **305 passed**、`ds-gpui` **3 passed**，文档测试 0；Ubuntu portable core **307 passed**，文档测试 0；release、PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（`17915382655`）仅 `pac.rs` 有 rustfmt 差异，已回写；`cargo-lock`（`17915498389`）与仓库一致。下载 Windows 可执行产物静态核验：`19,662,336` 字节、PE 魔数 `4D 5A`、SHA-256 `A398781DD409CAB00D0EE3EF66970AE8BA806165D2B6E4B668D8053E9601EBE7`，未在本机运行。
- AGENTS、README、CONFIGURATION、MIGRATION、FUP 与方案状态同步 host 模式/PAC 归一化与边界。仍为只读预览/复制：未实现系统 PAC 写入、GFWList/base64/ABP 解析、自动更新、Overwall/增强引擎；未在浏览器 PAC 引擎或真实 AutoConfigURL 上实机验证。本增量在 `v0.7.1` 之后合并，不包含在现有 `v0.7.1` 附件中。

## 38. 2026-12-26 W17 增量：主机模式审计、展示与去重语义一致（v0.7.1 后，未发布）

- PR [#97](https://github.com/SilkKirk/dev-sidecar-gpui/pull/97) 补齐上一归一化修复的消费点一致性：在 `rules.rs` 抽出共享 `is_regex_host_pattern` 与 `normalize_host_pattern`（正则仅 trim 保留原文；非正则按请求 host 同一规则 trim/小写/去尾点），`HostMatcher::compile`、`pac.rs`、`rule_audit.rs` 不再各自判断正则。
- `HostMatcher::compile` 使用共享正则判定和归一化；`rule_audit::parse_host` 对非正则模式去尾点后证明集合包含/相交，正则仍为 `Unknown` 原文；全主机拦截审计（含消息显示规范化 host）、`RuleSet::intercepted_host_patterns`、`RuleTemplate::existing_rule` 与 `preview_rule_bundle` 的新 ID 同语义比较都使用同一归一化。配置中保留用户原始 host 文本，同 ID 规则的完全相等/变化分类不变。
- 新增 3 项回归测试：`Example.COM.` 首规则使 `example.com` 后者被审计为 Shadowed；`*.` 归一化后在匹配全主机的同时被审计为 CatchAllInterception 且展示 `*`；拦截主机列表去重、模板去重与规则包同语义识别 `Example.COM.` 与 `example.com` 一致，正则原文比较不被改写；`rule_audit` 的主机证明同时覆盖精确/通配尾点归一化与正则保留。
- 源码提交 `38ee00f855b8636246210ad1cbaacd9f4d3dc180` 的 run [`51960560602`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51960560602) **全绿**：Windows `ds-core` **308 passed**、`ds-gpui` **3 passed**，文档测试 0；Ubuntu portable core **310 passed**，文档测试 0；release、PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（`17916184752`）仅 `rules.rs` 有 rustfmt 差异，已回写；`cargo-lock`（`17916422944`）与仓库一致。下载 Windows 可执行产物静态核验：`19,665,408` 字节、PE 魔数 `4D 5A`、SHA-256 `BFC53547F54AE51397D354E61E6CF1A43FBDC8E031314D69AE3C25074154E0230`，未在本机运行。
- AGENTS、README、CONFIGURATION、MIGRATION、FUP 与方案状态同步共享归一化、审计/展示/去重边界。规则审计仍是保守只读启发式，不宣称完整证明所有正则/通配关系；正则模式保留原文，不因大小写不敏感而推断文本等价。未做 GUI、真实代理流量或规则包剪贴板实机验证；本增量在 `v0.7.1` 之后合并，不包含在现有 `v0.7.1` 附件中。

## 39. 2026-12-26 W17 增量：本地 PAC 域名源导入（v0.7.1 后，未发布）

- PR [#98](https://github.com/SilkKirk/dev-sidecar-gpui/pull/98) 在 `ds-core::pac_import` 新增离线解析：明文或标准 base64 UTF-8 的本地文本；原/解码文本各限 1 MiB、最多 2048 个去重 host 模式。`||域名^` 生成规范化精确域名与 `*.域名`，裸域名只生成精确 host；`!` 注释/`[...]` 元数据忽略，`@@` 例外、路径、选项、通配符、正则、IP、单标签与非法行跳过并计数。错误/报告只含稳定类别、计数和规范化模式，不回显原输入/跳过行。
- `generate_pac_preview_with_extra_patterns` 将导入模式与启用规则共用正则判定/归一化/条件去重；额外模式无效时返回错误而非静默跳过，规则正则仍触发全代理回退。规则页新增仅内存的“从剪贴板导入域名源”（`pac-import-clipboard`）与“清除导入”（`pac-import-clear`），显示来源（Base64/明文）、接受/跳过计数，导入失败保留旧导入；预览/复制合并导入模式，模式列表只展示前 12 个避免巨型文案。未下载/更新、未自动读取剪贴板、未写文件/配置/规则/日志或系统设置；不提供文件选择（本轮仅剪贴板）。
- 新增 5 项 core 测试：明文固定 fixture 的保守语法/跳过计数、base64 解码复用解析、1 MiB/2048 上限/无效 padding/哨兵不回显、裸域名精确 vs `||` 含子域、导入模式与规则合并去重及非法额外模式拒绝；`ds-gpui` 新增 1 项导入摘要计数/不回显测试。
- 源码提交 `c3fa538f5b75e2aa102d987b563b879b3c91d749` 的 run [`51963319844`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51963319844) **全绿**：Windows `ds-core` **313 passed**、`ds-gpui` **4 passed**，文档测试 0；Ubuntu portable core **315 passed**，文档测试 0；release、PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（`17917897292`）的 `lib.rs`/`pac.rs`/`pac_import.rs`/`app.rs` rustfmt 差异已按仓库行尾回写；`cargo-lock`（`17918087621`）与仓库一致。下载 Windows 可执行产物静态核验：`19,728,384` 字节、PE 魔数 `4D 5A`、SHA-256 `A225452CDE3D42D61EDCD9D622CB7B404532014F186593BB4BC4DBE5D4BB71C8`，未在本机运行。
- AGENTS、README、CONFIGURATION、SECURITY、MIGRATION、FUP 与方案同步固定语法、限额、隐私、仅内存/只读边界。该能力是规则来源扩展，不是完整 GFWList/ABP 引擎或 Overwall；未做真实剪贴板/GUI、浏览器 PAC 引擎或 AutoConfigURL 实机验证。本增量在 `v0.7.1` 之后合并，不包含在现有 `v0.7.1` 附件中。

## 40. 2026-12-26 W17 增量：本地 PAC 域名源文件导入（v0.7.1 后，未发布）

- PR [#99](https://github.com/SilkKirk/dev-sidecar-gpui/pull/99) 在已有解析器上新增显式本地文件入口：`read_pac_import_file` 只接受普通文件，先检查 metadata 大小，再以 `take(1 MiB + 1)` 有界读取并二次检查，最后要求有效 UTF-8；打开/读取/类型/大小/编码错误只返回稳定类别，不回显路径、文件名或内容。
- 重构剪贴板导入为共享结果处理函数，新增 `import_pac_domains_from_file`（单一显式文件选择 → 有界读取 → `parse_pac_domain_import`）；取消选择无副作用，选择/通道/读取/解析失败保留旧导入并显示错误。规则页新增“从本地文件导入…”按钮（稳定 id `pac-import-file`），文案更新为本地文件或剪贴板、≤1 MiB、仅 UTF-8、仅内存；预览/复制/清除与之前一致。不自动读取/扫描文件、剪贴板，不下载更新、不持久化，不修改规则/配置/日志或系统设置。
- 新增 1 项 `ds-gpui` 测试覆盖正常文件读取、超 1 MiB 拒绝、非 UTF-8 拒绝、目录/非普通文件错误、错误不泄露文件名哨兵；原有解析与合并测试保持通过。
- 源码提交 `cd03679d998a25a5ac14f39b16bec92ec68952d9` 的 run [`51965981643`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51965981643) **全绿**：Windows `ds-core` **313 passed**、`ds-gpui` **5 passed**，文档测试 0；Ubuntu portable core **315 passed**，文档测试 0；release、PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（`17919026647`）仅 `app.rs` 有 rustfmt 差异，已按仓库行尾回写；`cargo-lock`（`17919441406`）与仓库一致。下载 Windows 可执行产物静态核验：`19,752,448` 字节、PE 魔数 `4D 5A`、SHA-256 `4356335AA7F364ED26939F5866AA4FD5A6A2E1B335342272DE4B68D525C47DA4`，未在本机运行。
- AGENTS、README、CONFIGURATION、SECURITY、MIGRATION、FUP 与方案同步文件选择、有界读取、错误不回显和边界。仍是固定语法的来源扩展，不是完整 GFWList/ABP 引擎或 Overwall；未做真实文件对话框/剪贴板/GUI、浏览器 PAC 引擎或 AutoConfigURL 实机验证。本增量在 `v0.7.1` 之后合并，不包含在现有 `v0.7.1` 附件中。

## 41. 2026-12-26 W09 增量：配置保存失败回滚纯状态与实机验收清单（v0.7.1 后，未发布）

- PR [#100](https://github.com/SilkKirk/dev-sidecar-gpui/pull/100) 新增 `rollback_on_save_error<T, E>`：保存成功保留新值并返回 `Ok`；保存失败把目标恢复为旧值并原样返回错误。接入 `adjust_port`、HTTPS 拦截/上游校验/流式请求体/自动系统代理开关、DNS 启用/自动刷新与完整配置恢复；复杂规则编译/热更新补偿和自启注册表副作用保留显式处理，不由单值 helper 掩盖部分失败。
- 新增 1 项 `ds-gpui` 测试验证成功保留新值、失败恢复旧值与错误透传；测试不触碰真实用户配置。
- 新设 [docs/MANUAL-ACCEPTANCE.md](MANUAL-ACCEPTANCE.md)：候选环境/commit/run/产物表，GEN/WIN/MAC/LIN 检查项全部初始“未测”，要求用户填写通过/失败/未测；明确 CI、纯逻辑测试与目标平台 GUI/系统代理/证书/剪贴板/文件对话框边界，禁止把 CI 填入实机通过。
- 源码提交 `97adfebcc5d8b3d95b677b508e4451292e983142` 的 run [`51968562320`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51968562320) **全绿**：Windows `ds-core` **313 passed**、`ds-gpui` **6 passed**，文档测试 0；Ubuntu portable core **315 passed**，文档测试 0；release、PE GUI 子系统/图标/版本资源校验与上传成功。`formatted-source`（`17919997786`）仅 `app.rs` 有 rustfmt 差异，已回写；`cargo-lock`（`17920182351`）与仓库一致。下载 Windows 可执行产物静态核验：`19,752,448` 字节、PE 魔数 `4D 5A`、SHA-256 `5EA16A0F2FFE3805D0894304EBF562627E6F82E9E89FB786810248C3995DF5F6`，未在本机运行。
- AGENTS、README、FUP 与方案同步保存回滚约束及实机记录模板。自动化仅覆盖纯逻辑/CI；真实保存失败注入、证书后台结果乱序/取消、退出被阻塞完整交互、目标平台系统代理/证书/剪贴板/文件对话框仍需继续提取可测状态或由用户实机确认；清单中所有未填项保持“未测”。本增量在 `v0.7.1` 之后合并，不包含在现有 `v0.7.1` 附件中。

## 42. 2026-12-27 v0.8.0 Windows x64 正式发布

- 发布版本：**`v0.8.0`**（Windows x64 未签名单文件 exe，正式 Release 非草稿/非预发布）；tag `v0.8.0` 指向合并后的 `main` 提交 `a31eb8003296122b78b8a61581540a0ee4e47f23`，旧 `v0.7.1` 及更早标签/Release 保留不变。发布内容累积 `v0.7.1` 之后合并的增量：默认数据目录隔离 `.dev-sidecar-gpui`；系统代理完整受管字段归属与 macOS/GNOME 完整观察；`certutil` 有界执行、CA 提交崩溃恢复与跨进程锁；每目标并发配额、可选隧道空闲/总寿命；日志跨进程写锁；Yarn Classic/Berry 代理与包源、扩展 npm/pip 预设、Git URL 级 `git_no_proxy`；规则包限额对齐；只读当前生效概览；规则/PAC 主机归一化与本地剪贴板/显式文件 GFWList/base64/简单 ABP 域名源导入；保存失败回滚纯状态与分平台实机验收模板。同时保留 `v0.7.1` 的全部已发布能力。
- 版本与锁文件：`Cargo.toml` workspace 版本 `0.7.1 → 0.8.0`（提交 `6c905dd8eb180481f04826e0b67eb94cefcbdf39`），版本升级 run [`51971746914`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51971746914) 全绿并确认 `Expected version = 0.8.0`；从其 `cargo-lock`（`17920714573`）回写 `Cargo.lock`，仅 `ds-core`/`ds-gpui` 包版本变化（提交 `1e746969e365ce12c44344fe72ac200271ffc38b`）。发布 PR [#101](https://github.com/SilkKirk/dev-sidecar-gpui/pull/101) 的最终 run [`51972391682`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51972391682) 全绿：Windows `ds-core` **313 passed**、`ds-gpui` **6 passed**、doc 0；Ubuntu `ds-core` **315 passed**、doc 0；`formatted-source`（`17921099632`）Rust 差异 0、`cargo-lock`（`17921637812`）与仓库一致；已 squash 合并为 `a31eb8003296122b78b8a61581540a0ee4e47f23`。
- 发布记录：Release ID `498609391`，[v0.8.0](https://github.com/SilkKirk/dev-sidecar-gpui/releases/tag/v0.8.0)，附件 `dev-sidecar-gpui-windows-x64.exe`（asset ID `947391414`，`state=uploaded`，API digest `sha256:8f34642a39ee3c72624adbe365349c8b89fdeeb80bebeb6158d72065ccd491e8`）。主分支/tag 构建 run [`51973228916`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/51973228916) 全绿：Windows fmt/clippy/test（`ds-core` **313 passed**、`ds-gpui` **6 passed**、doc 0）、release 构建、PE GUI 子系统/图标/版本资源校验（`Expected version = 0.8.0`）与上传成功；Ubuntu portable core **315 passed**。主 CI `dev-sidecar-gpui-windows-x64` Artifact ID `17922321092`，解压后原样上传并重命名为 `dev-sidecar-gpui-windows-x64.exe`：**19,752,960 字节**、PE 魔数 `4D 5A`、SHA-256 **`8F34642A39EE3C72624ADBE365349C8B89FDEEB80BEBEB6158D72065CCD491E8`**；本地未运行 exe。`formatted-source`（`17921887386`）Rust 差异 0，`cargo-lock`（`17922196829`）与仓库一致；Release API 核对资产 state/大小/digest 与上传前一致后发布。
- 升级与边界：`v0.8.0` 起默认数据目录为 `%USERPROFILE%\.dev-sidecar-gpui`，不再读写上游 Electron 的 `.dev-sidecar`；`v0.7.1` 及更早附件仍使用旧目录，不会自动迁移配置/CA，用户需先备份后手动复制 `config.json5` 与 `ca/` 或设置 `DEVSIDECAR_HOME`。不包含系统 PAC 自动写入/AutoConfigURL/Overwall、持久环境变量自动化、统一剩余总预算、广谱 HTTP/2/3/ECH 或托盘/签名/更新器；真实目标平台 GUI/系统代理/证书/剪贴板/文件对话框/网络仍需用户按 [实机验收清单](MANUAL-ACCEPTANCE.md) 确认。本次仅提供 Windows x64 可执行文件，macOS/Linux 后端仍为代码与 fake/portable-core 证据。
## 43. 2026-12-27 W04/FUP-11 增量：Windows ProxyOverride 快照上限修复与 bypass 配置校验（v0.8.0 后，未发布）

- PR [#104](https://github.com/SilkKirk/dev-sidecar-gpui/pull/104) 修复 `ownership.json` Windows 快照的统一 8 KiB 上限：`ProxyServer` 保持最多 8 KiB，`ProxyOverride`（原值与 `applied`）放宽到 256 KiB，均拒绝控制字符；抽出 `validate_windows_snapshot_strings` 同时用于 `validate_original` 与 `validate_observed`。旧版 dev-sidecar 写入的约 19 KiB `ProxyOverride` 与合法配置允许的 128 项 × 1024 字节分号列表（约 131 KB）此前会被拒绝，导致启用系统代理在修改前失败或归属记录无法加载。
- 新增测试：19 KiB 旧版绕过列表经 `enable_with_applied_backend` 持久化往返；128 × 1024 最大合法配置生成 `applied` 快照并通过校验；8193 字节原值/观察值接受；超过 256 KiB 或含控制字符仍拒绝；`ProxyServer` 超过 8 KiB 仍拒绝。
- `Config::validate` 调用共享 `validate_bypass`（最多 128 项、每项最多 1024 字节、拒绝控制字符、去首尾空白并丢弃空项），非法 `system_proxy.bypass` 在配置加载/保存时即拒绝，启用路径仍再次校验；新增 `system_proxy_bypass_is_validated_with_the_shared_bounds` 测试覆盖默认/旧配置值、超项数、超长、控制字符、最大合法列表与空白规整。
- AGENTS、CONFIGURATION、SECURITY 同步按字段快照上限、配置阶段 bypass 校验与旧版兼容；MIGRATION 当前状态表修正两处漂移（日志轮转/健康告警已实现；WebSocket 可选 `tunnel_total_timeout_secs` 总寿命）。
- 分支提交 `f653f2d4eea845c6e7a677749d60ae39b4c5adc1` 的 run [`52067546875`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52067546875) **全绿**：Windows `ds-core` **316 passed**、`ds-gpui` **6 passed**、文档测试 0；Ubuntu portable core **318 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。首轮 run `52067213051` 的 Windows/Ubuntu Clippy 均因 `ownership.rs` 的 `collapsible_if` 失败，改为 let-chain 后全绿。`formatted-source`（Artifact ID `17958888032`，归档 810,943 字节）规范化换行后 0 差异，`cargo-lock`（Artifact ID `17958104847`，归档 42,561 字节）与仓库一致；Windows 产物静态核验 `19,734,528` 字节、PE 魔数 `4D 5A`、SHA-256 `AD4866CD8292839908CFC0A14792949022A739DDE8EFBFC53B47B8146500FA22`，未在本机运行。
- 边界：仅 CI/fake 证据，未在真实 Windows 注册表实机验证；既有配置若含非法 bypass 会在加载时被拒绝并按现有回退路径使用默认配置（不覆盖原文件）；持久补偿/逐项回滚、UI 异步取消、统一剩余总预算等 W04/W07 后续项仍未实现；本增量在 `v0.8.0` 正式发布之后合并，不包含在 `v0.8.0` 附件中。
## 44. 2026-12-27 W07 增量：统一剩余总预算（v0.8.0 后，未发布）

- PR [#105](https://github.com/SilkKirk/dev-sidecar-gpui/pull/105) 新增 `TransferBudget`：`deadline = started + transfer_total_timeout_ms`、`per_io = default_timeout_ms`，`io_timeout() = min(per_io, remaining)`，`local_response_timeout() = per_io`。预算从进入请求处理（请求头读取完成后）的 `started` 起算，不再在每个阶段重新获得完整单次超时。
- 覆盖阶段：缓冲请求体读取（`read_buffered_body_with_deadline` 取 `budget.io_timeout()`）、流式请求体上传（整体由 `timeout(budget.remaining(), future)` 包裹，内部单次读写使用 `default_timeout_ms` 空闲上限）、上游 TCP/TLS 连接（每次尝试重新取剩余预算）、上游请求写入/flush、响应头首读与跨首读聚合（`read_complete_response_head` 用 `budget.io_timeout()` 作为整次头收集期限）、带头编辑的响应头读取（`min(default_timeout_ms, 剩余)`）、响应头/正文写回、定长/chunked/close-delimited 重分帧/未改写响应中继（循环以共享 `budget.deadline` 判断并在截止后把 I/O 错误映射为既有总时限错误）、收尾 flush/shutdown；CONNECT 200 写回、TLS 接受与解密首头读取也纳入期限（此前无期限）。
- 本地生成的状态/错误响应（Redirect/Block/Mock 与 400/429/502/503/504、`upstream_failure`）使用 `local_response_timeout()`（`default_timeout_ms`）作为整次完成上限，预算耗尽后仍能向客户端返回映射状态；不透明 CONNECT 与已确认 WebSocket `101` 隧道建立后的中继继续由 `opaque_connect_idle_timeout_secs`/`websocket_idle_timeout_secs`/`tunnel_total_timeout_secs` 控制，不属该预算。
- 新增 4 项测试：`TransferBudget` 的 `min(per_io, remaining)` 语义与耗尽/本地响应超时；共享 deadline 截断后续响应头读取与响应体读取（此前会等完整 5 s 单次超时）；缓冲请求体读取受 250 ms 总预算约束返回 400（此前按 5 s 单次超时）；上游响应头等待受 300 ms 总预算约束返回 504（此前按 5 s 单次超时）。
- 源码提交 `55adfd2b9dc1d242709d7f8095d5befe6e1045ff` 的 run [`52072795399`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52072795399) **全绿**：Windows `ds-core` **320 passed**、`ds-gpui` **6 passed**、文档测试 0；Ubuntu portable core **322 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。首轮 run `52071947527` 因既有测试 `response_body_relays_time_out_when_upstream_stalls` 与 `streaming_upload_exceeding_total_timeout_returns_504_once` 失败（流式上传读超时被剩余预算截断后映射为 400；中继 I/O 超时未映射为总时限错误），修复流式上传内部空闲上限与中继截止后错误映射后，run `52072471220` 仅剩新增测试断言需与总时限错误映射一致，修正后全绿。`formatted-source`（Artifact ID `17961645897`，归档 812,322 字节）仅 `proxy.rs` 有 rustfmt 差异，已按仓库行尾回写；`cargo-lock`（Artifact ID `17960619669`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `17961591471`）静态核验 `19,766,784` 字节、PE 魔数 `4D 5A`、SHA-256 `4496CC51535591BF4EF892A32E9F576F50B19059F0FEB976EF43B29334654D6C`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- AGENTS、CONFIGURATION、SECURITY、README 与剩余方案同步共享预算语义、本地状态/错误响应与流式上传边界；明确首头读取仍受 `default_timeout_ms` 约束、隧道中继不属该预算。边界：仅回环/内存双工 CI 证据，未验证真实公网/TLS MITM 长连接、浏览器或 GUI；持久补偿/逐项回滚、UI 异步取消等 W04 后续项仍未实现；本增量在 `v0.8.0` 正式发布之后合并，不包含在 `v0.8.0` 附件中。

## 45. 2026-12-27 W04 增量：系统代理失败补偿进度与逐字段回滚/冲突拒绝（v0.8.0 后，未发布）

- PR [#106](https://github.com/SilkKirk/dev-sidecar-gpui/pull/106) 新增私有 `<数据目录>/system_proxy/compensation.json`（严格 JSON、`deny_unknown_fields`、`version = 1`，经共享私有原子写入器以 Unix 0600 / Windows 受保护 DACL 写入）：字段 `endpoint`、`original`、`applied`（`ObservedSystemProxy`）、`restored_fields`（已核验等于原值的受管字段标签，最多 128 个、每个最多 2048 字节、拒绝控制字符）与固定类别 `reason = "enable_failed"`；加载时校验版本、endpoint、原值/观察快照合法性、平台一致性与字段边界。
- `enable_owned` 在启用系统代理失败且归属记录带 `applied` 观察时，于尝试回滚前保存补偿记录。`recover_compensation` 逐字段比较当前 `status().observed`：等于原值记入 `restored_fields`、等于 `applied` 为待恢复、两者都不是即外部冲突。存在冲突时绝不调用恢复命令、不覆盖、保留补偿与归属记录并只报告字段标签（不回显值）；全部等于原值才清理补偿与归属记录；仍有待恢复字段时调用平台恢复命令并重新读取核验，更新进度后保留记录供重试；恢复命令失败但核验已全部为原值时仍可清理。冲突时记录的进度在保存失败时忽略写错误（`let _ =`）仅用于尽力保留证据。
- `enable_owned` 与 `disable_owned` 开始前先完成遗留补偿记录（完成时 `disable_owned` 直接返回成功）；GPUI 启动时调用 `recover_compensation`，成功显示警告提示，失败显示非阻断错误并保留 `system_proxy_owned` 归属标记。无 `applied` 的旧记录（v1/v2）保持原有整体 `restore_original` 路径。补偿文件可能仍含原代理地址等私密数据，按 `ownership.json` 相同私密级别保护。
- 新增 5 项测试：启用失败仅恢复部分字段时保留补偿进度并列出待恢复字段、重试后清理两条记录；外部冲突（仅改一个字段）拒绝覆盖、保留归属与补偿证据且记录已恢复字段；字段已全部等于原值时不调用恢复命令即可清理；未知版本、平台不一致、损坏 JSON 均报错并原样保留补偿文件；GNOME 六字段逐字段进度分类。
- 源码提交 `5cb5bfb71e923d19a673e9b2d5f206c18efe5142` 的 run [`52079875850`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52079875850) **全绿**：Windows `ds-core` **325 passed**、`ds-gpui` **6 passed**、文档测试 0；Ubuntu portable core **327 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `17964495214`，归档 816,411 字节）仅 `ownership.rs` 有 rustfmt 差异，已按仓库行尾回写；`cargo-lock`（Artifact ID `17964550575`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `17963304165`）静态核验 `19,830,784` 字节、PE 魔数 `4D 5A`、SHA-256 `AEE897C2688977A47D913F12E7D0DB6D435CDF6F3C4E75C512B9E2D70843FDD2`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- AGENTS、CONFIGURATION、SECURITY、MIGRATION 与剩余方案同步补偿记录格式、隐私边界、逐字段比较/冲突拒绝/重试语义、启动恢复与仍缺边界。边界：仅 fake/纯状态测试，未在真实 Windows 注册表、GNOME 或 macOS 原机验证；恢复仍调用平台 `restore_original` 序列，不是平台级单步原子事务；GPUI 系统代理操作仍未异步化/不可取消；本增量在 `v0.8.0` 正式发布之后合并，不包含在 `v0.8.0` 附件中。

## 46. 2026-12-27 W04 增量：GPUI 系统代理操作异步化、防重复与过期结果丢弃（v0.8.0 后，未发布）

- PR [#107](https://github.com/SilkKirk/dev-sidecar-gpui/pull/107) 新增 `SystemProxyUi` 纯状态机与 `SystemProxyActionOutcome`/`SystemProxyCompletion`/`SystemProxySlot`：用户点“设为系统代理/恢复直连”（`enable_system_proxy`/`disable_system_proxy`）、`start_proxy` 的 `auto_enable` 自动设置、以及操作完成/启停代理后的状态读取改由后台线程 `ds-system-proxy`/`ds-system-proxy-status` 执行；结果入队后由既有约 800 ms 的 UI tick 统一应用。
- 防重复与过期丢弃：`try_start_action` 保证同一时刻至多一个在途操作，运行中再次点击只提示“系统代理操作仍在进行中”；`finish_action` 仅接受当前操作 ID 的结果（未知/过期结果丢弃）；线程启动失败 `abort_action` 回收 id 并给出错误提示；`issue_status_request`/`accept_status` 只接受最新一次状态刷新，较早读取晚到不会覆盖新状态。`system_proxy_owned`、`system_status` 与提示仅在对应操作 ID 仍有效时更新。系统页在操作进行中追加“后台执行中，完成后会自动刷新状态”。
- 新增 2 项 `ds-gpui` 纯逻辑测试：重复点击拒绝、未知/过期操作结果丢弃、abort 只影响匹配 id；仅接受最新状态刷新序号。系统代理的 Windows/GNOME/macOS 真实命令交互仍需目标平台实机验证。
- 源码提交 `926c5aca45d4847cff664ed89ba7368a70fe245a` 的 run [`52082726995`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52082726995) **全绿**：Windows `ds-core` **325 passed**、`ds-gpui` **8 passed**、文档测试 0；Ubuntu portable core **327 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。首轮 run `52082538318` 因 `app.rs` 渲染代码误插入字面 `+` 行导致 fmt 解析失败，修正后全绿。`formatted-source`（Artifact ID `17964574593`，归档 818,424 字节）仅 `app.rs` 有 rustfmt 差异，已按仓库行尾回写；`cargo-lock`（Artifact ID `17964154780`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `17965186892`）静态核验 `19,840,512` 字节、PE 魔数 `4D 5A`、SHA-256 `4F030671A67568DBC09C396FBB5DF6E5A568D1AB75FEEE2E5437276BE029FD55`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- AGENTS、CONFIGURATION、SECURITY、MIGRATION 与剩余方案同步新行为与剩余边界。边界：未做真实 GUI 点击验证；启动对账（`recover_compensation`/`status`/`recoverable_ownership`）与停止/退出时的 `restore_owned_state`（含 `disable_owned`）仍在 UI 线程同步调用平台命令；工具链应用/清理仍同步；无在途命令取消与跨命令共享总预算；本增量在 `v0.8.0` 正式发布之后合并，不包含在 `v0.8.0` 附件中。

## 47. 2026-12-27 W04 增量：停止/退出/重试恢复后台化（v0.8.0 后，未发布）

- PR [#108](https://github.com/SilkKirk/dev-sidecar-gpui/pull/108) 新增 `RestoreTrigger`（Stop/Exit/Retry）、`RestoreReport`、`RestoreCompletion`、`RestoreSlot` 与 `start_restore`/`handle_restore_completion`：停止代理、窗口退出与阻塞面板“重试恢复”的归属状态恢复（工具链代理键清理与系统代理 `disable_owned`）改由后台线程 `ds-restore-owned` 执行，结果由既有约 800 ms UI tick 应用并更新 `toolchain_statuses`、`system_proxy_owned` 与系统代理状态。同一时刻至多一个恢复在途。
- 退出语义：无归属时窗口立即关闭（保持原行为）；有归属时窗口关闭回调返回 false 并启动后台恢复，成功后才 `cx.quit()`，失败显示阻塞恢复面板（不伪造成功）。恢复进行中再次请求退出记录 `exit_requested`，该次恢复成功后自动退出、失败按退出上下文阻塞；恢复进行中点“取消退出”标记 `restore_cancelled`，该次恢复完成也不自动退出；后台线程启动失败按恢复失败阻塞。恢复期间拒绝启动代理、系统代理按钮与开发工具代理/包源/恢复操作。
- 新增 2 项 `ds-gpui` 纯逻辑测试：`restore_completion` 的 Idle/Quit/Block 决策矩阵（按 trigger、outcome、guard_context、exit_requested）；`toolchain_owns_proxy` 对 Applied/Modified/Invalid/无代理快照的分类。
- 源码提交 `8cae006b6b6501141c79793e58ddd1569f697cbc` 的 run [`52085182724`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52085182724) **全绿**：Windows `ds-core` **325 passed**、`ds-gpui` **10 passed**、文档测试 0；Ubuntu portable core **327 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `17966560631`，归档 820,340 字节）仅 `app.rs` 有 rustfmt 差异，已按仓库行尾回写；`cargo-lock`（Artifact ID `17966088394`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `17966362152`）静态核验 `19,857,408` 字节、PE 魔数 `4D 5A`、SHA-256 `9BED73B84F9628A5FF883B277E3EA94C468DD2FF36E003078FA79256F2A1A19B`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- AGENTS、CONFIGURATION、SECURITY、MIGRATION 与剩余方案同步停止/退出/重试恢复后台化、`exit_requested`/`restore_cancelled` 语义与恢复期间操作阻止。边界：未做真实 GUI 退出/重试点击验证；启动对账仍在 UI 线程同步调用平台命令；`Drop` 仍为尽力同步清理；无在途命令取消与跨命令共享总预算；本增量在 `v0.8.0` 正式发布之后合并，不包含在 `v0.8.0` 附件中。

## 48. 2026-12-27 W04 增量：启动系统代理对账后台化（v0.8.0 后，未发布）

- PR [#109](https://github.com/SilkKirk/dev-sidecar-gpui/pull/109) 新增 `SystemProxyStartupReport` 与 `SystemProxyCompletion::Startup`：`DevSidecarApp::new` 不再同步调用 `recover_compensation`/`status`/`recoverable_ownership`，改由后台线程 `ds-system-proxy-startup` 顺序执行并通过 `perform_system_proxy_startup` 生成报告；线程创建失败时回退为同步执行同一对账，保证补偿恢复与遗留归属识别不会被跳过。
- UI tick 的 `handle_system_proxy_startup` 应用报告：`system_proxy_owned`、`system_status` 与合并后的提示（`system_proxy_startup_result` 纯函数，语义与原先同步版本一致：补偿完成警告、补偿失败/遗留归属/归属读取失败错误）；读取期间 `system_proxy_loading` 为真，系统页显示“读取中 / 正在后台读取当前用户系统代理状态…”，启动代理、停止代理、设为系统代理、恢复直连提示稍候；窗口关闭返回 false 并记录 `exit_requested`，对账完成后若仍有归属则启动后台恢复并退出、否则直接 `cx.quit()`。
- 新增 1 项 `ds-gpui` 纯逻辑测试：`system_proxy_startup_result` 覆盖干净启动（不产生提示）、补偿完成提示与既有提示合并、遗留归属记录提示、补偿失败与归属读取失败组合。
- 源码提交 `8cf17877cf3fe914ec395841d75b0ed6b5b14da3` 的 run [`52088193217`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52088193217) **全绿**：Windows `ds-core` **325 passed**、`ds-gpui` **11 passed**、文档测试 0；Ubuntu portable core **327 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `17967129642`，归档 822,042 字节）仅 `app.rs` 有 rustfmt 差异，已按仓库行尾回写；`cargo-lock`（Artifact ID `17967381991`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `17966569654`）静态核验 `19,870,720` 字节、PE 魔数 `4D 5A`、SHA-256 `054C0E208918ED2CE887581094F8D4D69A323061B0C72FB7B4786711F6C7E892`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- AGENTS、CONFIGURATION、SECURITY、MIGRATION 同步启动对账后台化、`system_proxy_loading` 等待语义与失败回退。边界：未做真实 GUI 启动/退出点击验证；无整次操作取消与跨命令共享总预算；本增量在 `v0.8.0` 正式发布之后合并，不包含在 `v0.8.0` 附件中。

## 49. 2026-12-27 W04 增量：开发工具配置操作后台化（v0.8.0 后，未发布）

- PR [#110](https://github.com/SilkKirk/dev-sidecar-gpui/pull/110) 新增 `ToolchainCompletion`（Proxy / PackageSource / Restore）、`ToolchainSlot` 与 `ToolchainUi`：`apply_toolchain`、`apply_package_source`、`restore_toolchain` 改为在后台线程 `ds-toolchain` 中执行 `ToolchainManager` 的 `apply_git`/`apply`/`set_package_source`/`restore`，完成后携带 `inspect_all()` 状态入队；`begin_toolchain_action` 在恢复进行中或已有开发工具操作在途时拒绝并提示，`handle_toolchain_completion` 由 UI tick 按操作 ID 应用状态与提示，未知/过期 ID 的结果丢弃；线程创建失败立即报错并释放操作槽；执行期间开发工具页显示后台执行提示。
- 新增 1 项 `ds-gpui` 纯逻辑测试：`toolchain_ui_allows_one_active_action_and_discards_stale_results` 覆盖单在途、未知/过期结果丢弃与 abort 旧 ID 不清新操作。
- 源码提交 `945983a7156016847620bca5daaa311342862cb3` 的 run [`52090907820`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52090907820) **全绿**：Windows `ds-core` **325 passed**、`ds-gpui` **12 passed**、文档测试 0；Ubuntu portable core **327 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `17968686673`，归档 823,156 字节）仅 `app.rs` 有 rustfmt 差异，已按仓库行尾回写；`cargo-lock`（Artifact ID `17969225362`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `17968991912`）静态核验 `19,905,536` 字节、PE 魔数 `4D 5A`、SHA-256 `4CD4C1D50F03DB10AE50ED2541303F50406AB479C1AA8501E86F08535982D99F`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：未做真实 GUI 点击验证；核心层工具链跨进程锁/快照/意图/回滚语义未改，恢复路径中的工具链清理、`clear_applied_toolchain_proxies` 与 `Drop` 仍按原路径执行；无在途操作取消与跨命令共享总预算。

## 50. 2026-12-27 W06/W04 增量：CA 材料准备与重新生成后台化（v0.8.0 后，未发布）

- PR [#111](https://github.com/SilkKirk/dev-sidecar-gpui/pull/111) 新增 `CaCompletion`（Startup / Reset）、`CaSlot` 与 `CaResetUi`：启动时的 `CertificateAuthority::ensure` 改由后台线程 `ds-ca-init` 执行（线程创建失败回退同步 `ensure`），点击“重新生成根证书”改由 `ds-ca-reset` 线程执行 `CertificateAuthority::reset`；结果由 UI tick 的 `handle_ca_completion` 应用，重新生成单在途、未知/过期操作 ID 的结果丢弃、线程创建失败立即报错并释放操作槽；准备期间证书页显示“准备中”，安装、移除预览/确认与重新生成提示稍候；成功更新指纹并提示移除旧根，失败保留旧指纹并显示错误。
- 新增 1 项 `ds-gpui` 纯逻辑测试：`ca_reset_ui_allows_one_active_action_and_discards_stale_results` 覆盖单在途、未知/过期结果丢弃与 abort 旧 ID 不清新操作。
- 源码提交 `c33c2c36de82f526a3b18fbb15bafd9a37a0a230` 的 run [`52093784430`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52093784430) **全绿**：Windows `ds-core` **325 passed**、`ds-gpui` **13 passed**、文档测试 0；Ubuntu portable core **327 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `17969857692`，归档 824,143 字节）仅 `app.rs` 有 rustfmt 差异，已按仓库行尾回写；`cargo-lock`（Artifact ID `17969323169`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `17968864900`）静态核验 `19,973,120` 字节、PE 魔数 `4D 5A`、SHA-256 `472311656A9587A86889A01CE410168446A02BA7EDA9B11A64814C081088AF4B`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：未做真实 GUI 点击、证书生成/重置或 certutil 实机验证；安装/移除流程内的 `ensure` 仍同步；不改 CA 文件权限、提交意图恢复、跨进程锁与系统证书存储语义；无操作取消/总预算。

## 51. 2026-12-28 W06/W04 增量：Windows 证书安装/移除流程的 ensure 后台化（v0.8.0 后，未发布）

- PR [#112](https://github.com/SilkKirk/dev-sidecar-gpui/pull/112) 新增 `CaCompletion::Fingerprint` 与 `publish_ca_fingerprint`：Windows 安装、移除预览与移除确认的 certutil 工作线程先执行 `CertificateAuthority::ensure`，成功后把指纹推入 CA 槽位并由 UI tick 刷新显示；`ensure` 失败作为该操作的错误结果返回（不产生待确认、不执行删除、不显示假成功），原有 certutil 结果提示与线程创建失败保护不变；非 Windows 手动安装指引分支仍同步 `ensure`。
- 源码提交 `a2aff5d41e9ea9d7b34d8f87fb9dce62a5d411cf` 的 run [`52209493693`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52209493693) **全绿**：Windows `ds-core` **325 passed**、`ds-gpui` **13 passed**、文档测试 0；Ubuntu portable core **327 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `18014892939`，归档 824,347 字节）仅 `app.rs` 有 rustfmt 差异，已按仓库行尾回写；`cargo-lock`（Artifact ID `18015866571`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18015626966`）静态核验 `19,975,168` 字节、PE 魔数 `4D 5A`、SHA-256 `336F327CC444926C06B3BE5A3DB3E1D1ED02ADF58540C9A7C5A4F1CDD11A2593`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：未做真实 GUI 点击或 certutil/系统证书存储实机验证；`#[cfg(not(windows))]` 的 GPUI 分支不在 CI 编译范围；不改变 CA 文件权限、提交意图恢复、跨进程锁与 certutil 有界执行语义；无操作取消/总预算。

## 52. 2026-12-28 W04 增量：portable 系统代理操作共享 60 秒总预算（v0.8.0 后，未发布）

- PR [#113](https://github.com/SilkKirk/dev-sidecar-gpui/pull/113) 新增 `OperationBudget`、`OperationBudgetGuard` 与线程局部 `begin_operation_budget`：portable 系统代理一次用户操作共享 60 秒总预算（`status`/`enable`/`disable` 与 `enable_owned`/`disable_owned`/`recover_compensation`/`recoverable_ownership` 的嵌套入口复用外层截止），`CommandRunner::run` 接收显式 timeout，每条命令超时取 `min(15 秒, 剩余预算)`，预算耗尽在启动后续命令前报错；`SystemCommandRunner` 转交既有 `run_command_with_timeout`，`FakeRunner` 记录命令 timeout。Windows 注册表路径不变。
- 新增 4 项 `ds-core` 测试：GNOME 与 macOS 读状态命令 timeout 均受共享剩余预算约束、预算耗尽不调用 runner、嵌套 guard 复用外层截止并在 drop 后恢复/清空。初次 run `52212265916` 因仅测试使用的 `MacOsProxy::with_remaining_budget` 未在测试中使用触发 `-D warnings`，补 macOS 预算测试后 run `52212556969` 全绿。
- 源码提交 `b3e17926c66f1aed5c825b2782963ea43dc66e19` 的 run [`52212556969`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52212556969) **全绿**：Windows `ds-core` **329 passed**、`ds-gpui` **13 passed**、文档测试 0；Ubuntu portable core **331 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `18017141824`，归档 825,857 字节）仅 `portable.rs` 有 rustfmt 差异，已回写；`cargo-lock`（Artifact ID `18017526319`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18017311921`）静态核验 `19,975,168` 字节、PE 魔数 `4D 5A`、SHA-256 `873CE5341A6B51FC2CAD0E1B1AB1F851E494B954A8C32FE14E2326DFF5F6A527`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：仅用 fake runner 验证，未执行真实 `networksetup`/`gsettings` 或 macOS/Linux 实机验证；预算为进程内线程局部协作截止，不提供操作取消/中断正在运行的子进程；Windows 注册表路径不受此预算约束。

## 53. 2026-12-28 W09 失败路径：规则热表回滚失败提示真实性修复（v0.8.0 后，未发布）

- PR [#114](https://github.com/SilkKirk/dev-sidecar-gpui/pull/114) 新增 `rule_rollback_notice` 并接入规则开关、交互式修复、模板添加、JSON5 导入应用与规则包应用：编译/热更新/保存失败回滚内存后都尝试把回滚后的规则重载回运行中代理；重载成功提示“已回滚内存与运行中规则”，重载失败同时报告原始错误与重载错误并提示运行中规则可能与内存配置不一致、需停止并重启代理。此前多个处理器忽略 `reload_rules` 的回滚错误，可能误报已回滚运行中规则。新增 1 项 `ds-gpui` 纯逻辑测试覆盖干净与失败重载文案（失败文案不包含“已回滚内存与运行中规则”）。
- 源码提交 `198e627ee5266c83583e69b54281ca1983c808d4` 的 run [`52216173993`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52216173993) **全绿**：Windows `ds-core` **329 passed**、`ds-gpui` **14 passed**、文档测试 0；Ubuntu portable core **331 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `18017388914`，归档 826,298 字节）规范化对比无差异；`cargo-lock`（Artifact ID `18018511617`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18017798179`）静态核验 `19,983,872` 字节、PE 魔数 `4D 5A`、SHA-256 `564523A9B1F3D3A9035D9484033DE63504C67C28BAD6E128697DA1C4B9B786CD`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：未做真实 GUI 点击或运行中热更新失败实机复现；不新增自动修复，重载失败引导用户停止并重启代理。

## 54. 2026-12-28 W09/安全：JSON5 本地规则文件有界读取（v0.8.0 后，未发布）

- PR [#115](https://github.com/SilkKirk/dev-sidecar-gpui/pull/115) 新增 `read_rule_import_file`：JSON5 本地规则文件导入只接受普通文件，先检查大小并最多读取 `ds_core::MAX_IMPORT_BYTES`（512 KiB），拒绝超大文件、非 UTF-8 与读取失败；不再用无界 `read_to_string(...).ok()` 先把文件整体读入内存或吞掉错误。错误只含稳定原因不回显路径，读取失败保留现有导入预览与配置。新增 1 项 `ds-gpui` 测试覆盖正常/超限/非 UTF-8/目录。
- 源码提交 `d8e022e3418f311d19177a1b2be1d76dd597dd64` 的 run [`52219123651`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52219123651) **全绿**：Windows `ds-core` **329 passed**、`ds-gpui` **15 passed**、文档测试 0；Ubuntu portable core **331 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `18020260470`，归档 826,256 字节）仅 `app.rs` 有 rustfmt 差异，已回写；`cargo-lock`（Artifact ID `18018843628`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18020545023`）静态核验 `19,986,432` 字节、PE 魔数 `4D 5A`、SHA-256 `53F9559E86D7A1203060560448023349EF9F658C5493DEF7EDEF85D4B8E9C420`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：未做真实文件对话框/GUI 点击验证；读取在 GPUI 异步回调中有界执行但不另起线程；不改变 JSON5 转换/拒绝语义、确认前零写入与规则应用/回滚能力。

## 55. 2026-12-28 W17 增量：本地 PAC 域名导入支持无尾 `||domain`（v0.8.0 后，未发布）

- PR [#116](https://github.com/SilkKirk/dev-sidecar-gpui/pull/116) 让 `parse_pac_domain_import` 接受常见 GFWList/ABP 的 `||domain`（无尾 `^`）与 `||domain^`，均生成精确域名 + `*.domain`；无尾形式按保守子集处理，不模拟 ABP URL 前缀/嵌入匹配。路径、`$` 选项、通配符、`@@` 例外、正则/IP/非法行仍跳过并计数，裸域名仍仅精确 host。新增 1 项 `ds-core` 测试覆盖两种形式与路径/选项跳过。
- 源码提交 `b45aad8477397a2b09673c0a0efee2556df1a421` 的 run [`52223899009`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52223899009) **全绿**：Windows `ds-core` **330 passed**、`ds-gpui` **15 passed**、文档测试 0；Ubuntu portable core **332 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `18021342614`，归档 826,664 字节）规范化对比无差异；`cargo-lock`（Artifact ID `18020583854`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18020134708`）静态核验 `19,986,432` 字节、PE 魔数 `4D 5A`、SHA-256 `10923B1CDE0B215CC1E07A3DD5DA2B2CF04A5B7DAAFD5B1C9A882AB08EE2DE83`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：仍只读预览、仅内存、不自动下载/更新或写系统设置，不是完整 ABP/GFWList 引擎；无尾形式不会匹配 ABP 可能覆盖的 `domain.<other>` 前缀型主机；未做真实线上样本下载或 GUI/浏览器 PAC 实机验证。

## 56. 2026-12-28 W03/W09 边界：`config.json5` 加载与保存前备份有界读取（v0.8.0 后，未发布）

- PR [#117](https://github.com/SilkKirk/dev-sidecar-gpui/pull/117) 新增 `MAX_CONFIG_FILE_BYTES`（8 MiB）与 `read_config_file_bounded`：`ConfigStore::load_or_init` 与 `save` 备份旧配置不再使用无界 `read_to_string`/`fs::read`，而是先确认普通文件、metadata 预检、以 `take(上限 + 1)` 有界读取后再校验。超限、非普通文件、非 UTF-8 或读取失败返回稳定错误；失败不覆盖原文件、不生成新的半写 `.bak`。新增 1 项 `ds-core` 测试覆盖超大 load/save、非法 UTF-8 与目录路径。
- 源码提交 `126791f98be1b904b07e0eaa533706b441838900` 的 run [`52227705934`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52227705934) **全绿**：Windows `ds-core` **331 passed**、`ds-gpui` **15 passed**、文档测试 0；Ubuntu portable core **333 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `18022587438`，归档 827,156 字节）仅 `config.rs`/`lib.rs` 有 rustfmt 差异，已回写；`cargo-lock`（Artifact ID `18022213220`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18023016725`）静态核验 `19,965,440` 字节、PE 魔数 `4D 5A`、SHA-256 `62E08B6BDD6024E6D303D0954413557E2A5E08798E41BFBD3522310A1748FA17`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：8 MiB 为固定上限；未做真实磁盘满/只读挂载/超大文件 GUI 实机测试；不新增配置字段或迁移逻辑，不改变 JSON5 解析、保存锁、原子写入与 UI 回滚路径。

## 57. 2026-12-28 W03/W04 边界：归属与补偿记录加载有界读取（v0.8.0 后，未发布）

- PR [#118](https://github.com/SilkKirk/dev-sidecar-gpui/pull/118) 新增 `MAX_SYSTEM_PROXY_STATE_BYTES`（1 MiB）与 `read_bounded_state`：`system_proxy/ownership.json` 与 `compensation.json` 加载改为缺失返回空、要求普通文件、metadata 预检大小、`take(上限 + 1)` 读取后再校验并校验 UTF-8；超限/非普通文件/读取失败/非 UTF-8 返回稳定错误且不覆盖或删除原记录证据。新增 1 项 `ds-core` 测试覆盖两类记录超 1 MiB、非法 UTF-8 与归属路径为目录。
- 源码提交 `3b40a1aee16e239a145f4a98a39923931fc1afdb` 的 run [`52231131055`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52231131055) **全绿**：Windows `ds-core` **332 passed**、`ds-gpui` **15 passed**、文档测试 0；Ubuntu portable core **334 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `18023628724`，归档 827,745 字节）规范化对比无差异；`cargo-lock`（Artifact ID `18023799017`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18023288936`）静态核验 `19,967,488` 字节、PE 魔数 `4D 5A`、SHA-256 `DFF10D0637CAA451D6F615B9AE85E31ABB3FB63B0BC928D25445ED53141FE62E`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：1 MiB 为私有状态 JSON 上限；不改变字段级校验、版本兼容、原子写入、补偿进度或平台后端语义；未做真实磁盘/权限异常实机测试。

## 58. 2026-12-28 W03/W06 边界：CA PEM 与提交意图读取有界校验（v0.8.0 后，未发布）

- PR [#119](https://github.com/SilkKirk/dev-sidecar-gpui/pull/119) 新增 `MAX_CA_PEM_FILE_BYTES`（1 MiB）与 `read_bounded_from_file`：`ensure` 的根证书/私钥与 `read_optional_private`（旧材料/回滚恢复比较）改为普通文件 + 1 MiB 有界读取与 UTF-8 校验；`root-ca-pair.intent.json` 保留 symlink_metadata 检查并用同一 helper 做 256 KiB 二次有界读取，检查后增长也拒绝。失败返回稳定错误并保留原证据。新增 1 项 `ds-core` 测试覆盖超限 PEM、非法 UTF-8 与目录路径。
- 源码提交 `1976bf5fc52bec3a493b353e0e99d574e01c2052` 的 run [`52239248998`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52239248998) **全绿**：Windows `ds-core` **333 passed**、`ds-gpui` **15 passed**、文档测试 0；Ubuntu portable core **335 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `18025694955`，归档 828,108 字节）仅 `ca.rs` 有 rustfmt 差异，已回写；`cargo-lock`（Artifact ID `18026358783`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18027531558`）静态核验 `19,970,048` 字节、PE 魔数 `4D 5A`、SHA-256 `87D757F75105AE0CBBCDAB47575E4E5EE0F2D9A56647C2BDA885A0A297B7D5FD`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：1 MiB PEM 与 256 KiB 提交意图上限；不改变 CA 生成/自校验、原子写入、提交意图格式/恢复、跨进程锁、certutil 与系统证书 store 语义；未做真实断电/文件系统竞争实机测试。

## 59. 2026-12-28 W03/W10 边界：工具链目标配置、快照与事务意图有界读取（v0.8.0 后，未发布）

- PR [#120](https://github.com/SilkKirk/dev-sidecar-gpui/pull/120) 新增 `MAX_TOOL_CONFIG_BYTES`（4 MiB）、`MAX_TOOL_STATE_BYTES`（64 MiB）与 `read_bounded_text`：目标配置（`.gitconfig`/`.npmrc`/pip INI/`.yarnrc`/`.yarnrc.yml`）、快照 `toolchain/<tool>.json` 与事务意图 `toolchain/<tool>.intent.json` 的读取要求普通文件、metadata 预检大小、`take(上限 + 1)` 二次校验并校验 UTF-8；缺失仍返回空，超限/非普通/读取失败/非 UTF-8 返回稳定错误并保留原文件。新增 1 项 `ds-core` 测试覆盖目标配置/快照/意图超限、非法 UTF-8 与目录路径。
- 源码提交 `347f0698754b1662026af73a80ce565f8b6482bd` 的 run [`52242573091`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52242573091) **全绿**：Windows `ds-core` **334 passed**、`ds-gpui` **15 passed**、文档测试 0；Ubuntu portable core **336 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `18027893257`，归档 828,857 字节）仅 `toolchain.rs` 有 rustfmt 差异，已回写；`cargo-lock`（Artifact ID `18028059858`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18028653054`）静态核验 `19,970,048` 字节、PE 魔数 `4D 5A`、SHA-256 `96204EBEAE7D56AA772AE1BAFCDDA793724BCE3E197F3C83BFF3F35DAC03D73A`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：4 MiB 目标配置与 64 MiB 快照/意图上限；不改变快照 v1/v2 兼容、事务意图/崩溃恢复、跨进程锁、冲突拒绝、原子写入、目标格式与 git 参数数组语义；未做真实用户工具配置/磁盘异常实机测试。

## 60. 2026-12-28 W04 增量：启动时工具链恢复与状态检查后台化（v0.8.0 后，未发布）

- PR [#121](https://github.com/SilkKirk/dev-sidecar-gpui/pull/121) 新增 `ToolchainCompletion::Startup` 与 `ds-toolchain-startup` 线程：`DevSidecarApp::new` 不再在 UI 线程同步执行 `recover_pending_all` 与 `inspect_all`，改由后台线程恢复遗留事务并检查状态，线程创建失败回退同步；UI tick 的 `handle_toolchain_completion` 应用状态并清除 `toolchain_loading`，恢复错误经 `toolchain_recovery_notice` 与既有错误提示合并；检查期间开发工具页显示提示且拒绝开发工具配置操作。新增 1 项 `ds-gpui` 纯逻辑测试覆盖提示合并/替换语义。
- 源码提交 `2e90e8533ac10b20327075db4996b12722a99ff3` 的 run [`52246291169`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52246291169) **全绿**：Windows `ds-core` **334 passed**、`ds-gpui` **16 passed**、文档测试 0；Ubuntu portable core **336 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `18030116469`，归档 829,376 字节）仅 `app.rs` 有 rustfmt 差异，已回写；`cargo-lock`（Artifact ID `18028664074`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18030121816`）静态核验 `19,980,800` 字节、PE 魔数 `4D 5A`、SHA-256 `09E245E49091A2F6682F06A367F1254BE389F09070ECBE6EDA887C5ADCE50FD7`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：未做真实 GUI 启动点击或崩溃事务实机验证；`recover_pending_all`/`inspect_all` 语义、跨进程锁、意图恢复与快照兼容不变，`Drop` 仍为尽力同步清理；无操作取消/共享总预算。

## 61. 2026-12-28 W04 增量：本地代理启动后台化（v0.8.0 后，未发布）

- PR [#122](https://github.com/SilkKirk/dev-sidecar-gpui/pull/122) 新增 `ProxyStartSlot` 与 `ds-proxy-start` 线程：`start_proxy` 不再在 UI 线程同步调用 `RunningProxy::start_with_router`，改由后台线程绑定监听、加载/生成 CA、创建 Tokio 运行时，结果由 UI tick 的 `handle_proxy_start_completion` 应用；线程创建失败立即报错且不启动代理。启动期间重复启动/停止与重新生成根证书被拒绝/提示，窗口关闭等待并在完成后按归属状态继续退出（不触发自动设置系统代理）；按钮显示“正在启动…”。新增 1 项 `ds-gpui` 纯逻辑测试覆盖启动成功/失败提示。初次 run `52252152851` 因 `SocketAddr` 误用 `as_str()` 编译失败，修复后 run `52252545300` 全绿；文档记录 run `52254080784` 暴露 Windows 并行测试临时目录撞名（两个 Git 测试共用 `.gitconfig`）的 flaky 失败，已为 8 个测试文件的时间戳临时目录追加进程内原子序号。
- 最终提交 `dd95ba9d278485edb72011c0ef4ef6ed9c140365` 的 run [`52259250811`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52259250811) **全绿**：Windows `ds-core` **334 passed**、`ds-gpui` **17 passed**、文档测试 0；Ubuntu portable core **336 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。此前 8 个测试文件的 rustfmt 差异已回写，最终 `formatted-source`（Artifact ID `18034309381`，归档 831,062 字节）规范化对比无差异；`cargo-lock`（Artifact ID `18036025417`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18034249991`）静态核验 `19,947,008` 字节、PE 魔数 `4D 5A`、SHA-256 `6E88039D2F1902B5FEE62084EBC2D1C296AF43D5714857656296507E286B2E22`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：未做真实 GUI 启动点击或端口占用实机验证；`RunningProxy` 自身语义与配置保存、规则热更新路径不变；启动期间不提供取消；无共享总预算。

## 62. 2026-12-28 W04 增量：系统代理写入顺序（v0.8.0 后，未发布）

- PR [#123](https://github.com/SilkKirk/dev-sidecar-gpui/pull/123) 统一系统代理“非活动字段先写、启用状态最后”的顺序：Windows `enable` 先写 `ProxyServer`/`ProxyOverride`（空 bypass 删除 `ProxyOverride`）最后写 `ProxyEnable=1`，`restore_original` 先恢复/删除 `ProxyServer`/`ProxyOverride` 最后恢复或删除 `ProxyEnable`，成功后才调用 WinINet 刷新；抽出纯流程函数 `windows_enable_fields`/`windows_restore_fields` 并在 Windows 与 Ubuntu CI 上覆盖有/无 bypass、启用/禁用/缺失原值、字段写入失败不触发激活等 4 项测试。macOS `enable` 先为全部启用服务写 HTTP/HTTPS 端点与绕过列表，再统一写 `-setwebproxystate`/`-setsecurewebproxystate`；`restore_original` 先恢复全部绕过列表与已启用端点，再统一恢复各服务状态，并新增端点写入失败时不发出 state 命令的测试；GNOME 仍最后写 `mode`。行为文档（AGENTS、SECURITY、CONFIGURATION、MIGRATION、README）同步，并修正 README 的旧同步措辞。
- 最终提交 `077af2d28a05e3ecaa088095f19c4adf4f722bea` 的 run [`52267419455`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52267419455) **全绿**：Windows `ds-core` **339 passed**、`ds-gpui` **17 passed**、文档测试 0；Ubuntu portable core **341 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。初次 run `52265556235` 因 Windows 平台模块未用 `super::` 调用父模块纯函数及 macOS 恢复测试期望未反映两阶段顺序而失败，修复后 run `52265945016` 全绿；`formatted-source` 两文件差异已回写，最终 `formatted-source`（Artifact ID `18037214137`，归档 832,476 字节）规范化对比无差异；`cargo-lock`（Artifact ID `18037189971`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18037874943`）静态核验 `19,945,984` 字节、PE 魔数 `4D 5A`、SHA-256 `01F14B8F9EB25A59BF5D09C9AA27E06AA7602CFD31E9D6C77BDF9EFDF591F82C`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：仅纯流程/fake-runner 测试，未在真实 Windows 注册表、macOS `networksetup` 或 GNOME `gsettings` 实机验证；平台多步写入仍不是单步原子事务，仅降低中途失败提前激活半更新端点的风险；不改变字段校验、归属/补偿格式、取消语义或共享总预算。

## 63. 2026-12-29 W04/W09 增量：退出判断等待后台任务并去掉 UI 线程工具链扫描（v0.8.0 后，未发布）

- PR [#124](https://github.com/SilkKirk/dev-sidecar-gpui/pull/124) 修复退出判断在 UI 线程同步 `inspect_all()` 且未等待在途后台操作：新增 `ExitBackground` 纯状态汇总系统代理启动对账、工具链启动检查、本地代理启动、恢复在途、系统代理动作在途与工具链动作在途；`begin_guarded_exit` 遇到任一阻塞时记录 `exit_requested` 并保持窗口，`continue_deferred_exit` 由相关完成回调继续退出并使用缓存 `toolchain_statuses` 与系统代理归属决定启动后台恢复或直接退出，不再在 UI 线程扫描工具链文件；恢复线程仍重新 `inspect_all`。`handle_toolchain_completion` 接收 `cx` 并在完成后继续延迟退出；`Drop` 直接调用 `clear_applied_toolchain_proxies_with`，不再额外刷新工具链状态。新增 1 项 `ds-gpui` 纯逻辑测试 `exit_waits_for_all_background_checks_and_actions`，并同步 AGENTS、SECURITY、README、MIGRATION。
- 最终提交 `4325f9211167e2329a7620abff98bd64318e6664` 的 run [`52429584959`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52429584959) **全绿**：Windows `ds-core` **339 passed**、`ds-gpui` **18 passed**、文档测试 0；Ubuntu portable core **341 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。`formatted-source`（Artifact ID `18105547822`，归档 832,887 字节）规范化对比无差异；`cargo-lock`（Artifact ID `18107105368`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18105548040`）静态核验 `19,943,936` 字节、PE 魔数 `4D 5A`、SHA-256 `C02A641FA2510160D42E7E09328599D1E4FA8DDED6031F9277EECE3E15BCE50C`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：仅纯逻辑测试，未做真实 GUI 关窗竞态实机验证；仅调整退出判断时机与数据来源，恢复执行、阻塞面板、取消退出与强制退出语义不变；`Drop` 仍为尽力同步清理，不替代正常退出路径的恢复确认；不新增操作取消或共享总预算。

## 64. 2026-12-29 W04 增量：系统代理操作协作取消（v0.8.0 后，未发布）

- PR [#125](https://github.com/SilkKirk/dev-sidecar-gpui/pull/125) 新增 core `SystemProxyOperationControl` 与 `begin_operation_control` 线程局部作用域：portable 在每条外部命令前经 `OperationBudget::remaining()` 检查取消，Windows 在写入/恢复每个 `ProxyServer`/`ProxyOverride`/`ProxyEnable` 字段前检查，取消后停止后续步骤；当前已运行命令/写入不会被打断。`enable_owned` 启用失败后的补偿/回滚在 `suppress_operation_cancel` 作用域内执行，取消不会阻止自身补偿。GPUI `SystemProxyUi` 保存活动取消控制，系统页在操作进行中显示“取消系统代理操作”按钮，后台线程绑定控制并回传 `cancelled`，完成提示对取消使用警告并提示检查/重试，不宣称已恢复。新增 Windows 取消停止激活/抑制恢复、抑制作用域恢复、portable 取消阻止命令 3 项 core 测试，及取消控制/单在途、取消/成功/失败通知 UI 测试；同步 AGENTS、SECURITY、CONFIGURATION、README。
- 最终提交 `1019051dbef275f8e2e42edbbf208b89b04218d5` 的 run [`52433732192`](https://github.com/SilkKirk/dev-sidecar-gpui/actions/runs/52433732192) **全绿**：Windows `ds-core` **342 passed**、`ds-gpui` **19 passed**、文档测试 0；Ubuntu portable core **344 passed**；release 构建、PE GUI 子系统/图标/版本校验（`Expected version = 0.8.0`）与上传成功。初次 run `52432497419` 全绿；`formatted-source` 的 `system_proxy.rs`、`app.rs` 差异已回写，最终 `formatted-source`（Artifact ID `18108835190`，归档 835,234 字节）规范化对比无差异；`cargo-lock`（Artifact ID `18108611456`，归档 42,561 字节）与仓库一致。Windows 可执行产物（Artifact ID `18107752631`）静态核验 `19,959,296` 字节、PE 魔数 `4D 5A`、SHA-256 `DE157127E9B0C229E8536C799AD8B273414AAB115831962820AE336B366E76DD`、`FileVersion/ProductVersion=0.8.0`，未在本机运行。
- 边界：协作取消只在命令/字段边界生效，运行中的子进程或注册表写入不会被打断；除启用失败补偿外，取消后已写入的部分字段可能需重试恢复；仅纯逻辑/fake 测试，未在真实 Windows 注册表、macOS/Linux 或 GUI 实机验证；不新增配置字段，不改变归属/补偿格式、退出等待与共享总预算。
