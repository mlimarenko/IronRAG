import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, renderHook } from '@testing-library/react'
import type { PropsWithChildren } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { ApiError, documentsApi } from '@/shared/api'
import i18n from '@/shared/i18n'
import type { DocumentItem } from '@/shared/types'
import { useDocumentInspectorController } from './useDocumentInspectorController'

vi.mock('@/shared/lib/downloadBlob', () => ({ downloadBlob: vi.fn() }))

describe('document inspector operation errors', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en')
  })
  afterEach(() => vi.restoreAllMocks())

  function setup() {
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    })
    const input = {
      activateListPollGrace: vi.fn(),
      document: { id: 'first', fileName: 'guide.txt' } as DocumentItem,
      errorMessage: vi.fn(() => 'raw exception'),
      fetchSelectedDetail: vi.fn().mockResolvedValue(undefined),
      loadFirstPage: vi.fn().mockResolvedValue(undefined),
      onClose: vi.fn(),
      section: 'pipeline' as const,
      t: i18n.t.bind(i18n),
    }
    const wrapper = ({ children }: PropsWithChildren) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    )
    const hook = renderHook(() => useDocumentInspectorController(input), { wrapper })
    return { ...hook, input, client }
  }

  it.each(['replace', 'remove'] as const)(
    'keeps a safe %s error until manual recovery',
    async (operation) => {
      const api =
        operation === 'replace'
          ? vi.spyOn(documentsApi, 'replace')
          : vi.spyOn(documentsApi, 'delete')
      api.mockRejectedValueOnce(new ApiError(403, { code: 'forbidden' }))
      const view = setup()
      const file = new File(['text'], 'guide.txt', { type: 'text/plain' })
      const run = () =>
        operation === 'replace'
          ? view.result.current.replace(file, 'same-key')
          : view.result.current.remove('same-key')
      await act(async () => {
        await run()
      })
      expect(view.result.current.operationErrors[operation]).toMatch(/permissions/)
      expect(view.result.current.operationErrors[operation]).not.toMatch(/raw exception|forbidden/)
      expect(view.input.errorMessage).not.toHaveBeenCalled()
      expect(view.input.onClose).not.toHaveBeenCalled()
      view.rerender()
      expect(api).toHaveBeenCalledTimes(1)
      expect(view.input.document.id).toBe('first')
      api.mockResolvedValueOnce(undefined as never)
      await act(async () => {
        await run()
      })
      expect(api).toHaveBeenCalledTimes(2)
      expect(view.result.current.operationErrors[operation]).toBe('')
      expect(api.mock.calls[0]).toEqual(api.mock.calls[1])
      expect(view.input.onClose).toHaveBeenCalledTimes(operation === 'remove' ? 1 : 0)
      view.unmount()
      view.client.clear()
    },
  )

  it('requires checking state after an unconfirmed write without automatically resending it', async () => {
    const replace = vi
      .spyOn(documentsApi, 'replace')
      .mockRejectedValue(new Error('private backend detail'))
    const view = setup()
    await act(async () => {
      await view.result.current.replace(new File(['x'], 'guide.txt'), 'key')
    })
    view.rerender()
    expect(replace).toHaveBeenCalledTimes(1)
    expect(view.result.current.operationErrors.replace).toBe(i18n.t('documents.commandUnconfirmed'))
    expect(view.result.current.operationErrors.replace).not.toContain('private backend detail')
    expect(view.input.onClose).not.toHaveBeenCalled()
    view.unmount()
    view.client.clear()
  })

  it('keeps the wait instruction for a concurrent change across language switches', async () => {
    vi.spyOn(documentsApi, 'replace').mockRejectedValue(
      new ApiError(409, { code: 'conflicting_mutation', detail: 'private' }),
    )
    const view = setup()
    await act(async () => {
      await view.result.current.replace(new File(['x'], 'guide.txt'), 'key')
    })
    expect(view.result.current.operationErrors.replace).toMatch(/Wait for it to finish/)
    await i18n.changeLanguage('ru')
    view.rerender()
    expect(view.result.current.operationErrors.replace).toBe(i18n.t('documents.mutationConflict'))
    view.unmount()
    view.client.clear()
  })

  it('keeps downloads for different files independent but ignores a duplicate click', async () => {
    let finish!: (blob: Blob) => void
    const source = vi
      .spyOn(documentsApi, 'getSourceBlob')
      .mockReturnValueOnce(
        new Promise<Blob>((resolve) => {
          finish = resolve
        }),
      )
      .mockResolvedValueOnce(new Blob(['revision']))
    const view = setup()
    await act(async () => {
      const first = view.result.current.download()
      await view.result.current.download()
      await view.result.current.download({ id: 'revision-1', revisionNumber: 1 })
      expect(source).toHaveBeenCalledTimes(2)
      expect(source).toHaveBeenLastCalledWith('first', 'revision-1')
      finish(new Blob(['original']))
      await first
    })
    view.unmount()
    view.client.clear()
  })

  it('isolates original and revision download errors and clears only a recovered action', async () => {
    const source = vi
      .spyOn(documentsApi, 'getSourceBlob')
      .mockRejectedValueOnce(new Error('private storage detail'))
      .mockRejectedValueOnce(new Error('private revision detail'))
      .mockResolvedValueOnce(new Blob(['source']))
    const view = setup()
    await act(async () => {
      await view.result.current.download()
    })
    await act(async () => {
      await view.result.current.download({ id: 'revision-1', revisionNumber: 1 })
    })
    expect(view.result.current.operationErrors['download:']).toMatch(/Check access/)
    expect(view.result.current.operationErrors['download:revision-1']).toMatch(/Check access/)
    expect(JSON.stringify(view.result.current.operationErrors)).not.toMatch(/private/)
    expect(source).toHaveBeenCalledTimes(2)
    await act(async () => {
      await view.result.current.download()
    })
    expect(view.result.current.operationErrors['download:']).toBe('')
    expect(view.result.current.operationErrors['download:revision-1']).toMatch(/Check access/)
    expect(view.input.onClose).not.toHaveBeenCalled()
    view.unmount()
    view.client.clear()
  })

  it('does not transfer a late refusal to a new document session', async () => {
    let refuse!: (error: Error) => void
    vi.spyOn(documentsApi, 'getSourceBlob').mockReturnValueOnce(
      new Promise<Blob>((_, reject) => {
        refuse = reject
      }),
    )
    const first = setup()
    let pending!: Promise<void>
    act(() => {
      pending = first.result.current.download()
    })
    first.unmount()
    const second = setup()
    second.input.document = { id: 'second', fileName: 'second.txt' } as DocumentItem
    second.rerender()
    await act(async () => {
      refuse(new Error('old document failure'))
      await pending
    })
    expect(second.result.current.operationErrors).toEqual({})
    expect(second.input.document.id).toBe('second')
    second.unmount()
    first.client.clear()
    second.client.clear()
  })
})
