# dene

[![CI](https://github.com/desxz/dene/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/desxz/dene/actions/workflows/ci.yml)
[![Release](https://github.com/desxz/dene/actions/workflows/release.yml/badge.svg)](https://github.com/desxz/dene/releases)
[![Latest release](https://img.shields.io/github/v/release/desxz/dene)](https://github.com/desxz/dene/releases)
[![Coverage](https://img.shields.io/badge/coverage-100%25-brightgreen)](https://github.com/desxz/dene/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

[English](README.md) | **简体中文**

<p align="center">
  <img src="assets/dene-banner.jpg" alt="dene — try it safely" width="860">
</p>

> 本中文翻译可能略滞后于英文版；如有出入，以英文版为准。

**放心尝试。** 在工作区的毫秒级写时复制（CoW）快照中运行任意命令、测试套件或本地 CI 步骤。成功后审查差异并应用——或者直接丢弃。命令失败时，你的真实工作区不会有任何改动。用并行快照反复运行同一组测试，提前揪出不稳定（flaky）测试。

```console
$ dene run -- cargo test
✔ Command succeeded (1.42s). Changes in isolated snapshot:
  M  src/auth/token.rs (+18, -4)
  A  tests/auth_edge_case.rs (+45)
Apply changes to workspace? [y/N/d]: y
✔ Applied to workspace.

$ dene hammer -n 30 -j 8 -- pytest tests/auth
⚠ FLAKY DETECTED: 28 passed, 2 failed (6.7% failure rate).

$ dene ci .github/workflows/ci.yml
▶ Job "build"
▶ Step 3 "Run integration tests"
Step 3 "Run integration tests" failed. [r]ollback & retry | [s]hell in snapshot | [a]bort: r
↻ Rolled back to checkpoint; retrying step 3 (attempt 2).
```

- **毫秒级快照**：在支持 CoW 的文件系统上（APFS `clonefile`、Linux reflink/`FICLONE`、无 root 的 OverlayFS），其他文件系统则回退到普通复制。
- **单个二进制**（Linux 上可选使用 `fuse-overlayfs` 辅助进程），无守护进程、无 Docker——你的主机工具直接运行。
- **对 agent 友好**：所有命令共用一份稳定的 JSON 契约（见[JSON 输出](#json-输出)），并提供一键 agent 安装（见 [Agent 集成](#agent-集成)）。
- **缓存感知**：`target/`、`node_modules/`、`.venv/` 等通过符号链接共享而非克隆，即使构建目录有数 GB，快照依然很快。

## 目录

- [为什么需要 dene？](#为什么需要-dene)
- [安装](#安装)
- [快速上手](#快速上手)
- [Agent 集成](#agent-集成)
- [命令](#命令)
  - [`dene run`](#dene-run)
  - [`dene hammer`](#dene-hammer)
  - [`dene ci`](#dene-ci)
  - [`dene init` / `dene hook`](#dene-init--dene-hook)
  - [退出码](#退出码)
- [JSON 输出](#json-输出)
- [配置](#配置)
- [工作原理](#工作原理)
- [平台支持](#平台支持)
- [限制](#限制)
- [常见问题](#常见问题)
- [开发](#开发)
- [参与贡献](#参与贡献)
- [许可证](#许可证)

## 为什么需要 dene？

本地开发与 AI 辅助编程中的两个常见痛点：

1. **不可逆的变更。** 一次迁移、一个代码生成器或一个编程 agent 就地改写了你的工作区。出错时，`git clean` 加重新构建要花上几分钟——未跟踪的在研文件也会被殃及。
2. **看不见的不稳定测试。** 测试跑一次通过，在 CI 里却随机失败，原因是前一次运行的残留。`--count=N` 之类的循环没有用，因为每一轮共享（并污染）同一个目录。

|  | dene | `git stash`/`clean` | `cp -a` + 手动 diff | Docker |
|---|---|---|---|---|
| 隔离范围 | 整棵树，含未跟踪文件 | 仅已跟踪（或 `-u`） | 全量，手动 | 全量，基于镜像 |
| 快照成本 | 毫秒级（CoW） | 快，但手动 | 每次全量复制 | 镜像构建 + 启动 |
| 回滚 | 失败自动回滚 | 手动 | 手动 | 自动 |
| 并行干净运行 | 内置（`hammer`） | 否 | 否 | 可行，但笨重 |

## 安装

macOS 与 Linux 的预编译二进制发布在
[GitHub Releases](https://github.com/desxz/dene/releases)：

```sh
# macOS（示例为 Apple Silicon；请从发布页选择你的目标平台）
tar -xzf dene-v0.1.0-aarch64-apple-darwin.tar.gz
sudo cp dene-v0.1.0-aarch64-apple-darwin/dene /usr/local/bin/

# 校验下载完整性（Linux：sha256sum -c ...）
shasum -a 256 -c dene-v0.1.0-aarch64-apple-darwin.tar.gz.sha256
```

或从源码构建：

```sh
cargo install --git https://github.com/desxz/dene --tag v0.1.0
# 或者，在检出目录中：
cargo build --release   # 二进制位于 target/release/dene
```

在用 AI 编程 agent？安装后运行 `dene init --claude`（或 `--opencode`）
接入，见 [Agent 集成](#agent-集成)。

Linux 二进制在 Ubuntu 22.04 上构建，需要该时期或更新的 glibc。

## 快速上手

```sh
# 1. 交互式默认流程：先审查，再 y/n/d(diff)
dene run -- cargo test

# 2. 非交互：成功则应用，失败则丢弃
dene run --apply -- npm test

# 3. 空运行/探索：绝不触碰真实工作区
dene run --discard -- some-generator --force

# 4. 揪出不稳定测试：用一个干净快照并行运行 30 次
dene hammer -n 30 -j 8 -- pytest tests/auth

# 5. 在本地运行 GitHub Actions 工作流，每步都有检查点快照
dene ci .github/workflows/ci.yml
```

`--` 分隔符推荐但非必需（`dene run cargo test` 也可以），单个带引号的
shell 片段会通过 `sh -c` 执行：`dene run --apply -- "make && make test"`。

## Agent 集成

像 rtk 一样，用一条 init 命令把 dene 接入你的编程 agent——幂等且可逆：

```sh
dene init --claude            # 项目级 CLAUDE.md 指令
dene init --claude --global   # ~/.claude/CLAUDE.md（所有项目）
dene init --claude --hook     # + settings.json 中的 PreToolUse Bash 钩子
dene init --opencode          # OpenCode 插件 (.opencode/plugins/dene.ts)
dene init --show              # 查看安装状态
dene init --claude --uninstall
```

| 目标 | 标志 | 安装内容 |
|---|---|---|
| Claude Code | `--claude` | `CLAUDE.md` 中的指令块（项目级）或 `~/.claude/CLAUDE.md`（`--global`）；加 `--hook` 时还在 `settings.json` 注册 PreToolUse Bash 钩子 |
| Codex | `--codex` | `AGENTS.md` 中的指令块（项目级）或 `~/.codex/AGENTS.md`（`--global`） |
| Copilot | `--copilot` | `.github/muse-instructions.md` 中的指令块（仅项目级） |
| Cursor | `--cursor` | 带 frontmatter 的 `.cursor/rules/dene.mdc`（仅项目级） |
| OpenCode | `--opencode` | TypeScript 插件：项目级 `.opencode/plugins/dene.ts`；全局 `$XDG_CONFIG_HOME/opencode/plugins/dene.ts` 或 `~/.config/opencode/plugins/dene.ts` |

规则文件类目标（Copilot、Cursor、Codex 指令）依赖模型遵循指令块；
Claude 钩子与 OpenCode 插件则在执行前透明改写命令。

**Claude Code 钩子**（`dene hook claude`，全局范围以绝对路径 exec-form 注册，
项目范围用裸 `dene`）：会改写*变更类* Bash 命令——构建/测试运行器、
格式化工具、`rm`/`mv`/`cp`、原地编辑、文件重定向——使其在快照中运行
（带 `DENE_QUIET=1`，dene 本身不产生输出）。改写后的命令会弹出确认；
只读命令、`git`（dene 从不 diff `.git`——被包装的 commit 会丢失）、
命令替换与未知动词原样通过，任何解析问题都放行（fail-open）。
单条命令可用 `DENE_NO_HOOK=1 <command>` 跳过包装。写入 settings 前，
init 会把 `settings.json` 备份为 `settings.json.bak` 并保留全部既有内容；
从不同 dene 路径重复安装会替换旧注册而不是叠加。

**OpenCode 插件**（`.opencode/plugins/dene.ts`，也可由
`dene init --opencode` 安装）：极薄的 TypeScript 垫片，同时注册
OpenCode 2.x（`setup` + `execute.before`）与 1.x
（`tool.execute.before`，需 OpenCode ≥ 1.18.29）入口。所有决策保留在
二进制中（`dene hook opencode [--agent <name>] <command>`）；插件通过
`PATH`、然后 `$DENE_BIN`（绝对路径且文件名为 dene）、再到标准安装目录
解析 dene 二进制，把 dene 所在目录追加到 shell 的 `PATH`，任何失败都
放行原命令。若能读到低于 1.18.29 的 OpenCode 版本，init 将拒绝安装；
若插件文件已被用户修改过，init 也绝不覆盖。

更喜欢插件安装？本仓库本身也是一个 Claude Code 市场：

```
/plugin marketplace add desxz/dene
/plugin install dene@dene
```

该插件的钩子脚本会委托给 `PATH` 上的 `dene` 二进制；未安装 dene 时为空操作。

## 命令

### `dene run`

在一个隔离快照中运行一条命令。成功（退出 0）时，变更文件会被汇总，
由你选择：`y` 应用，`n`/Enter 丢弃，`d` 显示 unified diff 并再次询问。
失败时工作区保证不受影响。

| 标志 | 作用 |
|---|---|
| `-y`, `--apply` | 成功时自动应用（失败仍丢弃） |
| `--discard` | 永不应用（空运行） |
| `--no-cache-bypass` | 连缓存目录也完全隔离（`target/` 被克隆而非符号链接） |
| `--keep-sandbox` | 退出后保留沙盒并打印其路径（调试用） |
| `--timeout <s>` | 在 N 秒后终止命令（退出码 137） |
| `--json` | stdout 输出一份 JSON 报告；除非同时给出 `--apply`，否则从不提示 |

### `dene hammer`

把一条测试命令运行 N 次，每次从同一干净基础快照克隆，并限制并行度。

| 标志 | 作用 |
|---|---|
| `-n`, `--runs <N>` | 总运行次数（默认 20） |
| `-j`, `--jobs <N>` | 并行 worker 数（默认逻辑核心数的一半，至少 1） |
| `--fail-fast` | 首次失败后停止启动新运行 |
| `--no-cache-bypass` | 每个 worker 都完全隔离缓存目录 |
| `--timeout <s>` | 每轮在 N 秒后终止 |
| `--json` | JSON 报告（仅失败轮次包含输出） |

结果报告为 `Deterministic`（全部通过）、`FLAKY DETECTED`（结果混合，
附首次失败的输出）或 `Deterministic failure`（全部失败）。

### `dene ci`

在本地执行 GitHub Actions 工作流的 `run:` 步骤。每步运行前都拍一张检查点
快照；步骤失败时提供 `[r]ollback & retry`、`[s]hell in snapshot`、或
`[a]bort`。全部步骤成功后，累计变更会被应用到工作区（除非 `--discard`）。

| 标志 | 作用 |
|---|---|
| `--job <name>` | 只运行指定 job（原始 id 或展开后的矩阵名） |
| `--step` | 每步前暂停：Enter = 运行，`s` = shell，`a` = 中止 |
| `--discard` | 结束时永不应用累计变更 |
| `--no-cache-bypass` | 禁用缓存共享 |
| `--timeout <s>` | 每步尝试在 N 秒后终止 |
| `--json` | JSON 报告；失败时不提示直接中止 |

支持的工作流特性：完整 YAML（serde_yaml_ng），含**锚点/别名**；
工作流/job/step 三层的 `env:`（按 workflow → job → step 合并，后者胜）；
`defaults.run.{shell,working-directory}`；step 级
`working-directory:` 与 `shell:`（`bash`/`sh`/显式路径）；
`strategy.matrix`（含 `exclude`/`include`，展开为每个组合一个 job，
命名如 `build (os=ubuntu, node=20)`）；`run:` 脚本、名称与 env 值中的
`${{ matrix.* }}` / `${{ env.* }}` 替换，以及基于 `matrix.*`、
`runner.os`、`env.*` 的 step `if:` 条件（比较、`&&`/`||`/`!`、
`always()`/`success()`/`failure()`；未知表达式则运行该步）。
远程 `uses:` 步骤会给出警告并跳过——直接使用你的本地检出。
其余 `${{ }}` 表达式（如 `github.*`）原样透传。

### `dene init` / `dene hook`

`dene init` 把 dene 安装到 agent 中（见 [Agent 集成](#agent-集成)）；
`dene hook <agent>` 是这些集成调用的入口——你不会手动运行它。
`dene hook claude` 通过 stdin/stdout 使用 Claude Code 的 PreToolUse JSON 协议；
`dene hook opencode [--agent <name>] <command>` 在 stdout 以
`{"command": "..."}` 或 `{}` 回答，供 OpenCode 插件使用。

### 退出码

| 情形 | 代码 |
|---|---|
| 被包装命令成功（变更已应用或已丢弃） | 0 |
| 被包装命令/步骤失败 | 命令自身的退出码 |
| 可执行文件不存在 | 127 |
| 被 `--timeout` 终止 | 137 |
| 变更无法写回 | 1 |
| `hammer`：检出 flaky 或确定性失败 | 1 |
| 被中断（Ctrl+C/SIGINT） | 130 |
| 用法错误（坏标志、`--runs 0`） | 2 |

## JSON 输出

`run`、`hammer`、`ci` 三者在 `--json` 模式下都会向 stdout 输出恰好一个
JSON 对象——包括运行时错误。各命令共用一个稳定信封：

- `command` — `"run"` | `"hammer"` | `"ci"`
- `schema_version` — 当前为 `1`
- `success` — 布尔值
- `exit_code` — 整数，与进程退出码一致

示例（`dene run --json`，经 `jq` 美化；实际输出为一行紧凑 JSON）：

```json
{
  "command": "run",
  "schema_version": 1,
  "success": true,
  "exit_code": 0,
  "applied": false,
  "apply_failures": [],
  "duration_ms": 8,
  "sandbox": null,
  "added": ["added.txt"],
  "modified": ["src.txt"],
  "deleted": [],
  "added_dirs": [],
  "deleted_dirs": []
}
```

各命令的专属字段：

- **`run`** — `duration_ms`、`applied`、`apply_failures`（无法写入的路径）、
  `--keep-sandbox` 时的 `sandbox`（路径）、命令无法启动时的 `error`，
  以及上面的 diff 列表。
- **`hammer`** — `runs`、`completed`、`passed`、`failed`、`flaky`、
  `deterministic_failure`、`interrupted`、`avg_duration_ms`，以及每轮失败的
  `{run, exit_code, duration_ms, stdout, stderr}`（通过轮次的输出被省略，
  让报告保持精简）。
- **`ci`** — `steps_run`、`steps_skipped`，成功时的 diff 列表；失败时为
  `failed_step {index, name}`、失败步骤捕获的 `stdout`/`stderr`，以及
  `discarded_changes`（被回滚掉的差异）。

参数解析错误以退出码 2 并在 stderr 输出用法文本（与任何 clap 程序一致）；
参数解析之后的一切都遵守 `--json`。

## 配置

### `.deneignore`

沙盒应*共享*而非克隆的路径——写入直接穿透，永不出现在 diff 中。
每行一个模式：裸名称或 `*` glob 在任意深度匹配；含 `/` 的模式为
工作区相对路径；前导 `/` 锚定到根目录。

```
target
build
*.log
```

默认已共享的缓存位置包括：`target/`、`node_modules/`、`.next/`、`.nuxt/`、
`.venv/`、`venv/`、`__pycache__/`、`.pytest_cache/`——Rust 项目还通过
`CARGO_TARGET_DIR` 注入共享 `target`。加 `--no-cache-bypass` 则全部克隆。
旧的 `.snapignore` 仍然会被读取。

### 环境变量

| 变量 | 作用 |
|---|---|
| `DENE_NO_OVERLAY=1` | Linux：跳过 OverlayFS 尝试（改为复制）。`SNAP_NO_OVERLAY` 同样有效。 |
| `DENE_ALLOW_EXTERNAL_SYMLINKS=1` | 在沙盒里原样保留指向工作区外的符号链接（见限制）。 |
| `DENE_QUIET=1` | 抑制 dene 自身的摘要输出（agent 钩子使用，让 agent 只看到命令本身的输出）。 |
| `DENE_NO_HOOK=1` | 单条命令级钩子退出：命令前缀加上它，Claude 钩子便不包装该命令。 |
| `CARGO_TARGET_DIR` | 原样尊重；仅在未设置时才由 dene 填充（旁路时共享 `target/`，不旁路时用沙盒内目录）。 |
| `SHELL` | `ci` 恢复/`--step` 中（`s` 命令）打开的 shell。 |
| `TMPDIR` | 沙盒根目录（`$TMPDIR/dene_workspaces`，模式 0700）。为获得 CoW 速度，请让它与工作区在同一文件系统。 |

## Agent 集成

像 rtk 一样，一条 init 命令把 dene 装进你的编程 agent——幂等且可逆：

```sh
dene init --claude            # 项目级 CLAUDE.md 指令
dene init --claude --global   # ~/.claude/CLAUDE.md（所有项目）
dene init --claude --hook     # + settings.json 中的 PreToolUse Bash 钩子
dene init --opencode          # OpenCode 插件 (.opencode/plugins/dene.ts)
dene init --show              # 查看安装状态
dene init --claude --uninstall
```

其余 agent 为规则文件类目标（同样的标记指令块，什么都不透明改写）：
`--codex`（AGENTS.md）、`--copilot`（.github/muse-instructions.md）、
`--cursor`（.cursor/rules/dene.mdc）。`--global` 支持 Claude 与 Codex。

**Claude Code 钩子**（`dene hook claude`，全局范围以绝对 dene 路径 exec-form
注册，项目范围用裸 `dene`）：*变更类* Bash 命令——构建/测试运行器、
格式化工具、`rm`/`mv`/`cp`、原地编辑、文件重定向——会被改写为在快照中运行
（带 `DENE_QUIET=1`，dene 不产生自身输出）。改写后的命令会弹出确认；
只读命令、`git`（dene 从不 diff `.git`——被包装的 commit 会丢失）、
命令替换与未知动词原样透传，钩子在任何解析问题时都放行（fail-open）。
单条命令可用 `DENE_NO_HOOK=1 <command>` 退出包装。写入 settings 前，
init 会把 `settings.json` 备份为 `settings.json.bak` 并保留全部既有内容；
从不同的 dene 路径重复安装会替换旧注册而不是叠加。

**OpenCode 插件**（`.opencode/plugins/dene.ts`，也可由
`dene init --opencode` 安装）：极薄的 TypeScript 垫片，同时注册
OpenCode 2.x（`setup` + `execute.before`）与 1.x
（`tool.execute.before`，需 OpenCode ≥ 1.18.29）入口。所有决策保留在
二进制中（`dene hook opencode [--agent <name>] <command>`）；插件先按
`PATH`、再 `$DENE_BIN`（绝对路径且文件名须为 dene）、再标准安装目录
解析 dene 二进制，把 dene 所在目录追加到 shell 的 `PATH`，任何失败都
放行原命令。若能读到低于 1.18.29 的 OpenCode 版本，init 将拒绝安装；
若插件文件已被用户修改过，init 也绝不覆盖。

更喜欢插件安装？本仓库本身也是一个 Claude Code 市场：

```
/plugin marketplace add desxz/dene
/plugin install dene@dene
```

该插件的钩子脚本会委托给 `PATH` 上的 `dene` 二进制；未安装 dene 时为空操作。

## 工作原理

```
                ┌─────────────┐
 workspace ────▶│   sandbox   │── run ──▶ diff ──▶ apply / discard
  (real tree)   │  (CoW clone)│
                └─────────────┘
 hammer:  base snapshot ──▶ N parallel clones, one per run
 ci:      checkpoint before each step; rollback = sync from checkpoint
 agent:   hook rewrites mutating commands into the run above
```

1. **快照。** 工作区被克隆到 `$TMPDIR/dene_workspaces`
   （模式 0700）：macOS 上逐文件 APFS `clonefile`；Linux 依次尝试
   `FICLONE` reflink、无 root 的 `fuse-overlayfs` 挂载、普通复制。
   缓存目录（见上）以符号链接指向原件而非克隆；OverlayFS 上则由
   一层符号链接的合成下层来遮蔽，因此数 GB 的 `target/` 从不被遍历。
   沙盒根目录模式为 0700，且始终位于你的项目之外。
2. **运行。** 命令在克隆体中执行，stdio 继承（交互式工具可用）。
   `hammer` 从一个干净基础快照为每个 worker 克隆；`ci` 在步骤之间
   保留检查点快照。
3. **Diff 与应用。** 新增/修改/删除的文件*与*目录都会计算
   （长度 + 模式 + 流式内容哈希；仅当 dene 探测到文件系统时间戳分辨率
   可信时才信任 mtime 相等）。应用时先把每个文件写到目标旁的临时名
   再原子重命名；任何无法写入的文件都会逐个报错并以非零退出——
   部分应用绝不宣称成功。
4. **清理。** 沙盒在 drop 时自删——包括 panic 与 Ctrl+C 时。
   OverlayFS 挂载会先卸载。

## 平台支持

| 平台 | 机制 | 说明 |
|---|---|---|
| macOS (APFS) | 逐文件 `clonefile(2)` | 主要开发平台 |
| Linux — Btrfs / XFS / bcachefs | 逐文件 `FICLONE` reflink | 无需特权 |
| Linux — 其他文件系统 | 装有 `fuse-overlayfs` 时用 OverlayFS，否则复制回退 | `DENE_NO_OVERLAY=1` 强制复制 |
| 其他 | 普通复制 | 正确，只是慢（有一行警告） |
| Windows | — | 不支持 |

Linux 预编译二进制需 glibc ≥ 2.35（Ubuntu 22.04 时代）。

## 限制

- **仅文件系统隔离。** `hammer` worker 共享网络：绑定同一 TCP 端口的
  测试仍可能互相冲突。
- **无网络/设备特殊文件。** FIFO、socket 与设备节点不被克隆或应用；
  硬链接在沙盒中成为独立文件。
- **指向工作区外的符号链接会被中和**：在沙盒中替换为悬空链接（并给出警告），
  这样命令无法经它写到树外；设 `DENE_ALLOW_EXTERNAL_SYMLINKS=1` 可原样保留。
  Linux 上，含此类符号链接的工作区会跳过 OverlayFS、改用复制快照。
- **`dene ci` 把步骤限制在工作区内**：解析到沙盒外的
  `working-directory:` 会被拒绝，沙盒根目录会在步骤之间做完整性检查，
  超过 1 MiB 的工作流文件会被拒绝。步骤继承你完整的 shell 环境——
  不要在导出了密钥的环境里运行不可信的工作流；不可信代码请用净化环境
  （`env -i PATH=$PATH dene ci ...`）。
- **`.git` 永不应用回来。** 它被克隆以便沙盒内 git 命令可用，
  但 diff 刻意排除它。
- **缓存共享是直写穿透。** 默认旁路下，向 `target/`/`node_modules/` 的写入
  会改动真实缓存（这正是目的）——要完全隔离请用 `--no-cache-bypass`。
- **交互式 stdin 是共享的。** 读取 stdin 的命令（如 `cat`）会吃掉本该给
  `[y/N/d]` 提示的输入；脚本里请用 `--apply`/`--discard`。
- **OverlayFS 沙盒会运行一个辅助进程**（`fuse-overlayfs`）直到结束。
  `--keep-sandbox` 会让挂载保持活动；用 `fusermount3 -u <path>` 卸载。
- **用 SIGKILL 杀死 dene**（或断电）可能在 `$TMPDIR/dene_workspaces` 下
  留下在途沙盒——与任何临时目录契约相同；删除它是安全的。

## 常见问题

**dene 能替代 git 吗？**
不能。dene 是转瞬即逝的执行沙盒；git 仍是你的历史。沙盒内 git 可正常工作，
但 `.git` 的变更从不应用回来——在沙盒中 commit 对你的仓库毫无影响。

**需要 Docker 吗？**
不需要。dene 直接调用主机文件系统原语：你的编译器、测试运行器与脚本
原生运行，使用你真实的缓存。

**为什么快照慢还带回退警告？**
你的文件系统（或作为另一卷的 `$TMPDIR`）不支持 CoW 克隆——
`clonefile`/`FICLONE` 会失败，例如跨卷时的 `EXDEV`。
把 `TMPDIR` 指向与工作区同一卷，或使用支持 reflink 的文件系统。

**编程 agent 能用吗？**
可以——这是主要用例：`dene init --claude`（或 `--opencode`）把 dene
接入 Claude Code/OpenCode 并带钩子，`--json` 报告（见
[JSON 输出](#json-输出)）专为程序直接消费而设计。

**沙盒在哪里？**
`$TMPDIR/dene_workspaces/dene-*`（模式 0700），退出时删除。
`--keep-sandbox` 为调试保留并打印其路径。

## 开发

要求：Rust 1.88+（edition 2024）。

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

CI 在 macOS 构建上强制执行 **100% 行覆盖率**（上方覆盖率徽章链接到该 job）：
测试套件必须覆盖主机平台代码的每一行，包括错误路径——新分支需要新测试。
Linux 专属模块在 Ubuntu job 中被编译和行使，但不在 100% 门槛内。
CI 还运行 MSRV（1.88）测试 job 与 `cargo deny check`（许可证/公告）。

项目布局：

```
src/
  agent/        dene init + agent hooks (Claude Code, OpenCode)
  backend/      snapshot engines: APFS clonefile, Linux reflink/overlay, copy
  runner/       run / hammer / ci engines (ci split into parse / condition / engine)
  diff_engine   tree diffing + atomic apply
  cache_bypass  shared-cache (symlink) policy + .deneignore handling
  ui            prompts and summaries
tests/          integration suites for run / hammer / ci / init
plugins/        Claude Code marketplace plugin (hook delegate)
```

自我 dogfood——在 dene 内部运行 dene 自己的 CI 工作流：

```sh
dene ci --discard .github/workflows/ci.yml
```

发布：推送 `v*` 标签即可；release 工作流会为四个目标构建、
计算校验和并发布 GitHub Release（含说明）。

## 参与贡献

欢迎 issue 与 PR。打开 PR 前请确认：

- `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`
  与 `cargo test` 通过；
- 新行为附带测试（测试套件即 JSON 信封与退出码的规格——
  破坏性变更需升级 `schema_version`）；
- README 示例逐字可用。

完整清单见 [CONTRIBUTING.md](CONTRIBUTING.md)。

## 许可证

MIT——见 [LICENSE](LICENSE)。
