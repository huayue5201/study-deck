import type {
  AgentFrame,
  AnkiPreview,
  AuthorizedPath,
  ProviderPreset,
  MessageHit,
  SessionSummary,
  SettingsView,
  TestResult,
  Anchor,
  CardProfile,
  CardThread,
  ChatBody,
  Depth,
  EntryDetail,
  GlossaryEntry,
  Health,
  Mastery,
  ProfilesResponse,
  SessionView,
  PromotionResult,
  Topic,
  TopicDetail,
  TopicEdgeKind,
  TopicNode,
  TopicNodeStatus,
} from './types'

const TOKEN =
  document.querySelector('meta[name="deck-token"]')?.getAttribute('content') ?? ''

/** 所有请求都带 Bearer token（后端从 index.html 注入，页面同源即可拿到）。 */
async function api(path: string, init: RequestInit = {}): Promise<Response> {
  const headers = new Headers(init.headers)
  if (TOKEN) headers.set('Authorization', `Bearer ${TOKEN}`)
  const response = await fetch(path, { ...init, headers })
  if (response.status === 401) {
    throw new Error('未授权：deck 的令牌不匹配（页面可能是旧版本，刷新一次）')
  }
  return response
}

async function readJson<T>(response: Response): Promise<T> {
  if (!response.ok) {
    const detail = await response.text().catch(() => '')
    throw new Error(`${response.status} ${detail}`)
  }
  return (await response.json()) as T
}

export async function fetchHealth(): Promise<Health> {
  return readJson<Health>(await api('/api/health'))
}

export async function listProfiles(): Promise<ProfilesResponse> {
  return readJson<ProfilesResponse>(await api('/api/profiles'))
}

/** 以现有模板为底稿复制一份，id 由后端生成。 */
export async function createProfile(input: { from: string; label: string }): Promise<CardProfile> {
  return readJson<CardProfile>(
    await api('/api/profiles', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(input),
    }),
  )
}

export async function updateProfile(
  id: string,
  input: Omit<CardProfile, 'id'>,
): Promise<CardProfile> {
  return readJson<CardProfile>(
    await api(`/api/profiles/${encodeURIComponent(id)}`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(input),
    }),
  )
}

