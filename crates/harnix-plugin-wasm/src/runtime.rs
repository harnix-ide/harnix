//! Wasmtime 29 Component 引擎与隔离实例管理（零 `unsafe`）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use harnix_plugin_sdk::{
    HookDecision, HookEvent, HostEvent, ToolCall, ToolOutput, UiActionPayload,
};
use tokio::sync::Semaphore;
use wasmtime::component::{Component, Func, Instance, Linker, Val};
use wasmtime::{Config, Engine, OptLevel, Store, StoreLimits, StoreLimitsBuilder};

use crate::breaker::FaultCircuitBreaker;
use crate::host::{EPOCH_TICK_MS, HostBackend, WasmError, WasmLimits};
use crate::val;

const IFACE_HOST_WORKSPACE: &str = "harnix:plugin/host-workspace@1.0.0";
const IFACE_HOST_EXEC: &str = "harnix:plugin/host-exec@1.0.0";
const IFACE_HOST_UI: &str = "harnix:plugin/host-ui@1.0.0";
const IFACE_HOST_STORAGE: &str = "harnix:plugin/host-storage@1.0.0";

const IFACE_TOOLS: &str = "harnix:plugin/tools@1.0.0";
const IFACE_COMMANDS: &str = "harnix:plugin/commands@1.0.0";
const IFACE_CONTEXT: &str = "harnix:plugin/context@1.0.0";
const IFACE_HOOKS: &str = "harnix:plugin/hooks@1.0.0";
const IFACE_EVENTS: &str = "harnix:plugin/events@1.0.0";
const IFACE_VIEWS: &str = "harnix:plugin/views@1.0.0";

/// 已识别的组件导出 world 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginWorldKind {
    ToolPlugin,
    FullPlugin,
}

struct StoreData {
    limiter: StoreLimits,
    backend: Arc<dyn HostBackend>,
    limits: WasmLimits,
    deadline: Option<Instant>,
}

/// 共享 Wasmtime 引擎，内置后台 10ms Epoch 推进线程。
pub struct WasmEngine {
    engine: Engine,
    ticker: Arc<EpochTicker>,
}

struct EpochTicker {
    stop: Arc<AtomicBool>,
    ticker: Option<JoinHandle<()>>,
}

impl WasmEngine {
    /// 初始化开启 async、Component Model 与 Epoch 中断的引擎。
    pub fn new() -> Result<Self, WasmError> {
        let mut cfg = Config::new();
        cfg.async_support(true);
        cfg.wasm_component_model(true);
        cfg.epoch_interruption(true);
        cfg.cranelift_opt_level(OptLevel::Speed);
        let engine = Engine::new(&cfg).map_err(|e| WasmError::Compile(e.to_string()))?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let eng_bg = engine.clone();
        let ticker = std::thread::Builder::new()
            .name("harnix-wasm-epoch".into())
            .spawn(move || {
                let tick = Duration::from_millis(EPOCH_TICK_MS);
                while !stop_bg.load(Ordering::Relaxed) {
                    std::thread::sleep(tick);
                    eng_bg.increment_epoch();
                }
            })
            .map_err(|e| WasmError::Compile(format!("启动 Epoch 线程失败：{e}")))?;

        Ok(Self {
            engine,
            ticker: Arc::new(EpochTicker {
                stop,
                ticker: Some(ticker),
            }),
        })
    }

    pub fn inner(&self) -> &Engine {
        &self.engine
    }
}

impl Drop for EpochTicker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.ticker.take() {
            let _ = handle.join();
        }
    }
}

/// 单个隔离的 WASM 插件实例（独立 Store、独立并发上限；可共享熔断器以跨实例统计）。
pub struct WasmPluginInstance {
    store: tokio::sync::Mutex<Store<StoreData>>,
    instance: Instance,
    world_kind: PluginWorldKind,
    limits: WasmLimits,
    concurrency: Arc<Semaphore>,
    breaker: Arc<Mutex<FaultCircuitBreaker>>,
    poisoned: AtomicBool,
    deactivated: AtomicBool,
    // 保持时钟运行到最后一个实例释放，避免失去死循环中断。
    _ticker: Arc<EpochTicker>,
}

