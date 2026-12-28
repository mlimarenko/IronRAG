import { act, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { ApiError, documentsApi } from '@/shared/api'
import i18n from '@/shared/i18n'
import type { DocumentItem } from '@/shared/types'

import { DocumentInspector } from './DocumentInspector'
import { editableSource } from './components/editor/editorSurfaceMode'
import type { InspectedDocument } from './components/editor/useDocumentEditor'
import type { DocumentNavigation } from './components/documents-page/useDocumentsQueries'

const hooks = vi.hoisted(() => ({
  useDocumentInspectorController: vi.fn(),
}))

vi.mock('./components/documents-page/useDocumentInspectorController', () => ({
  useDocumentInspectorController: hooks.useDocumentInspectorController,
}))

type DocumentOverrides = { [K in keyof DocumentItem]?: DocumentItem[K] | undefined }

function buildDocument(overrides: DocumentOverrides = {}): DocumentItem {
  return {
    id: 'document-1',
    documentState: 'active',
    fileName: 'runbook.pdf',
    fileType: 'pdf',
    fileSize: 2048,
    uploadedAt: '2026-08-10T10:00:00Z',
    cost: null,
    status: 'processing',
    readiness: 'processing',
    progressPercent: 37,
    ...overrides,
  } as DocumentItem
}

function inspectorElement(
  document: InspectedDocument,
  canEdit = false,
  onClose = vi.fn(),
  extras: {
    canDelete?: boolean
    focusDocumentRow?: (documentId: string) => boolean
    navigation?: DocumentNavigation
  } = {},
) {
  const { canDelete = false, focusDocumentRow, navigation = buildNavigation() } = extras
  return (
    <MemoryRouter>
      <DocumentInspector
        activateListPollGrace={vi.fn()}
        canDelete={canDelete}
        canEdit={canEdit}
        document={document}
        errorMessage={(_error, fallback) => fallback}
        fallbackFocus={() => null}
        fetchSelectedDetail={vi.fn().mockResolvedValue(undefined)}
        lifecycle={null}
        loadFirstPage={vi.fn().mockResolvedValue(undefined)}
        locale="en"
        navigation={navigation}
        onClose={onClose}
        {...(focusDocumentRow ? { focusDocumentRow } : {})}
      />
    </MemoryRouter>
  )
}

function renderInspector(
  document: InspectedDocument,
  canEdit = false,
  onClose = vi.fn(),
  extras: Parameters<typeof inspectorElement>[3] = {},
) {
  return render(inspectorElement(document, canEdit, onClose, extras))
}

function buildNavigation(overrides: Partial<DocumentNavigation> = {}): DocumentNavigation {
  return {
    previous: { status: 'unavailable' },
    next: { status: 'unavailable' },
    pending: null,
    error: null,
    goToPrevious: vi.fn(),
    goToNext: vi.fn(),
    cancelPending: vi.fn(),
    ...overrides,
  }
}

function textDocument() {
  const row = buildDocument({ status: 'ready', fileName: 'guide.txt', fileType: 'text/plain' })
  const scope = { workspace_id: 'workspace', library_id: 'library', created_at: row.uploadedAt }
  const detail = {
    document: { ...scope, document_state: 'active', id: row.id, external_key: 'guide' },
    fileName: row.fileName,
    sourceAccess: {
      kind: 'stored_document' as const,
      href: `/v1/content/documents/${row.id}/source?revisionId=initial`,
    },
    head: { document_id: row.id, readable_revision_id: 'initial', head_updated_at: row.uploadedAt },
    activeRevision: {
      ...scope,
      document_id: row.id,
      id: 'initial',
      mime_type: 'text/plain',
      content_source_kind: 'upload',
      storage_key: 'uploads/guide.txt',
      byte_size: 16,
      checksum: 'initial',
      revision_number: 1,
    },
    pipeline: {},
  }
  return { row: { ...row, editorSource: editableSource(detail) }, detail }
}

describe('DocumentInspector', () => {
  afterEach(() => vi.restoreAllMocks())

  beforeEach(async () => {
    vi.clearAllMocks()
    await i18n.changeLanguage('en')
    hooks.useDocumentInspectorController.mockReturnValue({
      download: vi.fn(),
      isCommandPending: () => false,
      retry: vi.fn(),
    })
  })

  it('moves focus into the inspector, closes on Escape, and restores the opener', async () => {
    const opener = globalThis.document.createElement('button')
    globalThis.document.body.append(opener)
    opener.focus()
    const onClose = vi.fn()
    const view = renderInspector(buildDocument(), false, onClose)
    expect(
      screen
        .getByRole('dialog', { name: 'Document inspector' })
        .contains(globalThis.document.activeElement),
    ).toBe(true)
    await userEvent.setup().keyboard('{Escape}')
    expect(onClose).toHaveBeenCalledOnce()
    view.unmount()
    expect(opener).toHaveFocus()
    opener.remove()
  })

  it('returns focus to the initiator of the document shown when it closes', async () => {
    const firstOpener = globalThis.document.createElement('button')
    firstOpener.textContent = 'first'
    const secondOpener = globalThis.document.createElement('button')
    secondOpener.textContent = 'second'
    globalThis.document.body.append(firstOpener, secondOpener)
    firstOpener.focus()
    const onClose = vi.fn()
    const view = render(
      inspectorElement(buildDocument({ id: 'document-a', fileName: 'a.txt' }), false, onClose),
    )
    expect(screen.getByRole('dialog', { name: 'Document inspector' })).toContainElement(
      globalThis.document.activeElement as HTMLElement,
    )

    secondOpener.focus()
    view.rerender(
      inspectorElement(buildDocument({ id: 'document-b', fileName: 'b.txt' }), false, onClose),
    )
    expect(screen.getByRole('dialog', { name: 'Document inspector' })).toContainElement(
      globalThis.document.activeElement as HTMLElement,
    )
    expect(firstOpener).not.toHaveFocus()

    await userEvent.setup().keyboard('{Escape}')
    expect(onClose).toHaveBeenCalledOnce()
    view.unmount()
    expect(secondOpener).toHaveFocus()
    expect(firstOpener).not.toHaveFocus()
    firstOpener.remove()
    secondOpener.remove()
  })

  it.each([null, 'Previous document changed'])(
    'isolates a late hint result (%s) from the next draft',
    async (result) => {
      const user = userEvent.setup()
      let finish!: (error: string | null) => void
      const pending = new Promise<string | null>((resolve) => {
        finish = resolve
      })
      const saveHint = vi.fn().mockReturnValue(pending)
      hooks.useDocumentInspectorController.mockReturnValue({ saveHint })
      const row = (id: string) => ({
        ...buildDocument({ id }),
        hintBase: { revisionId: id, documentHint: id },
      })
      const view = renderInspector(row('first'), true)
      await user.click(screen.getByRole('button', { name: 'Edit hint' }))
      await user.click(screen.getByRole('button', { name: 'Save' }))
      expect(saveHint).toHaveBeenCalledWith('first', row('first').hintBase)

      const onClose = vi.fn()
      view.rerender(inspectorElement(row('second'), true, onClose))
      await user.click(screen.getByRole('button', { name: 'Edit hint' }))
      const draft = screen.getByRole('textbox', { name: /Assistant hint/ })
      await user.type(draft, ' draft')
      await act(async () => finish(result))
      expect(screen.queryByRole('alert')).toBeNull()
      expect(draft).toHaveValue('second draft')
      expect(draft).toHaveFocus()
      expect(screen.getByRole('button', { name: 'Save' })).toBeEnabled()
      await user.click(screen.getByRole('button', { name: 'Close' }))
      expect(screen.getByRole('dialog', { name: 'Unsaved changes' })).toBeInTheDocument()
      expect(onClose).not.toHaveBeenCalled()
    },
  )

  it('shows a localized pipeline stage without exposing its internal identifier', () => {
    renderInspector(buildDocument({ stage: 'extract_graph' }))

    expect(screen.getByText('Extracting graph · 37%')).toBeInTheDocument()
    expect(screen.getByRole('progressbar')).toHaveAccessibleName('Extracting graph')
    expect(screen.queryByText(/extract_graph/)).not.toBeInTheDocument()
  })

  it('presents the document sections as tabs with a selected panel', () => {
    renderInspector(buildDocument({ status: 'ready', readiness: 'graph_ready' }))

    expect(screen.getByRole('tablist', { name: 'Details' })).toBeInTheDocument()
    expect(screen.getAllByRole('tab').map((tab) => tab.textContent)).toEqual([
      'Pipeline',
      'Revisions',
      'Prepared segments',
      'Technical facts',
    ])
    expect(screen.getByRole('tab', { name: 'Pipeline' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByRole('tabpanel')).toBeInTheDocument()
  })

  it('does not repeat the processing status when no stage is available', () => {
    renderInspector(buildDocument())

    expect(screen.getAllByText('Processing')).toHaveLength(1)
    expect(screen.getByText('37%')).toBeInTheDocument()
    expect(screen.getByRole('progressbar')).toHaveAccessibleName('Pipeline')
  })

  it('does not offer retry while a document is processing', () => {
    renderInspector(buildDocument({ canRetry: false }), true)

    expect(screen.queryByRole('button', { name: 'Retry Processing' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'View Document' })).toBeDisabled()
  })

  it.each([false, true])('respects focus during hint save (moved: %s)', async (moved) => {
    const user = userEvent.setup()
    let finish!: (value: null) => void
    const saved = new Promise<null>((resolve) => {
      finish = resolve
    })
    hooks.useDocumentInspectorController.mockReturnValue({ saveHint: () => saved })
    renderInspector(
      { ...textDocument().row, hintBase: { revisionId: 'initial', documentHint: null } },
      true,
    )
    const editHint = () => screen.getByRole('button', { name: 'Edit hint' })
    expect(editHint()).not.toHaveFocus()
    await user.click(editHint())
    await user.type(screen.getByRole('textbox', { name: /Assistant hint/ }), 'New hint')
    await user.click(screen.getByRole('button', { name: 'Save' }))
    const other = screen.getByRole('tab', { name: 'Pipeline' })
    if (moved) act(() => other.focus())
    await act(async () => finish(null))
    expect(moved ? other : editHint()).toHaveFocus()
  })

  it('only previews a binary document, even for a writer', async () => {
    const user = userEvent.setup()
    vi.spyOn(documentsApi, 'getEditorSourceText').mockResolvedValue('Extracted text')
    renderInspector(buildDocument({ status: 'ready' }), true)
    await user.click(screen.getByRole('button', { name: 'View Document' }))
    expect(await screen.findByRole('textbox', { name: 'runbook.pdf' })).toHaveAttribute('readonly')
    expect(screen.queryByRole('button', { name: 'Save and reprocess' })).not.toBeInTheDocument()
  })

  it('only offers edits for the readable, stored text original', () => {
    const { detail } = textDocument()
    const { activeRevision, head } = detail
    for (const change of [
      { fileName: null },
      { fileName: ' ' },
      { fileName: 'guide.xlsx' },
      { activeRevision: { ...activeRevision, mime_type: 'application/pdf' } },
      { activeRevision: { ...activeRevision, content_source_kind: 'web_page' } },
      { activeRevision: { ...activeRevision, storage_key: null } },
      { activeRevision: { ...activeRevision, document_id: 'different' } },
      { head: { ...head, readable_revision_id: 'previous' } },
      { head: { ...head, visibility_intent_id: 'protected' } },
      { sourceAccess: { ...detail.sourceAccess, href: '/source?revisionId=other' } },
    ]) {
      expect(editableSource({ ...detail, ...change })).toBeNull()
    }
  })

  it('ignores a late response from an earlier editor session', async () => {
    const user = userEvent.setup()
    let finish!: (value: string) => void
    const first = new Promise<string>((resolve) => {
      finish = resolve
    })
    vi.spyOn(documentsApi, 'getSourceText')
      .mockReturnValueOnce(first)
      .mockResolvedValueOnce('current')
    renderInspector(textDocument().row, true)
    const edit = screen.getByRole('button', { name: 'Edit' })
    await user.click(edit)
    expect(screen.queryByRole('button', { name: 'Save and reprocess' })).not.toBeInTheDocument()
    await user.keyboard('{Escape}')
    await user.click(edit)
    const field = await screen.findByRole('textbox', { name: 'guide.txt' })
    await act(async () => {
      finish('previous')
      await first
    })
    expect(field).toHaveValue('current')
  })

  it('never saves a failed load and keeps the draft after refusal or concurrent change', async () => {
    const user = userEvent.setup()
    const { row, detail } = textDocument()
    const original = vi
      .spyOn(documentsApi, 'getSourceText')
      .mockRejectedValueOnce(new Error('unavailable'))
      .mockResolvedValueOnce('\uFEFFfirst\r\nsecond\n')
    let refuse!: (error: Error) => void
    const pending = new Promise<never>((_, reject) => {
      refuse = reject
    })
    const edit = vi
      .spyOn(documentsApi, 'edit')
      .mockReturnValueOnce(pending)
      .mockRejectedValueOnce(new ApiError(409, { code: 'visibility_binding_conflict' }))
    renderInspector(row, true)
    await user.click(screen.getByRole('button', { name: 'Edit' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('Failed to load')
    expect(screen.queryByRole('textbox', { name: 'guide.txt' })).not.toBeInTheDocument()
    expect(edit).not.toHaveBeenCalled()
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    const field = await screen.findByRole('textbox', { name: 'guide.txt' })
    expect(original).toHaveBeenLastCalledWith(detail.sourceAccess.href)
    expect(field).toHaveValue('first\nsecond\n')
    await user.type(field, ' ')
    const save = screen.getByRole('button', { name: 'Save and reprocess' })
    await user.click(save)
    expect(save).toBeDisabled()
    await user.keyboard('{Escape}')
    expect(field).toBeDisabled()
    await user.click(save)
    expect(edit).toHaveBeenCalledTimes(1)
    await act(async () => refuse(new Error('refused')))
    expect(await screen.findByRole('alert')).toHaveTextContent('Failed to save')
    expect(edit).toHaveBeenCalledWith(
      detail.activeRevision,
      'guide.txt',
      '\uFEFFfirst\r\nsecond\n ',
    )
    await user.click(save)
    expect(await screen.findByRole('alert')).toHaveTextContent('original has changed')
    expect(field).toHaveAccessibleDescription(/original has changed/)
    expect(field).toHaveValue('first\nsecond\n ')
    expect(edit).toHaveBeenCalledTimes(2)
  })

  it('explains an unsuccessful graph update without marking the readable document failed', () => {
    renderInspector(
      buildDocument({
        status: 'ready',
        readiness: 'graph_ready',
        failureCode: 'graph_refresh_failed',
        failureMessage: 'publication structured artifact family counts do not match metadata',
        canRetry: false,
      }),
    )
    expect(screen.getByText('Ready')).toBeInTheDocument()
    expect(screen.getByText('Graph update failed')).toBeInTheDocument()
    expect(screen.getByText(/send the document name and error code/)).toBeInTheDocument()
    expect(
      screen.queryByText(/structured artifact|not available for search/),
    ).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Reprocess' })).not.toBeInTheDocument()
  })

  it('offers reprocess for a ready document the server marks non-retryable', () => {
    // `retryable` answers "can a failed attempt be retried". A ready document
    // has no failed attempt to retry, which is not the same question as "can
    // the index be rebuilt" — the server accepts a reprocess for it.
    renderInspector(
      buildDocument({ status: 'ready', readiness: 'graph_sparse', canRetry: false }),
      true,
    )

    const reprocessButton = screen.getByText('Reprocess').closest('button')
    expect(reprocessButton).not.toBeDisabled()
    expect(reprocessButton).not.toHaveAttribute('title')
  })

  it('does not offer retry for a non-retryable terminal document', () => {
    // A canceled attempt covers the superseded case; `retryable === false`
    // means the server will not accept a rerun, so the control stays off.
    renderInspector(buildDocument({ status: 'canceled', canRetry: false }), true)

    expect(screen.queryByRole('button', { name: 'Retry Processing' })).not.toBeInTheDocument()
  })

  it('does not offer reprocessing for a deleted ready document', () => {
    renderInspector(
      buildDocument({ documentState: 'deleted', status: 'ready', canRetry: true }),
      true,
    )
    expect(screen.queryByRole('button', { name: 'Reprocess' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Replace File' })).not.toBeInTheDocument()
  })

  it('opens replacement directly for a failed upload the server will not retry', async () => {
    const user = userEvent.setup()
    renderInspector(
      buildDocument({
        status: 'failed',
        readiness: 'failed',
        canRetry: false,
        failureCode: 'upload_extraction_failed',
      }),
      true,
    )

    expect(screen.queryByRole('button', { name: 'Retry Processing' })).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Replace File' }))
    expect(screen.getByRole('dialog', { name: 'Replace File' })).toBeVisible()
  })

  it('names and state-marks both document transitions', () => {
    const previous = buildDocument({ id: 'previous', fileName: 'previous.txt' })
    const available = buildNavigation({
      previous: { status: 'available', document: previous },
    })
    const view = renderInspector(
      buildDocument({ id: 'current', fileName: 'current.txt' }),
      false,
      vi.fn(),
      { navigation: available },
    )

    const previousButton = screen.getByRole('button', { name: 'Previous document: previous.txt' })
    expect(previousButton).not.toHaveAttribute('aria-disabled')
    expect(screen.getByRole('button', { name: 'No next document' })).toHaveAttribute(
      'aria-disabled',
      'true',
    )
    expect(screen.getByRole('group', { name: 'Document navigation' })).toBeInTheDocument()

    view.rerender(
      inspectorElement(buildDocument({ id: 'current', fileName: 'current.txt' }), false, vi.fn(), {
        navigation: buildNavigation({
          previous: { status: 'available', document: previous },
          next: { status: 'loading' },
          pending: 'next',
        }),
      }),
    )
    expect(screen.getByRole('button', { name: 'Previous document: previous.txt' })).toHaveAttribute(
      'aria-disabled',
      'true',
    )
    const nextButton = screen.getByRole('button', { name: 'Loading next document' })
    expect(nextButton).toHaveAttribute('aria-disabled', 'true')
    expect(nextButton).toHaveAttribute('aria-busy', 'true')
  })

  it('keeps a failed neighbor transition retryable', async () => {
    const user = userEvent.setup()
    const navigation = buildNavigation({
      next: { status: 'error' },
      error: 'Could not open the adjacent document.',
    })
    renderInspector(buildDocument({ id: 'current', fileName: 'current.txt' }), false, vi.fn(), {
      navigation,
    })
    expect(screen.getByRole('alert')).toHaveTextContent('Could not open the adjacent document.')
    const retry = screen.getByRole('button', { name: 'Try next document again' })
    expect(retry).not.toHaveAttribute('aria-disabled')
    await user.click(retry)
    expect(navigation.goToNext).toHaveBeenCalledOnce()
  })

  it('blocks starting a hint edit during a pending neighbor transition', () => {
    const navigation = buildNavigation({
      next: { status: 'loading' },
      pending: 'next',
    })
    renderInspector(
      {
        ...buildDocument({ id: 'current', fileName: 'current.txt' }),
        hintBase: { revisionId: 'revision-1', documentHint: 'old' },
      },
      true,
      vi.fn(),
      { navigation },
    )
    expect(screen.getByRole('button', { name: 'Edit hint' })).toBeDisabled()
  })

  it('cancels a pending neighbor transition when typing starts in an open clean hint editor', async () => {
    const user = userEvent.setup()
    const navigation = buildNavigation()
    const document = {
      ...buildDocument({ id: 'current', fileName: 'current.txt' }),
      hintBase: { revisionId: 'revision-1', documentHint: 'old' },
    }
    const view = renderInspector(document, true, vi.fn(), { navigation })
    await user.click(screen.getByRole('button', { name: 'Edit hint' }))
    const field = screen.getByRole('textbox', { name: /Assistant hint/ })
    expect(field).toHaveValue('old')

    view.rerender(
      inspectorElement(document, true, vi.fn(), {
        navigation: {
          ...navigation,
          next: { status: 'loading' },
          pending: 'next',
        },
      }),
    )
    await user.type(field, ' draft')
    expect(navigation.cancelPending).toHaveBeenCalledOnce()
    expect(field).toHaveValue('old draft')
  })

  it('blocks opening record modals for the old record during a pending neighbor transition', () => {
    const navigation = buildNavigation({
      next: { status: 'loading' },
      pending: 'next',
    })
    renderInspector(
      buildDocument({
        id: 'current',
        fileName: 'current.txt',
        status: 'ready',
        readiness: 'graph_ready',
      }),
      true,
      vi.fn(),
      { canDelete: true, navigation },
    )
    expect(screen.getByText('Replace File').closest('button')).toBeDisabled()
    expect(screen.getByText('View Document').closest('button')).toBeDisabled()
    expect(screen.getByText('Delete').closest('button')).toBeDisabled()
    expect(screen.getByText('View in Graph').closest('button')).toBeDisabled()
  })

  it('ignores a late close callback from a replaced document session', () => {
    const closes: Record<string, () => void> = {}
    hooks.useDocumentInspectorController.mockImplementation((input) => {
      closes[input.document.id] = input.onClose
      return {
        download: vi.fn(),
        isCommandPending: () => false,
        retry: vi.fn(),
      }
    })
    const onClose = vi.fn()
    const view = renderInspector(buildDocument({ id: 'doc-a' }), false, onClose)
    view.rerender(inspectorElement(buildDocument({ id: 'doc-b' }), false, onClose))
    expect(closes['doc-a']).toBeTypeOf('function')
    expect(closes['doc-b']).toBeTypeOf('function')
    act(() => closes['doc-a']!())
    expect(onClose).not.toHaveBeenCalled()
    act(() => closes['doc-b']!())
    expect(onClose).toHaveBeenCalledOnce()
  })

  it('keeps the active tab and navigation focus when moving to the next document', async () => {
    const user = userEvent.setup()
    hooks.useDocumentInspectorController.mockReturnValue({
      download: vi.fn(),
      errorMessage: (_error: unknown, fallback: string) => fallback,
      isCommandPending: () => false,
      operationErrors: {},
      retry: vi.fn(),
      revisions: { data: [], error: null, isLoading: false },
    })
    const next = buildDocument({ id: 'next-document', fileName: 'next.txt' })
    const navigation = buildNavigation({
      next: { status: 'available', document: next },
    })
    const view = renderInspector(
      buildDocument({ id: 'current-document', fileName: 'current.txt' }),
      false,
      vi.fn(),
      { navigation },
    )
    await user.click(screen.getByRole('tab', { name: 'Revisions' }))
    expect(screen.getByRole('tab', { name: 'Revisions' })).toHaveAttribute('aria-selected', 'true')

    await user.click(screen.getByRole('button', { name: 'Next document: next.txt' }))
    expect(navigation.goToNext).toHaveBeenCalledOnce()

    view.rerender(inspectorElement(next, false, vi.fn(), { navigation }))
    expect(screen.getByRole('tab', { name: 'Revisions' })).toHaveAttribute('aria-selected', 'true')
    expect(globalThis.document.activeElement).toHaveAttribute('data-inspector-nav', 'next')
  })

  it('protects an unsaved hint draft before moving to a neighbor', async () => {
    const user = userEvent.setup()
    const next = buildDocument({ id: 'next-document', fileName: 'next.txt' })
    const navigation = buildNavigation({
      next: { status: 'available', document: next },
    })
    const current = {
      ...buildDocument({ id: 'current-document', fileName: 'current.txt' }),
      hintBase: { revisionId: 'revision-1', documentHint: 'original hint' },
    }
    renderInspector(current, true, vi.fn(), { navigation })
    await user.click(screen.getByRole('button', { name: 'Edit hint' }))
    const draft = screen.getByRole('textbox', { name: /Assistant hint/ })
    await user.type(draft, ' changed')
    await user.click(screen.getByRole('button', { name: 'Next document: next.txt' }))

    const dialog = screen.getByRole('dialog', { name: 'Unsaved changes' })
    expect(dialog).toHaveAccessibleDescription('Your changes to this document will be lost.')
    expect(navigation.goToNext).not.toHaveBeenCalled()
    await user.click(within(dialog).getByRole('button', { name: 'Close without saving' }))
    expect(navigation.goToNext).toHaveBeenCalledOnce()
    expect(screen.queryByRole('textbox', { name: /Assistant hint/ })).not.toBeInTheDocument()
  })

  it('returns focus to the row of the document shown when closing', async () => {
    const focusDocumentRow = vi.fn(() => true)
    const onClose = vi.fn()
    const navigation = buildNavigation()
    const view = renderInspector(buildDocument({ id: 'first' }), false, onClose, {
      focusDocumentRow,
      navigation,
    })
    const opener = globalThis.document.createElement('button')
    globalThis.document.body.append(opener)
    opener.focus()

    view.rerender(
      inspectorElement(buildDocument({ id: 'second', fileName: 'second.txt' }), false, onClose, {
        focusDocumentRow,
        navigation,
      }),
    )
    await userEvent.setup().keyboard('{Escape}')
    expect(focusDocumentRow).toHaveBeenCalledWith('second')
    expect(onClose).toHaveBeenCalledOnce()
    opener.remove()
  })

  it('returns focus to the current row after the narrow drawer closes', async () => {
    vi.spyOn(window, 'matchMedia').mockImplementation(
      (query) =>
        ({
          matches: query === '(width < 1280px)',
          media: query,
          onchange: null,
          addListener: () => undefined,
          removeListener: () => undefined,
          addEventListener: () => undefined,
          removeEventListener: () => undefined,
          dispatchEvent: () => false,
        }) as MediaQueryList,
    )
    const row = globalThis.document.createElement('button')
    globalThis.document.body.append(row)
    const focusDocumentRow = vi.fn(() => {
      row.focus()
      return true
    })
    const onClose = vi.fn()
    const view = renderInspector(
      buildDocument({ id: 'document-a', fileName: 'a.txt' }),
      false,
      onClose,
      { focusDocumentRow },
    )
    await userEvent.setup().keyboard('{Escape}')
    expect(onClose).toHaveBeenCalledOnce()
    view.unmount()
    expect(row).toHaveFocus()
    expect(focusDocumentRow).toHaveBeenCalledWith('document-a')
    row.remove()
  })
})
