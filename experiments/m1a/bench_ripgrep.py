#!/usr/bin/env python3
"""NFR-P11 实测脚本：在 repo-100k（200 文件 × 500 行 = 100,000 行）上执行 36 次 ripgrep 进程外检索并统计耗时。"""

import statistics
import subprocess
import sys
import time
from pathlib import Path

RG = "/usr/local/bin/rg"
CORPUS_DIR = Path("/Users/xdo/ws/harnix/experiments/m1a/corpus/repo-100k")

QUERIES = [
    ("ascii_vimgrep", ["--vimgrep", "buffer2"]),
    ("ascii_exact", ["--vimgrep", "window"]),
    ("ascii_rare", ["--vimgrep", "nodes"]),
    ("cjk_char", ["--vimgrep", "玄"]),
    ("cjk_regex", ["--vimgrep", "玄|黄|宇"]),
    ("regex_fn", ["--vimgrep", r"fn\s+let"]),
    ("regex_brace", ["--vimgrep", r"\bstruct\s+impl\b"]),
    ("case_insensitive", ["--vimgrep", "-i", "BUFFER"]),
    ("json_output", ["--json", "parser"]),
    ("word_boundary", ["--vimgrep", "-w", "root"]),
    ("count_mode", ["-c", "token"]),
    ("multi_alt", ["--vimgrep", r"lexer|parser|branch"]),
]


def run_one(args):
    t0 = time.perf_counter()
    proc = subprocess.run(
        [RG, "--no-config", *args, str(CORPUS_DIR)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    dt_ms = (time.perf_counter() - t0) * 1000.0
    if proc.returncode not in (0, 1):
        raise RuntimeError(f"rg failed ({proc.returncode}): {proc.stderr.decode()}")
    lines = proc.stdout.splitlines()
    return dt_ms, len(lines)


def main():
    if not CORPUS_DIR.is_dir():
        print(f"missing corpus: {CORPUS_DIR}", file=sys.stderr)
        return 2

    ver = subprocess.check_output([RG, "--version"], text=True).splitlines()[0]
    print(f"=== NFR-P11 ripgrep Benchmark ({ver}) ===")
    print(f"corpus={CORPUS_DIR}")

    # 预热 3 次
    for _ in range(3):
        run_one(["--vimgrep", "buffer2"])

    # 运行 3 轮 × 12 种查询 = 36 次正式测量
    samples = []
    for round_idx in range(3):
        for name, args in QUERIES:
            dt_ms, hits = run_one(args)
            samples.append((round_idx + 1, name, dt_ms, hits))
            print(f"r{round_idx+1} {name:18s} elapsed={dt_ms:7.3f}ms lines={hits}")

    times = sorted(s[2] for s in samples)
    p50 = statistics.median(times)
    p95_idx = min(len(times) - 1, round((len(times) - 1) * 0.95))
    p95 = times[p95_idx]
    mx = times[-1]
    mn = times[0]
    print(
        f"\nSUMMARY n={len(times)} min={mn:.3f}ms p50={p50:.3f}ms p95={p95:.3f}ms max={mx:.3f}ms"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
