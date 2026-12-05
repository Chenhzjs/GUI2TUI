# GUI2TUI 的 Agent harness 架构

本文描述 2026-11-02 本地开发工作树中的当前架构，以及尚未验证的模型发现收益。
它不是发布说明，也不代表只检出父仓库 HEAD 就能复现当前客户端。
协议字段以 [Agent 协议](agent-protocol.md) 为准，运行方式见
[可选 Jev 客户端](jev-client.md)。

[已有证据] 当前系统已经具有 Agent harness：观察、模型请求、计划校验、工具调度、
执行后观察、预算、重试、历史与停止逻辑主要实现在 Jev 的 TUI 客户端中。
G2T 提供独立的 JSONL 协议；其他客户端可以使用同一协议。当前实现没有完成独立、
多模型、多客户端通用 harness 产品的验证。

## 1. 三层职责

| 层 | 当前职责 | 当前实现位置 |
|---|---|---|
| G2T 语义与执行层 | 公共 AX 获取、共享 TuiDocument、Human TUI 组织、局部视图、导航、公开能力、fresh 权威校验、执行与回读 | Rust；`gui2tui-agent` 提供 JSONL 边界 |
| Agent harness | 构造模型输入、保留会话、解析计划、校验当前模型接口允许的操作和参数、调用 G2T、记录历史、管理预算及停止 | Jev 的 `tui.py`、`native.py` 和 provider 客户端 |
| 独立评测层 | 冻结任务和初态、资格检查、配对调度、独立 oracle、GUI 审阅、实际请求及成本账本 | `tests/research/tui_evaluation` 及独立证据目录 |

本文的 Agent harness 指任务运行循环；评测代码中的 harness 还包括测试环境搭建和
实验控制，两者职责不同。oracle、正确答案、参考动作和评测截图不能进入模型输入。

Rust 是唯一 GUI 语义组织器。Python 机械读取 Rust 发布的来源和字段，管理传输与
循环。公共入口的层次、区域和对象身份应来自 Rust。Human TUI 的普通运行不依赖
Python、模型密钥或 Jev。

## 2. 当前执行链

```mermaid
flowchart LR
    GUI[原 GUI] -->|公共 Accessibility| G2T[Rust G2T]
    G2T -->|TUI 视图、公开事实和操作| Harness[Agent harness]
    Harness -->|模型消息| Model[模型]
    Model -->|JSON 计划| Harness
    Harness -->|JSONL 导航或执行请求| G2T
    G2T -->|权威校验后的后端操作| GUI
```

1. **建立 runtime。** 当前 Jev bridge 启动一个持久 `gui2tui-agent` 进程，或通过
   显式配置的命令连接到同一 GUI 环境。该 Rust runtime 持有应用选择、session、
   generation、观察与操作注册表；不是无状态的模型点击代理。
2. **读取和组织。** harness 调用 `observe_tui_text`。Rust 从公共 AX 获取事实、
   正文、状态、关系和能力，生成共享 TuiDocument，并通过 Human TUI 的组织和
   renderer 输出实际终端视图。
3. **构造模型输入。** 完整公共文档保留在本地。默认模型输入是当前局部 TUI、
   少量辅助公开事实、当前操作引用、导航工具、用户 literals 和完整历史。
4. **模型返回计划。** 模型通过返回一个 JSON 对象提出导航、执行、结束或其他
   已支持计划；Jev 解析并转换成 G2T 请求。当前客户端不是把模型输出当 shell 命令执行。
5. **分层校验。** harness 先核对格式、可见操作引用、参数及预算。G2T 再 freshly
   核对 session、generation、scope、精确身份/locator、当前能力和操作 ticket，
   通过后调用正常后端执行链并取得 acceptance 与权威回读。
6. **继续循环。** 单项执行后 harness 获取 fresh 观察；导航和批量响应也带回当前
   视图/观察。下一轮据此重新决策，不沿用历史操作 ID 或自动重放 unknown 操作。

执行前复核不构成原子事务。旧 locator 被拒绝，也不意味着程序已自动找到正确替代对象。

## 3. 模型收到什么

