# NFR-P11 实测报告（`ripgrep` 全仓搜索响应）

| 项 | 值 |
| --- | --- |
| 状态 | **通过（`go`）** |
| 判据依据 | `docs/requirements/nonfunctional.md` NFR-P11（`P95 < 1s`，10 万行仓库）；`docs/spikes/M-1a-preregistration.md` v1.1 第 7 节（≥30 次查询） |
| 脚本路径 | `experiments/m1a/bench_ripgrep.py` |
| 测量日期 | 2026-12-14 |

## 环境记录（附录 A）

| 字段 | 值 |
| --- | --- |
| 日期与测量者 | 2026-12-14；AI 辅助执行 |
| 主机（CPU / 内存）与 OS 版本 | Intel(R) Core(TM) i5-1038NG7 CPU @ 2.00GHz；16 GiB RAM；macOS 26.5.1 (Build 25F80) |
| 存储介质与型号 | 本机内置 NVMe SSD |
| `ripgrep` 版本与路径 | `ripgrep 15.2.0`（`/usr/local/bin/rg`，Homebrew 安装；features: `+pcre2`, simd runtime `+AVX2`） |
| 语料集与 SHA-256 | `experiments/m1a/corpus/repo-100k/`（`200` 文件 × `500` 行 = `100,000` 行，联合 sha256=`e35e8c03c01c036da8d1515164b1100be1b53906fcaca172ebb1b869b98cbd83`） |
| 测量命令 | `python3 /Users/xdo/ws/harnix/experiments/m1a/bench_ripgrep.py`（预热 3 次 + 3 轮 × 12 类查询 = **36 次进程外冷启 `rg` 调用**） |

## 原始测量数据（36 次样本，单位：ms）

| 轮次 | 查询类别 | 耗时 (ms) | 返回行数 |
| --- | --- | --- | --- |
| R1 | `ascii_vimgrep` (`--vimgrep buffer2`) | 31.069 | 19,289 |
| R1 | `ascii_exact` (`--vimgrep window`) | 37.794 | 19,133 |
| R1 | `ascii_rare` (`--vimgrep nodes`) | 36.031 | 19,112 |
| R1 | `cjk_char` (`--vimgrep 玄`) | 32.079 | 13,723 |
| R1 | `cjk_regex` (`--vimgrep 玄\|黄\|宇`) | 40.779 | 41,367 |
| R1 | `regex_fn` (`--vimgrep fn\s+let`) | 20.798 | 341 |
| R1 | `regex_brace` (`--vimgrep \bstruct\s+impl\b`) | 24.270 | 316 |
| R1 | `case_insensitive` (`--vimgrep -i BUFFER`) | 42.321 | 38,436 |
| R1 | `json_output` (`--json parser`) | 35.212 | 16,298 |
| R1 | `word_boundary` (`--vimgrep -w root`) | 36.492 | 19,057 |
| R1 | `count_mode` (`-c token`) | 19.012 | 200 |
| R1 | `multi_alt` (`--vimgrep lexer\|parser\|branch`) | 51.388 | 57,694 |
| R2 | `ascii_vimgrep` | 29.735 | 19,289 |
| R2 | `ascii_exact` | 34.447 | 19,133 |
| R2 | `ascii_rare` | 31.525 | 19,112 |
| R2 | `cjk_char` | 51.272 | 13,723 |
| R2 | `cjk_regex` | 41.450 | 41,367 |
| R2 | `regex_fn` | 22.188 | 341 |
| R2 | `regex_brace` | 19.939 | 316 |
| R2 | `case_insensitive` | 45.470 | 38,436 |
| R2 | `json_output` | 31.020 | 16,298 |
| R2 | `word_boundary` | 28.512 | 19,057 |
| R2 | `count_mode` | 20.894 | 200 |
| R2 | `multi_alt` | 45.897 | 57,694 |
| R3 | `ascii_vimgrep` | 32.298 | 19,289 |
| R3 | `ascii_exact` | 37.353 | 19,133 |
| R3 | `ascii_rare` | 27.465 | 19,112 |
| R3 | `cjk_char` | 25.505 | 13,723 |
| R3 | `cjk_regex` | 37.002 | 41,367 |
| R3 | `regex_fn` | 24.626 | 341 |
| R3 | `regex_brace` | 22.235 | 316 |
| R3 | `case_insensitive` | 43.239 | 38,436 |
| R3 | `json_output` | 31.756 | 16,298 |
| R3 | `word_boundary` | 36.027 | 19,057 |
| R3 | `count_mode` | 23.565 | 200 |
| R3 | `multi_alt` | 47.475 | 57,694 |

## 汇总与结论

- **样本总数**：36 次（含 `subprocess` 拉起与退出完整端到端开销，最高单次输出 `57,694` 行）。
- **`min = 19.012 ms` / `p50 = 32.189 ms` / `P95 = 47.475 ms` / `max = 51.388 ms`**。
- **对照 `NFR-P11`（`P95 < 1,000 ms`）**：实测 `47.475 ms` 仅为阈值的 `4.7%`（留有约 21 倍余量），结论为 **`go`**（V1 单用 `ripgrep` 进程外路径完全成立，D47 无需动摇）。
