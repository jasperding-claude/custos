# Rust 插件 SDK

在同步入口用 `Plugin::new` 指定与清单一致的编号和版本，按动作编号注册异步处理函数。处理函数接收本次调用的 `Context` 和 JSON 输入，返回 JSON 输出或 `RpcError`。

```no_run
use custos_plugin_sdk::Plugin;

fn main() -> Result<(), custos_protocol::Error> {
    Plugin::new("example", "0.1.0")
        .action("echo", |_ctx, input| async move { Ok(input) })
        .run()
}
```

`run` 独占标准流和 panic 钩子，避免默认钩子泄露敏感值。stdout 只发[协议](protocol.md)消息；stdin 阻塞读取可能永远不返回，运行时在后台关闭，入口应在返回后直接退出。SDK 只启用计时器，需要异步网络的插件自行提供 I/O 驱动，耗时操作须让出执行权。

## 调用上下文

- `connection()` 取得可选连接。日志、进度、错误、结果和命令行均不得含凭据。`is_view()` 区分实时查询与普通任务。
- `data_dir()` 是核心创建、仅当前用户可访问的插件目录。`workspace()` 是可选的本次工作目录，`artifacts()` 是已核对的只读输入，`backup_before()` 提供执行前自动备份信息。
- `log(level, message)` 和 `progress(percent, message)` 需要等待队列容量，进度未知时传 `None`。处理函数结束或展开栈即封闭所有上下文副本，之后的新通知会丢弃。
- 用 `cancelled().await` 等待取消，清理后仅在实际中止时返回 `Err(ctx.cancelled_error())`。已完成或不可撤回的操作仍返回真实结果。
