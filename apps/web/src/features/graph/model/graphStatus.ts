import type { GraphStatus } from '@/shared/types'

export function hasPublishedGraphCounts(status: GraphStatus): boolean {
  return status === 'ready' || status === 'partial' || status === 'empty'
}
