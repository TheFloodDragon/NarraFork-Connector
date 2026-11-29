# NarraFork 独立桌面与移动连接器：实施计划

> 评审版 v2。交付物是**实施计划**，不是已构建的客户端。分析基线为当前工作树提交 `5927a82cd14af1e97b393e51c07a059bd3ac6dba`；源码链接相对此文件。新项目独立建仓、构建、签名与发布，不带 Bun 服务端、执行器或本地代理服务器，不从 NarraFork 仓库导入运行时代码。

## 0. 决策和证据等级

| 已由用户选择 | 实施约束 |
|---|---|
| D1：Rust 核心 + 三个薄壳 | Windows：Tauri 2 / WebView2；Android：Kotlin / 系统 WebView；HarmonyOS 7：ArkTS / ArkUI / ArkWeb，交付原生 HAP，不是 APK 转装。 |
| D2：令牌 + 系统安全存储中的账密 | 用户明确勾选后保存。普通密码账号在会话自然到期后可不再输入账密；不许绕过 MFA、通行密钥、IdP 交互、管理员吊销或显式退出。 |
| D3：依靠应用自己的常驻连接接收通知 | 连接是事件来源，本地通知是显示方式。桌面托盘可持有连接；移动端受系统调度，不承诺进程终止后送达。没有默认启用轮询、推送中继或厂商服务。 |
| D4：首版不改 NarraFork | 已部署旧服务可直接接入；缺少某项优化仍可在线使用原 Web 页面。只有实测不能满足明确要求才单列本体提案，逐项批准。 |

**先读结论：**保留完整 Web 前端作为唯一可操作的业务界面；把选服、凭证、窗口、系统通知与带标记的只读消息历史放在连接器中。不要用一份过期尾页假冒服务端的成功响应，也不要把一条后台 WS 当成全库的变更日志。

五份已落盘的代码评审覆盖缺陷、同步、宿主与认证、通知与设置、功能对等；已合并重复项并复查关键调用。第 2 节是代码事实，第 3–8 节是设计和预算，第 9 节是实施与实测门槛。第 11 节列平台一手资料。**查到 API 不等于签名安装、真机性能、目标 IdP、后台资格已经通过**；本轮没有运行真机或生成安装包。

## 1. 用户路径与交付边界

1. 首次打开即进入连接管理。填服务器地址（支持挂载前缀），核对服务器身份后登录，选择是否记住密码。下次打开显示 A、B 等配置；可只连接 A、切换到 B，或显式同时连接多个。保存了 B 不等于可以向 B 发请求。
2. 打开正在工作的叙述者时，如有获准留存的本地记录，立即显示“缓存 · 同步中 · 上次同步时间”。后台校验，在线工作区就绪后原地接续；无内容时显示首次同步，不造空历史。允许翻阅缓存中的消息，而不只是一张截图或最后一句预览。
3. 桌面并排观察多个运行中的会话，在收到通知时打开对应服务器、账号和会话；同一个请求只提醒一次。手机返回前台时先呈现已有记录，再补漏；系统不允许后台送达时明确显示，而不是显示“实时”。
4. 公开分享、终端、编辑器、Git、权限、大纲、知识库、插件、管理页等功能仍由服务器版本决定。连接器增加用法，不改变账号角色、不把服务端工作目录当作手机或电脑的本地路径。服务器重启和连接失败不清空布局。
5. 首版目标是能直连 HTTP(S)/WS(S) 的实例，推荐可信 HTTPS；只可经 NarraFork WebRTC 入口到达的部署可以打开原入口，但直连核心的同步、通知不能据此声称可用。若要求这些部署也有全部增强，应增加有审计的传输适配，而不是换用功能受限的 remote 前端。是否纳入首版见第 12 节。

## 2. 当前 Web 实现：应改进什么，什么不应重写

