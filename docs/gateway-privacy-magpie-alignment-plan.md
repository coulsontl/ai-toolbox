# Gateway 数据脱敏与 Magpie 对齐方案

状态：M1（规则与策略层）与 M1.5（保留密钥格式）已实现并验收；M2（本地模型 AstrLink Guard）阶段 1（运行时）、阶段 2（设置与请求链路）、阶段 3（状态/下载命令与前端）均已完成；M3a（个人信息格式内置规则）与 M3b（请求详情命中列表与仅内存原值对照）已完成；M4a（插件模型目录与选择）、M4b（插件模型进程与 pf-serve 推理）、M4c（Provider 级不脱敏与 attempt 级隐私）与 M4d（route_to 预扫描与模型改写）均已完成并验收。深度对比整改中，P0-1、P0-2、P1-1、P1-2（模型严格失败）、P1-3（skip/route_to 响应 ID 续接）与 Control CLI 的 P1/P2 均已完成；P1-2/P1-3 的实施细节与验收记录见 §9。方案与里程碑调整记录在 §6。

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
- 原值不落库、不落日志；warn/记录只保存类型、长度、kind-aware 前缀预览和占位符（个人信息保留首字符，密钥保留非随机 head，永不保留尾部）。
- 本地模型未启用时只跑规则；模型显式启用后，模型/运行时缺失、加载失败、推理错误属于 broken，会在发上游前严格失败并阻断请求。超时与结果截断属于 busy/partial：保留已扫描 span、规则覆盖其余文本、请求继续，只记录 `detail.model_failed`；超时后进程级 `behind` 窗口内改用 2 秒短预算，完整扫描成功后恢复。预览/日志副本仍只跑规则；任何路径都不把原文发出去，规则本身仍按现有 fail-closed 语义工作。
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
    pub preview: String,         // kind-aware：个人信息首字符 / 密钥非随机前缀，永不保留尾部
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
- `prefix` 自定义规则先 trim，长度限制 3–64 字符，编译为 `regex::escape(prefix) + [A-Za-z0-9_-]{8,}`（不锚定，任意位置整段命中）；优先于普通 literal。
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

初始设计是 `privacy/models/` 子模块；实际实现收敛为 `privacy/models.rs`（内置模型运行时、懒启动 worker、共享 store）、`privacy/plugin_models.rs`（插件 manager、批处理协议、目录）、`privacy/onnx_runtime.rs`（跨平台运行库解析/下载）和 `privacy/model_cache.rs`（跨请求 span 缓存）：

- `ModelDetector` trait 提供 `scan` 与默认 `scan_batch`；内置与插件统一由 `PrivacyModelDispatcher` 选择，不再有单独的 `PluginDetector`。
- 模型 span 后置过滤（阈值、短值、占位符、白名单）在 `select_matches` 中完成，规则/已有占位符优先。
- 内置模型状态与下载由 `PrivacyModelStore` 承担；状态包含 `absent/downloading/runtime_missing/ready/error`，`runtime_missing` 表示模型文件齐全但运行库缺失，不能报 `ready`。

技术选型与运行时：

- `ort`（ONNX Runtime Rust binding）+ `tokenizers`。`ort = { default-features = false, features = ["std", "load-dynamic", "api-31"] }` 配合官方 ONNX Runtime 1.31.0 动态库可以加载模型并得到与 Python `onnxruntime` 完全一致的 span；默认的静态库在 MSVC 14.42 下会因 ONNX Runtime 预编译库使用更新 STL 符号而链接失败，因此必须走 `load-dynamic`，并且只能用 `ort::init_from(<绝对路径>)`，不能调用 `ort::init()`（会命中系统 PATH 上版本不兼容的 `onnxruntime.dll`）。
- ONNX Runtime **不随包内嵌，也不再提交 DLL 到仓库**。`privacy/onnx_runtime.rs` 在用户下载模型时按平台从 Microsoft PyPI 拉取固定版本 wheel（Windows x64/aarch64、macOS aarch64、Linux x64/aarch64），校验精确大小与 SHA-256 后解压到 `<privacy_models_dir>/runtime/`，并写 `<library>.sha256` marker；解析顺序是 `AI_TOOLBOX_ONNXRUNTIME_PATH` 指向的有效文件 → marker 匹配的托管副本。其他平台没有托管下载，只能手动指定 env 路径。下载走 `crate::http_client` 的代理配置（30s 连接 / 600s 总超时）。
- 只启用 CPU EP，首版不做 CoreML/NPU；模型 37 MB，进程内加载，首次扫描时懒启动 worker，空闲 10 分钟卸载。
- 模型文件放 `<privacy_models_dir>/astrlink-guard/`；缓存文件在 `<privacy_models_dir>/found-*.bin`；插件缓存放 `<privacy_models_dir>/plugins/`。根目录由 `ProxyGatewayPaths::privacy_models_dir()` 提供，`ProxyGatewayState` 与 runtime 共享同一个 `Arc<PrivacyModelStore>`。
- 扫描预算正常 15 秒；超时写入 60 秒进程级 `behind`，窗口内降为 2 秒，完整成功即清除。超时不阻断，worker 继续完成当前文本并写跨请求缓存；文本超过 512 KiB / token 上限只扫前缀并标记 `truncated`，同样不阻断。
- 下载 URL、大小、sha256、wheel 内条目固定在代码中；不接受用户或插件提供的下载地址。

已验证的模型事实（revision `7216b6a3b897ef903d4b1ba367ae6fb95b0fa5e4`，v0.1.3）：