| 输入 | 含义与边界 |
|---|---|
| 固定任务头和 literals | 用户目标及明确提供的非秘密参数；同一任务内不改写 |
| `tui_view` | 当前实际 Human TUI 局部视图、焦点、Reader/palette 状态和导航工具；不是完整文档 |
| `visible_bindings` | 当前 TUI 模型路径允许执行的精确操作 ID；对象编号不等于操作 ID |
| `visible_public_state` | 可见绑定及实际绘制的只读来源的公开事实 |
| 当前 scope / region / reader 事实 | 机械跟随 Rust 发布的当前来源引用；只读上下文不增加执行权限 |
| `recent_operation_readbacks` | 当前重新观察到的精确既往操作来源；历史回执本身不成为新权限 |
| `done_evidence_scope` | 当前允许引用的事实及检查类型；不代表完整任务已完成 |
| 历史、导航结果和进展 | 原始模型回复、动作、拒绝、receipt 和公开状态变化；状态未变不等于任务失败或成功 |
| `termination_review` | 默认只复核首次放弃；模型 done 立即停止。v4明确是否启用可选完成证据检查，不提供评测答案 |

当前开发工作树为 TUI view v9、reader v16、prompt v22、incremental v3；研究控制器可以
另加明确版本后缀。任务头固定，后续消息追加；同包完全重复内容可无损引用，动态状态可
增量表达，原始 assistant 回复与完整历史保留。历史仍会增长；前缀相等不证明 cache hit。

完整文档是明确命名的研究对照，不是当前默认输入。Structured + 导航也不等于每轮输入
全部原始 AX；它是另一个观察接口，不能直接称为等信息组织消融。

底层 JSONL 完整观察还可供其他显式客户端模式使用。`visible_bindings` 的限制属于当前
TUI 模型路径的接口政策；G2T 自身的执行权威始终绑定它实际发布、fresh 校验的原始能力。
替换 harness 后进行接口比较，必须重新核对信息范围、操作集合与参数权限是否相同。

## 4. 模型怎样调用

| 模型计划 `kind` | 当前作用 |
|---|---|
| `navigate` | 调用已公布的区域/控件切换、操作/命令查找、Reader 阅读等本地导航；不激活 GUI |
| `execute` | 执行一个当前公开操作；参数只引用已有 literal 索引 |
| `batch` | 最多四个本次已公开的不同操作；逐项复核，遇到中断或 unknown 不自动执行余项 |
| `observe` / `wait` | 重新观察或短暂等待；受循环、预算和停滞策略约束 |
| `done` | 引用当前机器可核对事实，申请结束模型循环 |
| `abstain` / `handoff` | 停止或进入已配置的人类原 GUI 接管流程 |

例如，模型可提出以下只读查找；`公开标签` 是示意词，实际查询取公共标签/路径文字：

```json
{"kind":"navigate","action":"find_action","query":"公开标签","exact":false}
```

harness 将它转换成携带当前 `observation_id` 的 `tui_navigate` 请求，经 stdin/stdout
JSONL 发送给 Rust。Rust fresh 获取观察，在公共标签中查询并返回新视图、匹配和操作引用。
查找或聚焦不会执行 GUI。只有拿到当前对应操作后，模型才可提出：

```json
{"kind":"execute","operation_id":"EXACT_CURRENT_VISIBLE_ID","literal_index":null}
```

这里的 ID 是占位说明，实际必须取刚收到的 `visible_bindings`。有参数时，Jev 将合法
`literal_index` 转成用户提供的值，再调用 JSONL `execute`。旧观察会被消费；不能把原 ID
当持久定位或在应用重启后按名称换绑。

模型的 `open_actions` 是打开本地操作 palette；执行原 GUI 的菜单入口则需要调用该入口
当前公开的操作。尚未产生的对话框控件不能提前列为可执行目标。

## 5. 回读与结束的含义

必须分别记录 delivery、accepted、primitive effect、AX readback、model done、独立
task completion、unknown、step limit。`done` validator 检查引用事实是否成立，无法仅凭
自然语言目标证明这些事实与所有目标条件都相关。当前循环返回 `model_completed` 时，
独立 `task_completed` 仍可为未知；实验 evaluator 在另一层作出判断。

完整公共 Text 的指纹可检查精确 UTF-8 内容是否保持一致，但不能把 cache preview 提升为
完整正文，也不能单独证明其他设置目标。AX partial/unavailable 继续保留其边界。
评测中可独立审阅原 GUI 截图，截图不成为生产语义来源或模型输入。

网络或非法 JSON 的有界重试只重试 provider 请求，仍消耗调用和 token 预算，不重放 GUI。
拒绝、失败和达到预算的成本都保留；unknown 不自动执行同一操作。

