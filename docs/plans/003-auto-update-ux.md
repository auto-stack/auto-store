# PLAN-003：自动检查更新与一键更新体验

- **状态**：已完成（含 Stage 1 更新/回滚、Stage 2/3 增量省流反馈、保数据卸载、启动自动加载、品牌 SVG 图标、分类筛选、更新日志与运行中自更新演练）
- **日期**：2026-12-26
- **路线对齐**：[auto-store-roadmap.md](../roadmaps/auto-store-roadmap.md)
- **关联计划**：
  - [AutoMan 011：版本化原子更新、回滚与文件级增量更新](../../../auto-man/docs/plans/011-versioned-update-and-incremental.md)
  - [AutoPacs 008：增量 Filemap 与自动更新管线](../../../auto-pacs/docs/plans/008-incremental-filemap-and-update-pipeline.md)

## 1. 目标

在 AutoStore 中提供接近手机应用商店的一键更新体验，同时严格遵守 `auto.install/1` 安全边界（不绕过提权/过期/目录漂移保护，不影响运行中的旧版本应用）：

1. 启动与点击「检查更新」（原「刷新」）时自动比对已安装版本与远端签名索引版本。
2. 清晰提示可更新应用数量与版本跃迁（`vX.Y.Z → vA.B.C`）。
3. 支持单应用一键「更新」、一键「全部更新」，以及更新过程中实时轮询进度。
4. 更新完成后提示「新版本已就绪 · 重启打开新版」，并在存在 `previous_version` 时支持一键「回滚」。

## 2. 桥接层协议与状态机（`auto-store-bridge`）

- `CatalogEntryView` 新增：`can_update: bool`、`previous_version: String`。
- `InventoryEntryView` 新增：`previous_version: String`。
- `StoreView` 新增：`updates_count`、`updates_count_label`、`filter_updates_label`、`featured_can_update`、`featured_installed_version`、`featured_previous_version`、`selected_can_update`、`selected_installed_version`、`selected_previous_version`、`plan_op`、`plan_current_version`。
- `install_state` 新增状态：`update_available`、`updating`。
- `plan_target_allowed()` 扩展支持 `plan.op == "install" || plan.op == "update"`（仍限定 `provider == "auto-pacs" && scope == "user"`）。
- 新增本地回环路由：
  - `POST /api/store/quick-update`
  - `POST /api/store/update-all`
  - `POST /api/store/rollback`
  - `POST /api/store/plan` 支持可选 `op`（默认 `"install"`）

## 3. 前端界面变更（`src/front/app.at`）

- **侧边栏**：刷新按钮文案更新为「检查更新」；存在可更新应用时在已安装或底部状态区显示可点击更新提示。
- **发现页**：
  - 新增「可更新 (N)」筛选胶囊。
  - 当 `updates_count > 0` 时展示更新横幅与「全部更新」主按钮。
  - Spotlight、双列卡片与详情页在 `update_available` 时展示版本跃迁、「更新」主按钮与「打开」按钮；`updating` 时展示「更新中…」与「查看任务」。
- **详情页与已安装页**：
  - `updates_count > 0` 时已安装页顶部展示「全部更新」。
  - 存在 `previous_version` 时展示「新版本已就绪 · 重启打开新版」/「可回滚 vX.Y.Z」及「回滚」按钮。
- **计划审核页**：当 `plan_op == "update"` 时展示「确认更新计划」与 `current_version → target_version`。
- **AutoUI 约束**：不使用 `enum`、参数化子 widget 或 `view` 内函数调用；图标名全部为字面量。

## 4. Stage 2 / Stage 3 兼容说明

`auto-man` 在 Stage 2（HTTP `Range` 文件级增量）与 Stage 3（`zstd --patch-from` 字节级差分）中保持相同 `auto.install/1` 接口，AutoStore 无需破坏性协议变更即可自动获得增量加速。

## 5. 验收门禁

- Bridge 单元测试覆盖：`can_update` 与 `updates_count`、`filter("updates")`、`quick_update`、`update_all`、`rollback_app`。
- `cargo check --target x86_64-pc-windows-gnu` 通过。
- `python3 scripts/audit_autoui.py` 通过。
- `tests/first_install.py --mode fixture` 与 `--mode integration`（含真实 `v1.0.0 -> v1.1.0` 更新与回滚联验）通过。
