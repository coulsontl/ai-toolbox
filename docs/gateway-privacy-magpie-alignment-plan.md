# Gateway 数据脱敏与 Magpie 对齐方案

状态：M1（规则与策略层）与 M1.5（保留密钥格式）已实现并验收；M2（本地模型 AstrLink Guard）阶段 1（运行时）、阶段 2（设置与请求链路）、阶段 3（状态/下载命令与前端）均已完成；M3a（个人信息格式内置规则）与 M3b（请求详情命中列表与仅内存原值对照）已完成；M4a（插件模型目录与选择）、M4b（插件模型进程与 pf-serve 推理）、M4c（Provider 级不脱敏与 attempt 级隐私）与 M4d（route_to 预扫描与模型改写）均已完成并验收。方案与里程碑调整记录在 §6。

## 1. 目标

把 Gateway → 设置 → 数据脱敏从「规则 + 占位符 + 还原」扩展为与 Magpie 当前设置页等价的能力集合。已在 `docs/gateway-data-redaction.md` 中实现的链路保持不变：请求侧确定性占位符、响应侧还原、JSON/SSE/WS/协议转换、fail-closed 观测、进程内无原文落盘。

对齐范围按 Magpie 设置页的三段组织：

### 1.1 怎么找

| Magpie 能力 | 本方案落点 |
|---|---|
| 用本地模型查找（AstrLink Guard / Privacy Filter / 插件模型） | 新增 `privacy_models` 模块：模型注册表、下载/校验、懒加载、推理、阈值、模型目录；先内置 AstrLink Guard，再接入插件 `privacyModels` |
| 置信度阈值 | 每个模型独立阈值，存入 `PrivacySettings.model_scores` |
| 规则（始终开着） | 现有内置规则保留；新增个人信息格式规则类别 |
| 高级 → 模型文件夹 | 模型目录设置 + 迁移命令（复制、校验、再删旧目录） |

### 1.2 要遮什么

| Magpie 能力 | 本方案落点 |
|---|---|
| 脱敏记录 | 请求详情增加命中条目（类型、来源、占位符、长度、预览）；M1 不做原值对照，M3 增加仅内存的对照视图 |
| 脱敏密钥 | 现有 `credentials`/`private_keys`/`passwords`/`connection_strings`，拆出稳定 kind |
| 保留密钥格式 | `PrivacySettings.keep_key_shape`；只对 API_KEY 启用，占位符写成 `sk-__AITB_PRIV_<hex>__` 形态 |
| 脱敏个人信息 | 新增格式类内置规则：手机号、身份证、银行卡、SSN、护照、IBAN、生日、MAC、序列号、用户名、主机名、bucket；姓名/地址依赖本地模型 |
| 脱敏词 | 新增 `words/words_any_case/words_whole`，编译为 `TERM` 规则 |
| 脱敏词不区分大小写 | 同上，大小写不敏感构建正则 |
| 仅完整单词匹配 | 同上，按 Unicode 单词边界校验 |
| 命中脱敏时改用 | `PrivacySettings.route_to`；请求预扫描命中后改走目标模型，并跳过该次脱敏 |
| 不脱敏的供应商 | `ProviderGatewayMeta.skip_privacy`；按实际尝试的 provider 决定是否脱敏 |
| 自定义脱敏规则（前缀/正则） | 现有 literal/regex 增加 `prefix` 类型与 `kind` 标签；保留导入/复制 |
| 导入 / 复制 | 前端文本工具，不新增存储语义 |

### 1.3 发现敏感值时

| Magpie 能力 | 本方案落点 |
|---|---|
| 脱敏提醒 | `PrivacySettings.notify_masked`；命中时发系统通知 |
| 每类 脱敏 / 提醒 / 拦截 | `PrivacySettings.actions: kind -> mask/warn/block`；warn 放行并记录，block 返回协议对应 4xx |
| 从不脱敏 | 现有 `allowlist`，补导入/复制；语义保持精确整值、大小写不敏感 |

### 1.4 试一试

现有本地预览保留，并增加每个命中的类型/来源/动作；不保存测试文本，预览始终只运行规则、不调用模型。

## 2. 非目标与安全边界

- 不改变「只覆盖经过本机网关的请求」这一边界；不修改 CLI 原始文件。
- 原值不落库、不落日志；warn/记录只保存类型、长度、首尾预览和占位符。
- 本地模型不可用、下载失败、推理超时：降级为规则结果，不把原文发出去；规则本身仍按现有 fail-closed 语义工作。
- 插件模型只允许包清单声明 launcher + 插件 options 声明绝对权重路径；宿主不下载插件权重，不信任前端传入路径。
- 保留密钥格式不能破坏确定性：同一原值仍生成同一 token；外层前缀只来自原值本身且经过白名单字符校验。

