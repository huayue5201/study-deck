import type { CardProfile } from './types'

export interface ResolvedSelection {
  action_label: string
  default_prompt: string
  ask_placeholder: string
  followup_placeholder: string
}

type Translate = (key: string) => string

/** 模板没声明时，回退到原来的「解释」语义。 */
export function selectionOf(profile: CardProfile | null | undefined, t: Translate): ResolvedSelection {
  const selection = profile?.selection
  return {
    action_label: selection?.action_label?.trim() || t('解释'),
    default_prompt: selection?.default_prompt?.trim() || t('请解释这段内容。'),
    ask_placeholder: selection?.ask_placeholder?.trim() || t('就这段内容问点什么…'),
    followup_placeholder:
      selection?.followup_placeholder?.trim() || t('继续追问（仅限当前卡片上下文）'),
  }
}
