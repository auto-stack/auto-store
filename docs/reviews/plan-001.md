# PLAN-001 独立复审记录（`review_scope: internal`）

- **计划**：`PLAN-001` r1（[001-store-first-install.md](../plans/001-store-first-install.md)）
- **复审范围**：`review_scope: internal`（Spark Linux/ARM64 客户端、回环桥、夹具与真实宿主 V-01 范围；Windows x64 `V-04`/`V-05`/`V-06` 与 `pwsh` 入口待 Windows x64 验收主机补齐后执行 `review_scope: final`）
- **结论**：`pass`（两轮独立上下文复审；首轮 `e88e272` 为 `needs_fix`，修复提交 `5c7e5ac` 聚焦复审 **9/9 发现全部关闭，无剩余阻塞或 major 发现**）
- **复审者与限制**：独立只读复审子代理（`716d3c96-dc29-4e8c-bd44-0552cbcc56c3`，全程未修改、创建、删除或提交文件）。本机为 Linux aarch64，无法运行 `pwsh`、Windows `PacsProvider` 与 `windows/x86_64` 官方正式索引联验。
- **工作树 / 分支 / 基线**：`/home/zpm/autostack/.wt/store-001/auto-store`，`codex/plan-001-store-first-install`，基线 `10512af2738278209a6fe66b007d168f3f108ec8`
- **已审实现提交（`reviewed_commit`）**：`5c7e5ac1c7e174c1569436a96c221215706b3e6a`（前序提交 `ac61fba`、`e411fcb`、`e88e272`；本复审文件单独以文档提交记录）
- **依赖与二进制身份**：
  - `auto-man@c766b08`：`auto-install-ui-host` `50c4bcbfff4860879641b493ac852a052d693f0cc847ee2359b8ae002afab397`、`auto` `94d0bbc0da8cd28759a4faa857d98d8f1b2e90b367cee6591513e289c766e39c`
  - `auto-ui@5245b313`：`auto-ui-tool` `efa63d6dc3f0ea121613336e4652c25be041951d138d2538496582d8609d958c`
  - `auto-lang@5fa114620c`、`auto-web@f5ea253`、`auto-pacs@1a84901`
  - `auto-store-bridge`（dev，无外部依赖）：`a5c3a765aee0d5b402a3aea473d26ec938e072ba607f32b3d766959ba9a0dbed`

## 1. 验收与证据映射（`5c7e5ac` 独立重放）

全部执行用例使用预构建 `debug` 二进制、零测试内编译、且单用例耗时均 `<= 10.000s`：

| 范围 / 用例 | 关联 | 实测耗时 | 结果与断言 |
|---|---|---|---|
| `cargo test --offline --manifest-path bridge/Cargo.toml` | AC-01..04 | compile 0.00s / test 0.12s | **PASS 10/10**（零警告；含非 `auto-pacs`/系统/卸载计划拒绝、目录修订漂移、并发取消/切换丢弃在途计划、CRLF 凭据拒绝） |
| `V-01-fixture` | AC-01 | `0.511s` | **PASS**（缺失/协议不匹配/只读 `403`/正常会话、哨兵 `17851` 零连接、零凭据泄露） |
| `V-02-fixture` | AC-02 | `0.757s` | **PASS**（迟到响应被 `query_rev` 丢弃、按条目 `mapping.provider`/只读判定、详情零写入） |
| `V-03-fixture` | AC-02 | `0.512s` | **PASS**（未知大小标“未知”、切换/提权/过期零提交、合法确认仅提交一次） |
| `V-05-fixture` | AC-04 | `0.506s` | **PASS**（失败原因可见、盘点不符显示“待核实”、重试仅返回预览零提交） |
| `V-06-fixture-control` | AC-02 | `0.504s` | **PASS**（双应用 schema 对照：`auto-scape` 0.1.0、`auto-edit` 0.5.1；`auto-store` 缺席） |
| `V-01-window-smoke` | AC-01 | `2.230s` | **PASS**（真实 AV 窗口 `stage: completed`，`ReloadAll=Ok`，零凭据泄露） |
| `V-01-integration` | AC-01 | `1.957s` | **PASS**（真实 `auto-install-ui-host` 端口 `60221`、Bearer UTF-8/`C++` GET、只读 `403`、CLI `catalog`/`tasks`、真实 AV 窗口 `ReloadAll=Ok`、哨兵 `17851` 零连接、零凭据泄露） |
| `V-04-integration` | AC-03 | `0.000s` | **NOT_RUN**（Linux aarch64：`auto-man` 仅在 Windows 注册 `PacsProvider`） |
| `V-05-integration` | AC-04 | `0.000s` | **NOT_RUN**（同上） |
| `V-06-integration` | AC-02 | `0.000s` | **NOT_RUN**（正式 AutoPacs 索引当前仅发布 `windows/x86_64`） |
| `audit_autoui.py` | 风格/主题 | `<1s` | **PASS**（`dep themes 1/1`、`dead_recipes 0`、`zombie_dark_ifs 0`、`*_class 0`） |

