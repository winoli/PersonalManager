import '@testing-library/jest-dom/vitest'
import { cleanup } from '@testing-library/react'
import { afterEach, vi } from 'vitest'

import { clearThemeFromRoot } from '@/components/shell/theme'

afterEach(() => {
  cleanup()
  clearThemeFromRoot()
  window.history.replaceState(null, '', '/')
  window.localStorage?.clear()
  window.sessionStorage?.clear()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})
