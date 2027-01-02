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

const riskFields = [
  'attempts',
  'compact',
  'warnings',
  'received',
  'missing',
  'invalid',
  'notFound',
  'preferred',
  'blocked',
  'omitted',
] as const
export type Totals = Record<typeof fields[number], number> & { risk: Record<typeof riskFields[number], number> }
export type Version = '0.2.1' | '0.2.0' | '0.1.0'
export interface Route {
  kind: 'Api' | 'Business' | 'Plus' | 'OAuth' | 'Unknown'
  label: string
  received: number
  checks: number
  missing: number
  invalid: number
  notFound: number
  sourceErrors: number
  blocked: number
  omitted: number
}
export interface Session {
  label: string
  route: string
  action: string
  updated: number
  items: number
  missing: number
  uncertain: number
  foreign: number
  high: boolean
  refusedPlus: boolean
  refusedBusiness: boolean
  warning: boolean
  compact: boolean
  overflow: boolean
}

export interface Compatibility {
  mode: '仅检测' | '智能保护' | '兼容修复'
  sessions: Session[]
  routes: Route[]
}

export interface Stats {
  repair: boolean
  uptime: number
  totals: Totals
  week: Totals
  days: { day: number, totals: Totals }[]
  storageReady: boolean
  rollbackReady: boolean
  rollbackVersion: Version | null
  compatibility: Compatibility
  riskPending: boolean
  pending: number
}

function valid(counts?: Totals) {
  return counts && fields.every(k => Number.isSafeInteger(counts[k]) && counts[k] >= 0)
    && riskFields.every(k => Number.isSafeInteger(counts.risk?.[k]) && counts.risk[k] >= 0)
    && counts.repaired === counts.functionRepaired + counts.customRepaired + counts.unclassified
}

export async function stats() {
  const data = await get('session-guard/v1/stats') as Stats
  if (typeof data?.repair !== 'boolean' || !Number.isInteger(data.uptime)
    || typeof data.rollbackReady !== 'boolean'
    || (data.rollbackReady
      ? !['0.1.0', '0.2.0', '0.2.1'].includes(data.rollbackVersion ?? '')
      : data.rollbackVersion !== null)
    || typeof data.storageReady !== 'boolean' || !Number.isSafeInteger(data.pending)
    || typeof data.riskPending !== 'boolean' || !Array.isArray(data.compatibility?.sessions) || !Array.isArray(data.compatibility.routes)
    || !['仅检测', '智能保护', '兼容修复'].includes(data.compatibility.mode)
    || !valid(data.totals) || !valid(data.week)
    || !Array.isArray(data.days) || data.days.length !== 7
    || !data.days.every(item => Number.isSafeInteger(item.day) && valid(item.totals))) {
    throw new Error('统计格式异常')
  }
  return data
}
