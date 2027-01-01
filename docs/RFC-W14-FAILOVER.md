# W14 高级镜像规则：静态 failover 语义矩阵（设计草案）

- **状态：** 设计草案，**未实现**；不改变当前代理、规则匹配或配置行为。
- **关联：** `docs/REMAINING-MIGRATION-PLAN.md` 的 W14。
- **建议范围：** 先做“显式启用的静态 backup 候选 + 安全无体请求的一次候选切换”。`cacheDays`/OPTIONS 缓存、`replace` 请求/响应正文、解压重写、动态模板/脚本、远程候选、自动下载规则不在本包。
- **前置条件：** 本文只定义语义矩阵；代码实现前需确认第 10 节的未决决策。

## 1. 目标

当一条已启用规则把请求转发到主上游，而主上游在**尚未收到任何请求字节**的早期阶段失败时，允许按显式配置的静态 backup 列表尝试一个备用候选，避免把可恢复的连接/TLS 故障直接暴露给客户端。默认不启用、默认不增加公共候选、默认不进行后台探测。

## 2. 非目标

- 不在失败后重放 `POST`/`PUT`/`PATCH`/`DELETE`、带请求体的请求、流式上传、WebSocket/Upgrade 或不透明 `CONNECT`。
- 不在收到上游响应头或正文后按状态码自动重试；3xx 不自动跟随，5xx 不自动切换。
- 不做健康检查调度器、后台轮询、公共候选池、内网扫描或任意 URL 探测。
- 不改变现有 `RewriteHost`/`Redirect`/`Block`/`Mock`/`Pass` 的匹配语义和默认行为。
- 不把 failover 当作完整镜像插件或上游等价迁移。

## 3. 配置草案（待确认）

建议优先扩展现有 `RewriteHost`，而不是新增一套独立规则动作，以复用主机改写、请求/响应头编辑和现有校验：

```json5
{
  id: "example-mirror",
  host: "primary.example",
  path: "/downloads/.*",
  action: {
    type: "rewrite_host",
    host: "primary.example",
    port: 443,
    sni: null,
    backups: [
      { host: "backup1.example", port: 443, sni: null },
      { host: "backup2.example", port: 443, sni: "cdn.backup2.example" }
    ],
    max_attempts: 2
  }
}
```

备选方案是新增 `Action::Failover { primary, backups, ... }`。两种方案的差异、序列化兼容性和规则包/配置备份行为需在实现前确定；本草案不预设最终 schema。

约束建议：

- `backups` 最多 2 项；`max_attempts` 默认 2（主候选 + 1 个备用），允许 2..=3，且不得超过 `1 + backups.len()`。
- 每个 backup 只允许 `host`、可选 `port`、可选 `sni`；不允许在 failover 候选中使用 `insecure`，TLS 校验不得因切换而放宽。
- 未配置 `backups` 时行为与当前完全一致。
- 备份候选属于本地显式配置，不从网络拉取、不自动发现。

## 4. 方法、请求形态与失败点矩阵

| 阶段/条件 | 是否允许切换 | 说明 |
|---|---|---|
| 请求方法为 `GET`/`HEAD`/`OPTIONS`/`TRACE`，无 `Content-Length`/`Transfer-Encoding`/`Expect`/`Upgrade`，非 WebSocket | 允许 | 只对安全无体请求考虑 failover。 |
| `POST`/`PUT`/`PATCH`/`DELETE`/未知方法，或任何带请求体 framing、`Expect`、Upgrade/WebSocket | 不允许 | 不在失败后重放可能有副作用的请求。 |
| 本地 `Redirect`/`Block`/`Mock`/`Pass` | 不进入 | 未连接上游，不适用。 |
| 不透明 `CONNECT` | 不允许 | 看不到隧道内请求方法与体，不能判断安全重放。 |
| MITM 内层 HTTP 请求 | 仅按本表方法和体条件判断 | 外层 CONNECT 不单独切换；内层请求必须重新满足无体安全条件。 |
| 主候选 DNS 解析失败，尚未写入请求字节 | 建议允许 | 可尝试 backup；仍受总预算约束。 |
| 主候选 TCP 连接失败/超时，尚未写入请求字节 | 允许 | 典型 failover 场景。 |
| 主候选 TLS 握手/证书校验失败，尚未写入请求字节 | 待确认 | 建议允许但继续严格校验证书；不得因切换而关闭校验。 |
| 已连接但尚未写入请求字节 | 允许 | 仅在确认零字节已写入时。 |
| 已写入部分或全部请求字节 | 不允许 | 避免重放或半发送状态不确定。 |
| 已收到上游响应头/正文 | 不允许 | 不按状态码自动重试。 |
| 请求总预算耗尽或已取消 | 不允许 | 不再启动新的候选尝试。 |
| 备份候选也失败 | 不再继续 | 最小版本总尝试次数默认 2；如确认允许 3，仍需满足预算和次数上限。 |

