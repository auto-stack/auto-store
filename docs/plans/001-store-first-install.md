---
plan_id: PLAN-001
status: executing
feature_name: Auto Store 独立窗口与首次图形安装
author: [Codex]
created_at: 2026-12-24
updated_at: 2026-12-25
plan_revision: 1
depends_on: []
current_step: 4
total_steps: 8
supersedes_spec_components: []
new_spec_components: [docs/specs/first-install.md]
touched_goals: []
---

# PLAN-001 · Auto Store 独立窗口与首次图形安装

## 0. 变更摘要

以独立本地仓库为起点，在 Windows x64 上交付第一个能通过 AutoMan 安装软件的 AutoUI 窗口。允许先做客户端，在真实联验前接收 [AutoMan PLAN-010](../../../auto-man/docs/plans/010-store-install-service.md) 的服务版本。

## 1. 目标

普通用户通过窗口搜索、预览、确认并安装一个应用，关闭重开后可检查结果。用 CLI 按任务 ID 和安装清单复核同一版本。用户未确认、计划过期或权限不足时不应产生新的安装。

## 2. 架构方案

本仓新增 `pac.at`、`src/front/app.at`、服务客户端、状态管理和隔离联验工具。可信启动器先启动 AutoMan 的 `auto-install-ui-host`，再把会话地址与身份提供给 Store。服务管理受信任索引、安装根、任务和授权，窗口可以随时重建。用户文档和应用状态留在受管程序目录之外。

## 3. 技术栈

AutoLang / AutoUI 的 Windows 原生入口 `auto run -r av`，版本匹配的 AutoMan、AutoUI 工具链，回环 HTTP 与 JSON `auto.install/1`。拟用 PowerShell 编排隔离 profile 和 CLI 核对。发行包、自举、更新、打开已安装程序、跨平台及 FeaturePack 迁移留在后续阶段。

## 4. 需求分析与背景调查

