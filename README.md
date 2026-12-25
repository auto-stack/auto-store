# Auto Store · 软件中心

Auto Store 是独立的 Auto 桌面应用，产品 ID 为 `auto-store`。用户可以在同一窗口查找软件、核对安装计划、查看任务和管理已安装应用。安装由 [AutoMan](../auto-man/README.md) 执行，官方产品由 [AutoPacs](../auto-pacs/README.md) 发行。

当前已完成首期客户端实现（`pac.at`、`src/back/api.at`、`src/front/app.at`、零外部依赖回环桥 `bridge/` 与验证脚本 `tests/first_install.py` / `tests/first-install.ps1`）。尚无正式 Release、自身安装包或自动更新功能。Windows x64 真实 AutoPacs 安装与在线目录联验（V-04/V-05/V-06）待对应平台补证。

## 本地启动与验证

```bash
# 1. 预构建零依赖回环桥（测试本身不编译）
cargo build --offline --manifest-path bridge/Cargo.toml
cargo test --offline --manifest-path bridge/Cargo.toml

# 2. 启动受信任的 AutoMan 宿主（非默认端口）后启动桥并注入会话地址与凭据
AUTO_STORE_SERVICE_URL=http://127.0.0.1:<host-port> \
AUTO_STORE_SESSION_CRED=<session-cred> \
./bridge/target/debug/auto-store-bridge

# 3. 通过 service 拓扑启动独立窗口（UI 进程不持有凭据）
AUTO_UI_BACK_TOPOLOGY=service \
AUTO_HTTP_BASE=http://127.0.0.1:<bridge-port> \
auto run -r av

# 4. 验证脚本（Windows 使用 pwsh -NoProfile -File tests/first-install.ps1 -Mode Fixture|Integration）
python3 tests/first_install.py --mode fixture
python3 tests/first_install.py --mode integration --allow-linux-v06-defer
```

## 文档导航

- [首装客户端规范（候选）](docs/specs/first-install.md) · 连接、鉴权、确认与恢复契约
- [产品与技术设计](docs/designs/auto-store.md) · 窗口交互、安装服务、发行和自身更新
- [交付路线](docs/roadmaps/auto-store-roadmap.md) · 各阶段范围与验收条件
- [PLAN-001 首次图形安装](docs/plans/001-store-first-install.md) · 第一阶段实施和联验
- [AutoMan 服务计划](../auto-man/docs/plans/010-store-install-service.md) · [AutoPacs 多应用发行](../auto-pacs/docs/roadmaps/auto-pacs-roadmap.md#phase-1)

跨仓链接采用同级检出布局。文档和计划可独立阅读，运行联验需要匹配的服务和工具链。
