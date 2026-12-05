import { useMemo } from 'react'
import { useI18n } from '../lib/i18n'
import { profileColor } from '../lib/profileColor'
import type { OpenCardState } from './Card'

export interface SuspendedCard {
  rootId: string
  focusId: string
  depth: number
}

interface Props {
  cards: Record<string, OpenCardState>
  suspended: SuspendedCard[]
  onRestore: (entry: SuspendedCard) => void
  onDismiss: (rootId: string) => void
}

/** 挂起的卡片按层分组，复用卡片侧边 rail 的 L1 / L2 胶囊样式 */
export function SuspendedRail({ cards, suspended, onRestore, onDismiss }: Props) {
  const { t } = useI18n()
  const groups = useMemo(() => {
    const map = new Map<number, Array<{ entry: SuspendedCard; item: OpenCardState; quote: string }>>()
    for (const entry of suspended) {
      const item = cards[entry.focusId] ?? cards[entry.rootId]
      if (!item) continue
      const rows = map.get(entry.depth) ?? []
      rows.unshift({
        entry,
        item,
        quote: item.anchor.quote.replace(/\s+/g, ' ').trim(),
      })
      map.set(entry.depth, rows)
    }
    return [...map.entries()].sort(([a], [b]) => a - b)
  }, [cards, suspended])

  if (groups.length === 0) return null

  return (
    <aside className="card-side suspended-side" aria-label={t('挂起')}>
      {groups.map(([depth, rows]) => (
        <div className="side-group" key={depth}>
          <div className="side-head">
            <span className="side-num">L{depth}</span>
            <span className="side-tag">{t('挂起')}</span>
            <span className="side-count">{rows.length}</span>
          </div>
          <div className="side-rows">
            {rows.map(({ entry, item, quote }) => (
              <div className="suspended-item" key={entry.rootId}>
                <button
                  type="button"
                  className={`side-item${item.streaming ? ' streaming' : ''}`}
                  onClick={() => onRestore(entry)}
                  title={quote}
                  aria-label={quote || t('卡片')}
                >
                  <span
                    className="side-dot"
                    style={{ background: profileColor(item.profileId) }}
                    aria-hidden
                  />
                  <span className="side-quote">{quote || t('卡片')}</span>
                </button>
                <button
                  type="button"
                  className="side-remove"
                  aria-label={t('关闭挂起项')}
                  title={t('关闭挂起项')}
                  onClick={() => onDismiss(entry.rootId)}
                >
                  ×
                </button>
              </div>
            ))}
          </div>
        </div>
      ))}
    </aside>
  )
}
