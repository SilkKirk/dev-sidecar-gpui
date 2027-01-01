# 安全说明

## 威胁模型

dev-sidecar-gpui 是一个**本地开发者代理**，不是面向不可信网络的加固安全网关。

- 只监听回环地址，默认 `127.0.0.1:31181`。当前版本没有代理认证或来源白名单，`Config::validate` 会拒绝 `0.0.0.0`、`::`、局域网或公网监听地址并给出可操作错误；不能通过手改配置把代理开放给同一网络中的其他设备。若未来支持非回环监听，必须先完成认证或来源过滤设计门。
- MITM 根证书的私钥保存在本机数据目录。能读取该私钥的本地程序可以伪造被你系统信任的站点证书。
- 代理会读取被拦截请求的 URL、主机、头与正文以完成转发。日志只记录主机、无查询串的路径、方法、动作、状态、耗时、字节数与错误文本，不记录头、Cookie、Authorization、查询串、正文或响应内容。
- 被重定向到第三方镜像的 URL、内容与流量对该第三方可见。不要在公共镜像上传凭据、私有仓库令牌或敏感数据。
- 代理没有沙箱、速率限制、上游 allowlist 或 TLS 客户端证书认证；因此本版本主动拒绝非回环监听。不要在操作系统层用端口转发或防火墙把回环监听暴露给公网或共享网络。

## 流量日志的保留、权限与失败可见性

- `logs/traffic.jsonl` 及轮转归档仍只包含既有的请求元数据（方法、主机、不含查询串的路径、动作、状态、耗时、字节数、规则 ID、时间及已脱敏错误文本），不新增头、Cookie、查询串、正文、响应体或原始 framing 值。`TrafficRecord` 的 JSONL 字段保持兼容；健康信息只保存在进程内存快照，不写进日志。
- `logs.max_file_bytes`（默认 16 MiB，允许 1024–1073741824）与 `logs.max_archived_files`（默认 4，允许 0–32）限制历史文件数量并通常约束单文件大小。活动文件非空且追加本行会超阈值时先轮转，完整 JSON 行不拆分；因此一条自身超阈值的记录可以独占活动文件直到下一次写入，不能声称磁盘占用一定是 `(N+1) × max_file_bytes` 的硬上限。`max_archived_files = 0` 时轮转先清空活动文件，仅保留最新一条所在文件。
- 写入、归档重命名/清理和权限收紧先由进程内按 `Stats` 实例的写入互斥序列执行，再在整个清理/轮转/追加/flush 阶段持有同目录私有 `traffic.jsonl.lock` 的独占 OS 文件锁（Rust 标准库 `File::try_lock`，Unix flock/Windows LockFileEx）；不同 `Stats` 句柄及协作的本应用进程共享同一日志路径时串行，避免交叉行或竞争轮转。锁等待最多 500 ms（5 ms 重试），锁错误/超时只使本次日志写入失败并进入健康状态，不阻塞代理主路径；锁文件 Unix 0600/Windows 受保护 DACL、不删除、句柄关闭释放。各实例 `seq` 仍独立，不保证跨实例全局唯一/单调；外部工具直接写日志、绕过锁或手工删除/替换锁文件不在保护内。正常并发不产生交叉/半行；磁盘满或真实 I/O 中断可能造成部分写或本次缺记录，必须通过健康状态视为不完整。
- 新活动文件在 Unix 从创建起为 0600；Windows 在写入敏感内容前使用仅所有者与 LocalSystem 的受保护 DACL。既有活动文件打开时也收紧权限，归档改名保留保护。应用不保证日志目录、系统备份、进程转储或用户手动复制文件/归档的访问控制。
- 写入/轮转失败不阻塞代理，内存统计继续；`log_write_failures` 累计失败，`last_log_error` 使流量页显示非阻断警告，后续成功写入清除 `last_log_error` 但保留累计次数。错误只包含路径级上下文和有界 OS 错误，不回显日志内容。自动化仅用目录占位、Unix 只读文件和人为持锁模拟失败及恢复；真实磁盘满、只读挂载、Windows ACL 拒绝和长时间运行仍由用户实机验证。

## 根证书

首次启动时自动生成：

```text
%USERPROFILE%\.dev-sidecar-gpui\ca\root-ca.crt   # 可公开的根证书
%USERPROFILE%\.dev-sidecar-gpui\ca\root-ca.key   # 私钥，绝不能分享
```

CA 根证书/私钥与回滚副本读取均要求普通文件并有 1 MiB 上限，提交意图读取有 256 KiB 上限（metadata + `take(上限+1)` 二次校验），超限/非普通/非 UTF-8 报错且保留原文件。算法为 ECDSA P-256，有效期 10 年，主题 Common Name 为 `DevSidecar Rust Local Root CA`。叶证书只会在某主机实际进入 MITM 时签发，只存在内存缓存，有效期 365 天；进入到期前 1 天的续签窗口后会重新签发。缓存最多保留 256 个主机条目，超出时淘汰最久未使用项，已建立连接持有的 `ServerConfig` 不受影响；不会为纯隧道主机签发证书。Windows 安装按钮通过有界执行器启动 `certutil` 流程并在后台等待其退出（变更命令 300 秒，超时会结束直接子进程；hashfile/store 查询 15 秒，stdout/stderr 持续排空且各保留 4 MiB 上限）；退出码为 0 时再运行 `certutil -hashfile <证书> SHA1` 取得证书 SHA-1，并运行 `certutil -user -store Root` 检查当前用户 Root 存储列表是否包含该完整 40 位十六进制指纹。只有精确命中才显示成功提示；未命中显示警告，核验命令失败或超时显示错误。该检查仅证明指纹出现在 store 列表中，不等同于验证系统策略、链构建或浏览器实际信任状态。应用不会自动移除旧根。Windows 也提供显式两步移除当前根证书信任：先在后台计算当前本地 `root-ca.crt` 的 SHA-1 指纹并只读核对当前用户 Root 列表是否包含它，只有包含时才进入待确认并显示完整指纹；用户点击确认后才调用 `certutil -user -delstore Root <40位SHA-1>`，执行前再次核对当前文件指纹，命令最多等待 300 秒，退出后重新列出 store 并核验该指纹已不存在才显示成功，仍存在为警告、失败为错误。该操作不删除本地证书文件、不静默清理其他证书或未知旧根，也不能代替系统策略/浏览器实际信任检查；安装、移除预览、待确认或移除运行中时拒绝重新生成或发起另一证书操作，运行中的移除不能从界面取消。其他平台只给出中性手动信任指引。重新生成根证书后，界面会警告先移除系统信任存储中的旧根。GPUI 启动 CA 准备与重新生成在后端线程执行（`ds-ca-init`/`ds-ca-reset`，UI tick 应用）；准备/重置期间拒绝并发证书操作，重新生成单在途并丢弃未知/过期结果，线程启动失败报错；Windows 安装/移除流程中的 `ensure` 也移入各自后台线程，非 Windows 安装提示分支的 `ensure` 同样后台执行（线程创建失败回退同步）；不改变证书存储与文件权限边界。

根证书与私钥的两文件提交使用私有提交意图 `ca/root-ca-pair.intent.json`（严格 JSON v1、上限 256 KiB），在替换任一目标前经共享私有原子写入器保存：记录上一证书/私钥的 SHA-256 或缺失状态，以及待提交的新证书和新私钥 PEM。意图含私钥副本，与 `root-ca.key` 同样按本机私密数据处理（Unix 从创建起 0600、Windows 受保护 DACL），提交完成或同步回滚成功后删除。下次 `CertificateAuthority::ensure`/`reset` 先验证意图中的新证书对：若目标文件等于新值或仍保持记录的上一值/缺失状态，则用私有原子写入补齐新证书/私钥并删除意图；若任一目标被外部改为既非上一状态也非新值，或意图损坏/版本不符/超限/不是普通文件，则报错并保留现有文件与意图证据，不覆盖也不删除。常规写入失败尝试恢复旧证书/私钥，只有两者均恢复成功才清理意图，否则保留以便下次恢复。`CertificateAuthority::ensure`/`reset` 在读取/恢复意图、读取常规根证书对或继续生成前持有 `ca/.operations.lock` 私有独占 OS 文件锁（标准库 `File::try_lock`；Unix 0600/Windows 受保护 DACL；最多等待 5 秒、10 ms 重试），超时/锁错误在任何 CA 文件修改前报错；持锁句柄在返回或 panic unwinding 时释放，进程退出/崩溃由 OS 释放，锁文件不删除。锁覆盖恢复/读取/生成/提交全过程，只防协作的本应用实例并发操作；不防外部工具绕过锁、删改锁/CA 文件或硬件损坏；UI 仍需阻止并发安装/重置且仅在代理停止时重置。测试用临时目录、进程内中断/持锁/双线程注入，未验证真实断电、磁盘硬件损坏或系统证书 store 原子性。

### Windows 安装

在“证书中心”点击 **安装到当前用户** 会启动：

```powershell
certutil -user -addstore Root "$env:USERPROFILE\.dev-sidecar-gpui\ca\root-ca.crt"
```

请在 Windows 弹出的安全警告中确认。只信任你确认来源的证书。安装后通常需要重启浏览器。

### Windows 移除

```powershell
certutil -user -delstore Root "<证书的 SHA-1 指纹或序列号>"
```

或在 `certmgr.msc` → **受信任的根证书颁发机构** → **证书** 中删除 `DevSidecar Rust Local Root CA`。在界面重新生成根证书前，应先移除旧证书，否则旧私钥仍被信任。

### macOS / Linux / Firefox

当前版本不会自动安装到这些平台。若手动信任，请使用系统证书管理器导入 `ca/root-ca.crt`；Firefox 使用自己的信任库，需要在设置中单独导入。系统代理在 Windows 上可用；macOS/Linux 已提供命令后端但尚未在目标平台实机验证。Linux GNOME 在归属仍匹配且完整六字段未变时恢复原设置；macOS 在归属仍匹配且启用服务、HTTP/HTTPS 状态与绕过列表完整一致时逐服务恢复原配置，服务列表变化时拒绝恢复。证书与代理核心本身是跨平台 Rust 代码。

- Windows 证书安装/移除的 addstore/delstore 与 hashfile/store 查询均通过有界执行器：变更命令 300 秒、只读查询 15 秒，超时结束直接子进程；stdin 为空、stdout/stderr 持续排空且各保留 4 MiB 上限。Root 列表输出被截断时报告“无法确认指纹”而不是判定不存在；命令失败/超时只影响该次证书流程并显示错误，不继续删除或声称成功。该边界不等于已终止继承管道的所有后代，真实 certutil/store 交互不在 CI 执行，仍由用户实机验证。

