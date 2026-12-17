---
name: t3-worker-fusion
description: "Worker Fusion、Explorer Fusion 与 gemini-review 技能：将本机 macOS Gemini.app（任务模式 · Neon 独立额度）通过零抢焦点后台 CLI（~/.t3/bin/t3-gemini-review）与本地只读沙箱 MCP（gemini-review-mcp）接入 T3 工程闭环。覆盖：(1) gemini-review 子代理承接 Astra 编码全量盲审及 frontend 回落 Astra 写码（--co-author gpt）时的前端独立盲审（frontend 默认以 Ember 1.1 max 为外壳，经 t3_frontend MCP + t3-gemini-review advise 调 Gemini.app Neon 写码，主审 Astra 6.3 low，严禁 Neon 审 Neon）；(2) Worker Fusion 事前蓝图（advise --mode plan）与审查打回飞刀（advise --mode patch）；(3) Explorer Fusion 全仓只读扫 Bug 与深度排障（audit，支持多域并发调用）。"
---

# T3 Worker Fusion & `gemini-review`

使用本机独立 Rust 工具链 `t3-gemini-review` 将 macOS `Gemini.app`（任务模式 · Neon 独立 Ultra 额度）作为无感后台引擎接入日常开发与审查闭环。

> **模式区分（禁混淆）**：本技能的 **Worker Fusion**（本机 `Gemini.app` Neon 顾问/飞刀）与已停用的云端 **Dots Fusion**（`t3-fusion-sentinel` / `dots-policy.json`）完全独立，互不影响。

## 核心架构与红线

- **后台派发与并发**。驱动使用已授权的本机 `cua-driver` 后台模式，不抢焦点、不动鼠标或剪贴板。默认 8 个活跃槽位，全线在途 ≤8 路，建议错峰 8–10 秒点火。配置优先级为 `T3_GEMINI_REVIEW_MAX_CONCURRENT` > 策略 `maxConcurrent` > 8，有效值 1–16。超出槽位排队，排队计入总超时。`dispatch.lock` 串行保护清框、发送与确认。
- **全仓只读沙箱 + 结构化交卷**：`Gemini.app` 已挂接本地 MCP `t3-gemini-review`（`~/.t3/bin/gemini-review-mcp`，勾选完整文件访问权限），进程内强制 realpath 沙箱与敏感文件黑名单拦截（`.env*`、`*.pem`、`*.key`、`config.toml`、`.npmrc`、`.git/config` 等），永不直接修改业务仓库。
- **硬同步阻塞铁律（防主会话错乱）**：`worker`、`explorer` 与 `gemini-review` 调用 `~/.t3/bin/t3-gemini-review` 时，**必须前台同步阻塞等待命令退出**（单会话内并发多域 `audit` 时用后台子进程加 `wait` 收口，同样必须等全部任务退出并回收报告后再汇报），严禁不等报告落地就提前结束回合；补丁须在同会话内经 `apply-verified` 验签落盘并跑绿同一反例后汇报。
- **严禁同模/合著自审**：`worker` 若直接采纳了 Neon 的 `--mode patch` 飞刀补丁，汇报实际作者须按 `--author neon --co-author ember`（或 `--co-author ds`）交由异构 `Astra 6.3` 独立审查，同时排除 Neon 与参与合著的 worker 模型；若仅参考 `--mode plan` 蓝图大幅照搬核心设计，同样加 `--co-author neon` 避免回落至同一 Neon 自审。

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

策略 `policy.model` 支持 `"Neon"` 与 `"Carbon"`（省略时默认 `"Neon"`，向后兼容旧策略），命令行可用 `--model <Neon|Carbon>` 或环境变量 `T3_GEMINI_REVIEW_MODEL` 覆盖。优先级为 `--model` > `T3_GEMINI_REVIEW_MODEL` > `policy.model` > `"Neon"`。派发时自动通过 AX 切换模型（已命中时零额外点击），遥测写入 `model` 字段且 Markdown 报告标题动态展示当前模型名。使用 Carbon 时建议采用 30 分钟预算策略：`timeoutSec: 1800`、`activityExtendSec: 300`、`activityMaxSec: 1800`、`totalHardCapSec: 1950`。

## 一、默认开启的三种模式

