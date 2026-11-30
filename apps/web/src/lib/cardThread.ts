import type { CardRecord, CardThread, CardTurn } from './types'

/** 旧版本把追问直接拼进卡片正文时使用的分隔符。 */
const LEGACY_FOLLOW_UP_SEP = '\n\n---\n\n**追问：** '

export interface CardThreadState {
  /** 卡片的原始首答（不含任何追问）。 */
  answer: string
  /** 首答之后的所有追问轮次。 */
  discussion: CardTurn[]
}

/**
 * card_turns 里第一条 assistant 轮是卡片首答，之前可能还有初始提问；
 * 它之后的轮次才是这张卡的讨论。
 *
 * 新卡：user(初始提示) -> assistant(首答) -> user(追问) -> ...
 * 老卡：assistant(首答) -> user(追问) -> ...
 *
 * 两种格式都按「第一条 assistant 之后」切分，边界唯一且不会把首答当追问。
 */
export function discussionTurns(turns: CardTurn[]): CardTurn[] {
  const firstAnswer = turns.findIndex((turn) => turn.role === 'assistant')
  return firstAnswer < 0 ? [] : turns.slice(firstAnswer + 1)
}

/** 老卡的 answer 可能已经混入追问；原样兼容，不能把追问当卡片正文。 */
export function originalAnswer(answer: string): string {
  const at = answer.indexOf(LEGACY_FOLLOW_UP_SEP)
  return at < 0 ? answer : answer.slice(0, at)
}

/** 把一次卡片线程请求还原成「原始正文 + 讨论」。 */
export function cardThreadState(thread: CardThread): CardThreadState {
  const answer = thread.turns.find((turn) => turn.role === 'assistant')?.text
  return {
    answer: answer?.trim() ? answer : originalAnswer(thread.card.answer),
    discussion: discussionTurns(thread.turns),
  }
}

/** 续写一张已落库的卡时给服务端的上下文；服务端会以库里的 card_turns 为准。 */
export function cardHistoryText(card: CardRecord | { answer: string }, discussion: CardTurn[]): string {
  let out = `【首答】\n${originalAnswer(card.answer)}`
  for (const turn of discussion) {
    out += `\n\n【${turn.role === 'user' ? '追问' : '回答'}】\n${turn.text}`
  }
  return out
}
