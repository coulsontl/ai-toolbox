# 模型资源说明

## 一句话职责

- `tauri/resources/` 存放会被后端在编译期嵌入的模型默认数据资源；这里的 JSON 不是运行时缓存副本，而是本仓随版本发布的 bundled defaults。
- `tauri/resources/onnxruntime/README.md` 记录可选本地脱敏模型使用的 ONNX Runtime 1.31.0 动态库来源。仓库**不再**随包携带 `onnxruntime.dll`：`privacy/onnx_runtime.rs` 在用户下载模型时按平台从 Microsoft PyPI 拉取固定版本 wheel，校验文件大小与 SHA-256 后解压到 `<privacy_models_dir>/runtime/`，并用 `.sha256` marker 标记有效版本；也可用 `AI_TOOLBOX_ONNXRUNTIME_PATH` 指定外部库。Windows/macOS/Linux 均走按需下载，其他平台只能手动指定路径。**不能**替换成静态库（见 README 的 MSVC STL 链接说明）。运行时缺失时本地模型状态为 `runtime_missing`，启用模型时实时请求严格失败，规则脱敏照常。

## Source of Truth

- `preset_models.json` 是预设模型默认数据（L1 curated）的源码来源。`tauri/src/coding/preset_models.rs` 通过 `include_str!` 在编译期嵌入它；应用启动后前端先读 app data 里的缓存，再回退到这里的 bundled defaults，随后后台拉远端最新版本更新内存和缓存。后端运行期索引同样按「合法 app data 缓存优先，否则 bundled defaults」加载，并保留文件分组与数组顺序。
- `non_chat_preset_models.json` 是非 Chat 模型预设（模型路由 + 自定义渠道预设表，顶层 JSON 数组）的唯一源码来源。`tauri/src/coding/preset_models.rs` 通过 `include_str!` 在编译期嵌入它；运行时 app data 里的同名文件是远端刷新缓存，后端 `load_cached_non_chat_preset_models` 优先返回合法缓存否则回退 bundled defaults，`fetch_remote_non_chat_preset_models` 从 GitHub raw 主源（失败自动回退 jsDelivr 镜像）拉取、校验后原子写入缓存；前端启动加载缓存并后台热更新 `NON_CHAT_PRESET_MODELS` 与动态索引。解析结构严禁 `deny_unknown_fields`（必须容忍未来新字段）。条目顺序即前端预设选择和展示顺序，不要按字母重排。
- `models.dev.json` 是 L2 models.dev catalog 的 bundled 默认数据来源（与 Kimi provider catalog add 同源）。`tauri/src/coding/open_code/free_models.rs` 通过 `include_str!` 在编译期嵌入它；运行时 app data 里的 `models.dev.json` 是唯一的磁盘缓存（写入有效 `providers` 对象与 `updated_at`），不是本仓编辑入口。`load_effective_models_dev_catalog()` 优先返回合法缓存（`source="cache"`），否则回退 bundled（`source="bundled"`, `updated_at=None`）；`refresh_models_dev_catalog` / `fetch_and_update_all_providers` 写缓存成功后会同时失效 `preset_models` 运行时索引与 Kimi catalog index，下一次查询即读取新数据，不要另建第二份 models.dev 缓存文件。
- `model_pricing_v2.json` 是 Gateway 官方模型定价默认数据的唯一源码来源（单一 JSON 数组：每项基础价与可选 `context_tiers` 分档；无分档模型省略 `context_tiers` 键）。`tauri/src/db/model_pricing_seed.rs` 通过 `include_str!` 编译期嵌入它，并在 SQLite migration 后按缓存 → 内置顺序增量补齐 `model_pricing` 表：缺失行 `INSERT OR IGNORE`（带上条目自带的 `context_tiers`），已有行仅在首次未配置分档（`context_tiers = '[]'`）且基础四列仍等于官方默认价时一次性补齐并记录在 `settings/model_pricing_tier_backfilled`，之后即使用户清空分档也不会被重新写回，绝不覆盖用户改过的价格或自定义分档。远端同步同一份 `model_pricing_v2.json`（GitHub raw 主源 + jsDelivr 镜像）。升级后启动时由 `cleanup_legacy_cache_file` 删除 app data 遗留的 v1 `model_pricing.json` 缓存，只删不迁移。解析结构严禁 `deny_unknown_fields`（必须容忍未来新字段）。
- `gateway_provider_profiles.json` 是 Gateway 内置供应商 endpoint 默认数据的源码来源。`tauri/src/coding/proxy_gateway/provider_profiles.rs` 通过 `include_str!` 编译期嵌入它；运行时 app data 里的同名文件是远端刷新缓存，用于前端启动后动态更新供应商列表、API 格式和 Base URL。
- `dsh_builtin_models.json` 是 dsh（DeepSeek Harness）内置渠道默认模型的源码来源。`tauri/src/coding/dsh/builtin_models.rs` 通过 `include_str!` 编译期嵌入它。它是**已安装 `@earendil-works/pi-ai` catalog 投影到 dsh `llm-pi-ai` route model profile schema** 的结果（键：`id`/`name`/`api`/`baseURL`/`contextWindow`/`maxTokens`/`reasoning`/`input`/`reasoningEfforts`/`compat`），用来在 dsh 运行时不在场时也能展示与编辑该渠道的默认模型。上游 `thinkingLevelMap` 中值为 `null` 的档位在本文件里**不写键**（缺失即表示不支持）。当前包含 `deepseek` 与 `google`（Gemini 官方渠道）两组；新增厂商时只从已安装 pi-ai 包实际提取，不要凭记忆补。
- `dsh_provider_catalog.json` 是 dsh 全部内置 route 的默认协议、Base URL 与认证方式的事实源。`tauri/src/coding/dsh/provider_catalog.rs` 通过 `include_str!` 编译期嵌入它；新增供应商时前端用它识别内置厂商、预填厂商默认地址并提示 `api-key` / `extra-env` / `oauth-only` 认证差异。它与 `dsh_builtin_models.json` 都由 `scripts/generate-dsh-provider-resources.mjs` 从 `@earendil-works/pi-ai@1.1.0` 的 `dist/providers/data/*.json` 生成；升级 pi-ai 时重新运行脚本，不要手工编辑。
- `scripts/generate-dsh-provider-resources.mjs` 只读取 pi-ai 包的 JSON 数据，不导入或执行包代码。它生成的 `dsh_provider_catalog.json` 必须覆盖 `tauri/src/coding/dsh/constants.rs` 的 41 个 route；改名单时同时改脚本里的 `PROVIDER_KEYS`，Rust 测试会校验两边一致。
- 备份/恢复里读写的 `preset_models.json`、`non_chat_preset_models.json`、`models.dev.json`、`model_pricing_v2.json`、`gateway_provider_profiles.json` 都是 app data 缓存文件；不要把这些缓存链路误认为仓库内 `tauri/resources/*.json` 会被运行时直接原地改写。
- 上述 5 份远端资源（`preset_models.json`、`non_chat_preset_models.json`、`gateway_provider_profiles.json`、`model_pricing_v2.json`、`models.dev.json`）均由共享后台调度器 `coding::resource_refresh` 每 12 小时自动刷新：桌面版与无头 Docker 服务端启动后延迟 60 秒执行首次检查，缓存文件 `modified` 距今不足 5 分钟时跳过当次拉取，`models.dev.json` 在 `source == "cache"` 且 `updated_at` 距今不足 6 小时时跳过；实际刷新成功时向前端广播 `remote-resources-refreshed` 事件（payload 为刷新资源 key 数组），前端据此重新加载对应本地缓存。