export async function deleteProfile(id: string): Promise<void> {
  await readJson<{ ok: boolean }>(
    await api(`/api/profiles/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  )
}

export async function setActiveProfile(id: string): Promise<string> {
  const data = await readJson<{ active: string }>(
    await api('/api/profiles/active', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id }),
    }),
  )
  return data.active
}

export async function createSession(): Promise<string> {
  const data = await readJson<{ id: string }>(await api('/api/sessions', { method: 'POST' }))
  return data.id
}

export async function fetchSession(id: string): Promise<SessionView> {
  return readJson<SessionView>(await api(`/api/sessions/${id}`))
}

export async function pickFiles(): Promise<string[]> {
  const data = await readJson<{ paths: string[] }>(
    await api('/api/pick-files', { method: 'POST' }),
  )
  return data.paths
}

/** 用系统默认浏览器打开网页，而不是让当前 app 的 webview 跳走。 */
export async function openExternal(url: string): Promise<void> {
  await readJson<{ ok: boolean }>(
    await api('/api/open-url', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ url }),
    }),
  )
}

export async function fetchSessionPaths(id: string): Promise<AuthorizedPath[]> {
  const data = await readJson<{ paths: AuthorizedPath[] }>(
    await api(`/api/sessions/${id}/paths`),
  )
  return data.paths
}

export async function removeSessionPath(id: string, path: string): Promise<void> {
  await readJson<{ ok: boolean }>(
    await api(`/api/sessions/${id}/paths?path=${encodeURIComponent(path)}`, {
      method: 'DELETE',
    }),
  )
}

export async function setSessionProfile(id: string, profileId: string): Promise<void> {
  await readJson<{ ok: boolean }>(
    await api(`/api/sessions/${id}/profile`, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ profile_id: profileId }),
    }),
  )
}

/** 唯一的 SSE 入口：解析 `data: {...}` 帧并分发，支持取消。 */
export async function streamChat(
  body: ChatBody,
  onFrame: (frame: AgentFrame) => void,
  signal?: AbortSignal,
): Promise<void> {
  const response = await api('/api/chat', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
    signal,
  })
  if (!response.ok || !response.body) {
    throw new Error(`chat failed: ${response.status}`)
  }

  const reader = response.body.getReader()
  const decoder = new TextDecoder()
  let buffer = ''

  for (;;) {
    const { done, value } = await reader.read()
    if (done) break
    buffer += decoder.decode(value, { stream: true })

    let boundary = buffer.indexOf('\n\n')
    while (boundary >= 0) {
      const frame = buffer.slice(0, boundary)
      buffer = buffer.slice(boundary + 2)
      for (const line of frame.split('\n')) {
        const trimmed = line.trim()
        if (!trimmed.startsWith('data:')) continue
        const payload = trimmed.slice(5).trim()
        if (!payload) continue
        try {
          onFrame(JSON.parse(payload) as AgentFrame)
        } catch {
          // 半包或非 JSON：忽略，下一帧继续
        }
      }
      boundary = buffer.indexOf('\n\n')
    }
  }
}

export async function listGlossary(query?: string): Promise<GlossaryEntry[]> {
  const params = new URLSearchParams()
  if (query && query.trim()) params.set('q', query.trim())
  const suffix = params.size > 0 ? `?${params.toString()}` : ''
  const data = await readJson<{ entries: GlossaryEntry[] }>(await api(`/api/glossary${suffix}`))
  return data.entries
}

export async function saveGlossary(input: {
  term: string
  gist: string
  depth: Depth
  anchor?: Anchor
  /** 任意档位 id：账本按模板隔离，避免跨范式串味 */
  profile_id?: string
  level?: string
  parent_card_id?: string
  card_id?: string
}): Promise<GlossaryEntry> {
  return readJson<GlossaryEntry>(
    await api('/api/glossary', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(input),
    }),
  )
}

export async function fetchProviders(): Promise<ProviderPreset[]> {
  return readJson<ProviderPreset[]>(await api('/api/providers'))
}

export async function fetchSettings(): Promise<SettingsView> {
  return readJson<SettingsView>(await api('/api/settings'))
}

export async function updateSettings(input: {
  provider: string
  base_url: string
  model: string
  api_key?: string
}): Promise<SettingsView> {
  return readJson<SettingsView>(
    await api('/api/settings', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(input),
    }),
  )
}

export async function testConnection(input: {
  base_url: string
  model: string
  api_key?: string
}): Promise<TestResult> {
  return readJson<TestResult>(
    await api('/api/settings/test', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ api_key: '', ...input }),
    }),
  )
}

export async function clearKey(): Promise<SettingsView> {
  return readJson<SettingsView>(await api('/api/settings/key', { method: 'DELETE' }))
}

export async function listSessions(): Promise<SessionSummary[]> {
  const data = await readJson<{ sessions: SessionSummary[] }>(await api('/api/sessions'))
  return data.sessions
}

export async function fetchCardThread(id: string): Promise<CardThread> {
  return readJson<CardThread>(await api(`/api/cards/${encodeURIComponent(id)}`))
}

export async function matchEntry(term: string): Promise<GlossaryEntry | null> {
  const data = await readJson<{ entry: GlossaryEntry | null }>(
    await api(`/api/glossary/match?term=${encodeURIComponent(term)}`),
  )
  return data.entry
}

export async function updateEntry(
  id: string,
  patch: { gist?: string; depth?: Depth; mastery?: Mastery },
): Promise<GlossaryEntry | null> {
  const data = await readJson<{ entry: GlossaryEntry | null }>(
    await api(`/api/glossary/${encodeURIComponent(id)}`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(patch),
    }),
  )
  return data.entry
}

/** 删除一张卡片及其所有后代（面包屑上的「删除这一层」）。 */
export async function deleteCard(id: string): Promise<number> {
  const data = await readJson<{ ok: boolean; removed: number }>(
    await api(`/api/cards/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  )
  return data.removed
}

export interface StorageCounts {
  sessions: number
  messages: number
  cards: number
  entries: number
  encounters: number
  turn_usage: number
  topics: number
  db_bytes: number
}

export interface MaintenanceReport {
  empty_sessions: number
  orphan_encounters: number
  dangling_cards: number
  orphan_links: number
  old_turn_usage: number
  reattached_cards: number
  vacuumed: boolean
}

/** 存储概览：各表行数 + 数据库占用 */
export async function storageStats(): Promise<StorageCounts> {
  const data = await readJson<{ ok: boolean; counts: StorageCounts }>(await api('/api/storage'))
  return data.counts
}

/** 清理孤儿数据并压缩数据库（VACUUM） */
export async function maintainStorage(): Promise<{
  report: MaintenanceReport
  counts: StorageCounts
}> {
  return readJson<{ ok: boolean; report: MaintenanceReport; counts: StorageCounts }>(
    await api('/api/storage', { method: 'POST' }),
  )
}

export async function deleteEntry(id: string): Promise<void> {
  await readJson<{ ok: boolean }>(await api(`/api/glossary/${encodeURIComponent(id)}`, { method: 'DELETE' }))
}

export async function mergeEntries(target: string, sources: string[]): Promise<void> {
  await readJson<{ ok: boolean }>(
    await api('/api/glossary/merge', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ target, sources }),
    }),
  )
}

