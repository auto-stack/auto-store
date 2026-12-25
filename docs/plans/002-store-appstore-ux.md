---
plan_id: PLAN-002
status: executing
feature_name: Auto Store 商店化浏览、自动轮询与富信息架构（Slice A）
author: [Antigravity]
created_at: 2026-12-25
updated_at: 2026-12-25
plan_revision: 1
depends_on: [PLAN-001]
current_step: 4
total_steps: 5
supersedes_spec_components: []
new_spec_components: []
touched_goals: []
---

# PLAN-002 · Auto Store 商店化浏览、自动轮询与富信息架构（Slice A）

## 0. 变更摘要

在不修改任何兄弟仓库且不破坏 PLAN-001 安全门禁与测试契约的前提下，将 Auto Store 客户端升级为现代桌面应用商店体验（发现页 2.0 网格布局、精选 Spotlight、分类计数筛选、侧边栏计数与活跃任务条、进行中任务自动轮询、富信息详情页 2.0）。

## 1. 目标

用户打开 Auto Store 后可以像使用主流应用商店一样：一眼看到当前系统适配状态与官方精选应用，按状态快速筛选并一键清空搜索，在 2 列网格卡片上直接点击「安装」并在不手动刷新的情况下看到状态自动推进到「已安装」，同时在详情页先看关键指标再按需展开技术安全细节。

## 2. 架构方案

- 仅修改 `auto-store` 本仓：`bridge/src/client.rs`、`bridge/src/main.rs`、`src/back/api.at`、`src/front/app.at` 及配套设计/路线图/计划文档。
- 保留 `StoreView.entries` 全量目录字段以 100% 兼容既有 `tests/first_install.py`；新增 `visible_entries`（按 `active_filter` 过滤）、计数/徽章预格式化字符串、Featured Spotlight 字段、`selected_summary` / `selected_install_state` / `selected_active_task_id` 与两条桥接口：
  - `POST /api/store/filter`（切换 `all | installable | installed | other` 筛选）
  - `GET /api/store/poll`（仅在 `session_ready && active_tasks_count > 0` 时轻量刷新 `inventory` 与 `tasks`，空闲零请求）
- 视觉基线：[06-discover-storefront-light.jpg](../designs/mockups/06-discover-storefront-light.jpg) 与 [07-detail-rich-light.jpg](../designs/mockups/07-detail-rich-light.jpg)。

## 3. 非目标与安全边界

- 绝不暴露未接通的「打开」「更新」「卸载」「取消」或虚假下载百分比（归属上游 Slice B/C）。
- 绝不在 URL、UI 状态或日志中出现会话凭据，绝不回退默认端口 `17851`。
- `POST /api/store/quick-install` 继续执行全部 PLAN-001 门禁（`auto-pacs` 用户级、无提权、未过期、非只读、未安装）；任一门禁未通过时零 `/api/submit` 调用并保留 `active_plan` 交用户审核。

## 4. 验收用例

| 用例 | 输入与操作 | 必须观察到的结果 |
|---|---|---|
| V-A1 | 加载含 `auto-pacs` 可装/已装与 `winget` 只读条目的目录，切换 `installable` / `installed` / `other` / `all` | 计数标签准确、`visible_entries` 严格匹配当前筛选、Spotlight 优先选 `auto-pacs` 条目；`entries` 全量保持不变 |
| V-A2 | 任务从 `queued`/`running` 经 `/api/store/poll` 推进到 `succeeded` 且盘点一致 | `active_tasks_count` 归零、`active_task_summary` 清空、对应条目 `install_state` 自动变为 `installed`；空闲时 `.Tick` 不发上游请求 |
| V-A3 | 进入详情页切换「收起 / 展开」技术详情，从首页/详情触发 `QuickInstall` | 详情展示摘要、4 格指标条、官方签名徽章与可折叠技术表；安全路径完成自动安装并更新卡片状态 |
| V-A4 | 全量重放 PLAN-001 `cargo test`、`audit_autoui.py`、`first_install.py`（fixture + integration） | 全部通过且单用例耗时 `<= 10.000s`，`dead_recipes == 0`、`within-file repeated == 0` |

## 5. 执行步骤

- [x] T-01 沉淀 Nano Banana 3 v2 设计稿（`06`/`07`）、更新产品设计与路线图并创建 `PLAN-002`。
- [x] T-02 扩展 `bridge/src/client.rs` 与 `bridge/src/main.rs`（筛选、计数、Spotlight、`poll_status`、`selected_*`）及 3 项新增单测。
- [x] T-03 对齐 `src/back/api.at` 契约并重构 `src/front/app.at`（发现页 2.0 网格、侧边栏计数/活跃条、自动轮询、详情页 2.0）。
- [x] T-04 运行离线构建、单测、Windows x64 `cargo check`、`audit_autoui.py`、`first_install.py` 与 Slice A 真窗烟测，记录实测耗时。
- [ ] T-05 推送至 `origin/main` 后，待 Windows x64 环境与 PLAN-001 `W-01`..`W-03` 一并完成最终视觉与真装复核。

## 6. 复审与验证记录

- 2026-12-25 · T-01 已完成设计文档、v2 设计稿与 `PLAN-002` 建档（`f4f9d50`）。
- 2026-12-25 · T-02..T-04 Spark Linux/ARM64 验证全部通过（零警告、零凭据泄露、全部执行用例 `<= 10.000s`）：
  - `cargo build --offline`：`0.41s`（0 警告）
  - `cargo test --offline`：**16/16 PASS**（compile `0.52s` / test `0.12s`，含筛选/计数/Spotlight、`poll_status` 状态推进、`selected_*` 同步 3 项新增单测）
  - `cargo check --offline --target x86_64-pc-windows-gnu`：`0.21s`（0 警告）
  - `audit_autoui.py`：**PASS**（`dep themes 1/1`、`40 (0 param, 0 dead)`、`zombie_dark_ifs 0`、`*_class 0`、`within-file repeated: 0`）
  - `first_install.py --mode fixture`：**PASS 6/6**（`V-01` `0.512s`、`V-02` `0.757s`、`V-03` `0.512s`、`V-05` `0.505s`、`V-06-control` `0.504s`、`V-01-window-smoke` `6.129s`）
  - `first_install.py --mode integration --allow-linux-v06-defer`：**`V-01-integration` PASS**（`2.803s`，真实宿主端口 `48133`，0 次命中 `17851`，0 凭据泄露；`V-04/V-05/V-06` 在 Linux aarch64 为 `NOT_RUN`）
  - Slice A 真窗交互烟测：**PASS**（`SA_1` `4.519s`：`ReloadAll=Ok`、`SetFilter=Ok`、`ResetFilters=Ok`、`QuickInstall=Ok`；`SA_2` `4.714s`：`OpenDetail=Ok`、`ToggleTechDetails=Ok`、`TabTasks=Ok`、`TabInstalled=Ok`；`SA_DARK` `2.706s`：`TabInstalled=Ok`、`ToggleDark=Ok`；全部 `errors=[]`）
