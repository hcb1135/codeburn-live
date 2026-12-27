import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'

import './widget/widget.css'
import { WidgetApp } from './widget/WidgetApp'

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <WidgetApp />
  </StrictMode>,
)
