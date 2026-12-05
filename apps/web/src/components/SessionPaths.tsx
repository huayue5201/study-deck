import { useEffect, useRef, useState } from 'react'
import { useI18n } from '../lib/i18n'
import type { AuthorizedPath } from '../lib/types'

function LockIcon() {
  return (
    <svg width="10" height="10" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4" aria-hidden>
      <rect x="3.5" y="7" width="9" height="6.5" rx="1.4" />
      <path d="M5.5 7V5.2a2.5 2.5 0 0 1 5 0V7" />
    </svg>
  )
}

function PathIcon({ dir }: { dir: boolean }) {
  return (
    <svg className="session-path-icon" width="11" height="11" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.35" strokeLinejoin="round" aria-hidden>
      {dir ? (
        <path d="M2 4h3.2l1.3 1.4H14v7.1H2z" />
      ) : (
        <>
          <path d="M4 1.8h4.8L12 5v9.2H4z" />
          <path d="M8.8 1.8V5H12" />
        </>
      )}
    </svg>
  )
}

function parts(path: string) {
  const segments = path.split('/').filter(Boolean)
  const name = segments.pop() ?? path
  return { name, parent: segments.slice(-2).join('/') }
}

function PathChip({ item, onRemove }: { item: AuthorizedPath; onRemove: (path: string) => void }) {
  const { t } = useI18n()
  const { name, parent } = parts(item.path)

  return (
    <span className="session-path" title={item.path}>
      <PathIcon dir={item.kind === 'dir'} />
      <span className="session-path-name">
        {name}
        {item.kind === 'dir' ? '/' : ''}
      </span>
      {parent && <span className="session-path-parent">{parent}</span>}
      <button
        type="button"
        className="session-path-remove"
        aria-label={t('移除访问权限')}
        onClick={() => onRemove(item.path)}
      >
        ×
      </button>
    </span>
  )
}

export function SessionPaths({
  paths,
  onRemove,
}: {
  paths: AuthorizedPath[]
  onRemove: (path: string) => void
}) {
  const { t } = useI18n()
  const [moreOpen, setMoreOpen] = useState(false)
  const moreRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (paths.length <= 2) setMoreOpen(false)
  }, [paths.length])

  useEffect(() => {
    if (!moreOpen) return
    const closeOnPointer = (event: PointerEvent) => {
      if (!moreRef.current?.contains(event.target as Node)) setMoreOpen(false)
    }
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setMoreOpen(false)
    }
    document.addEventListener('pointerdown', closeOnPointer, true)
    window.addEventListener('keydown', closeOnEscape)
    return () => {
      document.removeEventListener('pointerdown', closeOnPointer, true)
      window.removeEventListener('keydown', closeOnEscape)
    }
  }, [moreOpen])

  if (!paths.length) return null

  const shown = paths.slice(0, 2)
  const rest = paths.slice(2)

  return (
    <div className="session-paths">
      <span className="session-paths-label">
        <LockIcon />
        {t('可读')}
      </span>
      <div className="session-path-list">
        {shown.map((item) => (
          <PathChip key={`${item.kind}:${item.path}`} item={item} onRemove={onRemove} />
        ))}
        {rest.length > 0 && (
          <div className="session-path-more" ref={moreRef}>
            <button
              type="button"
              className="session-path-more-button"
              aria-expanded={moreOpen}
              aria-haspopup="dialog"
              onClick={() => setMoreOpen((open) => !open)}
            >
              +{rest.length}
            </button>
            {moreOpen && (
              <div className="session-path-pop" role="dialog" aria-label={t('可读位置')}>
                <div className="session-path-pop-head">{t('可读位置')}</div>
                {paths.map((item) => (
                  <div className="session-path-pop-item" key={`${item.kind}:${item.path}`}>
                    <PathIcon dir={item.kind === 'dir'} />
                    <span className="session-path-pop-name" title={item.path}>
                      {item.path}
                      {item.kind === 'dir' ? '/' : ''}
                    </span>
                    <button
                      type="button"
                      className="session-path-remove"
                      aria-label={t('移除访问权限')}
                      onClick={() => onRemove(item.path)}
                    >
                      ×
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  )
}
