# Gateway 数据脱敏 M4 实施方案（插件模型与路由例外）

状态：关键取舍已确认（2026-12-04）；M4a（插件模型目录与选择）、M4b（插件模型进程与 pf-serve 推理，分 M4b-1/M4b-2）、M4c（Provider 级不脱敏与 attempt 级隐私）与 M4d（route_to 预扫描与模型改写）均已完成并验收。前置 M1、M1.5、M2、M3a、M3b 已完成并验收；M4 全部阶段完成。

已确认的决策：

1. `skip_privacy` 不绕过 block：block 始终优先，skip 只跳过 mask 与响应还原。
2. `route_to` 触发包含本地模型命中：扫描复用请求的模型缓存。
3. Provider 级「不脱敏」首版 UI 放在各 gateway provider 表单的共享复选框。
4. `route_to` 目标要求所有可能尝试的 provider 都 `skip_privacy`；首版只支持标准 HTTP 路由，WS/agent 后续补。

## 0. 结论先行

建议把 M4 拆成四个可独立验收的阶段：

| 阶段 | 内容 | 依赖 | 验收重点 |
|---|---|---|---|
| M4a | 插件模型声明、选项校验、模型目录与设置选择（不启动推理）（已完成） | 无 | 安装记录/options 解析、目录 DTO、设置保存校验、前端模型选择 |
| M4b | 插件模型进程生命周期与 pf-serve 协议推理（已完成） | M4a | hello/二进制帧、超时/崩溃、标签映射、请求链路降级 |
| M4c | Provider 级“不脱敏”与 attempt 级隐私（已完成） | 无（可与 M4a/M4b 并行） | provider 元数据、HTTP/WS attempt、观测不误判 fail-closed、日志不落原文 |
| M4d | `route_to` 预扫描与模型改写（已完成） | M4c | 命中判定、目标安全解析、模型/路径改写、跳过脱敏、日志边界 |

M4c 与 M4a/M4b 互不依赖，可并行；M4d 必须建立在 M4c 的 `skip_privacy` 与观测标记上。每个阶段结束后单独跑门禁、单独汇报，再进入下一阶段。

## 1. 调研结论（现状与 Magpie 事实）

### 1.1 现有插件系统

- 清单解析在 `tauri/src/plugins/installer.rs::package_contributions`。M4 调研时只记录 `has_privacy_models: bool`，并把 `privacyModels` 放进 `unsupported_features`，没有保存 `command/args`；M4a 起保存合法 launcher，M4b 验收后合法 launcher 不再进入 `unsupported_features`，只有非法声明保留提示。
- `InstalledPluginRecord`（`tauri/src/plugins/types.rs`）已有 `options: Value`、`local_path`、`contributions`。插件选项通过 `PluginOptionsModal` 的 JSON 编辑器修改，后端 `set_plugin_options` 只要求是 JSON object。
- 插件包目录由 `installer::plugin_target_path(paths, record)` 解析；插件记录可按 id 从 `plugins::store::get_installed_plugin` 读取。
- `PluginContributions` 以 camelCase 序列化；新增字段会直接出现在前端插件记录里。
- 插件进程本身已经以用户权限运行（Bun host、agent 等），因此新增一个由插件清单声明的检测器进程不扩大现有权限模型；但仍必须禁止前端传入 launcher/权重路径。

### 1.2 现有本地隐私模型

- `privacy/models.rs` 目前是单一模型 `astrlink-guard`：
  - `PrivacyModelStore` 有独立 worker、2 秒预算、10 分钟空闲卸载、下载/状态。
  - `ModelDetector::scan(text, min_score, budget) -> ModelScan`；`ModelSpan.kind` 是 `&'static str`。
  - 标签映射 `mapped_kind` 已把 Magpie 的 `private_person/private_address/phone/email/account|payment_card/common_secret` 映射到稳定 kind，`url/ip_address/private_date` 跳过。
- `PrivacyRuntime` 目前只持有一个 `Option<Arc<dyn ModelDetector>>`（AstrLink store），在 `new(db, paths)` 时创建；`begin` 时原样复制给请求。
- `CompiledPolicy::compile` 目前只接受 `model.name` 为 `None`/`astrlink-guard`；`model_scores` 也只接受这个 key。`rule_id` 固定为 `model:astrlink-guard`。
- `PrivacyDetail.hits`、`PrivacyRequest::hit_originals()`、M3b 的 reveal store 已就位；插件模型命中应复用同一 hits/action/通知链路。
- 前端模型分区（`GatewayPrivacyModelSection.tsx`）目前是单模型卡片：固定显示 AstrLink Guard、下载按钮、阈值滑块、状态轮询。

### 1.3 现有 provider 元数据与路由

- `ProviderGatewayMeta`（`tauri/src/coding/proxy_gateway/types.rs`）有 `#[serde(default, rename_all = "snake_case")]`；从 provider 记录的 `meta` 读取，`provider_meta_from_record` 在 `runtime/providers.rs`。新增布尔字段只需补解析、`Default`、Control API 透传和前端类型。
- 请求主链路：`route_request_with_options`（`runtime/upstream.rs`）先 `context.privacy.begin`，再 `forward_to_upstream`，最后统一还原响应并挂 `response.privacy`。
- `forward_to_upstream` 按 provider 候选循环，每次调用 `send_upstream_request`；`send_upstream_request` 内部在协议转换、middleware 之后调用 `privacy.prepare`（当前无论哪个 provider 都传同一个 `privacy`）。
- 观测层用 `privacy_unavailable = response.privacy.is_none() && context.privacy.enabled() && !request_skips_privacy(request)` 做 fail-closed 兜底；任何“有意跳过隐私”的请求如果没有新标记，都会被误判为失败并省略全部 body/header。
- WebSocket 路径在 `runtime/websocket.rs` 单独调用 `privacy.begin`/`privacy.prepare`，需要单独处理 `skip_privacy`。
- `route_to` 和 `skip_privacy` 在 M4 调研时都不存在，只在方案文档中出现过；M4c/M4d 已完成，见下方完成记录。

