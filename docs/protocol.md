# 插件协议 v0（草案）

在接入两个关系库和 Redis 之前允许不兼容修改，之后冻结为 v1。

## 传输

- 核心启动插件进程，通过 stdin/stdout 交换 JSON-RPC 2.0 消息，不支持批量请求。
- 每条消息为一行 UTF-8 JSON，以 `\n` 结尾，消息内部不得有未转义换行。
- 单行上限 4 MiB，超出视为协议错误，由核心终止插件。
- stdout 只能输出协议消息。stderr 由核心作为插件诊断日志收集。
- 大数据写文件，协议只传路径和元数据。

## 清单 `plugin.toml`

清单是动作定义的唯一来源，核心不启动插件即可列出动作。

```toml
id = "custos.netdiag"
name = "网络诊断"
version = "0.1.0"
protocol = 0

[entry]
linux-x86_64 = "bin/netdiag"
macos-aarch64 = "bin/netdiag"
windows-x86_64 = "bin/netdiag.exe"

[[actions]]
id = "tcp_check"
title = "端口检测"
risk = "safe"                  # safe | caution | dangerous
input_schema = "schemas/tcp_check.json"
result_view = "table"          # table | keyvalue | chart | text | topology
mobile = true                  # 缺省 false
# implements = "backup.create/v1"  可选，标准能力
# connection = true                 可选，执行时需要选择一个连接（第二阶段）
# preview = "restore_preview"       可选，危险动作执行前用于展示影响范围的安全动作
```

需要连接的插件另外声明连接的结构：

```toml
[connection]
schema = "schemas/connection.json"
test = "test_connection"       # 用于测试连接的安全动作
```

- 连接 schema 中标记 `"writeOnly": true` 的字段为**敏感字段**，只能是顶层字符串。核心将其与其他字段分开、加密保存，任何接口都不返回其内容。
- `preview` 指向的动作须为 `safe`，与原动作使用相同的输入 schema，且 `connection` 相同。

- 插件和动作的 `id` 只允许小写字母、数字、`.`、`_`、`-`，须以字母开头，且不得以 `.` 结尾。
- `version` 须为合法的语义化版本（SemVer 2.0），它与 `id` 一起构成安装目录名。
- 校验失败时须指出出错的字段或行号，便于插件作者排查。
- 清单内路径均相对插件目录，不得为绝对路径或指向目录之外（包括经由符号链接）。
- `input_schema` 使用 JSON Schema 2020-12，核心在调用前校验输入，不加载远程引用。

`result_view` 对应的输出：

| 值 | 输出结构 |
|---|---|
| `table` | `{"columns":[{"key","title"}],"rows":[{…}]}`，可选 `notes`（字符串数组，显示在表格下方）；行内可选 `actions` 见下文 |
| `keyvalue` | `{"items":[{"label","value"}]}` |
| `chart` | `{"series":[{"name","points":[[毫秒时间戳, 数值]]}]}` |
| `text` | `{"text":"…"}` |
| `topology` | 见下文「网络图」（T010 起支持） |

表格的行可带 `actions`：`[{"id":"kill_session","input":{…}}]`，`id` 为同一插件的动作。界面在该行提供进入该动作的按钮，并填好 `input` 和当前连接，用户仍须自行执行或确认。

结果可带 `metrics`：`[{"title","value","unit","tone"}]`，显示为顶部数字条，`unit` 与 `tone` 可缺省。表格的列可带 `format`：`duration` 表示以秒计的时长，由界面格式化。行可带 `id`（字符串或数字），用作刷新时的稳定标识，缺省时按全部内容识别。

行可带 `level`（缩进层级，从 0 起）与 `tone`（`ok`、`warn`、`bad`），`tones` 为各列的 `tone`（`{"seconds":"bad"}`）。界面据此呈现，不解释含义。危险动作的预览结果可带 `command`（字符串，将要执行的命令），不得包含敏感值。（T025 起支持）

### 视图

插件可声明连接展开后显示的视图（T025 起支持）：

```toml
[[views]]
id = "sessions"
title = "会话"
action = "sessions"       # safe 且 connection = true
refresh = 5               # 建议的刷新间隔（秒）：0、2、5、15、30，缺省 5，0 表示不自动刷新
```

顺序即界面顺序。视图经核心直接执行，不产生任务、事件与审计记录；日志和进度随结果返回（最多 128 条、64 KiB）。单次最长 30 秒，插件应在此之前自行超时。

视图会被频繁调用，因此插件不得在每次刷新时执行开销随数据量增长的查询，这类内容须缓存或按需获取。

### 指标

清单顶层可声明 `metrics = "<动作 ID>"`，指向一个需要连接、`risk = "safe"` 的动作。核心默认每 30 秒调用一次，不产生任务、事件和审计。动作的 `output` 为：