## 系统代理恢复

Windows 上应用通过 HKCU `Internet Settings` 写入 `ProxyEnable`、`ProxyServer`、`ProxyOverride` 并调用 WinINet 通知；写入与恢复顺序均为先 `ProxyServer`/`ProxyOverride`（空 bypass 为删除）后 `ProxyEnable`，中途字段失败不先激活半更新端点。`system_proxy.protocols` 默认 `http_and_https`（保持历史行为），可显式设为 `https_only` 只覆盖 HTTPS：Windows 写 `ProxyServer=https=endpoint`，macOS 仅设置 secure 端点并把 web 状态设为 `off`，GNOME 清空 HTTP host/port 并设置 HTTPS 字段。`auto_enable = true` 时启动成功会自动设置；停止代理、退出窗口时会尝试恢复。只应在应用自己设置过代理时自动恢复。应用在修改前会把当前写入的 endpoint 及 Windows 原 `ProxyEnable`/`ProxyServer`/`ProxyOverride` 值记录到本机 `<数据目录>/system_proxy/ownership.json`；原值可能包含用户此前手工配置的代理地址，应按本机私密数据处理。读取归属/补偿记录先确认普通文件并按 1 MiB 上限有界读取，超限、非普通文件或非 UTF-8 报错且保留证据。启用中途失败会尝试恢复原值，恢复成功才清除标记；正常关闭时要求系统代理仍启用、服务器等于记录 endpoint，且 v3 记录与后端观察到的完整受管字段一致才恢复原值；当前指向其他代理、ProxyEnable/ProxyServer/ProxyOverride、GNOME HTTP/HTTPS host/port、ignore-hosts、mode 或 macOS 任一启用服务的 HTTP/HTTPS 状态/端点/bypass 被外部改动、记录损坏时拒绝覆盖并保留快照。Windows 与 GNOME 的 bypass 启用前共用校验（最多 128 项、每项 1024 字节、拒绝控制字符，去首尾空白并丢弃空项）；该共享校验也在 `Config::validate` 中执行，非法 bypass 在配置加载/保存时即拒绝，不会等到启用系统代理才失败。状态读取失败属于“未知”而不是“未开启”：Windows 注册表、GNOME 键或 macOS `networksetup` 输出无法读取/解析时，UI 显示状态未知，归属判断不自动放行，恢复流程拒绝在被当作关闭的前提下覆盖或清理记录。空 `bypass` 会删除 `ProxyOverride`，避免旧绕过项残留；GNOME 空 bypass 保留原 `ignore-hosts`；macOS 空 bypass 对每个启用服务用 `-setproxybypassdomains ... Empty` 清除。旧版 v1 记录与无观察的旧 macOS 记录仍只关闭为直连；v2 记录无 `applied` 时仍兼容端点匹配，无法检测未观察字段。v3 记录包含后端原始观察快照（可能重复原代理地址），使用同目录私有临时文件提交，Unix 从创建起为 0600，Windows 使用受保护 DACL；替换前先完成临时文件同步，失败不删除现有记录。归属快照按字段限长：Windows `ProxyServer` 最多 8 KiB、`ProxyOverride`（原值与 `applied`）最多 256 KiB，均拒绝控制字符；旧版 dev-sidecar 约 19 KiB 的 `ProxyOverride` 与配置允许的最大 bypass 列表仍可保存、加载与恢复。启用失败且归属记录带 `applied` 时，在尝试回滚前另以共享私有原子写入器保存 `system_proxy/compensation.json`（严格 JSON v1、`deny_unknown_fields`、Unix 0600/Windows 受保护 DACL），记录原值/应用后快照、已核验等于原值的字段标签与固定原因类别；恢复时逐字段比较，字段既非原值也非 `applied` 即视为外部冲突并拒绝覆盖、保留补偿与归属记录、只报告字段标签（不回显值）；全部字段等于原值才清理记录，仍有待恢复字段则保存进度供重试。`enable_owned`/`disable_owned` 与启动对账先处理遗留补偿记录；损坏、未知版本、平台不一致或字段越界一律报错并原样保留证据。
macOS / Linux GNOME 的配置后端（阶段 5.1 首增量）仍未在目标平台实机验证：

- macOS 只用参数数组调用 `networksetup`，枚举 `-listallnetworkservices` 中未禁用的服务并设置 HTTP/HTTPS 手动代理及原生绕过域列表（先写全部启用服务的端点与绕过列表，再统一切换各服务 HTTP/HTTPS 状态；恢复同样先端点/绕过后状态）；仅 HTTPS 时不写 web 端点、只写 secure 端点并把 web 状态设为 off（关闭后的 web 端点快照为空）；`status()` 读取每个启用服务的 HTTP/HTTPS 状态与绕过列表并返回完整 `observed`，启用前保存逐服务快照（启用状态、端点、bypass，忽略 `*` 禁用服务），启用认证的代理拒绝自动捕获/恢复，正常归属关闭或启用失败时恢复原配置；服务列表变化时拒绝恢复。关闭配置时对全部这些服务尝试关闭代理状态，若某一命令失败会继续尝试其余服务后返回错误。此范围可能包含当前未连接但未禁用的网络服务；不请求管理员权限，系统授权限制/失败会作为错误显示。
- Linux 首版仅调用当前用户 GNOME `gsettings` 读写 `org.gnome.system.proxy` 的 `mode`/`ignore-hosts` 与 HTTP/HTTPS `host`/`port`；`mode=manual` 最后写入以降低部分失败激活风险。仅 HTTPS 时把 HTTP host 置空、port 置 0，避免 manual 模式继续使用旧 HTTP 代理；启用前读取全部六个原键并校验，实际变更失败时尝试恢复原值；正常归属关闭时恢复原 `ignore-hosts`、HTTP/HTTPS host/port，最后恢复 mode。原生无快照的 `disable()` 仍只把模式设为 `none`。`status()` 对非 manual 模式仍读取并校验六字段返回完整 `observed`，但顶层 `enabled=false`/`server=None`，不会被视为本应用已启用的归属而自动恢复。不修改 KDE、环境变量或系统级配置；启动时按 `XDG_CURRENT_DESKTOP`/`XDG_SESSION_DESKTOP`/`DESKTOP_SESSION`/`GNOME_DESKTOP_SESSION_ID` 识别 GNOME 会话，非 GNOME 桌面不声明支持且不执行 `gsettings`；缺少 `gsettings`/schema 时返回可操作错误。
- 两个 Unix 后端都不经过 shell、不使用 `sudo`、不写注册表/文件，只启动固定程序并传递受校验参数。代理地址仅允许 ASCII 主机名/IP 与有效端口（IPv6 方括号）；绕过项去首尾空白并拒绝控制字符/超限，按平台原生语法传递，Windows 风格 `127.*`/`<local>` 不保证在目标平台生效。
- macOS 在归属仍匹配时按启用网络服务保存 HTTP/HTTPS 启用状态、端点与绕过列表并逐项恢复，空绕过列表用 `Empty` 清除；任一启用服务、字段或网络服务列表被外部改动、或原代理启用认证时拒绝覆盖并保留归属记录。仍不滚动回滚已部分写入的服务；恢复失败会报告错误并保留标记，用户应手动检查系统代理设置，macOS 应用崩溃后也可在系统设置中关闭代理。Linux 仅当 ownership 快照保存了全部六个 GNOME 原字段且实时状态 enabled/server 匹配 endpoint；v3 记录还要求实时 `mode=manual` 观察到的 HTTP/HTTPS host/port、ignore-hosts 与记录 `applied` 完全一致，因此外部修改 HTTPS 或绕过列表会拒绝恢复覆盖并保留记录；旧 v2/无观察记录仍只按端点判断；`status()` 非 manual 虽返回完整 `observed`，但顶层 `enabled=false`，不满足归属匹配。任一步恢复失败会返回错误并保留归属标记，但前序字段可能已部分变化，不保证自动回滚；具备完整观察时会在恢复开始前保存补偿记录以便逐字段重试，旧记录缺少完整观察或补偿写入失败时仍需手动核对。用户仍应手动检查 GNOME/macOS 设置。Linux GNOME、macOS 快照与所有平台的原归属记录都可能含原代理地址，按本机私密数据处理。真实命令执行器将 stdin 置空，用独立线程排空 stdout/stderr 并各自仅保留最多 64 KiB 前缀，20 ms（且不超过超时/4）轮询 `try_wait`，单条命令超过 15 秒会 kill/wait 直接子进程并返回错误；超时/等待错误不 join 输出线程，后代进程可能继承管道而继续存活，这不是进程树终止保证。portable 多命令操作共享 60 秒总预算（每条命令超时取 `min(15 秒, 剩余预算)`，预算耗尽在启动后续命令前报错，不适用于 Windows 注册表路径），这不等同于可中断正在运行的子进程；系统代理操作支持协作取消（`SystemProxyOperationControl`/`begin_operation_control`）：portable 在每条命令前、Windows 在每个注册表字段写入前检查取消并停止后续步骤，当前已运行的子进程或写入不会被打断，已写入字段可能需重试恢复；启用失败后的补偿/回滚在抑制取消的作用域内执行；只有检查点实际返回 `OperationCancelled` 才显示取消警告，晚到的请求不改变已完成的结果，也不会掩盖权限或回滚错误。通过完整归属比对后，恢复开始前先保存 v1 补偿记录（初值 `reason = "restore_failed"`），成功后清理；恢复过程中取消会把记录更新为 `reason = "restore_cancelled"`。重试时只接受原值和应用值，发现冲突则保留证据、拒绝覆盖。旧记录缺少完整观察或补偿写入失败时仍需手动核对。GPUI 的设为/恢复操作与状态刷新在后台线程执行（同一时刻至多一个在途操作、只应用最新一次状态读取，旧结果丢弃），停止代理/退出/重试恢复也在后台线程执行（同一时刻至多一个恢复在途，成功后才退出、失败显示阻塞面板；取消退出后该次恢复完成也不自动退出），启动对账也在后台线程执行（线程启动失败才回退同步），读取期间启停代理、系统代理操作与退出会等待；开发工具配置操作（应用代理、切换包源、恢复）也在后台线程执行并由 UI tick 应用结果（同一时刻至多一个在途操作，过期结果丢弃，线程启动失败报错并释放操作槽）；本地代理启动（绑定监听、加载/生成 CA、创建 Tokio 运行时）在后台线程 `ds-proxy-start` 执行并由 UI tick 应用结果，启动期间停止代理、重新生成证书与窗口关闭等待或提示稍候，线程创建失败报错且不启动代理；且尚未在 macOS/Linux 实机验证。
- CI 仅用内存 fake runner 测试命令构造、解析与错误传播，不执行真实 `networksetup`/`gsettings`；真实权限、输出格式、多服务与网络生效由目标平台用户实机验证。其他 Unix 目标仍报告不支持并提示手动配置。

