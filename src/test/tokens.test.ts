import { existsSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'

import { describe, expect, it } from 'vitest'

// 直接读取源文件：Vitest 默认不处理 CSS，`?raw` 导入会得到空字符串；
// 也不要用相对 import.meta.url 的 new URL，Vite 会把它重写成开发服务器地址。
function readStyle(name: string): string {
  return readFileSync(resolve(process.cwd(), 'src/styles', name), 'utf8')
}

const cyberpunkCss = readStyle('cyberpunk-2077.css')
const notionCss = readStyle('notion-linear.css')
const tokensCss = readStyle('tokens.css')

// ---------------------------------------------------------------------------
// CSS 解析小工具（只服务于令牌测试，不进入生产代码）
// ---------------------------------------------------------------------------

function extractBlock(css: string, selector: string): string {
  const start = css.indexOf(selector)
  if (start < 0) throw new Error(`未找到选择器 ${selector}`)
  const open = css.indexOf('{', start)
  let depth = 0
  for (let i = open; i < css.length; i += 1) {
    if (css[i] === '{') depth += 1
    else if (css[i] === '}') {
      depth -= 1
      if (depth === 0) return css.slice(open + 1, i)
    }
  }
  throw new Error(`选择器 ${selector} 的块未闭合`)
}

function parseVars(block: string): Record<string, string> {
  const vars: Record<string, string> = {}
  const withoutComments = block.replace(/\/\*[\s\S]*?\*\//g, '')
  const re = /(--[a-z0-9-]+)\s*:\s*([^;]+);/gi
  let match: RegExpExecArray | null
  while ((match = re.exec(withoutComments)) !== null) {
    vars[match[1]] = match[2].trim()
  }
  return vars
}

function resolveVar(vars: Record<string, string>, name: string, depth = 0): string {
  if (depth > 8) throw new Error(`变量循环引用 ${name}`)
  const raw = vars[name]
  if (raw === undefined) throw new Error(`缺少变量 ${name}`)
  const ref = /^var\((--[a-z0-9-]+)\)$/i.exec(raw)
  if (ref) return resolveVar(vars, ref[1], depth + 1)
  return raw
}

type RGB = [number, number, number]

function parseColor(value: string): { rgb: RGB; alpha: number } {
  const hex = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(value.trim())
  if (hex) {
    let h = hex[1]
    if (h.length === 3) h = h.split('').map((c) => c + c).join('')
    return {
      rgb: [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16)],
      alpha: 1,
    }
  }
  const rgba = /^rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*(?:,\s*([\d.]+)\s*)?\)$/i.exec(value.trim())
  if (rgba) {
    return {
      rgb: [Number(rgba[1]), Number(rgba[2]), Number(rgba[3])],
      alpha: rgba[4] === undefined ? 1 : Number(rgba[4]),
    }
  }
  throw new Error(`无法解析颜色 ${value}`)
}

function blend(fg: RGB, bg: RGB, alpha: number): RGB {
  return fg.map((channel, index) => Math.round(channel * alpha + bg[index] * (1 - alpha))) as RGB
}

function luminance(rgb: RGB): number {
  const [r, g, b] = rgb.map((channel) => {
    const c = channel / 255
    return c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4)
  })
  return 0.2126 * r + 0.7152 * g + 0.0722 * b
}

function contrast(a: RGB, b: RGB): number {
  const la = luminance(a)
  const lb = luminance(b)
  return (Math.max(la, lb) + 0.05) / (Math.min(la, lb) + 0.05)
}

function color(vars: Record<string, string>, name: string): RGB {
  return parseColor(resolveVar(vars, name)).rgb
}

/** 将可能带透明度的语义色合成到给定不透明背景上。 */
function over(vars: Record<string, string>, name: string, backdrop: string): RGB {
  const fg = parseColor(resolveVar(vars, name))
  const bg = parseColor(resolveVar(vars, backdrop)).rgb
  return blend(fg.rgb, bg, fg.alpha)
}

