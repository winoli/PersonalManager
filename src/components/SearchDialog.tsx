import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
} from 'react'
import { Search, X } from 'lucide-react'

import { t, type MessageKey } from '@/i18n'

import type {
  ShellPort,
  ShellSearchCategory,
  ShellSearchResult,
} from './shell/contracts'
import { errorMessage } from './shell/format'
import { ROUTES } from './shell/router'

export interface SearchDialogProps {
  port: ShellPort | null
  onClose: () => void
  navigate: (path: string) => void
}

type SearchStatus = 'idle' | 'loading' | 'ready' | 'error'

interface SearchState {
  status: SearchStatus
  results: ShellSearchResult[]
  truncated: boolean
  error: string | null
  query: string
}

const IDLE_STATE: SearchState = { status: 'idle', results: [], truncated: false, error: null, query: '' }

const SEARCH_DEBOUNCE_MS = 200

const QUICK_LINKS: ReadonlyArray<{ path: string; labelKey: MessageKey }> = [
  { path: ROUTES.dashboard, labelKey: 'nav.overview' },
  { path: ROUTES.gateway, labelKey: 'nav.gateway' },
  { path: ROUTES.activity, labelKey: 'nav.activity' },
  { path: ROUTES.settings, labelKey: 'nav.settings' },
]

/**
 * 全局搜索弹层（Ctrl+K）：200 ms 防抖、AbortSignal 取消防抖前的旧请求，
 * 结果按类别分组，↑↓ 选择、Enter 打开、Escape 关闭并归还焦点。
 */