export async function renameSession(id: string, title: string): Promise<void> {
  await readJson<{ ok: boolean }>(
    await api(`/api/sessions/${id}/meta`, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ title }),
    }),
  )
}

export async function deleteSession(id: string): Promise<void> {
  await readJson<{ ok: boolean }>(await api(`/api/sessions/${id}`, { method: 'DELETE' }))
}

/** 把当前卡片展开成独立学习会话；只带当前卡，同一张卡重复调用是幂等的。 */
export async function promoteCard(input: {
  session_id: string
  card_id: string
  title: string
  depth_goal: Depth
}): Promise<PromotionResult> {
  return readJson<PromotionResult>(
    await api(`/api/sessions/${input.session_id}/promote`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        card_id: input.card_id,
        title: input.title,
        depth_goal: input.depth_goal,
      }),
    }),
  )
}

export async function listTopics(): Promise<Topic[]> {
  const data = await readJson<{ topics: Topic[] }>(await api('/api/topics'))
  return data.topics
}

export async function fetchTopic(id: string): Promise<TopicDetail> {
  return readJson<TopicDetail>(await api(`/api/topics/${id}`))
}

export async function createTopic(input: {
  title: string
  summary?: string
  depth_goal?: Depth
}): Promise<Topic> {
  return readJson<Topic>(
    await api('/api/topics', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(input),
    }),
  )
}

export async function deleteTopic(
  id: string,
  deleteSessions: boolean,
): Promise<{
  sessions_deleted: number
  sessions_kept: number
  edges_removed: number
  nodes_removed: number
}> {
  return readJson(
    await api(`/api/topics/${id}?delete_sessions=${deleteSessions ? 'true' : 'false'}`, {
      method: 'DELETE',
    }),
  )
}

export async function updateTopic(
  id: string,
  patch: {
    title?: string
    summary?: string
    depth_goal?: Depth
    mastery?: Mastery
    outline_md?: string
  },
): Promise<Topic> {
  return readJson<Topic>(
    await api(`/api/topics/${id}`, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(patch),
    }),
  )
}

export async function createTopicSession(topicId: string): Promise<string> {
  const data = await readJson<{ id: string }>(
    await api(`/api/topics/${topicId}/sessions`, { method: 'POST' }),
  )
  return data.id
}

