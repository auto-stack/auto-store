# Auto Store 交付路线

2026-12-24 · [产品设计](../designs/auto-store.md) · [AutoPacs 产品登记](../../../auto-pacs/catalog/products.json)

目标是在没有源码的 Windows x64 机器上，用同一个软件中心发现、安装、管理 Auto 应用，最终连软件中心本身也能受管更新。以下阶段描述产品进度，AutoMan 的 M1–M4 单独跟踪底层能力。

<a id="phase-1"></a>
## 第一阶段 · 从搜索到安装回读

[Store PLAN-001](../plans/001-store-first-install.md) 当前为 `executing`（2026-12-25）。首期独立窗口、零外部依赖 `auto-store-bridge` 回环桥、夹具验证及 Linux 下真实宿主 V-01 联验已通过；Windows x64 真实 AutoPacs 安装、损坏包隔离及正式目录在线对账（V-04/V-05/V-06）待 Windows x64 主机补证后完成最终复审与归档。

| 顺序 | 本仓交付 | 所需输入与退出条件 |
|---|---|---|
| 1 | 独立 AutoUI 工程、窗口、服务连接与状态页 | 先核对请求头支持和服务地址注入。无服务、无权限、协议错误时行为明确，不能误连其他应用。 |
| 2 | 搜索、详情、用户级安装计划 | 可与 [Man-010](../../../auto-man/docs/plans/010-store-install-service.md) 并行开发。使用固定响应验证交互，再通过真实宿主核对来源、路径和版本。 |
| 3 | 确认与提交、任务、已安装、失败恢复 | 依赖 Man-010 的真实服务。关闭再打开可找回同一任务，CLI 与窗口读取同一份安装结果。 |

[AutoPacs 004–006](../../../auto-pacs/docs/roadmaps/auto-pacs-roadmap.md#phase-1) 已于 2026-12-25 完成双应用发行。[006 交付报告](../../../auto-pacs/docs/reports/006-auto-edit-pilot.md)记录了正式快照序号 2 中的 AutoScape 0.1.0 和 AutoEdit 0.5.1。Store 首次联验按 001 使用正式目录只读核对和隔离测试包安装，可用 AutoEdit 核对第二项产品。Store 尚未发布时，应用列表不出现 Store 自身。

### 商店化体验升级（PLAN-002 · Slice A）

- [Store PLAN-002](../plans/002-store-appstore-ux.md)（Slice A，本仓独立可做，零跨仓修改）：在 PLAN-001 基础上交付发现页 2.0（精选 Spotlight + 计数筛选胶囊 + 2 列卡片网格 + 一键清空）、侧边栏计数与活跃任务浮条、进行中任务自动轮询（`/api/store/poll`）与富信息详情页 2.0（4 格指标条 + 可折叠技术详情 + 信任徽章）。
- **Slice B（已落地）**：Atom 包元数据规范、图标、分类、搜索关键词与更新日志（`release_notes`）已在 `auto-pacs`、`auto-man` 与 `auto-store` 全链路贯通；发现页已接入品牌彩色 SVG 图标与分类筛选胶囊，详情页展示更新日志卡片。截图画廊与跨平台构建矩阵留在后续。
- **Slice C（已落地）**：Linux `PacsProvider`、受管「打开」、启动自动加载、增量更新省流徽章、实时下载进度条、保留数据卸载、Linux `.desktop` 快捷方式、自动检查更新/一键更新/全部更新/一键回滚以及运行中自更新演练已全部打通。

## 后续交付

| 阶段 | 前置 | 退出条件 |
|---|---|---|
| 二 · Store 自身上架 | 仓库所有者补远端，首期窗口可用，Pacs 005 打包工具可用，已确定兼容宿主和发行版本 | **工程就绪（待生产签发）**：已交付跨平台原生启动器 `auto-store`、`scripts/package-linux.mjs`、`scripts/package-windows.ps1`、`.github/workflows/release.yml` 及解包直启验证 `tests/packaged_launch.py`；剩余外部动作：合入 `auto-pacs/catalog/approved-repositories.json`、推送正式 tag 生成 Release、Windows x64 实机验证、由签名密钥持有者发布至 `pacs.auto-lang.cn`。 |
| 三 · 应用管理与自身更新 | [AutoMan 路线](../../../auto-man/docs/roadmaps/auto-install-roadmap.md#store-phase-1)提供可信启动、升级、保数据卸载、失败回滚和更新策略 | 按服务能力逐项开放操作。两版本 Store 在旧版运行时完成准备，重启切换，失败可恢复旧版，CLI 和其他应用可继续使用。 |
| 四 · 大众首装与桌面入口 | AutoMan M3、平台适配与嵌入授权就绪 | 无开发工具的用户从可信引导包进入 Store。Launcher 和设置调用同版组件，旧入口完成兼容切换。 |
| 五 · 扩展来源与平台 | WinGet、Nix、系统安装器和其他平台各自完成真实验收 | 按来源与范围展示可用动作。AutoInput 区分机器注册、原用户启用和词典保留。每个平台单独提供安装、重启和卸载证据。 |

后续阶段未分配计划号。未支持的功能留在路线中，正式界面只展示有后端能力的操作。
