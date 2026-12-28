# Design Doc: SnipPin（极简原生 Windows 截图与贴图工具（Rust + 纯 Win32 GDI））

## 1. 目标与非目标 (Goals & Non-goals)

- **目标**：
  - 使用 Rust 构建一个面向 **Windows 单显示器、100% DPI 缩放、未开启 HDR（SDR）** 环境的原生轻量级截图工具。
  - **无图形主界面 / 无设置窗口**：以纯后台进程运行（隐藏控制台黑框），仅在系统托盘常驻图标，通过程序同目录 `config.toml` 管理配置。
  - **核心闭环极简**：按下全局快捷键冻结当前屏幕 → 鼠标拉框选区 → 在选区附近展示自绘 3 按钮（「复制到剪贴板」「保存到本地」「固定到屏幕」）。
  - **极致低资源占用**：闲置时 CPU 占用接近 0%，常驻内存目标压低至个位数 MB 级别（~2–10 MB）；截屏结束后立即释放全屏位图，贴图关闭后立即释放子图与所有 GDI 句柄，杜绝内存与句柄泄漏。
  - **贴图窗口（极简实用档）**：支持多张截图同时置顶显示、左键拖动、滚轮缩放（保持清晰度）、1px 细边框、`Esc`/双击关闭，以及右键菜单（复制 / 保存 / 恢复原尺寸 / 关闭）。

- **非目标（禁止实现与禁止引入范围）**：
  - **禁止引入重型 UI 或运行时**：不使用 Electron、Tauri、WebView2、Qt、egui/iced/winit，不引入 Tokio 等异步运行时。
  - **不做图形化设置界面**：仅通过 `config.toml` + 托盘右键菜单控制，不额外开发配置弹窗。
  - **不做复杂显示环境适配**：不实现 HDR 色调映射、不实现 DXGI/WGC 抓屏、不做多屏负数虚拟坐标与混合 DPI 复杂换算。
  - **不做自动吸附**：不接入 Windows UI Automation (UIA) 控件级吸附，也不做窗口边界自动吸附，仅保留纯手动框选与选区微调。
  - **不做扩展功能**：无画笔/箭头/文字/马赛克标注、无 OCR、无滚动长截图、无录屏、无截图历史记录、无自动更新器。
  - **不做“另存为”对话框与透明度调节**：保存仅做静默 PNG 落盘；贴图窗口不实现 `Ctrl + 滚轮` 透明度调节。

---

## 2. 选定方案与关键决策 (Approach & Decisions)

- **核心思路**：
  - **纯 Win32 单线程消息循环**：基于微软官方 `windows` crate 统一管理单实例互斥锁、隐藏消息窗口、系统托盘、全局热键、全屏无边框选区遮罩窗口以及所有置顶贴图窗口。
  - **纯 GDI 抓屏与双缓冲绘制**：使用 `BitBlt` 将主屏抓取至 32 位 top-down `DIBSection`，内存双缓冲绘制选区遮罩与 3 个自绘按钮；截图动作完成后立即销毁遮罩窗口并释放整屏像素内存。
  - **轻量纯 Rust 后台落盘**：点击「保存到本地」时，复制裁切后的像素数据交给短生命周期 `std::thread`，使用轻量纯 Rust `png` crate 异步编码写入磁盘，不阻塞 Win32 主消息循环。

- **关键取舍**：
  - **为何选纯 Win32 (`windows` crate) 而非社区高层 crate（`tray-icon` / `global-hotkey` / `winit`）**：避免多套事件循环抢占消息、托盘菜单卡死、无边框遮罩闪烁及传递依赖膨胀，所有窗口与系统交互在同一消息循环中完全可控。
  - **为何选纯 GDI + `png` crate 而非 GDI+ 或 Direct2D/DXGI**：
    - 相比 Direct2D/DXGI，纯 GDI 不初始化 GPU 驱动上下文，不会在截图一次后在进程内残留 20–40 MB 的驱动常驻内存。
    - 相比 GDI+ Flat API，纯 GDI 配合 `png` crate 在 Rust 中 `unsafe` 封装面更小、编码器调用更稳定，便于开发与排错。
  - **为何用短线程落盘而非同步写盘**：避免大尺寸 PNG 压缩短暂卡住主消息循环导致遮罩关闭延迟。

---

## 3. 核心设计 (Core Design)

### 3.1 数据流与核心数据结构

