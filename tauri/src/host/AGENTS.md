# host 模块

## Source of Truth
- `tauri/src/host.rs`：桌面/无头共用的宿主抽象，`RuntimeCapabilities`、`HeadlessAppHandle`、`EventBus`、`HeadlessState`、路径解析、`async_runtime` 与 `get_runtime_capabilities` 命令。
- `tauri/src/host/file_credentials.rs`：无头场景的文件加密凭据存储。
- `tauri/crates/rpc-macros/src/lib.rs`：`#[ai_toolbox_rpc_macros::command]` 过程宏的桌面/无头展开规则。

## Why
桌面端必须保持原生 Tauri IPC 与零性能折损；无头构建（`--no-default-features --features headless`）不能依赖 `tauri` / `tauri-plugin-*` / OS keyring 等 GUI 依赖。因此用 feature 切换宿主别名，用过程宏按调用方 crate 的 feature 生成原生命令或 `__rpc_*` JSON 桥接函数。

## 关键不变量与 Gotchas
- `AppHandle` / `State` / `Emitter` / `Manager` / `async_runtime` 由 `#[cfg(feature = "desktop")]` 与 `#[cfg(not(feature = "desktop"))]` 切换；`HeadlessAppHandle`、`EventBus` 等实现始终编译，便于测试直接构造。
- 过程宏在消费方 crate 上输出 `#[cfg_attr(feature = "desktop", tauri::command(...))]` 和 `#[cfg(feature = "headless")] async fn __rpc_<fn>(&crate::host::AppHandle, serde_json::Value)`。`__rpc_*` 只在 headless 生成，桌面端不增代码；测试 `crates/rpc-macros` 的默认 `headless` feature 只服务于它自己的集成测试。
- RPC 参数默认按 Tauri v2 的 camelCase 取键，`rename_all = "snake_case"` 时按 snake_case；主键缺失时回退另一写法。`Option<T>` 缺失或 `null` 解析为 `None`；`State<'_, T>` 通过 `app.state::<T>()` 注入，`AppHandle` 通过 `app.clone()` 注入；`Result<T, E>` 的 `E` 以 `Display` 转为错误字符串。
- 参数类型按路径最后一段识别 `State` / `AppHandle`。`tauri::AppHandle<R>` 泛型命令与 `tauri::Window` 参数（`lib.rs::set_window_background_color`）在 headless 下不可直接编译/反序列化，需在后续迁移时改为 `crate::host::*` 或仅桌面注册。
- `file_credentials`：主密钥优先 `AI_TOOLBOX_MASTER_KEY`（64 位 hex 或 base64 编码的 32 字节；无效值 fail-closed，不回退文件），否则 `<data_dir>/plugins/keys/master.key`（首次写入 `create_new` 32 字节随机、Unix `0600`）。读取已有密文时绝不新建密钥。文件格式为 magic `AITBCR01` + 12 字节 nonce + AES-256-GCM 密文/标签，magic 作为 AAD；写入用同目录临时文件 + rename 原子替换（Unix `0600`）。

## 最小验证
- `cd tauri && cargo test -p ai-toolbox-rpc-macros`
- `cd tauri && cargo test --lib host`
- `cd tauri && cargo check`
- `pnpm test`
