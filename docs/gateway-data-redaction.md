# Gateway 数据脱敏（issue #347）

## 行为与入口

默认关闭。在 **网关 → 设置** 的右列，“接管状态”与“日志与统计”之间提供“数据脱敏”。总开关自动保存；原生 Modal 提供内置规则、自定义字面量/正则、精确值白名单和本地测试。规则弹窗一次保存，不覆盖总开关；关闭时仍能编辑与测试。测试不调用模型，不保存测试文本。

启用后，用确定性占位符 `__AITB_PRIV_<16 位小写十六进制>__` 替换发往上游的敏感业务文本，并在返回客户端前还原响应文本及工具参数。占位符由持久化的 32 字节 HMAC-SHA256 密钥对原值计算，同一原值在后续轮次、重试、重启和匿名请求中得到同一 token，避免破坏 prompt cache；密钥保存在 `<gateway_root>/state/privacy-key`（Unix 权限 `0600`），不落库、不进日志。只覆盖经过本机网关的请求，不修改原始 CLI 文件或已在上游保存的历史。请求详情只展示实际命中、还原或失败的信息，不增加列表列或统计图表。

内置默认启用凭据/访问令牌、PEM/OpenSSH 私钥、密码赋值和含密码的连接串；邮箱、IPv4 与 12 类个人信息规则按需启用（个人信息规则默认关闭）。凭据覆盖 JWT、Google、AWS、Stripe、GitLab、Hugging Face、Groq、xAI、npm、PyPI、Cloudflare、SendGrid、Ark、GitHub、Slack、OpenAI 及 `Authorization`/`Cookie` 头；`sk-hynix-...` 这类普通词组（大小写拼写均含）不会误判。密码规则支持中英文赋值，并跳过类型名、模板、环境变量、绝对路径和纯标点；`*_KEY` 形式还排除 `CACHE_KEY`/`SORT_KEY`/`PUBLIC_KEY`/`PROMPT_CACHE_KEY`/`PRIMARY_KEY`/`FOREIGN_KEY` 等常见标识符，避免把 `cache_key`、`sort_key`、`public_key` 当作凭据。连接串只替换密码，跳过同名用户、测试凭据和模板。它是明确规则驱动的文本处理，不承诺识别所有自然语言个人信息。文本规则优先级越高越先匹配，重叠范围只替换一次；自定义正则替换完整匹配，命名捕获组不会缩小替换范围。启用密码规则时，结构化业务对象的凭据字段按整个值处理。白名单在 trim + ASCII 小写后比较命中值，不使用通配符，并在整段文本中保护命中的子串；正文脱敏时白名单优先于已知值映射，前一轮已生成 token 的值也不会被赎回。

## 策略层（M1）

`PrivacySettings` 新增 `actions`、`words`、`words_any_case`、`words_whole`、`notify_masked`，全部 `serde(default)`；旧记录不需要迁移。

### 命中提醒（系统通知）

`notify_masked=true` 时，每个完成的请求最多发送一条桌面通知（`runtime/privacy_notify.rs`），HTTP 与 Codex Responses WebSocket 轮次共用同一入口。发送条件：响应带有本次请求的隐私映射、`matched_values + warned_values > 0`，且请求开始时固定的策略快照开启了提醒；不按请求重新读数据库。通知正文固定为英文，只包含数量与 kind 汇总，例如 `Masked 3 values (EMAIL 2, API_KEY 1); 1 sent as written`，不含原值、preview 或 rule id。`mask` 与 `warn` 会触发通知，`block` 在转发前已拒绝请求、没有响应映射，因此不通知。预览命令和应用内连通性测试不发送通知。通知失败只写 `log::warn!`，不影响响应；没有通知系统的运行环境（如单元测试）直接跳过。

Windows 开发版（未打包）通过 `tauri-plugin-notification` 发出的通知，通知来源显示为 PowerShell 而不是应用名，这是插件的已知限制；打包安装版不受影响。

### 类别与动作

每个命中都带一个稳定的 kind。内置规则映射：`credentials` 拆成 `API_KEY`（独立 API key 形态）与 `TOKEN`（JWT、`Authorization`、`Cookie`）；`private_keys` → `PRIVATE_KEY`，`passwords` → `PASSWORD`，`connection_strings` → `SECRET`，`email` → `EMAIL`，`ip` → `IP`；脱敏词 → `TERM`（priority 120，`by=word`）；自定义规则 → 其 `value_kind`（默认 `CUSTOM`，清洗规则见下）。两组 `credentials` 规则仍挂在 builtin id `credentials` 下，`PrivacyDetail.rules` 的 key 继续使用 builtin id 或自定义 rule id，不改成 kind。

`actions: kind -> mask|warn|block`，缺省 `mask`。`block` 在 `PrivacyRuntime::begin` 扫描请求正文时失败，返回现有 `privacy_request_blocked` 错误，消息只包含 `kind` 与 `rule id`，不含原值；预览路径同时给出 `PrivacyDetail.blocked=true`。`warn` 保留原值发往上游，但照常记录命中并增加 `warned_values`；`mask` 保持原替换行为。同一请求中 `block` 优先于 `warn`/`mask`，`warn` 与 `mask` 可以按 kind 共存。白名单仍优先：被白名单保护的整值或子串不产生命中，也不触发任何动作。日志副本不遵循动作，始终 mask，避免 `warn` 把凭据写进 JSONL。

### 脱敏词与自定义规则

`words` 最多 500 项，每项 trim 后非空且 ≤200 字节；`words_any_case` 使用大小写不敏感构建，`words_whole` 要求匹配区间前后都不是 Unicode 单词字符（`is_alphanumeric` 或 `_`，CJK 同样按单词字符处理）。重复词按 trim 后精确去重。

`PrivacyCustomRule` 的既有 `kind` 继续表示匹配方式，新增 `prefix`：pattern 先 trim，长度按字符限制为 3–64（过短或过长返回 `privacy_rule_prefix_invalid: <rule id>`），编译为 `regex::escape(prefix) + [A-Za-z0-9_-]{8,}`，不锚定文本开头——任意位置出现「前缀 + 至少 8 个 key 字符」都会整段命中（对齐 Magpie）。新增 `value_kind` 表示命中类别：trim、ASCII 大写、空格/点/连字符转下划线、只保留 `A-Z0-9_`、去首尾下划线；为空回退 `CUSTOM`，超过 64 字节返回明确错误。

### 命中记录

