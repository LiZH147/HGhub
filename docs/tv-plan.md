# HGhub 上电视：实施方案

本文是内部技术方案，不在文档站发布范围（`scripts/build-docs.mjs` 只打包 `docs/developers/` 与 `docs/plugin-protocol/`）。

## 1. 结论

**走 Android TV 原生 APK**：复用仓库里已经存在的 Tauri 2 + Android 打包链路，为电视补一层"十尺界面 + 遥控器焦点"体验，把播放器是否换成 Media3 交给一台真实盒子上的实测结果决定。投屏（DLNA）只作为零界面成本的补充，不作为主路线；Tizen/webOS/Apple TV 直接排除。

必须承认的三个硬缺口（都有代码证据）：

| 缺口 | 现状 | 为什么电视上用不了 |
| --- | --- | --- |
| 平台判定 | `src/environment.ts` 用 UA `/Android/i` 判平台 | 电视盒子 UA 同样含 Android，于是 `isMobile = true`，走手机布局 |
| 输入模型 | `useVerticalSwipe` 指针手势、`Sheet`/`Modal` 覆盖层、插件排序长按拖拽 | 遥控器只有方向键 + OK + Back，没有指针；WebView/Chrome 不提供内建的方向键空间导航 |
| 播放路径 | `src/components/VideoSurface.tsx` 用 hls.js（MSE）+ 宿主本地代理 | MSE 在盒子上是否有 HEVC 硬解不保证，4K 容易掉帧；解码路径无法被应用控制 |

已有可复用的部分比想象的多：manifest 里已经带了 `android.software.leanback`（`required="false"`）和 `LEANBACK_LAUNCHER`（Tauri 2 默认生成）；`App.tsx` 已监听 `app|back-button`，遥控器 Back 天然接到现有的返回栈；`mediaCapabilities.ts` 已按 WebView 实际播放路径探测 h264/hevc/av1，电视端可直接复用这套保守声明。

## 2. 参考项目与借鉴点