### 1. `gemini-review`：全量承接 coding 审查 + frontend 回落 Astra 写码时的前端独立盲审（本地 AGY Neon high 仅作备用）
- **总开关**：`~/.t3/hub/gemini-review-policy.json`（默认全量开启：`enabled: true`、`allowRedHard: true`、`allowRelease: true`、`maxRound: 3`、`timeoutSec: 480`）。
- **默认原则**：能用 `gemini-review` 与 `Worker Fusion` 优先用这两个，本地 `AGY Neon high` 子代理彻底退居纯备用。
- Astra 编码交 `gemini-review` 同步盲审。默认前端由 Ember 1.1 max 经 `t3_frontend` MCP 和 Neon 实施，主审 Astra 6.3 low，仅 `--release` 或 RED_HARD 首审升 xhigh，备 CC Ember 1.1 max / DS Flash max。禁止 Neon 审 Neon。
- 前端连续两败或 `exit 3 NEEDS_INTERACTION` 时仅本单回落 Astra 6.3 写码，带 `--co-author gpt` 改走 `gemini-review`，备 AGY Neon high。根据真实作者排除自审。
  ```bash
  ~/.t3/bin/t3-gemini-review run \
    --cwd <repo> --author <实际作者> [--co-author <合著者列表>] --round <1|2|3> [--base <ref>] [--feature] [--complex] [--final] [--release] [--out <report.md>]
  ```
- 若 `diffTruncated` 为真，按 `nextCursor` 传 `diff_cursor` 调用 `review_get_brief` 至 `hasMore=false`，对照 `filesIndex` 核查删除项，可用 `diff_file` 单独复读。未读完不得判 PASS。
- 审查首次失败原会话续跑或同模型重试一次，连续两败才按路由临时回落。遇防注入弹窗按交互规则处理，密钥命中立即停止。

### 2. Worker Fusion v2

- 单文件 ≤50 行的明确小改可由 worker 直做。R1 首败立即切真 Fusion 修 R2。常规功能、前端和非红线 R1 BLOCK 起手用真 Fusion。R1 仍有遗留时，只带上轮 diff 与脱敏诊断增量返修一次，累计两轮未过交 coding（Astra 6.3 high），不重置轮次。
- 资金、权限、事务迁移、复杂 Rust 并发与守护进程、跨模块深度耦合排障、P0 安全或路径边界问题直接交 coding（Astra 6.3 high）。
- 跨文件新功能或重构先定接口、白名单、反例和验收，可用 `advise --mode plan` 输出规格。修复前由外层补最小失败测试并记录红灯。plan 不能替代 patch。
  ```bash
  relay="$HOME/.t3/bin/t3-gemini-review"
  "$relay" advise --cwd "$repo" --mode patch --allow-path src/example.rs \
    --brief "脱敏目标、失败反例和验收条件"
  # 复核返回的 patch 和范围，task_id 取自这次成功的 JSON。
  "$relay" apply-verified --cwd "$repo" --task-id "$task_id"
  ```
- Neon 必须用 `advise_stage_edits` 在白名单内做唯一精确替换或新建，确认 `appliesCleanly=true` 后用 `advise_submit_result` 交卷，省略 patch。禁止手写 diff。MCP 仅写隔离区，执行测试和应用补丁由外层负责。
- 仅在 `apply-verified` 成功且取得 `receipts/<id>.json` 后，按原条件跑绿测试和门禁。交卷列出 task_id、收据、测试和实际作者，标明 `fusion_used=true`。worker 使用 `--author neon --co-author ember`（或 ds），保留既有 GPT 合著时用 `--co-author ember,gpt`，交异构复审。
- 未验签落地须报 `fusion_used=false`。遇 `BASE_MOVED` 重新冻结并派单。不可恢复的失败报主会话按策略重试或升 coding，严禁照文字重写交差。

### 暂存纠错与一次增量返修

`edits` 是扁平对象数组，单项写成 `{op:"replace", path, old_text, new_text}` 或 `{op:"create", path, content}`。按错误中的字段路径或 `opIndex`、`hint` 修正整批。遇 `OLD_TEXT_NOT_FOUND` 可按 `nearLines` 重读，保留缩进和换行，去掉 `L12: ` 这类前缀。

上次补丁已经应用、外层测试失败时，保留当前工作树，重新指定本次白名单。诊断文件须事先脱敏。

```sh
"$relay" advise --cwd "$repo" --mode patch --allow-path src/example.rs \
  --retry-from "$task_id" --diag-file failed-test.txt --brief "仅修复失败断言涉及的逻辑"
```

