# t3-gemini-review

Rust 2024，同步 stdio MCP 服务和 macOS Gemini.app 后台审查 CLI。队列保存在本机。Gemini 调用工具时会看到返回的 diff 和仓库内容，使用前应确认项目允许交给该模型审查。敏感文件过滤与新增行扫描只能识别已定义的模式。

## 构建与安装

使用仓库指定的 Rust 工具链、项目自己的 target 目录。普通打包需要 Node.js、Git 和 T3 门禁，内联 diff 用系统 shasum 计算 SHA-256。后台操作需要已授权的 cua-driver 和打开的 Gemini 主窗口。

```sh
unset CARGO_TARGET_DIR
cargo check --all-targets
scripts/rust-gate.sh
cargo build --locked --release --bins
mkdir -p "$HOME/.t3/bin"
install -m 755 target/release/gemini-review-mcp "$HOME/.t3/bin/"
install -m 755 target/release/t3-gemini-review "$HOME/.t3/bin/"
```

在 Gemini.app 的本地 MCP 配置里添加 stdio 服务，命令填已安装的绝对路径，参数留空。配置示例如下。

```json
{
  "mcpServers": {
    "gemini-review": {
      "command": "/Users/longxiaking/.t3/bin/gemini-review-mcp",
      "args": []
    }
  }
}
```

如自定义队列目录，MCP 进程与 CLI 都要设置相同的绝对路径 `T3_GEMINI_REVIEW_HOME`。仅在 Gemini 中注册 MCP 服务。CLI 由终端或门禁调用。

## 使用

默认读取 `~/.t3/hub/gemini-review-policy.json`，可用 `T3_GEMINI_REVIEW_POLICY_PATH` 覆盖。策略须已存在，示例如下。

```json
{"schema":"t3-gemini-review-policy/1","enabled":false,"allowRedHard":false,"allowRelease":false,"maxRound":2,"timeoutSec":180}
```

`enable` 和 `disable` 只切换门禁自动路由。与旧原型一致，显式 `run` 在策略关闭时仍会派发。流转前可用 `pack` 查看任务，它会写入队列并在标准输出打印完整 diff。`status` 仅核对驱动与主窗口，模型和任务模式在派发时核验。

```sh
~/.t3/bin/t3-gemini-review status
~/.t3/bin/t3-gemini-review pack --cwd "$PWD" --author gpt --round 1
~/.t3/bin/t3-gemini-review run --cwd "$PWD" --author gpt --round 1 --out review.md
```

- `--base`、`--feature`、`--complex`、`--final`、`--release` 透传给门禁，并强制附加 `--no-gemini-app` 避免递归。用 `T3_GATE_BIN` 覆盖门禁脚本。
- `--inline-diff FILE` 跳过门禁，默认作者为 gpt。`--brief` 自定义说明，`--timeout` 单位为秒。`run --dry-run` 打包并校验策略和驱动文件，不操作窗口。
- `CUA_DRIVER_BIN` 默认使用 `/Users/longxiaking/.local/bin/cua-driver`。操作只用后台模式。若侧栏没有新对话按钮，仅尝试“文件 → 发起新对话”菜单。
- `T3_GEMINI_REVIEW_LOCK_TIMEOUT_MS` / `T3_GEMINI_REVIEW_LOCK_STALE_MS` 默认 30000 / 60000。锁覆盖选窗至点击发送，等待交卷时已释放。旧任务在下一次派发后只看自身结果文件。过短的过期时间可能让尚在操作窗口的任务被回收。
- `T3_GEMINI_REVIEW_POLL_MS` / `T3_GEMINI_REVIEW_SETTLE_MS` 默认 1500 / 15000。等待期连续看到复制按钮且无停止按钮，仍未收到结果时报告漏交卷。

退出码 0 代表收到了有效的 PASS 或 BLOCK，具体结论看 verdict。2 表示参数、策略、文件或结果无效，3 表示需要交互或未交卷，4 表示超时，5 表示驱动、窗口、模式或模型不可用，11 表示命中敏感内容。

## 目录与扩展

- `src/bin/` 提供两个入口。`relay.rs` 处理参数、门禁快照与报告，`policy.rs` 保留策略扩展字段，`secret_scan.rs` 检查新增行和文件名。
- `store.rs` 管理 `~/.t3/run/gemini-review/{tasks,results}/<task_id>.json`，目录 0700，文件 0600，同目录临时文件原子替换。队列保留审查内容，按项目保密要求管理。任务摘要中的 diff 在打包时冻结，文件工具读取当前工作树。
- `cua.rs` 串联点火和轮询，`cua/driver.rs` 限制允许的操作，`cua/lock.rs` 管理锁与当前任务标记。
- `mcp.rs` 同时支持 NDJSON 与 Content-Length，按请求帧格式回包。内置 review_get_brief、review_list_files、review_search_code、review_read_file 和 review_submit_result。前四个只读，交卷只写对应结果文件。
- 新增工具时，在 `mcp.rs` 的 `registry()` 注册名称、说明、输入 schema、只读标记和处理函数。入口统一校验参数、task_id 与任务绑定。新增 schema 关键字时同步扩充 `mcp/schema.rs` 的校验器。仓库读取统一用 `sandbox.rs`。在 `tests/mcp.rs` 补充两种帧及拒绝路径测试。
- `cargo test --test cli --test mcp` 使用 target 下独立临时目录、模拟驱动和临时策略，不访问真实 Gemini 窗口。