## 3. 数据模型

### 3.1 `PrivacySettings` 扩展（`privacy/config.rs`）

新增字段全部 `#[serde(default)]`，旧记录零迁移：

```rust
pub struct PrivacySettings {
    pub enabled: bool,
    pub rules: PrivacyRules,
    pub actions: BTreeMap<String, PrivacyAction>, // kind -> mask/warn/block
    pub words: Vec<String>,
    pub words_any_case: bool,
    pub words_whole: bool,
    pub keep_key_shape: bool,
    pub notify_masked: bool,
    pub route_to: Option<String>,
    pub model: PrivacyModelSettings,
    pub model_scores: BTreeMap<String, f64>,
    pub model_dir: Option<String>,
}

pub struct PrivacyModelSettings {
    pub enabled: bool,
    pub name: Option<String>, // "astrlink-guard" / "privacy-filter" / "plugin:..."
    pub plugin_models: BTreeMap<String, PluginPrivacyModelRef>,
}

pub enum PrivacyAction { Mask, Warn, Block }
```

`PrivacyRules.builtins` 保留现有 6 个 ID；新增 `phone`、`id_card`、`bank_card`、`ssn`、`passport`、`iban`、`birthday`、`mac`、`serial`、`username`、`hostname`、`bucket`。`PrivacyCustomRule` 的既有 `kind` 字段继续表示匹配方式（literal/regex/prefix），新增 `value_kind: String`（默认 `CUSTOM`）表示命中类别，避免两个语义混用。

### 3.2 命中记录

`PrivacyDetail` 增加：

```rust
pub hits: Vec<PrivacyHit>,       // 上限 200，超出只计数
pub warned_values: usize,
pub blocked: bool,
pub model_used: Option<String>,
pub model_failed: Option<String>,

pub struct PrivacyHit {
    pub placeholder: String,
    pub kind: String,
    pub rule_id: String,
    pub by: String,              // rule / word / model / known
    pub preview: String,         // 首 4 + 尾 2，中间省略
    pub original_len: usize,
}
```

`PrivacyRequest` 在生成 token 时同步记录 hits；warn 分支只记录、不生成映射。

### 3.3 Provider 元数据

`ProviderGatewayMeta` 增加 `#[serde(default)] pub skip_privacy: bool`。读写路径沿用 `provider_meta_from_record` 与普通 settings 保存；Control API 的 provider DTO 同步暴露。

## 4. 后端模块与接线

### 4.1 规则层

`privacy/mod.rs`：

- `CompiledRule` 增加 `kind: String`。
- `credentials` 拆成 `API_KEY`（各前缀）与 `TOKEN`（JWT、Authorization、Cookie）两组；`connection_strings` 记为 `SECRET`；`private_keys` 为 `PRIVATE_KEY`；`passwords` 为 `PASSWORD`。
- `words` 编译为 literal 规则，`words_any_case` 决定 `(?i)`，`words_whole` 要求匹配区间前后不是 Unicode word character；空词、超长词拒绝。
- `prefix` 自定义规则编译为 `regex::escape(prefix)` 前缀匹配（`\A`），优先于普通 literal。
- 动作判定在 `matches()` 产出的 span 上按 kind 查询 `actions`；`block` 汇总后由 `begin()` 返回 `privacy_request_blocked`，按客户端协议输出错误；`warn` 从 selected spans 中移除并计数。
- 模型 span 合并：规则 span 优先；模型 span 需通过阈值与后置过滤，按区间去重。

### 4.2 预扫描与路由例外

新增 `CompiledPolicy::scan(body, source_protocol) -> ScanResult { hit, kinds }`，复用 payload 遍历，不做替换。

`route_request_with_options`：

1. `request_skips_privacy` 仍先短路。
2. 若 `route_to` 非空，在 `privacy.begin` 前调用 `scan`；命中且能解析目标模型/provider（目标 provider 全部标记 `skip_privacy`）时：
   - 用现有请求模型改写工具把客户端协议 body 的 model 改为 `route_to`；
   - 本次请求标记 `unredacted`，不创建映射；
   - 记录 `privacy.route_to_applied`。
3. 解析失败或目标不可用：保持原模型与正常脱敏，记录诊断，不静默放行原文。

`send_upstream_request` 的每个 attempt 按 `upstream.meta.skip_privacy` 决定是否传入 `privacy`。响应侧只在实际使用隐私的 attempt 上设置/还原 `response.privacy`；failover 混用两类 provider 时以最终成功 attempt 为准。

### 4.3 本地模型

新增 `tauri/src/coding/proxy_gateway/privacy/models/`：

