import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { fireEvent, render, screen } from '@testing-library/react'
import i18n from 'i18next'
import type { ReactNode } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { LlmContextDebugResponse } from '@/shared/api/query'

import { DebugPanel } from './DebugPanel'

const mocks = vi.hoisted(() => ({
  getExecution: vi.fn(),
}))

vi.mock('@/shared/api', () => ({
  queries: {
    getQueryExecutionOptions: ({ path }: { path: { executionId: string } }) => ({
      queryFn: () => mocks.getExecution(path.executionId),
      queryKey: ['assistant-execution', path.executionId],
    }),
  },
}))

function renderDebugPanel({
  executionId = null,
  context = null,
}: {
  executionId?: string | null
  context?: LlmContextDebugResponse | null
} = {}) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  })

  function Wrapper({ children }: Readonly<{ children: ReactNode }>) {
    return <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
  }

  return render(
    <DebugPanel
      context={context}
      contextError={null}
      contextLoading={false}
      evidence={null}
      executionId={executionId}
    />,
    { wrapper: Wrapper },
  )
}

function capturedContext(
  overrides: Partial<LlmContextDebugResponse> = {},
): LlmContextDebugResponse {
  return {
    capturedAt: '2026-01-01T00:00:00Z',
    executionId: 'execution-1',
    iterations: [
      {
        childQueryExecutionIds: [],
        childRuntimeExecutionIds: [],
        iteration: 1,
        modelName: 'model-1',
        providerKind: 'openai',
        requestMessages: [
          { content: 'Captured system instruction', role: 'system' },
          { content: 'What is indexed?', role: 'user' },
        ],
        responseToolCalls: [],
        usage: null,
      },
    ],
    libraryId: 'library-1',
    question: 'What is indexed?',
    spans: [],
    totalIterations: 1,
    ...overrides,
  }
}

describe('DebugPanel', () => {
  beforeEach(async () => {
    vi.clearAllMocks()
    await i18n.changeLanguage('ru')
    i18n.addResource(
      'ru',
      'translation',
      'assistant.runtimeStageLabels.extract_graph',
      'Извлечение графа',
    )
    mocks.getExecution.mockResolvedValue({ runtimeStageSummaries: [] })
  })

  it('shows one stacked empty state when no execution is selected', () => {
    const { container } = renderDebugPanel()

    expect(container.querySelector('.state-card--stacked .lucide-inbox')).not.toBeNull()
    expect(screen.queryByText(/Телеметрия этапов не записана/)).not.toBeInTheDocument()
    expect(screen.getAllByText('Нет выбранного выполнения')).toHaveLength(1)
  })

  it('uses the localized runtime stage instead of the backend enum label', async () => {
    mocks.getExecution.mockResolvedValue({
      runtimeStageSummaries: [
        { durationMs: 240, stageKind: 'extract_graph', stageLabel: 'Graph extraction' },
      ],
    })

    renderDebugPanel({ executionId: 'execution-1' })

    expect(await screen.findByText('Извлечение графа')).toBeInTheDocument()
    expect(screen.queryByText('Graph extraction')).not.toBeInTheDocument()
  })

  it('distinguishes a failed request from a missing recording and retries it', async () => {
    mocks.getExecution.mockRejectedValueOnce(new Error('internal detail'))
    renderDebugPanel({ executionId: 'execution-1' })
    const alert = await screen.findByRole('alert')
    expect(alert).toHaveTextContent('Не удалось загрузить сведения о запросе.')
    expect(alert).not.toHaveTextContent('internal detail')
    fireEvent.click(screen.getByRole('button', { name: 'Повторить' }))
    expect(await screen.findByText(/Телеметрия этапов не записана/)).toBeVisible()
  })

  it('shows only the system prompt captured in the execution snapshot', async () => {
    renderDebugPanel({ context: capturedContext(), executionId: 'execution-1' })

    fireEvent.click(screen.getByRole('button', { name: 'Контекст' }))

    expect(await screen.findByText('Captured system instruction')).toBeInTheDocument()
    expect(screen.getAllByText('Системный промпт')).toHaveLength(1)
  })

  it('reports missing context instead of presenting a current prompt as captured', async () => {
    renderDebugPanel({ executionId: 'execution-1' })

    fireEvent.click(screen.getByRole('button', { name: 'Контекст' }))

    expect(
      await screen.findByText('Контекст LLM для этого выполнения не записан.'),
    ).toBeInTheDocument()
    expect(screen.queryByText('Системный промпт')).not.toBeInTheDocument()
  })
})