// ---------------------------------------------------------------------------
// 期望令牌清单（doc/04 §9.2–§9.5、§10.2–§10.5、§12）
// ---------------------------------------------------------------------------

const REQUIRED_THEME_VARS = [
  '--font-log-size',
  '--font-log-line',
  '--bg-canvas',
  '--bg-sidebar',
  '--bg-surface',
  '--bg-surface-hover',
  '--bg-elevated',
  '--bg-input',
  '--bg-log',
  '--border-subtle',
  '--border-default',
  '--border-strong',
  '--border-control',
  '--text-primary',
  '--text-secondary',
  '--text-muted',
  '--text-disabled',
  '--accent-primary',
  '--accent-hover',
  '--accent-pressed',
  '--accent-foreground',
  '--accent-soft',
  '--selection',
  '--status-running',
  '--status-ready',
  '--status-success',
  '--status-waiting',
  '--status-warning',
  '--status-attention',
  '--status-stopping',
  '--status-error',
  '--status-unavailable',
  '--status-idle',
  '--status-info',
  '--log-stdout',
  '--log-stderr',
  '--log-timestamp',
  '--log-protocol',
  '--log-warning',
  '--log-row-hover',
  '--log-row-current',
  '--log-search-hit',
  '--shadow-popover',
  '--shadow-dialog',
  '--shadow-button-secondary',
] as const

const STATUS_STATES = [
  'running',
  'ready',
  'success',
  'waiting',
  'warning',
  'attention',
  'stopping',
  'error',
  'unavailable',
  'idle',
  'info',
] as const

const logTokens = ['--log-stdout', '--log-stderr', '--log-timestamp', '--log-protocol', '--log-warning'] as const

const themes = [
  {
    name: 'Cyberpunk 2077',
    css: cyberpunkCss,
    selector: ':root[data-theme="cyberpunk-2077"]',
    logSize: '14px',
    logLine: '22px',
    accent: '#fcee0a',
    accentFg: '#090a10',
    baselineBackground: '--bg-surface',
  },
  {
    name: 'Notion / Linear',
    css: notionCss,
    selector: ':root[data-theme="notion-linear"]',
    logSize: '13px',
    logLine: '20px',
    accent: '#5965c7',
    accentFg: '#ffffff',
    baselineBackground: '--bg-surface',
  },
] as const

describe('共享令牌 tokens.css（doc/04 §8、§12）', () => {
  const root = parseVars(extractBlock(tokensCss, ':root {'))

  it('定义固定字阶、间距、尺寸、圆角、图标与动效', () => {
    expect(root).toMatchObject({
      '--font-body-size': '14px',
      '--font-body-line': '21px',
      '--font-compact-size': '13px',
      '--font-compact-line': '20px',
      '--font-control-size': '13px',
      '--font-control-line': '20px',
      '--font-caption-size': '12px',
      '--font-caption-line': '18px',
      '--font-badge-size': '12px',
      '--font-badge-line': '16px',
      '--font-section-size': '16px',
      '--font-section-line': '24px',
      '--font-page-title-size': '20px',
      '--font-page-title-line': '28px',
      '--font-metric-size': '28px',
      '--font-metric-line': '34px',
      '--space-1': '4px',
      '--space-2': '8px',
      '--space-3': '12px',
      '--space-4': '16px',
      '--space-6': '24px',
      '--space-8': '32px',
      '--control-sm': '32px',
      '--control-md': '34px',
      '--row-sm': '34px',
      '--row-md': '40px',
      '--sidebar-width': '240px',
      '--sidebar-collapsed-width': '64px',
      '--sidebar-item-height': '32px',
      '--toolbar-height': '48px',
      '--radius-sm': '4px',
      '--radius-md': '6px',
      '--radius-lg': '8px',
      '--icon-status': '14px',
      '--icon-control': '16px',
      '--icon-nav': '18px',
      '--icon-stroke': '1.75px',
      '--icon-gap': '6px',
      '--motion-fast': '120ms',
      '--motion-normal': '180ms',
    })
    expect(root['--font-mono'].startsWith('"Sarasa Mono SC"')).toBe(true)
    expect(root['--font-ui'].startsWith('"Segoe UI Variable Text"')).toBe(true)
  })

  it('密度只驱动行高：comfortable → --row-md，compact → --row-sm', () => {
    const comfortable = parseVars(extractBlock(tokensCss, ':root[data-density="comfortable"]'))
    const compact = parseVars(extractBlock(tokensCss, ':root[data-density="compact"]'))
    expect(comfortable['--row-height']).toBe('var(--row-md)')
    expect(compact['--row-height']).toBe('var(--row-sm)')
  })

  it('支持减少动态效果与 Windows 高对比度退化', () => {
    expect(tokensCss).toContain('@media (prefers-reduced-motion: reduce)')
    expect(tokensCss).toContain('@media (forced-colors: active)')
    expect(tokensCss).toContain('CanvasText')
  })

  it('禁止使用已废弃的 --log-bg 令牌', () => {
    expect(tokensCss).not.toMatch(/--log-bg\s*:/)
    expect(cyberpunkCss).not.toMatch(/--log-bg\s*:/)
    expect(notionCss).not.toMatch(/--log-bg\s*:/)
  })
})

