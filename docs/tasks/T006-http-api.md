# T006 custosd 与 HTTP + SSE

**依赖**：T005

## 范围

axum 服务，启动参数含数据目录、插件目录和端口：

| 接口 | 说明 |
|---|---|
| `GET /api/health` | 存活检查，免鉴权，只返回状态 |
| `GET /api/plugins` | 插件、动作（含 schema）与加载错误 |
| `POST /api/tasks` | `{plugin, action, input}`，返回 201 与任务 |
| `GET /api/tasks` | 列表，游标分页 |
| `GET /api/tasks/{id}` | 详情与结果 |
| `POST /api/tasks/{id}/cancel` | 取消；已结束则返回 409 |
| `GET /api/events` | SSE |

## 要求

- 本阶段只监听 `127.0.0.1`，不提供修改监听地址的选项。
- 首次启动用密码学安全随机数生成令牌，存于数据目录，仅当前用户可读；除 health 外均要求 `Authorization: Bearer`，常量时间比较。
- 校验 `Host` 只能是 `127.0.0.1` 或 `localhost`（含端口），不开启 CORS。
- 本阶段拒绝执行 `dangerous` 动作，返回 403。
- 错误格式统一为 `{"error":{"code","message"}}`，不暴露内部细节。
- SSE 支持 `Last-Event-ID`；无该头时只推送新事件。每 15 秒发送心跳注释。
- 收到终止信号后停止接收请求，关闭 SSE 连接和全部插件，不残留子进程。
- 日志不记录令牌和任务输入。

## 非目标

登录、TLS、前端静态文件、对外监听。

## 验收标准

- [ ] 每个接口有成功与失败测试，含缺少令牌、错误令牌、非法 `Host`。
- [ ] 端到端测试：启动 custosd，执行 `count`，中途断开 SSE，带 `Last-Event-ID` 重连后事件完整。
- [ ] 测试证明优雅退出后无插件进程残留。
- [ ] README 补充本地启动与 curl 示例。
