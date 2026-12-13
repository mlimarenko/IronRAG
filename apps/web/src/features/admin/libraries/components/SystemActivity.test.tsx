import { render, screen, within } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { IngestActivityResponse } from '@/shared/api/generated'
import { SystemActivity } from './SystemActivity'

const mocks = vi.hoisted(() => {
  const translations: Record<string, string> = {
    'admin.activity.title': 'Сейчас в системе',
    'admin.activity.allQueue': 'Вся очередь',
    'admin.activity.openQueue': 'Открыть очередь библиотеки {{name}}',
    'admin.activity.runningCount': '{{value}} в работе',
    'admin.activity.queuedCount': '{{value}} в очереди',
    'admin.activity.pausedCount': '{{value}} на паузе',
    'admin.activity.queueBar':
      'Очередь: {{running}} в работе, {{queued}} ждут, {{paused}} на паузе',
    'admin.activity.completed': 'готово за 15 мин',
    'admin.activity.failed': 'ошибки',
    'admin.activity.average': 'среднее',
    'admin.activity.oldestWait': 'старейший ждёт',
    'admin.activity.stale': 'данные могли устареть',
    'admin.activity.updated': 'обновлено в {{time}}',
    'admin.activity.emptyTitle': 'Очередь пуста',
    'admin.activity.emptyBody': 'За 15 минут: готово {{completed}}, ошибок {{failed}}.',
    'admin.activity.loading': 'Смотрим, чем занята система…',
    'admin.activity.error': 'Не удалось получить телеметрию',
    'admin.activity.retry': 'Повторить',
    'admin.activity.moreLibraries': 'ещё {{value}}',
    'admin.activity.stages.graph': 'Граф',
    'admin.activity.stages.text': 'Текст',
    'admin.activity.stages.vectors': 'Векторы',
    'admin.activity.stages.facts': 'Факты',
    'admin.activity.stages.finalizing': 'Финализация',
    'admin.activity.stages.other': 'Другое',
  }
  return {
    activity: {
      data: undefined as IngestActivityResponse | undefined,
      isError: false,
      isLoading: false,
      refetch: vi.fn(),
    },
    locale: 'ru',
    t: vi.fn((key: string, options?: Record<string, unknown>) => {
      const template = translations[key] ?? key
      return template.replace(/\{\{(\w+)\}\}/g, (_, name: string) => String(options?.[name] ?? ''))
    }),
  }
})

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ i18n: { language: mocks.locale }, t: mocks.t }),
}))

vi.mock('@/features/admin/libraries/api/useIngestActivity', () => ({
  useIngestActivity: () => mocks.activity,
}))

function busyActivity(): IngestActivityResponse {
  return {
    generatedAt: '2026-12-07T01:20:00Z',
    running: 11,
    queued: 333,
    paused: 4,
    oldestQueuedSeconds: 723,
    completedLast15Minutes: 128,
    failedLast15Minutes: 4,
    averageSecondsLast15Minutes: 134,
    stages: [
      { stage: 'extract_graph', count: 6 },
      { stage: 'chunk_content', count: 3 },
      { stage: 'embed_chunk', count: 2 },
    ],
    libraries: [
      {
        libraryId: 'library-ops',
        libraryName: 'OPS',
        running: 6,
        queued: 195,
        paused: 0,
        stages: [{ stage: 'extract_graph', count: 6 }],
      },
      {
        libraryId: 'library-misc',
        libraryName: 'Прочее',
        running: 3,
        queued: 111,
        paused: 0,
        stages: [{ stage: 'chunk_content', count: 3 }],
      },
      {
        libraryId: 'library-artix',
        libraryName: 'Artix',
        running: 1,
        queued: 27,
        paused: 4,
        stages: [{ stage: 'embed_chunk', count: 1 }],
      },
      {
        libraryId: 'library-extra',
        libraryName: 'Piping',
        running: 1,
        queued: 0,
        paused: 0,
        stages: [],
      },
    ],
  }
}

function renderActivity() {
  return render(
    <MemoryRouter>
      <SystemActivity />
    </MemoryRouter>,
  )
}

describe('SystemActivity', () => {
  beforeEach(() => {
    mocks.activity.data = busyActivity()
    mocks.activity.isError = false
    mocks.activity.isLoading = false
    mocks.activity.refetch.mockClear()
  })

  it('shows what is running, what waits and where', () => {
    renderActivity()

    expect(screen.getByRole('heading', { name: 'Сейчас в системе' })).toBeInTheDocument()
    expect(screen.getByText('11 в работе')).toBeInTheDocument()
    expect(screen.getByText('333 в очереди')).toBeInTheDocument()
    expect(screen.getByText('4 на паузе')).toBeInTheDocument()
    expect(screen.getByRole('img', { name: /Очередь: 11 в работе/ })).toBeInTheDocument()
    expect(screen.getAllByText('Граф').length).toBeGreaterThan(0)
    expect(screen.getAllByText('6').length).toBeGreaterThan(0)
    expect(screen.getAllByText('Текст').length).toBeGreaterThan(0)
    expect(screen.getAllByText('Векторы').length).toBeGreaterThan(0)
    expect(screen.getByRole('link', { name: 'Открыть очередь библиотеки OPS' })).toHaveAttribute(
      'href',
      '/admin/queue?libraryId=library-ops',
    )
    // Only the three busiest libraries are visible; the fourth folds into a
    // quiet count that links to the full queue.
    expect(screen.queryByText('Piping')).not.toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'ещё 1' })).toHaveAttribute('href', '/admin/queue')
  })

  it('shows and announces paused work in the library row without zero counters', () => {
    mocks.activity.data = {
      ...busyActivity(),
      running: 0,
      queued: 0,
      oldestQueuedSeconds: null,
      stages: [],
      libraries: [
        {
          libraryId: 'library-artix',
          libraryName: 'Artix',
          running: 0,
          queued: 0,
          paused: 4,
          stages: [],
        },
      ],
    }

    renderActivity()

    const library = screen.getByRole('link', { name: 'Открыть очередь библиотеки Artix' })
    expect(within(library).getByText('4 на паузе', { exact: true })).toBeVisible()
    expect(library).toHaveAccessibleDescription('4 на паузе')
  })

  it('states a clear queue without inventing zeros about running work', () => {
    mocks.activity.data = {
      ...busyActivity(),
      running: 0,
      queued: 0,
      paused: 0,
      oldestQueuedSeconds: null,
      averageSecondsLast15Minutes: null,
      stages: [],
      libraries: [],
    }

    renderActivity()

    expect(screen.getByText('Очередь пуста')).toBeInTheDocument()
    expect(screen.queryByText(/в работе/)).not.toBeInTheDocument()
  })

  it('offers a retry when telemetry never loaded', () => {
    mocks.activity.data = undefined
    mocks.activity.isError = true

    renderActivity()

    expect(screen.getByText('Не удалось получить телеметрию')).toBeInTheDocument()
    screen.getByRole('button', { name: 'Повторить' }).click()
    expect(mocks.activity.refetch).toHaveBeenCalledTimes(1)
  })

  it('marks carried-over numbers as possibly stale after a failed poll', () => {
    mocks.activity.isError = true

    renderActivity()

    expect(screen.getByText('данные могли устареть')).toBeInTheDocument()
    expect(screen.getByText('11 в работе')).toBeInTheDocument()
  })
})
