"""校验 eval_harnix.py 的指标解析、失败归类、模式隔离汇总与安全门禁。"""

import unittest
from pathlib import Path

import eval_harnix


class EvalHarnixTests(unittest.TestCase):
    def test_parse_and_classify_failures(self):
        prov = {
            "model_binding": {"provider": "ollama", "model": "qwen2.5-coder:7b"},
            "status": "completed",
            "total_input_tokens": 1200,
            "total_output_tokens": 300,
            "total_cache_read_tokens": 900,
            "total_cache_write_tokens": 120,
            "messages": [
                {"role": "system"},
                {"role": "user"},
                {"role": "assistant"},
                {"role": "tool"},
                {"role": "assistant"},
            ],
            "tool_records": [
                {"tool_name": "fs_read", "is_error": False},
                {"tool_name": "fs_edit", "is_error": True},
                {"tool_name": "proc_exec", "is_error": False},
            ],
        }
        m_pass = eval_harnix.parse_provenance_metrics(
            case="utf16",
            mode="real_model",
            provenance=prov,
            check_result={"passed": True, "stage": "done"},
            duration_ms=4200,
        )
        self.assertTrue(m_pass.passed)
        self.assertTrue(m_pass.first_try_passed)
        self.assertEqual(m_pass.model_steps, 2)
        self.assertEqual(m_pass.tool_calls_total, 3)
        self.assertEqual(m_pass.tool_errors, 1)
        self.assertEqual(m_pass.tool_errors_by_name, {"fs_edit": 1})
        self.assertEqual(m_pass.tool_calls_by_name["fs_edit"], 1)
        self.assertEqual(m_pass.cache_read_tokens, 900)
        self.assertEqual(m_pass.cache_write_tokens, 120)
        self.assertEqual(m_pass.failure_reason, "")

        m_fail = eval_harnix.parse_provenance_metrics(
            case="crlf",
            mode="mock_http",
            provenance={
                "model_binding": {"provider": "mock", "model": "replay"},
                "status": "max_steps_reached",
                "tool_records": [],
                "messages": [],
            },
            check_result={"passed": False, "stage": "test"},
            duration_ms=150,
            human_interventions=1,
        )
        self.assertFalse(m_fail.passed)
        self.assertFalse(m_fail.first_try_passed)
        self.assertEqual(m_fail.failure_reason, "max_steps_reached")

        summary = eval_harnix.summarize_results([m_pass, m_fail])
        self.assertEqual(summary["by_mode"]["real_model"]["passed"], 1)
        self.assertEqual(summary["by_mode"]["mock_http"]["passed"], 0)
        md = eval_harnix.render_markdown_report(summary)
        self.assertIn("`real_model`", md)
        self.assertIn("`mock_http`", md)
        self.assertIn("max_steps_reached", md)
        self.assertIn("75.0%", md)

    def test_refuses_external_real_model_without_flag(self):
        with self.assertRaises(ValueError):
            eval_harnix.run_harnix_case(
                case="type",
                mode="real_model",
                provider="deepseek",
                model="deepseek-chat",
                base_url="https://api.deepseek.com",
                api_key_env="DEEPSEEK_API_KEY",
                allow_external=False,
                eval_bin=Path("/nonexistent/harnix-agent-eval"),
            )

    def test_classifies_auth_egress_timeout_and_scope(self):
        self.assertEqual(
            eval_harnix.classify_failure(
                passed=False, check_stage="compile", status="failed", error="HTTP 401 unauthorized", tool_errors=0
            ),
            "auth_error",
        )
        self.assertEqual(
            eval_harnix.classify_failure(
                passed=False, check_stage="compile", status="failed", error="DATA_EGRESS_BLOCKED", tool_errors=0
            ),
            "egress_blocked",
        )
        self.assertEqual(
            eval_harnix.classify_failure(
                passed=False, check_stage="scope", status="completed", error="", tool_errors=0
            ),
            "scope_violation",
        )

    def test_build_harnixd_agent_run_command(self):
        cmd = eval_harnix.build_harnix_agent_run_cmd(
            eval_bin=Path("target/debug/harnixd"),
            workspace_dir=Path("/tmp/ws"),
            runtime_dir=Path("/tmp/rt"),
            prompt="fix it",
            provider="deepseek",
            model="deepseek-chat",
            base_url="http://127.0.0.1:9000/v1",
            egress="local_only",
            out_json=Path("/tmp/out.json"),
        )
        self.assertIn("--agent-run", cmd)
        self.assertIn("--runtime-dir", cmd)
        self.assertIn("--workspace", cmd)
        self.assertEqual(cmd[cmd.index("--egress") + 1], "local_only")
        self.assertNotIn("--use-saved-credentials", cmd)

        cmd_saved = eval_harnix.build_harnix_agent_run_cmd(
            eval_bin=Path("target/debug/harnixd"),
            workspace_dir=Path("/tmp/ws"),
            runtime_dir=Path("/tmp/rt"),
            prompt="fix it",
            provider="deepseek",
            model="deepseek-chat",
            base_url="https://api.deepseek.com",
            egress="cloud_direct",
            out_json=Path("/tmp/out.json"),
            use_saved_credentials=True,
        )
        self.assertIn("--use-saved-credentials", cmd_saved)

        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            fake_bin = Path(tmp) / "fake_harnixd"
            fake_bin.write_text(
                "#!/usr/bin/env python3\n"
                "import json, sys\n"
                "out = sys.argv[sys.argv.index('--out') + 1]\n"
                "open(out, 'w').write(json.dumps({'status': 'completed', 'messages': [], 'tool_records': [{'tool_name': 'proc_exec', 'is_error': True}]}))\n",
                encoding="utf-8",
            )
            fake_bin.chmod(0o755)
            save_dir = Path(tmp) / "saved"
            m = eval_harnix.run_harnix_case(
                case="type",
                mode="mock_http",
                provider="custom",
                model="fake",
                base_url="http://127.0.0.1:9999/v1",
                api_key_env="",
                allow_external=False,
                eval_bin=fake_bin,
                save_dir=save_dir,
            )
            self.assertEqual(m.tool_errors_by_name, {"proc_exec": 1})
            self.assertTrue((save_dir / "type.provenance.json").is_file())
            self.assertTrue((save_dir / "type.check.json").is_file())

            cmd_resume = eval_harnix.build_harnix_agent_run_cmd(
                eval_bin=fake_bin,
                workspace_dir=Path("/tmp/ws"),
                runtime_dir=Path("/tmp/rt"),
                prompt="resume",
                provider="deepseek",
                model="deepseek-reasoner",
                base_url="http://127.0.0.1:9999/v1",
                egress="local_only",
                out_json=Path("/tmp/out.json"),
                session_id="sess-abc",
                max_steps=3,
            )
            self.assertEqual(cmd_resume[cmd_resume.index("--session-id") + 1], "sess-abc")
            self.assertEqual(cmd_resume[cmd_resume.index("--max-steps") + 1], "3")

            fake_resume = Path(tmp) / "fake_resume"
            fake_resume.write_text(
                "#!/usr/bin/env python3\n"
                "import json, sys\n"
                "out = sys.argv[sys.argv.index('--out') + 1]\n"
                "sid = sys.argv[sys.argv.index('--session-id') + 1] if '--session-id' in sys.argv else 'sess-1'\n"
                "open(out, 'w').write(json.dumps({'session_id': sid, 'status': 'completed', 'total_input_tokens': 10, 'total_output_tokens': 5, 'messages': [{'role': 'assistant'}], 'tool_records': []}))\n",
                encoding="utf-8",
            )
            fake_resume.chmod(0o755)
            resume_dir = Path(tmp) / "resume_saved"
            mr = eval_harnix.run_harnix_resume_case(
                case="type",
                mode="mock_http",
                provider="custom",
                model="fake",
                base_url="http://127.0.0.1:9999/v1",
                api_key_env="",
                allow_external=False,
                eval_bin=fake_resume,
                save_dir=resume_dir,
            )
            self.assertEqual(mr.input_tokens, 20)
            self.assertEqual(mr.model_steps, 2)
            self.assertTrue((resume_dir / "type.turn1.provenance.json").is_file())
            self.assertTrue((resume_dir / "type.turn2.provenance.json").is_file())

        with self.assertRaises(ValueError):
            eval_harnix.run_harnix_case(
                case="type",
                mode="real_model",
                provider="deepseek",
                model="deepseek-chat",
                base_url="https://api.deepseek.com",
                api_key_env="",
                allow_external=False,
                eval_bin=Path("/nonexistent/harnix-agent-eval"),
                use_saved_credentials=True,
            )


if __name__ == "__main__":
    unittest.main()