| 范围 | 从代码得到的结论 | 连接器的改进或取舍 |
|---|---|---|
| 登录与多实例 | Web **已会记住会话令牌**，但一个 origin 只有一个 `narrafork_token`。口令不是令牌；7 天有效期、剩余不足 3 天才滑动续期、登录起最多 30 天。不同标签不等于不同账号配置。[客户端](../frontend/lib/api/client.ts#L19)、[有效期](../shared/session-auth.ts#L62) | 增加多服务器/多账号保险库、独立存储配置和重登状态机，不改服务端期限。 |
| 嵌入与来源 | 现有宿主桥要求被加标记的 iframe 嵌入，验证父窗口与来源；VS Code 已有 SecretStorage。普通版 HTTP、WS 以网页 origin 和挂载前缀为基础；`usePlatform` 表示**服务端**平台。[桥](../frontend/lib/host-bridge.ts#L80)、[VS Code](../vscode-extension/src/token-store.ts#L51)、[WS](../frontend/lib/ws.ts#L41)、[平台](../frontend/hooks/usePlatform.ts#L133) | 顶层加载正常 Web 版。不冒充 VS Code，不放宽 CORS/CSP，不通过修改 UA 假装服务器跑在鸿蒙上。 |
| 启动与资源 | Web 已有 Workbox 和 immutable HTTP 缓存。预缓存保留入口及 modulepreload，懒加载 JS 不全；运行时脚本/样式/Worker 上限 120 项、7 天。非安全上下文失去 SW，不等于所有哈希资源每次重新下载。[构建筛选](../frontend/build/app-shell-precache.ts#L126)、[SW](../frontend/src-sw.ts#L101)、[服务端缓存头](../server/main.ts#L410) | 解决多版本归属、未访问路由首次等待与回收。基线对比浏览器**已有暖缓存**，不把已有功能算成收益。 |
| 更新 | `/api/health` 给出服务端版本与提交，不是前端字节身份证。源码模式可单独重建磁盘上的前端。主界面发现版本变化会按标签页/版本对自动尝试重载；独立窗口有自己的加载守卫。[健康](../server/app.ts#L295)、[提交来源](../server/lib/version.ts#L26)、[磁盘提供](../server/main.ts#L493)、[重载](../frontend/lib/version-refresh.ts#L19)、[独立窗口](../frontend/components/StandaloneWindowLayout.tsx#L49) | 对入口内容做校验、每个窗格固定资源版本，强制刷新走网络；不截住前端自动更新。 |
| 首屏与历史 | 默认查询缓存 2 分钟回收是 React Query 的配置，不代表所有用户状态都在内存。消息已有独立切换缓存：4 个会话、10 分钟、每个最多 400 行；首屏按 LOD 取 40/100 条，会上翻、复用测量。源码注释的 283 KB–1.3 MB 是曾测得的尾页样本，不是本次基准。[查询](../frontend/lib/query-client.ts#L106)、[文档缓存](../frontend/components/narrator/vlist/pretext-document-cache.ts#L69)、[按需取页](../frontend/components/narrator/vlist/pretext-document-loader.ts#L71) | 跨重启、长时间离开和超出这 4 个会话时仍能看只读记录。保留虚拟列表、Worker、测量缓存，不为后台同步挂载 N 份页面。 |
| 运行中的更新 | **不是每条新消息都重取尾页。** 页面按 ID/seq 就地追加、替换，删除也优先在本地应用；只有不能应用或明确结构变化时才进入合并/延迟重载。[消息入口](../frontend/components/narrator/vlist/PretextExactMessageList.tsx#L2353)、[重载条件](../frontend/components/narrator/vlist/vlist-reload-policy.ts#L54) | 原页面在线性能路径原样保留。后台客户端必须自己维护窗口，不能指望页面每秒替它刷新快照。 |
| 订阅与重连 | 同一页面的面板共享 WS 管理器，隐藏较久重连已有退避和探测。每连接最多 500 个不同叙述者；`list` 决定初始快照，并非持续低流量。只有 `activity` 在服务端裁去正文与工具输出。逐叙述者 `messages` 帧才携带该会话的版本和追平坐标。[管理器](../frontend/lib/narrator-ws-manager.ts#L188)、[上限](../shared/recent-tabs.ts#L1)、[订阅](../server/websocket/narrator-ws.ts#L2032)、[投影](../server/websocket/narrator-activity-projection.ts#L4) | 同台服务器只增加一条核心连接；热会话跟正文，其余少量跟状态。不能把 500 个 `list` 当免费状态流。 |
| 追平边界 | 锚点是最后父消息 ID 与最多 32 个子流锚点。查询取锚点之后的行（默认限 200），不是旧行修订日志；超预算会 `full_reload`。已有 ID 可继续落块，工具/权限/反思状态不共享一个完整的版本号。[锚点](../shared/narrator-catch-up.ts#L1)、[查询](../server/services/narrator-messages.ts#L4572)、[已落盘的块](../server/services/narrator-event-handler.ts#L2223)、[空追平](../server/websocket/narrator-ws.ts#L1472)、[缓冲上限](../server/websocket/catch-up-buffer.ts#L14) | 版本相等不是完整性或授权证明。快照留在只读面；断线后的首次权威读必须覆盖当前要显示的窗口。 |
| 通知与聊天 | 浏览器通知依赖页面存活、失焦、授权及事件范围；现有标题和图标**已使用实例品牌**，但正文写死英文、tag 按状态合并。SW 没有原生离线推送处理；服务端另有钉钉/飞书。聊天未读会排除已订阅房间的用户；HTTP 只有 `beforeSeq` 与 `limit`。[Web 通知](../frontend/lib/notification.ts#L113)、[发送范围](../frontend/components/nav/RecentTabs.tsx#L373)、[外发](../server/services/notification-service.ts#L190)、[聊天室](../server/services/chat-notify.ts#L97)、[历史接口](../server/routes/chat.ts#L86) | 壳统一分组、深链和去重；核心不后台“进入”房间。不会以通知中心条目充当授权。 |
| 布局与系统能力 | 已有 Dockview、桌面/手机分开的叙述者布局、服务端工作区布局与独立面板路径；`1280×800` 是弹窗请求尺寸而非系统硬限制。弹窗仍有自己的一套页面状态，`openPanelInWindow` 不能证明窗口成功显示。[布局](../frontend/components/narrator/dock/narrator-dock-layout.ts#L1)、[弹窗](../frontend/components/window/panel-window.ts#L305)、[下载](../frontend/lib/file-download.ts#L43) | 增加跨服务器分栏、原生窗口与恢复、后台/下载状态；不重写已有面板内部的拖放与动效。 |

## 3. 系统分工与独立项目

```text
信任的本地壳：服务器选择 / 标签与布局 / 设置 / 系统通知 / 只读缓存阅读器
         │ 类型化的命令、事件、可取消的有界字节流
Rust 核心：身份与权限代次 → HTTP/WS → 订阅调度 → SQLite/文件仓库 → 通知归并
         │                                   │
         └─ 选中的实例与账号，各自独立的 HTTPS/WSS、缓存、配额和停止开关
原站点 WebView：顶层加载该实例完整 Web 版，自持原有 HTTP、WS、SSE、上传及终端通路
```

- **完整 WebView** 唯一负责发送消息、编辑、Git 写入、审批与在线渲染；平台通知里的受限操作见 §6。核心订阅不调用 `presence_join`、不自动标已读、不写工作区。公开分享与第三方预览没有核心会话或特权桥。
- **只读阅读器**只渲染最近留存的消息顺序、角色、时间、文本及有限工具摘要，支持上翻、复制和滚动锚点；不执行远端 HTML、脚本、Markdown 内嵌内容或动作按钮。不缓存完整工具输出、附件字节、密钥导出，也不为每个业务页面造第二套 UI。
- **零改动的边界**：直接 HTTPS、第一方会话、消息页与 WS v2 是增强依赖；陌生服务端仍按原站点打开，显示“该版本未启用本地消息增强”。不开裸通用 HTTP 代理、全局 `window.WebSocket` 替身、`full_reload` 合成帧、万能文件/凭证 IPC。性能优化出错不得影响服务器业务。
- **建议目录（待建）**：`crates/{model,core,auth,net,assets,sync,store,notify,settings,testkit}`；`bindings/{jni,ark-napi}`；`apps/{windows,android,harmony}`；`shell-ui/`、`web-adapter/`（极小版本化适配）、`fixtures/`、`tools/`、`docs/`。Rust 使用 Tokio、HTTP/WS 客户端、SQLite；锁定依赖与 TLS 后端版本，安卓按 ABI 构建，鸿蒙绑定失败可用窄 C ABI + 官方 N-API 包装，不在 UI 线程回退重算。模拟协议服务仅为测试依赖，不进安装包。
- **壳/核心契约**：`connect(profile)`、`disconnect(profile)`、`sessionAction`、`openCachedWindow`、`setInterest(pane, topic, level)`、`setPolicy`、`release(handle)`；事件有 `profileId / authEpoch / paneEpoch / revision / kind`。流提供长度预算、取消、关闭；只给壳可见身份的句柄，不能通过页面传入任意 URL、文件路径、账号或系统命令。FFI 不跨线程持有 JS/ArkTS 对象，使用平台调度队列回调；密钥不走通用 JSON 事件或诊断。

## 4. 从登录到快速打开页面

### 4.1 多服务器凭证与信任

1. 保存 `scheme + host + port + 规范化挂载目录（末尾 /）`，禁止 URL 内嵌密码、查询凭证、越级路径。`GET {base}api/health`、`auth/status` 只做无凭证探测；校验 JSON/状态码/内容类型，保留代理前缀。改协议、主机、端口、挂载租户或服务端主动返回 `newUrl` 都先停止旧操作；新身份重新配对/登录。**绝不把旧密码或令牌发给新地址做身份验证**；同名、同用户 ID、同证书或同版本均不是跨实例凭证迁移证明。
2. 默认可信 HTTPS；内网可使用可信私有 CA。核心与 WebView 必须对主机名、证书链与重定向执行一致的验证。不忽略证书错误；迁移/轮换失败暂停。明文 HTTP 只作为明确标注的兼容模式，默认禁用保存/自动重放密码、后台私有缓存和原生特权；提示迁到 HTTPS 后再启用完整体验。
3. 原生密码登录：`POST /api/auth/login {username,password}`；成功 `{user,token,language}`，否则 `{mfaRequired,mfaToken,methods}`。TOTP/备用码按支持方法提交到 `/api/auth/mfa/verify`；仅通行密钥时走真实站点的 passkey 流程。短期挑战在交互时重取，不存挑战、种子或备用码。SSO、注册、LDAP、账号绑定、敏感操作沿用服务器流程。OAuth External API 的 access/refresh token、执行器 token 不能代替完整 UI 所需第一方会话。[登录契约](../server/routes/auth.ts#L125)、[通行密钥](../server/routes/auth.ts#L194)、[SSO](../server/routes/sso.ts#L124)、[外部 API 隔离](../docs/OPEN_API.md)。
4. 原生凭证只由系统安全存储持有；独立 Web 配置需要的**本账号第一方 token**交给该实例 Web，现有 SPA 会把它放在 `localStorage`，这是残余风险，不能宣称“令牌从不落 Web 存储”。已配对账号启动先校验 `/api/auth/me`；本人身份必须来自服务器，`nfs_` 是不透明值，不能本地解码 `userId`。密码不进页面脚本。文档开始适配只在已验证的顶层目标、指定路由、当前导航代次传递一次；不同来源/路径、公开分享、`srcdoc`、弹窗、任意内嵌站点不接收。若平台不能验证消息来源与主 frame，则关闭桥，不退回对所有 frame 暴露的 JS 对象。
5. 会话状态：`未连接 → 验证中 → 在线`；网络失败保留配置，进入`离线`；4001 先用原 token 重连或查 `/auth/me`，不直接提交密码。仅由该第一方接口的明确认证失败分类，自然过期且启用了记忆才单飞重登；MFA/SSO 要交互，明显提前吊销、账号变更或原因不能区分时要求用户重新连接。普通接口 401、代理认证、错误验证码均不是“再猜一次密码”的理由。429 按服务端退避；口令被拒立即停止，跨窗格/后台只准一笔登录。在前台或允许后台的合法活动中校验即可，不设唤醒任务续命。主动退出（壳命令或可信页面确实发出 `POST …/auth/logout`）先写持久退出标记、递增代次、销毁连接再撤销；不能仅凭跳到 `/login` 判定。断网退出也生效，网络撤销是否成功单独记录。迟到的写入不许复活退出的账号。换 token 后让全部绑定窗格安全回到各自路由，不能只对一个标签写存储就假定所有 SPA 已重登。[失效码](../shared/session-auth.ts#L25)、[退出请求](../frontend/lib/api/client.ts#L85)、[身份读](../frontend/hooks/useCurrentUser.ts#L6)。
6. **存储隔离以配置为单位，不是以 URL 前缀为单位。** 同 origin 的 `/a/` 和 `/b/` 共用浏览器存储，不能只改键名或判断字符串前缀。为 `(serverId,accountId)` 分配独立 profile/数据目录；同源且不同服务端/账号无法可靠隔离的平台，不允许同时活跃，切换前关闭旧窗格并验证存储彻底隔离，否则拒绝新配置或使用独立系统浏览器。公开分享另用无凭证、可销毁的配置。特权本地壳与所有远端 WebView 无共享 IPC capability。删除配置、登出、锁机均覆盖缩略图、通知、在途网络与缓存密钥。

**网页交接时序**：原生密码登录只在用户选中、已验证的配置里恢复其会话。使用网页登录时，开短寿命的专用登录窗格；WebView 自己走原站流程，完成后由已绑定且获用户授权的顶层上下文报告会话变化，仅对原实例 `/api/auth/me` 核实后才写入系统库。候选 token 不走通用事件、URL 或日志。清除/替换先登记当前会话代次，导航切到公开页、IdP 或新实例即撤掉交接；旧的启动脚本不得覆盖刚清除或刚建立的会话。能力不足时保留普通 Web 登录并标记本机同步不可用，以 V1 检验，而不是放宽来源检查。外部浏览器交互不自动向壳交付 token。

### 4.2 服务端更新、静态资源与回收

**固化范围**：随安装包固化服务器栏、布局树、设置、通知动作、缓存阅读器和无敏感数据的占位。React、组件、插件运行时和页面业务代码**都随服务器构建**；不能把旧 React 组件和新路由拼起来。相同不可变字节可以复用，这是常驻外壳之外最安全的加速。

- **标识**：`health.version/commit` 只是提示。在线每次建立配置、恢复连接、顶层重新导航时重新验证入口：有 ETag/Last-Modified 用条件 GET，无验证器就 GET 固定 `{base}` 的 HTML。对固定入口的真实字节（或严格解析规范化后的真实 `<base>`）、入口引用、相关安全头的变化建本实例部署代次；同提交重建也能发现。与当前文档对应的不可变资源永不从未验证的新版本回填。没有全量清单时不声称入口摘要是整站全部字节的哈希。
- **筛选**：只留存合法 TLS、200、期望 MIME、本站挂载路径下明确可公用的静态资源。入口是实例自己的，不能跨实例复用。`no-store`、身份/授权/下载票据、公开分享文档、带 cookie/Authorization 变体、未知 `Vary`、重定向、启动页（`x-narrafork-starting`）、错误 HTML、带 `_nf_reload` 的导航分别按语义透传，无凭证重放。品牌清单/图标、未哈希插件运行时与 `shiki/` 等固定名按相应响应缓存策略在线重验；Vite/HMR、未知构建、范围请求或语义不能保留的请求交回 WebView。原站的 CSP、MIME、Referrer-Policy、缓存控制等不得丢失；改写字节后重算长度，不能照抄旧 Content-Encoding/ETag。相对挂载、深链、尾斜线按真实 `<base>` 解析，不解析注释里的标签。[SW 改写](../frontend/src-sw.ts#L157)、[分享头](../server/lib/spa-base-href.ts#L203)。
- **获取**：先保首屏（HTML、入口脚本、modulepreload、关键 CSS、必要字体/语言）；再按访问过的路由补热。对 ES 静态 import、字面量动态 import、Vite 依赖表、`new URL(..., import.meta.url)`、Worker、CSS `@import/url()` 用语法解析器，**相对引用相对于发出它的文件**。不运行远端 JS 来枚举路径；运行期生成的 URL 只按真实请求补齐。无清单只报“首屏就绪 / 已缓存 N 项 / 此路由未覆盖”，不承诺“全量就绪”。网络不可用且缺块显示恢复入口；可联网时走原站。P8 可请求带内容摘要的资源清单。[相对构建与 Shiki](../frontend/vite.config.ts#L434)、[预缓存筛选](../frontend/build/app-shell-precache.ts#L133)。
- **提交与回收**：`发现 → staging → 入口及必需依赖完整 → 原子切 current → 窗格 pin → 释放`。未验完、磁盘满、断电、同名不同字节均不能污染 current。仅已从对应实例验证的公共文件可按 SHA-256 合并字节；索引含 server/mount/build/URL/MIME/变体，私人数据不跨账号去重。每个已保存实例持有 current，已打开窗格持有其旧代；最后一个实例和窗格都不用的版本自动标记删除，取消其下载，启动时和空闲时分批 GC。容量不足先删无引用及可重新下载的懒加载项；活跃首屏不得拆半。移除服务器释放全部引用；离线保存的服务器不等于无引用。同版本两实例删除其一不得破坏另一台。
- **资源预算起点**：公共资源 1 GiB，全局并发 4、每服 2；每代预取上限 400 MiB/3000 项，单项预算 16 MiB，超出可原站流式打开但不预取。校验/哈希/压缩在工作线程，60 秒/项与可取消读、请求合并、失败退避。有流量限制或后台总开关关闭时不预取后台资源。
- **与 SW 共存**：默认保留原 SW；壳缓存作最外层可验证加速，不默认删除 `navigator.serviceWorker`、回空脚本或清理整个 origin 的 Cache Storage。某平台的页面与 SW 请求不可同时观察时，走 Web 原缓存，核心仍可独立维护公共资源/只读消息。只有在独占 profile 且 P0 证实可无损接管时才启用单一缓存所有者；同一请求一次真实下载，多窗格、SW、预取不得重复争抢。主界面自动 `_nf_reload` 放行，独立窗口用壳提示。重启时保留布局，鉴权成功后恢复；不能拿 503 HTML 替代入口。

### 4.3 可选增强的 Web 适配器

首版的缓存标志和阅读器属于壳，不以修改远程 DOM 为前提。在线完整页面默认收到真实响应；同一用户、同一请求的**正在进行的**授权网络读可以共享，不能用磁盘旧 200 冒充它。不能可靠证明请求来自正确 profile/窗格、挂载、当前账号的，不拦截该私有 API，更不拿核心的 Bearer 替页面补权限。共享网络读需完整保留 HTTP 语义，做不到就分别走原网络。

页面版本识别通过白名单协议探测而不是对包版本猜测。对已验证构建，仅观察可见路由、该窗格的真实尾页或 `message-location + afterSeq` 重验、列表已挂载/显示的消息锚点；示例标记见[列表](../frontend/components/narrator/vlist/PretextExactMessageList.tsx#L5535)、[行](../frontend/components/narrator/vlist/ExactRow.tsx#L998)。它们是**体验提示，不是权限或一致性证明**。`requestId`、文档代次、账户代次和内容版本均须匹配。无法收到就绪信号时保留“缓存”视图并给“打开在线原页”；不强迫重载有草稿的页面，不依赖未公开路由对象、伪造 WS 帧或 `pushState + popstate` 跳过未保存拦截。站内切换优先由网页自己导航；壳打开其他对象时用独立标签或受控顶层导航。

## 5. 消息同步、显示与本地数据

### 5.1 调度与线路协议

- 用户选中的每个在线 `(实例,账号)` 一条核心 `/ws/narrator`，原站页面与 `/ws/terminal` 继续原样。服务端心跳 30 秒、超时 90 秒；区分 ping/pong、关闭原因、4001、重启和背压，指数退避加抖动、切换网络取消旧连接。1013 也可能是过载/暂不受理，不凭关闭码宣告“新版本上线”。日志抹掉含凭证的查询串。[通道](../server/websocket/ws-handler.ts#L165)、[前端终端](../frontend/hooks/useTerminalWS.ts#L102)。
- 从授权的分页 `/api/narrators?status=…&limit=…&cursor=…` 分别发现运行/等待对象；与固定清单、可见窗格和 `/api/user-preferences/recent-tabs` 对账。只看最近标签会漏掉从未打开的运行中会话。标注观察范围/截断，用户可指定额外会话。[分页列表](../frontend/lib/api/narrators.ts#L875)、[最近标签](../frontend/lib/api/settings.ts#L516)。
- 热集合用 `kind:messages`；首选可见、手工固定、运行中，其次最近使用；默认正文预算 Windows 12、移动 6，可调 1–50，超出改状态跟踪并明示。其余感兴趣的会话用 `activity`（如桌面 48 / 移动 16），不是 `list`。同一 ID 一份最高需求和引用计数。升级发一次 messages、降级用 `activity + downgrade:true` 或取消；上限按**不同 ID 的并集**预留空位，每帧不超 100。一次 messages 订阅只放一个带坐标 ID；最多两次追平并发，超限按优先级排队，不加 socket 绕过上限。[订阅上限与 schema](../server/lib/validators/websocket.ts#L69)、[降级与校验](../server/websocket/narrator-ws.ts#L2048)。
- REST `GET /api/narrators/:id/pretext-document` 不带游标是尾页；常规首屏 40 或 100，`beforeSeq` 上翻**一般不钉版本**，页面验证区间严格更早；恢复历史窗口的 `message-location` 和 `afterSeq` 可以钉版本。保留 `minSeq/maxSeq/hasPrev/hasNext/messageVersion`，不把 `hasNext` 当当前窗口渲染 ACK。409、锚失效或 `full_reload` 时仅重建相应窗口。[服务端](../server/routes/narrators.ts#L4305)、[恢复与上翻](../frontend/components/narrator/vlist/pretext-document-loader.ts#L396)。
- 线上是 v2：`message_upserted{cause,messages,blocks}` 既可新增也可原地改，不能把这个 type 当 append；envelope 指定有序块全集，旧映射不再列出的块移除。`block_opened/block_delta` 是未完成的流；按 blockId、revision/offset（如有）合并，`streaming_snapshot` 替换临时层，reset/discard 清理。`catch_up{protocol:2,messages,blocks,orphanMessageIds,cursor,messageVersion,…}` 包括子流；消息 ID、关联与 seq 都按叙述者分区，父视角不重复计入子行。WS 没有标识完整历史的单调事件编号。`sync_check` 用各请求的 requestId 匹配对应 `subscriptionRequestId` 回应；在线路恢复时没有收到响应不算成功。[编码器](../server/websocket/narrator-block-protocol.ts#L44)、[帧形状](../server/websocket/narrator-ws-types.ts#L1177)、[订阅请求归属](../frontend/lib/narrator-ws-manager.ts#L2083)。

### 5.2 快照与流的边界

磁盘保存最后一次**成功且已获该账号读权**的历史窗口，另存有界增量投影，不能互相冒充。解析 envelope 的 ID/seq、blockId 列表和少量文本用于只读阅读器；保留未知块的类型占位，不执行内容。原始成功响应如需落盘，必须符合账户缓存策略、大小限制、加密和 `no-store`，不把完整原始响应留作通用回放。WS 仅向已授权热会话写入增量：收到 `message_upserted` 按 ID 幂等替换；同一已见 ID、COW 别名、工具完成/权限/反思/译文、编辑/删除、压缩/隐藏段、未知历史帧都使相关已存窗口待复核。连续落块、断线漏掉的事件不靠“收到过几个帧”推算 `messageVersion`。终端、图片原始字节、诊断包或完整流式工具输出不进入消息缓存。

一次事务提交窗口、其权威版本与配套游标；只在完整应用成功后推进。重连先标 `gap`，校验旧游标帮助减少传输，但**即使 `sync_ok` 同版本，也不能保证权限、旧行和所有卡片无变化**。首次打开、运行中快照、变更触及已有内容、未知帧、背压溢出、窗口跨代：在后台取一份当前授权的权威窗口并对账；不要重新发全量订阅来做平常探测。快照刷新默认合并在首次需求、结束一轮、结构失效或明确打开历史时；不默认每 30 秒为所有运行会话重取大尾页。实时文本依靠 WS 增量及时投影；落盘按 100–250 ms 合并，断电后能退回上个完整事务。远端仍在变化时允许状态保持“追平中”。

### 5.3 可见状态与撤权

| 状态 | 用户看到什么 | 可离开该状态的证据 |
|---|---|---|
| 无缓存 / 锁定 | 首次加载或解锁/重新认证入口，无上个账号截图、标题和正文 | 本人已验证；该对象的授权读成功后才建立本地记录。 |
| 缓存 · 同步中 HH:mm | 只读、可翻阅的已存消息和独立标出的临时流输出；顶部与标签都显示标志 | 本次导航与账号一致，真实授权页成功、对应页面/窗口已就绪、没有未处置的 gap；再切到原 Web。仅 WS 已连接、仅取到响应或仅同版本都不摘标。 |
| 缓存 · 离线 HH:mm | 显示最后一次确认时间、覆盖范围，没缓存的区段明确“未下载”；不能发消息、标已读、改 Git 或批准 | 恢复网络后先验身份/读权，再请求当前窗口；用户仍向上阅读时保留位置，主动跳到实时区。 |
| 在线 / 实时 | 原 Web 负责实时交互；壳状态栏显示断开、追平或最新确认 | 断开、恢复页验证、进程重启时回到同步中；没有网络读可证明时不报实时。 |
| 失去访问 | 立即遮住并清除内容、缓存预览、通知、截图和待处理任务，无“使用旧副本”按钮 | 服务器重新授权后从空状态重建。 |

本地数据库及附件式快照按账号密钥加密；离线无法获知刚发生的撤权，不能承诺离线实时撤权。默认只有本机解锁、同一已配对账号、上次明确授权的本人会话在短租期内可预览（建议 15 分钟，可禁）；共享、管理员敏感、身份未知默认需在线复核。扩展离线留存应显式同意，受组织策略与可撤销性约束。租期已过只显示锁定占位。私有 API 返回 401 先冻结账号、403/404 或 `subscribe_denied` 清除对象；`project_access_changed/narrator_access_changed` 隐藏相关对象后重新鉴权。epoch 改变时旧 HTTP、WS、缓存读取、通知点击统一作废。**永不从磁盘回放 `/auth/me`、权限、有效待办或成功写请求。**

### 5.4 聊天、Git 和其他域

| 同步域 | 获取与重连 | 使用者和预算 |
|---|---|---|
| 状态、提醒 | 按账号的 `human_attention_changed`、`notification_center_changed` 无需订阅单个叙述者；事件只是失效提示，后台单飞去抖再取有权限的收件箱/计数。近期标签按 revision 与 batchIndex/batchCount 完整应用。 | 原生服务器角标、会话切换器；待处理计数和未读活动不是同一指标，截断显示下界。 |
| 叙述者消息 | §5.1–5.3。只对跟踪集维护正文；活动摘要不可冒充正文；历史按需翻页。 | 最近消息阅读器、运行中总览。每次最多 100 个顶层项；首屏读取限 8 MiB/15 秒，失败提示重试。 |
| 聊天与私信 | 核心不发 `chat_subscribe` 或已读。`chat:unread_changed` 与通知中心合并；刚连接、重连或离开正在看的聊天室再查 `/api/chat/unread`。需要正文先 GET `/api/chat/rooms/:roomId/messages` 最新页，本地按 `(roomId,seq,id)` 去重；未接上时用响应的 `nextBeforeSeq` 向旧分页，最多 3 页/轮。旧消息删除/缺页不能用 seq 连续推断，标记待重建；显式打开时重新读窗口。[页契约](../server/lib/validators/chat.ts#L21)、[游标](../server/services/chat-service.ts#L1458) | 聊天预览与通知，无初始水位只从最新页开始；超预算不冒充全量。已读必须由人触发。 |
| Git | 前台可见面板沿用 `git_workspace_subscribe`；同一 `(实例,账号,deviceId,workspaceKey)` 合并并尊重 revision。每连接 16 个订阅上限；存在订阅会有服务端探测，不给每个后台会话常驻监听。后台明确开启时，固定少数工作区（默认最多 3），≥5 分钟、错峰、带取消 GET `…/:id/git/status`，行数按需；不带 `fresh=1`。历史、diff、文件详情和 git/log 只在打开时读。[Git API](../server/routes/git.ts#L213)、[事件](../shared/git-workspace-events.ts#L64)、[订阅成本](../server/services/git-workspace-watch.ts#L24) | 切换器显示分支、脏文件数、时间戳；不生成 commit、不自动 fetch/pull、不缓存可执行操作。 |
| 计划任务、知识审核、大纲 | 计划任务列表低频 REST（≥10 分钟，仅取最近状态摘要并检查 `X-NarraFork-Truncated`），不逐项扫运行史；审核事件无正文，重读本人队列。大纲只按正在阅读页面订阅，后台最多保留获准的摘要。[任务](../server/routes/scheduled-tasks.ts#L17)、[审核](../server/websocket/narrator-ws-types.ts#L1301) | P4 给可见指标才暴露同步开关：最近运行结果、待我审核数、未取全提示。其他域按需，不做无人使用的轮询。 |

## 6. 系统通知和后台设置

### 6.1 送达与动作

| 方案 | Windows | Android / HarmonyOS | 取舍 |
|---|---|---|---|
| A. 应用 WS + 本地通知，**已选** | 普通用户进程、托盘 + Windows App SDK 通知；完全退出后停止 | Android 仅在用户开启且有合规运行条件时持有；鸿蒙应用前台或确有匹配资格的业务期间接收，受限则暂停补齐 | 适合自托管/LAN；无中继，不保证挂起、进程结束、断网时送达。 |
| B. OS 调度补读，未选 | 可定时补漏，并非实时 | Android WorkManager 周期任务最小 15 分钟且实际执行不准点；鸿蒙 WorkScheduler 按设备条件调度，不套用 Android 周期 | 省电但延迟大，不能承担及时审批。 |
| C. 自托管出站渠道，未选 | 复用现有钉钉/飞书作为独立外部渠道；通用 webhook/ntfy 等是增强 | 需要服务器能到分发器，也需要设备有接收机制；不等于华为系统离线推送 | 应用可不常开但运维更多。 |
| D. 厂商推送，未选 | WNS 与应用身份/云端发送有关，和本地 toast 分开 | FCM/安卓 OEM/华为 Push Kit：须注册设备、具备相应服务端发送能力和资质；可直连或可选中继，不是必须搭公用中继 | 需要“应用被回收仍送达”才另行确认；payload 默认只含不透明提示，重新鉴权拉正文。 |

**来源与归并**：键包含实例、账号、事件类型及稳定对象。完成按 `(narratorId,turnStartedAt,状态)`；`backgroundWorkActive` 静音，反思中不作普通等待，额度/模型停放不报“待批准”，团队围观者不因等待被打扰。权限/提问/计划统一以 `/api/narrators/human-attention` 为权威，通知中心补预览与历史；按 `requestId`/toolCallId（或对应 question/outline 对象）归并，不因三个消息渠道响三次。只提醒可行动且属于本人相关范围的对象。聊天按房间和序号归并；知识审核按提交及状态。系统通知历史已读不等于动作已解决。已在前台查看目标则只更新 UI；隐藏预热窗格不算查看，服务器飞书/钉钉已开时提示可能重复，不改账户全局偏好。[通知模型](../shared/notification-center.ts#L1)、[待处理接口](../server/routes/narrators.ts#L2028)。

**操作**：默认点击“查看”回对应 profile；锁屏隐藏正文，无敏感操作。普通权限仅在 `canAct` 且详情仍待处理、设备解锁时允许显式拒绝；直接批准默认关闭，即使开启也要求看当前目标并确认；提问、计划、反思只深链。用 `POST /api/narrators/permissions/:requestId/approve|deny` 并检查 HTTP 回执；403/404、超时或别处已处理提示真实结果，再拉收件箱，绝不自动重试不确定的写操作。普通待批没有统一五分钟倒计时；特定请求若有 `reflectionDeadline`，那是反思接手的时间，不是所有审批的失效时间。[HTTP 决策](../server/routes/narrators.ts#L6801)、[可恢复等待](../server/services/narrator-permission.ts#L6519)。聊天回复 `POST …/rooms/:roomId/messages`，已读 `POST …/rooms/:roomId/read`，必须绑定当前账号及目标水位。通知只带本地不透明动作 ID，不带 token、ticket、原始请求或外部 URL。重启重新校验再执行；通知权限被拒不影响应用内收件箱。

### 6.2 全局和单独设置

有效策略为 `内置默认 → 全局 → 实例/账号明确覆盖 → 每会话固定或静音`；每项显示有效值和来源，可恢复继承。另设设备级“暂停全部后台/计量网络/省电”硬门，与继承不同，实例不能突破。首装所有实例后台都是关；只有明确开启全局或单实例后才可后台联网。未选连接的服务器始终不在调度内。

| 组 | 项与初值 | 关闭/变更的效果 |
|---|---|---|
| 连接 | 恢复上次明确选中的配置；记住密码由用户确认；一次只在可信 TLS 保存；允许多账号并选择性连接 | 断开保留配置、不再通知。退出清会话/缓存展示权，删除配置清密钥、资料和资源引用。 |
| 后台 | 总开关**默认关闭**；启用后默认只有状态与提醒；消息、聊天室、Git、任务、审核、资源预取各自独立（域默认关） | 退后台或最后一个真实窗格关闭，无有效授权时注销订阅、关闭/挂起 WebView 网络、取消所有轮询/预取/续期/通知任务；仅留本地配置。托盘图标和隐藏 WebView 都不能绕过此门。回前台再追平。 |
| 域与预算 | 跟踪上限、仅 Wi-Fi/非计量、仅充电、按域间隔；前台可见内容不受后台开关阻断 | 变更推送到调度器；超额显示“仅状态”或“延后”，不多开连接，不把未知当作零。 |
| 缓存与隐私 | 公共资源 1 GiB；每账户消息分区默认 128 MiB，总私人预算 500 MiB；正文最多 30 天，离线可见租期独立更短；本地加密、锁屏隐藏预览；支持禁存正文 | 按服务器查看占用、清空、重建或关闭优化。禁存/登出立刻撤走旧展示，快照、文件和 WAL 都在同一保护范围。 |
| 通知 | 完成、等待、聊天、审核、声音、免打扰、本地私密摘要；参考本人 `notifyOnDone/notifyOnWaiting`，不导入第三方 webhook 秘密 | 操作范围及声音单一所有者。指定一个可见窗口发业务声音，壳只为未由页面负责的事件发声；预热窗口静音，不因后台 mute 误伤活动终端/语音。 |
| 窗口与诊断 | 主题/语言、动效跟随系统、键位可配、保活上限、是否复原布局、按实例关闭增强 | 禁增强仍可用正常 Web；脱敏诊断只含耗时、流量、丢帧、命中/拒绝原因，用户主动导出。 |

## 7. 平台实现及 Web 功能对等

### 7.1 平台落地（官方出处编号见 §11）

| | Windows | Android | HarmonyOS 7（纯血鸿蒙） |
|---|---|---|---|
| 构建/安装 | Rust/Tauri 2，NSIS 或 MSI + Evergreen WebView2（离线分发可配离线运行时）；签名安装与更新，普通用户运行。最低 Windows 版本以所选 SDK 和验证矩阵确定，不把 WebView2 概述当本项目实测。W1–W3 | Kotlin/Compose、NDK/JNI，`cargo-ndk` 按 ABI 打包签名 APK；上架另制 AAB。API 26 可作起始 minSdk 候选，modern targetSdk 与 WebView provider 分开记录。A1–A4 | DevEco Studio 配套 HarmonyOS 7.0 / API 26 SDK；ArkTS/ArkUI + ArkWeb，Rust `aarch64-unknown-linux-ohos`（上游 Tier 2），`ohos-rs` 或 C ABI/N-API 交付 `.so` 至 HAP。真机调试用匹配设备的签名和 profile，正式分发必须单独走 release 签名/渠道。H1、H5、R1 |
| 页面与拦截 | `WebResourceRequested`、deferral/stream；`AddScriptToExecuteOnDocumentCreated` 不能默认信任后续文档或子 frame。按 WebView2 profile 分库；远端标签无 Tauri 通用能力。本地壳与内容子窗不能靠网页 z-index 互相遮盖。`Window::add_child` 是桌面 `unstable` API，固定版本；失败改独立原生窗/直接 WebView2 宿主。W1、W2 | `WebViewClient.shouldInterceptRequest` 不覆盖 `blob:`，重定向只回调初始 URL；SW 请求另有 ServiceWorkerClient。`WebViewCompat.addDocumentStartJavaScript/addWebMessageListener/setProfile` 按 feature 探测，验证真实来源及 `isMainFrame`。不可靠则关闭该增强；绝不为全部 frame 开特权桥。A1 | 优先 `runJavaScriptOnDocumentStart`（API 15+）并显式限定来源；`onInterceptRequest` 可返回带 MIME 的自定义响应，不能假定它提供分片流；需流式时使用 `WebSchemeHandler`，官方区分 Web 与 SW 的 HTTP(S) 处理。验证 `onWindowNew`、文件选择、下载、消息端口、frame 身份和 profile 隔离；能力不足走原网络 + 本地只读阅读器。H2 |
| 机密与设备权限 | Credential Manager 或用户作用域 DPAPI 保护账号密钥；`AppNotificationManager` + 激活处理，托盘、自启另行选择。测试安装版而非仅开发终端；高权限进程不能据此承诺 app notifications。W3 | Android Keystore 管密钥，不把密码塞进明文配置；密文在私有目录，禁自动备份。通知分渠道、按系统要求申请 `POST_NOTIFICATIONS`，回复按可用能力；麦克风/相机逐站点、逐用途授权。SSL 错误取消，不用 `proceed()`。A1、A4 | Asset Store Kit 存密码/token 或封装短密钥，数据库本身不进 Asset Store。Notification Kit 通知槽/授权与 WantAgent、角标；按钮数受平台限制，不能行内回复时打开准确房间。H3 |
| 后台 | 托盘常驻不等于开后台网络；进程退出不承诺离线通知。W3 | Android 14+ 前台服务申报真实类型；target 15+ 的 `dataSync` 后台合计 24 小时中 6 小时，不是永久连接。`remoteMessaging` 有专门的跨设备消息延续用途；`specialUse` 需解释实际业务，发布审核不是必然。前台由人启动、可见通知、可停止，`onTimeout` 干净退出。不合资格即补齐；不要求用户关闭系统保护。A2 | 长时任务仅用于与申报相符且用户可感知的业务，系统会检查一致性；普通等待 WS 不借用音频、传输等类型。Notification Kit 是本地展示，不是进程消失后的运输。放弃资格时保存游标并暂停；重回前台按 §5 补齐。H3、H4 |
| 发布门槛 | Windows 10/11 在选定支持范围、双显示器/DPI、安装升级回退、托盘冷激活逐项验。 | 至少两种真实设备，含有/无 Google 服务机型；省电、锁屏、强制停止、拒通知、厂商回收分开测试。 | API 26 真机录入型号/系统 build/证书类型，跑 HAP 安装、离线、恢复、签名升级和通知；OpenHarmony 模拟器、Android HMS 或华为品牌 Android 手机不能代替。 |

### 7.2 窗口、动效和完整业务界面

窗口持有分割树，叶为标签组，标签绑定 `(配置, 路由, 恢复锚点)`。同一原生窗口可并排放不同服务器；页面内部布局仍由 Dockview 管。P1 就有标签和固定双栏，P5 再做拖出/合并独立窗、预设、折叠屏与窗口恢复。手机单栏切换；平板宽度足够再分栏。操作取消/返回遵守网页对未保存内容的询问。默认壳快捷键选与 Web 搜索 `Ctrl/Cmd+K` 不冲突的组合（可关闭），终端和输入法优先。

以 120–200 ms 位移/淡入为候选，支持系统减弱动效、键盘操作及屏幕阅读器；不强求所有 WebView 动画像素合成。Windows 拖放跨兄弟 WebView 用原生拖动/临时占位，不靠 DOM 覆盖；移动端遵守安全区、键盘与返回键。全应用而非每服务器计预算：初值桌面最多 6 个活窗格、可有 1 个空白预热；移动 2 个、默认不预热。预热仅空白内核/静态资源，不加载真实会话产生 presence、标已读、声音或后台流；无焦点且不可见窗格按平台真正隐藏，60 秒以上可能重连，不伪造 `visible`。内存紧张先回收隐藏窗，截图视作私人数据、锁屏清理，不替代可翻的阅读器。

| 功能走查（每组在三个实际壳上验） | 实现要点与通过标准 |
|---|---|
| 仪表盘、项目/团队、会话/子代理、时间线、草稿、搜索、权限/计划、大纲、知识、工作区、后台任务 | 用同版本普通 Web 路由；两会话旁读不得互相挪走滚动位置、发送输入、触碰已读或重复批准。验证阅读/普通编辑/管理员/匿名四种身份，不抓取列表外的私密信息。试站内返回、深层 URL、地址带前缀与滚动恢复。 |
| Dock 面板、独立窗口、webview 网页面板、浏览器会话预览、插件与生成 UI | `/windows/panel?d=…` 沿用已有描述符校验；同源已知面板映射为标签/分栏，`window.close()` 关对应窗格。[描述符](../frontend/components/window/panel-window.ts#L285)。任意网页/外部预览无 native 能力；插件实际为 `srcdoc` + sandbox，不是可信同源子页。[插件](../frontend/components/plugins/PluginDockPanel.tsx#L371)。 |
| Git、文件树、编辑器、差异、终端、容器、远端设备 | 真实文件选择、IME/组合键、剪贴板/图片、拖放、大文件按需、Worker、WebGL、Monaco、xterm 与 WS 二进制/resize 原路径。核心不代理终端输入、不在 Worker 故障后用 UI 线程重算。保留服务端角色和设备归属。 |
| 系统文件操作与分享 | `narrafork://` 仍归既有处理程序。只在适用同机条件、明确手势下交系统；不抢注册，不把远程路径映到本机。自有深链用独立 `narrafork-desktop://`，只含不透明本地键，外部唤起不执行操作。公开分享/上传预览使用隔离配置、无凭证桥、遵守 `no-store/no-referrer`。[路径判定](../frontend/lib/reveal-directory.ts#L1) |
| 注册、SSO、账号绑定、OAuth 同意、提供商授权、通行密钥与 step-up | 必须区分“当前上下文外跳后回跳”和“另开授权页”。TokenDance 的 `flowId` 在当前 `sessionStorage`，不能盲目改开新窗；SSO/NUG 的合法外跳期间无注入、回到已绑定来源再恢复。拒绝内嵌的 IdP 用系统浏览器的受支持流程；不能把浏览器的登录态当自动回壳。Codex 独立授权保留系统地址栏和远程部署回调粘贴/设备码流程，诊断不记录 code。Android DAL 与 WebAuthn 能力要逐域验；只有 passkey 的账号不能用“不用 MFA”替代。[TokenDance](../frontend/components/providers/tokendance-flow.ts#L116)、[SSO](../server/routes/sso.ts#L188)、[Android A3](#11-平台一手资料) |
| 通行密钥或外部 IdP 只在系统浏览器可用 | v1 可在系统浏览器完成原站业务，但这**不等于**在壳里获得第一方会话。壳内无可用受支持路径时标该组合为“外部完成/壳内未达标”，不能以换密码、复制浏览器 token 或“能打开网站”冒充功能对等。若为发布硬门槛，采用 §8 的设备交接提案。 |
| 下载、会话导出、数据迁移、上传、凭证迁移 | `about:blank` 如需 return Window，创建受限的真实临时弹窗，等目标导航。票据只消费一次；平台可接当前响应就流式保存，否则在第一次网络请求**之前**决定由谁下载；不能浏览器和下载器各取一次。非附件/错误页显示（不可存为成功文件）。`blob:` 单独处理，由用户选择落盘，分块、取消、错误清理；保留文件选择和 Windows 原有流式保存路径。管理员凭证导出保留 step-up，所有鉴权包、口令和票据不进入缓存/日志。[下载](../frontend/lib/file-download.ts#L4)、[凭证迁移](../server/routes/credential-transfer.ts#L19) |
| 语音、相机、剪贴板、通知、设备/二维码、vnet/远程入口 | 仅在真实手势/合法来源且被用户允许时调用 OS；能力缺失提示并保留 Web 原选项，不授予所有站点权限。安装指令、设备二维码仅展示/让用户复制，不在客户端执行。通话/外部页面、新窗、录音撤权和返回路径都验。 |
| 技能、例程、计划任务、模型/配额、集成/插件、所有设置、管理、TLS、更新、公开页 | 用原 Web 导入导出、筛选、修改与回执；自更新操作是更新**服务器**，不是升级客户端。地址变更走 §4.1。管理存储导出按票据处理。应用版本、服务器版本、前端指纹在诊断中分别显示。 |

每个受测版本从 `frontend/routes`、[路由注册](../server/app.ts#L460) 和面板/平台条件入口生成清单（排除测试页，保留动态路由、插件、管理员专属入口），逐项标 `壳内通过 / 外部完成 / 平台不具备 / 未测`，保存预期、实际、机型和复现记录。出现新路由但未分类时契约 CI 报差异。对“所有 Web 功能在壳内可用”的目标，外部完成和未测都**不是通过**，须有修复或用户明确接受例外。

## 8. 数据、接口边界与可选本体改动

| 存储对象 | 主键/必要列 | 生存期与约束 |
|---|---|---|
| `servers/accounts`、安全库 | 随机配置 ID、normalized origin、mount、经服务器确认的 userId、credentialRef、authEpoch、logoutTombstone | SQLite 不存明文账密；禁备份凭证和私有缓存，密钥失效按分区丢弃，不从日志恢复。 |
| `builds/asset_index/asset_blobs/pane_leases` | 实例、入口指纹/代次、已验证 URL 与变体、SHA-256、MIME、长度、staging/current、引用原因 | 仅公共字节可跨实例共享。先流式写临时文件再校验/原子入库；崩溃后只清无引用孤儿，不删除有 pin 的版本。 |
| `narrators/windows/envelopes/blocks/cursors` | 账号分区、narratorId、窗口范围、messageId/seq、blockId/顺序、快照版本、父子锚点、gap、ACL 检查时间、更新时间、epoch | WAL、单写队列；本地快照、权威窗口和临时流分层；语义不明就标缓存/失效，不重放写入。附件只留允许的摘要。 |
| `chat_window/domain_summary/notification_state` | account+room+seq，account+workspaceKey 等，eventKey+sourceKey、lastReadSeq/服务端版本、系统通知 ID、已处理回执 | 读水位与通知展示水位分离；断点恢复同一事件不重复提醒；截断值不充作精确总数。 |
| `settings/layouts/presets` | `global/profile/narrator` 的覆盖、版本化分割树、路由/锚点、修饰状态 | 去抖写，屏幕/设备改变后校正越界窗口；不存一次性回调、分享 token、下载 URL 或 code。 |

私人持久层把保护做在写入之前：用户名以外的敏感配置、消息正文、预览、标题及通知正文使用每账号随机密钥和成熟 AEAD 实现，随机 nonce 不复用，实例/账号/对象/结构版本绑定为关联数据；OS 库保管或封装密钥。不把明文送入普通 SQLite、WAL、索引或临时文件，需排序检索的敏感字段用不含正文的不透明索引。锁定时停止私有写入并释放内存密钥；清除时删除分区密钥、取消租约、分批删文件。WebView 自身的站点数据另有生命周期，必须清除或销毁独立 profile，不能只删 Rust 库。每次迁移先验证 schema 和密钥版本；缓存迁移失败只重建相应分区，不动凭证/布局/其他账号。

核心读取、解析、哈希、DB、清理都在工作线程/有界异步队列。每连接初始队列 256 帧或 2 MiB，超限先丢可替代的临时预览并置 gap；不能悄悄掉权威事件，必须重读。单帧超限断开对应增强流并标缺口，原 Web 独立。区分服务端 1000 帧/2 MB 的追平缓冲，不能把它当客户端预算。大文件流式保存，不加载整个 Blob 到 FFI；各活跃会话轮转防饥饿。发布版诊断不记 URL query、消息、审批输入、私钥、token、路径原文。无磁盘/密钥锁定/Worker 故障可直连在线 Web，不制造“已缓存”或“已同步”。

**v1 必需的本体改动：无**，就首版直连、已支持认证路径而言；不是对任意 IdP、设备后台、RTC-only 的保证。可选增强按收益排序，全部显式探测、404 正常回落，不把健康版本号当能力标志：

1. 构建生成资源清单（路径、摘要、大小、首屏集），随静态站点发布；入口仍按原来源重验，无清单只保证使用过的路径。
2. 受 ACL 检查的窗口内容验证器/批量验证接口：ETag 或摘要须覆盖**展示内容和授权视图**，不只 `messageVersion`；限制 ID 数、读取成本、响应大小与时间。可在通过验证后让已下载页面得到 304，降低额外尾页读取。
3. 有界持久修订日志（包含编辑、删除、COW、权限投影变化及过期重置）仅在量测证明有必要时做。已实现的逐会话 WS 追平不重新发明。
4. 需要 passkey-only/外部 IdP 原生回壳或不可保存密码时，另行设计一次性、短寿命、绑定客户端和预期账号的设备授权交接，含用户确认、吊销、限速、审计。不是把 External API token 发给完整管理 UI。
5. 需要进程不在时送达才增加每设备可吊销的推送注册、最小化通知 payload 和自托管/厂商发送器；仍需在服务端鉴权后取内容。可另提正式的页面就绪/导航事件、WS 认证改良。所有上游改动独立提评审；如改数据库，按本仓库生成迁移并同步导入/导出。

## 9. 阶段、原型与交付验收

### 9.1 P0：先做能否兑现的真机实验

| 验证 | 怎么做 | 通过或退路 |
|---|---|---|
| V1 身份边界 | 两服务器、同 origin 两个路径、同服两账号、子 frame/分享页、切账号及登出并发；检查 token/通知/缩略图/存储身份。 | 不能证明隔离就拒并行，不能为公开页或新站点自动带上旧凭证；阻断跨账号显示是硬门。 |
| V2 缓存与 SW | 在三种引擎比较 SW、页面、资源拦截的实际命中，包括 Worker、打开深链、代理前缀、挂载相邻路径和开发构建。 | 控制不了某条路径就留给系统，不能影响正常 Web 或其他同源应用。 |
| V3 发布变化 | 服务端版本不变但只重建前端；A/B 并存、回滚、入口中断/503、HTML 错当 JS、同名异内容、断电和重复下载。 | 不混包；正常主界面自动更新不循环；独立窗也有更新入口；断电回上一个完整入口。 |
| V4 显示交接 | 缓存首屏、内存恢复路径、快速切到另一个账号/会话、延迟返回、上翻、等待阶段断线/退出、未挂载列表。 | 缓存标志不提前消失；用户可继续翻旧页；交接失败能打开干净原页，不清草稿。 |
| V5 同步正确性 | 独立浏览器作对照：运行中 partial ID 原地增长、无新顶层行时修改权限/工具、重复/乱序块、同 ID 编辑、亲子流、compact/COW/delete、游标超过 200、409、溢出、撤权。 | 在线窗口与服务端授权读的可见消息、块序和状态一致；对不确定部分可保留标志，不给旧审批按钮；撤权后不可回放。 |
| V6 多订阅预算 | 同时跑 5 个叙述者，另加批量 activity 与最近列表；观测连接数、正文流量、服务端运行负担、presence、未读、后台通知与 Git 订阅。 | 核心每个已连接账户一条 socket；activity 不接正文/工具输出；后台观察不把人算作“查看”。 |
| V7 预热与布局 | 低内存、锁屏、隐藏 60 秒、IME/多显示器 DPI/折叠，恢复到原滚动锚点，动态效果减弱。 | 隐藏窗口不改已读、不发声；降级独立原生窗仍保留并排布局，不把截图当作历史阅读。 |
| V8 Rust/FFI | 三端从锁文件构建；鸿蒙在 API 26 真机安装 HAP，完成 TLS/WSS、系统信任链、SQLite/WAL、取消、低内存、网络切换及进程恢复；测试 N-API 线程归属。 | OpenHarmony 编译成功不算鸿蒙通过；某库不可用时在隔离线程替换平台适配器。 |
| V9 系统通知 | 三端试前台、锁屏、无权限、勿扰、应用被杀、完全退出、账号已退出时点击旧通知；分别记录厂商限制与真实后台资格。Android 覆盖超时而非只测 2 小时。 | 关闭后台零业务心跳/轮询/预取；允许状态及可观察的漏送窗口写入结果表，不许把拒绝/暂停算作已送达。 |
| V10 Web 能力 | 跨窗拖入文件、下载/上传/单次票据、`about:blank`/close、blob、音视频授权、WebAuthn、TokenDance 同窗回跳、SSO 外部 IdP、公开分享与插件。 | 三端每一条标实际状态；不重复认领票据、不授予第三方 IPC。在线核心能力有真实入口，不把外部浏览器当作壳内验收。 |
| V11 缓存与垃圾回收 | 两个实例同构建、不同构建、删除最后引用、仍开窗口、磁盘满。对比编译器资源图、客户端发现集和实走全路由的网络日志。 | 真实已缓存范围可解释。无引用版本在下个清理周期删除；带引用不删。 |
| V12 分发 | 干净 Windows 安装、签名 APK 覆盖更新、HarmonyOS 调试 profile 真机与预定正式渠道各试一次；升级模拟 DB schema 版本。 | 包内无服务端，签名链/凭证/缓存升级行为通过；没有发行资质时只能标“开发验证”。 |

### 9.2 可交付阶段

| 阶段 | 产物 | 退出条件 |
|---|---|---|
| P0 三平台原型 | 独立新仓、最小壳、协议 fixtures、三端探针和 V1–V12 记录。优先暴露鸿蒙与 Android 的平台障碍，不拖到移植末尾。 | 身份/撤权硬门通过；能力矩阵把已验证/暂缺/阻塞写清。不能兑现的发布要求由用户决定，不能默降。 |
| P1 Windows 连通与容器 | Rust 配置、密码库、登录/退出、双实例选择、固定双栏和基本标签、新窗/下载原路径。 | 重启免输密码、MFA 仍有挑战、退出不复活；子路径与角色隔离；写操作只到预期实例。 |
| P2 资源与启动 | 版本指纹、事务缓存、按需预取、固定壳 UI、可取消的内核预热与 GC。 | V2/V3/V11 通过；同机与浏览器暖缓存比较。 |
| P3 消息与缓存阅读 | v2 解码、订阅层级、只读消息阅读、补漏、缓存状态、数据加密、配额和撤权。 | 五个会话同时工作；断线与热切换不中断查看；逐行对照、无跨账号/过期可写状态。 |
| P4 通知、后台与分域设置 | 原生通知/回执、去重、作用域设置、分域调度与可见的 Git/审核/任务摘要。 | 设置继承/覆盖立即生效；后台关时实际观测零网络工作；普通批准不显示虚构倒计时。 |
| P5 布局与交互 | 可拖动分栏、独立窗口、预设、恢复、可访问性、动效与输入性能。 | 所有窗口可关闭/还原；终端与搜索键不被壳劫持，减弱动画有效。 |
| P6 Android / P7 HarmonyOS 7 | Kotlin/JNI 签名 APK、ArkTS/N-API 签名 HAP，复用同一组 core 契约。可从 P1 后平行开发，交付前补齐 P2–P5。 | 各自通过 §7.2 路由矩阵、系统通知和设备测试；鸿蒙需实际 API 26 HAP 记录。三端都通过才称“三端首版完成”。 |
| P8 可选增强 | 仅经同意的 §8 上游扩展、深度离线阅读/域查询、多账号额外能力或 RTC 适配。 | 旧服务仍可用，未打开开关无行为变化；每项有独立验收、回退和主管方。 |

## 10. 量测、测试与发布

- 建立同机同网对照：已有暖缓存的普通浏览器、关闭全部增强的壳、开启增强的壳。固定 OS/引擎/服务端构建、消息规模、50/200 ms RTT 与离线样例；每类至少 30 次，记录冷/热启动、首次可读（缓存/在线分开）、可交互、补齐、帧时间、HTTP 字节、WS 分域字节、RSS、后台耗电/小时及服务器请求率。
- **候选验收目标，不是实测结果**：解锁且有缓存时点击到可读 P95 ≤250 ms 桌面 / ≤400 ms 手机；五个会话在稳定网络下壳内实时预览延迟 P95 ≤1 秒（另记网络 RTT），重复提醒为零；常用已缓存路由的不可变资产重复正文下载为零；窗口动画在 60 Hz 参考机 P95 帧间隔 ≤20 ms，关闭动画时立即切换。在线真正可交互单独报告，不能用原生占位替代；异常与弱网测试不计作假零耗时。
- 单测覆盖身份代次/退避、帧幂等与脏标记、租期、设置优先级、CAS/GC、选择性连接。集成用 ACK 丢失、撤权、热点、重启、磁盘满和数据迁移故障注入；合成协议外，必须用真实自建实例的匿名化 fixtures/授权测试账号，比较 REST 与 WS。写入测试只在专用数据集；不触碰用户生产服务。
- 每端出具：安装包与签名说明、运行环境/测试账号角色、逐功能结果、网络预算与故障日志（脱敏）、可重现构建说明和许可证清单。发布渠道与连接器私钥独立于所连接的服务器，不接受由任意实例下发可执行的壳更新。服务端更新 Web 资源与给客户端发二进制是两条不同的信任链。

## 11. 平台一手资料

以下是可重新核对的入口。接口存在和平台政策来自资料；预算、选择、资格判断与设备组合是本计划的设计或验证项。资料若未给固定发布日期，不虚构日期。

- H1 华为：HarmonyOS 7 开发者 Beta 于 2026-06-12 发布；7.0 对应 API 26.0.0，官方已经列有 26.0.0 **Release** 开发套件（2026 年 8 月，非仅 Beta）。以此为首版最低目标基线，不代表每台设备当前补丁相同。`https://www.huawei.com/cn/news/2026/6/harmonyos7-hdc`、`https://developer.huawei.com/consumer/en/doc/harmonyos-releases/upgrade-adaptation/`、`https://developer.huawei.com/consumer/en/doc/harmonyos-releases/overview-2600/`
- H2 华为 ArkWeb：请求拦截比较、分别处理 Web/SW 的 HTTP(S) 请求与文档开始时脚本接口。`https://developer.huawei.com/consumer/cn/doc/doccenter-dev-faq/faqs-arkweb-195/`、`https://developer.huawei.com/consumer/en/doc/HarmonyOS-Guides/web-scheme-handler/`、`https://developer.huawei.com/consumer/en/doc/harmonyos-references/arkts-basic-components-web-attributes/`
- H3 华为：用于短敏感数据的 Asset Store Kit；Notification Kit 的 WantAgent 与通知按钮限制。`https://developer.huawei.com/consumer/en/doc/HarmonyOS-Guides/asset-store-kit-overview/`、`https://developer.huawei.com/consumer/cn/doc/HarmonyOS-Guides/notification-with-wantagent/`、`https://developer.huawei.com/consumer/en/doc/harmonyos-references/js-apis-inner-notification-notificationrequest/`
- H4 华为：长时任务的使用场景、进度、系统终止与市场接入规范。`https://developer.huawei.com/consumer/cn/doc/HarmonyOS-Guides/continuous-task/`、`https://developer.huawei.com/consumer/cn/doc/HarmonyOS-Guides/bgtask-design-formula/`
- H5 华为：调试设备的注册与调试/发行证书、profile 的区别。`https://developer.huawei.com/consumer/cn/doc/App/agc-help-add-device-0000001946142249/`、`https://developer.huawei.com/consumer/cn/doc/app/agc-help-cert-faq-0000002329508280/`
- R1 Rust 编译器官方 OpenHarmony 目标文档，及 ohos-rs 项目自己的 `ohrs` 构建说明。能编 `aarch64-unknown-linux-ohos` 不证明所有依赖在商用鸿蒙真机运行。`https://doc.rust-lang.org/rustc/platform-support/openharmony.html`、`https://ohos.rs/en/docs/basic/quick-start`
- A1 Android：WebViewCompat 文档开始脚本、消息和 profile；WebViewClient 的拦截、重定向和 SSL 限制。`https://developer.android.com/reference/androidx/webkit/WebViewCompat`、`https://developer.android.com/reference/android/webkit/WebViewClient`
- A2 Android：前台服务类型、target 15+ 超时与周期任务调度。`https://developer.android.com/develop/background-work/services/fgs/service-types`、`https://developer.android.com/develop/background-work/services/fgs/timeout`、`https://developer.android.com/develop/background-work/background-tasks/persistent/getting-started/define-work`
- A3 Android：Credential Manager 的 WebView WebAuthn 特性检测和 Digital Asset Links。`https://developer.android.com/identity/sign-in/credential-manager-webview`
- A4 Android：Keystore 与通知运行时权限。`https://developer.android.com/privacy-and-security/keystore`、`https://developer.android.com/develop/ui/views/notifications/notification-permission`
- W1 Microsoft：WebView2 的来源、资源生命周期、多 profile 与本地应答。`https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/security`、`https://learn.microsoft.com/en-us/microsoft-edge/webview2/how-to/webresourcerequested`、`https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/multi-profile-support`
- W2 Tauri 作者发布的 Rust API 与 capabilities。`https://docs.rs/tauri/latest/tauri/window/struct.Window.html#method.add_child`、`https://v2.tauri.app/security/capabilities/`。实施时记录所选精确 crate 和 Runtime 版本，不能让 `latest` 代替锁文件。
- W3 Tauri Windows 安装包与 Microsoft Windows App SDK 通知激活（包括非打包应用限制）。`https://v2.tauri.app/distribute/windows-installer/`、`https://learn.microsoft.com/en-us/windows/apps/develop/notifications/app-notifications/app-notifications-quickstart`

## 12. 集中待确认（以下为建议，不是用户已同意的决定）

| 问题 | 建议默认 | 其他选择对范围的影响 |
|---|---|---|
| 1. 独立仓库、名称 | 桌面目录下与 NarraFork 并列的 `NarraFork-Desktop`；仓库名 `narrafork-desktop`，产品名“NarraFork 连接器”。只在实施开始后建。 | 可指定其他目录/产品名；不会把新应用放进本体包或工作树。 |
| 2. 系统回收后还必须收到通知吗？ | 延续 D3：不依赖任何中继；如实标“后台暂停”，恢复补齐。 | 若必须到达，应接受 P8 的厂商/自托管送达选项及资质、隐私、服务端改动；B 是延迟补读，不是实时替代。 |
| 3. HarmonyOS 分发及验收设备 | 先面向自用，DevEco 调试签名；请提供可用于 P0 的 HarmonyOS 7 机型、系统版本与可用开发者签名条件，不发送任何密码或私钥。 | 如须面向团队/公开分发，P0 就验证相应内测或 AppGallery release 渠道。 |
| 4. 首发顺序及特殊部署 | Windows → Android → HarmonyOS，三端 P0 前置。第一版要求直连增强；请指出是否有**仅 passkey/外部 IdP、仅 RTC 可达或同域多实例**的必测部署。 | 这些部署若必须享有全部壳内增强，身份交接、隔离或传输适配提前；不以外部打开算完成。 |
| 5. 许可证 | 独立仓库采用 MPL-2.0，第三方依赖分开列授权。 | 如用不同许可证，建仓时调整。 |
| 6. 通知中直接批准 | 默认关；建议普通用户只看/拒绝，经设置开启的批准仍需解锁、复核详情。 | 可要求首版彻底不提供批准按钮。 |
| 7. 壳语言 | 简体中文、英文，随系统并可覆盖；远程页面语言仍由各实例决定。 | 其他语种单列翻译验收。 |
| 8. 本体增强优先级 | 首先维持零改动；需要时按实测优先资源清单、内容验证器/批量检查。 | 若第 2、4 项选择硬要求，推送或设备授权交接的优先级高于性能增强。 |