## 核心设计决策（Why）

- 这些 JSON 放在 `tauri/resources/`，是为了让应用在无网络、缓存缺失或远端拉取失败时仍有稳定的默认模型数据可用。
- `preset_models.json` 与 `non_chat_preset_models.json` 的数组顺序是用户可见语义，不只是排版。前端预设模型选择 UI 直接按数组顺序渲染，不会再做二次排序。
- `gateway_provider_profiles.json` 的 endpoint 是内置供应商默认 URL、API 格式、providerType 和 provider 兼容能力的事实源。前端保存内置供应商时只应持久化 `meta.gatewayProfile={tool,profileId,endpointId}` 引用和用户覆盖项，Base URL 继续使用表单中的用户可编辑值；不要把 `meta.apiFormat` / `meta.providerType` / `apiKeyField` / `reasoningField` / `defaultMaxTokens` / 图片策略 / `codexChatReasoning` 等 profile 派生快照写进 provider meta。
- Gateway provider 专属兼容能力必须通过 `gateway_provider_profiles.json` 的明确 profile/endpoint 暴露给用户选择，或通过用户显式 provider meta 配置启用；不要让 runtime 仅凭模型名猜测 provider。比如自定义渠道里 `model=deepseek-*`、`qwen*`、`MiniMax-*` 不应触发 DeepSeek/Qwen/MiniMax 专属请求改写。
- `gateway_provider_profiles.json` 的 `compat` 是 catalog 描述，不是 runtime 执行入口；但后端 validator 会拒绝未知 compat 名称，防止 profile 声明和 runtime 实现漂移。新增 compat 名称时必须同步更新 `tauri/src/coding/proxy_gateway/provider_profiles.rs` 的白名单、runtime adapter/测试和架构文档。

