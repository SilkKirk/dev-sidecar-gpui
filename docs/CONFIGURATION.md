# 配置参考

## 位置与加载

默认数据目录：

```text
%USERPROFILE%\.dev-sidecar\
├─ config.json5          # 用户配置（JSON5）
├─ ca\
│  ├─ root-ca.crt        # 本地根证书（PEM）
│  └─ root-ca.key        # 根证书私钥（PEM，仅本机）
└─ logs\
   └─ traffic.jsonl      # 每次请求一行 JSON
```

设置环境变量 `DEVSIDECAR_HOME` 可以整体替换数据目录，适合测试或多实例。

首次启动时，如果 `config.json5` 不存在，会把内置默认配置写入该路径。若已有文件但解析/校验失败，界面会显示错误、把原文件复制为 `config.invalid.json5`，并临时使用内置默认配置；修复配置后重启即可。

界面中的规则开关、端口和设置修改会以普通 JSON 写回 `config.json5`（JSON5 的超集），手工写的注释不会保留。也可以直接编辑文件后重启应用。

## 顶层结构

```json5
{
  version: 1,
  server: { /* ... */ },
  system_proxy: { /* ... */ },
  rules: [ /* ... */ ],
}
```

### `server`

| 字段 | 默认值 | 说明 |
|---|---:|---|
| `host` | `"127.0.0.1"` | 监听 IP。`0.0.0.0` 会允许局域网连接，系统代理仍指向回环地址。仅接受 IP 字面量。 |
| `port` | `31181` | 与上游一致的默认端口，范围 1024–65535（界面限制；配置校验只要求非 0）。 |
| `intercept` | `true` | 是否对命中启用非 `pass` 规则的 HTTPS 主机做 MITM。关闭后 HTTPS 只做隧道转发，HTTPS 上的规则动作不生效。 |
| `verify_upstream_tls` | `true` | 校验上游 TLS 证书。关闭会接受任意上游证书，仅建议排障时使用。 |
| `default_timeout_ms` | `20000` | 上游 TCP 连接、TLS 握手、首次读取响应头的超时（毫秒）。 |
| `max_request_body_bytes` | `33554432` | 单请求体上限（32 MiB）。 |
| `max_header_bytes` | `65536` | 请求头上限（64 KiB）。 |

### `system_proxy`

| 字段 | 默认值 | 说明 |
|---|---|---|
| `auto_enable` | `true` | 启动代理成功后自动设置当前用户系统代理。关闭时可在“系统与设置”页手动设置。 |
| `bypass` | `["localhost", "127.*", "10.*", "172.16.*", "192.168.*", "<local>"]` | 写入 Windows `ProxyOverride` 的绕过项，用 `;` 连接。 |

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

### `path`

对请求的 `path?query` 做区分大小写的 Rust 正则匹配，例如 `/recaptcha/.*`、`^/github/collect(\?.*)?$`。查询串参与匹配，但**不写入流量日志**。

## 动作

### `redirect`

```json5
action: { type: "redirect", to: "https://ghfast.top/https://github.com", status: 302 }
```

`to` 必须是 `http://` 或 `https://` 开头的 URL 前缀，`status` 必须在 300–399。响应 `Location = to.trim_end_matches('/') + path?query`。例如 `/o/r/releases/download/v1/a.zip?x=1` 会跳到 `https://ghfast.top/https://github.com/o/r/releases/download/v1/a.zip?x=1`。只适用于不需要先读取正文的 GET/HEAD 类下载；登录、上传等敏感请求不要配置到第三方镜像。

### `rewrite_host`

```json5
action: {
  type: "rewrite_host",
  host: "fonts.googleapis.cn",
  port: 443,           // 可选；默认沿用原目标端口
  sni: "fonts.googleapis.cn", // 可选；出站 TLS ServerName，默认使用 host
  insecure: false,     // 可选；跳过该规则的上游证书校验
}
```

TCP 连接到改写后的 `host:port`，Host 头随之改写，出站 TLS 使用 `sni`（或 `host`）作为 ServerName。原规则 host 只用于匹配。

### `block`

```json5
action: { type: "block", status: 403, body: "Blocked by dev-sidecar-gpui" }
```

`body` 可选；默认返回一行说明。`status` 默认 403。

### `mock`

```json5
action: { type: "mock", status: 204, content_type: "text/plain", body: "" }
```

不连接上游，直接返回 `status`、`Content-Type` 与正文。`status` 默认 200，`content_type` 默认 `text/plain; charset=utf-8`。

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
- 手工编辑 `config.json5`：重启应用后加载。

## 日志

`logs/traffic.jsonl` 每行一个 JSON 对象，字段包括：`seq`、`at`、`method`、`host`、`path`、`action`、`outcome`、`rule_id`、`status`、`latency_ms`、`bytes`、`error`。`path` 不含查询串；不记录请求头、响应头、Cookie、Authorization、请求体或响应体。日志会追加写入，不会自动轮转；需要长期运行时请自行归档。

