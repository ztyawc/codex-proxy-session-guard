import { get } from '../request'

const fields = [
  'checked',
  'affected',
  'eligible',
  'repaired',
  'functionRepaired',
  'customRepaired',
  'unclassified',
  'skipped',
  'unparsed',
  'firstSeen',
  'repeated',
  'meanUs',
  'p95Us',
  'maxUs',
] as const

export type Totals = Record<typeof fields[number], number>

export interface Stats {
  repair: boolean
  uptime: number
  totals: Totals
  week: Totals
  days: { day: number, totals: Totals }[]
  storageReady: boolean
  rollbackReady: boolean
  rollbackVersion: '0.2.0' | '0.1.0' | null
  pending: number
}

function valid(counts?: Totals) {
  return counts && fields.every(k => Number.isSafeInteger(counts[k]) && counts[k] >= 0)
    && counts.repaired === counts.functionRepaired + counts.customRepaired + counts.unclassified
}

export async function stats() {
  const data = await get('session-guard/v1/stats') as Stats
  if (typeof data?.repair !== 'boolean' || !Number.isInteger(data.uptime)
    || typeof data.rollbackReady !== 'boolean'
    || (data.rollbackReady
      ? !['0.1.0', '0.2.0'].includes(data.rollbackVersion ?? '')
      : data.rollbackVersion !== null)
    || typeof data.storageReady !== 'boolean' || !Number.isSafeInteger(data.pending)
    || !valid(data.totals) || !valid(data.week)
    || !Array.isArray(data.days) || data.days.length !== 7
    || !data.days.every(item => Number.isSafeInteger(item.day) && valid(item.totals))) {
    throw new Error('统计格式异常')
  }
  return data
}
