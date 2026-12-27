import {
  AlertTriangle,
  Ban,
  CheckCircle2,
  Circle,
  Clock,
  Play,
  Radio,
  Square,
  XCircle,
} from 'lucide-react'
import type { ReactElement } from 'react'

import type { GatewayNavStatus, SummaryKind } from './contracts'

export type StatusGlyphKind = SummaryKind | GatewayNavStatus

function statusIcon(status: StatusGlyphKind): ReactElement {
  const props = { size: 14, strokeWidth: 1.75, 'aria-hidden': true } as const
  switch (status) {
    case 'running':
      return <Play {...props} />
    case 'stopping':
      return <Square {...props} />
    case 'waiting':
      return <Clock {...props} />
    case 'attention':
      return <AlertTriangle {...props} />
    case 'unavailable':
      return <Ban {...props} />
    case 'idle':
      return <Circle {...props} />
    case 'ready':
      return <Radio {...props} />
    case 'error':
      return <XCircle {...props} />
    default:
      return <CheckCircle2 {...props} />
  }
}

/**
 * 摘要状态图标：始终配合形状与可读文案/aria-label，不只依赖颜色（doc/04 §5.2）。
 */
export function StatusGlyph({ status }: { status: StatusGlyphKind }) {
  return (
    <span className="pm-status-glyph" data-status={status} aria-hidden="true">
      {statusIcon(status)}
    </span>
  )
}
