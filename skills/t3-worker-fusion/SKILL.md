---
name: t3-worker-fusion
description: "Worker Fusion 与 gemini-review 技能：将本机 macOS Gemini.app（任务模式 · Neon 独立额度）通过零抢焦点后台 CLI（/Users/longxiaking/.t3/bin/t3-gemini-review）与本地只读沙箱 MCP（gemini-review-mcp）接入 T3 工程闭环。覆盖：(1) gemini-review 子代理承接 Astra 编码独立盲审；(2) Worker Fusion 事前蓝图（advise --mode plan）与审查打回飞刀（advise --mode patch），强制同步等待落地、白名单校验、git apply --check 与异构复审。"
---

# T3 Worker Fusion & `gemini-review`

使用本机独立 Rust 工具链 [t3-gemini-review](/Users/longxiaking/Documents/t3-gemini-review) 将 macOS `Gemini.app`（任务模式 · Neon 独立 Ultra 额度）作为无感后台引擎接入日常开发与审查闭环。

## 核心架构与红线

- **零抢桌面控制权**：所有驱动走本机已授权 `cua-driver call` 的 `delivery_mode: "background"`，绝不 `AXRaise`、不动鼠标、不碰剪贴板、不点会弹前台 `NSMenu` 的文件夹按钮；原子锁 `dispatch.lock` 仅锁 ~2s 点火动作，发完即释放。
- **全仓只读沙箱 + 结构化交卷**：`Gemini.app` 已挂接本地 MCP `t3-gemini-review`（`/Users/longxiaking/.t3/bin/gemini-review-mcp`，勾选完整文件访问权限），进程内强制 realpath 沙箱与敏感文件黑名单拦截（`.env*`、`*.pem`、`*.key`、`config.toml`、`.npmrc`、`.git/config` 等），永不直接修改业务仓库。
- **硬同步阻塞铁律（防主会话错乱）**：`worker` 与 `gemini-review` 调用 `/Users/longxiaking/.t3/bin/t3-gemini-review` 时，**必须前台同步阻塞等待命令退出**，严禁后台挂起或不等蓝图/飞刀落地就提前结束回合；拿到飞刀补丁后必须在同会话内完成 `git apply --check` → 落盘 → 补反例跑绿再汇报。
- **严禁同模自审**：`worker` 若直接采纳了 Neon 的 `--mode patch` 飞刀补丁，汇报实际作者必须包含 `neon`，按 `--author neon` 交由异构 `Astra 6.3` 独立审查。

## 一、默认开启的两种模式

### 1. `gemini-review`：全量承接 coding + frontend 独立盲审（本地 AGY Neon high 仅作备用）
- **总开关**：`/Users/longxiaking/.t3/hub/gemini-review-policy.json`（默认全量开启：`enabled: true`、`allowRedHard: true`、`allowRelease: true`、`maxRound: 3`、`timeoutSec: 360`）。
- **默认原则**：能用 `gemini-review` 与 `Worker Fusion` 优先用这两个，本地 `AGY Neon high` 子代理彻底退居纯备用。
- **触发方式**：凡 `coding (Astra)` 全量（常规 R1–R3 / `RED_HARD` / `--release`）、`frontend (Astra)` 视图与视觉复核，以及 `worker` 主审不可用回落 Neon 时，统一优先派 `gemini-review` 子代理（主 `muse/muse-ember-1.1 max` / 备 `claudeAgent/opencode-go/deepseek-v4.1-flash[1m] max`）执行（注意：若 `frontend` 本轮实际降级由备用 Neon 写码，跑 `t3-gate.mjs` 必须加 `--no-gemini-app`，强制直走 `AGY Opus 5.5 high` 防止 Neon 自审）：
  ```bash
  /Users/longxiaking/.t3/bin/t3-gemini-review run \
    --cwd <repo> --author <实际作者> --round <1|2|3> [--base <ref>] [--feature] [--complex] [--final] [--release] [--out <report.md>]
  ```
- **失败/失效保底（禁单次早切）**：若 `gemini-review` 子代理提前返回或首次失败（含退出码 `2 / 3 / 4 / 5`：Schema/参数错、需授权或未交卷、超时、App 未开），**必须先用 `t3_thread_send` 在原会话让其继续完成或同模型重试，严禁单次失败或提前返回就重新开始或切换模型**；仅当**连续失败 2 次**时才回落备用模型：**`frontend` 回落 `AGY Opus 5.5 high`**，其余回落本地 `antigravity/gemini-4-neon high`（再连续失败 2 次回落 `DeepSeek V4.1 Flash max`）。遇 **`exit 11`（密钥命中）严禁改派任何云端模型外发**，必须先停手清理敏感内容。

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
  4. 交卷标明实际作者含 `neon`，走异构 `Astra 6.3` 复审。
- **静默降级**：仅当 `t3-gemini-review advise` 明确返回非 `0` 退出码（如 `Gemini.app` 未开/超时）时，`worker` 在同会话内立即独立完成，不阻塞流程。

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
| `2` | 参数错误或结果 Schema 校验失败 | 修正调用参数或退回本地处理 |
| `3` | `NEEDS_INTERACTION`（需授权）或 `RESULT_NOT_SUBMITTED` | 确认是否首次授权或 MCP 工具清单需重连，本次退回本地兜底 |
| `4` | 超时（`REVIEW_TIMEOUT` / `DISPATCH_LOCK_TIMEOUT`） | 退回本地 AGY Neon high / 独立实现 |
| `5` | `Gemini.app` 未运行 / 非 Neon / `cua-driver` 不可用 | 退回本地 AGY Neon high / 独立实现 |
| `11` | `SECRET_DETECTED` / `SENSITIVE_BRIEF` | 立即拦截，严禁外发敏感内容 |

> **升级二进制提醒**：在 `/Users/longxiaking/Documents/t3-gemini-review` 新增 MCP 工具并重编安装 `~/.t3/bin/gemini-review-mcp` 后，需在 `Gemini.app → 关联应用` 移除并重新添加 `t3-gemini-review`（勾选完整文件访问权限）以刷新 `tools/list` 缓存。
