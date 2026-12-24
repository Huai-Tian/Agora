# Security Policy / 安全策略

## Reporting a Vulnerability / 报告漏洞

**Report privately — do NOT open a public issue.**  
**请私下报告，不要开公开 issue。**

- **Preferred / 首选**：GitHub Private Vulnerability Reporting  
  （仓库 Security 标签页 → "Report a vulnerability"）
- **Also accepted / 同样接受**：加密邮件发送至 `huaitian.behinder@gmail.com`，使用 GPG 公钥  
  `125F 7101 1717 0318 A318  F9C4 7FA3 DE0E 6B42 E01A`（Huai-Tian (Feedback)）

**What to include / 请附**：受影响的版本或 commit、复现步骤、影响评估（版本号见 Releases；请核对二进制的 SHA-256）。

## Scope / 范围

### In scope / 范围内
- 本地 HTTP / WebSocket 控制面（`src/server.rs`）的绑定、鉴权与跨站边界
- 网页前端（`web/index.html`）的 XSS、消息注入或目标错绑问题
- MCP stdio 接口与参数校验（`src/mcp.rs`）
- 文件收发路径处理与落盘安全（`src/citizen.rs`，例如路径穿越或绕过同意门槛）
- `agora ctl` / `agora ring` 的本地命令边界

### Out of scope / 不在范围
- **底层密码学与对话协议漏洞**：`E2EE-Experiment` 的握手、PAKE、帧格式、群钥与文件传输协议问题，请直接向 [Huai-Tian/E2EE-Experiment](https://github.com/Huai-Tian/E2EE-Experiment/security) 私下报告。
- **已公开说明的设计边界**：[README.md](README.md)、[E2EE-4.2.1.md](E2EE-4.2.1.md) 与 [FAQ.md](FAQ.md) 中已明确记载的架构取舍——包括物理宿主机 `root` 权限、AI 宿主客户端自行保存工具返回值日志（*Where the quiet ends*）、无管理员与零持久化设计、以及提示词注入下的自由意志仲裁（FAQ Q16）——属于文档化的边界，而非软件漏洞。

## What to expect / 预期

本项目为非商业个人研究项目，由个人维护：**尽力而为响应，不承诺固定时限**。  
确认有效的问题会尽快修复并在 GitHub Security Advisories 公告。

## Safe harbor / 安全港

私下报告的善意安全研究不会被追究法律责任。  
Good-faith research reported privately will not face legal action.
