import { useEffect, useState } from 'react'
import { useI18n } from '../lib/i18n'
import type { CardProfile } from '../lib/types'
import type { OpenCardState } from './Card'
import { AnkiDialog } from './AnkiDialog'
import { ReaderPanel } from './ReaderPanel'

interface Props {
  card: OpenCardState
  profile: CardProfile
}

/** 模板声明能力，宿主负责实现；卡片本身不关心具体功能。 */
export function CardCapabilities({ card, profile }: Props) {
  const { t } = useI18n()
  const [readerOpen, setReaderOpen] = useState(false)
  const [ankiOpen, setAnkiOpen] = useState(false)
  const reader = profile.capabilities?.reader
  const anki = profile.capabilities?.anki

  useEffect(() => {
    setReaderOpen(false)
    setAnkiOpen(false)
  }, [card.localId])

  if (!reader && !anki) return null

  return (
    <>
      {reader && (
        <button
          onClick={() => setReaderOpen(true)}
          disabled={card.streaming || !card.answer}
          title={t('打开阅读器')}
        >
          {t('阅读')}
        </button>
      )}
      {anki && (
        <button
          onClick={() => setAnkiOpen(true)}
          disabled={card.streaming || !card.id || !card.answer}
          title={card.id ? t('预览后写入 Anki') : t('等卡片生成完成后再制卡')}
        >
          {t('加入 Anki')}
        </button>
      )}
      {readerOpen && reader && (
        <ReaderPanel card={card} reader={reader} onClose={() => setReaderOpen(false)} />
      )}
      {ankiOpen && anki && card.id && (
        <AnkiDialog cardId={card.id} onClose={() => setAnkiOpen(false)} />
      )}
    </>
  )
}
