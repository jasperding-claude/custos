# T001 工作区与本地 CI

**依赖**：无

## 范围

- Cargo workspace（resolver 3、edition 2024），依赖版本统一放在 `[workspace.dependencies]`。
- 创建 `crates/` 下五个 crate：`custos-protocol`、`custos-plugin-sdk`、`custos-platform`、`custos-core`、`custosd`，依赖方向与架构文档一致。
- `rust-toolchain.toml` 固定一个具体的稳定版本；提交 `Cargo.lock` 与 `.gitignore`。
- workspace lints：`unsafe_code` 设为 `deny`（不用 `forbid`，它无法被局部放开）；对 `unwrap_used`、`expect_used`、`panic` 告警，测试代码放行。确需 unsafe 的平台代码由后续任务单独放开。
- `scripts/ci.sh`：依次对整个 workspace 执行格式检查、clippy 和测试，任一失败即退出并返回非零。随后对 `x86_64-unknown-linux-gnu`、`aarch64-apple-darwin`、`x86_64-pc-windows-msvc` 中非本机的目标执行 clippy；缺少目标时报错并提示安装命令，不得静默跳过。脚本兼容 macOS 自带的 Bash 3.2。
- 不添加用于检查的 GitHub Actions 工作流。
- `.gitattributes` 统一文本文件为 LF。

## 非目标

业务逻辑、前端、安装包，以及尚未用到的依赖。

## 验收标准

- [ ] `./scripts/ci.sh` 通过；任一检查失败时返回非零。
- [ ] `custosd --version` 输出版本号。
- [ ] crate 间依赖方向与架构文档一致。