- 文件：`model_int8.onnx`（330,781 B，sha256 `0a070d31…832a`）、`model_int8.onnx_data`（37,124,608 B，sha256 `0ba34216…0067`）、`tokenizer.json`（1,502,881 B，sha256 `0cf3b235…fef4`）；外部权重必须与 `model_int8.onnx` 同目录同名。
- 输入：`input_ids`、`attention_mask`、`token_type_ids`，均为 int64 `[batch, sequence]`；输出 `logits` float32 `[batch, sequence, 21]`。
- tokenizer：XLM-R Unigram，`<s>`=0、`</s>`=2；`tokenizers` crate 的 offsets 与 Magpie/Go 实现一致。窗口 510 token（`maxPos-2`），重叠 128，BIO 标签 21 个；span 分数取窗口内 token 概率最小值。
- 本机 363 token 窗口推理约 12–15 ms（CPU）；样例文本可稳定识别手机号、邮箱、姓名、地址、生日、IP、URL、常见密钥。
- 标签映射对齐 Magpie：`private_person → PRIVATE_PERSON`、`private_address → PRIVATE_ADDRESS`、`phone → PHONE`、`email → EMAIL`、`account/payment_card → ACCOUNT`、`common_secret → SECRET`；插件输出的 Magpie canonical 标签 `private_phone`/`private_email`/`account_number`/`secret` 也映射到同样的 6 类。`url`、`ip_address`、`private_date` 不从模型输出（与 Magpie 一致，交给规则/个人信息类别处理）。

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

> 2026-12-06 的工作包 B 已把运行时改为按需下载、15s/2s 预算、跨请求缓存与 broken/busy 语义；以下 M2 记录保留当时的实施状态，最新实现与错误契约见 §4.3、§9.3 和 §10。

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
- 隐私启用且策略失败时保持 fail-closed；模型启用后失败必须阻断，不再降级到规则（P1-2 起；预览与日志副本仍只跑规则）。
- 每个里程碑完成后更新 `docs/gateway-data-redaction.md`；涉及 provider wire 行为时同步 `docs/gateway-provider-compatibility.md` 与 `docs/gateway-protocol-conversion.md`。

## 9. 深度对比整改：P1-2 / P1-3 实施记录（已完成）

本节用于 Review 和后续维护对照。P1-2 与 P1-3 均已按本节方案实现；下面保留目标行为、时序、代码落点、影响面、关闭路径回归要求与实施记录。

### 9.1 本轮整改范围与状态

| 编号 | 问题 | 状态 | 主要落点 |
|---|---|---|---|
| P0-1 | `prefix` 规则只锚定前缀，未遮住整段 token | 已完成 | `privacy/mod.rs` 编译为 `prefix + [A-Za-z0-9_-]{8,}`（不锚定）；测试与文档已更新 |
| P0-2 | 预览“前 4 + 后 2”在短值上泄漏原文 | 已完成 | `preview_of` 改为 kind-aware：个人信息最多 1 字符，密钥仅长度 ≥16 时保留非随机 head，永不保留尾部 |
| P1-1 | 插件 canonical 标签被丢弃 | 已完成 | `privacy/models.rs` 接受 `private_phone` / `private_email` / `account_number` / `secret` 等 Magpie 标签 |
| P1-2 | 显式启用本地模型但模型失败时静默降级到规则 | 已完成 | `privacy/mod.rs` 请求模式模型扫描改为 `Result`，失败阻断；Preview/Log 显式只跑规则 |
| P1-3 | provider skip / route_to 未登记 response ID，下一轮 `previous_response_id` 报 `privacy_history_missing` | 已完成 | `privacy/mod.rs` + `privacy/stream.rs` + `runtime/upstream.rs` |
| CLI P1/P2 | 审批窗口丢失并发写入、嵌套未知字段、URL 查询串 `@` 被误遮、`/v1/gateway/settings/extra` 返回 200 | 已完成 | `control_api/routes.rs`、`routes_settings.rs`、`routes_gateway.rs`、`redact.rs`、文档与 skill |

### 9.2 全局不变量：关闭隐私时不得侵入现有链路

这是本批改动的硬性验收条件，任何实现都不得改变以下事实。

**关闭状态（`PrivacySettings.enabled = false`）的既有行为**

1. `PrivacyRuntime::new` 仍会加载设置并编译出 `CompiledPolicy::disabled()`；但 `begin()` 在解析 body、读取 header、访问模型或读取 response store 之前直接返回 `Ok(None)`。
2. `route_request_with_options` 得到 `privacy = None`：
   - 不执行 `route_to` 预扫描，不改写 model；
   - `forward_to_upstream` 的 `privacy` 参数为 `None`，`send_upstream_request` 不调用 `prepare`；
   - 响应侧不创建 restorer、不调用 `restore`，`response.privacy` 保持 `None`；
   - 不发送脱敏通知（`notify_privacy_masked` 先看 `response.privacy`）。
3. Provider 的 `skip_privacy` 只是普通元数据：总开关关闭时没有 `privacy` 对象可供跳过，也不会产生 `PrivacySkip` / `privacy_skip`。
4. 观测层 `privacy_unavailable = response.privacy.is_none() && response.privacy_skip.is_none() && context.privacy.enabled() && !request_skips_privacy(request)`。总开关关闭时 `enabled()` 为 false，不会被误判为 fail-closed，请求/响应详情仍按原有日志开关记录。
5. WebSocket 路径 `privacy_enforced = context.privacy.enabled() && !provider_skips_privacy`；总开关关闭时为 false，不创建 restorer、不做未映射事件检查、不改变协议帧。
6. **P1-3 新增的 response ID 登记只在 `privacy Some` 且实际发生 skip/route_to 时执行**；关闭时既不登记也不查询，`previous_response_id` 仍由上游原样处理。
7. **P1-2 新增的严格失败只在 `policy.model = Some(...)` 时生效**，而 `policy.model` 只有在“隐私总开关开启且 `model.enabled = true`”时才会编译出来；关闭隐私或关闭模型时不会扫描模型，也不会因模型缺失而阻断。

