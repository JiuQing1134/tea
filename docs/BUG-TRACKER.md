# Tea bug 清单与修复进度

这里列出 Tea 已知的全部 bug：改好的写明怎么改的，没改的写明应该怎么改。发现或修好 bug 时，要在同一次改动里更新本文件，规则见 [AGENTS.md](../AGENTS.md) 硬性规则第 6 条。

最后更新：2027-01-02

## 进度

| 批次 | 内容 | 条数 | 状态 |
|---|---|---|---|
| 第一批 | 命令审批、Windows 启动程序 | 21 | 已修复 |
| 第二批 | 自动运行的程序、恶意指令防护 | 15 | 已修复 |
| 第三批 | 验证结果、长对话、撤销、隔离任务、密钥、Linux 沙箱 | 46 | 已修复 |
| 第四批 | 模型接口 | 11 | 已修复 |
| 第四批 | 文件编码、文件命名、电脑操作 | 14 | 已修复 |
| 第五批 | 主循环和剩余的小问题 | 17 | 已修复 |
| 第六批 | 复审发现的问题、多个 agent 同时工作 | 18 | 已修复 |
| 第七批 | GitHub CI 与安装程序 | 5 | 已修复 |
| 第八批 | Windows 属性测试和插件校验文件 | 2 | 已修复 |
| **合计** | | **149** | **已修复 149，待写入 0，未修复 0** |

- **已修复**：代码和测试都在项目里，测试通过。
- **待写入**：代码和测试已在工作副本里写完，全部检查通过后写进项目。
- **未修复**：尚未在项目里通过验证，包含正在合并或测试的条目。

编号的来历：B01–B13 是第一次审计的 13 个，和当时报告里的编号一致；B14–B44 是第二轮审计的 31 个；B45–B100 是两次报告里的次要问题，以及修前三批时发现的问题；B101 以后都是修复过程中新发现的。

## 未修复

影响分三级。高：丢数据、越权执行或功能不可用。中：结果不对，或经常打断工作。低：少见，或者有办法绕开。

目前没有。新发现的 bug 写在这里：先在表格里加一行（编号、问题、影响、平台、批次），再写明位置、原因、改法和验证方法。

## 已修复：第一批，命令审批和 Windows 启动程序

代码路径省略了开头的 `crates/`。

| 编号 | 问题 | 怎么改的 | 代码 / 测试 |
|---|---|---|---|
| B07 | `cargo metadata` 免审批，却会运行仓库 `.cargo/config.toml` 指定的程序 | 附近有 `.cargo/config.toml` 或 `rust-toolchain.toml` 时改为询问；cargo 参数只放行已知无害的 | `tea-policy/src/allowlist.rs` / `repository_files_cannot_redirect_a_trusted_program` |
| B08 | `cat` 能顺着链接读到工作区外 | 按链接最终指向的文件判断，指到工作区外或密钥文件就询问 | `tea-policy/src/lib.rs` / `links_are_judged_by_the_file_they_lead_to` |
| B14 | 仅 Windows：`rg 'x & 任意命令 & '` 会直接执行夹带的命令 | `cmd` 不认单引号，所以按 `cmd` 和 POSIX 两种规则各拆一遍，任何一种有风险就询问 | `tea-policy/src/dialect.rs`、`shell.rs` / `a_second_command_or_option_cannot_hide_in_quotes` |
| B15 | 仅 Windows：以双引号开头的命令，实际执行的和审批时看到的不同 | 统一用 `/S /C "原文"` 启动，`cmd` 只去掉最外层引号；审批按同样规则拆分 | `tea-runner/src/launch.rs` / `a_command_line_keeps_its_quotes` |
| B16 | 仅 Windows：工作区里有 `git.bat` 时，免审批的 `git status` 会运行它 | 当前目录有同名程序时不再自动放行 | `tea-policy/src/dialect.rs` / `a_program_in_the_workspace_does_not_replace_a_trusted_one` |
| B17 | `type *`、`cat .en*` 这类通配符能读出密钥文件 | 先列出通配符会匹配到的文件，里面有密钥文件就询问；Windows 的 `*.*` 和 8.3 短文件名也算 | `tea-policy/src/wildcard.rs` / `files_with_credentials_are_never_printed_without_approval` |
| B18 | `grep -rn SECRET .` 会把 `.env` 的内容搜出来 | 算出这次搜索真正会读的文件，里面有密钥文件就询问 | `tea-policy/src/search.rs` / 同 B17 |
| B19 | `git show HEAD:.env` 能绕过保护 | git 参数里 `版本:路径` 的路径部分也要检查 | `tea-policy/src/lib.rs` / 同 B17 |
| B20 | 藏在子目录里的裸 git 仓库，能让 `git status` 执行它指定的程序 | 在裸仓库里不自动放行；仓库的 git 配置改用白名单，不认识的一律询问 | `tea-policy/src/allowlist.rs` / 同 B07 |
| B21 | 在命令前加 `true &&`，禁止规则就失效 | 拆开串联的命令，每一段都要过禁止和询问规则 | `tea-policy/src/lib.rs` / `a_deny_rule_applies_to_every_part_of_a_chain` |
| B22 | 允许规则会连带放行后面串接的命令 | 允许规则必须覆盖每一段才算数 | `tea-policy/src/lib.rs` / `a_wildcard_allow_rule_covers_every_part_of_a_chain_or_none` |
| B23 | 仅 Windows：带双引号的 `verify` 命令会跑错 | 改用统一的启动入口，引号原样传递 | `tea-tools/src/verify.rs` / `a_program_and_an_argument_with_spaces_need_quotes_in_both_tools` |
| B24 | 仅 Windows：带两组引号的拦截钩子没有运行，操作照样放行 | 钩子改用统一的启动入口 | `tea-core/src/hooks.rs` / `tests/hook_guards.rs` |
| B25 | 仅 Windows：用 `npx` 配置的 MCP 服务器启动不了 | 按名字找程序时，也找 `.cmd` 和 `.bat` | `tea-runner/src/launch.rs` / `a_tool_installed_as_a_batch_file_starts_by_its_bare_name` |
| B26 | 仅 Windows：登录网址在 `&` 处被截断，网址里的内容还能当成命令执行 | 打开网址不再经过 `cmd`；不是普通的 http(s) 地址就拒绝 | `tea-runner/src/launch.rs` / `only_plain_web_addresses_are_opened` |
| B27 | 多个窗口同时写授权文件会丢授权，撤销过的授权会恢复 | 从读取到写入全程加文件锁；工作区信任、MCP、电脑操作、插件状态也一样 | `tea-config/src/lock.rs` / `tests/shared_config_writes.rs` |
| B51 | `rg --hostname-bin` 能执行脚本、`find -fprint0` 能覆盖文件，都不询问 | `rg`、`grep`、`find` 只放行已知无害的参数 | `tea-policy/src/search.rs`、`allowlist.rs` / `options_that_start_a_program_or_write_a_file_ask` |
| B52 | `npm test`、`pytest`、`make` 能永久允许，`cargo test` 却只能单次允许 | 会运行仓库代码的命令，统一为最多允许到本会话结束 | `tea-policy/src/repo_code.rs` / `approvals_for_repository_code_last_for_the_session_at_most` |
| B55 | CI 的 ubuntu clippy 一直失败，因为有个模块只在 Windows 用到 | 该模块只在 Windows 和测试里编译；顺带改好 `kernel.rs` 的 4 处格式问题 | `tea-xtask/src/main.rs` / clippy 零告警 |
| B56 | 内置 `grep` 工具会读出 `.env` 等密钥文件 | 跳过这些文件，并在结果里列出名字 | `tea-tools/src/grep.rs` / `folder_searches_leave_out_files_with_credentials` |
| B57 | 电脑操作的授权框开着时关掉该功能，再点“总是允许”，功能又被打开 | 保存时以磁盘上最新的设置为准，只改授权这一项 | `tea-config/src/cua.rs` / `allow_always_keeps_settings_changed_while_the_question_was_open` |

## 已修复：第二批，自动运行的程序和恶意指令防护