- `mod.rs`：`PrivacyModelManager`（全局单例、模型注册表、懒加载、空闲卸载、失败退避、阈值）。
- `detector.rs`：`PrivacyDetector` trait，`scan(texts) -> Vec<Vec<Span>>`。
- `astrlink.rs`：AstrLink Guard 下载、sha256 校验、缓存目录、`ort` session、tokenizer。
- `plugin.rs`：插件 launcher 管理，按 pf-serve stdin/stdout 协议调用。
- `filter.rs`：模型 span 后置过滤（阈值、短值、纯数字、路径、占位符、白名单）。

技术选型：

- `ort`（ONNX Runtime Rust binding）+ `tokenizers`。本机已完成可行性验证：`ort = { default-features = false, features = ["std", "load-dynamic", "api-31"] }` 配合官方 ONNX Runtime 1.31.0 动态库可以加载模型并得到与 Python `onnxruntime` 完全一致的 span；默认的静态库在 MSVC 14.42 下会因 ONNX Runtime 预编译库使用更新 STL 符号而链接失败，因此必须走 `load-dynamic`，并且只能用 `ort::init_from(<我们提供的绝对路径>)`，不能调用 `ort::init()`（会命中系统 PATH 上版本不兼容的 `onnxruntime.dll`）。Windows DLL 约 17 MB，后续决定随包内嵌或首用下载；macOS/Linux 需各自平台库。
- Windows x64 的官方 `onnxruntime.dll`（17,253,176 B，sha256 `0c42dc4e…1cf4c`）已放入 `tauri/resources/onnxruntime/`，由 `include_bytes!` 编译期嵌入并在首次加载时写到模型目录，避免打包资源路径和运行时下载两条失败路径；macOS/Linux 运行时库尚未随包，缺失时状态显示 runtime unavailable 并降级到规则脱敏。
- 只启用 CPU EP，首版不做 CoreML/NPU；模型 37 MB，进程内加载，空闲 10 分钟卸载。
- 模型文件放 `<cache>/privacy-models/astrlink-guard/`（阶段 1 的 `PrivacyModelStore` 由调用方给根目录；版本化子目录待多模型时再加），可由 `model_dir` 覆盖；迁移命令先复制、校验 sha、再删旧目录。
- 推理在 `spawn_blocking` 中执行，请求最多等待 `model_timeout_ms`（默认 2000），超时只用规则结果；模型失败计数并退避，不阻断请求。
- 下载 URL、sha256、文件名固定在代码中；不接受用户或插件提供的下载地址。

已验证的模型事实（revision `7216b6a3b897ef903d4b1ba367ae6fb95b0fa5e4`，v0.1.3）：

- 文件：`model_int8.onnx`（330,781 B，sha256 `0a070d31…832a`）、`model_int8.onnx_data`（37,124,608 B，sha256 `0ba34216…0067`）、`tokenizer.json`（1,502,881 B，sha256 `0cf3b235…fef4`）；外部权重必须与 `model_int8.onnx` 同目录同名。
- 输入：`input_ids`、`attention_mask`、`token_type_ids`，均为 int64 `[batch, sequence]`；输出 `logits` float32 `[batch, sequence, 21]`。
- tokenizer：XLM-R Unigram，`<s>`=0、`</s>`=2；`tokenizers` crate 的 offsets 与 Magpie/Go 实现一致。窗口 510 token（`maxPos-2`），重叠 128，BIO 标签 21 个；span 分数取窗口内 token 概率最小值。
- 本机 363 token 窗口推理约 12–15 ms（CPU）；样例文本可稳定识别手机号、邮箱、姓名、地址、生日、IP、URL、常见密钥。
- 标签映射对齐 Magpie：`private_person → PRIVATE_PERSON`、`private_address → PRIVATE_ADDRESS`、`phone → PHONE`、`email → EMAIL`、`account/payment_card → ACCOUNT`、`common_secret → SECRET`；`url`、`ip_address`、`private_date` 不从模型输出（与 Magpie 一致，交给规则/个人信息类别处理）。

模型 span 与规则 span 的合并只发生在业务文本节点；协议身份、schema 控制字段、媒体、签名块沿用现有遍历边界。

### 4.4 插件模型（`magpie.privacyModels`）

- 安装解析：读取 `package.json` 的 `magpie.privacyModels { command, args }`，写入 `InstalledPluginRecord.contributions`；只允许字符串 command 与字符串数组 args。
- 模型列表：插件 options 的 `models: [{ id, name, path, revision?, minScore? }]`，校验 id 格式、唯一性、绝对路径、阈值范围；非法项使该插件整组不注册并记录，不阻断整包。`minScore` 是插件声明的默认阈值（缺省/0 为 0.5），用户未保存 `model_scores` 时生效，保存的分数优先。
- 运行时：插件启用时注册为 `plugin:<plugin_id>:<model_id>`；首次需要时启动 launcher（cwd 为插件目录，追加权重路径），首行必须是 `{device,gpu,ms,error}` JSON；随后按 pf-serve 协议收发。空闲退出、失败退避、进程崩溃不重启主进程。
- 安全：只使用包清单声明的 launcher 与 options 声明的权重路径；不执行前端传入的命令；合法 `privacyModels` launcher 已接入并从 `contributions.unsupported_features` 移除，非空但无法解析成 launcher 的声明仍保留提示。