**实现约束**

- 所有新分支必须位于 `privacy.is_some()` / `policy.enabled` / `policy.model.is_some()` 之内，不得在 `request_skips_privacy` 或 `begin` 的早退路径上增加副作用。
- P1-3 的流观察器必须**逐字节透传**上游数据，解析失败、缓冲区溢出或 response ID 缺失都不能改变流内容、不能返回错误、不能取消流。
- 不得因为新增 response ID 登记而让 `response.privacy_skip` 的观测语义发生变化；skip 请求仍不保存 body/headers。
- 关闭路径必须有专门回归测试，不能只靠代码审阅。

**开关矩阵**

| 配置状态 | `begin` 结果 | 模型扫描 | `route_to` | provider skip | response ID 登记 | 对现有请求链路 |
|---|---|---|---|---|---|---|
| 隐私关闭 | `Ok(None)` | 不调用 | 不执行 | 不生效 | 不登记 | 完全不变 |
| 隐私开启，模型关闭 | `Some(request)` | 不调用 | 可执行 | 生效 | 仅 skip/route_to 时登记 | 行为不变 |
| 隐私开启，模型开启且就绪 | `Some(request)` | 请求模式扫描 | 可执行 | 生效 | 仅 skip/route_to 时登记 | 模型补充命中 |
| 隐私开启，模型开启但失败 | `Err` 或 `prepare` 返回 `Err` | 失败关闭 | 不产生改路由 | skip 路径不运行模型（显式 unmasked）；block 仍生效 | 不产生成功响应 | 会脱敏的请求被阻断；显式 skip 的请求按原文转发（与 Magpie unmasked 路由一致） |

### 9.3 P1-2：模型启用后失败必须严格阻断

#### 现状

`model_spans_for_text` 返回 `Vec<ModelSpan>`；`scan_text_with_cache` 遇到模型未下载、运行时缺失、加载失败、推理失败、2 秒预算超时或截断时，只设置 `ModelRequestCache.failed`，然后返回空 span。请求继续走规则结果，`PrivacyDetail.model_failed` 记录原因。因此“显式启用模型”并不是硬要求，用户可能以为 PII 一定被模型覆盖，实际却静默降级。

#### 目标语义

- `privacy.enabled = true` 且 `model.enabled = true` 时，模型是该请求的**必需组件**：
  - 任何模型失败（`unavailable` / `load` / `inference` / `timeout` / `truncated`）都让请求在发往任何上游之前失败；
  - 不允许“模型失败 → 只用规则 → 继续发送”；
  - 不允许 failover、同 provider 重试或 `route_to` 绕过该失败；
  - **例外：显式 `skip_privacy` 是 unmasked 路由**。它按 M4c 设计不调用 `prepare`，模型本来就不会运行，因此不会触发严格失败；这与 Magpie 先判定 unmasked 路由、再决定是否脱敏的顺序一致。`block` 仍在 `begin` 预扫描中优先执行，skip 不能绕过 block。
- **只对实时请求模式生效**。`Preview`（设置页“试一试”）和 `Log`（日志副本）继续只跑规则，不调用模型、不因模型失败报错、不写 `model_failed`。
- `model.enabled = false` 或 `privacy.enabled = false` 时行为完全不变。
- 规则仍然先匹配、模型只补充未覆盖区间；严格失败只改变“失败时是否阻断”，不改变成功时的匹配/覆盖顺序。

**升级影响**：`model.enabled` 默认是 `false`，旧配置不会自动进入严格模式。只有用户显式开启模型、但模型未下载/运行时缺失/加载失败时，升级后请求才会从“规则脱敏继续发送”变为 400 阻断；这是有意行为，不自动替用户关闭模型。设置页必须提前显示“未就绪会阻断请求”，避免用户在没有模型的情况下开启后误以为网关坏了。

#### 请求时序

```mermaid
sequenceDiagram
    participant Client
    participant Gateway as route_request_with_options
    participant Privacy as PrivacyRequest
    participant Model as 本地/插件模型
    participant Upstream

    Client->>Gateway: HTTP 请求
    Gateway->>Privacy: begin(cli, headers, body)
    alt 隐私关闭
        Privacy-->>Gateway: Ok(None)
        Gateway->>Upstream: 原样转发（现有链路）
    else 隐私开启
        Privacy->>Model: 可选：block 预扫描文本
        alt 模型失败且 model.enabled
            Model-->>Privacy: failed(code)
            Privacy-->>Gateway: Err(privacy_model_failed: code)
            Gateway-->>Client: 400 privacy_request_blocked
        else 预扫描通过
            Gateway->>Upstream: 选择 provider 并准备发送
            Gateway->>Privacy: prepare(body, provider)
            Privacy->>Model: 扫描业务文本
            alt 模型失败
                Model-->>Privacy: failed(code)
                Privacy-->>Gateway: Err(privacy_model_failed: code)
                Gateway-->>Client: 400（未发上游）
            else 扫描成功
                Privacy-->>Gateway: 已替换占位符的 body
                Gateway->>Upstream: 发送
            end
        end
    end
```

说明：

- `begin` 只在存在 `block` 动作时做预扫描；没有 block 动作时，模型失败会在 `prepare` 暴露，仍然发生在发上游之前。
- `route_to` 预扫描复用同一 `model_cache`；模型失败时预扫描不会产生“安全改路由”，随后正式 `prepare` 会返回同样的错误。实现上即使 `route_to_would_mask` 把错误折叠为 `false`，也不能因此发送原文；测试必须覆盖这一点。
- WebSocket 的 `begin`/`prepare` 走同一套 `PrivacyRequest`，因此同样严格失败。

