import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { DeclarativeBlockRenderer } from '@/components/declarative-ui/BlockRenderer'
import {
  applyUiBlockDocuments,
  normalizeUiBlockDocuments,
} from '@/components/declarative-ui/model'
import { pagesPort } from './helpers'
import { pluginActionRun, pluginDetail } from './pluginFixtures'

const allBlocks = [
  { kind: 'heading', level: 2, text: '结果总览' },
  { kind: 'text', text: '纯文本段落', tone: 'muted' },
  { kind: 'markdown', content: '### 摘要\n- **加粗**\n[安全链接](https://example.com)' },
  { kind: 'alert', level: 'warning', title: '注意', message: '空间不足' },
  { kind: 'kv', title: '环境', items: [{ label: '文件数', value: 2 }] },
  { kind: 'stats', items: [{ label: '完成', value: 2, unit: '次', tone: 'success' }] },
  {
    kind: 'table',
    searchable: true,
    columns: [{ key: 'name', label: '文件名', align: 'left' }],
    rows: [{ name: 'demo.mp4' }],
  },
  {
    kind: 'chart',
    chartType: 'bar',
    title: '处理量',
    labels: ['周一'],
    series: [{ name: '成功', values: [2] }],
  },
  {
    kind: 'media-gallery',
    columns: 2,
    items: [{ mediaType: 'image', path: 'D:\\Outputs\\a.png', label: '方案 A' }],
  },
  {
    kind: 'form',
    formId: 'generate_form',
    submitLabel: '开始生成',
    fields: [{ key: 'prompt', label: '提示词', type: 'text', required: true }],
    onSubmit: { kind: 'invoke_action', targetId: 'generate' },
  },
  {
    kind: 'actions',
    items: [
      { label: '重新扫描', action: { kind: 'invoke_action', actionId: 'generate', payload: {} } },
      { label: '打开工作台', action: { kind: 'open_view', viewId: 'studio' } },
    ],
  },
]