### 1.4 Magpie 参考事实

- 插件清单：`package.json` 的 `magpie.privacyModels = { command, args }`；`command` 非空，`args` 是字符串数组。相对且带路径分隔符的 command 必须落在插件目录内；否则按 PATH 查找（`internal/plugin/privacy.go`、`internal/pii/pluginmodels.go`）。
- 插件选项：`options.models: [{ id, name, path, revision?, minScore? }]`。`id` 匹配 `^[a-z0-9][a-z0-9_-]{0,63}$` 且不重复；`name` 非空；`path` 必须绝对路径；`minScore` 为 0（默认 floor）或 `[0.5, 1)`；未知字段拒绝（`internal/pii/pluginmodeloptions.go`）。
- 进程协议（`internal/pii/serve.go`、`external.go`）：
  - 启动参数为 `args + [weights_path]`，cwd 为插件目录。
  - 启动后 stdout 第一行必须是 JSON hello：`{device, gpu, gpuError?, ms, error?}`；`device` 非空且 `error` 为空才算加载成功。
  - hello 之后是二进制帧：请求 `u32 count`，每个文本 `u32 len + bytes`；响应 `u32 status`（0 成功，1 错误 + `u32 len + message`），随后每个文本 `u32 span_count`，每个 span `i32 start, i32 end, f32 score, u8 label_len, label bytes`。
  - 标签由宿主映射（与 AstrLink 同一套 kind）；Magpie 对插件返回的 span 做边界/UTF-8/分数校验，并把插件错误替换成通用错误，避免插件在错误里带请求文本。
- `route_to`（Magpie `settings.RedactRouteTo`）：只有“脱敏确实会改变请求”（mask 命中，warn 命中不算）、目标是 agent 请求、目标模型/ provider 的所有可能路由（含 fallback/group 成员）都被用户设为 unmasked 时，才把请求原样改投目标；否则照常脱敏。
- provider 级 `unmasked` 是“该 provider 接收原文”；Magpie 在路由前判定，混用 unmasked/masked 的 fallback 要求所有可能目标都 unmasked 才整单放行，否则失败关闭（不把原文发给云厂商）。

### 1.5 差距

- 我们的模型目录、设置、前端都是单模型；没有插件模型注册、选择、状态和进程。
- 我们没有 provider 级“不脱敏”；attempt 循环共用同一个 `privacy`，无法按 attempt 选择。
- 我们没有“有意跳过隐私”的观测标记；直接复用 `response.privacy=None` 会被 fail-closed 误判。
- 我们没有 `route_to` 预扫描/模型改写；Gemini 的 model 在 path 而非 body，需要专门处理。
- 插件清单当前不保存 launcher，只标记 unsupported；原计划的“首行 JSON + pf-serve 协议”事实正确，但细节比原 §4.4 更具体（二进制帧、hello 字段、路径规则）。

## 2. 目标与非目标

### 2.1 目标

- 插件可通过 `magpie.privacyModels` 提供一个本地检测器；用户在数据脱敏设置里能看到、选择、设置阈值，并在网关请求中使用。
- 插件模型只由宿主读取“已安装插件记录 + options”，不接受前端传入的 launcher/权重路径；宿主不下载插件权重。
- Provider 可标记 `skip_privacy`，实际 attempt 命中该 provider 时发送原文并跳过还原；响应/日志/观测不被误判为隐私失败，且日志不落原文。
- `route_to` 在规则/词/模型检测到需要 mask 的值时，把请求改投到“所有可能路由都不脱敏”的目标模型；目标不安全时保持原路由并正常脱敏。
- 旧配置零迁移；未启用插件模型/route_to/skip_privacy 时行为不变。

### 2.2 非目标（M4 不做）

- 不内置 Privacy Filter 1.6 GB 模型；仍以 AstrLink Guard 为内置模型。
- 不由宿主下载/校验插件权重；不提供 GGUF/模型文件管理 UI。
- 不做插件模型的市场安装、版本升级或模型目录迁移；这些沿用插件安装/更新链路。
- 不把模型接入“本地测试”预览；预览仍只跑规则（与 M2 现状一致）。
- 不实现 block 的实时日志命中详情（M1 遗留）。
- 不改变 `route_to` 之外的自动路由/聚合规则；route_to 只是隐私层的一次模型改写。

## 3. 数据模型与接口

### 3.1 插件清单（安装期）

`PluginContributions` 增加：

```rust
#[serde(default)]
pub privacy_models: Option<PluginPrivacyModelsLauncher>,

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPrivacyModelsLauncher {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}
```