#### 代码落点

`tauri/src/coding/proxy_gateway/privacy/mod.rs`：

1. `model_spans_for_text` 改为返回 `Result<Vec<models::ModelSpan>, String>`，并接收 `RedactMode`（或等价的 `strict` 参数）：
   - `RedactMode::Request`：`policy.model = Some` 时，模型 manager/detector 缺失、加载/推理失败等 broken 结果返回 `Err("privacy_model_failed: <code>")`；`timeout`/`truncated` 返回已收集 span；
   - `RedactMode::Preview`：直接返回 `Ok(Vec::new())`，不进入模型分支；日志副本走独立的轻量策略函数；
   - `credential = true` 或文本过短仍返回 `Ok(Vec::new())`（这些文本本来就不参与模型扫描）。
2. `scan_text_with_cache` 的失败仍写入 `cache.failed`；严格模式在调用后读取 `cache.failed`，只有非 busy code 转成错误；`timeout`/`truncated` 保留 span 并继续。
3. 所有请求模式调用点传播 `?`：
   - `RouteScan::redact`；
   - `BlockScan` → `first_blocked_text`；
   - `RequestOps` → `redact_text` → `redact_text_inner`；
   - `first_blocked_value` / `begin`。
4. `redact_text_inner` 显式让 Preview 跳过模型（不再依赖“预览 runtime 没有 detector”这一隐式事实），避免未来接线后预览意外调用模型。
5. 失败信息只包含稳定 code，不包含请求文本、模型输出或插件 stderr。严格失败发生在 `redact_text_inner` 的 state 锁之前，因此实现时要在返回 Err 前把 code 写入 `state.detail.model_failed`（或提供等价的记录 helper），保证 `prepare` 阶段失败仍能在请求详情看到原因；`begin` 阶段失败没有可返回的 `PrivacyDetail`，以响应 message 为准。

`tauri/src/coding/proxy_gateway/runtime/upstream.rs`：

- `begin` 的错误已经映射为 400 + `privacy_request_blocked`；`prepare` 的错误已经是 `GatewayFailureKind::RequestSchema`，最终由 `local_request_schema_failure_response` 转为 400，且 `should_retry_failure` 明确不重试 `RequestSchema`。无需新增专门错误分支；只需用测试锁定“未发上游、状态 400、message 前缀正确”。

`web/features/coding/gateway/components/GatewayPrivacyModelSection.tsx` 与 `web/i18n/locales/{zh-CN,en-US}.json`：

- `gateway.privacy.model.notReady`：从“请求暂时只使用规则”改为“模型已启用但未就绪，请求会被阻断；请先下载/加载模型或关闭模型”。
- `gateway.privacy.model.runtimeUnavailable`：说明模型启用时请求会被阻断；规则脱敏只在模型关闭时作为完整方案。
- `gateway.privacy.model.pluginNotWired`：说明所选插件模型在加载完成前会让请求失败，而不是降级。
- `selectedUnavailable` 保持“改选或关闭模型”的行为提示。

`docs/gateway-data-redaction.md`：

- 把“模型失败降级到规则”的旧描述改为“模型启用时严格失败；预览与日志副本仍只跑规则”。
- 补充错误码与请求详情字段。

#### 错误契约

| 失败来源 | `model_failed` / 错误 code | 请求结果 |
|---|---|---|
| **Broken**：模型未下载、运行时缺失、下载失败、插件 manager 缺失 | `unavailable` | 400 `privacy_request_blocked`，message `privacy_model_failed: unavailable`，不发上游 |
| **Broken**：ONNX session / 插件进程加载失败 | `load` | 同上 |
| **Broken**：推理错误、插件崩溃/协议错误 | `inference` | 同上 |
| **Busy**：扫描超过预算（正常 15s；behind 窗口内 2s） | `timeout` | 不阻断；保留已扫描 span，规则覆盖其余文本，请求继续，`detail.model_failed=timeout` |
| **Partial**：文本超过 512 KiB 或 token 上限 | `truncated` | 不阻断；保留前缀 span，规则覆盖其余文本，请求继续，`detail.model_failed=truncated` |

- 协议层错误 code 统一为 `privacy_request_blocked`（沿用现有隐私失败契约）；可读 message 以 `privacy_model_failed:` 开头，便于用户和日志区分。只有 broken 结果产生这个错误。
- `error_category` 为 `privacy_request_blocked`；不触发 failover，不触发同 provider 重试。
- `begin` 阶段失败时还没有 `PrivacyRequest` 可挂 `PrivacyDetail`；响应仍是 400，请求详情按现有隐私失败路径记录。
- `prepare` 阶段失败时 `privacy.fail()` 已调用，详情标记失败；上游请求未发出。
- 超时写入进程级 `behind` 60 秒窗口；窗口内新请求用 2 秒预算，任一完整扫描成功后立即恢复 15 秒。后台 worker 不受请求 deadline 影响，会完成当前文本并写入跨请求缓存。

#### 影响面

| 范围 | 影响 |
|---|---|
| 普通 HTTP 请求 | 模型启用且失败时从“规则脱敏后发送”变为“400 阻断” |
| `route_to` | 模型失败时不改路由；请求阻断，不会把原文发给目标 provider |
| provider `skip_privacy` | 显式 unmasked 路由：不调用 `prepare`、不运行模型，因此模型失败不会阻断该请求；有 block 动作时 `begin` 仍先严格失败。与 Magpie 的 unmasked-route 顺序一致 |
| WebSocket | 同样严格失败；关闭隐私或关闭模型时行为不变 |
| 预览 / 日志副本 | 仍只跑规则，不调用模型，不受影响 |
| 观测 / 日志 | 不新增原文泄漏面；错误信息只含 code；`model_failed` 保留 |
| 旧配置 | `model.enabled` 默认 false，旧记录零迁移、行为不变 |