```json
{"metrics":[{"id":"connections","title":"连接数","unit":"个","value":12,"max":500}]}
```

- 最多 16 项，`id` 不重复。`max` 可省略。
- `value` 为 `null` 表示暂不可用，例如权限不足，或累计值还没有上一次的读数。不得用 0 代替。
- 累计值由插件换算为速率。计数归零、服务端更换或间隔异常时返回 `null`。
- 登录失败须返回认证失败错误码，核心据此暂停采集，直到连接修改或测试成功，避免账号被锁定。

### 网络图

`topology` 结果与网络图输入共用同一结构：

```json
{
  "nodes": [{"id":"local","label":"本机","address":"10.0.0.5","kind":"local"}],
  "edges": [{
    "id":"e1","source":"local","target":"db","protocol":"tcp","port":5432,
    "status":"ok","metrics":{"loss_percent":0,"avg_ms":1.2,"p95_ms":2.0,"jitter_ms":0.3},
    "message":""
  }]
}
```

- `kind`：`local`、`host`、`gateway`、`hop`。`address` 可缺省，例如不响应的路由跳。
- `metrics` 的各字段均可缺省，另有可选的 `up_mbps`、`down_mbps`（实测可用）和 `used_up_mbps`、`used_down_mbps`（现有流量）。
- `status`：`ok`、`unstable`、`failed`、`unverified`；作为输入时省略 `status` 与 `metrics`。
- 连线的 `protocol` 为 `tcp` 时表示对端口的探测，须带 `port`；为 `route` 时表示网络链路，不带端口。
- 探测结果可另带以下字段，作为输入时忽略：节点的 `ports`（`[{"port","service"}]`，`service` 为依据端口号的推测，可为 null）和 `evidence`（判断存活的依据），连线的 `service`，以及顶层的 `summary`（`networks` 与 `notes`）。
- 连线可带 `bandwidth`（`{"port":5201,"min_mbps":100}`）：对端须在该端口运行 iperf3 服务。测得的速度写入 `metrics` 的 `up_mbps`、`down_mbps`，低于要求标为 `unstable`，未能测量标为 `unverified`。
- 作为 `verify_topology` 的输入时，只实测源端为本机的连线（`kind` 为 `local`，或地址就是本机地址）；其余标为 `unverified`。`protocol` 可省略：有端口按 `tcp`，无端口按 `route`。输出保留节点和连线的其他字段，因此可直接作为下一次的输入。
- 输入 schema 中标记 `"format":"custos-topology"` 的字段，由前端以网络图编辑器呈现，不支持时退化为 JSON 编辑框。

## 方法：核心 → 插件

### `initialize`（请求）

启动后的第一条消息，10 秒内须响应。

```json
{"protocol_versions":[0],"core_version":"0.1.0","data_dir":"/…","locale":"zh-CN"}
```

响应中的 `id` 和 `version` 必须与清单一致，否则核心拒绝该插件：

```json
{"protocol_version":0,"plugin":{"id":"custos.netdiag","version":"0.1.0"}}
```

### `action.invoke`（请求）

```json
{"task_id":"…","action":"tcp_check","input":{},"connection":null}
```

- 动作结束时才响应 `{"output":{…}}`；同一插件可并发执行多个调用。
- `connection` 仅在动作声明 `connection = true` 时提供，否则为 `null`。敏感字段只出现在 `secrets` 与 `staged` 中，不得写入日志、错误、结果或命令行参数：

```json
{"id":3,"name":"生产库","config":{"host":"10.0.0.8","port":3306,"user":"ops"},
 "secrets":{"password":"…"},"staged":null}
```

- `staged` 仅用于改密码：核心先把新的敏感字段加密暂存，再随调用一并传给插件。
- `workspace` 为核心分配给本次任务的空目录，仅在动作实现了产出或读取文件的标准能力时提供；`artifacts` 为只读的输入文件。见下文「标准能力」。

### `action.cancel`（通知）

参数为 `{"task_id":"…"}`。插件应清理后以 `-32001` 结束原调用。10 秒内未结束时，核心终止插件进程树，该插件上其他运行中的任务一并失败。未知或已结束的 `task_id` 忽略。

取消是请求而非保证。若动作在收到取消时已经完成，或处于不可中断的步骤并最终完成，插件必须返回**真实结果**（成功或具体错误），只有确实因取消而中止时才返回 `-32001`。核心据此判定任务终态，不得因为发送过取消就视为已取消。

### `shutdown`（请求）

插件停止接受新调用，向所有运行中的调用发出取消信号，最多等待 3 秒供其清理，然后响应 `null` 并退出。5 秒内未退出则由核心终止。

