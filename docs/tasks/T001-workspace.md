# T001 工作区与三系统 CI

**依赖**：无

## 范围

- Cargo workspace（resolver 3、edition 2024），依赖版本统一放在 `[workspace.dependencies]`。
- 创建 `crates/` 下五个 crate：`custos-protocol`、`custos-plugin-sdk`、`custos-platform`、`custos-core`、`custosd`，依赖方向与架构文档一致。
- `rust-toolchain.toml` 固定一个具体的稳定版本；提交 `Cargo.lock` 与 `.gitignore`。
- workspace lints：禁止 `unsafe_code`；对 `unwrap_used`、`expect_used`、`panic` 告警，测试代码放行。确需 unsafe 的平台代码由后续任务单独放开。
- GitHub Actions：在 PR 和推送 `main` 时，于 Ubuntu、macOS、Windows 执行 `AGENTS.md` 中的三条检查命令。
- `.gitattributes` 统一文本文件为 LF。

## 非目标

业务逻辑、前端、安装包，以及尚未用到的依赖。

## 验收标准

- [ ] 三个系统的 CI 全部通过，工作流权限仅为 `contents: read`。
- [ ] `custosd --version` 输出版本号。
- [ ] crate 间依赖方向与架构文档一致。