- `has_privacy_models` 继续保留，表示“有合法 launcher”；M4b 推理链路验收后，合法 launcher 已从 `unsupported_features` 移除，非空但无法解析成 launcher 的声明仍保留提示。
- 安装解析只接受 object 且 `command` 非空；`args` 缺省为空数组，非字符串项拒绝该项（不阻断整包，记录为无 launcher）。
- 不信任 `package.json` 的后续修改：launcher 在安装/更新时入库；运行时只读记录。若插件包更新，由现有安装流程刷新记录。

### 3.2 插件模型选项（运行期）

插件 `InstalledPluginRecord.options.models`：

```json
{
  "models": [
    {
      "id": "v1",
      "name": "Mine",
      "path": "/absolute/path/to/weights.gguf",
      "revision": "optional",
      "minScore": 0.8
    }
  ]
}
```

校验规则对齐 Magpie：

- `id`：`^[a-z0-9][a-z0-9_-]{0,63}$`，插件内唯一。
- `name`：trim 后非空。
- `path`：绝对路径；运行时再检查存在且是文件。不要求位于插件目录（Magpie 允许绝对路径）。
- `minScore`：缺省/0 表示默认 floor（0.5）；否则 `[0.5, 1.0)`。它是插件声明的默认阈值：用户未保存 `model_scores[model_id]` 时请求链路使用它，保存的分数优先；目录以 `minScore` 字段返回。
- 未知字段拒绝；整个 `models` 不是数组或任一项非法时，**该插件的模型目录项标记为 error，不注册任何模型**，不影响其他插件。
- 模型完整 ID 使用不透明字符串 `plugin:<plugin_id>:<model_id>`；宿主按目录精确匹配，不解析该字符串，避免插件 id 含冒号时的歧义。

### 3.3 隐私设置

`PrivacySettings` 增加：

```rust
#[serde(default)]
pub route_to: Option<String>,
```

`PrivacySettingsUpdate` 增加 `route_to: Option<Option<String>>`（或单独的 update 结构；保持现有部分更新语义）。`model.name` 允许：

- `None` / 空串：内置 `astrlink-guard`。
- `astrlink-guard`。
- 格式合法的 `plugin:<plugin_id>:<model_id>`。

`CompiledPolicy::compile` 只做格式校验；**可用性**（插件是否启用、launcher/权重是否存在）在 `update_settings`/目录层校验，运行时不可用只记录 `model_failed=unavailable`，不阻断规则脱敏。

`model_scores` 的 key 允许内置和插件模型 ID；保存时对当前目录做一次校验，已卸载插件的旧分数允许保留但运行时忽略（避免因插件消失而无法保存其他设置）。

### 3.4 模型目录/状态 DTO

新增命令返回目录，而不是继续扩展单模型 status：

```rust
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivacyModelCatalog {
    pub models: Vec<PrivacyModelEntry>,
    pub selected: Option<String>,
    pub errors: Vec<String>, // 插件级/选项级错误，只含插件名和字段，不含请求文本
}

pub struct PrivacyModelEntry {
    pub id: String,              // "astrlink-guard" / "plugin:<plugin>:<model>"
    pub name: String,            // 显示名（内置用本地化 key 的 fallback）
    pub source: String,          // "builtin" / "plugin"
    pub plugin_id: Option<String>,
    pub plugin_name: Option<String>,
    pub state: String,           // absent/downloading/loading/ready/error
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub runtime_available: bool,
    pub path: Option<String>,    // 插件权重路径，仅供本地展示/排障
    pub error: Option<String>,
}
```

命令：

- `proxy_gateway_get_privacy_model_catalog()`：目录 + 当前选择 + 静态可用性；网关停止时也可用。
- 保留 `proxy_gateway_download_privacy_model()`（内置）；插件模型没有下载命令。
- 可选 `proxy_gateway_restart_privacy_model(model)`：强制重启插件进程/重读目录；M4b 视需要加。
- `proxy_gateway_get_privacy_model_status` 的旧单模型命令可保留兼容，前端切换到 catalog 后不再依赖。

### 3.5 Provider 元数据

`ProviderGatewayMeta` 增加：

```rust
#[serde(default, alias = "skipPrivacy")]
pub skip_privacy: bool,
```

- `provider_meta_from_record` 用 `json_bool_compat(meta_value, "skip_privacy", "skipPrivacy")` 解析，缺省 false。
- `Default` 补 false；Control API 的 provider 记录本来透传 `meta`，无需新增 DTO；确认 `redact_value` 不会把布尔字段掩码。
- 前端 4 个 `GatewayProviderMeta` 接口（`web/types/{claudecode,codex,geminicli,grok}.ts`）增加 `skipPrivacy?: boolean`；Kimi/Claude Desktop/Agent provider 表单若复用这些类型则一并覆盖。

### 3.6 观测记录与跳过标记

`DebugHttpResponse` 增加：

```rust
pub privacy_skip: Option<PrivacySkip>,

pub enum PrivacySkip {
    RouteTo(String),       // 目标模型 ID
    Provider(String),      // 实际 attempt 的 provider id
}
```

`PrivacyDetail` 增加（`#[serde(default)]`）：

```rust
pub route_to: Option<String>,
pub provider_skipped: Option<String>,
```

语义：

- `route_to`：请求被改投到目标模型，未脱敏；可带扫描到的命中元数据（kind/action/preview/长度），但 `matched_values=0`（没有实际 mask）。
- `provider_skipped`：最终成功的 attempt 所在 provider 配置为不脱敏；不记录命中（没有运行脱敏）。
- 两者都设置 `log_redacted=true`，观测层不得按 `privacy_unavailable` 处理。
- 跳过请求的 JSONL/SQLite 详情**不保存 request/upstream/response body 与 headers**，只保存命中元数据、目标模型/provider 和错误摘要；错误摘要走规则脱敏。

