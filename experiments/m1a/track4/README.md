# M-1a Track 4：`yamux` + protobuf + 流优先级原型

本实验工程独立于根 workspace，用于验证 [M-1a-preregistration.md](../../../docs/spikes/M-1a-preregistration.md) v1.1 第 5 节：
1. 本地 `0600` Unix Domain Socket（位于 `0700` 运行目录）上的 `yamux` 多路复用与 protobuf（`prost`）编解码；
2. 握手版本区间协商与未知字段前向兼容；
3. 对照组 A（trivial stub）vs 对照组 B（`crop::Rope` 真实行级增量编辑）；
4. 64KB 视口快照同步耗时；
5. 背景低优 `yamux` 终端子流持续输出时，高优编辑子流通过优先级调度防止队头阻塞的实测延迟。

## 运行

```sh
cargo run --release --manifest-path experiments/m1a/track4/Cargo.toml
```
