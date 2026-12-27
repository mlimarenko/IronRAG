import { afterEach, describe, expect, it, vi } from 'vitest'
import { knowledgeApi } from './knowledge'

const receipt = {
  id: 'prep',
  libraryId: 'library-1',
  formatVersion: 1,
  projectionVersion: 2,
  topologyGeneration: 3,
  sourceTruthVersion: 4,
  status: 'ready',
  attempts: 1,
  retryAfterMs: 100,
  expiresAt: null,
  errorCode: null,
}
const meta = {
  s: 'meta',
  v: 1,
  library_id: 'library-1',
  preparation_id: 'prep',
  projection_version: 2,
  topology_generation: 3,
  source_truth_version: 4,
  generated_at: '2026-01-01',
  node_count: 2,
  edge_count: 1,
  document_count: 1,
}
const end = { s: 'end', preparation_id: 'prep', node_count: 2, edge_count: 1, document_count: 1 }
const frames = [
  meta,
  { s: 'id_map', m: { doc: 1 } },
  { s: 'id_map', m: { entity: 2 } },
  { s: 'docs', d: [{ i: 1 }] },
  { s: 'nodes', d: [{ i: 2, l: 'Entity' }] },
  { s: 'doc_links', d: [[1, 2, 'mentions', 1]] },
  end,
]
const stream = (items: unknown[]) =>
  new Response(items.map((x) => JSON.stringify(x)).join('\n') + '\n')

