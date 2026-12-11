# NarraFork Connector

NarraFork Connector 让你在一台设备上使用多台 NarraFork（NF）服务器。每个挂载地址对应一个账号和一份独立的网站数据。即使团队 NF 和个人 NF 部署在同一域名的不同子目录，也可以切换使用，不必为换服反复登录。

编辑文件、打开终端和操作 Git 仍在各自的服务器网页里完成。连接器负责切换服务器、组织窗口，并提供经授权的只读历史和提醒。已有 NF 无需安装插件，也不需要部署中转服务。

**当前是开发预览。** Windows 和 Android 可以在客户端内打开原站；商业 HarmonyOS 已有原生管理界面，但尚未开放远程网页。CI 工件用于开发测试，不是经过发行签名和真机验收的正式版本。

[选择版本](#选择版本) · [连接第一台服务器](#连接第一台服务器) · [从源码运行](#从源码运行) · [代码与验证入口](#代码与验证入口)

## 选择版本

| 平台 | standard（标准版） | baseline（兼容版） |
| --- | --- | --- |
| Windows x64 / ARM64 | 使用已有的 WebView2 Evergreen（132 或更高版本），缺失时经同意下载安装。 | 安装器自带同架构的 WebView2 运行时，适合不能联网安装引擎的设备；访问 NF 仍需网络。 |
| Android 8.0+（API 26） | 使用系统 WebView。打开原页需要独立持久分区和代理覆盖能力；缺少能力时不会改用共享分区。 | APK 内置 GeckoView。一次打开一台 NF，同服可建多个标签，换服前须关闭当前网页任务。不支持网页弹窗、文件选择或下载。 |
| 商业 HarmonyOS 7 ARM64 | ArkUI 原生管理、身份验证和只读阅读。尚未验证 ArkWeb 能按服务器独立保存、恢复和清除网站数据，所以原页入口保持关闭。 | 无此版本。 |

**获取开发包：** 打开仓库的 **Actions → Connector CI**，在对应提交的运行详情中查看 **Artifacts**。Android 两版均按 `armv7`（`armeabi-v7a`）、`arm64`（`arm64-v8a`）和 `x86_64` 分包。例如，64 位 ARM 手机可选 `connector-android-arm64-standard-…`，解压后安装以 `-debug.apk` 结尾的主应用，`-androidTest.apk` 是测试包。

Android 两版共用[应用标识](apps/android/gradle.properties) `dev.narrafork.connector`（调试版追加 `.debug`），同一构建类型不能并装。更换引擎不会自动迁移网站登录；当前 baseline 也不会接管旧 `dev.narrafork.connector.embedded.debug` 的数据。不同 CI 运行的开发签名可能不同。若需卸载重装，先保存未提交的内容，卸载会清除本机数据。

Windows x64 / ARM64 另有 `standalone` 和 `standalone-baseline`：用于操控本机 NF；后者只增加同架构的离线 WebView2 安装材料。**两档均不内置 NF 服务端**，WebView2 的离线安装不等于已经准备好本机服务端。普通版的 `standard` / `baseline` 共用 `app.narrafork.connector`；Standalone 两档共用 `app.narrafork.connector.standalone`，与普通版可并装，安装目录、应用数据、通知和本机凭据互不串用；同一产品的两档会互相升级替换。

Windows 的 `ci-unsigned-shell-…` 是裸 EXE，不是安装器；工件名区分 `standard` / `standalone`。Windows 四档安装器和鸿蒙 HAP 仅在受保护的默认分支推送、且隔离构建机与对应审核材料就绪时构建；例如选择 `connector-windows-x64-standalone-…` 或 `connector-windows-arm64-standalone-baseline-…`。它们仍是未签名开发预览，不代表正式签名或真机验收通过；HAP 不能直接安装到设备。各组合见[分发矩阵](distribution-matrix.json)。

### Windows Standalone（尝试版）

Standalone 沿用同一个 Connector Manager、WebView2 标签、分栏、下载中心和设置界面，只管理一个本机 NarraFork 服务。首次打开可选择 GitHub 或官方更新源；宿主按 Windows 原生架构获取完整程序，校验发布元数据、SHA-256/SHA-512 和 PE 架构后启动。兼容初装版本可能是 Beta，界面会明确标注。下载取消或校验失败不会执行不完整程序；官方源缺少完整包时须由用户主动改选源，不会自动跨源回退。摘要依赖 HTTPS 发行源，不是独立发布者签名。

服务程序、配置和本地工作数据放在 `%USERPROFILE%\\.narrafork\\.connector`：`runtime/versions` 保存服务程序，`server-data` 是服务的 `NARRAFORK_HOME`，`client` 保存 Connector 数据及 WebView 分区，`workspaces` 是默认项目和终端工作目录。服务子进程使用这个工作目录作为工作 home；这不是 Windows 账号或文件系统沙箱，用户明确选择的外部项目以及系统运行时可能仍使用其它路径。

默认 HTTP、`127.0.0.1:7778`，端口占用时显示并保存服务的实际端口。可停止服务后选择 `0.0.0.0` / `::` 监听内网，并复制宿主列出的本机和内网地址；不会自动开放防火墙。尝试版监督器暂只支持本机 HTTP，不跳过 TLS 证书验证或静默关闭原站已配置的 TLS。本机连接固定直连，模型和出站代理仍在 NarraFork Web 中配置；连接器设置只有一份，不提供全局与单服务覆盖切换。

关闭窗口默认收至托盘并保留服务；托盘完全退出先请求服务优雅关闭，再确认整个受管进程树退出。迁移、更新或连接状态不明时不自动判为无人访问；可继续等待，或在原生提示中明确强制退出。NarraFork 的终端和 Web“更新”仍使用原页面，Connector 会重新确认更新后的程序、进程与端口并保存冷启动记录；中断更新有未确认的目标时不会盲目退回旧程序。

在配置好的 Windows 构建环境、`apps/windows/shell` 目录中使用现有 Tauri 流程：

```powershell
cargo tauri build --features standalone --config tauri.standalone.conf.json -- --locked
# 同一应用身份，附带离线 WebView2 安装材料；仍需首启获取服务程序
cargo tauri build --features standalone --config tauri.standalone-baseline.conf.json -- --locked
```

功能代码和发行矩阵已接入；本机交叉类型检查不等于普通权限 Windows 的启停、自更新、安装及卸载验收。未签名 CI 工件仍不能当作正式发行包。

## 连接第一台服务器

1. 在「连接管理」选择「添加服务器」，填写名称和**完整挂载地址**。例如，站点部署在 `https://nf.example/team/`，就保留 `/team/`，不要填某个会话的分享链接。优先用 HTTPS；HTTP 也支持，但会明文传输登录信息和业务内容。
2. 保存后，选中这条记录并连接。保存地址不会替你登录；可以再添加并连接其他 NF。改显示名不改变该服的登录分区。
3. 按用途选择入口：**要工作**，选「打开原页」，在原站完成登录；**只看历史和提醒**，选原生身份验证，让该 NF 确认账号和访问权限。两种入口不自动共享登录凭据。若提示已选另一种登录方式，先退出**这台 NF 的账号**再切换，不必动其他服务器。

| 离开时怎么选 | 对本机数据的影响 |
| --- | --- |
| 关页或断开连接 | 保留记录和已落盘的网站登录数据，不主动登出；未提交的表单或草稿不保证恢复。 |
| 退出此账号 | 保留服务器地址与设置，清理该服的网站分区、凭据和私有数据。不等于撤销服务器上所有设备的会话。 |
| 移除服务器 | 完成本服清理后再删除记录，不影响其他 NF。若显示「待清理」，关闭本服窗口再重试，不要手工删除整个配置目录。 |

### 窗口、网络与后台

- **Windows：** 管理标签和已打开的服务器标签保持可见，可在主窗口标签、左右窗格或独立窗口之间切换。同一 NF 的窗口复用登录；下载中心可查看来源、进度和是否已保存。关闭最后一个窗口时可选择退出或留在托盘，留在托盘不等于开启同步。
- **Android：** 标准版再次打开服务器会复用已有标签，也可新建，最多保留 8 个标签（含预加载）。在服务器菜单选「预加载网页」可先加载再打开。切到其他应用后继续加载需要允许「网页任务」通知并获得系统后台运行资格；锁屏、断开或系统回收后不保证继续。
- **代理：** 在全局网络设置选择直连、HTTP 或 SOCKS5。填写代理主机和端口；需要认证时另填账号和密码。凭据会加密保存在本机，设置页只显示保存状态；同一代理留空可保留已保存凭据，也可以明确清除。HTTP 代理使用 Basic 认证，SOCKS5 认证用于原生连接。
- **代理生效：** 保存后须**完全退出并重启应用**，才对本机各 NF 生效。共享核心的 HTTP、HTTPS、WS 和 WSS 使用生效配置；代理不可达或认证失败会报告连接错误，不会自动改成直连，HTTPS 证书错误也不会降级成 HTTP。Windows 原页支持 HTTP Basic 代理认证；Windows 原页使用 SOCKS5 时需要免认证代理；Android 标准版原页需要直连或支持代理覆盖的 WebView 搭配免认证代理；Android baseline 支持 HTTP Basic 和 SOCKS5 认证。
- **只读与提醒：** 原生后台同步默认关闭，可全局设置，也可按服覆盖。当前阅读器只显示在线获准的历史：读过不等于获得离线保存权，断网或失去权限会遮住相应正文。提醒不会代为批准、发消息或标记已读；完全退出后不保证即时送达。

## 从源码运行

以下命令均从仓库根目录执行。只想试界面，可以用浏览器打开本地的[桌面管理页](apps/ui/index.html)：无需编译或启动服务，但预览不会保存连接，也不能打开真实 NF。

### 共享核心：无需服务器或账号

准备 rustup 和本机 C 编译器、链接器。仓库[锁定 Rust 1.100.1](rust-toolchain.toml)；[根工作区](Cargo.toml)只包含共享 crate，不会顺带构建三个平台的客户端。

```sh
cargo test --locked --workspace
cargo run --locked -p connector-probe-core --bin connector-probe -- fixtures/protocol/a-tree.json
```

第二条命令读取一个[匿名协议样本](fixtures/protocol/a-tree.json)，向标准输出写入 JSON 分类结果，不访问网络。它用来核对协议行为，不是对真实 NF 的连通性测试。

### Windows 桌面端

在装有 Rust MSVC 工具链、Visual Studio C++ Build Tools、Windows SDK 和兼容 WebView2 的 Windows 开发机上，启动 [Tauri 桌面工程](apps/windows/shell/Cargo.toml)：

```powershell
cargo run --locked --manifest-path apps/windows/shell/Cargo.toml
```

### Android 客户端

准备 JDK 17、Python 3、已获许可的 Android SDK 36、Build Tools 36.0.0、NDK 30.0.16248370 和 CMake 3.22.1。下面以 ARM64 为例；[标准版](apps/android/app/build.gradle.kts)使用 `:app`，[内置引擎版](apps/android/embedded/build.gradle.kts)还需要 SDK Platform 37.2，并显式启用 `:embedded`。

```sh
rustup target add aarch64-linux-android
# 标准版：执行 JVM 单测并生成调试 APK
./apps/android/gradlew -p apps/android -PnfAbis=arm64-v8a :app:testDebugUnitTest :app:assembleDebug
# 兼容版：按同一 ABI 单独构建
./apps/android/gradlew -p apps/android -PnfAbis=arm64-v8a -PnfEmbedded=true :embedded:assembleDebug
```

生成的 APK 在对应模块的 `build/outputs/apk/debug/` 下。Windows 使用 [Gradle 批处理入口](apps/android/gradlew.bat)代替 `./apps/android/gradlew`；`:probe` 是独立的诊断应用，不是客户端。

### 商业 HarmonyOS

在配有商业 DevEco SDK 26 和 `aarch64-unknown-linux-ohos` Rust 目标的 Windows 构建机上，设置 `DEVECO_SDK_HOME`，再运行[构建预检](apps/harmony/scripts/build-hap.ps1)：

```powershell
./apps/harmony/scripts/build-hap.ps1 -Mode Preflight
```

预检只报告缺少的条件，不生成或签发 HAP。当前仓库缺少经审核的 OHPM 锁文件；本地模型测试不能代替商业 SDK 编译或真机验证。已验证和未验证的项目分别列在[鸿蒙验证记录](apps/harmony/host-evidence.json)中。

## 代码与验证入口

| 想了解什么 | 从这里读 |
| --- | --- |
| 三端如何共用核心 | [应用入口与服务器注册表](crates/connector-app/src)、[移动端 C 接口](crates/connector-app/include/nf_connector.h)；网页本身不能调用这些宿主接口。 |
| 连接、阅读和提醒如何协作 | [网络传输](crates/net)、[服务编排](crates/service)、[只读同步](crates/sync)和[后台策略与收件箱](crates/policy)。[资源缓存](crates/assets)与[窗口布局](crates/layout)独立管理。 |
| 一次 CI 实际检查什么 | [CI 工作流](.github/workflows/ci.yml)列出各平台的测试和打包命令；[构建与签发手册](supply-chain/release-operations.txt)区分当前 CI 与历史签发流程。 |
| 哪些行为有设备记录 | [Windows 桌面验证](evidence/windows-desktop-followup.json)、[Android 9 安装记录](evidence/android9-install.json)及[旧内置引擎验证](evidence/android-embedded-engine.json)只对应各自记录的提交、包和设备，不代表当前包通过验收。 |
| 计划和覆盖范围 | [交付验收计划](CONNECTOR_DELIVERY_PLAN.md)记录目标；[路由清单](evidence/routes/README.md)记录审阅过的入口，两者都不是设备测试结果。 |

除 Rust 测试外，可按改动范围运行以下检查，无需真实账号：

```sh
node --test apps/ui/tests/*.test.cjs
bun test apps/harmony/tests
python3 -B tools/release/routes.py check
python3 -B -m unittest discover -s tools/release -p 'test_*.py'
```

反馈问题时请附平台、架构、客户端变体、Web 引擎版本、复现步骤及错误提示；不要附密码、令牌、Cookie、分享链接或私人会话正文。
