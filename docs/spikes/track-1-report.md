# Track 1 实测报告（`rune + rune-edit` IME 对接）

| 项 | 值 |
| --- | --- |
| 状态 | **macOS 英文与简体中文拼音复验通过（光标偏差已修复确认），待补第二输入法、Win11、录屏与 NFR-P1（不冒充全过）** |
| 判据依据 | `docs/spikes/M-1a-preregistration.md` v1.1 第 2 节（已冻结） |
| 原型位置 | `experiments/m1a/track12/`（`src/ime_adapter.rs` 与 `src/main.rs`） |
| 测量日期 | 2026-12-14 |

## 环境记录（附录 A）

| 字段 | 值 |
| --- | --- |
| 日期与测量者 | 2026-12-14；项目所有者桌面实测 + AI 修复定位问题 |
| 主机（CPU / 内存）与 OS 版本 | Intel(R) Core(TM) i5-1038NG7 CPU @ 2.00GHz；16 GiB RAM；macOS 26.5.1 (Build 25F80) |
| 存储介质与型号 | 本机内置 NVMe SSD |
| GPU 型号与驱动版本 | 本机集成核显（Metal 后端） |
| 网络 | 本机离线测试 |
| 输入法与版本 | macOS 系统自带英文 + 简体中文拼音输入法（日语/韩语与 Windows 11 微软拼音待补测） |
| rune 消费快照 rev | `anomalyco/rune` `dev` 分支 `ae4d6ab25fc0e73576005435a2f52af0942fe314` |
| 语料或数据集 | `experiments/m1a/corpus/lines-100k.txt`（sha256=`7881de67c6d1c1f3479e3784457301cb05705e32c55d86ad7116c5ceecd29ba6`） |
| 启动命令 | `experiments/m1a/track12/target/release/harnix-track12-spike --open experiments/m1a/corpus/lines-100k.txt` |

## 实测现象与问题修复记录

1. **首轮桌面窗口实测（2026-12-14 所有者实操）**：
   - 在 `lines-100k.txt` 上打开真机桌面窗口，测试英文直接输入与中文拼音输入法；
   - **正面结论**：整个输入与上屏过程**无跳字、无吞字**，`rune` 窗口能正常把 `Ime::Preedit` / `Ime::Commit` 路由进 [ime_adapter.rs](file:///Users/xdo/ws/harnix/experiments/m1a/track12/src/ime_adapter.rs) 并写入底层 `crop::Rope`。
   - **发现的缺陷**：输入文字后，自绘光标竖线不是紧跟输入文字的紧后面，有时落在文字中间。
2. **根因定位与同日修复**：
   - **归因结论**：属于原型布局坐标估算错误，**不是** `rune-edit` 或平台 IME 层的缺陷。初版 [main.rs](file:///Users/xdo/ws/harnix/experiments/m1a/track12/src/main.rs) 用固定乘数 `chars().count() * 8.4` 估算 `caret_x`，而默认字体是比例字体且中文汉字渲染宽度约 14–16 pt，累计误差导致光标落在文字中间。
   - **修复实现**：同日改用 `rune` 原生导出的 Parley 排版接口——可见光标直接以 `.text_highlight(TextHighlight::caret(byte_offset, color))` 绘在 `text` / `rich` 元素上，系统候选窗 `El::ime_cursor()` 锚点改用 `rune::text::advance(&line[..byte_offset], style)` 计算真实宽度（已重新编译并通过 `lines-100k` 性能回归：`typing+frame P95 = 10.850 ms`）。

3. **复验结果（2026-12-14 所有者桌面复测）**：
   - 所有者运行修复后的最新二进制实测，确认光标已紧跟英文和中文输入文字之后，无跳字、无吞字。

## 对接成本行为判据检查

| 判据项 | 检查结果 | 说明 |
| --- | --- | --- |
| 是否必须自建第二套“组合态 → 视觉位置”映射（复制 `DisplayMap` 逻辑） | **未触发** | 直接复用 `rune::text::TextHighlight::caret` 与 `advance` 即可获得与实际文本排版完全一致的光标定位；`ime_adapter.rs` 仅 115 行，未引入第二套排版映射 |
| 窗口输入路由与事件收敛 | **符合 D08 / R17** | 全部 `rune::Ime` / `Clause` 收敛在 `ime_adapter.rs` 内部，未漏出公共签名 |

## 待补齐项（不冒充通过）

1. 补充测试 **日语（Kana）或韩语（한국어）** 任一第二输入法，并核对候选窗跟随光标位置；
2. 补充 **Windows 11（微软拼音）** 实测；
3. 补齐预注册脚本场景（部分拼音上屏、Clause 分段、Esc 取消、组合中移光标、多行折行定位）的逐项通过表与桌面录屏文件名/时长/sha256；
4. **NFR-P1 冷启动（已完成，见 [nfr-p1-p3-report.md](file:///Users/xdo/ws/harnix/docs/spikes/nfr-p1-p3-report.md)）**：在修复后原型上实测 10 次空工作区冷启到 Metal `Presented`，`median = 527.93 ms`、`P95 = 593.62 ms`（`< 1.5s`）。
