# 安全说明

## 威胁模型

dev-sidecar-gpui 是一个**本地开发者代理**，不是面向不可信网络的加固安全网关。

- 默认只监听 `127.0.0.1:31181`。将 `server.host` 改成 `0.0.0.0` 或删除 `127.0.0.1` 限制，会让同一网络中的其他设备使用你的代理与本地 CA 签发的证书；当前没有代理认证。
- MITM 根证书的私钥保存在本机数据目录。能读取该私钥的本地程序可以伪造被你系统信任的站点证书。
- 代理会读取被拦截请求的 URL、主机、头与正文以完成转发。日志只记录主机、无查询串的路径、方法、动作、状态、耗时、字节数与错误文本，不记录头、Cookie、Authorization、查询串、正文或响应内容。
- 被重定向到第三方镜像的 URL、内容与流量对该第三方可见。不要在公共镜像上传凭据、私有仓库令牌或敏感数据。
- 代理没有沙箱、速率限制、上游 allowlist 或 TLS 客户端证书认证。不要在公网或共享网络上开放监听地址。

## 根证书

首次启动时自动生成：

```text
%USERPROFILE%\.dev-sidecar\ca\root-ca.crt   # 可公开的根证书
%USERPROFILE%\.dev-sidecar\ca\root-ca.key   # 私钥，绝不能分享
```

算法为 ECDSA P-256，有效期 10 年，主题 Common Name 为 `DevSidecar Rust Local Root CA`。叶证书只会在某主机实际进入 MITM 时签发，内存缓存，有效期 365 天；不会为纯隧道主机签发证书。

### Windows 安装

在“证书中心”点击 **安装到当前用户** 会启动：

```powershell
certutil -user -addstore Root "$env:USERPROFILE\.dev-sidecar\ca\root-ca.crt"
```

请在 Windows 弹出的安全警告中确认。只信任你确认来源的证书。安装后通常需要重启浏览器。

### Windows 移除

```powershell
certutil -user -delstore Root "<证书的 SHA-1 指纹或序列号>"
```

或在 `certmgr.msc` → **受信任的根证书颁发机构** → **证书** 中删除 `DevSidecar Rust Local Root CA`。在界面重新生成根证书前，应先移除旧证书，否则旧私钥仍被信任。

### macOS / Linux / Firefox

当前版本不会自动安装到这些平台。若手动信任，请使用系统证书管理器导入 `ca/root-ca.crt`；Firefox 使用自己的信任库，需要在设置中单独导入。当前系统代理自动化仅支持 Windows，但证书与代理核心本身是跨平台 Rust 代码。

## 系统代理恢复

Windows 上应用通过 HKCU `Internet Settings` 写入 `ProxyEnable`、`ProxyServer`、`ProxyOverride` 并调用 WinINet 通知。`auto_enable = true` 时启动成功会自动设置；停止代理、退出窗口时会尝试恢复直连。只应在应用自己设置过代理时自动恢复。

如果应用崩溃、进程被强制结束或 Windows 在代理开启时关机，系统代理可能仍指向未监听的端口，表现为无法上网。恢复方法：

1. 重新打开应用并点击 **恢复直连**；或
2. Windows 设置 → 网络和 Internet → 代理 → 关闭“使用代理服务器”；或
3. 以当前用户运行 `reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings" /v ProxyEnable /t REG_DWORD /d 0 /f`，然后在 Internet 选项中刷新。

本项目不修改 WinHTTP 机器级代理，也不接管其他代理软件（如 Clash）的设置；与其他代理同时使用时请自行避免冲突。

## 配置与规则的安全边界

- 只加载本地 `config.json5`；不自动从 URL 拉取规则，也不执行脚本。
- `rewrite_host.insecure = true` 或全局 `verify_upstream_tls = false` 会关闭上游证书校验，容易受到中间人攻击；仅在可信网络排障时临时使用。
- `redirect` 与 `rewrite_host` 规则会把流量发送到规则指定的第三方。请审计每条启用规则的目标。
- 规则主机是正则/通配时可能匹配超出预期的域名，应尽量写精确主机名并保持 `path` 限定。
- 当前没有上游 allowlist 或防 SSRF 设计；本应用假定用户控制自己的配置和本机环境。

## 报告问题

若发现证书私钥被意外提交、日志泄露凭据或系统代理无法恢复等问题，请不要在公开 issue 中粘贴私钥、Cookie、令牌或完整流量。先通过仓库的私有安全报告渠道联系维护者，并附最小复现步骤。

## 构建供应链

源码在本机编写，依赖解析与编译在 GitHub Actions 的 GitHub 托管 `windows-latest` runner 上完成。依赖来自 crates.io；GPUI 使用 crates.io 发布的 `0.3.0`。release 可执行文件当前**没有代码签名**，Windows SmartScreen 可能提示未知发布者；请只使用本仓库 Actions 产物，并核对下载来源。

