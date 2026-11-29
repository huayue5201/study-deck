/**
 * 卡片模板（profile）的标识色。
 *
 * 卡片可以跨模板嵌套（技术卡里划一段英文 → 翻译卡），面包屑和卡片顶边要能在
 * 一眼之间区分「这一层用的是哪套模板」。颜色必须稳定：同一个 profile id 无论
 * 在哪个组件、哪次渲染里都得到同一个色，不能依赖 profiles 列表的加载顺序。
 */

const PALETTE = [
  '#e1b46a', // 琥珀（沿用主题色，给 tech）
  '#7fb7e8', // 蓝
  '#8fd0a8', // 绿
  '#d59ae6', // 紫
  '#e89a8a', // 珊瑚
  '#c9c47f', // 橄榄
  '#7fd8c8', // 青
  '#b8a8e8', // 藕荷
]

/** 内置模板用固定色，避免哈希把它们分到不合适的颜色上。 */
const BUILTIN: Record<string, string> = {
  tech: '#e1b46a',
  'language-en': '#7fb7e8',
}

export function profileColor(id?: string | null): string {
  if (!id) return PALETTE[0]
  const fixed = BUILTIN[id]
  if (fixed) return fixed
  let hash = 0
  for (let i = 0; i < id.length; i += 1) {
    hash = (hash * 31 + id.charCodeAt(i)) >>> 0
  }
  return PALETTE[hash % PALETTE.length]
}

/** 同色半透明版：给背景/边框用（不依赖 color-mix，兼容旧 WKWebView）。 */
export function profileTint(id: string | null | undefined, alpha: number): string {
  const hex = profileColor(id).replace('#', '')
  const r = parseInt(hex.slice(0, 2), 16)
  const g = parseInt(hex.slice(2, 4), 16)
  const b = parseInt(hex.slice(4, 6), 16)
  return `rgba(${r}, ${g}, ${b}, ${alpha})`
}