## 4. 分阶段实施

### M4a：插件模型目录与选择（不启动推理）（已完成，2026-12-04）

**目标**：让插件声明可被安装/保存、被宿主发现、在设置里看到并选择；此时选中插件模型会在请求里记录 `model_failed=unavailable`（或明确提示未就绪），不启动插件进程。

**完成记录**：

- 安装期：`PluginContributions.privacyModels` 保存合法 `{command,args}` launcher；非法形状不阻断整包，`hasPrivacyModels=false` 且保留 unsupported 提示。
- 目录：新增 `privacy/plugin_models.rs` 的 `PrivacyModelCatalog`/`PrivacyModelEntry`、`load_catalog`、`is_valid_model_id`；校验插件 `options.models`（id 格式/唯一、name、绝对 path、minScore 0 或 [0.5,1)），目录含内置 AstrLink Guard；权重缺失为 `error/weights_missing`，M4a 插件项 `runtimeAvailable=false`。
- 设置/运行时：`model.name` 与 `model_scores` key 允许 `plugin:*`；`route_to` 字段入库（M4d 使用）；`CompiledModel.name` 改为 String，模型 span 的 `rule_id` 使用实际模型 ID；选中插件模型时首次模型扫描记录 `model_failed=unavailable`，规则照常执行。
- 命令：新增 `proxy_gateway_get_privacy_model_catalog` 并注册；网关停止时也可用。
- 前端：`gatewayPrivacyApi` catalog 类型/命令；`GatewayPrivacyModelSection` 改为目录选择器（内置/插件分组、按模型阈值、插件无下载按钮、不可用/权重缺失/选中失效提示、刷新目录）；`gatewayPrivacyModel.ts` 纯函数与测试；夹具与浏览器检查同步。
- 验收：`cargo test --lib privacy --jobs 2` 177 通过（2 ignored）、`cargo test --lib coding::proxy_gateway:: --jobs 2` 2061 通过（11 ignored）、`cargo test --lib plugins --jobs 2` 583 通过、`cargo check` 0、`pnpm exec tsc --noEmit` 0、`pnpm test` 1329/1329、`pnpm run i18n:check` 0、`git diff --check` 0。
- 遗留：M4a 不启动插件进程，插件模型选择只记录 `unavailable`；真实进程与 pf-serve 推理在 M4b。

**改动**：

- `plugins/types.rs`：新增 launcher 结构/字段。
- `plugins/installer.rs`：解析合法 `privacyModels` 并保存 launcher；M4b 完成后合法 launcher 不再进入 `unsupported_features`，非法声明保留提示。
- 新增 `tauri/src/coding/proxy_gateway/privacy/plugin_models.rs`：
  - `load_catalog(db, paths) -> PrivacyModelCatalog`：读已启用插件、校验 options、解析目标路径、静态状态。
  - 目录缓存（建议 5 秒 TTL + 显式 refresh），避免每请求读库。
- `privacy/config.rs` / `mod.rs`：
  - 增加 `route_to` 字段。
  - 放宽 `model.name` 格式校验；新增模型 ID 生成/格式校验 helper。
  - `PrivacyRuntime` 增加插件目录/管理器的可选引用；`begin` 按 policy 的 model.name 解析 detector（M4a 只返回 `None`/unavailable）。
- `commands.rs` / `lib.rs`：catalog 命令与注册。
- 前端：
  - `gatewayPrivacyApi.ts` 增加 catalog 类型/命令。
  - `GatewayPrivacyModelSection.tsx` 改为 catalog + `Select`：内置 AstrLink Guard、插件模型分组；内置保留下载/进度；插件显示插件名/权重路径/状态，不显示下载按钮。
  - 阈值滑块绑定 `model_scores[selectedModel]`；切换模型时草稿更新。
  - 插件模型不可用/插件被禁用时显示错误，并允许改选内置。
  - i18n 中英文同步；预览提示保持“只跑规则”。

**测试**：

- installer：合法 object、缺 command、args 非字符串、数组形式、旧记录反序列化。
- catalog：启用/禁用插件、合法/非法 options、绝对/相对 path、重复 id、分数边界、缺失权重、两个插件同名模型。
- settings：旧配置零迁移；选中内置/插件模型保存；未知格式拒绝；插件消失后仍可保存其他设置。
- 前端：draft/catalog 单测；`tsc`、CSS Modules、i18n。

**验收**：目录命令返回正确模型；设置可保存/读取；未启用插件模型时请求行为不变；M4a 不要求真实推理。

### M4b：插件模型进程与 pf-serve 推理（已完成，2026-12-04）

**目标**：选中插件模型且插件就绪时，请求路径能用它补充命中；broken（加载失败/崩溃/协议错误）严格阻断，超时与截断保留已扫描 span 并继续，不降级为“完全只用规则”。

**改动**：

- `privacy/plugin_models.rs` 增加进程管理：
  - 解析 launcher：绝对 command；相对且含分隔符的 command 必须在插件目录内（canonicalize + starts_with）；裸 command 走 PATH；`args + [weights]`；cwd 为插件目录；不经过 shell。
  - worker 线程 + 单进程；状态 `idle/loading/ready/error`；hello 加载超时（建议 120 秒，状态可查）；扫描使用请求剩余预算（正常 15s，behind 窗口 2s），超时杀进程并按 busy 返回每文本 `timed_out`。
  - 空闲 10 分钟卸载；进程退出/协议错误后进入冷却（建议 30 秒），冷却期内请求直接 `unavailable`，避免每个请求重启。
  - stderr 只保留有界尾部且不返回原文；请求错误统一为通用文本，避免插件把请求文本带进错误。