export function SearchDialog({ port, onClose, navigate }: SearchDialogProps) {
  const uid = useId()
  const listboxId = `${uid}-results`
  const optionId = (index: number) => `${uid}-option-${index}`

  const canSearch = typeof port?.search === 'function'
  const [query, setQuery] = useState('')
  const [state, setState] = useState<SearchState>(IDLE_STATE)
  const [activeIndex, setActiveIndex] = useState(0)
  const [retryNonce, setRetryNonce] = useState(0)
  const inputRef = useRef<HTMLInputElement | null>(null)

  useEffect(() => {
    inputRef.current?.focus()
  }, [])

  useEffect(() => {
    const searchFn = port?.search
    if (!canSearch || !searchFn) return undefined
    const q = query.trim()
    if (q.length === 0) {
      setState(IDLE_STATE)
      setActiveIndex(0)
      return undefined
    }
    let active = true
    const controller = new AbortController()
    setState({ status: 'loading', results: [], truncated: false, error: null, query: q })
    const timer = setTimeout(() => {
      searchFn(q, controller.signal).then(
        (response) => {
          if (!active || controller.signal.aborted) return
          const results = Array.isArray(response.results) ? response.results : []
          setState({
            status: 'ready',
            results,
            truncated: Boolean(response.truncated),
            error: null,
            query: q,
          })
          setActiveIndex(0)
        },
        (cause: unknown) => {
          if (!active || controller.signal.aborted) return
          const name =
            cause && typeof cause === 'object' && 'name' in cause
              ? String((cause as { name: unknown }).name)
              : ''
          if (name === 'AbortError') return
          setState({
            status: 'error',
            results: [],
            truncated: false,
            error: errorMessage(cause),
            query: q,
          })
        },
      )
    }, SEARCH_DEBOUNCE_MS)
    return () => {
      active = false
      clearTimeout(timer)
      controller.abort()
    }
  }, [query, retryNonce, canSearch, port])

  const groups = useMemo(() => {
    const order: ShellSearchCategory[] = []
    const map = new Map<ShellSearchCategory, Array<{ item: ShellSearchResult; index: number }>>()
    state.results.forEach((item, index) => {
      const existing = map.get(item.category)
      if (existing) existing.push({ item, index })
      else {
        map.set(item.category, [{ item, index }])
        order.push(item.category)
      }
    })
    return order.map((category) => ({ category, entries: map.get(category) ?? [] }))
  }, [state.results])

  const openResult = (result: ShellSearchResult) => {
    navigate(result.path)
    onClose()
  }

  const handleKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key === 'Escape') {
      event.preventDefault()
      event.stopPropagation()
      onClose()
      return
    }
    if (event.target !== inputRef.current) return
    if (state.status !== 'ready' || state.results.length === 0) return
    const count = state.results.length
    if (event.key === 'ArrowDown') {
      event.preventDefault()
      setActiveIndex((index) => (index + 1) % count)
    } else if (event.key === 'ArrowUp') {
      event.preventDefault()
      setActiveIndex((index) => (index - 1 + count) % count)
    } else if (event.key === 'Enter') {
      event.preventDefault()
      const target = state.results[Math.min(activeIndex, count - 1)]
      if (target) openResult(target)
    }
  }

  const clearQuery = () => {
    setQuery('')
    setActiveIndex(0)
    inputRef.current?.focus()
  }

  const showResults = canSearch && state.status === 'ready' && state.results.length > 0
  const activeOptionId = showResults ? optionId(activeIndex) : undefined

  let body: ReactNode
  if (!canSearch) {
    body = (
      <div className="pm-search__state">
        <p className="pm-search__stateTitle">{t('search.notConnectedTitle')}</p>
        <p className="pm-search__stateBody">{t('search.notConnectedBody')}</p>
      </div>
    )
  } else if (state.status === 'idle') {
    body = (
      <>
        <div className="pm-search__hint">
          <p className="pm-search__hintTitle">{t('search.hintTitle')}</p>
          <p className="pm-search__hintBody">{t('search.hintBody')}</p>
        </div>
        <div className="pm-search__quick">
          <p className="pm-search__sectionTitle">{t('search.quickTitle')}</p>
          <div className="pm-search__quickGrid">
            {QUICK_LINKS.map((link) => (
              <button
                key={link.path}
                type="button"
                className="pm-search__quickLink"
                onClick={() => {
                  navigate(link.path)
                  onClose()
                }}
              >
                {t(link.labelKey)}
              </button>
            ))}
          </div>
        </div>
      </>
    )
  } else if (state.status === 'loading') {
    body = (
      <p className="pm-search__stateText" role="status">
        {t('search.loading')}
      </p>
    )
  } else if (state.status === 'error') {
    body = (
      <div className="pm-search__state" role="alert">
        <p className="pm-search__stateTitle">{t('search.error', { message: state.error ?? '' })}</p>
        <button
          type="button"
          className="pm-button pm-button--secondary pm-button--sm"
          onClick={() => setRetryNonce((value) => value + 1)}
        >
          {t('common.retry')}
        </button>
      </div>
    )
  } else if (state.results.length === 0) {
    body = (
      <div className="pm-search__state">
        <p className="pm-search__stateTitle">{t('search.noResults', { query: state.query })}</p>
        <p className="pm-search__stateBody">{t('search.noResultsHint')}</p>
      </div>
    )
  } else {
    body = (
      <>
        <div className="pm-search__summary">
          <span>{t('search.resultsCount', { count: state.results.length })}</span>
          {state.truncated ? (
            <span className="pm-search__truncated">
              {t('search.truncated', { count: state.results.length })}
            </span>
          ) : null}
        </div>
        <div
          className="pm-search__results"
          role="listbox"
          aria-label={t('search.resultsLabel')}
          id={listboxId}
        >
          {groups.map((group) => (
            <div
              key={group.category}
              className="pm-search__group"
              role="group"
              aria-label={t(`search.category.${group.category}`)}
            >
              <p className="pm-search__groupLabel" aria-hidden="true">
                {t(`search.category.${group.category}`)}
              </p>
              {group.entries.map(({ item, index }) => (
                <button
                  key={`${item.id}-${index}`}
                  type="button"
                  role="option"
                  id={optionId(index)}
                  aria-selected={index === activeIndex}
                  className="pm-search__option"
                  data-active={index === activeIndex ? 'true' : 'false'}
                  onClick={() => openResult(item)}
                  onMouseMove={() => setActiveIndex(index)}
                >
                  <span className="pm-search__optionTitle">{item.title}</span>
                  {item.subtitle ? (
                    <>
                      {' '}
                      <span className="pm-search__optionSubtitle">{item.subtitle}</span>
                    </>
                  ) : null}
                </button>
              ))}
            </div>
          ))}
        </div>
      </>
    )
  }

  return (
    <div
      className="pm-search-overlay"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose()
      }}
    >
      <div
        className="pm-search"
        role="dialog"
        aria-label={t('search.title')}
        aria-modal="true"
        onKeyDown={handleKeyDown}
      >
        <header className="pm-search__header">
          <h2 className="pm-search__title">{t('search.title')}</h2>
          <button
            type="button"
            className="pm-icon-button"
            aria-label={t('search.close')}
            title={t('search.close')}
            onClick={onClose}
          >
            <X size={16} strokeWidth={1.75} aria-hidden="true" />
          </button>
        </header>

        <div className="pm-search__inputRow">
          <Search size={16} strokeWidth={1.75} aria-hidden="true" />
          <input
            ref={inputRef}
            type="search"
            className="pm-search__input"
            value={query}
            onChange={(event) => {
              setQuery(event.target.value)
              setActiveIndex(0)
            }}
            placeholder={t('search.placeholder')}
            aria-label={t('search.inputLabel')}
            disabled={!canSearch}
            autoComplete="off"
            spellCheck={false}
            aria-controls={showResults ? listboxId : undefined}
            aria-activedescendant={activeOptionId}
          />
          {query ? (
            <button
              type="button"
              className="pm-search__clear"
              aria-label={t('search.clear')}
              title={t('search.clear')}
              onClick={clearQuery}
            >
              <X size={14} strokeWidth={1.75} aria-hidden="true" />
            </button>
          ) : null}
        </div>

        <div className="pm-search__body">{body}</div>

        <footer className="pm-search__footer">
          <p className="pm-search__footerHint">{t('search.footerHint')}</p>
        </footer>
      </div>
    </div>
  )
}
