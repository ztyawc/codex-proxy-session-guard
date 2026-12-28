# CPRS 会话兼容助手

在 [Codex Proxy RS](https://github.com/zyycn/codex-proxy-rs) 转发 Responses 请求前，检查跨中转续聊时出现的 `invalid_id_prefix` 错误。适用于报错要求 `ctc`，但历史中自定义工具调用的 `id` 被填成同一条记录的 `call_…` 的情况。

**安装后默认仅观察。要修复请求，请选择自己的 API 密钥并打开自动修复。** 插件独立运行，管理页已包含在安装包中，无需替换 CPRS 管理端、修改 Codex 历史或挂载额外目录。

## 安装与设置

已在官方 [CPRS 3.70.0](https://github.com/zyycn/codex-proxy-rs/tree/v3.70.0) 上进行本地联调。要求 3.70.0 起的 3.x 版本，并兼容插件协议 9、中间件 v7、管理能力 v2。其他宿主版本需另行验证。

1. 从 [Releases](https://github.com/ztyawc/codex-proxy-session-guard/releases/latest) 下载与网关架构匹配的 **.tar.gz**。Linux ARM64 选 `aarch64`，Linux AMD64 选 `x86_64`。无需解压。可在下载目录用 `sha256sum -c 文件名.tar.gz.sha256` 核对同名校验文件。
2. 打开「插件 → 插件管理 → 安装插件 → 上传包」，选中 .tar.gz，点「下一步」，确认发布者为 ztyawc、插件 ID 为 `ztyawc.session-guard`，再点「安装」。确认插件已启用。
3. 在「插件管理」打开「会话兼容助手 → 设置 → 高级设置」，在请求中间件的「API密钥（可多选）」中选中自己使用的 Key。范围留空表示不限。其他请求范围与故障策略由 [CPRS 高级设置](https://github.com/zyycn/codex-proxy-rs/blob/v3.70.0/docs/plugins.md#请求范围与入口认证)控制。
4. 切回「插件参数」，将「自动修复工具调用 ID」设为「是」，点「保存设置」。只想了解影响范围时保持「否」。
5. 让 Codex 通过这台 CPRS 和选中的 Key 发送请求。进入「插件 → 会话兼容助手」点「刷新」，检查当前模式和统计。以前的聊天无需重复导入。若之前有操作中断，请先检查文件和执行状态，避免重复执行。

将参数调回「否」即可停止改写。若要完全移出请求链，在插件管理中停用。首次安装使用宿主默认范围，启用时所有匹配请求都可能经过观察，建议在共享网关上先安排好启用时机。插件按 `trustedProcess` 运行，具有与网关相同的系统权限，请只安装可信来源的包。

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
- 「跳过的异常 ID」显示无法安全处理的 `call_` 条目数。解析失败或输入超过 32,768 项时整份请求原样通过。插件只在进程内保留汇总数字，重新加载后清零，不写入聊天内容、工具结果或密钥。网关自身日志设置仍然生效。
- 插件只影响经过当前 CPRS 且命中绑定的流量。直接切到其他中转、未发送给网关的历史、缺少配对结果的调用、其他接口、需要强制条目 ID 的上游，以及加密推理验证失败均超出本版范围。
- 通过原版 CPRS 和模拟上游验证转发行为。实际服务商的校验规则可能不同。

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
