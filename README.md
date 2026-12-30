# custos
Custos（守望）：项目现场运维工具，涵盖数据库、时序库、缓存、EMQX 运维与网络探索、链路诊断


## 文档

- [架构](docs/architecture.md)
- [插件协议](docs/protocol.md)
- [路线图与任务](docs/roadmap.md)
- [开发约定](AGENTS.md)

## 桌面 App

在 macOS 上构建并打开：

```bash
mise exec -- ./scripts/build-app.sh
```

```bash
open target/release/bundle/macos/Custos.app
```

首次构建需要数分钟。App 只有本机临时签名，**只能在构建它的 Mac 上使用**，复制到其他电脑会被系统拦截；正式签名与公证在后续阶段处理。

- App 会自动启动后台服务 `custosd`。退出 App 后服务继续运行，任务不会中断；需要停止时点击右上角“停止服务”。
- macOS 首次探测内网时会询问是否允许访问本地网络，请选择允许，否则网络诊断会误报为不通。误点拒绝可在“系统设置 → 隐私与安全性 → 本地网络”中打开。
- 数据、日志（`custosd.log`）和插件位于 `~/Library/Application Support/custos`。
- 开发时运行 `mise exec -- ./scripts/dev-desktop.sh`，数据单独存放在 `.dev/desktop`。

在 Linux 上编译需要 WebKitGTK 开发库（Debian、Ubuntu 为 `libwebkit2gtk-4.1-dev`）。

## 备份文件

备份默认保存在数据目录的 `backups/` 中，仅当前用户可读写，**目前未加密**，请注意保管含有业务数据的文件。可用 `custosd --backup-dir 目录` 指定其他位置，目录须为空或由 Custos 建立；更改后已有备份留在原处，仍可使用。

## 在真实机器上验证

```bash
./scripts/verify.sh
```

一条命令完成全部步骤：安装工具、运行 Rust 测试、检查网络诊断的各项功能、由 Playwright 自动操作网页界面，并用测试版 App 自动操作 App 窗口内的界面；macOS 上还会构建正式版 App，检查启动、连接、退出与重开。运行期间会自动打开和关闭 App 窗口，请不要操作它。日志和截图打包为 `verify-result.tar.gz`。结束、失败或按 Ctrl-C 后都会清理本次产生的其他文件，运行前已存在的编译产物和数据不受影响；工具和依赖的全局下载缓存由 mise、cargo、pnpm 管理，不会删除。日志会遮盖用户名、主机名和 MAC 地址，但日志和截图包含内网 IP。

可选参数：`--quick` 跳过 Rust 测试，`--no-ui` 跳过界面，`--no-app` 跳过桌面 App，`--scan` 额外探测本机所在网段（请先确认允许扫描），`--keep` 保留编译产物和测试浏览器以便下次更快。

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

### 连接主密钥

`custosd --key-store keychain|file` 选择主密钥来源。macOS 和 Windows 默认使用系统钥匙串。Linux 常在无桌面会话、无 Secret Service 的服务器上运行，默认使用数据目录的 `master.key`，显式选择钥匙串会报不可用。文件模式依赖目录和文件权限，能同时读取数据库和密钥的人可以解密凭据。请分别安全备份，恢复时使用原来的密钥来源。钥匙串访问失败不会自动改用文件。

`scripts/dev.sh` 和 `scripts/verify.sh` 使用文件模式。桌面验证可设置 `CUSTOS_KEY_STORE=file`，仅为 App 新启动的服务追加 `--key-store file`，不改变已运行服务。该变量只指定后端，不传递密钥。请仅在受信任的启动环境中设置，使用独立的验证数据目录。

## 许可证

[MIT](LICENSE)
