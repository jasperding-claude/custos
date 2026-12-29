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
