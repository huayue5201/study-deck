import { useEffect, useState } from 'react'
import { createPortal } from 'react-dom'
import { addAnkiNote, fetchAnkiPreview } from '../lib/api'
import { useI18n } from '../lib/i18n'
import type { AnkiPreview } from '../lib/types'

interface Props {
  cardId: string
  onClose: () => void
}

export function AnkiDialog({ cardId, onClose }: Props) {
  const { t } = useI18n()
  const [preview, setPreview] = useState<AnkiPreview | null>(null)
  const [fields, setFields] = useState<Record<string, string>>({})
  const [deck, setDeck] = useState('')
  const [noteType, setNoteType] = useState('')
  const [tags, setTags] = useState('')
  const [busy, setBusy] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [noteId, setNoteId] = useState<string | null>(null)

  const load = async () => {
    setBusy(true)
    setError(null)
    try {
      const data = await fetchAnkiPreview(cardId)
      setPreview(data)
      setNoteId(data.note_id ?? null)
      setFields({ ...data.fields })
      setDeck(data.deck)
      setNoteType(data.note_type)
      setTags(data.tags.join(', '))
      if (!data.available && data.reason) setError(data.reason)
    } catch (err) {
      setError(String(err))
    } finally {
      setBusy(false)
    }
  }

  useEffect(() => {
    void load()
  }, [cardId])

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [onClose])

  const submit = async () => {
    if (!preview) return
    if (Object.values(fields).every((value) => !value.trim())) {
      setError(t('卡片字段不能为空'))
      return
    }
    setBusy(true)
    setError(null)
    try {
      const id = await addAnkiNote(cardId, {
        deck,
        note_type: noteType,
        fields,
        tags: tags.split(',').map((tag) => tag.trim()).filter(Boolean),
      })
      setNoteId(id)
    } catch (err) {
      setError(String(err))
    } finally {
      setBusy(false)
    }
  }

  return createPortal(
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal anki-modal" onClick={(event) => event.stopPropagation()}>
        <header className="modal-head">
          <strong>{t('加入 Anki')}</strong>
          <button className="icon" onClick={onClose}>×</button>
        </header>

        {noteId ? (
          <div className="anki-done">
            <p className="ok-msg">{t('已写入 Anki')}</p>
            <p className="muted small">note id: {noteId}</p>
          </div>
        ) : (
          <>
            <p className="muted small">{t('来自当前卡片；写入前可以改字段和标签。')}</p>
            <div className="anki-meta">
              <label>
                <span>{t('牌组')}</span>
                <input value={deck} onChange={(event) => setDeck(event.target.value)} disabled={busy} />
              </label>
              <label>
                <span>Note type</span>
                <input value={noteType} onChange={(event) => setNoteType(event.target.value)} disabled={busy} />
              </label>
            </div>
            <div className="anki-fields">
              {Object.entries(fields).map(([name, value]) => (
                <label key={name}>
                  <span>{name}</span>
                  <textarea
                    rows={name.toLowerCase() === 'back' ? 8 : 3}
                    value={value}
                    onChange={(event) => setFields((current) => ({ ...current, [name]: event.target.value }))}
                    disabled={busy}
                  />
                </label>
              ))}
            </div>
            <label className="anki-tags">
              <span>{t('标签')}</span>
              <input
                value={tags}
                onChange={(event) => setTags(event.target.value)}
                placeholder="translation, studydeck"
                disabled={busy}
              />
            </label>
          </>
        )}

        {error && <p className="err-msg">{error}</p>}
        {!preview && busy && <p className="muted small">{t('正在连接 Anki…')}</p>}

        <footer className="form-actions">
          {(!preview || !preview.available) && (
            <button onClick={() => void load()} disabled={busy}>{t('重试')}</button>
          )}
          <button onClick={onClose} disabled={busy}>{noteId ? t('关闭') : t('取消')}</button>
          {!noteId && (
            <button
              className="primary"
              onClick={() => void submit()}
              disabled={busy || !preview?.available}
            >
              {busy ? t('处理中…') : t('写入 Anki')}
            </button>
          )}
        </footer>
      </div>
    </div>,
    document.body,
  )
}
