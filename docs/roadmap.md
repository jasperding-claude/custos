# 路线图

## 第一阶段：打通骨架

用不依赖数据库的网络诊断插件，验证协议、插件管理、任务与事件。以 macOS 为主平台：手工验收在 macOS 上进行，Linux 与 Windows 须通过 CI。

| 任务 | 内容 | 依赖 |
|---|---|---|
| [T001](tasks/T001-workspace.md) | 工作区与三系统 CI | — |
| [T002](tasks/T002-protocol.md) | 协议类型与编解码 | T001 |
| [T003](tasks/T003-plugin-sdk.md) | 插件 SDK 与示例插件 | T002 |
| [T004](tasks/T004-plugin-host.md) | 插件加载与进程管理 | T003 |
| [T005](tasks/T005-task-engine.md) | 任务引擎与事件存储 | T004 |
| [T006](tasks/T006-http-api.md) | custosd 与 HTTP + SSE | T005 |
| [T007](tasks/T007-netdiag.md) | 网络诊断插件 | T003 |
| [T008](tasks/T008-web.md) | Vue 3 前端 | T006 |
| [T009](tasks/T009-desktop.md) | Tauri 桌面外壳 | T007、T008 |

完成标志：在 macOS 桌面 App 中运行端口检测，实时看到日志，能取消，断线重连后日志不缺失。

## 后续阶段

- **第二阶段**：连接与凭据、调度、审计；做深一个关系库（导入导出、定时备份、恢复验证、改密码）。
- **第三阶段**：第二个关系库与 Redis，修正并冻结协议 v1。
- **第四阶段**：时序库、MongoDB、EMQX、通知插件；插件签名、离线安装、升级回滚。
- **第五阶段**：BS 登录、角色、TLS，以及手机网页适配。
- **第六阶段**：各系统安装包、签名公证、国产系统兼容，按需做手机 App。

每个阶段开始前再写该阶段的详细任务单。