## 关键流程

```mermaid
sequenceDiagram
  participant Repo as tauri/resources/*.json
  participant Rust as Rust include_str! defaults
  participant Cache as App Data Cache
  participant UI as Frontend
  participant Remote as Remote JSON

  Repo->>Rust: compile-time embed
  UI->>Rust: load cached models
  Rust-->>UI: cache if valid, else bundled defaults
  UI->>Remote: background fetch latest preset models
  Remote-->>UI: latest JSON
  UI->>Cache: update cache
  UI-->>UI: refresh in-memory model lists
```

## 易错点与历史坑（Gotchas）

- 改 `preset_models.json` 时，不要只看“有没有这个模型”，还要看它在同组数组里的位置；顺序会直接影响预设标签展示顺序。
- 新增某个模型家族的新版本时，默认应放在对应旧版本前面，而不是机械地塞到整栏最前。比如 `qwen3.6-plus` 放在 `qwen3.5-plus` 前，`kimi-k2.6` 放在 `kimi-k2.5` 前。
- 给新模型补预设时，若需求是“参数和旧模型一样”，优先复制对应旧模型条目，只做 `id` / `name` 和必要顺序调整，不要顺手改能力字段。
- GPT-5.6 的三个正式 OpenAI 模型 ID 是 `gpt-5.6-sol`、`gpt-5.6-terra`、`gpt-5.6-luna`；`gpt-5.6` 只是路由到 Sol 的 alias，不要在预设里与 `gpt-5.6-sol` 重复展示。三者的 API reasoning effort 包含 `max`，但 `ultra` 是 Codex 将 `max` 推理与主动多智能体委派组合起来的客户端档位，不是普通 OpenAI/OpenCode `reasoningEffort` 值。
- `gpt-6.1-sol` 是 GPT-6 Sol 的升级版，预设里排在 `gpt-6-astra` 之后、`gpt-6-sol` 之前。它和 GPT-6.2 / GPT-6.3 代一样不能关闭思考：官方只支持 `low/medium/high/xhigh/max`，`none` 和 `minimal` 都不支持，所以 variants 只有 5 档；`gpt-6-sol` 支持 `none`，这个档位差异是有意的，不要为了对齐补齐成 6 档。价格与 `gpt-6-sol` 相同（$2/$10，cached input $0.10，cache write $2.5），长上下文（>272K）的 2x 输入 / 1.5x 输出分段计费不拆成第二套模型 ID，写在 `model_pricing_v2.json` 同一行的 `context_tiers` 中。
- `gpt-6.3-astra`（2026-12-11 发布，目前 GPT-6.3 唯一正式 API ID）排在 `@ai-sdk/openai` 最前、`gpt-6.2-astra` 之前：1.05M 上下文 / 128K 输出，输入 `text/image/audio`（6.3 新增原生音频；视频理解是工具能力，不列为 modality），reasoning 五档 `low/medium/high/xhigh/max` 不能关闭（无 `none`/`minimal`）；价格 $8/$40、cache read $0.40、cache write $10（30 分钟档），>272K 长上下文倍率只记在 `model_pricing_v2.json` 同行的 `context_tiers`（基础价仍保留在基础字段），Fast 2x 不入价格表。
- MiniMax 预设在 `@ai-sdk/openai-compatible` 组，`MiniMax-M3.1-Flash`（2026-10-19 正式发布）排在 `MiniMax-M3` 之前。M3.1 Flash 的思考**不能关闭**：`effort` 只有 `low/medium/high/xhigh/max`，省略时默认 `max`，发 `none` 会被上游 400 拒绝，所以 variants 是五档且不含 `none`；`temperature` 为 `false`、输入含 text/image/video、1M 上下文、最大输出 512K（官方推荐 128K）。价格是固定 $0.15/$0.60、cache read $0.015，没有长上下文分段；M3 则是 ≤512K $0.30/$1.20、>512K 翻倍，表里只记基础档。`MiniMax-M3.1-Flash-Preview` 是同一模型的 Token Plan 预览 ID，不要作为重复预设展示。
- MiniMax-M4（2026-12-03）排在 `MiniMax-M3.1-Flash` 之前：1M 上下文、最大输出 262144，输入 text/image/video，reasoning 五档 `low/medium/high/xhigh/max` 且**不能关闭**（不提供 `none`）；价格 `0.80/3.10`、cache read `0.05`、cache write `0`。`model_pricing` 查询按大小写不敏感匹配，`MiniMax-M4` 是唯一 canonical 行，不要再补 `minimax-m4` 之类的重复 ID。
- GLM-5.4（2026-11-23）排在 `glm-5.3` 之前：1M 上下文、最大输出 131072，输入 text/image/video/pdf，reasoning 支持 `low/high/max` 三档；价格 `1.40/4.40`、cache read `0.26`、cache write `0`。
- Step 5（2026-12-01）排在 `step-3.7-flash` 之前：1M 上下文、最大输出 65536，输入 text/image/video，reasoning 支持 `low/medium/high/xhigh/max`；价格 `1.00/2.70`、cache read `0.10`，cache write 已含在 miss 输入价中，故记 `0`。
- Qwen4 35B-A3B（2026-12-04）排在 `qwen4-max` 之后：1M 上下文、最大输出 262144，输入 text/image/video，reasoning 四档 `none/low/high/xhigh`；价格 `0.06/0.36`、cache read `0.003`、cache write `0.075`。
- Gemini 3.6 / 3.7 / 3.8 Flash 与 Gemini 2.5 Pro 当前使用促销价 `0.75/3.75`、cache read `0.075`、cache write `0`；2027-01-01 恢复标准价 `1.50/7.50`、cache read `0.15`。Gemini 2.5 Pro 已于 2026-12-01 停用并转由 3.8 Flash 计费，所以两者同价。**到 2027-01-01 必须回来同时改这两组价格与 `model_pricing_seed.rs` 的 `PRICING_REPAIRS`。**
- DeepSeek V4 系列自 2026-08-16 起按峰时/闲时分档计费；`model_pricing` 没有时段维度，统一记录峰时挂牌价（`deepseek-v4-flash` / `deepseek-v4.1-flash` `0.3/1.2`、`deepseek-v4-pro` `1.32/3.96`、`deepseek-chat` / `deepseek-reasoner` `0.44/1.32`），cache read 同样取峰时值。models.dev 显示的是闲时半价，不要照它"修正"。
- `deepseek-v4.1-flash-1017` 是 DeepSeek V4.1 Flash 的 2026-10-17 快照：官方 API 仍用 `deepseek-flash` 别名，但 OpenRouter、DigitalOcean 等第三方会暴露带日期的 ID。预设按 `deepseek-v4-flash-0731` / `deepseek-v4-pro-0813` 的既有惯例，把它作为独立条目排在 `deepseek-v4.1-flash` 之后；规格与基础版一致（1M 上下文、384K 输出、text/image 输入、`low/high/max`），峰时价格同为 `0.3/1.2`、cache read `0.006`。
- `deepseek-v4.1-flash-1214` 是 DeepSeek V4.1 Flash 的 2026-12-14 更新快照：官方 API 仍用 `deepseek-flash` 别名，第三方会暴露带日期的 ID；规格与 `1017`/基础版一致（1M 上下文、384K 输出、text/image 输入、`low/high/max`），峰时价格同为 `0.3/1.2`、cache read `0.006`；预设排在 `deepseek-v4.1-flash` 之后、`deepseek-v4.1-flash-1017` 之前（新快照在前）。
- `model_pricing` 的查询是大小写不敏感的（`LOWER(model_id) = LOWER(?)`），新增行不要与已有行只差大小写。改已有默认价时，必须同时把 old/new 四列加进 `tauri/src/db/model_pricing_seed.rs` 的 `PRICING_REPAIRS`，否则老库不会更新；修复只在四列仍精确等于旧默认值时生效，用户手改过的行保持不动。
- xAI 官方模型预设放在 `@ai-sdk/xai`，不要因为 Grok 也兼容 OpenAI API 就塞进 `@ai-sdk/openai-compatible`。`grok-4.5` 是用户可见 canonical ID；`grok-4.5-latest` 和 `grok-build-latest` 可用于价格匹配，但不要作为重复预设展示。Grok 4.5 reasoning 不能关闭，只提供 `low`、`medium`、`high` 三档。当前预设为兼容 OpenCode 的成对 `limit` 约束，将 `contextLimit` 和 `outputLimit` 都设为 500K；这是产品兼容取值，不要表述成 xAI 已正式公布最大输出 token。
- 预设只要声明 `contextLimit` 或 `outputLimit`，两个字段就必须成对存在，避免 OpenCode v1 生成无法通过校验的半完整 `limit`。Step 3.7 Flash、Step 3.5 Flash 2603 和 Step 3.5 Flash 当前将 `outputLimit` 设为与 262K `contextLimit` 相同的兼容值；不要把该兼容值表述成厂商已正式公布的最大输出 token。
- `model_pricing_v2.json` 单行保存标准请求的基础单价与可选 `context_tiers` 长上下文分档；不要通过伪造第二套模型 ID 表达长上下文倍率。GPT-5.6 输入超过 272K token 后的输入/输出倍率只写在同行 `context_tiers` 中，未填写的档位字段继承基础价。OpenAI 官方单独公布的 cache write 单价仍写入 `cache_creation_cost_per_million`，实际是否产生该费用取决于 usage 是否提供 cache creation token。
- Claude Sonnet 5 和 Sonnet 5.5 的官方标准价都是 `$2 / $10`（5m cache write `2.50`）：Anthropic 已确认原定 2026-09-01 生效的 `$3 / $15` 涨价取消，`$2 / $10` 成为标准价。不要按旧公告把它"修正"回 `3 / 15`。但两者的 cache read 已在 2026-10-07 分叉：随 Haiku 5.5 发布，Sonnet 5.5 的 cache read 从 `0.20` 降到 `0.10`，Sonnet 5 仍是 `0.20`。当时官方定价文档页尚未同步这次降价，不要照它把 Sonnet 5.5 "修正"回 `0.20`。
- `claude-opus-5-6` / `claude-sonnet-5-6`（2026-12-21 发布）分别排在 `claude-opus-5-5`、`claude-sonnet-5-5` 正前方：1M 上下文 / 128K 输出、text/image/pdf 输入、adaptive thinking 常开不可关闭，`low/medium/high/xhigh/max` 五档（默认 medium，`display: summarized`）。价格与 5.5 相同（Opus `4/20`、cache read `0.20`、5m cache write `5`；Sonnet `2/10`、cache read `0.10`、5m cache write `2.50`），无长上下文加价，不写 `context_tiers`；Fast mode 2x 不入价格表。
- `kimi-k3.2-flash`（2026-12-22 发布）排在 `kimi-k3.1-pro` 正前方：1M 上下文 / 1M 输出、text/image/video 输入，reasoning 始终开启不可关闭，variants 只有 `low/medium/high/xhigh/max` 五档（Kimi API 平台 `reasoning_effort` 口径、默认 max，无 `none`；Kimi Code 的 `k3.2-flash` 端会映射为 low/high/max），固定 temperature 1.0 故不写 `temperature` 字段。价格 `0.30/1.20`、cache read `0.006`、5m cache write `0.30`（1h write 不入表），无分档；`k3.2-flash` 是 Kimi Code 的别名价格行，与 canonical 行同价，不重复进预设。
- `gpt-6.2-cyber`（2026-12-21 发布，仅 Daybreak Red 审批组织可用）只进 `model_pricing_v2.json`、不进 `preset_models.json`（同 Mythos / `gpt-5.6-cyber` 惯例）：1,050,000 上下文 / 922,000 最大输入 / 128,000 最大输出、text-only、reasoning。基础价（≤272K input）`40/200`、cached input `2`、30m cache write `50`；>272K 写同行 `context_tiers`（`over_tokens: 272000`，`80/300/4/100`）。
- Mistral 5 Flash / Nano 各保留 `mistral-5-flash`/`mistral-5-0-flash` 与 `mistral-5-nano`/`mistral-5-0-nano` 两行同价 ID（官方模型页同时列出两种写法，且 Mistral 不走前缀匹配）：Flash `0.21/0.60`、cache read `0.025`；Nano `0.105/0.30`、cache read `0.0125`；cache write 均为 `0`。Muse Wonder 1.0（`4/20`、cache read `0.20`）与 Muse Spark 1.3（`1.25/4.25`、cache read `0.15`）为 Meta 预设默认模型。Hy4 系列记腾讯云国际站美元标价：`hy4` `0.834/2.501`、cache read `0.042`；`hy4-flash` 与网关写法 `hy4.1-flash` 同价 `0.07/0.281`、cache read `0.003`（**`hy4` 行不能省**，缺了它裸名 `hy4` 会按 Flash 计价）。Doubao Seed 2.2 Turbo 同时保留横线 `doubao-seed-2-2-turbo` 与 Coding Plan 点号 `doubao-seed-2.2-turbo` 两行：`0.42/2.1`、cache read `0.021`、cache write `0`。以上均无分档，cache write 为 `0`。
- Gemini 4 Argon 已于 2026-12-15 停用（旧项目请求转到 `gemini-4-carbon`，新项目不可调用），因此从 `preset_models.json` 的 `@ai-sdk/google` 组移除，只保留 `gemini-4-carbon`；`model_pricing_v2.json` 与历史用量仍保留 `gemini-4-argon` 元数据与价格行，不要一并删除。
- Kimi For Coding（`kimi-for-coding`，K2.8 Preview）官方各档会员上下文均为 1M：`gateway_provider_profiles.json` 的 `kimi_coding` profile 在 codex / gemini / grok 三处 `modelCatalog.models` 的 `contextWindow` 均为 `1048576`。高速版 `kimi-for-coding-highspeed` 仍是 256K，本仓未内置该预设；Kimi CLI 投影的保守兜底 `262144`（`tauri/src/coding/kimi/constants.rs`）与前端 Kimi CLI 表单默认值不属于本预设，不要混改。
- Fable 5.1 / Mythos 5.1 的 `cache_read_cost_per_million` 官方就是 `0.25`（基础输入价的 0.025x，其余模型通常是 0.1x）；不要把它当成笔误"修正"回 `1.00`。同代模型的 `cache_creation_cost_per_million` 仍按官方 5m 档 `12.50` 填写。
- Mythos 家族（`claude-mythos-5` / `claude-mythos-5-1` / `claude-mythos-5-2`）按惯例只进 `model_pricing_v2.json`，不进 `preset_models.json`：该家族仅对通过验证的组织开放，预设列表不展示。其中 `claude-mythos-5-2`（2026-11-09 发布）与 Fable 5.2 同规格同价：`8/40`、cache read `0.20`、cache write `10`。Fable 家族则两处都维护。
- Claude Haiku 5.5（`claude-haiku-5-5`）官方按 prompt 长度分两档计费：10 万 token 以内 `$0.10 / $0.50`（cache read `0.01`、5m cache write `0.125`），超过 10 万 token 为 `$0.50 / $2.50`（cache read `0.05`、5m cache write `0.625`）。与 GPT-5.6 的长上下文倍率同理，`model_pricing_v2.json` 的基础价字段写 ≤10 万 token 的基础档，超过 10 万 token 的档位写在同行 `context_tiers`（`over_tokens: 100000`），不要为高档位伪造第二个模型 ID。
- OpenCode 的 `@ai-sdk/anthropic` 预设必须按模型代际维护 reasoning variants，不能把所有 Claude 模型套成同一结构：Sonnet/Opus 4.6 及之后使用同级的 `thinking: { type: "adaptive" }` 与 `effort`；Opus 4.7+、Sonnet 5、Sonnet 5.5、Haiku 5.5、Fable 5、Fable 5.1 还要提供 `xhigh`，并设置 `display: "summarized"` 避免默认省略思考文本；Opus 4.5 使用 `effort` 但不启用 adaptive；Sonnet 4.5、Haiku 4.5、Opus 4.1、Sonnet 4 和 Sonnet 3.7 继续使用 `thinking: { type: "enabled", budgetTokens }`。Haiku 5.5 是首个支持 `effort` 的 Haiku，不要沿用 Haiku 4.5 的固定预算结构。`effort` 是 `thinking` 的同级字段，不能放进 `thinking` 对象。
- 更新 Claude 预设时，同时核对 models.dev 的 `reasoning_options`、context/output limit 与当前 OpenCode provider variant 生成逻辑；只看 Anthropic API 支持范围不够，因为 OpenCode 会按 provider SDK 和具体模型代际生成不同参数形状。
- 不要在这里记录“远端缓存刷新后也许会覆盖本地顺序”之类推测；判断最终线上效果时，要先区分当前看到的是 bundled defaults 还是 app data / 远端缓存数据。
- 新增 Gateway provider compat 后要同步更新 `gateway_provider_profiles.json`，否则用户只能走自定义渠道，runtime 也不应靠模型名 fallback 补偿这个缺口。模型名可以作为已识别 provider 内部的能力细分条件，但不能作为 provider 身份识别条件。
- `tools.gemini` 可以从 `tools.codex` 的同 target endpoint 派生基础 URL/API 格式/providerType/model 信息，但不能复制 Codex-only `codexChatReasoning`；Gemini CLI provider 只保存 `gatewayProfile` 引用和用户覆盖项，runtime 从 `tools.gemini` 动态解析自身会用到的 effective meta。

