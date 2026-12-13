import { expect, it } from 'vitest'

import { hasPublishedGraphCounts } from './graphStatus'

it('shows counts only for a published graph', () => {
  for (const status of ['ready', 'partial', 'empty'] as const) {
    expect(hasPublishedGraphCounts(status)).toBe(true)
  }
  for (const status of ['stale', 'failed', 'building', 'rebuilding'] as const) {
    expect(hasPublishedGraphCounts(status)).toBe(false)
  }
})
