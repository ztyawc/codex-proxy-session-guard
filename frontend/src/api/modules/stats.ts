import { get } from '../request'

export interface Stats {
  repair: boolean
  uptime: number
  totals: Record<'checked' | 'affected' | 'eligible' | 'repaired' | 'skipped' | 'unparsed', number>
}

export async function stats() {
  const data = await get('session-guard/v1/stats') as Stats
  if (typeof data?.repair !== 'boolean' || !Number.isInteger(data.uptime)
    || !data.totals || ![
    'checked',
    'affected',
    'eligible',
    'repaired',
    'skipped',
    'unparsed',
  ].every(k => Number.isInteger(data.totals[k as keyof Stats['totals']]))) {
    throw new Error('统计格式异常')
  }
  return data
}