`PrivacyDetail` 新增 `hits`、`warned_values`、`blocked`。`hits` 按首次命中顺序、同一原值只记一次，最多 200 条（超出只计数）；每条包含 `placeholder`（warn/block 为空串）、`kind`、`rule_id`、`by`（`rule`/`word`/`known`/`model`）、`action`、`preview` 和 `original_len`。`preview` 是 kind-aware 的：个人信息与词表类别（`PRIVATE_PERSON`、`PRIVATE_ADDRESS`、`EMAIL`、`IP`、`PHONE`、`ID_CARD`、`BANK_CARD`、`ACCOUNT`、`SSN`、`PASSPORT`、`IBAN`、`BIRTHDAY`、`MAC`、`SERIAL`、`USERNAME`、`HOSTNAME`、`BUCKET`、`TERM`）只保留第 1 个字符；其他类别（凭据/密钥/密码/自定义等）在长度 ≥16 时最多保留 4 个非随机前缀字符（仅 `A-Za-z`、`-`、`_`，遇到第一个非前缀字符或 `-`/`_` 后停止，至少 1 个）。preview 一律不保留尾部，长度 ≤2 的值输出等长 `*`，绝不包含完整原值；`original_len` 按字符数而不是字节数。

### 请求详情与仅内存原值对照（M3b）

请求详情「请求记录」tab 展示 `PrivacyDetail.hits`（kind/action/by/preview/原值长度/占位符），默认只显示 preview。只有用户显式点击「显示原值」才调用 `proxy_gateway_reveal_privacy_values(trace_id)`；命令返回与 hits 索引对齐的 `(string | null)[]`，抛错时保留界面上已有的内容，返回 `null` 时显示「原值已过期或不可用」。切换请求时前端卸载组件并丢弃在途结果。warn-only 请求会显示提醒放行数量，命中列表因上限被截断时给出提示。

原值只在进程内保存：`privacy/reveal.rs` 按最终 trace id 登记与 hits 索引对齐的原值，TTL 30 分钟、最多 256 个请求、总量 4 MiB、单值 64 KiB；同一 id 覆盖旧条目，超限从最旧淘汰，单值或剩余总预算放不下的位置以 `None` 返回。`PrivacyDetail`、JSONL、SQLite、应用日志与通知都不包含原值，`RevealStore` 不派生 `Debug`，也不打印原值。应用或网关重启后、超过 TTL 后，命令返回 `None`；原值不会因为日志保存、请求导出或数据库备份落盘。

`proxy_gateway_preview_privacy` 的 `detail` 自动包含这些字段。内部 `preview_settings` 入口接受完整设置：warn 显示原值不变并记录命中，block 显示 `blocked=true` 且不判失败（预览不会发送任何内容）。该命令签名保持 `rules + text` 不变；新增的 `proxy_gateway_preview_privacy_settings(settings, text)` 接受完整 `PrivacySettings`（含 actions/words），因此前端可以直接预览所有策略字段。它始终按 `enabled=true` 编译，不发送文本、不调用模型、不触发系统通知。`PrivacySettingsUpdate` 支持部分更新这些新字段，未传字段保持原值。

### 保留密钥格式（M1.5）

`PrivacySettings.keep_key_shape` 默认 `false`，旧记录零迁移；单独更新该字段也会重新校验并发布运行态策略。开启后只对 `API_KEY` 生效：从原值开头识别安全前缀 head，输出 `<head>__AITB_PRIV_<16 位小写十六进制>__`。head 只允许 ASCII 字母、数字、`-`、`_`、`.`，且 head 后必须还有内容；识别不到 head（纯十六进制、无分隔符前缀等）时退回普通占位符。识别顺序为先匹配内置 key 形态对应的多段前缀（`sk-proj-`、`sk-svcacct-`、`sk-ant-`、`sk-or-v1-`、`sk_live_`、`rk_live_`、`github_pat_`、`glpat-`、`hf_`、`gsk_`、`xai-`、`npm_`、`pypi-`、`cf*_`、`SG.`、`ark-`、`xox*-`、`gh[pousr]_`、`AIza`、`ASIA`、`AKIA` 等），再退回最多 4 个 ASCII 字母后紧跟 `-` 或 `_` 的形态（如 `sk-`、`hf_`）。

shaped token 的 hex 使用独立 HMAC 域（消息前缀 `shape\0`），因此同一原值的普通 token 与 shaped token 不会相同；确定性不变，同一原值在同一进程内始终得到同一形态。映射同时保留两类键：`by_original` 以完整原值为键指向实际发往上游的完整 token（head + marker），`by_token` 以 marker 为键保存去掉了 head 的尾部。`restore_text` 只把 `__AITB_PRIV_<hex>__` 还原为尾部，head 留在原文本中，所以普通/流式还原都不需要向前回看；完整原值仍在 known-values LRU 中，用于后续轮次重映射、日志副本和整流重建。`snapshot_pairs` 与 known-value 重映射都输出完整 emitted token。

已经发出过的 token 形态在进程生命周期内保持不变：先普通后开 shape、或反过来，都不会改写旧 token；开关只影响之后首次出现的值，关闭后新值恢复普通占位符。日志副本（`log_body`/`log_text`/`redact_log_text`）强制 mask，并在最终输出处剥离紧邻 marker 的已知 head，因此 JSONL 只出现 `__AITB_PRIV_<hex>__`，不会因为 shaped token 而保留 head。结构化凭据字段中的「已知 head + 精确占位符」会被识别为已脱敏，不会再次按 PASSWORD 整体替换；warn/block/allowlist/预览和日志语义不变，block 仍在 `begin` 阶段 fail-closed，错误中不含原值。

### 个人信息内置规则（M3a）

新增 12 个 builtin id，全部默认关闭，`PrivacyRules::default` 保持不变，因此旧策略不会因为升级而改变行为。规则集中在 `privacy/personal.rs`，编译时按 `builtin_rules(id)` 展开为普通 `CompiledRule`，沿用统一的优先级排序、重叠选择、确定性命中与还原链路；过滤函数在 `rule_accepts` 中二次校验。

