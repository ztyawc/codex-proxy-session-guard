<script setup lang="ts">
import type { Stats } from './api/modules/stats'
import { ZButton, ZConfigProvider } from '@codex-proxy/ui'
import { zhHans } from '@codex-proxy/ui/locale'
import { Activity, Eye, RefreshCw, ShieldCheck, SlidersHorizontal } from '@lucide/vue'
import { computed, onMounted, shallowRef } from 'vue'
import { stats } from './api/modules/stats'

const data = shallowRef<Stats>()
const loading = shallowRef(false)
const failed = shallowRef(false)
const updated = shallowRef('')
const totals = computed(() => data.value?.totals)
const cards = computed(() => [
  { label: '检查请求', value: totals.value?.checked, unit: '次' },
  { label: '含异常的请求', value: totals.value?.affected, unit: '次' },
  {
    label: data.value?.repair ? '已修复 ID' : '可修复 ID',
    value: data.value?.repair ? totals.value?.repaired : totals.value?.eligible,
    unit: '项',
  },
  { label: '跳过的异常 ID', value: totals.value?.skipped, unit: '项' },
])

async function refresh() {
  if (loading.value)
    return
  loading.value = true
  failed.value = false
  try {
    data.value = await stats()
    updated.value = new Date().toLocaleTimeString('zh-CN')
  }
  catch {
    failed.value = true
  }
  finally {
    loading.value = false
  }
}
onMounted(refresh)
</script>

<template>
  <ZConfigProvider :locale="zhHans">
    <main class="grid min-w-0 gap-4 font-sans text-z-sm text-z-text">
      <section class="panel">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <h2><Activity />运行统计</h2>
          <ZButton size="small" :disabled="loading" @click="refresh">
            <RefreshCw class="mr-1.5 size-3.5" :class="{ 'animate-spin': loading }" />刷新
          </ZButton>
        </div>
        <p v-if="failed" role="alert" class="text-z-error-text">
          刷新失败，请检查插件是否启用后重试{{ data ? '。当前显示上次读取的结果' : '' }}
        </p>
        <p v-if="loading && !data" role="status">
          正在读取统计
        </p>
        <template v-if="data">
          <div class="flex flex-wrap items-center gap-2 text-z-text-secondary">
            <span class="inline-flex items-center gap-1 rounded-z bg-z-fill-secondary px-2.5 py-1 font-emphasis text-z-link">
              <component :is="data.repair ? ShieldCheck : Eye" class="size-4" />
              {{ data.repair ? '自动修复' : '仅观察' }}
            </span>
            {{ data.repair ? '只省略满足条件的错误 ID' : '只统计，原样转发请求' }}
          </div>
          <div class="grid grid-cols-2 gap-3 lg:grid-cols-4" aria-live="polite">
            <div v-for="card in cards" :key="card.label" class="grid min-w-0 gap-2 rounded-z bg-z-fill-tertiary p-3 sm:p-4">
              <span class="text-z-text-secondary">{{ card.label }}</span>
              <span class="wrap-anywhere text-2xl font-heavy tabular-nums">{{ card.value?.toLocaleString('zh-CN') }} <small class="text-z-xs font-normal text-z-text-secondary">{{ card.unit }}</small></span>
            </div>
          </div>
          <div class="flex flex-wrap justify-between gap-2 text-z-xs text-z-text-secondary">
            <span>统计自本次插件启动，重启或重新加载后清零</span>
            <span>更新于 {{ updated }}</span>
          </div>
          <p v-if="data.totals.unparsed" class="text-z-text-secondary">
            另有 {{ data.totals.unparsed }} 次请求未能解析，已原样转发
          </p>
        </template>
      </section>
      <section class="panel">
        <h2><SlidersHorizontal />修复范围</h2>
        <div class="grid gap-3 leading-relaxed text-z-text-secondary">
          <p>在「插件管理 → 会话兼容助手 → 设置 → 高级设置」选择 API 密钥。范围留空时，所有匹配的请求都会经过检查</p>
          <p>在「插件参数」中将「自动修复工具调用 ID」设为「是」并保存。仅当 id 与 call_id 同为一个 call_ 开头的值、调用和结果唯一配对且没有其他条目引用时，才省略 id</p>
          <p>无法确认关联的异常 ID 会保留。插件不更改工具结果或加密推理记录，不保存聊天内容</p>
        </div>
      </section>
    </main>
  </ZConfigProvider>
</template>
