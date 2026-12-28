// @env browser
interface Bridge {
  readonly version: number
  request: (input: { method: 'GET', path: string }) => Promise<{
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
