<script setup lang="ts">
import type { Stats, Version } from './api/modules/stats'
import { ZButton, ZConfigProvider } from '@codex-proxy/ui'
import { zhHans } from '@codex-proxy/ui/locale'
import { Activity, Eye, RefreshCw, ShieldCheck, SlidersHorizontal } from '@lucide/vue'
import { computed, onMounted, onUnmounted, shallowRef } from 'vue'
import { stats } from './api/modules/stats'
import { prepareRollback } from './api/request'
import CompatibilityPanel from './CompatibilityPanel.vue'

const data = shallowRef<Stats>()
const loading = shallowRef(false)
const failed = shallowRef(false)
const confirmation = shallowRef('')
const target = shallowRef<Version>('0.2.1')
const requiredText = computed(() => target.value === '0.2.1'
  ? '保留工具统计'
  : target.value === '0.2.0'
    ? '合并统计'
    : '清除统计')
const preparing = shallowRef(false)
const rollbackError = shallowRef(false)
const updated = shallowRef('')
const ranges = ['今日', '近 7 天', '累计'] as const
const range = shallowRef<typeof ranges[number]>('今日')
const totals = computed(() => {
  if (range.value === '今日')
    return data.value?.days.at(-1)?.totals
  if (range.value === '近 7 天')
    return data.value?.week
  return data.value?.totals
})
const cards = computed(() => [
  { label: '检查请求', value: totals.value?.checked },
  { label: '含异常的请求', value: totals.value?.affected },
  { label: '符合修复条件的 ID', value: totals.value?.eligible },
  { label: '跳过的异常 ID', value: totals.value?.skipped },
  { label: '已修复 ID', value: totals.value?.repaired },
  { label: '首次修复', value: totals.value?.firstSeen },
  { label: '重复修复', value: totals.value?.repeated },
  { label: '未解析请求', value: totals.value?.unparsed },
])
const days = computed(() => data.value?.days.map(({ day, totals }) => ({
  date: new Date(day * 86400000).toISOString().slice(5, 10),
  ...totals,
})))
function latency(us: number) {
  return totals.value?.checked
    ? `${(us / 1000).toFixed(3)} ms`
    : '—'
}

async function refresh() {
  if (loading.value)
    return
  loading.value = true
  failed.value = false
  try {
    data.value = await stats()
    updated.value = new Date().toLocaleTimeString('zh-CN', { timeZone: 'Asia/Shanghai' })
  }
  catch {
    failed.value = true
  }
  finally {
    loading.value = false
  }
}
async function prepareForRollback() {
  if (confirmation.value !== requiredText.value || loading.value || preparing.value || failed.value)
    return
  preparing.value = true
  rollbackError.value = false
  try {
    await prepareRollback(target.value)
    confirmation.value = ''
    await refresh()
  }
  catch {
    rollbackError.value = true
  }
  finally {
    preparing.value = false
  }
}
let timer: number
onMounted(() => {
  void refresh()
  timer = window.setInterval(() => {
    if (!document.hidden && !preparing.value)
      void refresh()
  }, 15000)
})
onUnmounted(() => window.clearInterval(timer))
</script>

