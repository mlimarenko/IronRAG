import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { chooseOption } from '@/shared/test/chooseOption'
import { MemoryRouter } from 'react-router-dom'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { AdminLibraryRow } from '@/features/admin/libraries/model/librariesAdapter'
import { LibraryInspector } from './LibraryInspector'

const mocks = vi.hoisted(() => {
  const translations: Record<string, string> = {
    'admin.enumLabels.libraryLifecycle.active': 'Активна',
    'admin.enumLabels.libraryLifecycle.archived': 'В архиве',
    'admin.libraries.activeLifecycle': 'Активные',
    'admin.libraries.health.failedDocuments': 'Документы с ошибками',
    'admin.libraries.health.lastSuccessfulSync': 'Последняя синхронизация',
    'admin.libraries.health.pendingJobs': 'Активные задачи',
    'admin.libraries.health.statusHealthy': 'Исправно',
    'admin.libraries.health.statusUnknown': 'Неизвестно',
    'admin.libraries.health.title': 'Состояние коннекторов и загрузки',
    'admin.libraries.settings.archivedLifecycle': 'В архиве',
    'admin.libraries.settings.lifecycle': 'Жизненный цикл',
    'admin.libraries.settings.visionRequired': 'Для OCR изображений нужен Vision',
    'nav.configureBindings': 'Настроить привязки',
    'admin.libraries.snapshot.connectorId': 'ID коннектора',
    'common.notAvailable': 'Нет данных',
  }

  return {
    inspectorQueries: {
      completedJobs: { data: { items: [] }, isError: false, isLoading: false },
      failedJobs: { data: { items: [] }, isError: false, isLoading: false },
      library: {
        isFetchedAfterMount: true,
        refetch: vi.fn(),
        data: {
          description: null,
          displayName: 'Библиотека',
          extractionPrompt: null,
          id: 'library-1',
          includeDocumentHintInMcpAnswers: true,
          ingestionReadiness: { missingBindingPurposes: [], ready: true },
          lifecycleState: 'active',
          recognitionPolicy: { rasterImageEngine: 'vision' },
          retrievalConfig: { lexical: { textSearchConfig: 'russian' } },
          runtimeReadiness: { missingBindingPurposes: [] },
          slug: 'library',
          webIngestPolicy: {
            crawlFilter: { allowPatterns: [], blockPatterns: [] },
            materializationFilter: { allowPatterns: [], blockPatterns: [] },
          },
          workspaceId: 'workspace-1',
        },
        isError: false,
        isLoading: false,
      },
      queue: { data: { summary: { total: 0 } }, isError: false, isLoading: false },
      retrieval: {
        isFetchedAfterMount: true,
        refetch: vi.fn(),
        data: { lexical: { textSearchConfig: 'russian' } },
        isError: false,
        isLoading: false,
      },
      state: {
        data: { state: { degradedState: 'healthy', failedDocumentCount: 0 } },
        isError: false,
        isLoading: false,
      },
    },
    locale: 'ru',
    t: vi.fn((key: string, options?: { defaultValue?: string }) => {
      return translations[key] ?? options?.defaultValue ?? key
    }),
  }
})

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ i18n: { language: mocks.locale }, t: mocks.t }),
}))

vi.mock('@/features/admin/libraries/api/useLibrariesAdmin', () => ({
  useLibraryInspectorQueries: () => mocks.inspectorQueries,
}))

const row: AdminLibraryRow = {
  documentCount: 0,
  queuedJobCount: 0,
  costSummary: null,
  displayName: 'Библиотека',
  id: 'library-1',
  includeDocumentHintInMcpAnswers: true,
  lifecycleState: 'active',
  readiness: { missingBindingPurposes: [], ready: true },
  slug: 'library',
  workspace: { displayName: 'Пространство', id: 'workspace-1', slug: 'workspace' },
}

function Inspector() {
  return (
    <LibraryInspector
      row={row}
      saving={false}
      deletingId={null}
      onClose={vi.fn()}
      onOpenDocuments={vi.fn(async () => undefined)}
      onBackup={vi.fn()}
      onRestore={vi.fn()}
      onDelete={vi.fn(async () => undefined)}
      onSave={vi.fn(async () => undefined)}
    />
  )
}

function renderInspector() {
  return render(<Inspector />, { wrapper: MemoryRouter })
}