## 跨模块依赖

- `tauri/src/coding/preset_models.rs` 依赖 `preset_models.json` 作为 L1 编译期默认数据，并向全局模型查询提供 L1+L2 热刷新运行时索引（L1 curated 优先且不向 L2 穿透：L1 已声明但缺失的字段仍返回空，不会借用 models.dev；只有 L1 不存在的 id 才按 preferred npm → 官方 provider 白名单 → 完整度回退到 L2 models.dev catalog）。它向前端暴露加载缓存、远端刷新以及 `get_models_dev_catalog_status` / `load_models_dev_catalog_presets` / `refresh_models_dev_catalog` 命令；远端缓存刷新后必须调用 `invalidate_runtime_indexes()`。
- `tauri/src/coding/codex/commands.rs` 通过 `coding::preset_models::display_name_for_model_id` 生成 Codex model catalog 的 `display_name` 回退（显式 `displayName` → 预设名称 → 原始 id）。该查询读取同一份热刷新有效索引（L1 curated 优先，L1 缺失字段不穿透，未知 id 才回退 L2 models.dev）；重复 id 在 L1 按 JSON 分组顺序取先出现的 name，在 L2 按 preferred npm / 官方 provider 顺序 / 完整度选取 canonical 条目。
- `tauri/src/coding/open_code/free_models.rs` 依赖 `models.dev.json` 作为 OpenCode 默认模型数据与 L2 有效 catalog 来源（`load_effective_models_dev_catalog`、`refresh_models_dev_catalog_cache`）。app data `models.dev.json` 是唯一磁盘缓存；缓存刷新成功必须同时失效 preset 运行时索引与 Kimi catalog index。
- `tauri/src/coding/kimi/preset_models.rs` 的 base-url 预设匹配同样读取有效 models.dev catalog，并使用可热失效的解析索引。
- `tauri/src/db/model_pricing_seed.rs` 依赖 `model_pricing_v2.json` 作为 Gateway 官方模型定价与长上下文分档的唯一默认数据；运行时缓存 / 内置 / 远端同步只增量插入缺失行，只对首次未配置分档且基础价仍为官方默认值的已有模型一次性补齐分档，不覆盖用户改过的价格、自定义分档或主动清空的分档。
- `tauri/src/coding/dsh/builtin_models.rs` 依赖 `dsh_builtin_models.json`，`tauri/src/coding/dsh/provider_catalog.rs` 依赖 `dsh_provider_catalog.json`。前端不直接读这两个文件，只消费 `read_dsh_runtime_config` 返回的 `builtinProviders` / `catalogApi` / `catalogBaseUrl` 与内置模型目录。
- `web/app/providers.tsx` 在启动时先加载 preset models / non-chat preset models / Gateway provider profiles 本地缓存，再异步拉远端并更新前端内存态，同时监听 `remote-resources-refreshed` 事件热同步本地缓存。
- 备份恢复模块会单独备份和恢复 app data 下的 `preset_models.json`、`non_chat_preset_models.json`、`models.dev.json`、`model_pricing_v2.json` 与 `gateway_provider_profiles.json` 缓存文件。

