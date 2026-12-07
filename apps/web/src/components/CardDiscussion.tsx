import type { Ref } from 'react'
import type { CardTurn } from '../lib/types'
import { renderMarkdown } from '../lib/markdown'

interface Props {
  turns: CardTurn[]
  rootRef?: Ref<HTMLDivElement>
}

/** 卡片里的讨论区：和主会话一样的消息列表，不再是正文里的分隔段落。 */
export function CardDiscussion({ turns, rootRef }: Props) {
  if (turns.length === 0) return null
  return (
    <div className="card-chat" aria-label="卡片讨论" ref={rootRef}>
      {turns.map((turn) => (
        <div key={turn.id} className={`msg msg-${turn.role}`}>
          <div className="msg-role">{turn.role === 'user' ? '你' : '助教'}</div>
          <div
            className={`msg-body${turn.status === 'streaming' ? ' streaming' : ''}`}
            data-card-turn-id={turn.id}
            dangerouslySetInnerHTML={{
              __html: renderMarkdown(
                turn.text ||
                  (turn.status === 'error'
                    ? '_这一轮失败了（没有内容）。_'
                    : turn.status === 'aborted'
                      ? '_这一轮已取消。_'
                      : turn.status === 'streaming'
                        ? '…'
                        : ''),
              ),
            }}
          />
          {turn.status === 'error' && <div className="msg-status status-error">失败</div>}
          {turn.status === 'aborted' && (
            <div className="msg-status status-cancelled">已取消</div>
          )}
        </div>
      ))}
    </div>
  )
}
