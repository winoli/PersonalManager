import { beforeEach, describe, expect, it, vi } from 'vitest'

const openUrlMock = vi.hoisted(() => vi.fn())

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: openUrlMock }))

import { isHttpUrl, openExternalUrl } from '@/components/pages/openExternal'

describe('openExternal（系统浏览器外链）', () => {
  beforeEach(() => {
    openUrlMock.mockReset()
    openUrlMock.mockResolvedValue(undefined)
    vi.spyOn(window, 'open').mockReturnValue(null)
  })

  it('http/https 通过 opener 插件 openUrl 打开，不走 window.open', async () => {
    await openExternalUrl('http://127.0.0.1:8080/')
    expect(openUrlMock).toHaveBeenCalledTimes(1)
    expect(openUrlMock).toHaveBeenCalledWith('http://127.0.0.1:8080/')
    expect(window.open).not.toHaveBeenCalled()

    await openExternalUrl('https://example.test/docs')
    expect(openUrlMock).toHaveBeenLastCalledWith('https://example.test/docs')
    expect(openUrlMock).toHaveBeenCalledTimes(2)
    expect(window.open).not.toHaveBeenCalled()
  })

  it('非 http(s) 一律拒绝：不调用插件也不调用 window.open', async () => {
    await openExternalUrl('file:///C:/Windows/System32/calc.exe')
    await openExternalUrl('javascript:alert(1)')
    await openExternalUrl('ftp://example.test/file')
    await openExternalUrl('not a url')
    await openExternalUrl('')
    expect(openUrlMock).not.toHaveBeenCalled()
    expect(window.open).not.toHaveBeenCalled()
  })

  it('openUrl 失败时回退 window.open(url, "_blank", "noopener")', async () => {
    openUrlMock.mockRejectedValueOnce(new Error('opener unavailable'))
    await openExternalUrl('http://127.0.0.1:8080/ready')
    expect(openUrlMock).toHaveBeenCalledTimes(1)
    expect(window.open).toHaveBeenCalledWith(
      'http://127.0.0.1:8080/ready',
      '_blank',
      'noopener',
    )
  })

  it('openUrl 失败且 window.open 不可用时静默不抛错', async () => {
    openUrlMock.mockRejectedValueOnce(new Error('opener unavailable'))
    window.open = undefined as unknown as typeof window.open
    await expect(openExternalUrl('http://127.0.0.1:8080/ready')).resolves.toBeUndefined()
  })
})

describe('isHttpUrl', () => {
  it('仅允许 http/https', () => {
    expect(isHttpUrl('http://127.0.0.1:8080/')).toBe(true)
    expect(isHttpUrl('https://example.test/')).toBe(true)
    expect(isHttpUrl('FTP://example.test/')).toBe(false)
    expect(isHttpUrl('file:///C:/x')).toBe(false)
    expect(isHttpUrl('javascript:alert(1)')).toBe(false)
    expect(isHttpUrl('')).toBe(false)
    expect(isHttpUrl('not a url')).toBe(false)
  })
})