describe('graph preparation and stream', () => {
  afterEach(() => {
    vi.restoreAllMocks()
    vi.useRealTimers()
  })
  it('posts, polls and installs a complete batched stream', async () => {
    const fetch = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json({ ...receipt, status: 'queued' }))
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(stream(frames))
    const graph = await knowledgeApi.getGraphTopology('library-1')
    expect(graph.documents).toHaveLength(1)
    expect(graph.entities).toHaveLength(1)
    expect(graph.documentLinks).toHaveLength(1)
    expect(fetch.mock.calls.map(([url]) => url)).toEqual([
      '/v1/knowledge/libraries/library-1/graph/preparations',
      '/v1/knowledge/libraries/library-1/graph/preparations/prep',
      '/v1/knowledge/libraries/library-1/graph/preparations/prep/result',
    ])
    expect(fetch.mock.calls[0]?.[1]?.method).toBe('POST')
  })
  it('coalesces a burst of progress updates without losing terminal counts', async () => {
    vi.spyOn(performance, 'now').mockReturnValue(0)
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        const encoder = new TextEncoder()
        for (const frame of frames) {
          controller.enqueue(encoder.encode(`${JSON.stringify(frame)}\n`))
        }
        controller.close()
      },
    })
    vi.spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(new Response(body))
    const onProgress = vi.fn()
    await knowledgeApi.getGraphTopology('library-1', { onProgress })

    expect(onProgress.mock.calls).toEqual([
      [{ nodesLoaded: 0, edgesLoaded: 0, expectedNodes: 2, expectedEdges: 1 }],
      [{ nodesLoaded: 2, edgesLoaded: 1, expectedNodes: 2, expectedEdges: 1 }],
    ])
  })
  it('joins a large frame split across chunks and UTF-8 character boundaries', async () => {
    const label = 'узел'.repeat(40_000)
    const rows = frames.map((frame) =>
      frame.s === 'nodes' ? { ...frame, d: [{ i: 2, l: label }] } : frame,
    )
    const data = new TextEncoder().encode(
      rows.map((frame) => JSON.stringify(frame)).join('\n') + '\n',
    )
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        for (let offset = 0; offset < data.length; offset += 4093) {
          controller.enqueue(data.subarray(offset, offset + 4093))
        }
        controller.close()
      },
    })
    vi.spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(new Response(body))
    const graph = await knowledgeApi.getGraphTopology('library-1')

    expect(graph.entities).toMatchObject([{ canonicalLabel: label }])
    expect(graph.documentLinks).toHaveLength(1)
  })
  it('handles frame delimiters and complete frames across chunk boundaries', async () => {
    const data = new TextEncoder().encode(
      frames.map((frame) => JSON.stringify(frame)).join('\n') + '\n',
    )
    const firstNewline = data.indexOf(10)
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(data.subarray(0, firstNewline))
        controller.enqueue(data.subarray(firstNewline, firstNewline + 1))
        controller.enqueue(data.subarray(firstNewline + 1))
        controller.close()
      },
    })
    vi.spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(new Response(body))

    const graph = await knowledgeApi.getGraphTopology('library-1')
    expect(graph.entities).toHaveLength(1)
    expect(graph.documentLinks).toHaveLength(1)
  })
  it('bounds zero-interval polls and proceeds through active phases', async () => {
    vi.useFakeTimers()
    const fetch = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json({ ...receipt, status: 'queued', retryAfterMs: 0 }))
      .mockResolvedValueOnce(Response.json({ ...receipt, status: 'building', retryAfterMs: 0 }))
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(stream(frames))
    const result = knowledgeApi.getGraphTopology('library-1')
    await vi.advanceTimersByTimeAsync(999)
    expect(fetch).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1000)
    expect(fetch).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(1)
    expect((await result).entities).toHaveLength(1)
    expect(fetch).toHaveBeenCalledTimes(4)
  })
  it('retries a transient status transport rejection without replaying the POST', async () => {
    vi.useFakeTimers()
    const fetch = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json({ ...receipt, status: 'queued', retryAfterMs: 0 }))
      .mockRejectedValueOnce(new TypeError('Failed to fetch'))
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(stream(frames))
    const result = knowledgeApi.getGraphTopology('library-1')
    await vi.advanceTimersByTimeAsync(1000)
    expect(fetch).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(1000)
    expect((await result).entities).toHaveLength(1)
    expect(fetch.mock.calls.map(([url]) => url)).toEqual([
      '/v1/knowledge/libraries/library-1/graph/preparations',
      '/v1/knowledge/libraries/library-1/graph/preparations/prep',
      '/v1/knowledge/libraries/library-1/graph/preparations/prep',
      '/v1/knowledge/libraries/library-1/graph/preparations/prep/result',
    ])
    expect(fetch.mock.calls.filter(([, init]) => init?.method === 'POST')).toHaveLength(1)
  })
  it('surfaces the transport rejection after one bounded retry', async () => {
    vi.useFakeTimers()
    const fetch = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json({ ...receipt, status: 'queued', retryAfterMs: 0 }))
      .mockRejectedValue(new TypeError('Failed to fetch'))
    const result = knowledgeApi.getGraphTopology('library-1')
    const rejected = expect(result).rejects.toThrow('Failed to fetch')
    await vi.advanceTimersByTimeAsync(2000)
    await rejected
    expect(fetch).toHaveBeenCalledTimes(3)
  })
  it('cancels a pending status retry on abort', async () => {
    vi.useFakeTimers()
    const fetch = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json({ ...receipt, status: 'queued', retryAfterMs: 0 }))
      .mockRejectedValueOnce(new TypeError('Failed to fetch'))
    const controller = new AbortController()
    const result = knowledgeApi.getGraphTopology('library-1', { signal: controller.signal })
    const rejected = expect(result).rejects.toMatchObject({ name: 'AbortError' })
    await vi.advanceTimersByTimeAsync(1000)
    expect(fetch).toHaveBeenCalledTimes(2)
    expect(vi.getTimerCount()).toBe(1)
    controller.abort()
    await rejected
    await vi.advanceTimersByTimeAsync(2000)
    expect(fetch).toHaveBeenCalledTimes(2)
  })
  it('does not retry a rejected preparation status response', async () => {
    vi.useFakeTimers()
    const fetch = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json({ ...receipt, status: 'queued', retryAfterMs: 0 }))
      .mockResolvedValue(
        Response.json({ code: 'graph_unavailable', request_id: 'request-1' }, { status: 503 }),
      )
    const result = knowledgeApi.getGraphTopology('library-1')
    const rejected = expect(result).rejects.toMatchObject({
      name: 'ApiError',
      status: 503,
      code: 'graph_unavailable',
      body: { request_id: 'request-1' },
    })
    await vi.advanceTimersByTimeAsync(2000)
    await rejected
    expect(fetch).toHaveBeenCalledTimes(2)
  })
  it('cancels a pending zero-interval wait on abort', async () => {
    vi.useFakeTimers()
    const fetch = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValue(Response.json({ ...receipt, status: 'building', retryAfterMs: 0 }))
    const controller = new AbortController()
    const result = knowledgeApi.getGraphTopology('library-1', { signal: controller.signal })
    const rejected = expect(result).rejects.toMatchObject({ name: 'AbortError' })
    await vi.advanceTimersByTimeAsync(0)
    expect(vi.getTimerCount()).toBe(1)
    controller.abort()
    await rejected
    expect(vi.getTimerCount()).toBe(0)
    await vi.advanceTimersByTimeAsync(2000)
    expect(fetch).toHaveBeenCalledOnce()
  })
  it('downloads an immediately ready result without polling or waiting', async () => {
    vi.useFakeTimers()
    const fetch = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(stream(frames))
    expect((await knowledgeApi.getGraphTopology('library-1')).entities).toHaveLength(1)
    expect(fetch).toHaveBeenCalledTimes(2)
    expect(fetch.mock.calls[1]?.[0]).toBe(
      '/v1/knowledge/libraries/library-1/graph/preparations/prep/result',
    )
    expect(vi.getTimerCount()).toBe(0)
  })
  it('rechecks the receipt when the server closes an obsolete 200 stream', async () => {
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.error(new TypeError('network error'))
      },
    })
    const fetch = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(new Response(body))
      .mockResolvedValueOnce(Response.json({ ...receipt, status: 'superseded' }))
    await expect(knowledgeApi.getGraphTopology('library-1')).rejects.toMatchObject({
      status: 'superseded',
    })
    expect(fetch.mock.calls[2]?.[0]).toBe(
      '/v1/knowledge/libraries/library-1/graph/preparations/prep',
    )
  })

  it.each(['failed', 'expired', 'superseded'])(
    'stops on %s without re-admission',
    async (status) => {
      const fetch = vi
        .spyOn(globalThis, 'fetch')
        .mockResolvedValue(Response.json({ ...receipt, status }))
      await expect(knowledgeApi.getGraphTopology('library-1')).rejects.toThrow(status)
      expect(fetch).toHaveBeenCalledOnce()
    },
  )
  it.each([
    { ...receipt, expiresAt: undefined },
    { ...receipt, errorCode: undefined },
    { ...receipt, expiresAt: 1 },
    { ...receipt, errorCode: 1 },
  ])('rejects invalid nullable preparation fields', async (invalid) => {
    const fetch = vi.spyOn(globalThis, 'fetch').mockResolvedValue(Response.json(invalid))
    await expect(knowledgeApi.getGraphTopology('library-1')).rejects.toThrow(
      'Invalid graph preparation receipt',
    )
    expect(fetch).toHaveBeenCalledOnce()
  })
  it.each([
    ['wrong identity', [{ ...meta, source_truth_version: 9 }, ...frames.slice(1)]],
    ['missing end', frames.slice(0, -1)],
    ['duplicate end', [...frames, end]],
    ['wrong count', [...frames.slice(0, -1), { ...end, node_count: 3 }]],
    ['unknown reference', [...frames.slice(0, 5), { s: 'doc_links', d: [[1, 9, 'x', 1]] }, end]],
    ['out of order', [meta, frames[3], frames[1], end]],
  ])('rejects %s', async (_name, invalid) => {
    vi.spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(stream(invalid))
    await expect(knowledgeApi.getGraphTopology('library-1')).rejects.toThrow()
  })
  it.each(['', '  \t'])('rejects a blank or whitespace-only frame %j', async (blank) => {
    const data = frames.map((frame) => JSON.stringify(frame)).join('\n') + `\n${blank}\n`
    vi.spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(new Response(data))
    await expect(knowledgeApi.getGraphTopology('library-1')).rejects.toThrow('Empty graph frame')
  })
  it('rejects malformed UTF-8 and truncated terminal frames', async () => {
    const fetch = vi.spyOn(globalThis, 'fetch')
    fetch
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(new Response(new Uint8Array([0xff, 10])))
    await expect(knowledgeApi.getGraphTopology('library-1')).rejects.toThrow()
    fetch
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(new Response(frames.map((x) => JSON.stringify(x)).join('\n')))
    await expect(knowledgeApi.getGraphTopology('library-1')).rejects.toThrow('Truncated')
  })
  it('cancels an open result stream on navigation', async () => {
    const cancel = vi.fn()
    const body = new ReadableStream<Uint8Array>({ cancel })
    vi.spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(new Response(body))
    const controller = new AbortController()
    const result = knowledgeApi.getGraphTopology('library-1', { signal: controller.signal })
    const rejected = expect(result).rejects.toMatchObject({ name: 'AbortError' })
    await vi.waitFor(() => expect(body.locked).toBe(true))
    controller.abort()
    await rejected
    expect(cancel).toHaveBeenCalledOnce()
    expect(body.locked).toBe(false)
  })
  it('aborts polling locally without posting again', async () => {
    const fetch = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValue(Response.json({ ...receipt, status: 'building', retryAfterMs: 30000 }))
    const controller = new AbortController()
    const result = knowledgeApi.getGraphTopology('library-1', { signal: controller.signal })
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledOnce())
    controller.abort()
    await expect(result).rejects.toMatchObject({ name: 'AbortError' })
    expect(fetch).toHaveBeenCalledOnce()
  })
  it('rejects an already aborted request without admission', async () => {
    const fetch = vi.spyOn(globalThis, 'fetch')
    const controller = new AbortController()
    controller.abort()
    await expect(
      knowledgeApi.getGraphTopology('library-1', { signal: controller.signal }),
    ).rejects.toMatchObject({ name: 'AbortError' })
    expect(fetch).not.toHaveBeenCalled()
  })
  it('retains structured HTTP errors', async () => {
    vi.spyOn(globalThis, 'fetch').mockResolvedValue(
      new Response(JSON.stringify({ code: 'graph_unavailable', detail: 'Graph unavailable' }), {
        status: 503,
      }),
    )
    await expect(knowledgeApi.getGraphTopology('library-1')).rejects.toMatchObject({
      status: 503,
      body: { code: 'graph_unavailable', detail: 'Graph unavailable', status: 503 },
    })
  })
})
