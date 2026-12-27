import { useEffect, useRef, useState } from 'react'

import type { ShellInvalidationEvent, ShellPort, ShellTopic } from './contracts'

export interface InvalidationSignal extends ShellInvalidationEvent {
  /** 单调递增序号，保证同一主题的连续事件也能触发重新拉取。 */
  nonce: number
}

/**
 * 订阅后端读模型的失效通知（doc/04 §7.1）。
 * 返回最后一次失效信号；卸载时调用端口返回的退订函数。
 * 该 hook 应在加载快照的 hook 之前调用，保证“先订阅、再读取”。
 */
export function useShellInvalidation(port: ShellPort | null): InvalidationSignal | null {
  const [signal, setSignal] = useState<InvalidationSignal | null>(null)
  const nonceRef = useRef(0)

  useEffect(() => {
    if (!port?.subscribe) return undefined
    const unsubscribe = port.subscribe((event) => {
      nonceRef.current += 1
      setSignal({ ...event, nonce: nonceRef.current })
    })
    return () => {
      unsubscribe()
    }
  }, [port])

  return signal
}

/**
 * 将失效信号按主题折算为递增计数，仅当收到对应主题事件时变化，
 * 以便作为各数据加载 effect 的依赖项。
 */
export function useTopicRevision(signal: InvalidationSignal | null, topic: ShellTopic): number {
  const revisionRef = useRef(0)
  const seenRef = useRef<InvalidationSignal | null>(null)
  if (signal && signal !== seenRef.current) {
    seenRef.current = signal
    if (signal.topic === topic) revisionRef.current += 1
  }
  return revisionRef.current
}