#### 测试

- 单元：`model_spans_for_text` 在 Request 模式下对 broken 的 `unavailable/load/inference` 返回错误；`timeout/truncated` 返回已收集的 span 并记录 busy code；Preview/Log 返回空且不写 `model_failed`。
- 单元：`begin` 有 block 动作时模型失败直接 `Err`；无 block 动作时 `begin` 成功、`prepare` 返回 `Err`（显式 `skip_privacy` 不调用 `prepare`，属于 unmasked 例外）。
- 单元：模型未启用 / 隐私关闭时，即使 detector 会失败也不产生错误（detector 不应被调用）。
- HTTP 端到端：模型启用 + stub/真实模型加载失败 → 上游 0 次请求、客户端 400、错误 message 前缀正确、`error_category=privacy_request_blocked`。
- HTTP 端到端：模型启用 + 模型就绪 → 正常遮罩/还原，行为与现状一致。
- route_to：模型失败 + 安全目标 → 不改路由、不发上游、400；不能出现目标 provider 收到原文。
- 更新现有“降级到规则”的测试断言（`model_tests.rs`、`plugin_runtime_tests.rs`），保留预览“不降级也不报错”的断言。
- UI/i18n：`tsc`、`pnpm test`、`pnpm run i18n:check`。

#### 实施记录（已完成，2026-12-05；2026-12-06 按 Magpie broken/busy 修订）

- 2026-12-05 初版把 `timeout`/`truncated` 也视为严格失败；2026-12-06 起按 Magpie 语义改为 busy/partial，只有 broken code 阻断。详见 §10。
- `privacy/mod.rs`：`model_spans_for_text(text, credential, mode)` 改为返回 `Result<Vec<ModelSpan>, String>`。Request 模式下插件 manager 或内置 detector 缺失返回 `unavailable`；`scan_text_with_cache` 之后统一检查 `ModelRequestCache.failed`，broken code 转为 `privacy_model_failed: <code>`，`timeout`/`truncated` 保留 span 继续。Preview/Log 在函数入口直接返回空，不读 detector、不启动插件进程。`RouteScan::redact`、`first_blocked_text`、`redact_text_inner` 均用 `?` 传播；`redact_text_inner` 在 state 锁之前把 code 写入 `detail.model_failed`，因此 `prepare` 阶段失败仍能在请求详情看到原因。`route_to_would_mask` 仍把预扫描错误折叠为 `false`，随后正式 `prepare` 必然失败，原文不会被发送。
- `plugin_models.rs` 与 `runtime/websocket/plugin_model_tests.rs`：同步注释和端到端断言；插件加载失败由原来的 200 + 规则降级改为 400 `privacy_model_failed: load`，上游零请求。
- i18n 中英文与 `docs/gateway-data-redaction.md`：改为“模型启用但未就绪时请求会被阻断；请下载/加载模型或关闭模型”的文案与文档说明。
- 关闭路径不变：`privacy.enabled=false` 时 `begin` 仍在解析 body 前返回 `Ok(None)`；`model.enabled=false` 时 `policy.model` 为 `None`，不扫描模型，也没有新增早退副作用。
- 边界：provider `skip_privacy` 按 M4c 设计不调用 `prepare`，模型本来就不会运行；无 block 动作时该请求按原文转发，与 Magpie 的 unmasked-route 顺序一致。有 block 动作时 `begin` 预扫描仍会先严格失败，skip 不能绕过 block。
- 回归覆盖：broken 的 `unavailable/load/inference` 阻断，`timeout/truncated` 保留 span 且不阻断；`begin` 有 block 动作时 broken 直接失败、无 block 动作时由 `prepare` 失败；预览/日志只跑规则且不写 `model_failed`；隐私关闭与模型关闭时 detector 零调用。另加 HTTP 回归 `privacy_http_provider_skip_does_not_require_a_ready_model`，锁定显式 skip 的 unmasked 路由不因模型未就绪而阻断。

### 9.4 P1-3：provider skip / route_to 的 response ID 续接

#### 现状

- `PrivacyRequest::prepare(body, provider)` 在发送前设置 `state.provider = provider`，并用 `namespace:provider:previous_response_id` 校验 `previous_response_id`。
- `remember_response(value)` 只有 `state.provider` 非空时才登记 `namespace:provider:id`。
- provider `skip_privacy` 和生效的 `route_to` 都会以 `privacy = None` 转发，**不会调用 `prepare`**：
  - 非流式响应直接返回，response ID 未登记；
  - 流式响应没有 `restore_sse_stream`，也没有任何观察器读取 SSE 里的 `response.id`。
- 结果：如果第一轮走了 skip/route_to，第二轮又走需要脱敏的 provider，并且携带 `previous_response_id`，`prepare` 查不到该 ID，报 `privacy_history_missing`。这不是上游行为，而是网关自己造成的续接断裂。

#### 目标语义

- 一次成功的 skip/route_to 响应，如果带有可解析的 response ID，就按 `namespace + 实际 provider + id` 登记，TTL/容量沿用现有 `ResponseStore`（30 分钟、2048 条）。
- 下一轮请求携带 `previous_response_id` 且走同一 provider、同一 session 时，`prepare` 能正常授权，不再误报 `privacy_history_missing`。
- 如果下一轮走了不同 provider，仍保留现有 `privacy_history_missing` 语义（说明该 ID 不属于当前 provider），不扩大授权范围。
- 关闭隐私、没有 skip/route_to、没有 response ID、响应不是 JSON/SSE 时，完全不改变现有行为。
- 不保存响应正文、不保存原文、不改变客户端收到的字节。