- 二进制协议：
  - 写入 `u32 count + (u32 len + bytes)`；读取 status/错误/每文本 spans；严格限制 count、len、label_len、span 数，校验 start/end 边界、UTF-8、score `[0,1]`。
  - 标签用 `models::mapped_kind`；未知标签丢弃；`min_score` 由宿主再次过滤。
- `privacy/mod.rs`：
  - `CompiledModel.name` 从 `&'static str` 改为 `String`；`rule_id` 用 `model:<selected_id>`。
  - `PrivacyRuntime` 的 detector 解析：`astrlink-guard` → 内置 store；`plugin:...` → 插件管理器；不可用 → `None` 并记录 `model_failed=unavailable`。
  - 复用请求级预算与跨请求缓存、规则优先/模型补充、actions/block 链路；batch 未命中的文本一次发送。
- 网关停止/设置切换时停止插件进程；`ProxyGatewayState` 与运行时共享同一个插件管理器（或由运行时持有、命令查询运行态；二选一，优先共享，避免双进程）。
- 前端状态轮询增加 `loading`；插件模型显示“加载中/就绪/不可用”，提供重试/刷新入口（可选）。

**测试**：

- 协议 codec：hello、成功帧、错误帧、截断帧、超大 count/len、非法 UTF-8 边界、未知标签、分数越界。
- 进程生命周期：用测试 stub launcher（建议独立 `[[bin]]` 或 `examples/` 小二进制，由测试构建/调用；也可把进程 I/O 抽成 trait 做注入测试）验证启动参数、cwd、hello 超时、扫描超时杀进程、崩溃冷却、空闲卸载。
- 集成：临时插件目录 + 临时 options + 假 provider，走真实 HTTP 请求，验证插件模型命中进入 `PrivacyDetail.hits`、`model_used`，规则优先/重叠、阈值、超时降级；真实插件不可用时规则仍生效。
- 修复现有模型测试对 `rule_id=model:astrlink-guard` 的断言，新增插件模型 ID 断言。

**验收**：真实插件 launcher 或 stub 能完成 hello+扫描；broken 失败严格阻断，timeout/truncated 保留 span 并继续；内置 AstrLink 行为一致。

**完成记录（M4b-1 + M4b-2，2026-12-04）**：

- M4b-1：`plugin_models.rs` 增加 launcher 解析（绝对路径、插件目录内相对路径经 canonicalize + starts_with、裸命令走 PATH；cwd 为插件目录，`args + [weights]`，不经 shell）、`PluginModelManager` 单进程生命周期（hello 180s、请求预算、超时杀进程、30s 冷却、空闲 10min 卸载、stderr 仅 8 KiB 内存尾部）、little-endian `pf-serve` codec（限长、UTF-8/边界/score 校验、错误消息丢弃）与 `PluginDetector` 适配；测试用 `rustc` 现场编译 std-only stub，覆盖成功、加载挂起/错误、请求挂起、崩溃/坏帧、stderr 不泄漏、空闲卸载、模型切换与 stop/restart。
- M4b-2：`PrivacyRuntime::new(Some(db), Some(paths))` 用 `paths.app_data_dir()` 创建唯一 manager，`PrivacyRequest` clone Arc；`PluginDetector` 接入 `model_spans_for_text`，命中 `rule_id=model:<完整 ID>`；预览与日志副本不持有 manager，预览在插件分支直接返回空、日志在扫描前跳过模型，二者永不启动进程；catalog 插件 `runtimeAvailable=manager.is_ready`；`ProxyGatewayManager::privacy_plugin_models()` 暴露运行态 manager 给目录命令；移除临时 dead_code allow，stub 编译抽到 `test_support`。
- 前端：插件模型 `runtimeAvailable=false` 改为 info 提示「按需启动、加载期间先走规则」，不误报「模型不可用」；中英文文案同步。
- 验收：`cargo test --lib privacy --jobs 2` 199 通过（2 ignored）、`cargo test --lib coding::proxy_gateway:: --jobs 2` 2097 通过（11 ignored）、`cargo check` 0、`pnpm exec tsc --noEmit` 0、`pnpm run test:web` 1329/1329、`pnpm run i18n:check` 0、`git diff --check` 0（仅既有 CRLF 提示）。真实 HTTP 端到端覆盖成功扫描与响应还原、`loaderror` 降级到规则、JSONL 不含原文、catalog ready/stop 切换、网关启动/停止 manager 生命周期。
- 遗留：首次请求需在 2 秒预算内拉起进程，超预算记录 `timeout` 但进程继续后台加载，后续请求可复用；`PluginModelManager::stop` 仅测试/显式释放调用（运行态关闭靠 `Drop`），保留最小 `dead_code` allow；未做预热命令。
- M4b-3（Review 修复）：插件 `minScore` 不再只校验而丢弃，目录返回 `minScore`，请求链路在用户未保存分数时使用插件声明值（缺省/0 → 0.5），保存分数优先；合法 `privacyModels` launcher 从 `unsupported_features` 移除，仅非法声明保留；WebSocket 完成轮次接入与 HTTP 相同的 `notify_masked` 入口。
- M4b-4（2026-12-06，工作包 B）：`ScanRequest`/worker 改为真正批量，`encode_scan_requests` 写 `u32 count + (u32 len + bytes)`，`decode_scan_responses` 按 count 分组返回；`PrivacyModelDispatcher` 统一内置/插件，删除 `PluginDetector`。请求先用一次 `scan_batch` 预取（最多 128 条），跨请求缓存 `privacy/model_cache.rs` 按完整 model id + 权重 revision（路径/长度/mtime）落到 `<privacy_models_dir>/plugins/found-*.bin`，每个文本完成即写缓存（含空结果），命中跳过 IPC。超时返回每文本 `timed_out` 并杀进程/冷却，但不阻断请求；单文本 >512 KiB 记 `truncated`，同样不阻断；协议错误/加载失败/崩溃仍为 `inference`/`load` 并阻断。空闲监控改为首次启动进程时才创建。

