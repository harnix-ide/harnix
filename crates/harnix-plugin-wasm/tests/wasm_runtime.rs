//! L2 Wasmtime 29 组件运行时真实测试：纯工具/完整组件、冷启动 <100ms、死循环中断、超内存、阻塞宿主取消与熔断隔离。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use harnix_plugin_sdk::{FileSlice, HookEvent, HostEvent, Kv, ToolCall, UiActionPayload};
use harnix_plugin_wasm::host::BoxFuture;
use harnix_plugin_wasm::{
    HostBackend, PluginWorldKind, WasmEngine, WasmError, WasmLimits, WasmPluginInstance,
};

struct TestBackend {
    block_http: bool,
    http_dropped: Arc<AtomicBool>,
    http_calls: Arc<AtomicUsize>,
    kv: std::sync::Mutex<std::collections::BTreeMap<String, String>>,
    notes: std::sync::Mutex<Vec<(String, String)>>,
}

impl TestBackend {
    fn normal() -> Arc<Self> {
        Arc::new(Self {
            block_http: false,
            http_dropped: Arc::new(AtomicBool::new(false)),
            http_calls: Arc::new(AtomicUsize::new(0)),
            kv: Default::default(),
            notes: Default::default(),
        })
    }

    fn blocking_http() -> Arc<Self> {
        Arc::new(Self {
            block_http: true,
            http_dropped: Arc::new(AtomicBool::new(false)),
            http_calls: Arc::new(AtomicUsize::new(0)),
            kv: Default::default(),
            notes: Default::default(),
        })
    }
}

struct DropFlag(Arc<AtomicBool>);
impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl HostBackend for TestBackend {
    fn workspace_root_name(&self) -> BoxFuture<'_, String> {
        Box::pin(async { "demo-ws".into() })
    }
    fn read_files_batch(
        &self,
        _paths: Vec<String>,
        _max_bytes_each: u32,
    ) -> BoxFuture<'_, Result<Vec<FileSlice>, String>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn propose_edit(
        &self,
        _path: String,
        _new_content: String,
        _summary: String,
    ) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async { Ok("ok".into()) })
    }
    fn query_git_status(&self) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async { Ok("clean".into()) })
    }
    fn query_diagnostics_batch(
        &self,
        _paths: Vec<String>,
    ) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async { Ok("[]".into()) })
    }
    fn run_allowed_command(
        &self,
        _program: String,
        _args: Vec<String>,
        _cwd: Option<String>,
    ) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async { Ok("ran".into()) })
    }
    fn http_fetch(
        &self,
        _method: String,
        _url: String,
        _headers: Vec<(String, String)>,
        _body: Option<Vec<u8>>,
    ) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        let block = self.block_http;
        let dropped = Arc::clone(&self.http_dropped);
        let calls = Arc::clone(&self.http_calls);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let _guard = DropFlag(dropped);
            if block {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            Ok((200, b"ok".to_vec()))
        })
    }
    fn render_view(
        &self,
        _view_id: String,
        _tree_json: String,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn open_modal(
        &self,
        _modal_id: String,
        _tree_json: String,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn update_statusbar(
        &self,
        _item_id: String,
        _text: String,
        _tooltip: Option<String>,
        _tone: String,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn notify(&self, level: String, message: String) -> BoxFuture<'_, ()> {
        self.notes.lock().unwrap().push((level, message));
        Box::pin(async {})
    }
    fn get_config_json(&self) -> BoxFuture<'_, String> {
        Box::pin(async { "{}".into() })
    }
    fn kv_get(&self, key: String) -> BoxFuture<'_, Option<String>> {
        let val = self.kv.lock().unwrap().get(&key).cloned();
        Box::pin(async move { val })
    }
    fn kv_set(&self, key: String, value: String) -> BoxFuture<'_, Result<(), String>> {
        self.kv.lock().unwrap().insert(key, value);
        Box::pin(async { Ok(()) })
    }
}