1. **生命周期数据流**：
   - `Idle（待机）`：仅持有隐藏消息窗口、托盘图标、全局热键、`AppConfig`；**零图像内存占用**。
   - `Capturing（抓屏）`：`WM_HOTKEY` 触发 → `BitBlt` 写入 `DibSection`（整屏 BGRA 缓冲）→ 创建全屏选区窗口进入 `OverlayActive`。
   - `Action（执行）`：
     - 复制：裁切选区像素 → 写入剪贴板（`CF_DIB` + `"PNG"`）→ 销毁遮罩并 `drop` 整屏 `DibSection`。
     - 保存：裁切选区像素 → 移交后台 `std::thread` 编码保存 PNG → 立即销毁遮罩并 `drop` 整屏 `DibSection`。
     - 贴图：仅将裁切后的子图生成独立 `DibSection` 交给新 `PinWindow` → 销毁遮罩并 `drop` 整屏 `DibSection`。
     - 取消：直接销毁遮罩并 `drop` 整屏 `DibSection`。
   - `PinClosed（贴图关闭）`：销毁对应贴图窗口并 `drop` 其持有的子图 `DibSection` 及缩放缓存。

2. **关键结构约定**：
   - **配置文件 `config.toml`**（位于 `.exe` 同级目录）：
     ```toml
     # 支持修饰键 Ctrl / Alt / Shift / Win 与主键组合，例如 "F1" 或 "Alt+A"
     hotkey = "F1"
     # 支持绝对路径或相对 .exe 目录的路径；目录不存在时自动创建
     save_dir = "screenshots"
     ```
   - **RAII GDI 包装层（`gdi_raii`）**：为 `HBITMAP`、`HDC`、`HPEN`、`HBRUSH`、`HFONT`、`HICON` 提供实现 `Drop` 的封装类型，确保异常分支与窗口销毁时不会泄漏任何 GDI 句柄。
   - **图像数据结构（`DibBitmap`）**：封装 32 位 top-down `DIBSection`（`biHeight < 0`），持有 `HBITMAP`、宽高及对应 BGRA 像素内存指针，直接支持：
     - GDI `BitBlt` / `StretchBlt` 零拷贝绘制；
     - 按 `RECT` 直接切片裁切子图，供剪贴板、PNG 编码（BGRA → RGB 去除无关 Alpha）与贴图创建复用。

### 3.2 模块与职责划分

- **`app`（程序入口与主消息循环）**：
  - 声明 `#![windows_subsystem = "windows"]` 隐藏控制台。
  - 启动时创建命名互斥锁（`CreateMutexW`）保证单实例运行。
  - 创建隐藏消息窗口（`HWND_MESSAGE` 或不可见顶级窗口，需支持接收托盘回调消息与 `WM_HOTKEY`），统一调度托盘命令、热键事件与贴图窗口列表管理。
- **`config`（配置管理与热键解析）**：
  - 定位 `.exe` 所在目录的 `config.toml`；文件不存在时自动写入默认配置。
  - 解析 `hotkey` 字符串为 Win32 `MOD_*` 修饰键与虚拟键码（`VK_*`）；支持托盘触发「重载配置」。