### 4.5 通知

引入 `tauri-plugin-notification`（或复用现有 Tauri 能力），`notify_masked` 开启且本次命中 mask/warn 时发一条聚合通知，内容只含数量和类型，不含原值。通知失败只记日志。

## 5. 前端

- `GatewayPrivacyRulesModal` 改为分区式设置页（可用现有 Modal 内的 Tabs）：
  - 怎么找：本地模型开关、模型选择、阈值、模型目录。
  - 要遮什么：密钥大类、个人信息类别、词表、自定义规则、脱敏词匹配选项、路由例外、供应商例外入口。
  - 发现敏感值时：每类动作三态、脱敏提醒。
  - 记录：命中列表（M3 增加对照）。
  - 试一试：保留现有预览，增加类型/来源/动作。
- `web/services/gatewayPrivacyApi.ts` 扩展类型与新命令。
- 所有新文案走 `scripts/i18n-keys.mjs`，中英文同步。
- UI 遵循 `DESIGN.md`；新增 section 不引入局部色板。

## 6. 里程碑

### M1：规则与策略层（已完成）

- `PrivacySettings` 扩展：actions、words、words_any_case、words_whole、notify_masked。
- kind 拆分、prefix 规则、词表、动作三态、命中记录、通知、导入/复制。
- 前端对应分区与 i18n。
- 验证：规则单测（动作、词表、前缀、kind 映射）、预览、通知失败、旧配置零迁移；`cargo test --lib privacy`、`cargo test --lib coding::proxy_gateway::`、`pnpm test`、`pnpm exec tsc --noEmit`。
- 验收结果：隐私测试 95、网关测试 1978、`cargo check` 0、`tsc` 0、`pnpm test` 0、`i18n:check` 0。已知遗留：block 在网关实时请求日志里没有命中详情，观测层按 fail-closed 省略正文；预览命令与通知不影响该结论。

### M1.5：保留密钥格式

- `PrivacySettings.keep_key_shape`，默认关闭；只作用于 `API_KEY`。
- 从原值识别固定前缀（`sk-`、`sk-proj-`、`github_pat_`、`AKIA` 等），输出 `<前缀>__AITB_PRIV_<hex>__`；未识别前缀时退回普通占位符。
- 恢复映射只把 `__AITB_PRIV_<hex>__` 还原为去掉前缀后的原值，前缀留在响应文本中，因此普通/流式还原都不需要向前回看；完整原值仍在 known-values LRU 中，用于后续轮次、日志和整流重建。
- 已经发出过的 token 形态在进程生命周期内保持不变（先普通后开 shape 不会改写旧 token）；切换后新值才使用新形态。
- 验证：普通/流式往返、前缀白名单、旧配置零迁移、关掉开关后 token 恢复普通形态、known-value 轮次和日志不泄漏原文。
- 验收结果：隐私测试 103、网关测试 1986（9 ignored）、`cargo check` 0、`tsc` 0、`pnpm test` 1315、`i18n:check` 0；日志在最终输出处剥离已知 head，裸 `sk-` 前缀也有独立回归。遗留：无法识别为 known head 的自定义前缀仍可能留在脱敏日志副本中，但不影响占位符与还原。

### M2：本地模型 AstrLink Guard

- `ort` + `tokenizers` 接入、模型下载/校验/缓存、阈值、模型 span 合并、超时降级、设置 UI。
- 验证：模型文件校验失败、下载中断、推理超时、阈值边界、规则+模型合并、真实 HTTP 往返（模型可用与不可用两态）；跨平台构建至少 Windows x64 + macOS arm64 + Linux x64。

#### M2 阶段 1：运行时模块（已完成，2026-12-04）

- 新增 `tauri/src/coding/proxy_gateway/privacy/models.rs`：固定 revision/大小/sha256 下载、`.part` 原子落盘、单飞与进度状态；Windows `include_bytes!` 内嵌 ONNX Runtime 1.31.0 DLL，只用 `ort::init_from(绝对路径)`；tokenizer + session 懒加载、独立 worker、2 秒预算、空闲 10 分钟卸载；510 内容 token / 128 重叠窗口、BIO 解码保留原始 kind、跨窗口合并、Magpie kind 映射。
- 接线范围仅 `privacy/mod.rs` 的 `pub(crate) mod models;` 与 `paths.rs::privacy_models_dir()`；未接设置、命令、前端或 `begin`。
- 验收：`privacy` 测试 114（基线 103 + 新 11）、网关 1997（基线 1986 + 新 11，10 ignored）、`cargo check` 0、rustfmt/`git diff --check` 0。真实推理命中张伟/手机号/邮箱/地址；移走本地 37 MB 权重后从 Hugging Face 真实下载并通过 sha256；删除 runtime 目录后内嵌 DLL 从零提取（sha256 `0c42dc4e…1cf4c`）并推理成功。
- 遗留：下载未做连接超时/断点续传；模型目录的版本化子目录由阶段 2 决定；`#![allow(dead_code)]` 待接线后移除。

