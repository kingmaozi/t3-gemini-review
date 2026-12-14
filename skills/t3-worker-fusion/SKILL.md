---
name: t3-worker-fusion
description: "Worker Fusion、Explorer Fusion 与 gemini-review 技能：将本机 macOS Gemini.app（任务模式 · Neon 独立额度）通过零抢焦点后台 CLI（/Users/longxiaking/.t3/bin/t3-gemini-review）与本地只读沙箱 MCP（gemini-review-mcp）接入 T3 工程闭环。覆盖：(1) gemini-review 子代理承接 Astra 编码与前端独立盲审；(2) Worker Fusion 事前蓝图（advise --mode plan）与审查打回飞刀（advise --mode patch）；(3) Explorer Fusion 全仓只读扫 Bug 与深度排障（audit，支持多域并发调用）。"
---

# T3 Worker Fusion & `gemini-review`

使用本机独立 Rust 工具链 [t3-gemini-review](/Users/longxiaking/Documents/t3-gemini-review) 将 macOS `Gemini.app`（任务模式 · Neon 独立 Ultra 额度）作为无感后台引擎接入日常开发与审查闭环。

> **模式区分（禁混淆）**：本技能的 **Worker Fusion**（本机 `Gemini.app` Neon 顾问/飞刀）与已停用的云端 **Dots Fusion**（`t3-fusion-sentinel` / `dots-policy.json`）完全独立，互不影响。

## 核心架构与红线

- **零抢桌面控制权 & 原生并发排队**：所有驱动走本机已授权 `cua-driver call` 的 `delivery_mode: "background"`，绝不 `AXRaise`、不动鼠标、不碰剪贴板、不点会弹前台 `NSMenu` 的文件夹按钮；内置无常驻文件锁 **5 路活跃并发槽位排队**（默认上限 `5`，可由 `T3_GEMINI_REVIEW_MAX_CONCURRENT` 配 `1..=16`，超 5 路静默排队不报超时），原子派单锁 `dispatch.lock` 串行发前清框与发后确认——**天然支持多路并发**，多条独立 `gemini-review` / Worker Fusion 任务可直接同回合并行 `delegate_task`，无需人为串行排队。
- **全仓只读沙箱 + 结构化交卷**：`Gemini.app` 已挂接本地 MCP `t3-gemini-review`（`/Users/longxiaking/.t3/bin/gemini-review-mcp`，勾选完整文件访问权限），进程内强制 realpath 沙箱与敏感文件黑名单拦截（`.env*`、`*.pem`、`*.key`、`config.toml`、`.npmrc`、`.git/config` 等），永不直接修改业务仓库。
- **硬同步阻塞铁律（防主会话错乱）**：`worker`、`explorer` 与 `gemini-review` 调用 `/Users/longxiaking/.t3/bin/t3-gemini-review` 时，**必须前台同步阻塞等待命令退出**（单会话内并发多域 `audit` 时用后台子进程加 `wait` 收口，同样必须等全部任务退出并回收报告后再汇报），严禁不等报告落地就提前结束回合；拿到飞刀补丁后必须在同会话内完成 `git apply --check` → 落盘 → 补反例跑绿再汇报。
- **严禁同模/合著自审**：`worker` 若直接采纳了 Neon 的 `--mode patch` 飞刀补丁，汇报实际作者须按 `--author neon --co-author ember`（或 `--co-author ds`）交由异构 `Astra 6.3` 独立审查，同时排除 Neon 与参与合著的 worker 模型；若仅参考 `--mode plan` 蓝图大幅照搬核心设计，同样加 `--co-author neon` 避免回落至同一 Neon 自审。

## 一、默认开启的三种模式

### 1. `gemini-review`：全量承接 coding + frontend 独立盲审（本地 AGY Neon high 仅作备用）
- **总开关**：`/Users/longxiaking/.t3/hub/gemini-review-policy.json`（默认全量开启：`enabled: true`、`allowRedHard: true`、`allowRelease: true`、`maxRound: 3`、`timeoutSec: 480`）。
- **默认原则**：能用 `gemini-review` 与 `Worker Fusion` 优先用这两个，本地 `AGY Neon high` 子代理彻底退居纯备用。
- **触发方式**：凡 `coding (Astra)` 全量（常规 R1–R3 / `RED_HARD` / `--release`）、`frontend (Astra)` 视图与视觉复核，以及 `worker` 主审连续 2 败回落 Neon 时，统一优先派 `gemini-review` 子代理（主 `muse/muse-ember-1.1 max` / 备 `claudeAgent/opencode-go/deepseek-v4.1-flash[1m] max`）执行（注意：若 `frontend` 本轮实际降级由备用 Neon 写码，跑 `t3-gate.mjs` 必须加 `--co-author neon --no-gemini-app`，强制直走 `AGY Opus 5.5 high` 并彻底排除 Neon 备用与外援）：
  ```bash
  /Users/longxiaking/.t3/bin/t3-gemini-review run \
    --cwd <repo> --author <实际作者> --round <1|2|3> [--base <ref>] [--feature] [--complex] [--final] [--release] [--out <report.md>]
  ```
