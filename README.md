# Auto Store · 软件中心

Auto Store 是独立的 Auto 桌面应用，产品 ID 为 `auto-store`。用户可以在同一窗口查找软件、核对安装计划、一键安装/增量更新/回滚、保数据卸载并管理已安装应用。安装由 [AutoMan](../auto-man/README.md) 执行，官方产品由 [AutoPacs](../auto-pacs/README.md) 发行。

## Windows x64 单文件版

直接运行 `auto-store.exe`。便携版只有这一个文件，可以单独复制到任意目录。AutoPacs 的托管 ZIP 另有两项固定结构，分别是 `payload/auto-store.exe` 和 `payload/resources/release-manifest.json`。AutoMan 校验清单并在安装时去掉 `payload/` 前缀。请保留托管 ZIP 的原始结构。

Windows 发行入口在 [desktop](desktop/Cargo.toml)。构建时用 AutoUI 将界面和 API 类型生成为 Rust，嵌入主题、Windows 程序图标和 13 个应用的亮暗卡片图标。运行时无需 Auto SDK、外置桥接程序或安装宿主，也不会在程序旁展开源文件。任务管理器中会看到同一 EXE 的两个进程。父进程运行 AutoMan 安装服务与商店桥，子进程只负责窗口，不接收安装会话凭据。

首次使用默认目录时，如果没有本地目录配置和信任文件，程序会将构建时的 AutoPacs 正式公钥写入 AutoMan 用户状态目录（默认 `%LOCALAPPDATA%\auto-man\install\pacs-trust.json`）。已有配置保持不变。指定 `AUTO_INSTALL_CATALOG` 可使用本地目录。平台也可以同时提供 `AUTO_STORE_SERVICE_URL` 和 `AUTO_STORE_SESSION_CRED` 来接入已有安装服务。

### 按域名选择下载代理

在 AutoScape 的 ZeroOmega 中填写代理地址，选择「自动切换」并保存域名规则。商店内置的 AutoMan 会读取同一份配置。浏览器可以关闭，商店也无需单独的启动脚本。新建下载或重试时会读取最新设置，进行中的分块下载沿用原设置。

例如，将 `*.github.com` 和 `release-assets.githubusercontent.com` 指向代理，默认选择直连。下载 GitHub Release 时，商店会对跳转后的附件域名重新匹配，`pacs.auto-lang.cn` 仍可直连。其他资源域名需要各自匹配相应的规则。

共享文件默认为 `~/.config/autoos/apps/autoscape/zero-omega.json`。也可以通过 `AUTO_OMEGA_HOME` 指定目录，其次使用 `AUTOSCAPE_HOME`。配置缺失或选择「系统」时沿用系统和环境代理，明确选择「直连」或关闭代理时则直连。下载器仅支持域名规则。涉及 URL 路径匹配、脚本 PAC 或损坏的配置会报错，防止意外绕过代理。

使用外部安装服务时，由服务所在用户的配置决定下载路径，需同步升级 AutoMan。

### 构建与打包

Windows 构建机需要 Rust MSVC、Windows SDK、匹配的 Auto CLI 和 AutoUI 工具。同级源码包括 `auto-lang`、`auto-parser`、`auto-ui`、`auto-man`、`auto-get`、`auto-pacs`。使用已准备好的工具路径，示例假设构建产物位于各仓的 release 目录。

```powershell
$env:AUTO_STORE_AUTO_BIN = (Resolve-Path ../auto-man/target/release/auto.exe).Path
$env:AUTO_UI_TOOL_BIN = (Resolve-Path ../auto-ui/target/release/auto-ui-tool.exe).Path
cargo test --locked --release --manifest-path desktop/Cargo.toml
cargo build --locked --release --manifest-path desktop/Cargo.toml

# 输出目录中不能已有同名文件
pwsh -NoProfile -File scripts/package-windows.ps1 -PortableOnly -OutputDir dist/windows-x86_64

# 发布机另行生成托管包。请使用实际发布提交、标签和 pacs-packager 路径。
pwsh -NoProfile -File scripts/package-windows.ps1 -OutputDir <out> -Commit <40-hex> -Tag v0.1.1 -Packager <pacs-packager>
```

两种打包模式都先在空目录执行 `--version` 和 `--self-check`。自检通过隔离的离线目录启动安装服务、桥和窗口进程，运行首屏加载并读取图标，不打开可见窗口。发行前还应在仅含 EXE 的目录双击，检查在线目录、深浅模式、分类与计划预览。版本号需与 `pac.at` 和 `desktop/Cargo.toml` 一致。

[构建脚本](desktop/build.rs) 对当前 AutoUI 原生生成器的文本拼接、回车绑定和固定 HTTP 地址做了适配。生成的请求使用启动时分配的本机端口。升级生成器后需重新跑独立目录测试。GitHub Actions 默认 Windows 机器只测桥接程序和开发启动器。将仓库变量 `AUTO_STORE_WINDOWS_RUNNER` 指向已准备上述同级仓库与工具的 Windows runner 后，工作流会生成单文件便携 ZIP。

## AV 开发与 Linux 发行

`bridge/target/release/auto-store` 是 AV 开发启动器，需另备 Auto CLI、AutoUI 工具和 `auto-install-ui-host`。Linux 包仍使用该启动方式，保留 Auto 界面源文件和所需的主题输入。卡片图标已编入桥接程序。

```bash
cargo test --offline --manifest-path bridge/Cargo.toml
cargo build --offline --release --manifest-path bridge/Cargo.toml
# 可选覆盖 AUTO_STORE_HOST_BIN / AUTO_STORE_AUTO_BIN / AUTO_STORE_UI_TOOL_BIN
./bridge/target/release/auto-store

bun scripts/package-linux.mjs --output-dir <out> --commit <40-hex> --tag v0.1.1 --packager <pacs-packager>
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