单个 execute 的回执若明确为 `accepted:null/effect:unknown`，且 operation/observation
身份匹配、随后得到同 owner/generation 的更新观察并能保存精确来源 guard，循环可以
保留原回执继续决策。只允许阅读或选择其他当前公开操作，同一未知操作不得重放。
缺失/错误回执、传输不确定、owner 变化和 batch unknown 仍停止。继续运行不表示原
操作成功，最终完成仍需独立 evaluator。

## 6. 已有发现工具与当前缺口

[已有证据] 当前已有区域/控件切换、操作与命令 palette、公共字面查询、焦点操作发现提示、
Reader、正文查找和翻页。模型能够调用已发现的功能。

[已有证据] 已完成的输入复核显示，若干失败运行中，正确入口虽然存在于本地 AX，却没有
进入模型实际收到的局部状态。一次 Pluma `open_actions` 有 949 项、当轮显示 11 行，模型
未看到 Preferences 后又回到目标字面搜索。开发者知道路径的正对照证明可调用性，不能
单独证明默认接口的低成本可发现性。详见
[实际输入复核](research/model-failure-input-audit-20261101-001926-2py6zrnf/REPORT.md)。

[已有证据] 本地实现已在 Human F3 与 `open_actions` 中增加公共菜单/对象目录，
并接入只读 `enter_group` / `leave_group`、实际目录页和来源导出。非空查询保留原有
全局公共操作搜索。目录不改写 Showing，也不增加执行权限。

当前实现支持的发现路径是：

```text
观察当前局部状态 → 浏览公共入口 → 逐层展开/查询
    → 执行当前公开入口 → fresh 读取新出现的控件 → 继续决策
```

[已有证据] reader v10 在任务循环中加入 `exploration` 记账。它只比较两种研究接口均保留
的 Rust 导航元数据、记录实际查询回执，不从本地完整文档提取隐藏分支，不推断任务路径。
`navigation_metadata_seen_before` 只表示元数据重复，不表示正文已读完、分支已穷尽或 GUI
没有进展；原 `observation_progress` 仍单独表示公共 GUI 事实比较。

`find_action` / `find_command` 的正向结果（focused、suggested、ambiguous）若仍是同一
session/generation/scope/observation 的当前结果，原样重复查询将跳过工具调用，保留原提议
并追加 `navigation_duplicate` 事件和反馈。模型可检查当前结果、换路或显式 observe 刷新。
收到反馈后再次连续原样重复，以 stalled 停止，不算任务成功。负向、失败、不可用、未完成
查询不复用；任何实际导航、显式刷新、GUI 写入或接管都会退休当前复用记录。返回父级、
翻页和进入分支不受此规则阻断，也不恢复旧 operation_id 或 entry_ref。

去重只拦截仍停留在当前正向查询结果上的重复，不会自动跳过历史页面、查询新目录或
代替模型选择分支。尚未增加设计提案中的完整分支覆盖或自动 GUI 撤销。
重复提议已经发生的模型请求仍计成本；本地测试和历史 trace 审查不能证明新版本模型收益。

[已有证据] reader v15 / prompt v21 默认把模型 `done` 当作停止决定，立即返回
model_completed / completion_basis=model_reported / task_completed=null，不要求证据清单，
不追加完成复核，也不为收尾自动操作GUI。独立 evaluator 判断真实目标效果。首次 abstain
的有界探索复核保留；GUI操作的G2T fresh authority和未知操作guard不变。
下文旧完成复核只在显式 run_tui(..., verify_completion=True) 条件下保留，属于不同实验条件。

[历史条件] reader v11 / prompt v17 对首次 `abstain` 和首次 `done` 各提供至多一次
有界复核。保留原提议，fresh observe，再追加当前工具、scope token 是否改变、原校验
错误及通用复核说明。复核不自动导航或执行 GUI，也不重置未知操作 guard；后续普通
模型计划仍受原 session/generation/scope/权限与预算约束。每任务最多两次，第二次相同
终止种类不再复核；没有下一次规划预算时不能把未复核 done 计作 model_completed。