- **失败/失效保底（禁单次早切，但防注入弹窗单次临时回落）**：
  - **遇 `exit 3 (NEEDS_INTERACTION)`（无人值守时被 Gemini.app 防注入弹窗拦住）**：无需重试、不等待人工点击，**仅本次临时回落备用模型**（`frontend` 回落 `AGY Opus 5.5 high`，其余回落本地 `antigravity/gemini-4-neon high`），**严禁修改默认 `gemini-review` 路由**（后续任务仍优先走 `gemini-review`）。
  - **其余提前返回或首次失败（含 `exit 2 / 4 / 5` 或 `exit 3 RESULT_NOT_SUBMITTED`）**：**必须先用 `t3_thread_send` 在原会话让其继续完成或同模型重试，严禁单次失败或提前返回就重新开始或切换模型**；仅当**连续失败 2 次**时才临时回落备用模型（`frontend` 回落 `AGY Opus 5.5 high`，其余回落本地 `antigravity/gemini-4-neon high`，再连续失败 2 次回落 `DeepSeek V4.1 Flash max`）。
  - **遇 `exit 11`（密钥命中）**：严禁改派任何云端模型外发，必须先停手清理敏感内容。

### 2. Worker Fusion：`worker` 自主按需调用事前蓝图 / 飞刀顾问
已安装到各 CLI 的 `skills/t3-worker-fusion` 目录，由 `worker`（主 Ember 1.1 max / 备 CC DeepSeek V4.1 Flash max）**自行判断是否需要借脑**：

- **无需借脑时直接做**：任务清晰、单文件小改、纯构建/跑绿或自己能稳妥搞定时，直接完成，不浪费等待时间。
- **按需动笔前借脑（`--mode plan`）**：遇到跨文件联动、复杂边界或陌生模块，觉得需要 Neon 顾问先给实施蓝图时按需调用：
  ```bash
  /Users/longxiaking/.t3/bin/t3-gemini-review advise \
    --cwd <repo> --mode plan \
    --focus <核心文件1> --focus <核心文件2> \
    --brief "任务目标、接口契约与验收标准（脱敏，不含密钥）" \
    --out /tmp/wf_plan.md
  ```
- **按需审查打回出飞刀（`--mode patch`）**：被审查 `BLOCK` 打回或卡壳时，由 `worker` 自判是否需要把上轮 `BLOCK` 清单与白名单路径喂给 Neon 顾问拿 `unified diff` 飞刀：
  ```bash
  /Users/longxiaking/.t3/bin/t3-gemini-review advise \
    --cwd <repo> --mode patch \
    --allow-path <允许修改路径1> --allow-path <允许修改路径2> \
    --brief "上轮审查 BLOCK 与根因线索（脱敏）" \
    --out /tmp/wf_patch_notes.md \
    --patch-out /tmp/wf_fix.patch
  ```
  拿到退出码 `0` 后在**同会话**内严格按序执行：
  1. 核对 `/tmp/wf_fix.patch` 路径与内容均在派单白名单内；
  2. `git -C <repo> apply --check /tmp/wf_fix.patch`；
  3. `git -C <repo> apply /tmp/wf_fix.patch` 并补齐反例单测跑绿；
  4. 交卷标明 `--author neon --co-author ember`（或 `ds`），走异构 `Astra 6.3` 复审并排除合著者自审。
- **静默降级**：仅当 `t3-gemini-review advise` 明确返回非 `0` 退出码（且非 `exit 11` 密钥拦截）时，`worker` 在同会话内立即独立完成，不阻塞流程；遇 `exit 11` 必须立即停手脱敏，严禁外发敏感内容。

### 3. Explorer Fusion：`explorer` 扫仓找 Bug / 深度排障（`t3-gemini-review audit`，支持多域并发）
已对 `explorer`（主 `Ember 1.1 max` / 备 `CC DeepSeek V4.1 Flash max`）开放只读找虫引擎，**无需新增子代理角色**：

