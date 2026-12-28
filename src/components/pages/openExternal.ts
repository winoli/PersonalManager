/**
 * 外链真实打开（doc/04 §4.3/§4.4 的就绪地址与就绪链接）。
 *
 * WebView2 内 `<a target="_blank">` 不会唤起系统浏览器，必须经
 * `tauri-plugin-opener` 的 `openUrl` 走系统默认程序。插件不可用或调用失败时
 * 回退 `window.open(url, '_blank', 'noopener')`（WebView 外环境仍可用）；
 * 两者都失败时静默返回，不伪造成功提示。仅允许 http/https URL。
 */
import { openUrl } from '@tauri-apps/plugin-opener'

/** 仅 http/https 视为外链；解析失败或其它协议（file:、javascript: 等）一律拒绝。 */
export function isHttpUrl(url: string): boolean {
  try {
    const parsed = new URL(url)
    return parsed.protocol === 'http:' || parsed.protocol === 'https:'
  } catch {
    return false
  }
}

/** 用系统默认浏览器打开 http/https 链接；非 http(s) 直接忽略。 */
export async function openExternalUrl(url: string): Promise<void> {
  if (!isHttpUrl(url)) return
  try {
    await openUrl(url)
  } catch {
    if (typeof window !== 'undefined' && typeof window.open === 'function') {
      window.open(url, '_blank', 'noopener')
    }
  }
}
