# 可选 Jev 客户端

当前 Agent 执行链、harness 与 G2T 的职责，以及发现流程的实现边界见
[Agent harness 架构](agent-harness-architecture.md)。Jev 是现有客户端实现，
其他 harness 也可通过 G2T 协议接入。

GUI2TUI 是主仓库，`integrations/jev-anything` 是指向
[Chenhzjs/Jev-Anything](https://github.com/Chenhzjs/Jev-Anything) 的可选 Git
submodule。Jev 客户端保持独立历史，根仓库固定它的确切提交。普通 Rust 构建和
Human TUI 不依赖 Python、模型密钥或子模块初始化。

## 获取与安装

已有 GUI2TUI checkout：

```sh
git submodule update --init -- integrations/jev-anything
```

或者首次获取两个仓库：

```sh
git clone --recurse-submodules https://github.com/Chenhzjs/GUI2TUI.git
```

在 Python 3.10+ 的虚拟环境中安装客户端及离线 token 计数依赖：

```sh
python -m pip install -e 'integrations/jev-anything[tui]'
jev-anything-tui --help
```

`--tokenizer-json` 指向用户提供、与所选模型相容的离线 `tokenizer.json`。
仓库不包含分词器文件，不自动下载，也不会在计数不可用时绕过输入预算。
通过环境配置 `DEEPSEEK_API_KEY`；不要把密钥写进命令参数或任务 trace。
当前 TUI 客户端使用 DeepSeek，完整文档比较入口 `jev-anything-native`
则保持显式 provider 选择。

## 连接原 GUI

在运行目标 GUI 的 Linux 主机、容器或 macOS 桌面中构建桥接程序。

```sh
cargo build --release --locked --bin gui2tui --bin gui2tui-agent
```

Linux 桥接程序须使用目标应用所在的桌面、D-Bus 和 AT-SPI 会话。macOS 通过
系统辅助功能连接当前桌面，授权方法见 [macOS 安装](../README.md#macos-desktop-from-source)。
在已配置的同一会话中运行，例如：

```sh
jev-anything-tui \
  --goal '完整的用户目标' --text '明确提供的非秘密字面值' \
  --tokenizer-json /path/to/tokenizer.json \
  --max-steps 12 --max-actions 12 \
  --max-prompt-tokens 12000 --max-input-tokens 40000 \
  --trace /path/to/new-private-trace.jsonl \
  --bridge ./target/release/gui2tui-agent --session desktop --app 'Observed app' --spatial-tui
```

trace 必须使用新路径，其父目录应由用户私有保存。view v46 / reader v36 的默认模型输入包含
当前 Human TUI 文字、画面上可用操作的 ID 和参数域，以及可见目录项和反馈来源的定位引用。
打开目录、正文或详情后，下一帧传递实际显示的内容。完整 AX、屏外候选和原始回读保存在本地。
任务头固定，后续轮次追加模型原回复和状态更新。会话身份、执行回执及预算随协议传递。默认最多
12 次模型决策和 12 个操作尝试；一次 batch 最多 4 个本次已公开对象。
缓存命中、模型 done、动作回读与独立任务完成各自记录。

当前开发版的 Human F3 和 Agent `open_actions`（不带查询）提供同一公共菜单/对象目录。
`enter_group` 可以携带当前页目录行的 `entry_ref` 直接只读进入，或进入当前选择；
`leave_group` 返回，`next_page` / `previous_page` 按实际视口翻结果页。Human F3 的
Ctrl+PgDn/PgUp 使用同一分页方法，普通 PgDn/PgUp 仍滚详情。目录导航不接受
query/context/exact；旧引用、owner/scope 变化或父路径变化会被拒绝。
目录行只提供来源事实，具体 GUI 操作仍须取得当前
`visible_bindings` 的 operation ID 后显式 execute。非空查询继续搜索全部原有公共操作。
目录不会把未 Showing 的菜单伪装成 Showing，也不会预测尚未创建的对话框控件。
此前协议 view v9 / reader v16 / prompt v22（incremental v3）。保留 reader v10 的实际
导航元数据和查询回执；同一当前正向 find_action/find_command 结果的重复查询会被跳过，
反馈后仍连续重复则 stalled。显式刷新、换路、GUI 写入后可重搜；负向或失败查询不复用。
这不证明分支覆盖或任务完成，也不会恢复历史操作引用。单个操作的
`accepted:null/effect:unknown` 回执若身份匹配并获得同 owner 的更新观察，循环会保留
unknown 并继续决策；原操作受精确来源 guard 禁止重放。传输不确定、畸形回执和 batch
unknown 不走此恢复路径。继续决策不等于确认成功。
本地机制验证不代表模型已能低成本完成发现。

reader v15 / prompt v21 默认把 `{"kind":"done"}` 作为模型自行报告的停止信号：
立即结束，不要求 evidence / goal_review，也不追加 fresh 完成复核。可选 reason 用于说明
模型判断。返回 `status=model_completed`、`completion_basis=model_reported`，
`task_completed` 仍为 null；研究完成率由独立 oracle 记录。模型认为完成和实际任务完成
分别计数，不能把前者自动当成功。首次 abstain 仍可在原预算内得到一次 fresh 探索复核。
`termination_review` v4 明确给出 completion_policy、done_evidence_required 和
done_review_enabled；默认后两项为 false。GUI执行、scope、identity及unknown重放guard不变。

旧 reader v11–v14 的强制完成证据/goal_review/typed验证条件保留为历史实验条件。
仅显式 `run_tui(..., verify_completion=True)` 才启用证据校验，配合 terminal_review
启用旧有界完成复核。`validate_plan` 直接调用为兼容已有证据检查工具仍默认校验证据；
产品循环显式传入 `verify_completion=False`。已有冻结运行和成绩不回改，当前条件需单独验证。
文本基线和其它已公开事实继续供模型判断使用，不再成为默认 done 的硬门槛。

view v9 / reader v16 / prompt v22 增加 Rust 选择的 `scope_surface_public_sources`：当前
InteractionScope 允许的 StatusBar / Toolbar / Sidebar 来源，含AX已公开但当前未Showing
或被终端overlay覆盖的对象。Reader只按引用复制小量 `scope_surface_public_state`，不扩展
子树或增加操作。`showing_state` 是原始AX Showing的显式读取：成功Component读取可为
known/false；失败、未公开、边界与密码来源保持unavailable/not_exposed/redacted，不能猜false。
它不代表截图遮挡可见性。这些结构化事实可供本地检查和显式 evidence 模式使用。

`operation_reentry` v2 保留先前scope-cycle例外，另允许同scope的一次明确新交互：先前
无参数action被接受；同一精确来源和同一公开能力的完整新鲜原始Checked标志发生变化。
`eligibility` 给出 before/current flag与观察编号；这不是把普通MenuItem的not_exposed
改成unchecked，也不证明动作效果或任务完成。须显式new_interaction=true，按当前绑定重新
fresh校验；不自动重放、不复用旧ID、不改旧receipt。状态读取失败/partial、焦点变化、
标志未变、能力变化、unknown delivery、带参数操作与batch均不走新例外。not_attempted
保留本次机会但仍须新观察和新决策。当前公开状态又变了时，原机会不再自动匹配。

通用提示要求写入前利用已有状态，unknown不等于false；一个控件的Checked/焦点不能
自动证明另一个表面的显隐。标签/描述无法确定功能时，先使用已有只读发现工具。
没有Properties等任务专用别名、品牌/路径规则、自动反向点击或新的完成证据门槛。
当前仅完成本地机制/实景资格验证，真实模型收益尚未建立，不继承旧版本成绩。

客户端也可在宿主机运行，经显式配置的 `docker exec -i` 调用同一 GUI 容器中的
桥接程序；`--bridge` 后是完整桥接命令。Jev 的 Dockerfile 固定了兼容的 GUI2TUI
源提交并包含 `gui2tui-agent`，但旧 workbench 与新 TUI runner 是不同入口。
不能仅在旧网页模型菜单中切换后，就认为使用了这条新链路。

## 录制、接管与版本维护

### 原生终端 F7 工作流中心

在 Scene 中按 **F7**，进入可选 Jev 终端工作流中心。它使用同一 Rust renderer
生成的当前 TUI 文字，按终端尺寸浏览，并提供录制与结果菜单。当前文本编辑或其他
覆盖界面需先关闭。普通 Human TUI 不需要安装 Jev；工作流客户端缺失时会给出提示。
本入口要求同次源码构建的 `gui2tui` 和 `gui2tui-agent`。本轮没有改动既有 Docker
构建 pin 或部署服务，旧二进制不包含这个入口。

在 Linux 和 macOS 上，按上文初始化子模块并安装客户端，即可获得
`jev-anything-console`。F7 会针对 TUI 已选中的应用实例启动同一构建中的桥接程序。
如果客户端未加入 `PATH`，可以显式指定入口。

```sh
gui2tui --session desktop --app 'Observed app' \
  --workflow-client /path/to/venv/bin/jev-anything-console
```

1. 选择“开始录制”，填写流程名称和目标。
2. 选择当前公开操作，核对定位名称、上下文、非秘密输入及本步结束条件，再明确执行。
   控件定位使用 Rust 的 `find_control`；F3 操作和命令也有显式入口。同名多对象保持歧义。
3. “保存草稿”保留实际执行和公开检查点证据。草稿尚不能回放。
4. “审阅并确认草稿”逐项显示操作、参数槽位和结束条件。确认后另存已确认流程；
   草稿若在审阅后被改动，确认会被拒绝。
5. 选择已确认流程，提供本次非秘密参数，核对初态后明确发起回放。参数值不写入
   已确认流程，保存的是参数槽位。每一步重新观察、定位并经过 G2T 权威执行链。

这条日常录制与回放路径调用模型 **0 次**。导航不激活 GUI。录制时重新定位的对象
必须与用户刚选的精确公开来源一致；回放没有历史 operation ID 或匿名动作兜底。
目标不可区分、来源变化或检查点不能成立时，会记录原因并停止。原语效果 unknown
不能满足“原语回读已确认”的检查点；其他公开检查点需实际成立，同一未知动作不重放。
UI 不通过 accepted 或控件名称推断任务成功。
首版保存流程要求控件有公开原名，并能由 Rust 选择器结合上下文唯一定位；未命名或
无法区分的对象不会用运行时编号生成持久定位。原生 F3 中的公开能力保持原有行为。
当前参数表单按行输入；已有 API/JSON CLI 继续支持完整字面值供给。
交互终端使用 Python 标准 `readline` 行编辑，避免内核普通按行缓冲造成长输入截断。
输入不加入行编辑历史；实际执行证据和公开回读仍保留在私有记录中。

运行结果显示已通过的步骤、停止位置、原因及未执行余项。结果菜单可以查看历史记录。
“核对整体任务结果”单独保存用户声明，独立任务完成字段保持原义；流程确认、模型结束、
人工恢复和用户核对分别记录。原生界面返回后也显示最近流程结果并重新读取 GUI。

默认目录是 `$XDG_DATA_HOME/gui2tui/workflows`，未设置时使用
`~/.local/share/gui2tui/workflows`。可用 `GUI2TUI_WORKFLOW_DIR` 指定目录。
目录须由当前用户私有持有，记录以随机文件名和 0600 权限新建，不覆盖旧记录。
草稿和运行证据可能包含公开应用内容，应保存在私有位置。

录制人工步骤时必须声明恢复后的公开控件或 Reader 文本检查点。通过
`GUI2TUI_HUMAN_VIEW_FILE` 配置已有的私有桌面入口文件，用户在同一原 GUI 中操作，
然后输入 `RESUME` 或 `CANCEL`。入口文件内容不会读入流程或模型；恢复后重新观察，
不合成 GUI 回执。这里没有创建或部署桌面服务。

F7 期间原生主界面交出终端并停止自身交互，客户端桥接只选择原应用的精确公共
BackendLocator；应用消失时拒绝按名字换绑。客户端关闭其桥接后，原生界面恢复终端、
核对原应用并刷新。两个 CLI 使用独立 runtime，没有新增 daemon 或共享旧授权。

AI TUI CLI 另提供 `--progress`，将步骤、回执、用量和停止原因输出到 stderr，stdout
继续保留 JSON；没有更改模型输入或追加式缓存前缀。

- `jev-anything-workflow` 提供录制、审阅确认和零模型回放；不会自动匹配相似任务。
- `jev-anything-human-view` 是显式配置的原桌面接管工具。远程查看依赖和端口需要
  用户配置；密码与视觉验证留在原 GUI，恢复后重新观察。
- [客户端 README](https://github.com/Chenhzjs/Jev-Anything/blob/main/README.md)、
  [TUI 协议与预算](https://github.com/Chenhzjs/Jev-Anything/blob/main/docs/TUI_READER.md) 和
  [工作流与人工接管](https://github.com/Chenhzjs/Jev-Anything/blob/main/docs/WORKFLOWS.md)
  可在 fork 网页阅读；初始化子模块后也可本地阅读其固定版本。
- [G2T Agent 协议](agent-protocol.md) 由 Rust 核心维护；Python 不复制语义组织，
  模型输出不赋予操作权限。unknown 不自动重放，批量不是原子事务。

更新客户端时，在子模块中检出已发布且兼容的提交，再提交父仓库 gitlink。
不要以 `git submodule update --remote` 代替固定版本的常规安装，也不要将现有
独立开发 checkout 移入或覆盖到子模块目录。Jev Docker 的 GUI2TUI 构建 pin
需要单独审阅，不能由父仓库 gitlink 自动推导。

reader v12使用Rust声明的搜索覆盖空间和当前目录直接子项预览。preview是只读标签，仍需进入目录取得当前操作引用。exploration会标明旧查询的观察/作用域，以及当前分组是否曾进入；访问状态不等于覆盖完成。planning_budget的余量包含即将发出的请求，provider重试同样消耗余量；实际input/时间/全局闸门可能更早停止。无查询的open_actions/open_commands不能带context。
