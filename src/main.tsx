import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'

import { createPagesClientPort } from './components/pages/clientPort'
import { subscribeNavigateEvents } from './components/shell/navigationEvents'
import { createShellPort } from './api/shellPort'
import { App } from './App'
import './styles/tokens.css'
import './styles/notion-linear.css'
import './styles/cyberpunk-2077.css'
import './styles/shell.css'
import './styles/pages.css'
import './components/LogViewer.css'

// 真实 Tauri 适配器在模块加载时创建一次并保持稳定引用，
// 避免每次渲染重新订阅失效事件或重新读取外观。
const port = createShellPort()
const pagesPort = createPagesClientPort()

const container = document.getElementById('root')
if (container) {
  createRoot(container).render(
    <StrictMode>
      <App
        port={port}
        pagesPort={pagesPort}
        navigateEvents={subscribeNavigateEvents}
      />
    </StrictMode>,
  )
}
