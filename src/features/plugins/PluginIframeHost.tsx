import { useEffect, useMemo, useRef, useState } from 'react'

import type { PluginPackageDetail } from '@/api/client'
import type { PagesPort } from '@/components/pages/port'
import { InlineNotice, LoadingState } from '@/components/pages/ui'
import { t } from '@/i18n'

import {
  FrameBridge,
  packageCsp,
  pluginFrameUrl,
  validateDevUiUrl,
  type PluginFrameTarget,
  type PluginFrameTheme,
} from './bridge'

export interface PluginIframeHostProps {
  detail: PluginPackageDetail
  entry: string
  slotType: 'sidebarPage' | 'dashboardWidget' | 'detailTab'
  slotId: string
  theme: PluginFrameTheme
  port?: PagesPort
  target?: PluginFrameTarget
  title?: string
  initialHeight?: number
}

export function PluginIframeHost({
  detail,
  entry,
  slotType,
  slotId,
  theme,
  port,
  target,
  title,
  initialHeight = 240,
}: PluginIframeHostProps) {
  const iframeRef = useRef<HTMLIFrameElement>(null)
  const bridgeRef = useRef<FrameBridge | null>(null)
  const [ready, setReady] = useState(false)
  const [height, setHeight] = useState(initialHeight)
  const development = validateDevUiUrl(detail.devUiUrl)
  const source = useMemo(() => {
    try {
      return pluginFrameUrl(detail, entry)
    } catch {
      return null
    }
  }, [detail, entry])

  useEffect(() => {
    const listener = (event: MessageEvent) => {
      const bridge = bridgeRef.current
      if (!bridge) return
      bridge.acceptWindowMessage(event)
      if (bridge.ready) setReady(true)
    }
    window.addEventListener('message', listener)
    return () => window.removeEventListener('message', listener)
  }, [])

  useEffect(() => {
    bridgeRef.current?.updateTheme(theme)
  }, [theme])

  useEffect(() => () => {
    const bridge = bridgeRef.current
    bridgeRef.current = null
    if (bridge) void bridge.revoke('unmount')
  }, [])

  if (!source) {
    return <InlineNotice tone="error">{t('plugin.manage.devUrlInvalid')}</InlineNotice>
  }

  const handleLoad = () => {
    const iframe = iframeRef.current
    if (!port || !iframe?.contentWindow || typeof MessageChannel !== 'function') return
    // onLoad 也可能由 iframe 内部再次导航触发；旧帧的私有端口必须立即失效，
    // 不能让旧文档继续调用新挂载的 IPC 或收到新主题。
    const previous = bridgeRef.current
    bridgeRef.current = null
    if (previous) void previous.revoke('package_changed')
    setReady(false)
    const bridge = new FrameBridge({
      channel: new MessageChannel(),
      contentWindow: iframe.contentWindow,
      port,
      detail,
      slotType,
      slotId,
      theme,
      target,
      onHeight: setHeight,
    })
    bridgeRef.current = bridge
    bridge.start()
  }

  return (
    <div
      className="pm-plugin-frame"
      data-slot-type={slotType}
      data-plugin-registration={detail.registrationId}
      style={slotType === 'dashboardWidget' ? { height: `${height}px` } : undefined}
    >
      {development ? (
        <span className="pm-badge" data-tone="warning">{t('plugin.view.development')}</span>
      ) : null}
      {!ready ? (
        <div className="pm-plugin-frame__loading">
          <LoadingState label={t('common.loading')} />
        </div>
      ) : null}
      <iframe
        ref={iframeRef}
        className="pm-plugin-frame__surface"
        src={source}
        title={title ?? `${detail.name} · ${slotId}`}
        sandbox={development ? 'allow-scripts allow-forms allow-same-origin' : 'allow-scripts allow-forms'}
        {...(development ? {} : { csp: packageCsp(detail.registrationId) })}
        referrerPolicy="no-referrer"
        allow="clipboard-write 'none'"
        data-opaque-origin={development ? 'false' : 'true'}
        onLoad={handleLoad}
      />
      {!development ? <p className="pm-plugin-frame__securityNote">{t('plugin.view.cspNote')}</p> : null}
    </div>
  )
}