如果应用崩溃、进程被强制结束或 Windows 在代理开启时关机，系统代理可能仍指向未监听的端口，表现为无法上网。恢复方法：

1. 重新打开应用并点击 **恢复原配置**；或
2. Windows 设置 → 网络和 Internet → 代理 → 关闭“使用代理服务器”；或
3. 以当前用户运行 `reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings" /v ProxyEnable /t REG_DWORD /d 0 /f`，然后在 Internet 选项中刷新。

本项目不修改 WinHTTP 机器级代理，也不接管其他代理软件（如 Clash）的设置；与其他代理同时使用时请自行避免冲突。

## 开发工具配置与快照（代理与包源）

“开发工具”页对 Git、npm、pip、Yarn Classic、Yarn Berry 的改动是显式的用户级配置写入，不是启动时的隐式副作用：

- 代理键只在用户点击代理“应用”且本地代理正在运行时写入对应工具的默认用户级配置文件（Git、npm、pip、Yarn Classic 的 `~/.yarnrc`、Yarn Berry 的 `~/.yarnrc.yml`）。Git 还可按配置 `toolchain.git_no_proxy` 中经校验的精确主机或组件级 `*` 模式，仅在用户主目录 `.gitconfig` 追加空的 `http.<url>.proxy` 覆盖；不读取或修改项目 `.git/config`，不写环境变量。npm/pip 以及 Yarn Classic/Yarn Berry 包源预设则由用户显式点击切换，不要求代理运行；Yarn Classic 只写 `registry`（复用 npm 预设），Yarn Berry 只写用户主目录 `.yarnrc.yml` 顶层 `npmRegistryServer`（复用 npm 预设），不写其他 Yarn 键，不生成 Yarn 环境变量片段；Classic 不适用于 Berry `.yarnrc.yml`，本应用不修改可能覆盖用户级设置的项目级 `.yarnrc.yml`。二者都不会写项目文件、系统环境变量或 Windows 注册表，也不会修改工具信任库。
- 包源临时环境片段（阶段 5.4 安全导出）只生成并复制文本：不落盘、不执行 shell、不写当前用户/系统环境变量、不写注册表，也不改变持久包源配置。生成入口只接受 npm/pip/Yarn Classic/Yarn Berry（Git 拒绝），URL 必须通过 HTTPS、无内嵌凭据、无查询串/片段及无空白/控制字符校验，并进一步限定 ASCII 安全字符 `[A-Za-z0-9:/._~+-]` 和 2048 字节上限；PowerShell 使用单引号赋值、cmd 使用 `set "VAR=..."`、POSIX shell 使用 `export VAR='...'` 并对值中单引号作 `'\''` 转义（当前 ASCII 白名单已拒绝引号，转义为纵深防御），仅输出 `NPM_CONFIG_REGISTRY`、`PIP_INDEX_URL`、`npm_config_registry` 或 `YARN_NPM_REGISTRY_SERVER`，不含代理变量或任意命令。界面只在 Applied 的 `applied_source`（或官方默认）及 NotApplied 中可精确识别的内置预设/官方默认时显示；Modified、Invalid 或含隐藏部分/自定义 `observed_source` 不生成，且脱敏展示文本绝不作为片段输入。按钮只写剪贴板并提示仅当前 shell 生效；应用不读取剪贴板、不记录片段/URL 到流量日志。持久环境变量自动化的设计门 [RFC 5.4](RFC-5.4-ENV-AUTOMATION.md) 结论为暂缓实现（No-Go for now），仍未实现；不得把此安全导出描述为自动设置或回滚环境。若未来另开实现，仅可评估 Windows 当前用户两个固定变量，必须保留敏感原文快照、冲突拒绝、部分失败回滚与 fake backend 测试，不得由测试或开发机修改真实用户环境/注册表或广播。
- 代理设置不会关闭 `http.sslVerify`、`strict-ssl` 或其他 TLS 证书校验，也不会因代理操作自动新增软件源/镜像。Yarn Classic 不关闭 TLS 或改其他键，Yarn Berry 同理且项目级 rc 仍可能覆盖代理/包源设置。npm/pip/Yarn 包源切换只接受 HTTPS URL（拒绝内嵌凭据、查询串、片段与控制字符）：npm 只写 `registry`，pip 只写 `[global] index-url`，Yarn Classic 只写 `registry`、Yarn Berry 只写顶层 `npmRegistryServer`；不会改 `strict-ssl`、`cafile`、`trusted-host`、`extra-index-url`、`@scope:registry` 等其他键。用户保留的额外源/信任设置仍生效，应自行审计。
- 内置包源预设指向 npm 官方 registry、npmmirror、腾讯云、华为云，以及 PyPI 官方、清华、阿里云、腾讯云、华为云镜像；预设表集中在 `ds-core` 并用测试校验 URL 格式/唯一性与临时片段安全。第三方镜像会看到你的包名、请求元数据与公网 IP，可能滞后、不可用或改变内容呈现；本应用不探测其可用性，也不验证包签名/哈希，完整性校验仍由 npm/pip/Yarn 等客户端完成。HTTPS 保护传输不等于对镜像内容背书。
- 应用前的配置原文保存在 `%USERPROFILE%\.dev-sidecar-gpui\toolchain\*.json`（或 `DEVSIDECAR_HOME` 指定的数据目录）。v2 快照记录代理 URL 与/或包源 URL，并可自动读取旧 v1 代理快照；快照包含原有代理地址中的用户名、密码、令牌或手工配置的自定义源。读取目标配置、快照与事务意图要求普通文件并有界读取（目标配置 4 MiB、快照/意图 64 MiB），超限、非普通文件或非 UTF-8 拒绝且保留证据。它们与根证书私钥同属本机敏感数据：不要提交到仓库、粘贴到 issue 或分享整个数据目录。应用/恢复/清理的完整读-检查-写事务使用 `toolchain/.operations.lock` 跨进程文件锁串行化协作的本应用实例（锁文件经共享私有锁原语创建：Unix 从创建起 0600、Windows 受保护 DACL）；快照与 CA 材料、配置/备份、系统代理归属共用私有写入器：同目录唯一临时文件、Unix 从创建起 0600（目录同步尽力而为）、同步后原子替换、失败清理临时文件并保留旧版。Windows 临时文件在写入敏感内容前设置受保护 DACL，仅保留当前对象所有者与 LocalSystem 的完全访问，不继承其他普通用户/组权限；工具链目标配置写前临时文件在 Unix 从创建起 0600、新建目标为 0600、已有目标替换前恢复原权限（不修改其 ACL）；这不是跨平台加密或对已泄露数据的保护，仍不能分享整个数据目录。Git 目标写入/清理调用 `git config --file` 经有界执行器（stdin 置空、stdout/stderr 独立线程排空且各保留 1 MiB 前缀、单次 15 秒超时 kill/wait 直接子进程并报错），不会永久占用操作锁或阻塞后台线程；未终止 Git 派生后代进程。
- 工具链跨文件事务的待完成意图位于 `toolchain/<tool>.intent.json`，含操作前目标内容、首次原文基线与 Git no-proxy 主机模式列表，和快照同属敏感本机数据，使用相同共享私有原子写入器及 Unix 0600/Windows 受保护 DACL；成功恢复或提交后删除。目标文件（Git/npm/pip/Yarn Classic/Yarn Berry 用户配置）不是本应用私有文件，原子替换只保留其既有权限，不收紧或放宽 ACL。恢复按目标哈希判断：预期新内容则补齐/清理快照，操作前内容则只清意图，其他内容原样保留目标、快照和意图证据并报告外部冲突，不覆盖外部修改。启动恢复在后台线程（`ds-toolchain-startup`，线程创建失败回退同步）执行并在 UI tick 应用结果，只完成或撤销用户先前明确发起的操作，不自动应用新设置；`inspect` 只读并对待完成/损坏意图显示 Invalid。该机制不保证断电或硬件损坏下的绝对持久性，也不防止其他工具并发修改同一配置；真实 Git/npm/pip/Yarn Classic/Yarn Berry 与 GUI 启动交互仍需用户实机验证。
- 开发工具卡片的 `observed_source` 只读解析当前 `.npmrc`、pip、Yarn Classic `registry` 与 Yarn Berry 顶层 `npmRegistryServer` 配置用于展示：仅保留 HTTP(S) URL 的 scheme、主机、端口与路径，内嵌凭据、查询串、片段固定脱敏为提示文字；非 HTTP(S)、环境变量占位或无法解析的值不展示原值。此过程只在内存中解析当前文件，不新增快照、日志或网络访问，也不改变原文件；原文件里的凭据仍可能存在且仍需保护。`observed_source` 与 `applied_source` 分开显示，避免把用户手工配置误认为本应用写入。
- 手动恢复、自动清除代理以及新的代理/包源写入都要求当前配置文件仍与本应用写入的内容完全一致；若文件在应用后被外部修改，只会报告冲突、保留原文件并提示检查，不会覆盖用户新增的凭据、作用域源或其他工具设置。保留的 `extra-index-url`/`trusted-host` 或作用域 registry 仍生效，所以安全审计仍是用户责任。
- 正常停止代理或退出应用时只自动清除本应用写入的本地代理键，不自动撤销显式包源。若同时应用了包源，`clear_proxy` 从首次原文重建仅含包源受管键的内容：这会把代理键恢复到用户原有设置（或移除）而保留镜像；原始快照继续保留，状态仍为已应用包源。仅点击“恢复应用前配置”才会把整个文件还原到首次操作前并删除快照。没有包源的代理配置清理会直接还原原文。清理失败会在界面提示；若文件被外部修改则不清理。
- 包源一旦显式应用就是持久设置，应用退出或被强制结束不会撤销它，直到用户手动恢复。异常退出（崩溃、强制结束）还可能留下指向 `127.0.0.1:31181` 的代理键；重新打开应用后清除代理，或手工删除对应 `http.proxy`/`https.proxy`、`proxy`/`https-proxy`（Yarn Classic 位于 `~/.yarnrc`，Yarn Berry 位于 `~/.yarnrc.yml`）；Git no-proxy 对应的空值 URL 覆盖也由清除/恢复箭头处理，手工处理时需同时移除 `http.<url>.proxy` 空值项；如需撤销包源则恢复原文，或手工删除 `registry`、`npmRegistryServer`、`[global] index-url`。应用不会在未确认文件归属时自动覆盖它们。

