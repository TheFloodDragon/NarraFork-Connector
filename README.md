# NarraFork Connector

在一台设备上连接多台 NarraFork，每台服务器保留一个账号。在线工作仍在服务器自己的网页里完成；连接器负责选服、隔离网站数据、组织窗口，以及在获得授权时提供只读历史和提醒。不需要在 NF 上装插件，也不需要再部署一套服务器。

**当前是开发预览，不是三端签名正式版。** Windows、Android、商业 HarmonyOS 使用各自的原生工程和同一套 Rust 核心。能编译、能在某台设备运行、通过完整产品验收，是三件不同的事。见下方[支持范围](#支持范围)和[验收入口](#验证与发布)。

**0.2.1 增加 Android 9 安装兼容覆盖。** 通用 APK 包含 ARM32、ARM64 和 x86_64 的完整 Rust/JNI，21,142,388 字节。相同产物已在 Android 9（API 28）x86_64 模拟器完成普通安装、28 项真实核心/界面检查及同签名重装。修复了旧系统文件 API 的保护边界，验证了返回键。用户未提供机型和安装错误，尚不能确认其原故障根因或 ARM 真机结果；完整范围见 [Android 9 验证回执](evidence/android9-install.json)。

上一轮 0.2.0 新增 **HTTP 连接、无认证 HTTP/SOCKS5 代理和网络/阅读器性能优化**。共享核心 **239/239**、Android JVM **41/41**、桌面界面 **72/72**、鸿蒙模型 **75/75** 已通过。完整 **0.2.0 Android APK** 已由 Actions 构建并独立验签，包体 **8,379,188 字节（7.99 MiB）**，较上一版缩小 **49.49%**；综合 CI 的 Android、Linux 与 Windows x64/ARM64 构建全部通过；Windows x64 原生测试 **45 通过、9 项交互/凭据库测试跳过**。具体命令、源码提交和验证范围见[本轮验证记录](evidence/network-performance-followup.json)。

上一轮桌面修复通过 Windows 原生壳测试 **49/49**（含真实 WebView2 用例）、管理界面测试 **63/63** 和 Edge 离线走查；共享核心 **206/206** 为该轮基线。新 Windows x64 开发产物位于 `artifacts/windows/shell-gnu-x64-addf38d/`，EXE 为 **13,342,208 字节**；`connector-windows.exe` 与 `WebView2Loader.dll` 需保持同目录，运行前需要兼容的 WebView2。完整哈希、构建来源和验证范围见[本轮回执](evidence/windows-desktop-followup.json)。

产物不在 Git 中，原 `artifacts/windows/shell-gnu-x64/` 及[初版构建回执](apps/windows/shell/tests/server-x64-receipt.json)保留用于对照。新 EXE 仍是未签名开发版，不是安装器；普通用户净机安装、真实账号和通知冷启动尚未验收。已接入的 Laptop 当前运行于提权的非交互 Session 0，预检脚本被该机执行策略拒绝，未启动应用、未更改策略，不计作普通用户测试通过。

桌面「设置（本机默认值） → 诊断与关于 → 导出诊断摘要」仅在本人点击后读取固定计数，不会上传。摘要不含服务器地址、显示名、账号、路径、凭据或消息。详细结果见[开发验证清单](evidence/engineering-preview.json)。

## 第一次连接

1. 打开「工作台」或「服务器」，点「添加服务器」，填写名称和 **HTTP 或 HTTPS 挂载地址**。例如：`https://nf.example/work/`，或可信内网中的 `http://192.168.1.10:3000/work/`。如果服务器部署在子目录，不要只填域名；不要粘贴含密码、分享密钥、回调参数的地址。HTTP 会明文传输账号和业务内容；HTTPS 证书出错不会自动改用 HTTP。
2. 保存只会新增本地记录，不会立即登录。选中这台 NF，再选「打开在线原页」。名称不属于服务器身份，改名不会丢登录；重复添加等价地址会定位到同一条记录。
3. 在原站完成登录、MFA、通行密钥或组织的身份验证。具体流程取决于站点和系统 Web 引擎。首次使用先核对证书、站点名称和挂载目录；内网私有 CA 应由管理员按平台信任流程配置。
4. 再添加另一台服务器时，可只连接其中一台，也可同时连接。在支持的桌面宿主里，可把两台 NF 放到不同窗格。当前窗格所属实例与地址是判断操作目标的依据。

**原页登录和原生只读验证有什么不同？** 前者用于编辑、终端、Git、插件等完整业务；后者用该 NF 自己的 `/me` 核实账号，再取得允许的只读窗口。没有经过验证的顶层文档交接时，二者不会共享 token，也不能在同一 NF 上分别登录两个不同的人。看到“正在使用另一种登录方式”，请继续用原方式，或先**明确退出本服**再切换。不要用清缓存代替退出。记住密码必须是当前登录者的单独决定，不会因为打开了后台同步而自动开启。

### HTTP 与代理

HTTP、HTTPS 的同名服务器分别保存身份和网站分区。HTTP 默认端口是 80，HTTPS 是 443；填写服务器实际使用的协议和端口。网页的混合内容、站点权限与安全上下文限制仍由系统 Web 引擎执行，某些只允许安全上下文的网页功能在 HTTP 下可能不可用。

在「设置（本机默认值） → 连接与代理」选择以下模式：

| 模式 | 填写内容 | 作用 |
| --- | --- | --- |
| 直连 | 无 | 直接连接服务器，不读取系统或环境变量代理。 |
| HTTP 代理 | 主机、端口，例如 `127.0.0.1`、`7890` | HTTP 请求经代理转发，HTTPS 经 CONNECT 建立隧道后仍验证目标服务器证书。 |
| SOCKS5 代理 | 主机、端口，例如 `127.0.0.1`、`1080` | 由代理连接目标并解析目标域名。 |

只填写主机/IP 与端口，不粘贴完整 URL、用户名或密码；当前支持**无认证代理**，不支持 PAC 和自定义绕过列表。IPv6 主机可填 `::1`。手机上的 `127.0.0.1` 指手机本身；代理在电脑上时应填写手机能访问的电脑局域网地址。

**保存后完全退出并重新启动应用才生效。** 界面分别显示已保存与当前生效配置。代理作用于该设备上的所有 NF；Android/Windows 原网页与共享核心的 HTTP、HTTPS、WS、WSS 使用同一份启动配置。代理不可达会报告连接错误，不自动改用直连。HTTP 代理上的 WS 使用 CONNECT，代理需要允许目标端口。Android 的 WebView provider 必须支持代理覆盖；能力不足或设置失败时，原网页保持关闭并提示原因。鸿蒙原生请求共用此配置，ArkWeb 原页仍受现有分区门禁限制。

Android 的「保存公开附件」使用单独的系统下载引擎，目前仅在直连且系统未配置代理时可用。手动代理下该入口会明确提示暂不支持，避免文件绕过已选代理。原网页加载、原生验证和只读同步均走已配置的代理。

### Android 网页续载与预加载（开发版本）

在手机解锁并联网时，从「打开原页」进入网站，再按 Home 或切到别的应用；已获后台运行资格的网页会保留同一文档并继续请求。回到任务不需要再点刷新。要停止，在网页里关闭，或从「网页任务」通知选择「关闭所有当前网页」。此功能与原生只读消息的后台同步开关无关。

要先加载、稍后看：连接服务器，打开它的管理菜单，选「预加载网页」。仍留在原界面，之后选「打开预加载网页」即可接管；不再需要时选「取消预加载」。特别版仍只容纳一个网站，不会为了预载第二台服务器关掉当前网页。「启动时预加载这台服务器」只记住一台；启动后它必须已连接、仍是原账号分区且已选定网页登录方式。自动预载不会替一个新账号占用登录方式。

后台续载需要允许应用通知并启用「网页任务」通知类别。系统不允许启动该服务时，手动打开只能在前台使用，预加载会提示未启动。锁屏、断开服务器、退出账号、移除或清理、关闭任务和失去有效网络时都会停止相应任务；强停、系统回收或网站自行暂停后不保证继续。连接器不自动重放表单，也不会为了持续运行申请唤醒锁或电池豁免。

此前的 0.2.1 和 0.3.0-engine 安装回执仅对应原构建，不包含此处的续载与预加载改动。

### 我关掉窗口后会怎样？

Windows 把关标签、最小化、断开与退出分开处理。普通最小化可从任务栏恢复；关闭最后一个窗口时可选留在托盘或完全退出。在「设置（本机默认值） → 工作区与快捷键」调整是否询问和默认选择。**关闭窗口后仍在后台运行默认关闭**。常驻只保留进程，不会为任意 NF 开启原生同步；同步还需要该 NF 已连接、授权有效，并且后台策略允许。托盘菜单可以恢复主窗、打开下载中心、暂停同步或完全退出。

| 操作 | 留下什么 | 需要注意 |
| --- | --- | --- |
| 关最后一个窗格、断开或退出应用 | 服务器记录、原有持久分区、网站已经落盘的 Cookie 和 `localStorage` | 不主动登出。服务器仍认可原会话时才能免登录；网页内存、`sessionStorage` 和未提交草稿不保证跨进程恢复。 |
| 清公共资源，或清私有阅读记录 | 服务器、网页登录和网站存储 | 两个缓存分别管理。另一个 NF 的数据不受影响。 |
| 退出本服账号 | 本服地址、显示名和实例设置 | 本机先记录退出并停用旧身份，再清网站分区、凭证、私有数据、通知及旧布局。没有网络也能开始本地清理，不等于已在服务器撤销所有设备会话。 |
| 移除服务器 | 其他服务器保持不变 | 完成本服退出清理后才移除记录。重新添加得到新身份和新分区。 |

如果显示「待清理」，先关闭这个 NF 的所有窗口，再重试或重新启动应用。**不要手工复制 profile、复制 token 或删除整个配置目录**。清理回执不匹配时，旧分区会一直保持不可用。

### Windows 原页与下载

在服务器概览展开「选择其他打开方式」后，选择「直接打开（主窗口）」会增加顶部业务标签；「在独立窗口打开」会增加一个 Windows 窗口。也可在设置里为某台 NF 指定「打开原页」的默认方式。切换标签不重载，同 NF 复用其持久网站分区；标签可以分离，独立窗可以从「窗口布局」移回主窗。识别为外站的普通网页链接由系统默认浏览器打开，包含账号交接或分享票据的地址不按普通外链转发。

已核对的大纲、项目团队和设置页面可直接导航到对应挂载。原站的同挂载内嵌文档、沙箱 `srcdoc` 和同源 Worker 可继续加载；连接器不修改网页自己的 CSP 和沙箱规则，也不向这些文档提供文件、命令或凭据接口。未知页面和跨挂载请求仍会被拒绝，网页能加载不等于所有角色操作已验收。

在原页点击“独立窗口”时，已知的同 NF 私有页面会进入新的原生窗格，复用同一网站分区并保留 `opener`。仅受理当前顶层文档的用户手势；子框架、定时器、跨挂载、公开分享、未知路由及 `about:blank` 弹窗仍被拒绝。父页导航或关闭会取消尚未完成的开窗请求，关闭子窗不清除本服登录数据。外部 IdP 回跳仍不属于已验收范围。

原页生成的同源 Blob 可由系统保存对话框选择一个**新文件名**。连接器沿用 WebView2 已有的下载流，在目标目录写随机临时文件；只有下载完成、长度核对通过后才提交为目标文件，不覆盖已有文件。进度窗口支持取消，页面导航或关闭也会取消该下载。保存失败只显示下载错误，原页面继续保持打开；下次成功保存后清除旧提示。

主窗工具栏或托盘中的「下载中心」显示来源 NF、已收字节和保存状态。总量未知时不显示百分比；只有校验并落盘才标记为已保存。关下载中心不取消传输。文件系统下载和存储导出的已识别 NF 票据使用当前生效的代理，只消费一次，不跟随重定向，不自动重试；不支持的响应不能当成成功文件。当前单项上限 1 GiB、时限 30 分钟，这些是保护上限，不是大文件性能实测结果。

## 流畅性与网络性能

共享核心复用 TLS 配置与成功读完的 HTTP 连接，每个服务器最多保留 2 条空闲连接，10 秒未使用即释放。不同挂载、鉴权生命周期和代理配置不会混用连接；取消、断开或撤权会关闭对应传输。登录和 MFA 请求不进入读连接池，发送失败也不自动重放。

Android 阅读器在内容未变时保留原有文本视图、滚动位置和选择；更新时间与授权到期仍单独检查。重复读取合并为当前请求和最后一个待查看窗口，过期回调不能重新显示已遮住的正文。设备状态没有变化时不重复提交，认证恢复减少整页重建。主应用 APK 的 Rust 核心使用 release 优化；开发签名不再意味着原生核心未优化。

本地受控网络测试核验的是复用、取消和代理行为，JVM 测试核验刷新状态机；这些不等同于真机帧率、耗电和内存峰值测量。

## 同步、通知和设置

桌面从左侧「设置」进入本机默认值，也可以从服务器行或详情进「实例设置」。设置按通用与外观、连接与代理、工作区与快捷键、后台同步、通知与声音、存储与缓存、账号与权限、诊断与关于分组，窄屏先显示分类，再进入详情。代理和设备级限制只在本机范围编辑。

- **设置来源可见。** 「此 NF 的设置」显示继承或自定义，可逐项恢复继承。显式设置与全局恰好相同的值也会保留覆盖；同时编辑发生冲突时不会覆盖另一窗口的改动。
- **快捷键在设置里按动作录制。** 默认 `Ctrl+S` 调用受支持的 NF 设置页保存动作，`Ctrl+F` 在叙述者页打开搜索，`Ctrl+Tab` / `Ctrl+Shift+Tab` 切标签，`Ctrl+W` 关当前业务页，`Ctrl+J` 打开下载中心。输入法组字、终端和编辑器保留自己的按键。
- **提醒音效。** 可设置本机总静音、主音量，以及各类事件的音量和音色；试听尊重静音和系统限制。只有页面明确交出提醒音时，Connector 才接管该类声音；旧 NF 网页继续负责自己的声音，不对整个网页静音。

- **首装后台关闭。** 在「全局设置」设默认值，在「此 NF 的设置」可选继承、开启或关闭。恢复继承会跟随后续全局设置。「暂停全部后台」会盖过实例例外，但不删除它们；回到前台的原网页是单独的业务入口。
- **阅读器只读。** 缓存条目附上次确认时间；临时流不当作完整历史。401 冻结当前身份，403/404 或拒订阅遮住相应对象。没有消息与尚未获得授权不是同一个状态。收到 `TOKEN_EXPIRED` 不会在后台猜测原因或反复提交密码。
- **离线不是永久权限。** 加密仓支持系统密钥、租期、配额和撤权。已核对的 A/B 样本无法证明某会话既属本人、又是允许离线保存的普通非共享会话，因此实际适配器保持 `OnlineOnly`。断网后看不到这类正文是预期行为。
- **提醒随进程能力工作。** 无系统权限时仍可用本机收件箱。提醒中只带不透明的本地标识；点击先重新核对服务端目标，无法确认时回收件箱。完全退出、系统回收或系统不允许后台运行时，不承诺即时送达。连接器不会以后台观察代替用户批准、发消息或标记已读。
- **原站负责前端更新。** 本机资源仓能识别同一提交重建的不同前端，并保留旧窗仍在用的版本。目前不接管 WebView/SW 响应，也不为了计算命中率重复预取；没有经过测量的暖缓存收益不作承诺。
- **旧式实时连接默认需另行同意。** 某些部署要求在 WSS 握手查询中传递令牌。连接器不记录握手查询，但部署方的服务或反向代理可能记录；不接受这种风险时保留授权的只读历史或原页，不启用此增强。
- **打开域开关不代表服务端具备该能力。** 当前没有能证明不触发副作用的后台 Git 或计划任务读路径时，这些域不发业务请求；详情继续在原页由用户主动查看。通知操作默认查看，没有在线权限回执不会执行写操作。

## 支持范围

| 平台 | 工程与前提 | 已知边界 |
| --- | --- | --- |
| Windows x64 / ARM64 | Tauri 2 本地管理界面 + 原生 WebView2；每个 NF 有独立持久用户数据目录。正式安装按 CPU 分包。 | x64 的 Server/RDP 合成引擎试验不代表普通用户 Win11；ARM64、真实 A/B 会话、安装升级及系统通知须各自验收。原页未经在线身份交接时，不会恢复私人布局。 |
| Android 普通版：armeabi-v7a / arm64-v8a / x86_64 | Kotlin + AndroidX WebKit + JNI；minSdk 26；需要 WebView provider 真正支持 `MULTI_PROFILE`，不要求 GMS。 | 不支持分区的 provider 不会回退到共享存储。安全交付不了的 Blob 或下载不会通过第二次请求“补取”票据。已由 Actions 生成开发签名 APK；不同 provider 及真机前后台验收待做。 |
| Android baseline 兼容版：armeabi-v7a / arm64-v8a / x86_64 | 标准宿主源码、Rust/JNI 与 CMake 输入共用；构建时加入 GeckoView 161、浏览进程和许可资源；minSdk 26。与标准版使用同一 `dev.narrafork.connector` applicationId。 | 旧 embedded.debug 包的 API28 回执是历史产物，不代表新身份的升级/迁移验收。baseline 与标准版不能并装；新版本首次使用需按实际签名与应用数据迁移策略处理。首版单网页窗，弹窗、外部身份提供者和网页文件选择/下载暂不支持；ARM32 引擎仅 4 KiB 页。 |
| 商业 HarmonyOS 7 arm64 | ArkUI、N-API、系统安全存储和通知适配；匹配商业 SDK 26、OHOS Rust 目标。 | 缺商业 SDK、正式 profile 和真机证据。**正式宿主未启用远程 ArkWeb 原页**：应用分身、隐私窗口或两个 controller 不能证明每个 NF 有独占、可恢复、可独立清除的分区。不会改用共享网站数据，也不会把系统浏览器记为壳内通过。 |

没有在本仓提供可冒充正式签发的 APK/HAP、私钥、生产账号、Chromium 或 NarraFork 服务端。Windows 标准包使用已有兼容 WebView2，或经同意通过微软引导器安装。不能访问公网时，选**同架构的 Baseline 离线套件**：验证发行签名、解压并运行其中唯一的 `-baseline.exe`。它内含微软签名的完整运行时和 Loader，无须先手工安装引擎。当前最低 WebView2 为 132；能离线安装不意味着兼容 Windows 7/8，亦不意味着离线可访问 NF 服务器。具体系统 build、架构和安装升级结果以该发行版实测矩阵为准。

## 从源码运行

以下命令从仓库根目录执行。工具版本由[工作区清单](Cargo.toml)、[Rust 工具链](rust-toolchain.toml)、各平台锁文件及构建脚本决定。普通开发者不需要商业 SDK 或发行签名就能运行共享测试。无需启动 Node、HTTP 代理或本地 NF 实例。

### 共享核心与桌面

准备锁定版本的 Rust、平台链接器和 C 编译器（SQLite 与 TLS 的本地依赖需要它们）。

```sh
cargo test --locked --workspace
cargo run --locked -p connector-probe-core --bin connector-probe -- fixtures/protocol/a-tree.json
```

协议探针只读匿名夹具，输出分类和数量，不读生产访问日志。`0` 表示已分类（包括未知或降级），`1` 是 I/O 错误，`2` 是输入或用法错误。更多异常例见[协议夹具](fixtures/protocol)。

在已配置 Rust MSVC、Visual Studio C++ Build Tools、Windows SDK 和 WebView2 的开发机上：

```powershell
cargo run --locked --manifest-path apps/windows/shell/Cargo.toml
```

这会启动正式桌面宿主，不是安装器。桌面壳有独立 [Cargo 锁](apps/windows/shell/Cargo.lock)，不会把 Tauri 引入 Android/鸿蒙。只想看界面，可用浏览器打开[本地管理页](apps/ui/index.html)；预览模式不访问 NF、不保存业务连接，不能用于功能验收。开发机不具备 MSVC 时，可查看[工作区专用 Rust 工具](tools/m0/rust_gnu_workspace.py)与[LLVM-MinGW 工具](tools/m0/llvm_mingw_workspace.py)。安装到 `.m0-tools` 后，在 Git Bash 用 `bash tools/m0/with-windows-gnu.sh cargo test --workspace --locked`；这不是 MSVC 发行验证。

### Android

需要 JDK 17、已获许可的 Android SDK 36、Build Tools 36.0.0、NDK 30.0.16248370、CMake 3.22.1 和 Rust 的 Android 三个目标。Android Studio 可打开 [Android 工程](apps/android/settings.gradle.kts)。命令行：

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
./apps/android/gradlew -p apps/android :app:testDebugUnitTest :app:assembleDebug
./apps/android/gradlew -p apps/android :probe:assembleDebug
```

Windows PowerShell 使用 `apps/android/gradlew.bat`。`:app` 是客户端，`:probe` 是独立、只使用本地夹具的诊断包。调试 APK 的预期位置是 `apps/android/app/build/outputs/apk/debug/app-debug.apk`；构建失败时不要使用旧文件。正式构建需要已审核许可清单并独立签发，见[构建配置](apps/android/app/build.gradle.kts)。收到证书或分区能力错误时，不要关闭证书检查或打开混合内容。

默认构建同时包含 `armeabi-v7a`（32 位 ARM）、`arm64-v8a` 和 `x86_64` 的完整 Rust/JNI 库。只需要某一架构时可传 `-PnfAbis=arm64-v8a`；请同时安装对应 Rust target，不能只复制 JNI 外壳。最低系统为 Android 8.0（API 26），Android 9 是 API 28。

提交触发的 [CI 工作流](.github/workflows/ci.yml)并行运行全量测试和平台/版本构建。Android standard 与 baseline 按 ABI 上传开发签名 APK；这些 APK 不代表发行签名或真机/API 28 验收。旧 Android 9 安装回执仍保留为对应历史包的证据。
模拟器使用托管环境已获许可的 SDK；脚本不接受许可、不接触物理设备。

CI 工件名包含平台、版本、变体和架构，随 APK 提供配套测试包及校验记录。Android standard 与 baseline 都使用 `dev.narrafork.connector`（debug 追加 `.debug`），不能并装。跨版覆盖与数据迁移尚未验收，两个浏览引擎的站点数据不会自动互转；如需换版，先在原版处理未提交内容及登录状态，再决定是否干净安装。历史 [Android 9 回执](evidence/android9-install.json)、[0.1.0](evidence/android-actions-build.json) 和 [0.2.0](evidence/network-performance-followup.json)仍只适用于各自旧产物。

**0.2.1 与之前交付的 0.2.0、0.1.0 开发签名不同，不能直接覆盖安装。** GitHub 托管构建生成的调试密钥没有跨运行固定；若选择卸载旧版再安装，本机设置、网站登录数据和阅读缓存会被删除。请先处理未提交内容并记录需要重新添加的服务器；这不等于删除服务器上的会话数据。正式稳定升级仍需维护者提供并持续保管同一签名密钥。

### Android 内置引擎特别版

**0.3.0-engine 已通过 Android 9 的完整引擎验收：17 项场景、19 次浏览进程冷启、55 个验证步骤。** 同源服务器存储隔离、Cookie/localStorage/IndexedDB 重开保留、独立缓存、只清本服，以及 HTTP/SOCKS5、WebSocket 与断代理无直连均有真实网页和代理端计数。运行的是 x86_64 模拟器；ARM 两包完成编译、完整引擎字节审计和验签，不冒充 ARM 真机结果。详情见[特别版验证回执](evidence/android-embedded-engine.json)。

系统 WebView 不支持独立持久分区或统一网络设置时，可构建 **NarraFork baseline 兼容版**。它复用标准宿主、业务源码和 Rust/JNI，在构建时加入 Mozilla GeckoView `161.0.20261130185826` 的引擎、资源与浏览宿主。Android baseline 与标准版共用 `dev.narrafork.connector` applicationId，不能并装；不会安装 Firefox、更换系统 provider，也不需要 root 或首启下载引擎。既有 `dev.narrafork.connector.embedded.debug` 包是历史身份，不会被新包自动接管。

特别版使用相同的连接管理、原生验证、阅读器和代理设置。一次打开一个服务器网页，在关闭该网页的独立浏览进程后再切换；每个服务器有独占的持久 profile 与缓存目录，包括同源不同挂载。关页保留已经写入的 Cookie、localStorage 和 IndexedDB；退出本服会等待浏览进程结束后只清对应目录，失败保持“待清理”。没有可靠交接的弹窗、外部身份提供者、网页文件选择与下载暂不支持，界面会明确提示。

设置中的直连、无认证 HTTP/SOCKS5 配置来自共享核心的 `activeProxy`。每次打开网页前都会核对引擎的实际偏好和随包请求规则。TLS 校验、挂载边界、Android 沙箱和权限仍然有效；内置引擎不等于绕过操作系统。网络验收针对普通页面的文档、子资源、fetch、WebSocket 和代理失败行为，不宣称是全进程 VPN 或全设备流量接管。

特别版按架构分发，避免手机同时携带三套完整引擎：

| 文件标识 | 设备架构 | 引擎页大小 |
| --- | --- | --- |
| `arm64`（211.2 MB） | 64 位 ARM（`arm64-v8a`） | 全部原生库校验 16 KiB。 |
| `armv7`（168.6 MB） | 32 位 ARM（`armeabi-v7a`） | Mozilla 的 ARM32 引擎为 4 KiB，不能声称支持 16 KiB。 |
| `x86_64`（231.5 MB） | 64 位 x86 设备或模拟器 | 全部原生库校验 16 KiB；Android 9 行为验收使用此架构。 |

Baseline 编译另需 SDK `37.2`；最低运行系统仍为 API 26。标准版不解析 GeckoView 依赖，baseline 仍复用标准版业务源码与 Rust/JNI：

```sh
./apps/android/gradlew -p apps/android -PnfEmbedded=true -PnfAbis=arm64-v8a :embedded:assembleDebug
```

统一 CI workflow 会逐 ABI 构建 baseline APK，并核对官方 AAR 字节、原生库、`omni.ja`、许可和统一包名。当前提交 workflow 只执行自动化构建与代码测试，不再提供独立 Android 9 设备验收门禁；此前 `0.3.0-engine` 的 API28 结果只适用于历史 embedded 包身份。

在“设置 → 内置引擎与许可”可离线查看引擎来源、MPL-2.0 和更新说明。[引擎锁定清单](apps/android/embedded/engine-lock.json)记录官方来源、完整源代码修订、校验和与更新步骤。引擎安全补丁由新 baseline APK 提供，不能依赖系统 WebView 更新。standard 与 baseline 使用相同 applicationId；从旧 embedded.debug 身份切换不会自动搬运数据，开发签名也不构成稳定的商店升级身份。不同 ABI 包应按设备选择；CI 的跨 runner 开发签名不保证相互覆盖安装。

### 商业鸿蒙

安装匹配的商业 DevEco 套件、Rust 目标和应用身份，在受控构建机设置 `DEVECO_SDK_HOME` 并审核该套件生成的 OHPM 锁。先检查环境：

```powershell
./apps/harmony/scripts/build-hap.ps1 -Mode Preflight
```

检查通过后再按[构建脚本](apps/harmony/scripts/build-hap.ps1)运行 `Unsigned` 或受控的 `Signed`。预检不会生成 HAP，不会安装应用，也不会获取签名凭据。源码检查 `python apps/harmony/scripts/check-host-source.py` 不能替代 ArkTS 商业编译。[鸿蒙证据](apps/harmony/host-evidence.json)将本地模型、桥接测试和未测项分开记录。

## 验证与发布

| 去哪里看 | 用来回答什么 |
| --- | --- |
| [实施与验收计划](CONNECTOR_DELIVERY_PLAN.md) | R1–R9、M0–M6 和 V1–V12 对应什么工作；M7 是另行批准的扩展，并非自动改上游。 |
| [Windows 引擎实测](evidence/windows-m0-server-x64.json) | 使用什么系统/引擎，如何证明同服双窗、冷启和仅清单个 NF；实测包体属于未签名探针。 |
| [路由覆盖](evidence/routes/README.md) | A/B 分别有 148/158 个待核验入口与动作。枚举到一条路由不等于某个角色已在壳内完成操作。 |
| [设备取证说明](evidence/release/USAGE.txt) | 如何保存匿名的安装、计量、网络静止、权限、通知和性能证据；缺失数据保留为空。 |
| [签发运行手册](supply-chain/release-operations.txt) | 如何设置隔离 runner、复核许可、签名、哈希、SBOM、离线运行时和回退，且不把私钥交给仓库。 |

```sh
python -B tools/release/routes.py check
python -B -m unittest discover -s tools/release -p 'test_*.py'
node --test apps/ui/tests/*.test.cjs
```

唯一的 [CI workflow](.github/workflows/ci.yml)在 push 和 PR 上并行执行测试与[构建矩阵](distribution-matrix.json)。Android 两版各构建三种 ABI 的开发签名 APK；Windows x64/ARM64 原生测试和裸 EXE 编译仍在托管 runner 上运行。Windows 两版安装器与 Harmony standard 的未签名 HAP 仅在受保护默认分支 push 且[隔离 runner 和批准输入](supply-chain/release-operations.txt#L35)就绪时构建；未调度的组合在摘要中明确列出。Harmony baseline 不适用，`standalone` 和 `standalone-baseline` 尚未实现，不生成占位包。

CI 只验构建与包结构，不进行正式发行签名、设备验收或 GitHub Release。Android APK 的 API 28 验签也不等同于安装或真实引擎验证。

## 代码从哪里读

从[共享入口](crates/connector-app/src/lib.rs)或[原生 ABI](crates/connector-app/include/nf_connector.h)开始。服务器身份、网络传输、授权阅读、公共资源、后台策略和跨实例布局分别在 [connector-app](crates/connector-app)、[net](crates/net)、[sync](crates/sync)、[assets](crates/assets)、[policy](crates/policy) 和 [layout](crates/layout)。[service](crates/service)把协议、系统密钥和生命周期接在一起。修改一次撤权规则，应当先跑根工作区测试，再在目标平台复测。

反馈时请写明平台、架构、Web 引擎版本、操作步骤和界面错误分类。不要附密码、token、Cookie、完整握手 URL、私人正文、证书私钥或含这些内容的截图。保留与问题对应的退出码或匿名断言，通常比上传整份日志更有帮助。