| builtin | kind | 优先级 | 匹配与主要过滤 |
|---|---|---|---|
| `phone` | PHONE | 52 | 中国大陆 11 位手机号，支持 3-4-4 分隔和可选 `+86`/`86`；phone/mobile/tel/cell/contact/手机/电话/联系 字段词或非 ID 上下文的显式前缀接受；order/id/uid/编号/单号 等 ID 词（含 `order_id:`）、`#`、计数单位（`%`、bytes、ms、条、次 等）和 `/api/users/<数字>` 路径段拒绝。 |
| `id_card` | ID_CARD | 66 | 18 位身份证号；校验出生日期（1900–2099、真实日历）与 GB 11643 加权校验码，全同字符拒绝。优先级高于 `bank_card`，避免 18 位身份证被银行卡规则抢先。 |
| `bank_card` | BANK_CARD | 60 | 16–19 位数字，可按 4 位空格/连字符分组；Luhn 校验、首位非 0、全同字符拒绝。 |
| `ssn` | SSN | 65 | `123-45-6789` 或 `SSN`/`social security number` 后的 9 位（可空格分组）；area 000/666/9xx、group 00、serial 0000、常见示例（123456789 等）和全同字符拒绝。 |
| `passport` | PASSPORT | 62 | `passport`（可带 no./number/num/#）、`护照/護照/パスポート` 后的 6–9 位字母数字；至少 5 位数字、非全同字符；`passport office` 这类无数字值不匹配。 |
| `iban` | IBAN | 64 | 两字母国家码 + 两位校验位 + 11–30 位字母数字，支持 4 位空格分组；按国家长度表和 mod 97 校验，未知国家/长度或校验失败拒绝。 |
| `birthday` | BIRTHDAY | 55 | `birthday`/`DOB`/`date of birth`/`born`/`生日`/`出生日期`/`誕生日` 等标签后的日期（`YYYY-MM-DD`、`YYYY/MM/DD`、`YYYY.MM.DD`、`YYYY年M月D日`、`MM/DD/YYYY`、`DD.MM.YYYY`）；只接受真实日期、1900–2099 且早于当前日期一年以上，今天/未来日期拒绝。 |
| `mac` | MAC | 54 | 6 组两位十六进制（`:` 或 `-` 分隔）；全零、广播和 `00:11:22:33:44:55` 等文档示例拒绝，并要求至少一个 a–f。 |
| `serial` | SERIAL | 53 | `S/N`、`Serial`、`Serial No.`、`SN` + 分隔符，或 `序列号/序列號/シリアル番号/Seriennummer` 后的 5–40 位字母数字/连字符；长度至少 6、含数字、非全同字符；`serial port`、`Serial.println` 不匹配。 |
| `username` | USERNAME | 45 | `/Users/<name>`、`/home/<name>`、`C:\Users\<name>`、`C:\Documents and Settings\<name>` 只捕获 name；`user:/username:/login:/用户名:` 行捕获 1–32 位用户名。排除 `$USER`、`%USERNAME%`、`<name>`、`{user}`、共享/服务账户和 `request.user` 等代码对象。 |
| `hostname` | HOSTNAME | 44 | `hostname:/host name:/computer name:/主机名:` 行或 SSH config 缩进的 `HostName x`；排除 localhost、github.com 等公共主机、example 域名、`.test/.invalid/.localhost`、代码对象和纯 IP。 |
| `bucket` | BUCKET | 43 | `s3://`、`s3a://`、`gs://`、`oss://`、`cos://`、`r2://`、`obs://`、`tos://` 等 scheme 后的桶名；`<bucket>.s3[.-…].amazonaws.com`、`<bucket>.storage.googleapis.com`、`<bucket>.oss-*.aliyuncs.com`、`<bucket>.cos.*.myqcloud.com`、`<bucket>.r2.cloudflarestorage.com` 等虚拟主机名；以及 `s3.amazonaws.com/<bucket>`、`storage.googleapis.com/<bucket>` 等路径式 URL。只捕获桶名，长度至少 3、非纯数字，排除示例桶名。 |

所有格式规则都要求值两侧不是 ASCII 字母、数字或下划线（SSN 还排除紧邻连字符，MAC 排除十六进制/冒号/连字符），避免命中哈希或长标识符片段；IBAN 和 bucket 的边界放在捕获组外，因此紧邻中文文本也能识别。前端在内置规则列表的凭据/邮箱/IP 之后增加「个人信息」分组和 12 个开关；`KIND_SOURCES`、`privacyKindLabel` 与中英文 `gateway.privacy.kinds.*` 同步新增 12 个 kind，使类别动作区能配置 PHONE、ID_CARD 等动作。预览与真实请求共用同一编译路径，`warn`/`block` 沿用现有动作语义。回归位于 `privacy/personal_tests.rs`，覆盖每类至少两个正例与反例、默认关闭、身份证与银行卡重叠、手机号 warn/block。

### 本地模型（M2 阶段 2）

`PrivacySettings` 新增 `model: PrivacyModelSettings { enabled, name }` 与 `model_scores: BTreeMap<String, f64>`，全部 `serde(default)`；旧记录零迁移，默认关闭、`name=None`（即内置 `astrlink-guard`）、无自定义分数。`PrivacySettingsUpdate` 支持部分更新这两个字段，并像规则变更一样触发编译校验（隐私总开关关闭时也校验）。`name` 允许 `astrlink-guard`、合法 `plugin:<plugin_id>:<model_id>` 或空值；其他格式、或 `model_scores` 出现非法模型名时返回 `privacy_model_unknown`；分数必须在 `[0.5, 1.0]`，否则返回 `privacy_model_score_invalid`；模型禁用时同样拒绝非法值。启用但未配置分数时使用 `0.8`。

请求路径中模型只做补充：先执行规则与脱敏词，再对未被规则、已有占位符和白名单覆盖的区间使用模型 span；任何重叠都以规则/占位符/白名单为准，不做裁剪。模型 span 的 `kind` 走同一 `actions` 表（`mask`/`warn`/`block`），命中记录 `by="model"`、`rule_id="model:astrlink-guard"`；`block` 在 `begin` 预扫描阶段 fail-closed，错误信息仍只含 kind 与 rule id。日志副本与 credential 字段（整个凭据值）不调用模型；请求阶段已遮罩的值仍通过 known-values 映射进入日志副本，因此日志中继续只出现占位符。

运行时通过 `ModelDetector` 抽象接入 `PrivacyModelStore`，内置与插件模型统一由 `PrivacyModelDispatcher` 选择，不在请求路径写 `plugin:` 前缀分支。每次请求开始前先对 body 做一次只读遍历，收集全部业务文本（最多 128 条、单条不超过 512 KiB），在同一个 deadline 内调用一次 `scan_batch`；`transform_value` 随后只查请求缓存，O(1) 取 span。请求缓存按文本 SHA-256 去重，扫描函数绝不在持有 `state`/`mappings` 锁时调用。

预算与失败语义对齐 Magpie 的 broken vs busy：

- **Broken（400 严格阻断）**：模型未下载、ONNX Runtime 缺失、插件 manager 缺失（`unavailable`）、加载失败（`load`）、推理/崩溃/协议错误（`inference`）。`begin` 存在 `block` 动作而需要预扫描时直接返回错误；否则 `begin` 成功、由 `prepare` 返回错误。响应为 400 `privacy_request_blocked`，message 为 `privacy_model_failed: <code>`，只含稳定 code，不含请求文本、模型输出或插件 stderr；不触发 failover、同 provider 重试或 `route_to`。
- **Busy / timeout（绝不阻断）**：正常预算 `STRICT_SCAN_BUDGET=15s`。任一扫描超时后写入进程级 `behind` 时间戳，`BEHIND_DURATION=60s` 内所有请求预算降为 `BEHIND_SCAN_BUDGET=2s`，任何完整扫描成功立即清除。超时保留已扫描文本的 span，规则覆盖其余文本，请求继续发送；`detail.model_failed="timeout"`。后台 worker 继续完成当前文本并写入跨请求缓存，供下一轮直接命中。
- **Truncated（绝不阻断）**：文本超过 512 KiB 或 token 上限时只扫描前缀，保留已有 span，规则覆盖其余文本，`detail.model_failed="truncated"`。