#### 非流式时序

```mermaid
sequenceDiagram
    participant Client
    participant Gateway
    participant Upstream
    participant Store as ResponseStore

    Client->>Gateway: 第一轮（provider A，skip/route_to）
    Gateway->>Upstream: 原文转发
    Upstream-->>Gateway: JSON { id: "resp_1", ... }
    Gateway->>Store: remember(namespace:A:resp_1, session)
    Gateway-->>Client: 原样响应
    Client->>Gateway: 第二轮 previous_response_id=resp_1（provider A，需要脱敏）
    Gateway->>Store: authorize(namespace:A:resp_1, session)
    Store-->>Gateway: OK
    Gateway-->>Client: 正常脱敏/还原
```

#### SSE 时序

```mermaid
sequenceDiagram
    participant Client
    participant Gateway
    participant Upstream
    participant Observer as SSE 观察器
    participant Store as ResponseStore

    Client->>Gateway: 第一轮（provider A，skip/route_to）
    Gateway->>Upstream: 原文转发
    Upstream-->>Gateway: SSE 分片
    Gateway->>Observer: 包装 body_stream（逐字节透传）
    loop 每个 SSE data 帧
        Observer->>Observer: 解析 JSON，查找 response.id
        Observer->>Store: remember(namespace:A:id, session)
        Observer-->>Client: 原分片（不修改）
    end
    Client->>Gateway: 第二轮 previous_response_id=id（provider A，需要脱敏）
    Gateway->>Store: authorize(...)
    Store-->>Gateway: OK
```

#### 代码落点

`tauri/src/coding/proxy_gateway/privacy/mod.rs`：

1. 抽出 `remember_opaque_response(&self, value: &Value, provider: &str)`：
   - 从 `value["response"]` 或顶层取 `id`；
   - 长度上限 512，空 provider 直接返回；
   - 调用 `responses.remember(format!("{}:{}:{id}", namespace, provider), session)`。
2. 现有 `remember_response` 改为读取 `state.provider` 后调用该 helper，保持非 skip 路径行为不变。
3. 新增一个只在 skip/route_to 分支使用的 `remember_skip_response`（或直接调用 helper），不设置 `state.provider`、不触发 `prepare`。

`tauri/src/coding/proxy_gateway/runtime/upstream.rs`：

- 在 `route_request_with_options` 的响应收尾处，把当前 `if response.privacy_skip.is_none() { ... }` 结构调整为：
  - 非 skip：保持现有 `prepare`/restore/`response.privacy` 逻辑；
  - skip：若 `privacy` 存在且 `response.provider_id` 存在：
    - 有 `body_stream`：用 `privacy::stream::observe_response_ids_stream(stream, privacy.clone(), provider_id)` 包装；
    - 无 `body_stream`：`serde_json::from_slice(&response.body)` 后调用 `remember_opaque_response`；解析失败静默跳过。
- `provider_id` 必须取**最终成功 attempt**的 `response.provider_id`；为 `None` 时不做登记（失败于 provider 选择前，没有可信的 provider 归属）。
- 不修改 `privacy_skip` 的设置时机、不修改观测层对 skip 的处理。

`tauri/src/coding/proxy_gateway/privacy/stream.rs`：

- 新增 `pub(crate) fn observe_response_ids_stream(inner: BodyStream, request: PrivacyRequest, provider: String) -> BodyStream`：
  - 复用 `frame_len` / `flattened_frame_len` 的 SSE 分帧逻辑；
  - 对每个 `data:` 帧解析 JSON，调用 `request.remember_opaque_response(&value, &provider)`；
  - 原分片原样返回；解析失败、非 JSON、`[DONE]`、无 `id` 都静默忽略；
  - 缓冲区设上限（沿用 `MAX_BUFFER_BYTES`）；超限后停止解析并继续透传，绝不返回 `Err`、绝不调用 `request.fail()`；
  - 不能使用 `EventRestorer`，因为它会做占位符还原并可能在未知 token 上失败。

#### 边界

- 本轮只覆盖标准 HTTP（含 SSE）；WebSocket 的 skip/route_to response ID 续接暂不实现，文档明确为已知边界。`route_to` 本身首版也只支持标准 HTTP。
- 只登记响应中真实存在的 `id`；错误响应通常没有 `id`，因此不会产生授权。
- 非 JSON 的非流式响应（HTML 错误页、二进制）不尝试猜测 ID。
- 不改变 response ID 的 TTL（30 分钟）、容量（2048）与 session 校验。
- 不把 response ID 写进 JSONL/日志/数据库；它只存在于进程内 `ResponseStore`。

#### 影响面

| 范围 | 影响 |
|---|---|
| 非 skip 请求 | 无变化；仍由 `remember_response` 在 `prepare` 后登记 |
| provider skip | 成功后登记 ID，下一轮同 provider 可续接；响应字节/日志边界不变 |
| route_to | 成功后登记目标 provider 的 ID；下一轮若回到脱敏 provider 仍按现有“provider 不同”规则报错 |
| 隐私关闭 | 不登记、不查询，`previous_response_id` 原样交给上游 |
| SSE | 仅增加只读观察器；不修改分片、不改变错误语义 |
| 观测/安全 | 不新增原文落盘；观察器只读 `id` 字符串 |

#### 测试