### M4c：Provider 级不脱敏与 attempt 级隐私（已完成，2026-12-04）

**目标**：provider 可标记 `skip_privacy`；实际 attempt 命中该 provider 时发送原文并跳过还原；观测/日志安全。

**完成记录**：

- 后端：`ProviderGatewayMeta.skip_privacy`（snake/camel 解析、默认 false）、`PrivacySkip{Provider,RouteTo}`、`DebugHttpResponse.privacy_skip`、`PrivacyDetail.provider_skipped`；HTTP 每个 attempt 按实际 provider 选择 `privacy`，成功/失败路径都携带跳过标记；`route_request_with_options` 仅在无跳过标记时还原；观测层排除 `privacy_skip` 的 fail-closed 误判、跳过请求不写 body/header、错误文本走 `redact_log_text`；WS 按 pinned provider 固定整条连接，skip 时不 prepare/不建 restorer/不还原，但每轮 `begin` 保留 block。
- 前端：共享 `providerSkipPrivacy/` 工具与折叠分区；Claude、Codex、Agent provider 经 `ProviderFormSections` 接入，Gemini CLI、Grok、Kimi、Claude Desktop 手动接入；官方渠道隐藏并强制关闭；`showSkipPrivacy` 默认 false，非网关 CLI 行为不变。
- 验收：`cargo test --lib privacy --jobs 2` 159 通过（2 ignored）、`cargo test --lib coding::proxy_gateway:: --jobs 2` 2046 通过（11 ignored）、`cargo check` 0、`pnpm exec tsc --noEmit` 0、`pnpm test` 1322/1322（5 个附加检查通过）、`pnpm run i18n:check` 0、`git diff --check` 0。
- 回归：`runtime/websocket/privacy_skip_tests.rs` 覆盖单 provider skip、skip+block、两种 failover 混用与 WS skip；`runtime/providers.rs` 覆盖 meta 解析/序列化；证据要求日志/详情/导出均无原文。

**改动**：

- `types.rs`/`providers.rs`：`skip_privacy` 解析/默认/测试；Control API 透传确认。
- `forward_to_upstream` attempt 循环：
  - 每个 attempt 按 `provider.meta.skip_privacy` 选择 `privacy`：skip 时传 `None`，否则传原 `privacy`。
  - 成功的 skip attempt 设置 `response.privacy_skip = Some(PrivacySkip::Provider(id))`，不设置 `response.privacy`。
  - masked attempt 保持现有 `privacy.prepare`/还原。
- `route_request_with_options` 的响应还原块：仅当 `response.privacy_skip.is_none()` 且 `privacy` 存在时还原/挂 `response.privacy`；否则保留原文并记录跳过标记。
- 观测层：
  - `privacy_unavailable` 增加 `&& response.privacy_skip.is_none()`。
  - `maybe_write_request_detail`：skip 请求不保存 body/headers；`PrivacyDetail` 带 `provider_skipped`；错误消息用 `context.privacy.redact_log_text`；通知不发送（没有 mask）。
- WebSocket：`runtime/websocket.rs` 的 `privacy.prepare` 按实际 provider 的 `skip_privacy` 过滤；跳过轮次不创建 restorer，响应不还原；同样设置跳过标记/日志省略。若首版只做 HTTP，必须在文档和 UI 明确标注 WS 限制，不能静默保留脱敏。
- 前端 provider 表单：
  - 新增共享 `skipPrivacy` 工具/复选框，放在各 gateway provider 表单的高级/隐私区；保存到 `meta.skipPrivacy`。
  - 覆盖 `Claude`、`Claude Desktop`、`Codex`、`Gemini CLI`、`Grok`、`Kimi` 及 agent provider（若支持自定义 provider meta）。
  - 文案明确：开启后该 provider 会收到原文，日志详情不保存正文；block 仍按第 7 节决策执行。
- 设置/文档：`docs/gateway-data-redaction.md` 增加 provider 例外语义与日志边界。

**测试**：

- provider meta snake/camel 解析、默认 false、Control API round-trip。
- HTTP 单 provider skip：发送原文、响应不还原、detail `provider_skipped`、JSONL 无 body/header/original。
- failover 混用：masked→skip 成功、skip→masked 成功、skip 失败后 masked 成功；最终 `response.privacy`/`privacy_skip` 只反映成功 attempt。
- block + skip 的行为（按决策）。
- WS skip 轮次（若包含）。
- 前端表单序列化/`tsc`/i18n。

