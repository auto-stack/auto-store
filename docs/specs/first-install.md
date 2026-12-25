# Auto Store 首装客户端规范（PLAN-001 / SD-01、SD-02）

- **状态**：candidate（2026-12-25；Linux/ARM64 服务与夹具范围已实测，Windows x64 真实 AutoPacs 安装与在线目录联验待补证）
- **上游协议**：AutoMan `auto.install/1`（`schema_version: 1`），见 [AutoMan install-ui 契约](../../../auto-man/docs/specs/software/install-ui.md)
- **实现**：`pac.at`、`src/back/api.at`、`src/front/app.at`、`bridge/`（零外部依赖 Rust `auto-store-bridge`）

## 1. SD-01 · 可信连接、按条目判定与确认边界

1. **启动与进程隔离**：`auto run -r av` 在当前受检 AV 车道不支持从 `.at` 前端或 `api: "rust"` 后端向 `GET` 请求添加自定义 `Authorization: Bearer` 头。Auto Store 采用原生 `AUTO_UI_BACK_TOPOLOGY=service` 拓扑连接本仓零外部依赖的回环桥 `auto-store-bridge`。可信启动方仅向桥进程注入 `AUTO_STORE_SERVICE_URL`（必须为 `http://127.0.0.1:<1..65535>`，禁止缺省回退至与 AutoCharts 冲突的 `17851`）与 `AUTO_STORE_SESSION_CRED`；UI 进程不持有会话凭据。裸启动（无 `service` 拓扑）时，`src/back/api.at` 失败关闭并返回 `missing_config`。
2. **鉴权与编码**：桥进程先以无凭据 `GET /api/health` 核对 `interface == "auto.install/1"`、`schema_version == 1`、`status == "ok"`。受保护 `GET` 统一使用 `Authorization: Bearer <cred>` 请求头与 `interface_version=auto.install%2F1`，查询词按 UTF-8 百分号编码（`+` → `%2B`，空格 → `%20`），绝不将凭据写入 URL、日志或 UI 响应 JSON。`POST` 请求在 JSON 正文中携带 `interface_version` 与 `cred`。
3. **服务状态与零写保护**：桥将连接状态分为 `ready`、`missing_config`、`invalid_url`、`missing_cred`、`invalid_cred`、`service_unreachable`、`protocol_mismatch`。非 `ready` 或只读拒绝（`403`）路径禁止产生安装写入。
4. **检索与迟到响应隔离**：目录请求使用单调递增 `rev`。响应返回时若 `rev < latest_query_rev`，标记 `stale: true`，不覆盖当前目录条目或 `catalog_revision`。空结果与目录错误分开展示；目录失败不影响查看本机任务与已安装清单。
5. **按条目判定**：每项条目以自身的 `mapping.provider`、`mapping.package_id`、`mapping.scope`、`mapping.version`、`availability`、`installed.ownership`、`actions` 和 `reason` 判定，不盲信顶层 `provider`。首期仅对 `mapping.provider == "auto-pacs"`、`mapping.scope == "user"` 且 `actions` 含 `"install"` 的条目开放“预览安装”；系统预装项、外部管理项、平台不支持项与其他来源项均只读并显示原因。进入详情或返回列表不发送写请求。
6. **预览与确认门禁**：`POST /api/plan` 固定传 `op="install"`、`scope="user"`。确认页展示目标产品、版本、来源、安装路径、下载大小（缺失/空时明确显示“未知”）与权限要求。切换选中目标或目录修订变更立即作废旧确认；`requires_elevation == true` 或 `now_ms >= expires_at_ms` 时禁止确认提交（零 `/api/submit` 调用），须重新预览。

## 2. SD-02 · 幂等提交、重开回读与失败恢复

1. **幂等提交与回执丢失**：确认时桥为当前 `plan_id` 生成并复用稳定幂等键 `store-confirm-<plan_id>`。双击确认或并发提交复用同一键；若传输中断（`receipt_lost`），保留当前 `active_plan` 与幂等键以便安全核对任务或重发同一确认，避免重复创建任务。`created` 与 `existing` 回执均按 `task_id` 回读。
2. **关窗重开与盘点对账**：关闭窗口不终止 AutoMan 宿主任务。重开或刷新时同时调用 `GET /api/tasks` 与 `GET /api/inventory` 并逐项对账：仅当 `state == "succeeded"` 且盘点存在同 `provider`、`package_id`、`scope`、`version` 与（双方均有时的）`install_path` 的条目时显示“安装完成”（`verified: true`）；否则一律显示“待核实”（`verified: false`），绝不冒充成功。
3. **失败、中断与重试**：`failed` 与 `interrupted` 保留 `failure.code` 与 `failure.message`。仅对 `retryable == true` 的任务展示“重新预览重试”；该操作仅调用 `POST /api/retry` 返回新 `Plan` 并打开确认页，绝不自动提交，须用户再次确认后才会发起新安装。
4. **首期非目标**：界面不暴露未接通的“更新”“卸载”“取消”或虚假下载百分比。
5. **商店式一键安装与平台自动匹配**：桥向 `StoreView` 返回当前宿主 `host_platform`（`windows/x86_64`、`linux/aarch64` 等），并基于 `inventory` 与最新任务为每张发现页卡片计算 `install_state`（`installed` / `installing` / `verifying` / `failed` / `available` / `unavailable`）及 `active_task_id`。发现页 `POST /api/store/quick-install` 自动调用 `POST /api/plan` 由 AutoMan 选择匹配当前系统的安装包，仅在全部安全门禁（目标白名单、无提权、未过期、非只读、未安装）通过时以幂等键自动提交；任一门禁未通过时保持零 `/api/submit` 调用并保留 `active_plan` 交用户核对。原“详情 → 预览安装 → 确认安装”手动流程保持不变。
6. **受管应用启动**：对于盘点中 `provider == "auto-pacs"` 且 `ownership == "managed"` 的已安装条目，界面展示「打开」按钮，经 `POST /api/store/launch` 调用宿主 `POST /api/launch`（校验 `launch` 策略权限与安装回执 `.auto-install.json` 入口路径防逃逸）启动已安装程序。

## 3. 验证入口与平台边界

- 预构建（测试本身绝不触发编译）：`cargo build --offline --manifest-path bridge/Cargo.toml`
- 桥单元测试：`cargo test --offline --manifest-path bridge/Cargo.toml`
- 夹具验证：`python3 tests/first_install.py --mode fixture`（Windows：`pwsh -NoProfile -File tests/first-install.ps1 -Mode Fixture`）
- 联调验证：`python3 tests/first_install.py --mode integration`（Windows：`pwsh -NoProfile -File tests/first-install.ps1 -Mode Integration`）
- 平台边界：Linux `x86_64`/`aarch64` 现已在 `auto-man` 注册 `PacsProvider` 并支持受管安装与启动；正式 `https://pacs.auto-lang.cn/v1/stable/index.json` 当前仅发布 `windows/x86_64` 制品，因此在线目录可在 Linux 只读展示并提示“仅其他平台”，实际 `auto-pacs` 在线下载安装待对应平台制品发布或在 Windows x64 上执行。