describe('声明式 ui.blocks（11 种块与安全边界）', () => {
  it('渲染全部 11 种块，复用宿主语义组件且不执行原始 HTML/危险链接', () => {
    const blocks = [
      ...allBlocks,
      { kind: 'markdown', content: '<img src=x onerror=alert(1)> [危险](javascript:alert(1))' },
    ]
    const { container } = render(
      <DeclarativeBlockRenderer
        blocks={blocks}
        permissions={['actions']}
        actionIds={['load', 'generate']}
        enabledViewIds={['studio']}
      />,
    )

    expect(container.querySelectorAll('[data-ui-block]')).toHaveLength(12)
    expect(screen.getByRole('heading', { name: '结果总览' })).toBeInTheDocument()
    expect(screen.getByRole('link', { name: '安全链接' })).toHaveAttribute('href', 'https://example.com')
    expect(screen.queryByRole('link', { name: '危险' })).toBeNull()
    expect(container.querySelector('img[src="x"]')).toBeNull()
    expect(screen.getByRole('table')).toHaveTextContent('demo.mp4')
    expect(screen.getByRole('img', { name: /处理量/ })).toBeInTheDocument()
    expect(screen.getByText('媒体预览尚未接入')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '开始生成' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '打开工作台' })).toBeInTheDocument()
  })

  it('非法块按原位置变成有界安全占位，不影响 good / bad / good 的其余块', () => {
    const documents = normalizeUiBlockDocuments([
      {
        type: 'ui.blocks',
        sectionId: 'main',
        mode: 'replace',
        blocks: [
          { kind: 'text', text: '前' },
          { kind: 'heading', level: 9, text: '不应显示', unexpected: '<script>alert(1)</script>' },
          { kind: 'text', text: '后' },
        ],
      },
    ])
    expect(documents[0].blocks).toHaveLength(3)
    expect(documents[0].blocks[1]).toMatchObject({ invalid: true, position: 1 })
    expect(JSON.stringify(documents)).not.toContain('不应显示')
    expect(JSON.stringify(documents)).not.toContain('<script>')

    render(<DeclarativeBlockRenderer documents={documents} />)
    expect(screen.getByText('前')).toBeInTheDocument()
    expect(screen.getByText('后')).toBeInTheDocument()
    expect(screen.getByText(/第 2 个块未通过校验/)).toBeInTheDocument()
    expect(screen.queryByText('不应显示')).toBeNull()
  })

  it('识别 449a55a 的后端占位且不回显被拒绝载荷', () => {
    render(
      <DeclarativeBlockRenderer
        blocks={[
          { kind: 'text', text: '有效内容' },
          { kind: 'form', invalid: true, code: 'ForbiddenAction', detail: 'blocks[1] forbidden' },
        ]}
      />,
    )
    expect(screen.getByText('有效内容')).toBeInTheDocument()
    expect(screen.getByText(/第 2 个块未通过校验/)).toHaveTextContent('ForbiddenAction')
  })

  it('replace / append 按 sectionId 局部回写并限制单视图 100 块', () => {
    const initial = normalizeUiBlockDocuments([
      { sectionId: 'controls', mode: 'replace', blocks: [{ kind: 'text', text: '保留表单' }] },
      { sectionId: 'results', mode: 'replace', blocks: [{ kind: 'text', text: '旧结果' }] },
    ])
    const next = applyUiBlockDocuments(
      initial,
      normalizeUiBlockDocuments([
        { sectionId: 'results', mode: 'replace', blocks: [{ kind: 'text', text: '新结果' }] },
        { sectionId: 'controls', mode: 'append', blocks: [{ kind: 'text', text: '追加控件' }] },
      ]),
    )
    expect(next.find((doc) => doc.sectionId === 'controls')?.blocks).toHaveLength(2)
    expect(next.find((doc) => doc.sectionId === 'results')?.blocks[0]).toMatchObject({ text: '新结果' })

    const oversized = Array.from({ length: 101 }, (_, index) => ({ kind: 'text', text: `行 ${index}` }))
    const normalized = normalizeUiBlockDocuments([{ sectionId: 'main', mode: 'replace', blocks: oversized }])
    expect(normalized[0].blocks).toHaveLength(100)
  })

  it('表单校验后通过真实插件动作 IPC 提交，按协议传 formId/values/targetRegistrationId', async () => {
    const finalRun = pluginActionRun({ actionId: 'generate' })
    const port = pagesPort()
    Object.assign(port, {
      startPluginAction: vi.fn().mockResolvedValue(finalRun),
      listPluginActionRuns: vi.fn().mockResolvedValue([finalRun]),
    })
    const detail = pluginDetail()
    render(
      <DeclarativeBlockRenderer
        blocks={[allBlocks[9]]}
        port={port}
        detail={detail}
        slot="detailTab:generate"
        targetRegistrationId="target-registration"
      />,
    )
    const submit = screen.getByRole('button', { name: '开始生成' })
    expect(submit).toBeDisabled()
    fireEvent.change(screen.getByLabelText(/提示词/), { target: { value: '一座灯塔' } })
    expect(submit).toBeEnabled()
    fireEvent.click(submit)
    await waitFor(() =>
      expect(port.startPluginAction).toHaveBeenCalledWith({
        registrationId: detail.registrationId,
        actionId: 'generate',
        slot: 'detailTab:generate',
        payload: { formId: 'generate_form', values: { prompt: '一座灯塔' } },
        targetRegistrationId: 'target-registration',
      }),
    )
  })

  it('未授权或跨插件动作禁用并说明；open_view 仅允许自身已启用视图', () => {
    render(
      <DeclarativeBlockRenderer
        blocks={allBlocks.slice(10)}
        permissions={[]}
        actionIds={['generate']}
        enabledViewIds={['other']}
      />,
    )
    expect(screen.getByRole('button', { name: '重新扫描' })).toBeDisabled()
    expect(screen.getByRole('button', { name: '打开工作台' })).toBeDisabled()
    expect(screen.getAllByText(/未授予 actions 权限|不属于当前插件的已启用视图/).length).toBeGreaterThan(0)
  })

  it('表格支持纯文本筛选和排序，双主题仅通过 data-tone/语义令牌表达', () => {
    const { container, rerender } = render(
      <div data-theme="notion-linear">
        <DeclarativeBlockRenderer blocks={[allBlocks[6]]} />
      </div>,
    )
    fireEvent.change(screen.getByRole('searchbox', { name: '筛选表格' }), { target: { value: '不存在' } })
    expect(screen.queryByText('demo.mp4')).toBeNull()
    fireEvent.change(screen.getByRole('searchbox', { name: '筛选表格' }), { target: { value: 'demo' } })
    fireEvent.click(screen.getByRole('button', { name: /文件名/ }))
    expect(screen.getByText('demo.mp4')).toBeInTheDocument()
    rerender(
      <div data-theme="cyberpunk-2077">
        <DeclarativeBlockRenderer blocks={[allBlocks[6]]} />
      </div>,
    )
    expect(container.querySelector('[data-ui-block="table"]')).toBeInTheDocument()
  })
})