| 编号 | 问题 | 怎么改的 | 代码 / 测试 |
|---|---|---|---|
| B06 | 模型改一行 Rust 代码，就会执行仓库的 `build.rs`，它还能读到 API Key | 未受信任的工作区不启动 rust-analyzer；启动时关闭构建脚本、过程宏和 `cargo check`；只传必要的环境变量 | `tea-lsp/src/client.rs`、`tea-runner/src/env.rs` / `an_untrusted_rust_project_starts_no_server`、`the_rust_server_runs_no_project_code_and_sees_no_keys` |
| B09 | 命令输出里的恶意指令不会被发现 | 命令、后台任务、验证和调试的输出都检查，失败的结果也检查；发现后，有副作用的操作要重新询问 | `tea-core/src/taint.rs` / `planted_text_in_command_output_taints_the_session` |
| B12 | 仅 Linux：`verify` 超时会杀掉 Tea 自己 | 用系统调用结束那条命令的进程组，不再经过 `kill` 命令 | `tea-runner/src/launch.rs` / `a_command_that_times_out_is_stopped_with_everything_it_started` |
| B28 | 对 `plugin_market` 点过一次“总是允许”，之后安装插件也不再询问 | 授权只覆盖浏览；安装、启用、移除每次都询问 | `tea-core/src/tool_policy.rs` / `approving_a_market_search_does_not_approve_an_installation` |
| B29 | 仅 Linux：参数超过 128 KiB 时拦截钩子启动失败，操作照样放行 | 参数改走标准输入；钩子用到 `TEA_TOOL_ARGS` 而参数放不下时，直接拦下这次调用 | `tea-core/src/hooks.rs` / `a_hook_checks_calls_of_any_size`、`a_hook_that_cannot_see_the_arguments_blocks_the_call` |
| B46 | `verify` 的命令留下后台进程时，已打印的失败原因全部丢失 | 边读边保存输出，命令结束后不再等后台进程关闭输出 | `tea-tools/src/child.rs` / `output_is_kept_when_a_command_leaves_a_process_running` |
| B47 | 子代理读到的可疑内容不通知父会话；它改的文件也不触发验证 | 子代理结束时，把这两样都报给父会话 | `tea-core/src/subagent.rs` / `a_subagent_passes_on_that_it_read_planted_text`、`a_subagent_reports_the_files_it_changed` |
| B58 | rust-analyzer 加载时的空结果被当成“没有错误”；修好后仍报旧错误；每次白等 8 秒 | 逐个文件主动查询，不再等它推送 | `tea-lsp/src/session.rs` / `a_project_that_is_still_loading_is_not_reported_as_clean`、`every_edit_gets_its_own_result_without_waiting` |
| B59 | AI 写 `.cargo/config.toml`、`rust-toolchain.toml` 等文件不用审批，而它们决定 cargo 运行哪个程序 | 写这些文件前先询问 | `tea-policy/src/allowlist.rs` / `files_that_choose_the_toolchain_are_not_written_silently` |
| B60 | 仅 Windows：npm 工具和钩子会先运行工作区里的 `node.cmd` | 自动启动的程序只在 `PATH` 里找；钩子先找 `PATH`，最后才找工作区 | `tea-runner/src/launch.rs` / 按微软文档实现，Wine 不支持这个开关，**没能实测** |
| B61 | 调试工具把 API Key 传给被调试的程序 | 调试器只拿到必要的环境变量 | `tea-dap/src/lib.rs` / `a_debugged_program_does_not_see_api_keys` |
| B62 | 仅 Windows：工具参数和网页内容能通过钩子变量变成命令 | 写入变量前，处理掉 `cmd` 会执行的字符 | `tea-core/src/hooks.rs` / `nothing_in_a_hook_variable_is_run_by_cmd` |
| B63 | 从 Claude Code 导入的钩子收不到事件内容 | 每个钩子都从标准输入收到一份 JSON。工具名的差别由 B99 修好 | `tea-core/src/hooks.rs` / `tests/hook_guards.rs` |
| B64 | 钩子超时后，它启动的子进程继续运行 | 和命令共用同一套代码，结束整个进程组 | `tea-tools/src/child.rs` / `a_hook_that_times_out_leaves_nothing_running` |
| B65 | 允许抓取一个站点后，`web_fetch` 会跟着跳到别的站点 | 授权按站点算；要跳到别的站点时停下，把新地址告诉模型 | `tea-tools/src/web_fetch.rs` / `approving_a_site_does_not_approve_another_one` |

## 已修复：第三批，验证、长对话、撤销、隔离任务、密钥和 Linux 沙箱

“压缩”指对话太长时，把较早的内容换成摘要。“隔离任务”指在单独的 git worktree 里运行的任务。