- **`tray` & `autostart`（系统托盘与开机自启）**：
  - 使用 `Shell_NotifyIconW` 注册托盘图标与气泡通知（`NIF_INFO`，用于错误与状态反馈）。
  - 右键弹出原生菜单（调用前需 `SetForegroundWindow` 并在 `TrackPopupMenu` 后发送空消息防止菜单不消失），菜单项固定为：
    1. `打开配置`（调用 `ShellExecuteW` 用默认编辑器打开 `config.toml`）
    2. `重载配置`（重新读取 `config.toml`，解绑旧热键并注册新热键）
    3. `开机自启`（勾选状态，读写当前用户注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`）
    4. `退出`（注销热键、销毁所有贴图窗口与托盘图标、退出消息循环）
- **`capture`（纯 GDI 抓屏）**：
  - 读取主屏分辨率（`GetSystemMetrics(SM_CXSCREEN / SM_CYSCREEN)`），通过 `GetDC(None)` + `CreateCompatibleDC` + `CreateDIBSection` + `BitBlt(SRCCOPY)` 抓取静态画面。
- **`overlay`（全屏选区遮罩与 3 按钮交互）**：
  - 创建无边框全屏置顶窗口（`WS_POPUP`、`WS_EX_TOPMOST | WS_EX_TOOLWINDOW`），使用内存双缓冲（`WM_PAINT` + `WM_ERASEBKGND` 返回非零）消除闪烁。
  - 绘制内容：原图背景 + 半透明暗色遮罩（可用 `AlphaBlend` 或预计算暗化副本实现）+ 选区内原图高亮 + 1px 选区边框 + 3 个自绘文字/图标按钮（`复制` / `保存` / `贴图`）。
  - 交互状态机：
    - `Idle`：等待左键按下开始拖拽。
    - `Selecting`：拖拽确定选区矩形（自动规范化反向拖拽坐标）。
    - `Selected`：选区确定后显示 3 按钮；支持拖动选区内部平移、拖动四边/四角微调尺寸；支持**双击选区内部直接复制**。
    - 取消规则：按 `Esc` 或点击鼠标右键直接退出截屏（或在 `Selected` 态右键取消选区/直接退出，推荐右键直接退出以符合极简心智）。
- **`actions`（剪贴板与静默落盘）**：
  - **剪贴板**：`OpenClipboard` → `EmptyClipboard` → 写入标准 24 位或 32 位 `BI_RGB` 格式的 `CF_DIB`（注意 DIB 字节对齐与透明通道清零/剥离，防止微信/QQ/浏览器粘贴出黑底），同时注册并写入 `"PNG"` 剪贴板格式提升通用兼容性 → `CloseClipboard`。
  - **静默保存 PNG**：将裁切后的像素拷贝为 RGB `Vec<u8>`，在独立 `std::thread` 中确保 `save_dir` 存在后生成 `shot_YYYYMMDD_HHMMSS.png`（同秒重名追加 `_1`、`_2`…），编码写盘；失败时通过自定义窗口消息通知主线程弹出托盘气泡。
- **`pin`（置顶贴图窗口管理）**：
  - 每个贴图对应一个独立无边框置顶窗口（`WS_POPUP`、`WS_EX_TOPMOST | WS_EX_TOOLWINDOW`），不占任务栏，支持同时存在多个实例。
  - 外观：绘制图片内容 + 窗口最外圈 1px 细边框（如中性浅灰/深灰双色或低饱和灰线），防止纯白截图贴在白色背景下边界不可见。
  - 交互：
    - 左键按下拖动窗口（支持 `WM_NCHITTEST` 返回 `HTCAPTION` 或手动 `SetWindowPos` 拖动，注意不要与左键双击冲突）。
    - 鼠标滚轮以窗口中心或鼠标位置为锚点缩放，缩放范围限制在 `20%–500%`（且限制最小宽高如 `>= 32px`）。缩放渲染使用 GDI `SetStretchBltMode(HALFTONE)` + `SetBrushOrgEx`，或按当前缩放尺寸对子图做一次高质量 CPU 重采样并缓存为 `DibBitmap`，保证缩放后文字清晰锐利。
    - `Esc`（窗口有焦点时）或左键双击：关闭当前贴图窗口并立即释放其位图与缓存。
    - 右键菜单：`复制` / `保存` / `恢复原尺寸 (100%)` / `关闭`（复用了 `actions` 模块的复制与静默保存逻辑）。

### 3.3 边界条件与异常处理

- **重复启动**：`CreateMutexW` 返回 `ERROR_ALREADY_EXISTS` 时直接静默退出，不弹出多余报错框。
- **热键冲突或配置错误**：`RegisterHotKey` 失败或 `config.toml` 解析出错时，程序**不得 panic 或退出**；通过托盘气泡提示具体错误（如热键被占用或配置语法错误），保留托盘允许用户修改配置后点「重载配置」恢复。
- **截图态防重入**：`overlay` 窗口处于激活状态时，忽略再次触发的 `WM_HOTKEY`。
- **零面积/极小选区**：仅单击未拖拽或拖出宽高 `< 4px` 时，视为无效选区，不弹出 3 按钮栏，允许用户直接重新拖拽。
- **3 按钮防贴边裁切**：默认显示在选区右下角外侧；若选区靠近屏幕底部或右侧导致按钮溢出屏幕，自动翻折至选区上方或选区内部右下角，保证始终完整可见可点击。
- **剪贴板被短暂占用**：`OpenClipboard` 在 Windows 上偶发被其他进程锁住，失败时做极短重试（如重试 3 次，每次间隔 15–30ms）；仍失败则弹托盘气泡提示。
- **保存路径异常与重名**：目录不存在时自动递归创建；同秒内多次保存自动递增后缀（`_1`, `_2`）不覆盖旧图；磁盘无权限或路径非法时弹托盘气泡提示。
- **贴图焦点与关闭**：确保贴图窗口左键拖动与左键双击不会互相吞事件（若使用自定义 `WM_LBUTTONDOWN` / `WM_MOUSEMOVE` 拖动，窗口类需带 `CS_DBLCLKS` 样式以稳定接收 `WM_LBUTTONDBLCLK`）。

---

## 4. 待本地 Agent 核实的假设 (Assumptions to Verify)

> ⚠️ 本文档在未访问本地代码库的情况下起草，桌面 Agent 在生成实施计划（writing-plans）前，请先核实以下内容：

1. **项目路径与初始化状态**：确认目标工程是在新建空目录还是已有仓库中初始化，并确认 crate 名称与最终可执行文件名称。
2. **本地工具链环境**：确认本机已安装可用的 Rust 工具链（`rustc`、`cargo`）及 MSVC 链接器（Visual Studio Build Tools），且能正常拉取 crates.io 依赖。
3. **依赖版本与最小 Feature 集合**：确认 `windows` crate 的最新稳定版本，并按需仅开启本设计用到的 Win32 features（如 `Win32_Foundation`、`Win32_UI_WindowsAndMessaging`、`Win32_UI_Input_KeyboardAndMouse`、`Win32_UI_Shell`、`Win32_Graphics_Gdi`、`Win32_System_DataExchange`、`Win32_System_Memory`、`Win32_System_Threading`、`Win32_System_Registry`、`Win32_System_LibraryLoader` 等），避免开启无关 feature 拖慢编译；确认 `png`、`serde`/`toml`（或轻量手写 KV 解析器）及时间格式化 crate 的具体版本。
4. **托盘图标资源**：确认采用内置简单 `.ico` 资源文件编译嵌入，还是在启动时通过 Win32 API 动态生成一个极简 `HICON`，确保不依赖外部图片文件即可单文件运行。
5. **默认配置偏好**：确认 `config.toml` 自动生成时的默认 `hotkey`（本文暂定 `"F1"`）和默认 `save_dir`（本文暂定相对路径 `"screenshots"`）是否符合用户期望。
6. **贴图缩放画质实测**：在实现阶段对比纯 GDI `HALFTONE` 与轻量 CPU 重采样缓存在缩放到 `50%`、`75%`、`150%` 时对代码/文字截图的清晰度差异，选择更清晰的方案并确保不引入明显卡顿。

---

## 5. 验收标准 (Acceptance Criteria)

- **构建与形态**：
  - `cargo build --release` 无报错编译通过，生成独立 `.exe`。
  - 双击运行无控制台黑框弹出；重复启动第二个实例时第二个进程自动静默退出，托盘仅存在一个图标。
- **后台资源占用与零泄漏**：
  - 启动待机状态下，任务管理器中 CPU 占用为 `0%`，内存占用处于极低水位（目标 `< 10–15 MB`）。
  - 连续执行 20 次「截图 → 取消 / 复制 / 保存 / 贴图后关闭」循环后，任务管理器中的**内存占用**和 **GDI 对象数（GDI Objects）**回落至待机基线，无持续增长。
- **托盘与配置**：
  - 首次运行无 `config.toml` 时自动在 `.exe` 同目录生成默认配置。
  - 托盘右键菜单响应及时、点击菜单外区域可正常收起；修改 `config.toml` 中热键并点击「重载配置」后，旧热键立即失效、新热键立即生效；热键冲突或配置写错时弹出气泡提示且进程不崩溃。
  - 切换「开机自启」能正确写入/删除当前用户 `HKCU\...\Run` 注册表项并同步菜单勾选状态。
- **抓屏、选区与 3 按钮**：
  - 按下全局热键后屏幕瞬时冻结，拖拽框选及调整边角流畅无闪烁；选区靠近屏幕四边时 3 按钮不溢出屏幕。
  - 选区双击可快捷复制；`Esc` 或右键可立即取消退出；截图过程中再次按热键不会触发重入异常。
- **复制与静默保存**：
  - 点击「复制」后，可将截图正常粘贴到微信/QQ、浏览器输入框、Word/Markdown 编辑器中，无黑底、无裁切错位。
  - 点击「保存」后，无弹窗静默在配置目录下生成可读 PNG 文件；目录不存在时自动创建；1 秒内连存两张自动编号不覆盖。
- **置顶贴图窗口**：
  - 点击「贴图」后生成独立置顶窗口且不占用任务栏，可同时存在多张贴图。
  - 支持左键流畅拖动、滚轮缩放（20%–500% 范围内文字清晰可读）、1px 细边框在纯白背景下清晰可辨；支持 `Esc`/双击关闭，以及右键菜单的「复制 / 保存 / 恢复原尺寸 / 关闭」全部正常工作。