/// 构造最小 `tool-plugin` 组件（导出 `activate`、`deactivate`、`harnix:plugin/tools@1.0.0`）。
fn tool_plugin_wat() -> String {
    r#"(component
        (core module $m
            (memory (export "mem") 1)
            (global $bump (mut i32) (i32.const 1024))
            ;; static strings
            (data (i32.const 16) "hello from wasm")
            (data (i32.const 64) "{\"ok\":true}")
            (data (i32.const 128) "oom")

            (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $bump))
                (global.set $bump (i32.add (local.get $ptr) (i32.and (i32.add (local.get 3) (i32.const 7)) (i32.const -8))))
                (local.get $ptr)
            )

            ;; activate() -> result<_, string> : retptr at 256 with discriminant 0 (Ok)
            (func (export "activate") (result i32)
                (i32.store (i32.const 256) (i32.const 0))
                (i32.const 256)
            )

            (func (export "deactivate"))

            ;; invoke-tool(name_p, name_l, args_p, args_l, id_p, id_l) -> retptr
            (func (export "invoke-tool") (param i32 i32 i32 i32 i32 i32) (result i32)
                (i32.store (i32.const 320) (i32.const 0))   ;; result::ok
                (i32.store (i32.const 324) (i32.const 16))  ;; content ptr
                (i32.store (i32.const 328) (i32.const 15))  ;; content len
                (i32.store8 (i32.const 332) (i32.const 0))  ;; is-error = false
                (i32.store8 (i32.const 336) (i32.const 1))  ;; ui-card-json = some
                (i32.store (i32.const 340) (i32.const 64))  ;; ui-card ptr
                (i32.store (i32.const 344) (i32.const 11))  ;; ui-card len
                (i32.const 320)
            )
        )
        (core instance $i (instantiate $m))
        (alias core export $i "mem" (core memory $mem))
        (alias core export $i "cabi_realloc" (core func $realloc))

        (type $res_unit_str (result (error string)))
        (func (export "activate") (result $res_unit_str)
            (canon lift (core func $i "activate") (memory $mem) (realloc $realloc))
        )
        (func (export "deactivate")
            (canon lift (core func $i "deactivate"))
        )

        (type $tool_call' (record (field "name" string) (field "arguments-json" string) (field "call-id" string)))
        (export $tool_call "tool-call" (type $tool_call'))
        (type $tool_output' (record (field "content" string) (field "is-error" bool) (field "ui-card-json" (option string))))
        (export $tool_output "tool-output" (type $tool_output'))
        (type $invoke_res (result $tool_output (error string)))

        (func $invoke_lift (param "req" $tool_call) (result $invoke_res)
            (canon lift (core func $i "invoke-tool") (memory $mem) (realloc $realloc))
        )
        (instance $tools_inst (export "invoke-tool" (func $invoke_lift)))
        (export "harnix:plugin/tools@1.0.0" (instance $tools_inst))
    )"#.into()
}

/// 构造完整 `full-plugin` 组件（覆盖 tools/commands/context/hooks/events/views）。
fn full_plugin_wat() -> String {
    r#"(component
        (core module $m
            (memory (export "mem") 1)
            (global $bump (mut i32) (i32.const 2048))
            (data (i32.const 16) "tool-ok")
            (data (i32.const 48) "cmd-ok")
            (data (i32.const 80) "ctx-ok")
            (data (i32.const 112) "allow")
            (data (i32.const 144) "safe")

            (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $bump))
                (global.set $bump (i32.add (local.get $ptr) (i32.and (i32.add (local.get 3) (i32.const 7)) (i32.const -8))))
                (local.get $ptr)
            )
            (func (export "activate") (result i32)
                (i32.store (i32.const 256) (i32.const 0))
                (i32.const 256)
            )
            (func (export "deactivate"))
            (func (export "invoke-tool") (param i32 i32 i32 i32 i32 i32) (result i32)
                (i32.store (i32.const 320) (i32.const 0))
                (i32.store (i32.const 324) (i32.const 16))
                (i32.store (i32.const 328) (i32.const 7))
                (i32.store8 (i32.const 332) (i32.const 0))
                (i32.store8 (i32.const 336) (i32.const 0))
                (i32.const 320)
            )
            (func (export "run-command") (param i32 i32 i32 i32) (result i32)
                (i32.store (i32.const 384) (i32.const 0))
                (i32.store (i32.const 388) (i32.const 48))
                (i32.store (i32.const 392) (i32.const 6))
                (i32.const 384)
            )
            (func (export "resolve-context") (param i32 i32) (result i32)
                (i32.store (i32.const 416) (i32.const 0))
                (i32.store (i32.const 420) (i32.const 80))
                (i32.store (i32.const 424) (i32.const 6))
                (i32.const 416)
            )
            (func (export "on-hook") (param i32 i32 i32 i32) (result i32)
                (i32.store (i32.const 448) (i32.const 0))   ;; result::ok
                (i32.store (i32.const 452) (i32.const 112)) ;; decision = "allow"
                (i32.store (i32.const 456) (i32.const 5))
                (i32.store8 (i32.const 460) (i32.const 1))  ;; reason = some
                (i32.store (i32.const 464) (i32.const 144)) ;; "safe"
                (i32.store (i32.const 468) (i32.const 4))
                (i32.store8 (i32.const 472) (i32.const 0))  ;; updated-input = none
                (i32.store8 (i32.const 484) (i32.const 0))  ;; additional-context = none
                (i32.const 448)
            )
            (func (export "on-events-batch") (param i32 i32))
            (func (export "on-ui-action") (param i32 i32 i64 i32 i32 i32 i32 i32 i32 i32 i32) (result i32)
                (i32.store (i32.const 512) (i32.const 0))
                (i32.const 512)
            )
        )
        (core instance $i (instantiate $m))
        (alias core export $i "mem" (core memory $mem))
        (alias core export $i "cabi_realloc" (core func $realloc))

        (type $res_unit_str (result (error string)))
        (type $res_str (result string (error string)))
        (func (export "activate") (result $res_unit_str)
            (canon lift (core func $i "activate") (memory $mem) (realloc $realloc))
        )
        (func (export "deactivate") (canon lift (core func $i "deactivate")))

        (type $tool_call' (record (field "name" string) (field "arguments-json" string) (field "call-id" string)))
        (export $tool_call "tool-call" (type $tool_call'))
        (type $tool_output' (record (field "content" string) (field "is-error" bool) (field "ui-card-json" (option string))))
        (export $tool_output "tool-output" (type $tool_output'))
        (func $invoke_lift (param "req" $tool_call) (result (result $tool_output (error string)))
            (canon lift (core func $i "invoke-tool") (memory $mem) (realloc $realloc))
        )
        (instance $tools_inst (export "invoke-tool" (func $invoke_lift)))
        (export "harnix:plugin/tools@1.0.0" (instance $tools_inst))

        (func $cmd_lift (param "cmd-id" string) (param "args-json" string) (result $res_str)
            (canon lift (core func $i "run-command") (memory $mem) (realloc $realloc))
        )
        (instance $cmd_inst (export "run-command" (func $cmd_lift)))
        (export "harnix:plugin/commands@1.0.0" (instance $cmd_inst))

        (func $ctx_lift (param "query" string) (result $res_str)
            (canon lift (core func $i "resolve-context") (memory $mem) (realloc $realloc))
        )
        (instance $ctx_inst (export "resolve-context" (func $ctx_lift)))
        (export "harnix:plugin/context@1.0.0" (instance $ctx_inst))

        (type $hook_ev' (record (field "kind" string) (field "payload-json" string)))
        (export $hook_ev "hook-event" (type $hook_ev'))
        (type $hook_dec' (record (field "decision" string) (field "reason" (option string)) (field "updated-input-json" (option string)) (field "additional-context" (option string))))
        (export $hook_dec "hook-decision" (type $hook_dec'))
        (func $hook_lift (param "ev" $hook_ev) (result (result $hook_dec (error string)))
            (canon lift (core func $i "on-hook") (memory $mem) (realloc $realloc))
        )
        (instance $hook_inst (export "on-hook" (func $hook_lift)))
        (export "harnix:plugin/hooks@1.0.0" (instance $hook_inst))

        (type $host_ev' (record (field "kind" string) (field "timestamp-ms" u64) (field "payload-json" string)))
        (export $host_ev "host-event" (type $host_ev'))
        (func $ev_lift (param "batch" (list $host_ev))
            (canon lift (core func $i "on-events-batch") (memory $mem) (realloc $realloc))
        )
        (instance $ev_inst (export "on-events-batch" (func $ev_lift)))
        (export "harnix:plugin/events@1.0.0" (instance $ev_inst))

        (type $kv' (record (field "key" string) (field "value" string)))
        (export $kv "kv" (type $kv'))
        (type $ui_act' (record (field "view-id" string) (field "revision" u64) (field "request-id" string) (field "action-id" string) (field "form-values" (list $kv)) (field "selected-ids" (list string))))
        (export $ui_act "ui-action" (type $ui_act'))
        (func $ui_lift (param "act" $ui_act) (result $res_unit_str)
            (canon lift (core func $i "on-ui-action") (memory $mem) (realloc $realloc))
        )
        (instance $ui_inst (export "on-ui-action" (func $ui_lift)))
        (export "harnix:plugin/views@1.0.0" (instance $ui_inst))
    )"#.into()
}

/// 死循环组件（验证 10ms Epoch 定时中断）。
fn infinite_loop_wat() -> String {
    r#"(component
        (core module $m
            (memory (export "mem") 1)
            (global $bump (mut i32) (i32.const 1024))
            (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $bump))
                (global.set $bump (i32.add (local.get $ptr) (i32.and (i32.add (local.get 3) (i32.const 7)) (i32.const -8))))
                (local.get $ptr)
            )
            (func (export "activate") (result i32)
                (i32.store (i32.const 256) (i32.const 0))
                (i32.const 256)
            )
            (func (export "deactivate"))
            (func (export "invoke-tool") (param i32 i32 i32 i32 i32 i32) (result i32)
                (loop $l
                    (br $l)
                )
                (unreachable)
            )
        )
        (core instance $i (instantiate $m))
        (alias core export $i "mem" (core memory $mem))
        (alias core export $i "cabi_realloc" (core func $realloc))
        (func (export "activate") (result (result (error string)))
            (canon lift (core func $i "activate") (memory $mem) (realloc $realloc))
        )
        (func (export "deactivate") (canon lift (core func $i "deactivate")))
        (type $tool_call' (record (field "name" string) (field "arguments-json" string) (field "call-id" string)))
        (export $tool_call "tool-call" (type $tool_call'))
        (type $tool_output' (record (field "content" string) (field "is-error" bool) (field "ui-card-json" (option string))))
        (export $tool_output "tool-output" (type $tool_output'))
        (func $invoke_lift (param "req" $tool_call) (result (result $tool_output (error string)))
            (canon lift (core func $i "invoke-tool") (memory $mem) (realloc $realloc))
        )
        (instance $tools_inst (export "invoke-tool" (func $invoke_lift)))
        (export "harnix:plugin/tools@1.0.0" (instance $tools_inst))
    )"#.into()
}

/// 尝试超额增长线性内存的组件。
fn oom_plugin_wat() -> String {
    r#"(component
        (core module $m
            (memory (export "mem") 1)
            (global $bump (mut i32) (i32.const 1024))
            (data (i32.const 16) "memory-denied")
            (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $bump))
                (global.set $bump (i32.add (local.get $ptr) (i32.and (i32.add (local.get 3) (i32.const 7)) (i32.const -8))))
                (local.get $ptr)
            )
            (func (export "activate") (result i32)
                (i32.store (i32.const 256) (i32.const 0))
                (i32.const 256)
            )
            (func (export "deactivate"))
            (func (export "invoke-tool") (param i32 i32 i32 i32 i32 i32) (result i32)
                ;; try to grow by 64 pages (4 MiB) when limit is 1 MiB
                (if (i32.eq (memory.grow (i32.const 64)) (i32.const -1))
                    (then
                        (i32.store (i32.const 320) (i32.const 1))  ;; result::err
                        (i32.store (i32.const 324) (i32.const 16))
                        (i32.store (i32.const 328) (i32.const 13))
                        (return (i32.const 320))
                    )
                )
                (unreachable)
            )
        )
        (core instance $i (instantiate $m))
        (alias core export $i "mem" (core memory $mem))
        (alias core export $i "cabi_realloc" (core func $realloc))
        (func (export "activate") (result (result (error string)))
            (canon lift (core func $i "activate") (memory $mem) (realloc $realloc))
        )
        (func (export "deactivate") (canon lift (core func $i "deactivate")))
        (type $tool_call' (record (field "name" string) (field "arguments-json" string) (field "call-id" string)))
        (export $tool_call "tool-call" (type $tool_call'))
        (type $tool_output' (record (field "content" string) (field "is-error" bool) (field "ui-card-json" (option string))))
        (export $tool_output "tool-output" (type $tool_output'))
        (func $invoke_lift (param "req" $tool_call) (result (result $tool_output (error string)))
            (canon lift (core func $i "invoke-tool") (memory $mem) (realloc $realloc))
        )
        (instance $tools_inst (export "invoke-tool" (func $invoke_lift)))
        (export "harnix:plugin/tools@1.0.0" (instance $tools_inst))
    )"#.into()
}

/// 调用阻塞异步宿主函数 `host-exec#http-fetch` 的组件。
fn blocking_host_call_wat() -> String {
    r#"(component
        (type $hdr (tuple string string))
        (type $http_ok (tuple u16 (list u8)))
        (type $http_res (result $http_ok (error string)))
        (type $host_exec_ty (instance
            (export "http-fetch" (func
                (param "method" string)
                (param "url" string)
                (param "headers" (list $hdr))
                (param "body" (option (list u8)))
                (result $http_res)
            ))
        ))
        (import "harnix:plugin/host-exec@1.0.0" (instance $host_exec (type $host_exec_ty)))
        (alias export $host_exec "http-fetch" (func $http_fetch))

        (core module $mem_mod
            (memory (export "mem") 1)
            (global $bump (mut i32) (i32.const 1024))
            (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $bump))
                (global.set $bump (i32.add (local.get $ptr) (i32.and (i32.add (local.get 3) (i32.const 7)) (i32.const -8))))
                (local.get $ptr)
            )
        )
        (core instance $mem_inst (instantiate $mem_mod))
        (alias core export $mem_inst "mem" (core memory $mem))
        (alias core export $mem_inst "cabi_realloc" (core func $realloc))
        (core func $lower_http (canon lower (func $http_fetch) (memory $mem) (realloc $realloc)))

        (core module $m
            (import "env" "http" (func $http (param i32 i32 i32 i32 i32 i32 i32 i32 i32 i32)))
            (import "env" "mem" (memory 1))
            (data (i32.const 16) "GET")
            (data (i32.const 32) "http://127.0.0.1:9/slow")
            (data (i32.const 80) "done")

            (func (export "activate") (result i32)
                (i32.store (i32.const 256) (i32.const 0))
                (i32.const 256)
            )
            (func (export "deactivate"))
            (func (export "invoke-tool") (param i32 i32 i32 i32 i32 i32) (result i32)
                (call $http
                    (i32.const 16) (i32.const 3)
                    (i32.const 32) (i32.const 23)
                    (i32.const 0) (i32.const 0)
                    (i32.const 0) (i32.const 0) (i32.const 0)
                    (i32.const 400)
                )
                (i32.store (i32.const 320) (i32.const 0))
                (i32.store (i32.const 324) (i32.const 80))
                (i32.store (i32.const 328) (i32.const 4))
                (i32.store8 (i32.const 332) (i32.const 0))
                (i32.store8 (i32.const 336) (i32.const 0))
                (i32.const 320)
            )
        )
        (core instance $i (instantiate $m (with "env" (instance (export "http" (func $lower_http)) (export "mem" (memory $mem))))))

        (func (export "activate") (result (result (error string)))
            (canon lift (core func $i "activate") (memory $mem) (realloc $realloc))
        )
        (func (export "deactivate") (canon lift (core func $i "deactivate")))
        (type $tool_call' (record (field "name" string) (field "arguments-json" string) (field "call-id" string)))
        (export $tool_call "tool-call" (type $tool_call'))
        (type $tool_output' (record (field "content" string) (field "is-error" bool) (field "ui-card-json" (option string))))
        (export $tool_output "tool-output" (type $tool_output'))
        (func $invoke_lift (param "req" $tool_call) (result (result $tool_output (error string)))
            (canon lift (core func $i "invoke-tool") (memory $mem) (realloc $realloc))
        )
        (instance $tools_inst (export "invoke-tool" (func $invoke_lift)))
        (export "harnix:plugin/tools@1.0.0" (instance $tools_inst))
    )"#.into()
}

#[tokio::test]
async fn tool_plugin_loads_runs_and_meets_cold_start_budget() {
    let engine = WasmEngine::new().unwrap();
    let wasm = wat::parse_str(tool_plugin_wat()).unwrap();
    let backend = TestBackend::normal();

    let t0 = Instant::now();
    let inst =
        WasmPluginInstance::load_and_activate(&engine, &wasm, WasmLimits::default(), backend)
            .await
            .unwrap();
    let cold_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("WASM tool-plugin cold start: {cold_ms:.2}ms");
    assert_eq!(inst.world_kind(), PluginWorldKind::ToolPlugin);
    assert!(cold_ms < 100.0, "cold start {cold_ms:.2}ms exceeded 100ms");

    let out = inst
        .invoke_tool(&ToolCall {
            name: "hello".into(),
            arguments_json: "{}".into(),
            call_id: "c1".into(),
        })
        .await
        .unwrap();
    assert_eq!(out.content, "hello from wasm");
    assert!(!out.is_error);
    assert_eq!(out.ui_card_json.as_deref(), Some("{\"ok\":true}"));
    inst.deactivate().await.unwrap();
}

#[tokio::test]
async fn full_plugin_exercises_all_six_exported_interfaces() {
    let engine = WasmEngine::new().unwrap();
    let wasm = wat::parse_str(full_plugin_wat()).unwrap();
    let backend = TestBackend::normal();
    let inst =
        WasmPluginInstance::load_and_activate(&engine, &wasm, WasmLimits::default(), backend)
            .await
            .unwrap();
    assert_eq!(inst.world_kind(), PluginWorldKind::FullPlugin);

    assert_eq!(
        inst.invoke_tool(&ToolCall {
            name: "t".into(),
            arguments_json: "{}".into(),
            call_id: "c1".into(),
        })
        .await
        .unwrap()
        .content,
        "tool-ok"
    );
    assert_eq!(inst.run_command("cmd", "{}").await.unwrap(), "cmd-ok");
    assert_eq!(inst.resolve_context("q").await.unwrap(), "ctx-ok");
    let dec = inst
        .on_hook(&HookEvent {
            kind: "PreToolUse".into(),
            payload_json: "{}".into(),
        })
        .await
        .unwrap();
    assert_eq!(dec.decision, "allow");
    assert_eq!(dec.reason.as_deref(), Some("safe"));

    inst.on_events_batch(&[HostEvent {
        kind: "file_saved".into(),
        timestamp_ms: 1,
        payload_json: "{}".into(),
    }])
    .await
    .unwrap();
    inst.on_ui_action(&UiActionPayload {
        view_id: "main".into(),
        revision: 1,
        request_id: "r1".into(),
        action_id: "click".into(),
        form_values: vec![Kv {
            key: "k".into(),
            value: "v".into(),
        }],
        selected_ids: vec!["s1".into()],
    })
    .await
    .unwrap();
    inst.deactivate().await.unwrap();
}

#[tokio::test]
async fn epoch_interrupts_infinite_loop_and_memory_limit_blocks_oom() {
    let engine = WasmEngine::new().unwrap();

    // 1. 死循环被 Epoch 准确中断
    let loop_wasm = wat::parse_str(infinite_loop_wat()).unwrap();
    let loop_inst = WasmPluginInstance::load_and_activate(
        &engine,
        &loop_wasm,
        WasmLimits::default().clamp_from_manifest(None, Some(80)),
        TestBackend::normal(),
    )
    .await
    .unwrap();
    let t0 = Instant::now();
    let err = loop_inst
        .invoke_tool(&ToolCall {
            name: "spin".into(),
            arguments_json: "{}".into(),
            call_id: "c1".into(),
        })
        .await
        .unwrap_err();
    let elapsed = t0.elapsed();
    assert!(
        matches!(err, WasmError::Timeout(_)),
        "expected Timeout, got {err:?}"
    );
    assert!(elapsed < Duration::from_millis(500), "took {elapsed:?}");

    // 2. 超内存增长被拒绝
    let oom_wasm = wat::parse_str(oom_plugin_wat()).unwrap();
    let oom_inst = WasmPluginInstance::load_and_activate(
        &engine,
        &oom_wasm,
        WasmLimits::default().clamp_from_manifest(Some(1), Some(500)),
        TestBackend::normal(),
    )
    .await
    .unwrap();
    let oom_err = oom_inst
        .invoke_tool(&ToolCall {
            name: "grow".into(),
            arguments_json: "{}".into(),
            call_id: "c2".into(),
        })
        .await
        .unwrap_err();
    assert!(
        matches!(oom_err, WasmError::HostRejected(ref m) if m.contains("memory-denied")),
        "expected memory-denied, got {oom_err:?}"
    );
}

#[tokio::test]
async fn blocking_host_call_cancels_trips_breaker_and_isolates_healthy_plugin() {
    use harnix_plugin_wasm::FaultCircuitBreaker;
    let engine = WasmEngine::new().unwrap();
    let bad_wasm = wat::parse_str(blocking_host_call_wat()).unwrap();
    let bad_backend = TestBackend::blocking_http();
    let shared_breaker = Arc::new(std::sync::Mutex::new(FaultCircuitBreaker::default()));

    let good_wasm = wat::parse_str(tool_plugin_wat()).unwrap();
    let good_inst = WasmPluginInstance::load_and_activate(
        &engine,
        &good_wasm,
        WasmLimits::default(),
        TestBackend::normal(),
    )
    .await
    .unwrap();

    // 连续 3 次阻塞宿主超时（Wasmtime 丢弃 Future 后实例不可重入，按宿主策略重建实例并共享熔断器）
    for i in 0..3 {
        let bad_inst = WasmPluginInstance::load_and_activate_with_breaker(
            &engine,
            &bad_wasm,
            WasmLimits::default().clamp_from_manifest(None, Some(80)),
            Arc::clone(&bad_backend) as Arc<dyn HostBackend>,
            Arc::clone(&shared_breaker),
        )
        .await
        .unwrap();
        bad_backend.http_dropped.store(false, Ordering::SeqCst);
        let t0 = Instant::now();
        let err = bad_inst
            .invoke_tool(&ToolCall {
                name: "slow".into(),
                arguments_json: "{}".into(),
                call_id: format!("c{i}"),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, WasmError::Timeout(_)), "iter {i}: {err:?}");
        assert!(t0.elapsed() < Duration::from_millis(400));
        assert!(bad_backend.http_dropped.load(Ordering::SeqCst));
        // 被超时取消的实例自身已标记为不可重入，避免触发 "cannot enter component instance"
        assert!(bad_inst.is_faulted());
    }
    assert!(shared_breaker.lock().unwrap().is_faulted());

    // 第 4 次即使重建实例，共享熔断器仍直接拒绝执行
    let fourth_inst = WasmPluginInstance::load_and_activate_with_breaker(
        &engine,
        &bad_wasm,
        WasmLimits::default().clamp_from_manifest(None, Some(80)),
        Arc::clone(&bad_backend) as Arc<dyn HostBackend>,
        Arc::clone(&shared_breaker),
    )
    .await
    .unwrap();
    let fourth = fourth_inst
        .invoke_tool(&ToolCall {
            name: "slow".into(),
            arguments_json: "{}".into(),
            call_id: "c4".into(),
        })
        .await
        .unwrap_err();
    assert!(matches!(fourth, WasmError::Faulted(_)));

    // 同引擎上的健康插件完全不受影响
    let ok = good_inst
        .invoke_tool(&ToolCall {
            name: "hello".into(),
            arguments_json: "{}".into(),
            call_id: "g1".into(),
        })
        .await
        .unwrap();
    assert_eq!(ok.content, "hello from wasm");
}

#[tokio::test]
async fn incomplete_world_is_rejected_before_activation() {
    let engine = WasmEngine::new().unwrap();
    for wat in [
        tool_plugin_wat().replace(
            "(func (export \"deactivate\")\n",
            "(func (export \"missing\")\n",
        ),
        full_plugin_wat().replace("harnix:plugin/views@1.0.0", "harnix:plugin/unknown@1.0.0"),
    ] {
        let bytes = wat::parse_str(wat).unwrap();
        let result = WasmPluginInstance::load_and_activate(
            &engine,
            &bytes,
            WasmLimits::default(),
            TestBackend::normal(),
        )
        .await;
        assert!(matches!(result, Err(WasmError::MissingExport(_))));
    }
}

#[tokio::test]
async fn deactivation_is_terminal_and_reports_traps() {
    let engine = WasmEngine::new().unwrap();
    let wat = tool_plugin_wat().replace(
        "(func (export \"deactivate\"))",
        "(func (export \"deactivate\") unreachable)",
    );
    let bytes = wat::parse_str(wat).unwrap();
    let instance = WasmPluginInstance::load_and_activate(
        &engine,
        &bytes,
        WasmLimits::default(),
        TestBackend::normal(),
    )
    .await
    .unwrap();
    assert!(instance.deactivate().await.is_err());
    assert!(instance.is_faulted());
}
