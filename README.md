# t3-gemini-review

Rust 2024，同步 stdio MCP 服务和 macOS Gemini.app 后台审查 CLI。队列保存在本机。Gemini 调用工具时会看到返回的 diff 和仓库内容，使用前应确认项目允许交给该模型审查。敏感文件过滤与新增行扫描只能识别已定义的模式。

## 构建与安装

使用仓库指定的 Rust 工具链、项目自己的 target 目录。普通打包需要 Node.js、Git 和 T3 门禁，内联 diff 用内置纯 Rust 实现计算 SHA-256。后台操作需要已授权的 cua-driver 和打开的 Gemini 主窗口。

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
    "t3-gemini-review": {
      "command": "/Users/<your-username>/.t3/bin/gemini-review-mcp",
      "args": []
    }
  }
}
```

如自定义队列目录，MCP 进程与 CLI 都要设置相同的绝对路径 `T3_GEMINI_REVIEW_HOME`。仅在 Gemini 中注册 MCP 服务。CLI 由终端或门禁调用。

### 已安装用户三步升级

1. 在工具仓库执行 `git pull`。
2. 执行 `cargo build --locked --release --bins && install -m 755 target/release/t3-gemini-review target/release/gemini-review-mcp "$HOME/.t3/bin/"`，同时更新 CLI 和 MCP。
3. 在 Gemini.app 的关联应用中刷新或重连 `t3-gemini-review`，确认仍有 7 个工具。如果首次暂存弹出授权提示，核对工具名和本次任务后点一次「允许」。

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

- `--co-author`、`--base`、`--feature`、`--complex`、`--final`、`--release` 透传给门禁，并强制附加 `--no-gemini-app` 避免递归。用 `T3_GATE_BIN` 覆盖门禁脚本。
- `--inline-diff FILE` 跳过门禁，默认作者为 gpt。`--brief` 自定义说明，`--timeout` 单位为秒。`run --dry-run` 打包并校验策略和驱动文件，不操作窗口。
- `CUA_DRIVER_BIN` 默认使用 `~/.local/bin/cua-driver`。操作只用后台模式。若侧栏没有新对话按钮，仅尝试“文件 → 发起新对话”菜单。
- `T3_GEMINI_REVIEW_LOCK_TIMEOUT_MS` / `T3_GEMINI_REVIEW_LOCK_STALE_MS` 分别控制派发锁等待时间（默认跟随派发预算）和过期时间（默认 60000 毫秒）。锁覆盖选窗至点击发送，等待交卷时已释放。旧任务在下一次派发后只看自身结果文件。持有文件锁的活跃任务不会因过期被回收。
- `T3_GEMINI_REVIEW_POLL_MS` / `T3_GEMINI_REVIEW_SETTLE_MS` 默认 1500 / 15000。等待期连续看到复制按钮且无停止按钮，仍未收到结果时报告漏交卷。

退出码 0 表示命令成功。`run` 的 PASS 和 BLOCK 均为有效结果，具体结论看 verdict。2 表示参数、策略、文件或结果无效，3 表示需要交互或未交卷，4 表示超时，5 表示驱动、窗口、模式或模型不可用，11 表示命中敏感内容。

### v2 只读工具

- `review_list_files` 设置 `include_outline=true` 后，`outlines` 按路径返回行号和单行签名。扫描不超过 1 MiB 的 Rust、JS/TS、Python 和 Go 文本，每文件最多 25 条，响应不超过 48 KiB。正则提纲仅用于导航。
- `review_search_code` 设置 `context_lines=1` 至 `5` 可加上 `before`、`after` 数组。默认 0，匹配和上下文共用 32 KiB。
- 单文件 `review_read_file` 继续返回带行号的文本，最多 400 行或 32 KiB。批量传 `{"task_id":"…","requests":[{"rel_path":"src/lib.rs","start_line":2,"end_line":50},{"rel_path":"README.md"}]}`。1–12 项按顺序共享 96 KiB，每项最多 400 行。查看 `items` 中的 `totalLines`，遇 `truncated` 用 `nextLine` 续读。若单行超过整批容量，`partialLine` 标记只返回前缀的行，续读从下一行开始。不要混传两种模式。
- 三种工具均经过同一沙箱，patch 任务依次读取 work、before 和仓库文件。

### 分段超时与活跃续期

`run`、`audit`、`advise` 共用以下可选策略字段，沿用 `t3-gemini-review-policy/1`。新增字段单位为秒，接受 1–86400 的整数。

| 阶段 | 默认预算 | 超时错误 |
| --- | --- | --- |
| 等空闲槽位 | `queueTimeoutSec=90` | `QUEUE_TIMEOUT` |
| 等派发锁、AX 操作和发送确认 | `dispatchTimeoutSec=60` | `DISPATCH_TIMEOUT` |
| 确认发送后等待交卷 | `timeoutSec`，由策略指定 | `RUN_TIMEOUT` |

每段独立起算。模型调用 MCP 后，执行期限可延至最后活动时间加 `activityExtendSec`（默认 90）。模型期最多 `activityMaxSec`（默认 600，不低于 `timeoutSec`）。三段共用 `totalHardCapSec`（默认 750），显式 `--timeout` 可进一步压低总上限，支持小数。超时退出 4，错误名与 `telemetry/<id>.json` 的 `errorCode` 一致。

### 模型选择（Neon / Carbon）

`run`、`pack`、`advise`、`audit` 支持在 `Neon` 与 `Carbon` 之间配置目标模型（策略 `policy.model` 接受 `"Neon"` / `"Carbon"`，省略时默认 `"Neon"` 以向后兼容旧策略）。解析优先级为 `--model` > 环境变量 `T3_GEMINI_REVIEW_MODEL` > `policy.model` > `"Neon"`，非法值退出 2。派发时若当前窗口模型未命中目标，CLI 通过 AX 自动打开模型选择器切换（已命中时零额外点击），遥测文件 `telemetry/<id>.json` 写入 `model` 字段，Markdown 报告标题动态展示当前模型名。使用 Carbon 进行重度任务时，建议在策略中配置 30 分钟预算：`timeoutSec: 1800`、`activityExtendSec: 300`、`activityMaxSec: 1800`、`totalHardCapSec: 1950`。

## Worker Fusion 实施顾问

`worker` 遇到跨文件实现、复杂边界、陌生模块或首次审查打回，使用 `advise`。先确认项目允许 Gemini.app 读取仓库。明确给出任务目标和接口契约，去掉密钥与个人信息。默认模式为 `plan`，不需要已有改动或门禁快照。

```sh
relay="$HOME/.t3/bin/t3-gemini-review"
"$relay" advise --cwd "$PWD" --brief "追踪任务超时的调用链，列出最小修复和反例" \
  --focus src/cua.rs --out plan.md