#### M2 阶段 2：设置与请求链路（已完成，2026-12-04）

- `PrivacySettings` 新增 `model { enabled, name }` 与 `model_scores`；`PrivacySettingsUpdate` 部分更新；旧记录零迁移。未知模型名/分数越界（含 NaN）在编译期拒绝，默认阈值 0.8，下限 0.5。
- 请求路径新增 `ModelDetector` 抽象、每请求 2 秒预算与按文本缓存（128 条 / 单条 512 KiB）；扫描在 `state`/`mappings` 锁外执行，多线程 tokio 下用 `block_in_place`。规则/词表先选，模型 span 只填充规则、已有占位符、白名单未覆盖的区间；known-values 扫描使用最终占用区间。
- 模型 kind 走同一 `actions` 表；block 在 `begin` 预扫描阶段 fail-closed；日志副本与 credential 字段不调用模型；模型缺失/失败/超时只写 `detail.model_failed` 并降级。`PrivacyDetail` 新增 `model_used`/`model_failed`。
- 验收：`privacy` 127 通过（基线 114 + 新 13，2 ignored）、网关 2010 通过（基线 1997 + 新 13，11 ignored）、`cargo check` 0、rustfmt/`git diff --check` 0。另加 `#[ignore]` 真实模型请求链路回归：姓名/手机/邮箱三类 span 全部由 `astrlink-guard` 遮罩，`model_used=astrlink-guard`。
- 遗留：预览本阶段仍只跑规则；模型下载/状态命令与前端在阶段 3；`PrivacyRuntime` 每次构造自己的 store，阶段 3 改成与网关状态共享。

#### M2 阶段 3a：状态/下载命令（已完成，2026-12-04）

- `ProxyGatewayState` 增加管理用 `PrivacyModelStore`（根目录 `<app-data>/proxy-gateway/privacy-models/astrlink-guard`），网关停止时也可下载/查询；新增 `proxy_gateway_get_privacy_model_status` 与 `proxy_gateway_download_privacy_model` 并注册到 invoke handler。请求链路仍使用同目录的懒加载扫描 store，下载完成后下一次请求即可用。
- `PrivacyModelStatus`/`PrivacyModelState` 改为可序列化的公开 DTO；移除阶段 1 的 `#![allow(dead_code)]` 与未使用的便捷 `scan` 方法，`cargo check` 无警告。
- 验收：`privacy` 128 通过（2 ignored）、网关 2011 通过（11 ignored）、`cargo check` 0、`git diff --check` 0；新增状态共享单测。
- 遗留：前端模型分区（阶段 3b，已完成）；预览仍不调用模型。

#### M2 阶段 3b：前端本地模型分区（已完成，2026-12-04）

- `gatewayPrivacyApi.ts` 增加 `model`/`model_scores` 设置类型、camelCase 状态 DTO、`getGatewayPrivacyModelStatus`/`downloadGatewayPrivacyModel` 包装；`GatewayPrivacyPolicyDraft` 同步携带模型字段并在保存时随草稿一次提交。
- 设置弹窗在「内置规则」后新增「本地模型」分区：内置 AstrLink Guard 名称与内置标签、启用开关、absent/downloading/ready/error 状态、下载/重试按钮、500ms 轮询进度与 MB 文本、0.5–1.0 阈值滑块、运行时不可用/启用但未就绪/下载失败提示，并明确本地测试只跑规则。打开时若已有下载在途会继续轮询；组件卸载、下载结束或状态离开 downloading 时清理定时器。
- 夹具、draft 单测与浏览器检查脚本同步更新；`web/features/coding/gateway/AGENTS.md` 补充模型分区约束。
- 验收：`pnpm exec tsc --noEmit` 0、`pnpm test` 1316/1316（5 个子检查全部通过）、`pnpm run i18n:check` 0、`git diff --check` 0。审查后修正模型名展示（显示 AstrLink Guard 而非内部 ID）并补充持久化 `status.error` 提示。浏览器夹具用仓库历史中的临时入口实际执行 41 项检查全部通过（含模型分区的未下载、名称、启用、下载失败重试、下载就绪 5 项），跑完已删除临时入口与产物；仓库当前仍没有常驻的 `pnpm` 浏览器入口。
- 遗留：真实 37 MB 下载与进度刷新未实测（夹具使用模拟状态）；预览仍只跑规则。

