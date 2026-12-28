// @env browser
interface Bridge {
  readonly version: number
  request: (input: { method: 'GET' | 'POST', path: string, contentType?: string, body?: string }) => Promise<{
    status: number
    body: ArrayBuffer
  }>
}

declare global {
  interface Window {
    readonly codexProxyPlugin?: Bridge
  }
}

export async function get(path: string): Promise<unknown> {
  const host = window.codexProxyPlugin
  if (host?.version !== 2)
    throw new Error('请从 CPR 插件菜单打开此页')
  const response = await host.request({ method: 'GET', path })
  if (response.status !== 200)
    throw new Error('无法读取运行统计')
  return JSON.parse(new TextDecoder().decode(response.body))
}

export async function prepareRollback() {
  const host = window.codexProxyPlugin
  if (host?.version !== 2)
    throw new Error('请从 CPR 插件菜单打开此页')
  const reply = await host.request({
    method: 'POST',
    path: 'session-guard/v1/prepare-rollback',
    contentType: 'application/json',
    body: JSON.stringify({ confirm: 'erase-statistics-for-0.1.0' }),
  })
  if (reply.status !== 200 || JSON.parse(new TextDecoder().decode(reply.body)).rollbackReady !== true)
    throw new Error('回退准备未完成')
}