- 依据 2026-12-24 [设计 §1–3](../designs/auto-store.md#architecture)和[第一阶段路线](../roadmaps/auto-store-roadmap.md#phase-1)。本次授权为本地建仓、产品登记和立项。计划实施只改本仓，未授权外发或写入真实用户安装环境。
- 本仓尚无应用代码。[AutoMan 旧视图](../../../auto-man/apps/install-ui/src/front/app.at#L90)仅改变文字，[旧宿主](../../../auto-man/crates/auto-man-install-ui/src/http_host.rs#L89)有目录、计划和任务接口。参考现有 [Rust 类型](../../../auto-man/crates/auto-man-install/src/contract.rs#L408)与 [UI 契约](../../../auto-man/docs/specs/software/install-ui.md)。兼容路径由 AutoMan 保留。
- [调研记录](../../../auto-man/docs/reports/2026-12-24-auto-pacs-multi-app.md)中真实目录访问曾触发宿主线程异常。服务修复和 GET 授权头归 Man-010。旧端口与 [AutoCharts](../../../auto-os/apps.manifest#L358) 冲突。T-01 和 Man-010 共同确定接入方式，避免双方等待完整产品。AutoPacs 006 和 Store 的远端均不阻塞本计划。

## 5. 详细设计

**连接与授权。** 接收可信启动方提供的回环地址和最小权限会话身份。先用 `GET /api/health` 核对 `interface`、`schema_version`。新 GET 以 `Authorization: Bearer <会话凭据>` 授权头携带凭据，使用 `interface_version=auto.install/1`，对查询词做 URL 编码。POST 发送带 `interface_version`、`cred` 的 JSON。禁止记录凭据、尝试未知默认端口或从页面链接接收服务地址。错误根据 HTTP 状态和 `code/message` 处理。

**检索与确认。** `GET /api/catalog?q=…` 按查询序号丢弃旧结果，分开显示空结果和失败。按条目 `mapping.provider`、包 ID、范围、版本和 `actions` 判定。首期只写入 `auto-pacs` 用户应用。`POST /api/plan` 传 `id`、`op=install`、`scope=user`。核对返回的目标、计划有效期、路径、大小和提权字段，未知大小显示未知。切换目标、过期或目录变更使旧确认失效。禁止接收意外提权。

**任务。** 确认后 `POST /api/submit` 传 `plan_id` 和稳定的 `idempotency_key`。重复点击和响应丢失不得创建第二次操作。`created` 和 `existing` 都按 `task_id` 查询 `GET /api/tasks/<task_id>`。重开通过 `GET /api/tasks` 和 `GET /api/inventory` 对账。仅在 `succeeded` 与安装条目一致时显示完成，读回不一致时显示待核实。`failed/interrupted` 保留原因。可重试任务调用 `POST /api/retry` 获取新计划，仍须用户再次确认。

### 规范增量

| ID | 目标 | 现行与新增行为 | 验收 |
|---|---|---|---|
| SD-01 | 新增 `docs/specs/first-install.md` | 从无独立客户端到具备可信连接、按条目判定和显式预览确认的桌面入口。 | AC-01、AC-02 |
| SD-02 | 同一文件的任务与恢复章节 | 定义重复提交、窗口重开、回读失败、终态和重试规则。服务协议继续以 AutoMan 为准。 | AC-03、AC-04 |

合入后更新本仓设计的已交付边界、路线和 README 的启动说明，保留未实现发行及更新的状态说明。

## 6. 测试设计

以下 V 项均未执行。work 负责记录程序和工具提交、隔离目录、可复跑命令、脱敏请求、界面结果与 CLI JSON。review 用相同提交独立重放关键正反例，merge 核对交付记录。

在仓根启动 `auto run -r av`。拟新增 `pwsh -NoProfile -File tests/first-install.ps1 -Mode Fixture` 和 `-Mode Integration`。前者使用可控响应，后者用 T-01 确认的真实宿主、非默认端口和独立 `AUTO_INSTALL_STATE_DIR`、`LOCALAPPDATA`、策略及测试用索引。真实在线目录在独立正式公钥 profile 做只读核对。不会向正式索引写入测试制品。

| 用例 | 输入与操作 | 必须观察到的结果 |
|---|---|---|
| V-01 | 启动窗口，分别提供正常、缺失、协议不匹配和只读会话，让默认端口由测试程序占用 | 仅访问注入地址，界面可用或给出明确诊断。失败路径零写请求，日志与 URL 无凭据。 |
| V-02 | 快速切换中文查询，让首个响应最后到达。返回顶层 WinGet、条目 Pacs 及外部只读项。用键盘和鼠标选中应用 | 最后查询生效，来源与动作正确，进入详情或返回均不提交。 |
| V-03 | 预览合法计划、过期计划、切换目标、返回提权要求、只读拒绝 | 仅合法且经确认的计划到达提交。验证服务收到的目标和计划 ID，失效后只能重新预览。 |
| V-04 | 真实宿主与两个本地签名 ZIP。双击确认，模拟回执丢失并关闭重开。由 CLI 执行 `auto install task <task_id>` 与 `auto install inventory` | 同一确认只有一个任务与一份安装，界面重开和 CLI 读回 ID、来源、路径和版本一致。停网时仍能查看本机任务。 |
| V-05 | 使第二个 ZIP 损坏，再验证可重试失败、任务中断及成功与盘点不符的响应 | 首个安装保持完好。失败原因可见，重试仅产生预览，未确认无新增任务。盘点不符不显示成功。 |
| V-06 | 真实宿主连接正式索引，核对 AutoScape 详情和安装预览。以同一版本 CLI 执行 `auto install plan --op install --id auto-scape` | 版本、来源、大小、安装根和签名目录修订一致。与 V-04 的本地安装证据分别记录。 |

## 7. 验收标准

- **AC-01** 独立应用与授权边界通过 V-01，服务异常不影响用户退出。
- **AC-02** V-02、V-03、V-06 通过。查询、预览与用户确认有真实请求及对应界面证据。
- **AC-03** V-04 通过，窗口、任务库与 CLI 在重开后读到同一结果。
- **AC-04** V-05 通过，失败、重试及不确定状态不会被显示为成功。

## 8. 执行步骤

本仓主检出记录计划进度。实施拟用 `D:/autostack/.wt/store-001/auto-store`、分支 `codex/plan-001-store-first-install`，工作、复审、合入顺序使用同一专树，依赖使用固定版本，不建立文件系统链接。实际路径、提交和证据目录在 T-01 登记。若启用任务跟踪器，按 T 编号登记阶段、依赖和 V/AC。

- [x] T-01 `owner_stage: work` 无前置。固定初始提交与工具链，在新 `tests/` 验证可信启动、非默认端口、授权头与中文请求。和 Man-010 交换最小请求样例，记录可实现路径。V-01，AC-01。
- [x] T-02 `owner_stage: work` 依赖 T-01。新增 `pac.at`、`src/front/app.at` 和连接模块，独立启动并覆盖异常服务。V-01，AC-01。
- [x] T-03 `owner_stage: work` 依赖 T-02。实现搜索、详情、计划确认和迟到响应隔离。V-02、V-03，AC-02。
- [x] T-04 `owner_stage: work` 依赖 T-03。实现幂等提交、任务、已安装、重开与重试确认。V-04、V-05，AC-03、AC-04。
- [ ] T-05 `owner_stage: work` 依赖 T-04 及 Man-010 已验证宿主。完成 `tests/first-install.ps1` 两种模式并重放 V-01–V-06，记录窗口及 CLI 对账，AC-01–AC-04。
- [ ] T-06 `owner_stage: work` 依赖 T-05。整理 SD-01、SD-02 草案、启动说明与验收证据，绑定候选提交，交独立复审。
- [ ] T-07 `owner_stage: review` 依赖 T-06。同一专树独立核查 V-01–V-06、AC-01–AC-04 与候选版本，问题退回对应任务修复。
- [ ] T-08 `owner_stage: merge` 依赖 T-07 通过。合入已审版本、核对规范、路线、归档链接和实际计数，按工作树保护要求完成清理。

## 9. 复审记录

2026-12-24 · stage: new · PLAN-001 r1 · outcome: pass · next: work T-01。语义基线为本仓首个本地提交内的设计 §1–3、第一阶段路线及 AutoMan `ab21959`。启动前记录实际 HEAD。实现与独立复审尚未开展。

### 2026-12-25 · stage: work · PLAN-001 r1 · outcome: Linux/ARM64 实现与夹具验证完成，Windows x64 V-04/V-05/V-06 待补证 · next: review (T-07 internal/code)

- **工作树与身份**：`/home/zpm/autostack/.wt/store-001/auto-store`，分支 `codex/plan-001-store-first-install`，基线 `10512af2738278209a6fe66b007d168f3f108ec8`，初版候选 `ac61fba`、`e411fcb`、`e88e272`，复审修复 `5c7e5ac1c7e174c156943b32cdc15960c2d7225b2e3edf81528d6cbfcf0cf81`。依赖：`auto-man@c766b08`、`auto-ui@5245b313`、`auto-lang@5fa114620c`、`auto-web@f5ea253`、`auto-pacs@1a84901`。二进制 SHA-256：`auto-store-bridge` `a5c3a765aee0d5b402a3aea473d26ec938e072ba607f32b3d766959ba9a0dbed`（初版 `ced0f3c9…`）、`auto-install-ui-host` `50c4bcbfff4860879641b493ac852a052d693f0cc847ee2359b8ae002afab397`、`auto` `94d0bbc0da8cd28759a4faa857d98d8f1b2e90b367cee6591513e289c766e39c`、`auto-ui-tool` `efa63d6dc3f0ea121613336e4652c25be041951d138d2538496582d8609d958c`。
- **T-01 结论**：`auto run -r av` 在 `api: "rust"` 下拒绝 `http.request`（`STDASSEMBLY.PROVIDER_CLAIM_NO_CALLEE`）及 `std.httpclient`，默认 ACE 车道亦无 `std.httpclient`。按 §10 不降级为 URL 传凭据，采用原生 `AUTO_UI_BACK_TOPOLOGY=service` + 本仓零外部依赖 Rust 回环桥 `bridge/`（`auto-store-bridge`），仅桥进程持有 `AUTO_STORE_SERVICE_URL` 与 `AUTO_STORE_SESSION_CRED` 并在受保护 `GET` 使用 `Authorization: Bearer <cred>`。
- **验证与文档**：详见交付报告 [docs/reports/plan-001.md](../reports/plan-001.md)。

### 2026-12-25 · stage: review · PLAN-001 r1 · outcome: pass（`review_scope: internal`） · next: merge（保留 executing，待 Windows x64 `W-01`～`W-03`）

- 独立只读复审子代理（`716d3c96-dc29-4e8c-bd44-0552cbcc56c3`）两轮审查：首轮 `e88e272` 返回 `needs_fix`（3 major、6 minor），修复提交 `5c7e5ac` 聚焦复审 **9/9 发现全部关闭，无剩余阻塞或 major 发现**。独立重放：`cargo test` 10/10（0.12s）、`fixture` 6/6（最大 2.230s）、`V-01-integration` 1.957s、`audit_autoui.py` 通过；`V-04`/`V-05`/`V-06-integration` 与 `pwsh` 在 Linux aarch64 为 `NOT_RUN`。详见 [docs/reviews/plan-001.md](../reviews/plan-001.md)（文档提交 `d9effa7`）。

### 2026-12-25 · stage: merge · PLAN-001 r1 · outcome: landed & cleaned（未归档，待 Windows x64 `W-01`～`W-03`） · next: Windows x64 acceptance / `review_scope: final`

- 线性快进合入 `main`：`10512af..d9effa7`（report commit `6f42c6d`，未推送远端）。依 `auto-man` PLAN-010 先例，因 Windows x64 `V-04`/`V-05`/`V-06` 与 `pwsh` 尚未在目标平台验收，计划保持 `status: executing`（`4/8`）并保留于 `docs/plans/001-store-first-install.md`。交付报告见 [docs/reports/plan-001.md](../reports/plan-001.md)。
- 清理回执：已验证 `codex/plan-001-store-first-install` 为 `main` 祖先、专树干净、零符号链接；已移除工作树 `/home/zpm/autostack/.wt/store-001/auto-store`、空组目录 `.wt/store-001`、已合入分支 `codex/plan-001-store-first-install` 及 scratch `/home/zpm/autostack/plan-artifacts/store-001`。`git worktree list` 仅剩主检出 `/home/zpm/autostack/auto-store`。

## 10. 待澄清事项 / Windows x64 交接

- **T-01 已解决**：原生 AV 客户端通过 `AUTO_UI_BACK_TOPOLOGY=service` 连接本仓零外部依赖 `auto-store-bridge`，由桥进程在受保护 `GET` 使用 `Authorization: Bearer <cred>`，绝不在 URL 传凭据。
- **Windows x64 待补验收项**（完成后再执行 `review_scope: final` 与归档）：
  - **W-01**：`pwsh -NoProfile -File tests/first-install.ps1 -Mode Fixture`（需先 `cargo build --offline --manifest-path bridge/Cargo.toml`）。
  - **W-02**：`pwsh -NoProfile -File tests/first-install.ps1 -Mode Integration`（覆盖 `V-04-integration` 与 `V-05-integration`：真实 `PacsProvider` 双签名 ZIP 安装、重复提交幂等、关窗重开与 CLI `auto install task` / `inventory` 对账、损坏包隔离）。
  - **W-03**：Windows x64 在线 `V-06-integration`（仅预置 `auto-pacs/catalog/stable-trust.json` → `pacs-trust.json`，核对 `auto-scape` 版本/来源/大小/安装根/目录修订与 CLI 一致，零提交）。
- 远端发布地址和对外版本由产品所有者在发行阶段提供。