## 2. 首轮发现关闭表（`e88e272` → `5c7e5ac`）

| 编号 | 级别 | 发现与违背不变量 | 修复与复核结果 |
|---|---|---|---|
| 1 | major | 返回计划未复核 `op=="install" && provider=="auto-pacs" && scope=="user"`（SD-01 §1.5） | 新增 `plan_target_allowed` 并在 `request_plan`/`retry_preview`/`submit_plan`/`build_view_locked` 强制校验；单测通过，**已关闭** |
| 2 | major | 并发 `request_plan` 可能复活已取消/切换/旧修订计划（SD-01 §1.6） | 新增单调 `plan_epoch` 并在取消/切换/目录变更/新预览时递增；`request_plan`/`submit_plan` 复核 `catalog_revision`；并发单测通过，**已关闭** |
| 3 | major | `V-06-integration` 缺 `source`/`size`/`catalog_revision` 断言与 `StoreView` 字段 | 在 `client.rs` 与 `src/back/api.at`（41/41 字段对齐）补齐 `plan_source`/`plan_catalog_revision`/`plan_download_bytes`，`v06_windows` 全部断言，**已关闭** |
| 4 | minor | 迟到 `query_catalog` 无条件覆盖 `st.query` 且错误分支误用 `applied_query_rev` | 改为按 `latest_query_rev` 门控，**已关闭** |
| 5 | minor | 缺 `catalog_revision` 漂移失效测试 | 新增两项单测并全部通过，**已关闭** |
| 6 | minor | `ConfirmInstall` 漏同步错误字段、`RetryTask` 失败也切 tab | 已补齐错误同步并仅在 `v.has_plan` 时切至 `discover`，**已关闭** |
| 7 | minor | `retry_preview` 状态消息未提示提权/过期 | 复用 `plan_status_message(&plan, true)`，**已关闭** |
| 8 | minor | `v01_integration`/`v04_integration` 未断言 AV `package_events` | 已补齐 `ReloadAll=="Ok"` 与 `TabTasks=="Ok"` 断言，**已关闭** |
| 9 | minor | 凭据未拒 `\r`/`\n` | `check_session` 拒绝换行并返回 `invalid_cred`；单测通过，**已关闭** |

## 3. 非阻塞残余观察（供 Windows x64 复审顺手打磨）

- `session_badge` 对 `invalid_cred` 显示“等待连接”（`session_error_message` 仍显示完整非法换行说明）。
- `retry_preview` 在预览返回阶段依赖 `submit_plan` 拦截 `catalog_revision` 漂移（仍保证零写入）。
- `v04_integration` 重复提交目前直打宿主 `/api/submit` 而非桥 `/api/store/submit`。

## 4. 规范增量与待办门禁

- **SD-01 / SD-02（`docs/specs/first-install.md`）**：已核对与 `5c7e5ac` 实现一致；`README.md`、`docs/designs/auto-store.md`、`docs/roadmaps/auto-store-roadmap.md` 均准确声明首期边界且未夸大 Release/自动更新/Windows x64 验收状态。
- **待 Windows x64 关闭门禁**：
  - `W-01`：`pwsh -NoProfile -File tests/first-install.ps1 -Mode Fixture`
  - `W-02`：`pwsh -NoProfile -File tests/first-install.ps1 -Mode Integration`（`V-04-integration`、`V-05-integration` 真实 `PacsProvider` 签名 ZIP + CLI 对账）
  - `W-03`：Windows x64 在线 `V-06-integration`（正式 `https://pacs.auto-lang.cn/v1/stable/index.json` `auto-scape` 预览与 CLI 一致）及 `review_scope: final` 复审归档。
