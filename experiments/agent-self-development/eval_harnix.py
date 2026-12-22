"""可重复运行 Harnix Agent 三道对照题（type / utf16 / crlf）的评测与报告脚本。

明确区分三种评测模式（绝不混淆）：
- real_model: 调用真实模型接口（本机推理端点或用户显式配置的云端端点）
- mock_http: 连接本机模拟 HTTP 接口（仅验证协议和运行时，不代表真实模型能力）
- script_replay: 固定工具脚本回放（仅验证工具链配合）

脚本不会打印任何 API Key，也不会在用户未显式传入允许参数时向外部服务发送代码。
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import tempfile
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

import bench

VALID_MODES = ("real_model", "mock_http", "script_replay")
DEFAULT_CASES = ("type", "utf16", "crlf", "multifile", "feature", "workspace")


@dataclass
class TrialMetrics:
    case: str
    mode: str
    provider: str
    model: str
    passed: bool
    first_try_passed: bool
    check_stage: str
    duration_ms: int
    model_steps: int
    tool_calls_total: int
    tool_calls_by_name: dict[str, int] = field(default_factory=dict)
    tool_errors: int = 0
    tool_errors_by_name: dict[str, int] = field(default_factory=dict)
    input_tokens: int = 0
    output_tokens: int = 0
    cache_read_tokens: int = 0
    cache_write_tokens: int = 0
    human_interventions: int = 0
    failure_reason: str = ""
    raw_detail: str = ""

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


def classify_failure(
    *,
    passed: bool,
    check_stage: str,
    status: str,
    error: str,
    tool_errors: int,
) -> str:
    """将未通过或异常任务归类为可读原因。"""
    if passed:
        return ""
    low_err = (error or "").lower()
    if "401" in low_err or "403" in low_err or "api_key" in low_err:
        return "auth_error"
    if "429" in low_err:
        return "rate_limit"
    if "data_egress_blocked" in low_err or "local_only" in low_err:
        return "egress_blocked"
    if "超时" in error or "timeout" in low_err:
        return "timeout"
    if "取消" in error or status == "cancelled":
        return "cancelled"
    if status == "max_steps_reached":
        return "max_steps_reached"
    if check_stage == "scope":
        return "scope_violation"
    if check_stage == "compile":
        return "compile_error"
    if check_stage == "test":
        return "test_failed"
    if tool_errors > 0 and status == "failed":
        return "tool_and_runtime_error"
    return status or "unknown_failure"


def parse_provenance_metrics(
    *,
    case: str,
    mode: str,
    provenance: dict[str, Any],
    check_result: dict[str, Any],
    duration_ms: int,
    human_interventions: int = 0,
) -> TrialMetrics:
    """从 TaskProvenance JSON 与 bench.check 结果提取标准评测指标。"""
    if mode not in VALID_MODES:
        raise ValueError(f"不支持的评测模式: {mode!r}，可选 {VALID_MODES}")

    binding = provenance.get("model_binding") or {}
    provider = str(binding.get("provider") or provenance.get("provider") or "")
    model = str(binding.get("model") or provenance.get("model") or "")
    status = str(provenance.get("status") or "")
    error = str(provenance.get("error") or "")

    tool_records = provenance.get("tool_records") or []
    by_name: dict[str, int] = {}
    errors_by_name: dict[str, int] = {}
    tool_errors = 0
    for rec in tool_records:
        name = str(rec.get("tool_name") or "unknown")
        by_name[name] = by_name.get(name, 0) + 1
        if rec.get("is_error"):
            tool_errors += 1
            errors_by_name[name] = errors_by_name.get(name, 0) + 1

    messages = provenance.get("messages") or []
    model_steps = sum(1 for m in messages if m.get("role") == "assistant")
    passed = bool(check_result.get("passed"))
    stage = str(check_result.get("stage") or "")
    detail = str(check_result.get("detail") or error)[:800]

    reason = classify_failure(
        passed=passed,
        check_stage=stage,
        status=status,
        error=error,
        tool_errors=tool_errors,
    )

    return TrialMetrics(
        case=case,
        mode=mode,
        provider=provider,
        model=model,
        passed=passed,
        first_try_passed=passed and human_interventions == 0,
        check_stage=stage,
        duration_ms=max(0, int(duration_ms)),
        model_steps=model_steps,
        tool_calls_total=len(tool_records),
        tool_calls_by_name=dict(sorted(by_name.items())),
        tool_errors=tool_errors,
        tool_errors_by_name=dict(sorted(errors_by_name.items())),
        input_tokens=int(provenance.get("total_input_tokens") or 0),
        output_tokens=int(provenance.get("total_output_tokens") or 0),
        cache_read_tokens=int(provenance.get("total_cache_read_tokens") or 0),
        cache_write_tokens=int(provenance.get("total_cache_write_tokens") or 0),
        human_interventions=max(0, int(human_interventions)),
        failure_reason=reason,
        raw_detail=detail,
    )


def summarize_results(results: list[TrialMetrics]) -> dict[str, Any]:
    """汇总多题评测统计，按模式分组防止误把 mock_http/script_replay 当成真实模型。"""
    grouped: dict[str, list[TrialMetrics]] = {}
    for r in results:
        grouped.setdefault(r.mode, []).append(r)

    summary_by_mode: dict[str, Any] = {}
    for mode, items in sorted(grouped.items()):
        total = len(items)
        passed = sum(1 for x in items if x.passed)
        first_try = sum(1 for x in items if x.first_try_passed)
        summary_by_mode[mode] = {
            "total": total,
            "passed": passed,
            "pass_rate": round(passed / total, 4) if total else 0.0,
            "first_try_passed": first_try,
            "total_duration_ms": sum(x.duration_ms for x in items),
            "total_tool_calls": sum(x.tool_calls_total for x in items),
            "total_tool_errors": sum(x.tool_errors for x in items),
            "total_input_tokens": sum(x.input_tokens for x in items),
            "total_output_tokens": sum(x.output_tokens for x in items),
            "total_cache_read_tokens": sum(x.cache_read_tokens for x in items),
            "total_cache_write_tokens": sum(x.cache_write_tokens for x in items),
            "total_human_interventions": sum(x.human_interventions for x in items),
        }

    return {
        "schema_version": 1,
        "by_mode": summary_by_mode,
        "trials": [r.to_dict() for r in results],
    }


def render_markdown_report(summary: dict[str, Any]) -> str:
    """将汇总字典渲染为中文白话 Markdown 表格。"""
    lines = ["# Harnix Agent 对照评测结果", ""]
    by_mode = summary.get("by_mode") or {}
    if by_mode:
        lines.append("## 按评测模式汇总")
        lines.append("")
        lines.append("| 模式 | 通过/总数 | 通过率 | 无人纠正通过 | 总耗时(ms) | 工具调用(失败) | Token(入/出) | 缓存命中 |")
        lines.append("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
        for mode, st in by_mode.items():
            in_tok = st["total_input_tokens"]
            cache_r = st.get("total_cache_read_tokens", 0)
            hit_pct = f"{(cache_r * 100.0 / in_tok):.1f}%" if in_tok > 0 and cache_r > 0 else "-"
            lines.append(
                f"| `{mode}` | {st['passed']}/{st['total']} | {st['pass_rate'] * 100:.1f}% | "
                f"{st['first_try_passed']} | {st['total_duration_ms']} | "
                f"{st['total_tool_calls']} ({st['total_tool_errors']}) | "
                f"{in_tok} / {st['total_output_tokens']} | {hit_pct} |"
            )
        lines.append("")

    trials = summary.get("trials") or []
    if trials:
        lines.append("## 单题明细")
        lines.append("")
        lines.append("| 题目 | 模式 | 模型 | 通过 | 阶段 | 耗时(ms) | 步数 | 工具(失败) | Token(入/出) | 人工干预 | 失败原因 |")
        lines.append("| --- | --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | --- |")
        for t in trials:
            model_label = f"{t['provider']}/{t['model']}".strip("/") or "-"
            passed_txt = "通过" if t["passed"] else "未通过"
            reason = t["failure_reason"] or "-"
            lines.append(
                f"| `{t['case']}` | `{t['mode']}` | `{model_label}` | {passed_txt} | "
                f"`{t['check_stage']}` | {t['duration_ms']} | {t['model_steps']} | "
                f"{t['tool_calls_total']} ({t['tool_errors']}) | "
                f"{t['input_tokens']} / {t['output_tokens']} | "
                f"{t['human_interventions']} | {reason} |"
            )
        lines.append("")
    return "\n".join(lines)


def _is_loopback_url(url: str) -> bool:
    low = (url or "").strip().lower()
    return (
        low.startswith("http://127.0.0.1")
        or low.startswith("http://localhost")
        or low.startswith("http://[::1]")
    )


def run_codex_case(case: str, model: str | None = None, timeout_secs: int = 300) -> TrialMetrics:
    """用本机 Codex CLI 对 bench.py 生成的独立公开 harnix-core 副本做同题对照。"""
    with tempfile.TemporaryDirectory(prefix=f"harnix-codex-{case}-") as tmp:
        project_dir = Path(tmp) / "project"
        prompt = bench.prepare(case, project_dir)
        cmd = [
            "codex",
            "exec",
            "--skip-git-repo-check",
            "--sandbox",
            "workspace-write",
            "-C",
            str(project_dir),
            "--json",
        ]
        if model:
            cmd.extend(["-m", model])
        cmd.append(prompt)

        t0 = time.monotonic()
        status = "completed"
        err = ""
        in_tok = 0
        out_tok = 0
        cache_read_tok = 0
        tool_calls = 0
        tool_errors = 0
        steps = 0
        try:
            proc = subprocess.run(
                cmd,
                text=True,
                capture_output=True,
                timeout=timeout_secs,
                check=False,
            )
            if proc.returncode != 0:
                status = "failed"
                err = (proc.stderr or proc.stdout)[-800:]
            for line in proc.stdout.splitlines():
                line = line.strip()
                if not line.startswith("{"):
                    continue
                try:
                    ev = json.loads(line)
                except json.JSONDecodeError:
                    continue
                ev_type = str(ev.get("type") or "")
                if ev_type == "turn.completed":
                    steps += 1
                    usage = ev.get("usage") or {}
                    in_tok += int(usage.get("input_tokens") or 0)
                    out_tok += int(usage.get("output_tokens") or 0)
                    cache_read_tok += int(usage.get("cached_input_tokens") or 0)
                elif ev_type == "item.completed":
                    item = ev.get("item") or {}
                    if item.get("type") in ("command_execution", "file_change", "mcp_tool_call"):
                        tool_calls += 1
                        if item.get("exit_code") not in (None, 0) or item.get("status") == "failed":
                            tool_errors += 1
        except subprocess.TimeoutExpired:
            status = "failed"
            err = "timeout"

        duration_ms = int((time.monotonic() - t0) * 1000)
        check_res = bench.check(case, project_dir)
        passed = bool(check_res.get("passed"))
        stage = str(check_res.get("stage") or "")
        return TrialMetrics(
            case=case,
            mode="real_model",
            provider="codex-cli",
            model=model or "codex-default",
            passed=passed,
            first_try_passed=passed,
            check_stage=stage,
            duration_ms=duration_ms,
            model_steps=steps,
            tool_calls_total=tool_calls,
            tool_calls_by_name={},
            tool_errors=tool_errors,
            input_tokens=in_tok,
            output_tokens=out_tok,
            cache_read_tokens=cache_read_tok,
            human_interventions=0,
            failure_reason=classify_failure(
                passed=passed,
                check_stage=stage,
                status=status,
                error=err,
                tool_errors=tool_errors,
            ),
            raw_detail=str(check_res.get("detail") or err)[:800],
        )


def build_harnix_agent_run_cmd(
    *,
    eval_bin: Path,
    workspace_dir: Path,
    runtime_dir: Path,
    prompt: str,
    provider: str,
    model: str,
    base_url: str,
    egress: str,
    out_json: Path,
    api_key_env: str = "",
    use_saved_credentials: bool = False,
    session_id: str = "",
    max_steps: int | None = None,
) -> list[str]:
    """组装调用 `harnixd --agent-run` 的命令行参数。"""
    cmd = [
        str(eval_bin),
        "--agent-run",
        "--runtime-dir",
        str(runtime_dir),
        "--workspace",
        str(workspace_dir),
        "--prompt",
        prompt,
        "--provider",
        provider,
        "--model",
        model,
        "--base-url",
        base_url,
        "--egress",
        egress,
        "--mode",
        "execute",
        "--out",
        str(out_json),
    ]
    if api_key_env:
        cmd.extend(["--api-key-env", api_key_env])
    if use_saved_credentials:
        cmd.append("--use-saved-credentials")
    if session_id:
        cmd.extend(["--session-id", session_id])
    if max_steps is not None:
        cmd.extend(["--max-steps", str(max_steps)])
    return cmd


def _start_replay_mock_server(case: str):
    """为 `harnix-replay` 起一个本机回环模拟 SSE 服务（绝不代表真实模型能力）。"""
    from http.server import BaseHTTPRequestHandler, HTTPServer
    import threading

    good, bad, _ = bench.CASES[case]
    if case == "multifile":
        steps = [
            ("r1", "fs_read", {"path": "src/cursor.rs", "start_line": 1, "end_line": 50}),
            ("r2", "fs_read", {"path": "src/lib.rs", "start_line": 1, "end_line": 200}),
            (
                "e1",
                "fs_edit",
                {
                    "path": "src/cursor.rs",
                    "old_text": "ch.len_utf8()",
                    "new_text": "ch.len_utf16()",
                    "summary": "replay fix cursor utf16",
                },
            ),
            (
                "e2",
                "fs_edit",
                {
                    "path": "src/lib.rs",
                    "old_text": "let body = if chunk.ends_with('\\n') {\n                body\n            }",
                    "new_text": (
                        "let body = if chunk.ends_with('\\n') {\n"
                        "                body.trim_suffix('\\r')\n"
                        "            }"
                    ),
                    "summary": "replay fix lib crlf",
                },
            ),
            ("t1", "proc_exec", {"program": "cargo", "args": ["test", "--offline", "--lib"]}),
        ]
    elif case == "workspace":
        steps = [
            ("p1", "project_context", {}),
            ("e1", "fs_write", {"path": "crates/core/src/lib.rs", "content": bench._build_workspace_core_source(bench.FEATURE_LINEMAP_METHODS), "summary": "normalize reverse range in ws-core"}),
            ("e2", "fs_write", {"path": "crates/edit/src/lib.rs", "content": bench.WS_EDIT_GOOD, "summary": "use LineMap::byte_range_of in ws-edit"}),
            ("e3", "fs_write", {"path": "crates/lsp/src/lib.rs", "content": bench.WS_LSP_GOOD, "summary": "resolve, check overlap, and reverse apply in ws-lsp"}),
            ("t1", "proc_exec", {"program": "cargo", "args": ["test", "--workspace", "--offline"]}),
        ]
    elif case == "feature":
        steps = [
            ("w1", "fs_write", {"path": "src/range.rs", "content": bench.FEATURE_RANGE_GOOD, "summary": "add TextRange"}),
            (
                "e1",
                "fs_edit",
                {
                    "path": "src/lib.rs",
                    "edits": [
                        {"old_text": "/// A position in a document:", "new_text": "mod range;\npub use range::TextRange;\n\n/// A position in a document:"},
                        {"old_text": "#[cfg(test)]\nmod tests", "new_text": "impl LineMap {\n" + bench.FEATURE_LINEMAP_METHODS + "}\n\n#[cfg(test)]\nmod tests"},
                    ],
                    "summary": "export TextRange and LineMap range helpers",
                },
            ),
            ("t1", "proc_exec", {"program": "cargo", "args": ["test", "--offline", "--lib"]}),
        ]
    else:
        if case == "crlf":
            # crlf 的原串仅 "body" 在源码里出现多处，回放脚本须给出唯一上下文。
            old_text = "let body = if chunk.ends_with('\\n') {\n                body\n            }"
            new_text = (
                "let body = if chunk.ends_with('\\n') {\n"
                "                body.trim_suffix('\\r')\n"
                "            }"
            )
        else:
            old_text, new_text = bad, good
        steps = [
            ("r1", "fs_read", {"path": "src/lib.rs", "start_line": 1, "end_line": 200}),
            (
                "e1",
                "fs_edit",
                {"path": "src/lib.rs", "old_text": old_text, "new_text": new_text, "summary": f"replay fix {case}"},
            ),
            ("t1", "proc_exec", {"program": "cargo", "args": ["test", "--offline", "--lib"]}),
        ]
    state = {"idx": 0}

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            length = int(self.headers.get("Content-Length") or "0")
            if length > 0:
                self.rfile.read(length)
            idx = state["idx"]
            state["idx"] += 1
            if idx < len(steps):
                cid, name, args = steps[idx]
                payload = {
                    "choices": [
                        {
                            "delta": {
                                "tool_calls": [
                                    {
                                        "index": 0,
                                        "id": cid,
                                        "type": "function",
                                        "function": {
                                            "name": name,
                                            "arguments": json.dumps(args, ensure_ascii=False),
                                        },
                                    }
                                ]
                            }
                        }
                    ]
                }
            else:
                payload = {"choices": [{"delta": {"content": "replay done"}}]}
            body = f"data: {json.dumps(payload, ensure_ascii=False)}\n\ndata: [DONE]\n\n".encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format, *args):
            return

    server = HTTPServer(("127.0.0.1", 0), Handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, f"http://127.0.0.1:{port}/v1"


def run_harnix_case(
    *,
    case: str,
    mode: str,
    provider: str,
    model: str,
    base_url: str,
    api_key_env: str,
    allow_external: bool,
    eval_bin: Path,
    timeout_secs: int = 300,
    use_saved_credentials: bool = False,
    save_dir: Path | None = None,
    max_steps: int | None = None,
) -> TrialMetrics:
    """调用 `harnixd --agent-run` 无头入口运行单道对照题。"""
    if mode not in VALID_MODES:
        raise ValueError(f"非法模式: {mode}")
    if mode == "real_model" and not _is_loopback_url(base_url) and not allow_external:
        raise ValueError(
            "安全拒绝：未传 --allow-external 时，不允许向非本机端点发送对照题代码"
        )
    if not eval_bin.is_file():
        raise FileNotFoundError(
            f"未找到评测驱动 {eval_bin}；请先编译: cargo build -p harnixd --bin harnixd"
        )

    env = os.environ.copy()
    if api_key_env and api_key_env not in env:
        raise ValueError(f"环境变量 {api_key_env} 未设置")

    with tempfile.TemporaryDirectory(prefix=f"harnix-eval-{case}-") as tmp:
        project_dir = Path(tmp) / "project"
        runtime_dir = Path(tmp) / "rt"
        prompt = bench.prepare(case, project_dir)
        out_json = Path(tmp) / "provenance.json"
        egress = "cloud_direct" if (allow_external and not _is_loopback_url(base_url)) else "local_only"
        cmd = build_harnix_agent_run_cmd(
            eval_bin=eval_bin,
            workspace_dir=project_dir,
            runtime_dir=runtime_dir,
            prompt=prompt,
            provider=provider,
            model=model,
            base_url=base_url,
            egress=egress,
            out_json=out_json,
            api_key_env=api_key_env,
            use_saved_credentials=use_saved_credentials,
            max_steps=max_steps,
        )
        t0 = time.monotonic()
        status = "completed"
        err = ""
        try:
            proc = subprocess.run(
                cmd,
                env=env,
                text=True,
                capture_output=True,
                timeout=timeout_secs,
                check=False,
            )
            if proc.returncode != 0:
                status = "failed"
                err = (proc.stderr or proc.stdout)[-800:]
        except subprocess.TimeoutExpired:
            status = "failed"
            err = "timeout"
        duration_ms = int((time.monotonic() - t0) * 1000)

        prov: dict[str, Any] = {"status": status, "error": err}
        if out_json.is_file():
            try:
                prov = json.loads(out_json.read_text(encoding="utf-8"))
            except json.JSONDecodeError:
                pass
        check_res = bench.check(case, project_dir)
        if save_dir is not None:
            save_dir.mkdir(parents=True, exist_ok=True)
            (save_dir / f"{case}.provenance.json").write_text(
                json.dumps(prov, ensure_ascii=False, indent=2), encoding="utf-8"
            )
            (save_dir / f"{case}.check.json").write_text(
                json.dumps(check_res, ensure_ascii=False, indent=2), encoding="utf-8"
            )
        return parse_provenance_metrics(
            case=case,
            mode=mode,
            provenance=prov,
            check_result=check_res,
            duration_ms=duration_ms,
        )


def run_harnix_resume_case(
    *,
    case: str,
    mode: str,
    provider: str,
    model: str,
    base_url: str,
    api_key_env: str,
    allow_external: bool,
    eval_bin: Path,
    timeout_secs: int = 300,
    use_saved_credentials: bool = False,
    save_dir: Path | None = None,
    first_max_steps: int = 3,
    second_max_steps: int = 24,
) -> TrialMetrics:
    """分两进程运行 `harnixd --agent-run`：Turn 1 触发步数上限中断，Turn 2 传 --session-id 跨进程续跑。"""
    if mode not in VALID_MODES:
        raise ValueError(f"非法模式: {mode}")
    if mode == "real_model" and not _is_loopback_url(base_url) and not allow_external:
        raise ValueError("安全拒绝：未传 --allow-external 时，不允许向非本机端点发送对照题代码")
    if not eval_bin.is_file():
        raise FileNotFoundError(f"未找到评测驱动 {eval_bin}")

    env = os.environ.copy()
    if api_key_env and api_key_env not in env:
        raise ValueError(f"环境变量 {api_key_env} 未设置")

    egress = "cloud_direct" if (allow_external and not _is_loopback_url(base_url)) else "local_only"
    with tempfile.TemporaryDirectory(prefix=f"harnix-resume-{case}-") as tmp:
        project_dir = Path(tmp) / "project"
        runtime_dir = Path(tmp) / "rt"
        prompt1 = bench.prepare(case, project_dir)
        out1 = Path(tmp) / "turn1.provenance.json"
        out2 = Path(tmp) / "turn2.provenance.json"

        t0 = time.monotonic()
        cmd1 = build_harnix_agent_run_cmd(
            eval_bin=eval_bin,
            workspace_dir=project_dir,
            runtime_dir=runtime_dir,
            prompt=prompt1,
            provider=provider,
            model=model,
            base_url=base_url,
            egress=egress,
            out_json=out1,
            api_key_env=api_key_env,
            use_saved_credentials=use_saved_credentials,
            max_steps=first_max_steps,
        )
        proc1 = subprocess.run(cmd1, env=env, text=True, capture_output=True, timeout=timeout_secs, check=False)
        prov1: dict[str, Any] = json.loads(out1.read_text(encoding="utf-8")) if out1.is_file() else {"status": "failed", "error": (proc1.stderr or proc1.stdout)[-800:]}
        session_id = str(prov1.get("session_id") or "")
        if not session_id:
            duration_ms = int((time.monotonic() - t0) * 1000)
            return parse_provenance_metrics(
                case=case,
                mode=mode,
                provenance=prov1,
                check_result={"passed": False, "stage": "scope", "detail": "turn1 未返回 session_id"},
                duration_ms=duration_ms,
            )

        prompt2 = "上一轮任务中途中断。请核对当前工作区文件和已有计划，继续完成未完成的工作并运行 cargo test --offline 验证。"
        cmd2 = build_harnix_agent_run_cmd(
            eval_bin=eval_bin,
            workspace_dir=project_dir,
            runtime_dir=runtime_dir,
            prompt=prompt2,
            provider=provider,
            model=model,
            base_url=base_url,
            egress=egress,
            out_json=out2,
            api_key_env=api_key_env,
            use_saved_credentials=use_saved_credentials,
            session_id=session_id,
            max_steps=second_max_steps,
        )
        proc2 = subprocess.run(cmd2, env=env, text=True, capture_output=True, timeout=timeout_secs, check=False)
        duration_ms = int((time.monotonic() - t0) * 1000)
        prov2: dict[str, Any] = json.loads(out2.read_text(encoding="utf-8")) if out2.is_file() else {"status": "failed", "error": (proc2.stderr or proc2.stdout)[-800:]}

        check_res = bench.check(case, project_dir)
        if save_dir is not None:
            save_dir.mkdir(parents=True, exist_ok=True)
            (save_dir / f"{case}.turn1.provenance.json").write_text(json.dumps(prov1, ensure_ascii=False, indent=2), encoding="utf-8")
            (save_dir / f"{case}.turn2.provenance.json").write_text(json.dumps(prov2, ensure_ascii=False, indent=2), encoding="utf-8")
            (save_dir / f"{case}.check.json").write_text(json.dumps(check_res, ensure_ascii=False, indent=2), encoding="utf-8")

        combined_prov = {
            "model_binding": prov2.get("model_binding") or prov1.get("model_binding") or {},
            "status": prov2.get("status") or prov1.get("status") or "failed",
            "error": prov2.get("error") or prov1.get("error") or "",
            "total_input_tokens": int(prov1.get("total_input_tokens") or 0) + int(prov2.get("total_input_tokens") or 0),
            "total_output_tokens": int(prov1.get("total_output_tokens") or 0) + int(prov2.get("total_output_tokens") or 0),
            "messages": list(prov1.get("messages") or []) + list(prov2.get("messages") or []),
            "tool_records": list(prov1.get("tool_records") or []) + list(prov2.get("tool_records") or []),
        }
        return parse_provenance_metrics(
            case=case,
            mode=mode,
            provenance=combined_prov,
            check_result=check_res,
            duration_ms=duration_ms,
        )


def main() -> None:
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument(
        "--runner",
        choices=["check-env", "codex", "harnix", "harnix-replay", "harnix-resume", "report"],
        default="check-env",
        help="执行模式：检查可用环境 / 跑 Codex 对照 / 跑 Harnix 评测 / 本机回放冒烟 / 跨进程续跑压测 / 汇总已有 JSON",
    )
    cli.add_argument("--cases", nargs="+", choices=list(DEFAULT_CASES), default=list(DEFAULT_CASES))
    cli.add_argument("--mode", choices=list(VALID_MODES), default="real_model")
    cli.add_argument("--provider", default="custom")
    cli.add_argument("--model", default="")
    cli.add_argument("--base-url", default="http://127.0.0.1:11434/v1")
    cli.add_argument("--api-key-env", default="")
    cli.add_argument("--use-saved-credentials", action="store_true")
    cli.add_argument("--allow-external", action="store_true")
    cli.add_argument("--eval-bin", type=Path, default=Path("target/debug/harnixd"))
    cli.add_argument("--input-json", type=Path, help="report 子命令输入的 JSON 文件")
    cli.add_argument("--out-json", type=Path, help="保存结构化结果 JSON 的路径")
    cli.add_argument("--save-dir", type=Path, help="可选：保存每题 provenance.json 与 check.json 供复盘")
    cli.add_argument("--max-steps", type=int, default=None, help="可选：覆盖 harnix 单题 max_steps")
    cli.add_argument("--timeout-secs", type=int, default=300)
    args = cli.parse_args()

    if args.runner == "check-env":
        info = {
            "harnix_config_exists": (
                Path.home() / "Library/Application Support/harnix/config.toml"
            ).is_file()
            or (Path.home() / ".config/harnix/config.toml").is_file(),
            "harnix_credentials_exists": (
                Path.home() / "Library/Application Support/harnix/credentials.json"
            ).is_file()
            or (Path.home() / ".config/harnix/credentials.json").is_file(),
            "env_keys_present": [
                k
                for k in (
                    "DEEPSEEK_API_KEY",
                    "ANTHROPIC_API_KEY",
                    "OPENAI_API_KEY",
                    "DASHSCOPE_API_KEY",
                )
                if os.environ.get(k)
            ],
            "note": "仅报告配置是否存在，绝不输出密钥明文或外发代码。",
        }
        print(json.dumps(info, ensure_ascii=False, indent=2))
        return

    if args.runner == "report":
        if not args.input_json or not args.input_json.is_file():
            raise SystemExit("请通过 --input-json 指定存在的评测 JSON 文件")
        data = json.loads(args.input_json.read_text(encoding="utf-8"))
        print(render_markdown_report(data))
        return

    results: list[TrialMetrics] = []
    for case in args.cases:
        if args.runner == "codex":
            if not args.allow_external:
                raise SystemExit("安全拒绝：调用 codex 会外发独立对照题源码，请显式加 --allow-external")
            results.append(
                run_codex_case(case, model=args.model or None, timeout_secs=args.timeout_secs)
            )
        elif args.runner == "harnix-resume":
            results.append(
                run_harnix_resume_case(
                    case=case,
                    mode=args.mode,
                    provider=args.provider,
                    model=args.model,
                    base_url=args.base_url,
                    api_key_env=args.api_key_env,
                    allow_external=args.allow_external,
                    eval_bin=args.eval_bin,
                    timeout_secs=args.timeout_secs,
                    use_saved_credentials=args.use_saved_credentials,
                    save_dir=args.save_dir,
                )
            )
        elif args.runner == "harnix-replay":
            server, url = _start_replay_mock_server(case)
            try:
                results.append(
                    run_harnix_case(
                        case=case,
                        mode="script_replay",
                        provider="custom",
                        model="script-replay",
                        base_url=url,
                        api_key_env="",
                        allow_external=False,
                        eval_bin=args.eval_bin,
                        timeout_secs=args.timeout_secs,
                    )
                )
            finally:
                server.shutdown()
                server.server_close()
        else:
            results.append(
                run_harnix_case(
                    case=case,
                    mode=args.mode,
                    provider=args.provider,
                    model=args.model,
                    base_url=args.base_url,
                    api_key_env=args.api_key_env,
                    allow_external=args.allow_external,
                    eval_bin=args.eval_bin,
                    timeout_secs=args.timeout_secs,
                    use_saved_credentials=args.use_saved_credentials,
                    save_dir=args.save_dir,
                    max_steps=args.max_steps,
                )
            )

    summary = summarize_results(results)
    if args.out_json:
        args.out_json.write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
    print(render_markdown_report(summary))
    if not all(r.passed for r in results):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