当前只跟随默认用户配置路径（非 Windows 的 pip 位置会读取 `XDG_CONFIG_HOME`），不读取 `GIT_CONFIG_GLOBAL`、`NPM_CONFIG_USERCONFIG`、`PIP_CONFIG_FILE` 等环境变量指定的替代文件；若你通过这些变量使用其他配置，应手工配置代理，不要依赖本页的状态判断。

## 网络诊断的外部请求

“网络诊断”页是显式、只读的用户操作，不是后台连通性监控：

- 只有点击“开始 GitHub 诊断”才会发起请求。目标固定为 `github.com:443`，DoH 端点固定为地区优先、国际回退的列表：`dns.alidns.com`、`doh.pub`、`doh.360.cn`、`dns.google`、`cloudflare-dns.com`；界面不提供任意主机、IP 或端口输入，因此不能被用作通用端口扫描器。按顺序尝试，首个成功即停止，因此通常只有前面失败/成功的部分服务会收到请求；它们都可能看到本机公网 IP 与对固定 `github.com` 的解析时间。
- 探测使用独立连接，不经过本应用的 HTTP 代理，不携带本地规则、系统代理配置、Cookie、认证头、请求体或流量日志内容。DoH 查询只包含固定的 `github.com` 主机名；DoH 服务商仍能看到发起查询的本机公网 IP 与解析时间。
- DoH 和 GitHub 的 TLS 均使用内置 `webpki-roots` 可信根校验证书，没有关闭校验的选项。任何 TLS 失败会显示为失败，不会退回明文 HTTP。
- 系统 DNS 使用操作系统解析器；DoH 结果与系统结果仅在内存中合并用于本次诊断。应用不会写 hosts、修改 DNS、系统代理、注册表、防火墙或规则，也不会根据结果自动切换上游。TCP 可达的最多 4 个候选按建连耗时依次进行有界的 TLS 握手与最小 `HEAD /`，每个候选分别记录结果；TCP 最快但 TLS/HTTP 失败的候选不会遮蔽其他可用候选，每步仍独立受超时限制并使用可信根与固定 SNI。
- 诊断报告只保存在本次进程内存，不写入 `traffic.jsonl` 或配置文件。界面会显示解析到的 IP、端口 443 的连接耗时、逐候选 TLS/HTTP 结果和错误文本，这些是网络元数据，不是用户流量内容。
- 诊断通过只表示本次对各层的观测成功，不代表 GitHub 服务可用性承诺，也不会自动修复代理规则或证书信任问题。

## DNS 优选与用户态上游路由（`dns_routing`）

这是与只读网络诊断分开的显式 opt-in 功能，默认 `dns_routing.enabled = false`、`dns_routing.auto_refresh = false`，安装和启动不产生外部探测，也不会修改系统 DNS、hosts、注册表、浏览器设置或系统代理。它只影响本进程代理自身对配置的公开域名白名单目标的上游连接：

- 默认目标为 `github.com`、`api.github.com`、`github.githubassets.com`、`avatars.githubusercontent.com`、`raw.githubusercontent.com`、`objects.githubusercontent.com`、`codeload.github.com`（端口 443）。可通过 `dns_routing.targets` 配置最多 16 个公开 DNS 域名；校验拒绝空列表、重复项、IP 字面量、单标签域名、空/超长标签、非 ASCII/非法字符，以及 `.localhost`/`.local`/`.internal`/`.lan`/`.home.arpa`/`.arpa`/`.invalid`/`.test`/`.example` 等本地或保留后缀，端口固定 443；UI 只展示和探测当前配置的目标，不接受任意 IP、端口、URL 或通配符。每个目标使用与诊断相同的 5 个内置 DoH 解析器（地区优先、国际回退）和系统 DNS；先取首个成功解析器的 A 记录并叠加系统 DNS，候选去重、IPv4 优先、各来源共享最多 4 个候选的总额度。只有这些候选全部未通过校验且额度未满时，才继续按同一顺序查询后续解析器并用剩余额度补测其不同地址；任一候选通过校验即停止后续查询，避免对同一目标无界探测或额外暴露解析请求。每个候选分别做有超时的 TCP 与 TLS 校验，TLS 使用 `webpki-roots` 与原始目标 SNI；TLS 成功后还在同一连接上发送带原目标 Host 的最小 HTTP/1.1 `HEAD /`（无 Cookie/认证/规则/查询串，只读有界响应头），必须收到 2xx–5xx 最终响应头才视为可应用。这样可排除“TCP 可连、TLS 可握手但不回 HTTP 包”的候选；任何阶段失败都不会被当作可应用候选。存在多个解析器成功返回不同地址时，报告摘要会同时列出这些解析器。
- 只有点击“测速”才手动触发一轮白名单探测。测速结果只保存在本次进程内存：每个目标最多保留一份报告，记录时间戳、候选 IP/延迟/错误、TLS 与 HTTP 响应校验结果，30 分钟后视为过期，不写入配置或 `traffic.jsonl`。界面可显示这些网络元数据。已应用路由也记录验证时间，超过 30 分钟后 `route_for` 与快照都不再返回它，代理自动使用系统 DNS。
- “应用最快 IP”只在 `dns_routing.enabled = true` 且存在未过期、同时通过 TLS 与 HTTP 响应校验的结果时，把每个白名单目标已校验候选里 TLS 延迟最小的 IP 写入内存路由表；不把仅 TCP 可达、TLS 成功但 HTTP 超时/失败或未测通的候选标为已应用。点击“恢复系统 DNS”或关闭路由开关会清空内存路由表；重启应用后路由表默认为空。
- 只有原始请求主机命中白名单、且规则没有用 `rewrite_host` 改写上游主机/端口/SNI 时，代理才把 TCP 连接目标换成该 IP；客户端看到的 Host 与出站 TLS 的 ServerName 仍为原目标主机，证书继续按原主机名和现有 `verify_upstream_tls` 设置校验，不降低校验级别，不跟随到镜像或改写后的主机。路由命中时该次请求不使用上游 keep-alive 空闲池，避免跨 IP 复用。
- 选定 IP 的 TCP 连接失败/超时，或 MITM 上游 TLS 握手/证书校验失败时，代理立即淘汰该 IP 并记录可见的回退事件，然后用系统 DNS 透明重试一次；系统 DNS 重试也失败时返回原有 502/504。对不透明 `CONNECT` 隧道，代理看不到隧道内的 TLS 证书；若隧道在建立后中断，只淘汰该路由供后续连接回退系统 DNS，不重放已经开始传输的隧道。
- 只有在 `dns_routing.enabled = true`、`dns_routing.auto_refresh = true` 且本地代理正在运行时，后台任务才按 `refresh_interval_secs`（默认 900，允许 60–86400）对白名单做有界探测。单步超时 `probe_timeout_ms` 默认 3000（允许 500–10000），目标并发 `max_concurrent_targets` 默认 2（允许 1–4）。自动刷新更新测速缓存并维护用户已手动应用过的目标，不会替用户自动应用从未点击过“应用最快 IP”的目标；重启应用后不会恢复上一进程的内存路由或授权。用户成功应用时为本轮通过校验的目标记录授权意图；连接失败淘汰、自动刷新撤下或整轮探测失败只撤下活动路由而保留该意图，后续刷新重新找到通过 TLS 与 HTTP 校验的候选时会自动应用回这些目标，界面回退提示相应改为“等待自动恢复”。点击“恢复系统 DNS”、关闭路由开关或再次手动应用但未包含某目标时，会清除该目标（或全部目标）的意图，之后的自动刷新不得再自动应用。若新报告对某已授权目标没有同时通过 TLS 与 HTTP 的候选、整轮探测失败或未返回该目标结果，立即撤下该目标活动路由并记录可见回退事件；整轮失败时撤下全部活动路由，避免把过期/未验证 IP 显示为仍可用，已授权目标保留到后续刷新重试。关闭任一开关、停止代理或退出应用会取消等待中的刷新并丢弃在途探测结果。
- 风险与限制：DoH 服务会看到对已配置白名单主机的 A/AAAA 查询与本机公网 IP（每个解析器并行查询 A 与 AAAA，共两次 HTTPS 请求）；测速时目标 IP 会收到最小 `HEAD /` 请求（仅带固定 Host 与探测 User-Agent，不携带用户流量）。配置白名单本身不会触发探测，仍需用户点击“测速”或显式开启自动刷新；目标必须是公开 DNS 域名，不能是 IP 或本地/保留域名，避免成为内网扫描器。自动刷新是用户显式开启的周期性外部请求；首个解析器候选全部失败时可能在单次探测中额外查询后续 DoH 解析器，但总候选探测数仍不超过 4。HTTP 校验通过也不保证后续大流量稳定，选中的 IP 仍可能被干扰或失效，路由失败会回退但可能表现为一次请求先等待到超时；自动恢复只发生在下一次按配置间隔执行的自动刷新取得可用候选之后（默认间隔 900 秒），期间可手动点击“测速”再“应用最快 IP”，且若所有候选都不可达仍只能使用系统 DNS。TLS 证书校验保持开启，因此错误 IP 不能冒充目标站点。该功能不是 VPN、不提供加密出口，也不能绕过对整条直连路径的封锁。

## 请求体上限与 HTTP 帧边界