**验收**：skip 请求不被观测层误判 fail-closed；日志/导出/数据库均无原文；非 skip 请求行为不变。

### M4d：`route_to` 预扫描与模型改写（已完成，2026-12-04）

**目标**：当脱敏确实会改变请求时，把请求改投到用户配置的目标模型；只有目标所有可能路由都不脱敏才执行，否则保持原路由并正常脱敏。

**改动**：

- `PrivacySettings.route_to` 设置/校验/UI（数据脱敏设置中的“路由例外”输入/选择）。
- `PrivacyRequest::scan_for_route_to(body)`：
  - 遍历与 `redact_text` 相同的业务对象/credential 边界，跑规则、词、known-values，并在模型启用时使用**同一 `model_cache`**运行模型；不写 mapping、不生成 token、不记录生产 hits。
  - 返回 `{mask_hits, warn_hits, blocked}`；只有 `mask_hits > 0` 才触发 route_to；`block` 仍优先失败。
  - allowlist 保护的命中不计入；warn-only 不触发（原值本来就会发上游）。
- 目标解析（建议保守）：
  - 只对标准 CLI HTTP 路由生效，不对 agent/plugin 路由生效；`provider_override_id`（连通性测试）不生效。
  - 用与 `forward_to_upstream` 相同的候选加载逻辑，要求**目标模型所有可能尝试的 provider** 都 `skip_privacy=true`；聚合模式解析到目标 site 后同样要求该 site 全部 skip；任一候选不 skip/加载失败 → 不路由。
  - 目标模型无法解析、请求体/路径无法安全改写 → 不路由，保持脱敏。
- 模型改写 helper：
  - JSON body：解析 object，设置 `model` 字段并序列化；保留其他字段。
  - Gemini native：同时改写 path 的 `:model` 段和 body（若存在）。
  - 其他协议按现有 `extract_requested_model` 支持的形态处理；不支持则放弃 route_to。
  - 改写后重新走正常 `forward_to_upstream`，由目标模型选择 provider。
- 观测：
  - `response.privacy_skip = Some(PrivacySkip::RouteTo(model))`；`PrivacyDetail.route_to` + 命中元数据；不还原响应。
  - 日志详情不保存 body/headers；错误摘要规则脱敏；通知不发（没有 mask）。
- 前端请求详情展示“已改路由到 X，未脱敏”；`GatewayRequestPrivacyBlock` 支持 `route_to` 状态，不显示“显示原值”（原值未脱敏，不需要 reveal）。
- 文档：明确 route_to 的触发条件、目标安全要求、日志边界、WS/agent 路由限制。

**测试**：

- 扫描：规则/词/known/model 命中、allowlist、warn-only、block、重叠优先级；模型缓存复用（扫描后实际脱敏不再重复推理）。
- 改写：OpenAI Chat/Responses、Anthropic、Gemini path+body、不可解析 body、agent/plugin 路由拒绝。
- 目标解析：全部 skip 才路由；部分 skip/无候选/加载失败不路由；聚合 site；provider override 不路由。
- 端到端：命中 + 安全目标 → 目标 provider 收到原文、客户端拿到原文、detail `route_to`、日志无原文；命中 + 不安全目标 → 原 provider 收到占位符、响应还原；无命中 → 不改路由。
- block 优先级、warn-only 不触发、旧配置零迁移。

**验收**：route_to 只在“会 mask + 目标全 skip”时生效；任何不确定都回到正常脱敏；日志/导出/数据库无原文。

**完成记录（2026-12-04）**：

- 设置/编译：`CompiledPolicy.route_to`；trim、空串→None、控制字符/超长拒绝（`privacy_route_to_invalid`）；`update_settings` 写入前规范化，隐私关闭时提交该字段也校验；旧记录零迁移。
- 预扫描：`PrivacyRequest::route_to_would_mask` 复用 `payload::transform`/`select_matches`，只统计 mask 命中；warn-only、block、allowlist 不触发；known-values 与 signed block 的 remap 计入；不写 mapping/hits/detail，复用 `model_cache`，后续正式脱敏不重复推理。
- 路由：`apply_route_to` 仅对非 agent、非 plugin、无 `provider_override_id` 的标准 HTTP 路由；目标安全判定复用候选加载与聚合解析，要求所有候选 `skip_privacy`，model router/解析失败/任一不 skip 均回退；JSON body 改写 `model`，Gemini/Antigravity 改写 `forwarded_path` 的 model 段，并用 `extract_requested_model` 复核；生效后 `privacy=None` 转发，响应无条件标记 `PrivacySkip::RouteTo`。
- 观测/前端：`PrivacyDetail.route_to`；skip 请求不保存 body/headers、错误摘要规则脱敏；设置页新增「命中脱敏时改用」输入并随草稿保存；请求详情对 route_to 显示「已改路由到 X，未脱敏」，不显示命中列表/原值入口。
- 验收：`cargo test --lib privacy --jobs 2` 208 通过（2 ignored）、`cargo test --lib coding::proxy_gateway:: --jobs 2` 2118 通过（11 ignored）、`cargo check` 0、`pnpm exec tsc --noEmit` 0、`pnpm run test:web` 1331/1331、`pnpm run i18n:check` 0、`git diff --check` 0。真实 HTTP 端到端覆盖安全目标原文直发/不还原、部分候选不 skip 时回退、无命中/warn-only 不改路由、block 优先；upstream 单测覆盖三种 JSON 协议与 Gemini 路径/body 改写、聚合与 router 安全判定。
- 遗留：首版 WS/agent/plugin 路由不适用；Gemini body 含 `[1m]` 等无法复核的形态或路径已等于目标时按“不确定即回退”处理，不路由；model router 目标一律视为不安全。
- Review 修复：请求详情新增 `provider_skipped` 专用摘要与展示条件；WebSocket 完成轮次接入与 HTTP 相同的通知入口；插件 `minScore` 默认值、合法 `privacyModels` 的 unsupported 提示与相关文档冲突一并修正（详见 M4b-3）。