// 动态链接的宿主函数按位置解包。先核对参数和返回值数量，不能信任组件自报的签名。
fn validate_host_imports(component: &Component, engine: &Engine) -> Result<(), WasmError> {
    use wasmtime::component::types::ComponentItem;
    for (iface, item) in component.component_type().imports(engine) {
        let ComponentItem::ComponentInstance(instance) = item else {
            continue;
        };
        for (name, export) in instance.exports(engine) {
            let ComponentItem::ComponentFunc(func) = export else {
                continue;
            };
            let expected = match name {
                "workspace-root-name" | "query-git-status" | "get-config-json" => (0, 1),
                "query-diagnostics-batch" | "kv-get" => (1, 1),
                "read-files-batch" | "render-view" | "open-modal" | "kv-set" => (2, 1),
                "propose-edit" | "run-allowed-command" => (3, 1),
                "http-fetch" | "update-statusbar" => (4, 1),
                "notify" => (2, 0),
                _ => continue,
            };
            if (func.params().len(), func.results().len()) != expected {
                return Err(WasmError::Instantiate(format!("{iface}#{name} 签名不匹配")));
            }
        }
    }
    Ok(())
}

fn register_host_imports(linker: &mut Linker<StoreData>) -> Result<(), WasmError> {
    let map_err = |e: wasmtime::Error| WasmError::Instantiate(e.to_string());

    // host-workspace
    {
        let mut inst = linker.instance(IFACE_HOST_WORKSPACE).map_err(map_err)?;
        inst.func_new_async("workspace-root-name", |store, _args, results| {
            Box::new(async move {
                let backend = Arc::clone(&store.data().backend);
                let deadline = store.data().deadline;
                let name = run_host_fut(deadline, backend.workspace_root_name()).await?;
                results[0] = Val::String(name);
                Ok(())
            })
        })
        .map_err(map_err)?;

        inst.func_new_async("read-files-batch", |store, args, results| {
            let max_items = store.data().limits.max_batch_items;
            let paths = val::expect_string_list(&args[0], max_items, "read-files-batch.paths");
            let max_bytes = val::expect_u32(&args[1], "read-files-batch.max-bytes-each");
            Box::new(async move {
                let paths = match paths {
                    Ok(p) => p,
                    Err(e) => {
                        results[0] = val::result_string_to_val(Err(e.to_string()));
                        return Ok(());
                    }
                };
                let max_bytes = match max_bytes {
                    Ok(b) => b,
                    Err(e) => {
                        results[0] = Val::Result(Err(Some(Box::new(Val::String(e.to_string())))));
                        return Ok(());
                    }
                };
                let backend = Arc::clone(&store.data().backend);
                let deadline = store.data().deadline;
                let res =
                    run_host_fut(deadline, backend.read_files_batch(paths, max_bytes)).await?;
                results[0] = match res {
                    Ok(slices) => Val::Result(Ok(Some(Box::new(Val::List(
                        slices.into_iter().map(val::file_slice_to_val).collect(),
                    ))))),
                    Err(e) => Val::Result(Err(Some(Box::new(Val::String(e))))),
                };
                Ok(())
            })
        })
        .map_err(map_err)?;

        inst.func_new_async("propose-edit", |store, args, results| {
            let parsed = (|| -> Result<_, WasmError> {
                Ok((
                    val::expect_string(&args[0], "propose-edit.path")?,
                    val::expect_string(&args[1], "propose-edit.new-content")?,
                    val::expect_string(&args[2], "propose-edit.summary")?,
                ))
            })();
            Box::new(async move {
                let (path, content, summary) = match parsed {
                    Ok(v) => v,
                    Err(e) => {
                        results[0] = val::result_string_to_val(Err(e.to_string()));
                        return Ok(());
                    }
                };
                let backend = Arc::clone(&store.data().backend);
                let deadline = store.data().deadline;
                let res =
                    run_host_fut(deadline, backend.propose_edit(path, content, summary)).await?;
                results[0] = val::result_string_to_val(res);
                Ok(())
            })
        })
        .map_err(map_err)?;

        inst.func_new_async("query-git-status", |store, _args, results| {
            Box::new(async move {
                let backend = Arc::clone(&store.data().backend);
                let deadline = store.data().deadline;
                let res = run_host_fut(deadline, backend.query_git_status()).await?;
                results[0] = val::result_string_to_val(res);
                Ok(())
            })
        })
        .map_err(map_err)?;

        inst.func_new_async("query-diagnostics-batch", |store, args, results| {
            let max_items = store.data().limits.max_batch_items;
            let paths =
                val::expect_string_list(&args[0], max_items, "query-diagnostics-batch.paths");
            Box::new(async move {
                let paths = match paths {
                    Ok(p) => p,
                    Err(e) => {
                        results[0] = val::result_string_to_val(Err(e.to_string()));
                        return Ok(());
                    }
                };
                let backend = Arc::clone(&store.data().backend);
                let deadline = store.data().deadline;
                let res = run_host_fut(deadline, backend.query_diagnostics_batch(paths)).await?;
                results[0] = val::result_string_to_val(res);
                Ok(())
            })
        })
        .map_err(map_err)?;
    }

    // host-exec
    {
        let mut inst = linker.instance(IFACE_HOST_EXEC).map_err(map_err)?;
        inst.func_new_async("run-allowed-command", |store, args, results| {
            let max_items = store.data().limits.max_batch_items;
            let parsed = (|| -> Result<_, WasmError> {
                Ok((
                    val::expect_string(&args[0], "program")?,
                    val::expect_string_list(&args[1], max_items, "args")?,
                    val::expect_opt_string(&args[2], "cwd")?,
                ))
            })();
            Box::new(async move {
                let (program, cmd_args, cwd) = match parsed {
                    Ok(v) => v,
                    Err(e) => {
                        results[0] = val::result_string_to_val(Err(e.to_string()));
                        return Ok(());
                    }
                };
                let backend = Arc::clone(&store.data().backend);
                let deadline = store.data().deadline;
                let res = run_host_fut(
                    deadline,
                    backend.run_allowed_command(program, cmd_args, cwd),
                )
                .await?;
                results[0] = val::result_string_to_val(res);
                Ok(())
            })
        })
        .map_err(map_err)?;

        inst.func_new_async("http-fetch", |store, args, results| {
            let max_items = store.data().limits.max_batch_items;
            let max_bytes = store.data().limits.max_response_bytes;
            let parsed = (|| -> Result<_, WasmError> {
                Ok((
                    val::expect_string(&args[0], "method")?,
                    val::expect_string(&args[1], "url")?,
                    val::expect_headers(&args[2], max_items)?,
                    val::expect_opt_bytes(&args[3], max_bytes)?,
                ))
            })();
            Box::new(async move {
                let (method, url, headers, body) = match parsed {
                    Ok(v) => v,
                    Err(e) => {
                        results[0] = Val::Result(Err(Some(Box::new(Val::String(e.to_string())))));
                        return Ok(());
                    }
                };
                let backend = Arc::clone(&store.data().backend);
                let deadline = store.data().deadline;
                let res =
                    run_host_fut(deadline, backend.http_fetch(method, url, headers, body)).await?;
                results[0] = match res {
                    Ok((status, resp_body)) => {
                        if resp_body.len() > max_bytes {
                            Val::Result(Err(Some(Box::new(Val::String(format!(
                                "响应体过大：{} > {max_bytes}",
                                resp_body.len()
                            ))))))
                        } else {
                            Val::Result(Ok(Some(Box::new(Val::Tuple(vec![
                                Val::U16(status),
                                Val::List(resp_body.into_iter().map(Val::U8).collect()),
                            ])))))
                        }
                    }
                    Err(e) => Val::Result(Err(Some(Box::new(Val::String(e))))),
                };
                Ok(())
            })
        })
        .map_err(map_err)?;
    }

    // host-ui
    {
        let mut inst = linker.instance(IFACE_HOST_UI).map_err(map_err)?;
        inst.func_new_async("render-view", |store, args, results| {
            let parsed = (|| -> Result<_, WasmError> {
                Ok((
                    val::expect_string(&args[0], "view-id")?,
                    val::expect_string(&args[1], "tree-json")?,
                ))
            })();
            Box::new(async move {
                let (vid, tree) = match parsed {
                    Ok(v) => v,
                    Err(e) => {
                        results[0] = val::result_unit_to_val(Err(e.to_string()));
                        return Ok(());
                    }
                };
                let backend = Arc::clone(&store.data().backend);
                let deadline = store.data().deadline;
                let res = run_host_fut(deadline, backend.render_view(vid, tree)).await?;
                results[0] = val::result_unit_to_val(res);
                Ok(())
            })
        })
        .map_err(map_err)?;

        inst.func_new_async("open-modal", |store, args, results| {
            let parsed = (|| -> Result<_, WasmError> {
                Ok((
                    val::expect_string(&args[0], "modal-id")?,
                    val::expect_string(&args[1], "tree-json")?,
                ))
            })();
            Box::new(async move {
                let (mid, tree) = match parsed {
                    Ok(v) => v,
                    Err(e) => {
                        results[0] = val::result_unit_to_val(Err(e.to_string()));
                        return Ok(());
                    }
                };
                let backend = Arc::clone(&store.data().backend);
                let deadline = store.data().deadline;
                let res = run_host_fut(deadline, backend.open_modal(mid, tree)).await?;
                results[0] = val::result_unit_to_val(res);
                Ok(())
            })
        })
        .map_err(map_err)?;

        inst.func_new_async("update-statusbar", |store, args, results| {
            let parsed = (|| -> Result<_, WasmError> {
                Ok((
                    val::expect_string(&args[0], "item-id")?,
                    val::expect_string(&args[1], "text")?,
                    val::expect_opt_string(&args[2], "tooltip")?,
                    val::expect_string(&args[3], "tone")?,
                ))
            })();
            Box::new(async move {
                let (iid, text, tooltip, tone) = match parsed {
                    Ok(v) => v,
                    Err(e) => {
                        results[0] = val::result_unit_to_val(Err(e.to_string()));
                        return Ok(());
                    }
                };
                let backend = Arc::clone(&store.data().backend);
                let deadline = store.data().deadline;
                let res =
                    run_host_fut(deadline, backend.update_statusbar(iid, text, tooltip, tone))
                        .await?;
                results[0] = val::result_unit_to_val(res);
                Ok(())
            })
        })
        .map_err(map_err)?;

        inst.func_new_async("notify", |store, args, _results| {
            let parsed = (|| -> Result<_, WasmError> {
                Ok((
                    val::expect_string(&args[0], "level")?,
                    val::expect_string(&args[1], "message")?,
                ))
            })();
            Box::new(async move {
                if let Ok((level, message)) = parsed {
                    let backend = Arc::clone(&store.data().backend);
                    let deadline = store.data().deadline;
                    let _ = run_host_fut(deadline, backend.notify(level, message)).await;
                }
                Ok(())
            })
        })
        .map_err(map_err)?;
    }

    // host-storage
    {
        let mut inst = linker.instance(IFACE_HOST_STORAGE).map_err(map_err)?;
        inst.func_new_async("get-config-json", |store, _args, results| {
            Box::new(async move {
                let backend = Arc::clone(&store.data().backend);
                let deadline = store.data().deadline;
                let cfg = run_host_fut(deadline, backend.get_config_json()).await?;
                results[0] = Val::String(cfg);
                Ok(())
            })
        })
        .map_err(map_err)?;

        inst.func_new_async("kv-get", |store, args, results| {
            let key = val::expect_string(&args[0], "kv-get.key");
            Box::new(async move {
                let key = match key {
                    Ok(k) => k,
                    Err(_) => {
                        results[0] = Val::Option(None);
                        return Ok(());
                    }
                };
                let backend = Arc::clone(&store.data().backend);
                let deadline = store.data().deadline;
                let out = run_host_fut(deadline, backend.kv_get(key)).await?;
                results[0] = val::opt_string_to_val(out);
                Ok(())
            })
        })
        .map_err(map_err)?;

        inst.func_new_async("kv-set", |store, args, results| {
            let parsed = (|| -> Result<_, WasmError> {
                Ok((
                    val::expect_string(&args[0], "kv-set.key")?,
                    val::expect_string(&args[1], "kv-set.value")?,
                ))
            })();
            Box::new(async move {
                let (k, v) = match parsed {
                    Ok(pair) => pair,
                    Err(e) => {
                        results[0] = val::result_unit_to_val(Err(e.to_string()));
                        return Ok(());
                    }
                };
                let backend = Arc::clone(&store.data().backend);
                let deadline = store.data().deadline;
                let res = run_host_fut(deadline, backend.kv_set(k, v)).await?;
                results[0] = val::result_unit_to_val(res);
                Ok(())
            })
        })
        .map_err(map_err)?;
    }

    Ok(())
}