| 项目 | 情况 | 借鉴 / 别学 |
| --- | --- | --- |
| [FongMi/TV](https://github.com/FongMi/TV) | Java，约 10.8k star，topics 含 `media3`、`mpvplayer`、`ffmpeg`；TV 优先的聚合播放器 | 借鉴：播放一律走原生播放器（Media3/FFmpeg），不赌 WebView；UI 是横向 rail + 焦点态，信息密度低 |
| [TVBox / catvod](https://github.com/topics/catvod) 生态 | Kotlin/Java，TV 盒子主流方案，配置 + JS spider 解析 | 借鉴：遥控器"上/下/左/右"四向语义固定为 移动焦点 / 返回，极少用二次确认弹窗；别学：单一 JSON 配置把 UI 也配置化 |
| [Norigin Spatial Navigation](https://www.npmjs.com/package/@noriginmedia/norigin-spatial-navigation)（[repo](https://github.com/NoriginMedia/Norigin-Spatial-Navigation)） | 面向 TV 的 DOM 空间导航库，Tizen/webOS/Android TV 生产验证 | 借鉴：方向键 → 自动挑下一个可聚焦元素，不用逐页手写"右键去哪个元素" |
| [DuoTV](https://github.com/DuoMiJiao/DuoTV) | 安卓影视聚合应用，描述含"多源/弹幕/DLNA 投屏" | 借鉴：投屏作为附加能力，不替代 TV 端应用 |
| Stremio / Jellyfin Android TV / Kodi | 老牌 TV 端媒体应用 | 借鉴：详情页整页而非弹层、播放页默认隐藏控件、字幕与音轨在播放页可直接选 |

## 3. 方案 A：Android TV 原生（推荐）

### 3.1 TV 识别（不改 UA 猜）

新增原生 command `is_tv`（Rust 侧读 Android `PackageManager.hasSystemFeature(FEATURE_LEANBACK)` / `FEATURE_TELEVISION`，桌面平台返回 false），前端在启动时取一次，`environment.ts` 增加 `platform: "androidtv"`，同时把 `isMobile` 与新增的 `isTv` 分开。

### 3.2 十尺布局

新增 TV 布局分支，不复用手机布局硬改：

- 左侧竖向 rail（`DesktopRail` 改造，收起态常驻），首页为 2–3 行横向海报 rail，一屏一屏滚。
- 详情页从 `Sheet`/`Modal`（`src/components/ui.tsx`）改为整页路由，选集为横向 rail。
- 字号下限 18px（1080p 基准），卡片 16:9，四周 5% overscan 安全边距。
- 去掉全部 hover 样式，只保留 focus ring；禁用超过 25fps 的动效；插件排序的长按拖拽改为"移动…"弹层。
- 播放页控件改为"按 OK 唤出、5 秒无操作隐藏"，控件项可聚焦。

### 3.3 焦点与按键

- 引入 `@noriginmedia/norigin-spatial-navigation`，只在 `platform === "androidtv"` 时初始化，桌面/手机不加载。
- 统一入口 `src/tv/input.ts`：方向键 → 焦点移动；`Enter`/`Space`/键码 23/66 → 激活；`Escape`/Back → 复用 `App.tsx` 现有 `backRef`（先退弹层、再退全屏、再出栈、再回首页、最后退出）。
- 弹层打开时做焦点陷阱，关闭后恢复到打开前的元素（现有 `focusId` 机制可复用）。
- 媒体键（播放/暂停、快进/快退）在 Android 侧 `KeyEvent` 转事件，广播给前端。

### 3.4 播放器

两级，按实测决定走哪级：

- **M1 保留 WebView + hls.js**：先验证 1080p H.264 HLS 在目标盒子上的实际表现（`adb shell dumpsys media.codec` 看是否走硬件解码器、连续播放 10 分钟看掉帧）。够用就不动。
- **M2 视情况接 Media3（ExoPlayer）**：新增 Tauri Android 插件 `hpp-player`，用 SurfaceView 叠加在 WebView 之上。关键约束是**不改变 HPP 资源归属**：ExoPlayer 只请求宿主已经签发的 `http://127.0.0.1:<port>/…`（现有代理地址，CSP 里已有），Referer/Cookie/密钥仍由 Rust 注入，插件侧零改动。这也是 FongMi 用 `media3` 而不是 WebView 的同一思路。
- 接口面：`play/pause/seek/rate/volume/audioTrack/subtitleTrack` + 事件 `time/progress/buffered/ended/error`，在 `VideoSurface` 的 `VideoHandle` 契约后面做实现替换，播放页其余逻辑（`playbackTiming`、`progressReporter`、连播）不动。
- 字幕：TV 上优先 ExoPlayer 原生字幕渲染（VTT/SRT 转换已在 Rust 侧存在），并补音轨选择——电视上换音轨比拖拽进度更常见。

### 3.5 TV 运行约束

- 播放时保持屏幕常亮、申请音频焦点（来电/其他应用播出时暂停并上报进度）。
- 后台/息屏暂停进度上报（`progressReporter` 已有，补 TV 生命周期分支）。
- 禁用基于 `window.innerHeight` 的手势比例换算，TV 固定 1080p/4K 缩放场景用 dp 换算。

### 3.6 插件内容在 TV 上如何呈现

浏览、详情、搜索、片库这些页面渲染逻辑在宿主，HPP 数据模型不变，插件不需要改。需要额外处理的是：

- 图文内容：`ArticleDetail.contentHtml` / `contentText`（`src/plugins/protocol.ts`）在 TV 上放大正文字号、改为翻页滚动。
- 信息流（`FeedPage`）：改为整屏卡片 + 上下切换。
- 需要登录的插件：TV 端输入体验差，插件中心保留"URL/列表导入"，登录类插件在 TV 上提示换端完成。

## 4. 方案 B：投屏（补充，不替代）

- 现有媒体代理只监听 127.0.0.1（CSP 白名单可证），要投屏必须扩到局域网并加一次性 token，再通过 SSDP + AVTransport 推给电视。
- 硬限制：DLNA 渲染器不能传请求头，只能由我们代理转发；不少盒子的 DLNA 只吃 MP4，不吃 HLS。
- 结论：1–2 周可做，适合"先给用户一个能在电视上看的结果"，但无法解决遥控器体验和 TV 端浏览，因此排在 A 的 M1 之后。

## 5. 方案 C：电视端网页 / Tizen / webOS / Apple TV

Tauri 2 只支持 Windows/macOS/Linux/Android/iOS，Tizen 与 webOS 需要厂商 SDK 与独立 Web 应用打包，Apple TV 无 Tauri 支持；当前也没有对外发布的 Web 构建（前端强依赖 `invoke`）。全部排除。

## 6. 里程碑

| 阶段 | 内容 | 时间 | 完成标准 |
| --- | --- | --- | --- |
| M0 设备探针 | 在 2–3 台目标盒子上跑现有 APK，记录系统版本、WebView 版本、leanback 特性、MSE/HEVC 支持、当前 APK 表现 | 1–2 天 | 五条事实落表，决定 M2 是否需要原生播放器 |
| M1 TV 可玩 | `is_tv` + TV 布局分支 + 焦点/按键 + 插件中心基础页 + 播放页（WebView） | 2–3 周 | 只用遥控器完成：导入插件 → 搜索 → 播放 → 下一集 → 退出到桌面 |
| M2 体验闭环 | 详情整页、连播、进度恢复、字幕/音轨、常亮与音频焦点、（按需）Media3 播放器 | 2–4 周 | 连续看 2 集不断流，切后台回来能续播，字幕/音轨可切换 |
| M3 分发 | `src-tauri/tauri.tv.conf.json`、TV banner（320×180）、CI 出 TV APK、安装说明 | 1 周 | 从零安装到可播放，陌生用户按文档能装 |

M0 探针命令：

```bash
adb shell getprop ro.product.model
adb shell getprop ro.build.version.release
adb shell dumpsys webviewupdate | head -20
adb shell pm list features | grep -Ei 'leanback|television|touchscreen'
adb shell dumpsys media.codec | grep -iE 'hevc|avc' | head -20
```

## 7. 验收矩阵

| 维度 | 取值 |
| --- | --- |
| 机型 | 小米/当贝/腾讯极光/外贸盒子各至少一台 |
| 系统 | Android 9 / 11 / 12+ |
| WebView | 记录实际版本，低于 `status.md` 要求的 Android 28 + `GET_COOKIE_INFO` 明确提示 |
| 播放 | H.264 1080p HLS、H.265 1080p、4K 一档 |
| 键位 | 方向键、OK、Back、长按 OK、媒体键 |
| 网络 | 断网恢复、插件超时、DNS 失败 |
| 失败表现 | 启动即崩 / 白屏 / 播到一半黑屏，三种都要有明确文案而不是静默 |

## 8. 风险与应对

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| 盒子没装或锁死 WebView | 白屏，无法绕过（Tauri 依赖系统 WebView） | 启动读 WebView 版本与 `MediaSource` 能力，不达标给出明确文案和最低版本说明 |
| WebView MSE 不硬解 HEVC/4K | 高码率掉帧 | M0 实测决定；需要时走 M2 的 Media3 播放器 |
| 各盒子 OK 键码不统一（23 / 66 / Enter） | 确认键无反应 | 在 `src/tv/input.ts` 统一映射，一处修 |
| Tauri 对 TV 无官方支持，banner 要手写 | 桌面图标位置难看 | 手写 `res/drawable-xhdpi/tv_banner.png` 与 `android:banner`（上游 [PR #14977](https://github.com/tauri-apps/tauri/pull/14977) 仍在处理自动化） |
| 维护者单人 | 工期不可压缩 | M1 只做"能用"，M2 再谈体验 |

## 9. 代码改动清单

| 文件 | 改动 |
| --- | --- |
| `src-tauri/src/commands.rs`、`src-tauri/src/lib.rs` | 新增 `is_tv` command（Android `PackageManager` 特性判断） |
| `src/environment.ts` | 增加 `platform: "androidtv"`，拆出 `isTv` |
| `src/tv/input.ts`（新增） | 方向键/确认/返回/媒体键统一入口与焦点陷阱 |
| `src/tv/layout.tsx`（新增）或 `App.tsx` 分支 | TV 版外壳：左侧 rail、横向 rail、整页详情 |
| `src/components/ui.tsx` | `Sheet`/`Modal` 增加 TV 下的整页渲染模式 |
| `src/components/VideoSurface.tsx` | 抽出播放器实现，WebView 与原生两级同一 `VideoHandle` 契约 |
| `src/components/PlayerControls.tsx` | 可聚焦控件、按 OK 唤出、自动隐藏 |
| `src-tauri/android/`（新增插件）+ `src-tauri/gen/android/app/src/main/AndroidManifest.xml` | 可选：`hpp-player` Media3 插件；banner 与 `android.hardware.touchscreen required=false` |
| `src-tauri/tauri.tv.conf.json`（新增） | TV 独立打包配置（productName 后缀、banner 图标） |
| `.github/workflows/` | 增加 TV APK 构建（复用现有 Android 工作流的签名 Secrets） |

## 10. 合规检查点（对应 AGENTS.md 第 7 节）

- 3.1–3.3、3.5、3.6 属于播放器路线（布局、输入、平台适配），不改插件调用与数据语义，按既有约定独立推进。
- **3.4 的 Media3 播放器会触及 09 章（媒体传输：资源归属、代理、Range、HLS、字幕）**：动手前必须完整阅读 `docs/plugin-protocol/09-media-transport.md` 及其引用，同时核对 `IMPLEMENTATION.md` 与 `docs/developers/status.md`，把"Android TV 走原生解码"作为新增支持范围记录，不能只写在提交信息里。
- 若在 `docs/developers/` 下新增 TV 安装/使用说明（建议 `tv.md`），需要同步跑 `pnpm docs:build` 与 `pnpm docs:test`，并推送后手动触发 `docs.yml`（Developer documentation）才算发布完成。

## 11. 需要拍板的三件事（不阻塞 M0）

1. **目标机型清单**：决定 WebView 底线，也决定 M2 是否必须做 Media3。没有清单就先按"小米/当贝盒子 + Android 9/11"打样。
2. **TV 版与手机版是否同一个 APK**：建议同仓不同 conf，TV 与手机各自产物，避免手机版被 TV 布局拖累。
3. **插件登录能力在 TV 上的底线**：接受"提示换端登录"，还是在 TV 上做扫码/远程登录。