describe('LibraryInspector', () => {
  beforeEach(() => {
    mocks.inspectorQueries.state.data.state.degradedState = 'healthy'
    mocks.inspectorQueries.queue.data = { summary: { total: 0 } }
    mocks.inspectorQueries.library.isFetchedAfterMount = true
    mocks.inspectorQueries.retrieval.isError = false
    mocks.t.mockClear()
  })

  it('keeps the pending-jobs counter readable when the queue payload has no summary', () => {
    // A partial server body must degrade to the not-available value instead of
    // taking the screen down: the summary used to be read straight off the
    // response.
    mocks.inspectorQueries.queue.data = {} as (typeof mocks.inspectorQueries.queue)['data']

    renderInspector()

    const pending = screen.getByText('Активные задачи').closest('div')
    expect(within(pending as HTMLElement).getByText('Нет данных')).toBeInTheDocument()
  })

  it('does not edit cached settings before a fresh read or after a failure', async () => {
    const user = userEvent.setup()
    const { library, retrieval } = mocks.inspectorQueries
    library.isFetchedAfterMount = false
    const view = renderInspector()
    expect(screen.getByRole('status')).toBeVisible()
    expect(screen.queryByRole('combobox')).toBeNull()
    expect(screen.getByRole('button', { name: 'common.save' })).toBeDisabled()
    view.unmount()
    library.isFetchedAfterMount = true
    retrieval.isError = true
    renderInspector()
    expect(screen.getByRole('alert')).toHaveTextContent('admin.libraries.settings.loadFailed')
    expect(screen.queryByRole('combobox')).toBeNull()
    expect(screen.getByRole('button', { name: 'common.save' })).toBeDisabled()
    await user.click(screen.getByRole('button', { name: 'common.tryAgain' }))
    expect(library.refetch).toHaveBeenCalledOnce()
    expect(retrieval.refetch).toHaveBeenCalledOnce()
  })

  it('shows localized labels for settings enums instead of raw wire values', async () => {
    const user = userEvent.setup()
    renderInspector()

    const lifecycle = screen.getByRole('combobox', { name: 'Жизненный цикл' })

    expect(lifecycle).toHaveTextContent('Активна')
    await chooseOption(user, lifecycle, 'В архиве')
    expect(lifecycle).toHaveTextContent('В архиве')
    expect(screen.queryByRole('option', { name: 'naive' })).not.toBeInTheDocument()
    expect(screen.getByText('Для OCR изображений нужен Vision')).toBeInTheDocument()
    expect(screen.queryByRole('option', { name: 'Xberg' })).not.toBeInTheDocument()
  })

  it('compares edited values, not the policy object from an earlier read', async () => {
    const user = userEvent.setup()
    const { library } = mocks.inspectorQueries
    const view = renderInspector()
    const name = screen.getByDisplayValue(library.data.displayName)
    const save = screen.getByRole('button', { name: 'common.save' })
    await user.type(name, ' A')
    library.data = structuredClone(library.data)
    view.rerender(<Inspector />)
    expect(name).toHaveValue('Библиотека A')
    expect(save).toBeEnabled()
    await user.keyboard('{Backspace}{Backspace}')
    expect(save).toBeDisabled()
    const saved = library.data
    library.data = { ...saved, displayName: 'После обновления' }
    view.rerender(<Inspector />)
    expect(name).toHaveValue('После обновления')
    library.data = saved
    await user.keyboard('{Escape}')
    expect(screen.queryByRole('dialog', { name: 'common.unsaved' })).toBeNull()
  })

  it('links to this library once instead of repeating the same action under Vision', () => {
    renderInspector()
    expect(screen.getByRole('link', { name: 'Настроить привязки' })).toHaveAttribute(
      'href',
      '/admin/ai?scope=library&lib=library-1',
    )
    expect(screen.queryByRole('button', { name: /Настроить привязку/ })).toBeNull()
  })

  it('humanizes an unknown health state instead of hiding it behind a generic label', () => {
    mocks.inspectorQueries.state.data.state.degradedState = 'canonical_pipeline_failed'

    renderInspector()

    expect(screen.getByText('Canonical pipeline failed')).toBeInTheDocument()
    expect(screen.queryByText('Неизвестно')).not.toBeInTheDocument()
  })

  it('collapses inspector grids below the medium breakpoint', () => {
    renderInspector()

    expect(document.querySelector('.library-inspector-grid')).toHaveClass('max-md:grid-cols-1!')
    expect(document.querySelector('.connector-health dl')).toHaveClass('max-md:grid-cols-1!')
  })
})