- 普通 HTTP 转发以及命中规则的 HTTPS 解密请求都执行相同的请求体规则。`max_request_body_bytes`（默认 32 MiB）限制解码后的实际正文；`Transfer-Encoding: chunked` 在流式读取每个分块时检查累计字节数，超限立即返回 400，不连接上游、不把超限数据继续转发。
- 为降低请求走私/歧义风险，同时出现 `Transfer-Encoding: chunked` 与 `Content-Length` 时直接拒绝；只有一个精确的 `chunked` 编码才接受，其他未知/多层编码拒绝；冲突的 `Content-Length` 拒绝。分块长度仅接受 ASCII 十六进制，数据块后必须紧跟 CRLF，长度行/trailer 长度和提前 EOF 都有显式上限或错误。
- 分块扩展只用于解析边界，内容被忽略；trailer 会被有界读取但不转发。上游请求移除 `Transfer-Encoding`、`Trailer`、`Expect` 和原 `Content-Length`，再按解码后的字节数重写 `Content-Length` 并附上正文，避免上游按错误帧长解释。
- 默认 `server.stream_request_body = false` 时，请求体整块缓冲在内存中，每个请求体最多 32 MiB（另加有限解析开销）。非流式缓冲并发由 `server.max_concurrent_buffered_request_bodies`（默认 8，允许 1–64）限制：声明 `Content-Length`/`Transfer-Encoding` 的转发请求在读取正文前取许可，额满返回 503/Failed 且不读正文、不连上游；正文发送完成或失败并读完首段响应后释放并丢弃原缓冲与发送副本，保守最坏约 `2 × 32 MiB × 8 = 512 MiB`（另加解析/头开销）。`server.max_connections`（默认 512，允许 1–4096）限制同时存在的客户端连接总数；超限连接不创建处理任务，只尝试写 `503 Service Unavailable` 并关闭。该上限覆盖握手、空闲、普通请求与 CONNECT 隧道；每目标并发另由 `server.max_concurrent_per_target`（默认 32，允许 1–512）限制，键含协议、规范化上游主机、端口与 HTTPS/WSS 的有效 SNI（`rewrite_host.sni` 或上游主机），按在途 HTTP 交换、WebSocket 隧道或不透明 CONNECT 隧道计数：本地 Redirect/Block/Mock 不占额度，MITM 外层 CONNECT 不单独计数而按内层每个请求的实际目标计数，上游池空闲连接不计；在读取/转发请求体、连接上游或写成功响应头前非排队取许可，超限返回 503/Failed，结束或失败自动释放，不构成隧道总寿命限制。全进程请求速率由 `server.max_requests_per_second`（默认 1000 次/秒，0 可关闭，允许 0–100000；突发容量等于速率）令牌桶限制，超限在规则/上游前返回 429/Failed，不排队、不重试；普通转发响应体流式中继与流式请求体上传另受 `server.transfer_total_timeout_ms`（默认 300000 ms，允许 100–86400000）总墙钟预算约束，持续滴速也不能无限占用，耗尽时记 Failed 并关闭；本地响应已有整次完成超时；不透明 CONNECT 与已确认 WebSocket `101` 隧道默认不设总寿命，可选 `server.tunnel_total_timeout_secs`（默认 `0` 关闭，允许 `0` 或 `1..=86400` 秒）从隧道建立起一次性限制，活动不延长；不透明 CONNECT 另有可选 `server.opaque_connect_idle_timeout_secs`（默认 `0` 关闭，允许 `0` 或 `1..=3600` 秒）按双向无原始字节活动重置。两者仅作用于隧道建立后的中继，不替代 `default_timeout_ms` 或 `transfer_total_timeout_ms`。普通转发请求从进入请求处理起共享 `transfer_total_timeout_ms` 截止，各阶段 I/O 使用 `min(default_timeout_ms, 剩余总预算)`，预算耗尽后不再以完整单次超时重试或继续（流式请求体上传整体由剩余预算包裹，总预算耗尽映射 504/Failed；内部单次空闲读仍用 `default_timeout_ms` 并映射 400/Failed）；本地状态/错误响应仍以 `default_timeout_ms` 为整次完成上限。流式上传还受 `server.max_concurrent_stream_uploads`（默认 4，允许 1–64）约束，额满在发送 100/连接上游前返回 503 并记 Failed，额度仅覆盖正文转发；等待首个请求头读取、普通转发响应头/已读正文前缀写入与响应体每次上游读取/客户端写入、以及请求体流式每次读写/flush 均受 `min(default_timeout_ms, 剩余总预算)` 无进展时限；本地 Redirect/Block/Mock、本地错误响应与 100 Continue 的整次写入也受同一毫秒数的总完成时限，超时按写失败关闭且不进入本地 keep-alive。超时后只记 Failed 并关闭连接，不再追加成功状态或截断后的终止块。不要据此认为默认关闭隧道期限（两字段均为 `0`）时的不透明 CONNECT、WebSocket 隧道或长期占用 permit 的连接有总寿命限制；显式开启期限后到期会取消并关闭两侧，仍不能把有限全局 permit 当作无限隧道已有总寿命；不要在不可信网络开放监听端口（见顶部威胁模型，当前也只允许回环监听）。响应体不会因请求支持 chunked 而整体缓冲，仍从上游流式复制到客户端；chunked 响应复用路径只保留有界的长度行/trailer 计数，close-delimited 重分帧路径每次仅读取最多 16 KiB 并立即编码写出，不整体缓存响应正文。
- `Expect: 100-continue` 仅在请求将被转发且确实有正文帧时先向客户端发送中间 100 响应；畸形或超限请求在读取阶段失败并记录为失败请求，不会到达上游。诊断模块的 chunked 响应读取上限独立且更小，不能用于代理请求。
- 缓冲请求体从开始读取到完整缓冲（包含可能向客户端写 `100 Continue`）共享 `min(default_timeout_ms, 剩余总预算)` 的期限，超时按 400/Failed 返回并释放请求体并发额度，不连接上游。带静态响应头编辑时，上游响应头收集也受 `min(default_timeout_ms, 剩余总预算)` 限制，超时在写客户端前映射 504；CONNECT 200 写回、上游请求写/flush、收尾 flush/shutdown 均使用该剩余预算；CONNECT 握手写回后的 TLS 接受与解密请求头读取也有界（此前无期限）。Content-Length/Transfer-Encoding/chunk 长度或行文本等不受信输入不得回显到错误响应或日志，只输出稳定类别和安全上限。开启 WebSocket 空闲超时中继时，任一方向读/写错误立即取消并丢弃另一方向；正常双向 EOF/半关闭仍按关闭顺序完成，不合成 Close 帧。

## 可选请求体流式转发边界（`server.stream_request_body`）

`server.stream_request_body` 默认 false，需用户显式开启并在下次启动代理时生效；开启后仍不放宽证书校验、头限制或 `max_request_body_bytes`。

- 开启后对将被转发（不是本地 Redirect/Block/Mock，也不是 WebSocket）且具有已知正数 `Content-Length` 的请求，或具有唯一精确 `Transfer-Encoding: chunked` 且无 CL 的请求启用流式。`Content-Length > max_request_body_bytes`、重复/冲突/非法长度、非法/多层 `Transfer-Encoding`、TE 与 CL 共存等 framing 错误仍在上游建连前按 400/Failed 拒绝。`Content-Length: 0` 与无体请求继续原有缓冲/无体路径。
- 定长流式路径不再把正文整块驻留内存：先按统一构造器发送上游头（移除原逐跳头与原 framing 头，重建单个等于声明长度的 `Content-Length`，强制上游 `Connection: close`，再应用静态 `request_headers` 编辑），随后把已随请求头读到的 `rest`（最多声明长度）以及后续正文按每次最多 16 KiB 从客户端读取并写入上游。始终只发送声明的字节数，多余字节不转发。每次客户端读取、上游写入/flush 与等待响应都受 `default_timeout_ms` 限制；未增加独立总上传计时器。
- `Expect: 100-continue` 仍由代理向客户端回本地 100 后读取正文，不向上游发送 `Expect`；其他 Expect 不承诺支持。流式请求始终 `Connection: close`，不取用/放回上游池、不自动重试、不启用客户端 keep-alive；响应头编辑与响应体按非复用/关闭路径流式处理。
- chunked 流式路径重建唯一 `Transfer-Encoding: chunked`（无 CL/Trailer），逐块校验十六进制长度行（含扩展，单行上限 8 KiB）与数据块 CRLF，把非零块长度行与数据原样增量转发；零长度块后的 trailer 逐行有界读取校验（单行 8 KiB、总量 64 KiB）但不向上游转发，终止块后由代理写空 trailer 段。每声明一个新块前累计检查解码字节数不超过 `max_request_body_bytes`；超限时在该块长度行发给上游前返回 400/Failed，但先前已发送块无法撤回，因此必须丢弃上游连接。客户端提前 EOF、畸形长度、缺少 CRLF 或 trailer 超限同样失败。内存仅保留当前未消费输入窗口、受限长度/trailer 行与每次最多 16 KiB 新读数据，不累计完整解码正文。
- 风险：客户端可以慢速发送正文，从而按每次至少一个字节/超时时间拉长单次上传；定长按声明长度、chunked 按累计解码字节受 `max_request_body_bytes` 上限，但应用仍无并发/速率配额。检测到流式正文错误时可能已有部分字节发给上游且无法撤回，因此代理立即丢弃上游连接、尽量向客户端写 400/502/504 并关闭，不重试也不放池；一次请求只记录一条 `TrafficRecord`。上游可能已观察到不完整请求的部分正文；应用协议必须自行保证不能依据不完整上传产生副作用。该功能仅在可信网络中使用，不构成公网加固上传网关。
- 测试只使用回环 socket/内存通道，不访问公网；必须证明客户端尚未发完后半正文时上游已收到前半/首块、`Expect: 100-continue`、请求头编辑、Content-Length 与 chunked framing、chunked 超限在新块声明前拒绝且上游只收到先前块，以及 trailer 字段不转发。当前自动化覆盖固定长度流式、chunked 首块提前到达/剥离 trailer、chunked 第二块超限；未另设 trailer 超限/畸形 chunk 的流式专项回环测试。

## `rewrite_host` 头编辑的信任边界

- 头编辑是**本地配置中的静态键值**，只在启用的 `rewrite_host` 规则命中请求时生效；不自动从远程拉取，不支持模板、变量插值、正则替换或脚本，因此不会从未经审计的响应内容推导新头值。默认内置规则不包含任何头编辑。
- 头名必须为 HTTP token，值仅允许可见 ASCII 或制表符，明确拒绝 CR/LF/控制字符及仅大小写不同的重复键，避免通过配置向请求或响应注入额外头/响应拆分。`Host`、`Content-Length`、`Transfer-Encoding`、`Connection`、`Expect`、`Content-Encoding` 等帧、逐跳与内容编码头列为受保护头，禁止设置或删除；代理自己生成 Host/Connection、请求 `Content-Length` 与响应原始帧边界不可被规则覆盖。
- 请求头编辑可以覆盖已有头（如 `User-Agent`）或删除 `Authorization`、`Cookie` 等敏感头，这意味着发给上游的认证/追踪信息由规则决定；配置错误可能意外去除安全头或登录信息，使用前应审计。响应头编辑可移除安全响应头（如 CSP/HSTS/Frame-Options）或设置误导性值，仅应用于你信任的规则与上游。
- 需要设置诸如静态 `Authorization` 等秘密时，值会以明文保存在 `config.json5`、保存时的配置和可能的备份中；不要把长期高权限令牌写入规则。删除请求头只阻止该请求经此规则继续携带，不改变本机流量日志（日志本来就不记录头）。
- 启用响应头编辑时，代理必须等完整上游响应头到达并受 `max_header_bytes` 限制后才向客户端开始写响应；它保留原始状态行和未编辑头，不修改消息体或 `Content-Encoding`，正文仍流式转发。若上游头和正文本身已有歧义/攻击性内容，本功能不提供内容清洗。