describe('本地打包字体 Sarasa Mono SC（doc/04 §8.1）', () => {
  it('@font-face 只引用包内 woff2 相对路径，font-display: swap，无远程字体源', () => {
    const face = extractBlock(tokensCss, '@font-face')
    expect(face).toMatch(/font-family:\s*"Sarasa Mono SC"/)
    expect(face).toMatch(/font-style:\s*normal/)
    expect(face).toMatch(/font-weight:\s*400/)
    expect(face).toMatch(/font-display:\s*swap/)
    expect(face).toMatch(/src:\s*url\("\.\.\/assets\/fonts\/SarasaMonoSC-Regular\.woff2"\)\s*format\("woff2"\)/)

    for (const css of [tokensCss, cyberpunkCss, notionCss]) {
      expect(css).not.toMatch(/https?:\/\//i)
      expect(css).not.toMatch(/@import\s+url/i)
    }
  })

  it('字体二进制存在于 src/assets/fonts 且为合法 WOFF2', () => {
    const fontPath = resolve(process.cwd(), 'src/assets/fonts/SarasaMonoSC-Regular.woff2')
    expect(existsSync(fontPath)).toBe(true)
    const buffer = readFileSync(fontPath)
    expect(buffer.subarray(0, 4).toString('ascii')).toBe('wOF2')
    expect(buffer.length).toBeGreaterThan(1_000_000)
  })
})

describe.each(themes)('$name 主题令牌（doc/04 §9/§10）', (theme) => {
  const vars = parseVars(extractBlock(theme.css, theme.selector))

  it('完整赋值必需语义令牌与全部状态三件套', () => {
    for (const name of REQUIRED_THEME_VARS) {
      expect(vars[name], `${theme.name} 缺少 ${name}`).toBeTruthy()
    }
    for (const state of STATUS_STATES) {
      for (const suffix of ['', '-text', '-soft'] as const) {
        expect(vars[`--status-${state}${suffix}`], `${theme.name} 缺少 --status-${state}${suffix}`).toBeTruthy()
      }
    }
    for (const token of logTokens) expect(vars[token]).toBeTruthy()
  })

  it('日志字阶与主交互色符合规范', () => {
    expect(vars['--font-log-size']).toBe(theme.logSize)
    expect(vars['--font-log-line']).toBe(theme.logLine)
    expect(vars['--accent-primary'].toLowerCase()).toBe(theme.accent)
    expect(vars['--accent-foreground'].toLowerCase()).toBe(theme.accentFg)
  })

  it('attention / idle 分别是 warning / unavailable 的别名', () => {
    expect(vars['--status-attention']).toBe('var(--status-warning)')
    expect(vars['--status-attention-text']).toBe('var(--status-warning-text)')
    expect(vars['--status-attention-soft']).toBe('var(--status-warning-soft)')
    expect(vars['--status-idle']).toBe('var(--status-unavailable)')
    expect(vars['--status-idle-text']).toBe('var(--status-unavailable-text)')
    expect(vars['--status-idle-soft']).toBe('var(--status-unavailable-soft)')
  })

  it('正文、辅助与弱化文本对画布/表面/侧栏达到 WCAG AA 4.5:1', () => {
    for (const text of ['--text-primary', '--text-secondary', '--text-muted']) {
      for (const surface of ['--bg-canvas', '--bg-sidebar', '--bg-surface', '--bg-elevated']) {
        const ratio = contrast(color(vars, text), color(vars, surface))
        expect(ratio, `${text} on ${surface} = ${ratio.toFixed(2)}`).toBeGreaterThanOrEqual(4.5)
      }
    }
  })

  it('主按钮文字在三态下达到 4.5:1，控件边界达到 3:1', () => {
    for (const accent of ['--accent-primary', '--accent-hover', '--accent-pressed']) {
      expect(contrast(color(vars, '--accent-foreground'), color(vars, accent))).toBeGreaterThanOrEqual(4.5)
    }
    for (const surface of ['--bg-canvas', '--bg-surface', '--bg-surface-hover', '--bg-input']) {
      const ratio = contrast(color(vars, '--border-control'), color(vars, surface))
      expect(ratio, `border-control on ${surface} = ${ratio.toFixed(2)}`).toBeGreaterThanOrEqual(3)
    }
  })

  it('状态正文色对其浅底达到 4.5:1', () => {
    for (const state of STATUS_STATES) {
      const fg = color(vars, `--status-${state}-text`)
      const bg = over(vars, `--status-${state}-soft`, '--bg-surface')
      const ratio = contrast(fg, bg)
      expect(ratio, `--status-${state}-text on soft (bg-surface) = ${ratio.toFixed(2)}`).toBeGreaterThanOrEqual(4.5)
    }
  })

  it('日志语义色对 --bg-log 达到 4.5:1，高亮文字保持 --log-stdout', () => {
    for (const token of logTokens) {
      const ratio = contrast(color(vars, token), color(vars, '--bg-log'))
      expect(ratio, `${token} on --bg-log = ${ratio.toFixed(2)}`).toBeGreaterThanOrEqual(4.5)
    }
    const hit = over(vars, '--log-search-hit', '--bg-log')
    expect(contrast(color(vars, '--log-stdout'), hit)).toBeGreaterThanOrEqual(4.5)
    const current = over(vars, '--log-row-current', '--bg-log')
    expect(contrast(color(vars, '--log-stdout'), current)).toBeGreaterThanOrEqual(4.5)
  })

  it('主题文件只声明令牌与变量，不出现组件选择器或外部资源', () => {
    expect(theme.css).not.toMatch(/@import/i)
    expect(theme.css).not.toMatch(/https?:\/\//i)
    expect(theme.css).not.toMatch(/!(important)/i)
  })
})

describe('主题选择器与根属性约定', () => {
  it('两套主题分别挂载在 :root[data-theme] 基线选择器上', () => {
    expect(cyberpunkCss).toContain(':root[data-theme="cyberpunk-2077"]')
    expect(notionCss).toContain(':root[data-theme="notion-linear"]')
    expect(cyberpunkCss).not.toMatch(/:root\[data-theme="notion-linear"\]/)
    expect(notionCss).not.toMatch(/:root\[data-theme="cyberpunk-2077"\]/)
  })
})