"$relay" advise --cwd "$PWD" --mode patch --brief "保留现有退出码，修复超时并补单测" \
  --allow-path src/cua.rs --allow-path tests/ --focus src/cua.rs \
  --out proposal.md --patch-out proposal.diff
```

- `--cwd` 默认当前目录。沙箱使用真实 Git 仓根，`--focus` 和 `--allow-path` 按 cwd 解析并转为仓根相对路径。白名单只限定编辑范围，空白名单不允许写入。
- 默认 8 个槽位，可用策略 `maxConcurrent` 或更高优先级的 `T3_GEMINI_REVIEW_MAX_CONCURRENT` 设置 1–16。排队计入总超时。
- `--brief` 必填，全文匹配已定义的密钥模式，命中返回 11，不写任务。`--dry-run` 仅打包并打印任务，不检查驱动、不触发 Gemini.app。`--timeout` 限制三段总时长，策略文件不存在时模型初始预算为 180 秒。显式调用不受门禁自动路由开关影响。
- `review_get_brief` 返回任务类型、仓库名、HEAD、需求、模式、白名单及关注文件，不暴露本机根目录。无 HEAD 时该字段为 null。旧任务缺少 kind 时按 review 处理。
- `advise_submit_result` 须提交同一 task_id 与 mode，包含 summary、非空 plan、invariants、test_cases，可附 risks。plan 每项包含 file、action（create、modify 或 delete）、rationale，可附 symbols 和 key_snippet。plan 禁止附补丁。patch 交卷时省略 patch 或传 `@staged`，服务端生成并重放验证差异。
- 仅 advise/patch 允许 `advise_stage_edits(task_id, edits)`。replace 传 path、old_text、new_text，旧文本须唯一精确匹配。create 传 path、content，限 512 KiB。每项都传 op，整批失败不生效。返回 appliesCleanly 为 true 后交卷。
- `--out` 和 `--patch-out` 分别导出报告与补丁。复核结果后运行 `"$relay" apply-verified --task-id "$task_id" --cwd "$PWD" --receipt-out receipt.json`。CLI 核对封卷摘要与全部基线，再检查、应用并验证目标文件，生成 `receipts/<id>.json`。遇 BASE_MOVED 不写主树，重新冻结任务。失败须报告，禁止手写替代。落地后运行原测试，按实际作者送异构审查。
- `review_get_brief` 返回完整 filesIndex。若 hasMore 为真，用 nextCursor 作为 diff_cursor 继续，或用 diff_file 选择单文件并从 0 翻页。diff_limit_bytes 默认 65536，单个超大 hunk 会整段返回。

### 暂存纠错与一次增量返修

`edits` 是扁平对象数组，单项写成 `{op:"replace", path, old_text, new_text}` 或 `{op:"create", path, content}`。按错误中的字段路径或 `opIndex`、`hint` 修正整批。遇 `OLD_TEXT_NOT_FOUND` 可按 `nearLines` 重读，保留缩进和换行，去掉 `L12: ` 这类前缀。

上次补丁已经应用、外层测试失败时，保留当前工作树，重新指定本次白名单。诊断文件须事先脱敏。

```sh
"$relay" advise --cwd "$PWD" --mode patch --allow-path src/cua.rs \
  --retry-from "$task_id" --diag-file failed-test.txt --brief "仅修复失败断言涉及的逻辑"