## 5. 安全边界与失败语义

1. 插件 launcher/权重路径只来自安装记录和插件 options；禁止前端命令参数、禁止 shell、相对 launcher 必须落在插件目录内。
2. 插件进程错误不携带请求文本；stderr 不进入请求错误/日志；状态只显示通用原因。
3. 插件模型 broken（加载失败/崩溃/协议错误）严格阻断请求，不放行本该遮罩的原文；超时/截断保留已扫描 span、由规则覆盖其余文本后继续。
4. `skip_privacy`/`route_to` 是有意跳过：必须用 `privacy_skip` 标记，观测层不能把它们判成 fail-closed；但日志详情不保存原文，只保存元数据。
5. `route_to` 目标必须“所有可能路由都 skip”；任一不确定（候选加载失败、模型无法解析、改写失败、部分 provider skip）一律不路由。
6. block 的优先级需要明确（见第 7 节）；未确认前建议 block 始终优先，避免“为了走本地模型绕过拦截”。
7. 旧配置零迁移；未启用新能力时请求/日志/统计行为不变。

## 6. 测试与验收总则

每个阶段独立执行：

- `cd tauri && cargo test --lib privacy --jobs 2`
- `cargo test --lib coding::proxy_gateway:: --jobs 2`
- `cargo check`
- `pnpm exec tsc --noEmit`
- `pnpm test`
- `pnpm run i18n:check`
- `git diff --check`

新增回归必须覆盖：失败关闭、日志不落原文、旧 JSON 默认值、模型/插件不可用降级、attempt 混用、route_to 安全解析。真实插件 launcher 测试可用 stub；不能只测纯函数。

## 7. 风险与已确认决策

| # | 决策 | 建议 | 影响 |
|---|---|---|---|
| 1 | `skip_privacy` 是否绕过 block？ | **不绕过**：block 仍在 `begin` 失败；skip 只跳过 mask/还原。理由：`begin` 在 provider 选择前执行，block 是“绝不发送”的硬策略；绕过会引入“换 provider 即可发原文”的风险。 | 与 Magpie “整单原样发本地”不完全一致，但更安全、改动小 |
| 2 | `route_to` 触发是否包含模型命中？ | **包含**：扫描复用请求的模型缓存；否则模型识别出的 PII 不会改路由，与 Magpie 不一致。 | 扫描会多一次模型预算；缓存可避免实际脱敏重复推理 |
| 3 | 插件模型加载策略 | **后台懒加载 + 2 秒请求预算**：进程加载可继续，请求先超时降级；目录/状态显示 loading；可选“预热”按钮/命令。 | 首次使用可能前几个请求走规则；不会阻塞请求 |
| 4 | Provider skip 的 UI 入口 | **共享复选框组件，插入各 gateway provider 表单高级区**；后端/Control API 先可用。 | 需要改约 6–8 个表单；比新建跨 CLI provider 列表简单 |
| 5 | `route_to` 目标安全判定 | **保守**：目标模型所有候选 provider 都 `skip_privacy` 才路由；只支持标准 HTTP 路由；WS/agent 首版不路由。 | 可能比 Magpie 少一些可用场景，但不会把原文发给未标记的 provider |
| 6 | 跳过请求的日志 | **省略 body/headers**，只存命中元数据/目标/provider；错误摘要规则脱敏。 | 失去跳过请求的正文对比，但不落原文 |
| 7 | 插件模型标签 | 只映射 Magpie 的 6 类；`url/ip_address/private_date` 与未知标签丢弃。 | 与内置模型一致，避免插件自定义 kind 打乱 actions |
| 8 | 模型 ID 格式 | 不透明 `plugin:<plugin_id>:<model_id>`；目录精确匹配，不解析。 | 避免插件 id 含冒号/斜杠的歧义 |
| 9 | 插件模型加载/扫描测试 | 协议 codec 单测 + 进程 trait 注入 + 一个小 stub launcher（独立 bin/example）；不依赖真实大模型。 | 需要少量测试基础设施，但不引入运行时依赖 |

第 1、2、4、5 项已于 2026-12-04 确认采用建议；其余按建议执行。

## 8. 建议顺序与工作量

1. **M4c 后端 + M4a** 可并行：M4c 只动 provider 元数据/attempt/观测，M4a 只动插件目录/设置/前端模型分区，文件冲突小。
2. 然后 **M4b**（插件进程/推理），依赖 M4a。
3. 最后 **M4d**（route_to），依赖 M4c 的 skip 标记与目标解析。
4. 每个阶段结束更新 `docs/gateway-data-redaction.md`、`docs/gateway-privacy-magpie-alignment-plan.md` 与相关 AGENTS.md；不 commit/push，除非用户明确要求。

粗略工作量：M4a 中；M4b 大；M4c 中到大（含表单）；M4d 大。建议每阶段单独派发、单独验收，不合并成一次大改动。
