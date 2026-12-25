# PLAN-001 交付报告（Spark Linux/ARM64 首期客户端范围）

- **计划**：[PLAN-001 · Auto Store 独立窗口与首次图形安装](../plans/001-store-first-install.md)（r1，`status: executing`，**4/8**，Windows x64 验收待补齐，未归档）
- **复审**：[docs/reviews/plan-001.md](../reviews/plan-001.md)（`review_scope: internal` **pass**，绑定实现提交 `5c7e5ac1c7e174c156943b32cdc15960c2d7225b2e3edf81528d6cbfcf0cf81`）
- **规范**：[docs/specs/first-install.md](../specs/first-install.md)（SD-01 / SD-02 候选）
- **日期 / 主机**：2026-12-25 · Spark（Linux 11 aarch64）

## 1. 已合入 `main` 的交付范围

基线 `10512af` → 线性合入 `d9effa7`（未推送远端）：

- `ac61fba`：`pac.at`、`src/back/api.at`、`src/front/app.at`、`vendor/themes/`（固定快照，无符号链接）、零外部依赖 Rust 回环桥 `bridge/`（`Cargo.toml`、`src/json.rs`、`src/client.rs`、`src/main.rs`）与 `.gitignore`。
- `e411fcb`：`tests/first_install.py`、`tests/first-install.ps1`、`docs/specs/first-install.md` 及 `README.md`、`docs/designs/auto-store.md`、`docs/roadmaps/auto-store-roadmap.md` 更新。
- `e88e272`：`.gitignore` 忽略 `auto run` 生成的 `/.am/` 缓存。
- `5c7e5ac`：独立复审修复（`plan_target_allowed` 目标白名单、`plan_epoch` 并发防复活、`catalog_revision` 漂移拦截、`StoreView` 补齐 `plan_source`/`plan_catalog_revision`/`plan_download_bytes`、查询 `latest_query_rev` 门控、凭据 CRLF 拒绝、UI 错误同步与 `RetryTask` 切换、AV `package_events` 断言与 3 项新增单测）。
- `d9effa7`：正式内部复审记录 `docs/reviews/plan-001.md`（纯文档提交）。

### 关键架构决策（T-01）

`auto run -r av` 在 `api: "rust"` 下拒绝 `http.request`（`STDASSEMBLY.PROVIDER_CLAIM_NO_CALLEE`）及 `std.httpclient`，默认 ACE 车道亦无 `std.httpclient`。依 PLAN-001 §10 禁止降级为 URL 传递凭据且不修改兄弟仓，本仓采用原生 `AUTO_UI_BACK_TOPOLOGY=service` + 零外部依赖回环桥 `auto-store-bridge`：仅桥进程持有 `AUTO_STORE_SERVICE_URL`（仅接受显式 `http://127.0.0.1:<1..65535>`，绝不回退 `17851`）与 `AUTO_STORE_SESSION_CRED`（受保护 GET 走 `Authorization: Bearer`，POST 走 JSON 正文），UI 进程不持有凭据。

### 二进制与依赖身份

- `auto-store-bridge`（dev，无外部依赖）：`a5c3a765aee0d5b402a3aea473d26ec938e072ba607f32b3d766959ba9a0dbed`
- `auto-man@c766b08`：`auto-install-ui-host` `50c4bcbfff4860879641b493ac852a052d693f0cc847ee2359b8ae002afab397`、`auto` `94d0bbc0da8cd28759a4faa857d98d8f1b2e90b367cee6591513e289c766e39c`
- `auto-ui@5245b313`：`auto-ui-tool` `efa63d6dc3f0ea121613336e4652c25be041951d138d2538496582d8609d958c`
- `auto-lang@5fa114620c`、`auto-web@f5ea253`、`auto-pacs@1a84901`

## 2. 会话验证与逐用例耗时（`5c7e5ac`）

全部执行用例使用预构建 `debug` 二进制、零测试内编译、单用例耗时均 `<= 10.000s`（以下为独立复审子代理重放实测值）：

| 用例 / 范围 | 说明与断言 | 配置 | 耗时 | 结果 |
|---|---|---|---|---|
| `bridge` 单元测试（10 例） | URL 校验、UTF-8/`+` 编码、盘点严格对账、迟到查询丢弃、提权/过期/非 `auto-pacs`/修订漂移拦截、并发取消丢弃在途计划、CRLF 凭据拒绝 | `cargo test --offline`（debug） | compile 0.00s / test 0.12s | **PASS 10/10** |
| `V-01-fixture` | 缺失/协议不匹配/只读 `403`/正常会话、哨兵 `17851` 零连接、零凭据泄露 | `first_install.py --mode fixture` | `0.511s` | **PASS** |
| `V-02-fixture` | 迟到中文查询丢弃、按条目 `mapping.provider`/只读判定、详情零写入 | 同上 | `0.757s` | **PASS** |
| `V-03-fixture` | 未知大小标“未知”、切换/提权/过期零提交、合法确认仅提交一次 | 同上 | `0.512s` | **PASS** |
| `V-05-fixture` | 失败原因可见、盘点不符显示“待核实”、重试仅返回预览零提交 | 同上 | `0.506s` | **PASS** |
| `V-06-fixture-control` | 双应用 schema 对照（`auto-scape` 0.1.0、`auto-edit` 0.5.1；`auto-store` 缺席） | 同上 | `0.504s` | **PASS** |
| `V-01-window-smoke` | 真实 AV 窗口 `stage: completed`、`ReloadAll=Ok`、零凭据泄露 | 同上（`xvfb-run`） | `2.230s` | **PASS** |
| `V-01-integration` | 真实 `auto-install-ui-host` 非默认端口、Bearer UTF-8/`C++` GET、只读 `403`、CLI `catalog`/`tasks`、真实 AV 窗口 `ReloadAll=Ok`、哨兵 `17851` 零连接、零凭据泄露 | `first_install.py --mode integration --allow-linux-v06-defer` | `1.957s` | **PASS** |
| `V-04-integration` | 真实 `PacsProvider` 双签名 ZIP 安装、重开与 CLI 对账 | Linux aarch64 不注册 `PacsProvider` | `0.000s` | **NOT_RUN** |
| `V-05-integration` | 真实 `PacsProvider` 损坏包隔离与重试预览 | 同上 | `0.000s` | **NOT_RUN** |
| `V-06-integration` | 正式 `https://pacs.auto-lang.cn/v1/stable/index.json` `auto-scape` 在线只读对账 | 官方索引仅发布 `windows/x86_64` | `0.000s` | **NOT_RUN** |
| `tests/first-install.ps1` | PowerShell 入口 | Linux 未安装 `pwsh` | `0.000s` | **NOT_RUN** |
| `audit_autoui.py` | 主题与样式静态检查 | Python | `<1s` | **PASS**（`dep themes 1/1`、`dead 0`、`zombie 0`、`*_class 0`） |

## 3. 未完成项与 Windows x64 交接

- **W-01**：Windows x64 运行 `pwsh -NoProfile -File tests/first-install.ps1 -Mode Fixture`。
- **W-02**：Windows x64 运行 `pwsh -NoProfile -File tests/first-install.ps1 -Mode Integration`（覆盖 `V-04-integration`、`V-05-integration` 真实 `PacsProvider` 签名 ZIP 与 CLI `auto install task` / `inventory` 对账）。
- **W-03**：Windows x64 在线执行 `V-06-integration`（正式 `stable-trust.json` → `pacs-trust.json`，核对 `auto-scape` 版本/来源/大小/安装根/目录修订与 CLI 一致），完成 `review_scope: final` 后再归档 `PLAN-001`。
