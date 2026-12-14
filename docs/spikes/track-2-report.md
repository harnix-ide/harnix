# Track 2 实测报告（编辑器内核 / 大文件可行性闸门）

| 项 | 值 |
| --- | --- |
| 状态 | **自动化内核与无头渲染管线实测通过（`go`，局部待真机补齐）**：全规格语料自动化维度全过；真实桌面窗口冷启（NFR-P1）与 Track 1 真机 CJK IME 交互待桌面操作录屏补齐 |
| 判据依据 | `docs/spikes/M-1a-preregistration.md` v1.1 第 3 节与第 7 节（已冻结） |
| 设计参考 | `docs/spikes/track2-large-file-rendering-research.md` |
| 原型位置 | `experiments/m1a/track12/`（独立 workspace，基于 `crop 0.4.3` + `rune` dev 快照） |
| 测量日期 | 2026-12-14 |

## 环境记录（附录 A）

| 字段 | 值 |
| --- | --- |
| 日期与测量者 | 2026-12-14；AI 辅助执行（所有者在真机桌面补测 Track 1 录屏后补充窗口冷启项） |
| 主机（CPU / 内存）与 OS 版本 | Intel(R) Core(TM) i5-1038NG7 CPU @ 2.00GHz；16 GiB RAM（17,179,869,184 B）；macOS 26.5.1 (Build 25F80) |
| 存储介质与型号 | 本机内置 NVMe SSD（具体磁盘型号待补录） |
| GPU 型号与驱动版本 | 本机集成核显（无头 `rune::Runtime` 测 CPU 布局与图元发射；窗口 GPU 提交待真机窗口运行补充） |
| 网络 | 本机离线测试（不涉网络） |
| rune 消费快照 rev | `anomalyco/rune` `dev` 分支 `ae4d6ab25fc0e73576005435a2f52af0942fe314`（搭配 `crop 0.4.3` 开启 `utf16-metric`） |
| 语料集与 SHA-256 | `file-100mb.txt`: `104857638` B / `1375157` 行（末尾带换行算 `1375158` 编辑行），sha256=`db3319e4c292a9a41370723fb467e852cc4bf6a4cd7e59654fa55c9ed4af1341`<br>`singleline-5mb.txt`: `5242882` B / `1` 行，sha256=`471080e09d6f1692bbc6001c2fac6b515482a7deefe1b1f77aceca1d2b1b76a6`<br>`lines-100k.txt`: `7660053` B / `100000` 行，sha256=`7881de67c6d1c1f3479e3784457301cb05705e32c55d86ad7116c5ceecd29ba6` |
| 测量命令与脚本 | 1. 语料生成：`python3 experiments/m1a/corpus_gen.py <profile> <out>`<br>2. 原型编译：`cargo build --release --manifest-path experiments/m1a/track12/Cargo.toml --offline`<br>3. 自动化实测：`experiments/m1a/track12/target/release/harnix-track12-spike --bench experiments/m1a/corpus` |

## 原始测量数据

| 测试语料 | 测项 | 实测值（release，无后台编译干扰） | 说明 |
| --- | --- | --- | --- |
| `file-100mb.txt` | 首屏可交互就绪 | **`1.00 ms`** | 同步预读前 256 KiB 并建初始 Rope |
| `file-100mb.txt` | 后台流式全量就绪 | **`110.46 ms`** | 后台线程按 512 KiB UTF-8 安全分块，主线程单步合并预算 ≤6ms |
| `file-100mb.txt` | 主线程单步最长耗时 | `6.71 ms` | 远低于 250ms 停滞红线 |
| `file-100mb.txt` | 10ms 心跳探针最大停滞 | **`2.12 ms`** | 独立 10ms 定时线程监控 |
| `file-100mb.txt` | 编辑 + 坐标互转 + 撤销重做 | **`PASS`** | 插入中英文+非 BMP emoji 后验证字节/行/UTF-16 换算与 undo/redo |
| `singleline-5mb.txt` | 首屏 / 全量就绪 | **`0.71 ms` / `6.15 ms`** | 单行 5.24 MB，自动触发超长行高亮降级标记（`degraded=true`） |
| `singleline-5mb.txt` | 可见列段横向裁剪渲染窗口 | **`0.024 ms`** | 只提取 `VISIBLE_COLS = 160` 字符列，绝不整行排版 |
| `singleline-5mb.txt` | 10ms 心跳探针最大停滞 | **`1.28 ms`** | 主线程单步最长 `4.11 ms`，`edit_undo=PASS` |
| `lines-100k.txt` | 连续 1800 帧真实滚动（`rune::Runtime`） | `p50 = 6.784 ms`<br>**`P95 = 8.889 ms`**<br>`max = 20.467 ms` | 通过 `rt.wheel` 实测遍历 `scroll_y = [1200..2160000 / max 2199284]`，心跳采样 1073 次，最大停滞 **`2.65 ms`** |
| `lines-100k.txt` | 1000 次键入 + 退格增量帧（优化后） | `p50 = 9.661 ms`<br>**`P95 = 10.937 ms`**<br>`max = 36.010 ms` | 优化历程：初版全窗口 `doc_rev` + `format!` 堆分配为 `P95=18.196ms`；改 `virtual_rows_key_with` 零堆分配 + 行级版本 `rune::memo` 后压降至 `10.937ms`（`<16ms`） |