async fn run_host_fut<F, T>(deadline: Option<Instant>, fut: F) -> Result<T, wasmtime::Error>
where
    F: std::future::Future<Output = T>,
{
    let Some(dl) = deadline else {
        return Ok(fut.await);
    };
    tokio::time::timeout_at(tokio::time::Instant::from_std(dl), fut)
        .await
        .map_err(|_| wasmtime::Error::msg("host call timeout"))
}

fn ticks_for_remaining(remaining: Duration) -> u64 {
    let ms = remaining.as_millis() as u64;
    ms.div_ceil(EPOCH_TICK_MS).max(1)
}

fn classify_wasmtime_error(err: wasmtime::Error) -> WasmError {
    if matches!(
        err.downcast_ref::<wasmtime::Trap>(),
        Some(wasmtime::Trap::Interrupt)
    ) {
        return WasmError::Timeout(format!("{err:#}"));
    }
    let msg = format!("{err:#}");
    if msg.contains("epoch") || msg.contains("host call timeout") || msg.contains("interrupt") {
        WasmError::Timeout(msg)
    } else if msg.contains("memory") || msg.contains("allocation") || msg.contains("resource limit")
    {
        WasmError::MemoryLimit(msg)
    } else {
        WasmError::Trap(msg)
    }
}

impl WasmPluginInstance {
    /// 编译、实例化并调用 `activate()`（只注册受控 WIT 宿主导入，绝不挂载 WASI FS/Socket）。
    pub async fn load_and_activate(
        engine: &WasmEngine,
        wasm_bytes: &[u8],
        limits: WasmLimits,
        backend: Arc<dyn HostBackend>,
    ) -> Result<Self, WasmError> {
        Self::load_and_activate_with_breaker(
            engine,
            wasm_bytes,
            limits,
            backend,
            Arc::new(Mutex::new(FaultCircuitBreaker::default())),
        )
        .await
    }