### M3：记录对照与个人信息类别

#### M3a：个人信息格式内置规则（已完成，2026-12-04）

- 新增 `tauri/src/coding/proxy_gateway/privacy/personal.rs` 与 `RuleFilter` 的 12 个变体；`CompiledPolicy::compile` 对未知 builtin 回退到 `personal::builtin_rules`，规则仍走统一优先级、重叠与动作链路。
- 新增 12 个 builtin：`phone`/PHONE、`id_card`/ID_CARD、`bank_card`/BANK_CARD、`ssn`/SSN、`passport`/PASSPORT、`iban`/IBAN、`birthday`/BIRTHDAY、`mac`/MAC、`serial`/SERIAL、`username`/USERNAME、`hostname`/HOSTNAME、`bucket`/BUCKET。全部默认关闭，`PrivacyRules::default` 不变，旧策略行为不受影响。
- 过滤策略：手机号按字段词/ID 词/计数单位/路径段/ASCII 边界排除；身份证校验出生日期与 GB 11643 校验码；银行卡 Luhn；SSN 号段黑名单；护照至少 5 位数字；IBAN 国家长度 + mod 97；生日要求真实且早于一年前；MAC 排除全零/广播/文档示例/重复组；序列号至少 6 位且含数字；用户名/主机名排除共享目录、服务账户、公共主机、代码对象；bucket 覆盖 scheme、虚拟主机与路径式 URL。IBAN 与 bucket 的边界放在捕获组外，紧邻中文也能识别。
- 前端内置规则分区新增「个人信息」分组和 12 个开关；`KIND_SOURCES`、`privacyKindLabel`、中英文 `gateway.privacy.kinds.*` 与 `builtins.*` 同步；浏览器夹具新增手机号开关保存断言。
- 验收：`cargo test --lib privacy --jobs 2` 143 通过（2 ignored）、`cargo test --lib coding::proxy_gateway:: --jobs 2` 2026 通过（11 ignored）、`cargo check` 0、`pnpm exec tsc --noEmit` 0、`pnpm test` 1317/1317、`pnpm run i18n:check` 0、`git diff --check` 0；浏览器夹具 43 项全部通过。主 Agent 复核后补充了哈希片段/标识符边界、SSN 连字符边界、IBAN 中文相邻、重复组 MAC、bucket 路径式 URL 的回归。
- 遗留：生日只支持数字日期，不支持英文月份；手机号仅面向中国大陆 11 位格式；银行卡随机 16 位数字仍有约 1/10 的 Luhn 误判概率；username/hostname 不支持行尾注释和含下划线主机名；bucket 未覆盖 Azure `abfss://` 等少数 scheme。

#### M3b：请求详情命中与原值对照（已完成，2026-12-04）

- 新增 `tauri/src/coding/proxy_gateway/privacy/reveal.rs`：进程级 `OnceLock<Mutex<RevealStore>>`，用 `VecDeque<Entry>` 按 trace id 保存与 `PrivacyDetail.hits` 索引对齐的 `Vec<Option<String>>`；TTL 30 分钟、最多 256 个请求、总字节 4 MiB、单值 64 KiB。同一 trace id 覆盖旧条目，超限从最旧淘汰；单值或剩余总预算放不下的位置存 `None`，`Entry` 不派生 `Debug`，任何路径都不打印原值。
- `RequestState` 新增 `hit_originals`，`record_hit` 在把 hit 推入 `detail.hits` 的同一分支追加原值（超过 `MAX_HITS` 时不追加），并新增锁内 clone 的 `PrivacyRequest::hit_originals()`；`PrivacyDetail` 的序列化不变，命中测试断言 `hits` 与 `hit_originals` 逐项对齐且 detail JSON 不含原值。
- `runtime/observability.rs::maybe_write_request_detail` 在 `detail.privacy` 构建完成、写 JSONL 前，按最终的 `detail.summary.trace_id` 调用 `reveal::remember`；新增命令 `proxy_gateway_reveal_privacy_values(trace_id)` 仅调用 `reveal::values`，并注册到 invoke handler。
- 前端新增 `GatewayRequestPrivacyBlock`（含独立 `.module.less`）：请求详情默认只显示命中的 kind/action/by/preview/长度/占位符；用户点击「显示原值」才调用新命令，结果只放在组件局部 state，切换 trace id 通过 `key` 卸载并让在途请求失效；命令返回 `null` 显示「已过期或不可用」，抛错保留已显示内容。`GatewayRequestsView` 的显示条件增加 `hits.length > 0`、`warned_values > 0`、`blocked`，warn-only 命中也能显示；中英文 `gateway.privacy.detail.*` 与代码同步。
- 更新 `docs/gateway-data-redaction.md`、`web/features/coding/gateway/AGENTS.md` 与 `tauri/src/coding/proxy_gateway/AGENTS.md`，明确原值只读、仅内存、不落盘。
- 验收：`cargo test --lib privacy --jobs 2` 151 通过（2 ignored）、`cargo test --lib coding::proxy_gateway:: --jobs 2` 2034 通过（11 ignored）、`cargo check` 0、`pnpm exec tsc --noEmit` 0、`pnpm test` 1317/1317（5 个附加检查全部通过）、`pnpm run i18n:check` 0、`git diff --check` 0。
- 遗留：原值登记只在请求详情 JSONL 实际写入时发生，关闭请求记录后没有详情，也无法对照；原值不跨进程、网关重启即失效。未新增浏览器夹具，前端仍由 tsc、现有单测与 CSS Modules/布局检查覆盖。