## 关键实现路径核验（结构维度）

1. **B-tree 摘要坐标换算**：[doc.rs](file:///Users/xdo/ws/harnix/experiments/m1a/track12/src/doc.rs) 基于 `crop::Rope` 的树上摘要（`byte_of_line` / `line_of_byte` / `utf16_code_unit_of_byte` / `byte_of_utf16_code_unit`），全部为 O(log N) 换算，无全文线性扫描。
2. **后台流式读入**：先同步读取前 256 KiB 至最后一个合法 UTF-8 字符边界即可显示，后台线程按 512 KiB 流式读取并用 `valid_up_to()` 处理跨块多字节汉字，主线程受 6ms/步预算增量追加。
3. **长行横向裁剪与规模降级**：[layout.rs](file:///Users/xdo/ws/harnix/experiments/m1a/track12/src/layout.rs) 只通过 `RopeSlice` 读取 `[scroll_col .. scroll_col + 160)` 可见列；文件 `>20MB` 或单行 `>10KB` 时自动置位高亮降级标记。
4. **渲染性能关键发现**：`rune` 的 `virtual_rows` 若直接传 `format!` 会产生全行数（10 万次）堆分配；正式实现必须像本原型优化版一样，使用 `virtual_rows_key_with` 栈缓冲发射 key 并为每行包裹 `rune::memo` 绑定行级版本号。

## 与预注册判据（第 3 节）逐条对照

| 维度 | 预注册判据 | 本次结论 |
| --- | --- | --- |
| 文件维度 | `file-100mb` 打开 `<2s`，心跳停滞 `≤250ms` | **`go`**（首屏 `1.00ms`、全量 `110.46ms`、停滞 `2.12ms`） |
| 行数维度 | `lines-100k` 滚动无 `>250ms` 停滞并记录帧时间 | **`go`**（`P95 = 8.889ms`，心跳最大停滞 `2.65ms`） |
| 长行维度 | `singleline-5mb` 心跳停滞 `≤250ms` | **`go`**（可见列切片 `0.024ms`，停滞 `1.28ms`） |
| 编辑维度 | 在上述全规格语料上编辑/撤销全过 | **`go`**（全部 `edit_undo=PASS`，键入 `P95=10.937ms < 16ms`） |
| 结构维度 | 走 rope 摘要换算，无全文线性扫描 | **`go`**（O(log N) `crop` 树摘要） |

## 待真机桌面窗口补齐项（不冒充通过）

- **NFR-P1 冷启动（已补测，见 [nfr-p1-p3-report.md](file:///Users/xdo/ws/harnix/docs/spikes/nfr-p1-p3-report.md)）**：已跑 10 次真实 macOS Metal 窗口冷启至 `Presented` 回调，空工作区 `median = 527.93 ms`、`P95 = 593.62 ms`（远小于 `< 1.5s`）；NFR-P3（3 目录 / 200,556 行）双端原型合计中位 `111.15 MiB`（`< 600 MB`）；
- **Track 1（第 1 轨）待补齐项**：英文和简体中文拼音已桌面实测通过并修好光标偏移，仍需补测日语 / 韩语任一第二输入法、Windows 11 微软拼音及留存桌面录屏：
  ```sh
  experiments/m1a/track12/target/release/harnix-track12-spike --open experiments/m1a/corpus/lines-100k.txt
  ```
