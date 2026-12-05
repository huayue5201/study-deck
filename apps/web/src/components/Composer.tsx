import { useEffect, useRef, useState, type ReactNode } from 'react'
import { pickFiles } from '../lib/api'
import { useI18n } from '../lib/i18n'
import { isImeComposing } from '../lib/ime'

interface Props {
  disabled: boolean
  onSend: (text: string, files: string[]) => void
  /** 输入框下方的状态行：模型、token 等 */
  status?: ReactNode
  /** 外部填入一段草稿（例如“就选中内容追问”），id 变化才覆盖 */
  prefill?: { id: number; text: string } | null
  /** 会话切换时清空本地的文件引用 */
  sessionKey?: string
  /** 状态行右侧的会话级信息，例如可读路径 */
  accessory?: ReactNode
}

export function Composer({
  disabled,
  onSend,
  status,
  accessory,
  prefill,
  sessionKey,
}: Props) {
  const { t } = useI18n()
  const [value, setValue] = useState('')
  const [files, setFiles] = useState<string[]>([])
  const [picking, setPicking] = useState(false)
  const [pickError, setPickError] = useState(false)
  const inputRef = useRef<HTMLTextAreaElement | null>(null)

  useEffect(() => {
    setFiles([])
    setPickError(false)
  }, [sessionKey])

  useEffect(() => {
    if (!prefill) return
    setValue(prefill.text)
    const input = inputRef.current
    if (!input) return
    input.focus()
    input.setSelectionRange(prefill.text.length, prefill.text.length)
  }, [prefill])

  const openPicker = async () => {
    if (picking || disabled) return
    setPicking(true)
    setPickError(false)
    try {
      const picked = await pickFiles()
      setFiles((current) => {
        const merged = [...current]
        for (const path of picked) {
          if (!merged.includes(path) && merged.length < 8) merged.push(path)
        }
        return merged
      })
    } catch {
      setPickError(true)
    } finally {
      setPicking(false)
    }
  }

  const submit = () => {
    const text = value.trim()
    if (disabled || picking || (!text && files.length === 0)) return
    setValue('')
    onSend(text || t('请先查看这些文件。'), files)
  }

  return (
    <div className="composer">
      <div className="composer-files">
        <button
          type="button"
          className="file-toggle"
          onClick={() => void openPicker()}
          disabled={picking || disabled || files.length >= 8}
        >
          {picking ? t('正在打开文件选择器…') : `＋ ${t('添加附件')}`}
        </button>
        {pickError && <span className="file-error">{t('未能打开文件选择器，请重试')}</span>}
        {files.map((file) => (
          <span className="file-chip" key={file} title={file}>
            <span className="file-chip-name">{file.split('/').pop() || file}</span>
            <button
              type="button"
              className="file-chip-remove"
              aria-label={t('移除附件')}
              onClick={() => setFiles((current) => current.filter((item) => item !== file))}
            >
              ×
            </button>
          </span>
        ))}
      </div>
      <div className="composer-row">
        <textarea
          ref={inputRef}
          value={value}
          placeholder={
            files.length > 0
              ? t('询问附件内容，或直接发送让我先阅读')
              : t('输入问题…（Enter 发送，Shift+Enter 换行）')
          }
          rows={3}
          onChange={(event) => setValue(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && !event.shiftKey && !isImeComposing(event)) {
              event.preventDefault()
              submit()
            }
          }}
        />
        <button className="send" onClick={submit} disabled={disabled || picking || (!value.trim() && files.length === 0)}>
          {t('发送')}
        </button>
      </div>
      {(status || accessory) && (
        <div className="composer-status">
          {status}
          {accessory}
        </div>
      )}
    </div>
  )
}
