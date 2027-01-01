# AGENTS.md — DevSidecar GPUI 开发规范

本文件适用于本仓库的全部目录，是协作者和编码代理修改本项目的工程约定。
在本仓库工作前先阅读本文件，再阅读与任务相关的 `README.md`、`docs/` 和源码。

## 1. 项目定位

DevSidecar GPUI 是用 **Rust + GPUI 0.3.0** 编写的本地开发者代理桌面应用，
设计参考 [docmirror/dev-sidecar](https://github.com/docmirror/dev-sidecar)。

- 它不是 Electron/Node.js 项目的换皮，代理与界面都必须是原生 Rust 实现。
- 目标是可维护、可测试、可演进的**原生重写基线**，不宣称与上游功能完全等价。
- 产品文案、文档和提交说明使用简体中文；代码标识符、日志字段名和配置键使用英文。
- 用户可见的界面文案应简洁、明确、可操作；内部错误信息应带上下文，便于定位。

## 2. 不可违反的约束

### 2.1 本地只写源码，编译只在 GitHub Actions

1. **不得在本机安装 Rust 工具链**（`rustup`、`cargo`、`rustc` 等），也不要运行
   `cargo add`、`cargo build`、`cargo test`、`cargo fmt`、`cargo clippy`。
   本项目的开发机只保存和编辑源代码。
2. 所有编译、格式化、静态检查、测试和可执行文件构建，必须在 GitHub Actions runner 上完成：
   Windows job 负责全工作区格式化/检查/测试/构建，`core-portability` job 在 Ubuntu
   只检查并测试 `ds-core` 的 fake/回环路径；macOS 在托管 runner 可用并实际通过前不列为门禁。
3. 不得在项目目录留下 `target/`、`*.exe`、`*.pdb`、`*.dll`、安装包或本地证书。
   下载用于核验的 CI 产物必须先解压到系统临时目录，并只从临时目录运行或检查。
4. 不得把“本机可以编译”“应该能通过”当作验证结果。结论必须来自具体 CI 运行或命令输出。
5. 下载的可执行文件仅用于校验哈希、PE 头/文件大小等静态检查。**代理启停、证书安装、
   系统代理修改和 GUI 实机测试由用户执行**；除非用户明确授权，不得自行运行 exe 或改动
   系统代理/证书存储。

### 2.2 安全与隐私底线

- 不提交凭据、访问令牌、Cookie、私钥、根证书私钥、用户配置或日志。
  读取本地凭据用于发布时，只能保存在进程内存或受保护临时位置，禁止输出或写入仓库。
- 默认监听地址必须是 `127.0.0.1:31181`，当前版本只允许回环 IP；`Config::validate` 必须拒绝 `0.0.0.0`、`::`、局域网/公网地址。无代理认证/来源白名单前不得静默或显式开放非回环监听；如未来引入，须先过认证/过滤设计门。
- 默认必须校验上游 TLS 证书，默认不得开启 `insecure`/`verify_upstream_tls = false`。
- HTTPS MITM 必须保持**按需**：只有 `server.intercept = true` 且主机命中启用的非 `pass`
  规则时才签发叶证书；未命中主机只能作为不透明 `CONNECT` 隧道转发。
- 日志不得包含查询串、请求头、Cookie、Authorization、请求体或响应体。
- 不自动拉取远程配置，不在代理进程内执行远程 JavaScript。
- 不加入遥测、统计上报、自动上传配置或流量内容的行为。
- 新增默认外部镜像、放宽证书校验或扩大拦截范围，必须有明确理由、安全说明和测试。
- 修改 `docs/SECURITY.md` 对应的行为时，必须同步更新安全文档。

## 3. 仓库结构与职责边界

```text
.
├─ AGENTS.md                         # 本开发规范
├─ Cargo.toml                        # Rust workspace（edition 2024，resolver 2）
├─ Cargo.lock                        # 由 CI 成功构建解析并回写的锁文件
├─ rust-toolchain.toml               # stable + rustfmt/clippy（仅在 runner 使用）
├─ rustfmt.toml                      # 格式化配置
├─ .github/workflows/ci.yml          # 唯一的构建、检查、测试入口
├─ crates/
│  ├─ ds-core/                       # 无 GPUI 依赖的代理核心
│  │  ├─ resources/default-config.json
│  │  └─ src/{config,rules,proxy,ca,stats,system_proxy,toolchain,diagnostics,lib}.rs
│  └─ ds-gpui/                       # 原生 GPUI 桌面应用
│     └─ src/{main,app,theme}.rs
├─ docs/{CONFIGURATION,MIGRATION,SECURITY}.md
├─ README.md
├─ LICENSE                           # 上游 MPL-2.0，保留原文
└─ NOTICE
```

### 3.1 分层规则

- `ds-core` **不得依赖 GPUI、窗口类型、界面状态或用户配置目录之外的 UI 概念**。
  代理、规则、证书、统计和系统集成必须能脱离窗口做无头测试。
- `ds-gpui` 负责视图、状态编排和用户操作反馈；网络和证书逻辑放在 `ds-core`，
  不要在 `app.rs` 中另写一套代理或规则实现。
- 依赖方向只能是 `ds-gpui → ds-core`。禁止循环依赖或把核心逻辑复制进 UI。
- 新增模块时优先放入已有 crate 的清晰文件；跨 crate 公共 API 必须经 `ds-core/src/lib.rs`
  显式导出，并保持最小接口面。

### 3.2 文件归属速查

| 修改内容 | 主要位置 |
|---|---|
| 配置结构、默认值、持久化、校验 | `crates/ds-core/src/config.rs`、`resources/default-config.json` |
| 主机匹配、路径正则、动作定义 | `crates/ds-core/src/rules.rs` |
| HTTP/HTTPS 代理、上游转发、CONNECT/MITM | `crates/ds-core/src/proxy.rs` |
| 根 CA、叶证书、rustls 配置 | `crates/ds-core/src/ca.rs` |
| 流量计数、最近记录、JSONL 日志 | `crates/ds-core/src/stats.rs` |
| Windows 用户级系统代理 | `crates/ds-core/src/system_proxy.rs` |
| Git / npm / pip / Yarn Classic / Yarn Berry 用户级代理配置与快照恢复 | `crates/ds-core/src/toolchain.rs` |
| GitHub 只读分层网络诊断（DNS/DoH/TCP/TLS/HTTP） | `crates/ds-core/src/diagnostics.rs` |
| 窗口入口与最小尺寸 | `crates/ds-gpui/src/main.rs` |
| 页面、状态、交互、文案 | `crates/ds-gpui/src/app.rs` |
| 颜色、按钮、标签、卡片、格式工具 | `crates/ds-gpui/src/theme.rs` |
| 格式化、检查、测试、构建、上传产物 | `.github/workflows/ci.yml` |

## 4. 标准开发流程

1. **先读再改**：读取相关源码、默认配置和文档；确认当前工作树状态，不覆盖用户已有改动。
2. **界定范围**：把改动限制在任务需要的最小模块；不顺手升级 GPUI/rustls 大版本或重排无关代码。
3. **本地只写源码**：完成 Rust、配置、文档变更；需要依赖时修改相应 `Cargo.toml`，不手改 `Cargo.lock`。
4. **推送到 GitHub 触发 CI**：使用正常提交（不改写公共历史，不强制推送），等待 `CI` 工作流完成。
5. **按 CI 真实输出修复**：编译、Clippy 或测试失败时读取对应 job 日志与具体诊断，
   修复根因后再次推送。不要为了变绿删除或跳过失败测试、放宽 lint 或吞掉错误。
6. **回写 runner 的格式化结果**：从成功运行（或已通过格式化步骤的运行）下载
   `formatted-source` 产物，将其中的 `crates/**/*.rs` 覆盖回本地并提交。不要长期保留
   “只有 runner 上是 rustfmt 格式”的漂移状态。
7. **回写依赖锁文件**：从同一轮成功构建的 `cargo-lock` 产物取 `Cargo.lock`，核对后提交。
8. **更新文档与验证记录**：行为、配置、权限或限制变化时更新对应文档；发布时记录真实 run ID、
   commit、大小和 SHA-256。
9. **交付时如实说明**：列出完成项、CI 证据、未验证项和已知限制，不把“编译通过”说成“功能已实测”。

若 GitHub HTTPS 推送在当前网络不可用，可使用 GitHub Git Data API 基于远端 `main` 的最新提交
创建等价的树和提交；此方式只作为传输回退，仍需保持完整源码、父提交、提交信息和文件内容一致，
不得覆盖他人提交。通过 API 产生的提交 SHA 与本地提交不同是正常的，以远端树内容为准。

### 4.1 CI 是构建权威

`.github/workflows/ci.yml` 当前按以下顺序执行，任何调整都要保持门禁强度：

```text
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release -p ds-gpui
校验 PE Subsystem 为 Windows GUI（2，不得出现控制台窗口）
上传 target/release/dev-sidecar-gpui.exe
上传 Cargo.lock
```

- `core-portability` job 当前在 `ubuntu-latest` 对 `ds-core` 只跑 clippy/test；
  测试仍只能使用 fake/回环，不得执行真实 `gsettings`/`networksetup`。这验证 portable core
  的平台条件编译与逻辑，不证明 GPUI 可构建或系统设置已实机生效；平台后端声明须与
  `system_proxy::is_supported` 与实际 cfg/运行时桌面能力一致（Linux 仅在识别到 GNOME 会话时返回 true）。`macos-latest` 过去多次只排队并由 runner
  取消；只有实际开始并全绿后才重新加入必需 matrix，不能把排队当成代码失败或平台已验证。
- 本机无 Rust 工具链时，**runner 上的 `cargo fmt --all` 是格式化权威**；不要改成只检查格式，
  否则未格式化的源码会在无人能本地格式化的流程中直接失败。应下载 `formatted-source` 回写。
- `clippy -D warnings` 必须保持零警告；不得在仓库级配置中批量 `allow` 新告警来绕过检查。
- 测试失败先修复代码或测试本身；只有测试假设错误或竞态时可改测试，并说明理由。
- 新增或修改构建步骤、依赖、权限时，同步检查 `permissions: contents: read` 是否仍最小化。
- Actions 使用 GitHub 托管 runner；不要在仓库里保存 runner 令牌或 PAT。

### 4.2 读取 CI 结果与产物

使用 GitHub API 或 Actions 页面查看 `status`、`conclusion`、各步骤与 job 日志。
日志可能带 ANSI 颜色，提取诊断前先剥离；只引用真实错误与最终结论。

需要在本机核验产物时：

1. 从**具体成功 run** 下载 `dev-sidecar-gpui-windows-x64` 与 `cargo-lock`；
2. 解压至临时目录，核对文件大小、PE 魔数 `4D 5A` 和 SHA-256；
3. 记录 run ID、提交 SHA 与产物摘要；
4. 清理或把临时文件留在仓库外，不提交二进制。

## 5. Rust 编码规范

- 使用 Rust edition 2024，工具链为 stable；代码必须能通过 CI 使用的 rustfmt 与 Clippy 版本。
- 保持模块小而清晰，优先使用标准库与已有依赖；引入新 crate 必须说明必要性和维护成本。
- 错误处理使用 `anyhow::Result` / `Context`；错误应包含失败对象或上下文。
  面向用户的错误优先使用中文，并给出下一步（例如“请先停止代理”）。
- 生产路径禁止无理由的 `unwrap()`/`expect()`/索引 panic；仅在静态不变量有明确证明时使用，
  例如内置默认配置解析。测试代码可使用 `unwrap()`。
- 不吞掉 I/O、证书、保存配置或系统代理错误。可忽略的清理型错误（如写日志失败）应显式 `let _ =`。
- 异步代码不得在跨 `.await` 时持有 `std::sync::Mutex/RwLock` 守卫；先克隆所需数据再加锁读取。
- 不阻塞 GPUI 主线程做网络 I/O、证书流水线或长等待；这类工作放在 `ds-core` 的 Tokio 运行时。
- 注释解释“为什么”和约束，不复述代码。安全相关不变量、依赖 pin 或平台异常必须有注释。
- 提交遵循 Conventional Commits 风格：`feat(core): ...`、`fix(ui): ...`、`test(config): ...`、
  `docs: ...`、`chore: ...`、`ci: ...`。一次提交只包含一个可描述的逻辑改动。

## 6. ds-core 关键不变量

以下约束是已踩过的坑或安全边界，修改相关代码时必须保留并有测试覆盖。

### 6.1 配置（`config.rs`、`default-config.json`）

- 数据目录默认 `%USERPROFILE%\.dev-sidecar-gpui`，可用 `DEVSIDECAR_HOME` 覆盖；
  配置文件名为 `config.json5`，允许 JSON5 语法，界面保存时写严格 JSON。
- 默认 `version = 1`、`server.host = "127.0.0.1"`、`server.port = 31181`。
- 已存在的配置文件解析失败时**不得覆盖原文件**；UI 会尝试备份为 `config.invalid.json5` 并临时使用默认配置。
- 现有 `config.json5` 的加载与保存前备份读取都必须先确认普通文件并按 `MAX_CONFIG_FILE_BYTES`（8 MiB）有界读取（metadata 预检 + `take(上限+1)` 再校验），超限/非普通文件/非 UTF-8 报错；不得用无界 `read_to_string`/`fs::read` 载入超大配置，失败时不覆盖原文件、不生成半写 `.bak`。
- 内置默认配置 `resources/default-config.json` 必须是合法 JSON。
- **不要给 `Config` 结构体整个加 `#[serde(default)]`**：其 `Default` 读取嵌入默认配置，
  serde 缺字段时会递归调用自身导致栈溢出。字段级默认值只能指向简单常量/简单子结构。
- JSON5 仅在严格 JSON 解析失败时作为回退，并在 64 MiB 栈的专用线程中解析（pest 递归需要）。
- `pest`、`pest_derive`、`pest_generator` 暂固定 `=2.8.8`：更新的 2.9.x 原生栈保护会在 Windows
  调试测试线程误报 `stack limit reached`。移除 pin 前必须以 CI Windows 实测证明可放宽。
- 新增配置字段必须有默认值、校验、文档（`docs/CONFIGURATION.md`）和至少一个测试。
- 只接受当前 `CONFIG_VERSION`（1）；未知版本明确拒绝，不得静默按旧 schema 加载。
- `ConfigStore::save` 必须先校验、取得配置保存锁、把当前完整文件备份到 `config.json5.bak`、再经共享私有原子写入器提交新配置；备份、临时文件、替换任一步失败都不得截断原文件或留下半写备份。应用配置及 `.bak` 也属于可能含规则凭据的本机状态，Unix 从创建起 0600，Windows 使用受保护 DACL，写入前不先创建宽权限明文。UI 修改保存失败必须回滚对应内存开关/端口/规则并重载旧规则；写入失败必须返回错误，不能只更新内存状态假装保存成功。
- 完整配置备份（`config_backup.rs`）是显式剪贴板功能：严格 JSON `dev-sidecar-gpui.config-backup` v1，含 `created_unix`、`checksum_sha256` 与完整 `Config`，导出与解析上限均为 16 MiB（`MAX_CONFIG_FILE_BYTES * 2`，导出超限必须拒绝）；`ds-core` 必须启用 `serde_json/preserve_order`，校验和除当前规范化 `Config` 外还接受备份内原始 `config` 紧凑对象的 SHA-256（保持字段顺序），从而兼容新增默认字段前的旧备份取默认值，但重排/缺失/改值仍不得被错误接受；必须拒绝未知嵌套字段、格式/版本/校验和/配置校验失败。不得包含 CA 私钥/证书、toolchain 快照、ownership 或流量日志。UI `config-backup-copy`/`config-backup-inspect` 只导出/预览；`config-backup-restore` 只进入待确认，须代理停止再点 `config-backup-confirm` 才内存覆盖并原子保存（已有 `.bak` 逻辑），失败回滚；`config-backup-cancel` 不改配置。恢复只写配置，不得执行系统代理/DNS/工具链/CA/开机自启副作用；`autostart` 必须保留当前值以免与真实注册表不一致，预览要提示差异。

### 6.2 规则（`rules.rs`）

- 规则数组顺序即优先级，**首个同时命中 host 和 path 的启用规则生效**；停用规则完全忽略。
- host 先去空白、去方括号、去尾点并转小写。不含元字符为精确匹配；`*`/`?` 为通配；
  以 `^`/`$` 或包含 `(`、`[`、`|`、`\` 时按大小写不敏感正则处理。
- path 正则匹配 `path?query`，区分大小写；流量日志只保存不含查询串的 path。
- `redirect.to` 必须是 `http://` 或 `https://` 前缀，status 必须是 3xx；
  `Location = to.trim_end_matches('/') + path?query`。
- `rewrite_host` 必须有非空 host，可覆盖 port、sni、insecure；`pass` 不触发 TLS 拦截。
- `rewrite_host` 可选 `request_headers` / `response_headers` 是静态 `BTreeMap<String, Option<String>>`（`Some` 设置/覆盖、`None` 删除）。必须校验头名为 HTTP token、值仅可见 ASCII/HTAB、禁止大小写重复；必须拒绝修改 Host、Content-Length、Transfer-Encoding、Connection、Keep-Alive、TE、Trailer、Upgrade、Expect、Proxy-*、HTTP2-Settings、Content-Encoding 以及全部 Sec-WebSocket-* 握手头等帧/逐跳/编码/升级头。不得加入模板、变量、正则或脚本求值，旧配置缺字段时默认为空映射。
- `Action::Redirect.headers`、`Action::Block.headers`、`Action::Mock.headers` 是静态 `BTreeMap<String, String>`，serde 缺省为空且旧配置/详情保持兼容，统一走 `validate_local_response_headers`。必须复用同样严格的 token、可见 ASCII/HTAB、CR/LF 注入和大小写重复校验；额外拒绝 `Content-Type`（Mock 用 `content_type`；Redirect/Block 固定 text/plain）、全部响应帧/逐跳/编码/升级/WebSocket 握手头，Redirect 另拒绝 `Location`。不得允许模板/变量/脚本或覆盖 `Content-Length`/`Connection`；代理 `write_simple_response_with_connection` 始终由实际正文字节数生成长度、由 keep-alive 条件决定连接头，Redirect 的 Location 只由 `to` 生成，自定义头只能追加非受保护字段。
- `RuleSet::audit` 是纯只读配置启发式，不得发流量、修改规则/顺序/开关、阻止保存或启动代理，界面也不得把提示当作自动修复。仅对启用的明显全主机模式且动作非 `pass` 提示宽泛 TLS 拦截（`should_intercept` 忽略 path，故窄路径不减轻风险）；只识别文档列出的 `*`/`?` 通配（至少一个 `*`）和常见全匹配正则文本，不能宣称完整覆盖。对 `rewrite_host.insecure = true` 提示上游校验关闭；对启用规则的非空静态 `Authorization`/`Cookie`/`X-API-Key`/`X-Auth-Token` 请求头设置提示明文凭据风险，消息只能列头名、绝不得回显值/长度或扫描任意自定义头；对启用 Redirect 的可解析 HTTP(S) URL 内嵌 username/password 提示 Location 泄露凭据，消息不得回显 userinfo，不把普通 query token 当作该检测命中。遮蔽只报更晚启用规则与前项在 trim 后 host 文本相同且 path 文本相同或双方均为 host-only (`.*`/`^.*$`) 的可证明重复；停用前项不算，不能用大小写归一可能改变转义语义的 host 比较。每项须包含规则 ID、稳定 `RuleAuditKind` 与可操作说明；测试须用明显哨兵值验证审计消息/标签不泄露，不得依赖外部网络。
- 规则模板库（`RuleTemplate`/`rule_templates`）必须是编译进程序的本地静态规则定义：不得联网、读取远程配置/镜像、执行脚本或模板求值；模板均默认停用，实例化不得启用或改动动作，语义去重只比较 host、path、action（忽略 id、名称、描述、启用状态），ID 冲突追加 `-2`/`-3` 等唯一后缀。UI 添加模板在编译、热更新或保存任一步失败时必须回滚内存规则并报告错误；不得自动启用、自动联网或绕过审计。每项模板须独立编译且启用状态下通过当前规则审计零发现；新增模板须列出影响域名/动作/第三方风险说明并同步文档与测试。 Xget 示例模板只能作为默认停用的静态 `redirect` 模板，限定 `github.com` 的 Release（含 `releases/latest/download`）/archive 下载路径到公共 `https://xget.xi-xu.me/gh`，不得扩展到 raw host 或任意路径；必须保留第三方公共实例（仅评估/试用、可用性与隐私不保证）的说明，不引入远程插件、脚本或 Node 运行时。
- 本地规则包（`rule_bundle.rs`，阶段 5.5）支持剪贴板导出、严格校验/差异预览与显式确认后的合并/替换规划；不联网、不拉取远程配置、不自动应用。导出严格 JSON `dev-sidecar-gpui.rules` v1、≤1024 条且序列化结果≤16 MiB（超过则拒绝导出，保证导出可回读；与配置 `MAX_CONFIG_RULES` 及 8 MiB 配置加载上限匹配），保留完整静态规则（可能含敏感头/URL，必须警告且不脱敏）；预览≤16 MiB，拒绝未知嵌套字段/版本/空或重复 ID/非法动作正则，只返回相同/同 ID 不同/新 ID/同语义 host+path+action/包中不存在的当前 ID 与计数，不回显值。UI id `rule-bundle-copy`/`rule-bundle-inspect`；选择策略用 `rule-bundle-merge`/`rule-bundle-replace` 只生成待确认提示，必须点 `rule-bundle-confirm` 才应用，`rule-bundle-cancel` 取消。`plan_rule_bundle_apply` 必须纯内存：同 ID 用包内版本，合并保留包外当前规则，替换移除包外当前规则，新 ID 一律强制停用并按包顺序追加；结果≤1024 条且先编译。确认后编译/热更新/原子保存任一步失败回滚内存与热表；覆盖前 `config.json5.bak` 备份。不得把预览说成已应用，剪贴板实际交互需实机验证。
- 本地 JSON5 规则导入（`rule_import`）只接受调用方传入的本地文本（磁盘文件或剪贴板），不得联网、读远程配置或执行任何脚本；本地文件必须先检查是普通文件并按 512 KiB 上限有界读取（读取上限与解析上限一致），不得先把超大文件整体读入内存；读取/大小/UTF-8 失败显示稳定原因且不改现有预览或配置。JSON5 在专用 64 MiB 栈线程解析，文本 512 KiB、单次 256 条上限。仅映射静态可验证的 `redirect` → `Redirect`、`proxy` → `RewriteHost`（`sni = null`、`insecure = false`）；脚本、油猴、`sni`、关闭校验证书字段、动态 `${...}`、头/内容替换、未知字段与非规则段一律逐项拒绝/跳过，原因只写类别不回显值。生成规则默认停用、ID 与既有及本批规则去重，先逐条编译验证；预览后必须用户显式确认才写配置，编译/热更新/保存失败回滚，确认前零写入；不输出原始敏感文本。
- 重叠/可达性分析（`rule_audit`）是纯只读启发式，不得发流量、修改规则/顺序/开关、阻止保存或启动代理。只证明可证明的集合包含（`Unreachable`）、部分重叠（`PartialOverlap`）与需人工审查（`NeedsReview`）；复杂正则路径默认不提示，避免误报；`definitely_disjoint`/`contains`/`provably_intersects` 必须保守，不得把“可能相交”当“必然不相交”，也不得把未知表达式当等价。分析有规模上限（最多对前 500 条启用规则、10,000 对、单模式 256 字符），默认配置零发现；每项只显示规则 ID、分类与可操作说明。`audit_report` 必须返回预算元数据（启用数、已进入规则数、已比较对数、是否因规则/配对上限截断），UI 在 `is_complete()` 为 false 时即使无 finding 也要显示“结果不完整”和计数；不得把截断后的零提示展示成无风险。两个 anchored glob 仅共享后缀不得被证明为相交。
- 交互式修复（`rule_repair`）只从只读审计提示生成计划，核心层只做纯内存规划/应用/撤销，不做 I/O、不发流量、不自动执行。只允许对用户显式确认的、可证明不可达的 `Shadowed` 规则提供“停用”动作（用户可随时重新启用）；执行前必须显示待确认预览，点确认后才写配置，编译/热更新/保存任一步失败都要用 `undo_plan` 回滚内存规则并重新加载旧规则；“复制建议”只写剪贴板、不改配置。禁止静默自动修复、自动调整规则字段或扩大动作范围。
- 非法正则或动作应在保存/编译时给出规则 ID 和可读错误，运行中热更新失败必须回滚到旧状态。规则开关、修复、模板、JSON5 导入与规则包应用在编译、热更新或保存失败后回滚内存规则时，都必须尝试把回滚后的规则重新加载回运行中代理；该热表回滚若失败，提示必须同时报告原始错误与热表回滚错误，并明确运行中规则可能与内存配置不一致、需停止并重启代理，绝不能只显示“已回滚”造成假一致（`rule_rollback_notice` 纯函数）。
- 修改匹配语义时同步更新默认规则校验、文档和边界测试。

### 6.3 代理（`proxy.rs`）

- 单端口同时处理普通 HTTP 代理请求和 `CONNECT`，默认端口 31181。
- `server.max_connections`（默认 512，允许 1–4096）必须限制 accept 后同时活动的客户端连接总数：每个成功连接任务持有 Semaphore permit 到任务结束；超限连接不得 spawn 新任务，只能非阻塞尝试返回 503 后关闭。等待首个请求头必须有 `default_timeout_ms` 上限。普通转发响应的客户端响应头/已读正文前缀写入及响应体每次上游读取/客户端写入（定长、chunked、close-delimited 重分帧与未改写响应）也必须使用该无进展时限，超时在已写部分后只记 Failed 并关闭、不得伪造终止块；本地 Redirect/Block/Mock、本地错误响应与 100 Continue 的整次写入也必须有同一毫秒数的总完成时限（`write_simple_response_with_timeout`/`write_local_response_with_timeout`），超时按写失败且不进入本地 keep-alive；流式上传另受 `server.max_concurrent_stream_uploads`（默认 4，允许 1–64，旧配置兼容）Semaphore 限制：只在实际进入流式上传时以 `try_acquire_owned` 取额度，额满须在发送 100/连接上游前返回 503/Failed，正文发送或失败后立即释放，不覆盖响应下载、不改为排队；非流式转发请求体（未进入流式上传且声明 `Content-Length`/`Transfer-Encoding`）还受 `server.max_concurrent_buffered_request_bodies`（默认 8，允许 1–64，旧配置兼容）Semaphore 限制：读取正文前 `try_acquire_owned`，额满 503/Failed 不读正文、不连上游、不排队；发送完成或失败并读完首段响应后释放并丢弃原缓冲与发送副本，不得把本地响应或无体请求计入，文档须说明保守最坏约 `2 × max_request_body_bytes × 上限`；普通转发响应体流式中继与流式上传还必须由 `server.transfer_total_timeout_ms`（默认 300000，允许 100–86400000，旧配置兼容）的总墙钟预算约束，持续滴速也要在总预算耗尽后记 Failed 并关闭，上传超时映射 504/Failed 且不重试/放池，响应体超时不得伪造终止块；全进程请求还受 `server.max_requests_per_second`（默认 1000，允许 0–100000，0=关闭，旧配置兼容）令牌桶限制，`CONNECT`/解析目标后的 HTTP 各计一次，桶空返回 429/Failed 不排队不重试；另受 `server.max_concurrent_per_target`（默认 32，允许 1–512，旧配置兼容）每目标配额限制：键为 `(协议, 规范化上游主机, 上游端口, 有效 SNI)`，HTTP/HTTPS/WS/WSS 使用实际协议与有效 SNI（HTTPS/WSS 取 `rewrite_host.sni` 或上游主机，HTTP/WS 忽略 SNI），不透明 CONNECT 使用 `connect` 协议键；本地 Redirect/Block/Mock 在取许可前已返回、不计入，MITM 外层 CONNECT 不单独计数而按内层每个请求的实际目标计数，上游池空闲连接不计、只计在途交换/隧道；在读取或流式转发请求体、连接上游或写成功响应头前以 `try_acquire` 非排队获取许可，持有到该次 HTTP 交换、WebSocket 隧道或不透明 CONNECT 隧道结束或失败并自动释放，超限在成功响应头前返回 503/Failed；该配额不构成不透明 CONNECT、WebSocket 或下载的总寿命限制；不透明 CONNECT 可选空闲与不透明 CONNECT/确认 WebSocket 101 可选总寿命分别由 `server.opaque_connect_idle_timeout_secs`（默认 0 关闭，允许 0 或 1–3600）与 `server.tunnel_total_timeout_secs`（默认 0 关闭，允许 0 或 1–86400）控制，默认关闭保持无限长，详见 6.13；统一剩余总预算已实现：以进入请求处理（请求头读取完成后）的 `started` 为起点、`started + transfer_total_timeout_ms` 为截止，请求体读取、上游 TCP/TLS 连接、上游请求写入/flush、响应头读取与跨首读聚合、响应头/正文写回、流式中继、收尾 flush/shutdown、CONNECT 200 写回与 TLS 接受/解密首头读取等所有转发 I/O 均使用 `min(default_timeout_ms, 剩余总预算)`（流式请求体上传整体另由剩余预算包裹，总预算耗尽映射 504/Failed；其内部单次空闲读仍用 `default_timeout_ms` 并映射 400/Failed）；本地生成的状态/错误响应（Redirect/Block/Mock 与 400/429/502/503/504）仍以 `default_timeout_ms` 为整次完成上限，预算耗尽后也能返回映射状态；隧道建立后的中继由 `opaque_connect_idle_timeout_secs`/`websocket_idle_timeout_secs`/`tunnel_total_timeout_secs` 单独控制，不属该预算。须在文档中如实保留以上边界。
- 缓冲请求体（固定 Content-Length 或精确 chunked，含 100 Continue 写）必须由 `read_buffered_body_with_deadline` 用 `min(default_timeout_ms, 剩余总预算)` 包裹从开始到完整缓冲的整次读取；超时返回 400/Failed、释放缓冲额度且不连接上游。内部 framing 错误只输出稳定类别和安全上限，不得把原始 Content-Length/Transfer-Encoding/chunk 长度或行文本拼进响应或日志。带响应头编辑的响应头收集必须先取得 `min(default_timeout_ms, 剩余总预算)` 期限，超时在写客户端前返回 504/Failed，其他读取/改写错误为 502。CONNECT 200 回复、上游请求写/flush、WebSocket 升级初始字节统一走 `write_and_flush_with_timeout`；失败收尾的客户端 flush/shutdown 也必须受期限约束。
- `RunningProxy::start` 绑定监听、加载/创建 CA、创建运行时并启动 accept 循环；
  停止时通过 oneshot 关闭监听并用短 grace period 关闭 Tokio runtime；`Drop` 也必须清理。
- 规则在运行中通过 `RwLock<Arc<RuleSet>>` 原子热替换；端口和服务级 TLS 选项需要重启生效。
- 对命中 `intercept` 的 CONNECT 才用本地 CA 的 `server_config(host)` 做 TLS 终止；
  未命中只建立上游 TCP 隧道。默认只对 CA 签发覆盖匹配主机的叶证书并内存缓存。
- 当前转发模型是有意简化的 **HTTP/1.1，默认每个转发请求独立上游连接并强制 `Connection: close`**：
  移除逐跳头；响应首块读取后流式 `copy` 到客户端，
  **不得把大响应整体读入内存**。禁止悄悄扩大成未经验证的 HTTP/2 或广谱上游连接池。仅有的受控例外：客户端顺序 keep-alive（本地响应、单一定长、单 `Transfer-Encoding: chunked` 与 close-delimited 重分帧转发响应）、WebSocket `101` 原始双工隧道，以及被严格限定的上游 keep-alive 空闲池（见本节后续条目）。
- 本地成功 Redirect/Block/Mock 的客户端 keep-alive 只在 HTTP/1.1 `GET`、无 `Content-Length`/`Transfer-Encoding`/`Expect`/`Upgrade`、无 `Connection`/`Proxy-Connection` 的 `close` token、且首轮 `rest` 为空时允许；响应必须保持准确 `Content-Length` 与 `Connection: keep-alive`。等待下一请求只能用 `default_timeout_ms` 限制的空闲读，每轮重新执行头限制、规则匹配和独立统计；EOF/超时/畸形后续请求安静关闭。转发响应、错误、HTTP/1.0、其他方法、带体帧头、升级或已缓冲后续字节必须 `Connection: close`，不得支持客户端流水线或把未消费请求体当作下一请求。修改 write_simple_response 默认仍须 close，只有本地成功路径显式选择复用。
- 定长转发客户端 keep-alive 仅在请求满足上一条件且非 WebSocket、完整响应头（可跨首读聚合）、状态 200–599、无任何 TE、（204/205/304 视零正文）或恰有一个纯 ASCII 数字 Content-Length 时启用；缺失/重复/非法长度、chunked 或 1xx 立即走原 close-delimited 流式路径。复用必须克隆用户 response_headers 后强制单个 Connection: keep-alive、移除 Proxy-Connection，绝不修改 Content-Length；仅复制精确声明长度，先写已读取的正文前缀、后续流式，超量忽略，提前 EOF/读错记 Failed 并关闭客户端。上游连接是否使用 keep-alive 由后文上游池资格独立决定，不以客户端允许复用为前提；只有满足该资格且完整定长无多余字节满足条件时放回空闲池，否则/其他响应不得池化；不写入头/正文日志，仅记录实际写给客户端字节。
- chunked 转发客户端 keep-alive 仅在请求满足上一条件且非 WebSocket、完整 HTTP/1.1 响应头（可跨首读聚合）、状态 200–599 且非 204/205/304、恰有一个 `Transfer-Encoding` 头且其值忽略大小写与首尾空白后等于 `chunked`、无任何 Content-Length 时启用；多 TE、`gzip, chunked` 等组合/未知编码、CL+TE、HTTP/1.0、1xx/101 立即走原 close 路径。复用必须克隆用户 response_headers 后强制单个 Connection: keep-alive、移除 Proxy-Connection，保留 Transfer-Encoding 与原始分块帧；不得整体缓冲响应体，不得重写、解压或跳过 trailer。继电器必须按增量流式解析并原样写给客户端：十六进制长度（含扩展）、数据块后 CRLF、零长度块后的 trailer 行与空行；长度行/trailer 单行上限 8 KiB、trailer 总量上限 64 KiB。提前 EOF、读写错误、非法/溢出长度、缺失 CRLF 或超限须记 Failed 并关闭客户端，错误文本不得回显分块行或正文；终止块之后的额外上游字节忽略。上游请求是否使用 Connection: keep-alive 由后文上游池资格独立决定，不以客户端复用资格为前提；chunked 响应只有在分帧完整、终止块与空 trailer 行后无多余字节（clean=true）且 response_allows_upstream_keep_alive 满足时按后文上游池条目放回池；存在多余字节、帧错误或响应不允许保持时丢弃上游连接，不得池化；其他请求仍使用 Connection: close，不得池化；不写入头/正文日志，仅记录实际写给客户端字节。
- close-delimited 转发客户端 keep-alive 仅在请求满足上一条件且非 WebSocket、完整 HTTP/1.1 响应头（可跨首读聚合）、状态 200–599 且非 204/205/304、无任何 Content-Length 或 Transfer-Encoding 时启用；HTTP/1.0、任何 TE（含 identity）、任一 CL、1xx/101 立即走原 close 路径。复用必须克隆用户 response_headers 后强制单个 Connection: keep-alive、移除 Proxy-Connection、写入 Transfer-Encoding: chunked 并移除 Trailer，不得整体缓冲响应体或改写正文。继电器按已读取的正文前缀（若有）及后续每次上游读取（最多 16 KiB）各编码为十六进制长度 chunk 原样流式写给客户端；仅在干净 EOF 后写 `0\r\n\r\n` 并允许复用；上游读错或写客户端出错须记 Failed、关闭客户端且绝不写终止块，错误文本不得回显正文。上游请求是否使用 Connection: keep-alive 由后文上游池资格独立决定，但 close-delimited 响应依赖 EOF，完成后丢弃上游连接、不得放回池；其他请求仍使用 Connection: close，不得池化；不写入头/正文日志，仅记录实际写给客户端字节（含生成的分块帧与终止块）。
- 上游 keep-alive 空闲池资格与客户端 keep-alive 资格相互独立：仅对非 WebSocket、未命中用户态 DNS 路由、方法为 GET/HEAD/OPTIONS/TRACE 且无任何 Content-Length/Transfer-Encoding/Expect/Upgrade 头或请求体 framing（含零长度 CL/chunked 空体也不合格）的转发 HTTP/1.1 请求发送 Connection: keep-alive 并允许取用/放回池；客户端 HTTP/1.0、Connection: close 或其它仅影响客户端复用的条件不排除上游池资格。POST/PUT/PATCH/DELETE/未知方法、任何带请求体/非幂等/Expect/Upgrade 请求仍发送 Connection: close 且不池化、不重试。只有在 max_header_bytes 内完整读取 HTTP/1.1 响应头（含跨首读聚合）、状态 200–599、Connection/Proxy-Connection 非空 token 仅 keep-alive（缺失允许），且响应为完整读取无多余字节的定长正文/完整合法 chunked（或 HEAD 响应按无消息体处理：无 Transfer-Encoding、Content-Length 若存在须为唯一纯 ASCII 数字，且头后未预读任何字节）时才可放回。池 key 必须含 scheme/上游 host/port/有效 SNI/insecure（HTTP 忽略 SNI/insecure）；上限 30 秒空闲、每 key 4 条、总量 16 条，无后台清理/预建/健康检查；停止代理时丢弃全池。池中陈旧连接写请求、flush 或首读失败须丢弃并仅对同一安全无体请求重试一次新连接；新连接失败按原 502/504 记录 Failed，重试不重复计数。close-delimited/错误/分帧不完整/多余字节/响应 Connection 不允许保持等不得放回；不得扩大到 HTTP/2、非安全方法、带体或非幂等重试。非复用客户端的可池化定长/chunked/HEAD 响应必须强制 Connection: close、移除 Proxy-Connection 并应用用户 response_header_edits 后关闭客户端，不向上游池传递客户端 close 意图。不写头/正文日志，仅记录实际写给客户端字节。
- 响应头跨首读分块（阶段 4.1）：对满足客户端复用请求条件，或满足上游池资格的安全无体请求（非 WebSocket）的转发，若首次上游读取未包含完整响应头，代理继续读取直至空行结束，头总长度受 max_header_bytes 限制；首次读取仍受 default_timeout_ms 约束，聚合阶段后续读取共享一个不超过 default_timeout_ms 的完成截止时间。仅缓存有界响应头及随最后一次读取带入的正文前缀（每次读取最多 16 KiB），正文由既有继电器继续流式转发，不得整体缓冲。完整头到达后仍按原定长/chunked/close-delimited 条件判断复用并应用 response_header_edits；不满足复用条件时继续原关闭路径。聚合阶段超限、提前 EOF、读错、畸形头在写客户端前映射为 502/Failed 并关闭，超时映射为 504/Failed；错误文本不回显头部内容。
- 请求体上限 `max_request_body_bytes`、请求头上限 `max_header_bytes`、超时 `default_timeout_ms`
  必须对所有新路径生效。当前支持单个 `Transfer-Encoding: chunked` 请求体：必须流式解析分块（含扩展）、
  解码后的正文严格受上限约束并整块缓冲，trailer 有界读取但不转发；上游移除 `Transfer-Encoding`、
  `Trailer`、`Expect` 与原 `Content-Length`，按解码字节数重写 `Content-Length`。仅接受精确的
  `chunked`（`identity` 可忽略），必须拒绝未知/多层编码、`chunked` 与 `Content-Length` 共存、冲突长度、
  非十六进制长度、缺失 CRLF、提前 EOF 和超长长度行/trailer。下限/上限/大小检查不得用 `unwrap` 或可溢出的加法。
- 客户端对将被转发的有正文请求发送 `Expect: 100-continue` 时，代理先回复 `HTTP/1.1 100 Continue`
  再读取；本地 Redirect/Block/Mock 直接返回最终响应，不读取请求体。上游已拿到缓冲正文，不得转发 `Expect`。
- `rewrite_host` 的请求头编辑在剥离原逐跳头/`Expect`、重写 `Content-Length` 后应用（覆盖同名头时必须先过滤原值，新增值按校验后的静态文本输出）；响应头编辑必须先收齐受 `max_header_bytes` 限制的完整响应头，保留状态行和未修改头/正文帧边界，头处理失败映射为 502/Failed，正文继续流式 `copy`，不得整体缓存。直接/Pass 路径与空映射保持原行为。
- WebSocket 升级必须严格识别：仅 `GET`、无 `Content-Length`/`Transfer-Encoding`、`Connection` token 含 `Upgrade` 且恰好一个 `Upgrade: websocket`。转发时由代理重建 `Connection: Upgrade`/`Upgrade: websocket`，保留 `Sec-WebSocket-*` 与握手扩展头且禁止头编辑修改；`read_head` 剩余字节不得丢失，需在等待上游响应前写给上游。仅上游 `101` 才切换为原始双向字节隧道；任何非 101 按普通响应处理。默认 `server.websocket_idle_timeout_secs = 0` 且 `server.tunnel_total_timeout_secs = 0` 时使用既有 `copy_bidirectional` 且不设空闲/总寿命超时；显式开启任一限制后见 6.12、6.13。101 后不解析帧、不把隧道缓冲为整体；隧道正常或中断时都只记一条 `TrafficRecord`（101/Forwarded 或 Failed）。HTTP/2 Extended CONNECT 与其他 Upgrade 协议不在范围内，必须按普通请求剥离升级头或明确不支持。
- 上游失败映射为 502/504 等可理解响应并记录 `Outcome::Failed`；成功转发记录 `Forwarded`；
  本地重定向、阻断、Mock 分别记录 `Redirected`、`Blocked`、`Mocked`，不得误计数。
- 向客户端写完 EOF 与统计记录之间可能有调度竞态，测试必须轮询等待或使用同步点，不用脆弱的 sleep。
- 不要记录重复或相互矛盾的统计；一次请求只落一条 `TrafficRecord`。

### 6.4 证书（`ca.rs`）

- 首次使用自动生成 ECDSA P-256 根证书；根 CA 有效期约 10 年，叶证书约 365 天；
  私钥写到 `ca/root-ca.key`（Unix 设 0600），证书为 `ca/root-ca.crt`，主题为
  `DevSidecar Rust Local Root CA`。
- CA 材料只在数据目录和内存缓存中存在；缓存键为归一化小写主机名；相同主机在续签窗口前复用同一 rustls `ServerConfig`。叶证书缓存必须有 365 天有效期、到期前 1 天续签（可注入时钟测试）、最多 256 个主机条目并按最久未使用淘汰；淘汰不得影响已持有 `ServerConfig` 的活跃连接。
- `CertificateAuthority::reset` 仅允许在代理停止时由 UI 调用；重新生成后界面必须警告先移除系统信任存储中的旧根。Windows 安装只可启动 `certutil` 流程，UI 必须通过 `ds_core::certutil` 有界执行器后台等待其退出（变更命令最多 300 秒，超时会结束直接子进程；hashfile/store 查询 15 秒、输出上限 4 MiB）；退出码为 0 后必须以 `certutil -hashfile <证书> SHA1` 的完整 40 位指纹核对 `certutil -user -store Root` 列表，只有精确命中才显示成功提示，未命中为警告、核验命令失败为错误；列表命中只是 store 成员检查，不得声称已验证系统策略、链构建或浏览器实际信任。Windows 移除当前根证书信任必须只操作当前用户 Root：先在后台计算当前 `ca/root-ca.crt` 的 SHA-1 并只读检查 store 是否包含该完整指纹，界面显示待确认，用户显式点击确认后才调用参数数组 `certutil -user -delstore Root <40位SHA1>`；执行前再次核对当前文件指纹与待确认值一致，退出后必须重新列出 store 核验该指纹已不存在才显示成功，仍存在为警告、命令失败/超时（300 秒，kill/wait）为错误。删除只移除该指纹的当前用户信任，不删本地证书、不静默清理其他证书或旧根；正在安装/移除/有待确认移除时拒绝重新生成或发起另一证书操作。其他平台只显示中性手动指引，不得用成功样式；跨平台自动安装/移除与更完整的信任验证仍未实现。
- CA 证书与私钥必须先完成生成/加载自校验，再通过共享私有原子写入器写临时文件和提交；读取常规根证书/私钥与 CA 回滚副本必须要求普通文件并按 1 MiB PEM 上限有界读取，`root-ca-pair.intent.json` 的 metadata 与 `take(上限+1)` 二次读取均受 256 KiB 上限约束，超限/非普通/非 UTF-8 报错并保留原证据；reset 不得先删除可用旧证书/私钥再生成。两文件提交必须先写入私有严格 JSON 提交意图 `ca/root-ca-pair.intent.json`（v1，`deny_unknown_fields`，上限 256 KiB）：记录上一证书/私钥的 SHA-256 或缺失状态、待提交的新证书和私钥 PEM；意图也经共享私有原子写入器创建（Unix 0600/Windows 受保护 DACL），含新私钥副本，提交完成或同步回滚成功后删除。`ensure`/`reset` 在读取常规根证书对或继续生成前先恢复未完成意图：新证书对必须先经 `from_pem` 自校验；目标文件等于待提交值或仍等于意图记录的上一值/缺失状态时，经私有原子写入补齐新证书/私钥并随后删除意图；任一目标既非上一状态也非新值、意图损坏/版本不符/超限/不是普通文件时必须报错并原样保留目标、意图证据，不得猜测、覆盖或自动删除。`reset` 先恢复遗留意图，再生成新的提交意图；常规写入失败必须尝试恢复上一证书/私钥对且仅两者都恢复成功才清意图，回滚或清理失败保留意图供下次恢复并报告。公共 `ensure`/`reset` 在读取/恢复意图、读取常规根证书对或继续生成前必须获取 `ca/.operations.lock` 的私有独占 OS 文件锁（标准库 `File::try_lock`，锁文件经 `state_file::open_private_lock` 创建，Unix 0600/Windows 受保护 DACL，不删除）；等待最多 5 秒（10 ms 重试），超时或 OS 锁错误在修改任何 CA 文件前报错。锁覆盖意图恢复/根证书读取/生成/提交全过程，持锁句柄随函数返回或 panic unwinding drop，进程退出/崩溃由 OS 释放；私有 `generate` 只允许由已持锁的 `ensure`/`reset` 调用。该锁不防外部工具绕过锁、手工删除/替换锁或 CA 文件、硬件损坏；UI 仍必须阻止并发安装/重置且只在代理停止时重置；不声称断电/硬件损坏绝对持久性，也不替代系统证书 store 原子性或信任验证。
- Windows 证书命令统一由 `ds_core::certutil` 的 `CertutilRunner` 有界执行与 fake-runner 测试覆盖：addstore/delstore 300 秒、hashfile/store 15 秒，stdin 为空、stdout/stderr 独立线程排空并截断到 4 MiB；超时 kill/wait 直接子进程，不承诺清理继承管道的后代；Root 列表截断必须报无法确认而非 false。UI 安装/移除预览/确认在运行中拒绝重复点击，一次流程只产生一个结果；真实 certutil 与 store 交互仍由用户实机验证，不在 CI 触碰系统证书。GPUI 启动时的 CA 材料准备（`CertificateAuthority::ensure`：意图恢复、文件锁等待、读取或生成并自校验）与“重新生成根证书”（`CertificateAuthority::reset`）均在后台线程（`ds-ca-init`/`ds-ca-reset`）执行，结果经 `CaCompletion` 由 UI tick 应用；准备期间页面显示“准备中”，安装、移除预览/确认与重新生成被拒绝；重新生成使用 `CaResetUi` 单在途操作与操作 ID，未知/过期结果丢弃，线程启动失败立即报错并释放操作槽，成功才更新指纹并提示移除旧根，失败保留可显示的旧指纹状态并显示错误，不留假成功。Windows 安装/移除流程也在各自后台线程内调用 `ensure`，成功后经 `CaCompletion::Fingerprint` 回传指纹；非 Windows 安装提示分支的 `ensure` 同样在后台线程 `ds-ca-guide` 执行并经 `CaCompletion::InstallGuide` 显示手动信任指引（线程创建失败回退同步；GPUI 未在该平台构建验证）。
- 证书 PEM 的 SHA-256 前缀仅用于界面人工核对；它不是完整证书指纹替代品，不要用于安全决策。
- rustls 使用与 rcgen 共用的 `ring` provider；相关 `#[allow(deprecated)]` 是对 ring 后量子提示的
  有意限定，升级密码库时重新评估，不要随意扩散 allow。
- 不把演示证书、固定私钥或真实用户私钥写入仓库/测试夹具。

### 6.5 统计与日志（`stats.rs`）

- 环形缓冲最多 300 条；UI 流量页最多展示最近 80 条；`total` 等计数为本次代理运行累计，`reset` 时清零；
  `reset` 不清空历史日志文件。
- 日志路径 `logs/traffic.jsonl`；字段变更需保持向后兼容或提升 `version` 并写迁移说明。
- `config.logs.max_file_bytes`（默认 16 MiB，允许 1024–1073741824）与 `logs.max_archived_files`（默认 4，允许 0–32）须有默认值、字段/旧配置兼容、校验、文档与测试。活动文件非空且追加本行及换行会超阈值时先轮转；单条 JSON 不拆分，空活动文件可写入一条自身超阈值的记录，下一次写入前先轮转。归档命名 `traffic.jsonl.1`…唯一连续数字且 1 最新；写入前清理越界或非规范数字后缀；`max_archived_files = 0` 轮转时仅保留一个活动文件。不要靠删除失败测试或放宽边界来变绿。
- 带日志的 `Stats::record` 必须由进程内写入互斥量串行覆盖序号分配、大小检查、轮转、追加与健康更新；不得只锁内存计数后在锁外并发轮转/追加。轮转/归档清理/完整行追加/flush 的整个阶段还必须持有同目录私有 `<日志文件>.lock`（如 `logs/traffic.jsonl.lock`）的独占 OS 文件锁：锁文件经共享私有原语创建（Unix 从创建起 0600、Windows 受保护 DACL），只读打开或绑定不删锁文件，句柄 drop 释放锁；不得仅用进程内互斥量声称跨进程安全。获取锁必须有界重试（当前 500 ms、5 ms 间隔，不阻塞代理主路径），超时或 OS 锁错误只使本次日志行失败并通过 `log_write_failures`/`last_log_error` 可见，内存统计继续且不重试/不丢整批。每个进程内 `Stats` 序号仍独立；跨进程锁保证轮转/行不交叉，不保证不同实例的 seq 全局唯一或顺序单调。协作的本应用实例共用同一数据目录且不删除/替换锁文件时受保护，外部工具绕过锁或手工删锁不在保证内。写入采用一次完整行 `write_all`（含换行）后 flush；正常并发不能交叉或半行，真实 I/O 中断/部分写失败须通过健康状态暴露而非宣称原子持久化。
- 日志文件必须经 `state_file::open_private_append` 或等价私有原语打开：Unix 从创建起 0600，Windows 写入前收紧为所有者/LocalSystem 受保护 DACL；既有活动文件打开时也收紧。归档改名继承权限；不得先按默认宽权限创建敏感日志再 chmod。若改轮转实现须保持此顺序。日志目录及外部手动副本不在权限保证内。
- 内存统计与文件写入都在 `Stats::record` 中完成；文件写入失败不影响代理主路径，但不得把敏感信息补进日志。`StatsSnapshot` 的 `log_enabled` 仅表示路径已配置；`log_write_failures` 累计失败，`last_log_error` 记录最近错误并在成功写入后清除、累计次数保留；流量页须非阻断显示警告，不显示虚假成功或清除内存统计。open/write/flush/清理/轮转错误都不能吞掉。
- UI 每约 800ms 读取快照；`clear_recent` 只清显示队列，不清累计计数与历史文件。

### 6.6 系统代理（`system_proxy.rs`）

- Windows 后端只操作当前用户 `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings`， 写入 `ProxyEnable`、`ProxyServer`、`ProxyOverride` 并调用 WinINet 刷新；写入顺序为先 `ProxyServer`、再 `ProxyOverride`（空 bypass 为删除该值），最后写 `ProxyEnable=1`；从原值恢复时同样先恢复 `ProxyServer`/`ProxyOverride`，最后恢复或删除 `ProxyEnable`，使中途字段写入失败不会先激活半更新的端点；`system_proxy.protocols` 默认 `http_and_https`，`https_only` 时写 `ProxyServer=https=endpoint`；`status()` 的展示端点从 `https=...` 归一化为 `host:port`，原始 `ProxyServer` 仍保存在 `observed` 中用于完整归属比对；不修改 HKLM。
- macOS/Linux GNOME 后端位于 `system_proxy/portable.rs`：只通过可注入 `CommandRunner` 以参数数组调用 `networksetup`/`gsettings`，禁止 shell/sudo；macOS 只处理 `-listallnetworkservices` 中未禁用服务，Linux 首版只支持 GNOME schema 并最后写 `mode=manual`；Linux 必须按 `XDG_CURRENT_DESKTOP`/`XDG_SESSION_DESKTOP`/`DESKTOP_SESSION`/`GNOME_DESKTOP_SESSION_ID` 识别 GNOME 会话，非 GNOME 桌面不声明支持且不执行 `gsettings`。地址必须校验 ASCII 主机/IPv4 或方括号 IPv6 + 有效端口；绕过项拒绝控制字符/超限。真实 `SystemCommandRunner` 必须把 stdin 置空、stdout/stderr 分别用独立线程有界保留并排空（每流最多 64 KiB），以 20 ms（且不超过超时/4）轮询 `try_wait`，单条命令超过 15 秒必须 `kill`/`wait` 直接子进程并显式报错，避免管道满死锁与无限等待；超时/等待错误不 join 输出线程，因后代进程可能继承管道而继续持有句柄，不得把该模式描述为已终止整个进程树；正常退出可 join。测试只用受控参数数组验证成功/非零退出/超时返回时限与输出截断，不调用真实系统写命令。`status()` 必须返回 `Result`，状态/输出读取或解析失败必须上抛或显示为状态未知，绝不得回落为 `enabled=false`；macOS `networksetup` 输出必须校验 Enabled、Server、Port，已启用但 port 0/缺失字段报错。Linux GNOME 与 macOS 均已在 fake runner 中捕获/恢复原配置；macOS 按启用服务保存 HTTP/HTTPS 启用状态、端点与 bypass，忽略 `*` 禁用服务，空 bypass 用 `Empty` 清除，服务列表变化时拒绝恢复，启用认证的代理拒绝自动捕获/恢复；macOS 启用与恢复都先写入全部启用服务的端点与绕过列表，再统一切换各服务 HTTP/HTTPS 状态，部分写入失败时不会提前开启任意服务；CI 仅覆盖 Windows/Linux 上的 fake，macOS 实机未验证必须标注。GPUI 中用户触发的“设为系统代理”“恢复原配置”、启动代理后的自动设置与操作后的状态读取均在后台线程（`ds-system-proxy`/`ds-system-proxy-status`）执行，经 `SystemProxyUi` 保证同一时刻至多一个在途操作（运行中重复点击只提示、不重复执行），且只接受最新一次状态刷新（旧结果丢弃）；结果由约 800 ms 的 UI tick 应用到状态与提示。停止代理、退出窗口与“重试恢复”的归属状态恢复（工具链代理键清理与系统代理还原）也在后台线程 `ds-restore-owned` 执行（`start_restore`/`RestoreTrigger` → `RestoreReport` → UI tick 的 `handle_restore_completion`）：同一时刻至多一个恢复在途；窗口关闭时若需恢复则先保持窗口打开，成功后才 `cx.quit()`，失败显示阻塞恢复面板；恢复进行中再次请求退出会记录 `exit_requested`，成功完成后退出、失败按退出上下文阻塞；恢复进行中的“取消退出”会标记 `restore_cancelled`，该次恢复完成后不自动退出；恢复期间阻止启动代理、系统代理按钮与开发工具配置操作；线程启动失败按恢复失败阻塞而不是放行。启动对账（`recover_compensation`/`status`/`recoverable_ownership`）在后台线程 `ds-system-proxy-startup` 执行，经 `SystemProxyCompletion::Startup` 由 UI tick 的 `handle_system_proxy_startup` 应用（归属标记、状态与提示语义与原先同步版本一致；线程启动失败回退为同步对账）；读取期间系统页显示“读取中”，启动/停止代理、系统代理按钮与窗口关闭先等待：关闭请求记录 `exit_requested`，对账完成后若仍有归属则启动后台恢复并退出、否则直接退出。开发工具配置操作（应用代理、切换包源、恢复）在后台线程 `ds-toolchain` 执行，经 `ToolchainCompletion` 由 UI tick 的 `handle_toolchain_completion` 应用状态与提示；同一时刻至多一个在途操作（恢复进行中或已有在途操作时拒绝并提示），未知/过期操作 ID 的结果丢弃；线程启动失败立即报错并释放操作槽，不留假成功；执行期间页面显示后台执行提示。启动时的工具链恢复（`recover_pending_all`）与状态检查（`inspect_all`）在后台线程 `ds-toolchain-startup` 执行（线程创建失败回退同步），结果经 `ToolchainCompletion::Startup` 由 UI tick 应用；检查期间开发工具页显示检查提示并拒绝开发工具配置操作，失败提示与既有错误提示合并显示。本地代理启动（绑定监听、加载/生成 CA、创建 Tokio 运行时）在后台线程 `ds-proxy-start` 执行，结果由 UI tick 应用；启动期间顶部按钮显示“正在启动…”，重复启动提示稍候，停止代理与重新生成根证书被拒绝并提示，窗口关闭先等待（记录 `exit_requested`，启动完成后按归属状态后台恢复再退出或直接退出，且不触发自动设置系统代理）；线程创建失败立即报错且不启动代理。portable 系统代理操作共享 60 秒总预算（`begin_operation_budget` 线程局部作用域；嵌套入口复用外层截止，覆盖 `enable_owned`/`disable_owned`/`recover_compensation`/`recoverable_ownership` 及直接 `status`/`enable`/`disable`），每条命令超时取 `min(15 秒, 剩余预算)`，预算耗尽在启动任何后续命令前报错；该预算不等于操作可取消/可中断子进程，Windows 注册表路径不受该预算约束。系统代理操作支持协作取消：`SystemProxyOperationControl` / `begin_operation_control` 把取消标志绑定到操作线程，portable 在每条外部命令前、Windows 在每个注册表字段写入前检查，取消后停止后续步骤；当前已运行的子进程或注册表调用不会被打断，不承诺回滚已写入字段；启用失败后的补偿与回滚在抑制取消的作用域内执行。GPUI 的 `SystemProxyUi` 保存当前操作的取消控制，系统页在操作进行中显示“取消系统代理操作”，完成提示区分成功、取消（警告检查/重试）与失败。其他 Unix 仍返回可操作错误。
- 其他非 Windows 目标必须返回可操作错误，UI 说明手动配置；不得假装成功。
- UI 的 `system_proxy_owned` 标志表示“当前系统代理是否由本次应用运行设置”，只有它为真时
  自动恢复才应恢复应用前的系统代理设置；停止代理和退出应用都会尝试恢复，并报告失败。
- 系统代理归属必须持久化到 `<数据目录>/system_proxy/ownership.json`：当前 v3 记录 endpoint、平台原配置与应用后受管字段快照 `applied`（`ObservedSystemProxy`，可缺省为 legacy 回退）。Windows 原值与应用后字段为可空的 `ProxyEnable`/`ProxyServer`/`ProxyOverride`；Linux GNOME 为 `mode`、HTTP/HTTPS `host`/`port` 与 `ignore-hosts`（可能含用户原代理地址，按本机私密数据处理）；macOS 为每个启用网络服务的 HTTP/HTTPS 启用状态/端点与 bypass 域名（忽略 `*` 禁用服务，可能含原代理地址）。归属文件必须使用共享私有原子写入器，不得先删除旧记录再 rename；失败时旧记录必须仍完整可读。加载归属/补偿记录必须要求普通文件并按 1 MiB 上限有界读取（metadata 预检 + `take(上限+1)` 再校验），非普通文件/超限/非 UTF-8 报错且不删除或覆盖原记录，不得先整文件读入内存。旧 v1 仅 endpoint、旧 v2 无 `applied` 的完整或端点记录仍兼容并走端点匹配回退；旧版本带 `applied`、未知版本/字段无效或仅含其他平台字段而不能恢复的记录须报错且不得猜测或清空当前代理。快照长度按字段区分：`ProxyServer` 最多 8 KiB，`ProxyOverride`（原值与 `applied`）最多 256 KiB，均拒绝控制字符；旧版 dev-sidecar 写入的约 19 KiB `ProxyOverride` 与配置允许的 128 项 × 1024 字节分号列表必须可保存、加载与比对，不得再按统一 8 KiB 上限拒绝。`Config::validate` 必须调用共享 bypass 校验（最多 128 项、每项最多 1024 字节、拒绝控制字符、去首尾空白并丢弃空项），非法 bypass 在配置加载/保存时即拒绝；`enable_owned` 仍须在启用前再次校验。`enable_owned` 修改前先校验并规范化 bypass、保存归属与当前平台原值（Linux 读取全部六个 GNOME 键后校验，任一读取/解析失败不得修改），由原值/GPU 配置与 `system_proxy.protocols` 计算预期 `applied`：默认 `http_and_https` 时 Windows 启用 `ProxyEnable=1`、`ProxyServer=endpoint`、非空 bypass 的 `ProxyOverride` 为分号连接、空则缺失；`https_only` 时 Windows `ProxyServer=https=endpoint`；GNOME 默认 `mode=manual`、HTTP/HTTPS 同 endpoint，`https_only` 时 HTTP host 为空且 port 为 0，非空 bypass 替换 ignore-hosts、空则保留原 ignore-hosts；macOS 默认预期每个启用服务的 HTTP/HTTPS 端点均为 endpoint，`https_only` 时 web 为禁用空端点、secure 为 endpoint，非空 bypass 替换各服务绕过列表、空则保留。按后端参数数组能力执行，中途失败必须尝试用同一平台恢复原值，恢复成功才清标记，恢复失败保留标记并报告组合错误。未取得当前状态（`status()` 返回 `Err`）时，归属判断、恢复与启用失败后的清理都不得把未知解释为关闭或非归属，必须保留记录并报告无法确认。Windows `status()` 读取原始三字段（`ProxyEnable` 数值、`ProxyServer`、`ProxyOverride`），Linux GNOME `status()` 始终读取并校验全部六字段并返回 `observed`，仅 `mode=manual` 时 `enabled=true` 且展示端点（HTTP 为空时展示 HTTPS），非 manual 返回 `enabled=false`/`server=None`；macOS `status()` 返回全部启用服务的完整观察。`ownership_matches` 先要求 `supported && enabled && server == endpoint`，仅当记录 `applied` 与实时 `observed` 同时存在时要求完全相等；任一缺省（v1/v2 或 macOS 无观察旧记录）才回退端点匹配。`disable_owned` 仅在上述匹配成立且有当前平台快照时恢复原值后清标记；Windows 恢复原三值，Linux GNOME 依次恢复 `ignore-hosts`、HTTP/HTTPS host/port，最后恢复 mode 以防半恢复时提前激活；无匹配快照的旧 v1 仍关闭为直连，旧 macOS 无快照记录同样走该兼容路径。v3 下 Windows 任一原始字段（含 ProxyOverride 缺失/变化/ProxyEnable 非 1）或 GNOME HTTPS、ignore-hosts、host/port 等外部变化必须判为不匹配、拒绝恢复覆盖并保留记录；旧 v2 与无观察旧记录仍只按端点比对，不能声称检测其未观察字段。Windows 空 bypass 必须删除旧 `ProxyOverride`。启动对账只认当前仍匹配记录 endpoint 且（若两侧有观察快照）完整字段一致的遗留，不覆盖用户后来的代理选择；损坏/版本不符记录显式报错，`Drop` 只尽力清理，不得把进程内布尔值当作崩溃恢复依据。启用失败或恢复中断的补偿：当 `enable_owned` 启用系统代理失败且归属记录带 `applied` 观察时，必须在尝试回滚前用共享私有原子写入器保存 `<数据目录>/system_proxy/compensation.json`（严格 JSON v1、`deny_unknown_fields`，含 `endpoint`、`original`、`applied`、`restored_fields` 已按原值核验的字段标签与原因类别 `reason = "enable_failed"`）。当 v3 快照与实时完整观察一致、恢复原值前必须先保存同格式的 `reason = "restore_failed"` 补偿记录，成功后清理；恢复过程中取消则更新为 `reason = "restore_cancelled"`；不可放宽归属判断，补偿记录写入失败必须保留归属并报错。只有实际收到 `OperationCancelled` 才可提示取消，普通错误和补偿失败不被取消请求掩盖。`recover_compensation` 按 `observed` 逐字段比较：等于原值记入已恢复、等于 `applied` 为待恢复、既非原值也非 `applied` 为外部冲突；存在冲突时绝不调用恢复命令、不覆盖、保留补偿与归属记录并只报告字段标签（不回显值）；全部等于原值才清补偿与归属记录；仍有待恢复字段时调用平台恢复并重新读取核验，更新 `restored_fields` 后保留记录以便重试；恢复命令失败但状态核验已全部为原值时仍可清理。`enable_owned` 与 `disable_owned` 开始前必须先完成遗留补偿记录；GPUI 启动时在后台线程调用 `recover_compensation` 并把失败显示为非阻断错误并保留归属标记（见下文启动对账）。无 `applied` 的旧记录保持原有整体 `restore_original` 路径。补偿记录损坏/未知版本/平台不一致/字段越界须报错并原样保留，不得猜测或覆盖。macOS/Linux/Windows 真机验证仍属未完成；Windows/GNOME/macOS 的完整字段只由 fake/纯状态测试验证，未在目标机真实改写验证。
- 自动设置必须由 `system_proxy.auto_enable` 控制；系统代理地址取 `server.client_address()`，
  `0.0.0.0` 对客户端映射为 `127.0.0.1`。不要加入 PAC 脚本、服务安装或 UAC 提权。
- 退出/停止恢复保护（`exit_guard` + 窗口关闭拦截）：本应用仍拥有系统代理或已应用工具链代理时，停止/退出前必须尝试恢复；恢复失败或仍有归属时，**不得静默退出或显示假成功**，必须以阻塞式可操作提示（失败原因、重试恢复、手工恢复指引、明确强制退出）让用户决策。`evaluate_recovery` 对每个已拥有资源要求明确结果，缺失恢复结果必须判失败并带资源名与原因，绝不能当成功；生产 `perform_restore`（经 `start_restore` 后台执行并由 `restore_completion` 决定后续）、停止、重试与退出必须共用该状态机，不另行以空 reasons 放行。不可读/无效的工具链快照不得被视为“无归属”。`apply_decision` 的重试保留最新失败原因并累加次数；`blocked_message` 可操作且只透传供给原因。`exit_guard` 纯逻辑、可注入恢复结果以测试，核心层不读写注册表；窗口关闭若遇启动对账（系统代理/工具链）、本地代理启动、系统代理或工具链后台操作仍进行中，记录 `exit_requested` 并等待这些任务完成后再基于缓存的工具链状态与系统代理归属决定退出或启动后台恢复；退出判断不在 UI 线程同步 `inspect_all`，恢复线程仍重新检查实际状态。`Drop` 只做尽力清理（直接调用清理 helper，不再额外扫描工具链状态），不承担交互阻塞。重试成功才允许退出；`强制退出` 是用户显式选择的例外，须提示配置可能未恢复。新增平台支持时保持“先记录归属，再修改；恢复失败可见”的原则，并加平台条件编译测试。
- 开机自启（`autostart`）：仅写当前用户 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 的 `DevSidecarGPUI` 值，无管理员/UAC/服务，默认关闭；只有用户显式点击开关才写或删，删除只删本应用值。`AutostartRegistry::read` 只把明确 NotFound（Run 项或值不存在）当作未设置；权限、类型/解码或其他错误必须返回可读错误，UI 不得显示为已关闭。命令由 `command_line` 校验（非空、无控制字符、Windows 下须 `.exe`、参数不含双引号/控制字符）并加引号；`plan` 区分启用/禁用/已存在但路径不同（`Overwrite` 需用户确认，不得静默覆盖旧路径）；注册表经 `AutostartRegistry` trait 注入，测试用内存 fake 与纯结果解析 helper，绝不在 CI 触碰真实注册表。配置字段 `autostart: bool` 默认 false，须有校验/文档/测试。

### 6.7 开发工具配置（`toolchain.rs`）

- 只管理用户级 Git（`http.proxy`、`https.proxy`）、npm（`proxy`、`https-proxy` 与可选 `registry`）、pip（`[global] proxy` 与可选 `index-url`）、Yarn 1.x Classic（`~/.yarnrc` 的 `proxy`、`https-proxy` 与可选 `registry`，不使用 `=`）以及 Yarn Berry（`~/.yarnrc.yml` 顶层 `httpProxy`、`httpsProxy` 与可选 `npmRegistryServer`，不读取/改写项目级 rc）的**本地 HTTP 代理及 npm/pip/Yarn 包源预设**配置。应用/切换必须由用户显式点击触发，不得在启动代理时自动写入；代理按钮要求本地代理运行，包源按钮不要求；不得修改项目级配置、系统环境变量、注册表或工具信任库。显式包源是持久设置，停止代理/退出应用不得自动撤销。
- 安全底线：不得关闭 `http.sslVerify`、`strict-ssl` 或任何 TLS 校验，不得自动安装根 CA，不得在启动或代理应用时自动新增/切换软件源。代理地址必须是带端口的 `http://` 地址，不接受内嵌凭据、路径、查询串、片段或控制字符；软件源只能来自下一条的显式 HTTPS 预设按钮。
- 包源仅支持开发工具页显式预设：npm 官方/npmmirror/腾讯云/华为云的 HTTPS `registry`，pip 官方/清华/阿里云/腾讯云/华为云的 HTTPS `[global] index-url`；预设表由 `ds-core::package_source_presets` 单一提供并须有纯函数测试逐条校验 HTTPS/无凭据/无查询串/唯一性与三种 shell 片段可用性，UI 不得另维护副本或把静态预设宣称为可用性/完整性背书。核心入口只接受 https URL，拒绝内嵌凭据、查询串、片段、空白/控制字符；只写该单键并规整重复受管键，不修改或清理 `@scope:registry`、`extra-index-url`、`trusted-host`、`strict-ssl`、`cafile`（文档须说明保留项仍可能优先/附加来源）。不下载包、不探测镜像可用性或校验包内容，不写 `NPM_CONFIG_REGISTRY`/`PIP_INDEX_URL` 等环境变量。Git 不支持包源；Yarn Classic 与 Yarn Berry 可显式切换包源并复用 npm HTTPS 预设：Classic 只写 `registry`、Berry 只写顶层 `npmRegistryServer`，不写其他 Berry/registry 设置。Classic 不适用于 Berry `.yarnrc.yml`，Berry 只处理用户主目录 `.yarnrc.yml` 顶层键，项目级 `.yarnrc.yml` 可能覆盖且本应用不修改它。
- Git 只能通过 `Command` 的参数数组调用 `git config --file`，不得拼接 shell；Windows 上的辅助进程使用 `CREATE_NO_WINDOW`。npm/pip 直接编辑文本时、以及 Yarn Classic 编辑 `~/.yarnrc` 时必须保留无关键、注释、其他段/配置项和既有换行；不得替换整个文件为模板。Yarn Classic 使用独立的 `key "value"` 语法，管理 `proxy`/`https-proxy`（含 `key=value` 变体）及显式包源 `registry` 为带引号的单条规范行；不得套用 npm 的 `=` 文件规则或改动其他 Yarn 配置。Yarn Berry 使用独立顶层 YAML 映射规则：仅匹配零缩进的 `httpProxy`/`httpsProxy` 及显式包源 `npmRegistryServer`（含带引号键）并写为 `key: "value"`，必须保留缩进嵌套设置（如 `networkSettings`）、注释、其他顶层键/文档标记与换行；不得整体反序列化并重写 YAML，不得匹配或修改嵌套键。
- Git 代理还支持 `config.toolchain.git_no_proxy`（默认空列表）：`Config::validate`/规范化入口限制最多 64 个 ASCII 主机模式，每个点分隔标签为精确 DNS/IPv4 标签或整段 `*`，拒绝部分通配、路径、端口、空白/控制字符；允许仅整段 `*` 的任意层级组合但不把它解释为多标签递归通配。点击 Git“应用本地代理”调用 `apply_git` 接入现有快照/意图/锁事务：先写全局 `http.proxy`/`https.proxy`，再清理上一快照记录的 `http.<scheme>://<pattern>/.proxy` 旧覆盖，最后为每个模式写 `http`/`https` 两个空代理覆盖；`git_no_proxy` 随 v2 状态与 v1 意图可选持久化（旧记录缺省空表），非 Git 不得携带，篡改/未规范化值读取时拒绝。修改列表后需重新应用代理才会清理旧覆盖并写新列表；restore/`clear_proxy` 仍整体还原原文。不得用 `NO_PROXY` 部分通配、IP/CIDR 或环境变量语义替代 Git URL 匹配；不写项目 `.git/config`、环境变量或系统代理。测试只用临时 `git config --file`，覆盖精确主机、单标签 `*`、多标签不匹配、非法 URL、重应用旧覆盖清理、崩溃恢复与快照篡改拒绝。
- 每次应用/切换前记录或沿用原文快照。代理与包源共用第一份原文和同一次应用内容哈希，可任意顺序更新：写入当前设置时保留另一组及其他未受管键；恢复只能写回完整原文（原文件不存在时删除新建文件），且仅在当前内容与本应用写入的内容完全一致或已经等于原文时执行；文件被外部修改时必须报告冲突并拒绝覆盖，后续代理/包源写入同样拒绝覆盖。损坏或版本/路径不匹配的快照必须显示为异常，不能当作未应用覆盖。读取目标配置、快照与事务意图必须要求普通文件并有界读取（目标配置最多 4 MiB，快照/意图最多 64 MiB；metadata 预检 + `take(上限+1)` 再校验），超限/非普通/非 UTF-8 报错且不覆盖或删除原证据，不得把超大文件整体读入内存。
- 快照位于 `<数据目录>/toolchain/<tool>.json`，v2 记录可选 `proxy_url`、`package_source` 与 Git 专用 `git_no_proxy`（旧记录缺省空表），必须能读取旧 v1 仅代理快照并迁移回写；可能含原有代理凭据或自定义源：不得输出原文、写入日志或提交仓库。快照必须使用共享私有原子写入器：Unix 从创建起 0600（不能先默认权限再 chmod），Windows 在写入敏感内容前设置仅保留当前对象所有者与 LocalSystem 的受保护 DACL；同目录唯一临时文件、同步后替换并清理失败临时文件。`apply`/`restore`/`clear_proxy` 必须在进程内锁之外持有 `.operations.lock` 跨进程文件锁（经共享私有锁原语创建：Unix 0600、Windows 受保护 DACL），覆盖意图→目标→快照的完整事务；外部修改拒绝覆盖与失败回滚语义不变。每次目标写入前必须经共享私有原子写入器保存 `<tool>.intent.json`（操作前目标内容 `before`、首次基线 `original`、预期新内容哈希、下一快照字段、`prepared`/`target_written` 阶段），目标文本先写同目录唯一临时文件并同步后原子替换（Unix 临时文件从创建起 0600；保留既有权限并跟随已有符号链接，新建目标保持 0600；Git 也先在临时副本生成结果），快照提交或清理后才删除意图。`recover_pending`/`recover_pending_all` 及所有 apply/restore/clear 在双锁下先恢复：目标哈希等于预期则补齐/清理快照并删除意图；等于操作前内容则只删意图；其他内容视为外部冲突，原样保留目标、快照与意图证据并报错，`inspect` 必须只读并显示 Invalid，不得把中间状态当成 Applied/NotApplied。UI 启动在后台线程 `ds-toolchain-startup` 调用 `recover_pending_all` 并检查状态（线程创建失败回退同步），结果经 `ToolchainCompletion::Startup` 由 UI tick 应用并显示失败提示；检查期间拒绝开发工具配置操作；恢复失败后任何写入不得覆盖证据。同步错误必须尝试回滚目标并清理意图，回滚失败保留意图供下次按内容恢复或报告冲突。测试用测试专用阶段崩溃点注入，不得修改真实用户配置；Windows ACL 已实现并覆盖私有快照/意图的临时文件与替换结果，但目标 Git/npm/pip/Yarn Classic/Yarn Berry 配置文件不是本应用私有文件，不擅自修改其 ACL，原子替换只保留既有权限。
- `ToolchainStatus.observed_source` 是对当前实际文件的只读脱敏观察，不得写入、联网或混同 `applied_source`：npm 只取非注释默认 `registry`，pip 只取 `[global]` 的 `index-url`/`index_url`，Yarn Classic 只取首个非注释 `registry`，Yarn Berry 只取零缩进顶层 `npmRegistryServer`；仅展示可解析 HTTP(S) URL 的 scheme/host/port/path，绝不以任何形式输出内嵌用户信息、查询串、片段或无法解析的原始值，隐藏时必须给出固定脱敏标记。原有自定义 HTTP 源可观察但不等于应用允许写入的 HTTPS 预设。
- 正常停止代理或退出应用只调用 `clear_proxy` 清理本地代理键并报告失败；不得调用全量 `restore` 撤销包源。无包源时还原原文/删除不存在文件并删快照；有包源时从 `original` 重建仅应用当前包源的配置、更新 applied hash、把 `proxy_url` 置空但保留 `package_source`/原快照/状态 Applied，后续显式 `restore` 才整体还原。仅包源状态清理是无操作；文件哈希既非 applied 又非 original 时拒绝覆盖。UI 手动“恢复应用前配置”仍全量恢复。
- 外部修改、清理失败或无法自动修复的状态必须由 UI 可见提示；仅包源且被外部修改不应被代理清理覆盖或报告为代理清理失败。修改端口后不得认为旧端口自动更新，必须重新应用。
- 测试只能使用临时目录和临时配置路径（Git 用 `git config --file` 指向临时文件），绝不能读取或改写测试机真实的 `~/.gitconfig`、`~/.npmrc`、pip 配置、`~/.yarnrc`、`~/.yarnrc.yml` 或快照。
- 包源临时环境片段（阶段 5.4 安全导出）：`package_source_environment_snippet` 仅格式化文本，不写文件、环境变量或注册表，不执行 shell、不持久化；仅支持 npm/pip/Yarn Classic/Yarn Berry，Git 拒绝。URL 必须通过包源 HTTPS/无凭据/无查询串与片段校验，并进一步仅允许 ASCII 安全字符 `[A-Za-z0-9:/._~+-]`、长度不超过 2048；PowerShell 输出 `$env:VAR = '...'`，cmd 输出 `set "VAR=..."`，POSIX shell（sh/bash/zsh 等）输出 `export VAR='...'` 且单引号值按 `'` → `'\''` 转义（即使当前 ASCII 白名单已拒绝引号，也保留转义作为纵深防御），仅变量 `NPM_CONFIG_REGISTRY`/`PIP_INDEX_URL`/`npm_config_registry`/`YARN_NPM_REGISTRY_SERVER`，不包含代理变量。UI 只在 Applied 使用 `applied_source`（缺失则官方默认），或 NotApplied 使用识别到的内置预设/官方默认时显示片段；Modified、Invalid 或无法识别的自定义 `observed_source` 不生成，避免导出错误地址。按钮稳定 id `toolchain-env-powershell-<tool>`、`toolchain-env-cmd-<tool>`、`toolchain-env-posix-<tool>`，只写剪贴板并提示仅当前 shell 生效；不得升级为自动设置环境变量、落盘脚本或执行片段。

### 6.8 网络诊断（`diagnostics.rs`）

- 定位是**手动触发的只读诊断**，不是自动 DNS 优选或路由。不得在启动、定时器或后台自动探测外部网络，不得修改 DNS、hosts、系统代理、注册表、规则或上游路由；结果只存内存，不写 `traffic.jsonl` 或配置。
- 目标和端点必须固定为 `github.com:443` 与有序 DoH 列表 `dns.alidns.com` → `doh.pub` → `doh.360.cn` → `dns.google` → `cloudflare-dns.com`（地区优先、国际回退，首个成功即停止）；不接受 UI 传入任意主机、IP、端口或 URL，避免成为通用 SSRF/端口扫描器。新增/调整端点须说明地区可达性与隐私影响、加顺序测试并同步安全文档。
- 诊断连接直接发包，不经过本地代理；不得携带本地规则、Cookie、认证头、请求体或流量内容。DoH 查询只含固定主机名和类型（A 与 AAAA 并行；AAAA 失败不遮蔽 A 结果）。TLS 必须使用可信根校验证书，不得新增 `insecure` 选项；DoH/GitHub HTTP 固定使用 HTTP/1.1。
- 每一步必须受 `DiagnosticsOptions.timeout` 限制；候选地址去重、IPv4 优先且最多 4 个，避免无限扫描。对全部 TCP 可达候选（最多 4 个，按建连延迟排序）分别做有界 TLS 与 HTTP 校验并保留逐候选结果；TCP 最快候选 TLS/HTTP 失败不得遮蔽较慢但可用的候选。HTTP 读取必须有字节上限，正确处理 `Content-Length`、chunked 与提前 EOF，不得把无界响应读入内存。错误必须分层显示，不能把 TLS 失败误报成 HTTP 成功。
- 外部网络探测只能放在 `ds-core`，UI 只负责在后台线程运行、轮询并展示结果，不得在 GPUI 主线程执行阻塞 DNS/TLS/HTTP。测试只能使用内存流、本地回环监听或纯解析函数，绝不能在 CI 访问公网 DoH、GitHub 或用户网络。

### 6.9 应用图标与版本元数据（`ds-gpui/build.rs`、`assets/`）

- Windows 构建通过 `build.rs` + `winresource`（仅 `cfg(windows)` 的 build-dependency）把 `crates/ds-gpui/assets/app.ico` 与 VERSIONINFO 嵌入 exe：图标为**用户提供的插画**裁剪（`assets/app-source.png` 360×360 → `scripts/generate_app_icon.py` 加圆角蒙版导出多尺寸 ICO），不是上游商标；版权与使用授权由用户自行确认。`build.rs` 对非 Windows 目标为空操作，不得在运行时联网或改变权限。
- 版本号一律取自 `CARGO_PKG_VERSION`（与 `Cargo.toml` 同步）；窗口标题与“关于与迁移”页显示版本。CI 在 release 构建后读取 `FileVersionInfo` 校验 FileVersion/ProductVersion 与 FileDescription/ProductName，并解析 PE 资源目录确认 `RT_ICON(3)`、`RT_GROUP_ICON(14)`、`RT_VERSION(16)` 存在；不得删除该门禁或放宽断言。
- 图标/资源是构建期静态资产：不得在运行时下载、替换或从网络读取；修改图标须同时更新 `assets/app-source.png`、`app.ico`、`app.png` 与生成脚本。

### 6.10 DNS 优选与用户态上游路由（`dns_routing.rs`）

- `dns_routing` 与只读 `diagnostics` 分离：默认 `enabled = false`、`auto_refresh = false`；安装、启动、打开页面和切换规则都不得自动探测外部网络。只有点击“测速”才手动探测白名单；自动刷新必须由用户显式开启且 `enabled` 为真、本地代理正在运行。
- 默认白名单为 `github.com`、`api.github.com`、`github.githubassets.com`、`avatars.githubusercontent.com`、`raw.githubusercontent.com`、`objects.githubusercontent.com`、`codeload.github.com`，端口固定 443；可通过 `dns_routing.targets` 配置最多 16 个公开 DNS 域名，`normalize_routing_target`/`DnsRoutingConfig::normalized_targets` 必须拒绝空列表、重复项、IP 字面量、单标签、空/超长标签、非 ASCII/非法字符以及 `.localhost`/`.local`/`.internal`/`.lan`/`.home.arpa`/`.arpa`/`.invalid`/`.test`/`.example` 等本地或保留后缀；UI/核心入口不得接受任意 IP、端口、URL 或通配符。DoH 解析器列表与诊断保持一致（AliDNS → DNSPod → 360 → Google → Cloudflare）；先取首个成功解析器的 A 记录与系统 DNS，候选去重、IPv4 优先、各来源共享最多 4 个候选，首个成功解析器候选全部未通过校验且名额未满时才继续后续解析器，任一候选通过校验即停止；每个候选分别执行有超时的 TCP、使用可信根和原目标 SNI 的 TLS 校验，以及带原目标 Host 的最小 HTTP/1.1 `HEAD /` 响应校验（只读响应头、字节数有界，2xx–5xx 最终响应才算通过；仅 TLS 握手成功不代表候选可路由）。
- 测速结果只保存在进程内存，按白名单目标最多各一份，带时间戳并 30 分钟后过期；不落盘、不写 `traffic.jsonl`。应用路由只允许未过期且同时通过 TLS 与 HTTP 响应校验的候选，选择经校验的候选里 TLS 延迟最小的一个；不得把仅 TCP 可达、TLS 失败、TLS 成功但 HTTP 无响应/超时、过期或非白名单结果标为已应用。已应用路由必须记录验证时间，超过 `PROBE_CACHE_TTL` 后 `route_for`/快照不再返回它。关闭路由开关、“恢复系统 DNS”或重启应用后路由表必须为空。
- 路由仅用于代理自身出站连接：仅当原始目标主机在白名单、路由已启用且规则没有 `rewrite_host` 改写主机/端口/SNI 时才生效；客户端 Host/SNI 与上游证书校验主机名保持原目标，必须继续使用可信根和现有 `verify_upstream_tls` 设置，不得为使用优选 IP 而关闭或降级校验，不得路由到改写后的目标。路由命中的请求不得使用上游 keep-alive 空闲池，避免跨 IP 复用。
- 路由 TCP 连接失败/超时，或 MITM 上游 TLS 握手/证书校验失败时，必须淘汰该 IP、记录可见回退事件，并用系统 DNS 透明重试一次；重试仍失败返回 502/504。不透明 CONNECT 无法看到隧道内 TLS：隧道建立后中断只能淘汰路由供后续连接回退，不得重放已开始的隧道。所有路径必须保持原有单条 `TrafficRecord` 语义，不能把回退误记为成功。
- 自动刷新由代理运行时内的任务执行，受 `refresh_interval_secs`（60–86400，默认 900）、`probe_timeout_ms`（500–10000，默认 3000）、`max_concurrent_targets`（1–4，默认 2）约束。只刷新缓存和用户已手动应用过的目标，不自动应用未点击过的目标；用户成功手动应用时记录授权意图，连接失败淘汰、自动刷新撤下或整轮失败只撤下活动路由而保留意图，后续刷新找到通过 TLS 与 HTTP 校验的候选时自动恢复到这些目标；“恢复系统 DNS”、关闭路由开关、再次手动应用未包含该目标或重启应用清除/替换意图；新报告无通过 TLS+HTTP 的候选、缺目标或整轮探测失败时必须撤下对应旧路由并记录可见回退事件，不得保留陈旧 IP 显示为已验证；关闭开关、停止代理或退出应用必须取消等待中的刷新并丢弃在途结果。
- 配置 `dns_routing` 字段须有默认值、`Config::validate` 校验、默认配置、文档与测试；旧配置缺字段必须兼容。测试只能使用内存/回环 fake resolver 与连接器或纯状态函数，不得访问公网或修改真实系统 DNS/hosts。UI 控件使用稳定 id（`toggle-dns-routing`、`toggle-dns-auto-refresh`、`dns-routing-probe`、`dns-routing-apply`、`dns-routing-clear`）且每次操作有成功/失败 `Notice`。

### 6.11 可选有界请求体流式转发（`server.stream_request_body`）

- `server.stream_request_body` 默认 false，旧配置缺字段必须兼容；开启后改变的是**转发请求**的请求体处理，`max_request_body_bytes` 仍是绝对上限，`max_header_bytes`、`default_timeout_ms` 与上游证书校验均不得放宽。配置在代理启动时读取，运行中锁定；UI 开关使用稳定 id `toggle-stream-request-body` 并在保存后提示需重启生效。local Redirect/Block/Mock 仍在读取请求体前返回，不受此开关影响。
- `server.stream_request_body = true` 时，对转发请求中**已知正数固定 Content-Length** 的请求体及**唯一精确 `Transfer-Encoding: chunked`（不得同时带 Content-Length）**的请求体启用有界流式；先校验 framing（非法/多层 TE、CL+TE、冲突 CL 等回退原有 400 校验，且不得连接上游）；`Content-Length > max_request_body_bytes` 必须在上游建连前返回 400/Failed。`Content-Length: 0` 与无体请求仍走既有整块缓冲/无体路径；单纯 `identity` 编码按固定长度规则处理。实际进入流式路径还须从 `server.max_concurrent_stream_uploads`（默认 4，允许 1–64）Semaphore `try_acquire_owned`；额满在发送 100/连接上游前返回 503/Failed，不能排队；额度只在正文发送/失败期间持有，发送结果返回后立即释放，不覆盖响应下载；不进入池的流式请求不重试，故不得重新取第二份额度。
- 流式路径不得把整个请求体读入内存：请求头先发给上游，已随请求头读到的 `rest` 先转发不超过声明的长度，剩余正文按每次最多 16 KiB 从客户端读取并写入上游；每次读取、写入、flush 与等待响应都受 `default_timeout_ms` 限制。始终只发送声明的字节数，不把多余字节转发给上游。
- 流式请求的出站头必须由统一头构造器生成：移除客户端原 `Connection`/`Proxy-Connection` 等逐跳头与原 `Content-Length`/`Transfer-Encoding`，定长请求重新生成恰好等于声明长度的单个 `Content-Length`，chunked 请求重新生成唯一 `Transfer-Encoding: chunked` 且不带 `Content-Length`/`Trailer`，强制上游 `Connection: close`，再按静态 `request_header_edits` 应用用户头编辑；受保护 framing 头仍不可改写。`Expect: 100-continue` 仅对将被转发的流式请求体由代理向客户端回本地 100 后读取正文，不把 `Expect` 发给上游；向客户端发送 100 失败按 400/Failed 处理。
- 流式请求不得进入上游连接池、不得取用池连接、不得自动重试，也不得启用客户端顺序 keep-alive；即使响应本身可池化也不得放回。响应头编辑与响应体转发沿用既有非复用/关闭路径。
- 错误与统计：客户端正文提前 EOF、读超时或读错误返回 400/Failed；上游写失败返回 502/Failed、写/flush 或响应等待超时返回 504/Failed。发生正文流式错误后立即丢弃上游连接（已向上游发送的字节无法撤回，必须明确关闭且不得重试/放池），向客户端尽量写错误响应后关闭；一次请求仍只记一条 `TrafficRecord`。不得在恢复默认后把流式错误当成完整转发或缓存成功。
- chunked 流式路径逐块校验长度行（含扩展、单行上限 8 KiB）与数据块 CRLF；在向上游声明每个新块前检查累计解码字节不超过 `max_request_body_bytes`，超限返回 400/Failed 并立即丢弃上游（已发送的先前块无法撤回）；客户端提前 EOF、畸形长度或缺少 CRLF 同样失败。非零块的长度行（含扩展）和数据字节原样流式透传；零长度块后的 trailer 逐行有界校验（单行 8 KiB、总量 64 KiB）但不向上游转发，终止块后由代理写空 trailer 段。

### 6.12 WebSocket 可选空闲超时（`server.websocket_idle_timeout_secs`）

- 配置字段 `server.websocket_idle_timeout_secs` 默认 `0` 表示关闭；合法值为 `0` 或 `1..=3600` 秒，旧配置缺字段必须兼容为 `0`。代理启动时读取，修改后需重启生效；本字段为配置文件高级选项，不新增 UI 控件。本字段只控制空闲期限；总寿命由 6.13 的 `server.tunnel_total_timeout_secs` 单独控制，默认关闭不截断。默认关闭路径必须保持既有 `copy_bidirectional` 原始双向透传语义，不改变连接寿命或统计。
- 仅对确认的 WebSocket 升级且上游返回 `101` 后的隧道生效（转发路径与按需 MITM 的同一 HTTP/1.1 升级路径）；不透明 CONNECT、普通非 101 响应和其他 Upgrade 协议不受此超时控制。`default_timeout_ms` 仍只管建连/TLS/首响应；`max_request_body_bytes` 仍只限请求体，均不替代此空闲超时。
- 开启后必须使用原始字节双向中继：不解析 WebSocket 帧、消息、掩码、opcode 或扩展，不检查消息内容，不设消息大小/速率/并发上限，本空闲字段本身不把长连接按总寿命截断；显式设置 `server.tunnel_total_timeout_secs` 时另受 6.13 的总寿命限制。共享空闲期限在任一方向成功读取或写入数据时重置；任意原始字节（含协议控制帧）都只按字节计活动。每方向读取缓冲上限 16 KiB，正常 EOF 时沿用半关闭语义（shutdown 对端写方向并等待另一方向）。
- 超过配置秒数内双向均无数据移动时，立即取消/丢弃中继与两侧连接；不合成 WebSocket Close 帧，不发送额外载荷，不自动重连，不把超时当成功。隧道仍只记一条 `TrafficRecord`：正常/半关闭完成记 `Forwarded`，空闲超时或其他错误记 `Failed`、status 保持 `101`，错误信息包含 `WebSocket 空闲超时`（毫秒数）；不新增握手审计字段或日志内容，原 `TrafficRecord` 格式不变。
- 空闲超时中继的读写方向必须用 `try_join!`/等价失败即取消语义：任一方向读/写错误立即取消另一方向，不得 `join!` 等到对向自然 EOF；正常两向 EOF 仍等待双方完成半关闭。测试只能使用回环/内存双工 socket 与临时目录：覆盖默认/旧配置兼容、边界校验、默认关闭时既有原始双向测试继续通过、组合任一方向立即失败的即时取消，以及开启后以非 WebSocket 帧的任意原始字节跨方向活动总时长短于/长于超时仍保持连接、停止活动后约在超时关闭、上游收到全部活动字节、统计 Failed/101/空闲超时。不得声称已做真实公网/TLS MITM 长连接或浏览器实机验证。

### 6.13 隧道可选空闲与总寿命（`server.opaque_connect_idle_timeout_secs`、`server.tunnel_total_timeout_secs`）

- `server.opaque_connect_idle_timeout_secs` 默认 `0` 关闭，合法 `0` 或 `1..=3600` 秒，只作用于不透明 CONNECT 隧道（含 `wss://` 透传），不作用于按需 MITM 外层 TLS 会话、WebSocket `101` 或普通响应；`server.tunnel_total_timeout_secs` 默认 `0` 关闭，合法 `0` 或 `1..=86400` 秒，作用于不透明 CONNECT 与已确认的 WebSocket `101` 隧道（转发路径及 MITM 内层）。旧配置缺字段兼容为 `0`，代理启动读取，修改后需重启生效；两者为配置文件高级选项，不新增 UI 控件。默认关闭路径必须保持既有 `copy_bidirectional` 原始透传与无限寿命语义，不改变连接寿命或统计。
- 计时从隧道建立开始：不透明 CONNECT 在写回 `200` 后进入中继，WebSocket 在写回 `101` 后进入中继；`default_timeout_ms` 仍约束建连/TLS/首响应，不替代隧道期限。空闲期限为双向共享的无数据期限，任一方向成功读取或写入任意原始字节（不解析帧）都会重置；总寿命从建立时一次性固定，任何活动都不延长，空闲与总寿命同时开启时先到期者生效。
- 到期必须立即取消/丢弃中继并关闭两侧连接：不合成 WebSocket Close 帧、不发送额外载荷、不自动重连、不重试，不把超时当成功；正常双向 EOF/半关闭仍按关闭顺序完成。总寿命到期即使流量持续活跃也必须关闭，空闲到期只在双向均无原始字节移动达到配置秒数时关闭；每方向读取缓冲上限 16 KiB，不改变消息/帧解析边界。
- 隧道仍只记一条 `TrafficRecord`：正常/半关闭完成记 `Forwarded`，超时或其他中断记 `Failed`；不透明 CONNECT 的 status 保持 `200`，错误信息分别包含 `CONNECT 空闲超时` 或 `CONNECT 隧道总寿命超时`；WebSocket 的 status 保持 `101`，错误信息分别包含 `WebSocket 空闲超时` 或 `WebSocket 隧道总寿命超时`。不新增握手审计字段或日志内容，原 `TrafficRecord` 格式不变。
- 本地空闲/总寿命超时是配置策略，不是 DNS 路由失败：不透明 CONNECT 因本地期限关闭时不得调用路由淘汰/回退记录；真实 I/O 错误仍按既有路径处理。期限结束随任务释放该隧道的每目标配额与全局连接 permit，不保留已关闭连接。
- 测试只能使用回环 socket/内存双工与临时目录：覆盖默认/旧配置兼容、边界校验、默认关闭既有路径保持、总寿命在活动流量下仍到期、CONNECT 空闲在任意原始字节活动下重置并在静默后关闭、CONNECT 总寿命关闭活动隧道且不误淘汰已应用路由、WebSocket 总寿命关闭活动隧道并记 Failed/101/稳定错误。不得声称真实公网/TLS MITM 长连接或 GUI 已验证；隧道建立后的中继仍只受本字段与空闲字段约束，不被 `transfer_total_timeout_ms` 改变；普通转发请求（含响应体与流式上传）由从请求处理开始扣减的统一剩余总预算约束。

### 6.14 HTTP/2 / HTTP/3 预研门（当前不引入）

- 当前协议实现仍是 HTTP/1.1；[RFC 4.5](docs/RFC-4.5-HTTP2-HTTP3.md) 的预研结论是暂缓实现（No-Go for now）。未经新的明确需求、独立 RFC/原型与 G1 验收，不得在 `Cargo.toml` 引入 `h2`、`hyper`、`quinn`、`h3`、`h3-quinn` 或等价依赖，不得给 CA 服务端或上游客户端添加 ALPN `h2`/`h3`，不得把 HTTP/2/3 标为已实现。
- 不透明 CONNECT 是 TCP 隧道：其中客户端到目标的 h2 仅作为原始字节透传，不是本代理解析/实现 h2；HTTP/3 使用 QUIC/UDP，不能由当前 TCP CONNECT 承载，应用也没有 UDP/MASQUE 监听。文档不得再宣称 CONNECT 天然承载 h3。
- 若未来进入下游 h2 MITM 原型：必须默认关闭、旧配置兼容、关闭时不广告 h2、保持 h1 路径不变；先仅上游 h1，单独限制 HPACK/解压头、stream/流控/背压/并发/内存与超时，明确拒绝或实现 Extended CONNECT/WebSocket，且通过 RFC 4.5 的 G1 回环测试、依赖审计与性能/体积测量。上游 h2 连接管理器与 HTTP/3 均需另立设计门。

### 6.14 静态 PAC 预览与复制（`pac.rs`，只读文本）

- `generate_pac_preview(rules, proxy_endpoint)` 是纯文本生成器：只供规则页预览与写剪贴板，不写文件、不写 Windows `AutoConfigURL`/注册表、不联网、不执行 JavaScript；不新增配置字段或应用 PAC 的按钮。持久 PAC 写入/Overwall 是独立设计门，当前未实现。
- 本地域名源导入（`pac_import.rs` + `pac-import-clipboard`/`pac-import-file`/`pac-import-clear`）只读取用户显式提供的剪贴板文本或显式选择的本地 UTF-8 文件；不自动读取/扫描文件、下载或更新。本地文件读取必须先用 metadata 检查大小，再以 `take(上限 + 1)` 有界读取并再次校验，目录/非普通文件/读取失败只返回稳定类别，不回显路径、文件名或内容。支持明文/标准 base64 UTF-8，只抽取 `||域名^` 与无尾 `^` 的 `||域名`（都生成精确域名与 `*.域名`；无尾形式按保守子集处理，不模拟 ABP URL 前缀/嵌入匹配）及裸域名（仅精确 host）；注释/元数据忽略，`@@` 例外、路径、选项、通配符、正则、IP、单标签和非法行跳过并计数。原/解码文本各 1 MiB、最多 2048 个去重 host 模式；错误与报告只含稳定类别/计数/规范化模式，绝不回显原文/跳过行。解析结果仅存内存，清除/退出即失；导入失败（含取消文件选择无副作用）必须保留原导入，不修改规则、配置、日志或系统设置。复制和预览经 `generate_pac_preview_with_extra_patterns` 与启用规则共用归一化/去重/正则回退；不得把固定语法抽取描述成完整 GFWList/ABP 引擎或 Overwall。
- PAC 语义是**保守 host 粒度 over-approximation**：所有启用规则（包括 `pass`）的 host 都视为需要经过代理；只支持精确 host 与 `*`/`?` 通配（按规则同样的小写/trim 语义生成 JS 条件），有意忽略 `path` 粒度——可能比规则多路由，但不得漏掉启用规则的 host；代理仍会执行完整 host+path 规则。命中返回单个 `PROXY <endpoint>`（不得附 `DIRECT` 回退），未命中返回 `DIRECT`；没有启用规则时全部 `DIRECT`。不得把它描述为与全量系统代理或路径精确匹配等价。
- 非正则的精确/通配 host 模式必须在正则判定之后共用 `normalize_host_pattern`（trim/小写/去尾点；正则仅 trim 保留原文）生成/编译，不能另写近似归一化。`HostMatcher::compile`、PAC 生成、规则审计主机证明/全主机拦截、证书页拦截主机展示、模板语义去重与规则包“同语义”比较都必须使用该结果；不得直接比较原始 `rule.host`，否则 `example.com.` 与 `example.com` 会在匹配、审计警告或去重上不一致。非正则归一化为空（如纯 `.`）时规则编译拒绝，PAC 记入 unsupported 并全代理回退；正则主机仍不归一化，PAC 整体回退全 `PROXY` 并报告规则 ID。回归测试覆盖带尾点的精确/通配匹配、遮蔽/宽泛拦截审计、展示/模板/规则包去重及 PAC 回退；不得把纯函数测试说成浏览器 PAC 引擎或系统 AutoConfigURL 实机验证。
- 启用规则的 host 若按现有检测属于正则（`^`/`$`/`(`/`[`/`|`/`\`）或含无法安全表示的非 ASCII/元字符，整个 PAC 必须回退为所有 URL 返回 `PROXY`，并在 `unsupported_rule_ids`/界面列出规则 ID；停用规则忽略，重复模式去重。代理 endpoint 仅接受 ASCII 字母数字、`.`/`:`/`-`/`[`/`]`，拒绝空白/控制字符及超过 255 字节，IPv6 方括号可用；不得将任意用户输入未经此校验拼进 JS 字符串。
- UI 在“代理规则”页显示只读脚本（稳定 id `pac-preview-script`）与“复制 PAC 文本”按钮（`pac-copy-script`）；点击只写剪贴板并提示未写入系统设置，不修改规则/配置。脚本必须清楚显示 host 粒度、path 忽略、host 正则全代理回退等差异；不得把预览按钮改成自动设置系统 PAC。
- 测试为纯函数：精确/通配/大小写/trim/停用忽略/pass 纳入/path 不参与、host 正则回退与规则 ID、无启用规则全 DIRECT、代理 endpoint 注入/空白/控制/超长拒绝与 IPv6 接受。不得声称已做浏览器 PAC 引擎执行/实机 AutoConfigURL 验证。

### 6.15 持久环境变量

- 5.4 仅完成 [RFC 5.4](docs/RFC-5.4-ENV-AUTOMATION.md)，结论暂缓（No-Go for now）。当前只有 `package_source_environment_snippet` 的只读预览/复制；不得描述成已持久设置；未经用户明确要求并接受 RFC/另开安全评审，不得写用户或系统环境、注册表、配置字段或 UI 应用按钮，也不得调用 setx/shell。
- 若未来获准：仅 Windows 当前用户 `HKCU\Environment` 的两个固定变量，显式应用/恢复、首次原文快照（含值类型/不存在区分）、Applied/Modified/Invalid 冲突拒绝、部分失败回滚、原值脱敏不记日志；必须用注入 fake backend 测试，CI 不碰真实注册表/环境、不广播。持久值不随停止/退出自动恢复；`WM_SETTINGCHANGE` 仅尽力通知，需用户重启进程/重登并实机验证，其他平台/变量另立门。

### 6.16 只读当前生效概览（`ds-gpui`）

- “关于与迁移”页的“当前生效概览”只读展示配置来源、配置文件/数据目录、已保存与运行中监听差异、当前内存行为配置（含 DNS 路由目标数量与系统代理协议范围）、规则数量、工具链检查计数、系统代理能力/读取状态与归属标记、Git no-proxy 配置数量及实机验证边界。它不提供 JSON5 编辑、不写配置，也不能把概览说成完整配置编辑器或目标平台实机验证。
- 配置来源在 `load_or_init` 前记录路径是否存在，只有加载成功才可为 `ExistingFile`（存在）或 `GeneratedDefault`（不存在并生成了初始文件）；加载/首次写入失败的回退默认必须为 `FallbackDefault` 并使用警示样式，不能显示成已加载文件。`validate` 失败会被 `load_or_init` 返回为加载失败，原文件不得被该回退覆盖。
- 运行中实际监听只取 `RunningProxy::local_addr()`；未启动时明确显示没有监听，活动监听与已保存配置不一致时要分别展示并提示停止后重启。IPv6 的等价文本形式按 `SocketAddr` 比较，不能用保存值冒充实际监听。
- 行为开关显示的是当前内存配置值，不宣称逐项已是运行态；服务级选项按其重启语义提示。工具链 `Applied`、`Modified`、`Invalid`、`NotApplied` 分开计数，Modified/Invalid 不能被概览归为未应用。系统代理状态未知必须显示未知，不能显示为未开启；`system_proxy_owned` 仅为本进程标记，不代表系统代理一定未开启。
- `config_origin_for`、`listener_summary`、`toolchain_health`、`toggle_text` 为纯逻辑，至少有配置来源、停止/运行监听与工具链计数的 `ds-gpui` 单元测试；不测 GPUI 渲染细节。`ds-gpui` 测试在 Windows workspace job 计入 `cargo test --workspace`，不代表 Ubuntu GPUI 或真实 GUI 已验证。

### 6.17 保存失败回滚与实机验收记录（W09）

- 单值配置保存（端口、服务开关、DNS 布尔项、完整配置恢复等）必须通过共享 `rollback_on_save_error` 在保存返回错误时恢复旧值并向上返回原错误，成功才保留新值；不得只在提示中声称已回滚而遗漏内存字段。必须有纯逻辑测试验证成功保留新值、失败恢复旧值与错误透传。规则编译/热更新/回滚、自启注册表副作用、系统代理/工具链恢复等多步流程保留各自显式补偿，不得用该单值 helper 掩盖部分失败。
- 实机验收记录使用 [docs/MANUAL-ACCEPTANCE.md](docs/MANUAL-ACCEPTANCE.md) 模板，按 Windows、macOS、Ubuntu GNOME 填写系统/桌面/候选 commit/run/产物/日期及通过/失败/未测。空模板必须保持“未测”；不得把 CI、编译通过、纯逻辑测试或 fake 后端填入实机“通过”。无法安全模拟保存失败、没有目标平台候选产物或不具备平台命令时不伪造结果，写明原因。

## 7. GPUI 界面规范

- `gpui` 与 `gpui_platform` 必须保持相同版本（当前 `0.3.0`），由 `Cargo.lock` 锁定。
  GPUI 是 pre-1.0，升级前必须查对应版本的真实 API/示例，并单独提交升级，不混在业务改动中。
- `crates/ds-gpui/src/main.rs` 必须保留 Windows release 的
  `#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]`。
  发布 exe 必须采用 Windows GUI 子系统，不能因启动、代理启动或日志输出出现黑色控制台窗口；
  CI 会在 release 构建后读取 PE 头校验 `Subsystem == 2`。调试输出只属于 debug 构建。
- 主题常量、按钮、开关、标签、卡片和格式函数集中在 `theme.rs`；新 UI 不得散落任意十六进制颜色。
- 页面由 `Page` 枚举驱动；新增/删除页面时同步更新 `code/title/subtitle`、侧栏导航项、顶栏标题和
  `render` 的 `match` 分支，确保用户能到达新页面。
- 所有可交互控件必须有稳定且唯一的 `id`，便于可访问性和后续 UI 自动化；命名沿用现有
  `nav-*`、`rule-toggle-*`、`topbar-toggle-proxy` 等 `kebab-case` 风格。
- 事件处理使用 `cx.listener(...)`，修改状态后调用 `cx.notify()`；异步周期任务用
  `cx.spawn`/`background_executor().timer`，窗口销毁后应自然退出。
- 业务操作必须给用户明确反馈：成功设置 `Notice::ok`，失败设置 `Notice::error` 并保留错误上下文；
  不要静默吞掉失败，也不要在操作失败后显示与实际状态相反的提示。
- 修改配置前考虑运行中锁定：端口、HTTPS 解密、上游校验和根证书重置仅在代理停止时可改；
  规则开关可在运行中原子热更新。若增加可热更新配置，必须实现并测试真实热更新路径。
- 保存失败要回滚内存开关，避免界面状态与磁盘配置不一致。
- 外部进程（`certutil`、`explorer`、`cmd /C start` 等）只通过参数数组调用，不拼接 shell 字符串；
  为不存在或失败的启动提供可读错误。
- UI 文案使用中文、简短、面向结果；不要通过文案承诺未实现的上游功能。

当前八个页面：总览、代理规则、流量日志、证书中心、系统与设置、开发工具、网络诊断、关于与迁移。
“已实现/未迁移”列表必须与 `docs/MIGRATION.md` 及真实代码一致。

## 8. 测试规范

- 新增行为必须有测试；缺陷修复优先补一个能在修复前失败的回归测试。
- 纯逻辑放进 `#[cfg(test)] mod tests`；跨模块/真实 socket 的端到端测试也可放同一模块的测试中，
  但必须使用回环地址和临时端口，不访问外部网络/真实镜像。
- 测试数据使用 `std::env::temp_dir()` 下带进程 ID 和纳秒值唯一命名的目录，结束后清理。
  严禁写入用户真实 `%USERPROFILE%\.dev-sidecar-gpui`。
- 不依赖固定端口；使用 `127.0.0.1:0` 获取空闲端口。测试里的系统代理配置必须显式关闭
  `auto_enable`，绝不能真实改写测试机系统代理或安装证书。
- 异步/并发断言必须有超时或最终一致等待（例如轮询 `StatsSnapshot::total`）；
  不要用“客户端收到 EOF 时统计一定已写入”的脆弱假设。
- 网络集成测试必须设置读超时和整体超时，失败时能退出而不是拖满 job 时限。
- 代理测试至少覆盖：重定向/Mock/上游改写、HTTPS MITM 端到端、CA 持久化与重置、规则非法正则、
  停用规则、配置默认值与错误校验、统计与日志格式。
- 历史基线：`v0.6.0` 为 111 项 `ds-core` 测试全部通过；DNS 优选与用户态上游路由新增 14 项达到 125 项；响应头跨首读分块复用新增 6 项达到 131 项；上游连接池资格解耦新增 5 项达到 136 项；可选固定长度请求体流式转发新增 4 项达到 140 项；chunked 请求体流式转发新增 2 项达到 142 项；WebSocket 可选空闲超时新增 2 项达到 144 项；包源临时环境片段安全导出新增 2 项达到 146 项；静态 PAC 预览与安全转义新增 3 项达到 149 项；Xget GitHub 静态模板新增 1 项达到 150 项；macOS/Linux GNOME 系统代理命令后端新增 6 项达到 156 项；本地规则包导出/差异预览新增 3 项，本分支基线为 159 项全部通过（应用图标与版本元数据后为 111 项；开机自启后为 111 项；退出/停止恢复保护后为 106 项；交互式修复动作后为 100 项；规则重叠/可达性分析后为 97 项；本地 JSON5 规则导入后为 92 项；静态规则模板库后为 86 项；`v0.4.0` 发布基线为 71 项；`v0.2.0` 发布基线为 24 项）。新增测试后更新相关文档中的基线数字，
  但不得把历史记录中的旧 run ID/旧哈希伪造成当前结果。
- **CI 是测试结果的唯一权威**；不得在本地伪造“已运行”输出。

## 9. 依赖、配置与文档维护

- 优先使用已有依赖；新增依赖前评估维护状态、许可证、MSRV/工具链兼容性、是否引入原生编译依赖。
  不得引入 Node/Python 运行时作为应用组件。
- crypto 后端保持一致：当前 rcgen/tokio-rustls/rustls 均使用 `ring`；不要混用 aws-lc 或关闭验证功能。
- 不要手改 `Cargo.lock`。依赖变更后由 CI 解析，下载 `cargo-lock` 产物回写并提交。
- 精确 pin 依赖时在 `Cargo.toml` 写明原因；升级或撤销 pin 必须由 CI 验证。
- 新增默认规则时说明其真实动作、是否默认启用、隐私影响；不要把会扩展 MITM 主机范围的规则默认开启。
- 文档职责：
  - `README.md`：用户向介绍、能力、限制、下载/使用、架构与验证记录；
  - `docs/CONFIGURATION.md`：配置、规则、动作、热更新和日志格式的权威说明；
  - `docs/MIGRATION.md`：上游对照、已实现/未迁移状态与差异；
  - `docs/SECURITY.md`：威胁模型、证书/系统代理风险、恢复步骤与安全边界。
- 修改 `Config`/`Rule`/`Action` 字段、默认值、校验、环境变量、日志字段或页面能力时，同步更新上述相关文档。
- `LICENSE` 与 `NOTICE` 中的上游许可和致谢必须保留；不得移除 MPL-2.0/Apache-2.0 声明或暗示上游官方背书。

## 10. 版本发布与产物

- 版本以根 `Cargo.toml` 的 `[workspace.package].version` 为准，标签格式 `vX.Y.Z`。
- 发布前必须确认：目标提交在 `main`、对应 GitHub Actions run 成功、测试/构建/产物上传全绿。
- Release 附件必须来自该成功 run 的 `dev-sidecar-gpui-windows-x64` 产物，解压后以清晰文件名
  `dev-sidecar-gpui-windows-x64.exe` 上传；不得上传来路不明或未经该提交 CI 构建的 exe。
- Release 说明至少包含：版本与平台、主要能力、源码提交、Actions run 链接、文件大小、SHA-256、
  未签名提示、首次使用步骤、已知限制和安全恢复提示。
- 上传后通过 GitHub Release API 或等价方式核对 `assets[].state == "uploaded"`、大小和 digest；
  不要只以“上传请求返回成功”当作验证完成。
- 已发布的版本和附件不原地替换；修复后发新版本，避免用户下载到同一标签下内容不同的二进制。
- 仓库当前为公开仓库，Release 附件应保持无需登录即可下载；不要把下载链接改成依赖登录或私有权限的形式。
- 可执行文件当前**未做代码签名**，不得描述为已签名或可直接绕过 SmartScreen 警告。

## 11. 完成定义（Definition of Done）

提交变更前逐项确认：

- [ ] 改动位于正确 crate/模块，遵守 `ds-gpui → ds-core` 的单向依赖。
- [ ] 不在本机安装/运行 Rust 工具链，不在项目目录留下 `target/`、exe、证书、日志或凭据。
- [ ] 已运行（或已触发）GitHub Actions；最新相关 run 为 `success`，或以明确阻塞项如实上报。
- [ ] `cargo fmt --all`、Clippy 零警告、全部测试、release 构建四项均通过。
- [ ] runner 的格式化和 `Cargo.lock` 结果已按需回写本地，远端内容与本地意图一致。
- [ ] 新逻辑有测试；涉及网络/证书/系统代理时没有弱化安全默认值或真实修改开发机设置。
- [ ] README、配置参考、迁移说明、安全说明按影响同步更新。
- [ ] 提交信息符合约定；未强推、未重写公共历史、未提交机密或构建产物。
- [ ] 最终回复写明验证证据（run ID/链接或命令结论）、未验证项和用户需自测的部分。

## 12. 明确禁止

- 禁止在本机安装 Rust 工具链或在本地执行 cargo/rustc/rustup。
- 禁止把编译好的 exe、PDB、DLL、`target/` 或下载的二进制产物提交到仓库；`Cargo.lock` 只能来自 CI 解析产物，禁止手工拼造。
- 禁止在未获授权时运行下载的 exe、安装根证书、改写系统代理或修改注册表。
- 禁止提交 token、私钥、用户证书、cookie、真实流量日志或含个人信息的截图。
- 禁止使用无来源的远程规则、关闭上游证书校验作为“修复”、记录敏感请求数据。
- 禁止为了让 CI 变绿而跳过测试、删除测试断言、放宽 `-D warnings` 或使用 `--no-verify` 绕过检查。
- 禁止把上游可用性或完整功能一致性写成已保证事实，或把未实现项标成“已实现”。
- 禁止未经说明地改变默认监听地址、默认端口、证书信任边界或 MITM 范围。

## 13. 参考链接

- 上游项目：https://github.com/docmirror/dev-sidecar
- 上游核心：https://github.com/Blue-Frontier/ds-core
- GPUI：https://github.com/zed-industries/gpui
- GPUI 文档：https://gpui.rs/docs/
- 本项目仓库：https://github.com/SilkKirk/dev-sidecar-gpui
- 本项目 Actions：https://github.com/SilkKirk/dev-sidecar-gpui/actions/workflows/ci.yml