## 典型变更场景（按需）

- 改 `preset_models.json` 时，至少检查：
  - 是否仍是合法 JSON。
  - 模型放在了正确分组。
  - 相对顺序是否符合用户可见展示语义。
- 改 `models.dev.json` 时，至少检查：
  - 变更是否真的是 OpenCode 默认模型数据，而不是应该改运行时缓存或远端源。
  - `tauri/src/coding/open_code/free_models.rs` 的默认读取路径和筛选语义是否仍成立。
- 改 `dsh_builtin_models.json` 时，任何增量都必须**从已安装的 `@earendil-works/pi-ai` 包实际提取**（`dist/providers/data/<provider>.json`），不能凭记忆补字段或模型：字段拼写（`baseURL`、`thinkingFormat`、`maxTokensField`）与档位集合会随 pi-ai 升级漂移，凭印象写出的内容不会被 dsh 接受，也不会被我们的展示层发现。优先运行 `node scripts/generate-dsh-provider-resources.mjs --pi-ai-dir=<package>`，它会同时刷新 `dsh_provider_catalog.json`。
- 改 `dsh_provider_catalog.json` 时，不要手工修 API 名单：脚本生成的 `api`/`baseUrl` 来自 pi-ai 每个 provider 的首个 chat 模型；只有 `auth`（`api-key`/`extra-env`/`oauth-only`）是脚本里的人工事实，改认证行为时同时核对对应 provider 的 `dist/providers/<provider>.js` auth 定义。
- 改 `model_pricing_v2.json` 时，至少检查：
  - 是否仍是合法 JSON 数组。
  - 每个对象字段是否与 SQLite `model_pricing` 表一致，基础成本字段是否仍是非负数字字符串；可选 `context_tiers` 每档 `over_tokens > 0`、同模型阈值不重复、至少一项非空价格且价格为非负十进制字符串，无分档模型省略该键。
  - 新增默认价格不会覆盖用户已有行；修正已存在模型的官方价格不会自动改写老用户数据库；分档补齐只作用于首次未配置分档（`context_tiers = '[]'`）且基础价仍为官方默认值的行，并按模型一次性记录。
  - 新增 preset 必须同任务补价格行：`usage_stats.rs` 的 `every_published_preset_model_resolves_to_model_pricing` 会逐个断言每个 published preset id 都能命中 `model_pricing`，漏配直接红。只能靠图片生成模型豁免，豁免集是 `usage_stats.rs` 里的 `UNPRICED_PRESET_MODEL_IDS`（当前仅 `gemini-2.5-flash-image`），且只允许追加 `*-image` 的 id。
  - Codex client 的模型列表不都来自 preset：远端 catalog（router-for-me 的 `models.json`）里还有 `kimi-k2.8`、`grok-4.7-build-fast`、`codex-auto-review` 等只有上游才认识的名称。`codex-auto-review` 是占位 id（网关会把 auto-review 请求改写成渠道自己的 review/默认模型），**永远不要给它编价格**；其余远端别名在拿到可信官方单价前也不要凭名字套用同族价格。
  - 解析结构严禁 `deny_unknown_fields`；只收录有官方依据的分档模型，未列出的档位价格字段继承基础价，不要为高档位伪造第二个模型 ID；`db::model_pricing_seed::tests::bundled_model_pricing_v2_includes_context_tiers` 会校验内置文件结构与代表模型档位。

