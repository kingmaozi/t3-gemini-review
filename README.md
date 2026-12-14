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

默认读取 `~/.t3/hub/gemini-review-policy.json`，可用 `T3_GEMINI_REVIEW_POLICY_PATH` 覆盖。`run`、`status`、`enable` 和 `disable` 需要已有策略文件。示例如下。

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

退出码 0 表示命令成功。`run` 的 PASS 和 BLOCK 均为有效结果，具体结论看 verdict。2 表示参数、策略、文件或结果无效，3 表示需要交互或未交卷，4 表示超时，5 表示驱动、窗口、模式或模型不可用，11 表示命中敏感内容。

## Worker Fusion 实施顾问

`worker` 遇到跨文件实现、复杂边界、陌生模块或首次审查打回，可使用 `advise`。先确认项目允许 Gemini.app 读取仓库。明确给出任务目标和接口契约，去掉密钥与个人信息。默认模式为 `plan`，不需要已有改动或门禁快照。

```sh
relay="$HOME/.t3/bin/t3-gemini-review"
"$relay" advise --cwd "$PWD" --brief "追踪任务超时的调用链，列出最小修复和反例" \
  --focus src/cua.rs --out plan.md

"$relay" advise --cwd "$PWD" --mode patch --brief "保留现有退出码，修复超时并补单测" \
  --allow-path src/cua.rs --allow-path tests/ --focus src/cua.rs \
  --out proposal.md --patch-out proposal.diff
```

- `--cwd` 默认当前目录，作为只读沙箱根目录。可重复指定 `--focus` 指引阅读，`--allow-path` 仅限定补丁目标，不能限制仓库读取。两者都使用相对路径。未给白名单时仍执行敏感路径检查。
- `--brief` 必填，全文匹配已定义的密钥模式，命中返回 11，不写任务。`--dry-run` 仅打包并打印任务，不检查驱动、不触发 Gemini.app。`--timeout` 单位为秒，缺省读取策略的 `timeoutSec`，策略文件不存在时用 180 秒。显式调用不受门禁自动路由开关影响。
- `review_get_brief` 返回任务类型、仓库名、HEAD、需求、模式、白名单及关注文件，不暴露本机根目录。无 HEAD 时该字段为 null。旧任务缺少 kind 时按 review 处理。
- `advise_submit_result` 须提交同一 task_id 与 mode，包含 summary、非空 plan、invariants、test_cases，可附 risks。plan 每项包含 file、action（create、modify 或 delete）、rationale，可附 symbols 和 key_snippet。plan 模式禁止非空补丁，patch 模式必须附 unified diff。两种交卷工具禁止跨任务类型提交。
- 补丁按 `diff --git a/... b/...`、`--- a/...`、`+++ b/...` 和重命名、复制头核查新旧路径，忽略 `/dev/null`。只接受规范相对路径，拒绝敏感路径、引号转义等歧义写法。非空白名单按完整文件名或目录边界匹配。路径校验不保证补丁可应用。
- 成功后标准输出为 JSON。`--out` 导出 Markdown 蓝图，`--patch-out` 仅供 patch 模式导出原始 diff。两者原子写入、权限 0600。工具不会应用补丁。worker 须复核内容和白名单，在仓库根目录执行 `git apply --check proposal.diff`，通过后方可采纳，应用后跑绿测试。直接采纳 Neon 关键补丁时注明作者含 neon，按 `--author neon` 交 Astra 6.3 异构审查。顾问命令非零退出时独立实现。

## gemini-review 子代理

`gemini-review` 专职通过 `t3-gemini-review run` 驱动本机 Gemini.app 的 Neon 任务模式，对 Astra 编码做独立只读审查。主执行者为 Ember 1.1 max，备用 CC DeepSeek V4.1 Flash max。禁止改文件、递归派单或 git 写操作。遇 3、4、5、11 如实报告，由主会话回落本地 AGY Neon high。使用普通 `run` 前需确认安装的门禁支持 `--no-gemini-app` 与 `--diff-out`。更新 MCP 二进制后，重启对应 MCP 服务并确认工具列表包含 `advise_submit_result`。

## 目录与扩展

- `src/bin/` 提供两个入口。`relay.rs` 处理参数、门禁快照与报告，`policy.rs` 保留策略扩展字段，`secret_scan.rs` 检查新增行、文件名和顾问需求。`relay/advice.rs` 处理顾问任务与导出，`mcp/advice.rs` 校验补丁路径。
- `store.rs` 管理 `~/.t3/run/gemini-review/{tasks,results}/<task_id>.json`，目录 0700，文件 0600，同目录临时文件原子替换。队列保留审查内容，按项目保密要求管理。任务摘要中的 diff 在打包时冻结，文件工具读取当前工作树。
- `cua.rs` 串联点火和轮询，`cua/driver.rs` 限制允许的操作，`cua/lock.rs` 管理锁与当前任务标记。
- `mcp.rs` 同时支持 NDJSON 与 Content-Length，按请求帧格式回包。内置 review_get_brief、review_list_files、review_search_code、review_read_file、review_submit_result 和 advise_submit_result。前四个只读，交卷只写对应结果文件。
- 新增工具时，在 `mcp.rs` 的 `registry()` 注册名称、说明、输入 schema、只读标记和处理函数。入口统一校验参数、task_id 与任务绑定。新增 schema 关键字时同步扩充 `mcp/schema.rs` 的校验器。仓库读取统一用 `sandbox.rs`。在 `tests/mcp.rs` 补充两种帧及拒绝路径测试。
- `cargo test --test cli --test mcp` 使用 target 下独立临时目录、模拟驱动和临时策略，不访问真实 Gemini 窗口。
