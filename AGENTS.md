# Custos 开发约定（实施者必读）

Custos 是项目现场运维工具。本文件面向代码实施者（Codex）。

## 分工

- **Claude**：架构、任务单、PR 审核。
- **Codex**：按任务单写代码和测试，提交 PR，按审核意见修改。
- **仓库所有者**：需求取舍与合并。

## 工作流程

1. 从 `docs/tasks/` 取一个任务，确认前面的 PR 与其依赖均已合并到 `main`。
2. 从最新 `main` 建分支 `codex/<任务号>-<简述>`，例如 `codex/t001-workspace`。
3. 一个任务一个 PR，只做任务单范围内的事。标题格式：`T001: 初始化工作区与本地 CI`。
4. PR 描述按模板填写，逐条说明验收标准如何验证。
5. 审核意见用新提交回应，审核期间不强推。
6. 审核通过后由 Claude 打上 `auto-merge` 标签，并以合并提交并入 `main`。实施者不得自行打标签。

任务单与实际情况冲突、或需要改动协议和架构时，**不要自行决定**：在 PR 中写明问题与建议，等确认后先改文档再改代码。

## 必读文档

- `docs/architecture.md`：架构与决策
- `docs/protocol.md`：核心与插件之间的协议
- `docs/roadmap.md`：阶段与任务清单

## 架构红线

- 认识具体产品（MySQL、Redis 等）的代码只能放在 `plugins/`，核心只放通用机制。
- 插件只依赖 `custos-protocol` 与 `custos-plugin-sdk`，不得依赖 `custos-core`。
- 界面只能通过 HTTP + SSE 访问核心，业务逻辑不得写进 Tauri command。
- 操作系统差异集中在 `custos-platform`，其他 crate 不写 `#[cfg(windows)]` 等条件编译（测试除外）。插件不依赖 `custos-platform`，自身的系统差异集中在该插件的 `platform` 模块。
- 密码等敏感值不得出现在命令行参数、日志、错误信息、事件或 `Debug` 输出中。
- 插件的 stdout 只用于协议消息，日志走协议或 stderr。

## 代码要求

- 库 crate 用 `thiserror` 定义错误类型，可执行程序可用 `anyhow`。
- 不在异步任务里执行阻塞操作。
- 前端使用 Vue 3 组合式 API 与 `<script setup lang="ts">`，开启 TypeScript 严格模式。
- 前端组件不得直接调用 `fetch` 或 Tauri API，一律经 `Transport` 接口。
- 界面按 `docs/design/README.md` 及定稿图实现，颜色一律使用其中的变量。未实现的能力不用假数据占位。
- 前端不得用 `v-html` 渲染插件或服务端返回的内容。
- 开发工具的版本由仓库根目录的 `mise.toml` 统一管理，Rust 以 `rust-toolchain.toml` 为准。文档中的安装步骤一律使用 mise，不要求单独安装工具。
- 新增依赖需在 PR 中说明理由。
- 文档用中文，标识符和日志用英文。

主平台为 macOS，功能须在 macOS 上可用；Linux 与 Windows 不得编译失败。

## 强制规则

以下规则由 CI 检查，不满足不得合并，也不得加例外清单或关闭检查。确需放开时，在 PR 中说明，由仓库所有者决定。

**代码规范**

- 不写注释，包括文档注释。用命名、拆分函数和测试表达意图，设计原因与协议说明写进 `docs/`，待办写进任务单。只保留程序要读取的指令：脚本首行、`shellcheck disable=`、`@vitest-environment`。例外的理由写在属性里，如 `#[allow(unsafe_code, reason = "…")]`。
- Rust 用 `cargo fmt`，前端与脚本用 Prettier。
- Rust 禁止 `unsafe`（个别必需处用带 `reason` 的属性单独放开）、`unwrap`、`expect`、`panic!`、`todo!`、`dbg!`，不得拿着锁等待异步操作。测试代码可用前三者中的 `unwrap`、`expect` 与 `panic!`。
- 前端禁止 `any`、`console` 和未处理的 Promise。
- 单个函数不超过 120 行，复杂度不超过 30，测试代码同样适用。
- 脚本与工作流通过 shellcheck 与 actionlint。

**测试**

- 新增或修改的行为都要有测试，前端与后端相同。修复缺陷时先写出能复现它的测试。
- 行覆盖率要求 100%，由 `scripts/check-coverage.mjs` 检查，不得扩大排除范围：PR 改动的行必须全部覆盖，总体门槛 `scripts/coverage-floor.json` 只升不降。T030～T034 先把旧代码补到 100%，完成前不开始新功能。
- 不得为了通过 CI 而跳过、删除或弱化测试，也不写没有断言的测试来凑覆盖率。

**依赖**

- 不得引入有已知漏洞、来源不明或许可证与 MIT 冲突的依赖。许可证白名单见 `deny.toml`。

**PR 流程**

- 分支一律从最新的 `main` 拉取，目标一律是 `main`，不从其他未合并的分支拉取。
- 按编号顺序合并：前面的 PR 没有合并完，后面的不得合并，草稿也计入。不再需要的 PR 应关闭。
- 合并后删除所在分支。

## 检查

PR 由 GitHub Actions 验证（`.github/workflows/ci.yml`），在 Linux 与 Windows 上编译和测试，在 Linux 上用真实 MySQL 测试。仅改动文档时跳过代码检查。工作流只读仓库，不使用密钥，也不得加入需要密钥的步骤。

CI 不运行 macOS 测试，只在 Linux 上对不含 C 代码的 crate 做 macOS 编译检查（`scripts/check-macos.sh`）。以下改动须由仓库所有者在 Mac 上运行 `scripts/verify.sh` 验证通过后才能合并，PR 中写明需要验证的内容：

- `custos-platform`、各插件的 `platform` 模块、`apps/desktop`，以及其他只在 macOS 上编译或行为不同的代码。
- 含 C 等原生代码的依赖，工具链版本。
- 进程、文件、钥匙串、网络等依赖系统行为的功能。
- `scripts/` 中在 macOS 上运行的脚本。

其他改动不单独验证，在每个阶段结束时集中验证一次。

提交 PR 前在本地按改动范围检查，不必全跑：

| 改动 | 需要运行 |
|---|---|
| 仅文档 | 无 |
| 某个 crate 或插件 | `./scripts/lint.sh`，以及对该 crate 和依赖它的 crate 运行 clippy 与测试 |
| `web/` | `./scripts/lint.sh`，以及在 `web/` 中运行 `pnpm typecheck`、`pnpm coverage`、`pnpm build` |
| 依赖 | 上述对应项，加 `cargo-deny --locked check` 与 `pnpm --dir web audit` |
| 工具链、workspace 配置 | `./scripts/ci.sh` |

单个 crate 的检查示例（有依赖方时追加对应的 `-p`）：

```bash
cargo clippy -p custos-protocol --all-targets --locked -- -D warnings
cargo test -p custos-protocol --locked
```

开发中只跑正在修改的测试，提交 PR 前按上表跑一次即可。同一提交已通过的检查不重复运行。插件应使用 `cfg!(…)` 表达式而非 `#[cfg(…)]` 区分系统，使各分支在任何系统上都参与编译；确需系统专有接口时除外。

PR 描述须写明运行了哪些检查、在哪个系统上、结果如何，以及哪些系统的运行时行为尚未验证，不得把“编译通过”写成“测试通过”。