    /// 使用外部共享熔断器加载实例（用于跨重启/重建统计 60 秒内连续 3 次超时或陷阱）。
    pub async fn load_and_activate_with_breaker(
        engine: &WasmEngine,
        wasm_bytes: &[u8],
        limits: WasmLimits,
        backend: Arc<dyn HostBackend>,
        breaker: Arc<Mutex<FaultCircuitBreaker>>,
    ) -> Result<Self, WasmError> {
        let component = Component::new(engine.inner(), wasm_bytes)
            .map_err(|e| WasmError::Compile(format!("{e:#}")))?;

        validate_host_imports(&component, engine.inner())?;
        let mut linker = Linker::<StoreData>::new(engine.inner());
        register_host_imports(&mut linker)?;

        let limiter = StoreLimitsBuilder::new()
            .memory_size(limits.memory_limit_bytes)
            .table_elements(limits.max_handles)
            .instances(16)
            .build();

        let mut store = Store::new(
            engine.inner(),
            StoreData {
                limiter,
                backend,
                limits: limits.clone(),
                deadline: None,
            },
        );
        store.limiter(|d| &mut d.limiter);
        store.epoch_deadline_trap();
        let init_deadline = Instant::now() + Duration::from_millis(limits.timeout_ms);
        store.data_mut().deadline = Some(init_deadline);
        store.set_epoch_deadline(ticks_for_remaining(Duration::from_millis(
            limits.timeout_ms,
        )));

        let instance = tokio::time::timeout_at(
            tokio::time::Instant::from_std(init_deadline),
            linker.instantiate_async(&mut store, &component),
        )
        .await
        .map_err(|_| WasmError::Timeout("instantiate 超时".into()))?
        .map_err(|e| WasmError::Instantiate(e.to_string()))?;

        let full = [
            (IFACE_COMMANDS, "run-command"),
            (IFACE_CONTEXT, "resolve-context"),
            (IFACE_HOOKS, "on-hook"),
            (IFACE_EVENTS, "on-events-batch"),
            (IFACE_VIEWS, "on-ui-action"),
        ];
        let has_full = full
            .iter()
            .any(|(iface, _)| instance.get_export(&mut store, None, iface).is_some());
        let world_kind = if has_full {
            PluginWorldKind::FullPlugin
        } else {
            PluginWorldKind::ToolPlugin
        };
        for (iface, method) in std::iter::once((IFACE_TOOLS, "invoke-tool"))
            .chain(full.into_iter().filter(|_| has_full))
        {
            instance
                .get_export(&mut store, None, iface)
                .and_then(|i| instance.get_export(&mut store, Some(&i), method))
                .and_then(|f| instance.get_func(&mut store, f))
                .ok_or_else(|| WasmError::MissingExport(format!("{iface}#{method}")))?;
        }
        instance
            .get_func(&mut store, "deactivate")
            .ok_or_else(|| WasmError::MissingExport("deactivate".into()))?;

        // 调用 activate()
        let act_exp = instance
            .get_export(&mut store, None, "activate")
            .ok_or_else(|| WasmError::MissingExport("activate".into()))?;
        let act_fn = instance
            .get_func(&mut store, act_exp)
            .ok_or_else(|| WasmError::MissingExport("activate func".into()))?;
        let mut out = [Val::Bool(false)];
        tokio::time::timeout_at(
            tokio::time::Instant::from_std(init_deadline),
            act_fn.call_async(&mut store, &[], &mut out),
        )
        .await
        .map_err(|_| WasmError::Timeout("activate 超时".into()))?
        .map_err(classify_wasmtime_error)?;
        tokio::time::timeout_at(
            tokio::time::Instant::from_std(init_deadline),
            act_fn.post_return_async(&mut store),
        )
        .await
        .map_err(|_| WasmError::Timeout("activate 清理超时".into()))?
        .map_err(classify_wasmtime_error)?;
        val::unwrap_result_val(&out[0], "activate")?;

        let concurrency = Arc::new(Semaphore::new(limits.max_concurrent_calls));
        Ok(Self {
            store: tokio::sync::Mutex::new(store),
            instance,
            world_kind,
            limits,
            concurrency,
            breaker,
            poisoned: AtomicBool::new(false),
            deactivated: AtomicBool::new(false),
            _ticker: Arc::clone(&engine.ticker),
        })
    }

