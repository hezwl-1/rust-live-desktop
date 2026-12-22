# Rust 直播互动桌面测试版

> 作者：**hez**（GitHub：[@hezwl-1](https://github.com/hezwl-1)）
>
> 用 Rust 采集并转发经过标注的互动事件，用于本地测试弹幕互动游戏。Chrome/Edge 只负责渲染直播间和执行只读 DOM 提取；不录制直播画面，不自动发送弹幕或礼物。抖音弹幕助手框架的原始 ZIP 不改动，采集脚本和解析参考在 `assets/`。

## 功能概览

- **真实直播采集**：只保留真实入口，不提供模拟数据入口；支持直播间链接、带 `room_id` 的链接或房间号。
- **多来源事件**：DOM 推断（弹幕 / 礼物 / 进场 / 关注 / 头像）与实验性协议直读（点赞 / 礼物连击合并 / 弹幕 / 进场 / 关注），并明确区分 `DomInferred`、`ProtocolObserved`、`AllocatedLike`、`Mock` 来源。
- **桌面界面**：浅色主题，状态胶囊、统计卡、分类 Tab 与搜索、虚拟滚动事件列表、礼物汇总（可收起）、内置 253 个礼物的目录与缩略图、操作引导、阶段进度与耗时提示、主播名称/头像（页面推断）展示。
- **本机联调**：内置 `127.0.0.1` WebSocket + `/game` 联调页（支持自动重连与主动断开），只监听回环地址并校验 Host / Origin。
- **头像加载**：异步下载、纹理缓存、并发与大小限制，支持 HTTPS / JPEG / PNG / WebP，失败退回首字徽章。

## 作者

**hez** — [https://github.com/hezwl-1](https://github.com/hezwl-1) · [https://hezwl.cn/](https://hezwl.cn/)

本项目基于 Rust 桌面端实现，遵循 MIT 许可证（见 `LICENSE`）。

## 启动与使用

1. 运行 `tools/target/release/rust-live-desktop.exe`（默认构建目录为工程内自包含的 `tools/target`，不是 `target/`）。界面只做真实直播采集，不提供模拟数据入口。左侧填写直播间链接或房间号后点击「开始采集」。
2. 启动本机 WebSocket HTTP 服务（默认 `127.0.0.1:8765`，被占用时顺延，界面会显示实际地址）。打开 `assets/game-page.html`，输入界面的实际地址后连接。页面演示礼物累计、事件来源和规则分配标签，不包含结算或扣分规则。
3. 直播间地址支持粘贴 `https://live.douyin.com/<房间号>`、带 `room_id` 的链接，或直接填房间号；留空映射到抖音直播首页（`0`，登录后在浏览器内进入直播间）。浏览器连接方式在「高级设置」中选择：自动（优先复用已开启调试端口的浏览器，找不到则启动独立配置的浏览器并保留登录）、专用浏览器（总是用独立配置打开）、仅连接（不自动启动）。调试端口默认 `9223,9110,9222`，浏览器路径留空自动检测 Chrome/Edge；这些设置保存到 `%LOCALAPPDATA%/RustLiveDesktop/preferences.json`。没有可挂接窗口、页面未登录或改版无数据时，界面显示错误或零数据，不会换用模拟数据。
4. 事件面板支持分类 Tag（全部 / 弹幕 / 礼物 / 点赞 / 进场 / 关注）与搜索框（匹配昵称、内容、礼物名、来源）。「礼物」分类下顶部有已捕获礼物汇总（按总价排序），按钮「礼物目录」可浏览全部礼物、按分类筛选、查看单价并搜索。
5. 礼物价格与素材来自本地礼物素材目录：运行 `python tools/prepare_gifts.py <素材目录>` 生成 `assets/gifts/gifts.json`（名称、价格/钻、分类、图标、缩略图偏移）与 `assets/gifts/gift-thumbs.jpg`（56×56 缩略图拼接流），编译期内嵌进可执行文件，运行时不联网、不依赖素材目录。事件与 WebSocket 中的礼物对象现在包含 `gift_price`（单次价格，钻）、`gift_price_known`、`gift_icon`，以及 `gift_total_price = 单价 × 数量` 的总价概念；未收录的礼物标为「价格未知」，不做推测。当前内置 253 个礼物（含嘉年华 30000 钻、跑车 1200 钻等）。
6. 停止后，桌面端保留缓存，等待队列清理完毕后允许下一次启动。页面收到停止通知后不能继续使用旧连接。

## 数据来源与边界

- 模拟代码只保留给离线测试（`StartMode::Mock`），桌面界面不再提供模拟或注入入口。
- **DOM 推断**：只在首次完整快照用于建立基线后，再回报新增行；头像、关注、进场等字段来自页面元素，准确度取决于直播页版本与页面文案。昵称为启发式，不是稳定平台字段。
- **协议直读（实验）**：仅对已挂接的网络二进制帧尝试 gzip/protobuf 启发解析，包括点赞、礼物（名称/数量/连击合并）、弹幕正文、进场/关注与人数；礼物名称与数量是启发式解析，不保证与平台最新版本字段一致。协议直读的礼物若与 8 秒内同一用户/礼物/数量的 DOM 推断重复，只计一次。协议用户不自动扩充待分配点赞名单。
- **规则分配**：页面点赞总量增长，在距上次协议点赞足够久时，按已观察到的页面昵称轮流分配到点赞事件；展示为 `allocated_like`，不是实名点赞。它不会记到直读点赞计数上。
- 在线人数是平台值/启发式读取，不是精确观众数。礼物数量若出现通常是页面显示的整数；礼物价格来自内置礼物目录的单次标价（钻），按「单价 × 数量」展示，不推断抖币汇率、结算收益或平台身份。
- 仅本机联调。连接检查 Host、Origin 与数量上限，但不提供账号登录、支付或防作弊；不可将它暴露到公网。回环地址在部分电脑上可能被本机其他程序访问，若要更强隔离需运行在受信任系统环境并继续收紧能力边界。

## 本机离线验证

`tools/cdp_fixture.py` 是 **Python 的合成 CDP 测试替身**，用于检验 Rust 实际采集代码与通信规则；不接受真实账号、不连接真实直播间，不证明抖音线上协议字段正确。真实浏览器/直播间、模拟、协议启发解析仍要分别观察。

已验证（2026 本机离线）：

- `cargo test --locked --offline --lib`：16 个单元测试通过（协议 protobuf/gzip、礼物目录名称/价格/缩略图、DOM 解析、事件去重、Hub Origin 等）。
- `cargo test --locked --offline --test pipeline`：5 个集成测试通过，包括模拟注入、Hub 端口顺延/健康检查/切换房间、真实模式找不到页面时不伪造数据，以及 `synthetic_cdp_fixture_drives_real_rust_pipeline`：合成 CDP 替身依次驱动协议握手、DOM 轮询（`DomInferred`）、二进制帧直读（`ProtocolObserved` 的点赞、礼物连击合并、弹幕）与 DOM 点赞差值分配（`AllocatedLike`），并确认计数分栏正确（DOM 礼物 1 + 协议礼物 2、DOM 弹幕 2 + 协议弹幕 1、直读点赞 1）。
- `node tools/check_browser.mjs`：`game-page.html` 语法、只读 DOM 提取快照（含列表容器礼物行与最新行优先）校验通过。

尚未验证：真实 Chrome/Edge 挂接 `live.douyin.com`、真实登录与线上协议字段、桌面 GUI 的完整人工操作流程、已发布平台限制。合成 fixture 通过不等于真实直播可用。

重新构建（离线工具链）：在工程根目录设置 `PATH` 指向 `tools/toolchain/bin`、`CARGO_HOME=tools/cargo-cache`、`CARGO_TARGET_DIR=tools/target`、`RUSTC=tools/toolchain/bin/rustc.exe`，再执行 `cargo test --locked --offline --lib`、`cargo test --locked --offline --test pipeline`、`cargo build --release --locked --offline`。

## 构建及依赖

工程用稳定版 Rust（本机自包含工具链在 `tools/`，不是系统级安装；`tools/toolchain`、`tools/cargo-cache`、`tools/target` 与 `target/` 已在 `.gitignore` 中排除，不随仓库分发）。默认 `.cargo/config.toml` 指向 `rsproxy.cn` 第三方 Cargo 镜像用于下载依赖；可移除替换项用 crates.io。`Cargo.lock` 固定直接与传递依赖（含 HTTPS 与 PNG/WebP 支持）；发行版采用 Rust `eframe`/`glow`，无 WebView 或 Electron 壳。Windows 隐藏控制台，使用微软雅黑（不存在时使用内嵌字体）。浏览器配置文件在 `%LOCALAPPDATA%/RustLiveDesktop/browser-profile`，头像缓存与偏好在该目录相应位置。

源码仓库：<https://github.com/hezwl-1/rust-live-desktop>
