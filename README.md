# CPRS 会话兼容助手

在 [Codex Proxy RS](https://github.com/zyycn/codex-proxy-rs) 转发 Responses 请求前，检查跨中转续聊时出现的 `invalid_id_prefix` 错误。适用于报错要求 `ctc`，但历史中自定义工具调用的 `id` 被填成同一条记录的 `call_…` 的情况。

**全新安装默认仅观察。从 v0.1.0 升级可沿用已有设置。** 插件自带管理页，无需替换 CPRS 管理端、修改 Codex 历史或挂载额外目录。

## 从 v0.1.0 升级

1. 先记录需要保留的 v0.1.0 统计。旧版仅在内存中计数，无法迁移这些数字。无需卸载旧插件。
2. 在 [v0.2.0 发布页](https://github.com/ztyawc/codex-proxy-session-guard/releases/tag/v0.2.0) 下载与网关架构匹配的 `.tar.gz` 和同名 `.sha256`。ARM64 对应 `aarch64`，AMD64 对应 `x86_64`。在下载目录执行 `sha256sum -c 文件名.tar.gz.sha256`，将文件名换成实际名称。
3. 打开「插件 → 插件管理」，在「会话兼容助手」卡片上点管理图标。点详情窗口右上角「手动安装版本」，上传未解压的插件包，点「下一步 → 安装新版本 → 确认切换」。
4. 确认版本为 0.2.0，核对启用状态、自动修复开关、密钥范围与失败处理。进入「插件 → 会话兼容助手」刷新统计。

## 安装与设置

已在官方 [CPRS 3.70.0](https://github.com/zyycn/codex-proxy-rs/tree/v3.70.0) 上进行本地联调。要求 3.70.0 起的 3.x 版本，并兼容插件协议 9、中间件 v7、管理能力 v2。其他宿主版本需另行验证。

1. 从 [Releases](https://github.com/ztyawc/codex-proxy-session-guard/releases/latest) 下载与网关架构匹配的 **.tar.gz**。Linux ARM64 选 `aarch64`，Linux AMD64 选 `x86_64`。无需解压。可在下载目录用 `sha256sum -c 文件名.tar.gz.sha256` 核对同名校验文件。
2. 打开「插件 → 插件管理 → 安装插件 → 上传包」，选中 .tar.gz，点「下一步」，确认发布者为 ztyawc、插件 ID 为 `ztyawc.session-guard`，再点「安装」。确认插件已启用。
3. 在「插件管理」打开「会话兼容助手 → 设置 → 高级设置」。取消「应用于所有请求」，在请求中间件的「API密钥（可多选）」中选中自己使用的 Key。保持勾选会覆盖所有匹配请求。其他请求范围与故障策略由 [CPRS 高级设置](https://github.com/zyycn/codex-proxy-rs/blob/v3.70.0/docs/plugins.md#请求范围与入口认证)控制。
4. 切回「插件参数」，将「自动修复工具调用 ID」设为「是」，点「保存设置」。只想了解影响范围时保持「否」。
5. 让 Codex 通过这台 CPRS 和选中的 Key 发送请求。进入「插件 → 会话兼容助手」点「刷新」，检查当前模式和统计。以前的聊天无需重复导入。若之前有操作中断，请先检查文件和执行状态，避免重复执行。

若更重视请求连续性，可在「高级设置 → 插件失败时」选「交给后续处理」。CPRS 判断可以安全继续时，会让后续处理接手，异常 ID 可能随原请求转发。需要严格拦截插件故障时保留「拒绝请求」。升级不会替你更改此设置。

将自动修复调回「否」即可停止改写。若要完全移出请求链，在插件管理中停用。插件按 `trustedProcess` 运行，具有与网关相同的系统权限，请只安装可信来源的包。

## 修复规则

[Responses API](https://developers.openai.com/api/reference/resources/responses/methods/create/) 将自定义工具调用的条目 `id` 定义为可选字段。`call_id` 负责关联调用和结果。插件仅检查 `/v1/responses` 的 OpenAI 生成请求，包括 HTTP JSON、SSE 和 WebSocket 上交给请求中间件的历史。

以下为模拟请求中的一对输入条目。

```json
[
  {"type":"custom_tool_call","id":"call_example","call_id":"call_example","name":"exec","input":"example"},
  {"type":"custom_tool_call_output","call_id":"call_example","output":"done"}
]
```

开启修复后，插件只在转发时省略第一项的 `"id":"call_example"`。调用和结果中的 `call_id` 都保留。满足下列条件才会修改。

- 条目为 `custom_tool_call`，有工具名和字符串输入，`id` 与 `call_id` 相同且以 `call_` 开头。原本合法的 `ctc_` 不受影响。
- 同一个 `call_id` 只有一次调用，且后面有唯一的 `custom_tool_call_output`。显式状态必须为 completed。
- 没有重复 ID、条目引用或调用者引用，调用条目不携带加密内容。

在插件处理边界上，只移除目标字段及相邻的分隔符，其他字节不变。保留工具参数、返回结果、普通消息、加密推理和压缩记录。请求只交给下一层一次，不主动重试、不读取响应流。宿主自己的协议转换和重试策略仍然适用。

## 统计与限制

- 「检查请求」与「含异常的请求」按请求计数。观察模式显示符合规则的 ID 数，修复模式显示实际从请求中省略的 ID 数。同一段历史多次回放会多次计数。修复计数不能证明上游最终接受了请求。
- 「首次修复」和「重复修复」按 API 密钥标识和调用 ID 的组合区分。内存中最多保留 65,536 个组合的随机化哈希，超过上限会淘汰最早加入的组合。重新加载或重启会重置去重缓存。同一条历史之后可能再次算作首次修复。
- 按北京时间查看今日、近七天及累计汇总。平均、P95 估计值和最长耗时包含排队及历史检查，不含统计保存、网络或上游响应时间。达到 128 KiB 的请求交给工作线程，同时最多检查两份大请求。
- CPRS 插件私有存储只保存统计汇总与同步批次号，不写入调用 ID、去重缓存、聊天正文、工具参数、结果或密钥。网关自身日志设置仍然生效。
- 有请求时，插件每隔至少 10 秒尝试同步一次。管理页刷新会主动尝试同步。统计存储故障时继续转发，尚未同步的数字在进程结束时可能丢失。停用、升级或重启前可以刷新并确认「汇总已保存」。
- 「跳过的异常 ID」显示无法安全处理的 `call_` 条目数。解析失败或输入超过 32,768 项时，整份请求原样通过并计入「未解析请求」。
- 插件只影响经过当前 CPRS 且命中绑定的流量。直接切到其他中转、未发送给网关的历史、缺少配对结果的调用、其他接口、需要强制条目 ID 的上游，以及加密推理验证失败均超出本版范围。
- 通过原版 CPRS 和模拟上游验证转发行为。实际服务商的校验规则可能不同。

## 回退至 v0.1.0

**仅在需要降级时使用。清除统计不可撤销。** v0.1.0 没有声明统计存储。已有持久化记录时，CPRS 会拒绝直接切回该版本。普通升级和停用无需清除统计。

1. 先确认「插件管理」中还保留 v0.1.0，记录需要的统计和当前设置。需要临时停止修复时，直接关闭开关即可。
2. 在「插件 → 会话兼容助手」底部展开「仅在需要回退到 v0.1.0 时使用」，输入「清除统计」，点击「清除统计并准备回退」。确认页面显示已清除并暂停写入。该操作只清除本实例统计，当前进程仍会处理请求。
3. 在插件管理中通过「版本」切换至 v0.1.0，可沿用兼容的当前设置。若使用「回退版本 → 确认回退」，CPRS 会恢复旧版上次启用的设置。切换后核对密钥范围、自动修复和失败处理。
4. 清除后请直接切换。若中途重载了插件，新请求可能重新写入汇总，需重新检查。放弃降级时重新加载插件即可恢复保存。以后再升级到 v0.2.0 时从零开始统计。

## 开发与构建

使用原生 Linux GNU ARM64 或 AMD64、Rust 1.99.1、Node.js 24、pnpm 12.30.1、Python 3.11+、Git、Bash、GNU tar、sha256sum 和 C 编译器。发布构建使用 Debian Bookworm。脚本优先使用 `PLUGIN_CLI` 或 PATH 中的 `cpr-plugin`，否则从 [Cargo.toml](Cargo.toml) 固定的 CPRS 提交构建官方打包器。

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
bash scripts/package
```

[GitHub Actions](.github/workflows/packages.yml) 可手动运行，也会在推送 v 开头的标签时运行。两个架构分别检查前端、编译并从包内解出二进制重跑会话测试。最后验证平台、插件能力、页面资源和 SHA-256，生成 verified-packages。发布使用通过验证的同一批文件。

基于 [CPRS 插件 SDK](https://github.com/zyycn/codex-proxy-rs/tree/v3.70.0/backend/crates/gateway-plugin/sdk) 和 [Codex Proxy UI](https://github.com/zyycn/codex-proxy-ui) 开发。许可证见 [Apache-2.0](LICENSE)。
