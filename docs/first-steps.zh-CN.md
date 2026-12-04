# 几分钟开始使用 GUI2TUI

人类 TUI 模式不需要模型或 API 密钥。Linux 可以使用发布版，安装和 Managed
环境配置见 [Getting started](getting-started.md)。macOS 和 Windows 从源码构建，
使用系统的辅助功能接口直接连接当前桌面。

## 先打开应用

应用已经在当前 Linux 桌面会话运行时，打开终端执行以下命令。

```sh
gui2tui --session desktop doctor
gui2tui --session desktop
```

macOS 用户先在 **系统设置 → 隐私与安全性 → 辅助功能** 中授权启动 GUI2TUI 的应用，
例如「终端」。打开目标 GUI，再从源码目录运行以下命令。

```sh
cargo build --locked --bin gui2tui
./target/debug/gui2tui --session desktop doctor
./target/debug/gui2tui --session desktop
```

macOS 后端支持发现正在运行的应用及其公开窗口、调用公开的命名动作，并把文本写入
公开可写的字段，再从原应用回读确认。

Windows 用户先在当前登录的桌面打开目标 GUI，再从源码目录运行以下命令。

```powershell
cargo build --locked --bin gui2tui
.\target\debug\gui2tui.exe --session desktop doctor
.\target\debug\gui2tui.exe --session desktop
```

Windows 通过 UI Automation 枚举可访问的窗口。输入框公开可写的 Value 模式时，
用 `F3` 找到 **Edit text**，再用 `Ctrl+S` 写入并从原输入框回读。

方向键选择应用，Enter 进入，按 `/` 筛选。列表为空时，先在同一会话启动应用，再按
`r` 刷新，或按 `d` 检查连接。Linux 用户可以按 Getting started 创建 Managed 会话，
然后用 `--session managed` 连接该会话中的应用。

## 先记住五个键

| 按键 | 用法 |
| --- | --- |
| Tab / Shift-Tab | 在当前区域移动高亮控件。 |
| Enter | 使用控件、进入文本编辑、选择选项，或阅读正文。 |
| F3 | 搜索当前交互作用域中的公开动作；输入名称，方向键选结果，再按 Enter。 |
| Esc | 关闭面板或取消本地编辑；在主界面按 Esc 会退出程序。 |
| F1 | 查看当前面板的帮助；上下键滚动，Esc 返回。 |

Tab 找不到需要的区域时，按 F6 切换区域；同一区域有多个面板时用 Ctrl-Tab。
不必记住所有快捷键：先看高亮位置和底部提示，需要其它动作就用 F3。

第一次可以试着选中文本字段、Enter、输入少量内容，再按 Esc：这会取消本地
编辑，不写回 GUI。确定要应用时，用 Ctrl-S，只应用文本并检查原 GUI 回读。
普通 Enter 还可能请求应用公开支持的提交，因此只想改文本时优先用 Ctrl-S。
编辑状态下 q 和 ? 都是普通文本，帮助用 F1。

多行纯文本满足编辑条件时，可以配置 `[interaction.complex_text]`，聚焦后按 `e`
打开外部编辑器。编辑器退出后，GUI2TUI 检查原字段有无并发改动，再通过辅助功能
写回并回读核对。[编辑器配置](configuration.md)

正文用 Enter 进入 Reader；`/` 搜索已加载文本，在搜索页按 Ctrl-F 继续搜索公开
正文，Esc 返回。

## 怎样理解提示

- **read only / action unavailable**：当前默认操作不可用；F3 可能仍有其它公开动作。
- **未命名 / no public title**：应用没有提供这个名称。上下文可以辅助辨认，编号和顺序不证明对象用途。
- **not read / read failed / partial**：未读、读取失败或只有部分覆盖，不代表其它内容和动作也不可用。
- **unknown result**：交付或效果尚未确认。先查看当前界面，主界面按 r 重新观察，再决定下一步；不要直接重复可能已生效的动作。

`b` 返回应用选择；`q` 或 Ctrl-C 退出。F4 资源、F7 工作流和外部编辑器属于可选
功能，正常使用不依赖它们。密码输入和视觉验证可能需要通过获准的人工接管操作原 GUI。