完成复核后的 `done` 还必须提供 `goal_review`：逐条列出原目标要求、声明 supported、
以 evidence_indices 引用同包已经机器核对成立的当前 evidence，且 unresolved 为空。
未知要求、非法索引、缺失清单或过期事实会被拒绝。这只能核对格式与引用事实，不能独立
证明模型没有漏列要求，或事实与自然语言目标的逻辑关系。`task_completed` 仍为 null，
完成率仍由独立 evaluator 判定；不允许把 benchmark gold 或截图塞进此生产复核。

reader v13 / prompt v19 的 `termination_review` v2 为拒绝提供可修正的诊断：失败 evidence
索引、错误码、检查时观察编号，以及该次允许引用来源的原始状态/完整性元数据。它属于
历史诊断，不恢复执行或完成证据权限；禁止从完整本地文档补出隐藏对象的字段。通用提示
要求把中间设置与实际目标效果分开，并按当前公开操作判断是否需应用、确认或离开对话框
后观察目标。程序不自动选操作、关闭窗口或判断自然语言目标是否完成。复核及停止政策
均不变；本地诊断回归不等于模型已学会正确验证结果。

reader v14 / prompt v20 的复核v3把每条要求的 `verification.kind` 与引用证据类型核对：
visibility要求公开可见性状态；text_unchanged要求同一Rust精确来源、写入尝试前已公开
的完整文本指纹。基线只在GUI尝试前从已送达事实机械记账，不读取隐藏正文，不以新值
覆盖旧值，也不按标签重绑定。其它条件使用原子证据kind。此分类仍由模型声明，程序不
知道任意自然语言目标是否被完整、正确分类；不是新增的通用任务oracle。

防重放保留未决receipt，仅增加一个有界的新交互入口：accepted=true的无参数公开Action
引发已观察到的scope离开，再由另一已接受GUI操作返回同一精确scope来源时，当前可见
操作ID可以列入operation_reentry。模型必须以new_interaction=true明确发起；不改变旧
effect，不自动执行，不恢复旧ID，不允许通过只读刷新、unknown delivery或batch获取例外。
每次新交互会消耗本次scope-cycle机会并重新建立guard；后续执行仍走完整G2T authority。

`run_tui(..., terminal_review=False)` 关闭有界终止复核；当前默认只复核abstain，
done证据校验/复核须显式 verify_completion=True。旧版实验继续使用冻结客户端和停止政策，
不能继承新条件成绩。

[尚待验证] 模型能否以更少错误和较低总成本走通该路径，仍需新版本实验；逐项选择的
导航成本也需单独记录。当前页目录行可用 `entry_ref` 直接进入，`next_page` /
`previous_page` 与 Human Ctrl+PgDn/PgUp 共用实际视口分页。引用先绑定已发布条目，
fresh 后再核对精确来源、父路径、owner 和 scope；引用不能执行 GUI。此处不是已有模型收益。入口组织复用 Rust 的
公共菜单、祖先、区域与作用域；harness 负责工具包装和循环。不能在 Python 推断 GUI
语义，添加应用别名、内置参考路径，或用 gold 决定下一步/完成。不能恢复全量默认输入、
隐性裁剪或候选 tournament 来替代当前接口。

## 7. 与 Jev 的关系及研究边界

Jev 是当前 harness 的具体实现；G2T 的协议与执行权威不要求客户端必须叫 Jev。独立
客户端可以实现相同观察—计划—执行循环。是否抽出独立 package 属于工程选择；换名字
或重新包装本身不证明模型更容易发现功能。

新 harness 或发现流程会改变被测条件，应冻结新的客户端、prompt、源码、任务、环境和
预算政策，保留旧调用，分别评测。公共功能暴露、可执行性、状态可读性、模型可发现性和
最终独立完成是不同验证项。系统可运行不等于论文收益成立；本架构说明不授权模型批次、
部署、提交或发布。

## 8. 对照源码

- [模型状态、planner 和运行循环](../integrations/jev-anything/src/jev_anything/tui.py)：
  `model_state`、`TuiPlanner`、`run_tui`。
- [JSONL bridge](../integrations/jev-anything/src/jev_anything/native.py)：`NativeBridge`。
- [当前查询去重与导航记账](../integrations/jev-anything/src/jev_anything/exploration.py)：`ExplorationLedger`。
- [Rust 请求分发](../src/bin/gui2tui-agent.rs)：观察、导航、执行和批量请求。
- [Agent 适配层](../src/tui/app/agent/mod.rs)包含
  [文档与视图发布](../src/tui/app/agent/document.rs)、
  [本地导航](../src/tui/app/agent/navigation.rs)和
  [受运行时校验的执行](../src/tui/app/agent/execution.rs)。该目录随 Cargo 的 `agent`
  功能编译，默认启用。关闭默认功能可只构建 Human TUI，继续使用同一套语义、渲染和执行校验。