## 最小验证

- 修改任一 JSON 后，至少做一次 JSON 合法性校验。
- 修改 `preset_models.json` 后，至少复核消费端是否仍按数组顺序直出，没有额外排序。
- 修改模型限制后，必须确认所有预设的 `contextLimit` 与 `outputLimit` 仍然成对存在。
- 修改 GPT-5.6 预设或共享思考等级时，至少确认三个 canonical ID 的顺序与 `none/low/medium/high/xhigh/max` variants，并确认 Pi 前后端仍能保留 `max`、拒绝把 `ultra` 当成普通 thinking level。
- 修改 `gpt-6.1-sol` 或它和 `gpt-6-sol` 的相对顺序时，至少确认它仍在 `gpt-6-sol` 正前方，且 variants 保持 5 档（没有 `none`）。
- 修改 Claude 5.5 代预设时，至少确认它排在上一代同档模型正前方（`claude-sonnet-5-5` 在 `claude-sonnet-5` 前、`claude-opus-5-5` 在 `claude-opus-5` 前、`claude-haiku-5-5` 在 `claude-haiku-4-5-20251001` 前），且 variants 是 `low/medium/high/xhigh/max` 五档 adaptive + `display: summarized`。
- 修改 Claude 5.6 预设时，至少确认 `claude-opus-5-6`/`claude-sonnet-5-6` 紧挨在对应 5.5 模型正前方、variants 仍是五档 adaptive + `display: summarized`，并确认价格行与 5.5 同价（cache read 为 Opus `0.20` / Sonnet `0.10`）、无 `context_tiers`。
- 修改 `kimi-k3.2-flash` 预设时，至少确认它紧挨在 `kimi-k3.1-pro` 正前方、五档 `reasoningEffort` 不含 `none`、不声明 `temperature`，并确认价格表同时有 `kimi-k3.2-flash` 与 `k3.2-flash` 两行且同价。
- 修改 `gpt-6.2-cyber` 价格时，至少确认它只出现在 `model_pricing_v2.json`（不在预设里），基础价与 >272K `context_tiers` 与 `model_pricing_seed.rs` 断言一致。
- 修改 Grok 4.5 预设时，至少确认它位于 `@ai-sdk/xai`，只展示 canonical ID，保留 500K context、500K compatibility output limit 与 `low/medium/high` 三档 reasoning。
- 修改 `@ai-sdk/anthropic` Claude 预设后，至少运行 `cargo test coding::preset_models::tests`，确认 adaptive、effort-only 与固定 budget 三类模型没有互相串用参数。
- 修改 `preset_models.json` 的 `id` / `name` 后至少跑 `cargo test --lib preset_models`：`display_name_lookup_covers_bundled_ids_and_rejects_unknown_ones` 会逐个断言每个 bundled id 仍能查到自己的 name，重复 id 或漏写 `name` 会直接暴露。
- 修改 `model_pricing_v2.json` 后，至少跑一次 `cargo test model_pricing_seed` 或等价测试，确认 bundled JSON 可解析、未知字段兼容，且 seed 仍是缺失行 `INSERT OR IGNORE` / 已有行只做一次性空分档补齐语义。
- 如果本轮同时改了缓存/远端刷新链路，还要额外区分 bundled defaults、app data cache 和 remote fetch 三条路径分别验证。
