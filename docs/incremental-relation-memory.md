# 按实际操作积累关系

Human TUI 与 Agent 从当前公共 AX 开始工作。操作后的公开变化和已观察过的入口可查询；历史关系不是当前执行权限，也不保证同样的效果。产品不再生成离线遍历清单，Changes 不展示下一批试探操作。

默认只在当前会话记录。需要跨会话复用时，显式使用 --relation-store 和 --relation-context，使用新的私有档案。v8 导出 observations 和 discoveries；包含旧调度字段 worklist / progress 的档案拒绝加载，避免重写实验原件。

FeatherPad 的 Document Properties 是可执行的公开操作，但仅从这个标签无法确定它会隐藏状态栏。隐藏状态栏保留为正式任务集以外的可发现性诊断，不列为不支持的按钮，不修改以往任务分母或结果。