`detail.model_used` 在模型成功贡献 span 时设置；`detail.model_failed` 同时记录 broken 与 busy 的 code，二者均为观测字段，旧记录反序列化为 `None`。预览（`RedactMode::Preview`）与日志副本显式只跑规则：不调用 detector、不启动插件进程、不写 `model_failed`、不因模型失败报错；日志脱敏走轻量的 `redact_log_with_policy`，不构造完整 `PrivacyRequest`。`privacy.enabled=false` 或 `model.enabled=false` 时行为完全不变。严格失败在锁之前返回，并先把 code 写回请求详情。例外是显式 `skip_privacy` 的 provider：它按 unmasked 路由不调用 `prepare`，模型本来就不会运行，因此模型失败不会阻断该请求；`block` 仍在 `begin` 预扫描中优先。

跨请求缓存位于 `privacy/model_cache.rs`：进程内有界 LRU（20,000 条文本），key 为 `(model_id_hash, sha256(text))`，value 保留原始 score 的 span，不存明文；写入 2 秒防抖后原子落盘为 `<privacy_models_dir>/found-<model_slug>-<rev>.bin`（临时文件 + `sync_all` + rename，含 magic/version/model hash），文件损坏或模型不符时静默按空缓存处理。阈值变化不需要重扫。

ONNX Runtime 不再随包内嵌：`privacy/onnx_runtime.rs` 在下载模型时按平台从 Microsoft PyPI 拉取固定版本 wheel（Windows x64/aarch64、macOS aarch64、Linux x64/aarch64），校验大小与 SHA-256 后解压 `<privacy_models_dir>/runtime/` 并写 `.sha256` marker；解析顺序为 `AI_TOOLBOX_ONNXRUNTIME_PATH` 的有效文件 → marker 匹配的托管副本，其他平台只能手动提供。必须使用 `ort::init_from(绝对路径)`，禁止 `ort::init()` 或 `include_bytes!`。模型 worker 首次扫描时才启动，`ProxyGatewayState` 与管理命令共享同一个 `Arc<PrivacyModelStore>`，空闲 10 分钟卸载。

管理命令：`proxy_gateway_get_privacy_model_status` 返回 `model`/`revision`/`state`/`downloadedBytes`/`totalBytes`/`error`/`runtimeAvailable`/`runtimeDownloadSupported`，状态新增 `runtime_missing`（模型文件齐全但运行库缺失，且不得报告 `ready`）；`proxy_gateway_download_privacy_model` 一次下载运行时 wheel 与三个模型文件，逐个校验大小与 sha256，进度合并到 `downloadedBytes/totalBytes`，失败只返回摘要，不含签名 URL 或原文。HTTP 走 `crate::http_client` 的代理配置（30s 连接 / 600s 总超时），禁止裸 `reqwest::Client::new()`。应用启动时 `ProxyGatewayState` 持有管理用 store（根目录 `<app-data>/proxy-gateway/privacy-models`），因此网关停止时也能下载/查询；网关 runtime 通过 `PrivacyRuntime::new_with_model_store` 共享同一 store，下载完成后下一次扫描即可使用。

前端在数据脱敏设置弹窗的「本地模型」分区管理内置 AstrLink Guard：启用开关与置信度阈值随策略草稿一起保存，模型状态和下载通过上述两个管理命令独立查询/触发，不随保存自动下载；下载期间每 500ms 轮询进度，组件卸载、下载结束或状态离开 `downloading` 时清理定时器。`runtime_missing` 只在 `runtimeDownloadSupported=true` 时显示「下载运行库」，不支持自动下载的平台提示设置 `AI_TOOLBOX_ONNXRUNTIME_PATH`，不展示必然失败的按钮；未下载、下载失败、启用但未就绪分别提示，并说明模型启用时请求会严格失败；本地测试仍只跑规则，界面会说明模型只在实际网关请求中生效。

### 插件模型目录与选择（M4a）

- 安装期解析 `package.json` 的 `magpie.privacyModels`：只接受 object，`command` 必须是非空字符串，`args` 缺省为空数组且存在时必须全为字符串；非法形状不阻断整包，但不算合法 launcher。launcher 随安装记录入库，运行时只读记录。
- 插件 `options.models` 由宿主校验：必须是数组；每项只允许 `id`/`name`/`path`/`revision`/`minScore`；`id` 匹配 `^[a-z0-9][a-z0-9_-]{0,63}$` 且插件内唯一，`name` 非空，`path` 必须绝对，`minScore` 缺省或 0 表示 0.5，否则必须在 `[0.5, 1)`。任一项非法则该插件整组不注册，其他插件继续。`minScore` 是插件声明的默认阈值：目录以 `minScore` 返回它，用户尚未为模型保存 `model_scores` 时请求链路使用该值；保存的分数始终优先。
- `proxy_gateway_get_privacy_model_catalog` 返回内置 AstrLink Guard 与所有已启用插件的合法模型；完整 ID 是不透明字符串 `plugin:<plugin_id>:<model_id>`，宿主精确匹配、不解析。插件权重文件缺失记为 `error/weights_missing`；M4a 不启动推理，插件项 `runtimeAvailable=false`。
- 设置 `model.name` / `model_scores` 的 key 允许内置或合法 plugin ID；已卸载插件的旧分数可以保留，可用性由目录与请求链路判断。M4a 尚未接线插件推理；M4b 起由 runtime 的 manager 扫描模型。模型启用而插件 manager 缺失属于 `unavailable` 严格失败，实时请求会被阻断，规则、动作与 block 不再作为降级结果继续发送。
- 前端模型分区改为目录选择器：内置模型保留下载/进度；插件模型不显示下载按钮，阈值按模型独立保存；选中已被禁用或卸载的模型时提示并允许改选。预览仍只跑规则。

### 插件模型推理（M4b）