    pub fn world_kind(&self) -> PluginWorldKind {
        self.world_kind
    }

    pub fn is_faulted(&self) -> bool {
        self.breaker.lock().unwrap().is_faulted() || self.poisoned.load(Ordering::SeqCst)
    }

    pub fn limits(&self) -> &WasmLimits {
        &self.limits
    }

    fn get_iface_func(
        &self,
        store: &mut Store<StoreData>,
        iface: &str,
        func: &str,
    ) -> Result<Func, WasmError> {
        let iface_exp = self
            .instance
            .get_export(&mut *store, None, iface)
            .ok_or_else(|| WasmError::MissingExport(iface.into()))?;
        let fn_exp = self
            .instance
            .get_export(&mut *store, Some(&iface_exp), func)
            .ok_or_else(|| WasmError::MissingExport(format!("{iface}#{func}")))?;
        self.instance
            .get_func(&mut *store, fn_exp)
            .ok_or_else(|| WasmError::MissingExport(format!("{iface}#{func}")))
    }

    async fn call_with_budget<F>(
        &self,
        locate: F,
        args: &[Val],
        result_slots: usize,
    ) -> Result<Vec<Val>, WasmError>
    where
        F: FnOnce(&Self, &mut Store<StoreData>) -> Result<Func, WasmError>,
    {
        if self.is_faulted() {
            return Err(WasmError::Faulted("连续失败已触发熔断".into()));
        }

        let deadline = Instant::now() + Duration::from_millis(self.limits.timeout_ms);
        let dl_tokio = tokio::time::Instant::from_std(deadline);

        let _permit = tokio::time::timeout_at(dl_tokio, self.concurrency.acquire())
            .await
            .map_err(|_| WasmError::ConcurrencyLimit("等待执行槽位超时".into()))?
            .map_err(|_| WasmError::Faulted("信号量已关闭".into()))?;

        let mut store = tokio::time::timeout_at(dl_tokio, self.store.lock())
            .await
            .map_err(|_| WasmError::Timeout("等待 Store 锁超时".into()))?;

        if self.is_faulted() || self.deactivated.load(Ordering::Acquire) {
            return Err(WasmError::Faulted("实例已停止".into()));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            self.breaker.lock().unwrap().record_failure(Instant::now());
            return Err(WasmError::Timeout("调用预算已耗尽".into()));
        }

        store.data_mut().deadline = Some(deadline);
        store.set_epoch_deadline(ticks_for_remaining(remaining));

        let func = locate(self, &mut store)?;
        let mut results = vec![Val::Bool(false); result_slots];
        let outcome = tokio::time::timeout_at(dl_tokio, async {
            func.call_async(&mut *store, args, &mut results).await?;
            func.post_return_async(&mut *store).await
        })
        .await;

        let res = match outcome {
            Ok(Ok(())) => {
                self.breaker.lock().unwrap().record_success();
                Ok(results)
            }
            Ok(Err(err)) => {
                let mapped = classify_wasmtime_error(err);
                if matches!(mapped, WasmError::Trap(_) | WasmError::Timeout(_)) {
                    self.breaker.lock().unwrap().record_failure(Instant::now());
                    if matches!(mapped, WasmError::Timeout(_)) {
                        self.poisoned.store(true, Ordering::SeqCst);
                    }
                }
                if mapped
                    .to_string()
                    .contains("cannot enter component instance")
                {
                    self.poisoned.store(true, Ordering::SeqCst);
                }
                Err(mapped)
            }
            Err(_) => {
                // Wasmtime 组件调用被外部超时 Drop 后实例不可重入，立即标记 poisoned
                self.poisoned.store(true, Ordering::SeqCst);
                self.breaker.lock().unwrap().record_failure(Instant::now());
                Err(WasmError::Timeout("调用执行超时".into()))
            }
        };
        store.data_mut().deadline = None;
        res
    }