| 编号 | 问题 | 怎么改的 | 代码 / 测试 |
|---|---|---|---|
| B01 | 压缩后，用户当前的请求被截到 240 字符，甚至整条消失 | 正在处理的请求一字不改地保留，完成后才并入摘要 | `tea-context/src/compact.rs` / `a_request_made_later_in_the_chat_keeps_all_its_requirements` |
| B02 | 反复压缩，对话越压越大 | 一个会话只有一份摘要，每次更新它，各部分有长度上限 | `tea-context/src/compact.rs` / `a_session_carries_one_checkpoint_of_bounded_size` |
| B03 | 压缩后重读文件，只得到 `[unchanged]` | 内容离开对话后清掉“已读过”的标记，重读会返回正文 | `tea-tools/src/read.rs` / `a_file_can_be_read_again_once_its_text_is_gone` |
| B04 | 验证通过后再用命令改坏代码，仍显示 `passed` | 每条命令前后对比工作区文件，源码变了就让之前的验证作废，结束前重新验证 | `tea-tools/src/snapshot.rs`、`tea-core/src/workspace_watch.rs` / `a_command_that_edits_after_the_checks_makes_them_run_again` |
| B05 | 模型用 `verify(commands=["echo ok"])` 就能盖掉真实的失败 | 只有项目自带的检查能给出 `passed`；模型自选的命令只在项目没有检查时才算 | `tea-core/src/verification.rs` / `a_command_picked_by_the_model_does_not_replace_the_checks` |
| B10 | 改完代码重跑同一条测试，第 5 次被拦下 | 没有任何变化时才累计：第 3 次提醒，第 5 次拦下；改过文件或结果不同就重新计数 | `tea-core/src/repeat_guard.rs` / `the_same_test_command_may_run_after_every_edit` |
| B11 | 长输出只留开头 128 KiB，结尾的失败摘要丢了 | 每路输出保留开头和结尾，共 2 MiB，省略的是中间 | `tea-tools/src/output.rs` / `the_end_of_long_output_is_shown_and_saved` |
| B13 | 仅 Linux：较旧的内核上，默认沙箱让 `cargo check` 全部失败 | 内核早于 5.19 时，默认不再用 Landlock 限制写入。`te doctor` 会说明原因，`te run`、`te rpc`、`te tui` 启动时也会，并提示安装 `bubblewrap`。设置 `TEA_SANDBOX=landlock` 时照旧启用 | `tea-tools/src/sandbox.rs` / `files_can_be_linked_into_another_folder_by_default` |
| B30 | 桌面“撤销”只退回最后一次改动 | 退回到 AI 第一次改它之前；你接受过的改动不算 | `tea-rpc/src/revert.rs` / `every_change_since_the_last_decision_is_undone` |
| B31 | AI 新建又编辑过的文件撤不掉 | 记住这个文件原本不存在，撤销时删除它 | `tea-rpc/src/revert.rs` / `a_file_that_the_ai_created_goes_away_however_often_it_was_edited` |
| B32 | 撤销会删掉你后来手写的内容 | 文件里有不是 AI 改的内容时先拒绝，桌面端问过你才继续 | `tea-rpc/src/revert.rs`、`tea-native/src/ui/revert_confirm.rs` / `changes_by_others_need_a_second_word`、`a_refused_undo_asks_and_then_insists` |
| B33 | 查看隔离任务的改动时看不到新文件 | 用一份临时的 git 索引列出全部改动，包括新文件和二进制文件 | `tea-agents/src/worktree.rs` / `looking_at_a_worktree_finds_everything_and_changes_nothing` |
| B34 | 合并隔离任务时漏掉已经提交的改动 | 改为和任务开始时的版本比较 | `tea-orchestrator/src/worktrees.rs` / `the_review_and_the_result_contain_all_of_the_work` |
| B35 | 合并时漏掉所打开的子目录之外的改动 | 从仓库根目录应用补丁 | `tea-orchestrator/src/worktrees.rs` / `a_task_works_in_the_folder_that_was_opened` |
| B36 | 合并时带进 `.tea` 的内部文件 | 把 `.tea` 加进 git 的排除列表 | `tea-agents/src/worktree.rs` / 同 B34 |
| B37 | 打开第二个窗口，会把运行中的任务标成暂停 | 记下任务由哪个进程运行，那个进程还在就不动它 | `tea-orchestrator/src/owner.rs` / `a_second_window_leaves_a_running_task_alone` |
| B38 | 保存一个服务商配置时，其他配置里暂时解不开的密钥会被清空 | 只替换这次改的那一项，其余原样写回 | `tea-host/src/provider_store.rs` / `a_key_that_cannot_be_decrypted_stays_until_it_is_replaced` |
| B66 | 步骤超时后，`verify` 启动的子进程还在运行 | 调用被放弃时也结束整个进程组 | `tea-tools/src/child.rs` / `a_call_that_is_given_up_stops_everything_it_started` |
| B67 | 重复截图、按键、等待后台任务会被循环保护误拦 | 按键和等待不计数；截图内容不同就重新计数 | `tea-core/src/repeat_guard.rs` / `pressing_keys_and_waiting_may_be_repeated` |
| B68 | 文件刚写过或只读过一部分，再完整读取却得到 `[unchanged]` | 把“磁盘上没变”和“模型已经看过全文”分开记录 | `tea-tools/src/read.rs` / `the_first_read_after_a_write_shows_the_file` |
| B69 | 一步读入的内容超过窗口时，整个回合报错退出 | 缩短最近消息里过长的工具结果再重试，最多 3 次 | `tea-core/src/kernel/compaction.rs` / `one_step_with_more_than_fits_does_not_end_the_turn` |
| B70 | 摘要分不清同一目录里的不同搜索；失败只记输出的开头 | 写明搜索的内容；失败记输出的结尾 | `tea-context/src/compact.rs` / `evidence_lines_say_what_was_done`、`a_failure_is_recorded_with_the_end_of_its_output` |
| B71 | 进度信息挤掉失败原因；命令超时后输出全丢；`verify` 不保存全文 | 两路输出各有份额；超时也返回已有的输出；`verify` 把失败的检查排在前面，并保存全文 | `tea-tools/src/output.rs`、`verify.rs` / `a_failure_on_stdout_is_not_crowded_out_by_progress_on_stderr`、`a_command_that_hangs_shows_what_it_printed` |
| B72 | AI 用绝对路径改的文件，撤销时报错，还被误判为超出任务范围 | 所有路径先统一成相对工作区的写法 | `tea-core/src/workspace_watch.rs` / `a_file_has_one_name` |
| B73 | 撤销 AI 新建的文件时不留副本 | 删除前先在 `.tea/artifacts/` 存一份，存不了就不动文件 | `tea-rpc/src/revert.rs` / `nothing_is_touched_when_no_copy_can_be_kept` |
| B74 | 桌面撤销会丢掉编辑器里没保存的内容；同一文件改过多次时，对比只显示最后一次 | 有未保存的内容先询问；多次修改合并成一项显示 | `tea-native/src/ui/revert_confirm.rs`、`app.rs` / `unsaved_text_is_not_discarded_without_asking`、`ai_changes_of_a_file_add_up` |
| B75 | 打开别人的仓库时，仓库自带的排队任务会自动执行，花你的额度、用你的权限 | 只自动运行本机派发的任务；来源对不上的保持排队，并写明原因 | `tea-orchestrator/src/shared_store.rs` / `tasks_that_come_with_a_repository_do_not_run` |
| B76 | 仓库能伪造任务记录里的会话编号和工作目录 | 运行前和用户主目录里的会话日志核对 | 同 B75 |
| B77 | 暂停、取消对另一个窗口里的任务不生效；`cleanup --force` 会在任务还在跑时删掉它的目录 | 运行任务的进程每秒查看一次任务文件，约 1 秒内响应；清理前先让它停下 | `tea-orchestrator/src/owner.rs`、`worktrees.rs` / `a_second_window_can_pause_and_continue_a_task`、`cleaning_up_from_a_terminal_stops_the_agent_first` |
| B78 | 打开仓库的子目录时，隔离任务和 `te agents spawn` 却在仓库根目录工作 | 在副本里进入对应的子目录 | `tea-agents/src/worktree.rs`、`hub.rs` / `an_isolated_agent_works_in_the_folder_that_was_opened` |
| B79 | 桌面的“清理任务”按钮几乎总是失败 | 任务还有没合并的改动时，按钮变成“放弃更改”，由你决定 | `tea-native/src/ui/sidebar.rs`、`app.rs` / `work_is_only_discarded_when_the_user_insists` |
| B80 | 命令行不能暂停、取消另一个窗口里运行的任务 | `te task pause`、`te task cancel` 对运行中的任务也生效 | `tea-cli/src/orchestrate.rs` / `a_running_task_can_be_paused_and_cancelled_from_a_terminal` |
| B81 | 查看 Agent 的改动，会改变它的 git 暂存区 | 在索引的副本上操作 | `tea-agents/src/worktree.rs` / 同 B33 |
| B82 | 不在任何分支上的提交，会随工作目录一起被删掉 | 清理前先检查，有这样的提交就拒绝 | `tea-agents/src/worktree.rs` / `commits_on_no_branch_are_not_thrown_away` |
| B83 | `te agents merge` 的检查输出只留开头，超时后全丢 | 保留开头和结尾；超时时结束整个进程组，并显示已有的输出 | `tea-agents/src/worktree.rs` / `a_failed_check_shows_how_it_ended`、`a_check_that_hangs_is_stopped_and_says_how_far_it_got` |
| B84 | 保存服务商配置会丢掉新版本写入的内容；同时保存会互相覆盖 | 读不懂的内容原样保留；保存全程加锁 | `tea-host/src/provider_store.rs` / `what_a_newer_version_has_written_stays`、`profiles_saved_at_the_same_time_are_all_kept` |
| B85 | 帮助文档里步骤超时的默认值写错 | 改成实际的 300 秒 | `docs/HELP.md` |
| B86 | 自动压缩后反而更长，也照样替换原来的对话 | 没有变短就不替换 | `tea-core/src/kernel/compaction.rs` / `history_is_not_replaced_by_something_longer` |
| B87 | 同时多次读取一个文件，偶尔得到错误的 `[unchanged]` | 从检查到记录一直持有锁 | `tea-tools/src/read.rs` / `parallel_reads_of_one_file_return_its_text_once` |
| B88 | 沙箱不让隔离任务执行 `git add`、`git commit`，打开仓库的子目录时也一样 | 工作区在 git 仓库里时，整个仓库都可以写；仓库就是用户主目录时，只放行 `.git`。只放行 `.git` 不够：在子目录里 `git checkout` 会留下旧文件，却返回成功。采用 `.git` 文件里的路径之前，先核对两边互相指向，防止下载来的仓库骗取别处的写权限 | `tea-tools/src/sandbox/writable.rs` / `git_can_record_changes_wherever_the_repository_is`、`a_planted_git_file_opens_no_other_folder`、`the_copy_of_a_task_is_writable_as_a_whole` |
| B89 | 命令指定在子目录运行时，写不了工作区的其他地方 | 沙箱放行整个工作区，不再只放行命令的当前目录 | `tea-tools/src/sandbox/writable.rs` / `a_command_in_a_subfolder_can_write_to_the_whole_workspace` |
| B100 | 两个压缩测试的数据太小，修好 B86 后会失败 | 测试改用几百行的文件，断言没有减少 | `tea-core/src/kernel_tests.rs` 的 `reads_a_long_file` |
| B101 | 仅 Linux：沙箱里写不了 `TMPDIR`、`CARGO_TARGET_DIR` 指定的文件夹和 `/dev/shm` | 把它们加进可写范围 | `tea-tools/src/sandbox/writable.rs` / `folders_for_temporary_files_and_build_output_are_writable` |
| B102 | 仅 Linux：装了 `bubblewrap`，但系统不许它运行时（如 Ubuntu 24.04），所有命令都失败 | 先试运行一次；不能用就改用 Landlock，也不行就不限制写入，并说明原因 | `tea-tools/src/sandbox.rs` / `commands_run_where_bubblewrap_is_not_allowed_to` |
| B103 | 测试 `prop_bug_058_glob_tool_surfaces_walk_and_match_truncation` 偶尔失败 | 测试里的排序写错，已改正 | `tea-tools/src/glob_props.rs` |
| B104 | 仅 Linux：打开 Cargo 工作区里的一个子 crate 时，沙箱里无法编译 | 和 B88 一起修好。不在 git 仓库里的 Cargo 工作区，仍要打开它的根目录 | `tea-tools/src/sandbox/writable.rs` / `a_subfolder_of_a_repository_can_switch_branches_and_build` |

## 已修复：第四批，模型接口

这些都用本地假服务器测试，没有调用过真实的模型接口。