export async function setSessionTopic(
  sessionId: string,
  topicId: string | null,
): Promise<void> {
  await readJson<{ ok: boolean }>(
    await api(`/api/sessions/${sessionId}/topic`, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ topic_id: topicId }),
    }),
  )
}

export async function addTopicEdge(input: {
  from_topic_id: string
  to_topic_id: string
  kind: TopicEdgeKind
  note?: string
}): Promise<void> {
  await readJson<unknown>(
    await api(`/api/topics/${input.to_topic_id}/edges`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(input),
    }),
  )
}

export async function deleteTopicEdge(topicId: string, edgeId: string): Promise<void> {
  await readJson<{ ok: boolean }>(
    await api(`/api/topics/${topicId}/edges/${edgeId}`, { method: 'DELETE' }),
  )
}

export async function searchMessages(q: string): Promise<MessageHit[]> {
  const data = await readJson<{ hits: MessageHit[] }>(
    await api(`/api/search?q=${encodeURIComponent(q)}`),
  )
  return data.hits
}

/** 导出要带 token，所以不能用裸 <a href>，走 blob 下载。 */
export async function downloadExport(format: 'md' | 'json'): Promise<void> {
  const response = await api(`/api/export?format=${format}`)
  const blob = await response.blob()
  const url = URL.createObjectURL(blob)
  const link = document.createElement('a')
  link.href = url
  link.download = `studydeck-glossary.${format}`
  document.body.appendChild(link)
  link.click()
  link.remove()
  // 立刻 revoke 会让 WebKit 读不到 blob，稍等一下再释放
  window.setTimeout(() => URL.revokeObjectURL(url), 1000)
}

export async function parseTopicOutline(
  topicId: string,
  markdown?: string,
): Promise<TopicNode[]> {
  const data = await readJson<{ nodes: TopicNode[] }>(
    await api(`/api/topics/${topicId}/outline/parse`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ markdown: markdown ?? null }),
    }),
  )
  return data.nodes
}

export async function addTopicNode(topicId: string, title: string): Promise<TopicNode> {
  return readJson<TopicNode>(
    await api(`/api/topics/${topicId}/nodes`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ title }),
    }),
  )
}

export async function updateTopicNode(
  topicId: string,
  nodeId: string,
  patch: { title?: string; status?: TopicNodeStatus; note?: string; position?: number },
): Promise<TopicNode> {
  return readJson<TopicNode>(
    await api(`/api/topics/${topicId}/nodes/${nodeId}`, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(patch),
    }),
  )
}

export async function deleteTopicNode(topicId: string, nodeId: string): Promise<void> {
  await readJson<{ ok: boolean }>(
    await api(`/api/topics/${topicId}/nodes/${nodeId}`, { method: 'DELETE' }),
  )
}

export async function fetchEntryDetail(id: string): Promise<EntryDetail> {
  return readJson<EntryDetail>(await api(`/api/entries/${encodeURIComponent(id)}`))
}

export async function fetchDueReviews(): Promise<GlossaryEntry[]> {
  const data = await readJson<{ entries: GlossaryEntry[] }>(await api('/api/review/due'))
  return data.entries
}

export async function submitReview(id: string, remembered: boolean): Promise<GlossaryEntry> {
  return readJson<GlossaryEntry>(
    await api(`/api/review/${encodeURIComponent(id)}`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ remembered }),
    }),
  )
}

export async function fetchAnkiPreview(cardId: string): Promise<AnkiPreview> {
  return readJson<AnkiPreview>(await api(`/api/cards/${encodeURIComponent(cardId)}/anki`))
}

export async function addAnkiNote(
  cardId: string,
  body: {
    deck: string
    note_type: string
    fields: Record<string, string>
    tags: string[]
  },
): Promise<string> {
  const data = await readJson<{ note_id: string }>(
    await api(`/api/cards/${encodeURIComponent(cardId)}/anki`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    }),
  )
  return data.note_id
}
