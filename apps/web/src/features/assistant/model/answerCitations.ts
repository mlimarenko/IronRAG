import type { EvidenceBundle } from '@/shared/types'

const uuid = '[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}'
const citation = new RegExp('(`?)\\b(' + uuid + '@' + uuid + ')\\b\\1', 'gi')

export function answerCitations(
  text: string,
  evidence: EvidenceBundle | undefined,
  fallback: string,
) {
  if (!text.includes('@')) return text
  const sources = new Map<string, string>()
  if (evidence) {
    for (const ref of [
      ...evidence.documentWindowRefs,
      ...evidence.chunkRefs,
      ...evidence.segmentRefs,
    ]) {
      if (!ref.documentId || !ref.revisionId) continue
      const key = `${ref.documentId}@${ref.revisionId}`.toLowerCase()
      const title = ref.documentTitle?.replace(/\s+/g, ' ').trim()
      if (title && !sources.has(key)) sources.set(key, title)
    }
  }
  return text.replace(citation, (_, _ticks, address: string) => {
    const title = sources.get(address.toLowerCase())
    return title ? `«${title.replace(/[\\`*_[\]<>~|]/g, '\\$&')}»` : fallback
  })
}