- `PrivacyRuntime::new(Some(db), Some(paths))` 创建一个 `PluginModelManager`，其 `PluginPaths` 根为 `paths.app_data_dir()`（即插件目录 `<app-data>/plugins`，不是网关子目录）；manager 由 runtime 的 privacy context 以 `Arc` 持有，`begin` 为每个请求 clone 同一 Arc，因此同一网关运行实例内所有请求共享一个检测器进程。内置与插件统一由 `PrivacyModelDispatcher` 选择，不存在单独的 `PluginDetector`。网关停止时 runtime 被丢弃，manager 的 `Drop` 终止子进程；空闲监控在首次 `spawn_running_process` 时才启动。日志副本与预览请求显式不持有 manager。
- 选中插件模型且存在 manager 时，`model_spans_for_text` 通过 dispatcher 调用 `manager.scan_batch(model_id, texts, min_score, remaining)`；`min_score` 优先取用户保存的 `model_scores`，否则取插件声明的 `minScore`（缺省/0 为 0.5）。模型 ID 完整匹配插件与权重，命中记录 `by="model"`、`rule_id="model:<完整 plugin ID>"`，进入与内置模型相同的 actions/block/命中列表链路。
- 进程协议对齐 Magpie `pf-serve` 并真正批量：launcher 参数为 `args + [weights]`、cwd 为插件目录、不经 shell；stdout 首行 JSON hello（`device` 非空且无 `error` 才算加载成功）；随后所有整数按 little-endian 编解码：`encode_scan_requests(texts)` 写 `u32 count` + 每文本 `u32 len + bytes`，`decode_scan_responses` 按 count 分组读取 `u32 status`（1 为错误 + 长度/消息，消息丢弃）、每文本 `u32 span_count`，每 span `i32 start/end`、`f32 score`、`u8 label_len + label`；单文本 helper 仅保留兼容/测试用途。宿主校验 span 数量、长度上限、UTF-8、边界与字符边界、score `[0,1]`；标签同时接受 AstrLink 原始标签（`private_person`/`private_address`/`phone`/`email`/`account`/`payment_card`/`common_secret`）与 Magpie 插件 canonical 标签（`private_phone`/`private_email`/`account_number`/`secret`），统一映射到 6 类 kind（PRIVATE_PERSON、PRIVATE_ADDRESS、PHONE、EMAIL、ACCOUNT、SECRET）；`url`/`ip_address`/`private_date` 仍丢弃，`min_score` 再由宿主过滤。
- 跨请求缓存与内置模型共用 `privacy/model_cache.rs`，缓存文件放在 `<privacy_models_dir>/plugins/`；key 使用完整插件 model id，revision 由权重路径、长度和 mtime 组成，权重变更自动换文件。缓存命中跳过 IPC；未命中的文本合并成一次 batch（上限 128 条），无论外层请求是否超时，worker 都会在每段文本完成后立即写缓存（含空结果）。
- 生命周期：单进程串行；加载超时 180 秒（请求预算不等待加载完成，超预算返回 `timeout` 但进程继续后台加载）；请求超过 deadline 杀进程并进入 30 秒冷却；崩溃/协议错误同样冷却；空闲 10 分钟卸载；再次请求可重新拉起。stderr 只保留内存中的 8 KiB 尾部，绝不返回、记录或写盘；插件错误消息丢弃，只返回通用原因。
- 失败语义与内置模型一致，但按文本区分：单文本超过 512 KiB 记为 `truncated`，只扫描前缀、不阻断；batch 超时是 busy，返回每文本 `timed_out`，规则补足其余文本；`NotDownloaded`/`RuntimeUnavailable`/`Download`/`DownloadBusy` → `unavailable`，加载失败 → `load`，推理/崩溃/坏帧 → `inference` 才是 broken，在 `RedactMode::Request` 下按 `privacy_model_failed: <code>` 阻断。
- 目录的 `runtimeAvailable` 对插件模型取 `manager.is_ready(model_id)`：只有同一模型的进程已就绪才为 true；加载中、冷却、空闲卸载或网关停止都为 false。请求仍会按需启动；模型启用时，加载成功前的请求会以 `load`/`unavailable`/超时后的 busy 结果处理，前端提示用户等待加载完成或关闭模型，不能把加载期当成可忽略的降级。
- 预览（`RedactMode::Preview`）与日志副本永不启动插件进程：`model_spans_for_text` 在非 Request 模式下直接返回空，既不读取 detector 也不写 `model_failed`。

## CLI 覆盖范围

HTTP 脱敏接在所有已支持 CLI 共用的 `route_request_with_options → forward_to_upstream → send_upstream_request` 链路，不依赖 User-Agent。`GatewayCliKey::supported_mvp()` 当前的九类客户端、十种主要模型入口如下：

| 客户端 | 实际模型入口 | 客户端协议 |
|---|---|---|
| Claude Code | `/anthropic/v1/messages` | Anthropic Messages |
| Claude Desktop | `/claude-desktop/v1/messages` | Anthropic Messages |
| Codex | `/openai/v1/responses` | OpenAI Responses |
| Codex 的 Chat 兼容入口 | `/openai/v1/chat/completions` | OpenAI Chat |
| Grok CLI | `/grok/v1/responses` | OpenAI Responses |
| Kimi CLI | `/kimi/v1/chat/completions` | OpenAI Chat |
| Gemini CLI | `/gemini/v1beta/models/<model>:generateContent` / `:streamGenerateContent` | Gemini Native |
| Antigravity | `/antigravity/v1beta/models/<model>:generateContent` / `:streamGenerateContent` | Gemini Native |
| WorkBuddy | `/workbuddy/v1/chat/completions` | OpenAI Chat |
| CodeBuddy | `/codebuddy/v1/chat/completions` | OpenAI Chat |

旧版 `/openai/v1/completions` 仍走 runtime 专用兼容路径，JSON 和 SSE 的 `choices[].text` 同样还原；`/openai/v1/responses/compact` 共用 HTTP 请求/响应保护入口，会在封装胶囊前先把摘要里的占位符还原成明文，见“状态与持久化”。Codex Responses WebSocket 按轮次单独接入，见下文。`/openai/responses` 不是当前路由匹配器接受的公开入口，内部 source predicate 的路径别名不代表网络路由可达。

其他工具手动调用上述有效模型路由时，也会执行相同处理。但 OpenCode 当前没有网关自动接管入口；Pi、Hermes、Oh My Pi、DSH、OpenClaw 等出现在 Session 用量统计中，不代表其网络请求经过网关。CLI 的其他直连 provider、OAuth 请求和媒体内容不因此自动受保护。健康探测及无正文 GET/HEAD 不创建业务正文映射；请求路径与观测层使用同一判定，因此这类请求不会被误标为 `privacy.failed`。

## 处理顺序

```mermaid
flowchart LR
  A[CLI 请求] --> B[历史补全 / 协议转换 / provider 兼容]
  B --> C[请求脱敏]
  C --> D[上游模型]
  D --> E[原始历史记录 / 响应协议转换 / provider 回转]
  E --> F[响应还原]
  F --> G[CLI 与工具执行]
```

- `privacy/` 负责配置、编译规则、结构遍历、有界内存映射和事件还原；不依赖 provider 数据库解析、鉴权或 URL 构造。接线位于 runtime，不把策略下沉到 transformer，也不增加转换矩阵的协议种类。
- HTTP 在请求入口固定策略快照，在 `send_upstream_request` 完成出站兼容后替换正文。签名整流会从原请求重建正文，必须再次脱敏；其余整流从已经脱敏的出站副本派生。普通重试和 failover 复用同一请求映射。
- HTTP 响应在现有 provider/协议处理之后还原。原始 provider side store 在还原之前记录数据，不能用客户端还原副本覆盖上游历史。
- Codex 同协议 Responses WebSocket 继续使用现有连接，**不会因为启用脱敏改成 426**。每个 `response.create` 单独固定策略和逻辑事件还原器。原有不兼容协议的握手回退保持有效。
- 关闭路径只检查独立策略状态，不运行文本匹配、额外 JSON 解析/序列化，不创建映射或 SSE/WS 还原器。运行态读取只复制 `Arc`，普通 settings 不包含大规则列表。不声称绝对零耗时。

