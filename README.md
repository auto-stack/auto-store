# Auto Store · 软件中心

Auto Store 是独立的 Auto 桌面应用，产品 ID 为 `auto-store`。用户可以在同一窗口查找软件、核对安装计划、一键安装/增量更新/回滚、保数据卸载并管理已安装应用。安装由 [AutoMan](../auto-man/README.md) 执行，官方产品由 [AutoPacs](../auto-pacs/README.md) 发行。

当前已完成客户端、零依赖回环桥 `auto-store-bridge`、跨平台原生可信启动器 `auto-store`、Linux/Windows 打包脚本、GitHub Actions 发行工作流、AutoOS 高清图标内置、增量差分更新与运行中自更新演练。`auto-store` 已核准合入 `auto-pacs/catalog/approved-repositories.json`，当前准备发布 `v0.1.1` 双 Linux 平台（`linux/aarch64`、`linux/x86_64`）制品；GitHub Release 附件上传、Windows x64 真实 AutoPacs 在线目录联验（V-04/V-05/V-06）、Windows 打包与 `official-20261223` 签发上线由 Windows 发布主机触发。

## 本地启动与验证

```bash
# 1. 构建零依赖回环桥与原生启动器（debug / release）
cargo test --offline --manifest-path bridge/Cargo.toml
cargo build --offline --release --manifest-path bridge/Cargo.toml

# 2. 单命令启动（自动拉起临时鉴权 auto-install-ui-host 与回环桥，UI 进程不持有凭据）
./bridge/target/release/auto-store
# 可选覆盖：AUTO_STORE_HOST_BIN / AUTO_STORE_AUTO_BIN / AUTO_STORE_UI_TOOL_BIN

# 3. 也可由外部可信宿主直接注入会话地址与凭据
AUTO_STORE_SERVICE_URL=http://127.0.0.1:<host-port> \
AUTO_STORE_SESSION_CRED=<session-cred> \
./bridge/target/release/auto-store

# 4. 打包便携发行包（Linux / Windows）
bun scripts/package-linux.mjs --output-dir <out> --commit <40-hex> --tag v0.1.1 --packager <pacs-packager>
pwsh -NoProfile -File scripts/package-windows.ps1 -OutputDir <out> -Commit <40-hex> -Tag v0.1.1 -Packager <pacs-packager>

# 5. 验证脚本（Windows 使用 pwsh -NoProfile -File tests/first-install.ps1 -Mode Fixture|Integration）
python3 tests/first_install.py --mode fixture
python3 tests/first_install.py --mode integration --allow-linux-v06-defer
PACS_PACKAGER=<pacs-packager> python3 tests/packaged_launch.py
```

## 文档导航

- [首装客户端规范（候选）](docs/specs/first-install.md) · 连接、鉴权、确认与恢复契约
- [产品与技术设计](docs/designs/auto-store.md) · 窗口交互、安装服务、发行和自身更新
- [交付路线](docs/roadmaps/auto-store-roadmap.md) · 各阶段范围与验收条件
- [PLAN-001 首次图形安装](docs/plans/001-store-first-install.md) · 第一阶段实施和联验
- [AutoMan 服务计划](../auto-man/docs/plans/010-store-install-service.md) · [AutoPacs 多应用发行](../auto-pacs/docs/roadmaps/auto-pacs-roadmap.md#phase-1)

跨仓链接采用同级检出布局。文档和计划可独立阅读，运行联验需要匹配的服务和工具链。