实现时需要一个可测试的纯函数判断“是否仍可切换”，并记录切换原因类别；不能用 `unwrap` 或把未知状态当作可重试。

## 5. 超时与预算

- 单次候选尝试建议 `attempt_timeout_ms` 默认 3000，允许 500..=10000；实际期限取 `min(attempt_timeout_ms, 剩余请求总预算)`。
- 总预算复用现有 `server.transfer_total_timeout_ms`，不新增无界重试；每次连接、TLS、写请求、读响应头都必须消耗同一剩余预算。
- 默认最多 2 次总尝试（主候选 + 1 个备用）；不后台重试、不跨请求缓存失败状态。
- 备份候选的 TLS/HTTP 失败不得把已经写出的部分响应伪装成成功；失败仍按现有 502/504 映射并记录稳定类别。

## 6. Host、SNI 与 TLS

- 每个 backup 的 TCP 目标、端口和 SNI 建议由该 backup 自己定义；主候选的 `sni` 不自动继承给 backup。
- 备份候选默认按自己的 `host` 作为 SNI，显式 `sni` 才覆盖；证书校验始终使用内置可信根，不允许 `insecure`。
- 请求 `Host` 头是保留原始主机、主候选主机还是 backup 主机，必须在实现前确定；这是镜像服务兼容性和隐私的核心决策。
- backup 候选不得自动继承用户态 DNS 优选路由（其主机未必在白名单内）；不得因 failover 绕过原有 DNS/证书/连接池限制。

## 7. 健康检查（建议拆到后续独立子项）

- 本最小版本不实现主动健康检查；只做请求失败点的静态候选切换。
- 如后续实现健康检查：默认关闭、只允许显式配置的 HTTPS URL 和 `HEAD`/`GET` 无体方法、固定超时与总预算、禁止私有/本地/保留地址、禁止后台自动扫描、不得把检查结果写入长期共享状态。
- 健康检查失败只能跳过候选，不得触发无限重试或改变系统 DNS/代理/证书。

## 8. 审计、日志与隐私

- 建议只记录规则 ID、尝试序号、稳定原因类别（如 `connect_failed`、`tls_failed`、`timeout`、`budget_exhausted`、`request_started`、`ineligible_request`）和是否使用了 backup；不得记录请求头、Cookie、Authorization、请求体或响应体。
- 备份主机名属于配置而非流量秘密，但是否在 UI/日志显示需确认；默认避免把完整 URL 或查询串写入日志。
- 一次客户端请求仍只产生一条 `TrafficRecord`；是否新增 `failover_used`/`candidate_index` 字段需先确定兼容策略。
- 备份候选会看到请求的 Host/SNI 和来源 IP；配置文档与 UI 必须提示第三方镜像的隐私与可用性风险。

## 9. 兼容、回滚与测试计划

- 未配置 `backups` 时所有现有规则、规则包、配置备份和热更新行为不变。
- 新字段必须可选、有默认值、通过 `Config::validate`/规则编译校验，并覆盖规则包与完整配置备份往返；旧版应用读取新字段的策略需确认。
- 新增字段的保存/热更新失败必须回滚内存规则并重新加载旧规则，复用现有规则回滚保护。
- 测试只使用纯函数和本地回环 fake 上游，不访问公网：主候选连接失败、TLS 失败、超时、零字节/已写字节、POST/带体、WebSocket/Upgrade、总预算耗尽、备份也失败、未配置备份、3xx/5xx 不重试、审计不泄露敏感值。

## 10. 未决决策（实现前必须确认）

1. 配置形态：扩展 `RewriteHost`，还是新增 `Action::Failover`？
2. backup 的请求 `Host` 头保留原始主机、主候选主机还是 backup 主机？
3. TLS 握手/证书校验失败是否属于可切换失败点？
4. 是否在本轮就包含主动健康检查，还是拆到后续子项？
5. 最大尝试次数与单次超时的具体默认值、允许范围。
6. 是否在 `TrafficRecord`/UI 显示 `failover_used`、候选序号或备份主机名。
7. backup 主机是否允许私有/本地地址（本地配置可信边界）还是仅允许公开域名。