    pub async fn deactivate(&self) -> Result<(), WasmError> {
        let dl = Instant::now() + Duration::from_millis(self.limits.timeout_ms.min(1000));
        let mut store = tokio::time::timeout_at(dl.into(), self.store.lock())
            .await
            .map_err(|_| WasmError::Timeout("等待停用超时".into()))?;
        if self.deactivated.swap(true, Ordering::AcqRel) || self.poisoned.load(Ordering::Acquire) {
            return Ok(());
        }
        let func = self
            .instance
            .get_func(&mut *store, "deactivate")
            .ok_or_else(|| WasmError::MissingExport("deactivate".into()))?;
        store.data_mut().deadline = Some(dl);
        store.set_epoch_deadline(ticks_for_remaining(
            dl.saturating_duration_since(Instant::now()),
        ));
        let outcome = tokio::time::timeout_at(dl.into(), async {
            func.call_async(&mut *store, &[], &mut []).await?;
            func.post_return_async(&mut *store).await
        })
        .await;
        store.data_mut().deadline = None;
        let result = match outcome {
            Ok(r) => r.map_err(classify_wasmtime_error),
            Err(_) => Err(WasmError::Timeout("停用超时".into())),
        };
        if result.is_err() {
            self.poisoned.store(true, Ordering::Release);
            self.breaker.lock().unwrap().record_failure(Instant::now());
        }
        result
    }