- [研究控制器说明](../tests/research/tui_evaluation/README.md)：独立任务、oracle、
  请求完整性及费用政策。

当前集成 Jev 有未提交修改；固定 gitlink 不包含全部上述客户端能力。复现实验须使用
对应证据目录的源码/patch、二进制和环境 manifest，不能继承其他版本的模型成绩。

## 9. 当前发现反馈（view v8 / reader v12 / prompt v18）

Rust区分场景控件搜索、当前公开操作搜索、命令palette搜索，并在每个查询回执中声明覆盖空间和过滤参数；负结果不证明整个GUI缺少功能。当前页目录分组增加全部直接子项预览，复用Rust现有目录和Human详情，不做任务筛选、递归全树展开或执行授权。此信息增加了接口输入，不能直接称为等信息表示消融。

Python exploration v2只记录实际送达的Rust行和查询。查询标明原session/generation/scope/observation与当前是否一致；历史负结果不覆盖新设置窗口。当前行访问状态按Rust精确source identity与scope root记忆，标记seen_not_entered或entered_earlier（或identity_unavailable）；进入过不等于当前读完、分支穷尽或任务完成。只展示当前行，不从完整本地文档补出隐藏frontier。

planning_budget明确当前值采样于下一次请求之前，available_including_next包含当前请求，available_after_next表示其后最多还有多少次。内部provider重试也刷新计数；这些是本地planner尝试帽，不承诺全局input/时间/HTTP账本允许相同数量。GUI动作预算仍分开，原硬帽不扩大。

本轮只有定向回归与真实GUI参考控制资格，暂无匹配新二进制/客户端的真实模型结果；旧view7/reader11的模型成绩不继承。


## 公共表面状态反馈与显式新交互（view9 / reader16 / prompt22）

Rust从当前document/scopes选择StatusBar、Toolbar、Sidebar的精确只读来源，随view发布
scope_surface_public_sources，reader机械复制为scope_surface_public_state；覆盖当前未Showing
或被TUI overlay遮住的公共来源，不展开全文，不增加可执行对象。showing_state来自AX状态
与Component适用性，失败/partial读取不能变成false，raw状态不改，几何不参与语义判断。

operation_reentry v2在旧scope-cycle以外允许accepted无参数Action后的完整新鲜Checked原始
标志变化，严格匹配同source、owner、scope与公开能力。它不是把MenuItem缺旗标猜成unchecked，
不是原effect确认，仍须当前引用、new_interaction=true和完整G2T authority。不自动执行或重放，
unknown delivery、failed/partial读、焦点变化、未变旗标、参数和batch不放行。普通done仍直接停止。
通用提示不带应用/任务答案，只解释状态与效果、已有发现工具的边界。新模型效果待单独冻结验证。

## 搜索无匹配后的调用提示（reader17 / prompt24 / exploration3）

`exploration.search_followup`只包装本次Rust查询回执及当前已公布的导航工具。
当find_action/find_command返回not_found、明确whole_GUI_coverage=false且gui_write=false时，
分别提供当前已公布的open_actions/open_commands只读计划；未公布就为null。新观察没有该
查询回执时不沿用历史提示；失败、未知覆盖和正向结果不生成此提示。不选择应用入口、
不扫描隐藏GUI树、不生成操作ID，也不自动执行。

提示明确区分：浏览公开目录、暴露当前操作、显式执行GUI入口、读取新界面。只读进入目录
不会打开原GUI窗口，旧界面的无匹配不覆盖后续界面。无法完成用abstain表述；done仍立即
停止，不增加完成清单或证明门槛。模型是否采用这条探索路径尚无匹配新版的真实模型结果。

2026-11-10开发者通过同一模型接口走查FeatherPad状态栏任务，实际打开了Preferences、
找到公开Always show status bar开关并将Checked改为false，再关闭设置；原窗口状态栏仍显示，
独立AX和GUI一致。它证明发现路径可走通，未证明原任务完成，也未查明开关变化未改变
当前窗口可见性的原因。此走查不是模型成绩，不修改原配对实验结果或放宽unknown防重放。