<template>
  <ZConfigProvider :locale="zhHans">
    <main class="grid min-w-0 gap-4 font-sans text-z-sm text-z-text">
      <section class="panel">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <h2><Activity />会话兼容性</h2>
          <ZButton size="small" :disabled="loading || preparing" @click="refresh">
            <RefreshCw class="mr-1.5 size-3.5" :class="{ 'animate-spin': loading }" />刷新
          </ZButton>
        </div>
        <p v-if="failed" role="alert" class="text-z-error-text">
          刷新失败，请检查插件是否启用后重试{{ data ? '。当前显示上次读取的结果' : '' }}
        </p>
        <p v-if="loading && !data" role="status">
          正在读取统计
        </p>
        <template v-if="data && totals">
          <CompatibilityPanel :info="data.compatibility" />
          <h2><Activity />运行统计</h2>
          <div class="flex flex-wrap items-center gap-2 text-z-text-secondary">
            <span class="inline-flex items-center gap-1 rounded-z bg-z-fill-secondary px-2.5 py-1 font-emphasis text-z-link">
              <component :is="data.repair ? ShieldCheck : Eye" class="size-4" />
              {{ data.repair ? '工具 ID 自动修复' : '工具 ID 仅观察' }}
            </span>
            {{ data.repair ? '只省略满足条件的错误 ID' : '保留工具编号' }}
          </div>
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex flex-wrap gap-2" role="group" aria-label="统计周期">
              <ZButton v-for="label in ranges" :key="label" size="small" :aria-pressed="range === label" :type="label === range ? 'primary' : 'default'" @click="range = label">
                {{ label }}
              </ZButton>
            </div>
            <span class="text-z-xs text-z-text-secondary">北京时间 · 更新于 {{ updated }}</span>
          </div>
          <div class="grid grid-cols-2 gap-3 rounded-z border border-solid border-z-border-secondary p-3 sm:grid-cols-4">
            <div
              v-for="[name, value] in [
                ['发现推理记录', totals.risk.received], ['缺少内容', totals.risk.missing], ['密文验证失败', totals.risk.invalid], ['找不到记录', totals.risk.notFound],
                ['检查自动压缩', totals.risk.compact], ['优选原线路', totals.risk.preferred], ['暂停转发', totals.risk.blocked], ['省略旧记录', totals.risk.omitted],
              ]" :key="name" class="grid gap-1"
            >
              <span class="text-z-text-secondary">{{ name }}</span>
              <strong class="text-xl tabular-nums">{{ value.toLocaleString('zh-CN') }}</strong>
            </div>
          </div>
          <p class="text-z-xs text-z-text-secondary">
            共检查 {{ totals.risk.attempts }} 次上游尝试，其中 {{ totals.risk.warnings }} 次带有风险信号。以下统计按工具调用计算。
          </p>
          <div class="grid grid-cols-2 gap-3 lg:grid-cols-4" aria-live="polite">
            <div v-for="card in cards" :key="card.label" class="grid min-w-0 gap-2 rounded-z bg-z-fill-tertiary p-3 sm:p-4">
              <span class="text-z-text-secondary">{{ card.label }}</span>
              <span class="wrap-anywhere text-2xl font-heavy tabular-nums">{{ card.value?.toLocaleString('zh-CN') }}</span>
            </div>
          </div>
          <div class="flex flex-wrap gap-x-6 gap-y-2 text-z-sm tabular-nums">
            <span>函数调用（fc） <strong>{{ totals.functionRepaired.toLocaleString('zh-CN') }}</strong></span>
            <span>自定义工具（ctc） <strong>{{ totals.customRepaired.toLocaleString('zh-CN') }}</strong></span>
            <span v-if="totals.unclassified" class="text-z-text-secondary">旧版未分类 {{ totals.unclassified.toLocaleString('zh-CN') }}</span>
          </div>
          <div class="flex flex-wrap gap-x-6 gap-y-2 tabular-nums">
            <span>平均检查 {{ latency(totals.meanUs) }}</span>
            <span>P95 约 {{ latency(totals.p95Us) }}</span>
            <span>最长 {{ latency(totals.maxUs) }}</span>
          </div>
          <div class="grid gap-2 text-z-xs leading-relaxed text-z-text-secondary">
            <p>耗时含排队与历史检查，不含统计存储和上游等待。未解析请求原样转发。</p>
            <p>按 API 密钥、调用类型和调用 ID 去重，最多记住 65,536 个不同组合。重启或重新加载会重置去重缓存，已保存的累计值保留。观察期间不计入修复。</p>
            <p v-if="data.rollbackReady" role="status" class="text-z-error-text">
              {{ data.rollbackVersion === '0.2.1' ? '已保留工具统计' : data.rollbackVersion === '0.2.0' ? '已合并分类并保留汇总' : '已清除保存的汇总' }}，暂停写入。请在插件管理点「回退版本」，选 v{{ data.rollbackVersion }} 并确认回退。如要恢复保存，请重新加载插件。
            </p>
            <p v-else-if="!data.storageReady" role="status" class="text-z-error-text">
              统计尚未同步，当前数字可能不完整。请求照常处理，请稍后刷新。
            </p>
            <p v-else-if="data.pending || data.riskPending">
              有新增数据等待保存。
            </p>
            <p v-else>
              汇总已保存至 CPRS 插件私有状态。
            </p>
          </div>
        </template>
      </section>
      <section v-if="days" class="panel">
        <h2><Activity />近 7 天趋势</h2>
        <table class="w-full text-right text-z-xs tabular-nums sm:text-z-sm">
          <thead class="text-z-text-secondary">
            <tr>
              <th scope="col" class="text-left">
                日期
              </th>
              <th scope="col">
                请求
              </th>
              <th scope="col">
                <span class="sm:hidden">异常</span><span class="hidden sm:inline">异常请求</span>
              </th>
              <th scope="col">
                <span class="sm:hidden">修复</span><span class="hidden sm:inline">修复 ID</span>
              </th>
              <th scope="col">
                <span class="sm:hidden">重复</span><span class="hidden sm:inline">重复修复</span>
              </th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="d in days" :key="d.date">
              <th scope="row" class="text-left font-normal">
                {{ d.date }}
              </th>
              <td>{{ d.checked }}</td>
              <td>{{ d.affected }}</td>
              <td class="text-z-link">
                {{ d.repaired }}
              </td>
              <td>{{ d.repeated }}</td>
            </tr>
          </tbody>
        </table>
      </section>
      <section class="panel">
        <h2><SlidersHorizontal />修复范围</h2>
        <div class="grid gap-3 leading-relaxed text-z-text-secondary">
          <p>在「插件管理 → 会话兼容助手 → 设置 → 高级设置」取消「应用于所有请求」，在请求中间件选择 API 密钥。可限定密钥的新增阶段建议设置相同范围，逐项核对失败处理。保持勾选时所有匹配请求都会经过检查。</p>
          <p>在「插件参数」中将「自动修复工具调用 ID」设为「是」并保存。仅当 id 与 call_id 同为一个 call_ 开头的值、调用和结果唯一配对且没有其他条目引用时，才省略 id。</p>
          <p>无法确认关联的异常 ID 会保留。插件保留工具结果和压缩项，不保存聊天正文。兼容修复仅尝试省略符合条件的旧推理，可能损失部分上下文。</p>
        </div>
        <details v-if="data && !data.rollbackReady" class="text-z-xs text-z-text-secondary">
          <summary class="cursor-pointer">
            仅在需要回退旧版本时使用
          </summary>
          <div class="mt-3 grid gap-3 leading-relaxed">
            <div class="flex flex-wrap gap-2" role="group" aria-label="回退目标">
              <ZButton v-for="v in (['0.2.1', '0.2.0', '0.1.0'] as const)" :key="v" size="small" :type="target === v ? 'primary' : 'default'" :aria-pressed="target === v" :disabled="preparing" @click="target = v; confirmation = ''">
                v{{ v }}
              </ZButton>
            </div>
            <p v-if="target === '0.2.1'">
              回退至 v0.2.1 会永久移除续聊风险统计，保留工具分类及每日汇总。
            </p>
            <p v-else-if="target === '0.2.0'">
              v0.2.0 只支持合并后的统计。此操作会永久移除续聊风险统计和工具分类明细，保留修复总数和每日汇总。
            </p>
            <p v-else>
              v0.1.0 不支持保存统计。此操作将永久清除本插件的全部统计。
            </p>
            <p>请先记录需要的数字。确认后本次运行暂停保存，修复设置和 API 密钥范围不变。普通升级、停用无需操作。</p>
            <label for="rollback-confirm" class="flex flex-wrap items-center gap-2">
              输入「{{ requiredText }}」确认
              <input id="rollback-confirm" v-model="confirmation" class="min-w-0 rounded-z bg-z-fill-secondary p-2 text-z-text" :disabled="preparing" autocomplete="off">
            </label>
            <div>
              <ZButton size="small" :disabled="loading || preparing || failed || confirmation !== requiredText" @click="prepareForRollback">
                {{ requiredText }}并准备回退
              </ZButton>
            </div>
            <p v-if="rollbackError" role="alert" class="text-z-error-text">
              未确认回退准备结果，请刷新后核对。
            </p>
          </div>
        </details>
      </section>
    </main>
  </ZConfigProvider>
</template>