| 编号 | 问题 | 怎么改的 | 代码 / 测试 |
|---|---|---|---|
| B39 | 直连 Anthropic 基本不可用：默认模型 `claude-sonnet-4-5` 已在 2026-11-30 停用，Claude 4.7 及以后的模型又不接受 `temperature` 和 `budget_tokens` | 默认模型换成 `claude-sonnet-5-6`。按模型名判断是哪一代，再决定发哪些参数、输出上限和上下文窗口。名字里没有 `claude-` 的模型不受影响。依据：[停用时间](https://platform.claude.com/docs/en/about-claude/model-deprecations)、[思考参数](https://platform.claude.com/docs/en/build-with-claude/thinking/reference/configuration) | `tea-llm/src/claude.rs` / 同一文件里的测试、`the_default_model_gets_a_request_that_it_takes` |
| B40 | 模型思考时点“停止”，之后的请求可能一直报错 | 发送前去掉空文本块；整条消息都空就不发 | `tea-llm/src/anthropic.rs`、`openai_compat.rs` / `nothing_empty_is_sent_after_a_reply_was_stopped` |
| B41 | 部分服务商的并行工具调用被拼成一个坏调用 | 没有 `index` 时按 `id` 区分；`index` 相同，但带着新 `id` 和名字的，也算新的调用 | `tea-llm/src/openai_compat.rs` / `parallel_calls_stay_apart` |
| B90 | Claude 一次回复里有多段思考时，思考内容被拼错或丢掉 | 每段思考单独保存，加密的思考段也保存；按原来的顺序写进日志，下次原样传回。旧日志照常打开 | `tea-llm/src/reply.rs`、`tea-core/src/kernel/model_reply.rs` / `claude_gets_its_reply_back_as_it_was`、`a_reply_stays_in_the_history_as_it_came` |
| B91 | 一次模型请求满 10 分钟就被切断 | 改成连续 10 分钟没有收到任何数据才算超时 | `tea-llm/src/provider.rs` / `a_reply_may_take_long_but_not_fall_silent` |
| B92 | 对话压缩以后，新一代 Claude 可能拒绝请求，因为它会核对每段思考之前的内容有没有改过 | 收到这种拒绝时，去掉历史里的思考段重发一次，并记住这些段，以后不再发送；新产生的思考段照常保留 | `tea-llm/src/anthropic.rs` / `thinking_from_before_a_change_is_left_out_once_it_was_refused` |
| B105 | 部分服务商的“内容过长”报错认不出来，不会自动压缩，任务直接失败 | 补上 Anthropic、OpenAI、Gemini、Kimi、GLM、Qwen、Groq、xAI、MiniMax、Bedrock 和 llama.cpp 的说法；HTTP 413 也算 | `tea-llm/src/provider.rs` / `a_conversation_that_is_too_long_is_recognized` |
| B106 | Tea 总是发送 `temperature: 0`，而 [OpenAI GPT‑5 以后的模型](https://community.openai.com/t/temperature-in-gpt-5-models/1337133)和 [Kimi K2.5、K3](https://www.promptfoo.dev/docs/providers/moonshot/) 会拒绝；OpenAI 的新模型也不接受 `max_tokens` | 被拒绝后去掉 `temperature`，或者把 `max_tokens` 改名为 `max_completion_tokens`，再发一次，并按模型记住 | `tea-llm/src/refused.rs` / `models_that_choose_their_temperature_still_answer` |
| B107 | 对话用过工具以后，“旁问”在 Anthropic 接口会被拒绝，因为请求里有工具调用却没有工具定义。依据是[第三方整理的报错](https://portkey.ai/error-library/tool-definition-error-10488)，没有用真实接口确认 | 旁问时把历史里的工具调用和结果转成普通文字，去掉思考段 | `tea-rpc/src/side_question.rs` / `a_side_question_describes_earlier_tool_calls_in_words` |
| B108 | 设置 `compaction_llm = true`（由模型写压缩摘要）后，写摘要超过 20 秒，整个回合被当成“已取消” | 超时只放弃写摘要，回合继续。规划、验证、摘要三处改用同一份代码 | `tea-core/src/aux_model.rs` / `a_summary_that_never_comes_does_not_end_the_turn` |
| B113 | 回复停在思考阶段（被停止或截断）以后，Anthropic 拒绝之后的每一次请求，这个会话就用不下去了。依据是[多份公开报告](https://discuss.ai.google.dev/t/bug-http-400-the-final-block-in-an-assistant-message-cannot-be-thinking-claude-models-fail-every-time-thinking-ends-quota-completely-wasted/140936)，官方文档没有写明，也没有用真实接口确认 | 发送前去掉一条回复结尾的思考段，因为 Anthropic 要求思考段后面还有别的内容 | `tea-llm/src/anthropic.rs` / `a_reply_that_ends_with_thinking_is_sent_without_that_thinking` |

## 已修复：第四批，文件、工具和电脑操作

| 编号 | 问题 | 怎么改的 | 代码 / 测试 |
|---|---|---|---|
| B42 | 新建文件的检查用固定白名单：67 个常见文件名里有 21 个不让新建，却拦不住乱放、乱起名的文件 | 换成新规则，对照项目里现有的文件夹和文件名来判断。拦下这些：放错位置（源码丢在顶层、已有 `docs/` 又建 `doc/`）、看不出内容的名字（`untitled.rs`、`test1.py`）、用副本代替修改（`parser_new.rs`）、写法和旁边的文件不同（旁边都是 `UserCard.tsx`，却建 `user-menu.tsx`）、不放在 `.tea/scratch/` 的临时文件。你在消息里点名的文件直接放行；没有 `.tea/layout.toml` 时，模型第二次提交也放行并注明。命令新建的文件事后检查，只提示，不删除。默认拦截，可以改成只提示。用 Rust、JS、Python 真实开源项目的 5 万多个文件名测过，误拦 0.4%–0.7%（不算 cargo 打包时生成的 `Cargo.toml.orig`）；Tea 自己的 681 个文件没有误拦。原来那 67 个名字里，现在只拦 `new.rs` 和 `temp.rs`，因为看不出内容。完整规则见 [HELP.md](HELP.md) 第 3 节 | `tea-layout/src/`、`tea-core/src/kernel/layout.rs` / `tests/messy_names.rs`、`tests/ordinary_names.rs`、`kernel/layout_tests.rs` |
| B43 | GBK 等编码的源文件搜不到、读不了、改不了 | 你决定以 UTF-8 为主：Tea 新建的文件都是 UTF-8。已有文件自动识别编码（GBK、GB18030、UTF-16、Big5、Shift_JIS 等），能读、能搜、能改，改完保持原来的编码，没改到的字节不变；撤销用的备份保存原始字节。12 个汉字以上的文字，测试里 99.9% 以上认对；认错时告诉 Tea 是什么编码，它会记到会话结束。因为编码认不出来而没有搜索的文件，列在搜索结果末尾。UTF-32 和 EBCDIC 见 B124 | `tea-context/src/text_file.rs`，读、写、改、搜索、审批预览、桌面编辑器和语言服务器共用 / `gbk_read_search_edit_and_revert_use_the_same_bytes`、`encodings_are_recognised_and_kept`、`a_named_encoding_is_used_if_the_content_fits_it` · 和 gpt6.3 astra 共同完成 |
| B44 | 仅 Windows：电脑操作点击的位置偏了（功能默认关闭） | 截图只截窗口内容，不含标题栏和边框；大窗口先由 Tea 缩小到模型能原样看到的尺寸，再把模型给的坐标换算回去。命令行 `te cua` 也一样。**没有在真实的 Windows 窗口上试过** | `tea-cua/src/`、`tea-tools/src/computer.rs`、`tea-cli/src/cua_cli.rs` / `a_click_lands_where_the_screenshot_shows_it`、`positions_in_the_screenshot_of_a_large_window_reach_the_same_place_in_the_window` · 和 gpt6.3 astra 共同完成 |
| B109 | 用 `office_create` 覆盖已有的 Word、Excel、PPT 文件后撤销不了，因为备份只支持文字 | 覆盖前按原始字节备份，撤销后和原来逐字节相同 | `tea-tools/src/office.rs` / `office_create_reports_pre_images_for_new_and_overwritten_files` |
| B110 | 开头带 BOM 标记的 UTF-8 文件（Visual Studio 常会加上）：第一行打不上补丁，整篇重写后标记丢失 | 标记不算正文，写回时原样保留 | `tea-context/src/text_file.rs` / `utf8_bom_is_not_text_and_survives_first_line_patch_and_write`、`a_byte_order_mark_is_kept_but_is_no_part_of_the_text` |
| B111 | 换行符是 CRLF 的文件，审批框里看不到多行修改的对比 | 预览和 `edit` 工具用同一份匹配代码，能处理各种编码和换行符 | `tea-core/src/tool_policy.rs` / `the_approval_shows_a_multi_line_edit_of_any_text_file` · gpt6.3 astra |
| B114 | 从中间截断的 UTF-8 文字和一些二进制内容，会被当成 UTF-16 显示成乱码 | 没有标记的 UTF-16，要在对齐的位置上有空格或换行才算；读取保存下来的命令输出时先按 UTF-8 | `tea-context/src/text_file.rs`、`tea-tools/src/artifact.rs` / `other_content_is_not_taken_for_text` |
| B115 | `AGENTS.md`、`CLAUDE.md`、`SKILL.md`、`.tea/MEMORY.md` 不是 UTF-8 时被悄悄忽略。Windows PowerShell 用 `>` 写出的就是 UTF-16 | 读这些文件时也自动识别编码。一个文件里混了两种编码时，认不出的字显示成 `�`，其余照常生效。这样读到的技能，安全审计插件会列为“未检查”，仍要你确认 | `tea-context/src/prompt.rs`、`tea-workspace/src/skills.rs`、`sources.rs`、`plugins.rs`、`tea-tools/src/skill.rs`、`tea-agents/src/bridge.rs` / `rules_memory_and_skills_are_read_in_any_encoding` |
| B116 | 会丢数据：`.tea/MEMORY.md` 不是 UTF-8 时，`memory` 工具新增一条就覆盖全部旧记忆，桌面端的记忆编辑框点“保存”也一样；`.git/info/exclude` 不是 UTF-8 时，Tea 往里加一行会清空其余内容 | 读不出来就报错，不再当成空文件；能读出来的保持原编码写回；`exclude` 只在末尾追加 | `tea-tools/src/memory.rs`、`tea-native/src/app.rs`、`tea-agents/src/worktree.rs` / `entries_in_another_encoding_survive`、`saving_the_memory_keeps_its_encoding_and_what_cannot_be_read`、`the_exclude_file_and_diffs_may_be_in_another_encoding` |
| B117 | 会丢数据：桌面端撤销 AI 改动并重新载入后，大的 GBK 文件只显示前一部分却没有标明，保存会丢掉其余内容；带 BOM 的小文件反而变成只读。没有标记的英文 UTF-16 文件，改了再保存会写坏 | 是否截断按文字本身判断，不再比较字节数；含空字符的内容按 UTF-16 识别 | `tea-native/src/app.rs`、`tea-host/src/fsops.rs` / `files_in_other_encodings_are_shown_and_stay_editable_after_a_revert`、`files_in_other_encodings_can_be_edited` |
| B118 | 其他编码的三处小问题：改动对比里 GBK 内容是乱码；`requirements.txt` 是 UTF-16 时不知道该用 `pytest`；`te mcp add --json-config @文件` 读不了 UTF-16 | 对比按文件分别识别编码；认测试工具时只看英文字符；读配置文件时识别编码 | `tea-context/src/text_file.rs` 的 `diff_text`、`tea-runner/src/lib.rs`、`tea-cli/src/run.rs` / `a_diff_shows_every_file_in_its_encoding`、`requirements_select_pytest_only_for_the_package_itself`、`mcp_helpers_parse_env_flags_and_json_config` |
| B119 | `.tea/layout.toml` 里写错一个词，整份文件就不生效，连 `mode = "off"` 也是，而且没有提示；工作区没有信任时也一样 | `te` 启动时警告，桌面端的“设置 → 工作区信任”里会列出，拒绝的理由里也说明原因，例如第几行写错 | `tea-layout/src/rules.rs`、`tea-core/src/kernel/layout.rs`、`tea-native/src/app.rs` / `a_layout_file_that_is_not_in_use_says_why`、`the_trust_page_says_why_a_layout_file_is_not_in_use` |
| B120 | 模型用 `apply_patch` 删除或移走文件后，`revert` 工具恢复不了它，报“备份不属于这个文件”。Windows 上必现；其他系统上，工作区路径里有符号链接时也会。桌面端的“撤销”按钮走另一条路，不受影响 | 文件不在了就没有规范路径，所以改成按它所在的文件夹来比较。以前留下的备份也能恢复 | `tea-tools/src/artifact.rs` / `a_deleted_file_can_be_restored` |
| B124 | UTF-32、EBCDIC（IBM 大型机）、DOS 代码页等编码的文件读不了、搜不到、改不了 | 加入这些编码的代码表。UTF-32 和 EBCDIC 自动识别，EBCDIC 里的中文、日文、韩文也认得，保存时保持原编码和原来的换行方式。DOS 代码页、各国的 EBCDIC、Johab、EUC-TW、HZ、ISO-2022-KR、UTF-7 从内容认不出来，要说出名字，`cp936` 这类叫法也能用。EBCDIC 的各种代码页只差几个符号，只能先猜一种，读取时会提示。还不支持 ISO-2022-CN、Shift_JIS-2004、EUC-JIS-2004、T.61，以及 EUC-TW 第一字面以外的字；这些文件可能读不出来，或者显示乱码，但没改到的内容不会变 | `tea-context/src/code_page.rs`、`seven_bit.rs`、`text_file.rs` / `utf32_and_ebcdic_are_read_searched_changed_and_restored`、`every_code_page_gives_back_what_it_was_given` |

## 已修复：第五批，主循环和其他问题

| 编号 | 问题 | 怎么改的 | 代码 / 测试 |
|---|---|---|---|
| B45 | 一个回合累计 3 次输出被截断就终止任务，即使每次都接上了 | 正常完成一步就清空连续截断次数，连续三次仍报错 | `tea-core/src/kernel/model_reply.rs` / `only_consecutive_truncations_exhaust_continuations` · gpt6.3 astra |
| B48 | 模型返回空内容也算任务完成 | 无正文也无工具调用时提醒一次，再次为空则报 `empty_reply`。只有思考、没有正文的回复也算空 | `tea-core/src/kernel/model_reply.rs` / `empty_reply_retries_once_then_requires_content` · gpt6.3 astra，Claude 补充 |
| B49 | 文件里原有的 `# noqa` 被当成作弊 | 按本回合第一份快照扣除原有标记，保留新增重复行的计数。只改了标记所在行的其他内容，不算新增。命令新建文件检查全部行，命令修改旧文件且没有快照时跳过判断 | `tea-core/src/kernel/change_log.rs`、`verification.rs` / `guard_counts_only_markers_added_during_the_turn`、`guard_knows_edited_lines_and_edits_after_a_command` · gpt6.3 astra，Claude 补充 |
| B50 | `127.0.0.1:8080` 这类地址被当成不存在的文件打回 | 没有目录的引用只接受常用源码和文档扩展名，仍校验 `main.rs:12`。带斜杠的 `localhost/app:8080`、`library/postgres:16` 也不算文件 | `tea-core/src/kernel.rs` / `host_ports_are_not_citations_but_source_files_are` · gpt6.3 astra，Claude 补充 |
| B53 | `prop_bug_024` 测试一直失败 | 按开头判断无验证计划，增加中间包含该标记的反例 | `tea-core/src/kernel_props.rs` / `prop_bug_024_is_no_verify_plan_matches_marker` · gpt6.3 astra |
| B54 | 主循环函数有 1,500 多行，难改也难查 | 拆成六个模块：开场、模型回复、工具步骤、收尾检查、自动验证、诊断。`kernel.rs` 从 4,278 行减到 2,493 行。只移动代码，事件和行为不变，拆分前后 `tea-core` 的测试结果相同 | `tea-core/src/kernel/` 下的 `turn.rs`、`model_reply.rs`、`tool_step.rs`、`finish.rs`、`auto_verify.rs`、`diagnostics.rs` / `tea-core` 的全部测试 |
| B93 | 点“立即压缩”后，停止和审批要等它做完才有反应 | 压缩放到后台执行，占用和普通回合一样的“忙碌”状态，可以用“停止”取消；压缩期间桌面端显示停止按钮 | `tea-rpc/src/server.rs`、`tea-native/src/app.rs` / `manual_compaction_can_be_cancelled_while_summary_is_pending`、`a_running_compaction_can_be_stopped` · gpt6.3 astra，Claude 补充桌面端 |
| B94 | 切换会话再切回来，待审批的框里少了风险等级和改动对比 | 暂存审批请求时补上这两项 | `tea-native/src/app.rs` / `pending_approval_keeps_risk_and_diff_when_reattaching_chat` · gpt6.3 astra |
| B95 | 拒绝自动验证后，还会再问一次 | 审批或钩子拒绝后停止本回合的自动验证重试 | `tea-core/src/kernel/auto_verify.rs` / `auto_verify_cannot_bypass_policy_approval`、`auto_verify_is_blocked_by_pre_tool_hook` · gpt6.3 astra |
| B96 | 给 `verify` 设的超时比步骤超时长时不生效 | 显式指定 `timeout_secs` 时由 verify 计时，未指定时保留步骤限制 | `tea-core/src/dispatch.rs`、`tea-tools/src/tool.rs`、`verify.rs` / `explicit_verify_timeout_overrides_short_step_limit` · gpt6.3 astra |
| B97 | 模型能用 `context` 工具删掉用户当前的请求 | 正在处理的请求不能删除，也不能改写；更早的请求仍可以整理 | `tea-tools/src/context.rs` / `active_request_cannot_be_replaced_even_after_injected_notes` · gpt6.3 astra |
| B98 | 只被命令改过的文件不出现在“AI 改动”列表里 | 这些文件也列出来，标明“由命令修改，无法撤销”。git 切换版本带来的改动不列 | `tea-native/src/app.rs` / `command_only_changes_appear_without_revert_and_skip_git`、`commands_before_and_after_an_edit_keep_the_first_edit_preimage` · gpt6.3 astra |
| B99 | 从 Claude Code 导入的钩子认不出工具名，可能放行本该拦下的操作 | 导入时做标记；对有标记的钩子，用 Claude Code 的事件名、工具名和参数名发送。你自己写的 Tea 钩子不变 | `tea-workspace/src/sources.rs`、`tea-core/src/hooks.rs` / `claude_inputs_translate_only_the_imported_hooks` · gpt6.3 astra |
| B112 | 仅 Linux：会运行脚本的测试偶尔报 `Text file busy`，因为别的测试正好在启动进程，也占着这个脚本。不影响使用 | 起初只给 `prop_bug_123` 加了重试，同一文件里的其他测试仍会失败（200 遍里 3 遍）。现在改由 `sh` 写出脚本，测试进程不再占着它；`tea-tools`、`tea-agents`、`tea-cli` 里的同类测试一并改了 | `tea-lsp/tests/properties_lsp.rs` / 整个文件连续跑 200 遍都通过 · gpt6.3 astra，Claude 改为根治 |
| B121 | 三个测试在一些电脑上会失败，不影响使用：一个用了 `ls`，没装 Git 的 Windows 上没有这个命令；一个把 Windows 路径当文字比较，`\` 和 `/` 对不上；一个要先构建 `tea-fake-mcp`，单独测 `tea-cli` 时就会失败 | Windows 上改用 `dir`；按路径比较；没有构建时只跳过需要它的那部分 | `tea-core/src/kernel_tests.rs`、`tea-cli/tests/sessions_cli.rs`、`plugin_wiring.rs` / 这三个测试本身 |
| B122 | 桌面端找不到预设的系统字体时，一打开就崩溃。Windows 没有装在 C 盘，或者 Linux 发行版把字体放在别的目录时会遇到 | 找不到就用自带的字体；Windows 的字体到系统所在的盘去找。自带的字体没有中文，所以系统里没有中文字体时，中文仍会显示成方块 | `tea-native/src/fonts.rs` / `the_wordmark_can_be_drawn_without_any_system_font`、`fonts_are_found_when_windows_is_on_another_drive` |
| B123 | 桌面端在技能或插件里搜索，再安装搜到的一项，列表就变回全部内容，而搜索框里的字还在 | 安装后重新加载列表时带上搜索词 | `tea-native/src/app.rs` / `a_search_still_applies_after_installing_what_it_found` |

## 已修复：第六批，复审和多个 agent 同时工作

B125–B137 由 gpt6.3 astra 在 2027-01-02 的复审中发现、复现并给出改法，复现包是 `tea` 目录旁的 `TEA-AUDIT-2027-01-02.zip`；修复由 Claude 完成。B138–B141 是检查“多个 agent 同时改文件”时发现的。B142 是增加 `te agents merge --all` 时发现的。修复前，复现包里的 12 条用例在原来的代码上全部失败；现在它们都在项目的测试里，并且通过。

没有另外写明的测试在 `tea-core/tests/file_safety.rs`。

| 编号 | 问题 | 怎么改的 | 代码 / 测试 |
|---|---|---|---|
| B125 | 补丁要匹配的旧行数超过文件总行数时程序内部崩溃，之后同一会话里写别的文件也失败 | 改用不会越界的匹配方式，找不到就正常报错 | `tea-tools/src/patch.rs` / `short_file_does_not_disable_future_edits` · gpt6.3 astra 发现 |
| B126 | 写文件在等锁时超时，已经告诉模型“超时”，锁放开后却还是写了进去 | 拿到锁以后先确认还有人在等结果，没有就不写。正好已经开始写的，等它写完，报告真实结果，这样改动和撤销信息都在。`write`、`edit`、`apply_patch`、`revert`、`memory` 和 Office 工具都这样处理 | `tea-tools/src/change_gate.rs`、`tool.rs`、`tea-core/src/dispatch.rs` / `timed_out_write_does_not_appear_later`、`no_tool_changes_files_after_it_was_given_up`、`a_change_that_has_begun_is_reported` · gpt6.3 astra 发现 |
| B127 | 切换 Git 版本后撤销旧的 AI 编辑，会直接覆盖当前版本的文件 | git 带来的内容不再算作 AI 的改动。文件现在的内容和 AI 最后写的不一样时先问你，你确认后才撤销，并保留一份副本。切回原来的版本后，可以照常撤销 | `tea-rpc/src/revert.rs` / `another_revision_from_git_is_not_overwritten` · gpt6.3 astra 发现 |
| B128 | 检查通过后，另一条验证命令又改了源码，仍显示“已通过” | `verify` 前后也对比文件。自选命令改了文件，就重新运行项目自带的检查。项目自带的检查自己会格式化或生成文件时，以它这一次的结果为准，不会反复重跑 | `tea-core/src/workspace_watch.rs`、`kernel/tool_step.rs`、`auto_verify.rs` / `later_verify_command_can_change_tested_source`、`checks_that_change_files_count_for_what_they_leave` · gpt6.3 astra 发现 |
| B129 | 用 `git mv` 改名后不验证，也不列入改动 | 只有切换、合并、拉取、还原这类命令算“git 带来的内容”。`git mv`、`git rm`、`git clean`，以及提交时由钩子改的文件，都算编辑 | `tea-policy/src/shell.rs` / `git_mv_must_count_as_edit`、`git_commands_that_bring_in_commits` · gpt6.3 astra 发现 |
| B130 | 仅 Linux、macOS：`apply_patch` 移动脚本后，脚本不能直接运行了 | 新文件沿用原文件的权限，设置失败就整体回滚 | `tea-tools/src/patch.rs` / `move_preserves_executable` · gpt6.3 astra 发现 |
| B131 | 撤销“改编码”以后，文件是对的，读出来却是乱码 | 备份时记下当时用的编码，撤销时一起恢复；桌面端的撤销也一样。另外，移动文件时编码跟着走；在原来的位置新建文件，不再沿用旧文件的编码 | `tea-tools/src/tool.rs`、`revert.rs`、`write.rs`、`patch.rs` / `undo_conversion_restores_readable_text`、`a_named_encoding_belongs_to_the_file` · gpt6.3 astra 发现 |
| B132 | 你写明了完整路径（如 `src/untitled.rs`），仍被命名规则拦下 | 完整路径和单独的文件名都认 | `tea-core/src/kernel/layout.rs` / `user_named_full_path_is_respected` · gpt6.3 astra 发现 |
| B133 | 带 BOM 的 UTF-8 文件超过 64 MiB 就读不了 | 它也是 UTF-8，改为逐段读取。这是 B124 带来的问题 | `tea-context/src/text_file.rs` / `large_utf8_with_bom_is_streamed` · gpt6.3 astra 发现 |
| B134 | 在桌面端保存记忆，会盖掉打开之后其他窗口新加的内容 | 保存前检查记忆有没有变过，变过就不保存，并提示重新加载 | `tea-native/src/app.rs` / `saving_memory_does_not_remove_newer_entries` · gpt6.3 astra 和 Claude 分别发现 |
| B135 | 打开文件后，别的程序往后面加内容，使它超过编辑器能显示的 512 KiB，这时保存会把加的内容截掉 | 遇到这种情况不保存，并提示重新打开 | `tea-native/src/app.rs` / `saving_does_not_cut_off_what_was_added_beyond_the_loaded_part` · gpt6.3 astra 发现 |
| B136 | 点了撤销，在完成之前输入的文字会被清掉 | 记下点撤销时编辑器里的内容；之后又输入过，就保留这些文字并提示。此时保存不会覆盖已经撤销的文件 | `tea-native/src/app.rs`、`ui/revert_confirm.rs` / `text_typed_while_an_undo_runs_is_kept` · gpt6.3 astra 发现 |
| B137 | 长对话测试 `history_is_not_replaced_by_something_longer` 在装了很多技能的电脑上会失败，不影响使用 | 测试按实际的提示词长度计算，技能多少都一样 | `tea-core/tests/long_conversations.rs` / 该测试本身，空主目录和带 96 个技能的主目录各跑一次 · gpt6.3 astra 发现 |
| B138 | 桌面编辑器保存文件时不加锁，恰好这时 agent 也在写同一个文件，它的改动会被盖掉 | 保存时用和 agent 工具相同的文件锁，拿到锁以后再检查文件有没有变过；变过就不保存，并提示重新打开。锁的代码移到 `tea-workspace`，两边共用 | `tea-workspace/src/lock.rs`、`tea-native/src/app.rs` / `saving_waits_for_an_agent_and_does_not_undo_its_work` |
| B139 | 几个 agent 同时往项目记忆 `.tea/MEMORY.md` 里加内容，会丢掉一部分 | `memory` 工具从读到写全程加锁 | `tea-tools/src/memory.rs` / `entries_that_several_agents_add_at_once_are_all_kept` |
| B140 | 几个 `te agents merge` 同时运行会互相打断，进主分支的组合可能没有检查过；检查期间你自己提交了代码，也有同样的问题 | 同一个仓库的合并排队进行，每个都在前一个的结果上合并和检查，等待时间不超过 `--timeout-secs`；`te agents apply` 和任务的 Apply 也排队。检查期间主分支有了新提交就不合并，提示重试 | `tea-agents/src/worktree.rs` / `merges_at_the_same_time_only_land_what_was_checked`、`a_merge_does_not_land_on_a_commit_that_it_was_not_checked_with` |
| B141 | 桌面端测试 `prop_bug_096_reasoning_header_lives_inside_bubble_and_toggles_height` 偶尔失败，不影响使用：随机生成的正文恰好包含思考内容时，测试把正文当成了没有收起的思考内容 | 跳过这种输入 | `tea-native/src/ui/props_chat.rs` / 同名测试 |
| B142 | 给 agent 发后续消息时，Claude 有时会开一个会话副本继续工作。worktree 仍记在原来的会话名下，所以副本的改动看不到差异，也无法合并 | 会话换成副本时，worktree 一起转给副本 | `tea-agents/src/hub.rs` / `a_conflict_goes_back_to_its_agent_and_the_others_are_merged` |

### 修复前的 Windows 版复测（2027-01-02，gpt6.3 astra）

使用 Wine 6.0.3 运行 `x86_64-pc-windows-gnu` 测试程序。B125–B129、B131–B136 共 11 项功能问题全部复现。B130 检查 Unix 权限位，不适用于 Windows。B137 在空用户目录和含 96 个合成技能的用户目录之间交替验证，空目录两次通过，带技能的目录两次失败。

- B127、B129 使用 Windows 版 Git 在临时仓库中实际提交、切换和改名。关闭测试用 Git 的自动换行转换后，B127 普通撤销仍把 `print(111111)` 覆盖成 `print(2)`，返回 `other_changes=false`。
- B128 在 `cmd.exe` 中先检查 `app.py` 存在，再让自选验证命令删除这个临时文件。文件已不存在，回合仍显示 `passed`。
- B134–B136 在 Windows 版无界面桌面测试中复现。外部文件改动和撤销响应由用例模拟。B135 保存后文件只剩 524,288 字节。
- 复现包 `TEA-WINE-2027-01-02.zip` 与 `tea` 目录同级。结果对应 Wine 环境，未在原生 Windows 系统复核。

## 已修复：第七批，GitHub CI 与安装程序

[提交 808842c 的 CI](https://github.com/JiuQing1134/tea/actions/runs/53282463496) 在三个平台的工作区测试和依赖审计中失败。B143–B146 对应这些失败。B147 是复查 Windows 换行符时发现的打包问题。Claude Code 在独立副本中完成了初稿，gpt6.3 astra 核对、合入并复测。

| 编号 | 问题 | 怎么改的 | 代码 / 测试 |
|---|---|---|---|
| B143 | Windows 上迁移旧会话时，Tea 持有的锁文件句柄使目录移动失败 | 先检查写入锁、执行锁、删除标记和迁移目标，在 Windows 上仅在移动前释放本次持有的锁。移动失败仍使用旧目录 | `tea-workspace/src/sessions.rs` / `resolve_session_path_reads_new_root_migrates_legacy_and_honors_explicit_paths`、`migration_skips_live_writers_and_execution_leases` |
| B144 | Linux 桌面依赖 zbus 5.19.2 触发 [RUSTSEC-2026-0752](https://rustsec.org/advisories/RUSTSEC-2026-0752.html) | 将 zbus 和 zbus_macros 同步升级到兼容的 5.19.3，保留依赖审计 | `Cargo.lock` / `cargo audit` |
| B145 | Linux 测试目录属于外层 Git 仓库，两个沙箱用例错误地把仓库内路径当作外部路径 | 给这两个测试的工作区建立独立的 Git 根，继续检查允许写入和禁止写入的路径 | `tea-tools/tests/sandbox_writes.rs` / `a_command_in_a_subfolder_can_write_to_the_whole_workspace`、`folders_for_temporary_files_and_build_output_are_writable` |
| B146 | macOS 上临时目录经过符号链接，同一份记录的两种路径表示导致断言失败 | 对两条路径都取真实路径，再比较。保留原有的只读检查 | `tea-cli/tests/sessions_cli.rs` / `listing_is_read_only_even_with_an_empty_home_log` |
| B147 | Windows 使用 CRLF 检出时，安装程序许可文本混用两种换行符 | 拼接各语言段落前将 CRLF 统一转为 LF | `tea-xtask/src/installer_license.rs` / `agreement_lists_six_languages_in_required_order` |

## 已修复：第八批，Windows 属性测试和插件校验文件

| 编号 | 问题 | 怎么改的 | 代码 / 测试 |
|---|---|---|---|
| B148 | [Windows CI](https://github.com/JiuQing1134/tea/actions/runs/53295015490/job/165047844049) 随机生成 `dir --pre=sh`，程序要求审批，测试却预期自动放行 | 修正测试模型对 cmd 内置命令参数分隔符的判断，保留程序的审批行为。用 `dir`、`type` 和 `cat` 对照验证。修复人 gpt6.3 astra | `tea-policy/tests/properties_policy.rs` / `builtin_arguments_follow_platform_separators`、`prop_bug_021_builtin_allowlist_only_for_simple_safe_in_workspace_commands` |
| B149 | Windows 生成的插件校验文件使用 CRLF，Ubuntu 22.04 的 `sha256sum` 将回车当作文件名的一部分，报告找不到压缩包 | 生成校验文件时去掉回车，保留原始哈希和文件名。修复人 gpt6.3 astra | `.github/workflows/audit-plugin.yml` / 在 Ubuntu 22.04 上对四个平台的校验文件执行 `sha256sum --check *.sha256` |

## 需要你决定

- **自动验证的“总是允许”要不要改成只管本会话？** 现在它永久有效，而 `cargo test` 等命令最多允许到本会话结束。项目原有的测试明确要求永久有效，所以没有改。

## 你需要知道

- 模型新建文件时，位置或名字不合适会被拦下，这是默认设置。想改成只提示，在 `~/.tea/tea_config.toml` 里写 `[layout]` 和 `mode = "warn"`；只想改一个项目，就写在它的 `.tea/layout.toml` 里（工作区要先信任）。桌面端在“设置 → 智能体与会话”里改。
- `release/` 里的安装包是 2026-12-31 凌晨打的，不含这里的任何修复。要用上这些修复，需要重新打包：`cargo xtask package-installer`。
- 新增了两个依赖 `encoding_rs` 和 `chardetng`。第一次编译前，联网运行一次 `cargo fetch --locked`。
- Claude 4.6 及以后的模型按 1M 的上下文窗口计算，自动压缩会比以前晚，单次请求也更贵。想早点压缩，就把设置里的上下文窗口改小。
- 以前对 `web_fetch`、`plugin_market` 点过的“总是允许”不再有效，会重新询问。
- Linux 内核早于 5.19（如 Ubuntu 22.04 的 5.15），又没有安装 `bubblewrap` 时，命令能写哪些文件不再受限制。`te doctor` 会显示当前状态。
- 打开的文件夹在 git 仓库里时，沙箱允许写整个仓库，不只是打开的那个子目录。
- Windows 的 `lowbox` 沙箱（默认关闭）没有跟着改。开启后，隔离任务可能仍然不能 `git commit`，这里没法验证。
- Windows 上的结果来自 Wine，不是真实的 Windows。推送后，CI 的 `windows-latest` 会再跑一遍。
- macOS 只做过编译检查和 clippy，没有运行过。
- 没有调用过真实的模型接口。
- 这些 crate 还没有认真审计：`tea-search`、`tea-ext`、`tea-office`、`tea-trace`、`tea-eval`；`tea-native` 只看了一部分。所以不能保证没有别的 bug。

## GPT 审计的 12 条

来自 `TEA-AUDIT-2026-12-31.md`。它附带的 25 项测试，在工作副本里有 24 项通过。

| GPT 编号 | 内容 | 情况 |
|---|---|---|
| 1–4、6–12 | 会话迁移、流中错误、验证覆盖、补丁回滚、用量统计、搜索索引等 | 开始修复前，项目未提交的改动里已经修好，对应测试通过 |
| 5 | 连续压缩会抹掉上一次的失败记录，越压越长 | 即 B02、B86，第三批修好 |

没通过的那一项，要求一段总共 67 token 的对话压缩后变短。摘要本身就比它长，所以做不到；现在遇到这种情况会跳过压缩。

## 更新记录

| 日期 | 内容 |
|---|---|
| 2026-12-31 | 两轮审计共列出 44 个主要问题（B01–B44）。第一批、第二批修好并写入项目 |
| 2027-01-01 | 第三批代码写完。建立本文件，把次要问题和新发现的问题编为 B45–B100 |
| 2027-01-01 | 工作副本全量测试（Linux）：桌面端 315 项全部通过；其余 2,079 项通过、6 项失败，原因是 B53（1 项）、B88（3 项）、B100（2 项） |
| 2027-01-01 | 更正：沙箱测试 `landlock_confines_writes_outside_workspace_on_linux` 曾被列为原有失败。原因是当时测试用的主目录放在 `/tmp`，而沙箱本来就允许写 `/tmp`。换了位置后通过，不是 bug |
| 2027-01-01 | 第三批写入项目，包括 Linux 沙箱的修复。新发现 B101–B108，其中 4 条已随第三批修好。第四批的模型接口部分写完，等全部检查通过后写入 |
| 2027-01-01 | 第三批测试结果。Linux：桌面端 315 项全部通过；其余 2,093 项通过、1 项失败（B53）。Windows（Wine）：改动涉及的 12 个 crate 里 1,235 项通过、40 项失败，其中 1 项是 B53，其余都因为 Wine 缺少 git、符号链接、网络连接、GBK 代码页等功能；还有几项在 Wine 里卡住，没有跑完。三个平台的 clippy 都没有告警 |
| 2027-01-01 | 第四批的模型接口部分写入项目。Linux 测试：桌面端 315 项全部通过；其余 2,115 项通过、2 项失败，是 B53 和偶尔出现的 B112。三个平台的 clippy 都没有告警。新发现 B109–B112 |
| 2027-01-01 | 你决定：以 UTF-8 为主，其他编码也要能识别和读取。B43 的改法已按此更新 |
| 2027-01-01 | 对照 Claude 会话、独立工作副本与项目原始文件，确认已同步 92 项。另 6 项在工作副本中有进展，开始合并并继续第五批。核对与接续修复：gpt6.3 astra |
| 2027-01-01 | 根据你在 Claude 会话和本轮确认的需求调整 B42，按文件用途和项目现有目录替代白名单。B43 补充无 BOM 的 UTF-16 和手动指定编码。进度核对：gpt6.3 astra |
| 2027-01-01 | B45、B48–B50、B53、B95、B96、B111 的内核回归测试通过。B42 仍在调整。 已修复 100 项，剩余 12 项。gpt6.3 astra |
| 2027-01-01 | 第四批剩余部分和第五批写入项目，已经没有未修复的条目。合并和复查时又发现并修好 B113–B123，其中 B120、B122 是在 Wine 里运行 Windows 版的测试时发现的。测试文件 `tea-layout/tests/common_names.rs` 并入 `ordinary_names.rs` 和 `messy_names.rs` |
| 2027-01-01 | 最终测试结果。Linux：`cargo xtask release-check` 通过，2,561 项测试没有失败；性能检查 `perf-check` 的 15 项都在预算内。Windows（Wine）：改动涉及的 15 个 crate 里 1,791 项通过、84 项失败，失败的都因为 Wine 缺少网络连接、git、python、符号链接、GBK 代码页等功能；另有几项在 Wine 里会卡住，没有运行。三个平台的 clippy 都没有告警 |
| 2027-01-02 | 按你的要求支持 UTF-32 和 EBCDIC，并补上 DOS 代码页等旧编码（B124）。Linux：`cargo xtask release-check` 通过，2,570 项测试没有失败。Windows（Wine）：改动涉及的 `tea-context`、`tea-tools`、`tea-host` 里，编码测试全部通过，失败的都因为 Wine 缺少网络连接、符号链接、GBK 代码页等功能。三个平台的 clippy 都没有告警 |
| 2027-01-02 | 在 Linux 隔离副本复现 B125–B132，涉及补丁、超时、撤销、验证、文件权限、编码和命名规则。现有 8 项待修。审计记录由 gpt6.3 astra 更新。 |
| 2027-01-02 | 在含 B124 的代码上复现了 B125–B132，补记 B133。带 BOM 的大 UTF-8 文件在默认读取时会被误拒绝。现有 9 项待修。审计记录由 gpt6.3 astra 更新。 |
| 2027-01-02 | 无界面桌面端测试复现了三种丢失内容的情况，登记 B134–B136。现有 12 项待修。审计记录由 gpt6.3 astra 更新。 |
| 2027-01-02 | B137 涉及长对话测试读取本机技能，和 12 项功能问题分开统计。现有 13 项待修。审计记录由 gpt6.3 astra 更新。 |
| 2027-01-02 | Linux 复审。工作区首次全量测试 2,492 通过、6 失败、19 忽略。将测试目录移出 `/tmp` 后，沙箱写入组 8 项通过。换用空用户目录后，长对话组 11 项通过。独立插件 72 项通过。另加的 12 条功能断言均复现异常，未修改业务代码。审计记录由 gpt6.3 astra 更新。 |
| 2027-01-02 | Windows 版在 Wine 下复测，复现了第六批 11 项功能问题和 B137。B130 仅适用于 Unix。未更改修复状态。审计记录由 gpt6.3 astra 更新。 |
| 2027-01-02 | 第六批修好并写入项目：gpt6.3 astra 复审发现的 B125–B137，以及检查多个 agent 同时工作时发现的 B138–B141。Linux：`cargo xtask release-check` 通过，2,591 项测试没有失败。Windows（Wine）：第六批在 Windows 上能跑的测试全部通过；B128、B129 的测试只在 Linux、macOS 上运行。`tea-tools` 有 9 项失败，都因为 Wine 缺少网络连接、python、符号链接、GBK 代码页等功能，和以前一样。三个平台的 clippy 都没有告警 |
| 2027-01-02 | 新增 `te agents merge --all`，同时发现并修好 B142。Linux：`cargo xtask release-check` 通过，2,595 项测试没有失败。三个平台的 clippy 都没有告警。Windows：新命令和 B142 的测试要用 Git，而 Wine 里没有，所以没有在 Windows 上运行过 |
| 2027-01-02 | B143–B147 已合入。本地 Linux 定向测试 21 项通过，含符号链接临时目录。Wine 短路径与 CRLF 检出环境中 9 项通过。依赖审计报告 0 个漏洞、4 条停止维护警告。工作区测试增加 `--no-fail-fast`，便于一次收集各测试程序的失败信息。修复复核与合入由 gpt6.3 astra 完成。 |
| 2027-01-02 | 0.2.0 RC 发布准备。CI、Perf 和 Release Packages 的 7 处 checkout 已更新至使用 Node.js 24 的 v7.0.1。发布流程增加 Windows x64 GNU 构建，上传前执行 `cargo xtask release-verify`。本地 actionlint、41 项打包工具测试、文档与许可检查通过。修复人 gpt6.3 astra。 |
| 2027-01-02 | 补齐 Actions 下载。推送 main 和发布 Tea 复用四平台打包流程，发布前检查版本、提交和 SHA-256。tea-audit 单独构建，按插件标签发版。旧 rustsec/audit-check 仍在使用 Node.js 20，现按上游指引迁移到 cargo-audit 0.23.0。actionlint 和本地插件打包、ping、校验、隔离安装通过。修复人 gpt6.3 astra。 |
| 2027-01-02 | B148、B149。Wine 复现 B148 后固定用例和相关属性测试通过。Linux tea-policy 77 项测试、格式检查和 Clippy 通过。另有一项无关的悬空符号链接测试在 Wine 失败，原生 Windows 同一轮通过。B149 用实际下载的四个插件包验证，统一换行后校验全部通过。修复人 gpt6.3 astra。 |