## HTTP/2 与 HTTP/3 预研边界

- 当前仍未实现 HTTP/2 或 HTTP/3：MITM 内层只解析 HTTP/1.1，CA 服务端和上游客户端均不广告 ALPN h2/h3；未引入 `h2`、`hyper`、`quinn`、`h3` 等依赖，也没有 UDP/QUIC 监听。详见 [RFC 4.5](RFC-4.5-HTTP2-HTTP3.md)，结论为暂缓实现。
- 不透明 CONNECT 是 TCP 隧道，客户端到目标可在其中自行 TLS 协商 h2，代理只透传原始字节；HTTP/3 使用 QUIC/UDP，不能由当前 TCP CONNECT 承载，不要把它描述为已支持。
- 若未来推进下游 h2 MITM 原型，必须默认关闭、保持 h1 回退、单独限制解压头/HPACK、stream/流控/背压/并发/内存与超时，并明确处理 Extended CONNECT/WebSocket 与上游池隔离；未过 G1 前不得广告 h2/h3 或改变默认 HTTP/1.1 安全边界。

## WebSocket 升级隧道边界

- 仅对满足严格条件的转发请求开启：`GET`、无请求体帧头、`Connection` token 含 `Upgrade`、只有一个 `Upgrade: websocket`。全 `Sec-WebSocket-*` 握手头与 `Connection`/`Upgrade` 一样禁止由 `request_headers`/`response_headers` 静态编辑覆盖，避免握手被配置意外破坏或降级。非标准/未知 Upgrade 不被当作 WebSocket，按普通请求剥离逐跳头处理。
- 代理重建去往上游的 `Host`、`Connection: Upgrade` 与 `Upgrade: websocket`；保留客户端的 `Sec-WebSocket-Key`/`Version`/`Protocol`/`Extensions` 与任何头过滤后的普通头。上游仍按当前规则做 TLS 证书校验；命中 `rewrite_host.insecure` 时仍沿用该规则的已知风险。
- 只有上游返回 `101 Switching Protocols` 才进入原始双向字节转发；其他状态作为普通响应返回并关闭。101 后代理不再解析帧、不验证 WebSocket 掩码/消息、不做内容过滤、不提供消息大小/速率限制；默认 `server.websocket_idle_timeout_secs = 0` 且 `server.tunnel_total_timeout_secs = 0` 关闭空闲/总寿命超时并保持既有 `copy_bidirectional` 行为。双方可传递任意原始字节，带宽/长连接由 TCP 与客户端/上游自行管理；仅记录单条 101 流量摘要。
- 初始 `read_head` 剩余字节和客户端在等待响应前发送的数据会先转发给上游，随后才等待响应；这些字节与隧道双向字节可能包含任意应用数据，不会写入日志。隧道较长且跨代理停止时，运行时的短 grace period 会终止任务，不保证发送 WebSocket Close 帧，客户端应实现重连。
- 可选空闲超时（`server.websocket_idle_timeout_secs`，默认 `0` 关闭；合法 `0` 或 `1..=3600` 秒，旧配置兼容，重启生效）只作用于确认的 WebSocket `101` 隧道，不作用于不透明 CONNECT 或普通响应；总寿命另由 `server.tunnel_total_timeout_secs` 控制（见下）。开启空闲后使用原始字节双向中继：任一方向成功读取/写入任意原始字节（不解析 ping/pong、opcode、掩码或消息）都重置共享空闲期限，本空闲字段本身不按总寿命截断；每方向读取缓冲最多 16 KiB，正常 EOF 沿用半关闭语义。双向均无字节移动达到配置秒数时取消中继并关闭两侧，不合成 WebSocket Close 帧、不发送额外数据、不自动重连；统计仍为单条 `TrafficRecord`，记 `Failed`/status 101 且错误信息含 `WebSocket 空闲超时`。它只限制可观测的传输层空闲，不是内容检查、协议级限流或握手审计；未新增 TrafficRecord 字段/握手元数据。
- 可选不透明 CONNECT 空闲与隧道总寿命：`server.opaque_connect_idle_timeout_secs` 默认 `0` 关闭，合法 `0` 或 `1..=3600` 秒，仅作用于不透明 CONNECT（含 `wss://` 透传），不作用于 MITM 外层 TLS 会话、WebSocket `101` 或普通响应；双向均无原始字节活动达到该秒数时取消中继、关闭两侧，错误信息含 `CONNECT 空闲超时`，记单条 `Failed`/status `200`。`server.tunnel_total_timeout_secs` 默认 `0` 关闭，合法 `0` 或 `1..=86400` 秒，作用于不透明 CONNECT 与确认的 WebSocket `101`（转发与 MITM 内层）：从写回 CONNECT `200` 或 WebSocket `101` 后进入中继时一次性计时，任何活动都不延长，到期取消中继并关闭两侧，不合成 Close 帧、不发送额外载荷、不自动重连/重试；错误信息分别含 `CONNECT 隧道总寿命超时` / `WebSocket 隧道总寿命超时`，CONNECT 记 `Failed`/`200`，WebSocket 记 `Failed`/`101`。两者可同时开启，先到期者生效；到期随任务释放每目标配额和全局连接 permit。本地期限不是 DNS 路由失败，不淘汰已应用路由；真实 I/O 错误仍按既有路径处理。默认两字段为 `0` 时保持既有无限长 `copy_bidirectional` 语义，不改变长连接寿命；普通转发请求（含响应体与流式上传）由统一的剩余总预算约束（从进入请求处理起计算）；本字段只控制隧道建立后的中继。
- 尚不支持 HTTP/2 Extended CONNECT、其他 Upgrade 协议、帧级访问控制、压缩/掩码策略检查或 WebSocket 专用错误响应；不要将未加密的 `ws://` 用于敏感数据，`wss://` 的端到端 TLS 在按需 MITM 场景下由本地 CA 终止并需要信任。

## 配置与规则的安全边界

- 只加载本地 `config.json5`；不自动从 URL 拉取规则，也不执行脚本。读取现有配置先确认普通文件并按 8 MiB 上限有界读取，超限、非普通文件或非 UTF-8 拒绝且不覆盖原文件。解析/校验失败时，`config.invalid.json5` 备份也经同一有界普通文件读取与共享私有原子写入器创建（Unix 0600 / Windows 受保护 DACL），超限/非普通/读取失败不创建备份，避免无界复制或宽权限泄露规则凭据。
- `rewrite_host.insecure = true` 或全局 `verify_upstream_tls = false` 会关闭上游证书校验，容易受到中间人攻击；仅在可信网络排障时临时使用。
- `redirect` 与 `rewrite_host` 规则会把流量发送到规则指定的第三方。请审计每条启用规则的目标。
- 规则主机是正则/通配时可能匹配超出预期的域名，应尽量写精确主机名并保持 `path` 限定。
- `mock.headers`、`redirect.headers`、`block.headers` 只用于本地合成响应：头名/值与 `rewrite_host` 头编辑采用同样的 token、可见 ASCII/HTAB、大小写重复和 CR/LF 注入校验；额外禁止 `Content-Type`、`Content-Length`、`Transfer-Encoding`、`Connection`、`Content-Encoding`、`Upgrade`、`Sec-WebSocket-*` 等受保护头，Redirect 另禁止覆盖自动生成的 `Location`。帧长度和连接生命周期始终由响应生成器决定，头值不能把额外正文注入帧边界。头值是本地配置明文且会原样发给匹配客户端，不要在调试头中写令牌/私钥；`Access-Control-Allow-Origin: *`、`Retry-After` 等是用户显式配置，只影响本地合成响应，不会透传到上游或改变 TLS 校验。
- 本地规则包（阶段 5.5）做显式剪贴板导出、严格校验/差异预览与用户再次确认后的合并/替换应用；不联网、不拉取远程配置、不自动应用。导出保留规则完整静态字段（启用状态、头值、重定向/镜像 URL 等可能敏感），不做脱敏或访问控制；用户复制后应视为敏感配置，不要公开粘贴或提交仓库。预览仅接受严格 JSON（≤16 MiB、≤1024 条，与配置加载 8 MiB 上限匹配；导出序列化结果同样≤16 MiB，超限拒绝导出），拒绝未知嵌套字段、空/重复 ID、非法正则/动作并限制错误不回显规则值；仅返回规则 ID 与差异分类，不显示描述/头值。预览不会修改配置；选择合并/替换后只进入待确认状态，再点确认才编译、运行中热更新并原子保存（覆盖前备份 `config.json5.bak`），任一步失败回滚内存与热表。新出现的规则 ID 强制停用，替换模式移除包中不存在的规则，应用结果不得超过 1024 条并须通过规则编译；不绕过审计、不自动启用新规则。剪贴板读取/复制是用户显式操作，不记录到流量日志；它不是完整配置备份恢复或远程规则同步。
- 完整配置备份（格式 `dev-sidecar-gpui.config-backup` v1）是独立于规则包的本地剪贴板文本，包含严格 JSON 格式/版本、创建时间、配置对象及其 SHA-256 校验和（导出与解析上限均为 16 MiB）。导出保留全部规则静态字段与设置，可能含敏感头/镜像 URL，必须视作本机敏感数据；不包含 CA 私钥/证书、工具链原文快照、系统代理归属或流量日志。校验/预览不修改配置，恢复需代理已停止、用户再次确认；确认后只原子写 `config.json5` 并保留 `config.json5.bak`，保存失败回滚内存。恢复不触碰系统代理、DNS、工具链、CA、监听或注册表副作用；`autostart` 保留当前值而忽略备份值，避免与真实 Run 状态不一致。不联网、不签名/加密备份文本、不做跨机凭据迁移。
- 当前没有上游 allowlist 或防 SSRF 设计；本应用假定用户控制自己的配置和本机环境。

