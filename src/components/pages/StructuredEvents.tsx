/**
 * 结构化事件列表（执行详情与服务会话详情共用）：
 * 序号 + 事件类型 + 时间 + JSON 载荷；超过上限时只显示前若干条并说明总数。
 */
import type { StructuredEventDto } from '@/api/client'
import { formatDateTime, isoTitle, t } from '@/i18n'

export const VISIBLE_EVENT_LIMIT = 50

function payloadText(payload: unknown): string {
  if (payload === null || payload === undefined) return t('common.dash')
  if (typeof payload === 'string') return payload
  try {
    return JSON.stringify(payload, null, 2)
  } catch {
    return String(payload)
  }
}

export function StructuredEvents({ events }: { events: readonly StructuredEventDto[] }) {
  const visible = events.slice(0, VISIBLE_EVENT_LIMIT)
  const hidden = events.length - visible.length
  return (
    <div className="pm-stack pm-stack--tight">
      <h3 className="pm-card__title">{t('task.eventsTitle')}</h3>
      {events.length === 0 ? (
        <p className="pm-page__stateText">{t('task.eventsEmpty')}</p>
      ) : (
        <>
          <ul className="pm-list">
            {visible.map((event) => (
              <li key={event.id} className="pm-list__row pm-stack pm-stack--tight">
                <div className="pm-row pm-row--wrap">
                  <span className="pm-card__subtitle">
                    #{event.seq} · {event.eventType || t('common.dash')}
                  </span>
                  <span className="pm-meta pm-tabular" title={isoTitle(event.createdAt)}>
                    {formatDateTime(event.createdAt)}
                  </span>
                </div>
                <pre className="pm-code pm-code--block">{payloadText(event.payload)}</pre>
              </li>
            ))}
          </ul>
          {hidden > 0 ? (
            <p className="pm-page__stateText">
              {t('task.eventsTruncated', { shown: visible.length, total: events.length })}
            </p>
          ) : null}
        </>
      )}
    </div>
  )
}
