import { describe, expect, it } from 'vitest'

import type { IngestActivityResponse } from '@/shared/api/generated'
import { ResponseContractError } from '@/shared/api'
import { mapIngestActivity } from './ingestActivity'

function validActivity(): IngestActivityResponse {
  return {
    generatedAt: '2026-12-07T01:20:00Z',
    running: 11,
    queued: 333,
    paused: 4,
    oldestQueuedSeconds: 723,
    completedLast15Minutes: 128,
    failedLast15Minutes: 4,
    averageSecondsLast15Minutes: 134.5,
    stages: [{ stage: 'extract_graph', count: 6 }],
    libraries: [
      {
        libraryId: 'library-1',
        libraryName: 'OPS',
        running: 11,
        queued: 195,
        paused: 0,
        stages: [{ stage: 'extract_graph', count: 6 }],
      },
    ],
  }
}

describe('mapIngestActivity', () => {
  it('keeps a complete telemetry payload', () => {
    const payload = validActivity()
    expect(mapIngestActivity(payload)).toEqual(payload)
  })

  it('refuses a negative counter instead of showing a false number', () => {
    const payload = { ...validActivity(), queued: -1 }
    expect(() => mapIngestActivity(payload)).toThrow(ResponseContractError)
  })

  it('refuses a library row with a malformed stage list', () => {
    const payload = validActivity()
    payload.libraries[0]!.stages = [{ stage: 'extract_graph', count: 1.5 }]
    expect(() => mapIngestActivity(payload)).toThrow(ResponseContractError)
  })

  it('accepts an idle queue with no optional timing', () => {
    const payload = {
      ...validActivity(),
      running: 0,
      queued: 0,
      paused: 0,
      oldestQueuedSeconds: null,
      completedLast15Minutes: 0,
      failedLast15Minutes: 0,
      averageSecondsLast15Minutes: null,
      stages: [],
      libraries: [],
    }
    expect(mapIngestActivity(payload)).toEqual(payload)
  })
})
