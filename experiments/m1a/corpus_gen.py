#!/usr/bin/env python3
"""M-1a 确定性测试语料生成器。

只用 random.Random(20261211).random() 生成全部随机数，不用其他随机源。
同参数同输出；改这个文件的规则要同步改 docs/spikes/M-1a-preregistration.md
第 3 节并升版。语料文件本身不入仓，报告里记字节数、行数和 sha256。

用法：
    python3 corpus_gen.py lines-20k <out.txt>
    python3 corpus_gen.py lines-100k <out.txt>
    python3 corpus_gen.py file-5mb <out.txt>
    python3 corpus_gen.py file-100mb <out.txt>
    python3 corpus_gen.py singleline-5mb <out.txt>
    python3 corpus_gen.py repo-100k <outdir>
"""

import hashlib
import random
import sys
from pathlib import Path

SEED = 20261211

WORDS = (
    "fn let mut struct impl enum trait const static type where match "
    "return move ref self Self pub crate mod use async await loop "
    "while for in if else break continue guard buffer cursor window "
    "render layout scroll frame packet stream channel buffer2 "
    "search token parser lexer nodes tree leaf branch root"
).split()

CJK = "天地玄黄宇宙洪荒日月盈昃辰宿列张律吕调阳云腾致雨露结为霜金生丽水玉出昆冈剑号巨阙珠称夜光"


def make_line(rng):
    r = rng.random()
    if r < 0.55:
        n = 3 + int(rng.random() * 10)
        return " ".join(WORDS[int(rng.random() * len(WORDS))] for _ in range(n))
    if r < 0.75:
        parts = []
        for _ in range(2 + int(rng.random() * 3)):
            parts.append(WORDS[int(rng.random() * len(WORDS))])
            m = 4 + int(rng.random() * 13)
            parts.append("".join(CJK[int(rng.random() * len(CJK))] for _ in range(m)))
        return " ".join(parts)
    if r < 0.90:
        target = 120 + int(rng.random() * 161)
        parts = []
        total = 0
        while total < target:
            w = WORDS[int(rng.random() * len(WORDS))]
            parts.append(w)
            total += len(w) + 1
        return " ".join(parts)
    if rng.random() < 0.5:
        return ""
    w = WORDS[int(rng.random() * len(WORDS))]
    return w[: 1 + int(rng.random() * 2)]


def terminator(index):
    return "\r\n" if index % 37 == 36 else "\n"


def write_lines(out_path, line_count, final_newline):
    rng = random.Random(SEED)
    digest = hashlib.sha256()
    written = 0
    with open(out_path, "w", encoding="utf-8", newline="") as f:
        for i in range(line_count):
            term = terminator(i) if (final_newline or i < line_count - 1) else ""
            data = (make_line(rng) + term).encode("utf-8")
            f.write(data.decode("utf-8"))
            digest.update(data)
            written += len(data)
    print(f"{out_path} bytes={written} lines={line_count} sha256={digest.hexdigest()}")


def write_file(out_path, target_bytes):
    rng = random.Random(SEED)
    digest = hashlib.sha256()
    written = 0
    lines = 0
    with open(out_path, "w", encoding="utf-8", newline="") as f:
        while written < target_bytes:
            term = terminator(lines)
            data = (make_line(rng) + term).encode("utf-8")
            f.write(data.decode("utf-8"))
            digest.update(data)
            written += len(data)
            lines += 1
    print(f"{out_path} bytes={written} lines={lines} sha256={digest.hexdigest()}")


def write_single_line(out_path, target_bytes):
    rng = random.Random(SEED)
    parts = []
    written = 0
    while written < target_bytes:
        piece = WORDS[int(rng.random() * len(WORDS))] + " "
        parts.append(piece)
        written += len(piece.encode("utf-8"))
    data = "".join(parts).encode("utf-8")
    digest = hashlib.sha256(data)
    Path(out_path).write_bytes(data)
    print(f"{out_path} bytes={len(data)} lines=1 sha256={digest.hexdigest()}")


def write_repo(outdir):
    out = Path(outdir)
    out.mkdir(parents=True, exist_ok=True)
    rng = random.Random(SEED)
    combined = hashlib.sha256()
    for fi in range(200):
        name = f"file-{fi:04d}.txt"
        digest = hashlib.sha256()
        with open(out / name, "w", encoding="utf-8", newline="") as f:
            for li in range(500):
                data = (make_line(rng) + terminator(li)).encode("utf-8")
                f.write(data.decode("utf-8"))
                digest.update(data)
        combined.update(name.encode("utf-8"))
        combined.update(digest.hexdigest().encode("ascii"))
    print(f"{outdir} files=200 lines=100000 sha256={combined.hexdigest()}")


def main(argv):
    if len(argv) != 3:
        print(__doc__.strip())
        return 2
    profile, out = argv[1], argv[2]
    mib = 1024 * 1024
    if profile == "lines-20k":
        write_lines(out, 20000, final_newline=False)
    elif profile == "lines-100k":
        write_lines(out, 100000, final_newline=False)
    elif profile == "file-5mb":
        write_file(out, 5 * mib)
    elif profile == "file-100mb":
        write_file(out, 100 * mib)
    elif profile == "singleline-5mb":
        write_single_line(out, 5 * mib)
    elif profile == "repo-100k":
        write_repo(out)
    else:
        print(f"unknown profile: {profile}")
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))