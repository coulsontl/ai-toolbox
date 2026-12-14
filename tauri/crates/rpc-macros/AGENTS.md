# rpc-macros

## Source of Truth
- `tauri/crates/rpc-macros/src/lib.rs`：`#[ai_toolbox_rpc_macros::command]` 过程宏，替代 `#[tauri::command]`。
- `tauri/crates/rpc-macros/tests/headless_rpc.rs`：headless 展开后的 `__rpc_*` 行为集成测试（mock `crate::host`）。

## Why
同一批 1000+ 业务命令既要保留桌面端原生 Tauri IPC，又要在无头服务里按 JSON 参数调用，不能复制业务实现。过程宏按消费方 crate 的 feature 选择展开，避免在 121 个业务文件中各写两套入口。

## 关键不变量与 Gotchas
- 属性参数接受 Tauri v2 的 `rename_all = "camelCase" | "snake_case"`、`rename = "..."`、`root = "..."`、`async`，并原样转发给 `#[tauri::command(...)]`。
- 生成的 `__rpc_<fn_name>` 签名固定为 `(&crate::host::AppHandle, serde_json::Value) -> Result<serde_json::Value, String>`，可见性跟随原函数（私有函数提升为 `pub(crate)`）；仅当消费方 crate 启用 `feature = "headless"` 时生成。
- JSON 参数默认 camelCase，主键缺失时回退 snake_case（`rename_all = "snake_case"` 反之）；`Option<T>` 缺失或 `null` 为 `None`；普通参数必须是简单标识符。
- `State<'_, T>`（`tauri::State` / `crate::host::State` / 裸 `State`）和 `AppHandle`（含 `tauri::AppHandle<R>` 形式的类型路径识别）由宿主 handle 注入；生成的 helper 内 `use crate::host::Manager as _;` 以兼容桌面 `tauri::Manager` 与 headless trait。
- `Result<T, E>` 按最后路径段 `Result` 识别，`Err` 用 `Display` 转字符串后返回；直接返回类型和 `()` 直接序列化。带泛型运行时 `<R: tauri::Runtime>` 的函数在 headless 下仍需调用方把签名改成宿主别名。
- 本 crate 的 `default = ["headless"]` 与 `desktop` feature 只用于自身集成测试选择 `cfg` 分支；消费方 crate 用自己的同名 feature 控制展开，主 crate 依赖使用 `default-features = false`。

## 最小验证
- `cd tauri && cargo test -p ai-toolbox-rpc-macros`