### Provider 级不脱敏（M4c）

- `ProviderGatewayMeta.skip_privacy`（前端写入 `meta.skipPrivacy`）只跳过 mask 与响应还原；`privacy.begin` 仍在 provider 选择前执行，`block` 规则始终优先，不能通过切换 provider 发送本应拦截的原文。该 provider 是显式 unmasked 路由，不调用 `prepare`、不运行本地模型，因此模型启用但失败时也不会阻断它（与 Magpie 的 unmasked-route 顺序一致）。
- HTTP 按“实际尝试的 provider”决定：skip provider 收到未替换的正文，响应不还原，也不创建请求映射；masked provider 走原链路。failover 混用时可靠响应只反映最终 attempt，成功/失败标记不会串到其他 provider。
- 有意跳过使用独立标记 `DebugHttpResponse.privacy_skip = Provider(provider_id)`，观测层不能把 `response.privacy=None` 误判为 fail-closed；`PrivacyDetail.provider_skipped` 记录实际 provider，`matched_values=0`、`log_redacted=true`。
- 跳过请求的 JSONL/SQLite 详情不保存 request/upstream/response 的 body 与 headers；summary 与 provider attempt 的错误文本走 `context.privacy.redact_log_text` 规则脱敏。通知不会发送（没有 mask 命中）。
- Codex Responses WS 按 pinned provider 固定整条连接：skip 时不调用 `prepare`、不创建事件还原器、不还原响应与工具参数；每轮 `begin` 仍执行以保留 block。辅助 HTTP 轮次与压缩合成同样不还原。
- 未标记 `skip_privacy` 的 provider 行为不变；该能力不改变协议转换、鉴权、健康计分或 failover 顺序。

### 路由例外 route_to（M4d）

- `PrivacySettings.route_to` 是可选的目标模型名：`update_settings` 保存前 trim，空串转 `None`，含控制字符或超过 512 字节返回 `privacy_route_to_invalid`；旧记录默认 `None`，行为不变。隐私关闭时提交该字段也会校验。
- 只有本次请求在正常脱敏流程中「确实会 mask 至少一个值」时才触发；warn-only 命中不触发，block 仍由 `begin` 在 provider 选择前失败，route_to 绝不能绕过拦截。预扫描复用 `payload::transform` 与 `select_matches`，规则、词表、模型、known-values、白名单、credential 字段与正式脱敏一致；它不生成占位符、不写映射、不记录 hits，并复用请求的模型缓存，后续正式脱敏不会重复推理。
- 目标安全判定是保守的：只对标准 CLI HTTP 路由生效，agent/plugin 路由与连通性测试（`provider_override_id`）不生效；用与转发相同的候选加载和聚合解析逻辑，要求目标模型所有可能尝试的 provider 都 `skip_privacy=true`；任一候选不 skip、候选加载失败、聚合模型无法解析或存在 model router 时不改路由。
- 改写方式：JSON body 存在 `model` 字段时改写为目标模型；Gemini/Antigravity 额外改写 `forwarded_path` 的 `models/<model>` 段；其他无法无歧义改写的形态（无 model、非法 JSON、无 model 段、复核不一致）一律保持原路由。改写后用 `extract_requested_model` 复核，失败即回退。
- 生效的请求以 `privacy=None` 转发，请求和响应都不脱敏/还原；响应带 `privacy_skip=RouteTo(target)`，即使上游失败也保留该标记。观测层 `PrivacyDetail.route_to` 记录目标模型，`matched_values=0`、hits 为空、`log_redacted=true`，并像 provider skip 一样不保存 body/headers、错误摘要走规则脱敏。
- 首版不支持 WS 与 agent 路由；设置页会提示这一点。目标供应商收到的是原文，启用前必须确认目标链路可信。

## 协议与流边界

结构遍历区分 envelope、消息、content block、工具定义、JSON Schema 和业务对象。model、role、工具名称、关联 ID 等协议身份保持不变；工具业务对象里的 `name`、`url` 等普通字段仍参与扫描。工具结果以 JSON 文本返回时先解码业务对象，确保 Claude/Chat/Responses/Gemini 的密码字段采用相同规则；Responses namespace 内嵌工具也扫描描述与 schema 文本，保留命名空间和工具名称。

Schema 的描述、示例、默认值和枚举值参与扫描，`type`、`format` 字符串、`required` 与属性名保持不变；覆盖 OpenAI response format、Gemini `generationConfig.responseSchema/responseJsonSchema` 和 Ollama 根 `format`。Ollama 消息的 `tool_name`、Responses 工具调用的 `namespace`、Gemini `toolConfig` 与 `cachedContent` 属于身份或控制字段，不能按普通文本替换。

工具参数中的 JSON 字符串先解码，再处理字符串值，最后正确转义。只有能完整解析为 JSON object/array 的字符串才按嵌套 JSON 递归；还原时同样递归，否则含引号或换行的私钥会以未转义形式写入内层字符串并破坏语法。TOML `[dependencies]`、日志前缀 `[INFO]`、shell `[ -f ]`、Rust `{ let x = 1; }` 等仅以 `{`/`[` 开头的普通文本按单层文本处理，不能当成嵌套 JSON 而拒绝请求。SSE/WS 参数分片由增量状态机逐字符还原：完整前缀立即交付，只在逻辑通道里保留可能是半个占位符或半个转义的短尾巴（上限 256 字节），因此 3 MiB 以上的工具参数也不会等到整段收齐；状态机用 JSON 前缀校验器判断当前解码值是否仍是合法对象/数组，据此决定是否需要额外一层转义，并支持参数中的 Unicode 转义占位符、跨分片转义和 UTF-16 代理对（如 `\uD83C\uDF89`，高低半对可以落在不同分片）。对象键同样是业务文本：发现完整占位符时按 JSON 字符串规则还原，未变化的键保留原始转义写法。Responses 的任意 `response.*.done`（如 `output_text`、`function_call_arguments`、`reasoning_text`、`reasoning_summary_text`）会主动冲刷对应 delta 通道的尾巴，`response.output_item.done` 冲刷全部 Responses 通道，不再等下一个 delta 或终态。`2 MiB` 只是单帧等待缓冲上限，不会因为一个长参数值而被占满。

媒体、签名、密文不是可任意改写的业务文本。Responses 工具结果 `output[]` 和 Gemini `functionResponse.parts` 按 content block 遍历，图片 URL、inlineData 和 Ollama `images[]` 保持不透明；相邻工具结果业务文本仍扫描。Anthropic `document` 的纯文本 `source.data`、标题和上下文参与扫描，base64/URL 文档源保持不透明。不扫描图片像素、音频或不透明加密内容。

