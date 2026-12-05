import { useEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { renderMarkdown } from '../lib/markdown'
import { useI18n } from '../lib/i18n'
import type { ReaderCapability } from '../lib/types'
import type { OpenCardState } from './Card'

interface Props {
  card: OpenCardState
  reader: ReaderCapability
  onClose: () => void
}

/** 粗分句只为朗读：不追求和译文逐句对齐。 */
function sentences(text: string): string[] {
  return (text.match(/[^。！？.!?\n]+[。！？.!?]?/g) ?? [text])
    .map((part) => part.trim())
    .filter(Boolean)
}

function speechText(markdown: string): string {
  return markdown
    .replace(/```[\s\S]*?```/g, ' ')
    .replace(/!\[[^\]]*\]\([^)]*\)/g, ' ')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/[#>*_`~]/g, '')
    .replace(/\n{2,}/g, '\n')
    .trim()
}

function voiceFor(lang: string): SpeechSynthesisVoice | undefined {
  const wanted = lang.toLowerCase()
  return window.speechSynthesis
    .getVoices()
    .find((voice) => voice.lang.toLowerCase() === wanted)
    ?? window.speechSynthesis
      .getVoices()
      .find((voice) => voice.lang.toLowerCase().startsWith(wanted.split('-')[0]))
}

export function ReaderPanel({ card, reader, onClose }: Props) {
  const { t } = useI18n()
  const source = (card.sourceText || card.anchor.quote).trim()
  const sourceSentences = useMemo(() => sentences(source), [source])
  const answerSentences = useMemo(() => sentences(speechText(card.answer)), [card.answer])
  const [reading, setReading] = useState<{ side: 'source' | 'answer'; index: number } | null>(null)
  const [error, setError] = useState<string | null>(null)
  const runRef = useRef(0)

  const stop = () => {
    runRef.current += 1
    window.speechSynthesis?.cancel()
    setReading(null)
  }

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', onKey)
    return () => {
      window.removeEventListener('keydown', onKey)
      runRef.current += 1
      window.speechSynthesis?.cancel()
    }
  }, [onClose])

  const speak = (list: string[], lang: string, side: 'source' | 'answer', start = 0) => {
    if (!('speechSynthesis' in window)) {
      setError(t('当前浏览器不支持朗读'))
      return
    }
    stop()
    setError(null)
    const run = runRef.current
    let index = start
    const next = () => {
      if (run !== runRef.current || index >= list.length) {
        if (run === runRef.current) setReading(null)
        return
      }
      const current = index++
      const utterance = new SpeechSynthesisUtterance(list[current])
      utterance.lang = lang
      const voice = voiceFor(lang)
      if (voice) utterance.voice = voice
      utterance.onend = next
      utterance.onerror = () => setReading(null)
      setReading({ side, index: current })
      window.speechSynthesis.speak(utterance)
    }
    next()
  }

  const active = reading ? (reading.side === 'source' ? sourceSentences : answerSentences)[reading.index] : null
  const sourceLang = reader.source_lang || 'en'
  const targetLang = reader.target_lang || 'zh-CN'

  return createPortal(
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal reader-modal" onClick={(event) => event.stopPropagation()}>
        <header className="modal-head">
          <strong>{t('阅读')}</strong>
          <button className="icon" onClick={onClose}>×</button>
        </header>

        <div className="reader-grid">
          <section className="reader-pane">
            <div className="reader-pane-head">
              <span>{t('原文')}</span>
              <button
                className="link"
                onClick={() => speak(sourceSentences, sourceLang, 'source')}
                disabled={!sourceSentences.length}
              >
                {t('朗读原文')}
              </button>
            </div>
            <div className="reader-source">
              {sourceSentences.map((sentence, index) => (
                <button
                  key={`${index}-${sentence}`}
                  className={`reader-sentence${reading?.side === 'source' && reading.index === index ? ' active' : ''}`}
                  onClick={() => speak(sourceSentences, sourceLang, 'source', index)}
                >
                  {sentence}
                </button>
              ))}
            </div>
          </section>

          <section className="reader-pane">
            <div className="reader-pane-head">
              <span>{t('译文 / 讲解')}</span>
              <button
                className="link"
                onClick={() => speak(answerSentences, targetLang, 'answer')}
                disabled={!answerSentences.length}
              >
                {t('朗读译文')}
              </button>
            </div>
            <div
              className="reader-answer"
              dangerouslySetInnerHTML={{ __html: renderMarkdown(card.answer) }}
            />
          </section>
        </div>

        <footer className="reader-foot">
          <span className="muted small">
            {active ? t('正在读：{text}', { text: active.slice(0, 72) }) : error ?? t('点句子可单句朗读')}
          </span>
          <button onClick={stop} disabled={!reading}>{t('停止')}</button>
        </footer>
      </div>
    </div>,
    document.body,
  )
}