    pub async fn invoke_tool(&self, req: &ToolCall) -> Result<ToolOutput, WasmError> {
        let out = self
            .call_with_budget(
                |this, st| this.get_iface_func(st, IFACE_TOOLS, "invoke-tool"),
                &[val::tool_call_to_val(req)],
                1,
            )
            .await?;
        let ok = val::unwrap_result_val(&out[0], "tools.invoke-tool")?;
        let inner = ok
            .as_deref()
            .ok_or_else(|| WasmError::InvalidValue("缺少 tool-output".into()))?;
        val::val_to_tool_output(inner, self.limits.max_response_bytes)
    }

    pub async fn run_command(&self, cmd_id: &str, args_json: &str) -> Result<String, WasmError> {
        let out = self
            .call_with_budget(
                |this, st| this.get_iface_func(st, IFACE_COMMANDS, "run-command"),
                &[
                    Val::String(cmd_id.to_owned()),
                    Val::String(args_json.to_owned()),
                ],
                1,
            )
            .await?;
        let ok = val::unwrap_result_val(&out[0], "commands.run-command")?;
        let inner = ok
            .as_deref()
            .ok_or_else(|| WasmError::InvalidValue("缺少 command 返回字符串".into()))?;
        val::expect_string(inner, "commands.run-command")
    }