```

两个参数仅限 patch。上一单须属于同一仓库且补丁回执有效。通过 `review_get_brief` 的 `retryContext` 读取摘要、上轮 diff（最多 24 KiB，截断时 `patchTruncated=true`）和 UTF-8 诊断（最多 16 KiB，密钥命中退出 11）。直接核对断言和受影响文件，提交最小增量，使用新任务 ID 验签应用并重跑原测试。禁止嵌套返修，二次嵌套以 `MAX_RETRY_DEPTH_EXCEEDED` 退出 2。

## gemini-review 子代理

`gemini-review` 专职通过 `t3-gemini-review run` 驱动本机 Gemini.app 的 Neon 任务模式，对 Astra 编码做独立只读审查。主执行者为 Ember 1.1 max，备用 CC DeepSeek V4.1 Flash max。禁止改文件、递归派单或 git 写操作。遇 3、4、5 如实报告，由主会话按策略处理。遇 11 停止外发并脱敏。使用普通 `run` 前需确认安装的门禁支持 `--no-gemini-app` 与 `--diff-out`。更新 MCP 二进制后，重启对应 MCP 服务并确认 7 个工具中包含 `advise_stage_edits`。

## 目录与扩展

- `src/bin/` 提供两个入口。`relay.rs` 处理参数、门禁快照与报告，`policy.rs` 保留策略扩展字段，`secret_scan.rs` 检查新增行、文件名和顾问需求。`relay/advice.rs` 处理顾问任务与导出，`staging.rs` 生成补丁，`relay/apply.rs` 验签落地。
- `store.rs` 管理 `~/.t3/run/gemini-review/{tasks,results}/<task_id>.json`，目录 0700，文件 0600，同目录临时文件原子替换。队列保留审查内容，按项目保密要求管理。任务摘要中的 diff 在打包时冻结，文件工具读取当前工作树，patch 任务优先使用 `staging/<id>/work` 和 before 镜像。CLI 与 MCP 分别写 `telemetry/<id>.json` 和 `telemetry/<id>.mcp.json`，不记录代码或工具参数。
- `cua.rs` 串联点火和轮询，`cua/driver.rs` 限制允许的操作，`cua/lock.rs` 管理锁与当前任务标记。
- `mcp.rs` 同时支持 NDJSON 与 Content-Length，按请求帧格式回包。内置 review_get_brief、review_list_files、review_search_code、review_read_file、review_submit_result、advise_stage_edits 和 advise_submit_result。前四个只读，MCP 不写业务仓库。
- 新增工具时，在 `mcp.rs` 的 `registry()` 注册名称、说明、输入 schema、只读标记和处理函数。入口统一校验参数、task_id 与任务绑定。新增 schema 关键字时同步扩充 `mcp/schema.rs` 的校验器。仓库读取统一用 `sandbox.rs`。在 `tests/mcp.rs` 补充两种帧及拒绝路径测试。
- `cargo test --test cli --test mcp` 使用 target 下独立临时目录、模拟驱动和临时策略，不访问真实 Gemini 窗口。