### M4：插件模型与路由例外

详细拆解、阶段验收与待确认决策见 [`gateway-privacy-m4-plan.md`](gateway-privacy-m4-plan.md)。M4a、M4b、M4c、M4d 均已完成。本节保留范围摘要：

- `magpie.privacyModels` 解析、launcher 生命周期、pf-serve 协议。
- `route_to` 预扫描与模型改写；`ProviderGatewayMeta.skip_privacy` 与 attempt 级脱敏。
- 验证：插件模型可用/不可用/崩溃、launcher 路径逃逸拒绝、route_to 命中与未命中、failover 混用、响应还原只在脱敏 attempt。

#### M4a：插件模型目录与选择（已完成，2026-12-04）

- 安装期：`magpie.privacyModels` 只保存合法 `{command,args}` launcher；非法形状不阻断整包。
- 目录：`privacy/plugin_models.rs` 校验已启用插件的 `options.models`（id 格式/唯一、name、绝对 path、minScore 0 或 [0.5,1)），返回内置 AstrLink Guard + 插件模型；权重缺失为 `error/weights_missing`；M4a 插件项 `runtimeAvailable=false`。
- 设置/运行时：`model.name` / `model_scores` 允许 `plugin:<plugin_id>:<model_id>`；`route_to` 仅入库；选中插件模型记录 `model_failed=unavailable`，规则照常脱敏。
- 命令/前端：`proxy_gateway_get_privacy_model_catalog`；模型分区改为目录选择器，按模型保存阈值，插件模型无下载按钮，选中失效模型时提示改选。
- 验收：privacy 177（2 ignored）、gateway 2061（11 ignored）、plugins 583、`cargo check` 0、`tsc` 0、`pnpm test` 1329/1329、`i18n:check` 0、`git diff --check` 0。

#### M4b：插件模型进程与 pf-serve 推理（已完成，2026-12-04）

- M4b-1：`privacy/plugin_models.rs` 实现 launcher 解析（绝对路径、插件目录内相对路径、PATH 裸命令；cwd 插件目录、`args + [weights]`、无 shell）、单检测器进程生命周期（hello 180s、请求 2s 预算、超时杀进程 + 30s 冷却、空闲 10min 卸载、stderr 仅 8 KiB 内存尾部）、little-endian `pf-serve` 二进制 codec（限长、UTF-8/边界/score 校验、错误消息丢弃）与 `PluginDetector`；测试用 `rustc` 编译 std-only stub，覆盖成功/加载挂起/加载错误/请求挂起/崩溃/坏帧/stderr/空闲/切换/stop。
- M4b-2：`PrivacyRuntime::new` 在 db 与 paths 都存在时用 `paths.app_data_dir()` 创建唯一 `PluginModelManager`（插件目录 `<app-data>/plugins`），`PrivacyRequest` 只 clone `Arc`；`model_spans_for_text` 对插件模型走 `scan_text_with_cache + PluginDetector`，命中 `by="model"`、`rule_id=model:<完整 ID>`；预览与日志副本不持有 manager，预览插件分支直接返回空、日志在扫描前跳过，二者永不启动进程；catalog 插件 `runtimeAvailable=manager.is_ready`；`ProxyGatewayManager::privacy_plugin_models()` 供目录命令读取运行态 manager；网关停止依赖 manager `Drop` 杀进程。
- 前端：插件模型 `runtimeAvailable=false` 改为 info 提示「按需启动、加载期间先走规则」，不误报「模型不可用」；中英文文案同步。
- 验收：privacy 199（2 ignored）、gateway 2097（11 ignored）、`cargo check` 0、`tsc` 0、`pnpm test` 1329/1329、`i18n:check` 0、`git diff --check` 0；真实 HTTP 端到端覆盖成功扫描/响应还原、`loaderror` 降级规则、JSONL 无原文、catalog ready/stop 与网关 manager 生命周期。
- 遗留：首次请求需在 2 秒预算内拉起进程，超预算记录 `timeout` 但进程继续加载；`stop` 仅测试/显式释放使用；无预热命令。