stdin 关闭表示核心已退出，插件按同样方式清理后自行退出。

## 通知：插件 → 核心

- `task.progress`：`{"task_id","percent":0-100 或 null,"message"}`
- `task.log`：`{"task_id","level":"debug|info|warn|error","message"}`

某任务的通知必须先于该任务的响应发出；响应之后到达的通知被丢弃。

## 标准能力

动作以 `implements` 声明遵循某个约定，核心据此复用调度、清理和凭据管理，不识别具体产品。约定只增加字段，不兼容的变化使用新的版本号。

### `backup.create/v1`

- 核心提供 `workspace`。插件只在其中写文件，成功时返回：

```json
{"artifacts":[{"path":"shop.sql.gz","sha256":"…","size":1048576}],
 "summary":{"databases":["shop"],"server_version":"8.0.46","tool":"mysqldump 8.0.46"}}
```

- `path` 相对 `workspace`。核心核对路径、大小和校验值后才登记为备份；失败、取消或核对不符时删除整个目录。
- 输出须同时满足该动作的 `result_view`，附加字段不影响展示。

### `backup.restore/v1`

- 输入 schema 中有一个标记 `"format":"custos-backup"` 的整数字段，值为备份编号。核心核对备份属于同一插件且校验值一致，然后以 `artifacts`（绝对路径、校验值、大小、创建时的 `summary`）传给插件。
- 须为 `dangerous`，并声明 `preview`。

### `backup.verify/v1`

- 输入与 `artifacts` 同 `backup.restore/v1`。插件把备份实际恢复到临时位置并核对，成功才返回；结束后不留下临时内容。
- 核心据此记录该备份最近一次恢复验证的时间，区别于只核对校验值的「校验」。

### 执行前自动备份

危险动作可能覆盖已有数据时，由预览结果声明需要先备份的内容，适用于任何声明了 `preview` 的动作：

```json
{"items":[…],"backup_before":{"action":"backup","input":{"databases":["shop"]}}}
```

- `action` 须为同一插件实现 `backup.create/v1` 且非 `dangerous` 的动作，`input` 须符合其输入定义，否则拒绝执行。
- 用户确认后，核心在同一事务中建立备份任务与原任务。**备份没有成功时，原任务不会执行。** 原任务结束前，该备份不能删除。
- 执行时，核心在 `action.invoke` 的 `backup_before` 中提供 `{"id":12,"summary":{…}}`。插件须据此核对将被覆盖的内容确已备份：预览之后目标可能已改变。
- 值为 `null` 表示有内容将被覆盖，但用户选择跳过备份，核心为此单独写入审计。没有内容会被覆盖时不带此字段。
- 任务失败时，核心在错误信息中附上自动备份的编号。

### `credential.rotate/v1`

- 输入不含新密码。新密码由核心暂存并通过 `connection.staged` 提供。
- 插件修改密码后，**必须用新密码重新登录验证成功**才能返回成功。核心随后用暂存值替换当前值。
- 任何其他结果都不代表密码没有改变。核心同时保留新旧两份，并把连接标为「待确认」，由用户分别测试后选定。

## 错误

除 JSON-RPC 标准错误码外：

| 码 | 含义 |
|---|---|
| -32001 | 已取消 |
| -32002 | 动作不存在 |
| -32003 | 连接失败 |
| -32004 | 认证失败 |
| -32005 | 缺少外部工具 |
| -32006 | 执行失败 |

`message` 面向用户，不得包含敏感信息；`data` 可带结构化细节。

## 兼容规则

接收方忽略未知字段；未知请求返回 `-32601`，未知通知忽略。

## Rust 协议接口

- `MessageReader::new` 创建按行读取器。`read` 可在 `select!` 中取消，已消费的前缀保存在读取器中；完整行之间遇到 EOF 返回 `Ok(None)`，超长后须关闭连接。
- `write_message` 先在有界缓冲区完成编码和长度检查，调用者负责串行写入。中途取消可能留下半行，之后不得复用该写端。
- `Message` 按对象解码，不能按字段顺序传数组。缺失字段才走默认值，显式 null 交由字段类型处理；`shutdown` 的单元参数编码为 null。
- `VIEW_PREFIX` 为 `view-`，实时调用借此与十进制持久任务号区分。执行前自动备份的编号和摘要由 `BackupBefore` 承载。
- `Connection` 不提供通用序列化，核心只在构造调用消息时写出明文。`Secret::expose` 与 `expose_mut` 仅用于驱动、加解密或专用协议消息，调试输出不得展示消息内容，清单诊断不能回显源文本。

插件端用法见 [Rust 插件 SDK](plugin-sdk.md)。