describe('media-gallery 经 resolvePluginMedia 解析真实媒体（doc/03 §28.4）', () => {
  const imageBlock = allBlocks[8]
  const videoBlock = {
    kind: 'media-gallery',
    columns: 2,
    items: [{ mediaType: 'video', path: 'D:\\Outputs\\b.mp4', label: '回放' }],
  }

  it('解析成功时以 pm-media URL 渲染 img/video，并携带真实 registrationId 与路径', async () => {
    const port = pagesPort()
    port.resolvePluginMedia = vi.fn().mockImplementation((_registrationId: string, localPath: string) =>
      Promise.resolve({
        url: `http://pm-media.localhost/token/${encodeURIComponent(localPath)}`,
        mimeType: localPath.endsWith('.mp4') ? 'video/mp4' : 'image/png',
        sizeBytes: 2048,
      }),
    )
    const detail = pluginDetail({ permissions: ['media.read'] })
    const { container } = render(
      <DeclarativeBlockRenderer blocks={[imageBlock, videoBlock]} port={port} detail={detail} />,
    )
    await waitFor(() => expect(container.querySelector('img')).toHaveAttribute(
      'src',
      'http://pm-media.localhost/token/D%3A%5COutputs%5Ca.png',
    ))
    await waitFor(() => expect(container.querySelector('video')).toHaveAttribute(
      'src',
      'http://pm-media.localhost/token/D%3A%5COutputs%5Cb.mp4',
    ))
    expect(port.resolvePluginMedia).toHaveBeenCalledWith(detail.registrationId, 'D:\\Outputs\\a.png')
    expect(port.resolvePluginMedia).toHaveBeenCalledWith(detail.registrationId, 'D:\\Outputs\\b.mp4')
    expect(container.querySelector('.pm-declarative__mediaPlaceholder')).toBeNull()
  })

  it('解析失败时保持占位并原样展示后端错误原因，不伪造成功', async () => {
    const port = pagesPort()
    port.resolvePluginMedia = vi.fn().mockRejectedValue(
      new Error('媒体读取被拒绝（forbidden）：路径越界，不在 allowedMediaRoots 内'),
    )
    const detail = pluginDetail({ permissions: ['media.read'] })
    const { container } = render(
      <DeclarativeBlockRenderer blocks={[imageBlock]} port={port} detail={detail} />,
    )
    await waitFor(() => expect(port.resolvePluginMedia).toHaveBeenCalled())
    const placeholder = container.querySelector('.pm-declarative__mediaPlaceholder') as HTMLElement
    expect(placeholder).not.toBeNull()
    expect(placeholder.textContent).toContain('媒体读取失败')
    expect(placeholder.textContent).toContain('forbidden')
    expect(placeholder.textContent).toContain('路径越界')
    expect(container.querySelector('img')).toBeNull()
  })

  it('未授 media.read 时阻止解析请求并显示权限占位', async () => {
    const port = pagesPort()
    port.resolvePluginMedia = vi.fn()
    const detail = pluginDetail({ permissions: ['actions'] })
    const { container } = render(
      <DeclarativeBlockRenderer blocks={[imageBlock]} port={port} detail={detail} />,
    )
    await waitFor(() => expect(
      container.querySelector('.pm-declarative__mediaPlaceholder')?.textContent,
    ).toContain('未授予 media.read 权限'))
    expect(port.resolvePluginMedia).not.toHaveBeenCalled()
  })

  it('端口缺少受控命令时诚实空态：媒体预览尚未接入', async () => {
    const port = pagesPort()
    const detail = pluginDetail({ permissions: ['media.read'] })
    const { container } = render(
      <DeclarativeBlockRenderer blocks={[imageBlock]} port={port} detail={detail} />,
    )
    await waitFor(() => expect(
      container.querySelector('.pm-declarative__mediaPlaceholder')?.textContent,
    ).toContain('媒体预览尚未接入'))
  })
})