两个参数仅限 patch。上一单须属于同一仓库且补丁回执有效。通过 `review_get_brief` 的 `retryContext` 读取摘要、上轮 diff（最多 24 KiB，截断时 `patchTruncated=true`）和 UTF-8 诊断（最多 16 KiB，密钥命中退出 11）。直接核对断言和受影响文件，提交最小增量，使用新任务 ID 验签应用并重跑原测试。禁止嵌套返修，二次嵌套以 `MAX_RETRY_DEPTH_EXCEEDED` 退出 2。

### 3. Explorer Fusion：`explorer` 扫仓找 Bug / 深度排障（`t3-gemini-review audit`，支持多域并发）
已对 `explorer`（主 `Ember 1.1 max` / 备 `CC DeepSeek V4.1 Flash max`）开放只读找虫引擎，**无需新增子代理角色**：

- **普通探路 / 查接口 / 切 ≤12KB 上下文（约 80% 场景）**：纯 `explorer` 自己秒完，**不调用** `audit`，不白等。
- **全仓找 Bug / 疑难根因排查 / 跨版本行为对比 / 质量痛点深挖**：启用 **Explorer Fusion 三段式闭环**：
  1. **第一段（Ember 划域圈热点，15~30 秒）**：先把仓库按风险或业务专项切成 2–6 个聚焦域，为每个域确定精准 `--focus <rel_path>` 清单与脱敏疑点假设（严禁把整仓不划范围丢给 Neon 盲扫）。
  2. **第二段（并发 `t3-gemini-review audit` 调 `Gemini.app Neon` 深挖）**：因为 `dispatch.lock` 仅锁 ~2 秒点火，**多域直接并发启动并 `wait` 收口**（全线在途 Gemini.app 并发上限统一 `≤8 路（建议错峰 8–10s 点火）`）：
     ```bash
     ~/.t3/bin/t3-gemini-review audit \
       --cwd <repo> \
       --focus <核心文件或目录1> --focus <核心文件或目录2> \
       --brief "聚焦审计域、关键入口与待核风险假设（脱敏，不含密钥）" \
       --out /tmp/audit_domain1.md
     ```
  3. **第三段（Ember 落地核实去噪）**：等全部 `audit` 退出后，对照源码核实 Neon 报出的每条 `BLOCK` / `NOTE` 的 `file:line` 与逻辑前提，过滤误报，汇总成按 P0/P1 排序的实锤清单交回主会话。
- 审计沿用只读工具和 review_submit_result，服务端禁止暂存。遇 `exit 11` 立即停手脱敏；若因宿主 shell 超时（如 300s）或 CLI `exit 4` 退出，先检查 `~/.t3/run/gemini-review/results/` 是否已落盘同任务 JSON（已落盘直接复用不重跑）；确未落盘则原会话重试 1 次，连续 2 败再降级由 `explorer` 自查并明示未走 Neon 深挖。

## 二、日常运维与退出码速查

```bash
# 查看在线状态、窗口 ID 与当前策略
~/.t3/bin/t3-gemini-review status

# 一键开关门禁自动分流
~/.t3/bin/t3-gemini-review enable
~/.t3/bin/t3-gemini-review disable
```

| 退出码 | 含义 | 处理动作 |
|---|---|---|
| `0` | 成功拿到强 Schema JSON 结果 | 正常解析结果 / 应用校验后补丁 |
| `2` | 参数、策略、验签失败或 BASE_MOVED | 修正原因，漂移时重新冻结 |
| `3` | NEEDS_INTERACTION 或 RESULT_NOT_SUBMITTED | 说明交互阻塞或漏交，按对应角色路由处理 |
| `4` | 排队、派发或执行超时 | 查看 telemetry，原会话重试一次，仍失败报主会话 |
| `5` | 驱动、模型或窗口不可用 | 核对环境，重试后仍失败报主会话 |
| `11` | `SECRET_DETECTED` / `SENSITIVE_BRIEF` | 立即拦截停手清理敏感内容，严禁重试外发或改派任何云端模型 |

### 已安装用户三步升级

1. 在工具仓库执行 `git pull`。
2. 执行 `cargo build --locked --release --bins && install -m 755 target/release/t3-gemini-review target/release/gemini-review-mcp "$HOME/.t3/bin/"`，同时更新 CLI 和 MCP。
3. 在 Gemini.app 的关联应用中刷新或重连 `t3-gemini-review`，确认仍有 7 个工具。如果首次暂存弹出授权提示，核对工具名和本次任务后点一次「允许」。
