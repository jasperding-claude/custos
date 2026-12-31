# 路线图

## 第一阶段：打通骨架（已完成）

用不依赖数据库的网络诊断插件，验证协议、插件管理、任务与事件。以 macOS 为主平台：手工验收在 macOS 上进行，其他系统由 CI 编译和测试。

| 任务 | 内容 | 依赖 |
|---|---|---|
| [T001](tasks/T001-workspace.md) | 工作区与本地 CI | — |
| [T002](tasks/T002-protocol.md) | 协议类型与编解码 | T001 |
| [T003](tasks/T003-plugin-sdk.md) | 插件 SDK 与示例插件 | T002 |
| [T004](tasks/T004-plugin-host.md) | 插件加载与进程管理 | T003 |
| [T005](tasks/T005-task-engine.md) | 任务引擎与事件存储 | T004 |
| [T006](tasks/T006-http-api.md) | custosd 与 HTTP + SSE | T005 |
| [T007](tasks/T007-netdiag.md) | 网络诊断插件：基础探测 | T003 |
| [T008](tasks/T008-web.md) | Vue 3 前端 | T006 |
| [T009](tasks/T009-desktop.md) | Tauri 桌面外壳 | T007、T008 |
| [T010](tasks/T010-discovery.md) | 未知网络探测：网段、主机、端口、链路 | T006、T007 |
| [T011](tasks/T011-verify-topology.md) | 按网络图验证连通性，已存配置 | T007、T010 |
| [T012](tasks/T012-topology-ui.md) | 网络图查看与编辑 | T008、T010、T011 |
| [T013](tasks/T013-bandwidth.md) | 带宽测试 | T007、T011 |

完成标志：在 macOS 桌面 App 中运行端口检测，实时看到日志，能取消，断线重连后日志不缺失。随后完成网络排查的两个场景：探测未知网络并生成网络图；按事先画好的网络图逐条验证。

## 第二阶段：做深 MySQL

核心增加连接与凭据、审计、备份登记和调度，这些机制不含 MySQL 专用逻辑，第三阶段直接复用。

| 任务 | 内容 | 依赖 |
|---|---|---|
| [T014](tasks/T014-connections.md) | 连接与凭据 | T011 |
| [T015](tasks/T015-audit-confirm.md) | 审计与危险操作确认 | T014 |
| [T016](tasks/T016-mysql-basics.md) | MySQL 插件：连接测试、概况、会话 | T015 |
| [T017](tasks/T017-connections-ui.md) | 连接管理与危险操作的界面 | T016 |
| [T018](tasks/T018-backup-registry.md) | 备份登记与文件管理 | T015 |
| [T019](tasks/T019-mysql-backup.md) | MySQL 备份与导出 | T016、T018 |
| [T020](tasks/T020-mysql-restore.md) | MySQL 恢复、导入与恢复验证 | T019 |
| [T021](tasks/T021-scheduler.md) | 定时任务与过期清理 | T018 |
| [T022](tasks/T022-backup-ui.md) | 备份与定时任务界面 | T020、T021、T025 |
| [T023](tasks/T023-mysql-password.md) | 修改密码 | T017 |
| [T024](tasks/T024-ui-frame.md) | 界面框架：窗口、树、标签与主题 | T017 |
| [T025](tasks/T025-live-views.md) | 声明式视图：实时刷新、层级与命令预览 | T024 |
| [T026](tasks/T026-metrics.md) | 指标采集与曲线 | T025 |
| [T027](tasks/T027-problems.md) | 问题提醒与 24 小时时间线 | T026 |
| [T028](tasks/T028-native-menu.md) | 系统菜单、菜单栏图标与通知 | T027 |
| [T029](tasks/T029-lint-rules.md) | 强制规则与 CI | T026 |
| [T030～T034](tasks/T030-coverage.md) | 覆盖率补到 100% | T029 |

实施顺序：T024、T025 先行，然后 T018～T023，最后 T026～T028。T029～T034 插在 T026 与 T027 之间。界面按[设计规范](design/README.md)实现。

完成标志：添加一个 MySQL 连接，每天自动备份并按规则清理；从备份恢复到临时库并验证；修改密码后，定时备份仍然正常。

支持 MySQL 5.7、8.0、8.4。MariaDB 只要能连接和查看概况，备份恢复在本阶段不承诺。自动测试使用真实的 MySQL 服务端；真机验证写入 `scripts/verify.sh`，本阶段在 T019 和 T023 完成后各集中进行一次。

## 后续阶段

- **第三阶段**：PostgreSQL 与 Redis，SSH 隧道与 SOCKS5，修正并冻结协议 v1。
- **第四阶段**：时序库、MongoDB、EMQX、通知插件；插件签名、离线安装、升级回滚。
- **第五阶段**：BS 登录、角色、TLS，以及手机网页适配。
- **第六阶段**：各系统安装包、签名公证、国产系统兼容，按需做手机 App。

每个阶段开始前再写该阶段的详细任务单。