- **普通探路 / 查接口 / 切 ≤12KB 上下文（约 80% 场景）**：纯 `explorer` 自己秒完，**不调用** `audit`，不白等。
- **全仓找 Bug / 疑难根因排查 / 跨版本行为对比 / 质量痛点深挖**：启用 **Explorer Fusion 两段式闭环**：
  1. **第一段（Ember 划域圈热点，15~30 秒）**：先把仓库按风险或业务专项切成 2–6 个聚焦域，为每个域确定精准 `--focus <rel_path>` 清单与脱敏疑点假设（严禁把整仓不划范围丢给 Neon 盲扫）。
  2. **第二段（并发 `t3-gemini-review audit` 调 `Gemini.app Neon` 深挖）**：因为 `dispatch.lock` 仅锁 ~2 秒点火，**多域直接并发启动并 `wait` 收口**（建议单机并发 3–6 路）：
     ```bash
     /Users/longxiaking/.t3/bin/t3-gemini-review audit \
       --cwd <repo> \
       --focus <核心文件或目录1> --focus <核心文件或目录2> \
       --brief "聚焦审计域、关键入口与待核风险假设（脱敏，不含密钥）" \
       --out /tmp/audit_domain1.md
     ```
  3. **第三段（Ember 落地核实去噪）**：等全部 `audit` 退出后，对照源码核实 Neon 报出的每条 `BLOCK` / `NOTE` 的 `file:line` 与逻辑前提，过滤误报，汇总成按 P0/P1 排序的实锤清单交回主会话。
- **零新弹窗保证**：`audit` 复用了已授权的 6 个只读 MCP 工具与 `review_submit_result` Schema，不新增工具名。遇 `exit 11` 立即停手脱敏；若因宿主 shell 超时（如 300s）或 CLI `exit 4` 退出，先检查 `~/.t3/run/gemini-review/results/` 是否已落盘同任务 JSON（已落盘直接复用不重跑）；确未落盘则原会话重试 1 次，连续 2 败再降级由 `explorer` 自查并明示未走 Neon 深挖。

## 二、日常运维与退出码速查

```bash
# 查看在线状态、窗口 ID 与当前策略
/Users/longxiaking/.t3/bin/t3-gemini-review status

# 一键开关门禁自动分流
/Users/longxiaking/.t3/bin/t3-gemini-review enable
/Users/longxiaking/.t3/bin/t3-gemini-review disable
```

| 退出码 | 含义 | 处理动作 |
|---|---|---|
| `0` | 成功拿到强 Schema JSON 结果 | 正常解析结果 / 应用校验后补丁 |
| `2` | 参数错误或结果 Schema 校验失败 | 首次先原会话 `t3_thread_send` 修正参数重试；连续失败 2 次再回落对应备用（`frontend` 回落 `AGY Opus 5.5 high`，其余回落本地 `AGY Neon high`）或独立实现 |
| `3` | `NEEDS_INTERACTION`（无人值守防注入弹窗）或 `RESULT_NOT_SUBMITTED` | `NEEDS_INTERACTION` 无需重试、不改默认路由，仅本次临时回落备用（`frontend` → `AGY Opus 5.5 high`，其余 → 本地 `AGY Neon high`）；`RESULT_NOT_SUBMITTED` 先原会话 `t3_thread_send` 续跑/重试 1 次，连续失败 2 次再回落 |
| `4` | 超时（`REVIEW_TIMEOUT` / `DISPATCH_LOCK_TIMEOUT`） | 首次先原会话重试 1 次；连续失败 2 次再回落对应备用（`frontend` → `AGY Opus 5.5 high`，其余 → 本地 `AGY Neon high` / 独立实现） |
| `5` | `Gemini.app` 未运行 / 非 Neon / `cua-driver` 不可用 | 首次先原会话核对/重试 1 次；连续失败 2 次再回落对应备用（`frontend` → `AGY Opus 5.5 high`，其余 → 本地 `AGY Neon high` / 独立实现） |
| `11` | `SECRET_DETECTED` / `SENSITIVE_BRIEF` | 立即拦截停手清理敏感内容，严禁重试外发或改派任何云端模型 |

> **升级二进制提醒**：在 `/Users/longxiaking/Documents/t3-gemini-review` 新增 MCP 工具并重编安装 `~/.t3/bin/gemini-review-mcp` 后，需在 `Gemini.app → 关联应用` 移除并重新添加 `t3-gemini-review`（勾选完整文件访问权限）以刷新 `tools/list` 缓存。
