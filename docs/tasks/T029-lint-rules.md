# T029 强制规则与 CI

**依赖**：T026

仓库所有者提出的规则，见 `AGENTS.md` 的「强制规则」。本任务让现有代码全部符合，并由 CI 强制执行，不留例外清单。

## 范围

- **CI**：拆分为 lint、Linux 测试与覆盖率、Windows、macOS、前端、依赖六项，由 `required` 汇总。macOS 的两项合并为一项，减少排队。
- **合并顺序**：`merge-order` 状态检查目标分支、编号顺序与是否落后 `main`，任一 PR 合并或关闭后重新计算全部未合并的 PR。
- **删除全部注释**，约 1130 处。注释中解释「为什么」的内容先转为命名、测试或文档，再删除：
  - 设计原因写入 `docs/implementation-notes.md`，按模块分节，只收录代码看不出、误改会出问题的内容。
  - 协议与 SDK 公开接口的说明写入 `docs/protocol.md` 与 `docs/plugin-sdk.md`。
- **格式与 lint**：Prettier、oxlint 类型检查规则、clippy 补充规则，拆分过长与过于复杂的函数，包括测试。
- **测试**：改动的行覆盖率须为 100%，总体门槛只升不降。旧代码的补测由后续任务分批完成。
- **依赖**：升级 `sqlx`，消除 `libsqlite3-sys` 的 RUSTSEC-2026-0459。

## 非目标

- 不改变任何功能、接口、数据格式与界面。

## 要求

- 行为不变：重构只做拆分与改名。测试中的断言不得减少或放宽。
- `sqlx` 升级后，用旧版本创建的数据库必须能正常打开。

## 验收标准

- [ ] `./scripts/lint.sh`、clippy、`cargo-deny check`、`pnpm audit` 全部通过，没有例外清单。
- [ ] 原有测试的断言全部保留，覆盖率不低于实施前。
- [ ] 三个版本的真实 MySQL 测试与 `verify.sh --quick`（网页与 App）没有失败项。
- [ ] `docs/implementation-notes.md` 覆盖凭据、改密、备份、恢复、调度、采集与进程管理中的关键原因。