请求侧的真实签名/thinking 绑定对象跳过通用规则，只把“已经在本轮映射里出现过”的明文改回它的确定性占位符，其余字节原样保留：这样签名对应的字节不变，而此前轮次被脱敏过的明文也不会以原始形式再次发往上游。响应侧（JSON、SSE、WS）的 `thinking`/`thought` 文本属于可还原内容，正常还原，不再因为带 `signature` 或 `thoughtSignature` 而把整轮变成 502。请求里的 `signature`/`thoughtSignature`/`encrypted_content` 字段本身从不改写。Gemini 跨协议 functionCall 上由转换器补充的 `DEFAULT_GEMINI_THOUGHT_SIGNATURE` 只是兼容占位，不绑定业务参数；隐私层复用同一常量识别，不能误拒绝普通工具调用。响应如果包含未知/丢失的完整占位符，不猜原值、不原样交给工具执行。

共享事件还原器按 Chat choice/tool index、Anthropic block index、Responses item/content/summary、Gemini candidate/part/内容种类分通道。Gemini 同一 part 下的 thought 与公开 text 不共享签名状态，未收齐的 thought 占位符不能通过后续省略 thought 标记绕过检查。普通文本只等待尚未完整的占位符后缀，普通 `{` 不会被当作占位符吞掉；`__AITB_PRIV_` 开头但不符合完整占位符语法的字面量按普通文本透传，只有“格式完整但映射中不存在”的 token 才产生明确错误。Anthropic `content_block_start` 与后续 `content_block_delta` 共用逻辑通道；后到的 delta 若仍持有未完成占位符，尾巴必须改挂到当前帧的当前指针，`content_block_stop` 才能找到它而不是报 `privacy_event_channel_missing`。一旦某个事件还原失败，后续事件不再发送，避免失败后继续把未还原内容交给客户端。保留事件顺序、SSE `event/id/retry`、LF/CRLF 与 UTF-8 分片；兼容已知的扁平 SSE 事件。`error: null`、空字符串或空对象不是终态，不提前冲刷分片。终态前必须完成对应通道的等待；未完成的尾巴按通道冲刷或报错，不能提前把终态算成功。

协议转换也必须保留占位符的完整字符：Gemini 相同连续文本片段按 delta 保留，仅严格增长且前缀匹配的累计快照做差分。Ollama 的工具定义、历史调用和响应工具参数在 runtime adapter 中往返；NDJSON 的用量写成 Chat `choices:[]` usage-only 事件，Gemini 回转等待真实用量或 EOF 后才发唯一终态。Ollama 显式 error 或缺少 done 的 EOF 不得合成成功结束。这些协议兼容修复在关闭脱敏时同样生效。

WebSocket 仍先记录上游 usage，再还原、发送、记录实际送达，最后完成该轮。启用期间只接受已知的 `response.create` 和不携带正文的 `response.cancel` 控制事件；未知正文、二进制正文或无法关联到请求的上游事件明确失败，待处理请求为空时也不能绕过。受保护轮次的重复终态在关闭后仍丢弃，防止旧占位符透传或消费下一轮。关闭后的新轮次沿用原有兼容行为。

## 状态与持久化

- 配置使用现有 SQLite JSONB `proxy_gateway_settings` 表内独立的 `privacy` 记录；普通配置仍用 `gateway`。全库备份/恢复随既有数据库链路处理该记录，不新增物理列。自定义字面量与白名单属于用户保存的配置，可能包含用户主动填写的敏感值；截获的请求原值不落库。
- 独立 Tauri get/update/preview 命令。更新与 start/restart 共用 manager 串行边界：合并部分更新 → 校验/编译 → 保存成功 → 发布运行态快照；不调用普通 `update_settings`，不清 provider cache。保存或校验失败不切换有效策略。
- 请求开始固定策略；已发出的 HTTP/WS 轮在关闭后仍使用原映射完成还原。切换开关创建新代次，旧轮稍后返回的 response ID 不能重新接入新代次。
- 原文到占位符的映射是进程级、跨会话共享的有界 LRU：最多 20,000 个不同原值、16 MiB 原文，命中会刷新顺序，超限按最久未用淘汰，不会因为会话切换或重启前的对话数增长而无限膨胀。会话身份（含 Codex session/turn metadata）仍用于 `previous_response_id` 的作用域校验，但不再决定 token 本身；同一原值在匿名 HTTP、不同 CLI 和重试之间都得到同一 token，这是 prompt cache 能继续命中的前提。
- `previous_response_id` 必须按 `namespace:provider:response_id` 且在同一会话作用域内找到记录。缺失、过期或换 provider 时拒绝继续引用，不猜测。最多保留 2,048 个 response ID，闲置 30 分钟过期；同一 response 的后续事件和 `previous_response_id` 校验都会刷新时间，不能按首次创建时间过期。provider `skip_privacy` 与生效的 `route_to` 的成功标准 HTTP 响应也会按实际 provider 登记响应中的 `id`（SSE 通过只读观察器逐字节透传），因此下一轮同 provider、同会话携带 `previous_response_id` 时可以正常续接；不同 provider/session 仍按上述规则拒绝。WebSocket 的 skip/route_to response ID 续接暂未实现。
- 远程压缩 v2 的 `compaction` 胶囊对后续响应还原是不透明字节，因此在封装前先把摘要文本里的占位符还原成明文；下一轮展开胶囊时再经过正常的请求脱敏。HTTP 与 WebSocket 两条路径一致。
- 流式单帧等待缓冲上限 2 MiB；正则与规则数、预览输入也有限额，超限明确失败。限额处理不会退回原文发送。

应用重启、网关重启、保护模式切换或映射被 LRU 淘汰后，仅引用上游旧历史的对话可能不能还原，需要新建对话；密钥持久化只保证“同一原值仍生成同一 token”，不保存反向映射。关闭本地开关不能重写上游已保存的占位符历史。

## 日志与观测

继续遵守现有 request log、headers/body、截断和保留设置。启用时日志保存独立脱敏副本，详情带 `privacy` 元数据（命中规则 ID、不同值数量、还原次数、失败与日志标记），不保存反向映射。流式日志可以合并同一逻辑通道的片段后保存为诊断 JSON；它不等同于原始 wire 重放。截断、不完整工具 JSON 或不能安全解析的正文以省略说明替代，不能回退保存原文。日志的已知值替换只读取生产映射的只读快照，规则命中的新 token 写入临时映射：日志中发现的新值不会进入生产 LRU，也不会影响后续请求的已知值替换。

启用隐私后，所有本地提前返回（插件运行时缺失 503、provider 不可用 502、不支持的 `count_tokens` 501、请求解析/签名/还原失败等）都必须把 `privacy` 请求映射挂到响应上。观测层再做一次 fail-closed 兜底：若策略已启用但响应既没有映射也没有 `privacy_skip` 标记，则省略全部请求/上游/响应 body 与 headers，`privacy.failed=true`，错误消息和 provider attempt 文本走规则脱敏，绝不把原始错误或请求正文写进 JSONL/SQLite。无正文 GET/HEAD（如 `GET /openai/v1/models`）没有业务文本可映射，请求路径与观测层使用同一判定合法跳过，不算隐私失败。非 JSON 的上游 429/502/503 错误页（HTML/纯文本）按文本还原占位符并保留上游真实状态码；二进制错误页原样返回，不合成 502。