## 客户端 keep-alive 边界（本地、定长、chunked 与 close-delimited 重分帧转发响应）

- 客户端连接只在成功的本地 Redirect/Block/Mock 响应，或能证明具有单一定长正文、完整 chunked 边界，或通过干净 EOF 完成 close-delimited 重分帧的转发响应之后按顺序复用；请求必须是 HTTP/1.1 `GET`、没有 `Content-Length`/`Transfer-Encoding`/`Expect`/`Upgrade`、没有 `Connection`/`Proxy-Connection: close`，并且读取首个请求头时没有已缓冲的额外字节。带请求体帧头的请求仍走原有读取/拒绝路径并在本地/错误响应后关闭，不会被当作可复用请求而遗留正文。
- 对满足客户端复用请求条件，或满足下一节上游池资格的安全无体请求（非 WebSocket）的转发，响应头可跨首读聚合：首次上游读取未包含完整头时在 `max_header_bytes` 内继续读取；首次读取受 `default_timeout_ms` 限制，后续读取共享一个不超过 `default_timeout_ms` 的完成截止时间。只保存有界响应头和随读取带入的正文前缀（每次读取最多 16 KiB），正文继续按前述继电器流式转发，不整体缓存。完整头必须可被 httparse 解析且不超过上限；聚合阶段超限、提前 EOF、读错或畸形头在向客户端写任何字节前以 502/Failed 关闭，超时以 504/Failed 关闭；错误文本不回显头部内容。
- 定长转发响应仅在以下严格条件下复用：完整 200–599 响应头已取得（允许跨首读聚合）、无任何 `Transfer-Encoding`、`204`/`205`/`304` 按零正文，或其他响应恰有一个仅由 ASCII 数字组成的 `Content-Length`。代理重新生成响应头，只保留一个 `Connection: keep-alive` 并移除 `Proxy-Connection`；用户静态响应头编辑仍应用，但受保护校验禁止编辑长度、传输编码、连接与升级头。代理只复制精确声明长度，忽略上游任何超出字节；提早在声明长度前 EOF/读错会记 Failed 并关闭客户端，绝不会把截断响应当完整可复用响应。缺失/重复/非法长度、任何 TE、1xx/101、WebSocket 请求和不满足请求条件者仍走原有关闭路径。
- chunked 转发响应仅在以下严格条件下复用：完整 HTTP/1.1 200–599 响应头已取得（允许跨首读聚合）且非 `204`/`205`/`304`、无任何 `Content-Length`、恰有一个 `Transfer-Encoding` 头且其值（忽略大小写和首尾空白）恰为 `chunked`。多 TE、其他/组合编码（如 `gzip, chunked`）、TE 与 CL 共存、`204/205/304` 带 TE、HTTP/1.0、1xx/101、WebSocket 请求等仍走原有关闭路径。代理重新生成响应头的方式与定长相同，但保留 `Transfer-Encoding: chunked` 且不修改、重写或解压分块帧；它原样流式透传分块长度行（含扩展）、数据块与 trailer，只跟踪边界直到最末零长度块后的空 trailer 行。长度行/trailer 单行上限 8 KiB、trailer 总量上限 64 KiB；非法十六进制或溢出长度、缺失 CRLF、提前 EOF、读写错误或超限都会记 Failed 并关闭客户端，错误文本不回显分块行或正文；终止块后的额外上游字节被忽略。
- close-delimited 转发响应仅在以下严格条件下重分帧复用：完整 HTTP/1.1 200–599 响应头已取得（允许跨首读聚合）且非 `204`/`205`/`304`、无任何 `Content-Length` 或 `Transfer-Encoding`。HTTP/1.0、任何 TE（包括 `identity`）、存在 CL、204/205/304 等无正文状态带无长度头、1xx/101、WebSocket 请求等仍走原有关闭路径。代理重写响应头为单个 `Connection: keep-alive` 与 `Transfer-Encoding: chunked`，移除 `Proxy-Connection` 与上游 `Trailer` 声明；用户静态响应头编辑仍应用，但受保护校验禁止编辑帧、传输编码、连接与升级头。代理按已读取的正文前缀及后续每次上游读取（最多 16 KiB）生成 `<十六进制长度>\r\n<原始字节>\r\n` 分块，不修改、解压或检查正文内容；上游正常 EOF 后写入 `0\r\n\r\n` 并复用客户端连接。若上游读取或客户端写出错误，记录 Failed 并关闭客户端且不写终止块，客户端可由缺少终止块识别截断。close-delimited 的干净 EOF 按协议视为完整正文结尾，代理无法区分网络层干净提前 FIN 与服务端正常关闭；需要完整性校验的下载仍应依赖上层摘要/签名。
- 每次复用都重新应用请求头上限、空闲超时和规则匹配，并为新请求单独写统计；不共享上一请求的规则匹配结果、认证状态或正文。首个响应已由准确的 `Content-Length`、chunked 终止块与空 trailer 行，或重分帧写入的 chunked 终止块定界，且连接上发送的后续字节只能作为新的 HTTP 请求处理。当前不支持 HTTP 流水线：只要首轮已读到后续字节就关闭连接；客户端在响应之后发送的任意字节可能被当作下一请求并因格式错误而关闭。
- 两请求间等待受 `default_timeout_ms` 约束，避免空闲连接无限占用；EOF、超时、畸形后续请求都会关闭。该机制不转发、不缓存正文，也不降低上游证书校验或扩大 TLS 拦截范围。
- 上游请求默认发送 `Connection: close`；仅非 WebSocket、未命中用户态 DNS 路由的 HTTP/1.1 上游安全无体请求（GET/HEAD/OPTIONS/TRACE，无 Content-Length/Transfer-Encoding/Expect/Upgrade）发送 `Connection: keep-alive`，客户端 HTTP/1.0 或 Connection: close 不排除该资格。只有 HTTP/1.1、Connection/Proxy-Connection token 仅 keep-alive 或缺失、且响应为完整无多余字节的定长正文、完整合法且终止块后无多余字节的 chunked 响应（或 HEAD 仅头且无额外预读字节）才允许按下一节放回有界空闲池；close-delimited 重分帧或其他路径完成后仍丢弃上游连接。chunked 路径不解码或检查响应正文内容，只验证分块边界；close-delimited 路径只重新分帧、不改变载荷字节；上游失败、协议错误、HTTP/1.0、非 GET、Upgrade 或不符合定长/chunked/close-delimited 条件的转发都会关闭客户端。WebSocket `101` 之后的双工隧道由独立章节约束，不进入此顺序循环。

## 上游连接 keep-alive 池的安全边界

- 仅对非 WebSocket、未命中用户态 DNS 路由、方法为 GET/HEAD/OPTIONS/TRACE 且原始请求无任何 Content-Length/Transfer-Encoding/Expect/Upgrade（即使 CL:0 或 chunked 空体也不合格）的转发 HTTP/1.1 请求启用上游 keep-alive；POST/PUT/PATCH/DELETE、带请求体、Expect/Upgrade、非安全方法或其他请求仍发送 `Connection: close`，不复用上游连接且不重试。客户端 HTTP/1.0、Connection: close 或不满足客户端复用条件不排除上游池资格；此时代理强制向该客户端发送 Connection: close、移除 Proxy-Connection 并关闭，不把上游 keep-alive 意向转给客户端。
- 放回池必须同时满足：请求满足上一条件；上游响应为 HTTP/1.1、状态 200–599，完整响应头已在 max_header_bytes 与超时上限内取得（允许跨首读聚合）；GET/OPTIONS/TRACE 的 framing 为定长（无任何 `Transfer-Encoding`；`204`/`205`/`304` 按零正文，其他状态恰有一个仅含 ASCII 数字的非空 `Content-Length`）或合法 chunked（唯一 `Transfer-Encoding: chunked`、无 `Content-Length`、非 `204`/`205`/`304`，按单行 8 KiB/trailer 总量 64 KiB 有界规则校验至终止块与空 trailer 行）；HEAD 按无消息体处理，响应不得含 `Transfer-Encoding`，若有 `Content-Length` 须为唯一纯 ASCII 数字，并且头后没有已预读的额外字节；`Connection`/`Proxy-Connection` 头若有按逗号拆分后的非空 token 仅允许 `keep-alive`（缺失按 HTTP/1.1 持久），出现 close/Upgrade/未知 token/无法解析不放回。定长只有实际写入客户端的正文与声明长度一致且前后读取无超量字节才放回；chunked 只有终止块与空 trailer 行到达且该次缓冲无终止块后多余字节（`clean=true`）才放回；多余字节不转给客户端且连接丢弃。截断、读写错误、畸形/超限或多余字节按旧路径失败关闭或至少丢弃上游连接，不把不干净连接放回。
- 池 key 含 `scheme`、上游 host、port、有效 TLS SNI 与 `insecure`；HTTP 忽略 SNI/insecure。不同 key、不同上游证书校验配置之间绝不共享连接，避免跨源或跨 TLS 身份复用。空闲池最多 16 条连接（每 key 4 条），空闲超过 30 秒的条目在存取时清理；无后台探测、连接预建或健康检查，停止代理/退出应用时 runtime 关闭并丢弃全池。
- 从池中取出的陈旧连接若在写请求、flush 或首次读取响应时失败（含空响应/超时），丢弃并仅对同一安全无体请求（GET/HEAD/OPTIONS/TRACE）重试一次新建连接；新连接失败仍按 502/504 失败路径返回。不会对带请求体、非安全方法或非幂等请求使用池或自动重试；重试不额外写 `TrafficRecord`。
- 上游复用沿用 HTTP/1.1 持久连接语义：恶意或被攻陷的同源上游仍可在其连接上发送不合规的额外数据/响应，代理可能在下一次同 key 请求时读到；因此池绝不跨 key，并继续执行每请求的头校验、长度或分块边界核对和超时。未实现 HTTP/2、TLS 0-RTT、连接预建、后台健康检查或跨请求流水线。
- `default_timeout_ms` 仍约束建连、TLS 握手、首次读取上游响应以及跨首读聚合阶段后续读取的完成截止时间；池的 30 秒空闲超时是独立常量，不改变其他代理安全默认值。上游复用路径不写请求/响应头或正文日志，只记录实际写给客户端的字节数。

## 规则安全审计的边界

