"""用独立目录启动 Release 桌面端，检查首帧和本地服务端握手。"""

import argparse
import json
import math
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]


def launch(binary, target, root, full):
    with tempfile.TemporaryDirectory(dir=root) as work:
        runtime = Path(work) / "runtime"
        try:
            run = subprocess.run(
                [binary, "--measure-startup", "--runtime-dir", runtime,
                 "--server-bin", binary.with_name("harnixd" + binary.suffix), target],
                env={**os.environ, "HARNIX_STATE_DIR": str(Path(work) / "desktop")},
                text=True, capture_output=True, timeout=30,
            )
        finally:
            # 等服务端写完状态并退出，再清理本轮目录。
            deadline = time.monotonic() + 5
            while (runtime / "harnix.json").exists():
                if time.monotonic() > deadline:
                    raise RuntimeError("本轮 harnixd 未按时退出")
                time.sleep(0.02)
    if run.returncode or ("CONNECTED=true" in run.stdout) != full or "OUTCOME=Presented" not in run.stdout:
        raise RuntimeError(run.stdout + run.stderr)
    marks = next((line for line in run.stdout.splitlines() if line.startswith("STARTUP_PHASES=")), None)
    if not marks:
        raise RuntimeError("没有分段计时数据，请重新构建桌面端")
    phases = json.loads(marks.partition("=")[2])
    if not (0 <= phases["window.native"] <= phases["frame.first.build"]
            <= phases["display_ms"]):
        raise RuntimeError(f"窗口和首帧计时顺序异常 {phases}")
    if full != ("harnixd.local.ready" in phases):
        raise RuntimeError(f"服务端连接状态与启动模式不符 {phases}")
    elapsed = float(re.search(r"STARTUP_MS=([0-9.]+)", run.stdout).group(1))
    if abs(elapsed - phases["ready_ms"]) > 0.02:
        raise RuntimeError("就绪时间和汇总结果不符")
    return phases


def summary(mode, values):
    count = len(values)
    ready = sorted(values)[math.ceil(count * 0.95) - 1]
    label = 'ready(ms)' if count == 1 else 'P95(ms)'
    return f"{mode} n {count} {label} {ready}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runs", type=int, default=5, help="每个模式的采样次数")
    parser.add_argument("--binary", type=Path, default=ROOT / "target" / "release" /
                        ("harnix.exe" if os.name == "nt" else "harnix"))
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("采样次数必须大于零")
    results = {"lite": [], "full": []}
    with tempfile.TemporaryDirectory(prefix="hx-start-") as directory:
        root = Path(directory)
        file = root / "README.zh-CN.md"
        file.write_bytes((ROOT / file.name).read_bytes())
        empty = root / "empty"
        empty.mkdir()
        for n in range(args.runs):
            for mode, target in (("lite", file), ("full", empty)):
                phases = launch(args.binary.resolve(), target, root, mode == "full")
                print(json.dumps(dict(mode=mode, run=n + 1, **phases)), flush=True)
                results[mode].append(phases["ready_ms"])
    for mode, values in results.items():
        print(summary(mode, values))


if __name__ == "__main__":
    main()