响应还原失败属于本地处理失败，不对 provider 健康计分。已经收到的真实 usage 与成功状态分开处理；SSE/WS 成功继续由实际送达的终态判定，HTTP 200 或解析到 usage 不能代替成功。

HTTP 本地隐私错误按客户端协议输出：OpenAI 使用 `error.message/type/code`，Anthropic 增加顶层 `type:error`，Gemini 使用数字 `error.code` 和对应 `status`。非法 JSON、完整但未知的占位符和还原失败均遵循此约定，不能用统一字符串 `error` 让客户端丢失错误详情。签名历史不再属于本地隐私错误：请求会被正常转发，响应 thinking 正常还原。

日志中已知原值的替换只匹配原始文本范围，保护已有占位符，生成的占位符不再参与替换。单字符密码等短值不能递归改写 token 前缀或使日志反复膨胀；超出匹配限额时省略正文。

## 验证与参考

核心回归位于 `privacy/tests.rs` 与 `privacy/extra_tests.rs`；真实本机 HTTP/WS 往返位于 `runtime/websocket/privacy_tests.rs` 和 `privacy_matrix_tests.rs`；观测层 fail-closed、插件提前返回和压缩胶囊另有 `runtime/observability.rs`、`runtime/upstream.rs` 的单元测试。测试创建真实 SQLite provider 配置、本机网关与模拟上游，经网络检查实际出站正文、认证、客户端文本/工具参数、用量、日志和终态，不替代真实 CLI 二进制及第三方渠道联调。本轮针对评审问题补充的回归覆盖：TOML/Bash/Rust 容器前缀非 JSON 文本、嵌套 JSON 私钥还原、流式 UTF-16 代理对、流式对象键还原、普通容器前缀与真嵌套 JSON 的转义差异、Anthropic start→delta 尾巴、白名单对已知值的优先、日志不污染生产 LRU、无正文 GET 不标隐私失败、`cache_key` 类标识符与 `SK-hynix` 误报。现有 WebSocket、协议转换、SQLite 与全量测试仍是交付门禁。

M1 策略层的回归位于 `privacy/extra_tests.rs`：actions 缺省 mask、warn 不替换但记录、block 在 begin 失败且错误不含原值、mask+warn 混合、词表大小写/整词（含 CJK 边界）、prefix 非锚定整段命中（前缀 + ≥8 个 key 字符）、3–64 长度边界与 `value_kind` 清洗、`credentials` 的 `API_KEY`/`TOKEN` 拆分与动作、hits 上限 200、kind-aware preview（个人信息 1 字符、密钥非随机前缀、永不保留尾部）与 `original_len` 字符口径、warn/block 预览、白名单优先于动作、旧 JSON 默认值以及 `PrivacySettingsUpdate` 新字段往返。通知正文回归位于 `runtime/privacy_notify.rs`：0 命中返回 `None`、mask+warn 混合文案、kind 汇总、正文不含 preview/rule id/占位符；预览新命令复用 `preview_settings` 的既有回归，测试不伪造真实系统通知。验证命令：`cd tauri && cargo test --lib privacy --jobs 2`、`cargo test --lib coding::proxy_gateway:: --jobs 2`、`cargo check`。

- 主矩阵：十种模型入口 × 四种目标协议 × 开启/关闭 × JSON/SSE/上游强制 SSE 聚合，共 240 个组合；入口集合必须与 `supported_mvp()` 相等。
- 隐私错误：十种入口的非法 JSON、未知占位符，共 20 个错误场景，检查协议错误结构及 provider 健康不扣分；另有 Anthropic/Gemini 的真实签名历史成功场景，验证签名块原样转发、响应 thinking 正常还原。
- Runtime 特殊协议：十入口 × Ollama JSON/NDJSON × 开启/关闭，共 40 个组合；另含旧版 Completions 四组合、Ollama error/截断流不得报成功、开启隐私时 WS 转换前 426 后继续受保护 HTTP。
- 语义回归：工具媒体与纯文本文档、schema 控制字段、namespace/tool_name 身份、Gemini 默认签名和 thought/text 通道；`transformer/kernel_tests.rs` 验证相同 delta 不丢字，以及 Gemini 晚到用量、无用量 EOF 和晚到错误的终态行为。

审查补充了确定性 HMAC 占位符与密钥文件权限、LRU 上限、跨轮次已知值、嵌套 JSON 格式保留、凭据/密码/连接串/邮箱/IP 误报、白名单大小写与子串保护、多 MiB 工具参数流式还原、Responses `*.done` 冲刷、空 error 非终态、短值日志替换、response ID TTL 刷新、自定义正则完整匹配与重叠优先级、签名 thinking 响应还原，以及 HTTP/WS 两条远程压缩胶囊的“封装前还原”回归。观测层新增 fail-closed 用例（策略启用但响应缺映射时不写 body/header），插件 503 提前返回保留映射，非 JSON 429/503 错误页按文本还原并保留真实状态。SQLite 用例覆盖部分更新保留开关与真实只读写失败；WS 往返覆盖关闭时在途还原、旧轮次重复终态及没有待处理请求时的未关联事件。浏览器检查在真实设置分区样式中验证固定选项完整显示和按钮与下方说明的外部间距。

前端夹具仍保留在 `web/test/features/coding/gateway/gatewayPrivacyBrowserChecks.mjs`（挂载真实组件、用模拟 Tauri 命令检验表单读写、保存失败、并发开关、预览过期和亮/暗/system/窄窗口）。当前 `HEAD` 的 `scripts/verify-gateway-privacy.mjs` 与 `pnpm test:gateway-privacy` 脚本已在 2API 回退中删除，本次不能把该命令作为交付门禁；Rust 后端往返测试仍是主要验证，前端夹具可在重新接线后复用。

本次参考已拉到相对兄弟目录：`../veil`（`e2a98a8`）、`../cpa-plugin-privacyfilter`（`a3db9d1`）、`../privacy-filter`（`64b8de3`）、`../maskit`（`898bdd3`）、`../CosyRedactGateway`（`b3dc290`）。吸收规则/内存映射分离和逻辑流通道的行为约束，没有复制其网关架构；AGPL 的 Maskit 只参考行为和测试。

同时定点核对 `../cc-switch`（`e0982799`）的工具流分片/累计前缀兼容，以及 `../axonhub`（`dfbe2259`）的真实终态、Gemini 默认兼容签名和 Ollama tools/tool_calls 参数形态。吸收相应协议约束，不移植其网关架构。本次不是完整参考项目增量同步，不推进协议主文档里的 baseline。