- “代理规则”页的审计是只读启发式配置检查，不发送流量、不解析包内容、不修改规则顺序/开关，也不替代用户对每条启用规则的审查。它不会阻止保存、热更新或启动代理。
- “代理规则”页的规则模板库只是编译进程序的本地静态 `Rule` 定义：不联网、不下载规则或镜像、不执行脚本或模板求值；点击添加仅追加一条默认停用规则，按 host/path/action 语义去重并走同一编译、热更新与保存回滚流程，不会自动启用、自动更换镜像或绕过审计。模板内的第三方镜像地址仍是可替换示例，其可用性、内容与隐私策略不由本项目保证，启用前需自行审查。Xget 示例只把 `github.com` 的 Release/archive 下载路径重定向到其官方 README 标注为评估/试用的公共预部署实例 `xget.xi-xu.me`，不覆盖 raw host/其他路径，不探测其可用性；第三方会看到仓库/文件请求与来源 IP，生产应优先自托管；不得把模板扩展为下载/执行远程插件或 Node 脚本。
- “代理规则”页的本地 JSON5 导入只读取用户当场选择的本地文件或剪贴板文本，不访问网络、不执行其中任何脚本、不拉取远程配置。选择本地文件时先检查是普通文件并按 512 KiB 上限有界读取，不会先把超大文件整体读入内存；读取/大小/UTF-8 失败只显示稳定原因并保持现有预览与配置。解析在专用大栈线程中完成，文本上限 512 KiB、单次最多 256 条规则；只把 `server.intercepts` 中静态可验证的 `redirect`/`proxy` 转成默认停用规则，生成唯一 ID 并先单独编译验证。脚本、`tampermonkeyScript`、SNI 改写、关闭证书校验、动态 `${...}`、头/内容替换与未知字段全部逐项拒绝，原因只写类别/字段名、不回显任何值；非规则配置段标记为已跳过。用户点“应用导入”前零写入，应用时编译/热更新/保存失败均回滚；预览不展示原始 JSON5 全文，日志/消息不输出敏感原文。导入后的镜像前缀/主机仍由用户自行审查可用性与隐私策略，导入本身不扩大默认 MITM 范围、不改变默认 TLS 校验。
- 开机自启（`autostart`）：只在 Windows 当前用户 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 写入名为 `DevSidecarGPUI` 的单个值，不写服务、不改 HKLM、不需要管理员/UAC；默认关闭，只有用户在“系统与设置”页显式点击开关才写入或删除。删除时只删本应用值；若已存在指向其他路径的同名值，会提示旧路径而不静默覆盖。命令由程序按当前可执行文件路径构造并校验（拒绝控制字符、非 .exe、参数双引号）。读取只把明确的 Run 项/值 NotFound 当作未设置；权限、类型/解码或其他读取错误作为失败显示，不得回落为“已关闭”。注册表访问经可注入后端，测试用内存 fake 与纯结果解析，不在 CI 触碰真实注册表；真机写入/删除与登录启动由用户验证。
- 退出/停止恢复保护（`exit_guard`）：停止代理或关闭窗口前会尝试恢复本应用拥有的系统代理与已应用工具链代理；若恢复失败或仍未恢复，界面显示阻塞式面板要求用户重试、手工恢复或明确强制退出，**不会静默退出或显示假成功**。每个已拥有资源必须有明确恢复结果，缺失结果视为未知并阻塞成功；不可读/无效的工具链快照不能证明无归属，保守进入恢复/检查。生产停止、重试与退出共用统一 `evaluate_recovery`/`RecoveryOutcome` 判断，不另行汇总出假成功。窗口关闭会等待系统代理/工具链启动对账、本地代理启动以及正在进行的系统代理/工具链后台操作完成后再决定退出或启动后台恢复，不在 UI 线程同步读取工具链配置/快照，恢复线程仍会重新检查实际状态。`Drop` 只做尽力清理。强制退出是用户显式选择的例外，可能留下未恢复的系统/工具链代理配置，需用户到对应页面手工检查。状态机纯逻辑测试、恢复结果可注入 fake，核心层不直接读写真实注册表；真实 Windows 恢复行为由用户实机验证。
- 重叠/可达性分析（`rule_audit`）是纯只读的保守集合证明：只对可证明的包含/相交/需人工审查给出分类，复杂正则路径与无法证明的集合一律不提示，因此“没有提示”不代表规则一定安全或无重叠。`audit_report` 最多对前 500 条启用规则做有界成对分析、最多比较 10,000 个有序规则对、检查不超过 256 字符的 path 模式；达到任一预算即停止后续成对分析并返回 `truncated_by_rules`/`truncated_by_pairs`，界面显示“结果不完整”和计数，不能把截断结果当成零风险。两个 anchored glob 不会仅凭共同后缀被判相交。它不发流量、不修改规则顺序或开关、不自动修复；界面提示只含规则 ID 与建议，不含敏感值。
- 交互式修复（`rule_repair` + 审计面板）只针对可证明不可达的“被遮蔽”规则提供“停用”动作，且必须由用户显式点击、查看待确认预览后再点确认才会写配置；核心层只做纯内存的规划/应用/撤销，不读写文件、不发流量、不自动执行。编译/热更新/保存任一步失败都回滚内存规则并尝试重新加载旧规则；热表回滚失败时提示同时报告两个错误并说明需停止并重启代理，绝不把部分回滚显示为一致，用户可随时重新启用，“复制建议”仅写剪贴板。不存在静默自动修复、自动调整规则字段或扩大拦截范围；UI 按钮的实际交互需用户实机确认。
- 对启用的非 `pass` 规则，审计可识别部分明显的全主机 host 模式并提示 TLS 解密范围过宽；判定 `should_intercept` 不看 `path`，所以路径很窄的全主机规则仍可能让任意 HTTPS 主机被本地 CA 终止。它只识别文档列出的通配/常见全匹配正则写法；复杂正则交替、编码/IDN 变体或未来新增语法可能漏报。`pass` 与停用规则不触发该风险提示，但宽泛 `pass` 仍可能遮蔽后续规则。
- 审计会对启用 `rewrite_host.insecure = true` 提示上游证书校验关闭；不会评价全局 `verify_upstream_tls` 之外的系统代理/信任库状态，也不会自动改安全选项。
- 静态凭据提示仅检查非空的 `Authorization`/`Cookie`/`X-API-Key`/`X-Auth-Token` 请求头编辑，消息只汇总头名，绝不回显配置值或长度；它不判断令牌是否仍有效，也不覆盖任意自定义凭据头。`redirect.to` 的用户信息检查只对可解析 HTTP(S) URL 的 username/password 作提示且不回显具体值；查询参数中的静态 token、镜像 URL 片段或重定向目标信誉不在检测范围。用户仍需自行轮换/移除泄露凭据并限制本机配置文件权限。
- 遮蔽与重叠提示来自 `rule_audit` 的保守集合证明：可证明 host 与 path 范围包含时提示不可达（遮蔽），可证明相交但互不包含时提示部分重叠；host 为无法静态证明的正则而 path 可证相交时提示人工审查。复杂 path 正则、不同但可能重叠的表达式以及无法证明的集合不保证识别；当前 glob 相交证明还存在“仅共享后缀即判相交”的已知过宽情形，后续会收紧。没有提示不表示规则一定会命中或行为安全。
- 除上述有限模式外，审计不全面检查静态头/查询参数中的凭据，也不评价重定向/上游目标的第三方信誉、镜像内容完整性或 DNS 污染；这些风险仍由用户配置和下载时的其他校验负责。
- 静态 PAC 预览（`pac.rs` / 代理规则页）只生成并复制 JavaScript 文本：不写文件、Windows `AutoConfigURL` 或注册表、不联网、不执行脚本，也不修改规则/配置；持久 PAC 写入与 Overwall 尚未实现，不得把复制按钮描述为自动设置系统 PAC。PAC 只按启用规则（含 pass）与可选本地导入模式的精确 host 或 `*`/`?` 通配做 host 级保守选择，忽略 path 粒度，可能多路由但不得漏路由；命中返回单个 PROXY 且不附 DIRECT 回退，未命中 DIRECT，无启用规则/导入全部 DIRECT。若任一启用规则 host 属于正则或含无法安全表示字符，则整个 PAC 回退为全部 URL 走 PROXY 并报告规则 ID；停用规则忽略。代理 endpoint 只接受受限 ASCII host/port 字符并拒绝空白/控制/超长输入，避免脚本字符串注入。本地域名源仅由用户显式从剪贴板或显式选择的本地 UTF-8 文件导入，不自动读取/扫描/下载/更新；只接受 `||domain^` 或无尾 `||domain`（按域名与子域通配的保守子集处理）及裸域名，路径、选项、通配符与例外行跳过；文件仅普通文件、metadata 先查大小并以有限读取二次校验 1 MiB 上限，读取/解析错误不返回路径、文件名或内容。原/解码文本各限 1 MiB、最多 2048 个去重模式，`||域名^`/裸域名之外的例外、路径、选项、通配符、正则等跳过并计数，原始文本与跳过行不进入错误、报告或日志，解析结果仅内存到清除/退出；导入失败保留旧导入。该功能仅做纯函数与临时文件测试，未经真实剪贴板/文件对话框/浏览器 PAC 引擎/AutoConfigURL 实机验证。

## 报告问题

若发现证书私钥被意外提交、日志泄露凭据或系统代理无法恢复等问题，请不要在公开 issue 中粘贴私钥、Cookie、令牌或完整流量。先通过仓库的私有安全报告渠道联系维护者，并附最小复现步骤。

## 构建供应链

源码在本机编写，依赖解析与编译在 GitHub Actions 的 GitHub 托管 `windows-latest` runner 上完成。依赖来自 crates.io；GPUI 使用 crates.io 发布的 `0.3.0`。release 可执行文件当前**没有代码签名**，Windows SmartScreen 可能提示未知发布者；请只使用本仓库 Actions 产物，并核对下载来源。

Windows 构建使用仅 `cfg(windows)` 的 build-dependency `winresource` 把 `assets/app.ico` 与 VERSIONINFO 嵌入 exe（版本号取自 `CARGO_PKG_VERSION`）。图标资源来自用户提供的插画裁剪（`assets/app-source.png`），不是上游商标；其版权与使用授权由用户自行确认。这些资源是构建期静态资产，不会在运行时联网下载或改变权限；CI 在 release 构建后校验版本字段与 `RT_ICON`/`RT_GROUP_ICON`/`RT_VERSION` 资源存在。
