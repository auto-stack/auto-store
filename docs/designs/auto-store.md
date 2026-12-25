# Auto Store 产品与技术设计

2026-12-24 · 第 1 版 · [交付路线](../roadmaps/auto-store-roadmap.md)

**已确定**　Auto Store 为独立应用和独立仓库，发行 ID 固定为 `auto-store`，通过 AutoPacs 分发，将来由 AutoMan 统一更新。首期客户端已在本仓实现（`pac.at`、`src/back/api.at`、`src/front/app.at` 及零外部依赖回环桥 `bridge/`），通过 `AUTO_UI_BACK_TOPOLOGY=service` 连接受信任宿主并携带 `Authorization: Bearer` 请求头；当前仍无已发布程序、正式 Release 或自身更新功能。

<a id="architecture"></a>
## 1. 产品与仓库边界

桌面用户在一个窗口内回答三个问题。哪些软件适合这台机器，确认后会改变什么，安装是否真的完成。首期面向 Windows x64 普通账户，优先走通官方应用首装。

| 所有者 | 负责 | 交接物 |
|---|---|---|
| Auto Store | 窗口、检索、详情、确认、任务、已安装视图及后续嵌入组件 | AutoUI 源码、产品测试、独立制品和产品发布记录 |
| [AutoMan](../../../auto-man/docs/design/auto-install-product.md#store-boundary) | CLI、安装服务、回环 HTTP 宿主、适配器、可信目录、权限、计划、任务与已安装状态 | 版本化 `auto.install/1` 和用户级状态。安装期间只有服务写入受管根和任务库 |
| [AutoPacs](../../../auto-pacs/docs/design/official-artifact-distribution.md#multi-app) | 登记产品、验证发布记录和 Release 附件、签发索引、生成官网 | 机器索引与网页来自同批审核记录。网页供浏览，Store 通过服务获得目录 |
| AutoOS 与平台引导程序 | 启动受信任服务、分配身份与地址、桌面入口和系统级能力 | 与用户会话绑定的连接信息，后续 Launcher / 设置入口 |

`auto-man/apps/install-ui` 和 `installfp` 0.1.0 保留兼容，现有测试和宿主继续引用原路径。新窗口由本仓维护。后续提取共用组件时，先验证嵌入者、版本和授权，再切换消费者并退役旧视图。首期不改 AutoOS 清单、全局快捷键或桌面包名。

<a id="journey"></a>
## 2. 第一次安装

| 视图 | 用户动作与可观察结果 |
|---|---|
| 发现 | 输入名称、ID 或用途，空查询列出可见应用。显示标题、摘要、来源和本机可用状态。迟到的旧响应不能覆盖新查询。Enter 或点击只打开详情。 |
| 详情 | 用条目的 `mapping.provider`、包 ID、范围与版本确认来源。依据 `actions` 展示操作，预装、外部管理、平台不匹配和不可用项说明原因。 |
| 确认 | 请求安装计划，显示实际产品、版本、来源、权限、安装路径和已知下载量。未知信息明确标注。使用服务已保存或默认安装根。返回或关闭不提交。 |
| 任务 | 用户确认后按计划 ID 提交。同一次确认复用幂等键，按回执的任务 ID 查询排队、准备、执行、回读和终态。重开窗口重新加载任务。连接中断时先核对已有任务，避免重复安装。 |
| 已安装 | 以 inventory 的包来源、范围、实际版本和路径对账。只在任务成功且回读一致后展示成功。已有任务仍在后台运行时，关闭窗口不终止宿主。失败提供原因，允许重试时展示新计划并重新确认。 |

首期不提供未接通的打开、更新、卸载、取消和下载百分比。后续“打开”通过受管入口服务实现，更新页依据服务能力出现。AutoInput 的系统安装入口单列，不能把下载或解压等同于输入法注册完成。

### 视觉设计基线（Nano Banana 3）

| 界面 | 模式 | 设计稿 |
|---|---|---|
| 发现 | Light | [01-discover-light.jpg](mockups/01-discover-light.jpg) |
| 软件详情 | Light | [02-detail-light.jpg](mockups/02-detail-light.jpg) |
| 确认安装计划 | Light | [03-plan-confirm-light.jpg](mockups/03-plan-confirm-light.jpg) |
| 任务与回读对账 | Light | [04-tasks-light.jpg](mockups/04-tasks-light.jpg) |
| 已安装应用 | Dark | [05-installed-dark.jpg](mockups/05-installed-dark.jpg) |
| 发现（商店化 2.0） | Light | [06-discover-storefront-light.jpg](mockups/06-discover-storefront-light.jpg) |
| 软件详情（富信息 2.0） | Light | [07-detail-rich-light.jpg](mockups/07-detail-rich-light.jpg) |

### 2.1 应用商店化演进模型（PLAN-002）

参考 Mac App Store、Microsoft Store 与 Flathub 的核心交互，在保持首期零虚假控件与安全门禁的前提下，按三个依赖切片推进：

- **发现页 2.0（Slice A，本仓可落地）**：搜索栏附一键清空与 `host_platform` 自动适配标签；分类筛选胶囊带实时计数（`全部` / `官方可装` / `已安装` / `其他来源`）；顶部官方精选 Spotlight Banner（`Ed25519` 已验签）；主体采用 **2 列响应卡片网格** 并展示 `官方签名` / `外部源 · 只读` 信任徽章。
- **单一状态机主按钮与自动轮询（Slice A）**：列表、Spotlight 与详情共用同一状态机（`安装` → `安装中…` → `已安装` / `待核实` / `重试`）；侧边栏显示任务/已安装计数徽章与活跃安装提示条；当存在进行中任务时按 `interval` 自动轮询 `/api/store/poll` 直至终态自动停止，空闲时零额外请求。遇提权、过期、非 `auto-pacs` 等风险仍零提交并退回「确认安装计划」审核页。
- **富信息详情页 2.0（Slice A）**：Hero 区（图标 + 标题 + 摘要 + `官方签名 · Ed25519` 徽章 + 主状态机按钮 + `查看安装计划`）+ 4 格关键指标条（`目录版本` / `适配系统` / `安装范围` / `安全与权限`）+ 可折叠「技术与安全详情」面板 + 用户数据目录隔离提示。
- **上游扩展切片**：Slice B 依赖 `auto-pacs` 扩展 `category`、`icon_url`、`screenshots[]`、`release_notes`、`supported_platforms[]`；Slice C 依赖 `auto-man` 提供真实字节进度（`progress_bytes / total_bytes`）、受管启动「打开」、独立「更新」页（红点徽章 + 全部更新 + 失败回滚）、保数据「卸载」与 Linux/macOS `PacsProvider`。

<a id="service"></a>
## 3. 安装服务与状态

[现行服务契约](../../../auto-man/docs/specs/software/install-provider.md)由 AutoMan 维护。[Man-010](../../../auto-man/docs/plans/010-store-install-service.md)补齐真实在线请求与新客户端鉴权，本仓负责客户端和界面验收。

- 由可信启动方传入本次回环地址和最小权限身份，检查服务健康与协议版本。旧宿主默认端口 17851 与 [AutoCharts](../../../auto-os/apps.manifest#L358) 重叠，禁止猜测服务地址或把凭据交给占用默认端口的进程。首期联验由测试启动器管理独立宿主，产品化后由平台引导或 AutoMan 管理其生命周期。
- 新客户端 GET 用授权头和接口版本，POST 用约定 JSON。凭据不写入 URL、日志、发布包或持久设置。找不到可信宿主、版本不合、凭据无效时停止写操作。前端不拼装 shell 命令，不自行验签、解包或修改状态文件。
- 目录、盘点和任务分别处理错误。在线目录不可用时仍可查看服务可读的本机盘点与任务。提交结果未知时保留查询入口。过期或已变化的计划作废，刷新后重新确认。退出窗口后已提交任务由 AutoMan 继续驱动，重开读取权威状态。
- 后续嵌入 Launcher 的组件与独立窗口共用同一接口。权限按调用方授予，查询身份不能借用独立窗口的写权限。

<a id="distribution"></a>
## 4. Store 自身发行和更新

1. **身份已登记。** [产品表](../../../auto-pacs/catalog/products.json)记录 `auto-store`、Auto Store、`user-zip`。真实远端待所有者提供。产品登记不授予签发权限，也不产生占位版本、模拟下载地址或公开安装按钮。
2. **首装不依赖 Store。** 先由受信任渠道安装匹配的 AutoMan 及图形宿主并配置正式公钥。Store 有可用制品、通过仓库准入并进入正式快照后，用户即可执行 `auto install auto-store`。引导程序可在用户选择后调用同一操作。首期只承诺已有宿主环境，纯净机器自举随 AutoMan M3 验收。
3. **与其他产品共用发行流程。** 固定依赖和产品提交，生成含 `payload/auto-store.exe`、运行资源与逐文件清单的 Windows x64 ZIP，元数据引用本仓真实 Release。验证无开发环境启动、服务版本兼容和故障提示后签发。安装宿主的身份与路径由 AutoMan 持有，Store 包不得覆盖正在执行安装的宿主。
4. **后续由外部服务升级。** AutoMan 具备版本切换后，Store 仅请求更新。服务根据用户更新策略核对签名、兼容性和版本，准备新目录，等待窗口退出或用户确认重启，再切换版本。新版启动并连通兼容宿主后确认成功。文件仍被占用时延后切换。制品验证或首次健康检查失败时保留或恢复旧版。用户设置、任务、其他应用和 CLI 仍可用。卸载 Store 不连带卸载 AutoMan 或其他应用。

在两版真实制品完成上述验证前，Store 不显示可用的自身更新操作。暂缓账号、评价、推荐流及第三方投稿，后续根据软件来源和审核需求评估。
