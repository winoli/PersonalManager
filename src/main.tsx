import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'

import { App } from './App'
import './styles/tokens.css'
import './styles/notion-linear.css'
import './styles/cyberpunk-2077.css'
import './styles/shell.css'
import './components/LogViewer.css'

// 桌面外壳阶段尚未注入 Tauri 适配器（由 src/api/client.ts 后续接线）：
// 未接入时界面展示明确的空态，不伪造业务数据。
const container = document.getElementById('root')
if (container) {
  createRoot(container).render(
    <StrictMode>
      <App port={null} />
    </StrictMode>,
  )
}
