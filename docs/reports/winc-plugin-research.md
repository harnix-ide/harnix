# Winc 插件系统调研与 Harnix P1b 建议

2026-12-28 · 对照 Harnix `3b3126b` 和 [Winc dev `f72d920`](https://github.com/DEEIX-AI/Winc/tree/f72d9205ff4de862440b4b63b08a234b78c9b2d0)（仓库 VERSION 为 0.4.0）。本文记录源码调研和建议，未运行 Winc，也未改变 Harnix 已批准的设计。Winc 主仓库链接固定到此次提交，注册表和官方插件示例引用各自仓库的主分支。

**建议先做一次能回退的双工作区升级。** 用同一个 `acme.review`，让 A 升到 1.1，B 留在 1.0。重启服务后，两边都要能继续用，A 还能切回旧版。这个用例会同时检验来源、安装记录、授权、目录和回收逻辑。Winc 最值得借鉴的是它怎样找到正确的包、判断是否真的有更新，以及在用户点击确认时重新核对候选版本。

## 1. Winc 实际怎样工作

| 环节 | 源码里的行为 | 对 Harnix 的意义 |
| --- | --- | --- |
| 发现 | [来源扫描](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/sources.rs#L1-L46)识别单包、仓库根和 `plugins/`。只看约定层级，排除隐藏目录和链接。每个候选独立携带成功结果或错误，最多 64 个插件。 | 同一仓库可提供多个插件。用户只选评审助手时，其他包即使损坏也应能分别解释，不能顺带安装或授权。 |
| 加载 | [清单解析](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-config/src/plugin.rs#L366-L393)区分声明式与代码型。[目录读取](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins.rs#L407-L460)标记重复 ID 和开发目录覆盖，[贡献收集](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/contributions.rs#L408-L470)汇总可用功能。 | Harnix 已有动态目录。设置页可以把“已安装但当前工作区没启用”“来源冲突”“加载失败”分别展示。开发链接仍需用户明确切换。 |
| 调用 | [代码插件](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/code.rs#L1-L6)按需启动，每个窗口对每个插件至多一个进程，经 JSON-RPC 通信。[宿主操作](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/code/host.rs#L1-L15)把工作区文件和命令请求交给工作线程，按目标主机执行。 | 延迟启动适合 P4。Harnix 由 `harnixd` 管理工作区实例，两个窗口只订阅同一目录，避免重复启动服务或执行任务。 |
| 停用与切换 | [生命周期](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/code/lifetime.rs#L1-L46)先撤销访问并发出终止信号，再回收资源。[启动登记](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/code/process/launch.rs#L1-L40)也跟踪尚未交付句柄的进程。[工作区凭据](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/code/workspace.rs#L1-L78)会随切换失效。 | 把“用户点击停用时进程还没启动完”列为独立测试，防止迟到的启动回调把已停用插件重新注册。 |

两个项目对“声明式”的定义不同。Winc 的 [Rust 插件](https://github.com/DEEIX-AI/winc-plugins/blob/main/plugins/rust/plugin.json)声明为 `declarative`，仍能申请执行 Cargo 等程序。[Agent 插件](https://github.com/DEEIX-AI/winc-plugins/blob/main/plugins/agent/plugin.json)属于 `code`，带有平台二进制和编辑、终端等权限。Harnix [P1a 的 A10](plugin-p1a.md)要求声明包不能启动外部程序。建议保持这条边界，程序执行继续按 P1c 和后续运行时的隔离要求验收。

## 2. P1b 最值得采用的五项做法

### 2.1 同一插件从哪里装，就从哪里查更新

Winc 的[注册表流程](https://github.com/DEEIX-AI/winc-registry#how-it-works)允许作者用一份 TOML 提交插件目录、版本和完整提交号。CI 检查后由维护者评审，再生成静态索引。客户端按索引指定的提交取归档，[只解出选中的目录并核对文件摘要、ID 和版本](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/registry.rs#L458-L565)。[手动 Git、目录和 ZIP 的更新方式](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/README.md)各自独立。

建议 Harnix 的设置页和 CLI 对同一条记录显示一致的更新来源。

| 安装方式 | 用户主动检查或更新时的行为 |
| --- | --- |
| 静态索引 | 只从原索引选候选版本，展示发布者、仓库、子目录、固定提交和内容摘要。索引暂时不可用时保留现有安装。 |
| Git | 只解析用户选的分支或标签。固定提交保持锁定。改用别的来源必须单独确认。 |
| 本地副本、离线包 | 用户重新选择目录或文件。即使清单带仓库地址，也不自动联网追踪。 |
| 开发链接 | 在宿主机器上显式重载，经验证后发布新副本。SSH 窗口不把客户端路径当作远端路径。 |

先用仓库内的注册记录、CI 和静态 JSON 就能验证发布流程。官方包和企业包继续按 [Harnix 来源策略](../design/plugin-system-v2.md#31-从哪里安装如何更新)验签。索引中的“官方”标记只供展示。

### 2.2 仓库变了，不一定要升级插件

Winc 的[手动 Git 更新检查](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/updates.rs#L1-L7)先看远端提交，再比较目标子目录的 Git 树对象。目录没变就跳过，清单对象没变时还可复用上次读到的版本。[批量更新](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/updates/all.rs#L1-L30)共享索引或仓库下载，逐个确认。它还会[推进未变化插件的来源记录](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/updates.rs#L675-L713)。

Harnix 可复用查询结果，但应把“上次检查到的提交”和“实际安装的提交”分开。前者只用于减少请求，后者属于安装证据。子目录树没变时不提示更新，不改锁记录、授权或实例。清单没变但模板文件变了时，仍要检查内容差异。Git 树对象只能辅助判断变化，安装时仍按 [Harnix 的内容摘要规则](../../crates/harnixd/src/plugins/verify.rs#L105-L143)核验完整包。有关联依赖的插件需一起求解版本，独立插件才可以逐个跳过。

### 2.3 确认时重新检查发布者和目标版本

Winc 的[来源比较](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/registry.rs#L219-L263)使用 GitHub 所有者 ID 和仓库 ID，区分改名、迁移目录和换维护者。[安装前](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/install.rs#L1097-L1125)会用当前可用的索引复核候选，并检查风险和正在编辑的页面。[权限提示](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/grants.rs#L252-L293)也会核对当前这一轮提示与仍待授权的项目。

建议沿用 Harnix 的预览票据，绑定旧包、候选包、来源身份、依赖与能力差异、工作区目录版本和策略版本。确认时由服务端重新检查控制权和这些条件。期间出现新版本、来源转移、授权撤销或候选包被封禁，应让用户重新预览。GitHub 的数字 ID 可辅助识别改名，普通 Git 没有可确认的稳定身份时，按来源变化处理。新来源不能继承旧授权。

### 2.4 让下架、弃用和安全封禁产生不同结果

Winc 的[索引状态](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/registry.rs#L330-L355)能区分未列出、弃用、封禁及被撤销的提交。另有[签名风险清单](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/risks.rs#L414-L454)，校验签名、有效期和签发时间是否倒退，支持提示和阻止两类动作。[不同阶段的匹配条件](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/risks.rs#L535-L595)也有区别，安装准备阶段能传入归档摘要，已安装插件匹配时没有这个参数。

建议 Harnix 保留三种可解释的行为。

- 索引暂时不可用或条目消失时显示原因，保留已验证副本。不能因请求失败批量停用。
- 弃用时推荐替代项，用户自行决定是否迁移。替代插件另行授权。
- 收到可信撤销记录时，按规范来源、插件 ID、提交与子目录或已安装内容摘要定位。先拒绝新调用，再撤下受影响实例并记录审计。回退也要检查撤销状态。过期或不可用的风险清单不能自动解除已经确认的封禁。

P1b 可先定义状态及本地测试数据。独立在线风险服务需要额外的密钥管理、撤销发布和离线策略，建议另行评审。

### 2.5 作者和安装端使用同一套校验

Winc 的 [check](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/authoring/check.rs#L1-L44)复用实际加载器，按文件、行列和严重程度输出问题。[pack](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/authoring/pack.rs#L1-L39)检查通过后，按清单引用和约定的文档文件打包，固定顺序和时间戳。[import-vscode](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/authoring/vscode.rs#L1-L23)只转换能识别的声明式资源，报告跳过的内容。

建议先交付已规划的 `harnix plugin check`。让 CLI 和服务端对同一个错误返回相同的文件、字段与错误码，检查过程不激活、不执行、不写安装记录。后续可增加可复现的 `pack`，用包内实际文件集计算摘要，确保作者检查通过的产物能被宿主安装。VS Code 转换可从主题等已有贡献开始，暂不引入扩展代码兼容层。

## 3. Harnix 先解决多版本共存

Winc 的[安装过程](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/install.rs#L769-L860)在锁外下载，持锁后检查旧安装是否变化，校验暂存目录，再备份和替换目标目录。[异常恢复](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/install.rs#L293-L366)负责处理未完成的替换。这个流程适合同一份安装目录整体切换。

Harnix 的[落地方案](../superpowers/specs/2026-12-27-plugin-system-rollout-design.md#12-七个阶段如何衔接)要求两个工作区能继续使用不同版本。目前 [PluginLock](../../crates/harnix-plugin/src/lock.rs#L26-L42) 每个 ID 只有一条记录。[安装代码](../../crates/harnixd/src/plugins/store.rs#L278-L307)主动拒绝同 ID 的不同版本或来源，这是 P1a 的预期行为。如果 P1b 直接覆盖这条记录，[重启恢复](../../crates/harnixd/src/plugins/store.rs#L491-L543)会把仍使用旧摘要的工作区隔离，即使旧文件还在磁盘上。

建议按以下顺序验证，具体锁文件格式由 P1b 评审决定。

1. **保存多个安装记录。** 复用 [PackageRef](../../crates/harnix-plugin/src/resolve.rs#L11-L21) 的 ID、规范来源、版本和内容摘要，保留每次安装对应的提交与验证信息。不同来源可以复用相同字节，不能共用授权。旧锁文件迁移失败时保留原文件。
2. **只切换目标工作区。** 新版本先写不可变副本和安装记录，准备好依赖与目录后，再切换 A 的选择并生成新实例。B 的选择、授权和运行任务保持不变。安装成功但切换失败时，A 继续用旧版。
3. **按引用回收。** 核对仍被工作区、在途任务和回退记录引用的版本。记录损坏或无法读全时暂停回收。回退重新核验目标版本，生成新实例，旧请求不复活。

## 4. 放到后续阶段的细节

| 阶段 | Winc 经验 | 建议验收 |
| --- | --- | --- |
| P1c | [运行依赖检查](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/requires.rs#L1-L8)在实际执行的主机上判断工具是否存在，不靠运行它来探测。 | SSH 客户端装有工具、远端缺失时，指出远端缺什么。未授权时不运行探测命令。 |
| P2 | [页面广播](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/code/process/broadcast.rs#L1-L22)先校验再分批发送，输入法组字只延迟相关标签。[文档视图调度](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/code/views/scheduler.rs#L1-L15)对已取消请求保留有限额度。 | 一个插件连续滚动、取消和重绘时，另一个面板仍能交互。输入中文时外部刷新不覆盖组字。 |
| P3/P4 | [初始化协商](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/code/messages/capabilities.rs#L1-L46)从实际运行时常量生成上限。[编辑器命令](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/code/commands.rs#L1-L19)只开放明确允许的动作。 | 客户端提前知道消息与节点上限，超限只拒绝当前请求。插件不能借通用命令绕过终端或写入审批。 |
| Agent 写入 | [记录首次写入前的基线](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/code/buffers/changes.rs#L1-L39)，[撤回时检查文件变化](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/code/buffers/reject.rs#L1-L70)。 | 复用 Harnix 已有快照和补丁审查。插件写入后用户又改过的文件必须显示冲突，不能直接覆盖或删除。 |

## 5. 建议加入 P1b 的验收用例

| 场景 | 通过条件 |
| --- | --- |
| A、B 都启用 1.0，A 升级到 1.1 后重启服务 | A 仍用 1.1，B 仍用 1.0。A 可回退，所有旧实例请求均被拒绝。 |
| 新副本写完、安装记录写完、工作区切换前分别中断 | 重启后工作区只看到完整可用版本，无半写记录，另一个工作区不受影响。 |
| 同仓库只改变另一个插件，随后只改变本插件模板 | 第一次不提示也不改锁。第二次能识别内容变化，同版本不同内容不能静默替换。 |
| 预览后来源换主、候选撤销、控制权转移或旧授权弹窗迟到 | 所有旧确认失效，新来源没有旧权限。 |
| 已安装版本被可信规则撤销，随后断网、重启、尝试回退 | 被撤销版本不能恢复调用，其他未命中版本仍可用，状态和原因可查。 |
| 一次检查多个插件，其中一个损坏，另一个符合要求 | 分别列出结果。损坏包不被执行或安装，独立的有效包可以单独选择。 |
| 同一份输入重复打包，更换文件遍历顺序和时间戳 | 产物可复现，解包后的实际摘要与预览一致。修改可执行位或文件内容后原校验不再通过。 |

可参考 Winc 的[注册表测试](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/registry/tests.rs)、[安装测试](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/install/tests.rs)、[风险清单测试](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/risks.rs#L1143-L1198)和[进程退出时的编辑保护测试](https://github.com/DEEIX-AI/Winc/blob/f72d9205ff4de862440b4b63b08a234b78c9b2d0/crates/winc-app/src/app/plugins/code/process/tests.rs#L323-L397)。以上是建议新增的场景，未计入 Harnix 已通过的 P1a 验收。
