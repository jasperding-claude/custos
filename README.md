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

## 本地启动 custosd

在仓库根目录执行以下命令（macOS、Linux）。终端未激活 mise 时，`cargo` 前加 `mise exec --`。使用专用数据目录，服务会将其权限设为 0700。

```sh
data="$HOME/.custos-demo"
plugin="$data/plugins/custos.echo/0.1.0"
cargo build --locked -p custos-echo -p custosd
mkdir -p "$plugin/bin"
cp -R plugins/echo/plugin.toml plugins/echo/schemas "$plugin/"
cp target/debug/custos-echo "$plugin/bin/"
target/debug/custosd --data-dir "$data" --plugin-dir "$data/plugins" --port 0
```

仅监听 127.0.0.1。默认端口为 0，由系统分配。默认插件目录为数据目录下的 `plugins`。默认数据目录如下。

- macOS 使用 `~/Library/Application Support/custos`。
- Linux 使用 `$XDG_DATA_HOME/custos`，未设置时使用 `~/.local/share/custos`。
- Windows 使用 `%LOCALAPPDATA%\custos`。文件继承目录 ACL，当前版本不设置或校验用户专属 ACL，请使用仅本人可访问的目录。

另开终端执行以下命令（需要 jq）。令牌从标准输入传给 curl，避免出现在进程参数中。异常退出可能留下旧的 `runtime.json`，复用前应检查 health 和需鉴权的 info。

```sh
data="$HOME/.custos-demo"
base="http://127.0.0.1:$(jq -r .port "$data/runtime.json")/api"
custos_api() {
  printf 'Authorization: Bearer %s\n' "$(cat "$data/token")" | curl -sS -H @- "$@"
}
curl -sS "$base/health"
custos_api "$base/info"
custos_api "$base/plugins"
custos_api -H 'Content-Type: application/json' -d '{"plugin":"custos.echo","action":"count","input":{"count":10,"interval_ms":500}}' "$base/tasks"
custos_api "$base/tasks?limit=10"
custos_api -N -H 'Last-Event-ID: 0' "$base/events"
# Ctrl-C 结束订阅后执行
custos_api -X POST "$base/shutdown"
```

任务列表以 `before` 倒序翻页，`GET /api/tasks/{id}/events` 以 `after` 正序翻页。将响应的 `next` 作为下一页游标，值为 null 时结束。`limit` 默认 50，超出 1–100 返回 400。请求体上限为 4 MiB。任务输入会持久化，请勿传入密码等敏感值。

SSE 默认仅推送新事件。重连时用 `Last-Event-ID` 指定最后收到的编号，非法值返回 400。编号超过当前最大值时返回 409 和 `event_cursor_ahead`，客户端应清除旧事件缓存，从 0 重新订阅。代理须将 Host 和存在的 Origin 设置为与本机服务一致的值，并限制代理自身的访问来源。
