<script setup lang="ts">
import type { Compatibility, Route, Session } from './api/modules/stats'
import { ZButton } from '@codex-proxy/ui'
import { ArrowRight, Network, ShieldCheck } from '@lucide/vue'
import { computed, ref } from 'vue'

const props = defineProps<{ info: Compatibility }>()
const labels = {
  Api: 'API',
  OAuth: 'OAuth',
  Plus: 'Plus',
  Business: 'Business',
  Unknown: '未知认证',
}
const help = {
  仅检测: '只记录续聊风险，不改变账号或推理记录。',
  智能保护: '高风险时优先沿用可用原线路。无法安全续聊时暂停转发。',
  兼容修复: '仅在转发副本中省略符合条件的旧推理。可能损失部分推理上下文。',
}
const routes = computed(() => new Map(props.info.routes.map(r => [r.label, r])))
const more = ref(false)
const filter = ref('')
const filtered = computed(() => {
  const q = filter.value.trim().toLowerCase()
  return props.info.sessions.filter(s => !q || s.label.toLowerCase().includes(q) || routeName(routes.value.get(s.route)).toLowerCase().includes(q))
})
const sessions = computed(() => filtered.value.slice(0, more.value ? 256 : 3))
function routeName(r?: Route) {
  return r
    ? `${labels[r.kind]} · ${r.label}`
    : '未知线路'
}
function level(s: Session, refused: boolean) {
  if (s.missing || refused)
    return '高风险'
  if (s.overflow || s.high || s.refusedPlus || s.refusedBusiness)
    return '需留意'
  if (!s.items)
    return '数据不足'
  const current = routes.value.get(s.route)
  if (s.uncertain || s.foreign || s.warning || !current || ['Api', 'Unknown'].includes(current.kind))
    return '需留意'
  return '暂未发现异常'
}
function grade(r: Route) {
  if (r.missing || r.sourceErrors)
    return '高风险'
  if (r.invalid || r.notFound)
    return '有兼容错误'
  return r.received ? '暂未发现异常' : '数据不足'
}
function when(t: number) {
  return new Date(t * 1000).toLocaleString('zh-CN', {
    timeZone: 'Asia/Shanghai',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  })
}
</script>

<template>
  <div class="grid min-w-0 gap-4">
    <div class="flex flex-wrap items-center gap-2 text-z-text-secondary">
      <span class="inline-flex items-center gap-1 rounded-z bg-z-fill-secondary px-2.5 py-1 font-emphasis text-z-link">
        <ShieldCheck class="size-4" />{{ info.mode }}
      </span>
      <span>{{ help[info.mode] }}</span>
    </div>
    <div v-if="!info.sessions.length" class="rounded-z bg-z-fill-tertiary p-4 leading-relaxed text-z-text-secondary">
      暂无会话。通过已选密钥聊天后，这里会显示近期会话和切换风险。检测不额外调用模型。
    </div>
    <template v-else>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <strong>最近会话 · {{ info.sessions.length }}</strong>
        <input v-model="filter" type="search" placeholder="筛选编号或线路" aria-label="筛选会话编号或线路" autocomplete="off" class="min-w-0 rounded-z bg-z-fill-secondary px-3 py-2 text-z-text">
      </div>
      <p v-if="!sessions.length" role="status">
        没有匹配的会话
      </p>
      <div v-for="s in sessions" :key="s.label + s.updated + s.route" class="session">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="font-mono font-emphasis">{{ s.label }}</span>
          <span class="text-z-xs text-z-text-secondary">{{ when(s.updated) }} · {{ s.compact ? '自动压缩' : '普通续聊' }}</span>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <span>{{ routeName(routes.get(s.route)) }}</span>
          <ArrowRight class="size-4 text-z-text-tertiary" />
          <span v-for="(refused, plan) in { Business: s.refusedBusiness, Plus: s.refusedPlus }" :key="plan" class="inline-flex items-center gap-1.5">
            <strong>{{ plan }}</strong>
            <span class="grade" :data-risk="level(s, refused)">{{ level(s, refused) }}</span>
          </span>
        </div>
        <div class="flex flex-wrap gap-x-5 gap-y-1 text-z-text-secondary tabular-nums">
          <span>推理记录 {{ s.items }}{{ s.overflow ? '+' : '' }}</span>
          <span>有密文 {{ s.items - s.missing }}</span>
          <span :class="{ 'text-z-error-text': s.missing }">缺少内容 {{ s.missing }}</span>
          <span>其他线路 {{ s.foreign }}</span>
          <span v-if="s.uncertain">来源未知 {{ s.uncertain }}</span>
        </div>
        <p class="leading-relaxed">
          <strong>{{ s.action }}</strong>
          <span v-if="s.missing || s.high" class="text-z-text-secondary"> · 建议先保留可用原线路，切换前检查工具执行进度。</span>
          <span v-else-if="s.items" class="text-z-text-secondary"> · 有密文仍可能校验失败，无法提前保证无损续聊。</span>
        </p>
      </div>
      <div v-if="filtered.length > 3">
        <ZButton size="small" @click="more = !more">
          {{ more ? '收起' : `查看全部 ${filtered.length} 条` }}
        </ZButton>
      </div>
    </template>
    <h2><Network />线路兼容性</h2>
    <div v-if="info.routes.length" class="grid min-w-0 gap-3 lg:grid-cols-2">
      <div v-for="r in info.routes" :key="r.label" class="session">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <strong>{{ routeName(r) }}</strong>
          <span class="grade" :data-risk="grade(r)">{{ grade(r) }}</span>
        </div>
        <div class="grid grid-cols-2 gap-2 text-z-text-secondary tabular-nums">
          <span>返回推理 {{ r.received }}</span><span>缺少内容 {{ r.missing }}</span>
          <span>密文失败 {{ r.invalid }}</span><span>记录未找到 {{ r.notFound }}</span>
          <span>暂停转发 {{ r.blocked }}</span><span>省略旧记录 {{ r.omitted }}</span>
        </div>
        <p v-if="r.sourceErrors">
          本线路生成的记录被上游拒绝过 {{ r.sourceErrors }} 次（按记录和账号去重）
        </p>
      </div>
    </div>
    <p class="text-z-xs leading-relaxed text-z-text-secondary">
      会话按最近请求及本轮返回的推理记录估计，增量续接可能只含部分历史。线路按实际账号区分，错误计入拒绝请求的账号。Business 和 Plus 提示切换风险，同一套餐的不同账号可能表现不同。
      此处明细仅覆盖本次运行，每 15 秒刷新。换号前请核对最新记录。可在插件参数中调整保护模式。
    </p>
  </div>
</template>