    pub async fn resolve_context(&self, query: &str) -> Result<String, WasmError> {
        let out = self
            .call_with_budget(
                |this, st| this.get_iface_func(st, IFACE_CONTEXT, "resolve-context"),
                &[Val::String(query.to_owned())],
                1,
            )
            .await?;
        let ok = val::unwrap_result_val(&out[0], "context.resolve-context")?;
        let inner = ok
            .as_deref()
            .ok_or_else(|| WasmError::InvalidValue("缺少 context 返回字符串".into()))?;
        val::expect_string(inner, "context.resolve-context")
    }

    pub async fn on_hook(&self, ev: &HookEvent) -> Result<HookDecision, WasmError> {
        let out = self
            .call_with_budget(
                |this, st| this.get_iface_func(st, IFACE_HOOKS, "on-hook"),
                &[val::hook_event_to_val(ev)],
                1,
            )
            .await?;
        let ok = val::unwrap_result_val(&out[0], "hooks.on-hook")?;
        let inner = ok
            .as_deref()
            .ok_or_else(|| WasmError::InvalidValue("缺少 hook-decision".into()))?;
        val::val_to_hook_decision(inner)
    }

    pub async fn on_events_batch(&self, batch: &[HostEvent]) -> Result<(), WasmError> {
        let list = Val::List(batch.iter().map(val::host_event_to_val).collect());
        let _ = self
            .call_with_budget(
                |this, st| this.get_iface_func(st, IFACE_EVENTS, "on-events-batch"),
                &[list],
                0,
            )
            .await?;
        Ok(())
    }

    pub async fn on_ui_action(&self, act: &UiActionPayload) -> Result<(), WasmError> {
        let out = self
            .call_with_budget(
                |this, st| this.get_iface_func(st, IFACE_VIEWS, "on-ui-action"),
                &[val::ui_action_to_val(act)],
                1,
            )
            .await?;
        let _ = val::unwrap_result_val(&out[0], "views.on-ui-action")?;
        Ok(())
    }
}