- 单元：`remember_opaque_response` 在 `value["response"]["id"]` 与顶层 `id` 两种形态下登记；空 provider、超长 ID、无 ID 不登记。
- 单元：第一轮 skip 登记后，第二轮 `prepare` 携带 `previous_response_id` 能授权；不同 provider 仍报 `privacy_history_missing`；不同 session 仍报 scope mismatch。
- 单元：SSE 观察器在任意字节边界分片下都能识别 `response.id`，输出字节与输入完全一致；坏 JSON/超长帧/无 `id` 不影响流。
- HTTP 端到端：
  - provider skip 第一轮非流式 → 第二轮 `previous_response_id` 走脱敏 provider 成功；
  - provider skip 第一轮流式 → 第二轮成功；
  - route_to 第一轮 → 第二轮回到正常 provider/目标 provider 的成功与失败分支；
  - 隐私关闭 + 相同请求序列 → 行为与改动前一致，不产生 `privacy_skip`，不访问 response store。
- 回归：现有 `deterministic_tokens_survive_sessions_retries_and_previous_responses`、failover 混用、WS skip 测试全部保持通过。

#### 实施记录（已完成，2026-12-05）

- `privacy/mod.rs`：新增 `remember_opaque_response(value, provider)`，从 `value["response"]` 或顶层读取 `id`；空 provider、空/缺失 id、id 超过 512 字节直接返回，只登记 `namespace:provider:id` 与 session，不保存响应正文。`remember_response` 改为读取 `state.provider` 后调用该 helper，非 skip 路径行为不变。
- `privacy/stream.rs`：新增 `observe_response_ids_stream`，复用 `frame_len` / `flattened_frame_len` 分帧，提取每个 frame 的 `data:` 行（支持多行 data、`data: ` 前缀、跳过 `[DONE]`），解析 JSON 后只读取 `id` 登记；原始 chunk 逐字节透传，UTF-8/JSON 解析失败或无 id 都静默忽略；缓冲沿用 `MAX_BUFFER_BYTES`，超限后停止解析并继续透传，不返回错误、不调用 `request.fail()`、不取消流。
- `runtime/upstream.rs`：`route_request_with_options` 响应收尾只新增 `privacy_skip.is_some()` 分支：`privacy` 为 `Some` 且 `response.provider_id` 为 `Some` 时，有 `body_stream` 则包装观察器，无流则解析 `response.body` 后登记；解析失败静默跳过。非 skip 分支的 restore/`response.privacy` 逻辑、skip 标记与日志语义均未改动，provider 归属取最终响应的 `response.provider_id`。
- 边界：本轮只覆盖标准 HTTP（含 SSE）；WebSocket skip/route_to 的 response ID 续接仍未实现。隐私关闭时 `begin` 仍在解析 body 前返回 `Ok(None)`，新分支不可达，不登记、不查询 response store，`previous_response_id` 原样交给上游。
- 测试：单元覆盖 `response.id`/顶层 `id`、空 provider/超长 id/无 id、同 provider+session 授权、不同 provider 的 `privacy_history_missing` 与不同 session 的 scope mismatch、SSE 任意分片字节一致、坏 JSON/`[DONE]`/超限缓冲；HTTP 端到端覆盖 provider skip 非流式与流式续接、生效 `route_to` 后续接；关闭路径回归沿用 `privacy_disabled_provider_skip_keeps_the_normal_log_detail`（无 `privacy_skip`、正常日志）。

### 9.5 实施顺序与门禁

1. **本文档 Review（已完成）**：确认错误契约、严格失败范围与 P1-3 边界。
2. **P1-2（已完成）**：只改 `privacy/mod.rs`、前端模型提示、i18n、`docs/gateway-data-redaction.md` 和测试；不触碰 `runtime/upstream.rs`，可与当前其他未提交改动并行。
3. **P1-3（已完成）**：修改 `privacy/mod.rs`、`privacy/stream.rs` 与 `runtime/upstream.rs` 的 skip 响应收尾区域。当时该文件有另一会话的未提交改动（远端压缩重试），已等其提交后再合并，未回退或覆盖；实现后已在最新文件上重跑测试。
4. 每个阶段结束运行：
   - `cd tauri && cargo test --lib privacy --jobs 2`
   - `cargo test --lib coding::proxy_gateway:: --jobs 2`
   - `cargo check`
   - 根目录：`pnpm exec tsc --noEmit`、`pnpm test`、`pnpm run i18n:check`、`git diff --check`
5. 关闭路径专项回归（必须单独列在验收记录里）：
   - 隐私关闭 + 模型启用但未下载：请求成功，上游收到原文，无 `privacy`/`privacy_skip`；
   - 隐私关闭 + provider `skip_privacy`：请求成功，响应无 `privacy_skip`，日志按原开关记录；
   - 隐私关闭 + 配置了 `route_to`：不改写 model、不跳 provider、不登记 response ID；
   - 隐私关闭 + `previous_response_id`：上游原样收到，网关不查询 response store；
   - 隐私关闭 + WebSocket：帧内容和现有隐私关闭行为一致。

### 9.6 Review 检查清单

- [ ] `privacy.enabled = false` 时 `begin` 仍是无副作用早退；新增代码没有在早退前读 body、模型或 response store。
- [ ] P1-2 只在 `policy.model.is_some()` 时生效；Preview/Log 显式跳过模型。
- [ ] 模型失败信息只含稳定 code，不含请求文本、模型输出、插件 stderr。
- [ ] 模型失败不会触发 failover/重试，也不会被 `route_to` 绕过；显式 `skip_privacy` 按 unmasked 路由不运行模型，但 `block` 仍优先。
- [ ] P1-3 只登记真实 `id`，只绑定最终成功 provider；不同 provider/session 的既有错误语义不变。
- [ ] SSE 观察器逐字节透传，任何解析/缓冲异常都不改变流、不返回错误。
- [ ] skip/route_to 请求仍不保存 body/headers；response ID 不落盘、不进日志。
- [ ] 关闭路径专项回归全部通过，且与改动前的请求/响应/日志行为一致。

