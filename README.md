# custos
Custos（守望）：项目现场运维工具，涵盖数据库、时序库、缓存、EMQX 运维与网络探索、链路诊断


## 文档

- [架构](docs/architecture.md)
- [插件协议](docs/protocol.md)
- [路线图与任务](docs/roadmap.md)
- [开发约定](AGENTS.md)

## 开发环境

工具版本由 [mise](https://mise.jdx.dev) 管理，首次进入仓库时执行：

```bash
mise trust && mise install
```

macOS 还需要 Apple 命令行工具（`xcode-select --install`），用于编译 SQLite 等依赖中的 C 代码。运行测试：

```bash
mise exec -- cargo test --workspace --locked
```

## 本地开发（macOS、Linux）

在仓库根目录执行 `mise exec -- ./scripts/dev.sh`。脚本编译服务和插件，在仓库内的 `.dev/` 安装插件并保存任务与令牌，安装前端依赖并启动服务。打开 http://127.0.0.1:5173/ ，按 Ctrl-C 同时停止两端。

开发代理仅供本机可信环境使用。本机进程可通过代理调用 API，代理自动注入令牌。任务输入会持久化，请勿填写密码等敏感值。
