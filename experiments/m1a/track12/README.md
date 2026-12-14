# M-1a Track 1 + Track 2 合并原型

本实验工程独立于根 workspace（自带 `[workspace]`），用于验证：
- **第 1 轨**：`rune` + `rune-edit` 的 IME 组合态在自绘编辑器视口与原生 `text_input` 搜索框之间的表现与差分归因；
- **第 2 轨**：基于 `crop`（B-tree rope）+ 分块流式加载 + 视口虚拟化 + 行版本缓存 + 长行横向裁剪的全规格编辑器内核性能。

## 上游依赖定位

- `rune`：`https://github.com/anomalyco/rune`（`branch = dev`，`rev = ae4d6ab25fc0e73576005435a2f52af0942fe314`）
- 复现前置步骤（先浅克隆至 `/tmp/rune-ref` 避免 Cargo 全历史克隆卡死）：
  ```sh
  git clone --depth 1 --branch dev https://github.com/anomalyco/rune /tmp/rune-ref
  ```

## 运行方式

1. **生成冻结语料**（在仓库根目录执行）：
   ```sh
   mkdir -p experiments/m1a/corpus
   python3 experiments/m1a/corpus_gen.py lines-100k experiments/m1a/corpus/lines-100k.txt
   python3 experiments/m1a/corpus_gen.py file-100mb experiments/m1a/corpus/file-100mb.txt
   python3 experiments/m1a/corpus_gen.py singleline-5mb experiments/m1a/corpus/singleline-5mb.txt
   ```

2. **运行 Track 2 全规格自动化探针**：
   ```sh
   cargo run --release --manifest-path experiments/m1a/track12/Cargo.toml -- --bench experiments/m1a/corpus
   ```

3. **打开真实窗口测 Track 1 CJK IME（拼音 / 日语 / 韩语）与差分归因**：
   ```sh
   cargo run --release --manifest-path experiments/m1a/track12/Cargo.toml -- --open experiments/m1a/corpus/lines-100k.txt
   ```
   - 主编辑器区激活时自绘光标挂了 `El::ime_cursor()`，系统候选窗应紧跟光标；
   - 顶部提供原生 `text_input` 搜索框，若编辑器视口内任一 IME 场景异常，点击搜索框复测同一输入法操作即可做差分归因。
