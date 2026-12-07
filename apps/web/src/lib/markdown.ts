import DOMPurify from 'dompurify'
import hljs from 'highlight.js/lib/common'
import { marked } from 'marked'
import { openExternal } from './api'

marked.setOptions({ gfm: true, breaks: true })

const COPY_ICON =
  '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>'

function escapeHtml(value: string): string {
  return value
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;')
}

function isEnglish(): boolean {
  return (
    typeof document !== 'undefined' &&
    document.documentElement.lang.toLowerCase().startsWith('en')
  )
}

function copyLabel(state: 'idle' | 'copied' | 'error'): string {
  const en = isEnglish()
  if (state === 'copied') return en ? 'Copied' : '已复制'
  if (state === 'error') return en ? 'Failed' : '失败'
  return en ? 'Copy' : '复制'
}

function highlightCode(text: string, language: string): string {
  if (!language || language === 'text' || !hljs.getLanguage(language)) {
    return escapeHtml(text)
  }
  try {
    return hljs.highlight(text, { language, ignoreIllegals: true }).value
  } catch {
    return escapeHtml(text)
  }
}

const renderer = new marked.Renderer()
renderer.code = ({ text, lang }) => {
  const language = (lang || '').match(/^[A-Za-z0-9_+#.-]*/)?.[0] ?? ''
  const label = language || 'text'
  const codeClass = language ? ` class="hljs language-${escapeHtml(language)}"` : ' class="hljs"'
  return `<div class="code-block"><div class="code-head"><span class="code-lang">${escapeHtml(
    label,
  )}</span><button type="button" class="code-copy" data-state="idle" aria-label="${escapeHtml(
    copyLabel('idle'),
  )}" title="${escapeHtml(copyLabel('idle'))}">${COPY_ICON}<span class="code-copy-label">${escapeHtml(
    copyLabel('idle'),
  )}</span></button></div><pre><code${codeClass}>${highlightCode(
    text,
    language,
  )}</code></pre></div>`
}
// WebKit 会把 <br> 后文本的选区高亮画到上一行；用零高块级行断开代替
renderer.br = () => '<span class="md-break"></span>'
marked.use({ renderer })

async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text)
      return true
    }
  } catch {
    // 回落到 execCommand
  }
  const area = document.createElement('textarea')
  area.value = text
  area.setAttribute('readonly', '')
  area.style.position = 'fixed'
  area.style.left = '-9999px'
  area.style.top = '0'
  document.body.appendChild(area)
  area.select()
  try {
    return document.execCommand('copy')
  } catch {
    return false
  } finally {
    area.remove()
  }
}

let codeCopyInstalled = false
function installCodeCopy() {
  if (codeCopyInstalled || typeof document === 'undefined') return
  codeCopyInstalled = true
  document.addEventListener('click', (event) => {
    const target = event.target
    if (!(target instanceof Element)) return
    const button = target.closest<HTMLButtonElement>('button.code-copy')
    if (!button) return
    const code = button.closest('.code-block')?.querySelector('pre code')
    if (!code) return
    const label = button.querySelector<HTMLElement>('.code-copy-label')
    void copyText(code.textContent ?? '').then((ok) => {
      const state = ok ? 'copied' : 'error'
      button.dataset.state = state
      if (label) label.textContent = copyLabel(state)
      button.title = copyLabel(state)
      window.setTimeout(() => {
        button.dataset.state = 'idle'
        if (label) label.textContent = copyLabel('idle')
        button.title = copyLabel('idle')
      }, 1600)
    })
  })
}

installCodeCopy()

let externalLinksInstalled = false
function installExternalLinks() {
  if (externalLinksInstalled || typeof document === 'undefined') return
  externalLinksInstalled = true
  document.addEventListener('click', (event) => {
    if (event.defaultPrevented) return
    const target = event.target
    if (!(target instanceof Element)) return
    const anchor = target.closest<HTMLAnchorElement>('a[href]')
    if (!anchor) return

    let url: URL
    try {
      url = new URL(anchor.getAttribute('href') ?? '', window.location.href)
    } catch {
      return
    }
    if (url.origin === window.location.origin) return
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return

    event.preventDefault()
    void openExternal(url.href).catch(() => {
      window.open(url.href, '_blank', 'noopener,noreferrer')
    })
  })
}

installExternalLinks()

export function renderMarkdown(text: string): string {
  const html = marked.parse(text, { async: false }) as string
  return DOMPurify.sanitize(html, { ADD_ATTR: ['data-state'] })
}


/** 去掉 markdown 记号，压成一行纯文本（列表/摘要用） */
export function stripMarkdown(text: string): string {
  return text
    .replace(/[#>*`_\-]/g, '')
    .replace(/\s+/g, ' ')
    .trim()
}
