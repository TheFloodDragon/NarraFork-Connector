# NarraFork Connector

NarraFork Connector 让你在一台设备上使用多台 NarraFork（NF）服务器。每个挂载地址对应一个账号和一份独立的网站数据。即使团队 NF 和个人 NF 部署在同一域名的不同子目录，也可以切换使用，不必为换服反复登录。

编辑文件、打开终端和操作 Git 仍在各自的服务器网页里完成。连接器负责切换服务器、组织窗口，并提供经授权的只读历史和提醒。已有 NF 无需安装插件，也不需要部署中转服务。

**当前是开发预览。** Windows 和 Android 可以在客户端内打开原站；商业 HarmonyOS 已有原生管理界面，但尚未开放远程网页。CI 工件用于开发测试，不是经过发行签名和真机验收的正式版本。

[选择版本](#选择版本) · [连接第一台服务器](#连接第一台服务器) · [从源码运行](#从源码运行) · [代码与验证入口](#代码与验证入口)

## 选择版本

| 平台 | standard（标准版） | baseline（兼容版） |
| --- | --- | --- |
| Windows x64 / ARM64 | 使用已有的 WebView2 Evergreen（132 或更高版本），缺失时经同意下载安装。 | 安装器自带同架构的 WebView2 运行时，适合不能联网安装引擎的设备；访问 NF 仍需网络。 |
| Android 8.0+（API 26） | 使用系统 WebView。打开原页需要独立持久分区和代理覆盖能力；缺少能力时不会改用共享分区。 | APK 内置 GeckoView。一次打开一台 NF，同服可建多个标签，换服前须关闭当前网页任务。内置引擎将受支持的站内新窗、文件选择和下载交给应用处理。 |
| 商业 HarmonyOS 7 ARM64 | ArkUI 原生管理、身份验证和只读阅读。尚未验证 ArkWeb 能按服务器独立保存、恢复和清除网站数据，所以原页入口保持关闭。 | 无此版本。 |

**获取开发包：** 打开仓库的 **Actions → Connector CI**，在对应提交的运行详情中查看 **Artifacts**。后续运行分别提供原始 APK、EXE、HAP 和 JSON 校验清单，不再套外层 ZIP，无需解压。文件名统一为 `NarraFork-Connector-{version}-{platform}-{variant}-{arch}-{role}-{flavour}.{ext}`；三端共用[分发矩阵](distribution-matrix.json)中的产品版本 `0.2.0`，各平台的内部升级序号独立递增，`-build.json` 记录源码提交、运行身份和文件哈希。

Android 两版按 `armv7`（`armeabi-v7a`）、`arm64`（`arm64-v8a`）和 `x86_64` 分包。例如，64 位 ARM 手机下载 `NarraFork-Connector-0.2.0-android-standard-arm64-app-debug.apk` 并直接安装；`-test-debug.apk` 是仪器测试包，不是主应用。历史运行的旧 ZIP 工件不改动。

Android 两版都显示为 **NarraFork Connector**，内部 `versionCode` 由 4 升至 5，共用[应用标识](apps/android/gradle.properties) `dev.narrafork.connector`（调试版追加 `.debug`），同一构建类型不能并装。更换引擎不会自动迁移网站登录；当前 baseline 也不会接管旧 `dev.narrafork.connector.embedded.debug` 的数据。不同 CI 运行的开发签名可能不同。若需卸载重装，先保存未提交的内容，卸载会清除本机数据。

Windows x64 / ARM64 另有 `standalone` 和 `standalone-baseline`：用于操控本机 NF；后者只增加同架构的离线 WebView2 安装材料。**两档均不内置 NF 服务端**，WebView2 的离线安装不等于已经准备好本机服务端。普通版的 `standard` / `baseline` 共用 `app.narrafork.connector`；Standalone 两档共用 `app.narrafork.connector.standalone`，与普通版可并装，安装目录、应用数据、通知和本机凭据互不串用；同一产品的两档会互相升级替换。

Windows 的 `-shell-unsigned.exe` 是检查任务产出的裸 EXE，不是安装器，也不内置或安装引擎，需要已有的 WebView2 Evergreen（132 或更高版本）；工件名区分 `standard` / `standalone`，x64 两版均运行离线宿主测试。`-installer-unsigned.exe` 才是安装器。Windows 四档安装器和鸿蒙 `-app-unsigned.hap` 仅在受保护的默认分支推送、且隔离构建机与对应审核材料就绪时构建；Windows 每档均需独立审核的 NSIS 组件策略。它们仍是未签名开发预览，不代表正式签名或真机验收通过；HAP 不能直接安装到设备。各组合见[分发矩阵](distribution-matrix.json)。

### Windows Standalone（尝试版）

Standalone 沿用同一个 Connector Manager、WebView2 标签、分栏、下载中心和设置界面，只管理一个本机 NarraFork 服务。首次打开可选择 GitHub 或官方更新源；宿主按 Windows 原生架构获取完整程序，校验发布元数据、SHA-256/SHA-512 和 PE 架构后启动。兼容初装版本可能是 Beta，界面会明确标注。下载取消或校验失败不会执行不完整程序；目前尚未实现断点续传，重试会重新获取完整包。官方源缺少完整包时须由用户主动改选源，不会自动跨源回退。摘要依赖 HTTPS 发行源，不是独立发布者签名。

首次启动先在 Windows 对话框选择数据目录。直接使用默认目录会沿用 `%USERPROFILE%\.narrafork\.connector`，也可以选择其他本机文件夹，例如选择 `D:\NF` 后数据保存在 `D:\NF\.connector`。选择自己的可写目录，其中的 `.connector` 须为空或尚未创建。取消初始化会退出，下次启动可重新选择。已有默认数据的安装会直接沿用原目录，不迁移数据。

自定义位置记录在 `%USERPROFILE%\.narrafork\.connector-location.json`，下次启动会核对目标目录中的 `.profile-id`。如果磁盘离线或目录被替换，程序会停止启动，请恢复原盘符和对应的数据目录再重试。备份时保留位置记录和整个 `.connector` 目录。

所选目录下的 `.connector` 包含服务程序 `runtime/versions`、服务的 `NARRAFORK_HOME` 目录 `server-data`、Connector 数据和 WebView 分区 `client`，以及默认项目和终端工作目录 `workspaces`。用户明确选择的外部项目以及系统运行时可能仍使用其它路径。

默认 HTTP、`127.0.0.1:7778`，端口占用时显示并保存服务的实际端口。可停止服务后选择 `0.0.0.0` / `::` 监听内网，并复制宿主列出的本机和内网地址；不会自动开放防火墙。尝试版监督器暂只支持本机 HTTP，不跳过 TLS 证书验证或静默关闭原站已配置的 TLS。本机连接固定直连，模型和出站代理仍在 NarraFork Web 中配置；连接器设置只有一份，不提供全局与单服务覆盖切换。

关闭窗口默认收至托盘并保留服务；托盘完全退出先请求服务优雅关闭，再确认整个受管进程树退出。迁移、更新或连接状态不明时不自动判为无人访问；可继续等待，或在原生提示中明确强制退出。NarraFork 的终端和 Web“更新”仍使用原页面，Connector 会重新确认更新后的程序、进程与端口并保存冷启动记录；中断更新有未确认的目标时不会盲目退回旧程序。

在配置好的 Windows 构建环境、`apps/windows/shell` 目录中使用现有 Tauri 流程：

```powershell
cargo tauri build --features standalone --config tauri.standalone.conf.json -- --locked
# 同一应用身份，附带离线 WebView2 安装材料；仍需首启获取服务程序
cargo tauri build --features standalone --config tauri.standalone-baseline.conf.json -- --locked
```

功能代码和发行矩阵已接入；本机交叉类型检查不等于普通权限 Windows 的启停、自更新、NSIS 安装及卸载验收，正式发行签名也尚未验收。未签名 CI 工件仍不能当作正式发行包。

## 连接第一台服务器

1. 在「工作台」或「服务器」选择「添加服务器」，填写名称和**完整挂载地址**。例如，站点部署在 `https://nf.example/team/`，就保留 `/team/`，不要填某个会话的分享链接。优先用 HTTPS；HTTP 也支持，但会明文传输登录信息和业务内容。本机及明确的内网 IP 不重复显示 HTTP 警告；域名不靠 DNS 猜测，仍然提示。
2. 保存后，选中这条记录并连接。保存地址不会替你登录；可以再添加并连接其他 NF。改显示名不改变该服的登录分区。
3. 按用途选择入口：**要工作**，选「打开原页」，在原站完成登录；**只看历史和提醒**，选原生身份验证，让该 NF 确认账号和访问权限。两种入口不自动共享登录凭据。若提示已选另一种登录方式，先退出**这台 NF 的账号**再切换，不必动其他服务器。

服务器列表分别显示连接选择、登录方式、当前核验结果和最近成功核验时间。历史账号与时间戳不代表仍在线；离线、MFA、核验失效和身份冲突会单独提示。原站网页登录尚无可信的状态交接时明确显示「状态待核验」，不会读取或复制原页凭据，关窗仍保留原有网站数据。

「通知与声音」提供本机系统通知总开关、单服务器开关以及大纲和计划分类。新安装总开关默认关闭，关闭通知不清空收件箱或登出账号。Windows 和 Android 可为当前已核验账号单独开启通知内同意：服务器必须提供条件审批能力，按钮分别为「同意变更」「同意计划」「按草稿执行」。点击后重新核对本人、权限和当时显示的版本，再单次提交；内容变化或结果不明不会自动重发。「按草稿执行」会启动工作但不锁定计划。旧服务只有查看；锁屏、退出账号和关闭开关均作废旧按钮。

| 离开时怎么选 | 对本机数据的影响 |
| --- | --- |
| 关页或断开连接 | 保留记录和已落盘的网站登录数据，不主动登出；未提交的表单或草稿不保证恢复。 |
| 退出此账号 | 保留服务器地址与设置，清理该服的网站分区、凭据和私有数据。不等于撤销服务器上所有设备的会话。 |
| 移除服务器 | 完成本服清理后再删除记录，不影响其他 NF。若显示「待清理」，关闭本服窗口再重试，不要手工删除整个配置目录。 |

### 窗口、网络与后台

桌面工作台使用固定导航管理工作区、服务器和设置。设置按「外观」「连接与代理」「窗口与网页」「同步与跟踪」「通知与声音」「隐私与存储」「关于与维护」分类；窄屏下先选分类再查看设置。常用开关保留在主区，逐项快捷键、事件音效、同步条件与容量、缓存配额与保留期等放入可搜索的「高级设置」。搜索结果可直接定位当前作用范围的具体项目，并展开匹配的高级项；返回分类或同范围设置会保留必要的查询、展开、焦点和滚动上下文。切换服务器、身份或锁屏不复用上一范围的内容。可从服务器行直接进入该 NF 的设置，在「隐私与存储」进入既有公共资源用量和清理页面。全机代理与单服覆盖保持不同作用范围，不会混成一个可编辑表单。

常用布尔和选择项修改后直接保存，不再先点编辑或再点保存。本机开关可单独恢复内置默认；单服选择项保留「继承／开启／关闭」或明确值，继承只删除覆盖，不复制上级值。除音量外的数值和快捷键仍需校验后明确保存；代理、清理和旧版实时连接保持独立提交或确认。改子项只保留该偏好，不会自动开启后台、缓存或声音。

已有Windows音效的主音量和事件音量使用行内滑杆，显示百分比与当前来源；拖动和连续按键只更新预览，操作结束且有净变化时才保存本项。默认/继承用独立按钮恢复，0%是明确音量值，不等于继承。取消或未改变数值不会重放失败草稿；需主动应用或更正草稿。调高音量不自动解除总静音、开启声音或播放试听。

保存时保留详情和原有效值，成功后回显核心确认的实际值与来源。版本冲突或结果不明时只重新读取同一范围，不自动重放；非敏感草稿可核对后主动应用或丢弃，代理账号密码不进入这些草稿。主题等全局偏好的确认与旧设置视图分离，迟到回复不能覆盖较新版本。

轻动效只用于主动导航、展开和保存确认，不在读取、错误或锁屏时重播。启用应用「减少动画」或系统减少动效时立即完成，状态文字与键盘焦点不等待动画；鸿蒙沿用系统控件反馈，不添加自定义动效。

- **网页加载：** 在「本机设置 → 窗口与网页」配置，两项默认关闭。自动预加载只处理已连接、已选择网页登录、尚未打开的原页。首次仍须手动打开；预加载不启用通知或音效，打开时复用已准备好的页面。
- **后台渲染：** 可选「关闭」「仅当前查看页面」或「所有已打开页面」。关闭时，隐藏的原页可被引擎暂停，但不会因此关页。切回原页会复用同一网页和站内路由；系统回收进程或渲染器后不保证恢复。锁屏、断开连接或退出账号仍会撤销页面。
- **Windows：** 原页可在主窗口标签、左右窗格或独立窗口之间切换。再次从管理页打开同一服务器，优先回到已有网页。「关闭最后一个窗口时」统一选择每次询问、退出应用或留在托盘；留在托盘只隐藏窗口，不关闭已打开的页面，网页渲染和原生同步仍按各自设置运行。手动恢复布局不再另设总开关，但仍需空工作区、有效身份、可用窗格数量和匹配的布局版本。
- **Android：** 普通切换应用保留页面和最近任务预览，不再为网页渲染启动常驻前台服务。原生消息同步和系统通知不依赖网页。已授权的账号可在进程可运行时同步，系统也能安排有时限的补同步；冷启动需要已开启「启动时恢复已选服务器」、可用的原生登录和后台同步授权。系统冻结、锁屏或回收后不保证实时到达。两版使用相同的设置和阅读器，桌面快捷键与托盘不适用；并排窗格与布局恢复取决于实际引擎和屏幕能力。
- **HarmonyOS：** 提供按核心实际设置生效的通知总开关、单服分类与主动系统授权；当前只在前台、解锁且账号已核验时投递静默摘要，点击进入收件箱，不提供未经真机验证的同意按钮。前台跟踪、主题语言、代理与缓存功能继续保留，不提供无效的网页或原生消息后台开关。未能读取充电状态时，旧的「仅充电」覆盖可能阻止自动跟踪；只在检测到已开启的本机覆盖时提供明确的单项恢复，不自动清除，仍保留旧版实时连接的独立许可。
- **代理：** 在全局网络设置选择直连、HTTP 或 SOCKS5。填写代理主机和端口；需要认证时另填账号和密码。凭据会加密保存在本机，设置页只显示保存状态；同一代理留空可保留已保存凭据，也可以明确清除。HTTP 代理使用 Basic 认证，SOCKS5 认证用于原生连接。
- **代理生效：** 保存后须**完全退出并重启应用**，才对本机各 NF 生效。共享核心的 HTTP、HTTPS、WS 和 WSS 使用生效配置；代理不可达或认证失败会报告连接错误，不会自动改成直连，HTTPS 证书错误也不会降级成 HTTP。Windows 原页支持 HTTP Basic 代理认证；Windows 原页使用 SOCKS5 时需要免认证代理；Android 标准版原页需要直连或支持代理覆盖的 WebView 搭配免认证代理；Android baseline 支持 HTTP Basic 和 SOCKS5 认证。
- **只读同步：** 前台默认发现运行、等待和已完成未读的叙述者，可全局或按服关闭。只在已选、已核验、授权仍有效并符合网络、电量与容量设置时准备最近消息。阅读器中的「已完成未读」只列出可立即展示的会话；预取不标已读，不发送消息。后台总开关默认关闭，正文、旧版实时连接和离线保存各自受限。离线租期默认 15 分钟，普通读权不等于离线保存许可。
- **Windows 和 Android 通知：** 可按类别设置完成、等待处理（含问题、计划、大纲）和聊天提醒。开启系统权限不等于允许审批。在「通知与声音」另行开启普通权限快捷操作后，只有能在线复核、绑定明确且使用 HTTPS 的受支持单条请求才能在通知中同意或拒绝；锁定、失效、需输入或无法确认版本的事项须打开查看，结果不明时不会自动重发。

当前设置只列出已接通的功能：Git／计划任务后台摘要、公共资源预取、资源加速与可调公共预算、索引重建、知识审核系统提醒均不再提供。原站功能不受影响，网页预加载、已有缓存的用量与清理仍保留。旧设置值继续兼容读取；「重置可用覆盖」只以一次带版本号的补丁清除确认清单中的可编辑项目。本机范围恢复内置默认，单服范围恢复继承本机值；取消、范围/身份/版本变化不提交，隐藏、未知、只读或未列入确认的覆盖不改。重置不清除代理、登录、网站数据或执行缓存擦除，新的缓存配额与保留期仍正常生效。

Connector已取消免打扰时段设置及其提醒/声音限制。旧的quiet配置仍兼容读取，不自动清除，也不会进入通用重置清单；它们不再压制提醒。操作系统自身的免打扰和通知权限、锁屏、账号核验及显式静音规则不受影响。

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
python3 -B -m unittest discover -s tools/tests -p 'test_*.py'
python3 -B apps/harmony/scripts/check-host-source.py
python3 -B tools/release/routes.py check
python3 -B -m unittest discover -s tools/release -p 'test_*.py'
```

设置回归同时核对共享策略清单、三端能力与主区/高级/合并/退役分类、显式 `false` 与继承、选择性重置、延迟/冲突/换范围及减少动效；音量还覆盖手势结束、取消、净变化、失败草稿与原生范围，免打扰覆盖旧值重开兼容及不再抑制提醒。Android 的[宿主JVM检查](apps/android/tests/check-host.py)需要本机JDK与测试库；鸿蒙Bun模型和源码接线检查不需要SDK，但两者都不等于设备验收。在装有Playwright和Chromium/Edge的机器上可运行[离线浏览器走查](apps/ui/tests/browser_walk.py)，使用本地预览与合成核心，不访问真实NF或凭据；缺少这些依赖时应明确标为未运行，不能用源码检查代替。

原页连续性复验：测试服务器先选过网页登录。关闭原页并断开，分别关闭和开启预加载再连接，核对仅开启时预载一次，期间无网页通知、音效或新窗口。打开后进入非默认路由并输入无敏感信息的草稿；分别用三档后台渲染切换标签、Windows 最小化／托盘或 Android Home，再回来核对路由、输入及顶层导航次数。最后用主动关闭、断开或锁屏验证页面会撤销。后台模式受引擎和系统限制，不保证持续出帧。

在带 WebView2 的 Windows 交互桌面运行原生暖页测试：

```sh
cargo test --locked --manifest-path apps/windows/shell/Cargo.toml warm_document_is_muted_before_navigation_and_promotes_without_reloading -- --ignored --test-threads=1
```

Android 的 [WebView 连续性宿主检查](apps/android/tests/web-continuity/run.py) 与 [Gecko 仪器测试入口](apps/android/tests/run-embedded-smoke.py) 各有不同的 JVM、SDK 或设备依赖。桌面 UI 单测和模拟收据不能替代这些设备回归。

反馈问题时请附平台、架构、客户端变体、Web 引擎版本、复现步骤及错误提示；不要附密码、令牌、Cookie、分享链接或私人会话正文。
