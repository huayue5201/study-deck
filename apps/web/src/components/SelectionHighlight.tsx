import { useEffect, useRef, useState } from 'react'

type Rect = { left: number; top: number; width: number; height: number }

function isEditable(node: Node): boolean {
  const element = node.nodeType === Node.ELEMENT_NODE ? (node as Element) : node.parentElement
  return Boolean(element?.closest('input, textarea, [contenteditable="true"]'))
}

/**
 * WebKit 在非 normal 行高下会把换行行的选区高亮画到上一行；
 * 关掉原生选区背景，用 getClientRects 的结果自己画。
 */
export function SelectionHighlight() {
  const [rects, setRects] = useState<Rect[]>([])
  const frame = useRef(0)

  useEffect(() => {
    const update = () => {
      frame.current = 0
      const selection = window.getSelection()
      if (!selection || selection.isCollapsed || selection.rangeCount === 0) {
        setRects((previous) => (previous.length ? [] : previous))
        return
      }
      const range = selection.getRangeAt(0)
      if (isEditable(range.commonAncestorContainer)) {
        setRects((previous) => (previous.length ? [] : previous))
        return
      }
      const next: Rect[] = []
      for (const rect of range.getClientRects()) {
        if (rect.width < 1 || rect.height < 5) continue
        next.push({
          left: rect.left,
          top: rect.top,
          width: rect.width,
          height: rect.height,
        })
      }
      setRects(next)
    }

    const schedule = () => {
      if (!frame.current) frame.current = requestAnimationFrame(update)
    }

    document.addEventListener('selectionchange', schedule)
    window.addEventListener('scroll', schedule, true)
    window.addEventListener('resize', schedule)
    update()

    return () => {
      document.removeEventListener('selectionchange', schedule)
      window.removeEventListener('scroll', schedule, true)
      window.removeEventListener('resize', schedule)
      if (frame.current) cancelAnimationFrame(frame.current)
    }
  }, [])

  if (!rects.length) return null

  return (
    <div className="selection-veil" aria-hidden="true">
      {rects.map((rect, index) => (
        <span key={index} style={rect} />
      ))}
    </div>
  )
}