#### M4c：Provider 级不脱敏与 attempt 级隐私（已完成，2026-12-04）

- 后端：`ProviderGatewayMeta.skip_privacy`、`PrivacySkip`、`DebugHttpResponse.privacy_skip`、`PrivacyDetail.provider_skipped`；HTTP attempt 级隐私选择、成功/失败标记、响应还原门控、观测 fail-closed 排除与日志边界；WS 按 pinned provider 固定连接语义，`begin` 保留 block。
- 前端：共享 `providerSkipPrivacy/` 工具与折叠分区；Claude、Codex、Agent provider 经 `ProviderFormSections`，Gemini CLI、Grok、Kimi、Claude Desktop 手动接入；官方渠道隐藏并强制关闭；非网关 CLI 默认不显示。
- 验收：privacy 159（2 ignored）、gateway 2046（11 ignored）、`cargo check` 0、`tsc` 0、`pnpm test` 1322/1322、`i18n:check` 0、`git diff --check` 0；`runtime/websocket/privacy_skip_tests.rs` 覆盖 skip、block 优先、failover 混用和 WS。
- 遗留（当时）：`PrivacySkip::RouteTo` 类型已预留；M4d 已实现其使用。

#### M4d：route_to 预扫描与模型改写（已完成，2026-12-04）

- 设置/编译：`PrivacySettings.route_to` 保存前 trim、空串转 `None`，控制字符或 >512 字节拒绝；`CompiledPolicy.route_to` 随策略快照；隐私关闭时提交该字段也校验。
- 预扫描：`PrivacyRequest::route_to_would_mask` 复用 `payload::transform`/`select_matches` 与同一 `model_cache`，只统计 mask 命中；warn-only、block、allowlist 不触发；known-values 与 signed block remap 计入；不写 mapping/hits/detail。
- 路由：仅标准 CLI HTTP 路由（非 agent/plugin、无 `provider_override_id`）；目标安全判定复用候选加载与聚合解析，要求所有候选 provider `skip_privacy`，任一不满足、model router、解析失败或改写不明确都回退原路由；JSON body 改写 `model`，Gemini/Antigravity 另改写 `forwarded_path` 的 model 段，并用 `extract_requested_model` 复核。
- 观测/前端：生效请求 `privacy=None` 转发，响应 `privacy_skip=RouteTo(target)`；`PrivacyDetail.route_to`，body/header 不落盘、错误摘要规则脱敏；设置页「命中脱敏时改用」随草稿保存；请求详情显示「已改路由到 X，未脱敏」，不显示命中列表/原值入口。
- 验收：privacy 208（2 ignored）、gateway 2118（11 ignored）、`cargo check` 0、`tsc` 0、`pnpm test` 1331/1331、`i18n:check` 0、`git diff --check` 0；真实 HTTP 覆盖原文直发/不还原、部分候选不 skip 回退、无命中/warn-only 不改路由、block 优先；upstream 单测覆盖三协议与 Gemini 改写、聚合/router 安全判定。
- 遗留：WS/agent/plugin 路由首版不适用；Gemini 无法复核的形态或路径已等于目标时按不确定回退；model router 目标一律不安全。

## 7. 风险与待确认

1. `ort` 的预编译库在 Tauri 三平台打包中的体积与签名问题；若 CI 失败，退回 `load-dynamic` + 随包分发动态库。
2. AstrLink Guard 的 ONNX 输入/输出形状与 tokenizer 版本需要以固定 revision 锁定；模型更新必须换 sha 并回归。
3. `route_to` 需要改写客户端协议 body 的 model；若目标模型/provider 解析失败，必须保持原路由并脱敏，不能静默发送原文。
4. 系统通知需要新增 Tauri 插件；如果不想扩大依赖，可先只做应用内徽标，但这不算完整对齐。
5. 「脱敏记录」原值对照与现有「不落原文」安全边界冲突；M3 只做进程内、重启失效、不写盘。
6. 插件模型是外部进程，需要明确权限与生命周期；首版只支持显式启用且声明了 `privacyModels` 的插件。

## 8. 验收总则

- 所有新增配置字段旧库可读、旧配置行为不变。
- 任何路径都不能把原文写入 SQLite/JSONL/日志/通知。
- 隐私启用且策略失败时保持 fail-closed；模型失败只降级到规则，不降级到原文。
- 每个里程碑完成后更新 `docs/gateway-data-redaction.md`；涉及 provider wire 行为时同步 `docs/gateway-provider-compatibility.md` 与 `docs/gateway-protocol-conversion.md`。