## 10. 工作包 B 实施记录：broken/busy 与本地模型工程化（已完成，2026-12-06）

### 10.1 broken vs busy

- **Broken → 400 阻断**：`NotDownloaded`、`RuntimeUnavailable`、`Download`/`DownloadBusy` → `unavailable`；`Load` → `load`；`Inference`/崩溃/坏帧 → `inference`；插件 manager 缺失同样 `unavailable`。`begin` 有 block 动作时直接失败，否则由 `prepare` 失败；只输出 `privacy_model_failed: <code>`。
- **Busy → 不阻断**：正常 `STRICT_SCAN_BUDGET=15s`；超时写进程级 `behind=now+60s`，窗口内 `BEHIND_SCAN_BUDGET=2s`；任一完整扫描成功清除 `behind`。超时保留已扫描 span、规则覆盖其余文本、`detail.model_failed=timeout`；worker 继续完成当前文本并写缓存。
- **Truncated → 不阻断**：超过 512 KiB 或 token 上限时只扫描前缀、保留 span、规则覆盖其余文本、`detail.model_failed=truncated`。
- 预览/日志副本只跑规则，且日志改走轻量 `redact_log_with_policy`，不再构造完整 `PrivacyRequest`；`RedactMode::Log` 已删除。

### 10.2 跨请求缓存与批量扫描

- 新增 `privacy/model_cache.rs`：进程内 LRU 20,000 条，key `(model_id_hash, sha256(text))`，value 保留原始 score 的 span，不存明文；2 秒防抖原子写 `<privacy_models_dir>/found-<model_slug>-<rev>.bin`（temp + `sync_all` + rename，magic/version/model hash），损坏或模型不符时静默为空；阈值变化不重扫。
- `ModelDetector` 新增 `scan_batch(texts, min_score, budget)`；`PrivacyRequest` 先用 `BusinessTextCollector` 一次遍历收集全部业务文本，一次 batch 填充 `ModelRequestCache`，`transform_value`/`first_blocked_value`/`route_to_would_mask` 后续只查请求缓存（上限 128 条）。
- `pf-serve` 协议真正批量：`encode_scan_requests` 写 `u32 count` + 每文本 `(u32 len + bytes)`，`decode_scan_responses` 按 count 分组读取；单文本 helper 保留兼容/测试。插件缓存使用完整 model id + 权重路径 revision；每个文本完成即写缓存，即使外层请求已超时。

### 10.3 跨平台按需 ONNX Runtime

- 删除仓库内 17.25 MB `tauri/resources/onnxruntime/onnxruntime.dll`，移除 `include_bytes!`；新增 `privacy/onnx_runtime.rs`。
- 平台 wheel 固定为 Microsoft PyPI `onnxruntime==1.31.0` cp312：Windows x64/aarch64、macOS aarch64、Linux x64/aarch64；记录精确 archive 大小、sha256 与 zip 内条目，校验后解压到 `<privacy_models_dir>/runtime/` 并写 `.sha256` marker。
- 解析顺序：`AI_TOOLBOX_ONNXRUNTIME_PATH` 有效文件 → marker 匹配的托管副本；不支持平台返回 `RuntimeUnavailable`，手动 env 仍可用。始终 `ort::init_from(绝对路径)`，禁止 `ort::init()`。
- `PrivacyModelStore::download` 同时下载运行时与三个模型文件，进度合并；模型齐全但运行时缺失时状态为 `runtime_missing`，不报 `ready`。下载使用 `crate::http_client`（30s 连接 / 600s 总超时，带代理），禁止裸 `reqwest::Client::new()`。

### 10.4 工程化清理

- `PrivacyModelStore::new` 不再启动 worker，首次扫描时懒启动；`ProxyGatewayState` 与 `PrivacyRuntime` 共享同一个 `Arc<PrivacyModelStore>`（保留 `PrivacyRuntime::new` 供单元测试）。
- 插件空闲监控在首次 `spawn_running_process` 时启动（`AtomicBool` 保证一次）。
- 内置/插件模型统一走 `PrivacyModelDispatcher`，移除 `mod.rs` 的 `plugin:` 前缀硬分支。
- `PrivacyUsageTracker` 封装 `usage_provider_type`、`usage_input_from_delta`、`usage_start_input_authoritative`、`usage_gateway_generated`、`usage`。
- `PrivacySettingsUpdate` 加 `#[serde(deny_unknown_fields)]`，移除 `PRIVACY_SETTING_FIELDS` 白名单；保留 `{}` 与未知字段 400 的契约。
- 新增 `scan_route_to_hits(body) -> Option<Vec<PrivacyHit>>` 作为 route_to 预扫描摘要（不生成占位符/不写生产映射），`route_to_would_mask` 委托它；`PrivacyHit.placeholder` 为空，preview 仍不含原值。

### 10.5 验证

工作包完成时执行并通过：

```bash
cd tauri && cargo test --lib coding::proxy_gateway::privacy --jobs 2
cargo test --lib control_api::routes_settings --jobs 2
cargo check --lib
wsl -d Debian -e bash -lc 'cd /mnt/d/GitHub/ai-toolbox/.claude/worktrees/fix-privacy-architecture/tauri && cargo check --lib'
cd .. && pnpm exec tsc --noEmit
pnpm run i18n:check
pnpm run test:web
git diff --check
```
