import { act, render, screen, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import i18n from '@/shared/i18n'

import type { AssistantMessage } from '@/shared/types'
import type {
  AssistantAnswerDisposition,
  AssistantEvidenceBundle,
  AssistantVerificationState,
  SemanticVerificationReport,
} from '@/shared/api/generated'
import { mapAssistantTurnToEvidence } from './model/assistantAdapter'
import { MessageBubble } from './MessageBubble'

vi.mock('@/shared/contexts/app-context', () => ({
  useApp: () => ({ locale: 'en' }),
}))

/**
 * An answer a grounded assistant actually produces: a GFM table. Without the
 * GFM plugin the pipes reach the screen as literal text, so the operator reads
 * `| Этап | … |` instead of a table.
 */
const TABLE_ANSWER = ['| Этап | Результат |', '| --- | --- |', '| Разбор | Готово |'].join('\n')

function assistantMessage(content: string): AssistantMessage {
  return {
    id: 'message-1',
    role: 'assistant',
    content,
    timestamp: '2026-01-01T10:00:00Z',
  }
}

function renderBubble(content: string) {
  return render(
    <MessageBubble
      message={assistantMessage(content)}
      sourceCount={0}
      onClarify={vi.fn()}
      onSources={vi.fn()}
    />,
  )
}

function renderVerification(
  disposition: AssistantAnswerDisposition | undefined,
  state: AssistantVerificationState,
) {
  const transport: AssistantEvidenceBundle = {
    ...(disposition ? { answerDisposition: disposition } : {}),
    chunkReferences: [],
    preparedSegmentReferences: [],
    documentWindowReferences: [],
    technicalFactReferences: [],
    entityReferences: [],
    relationReferences: [],
    runtimeStageSummaries: [],
    clarification: { required: false, question: null, answerCandidates: [] },
    runtimeSummary: {
      runtimeExecutionId: '4b2b7789-749e-4103-8175-f92b2a4380e5',
      acceptedAt: '2026-11-28T10:00:00.000Z',
      lifecycleState: 'completed',
      parallelActionLimit: 1,
      turnBudget: 1,
      turnCount: 1,
      policySummary: { allowCount: 0, rejectCount: 0, terminateCount: 0, recentDecisions: [] },
    },
    verificationState: state,
    verificationWarnings: [
      { code: 'insufficient_evidence', message: 'Measurement date is missing.' },
    ],
  }
  const evidence = mapAssistantTurnToEvidence(transport)
  const message = { ...assistantMessage('The measurement is recorded.'), evidence }
  const view = render(
    <MessageBubble message={message} sourceCount={0} onClarify={vi.fn()} onSources={vi.fn()} />,
  )
  return { ui: within(view.getByRole('article')), evidence }
}

function notRunReport(): SemanticVerificationReport {
  return {
    answerUnits: [],
    checkedAnswerSha256: 'a'.repeat(64),
    elapsedMs: 8,
    evidenceManifestSha256: 'b'.repeat(64),
    outcome: { status: 'not_run', reason: 'no_evidence' },
    protocolVersion: 1,
    providerCallId: null,
    questionSha256: 'c'.repeat(64),
    sources: [],
    visibleAnswerSha256: 'a'.repeat(64),
  }
}

function answerWithReport(): AssistantMessage {
  const evidence = mapAssistantTurnToEvidence({
    chunkReferences: [],
    clarification: { required: false, question: null, answerCandidates: [] },
    entityReferences: [],
    preparedSegmentReferences: [],
    documentWindowReferences: [],
    relationReferences: [],
    runtimeStageSummaries: [],
    runtimeSummary: {},
    semanticVerification: notRunReport(),
    technicalFactReferences: [],
    verificationState: 'verified',
    verificationWarnings: [],
  } as unknown as AssistantEvidenceBundle)
  return { ...assistantMessage('No supporting records were found.'), evidence }
}

describe('MessageBubble verification badge', () => {
  it('limits a verified absence to the checked document', () => {
    const message = answerWithReport()
    const evidence = message.evidence!
    evidence.verificationState = 'verified'
    evidence.answerDisposition = 'factual_ready'
    evidence.semanticVerification!.outcome = {
      status: 'completed',
      assessment: {
        claimSupport: 'supported',
        completeness: 'complete',
        responseClassification: 'factual_answer',
        missingCaveats: [],
        units: [{ unitId: '1', support: 'supported', assertsDocumentAbsence: true, evidence: [] }],
      },
    }
    render(
      <MessageBubble message={message} sourceCount={1} onClarify={vi.fn()} onSources={vi.fn()} />,
    )
    expect(screen.getByText(i18n.t('assistant.documentBound'))).toBeVisible()
    expect(screen.queryByText(i18n.t('assistant.verified'))).toBeNull()
  })

  it.each(['non_terminal', 'safe_fallback', 'clarification', undefined] as const)(
    'does not show a positive verdict for disposition %s',
    (disposition) => {
      const { ui, evidence } = renderVerification(disposition, 'verified')
      expect(ui.queryByText(i18n.t('assistant.verified'), { exact: true })).not.toBeInTheDocument()
      expect(ui.getByText('The measurement is recorded.')).toBeVisible()
      expect(ui.getByText(i18n.t('assistant.checkEvidence'))).toBeVisible()
      expect(evidence.verificationState).toBe('verified')
    },
  )

  it('shows the positive verdict for a factual-ready verified answer', () => {
    const { ui } = renderVerification('factual_ready', 'verified')
    expect(ui.getByText(i18n.t('assistant.verified'), { exact: true })).toBeVisible()
  })

  it.each([
    ['partially_supported', 'assistant.partiallySupported'],
    ['conflicting', 'assistant.conflictingEvidence'],
    ['insufficient_evidence', 'assistant.insufficientEvidence'],
    ['failed', 'assistant.verificationFailed'],
  ] as const)('retains the %s verdict', (state, label) => {
    const { ui } = renderVerification('non_terminal', state)
    expect(ui.getByText(i18n.t(label), { exact: true })).toBeVisible()
    expect(ui.queryByText('Measurement date is missing.')).toBeNull()
  })
})

describe('MessageBubble assessment action', () => {
  it('opens the assessment when the saved answer has no reference rows', () => {
    const onSources = vi.fn()
    render(
      <MessageBubble
        message={answerWithReport()}
        sourceCount={0}
        onClarify={vi.fn()}
        onSources={onSources}
      />,
    )

    expect(screen.queryByText(/Show 0 sources/)).toBeNull()
    screen.getByRole('button', { name: 'Show answer assessment' }).click()
    expect(onSources).toHaveBeenCalledTimes(1)
  })

  it('keeps the counted sources action when the answer has rows', () => {
    render(
      <MessageBubble
        message={answerWithReport()}
        sourceCount={3}
        onClarify={vi.fn()}
        onSources={vi.fn()}
      />,
    )

    expect(screen.getByRole('button', { name: 'Show 3 sources' })).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Show answer assessment' })).toBeNull()
  })

  it('offers no drawer action when there are neither rows nor a report', () => {
    renderBubble('Plain answer without citations.')

    expect(screen.queryByRole('button', { name: /source/i })).toBeNull()
    expect(screen.queryByRole('button', { name: /assessment/i })).toBeNull()
  })
})

describe('MessageBubble markdown', () => {
  it('renders a GFM table as a real table instead of raw pipes', () => {
    const { container } = renderBubble(TABLE_ANSWER)

    const table = screen.getByRole('table')
    expect(
      within(table)
        .getAllByRole('columnheader')
        .map((cell) => cell.textContent),
    ).toEqual(['Этап', 'Результат'])
    expect(
      within(table)
        .getAllByRole('cell')
        .map((cell) => cell.textContent),
    ).toEqual(['Разбор', 'Готово'])
    expect(container.textContent).not.toContain('|')
  })

  it('shows the caption text instead of a broken image for a Wiki-relative path', () => {
    const { container } = renderBubble('![Схема стенда](images/stand.png)')

    expect(container.querySelector('img')).toBeNull()
    expect(screen.getByText('Схема стенда')).toBeVisible()
    expect(container.textContent).not.toContain('images/stand.png')
  })

  it('shows the caption text instead of loading an absolute image URL', () => {
    const { container } = renderBubble('![Пример](https://wiki.example.test/example.png)')

    expect(container.querySelector('img')).toBeNull()
    expect(screen.getByText('Пример')).toBeVisible()
    expect(container.textContent).not.toContain('wiki.example.test')
  })

  it('drops an image reference that carries no caption text', () => {
    const { container } = renderBubble('![](images/stand.png)')

    expect(container.querySelector('img')).toBeNull()
    expect(container.querySelector('.message-text')?.textContent).toBe('')
  })
})

describe('MessageBubble failed turn', () => {
  it('keeps a single alert surface and offers retry inside it', () => {
    const onRetry = vi.fn()
    render(
      <MessageBubble
        isError
        message={assistantMessage('Извините, ассистент не смог выполнить запрос.')}
        sourceCount={0}
        onClarify={vi.fn()}
        onSources={vi.fn()}
        onRetry={onRetry}
      />,
    )

    const alerts = screen.getAllByRole('alert')
    expect(alerts).toHaveLength(1)
    const retry = within(alerts[0] as HTMLElement).getByRole('button', {
      name: i18n.t('assistant.retryAction'),
    })
    retry.click()
    expect(onRetry).toHaveBeenCalledTimes(1)
  })

  it('does not invent a retry control without a handler', () => {
    renderBubble('Извините, ассистент не смог выполнить запрос.')

    expect(screen.queryByRole('button', { name: i18n.t('assistant.retryAction') })).toBeNull()
  })

  it.each([
    ['query_provider_admission_refused', 'assistant.modelAccessNotAllowed'],
    ['query_answer_unverified', 'assistant.answerUnverified'],
    ['query_agent_loop_failed', 'assistant.serverFailure'],
  ])('shows one translated alert for %s and no answer actions', (code, messageKey) => {
    const { container } = render(
      <MessageBubble
        message={{
          ...assistantMessage(''),
          executionId: 'failed-execution',
          failureCode: code,
        }}
        sourceCount={0}
        onClarify={vi.fn()}
        onSources={vi.fn()}
      />,
    )

    const alert = screen.getByRole('alert')
    expect(alert.textContent).toContain(i18n.t(messageKey))
    expect(container.textContent).not.toContain(code)
    expect(screen.queryByRole('button', { name: i18n.t('assistant.copyMessage') })).toBeNull()
    expect(screen.queryByRole('button', { name: i18n.t('assistant.retryAction') })).toBeNull()
  })

  it('tells a Russian reader the answer could not be confirmed against the sources', async () => {
    await i18n.changeLanguage('ru')
    try {
      render(
        <MessageBubble
          message={{
            ...assistantMessage(''),
            executionId: 'failed-execution',
            failureCode: 'query_answer_unverified',
          }}
          sourceCount={0}
          onClarify={vi.fn()}
          onSources={vi.fn()}
        />,
      )

      expect(screen.getByRole('alert')).toHaveTextContent(
        'Не удалось подтвердить ответ по доступным источникам.',
      )
    } finally {
      await act(() => i18n.changeLanguage('en'))
    }
  })
})

it('announces one progress status without putting tool details in the transcript', () => {
  render(
    <MessageBubble
      message={{
        ...assistantMessage(''),
        pending: true,
        activityEvents: [
          { type: 'tool_call_started', tool_name: 'synthetic_internal_tool' },
          { type: 'persisting' },
        ],
      }}
      sourceCount={0}
      onClarify={vi.fn()}
      onSources={vi.fn()}
    />,
  )
  expect(screen.getByRole('status')).toHaveTextContent(i18n.t('assistant.saving'))
  expect(screen.queryByText('synthetic_internal_tool')).toBeNull()
})

function shownSeconds(): number {
  const status = screen.getByRole('status')
  const elapsed = status.parentElement?.querySelector('span[aria-hidden="true"]')
  const match = /(\d+) s/.exec(elapsed?.textContent ?? '')
  if (!match) throw new Error(`no elapsed seconds in ${elapsed?.textContent ?? ''}`)
  return Number(match[1])
}

function renderBubbleWith(message: AssistantMessage) {
  return render(
    <MessageBubble message={message} sourceCount={0} onClarify={vi.fn()} onSources={vi.fn()} />,
  )
}

function AnswerFeed({ messages }: Readonly<{ messages: AssistantMessage[] }>) {
  return (
    <>
      {messages.map((message) => (
        <MessageBubble
          key={message.id}
          message={message}
          sourceCount={0}
          onClarify={vi.fn()}
          onSources={vi.fn()}
        />
      ))}
    </>
  )
}

type StopwatchMessageOptions = {
  elapsedMs?: number
  observedAtMs?: number
  activityEvents?: NonNullable<AssistantMessage['activityEvents']>
}

function stopwatchMessage(options: StopwatchMessageOptions = {}): AssistantMessage {
  return {
    ...assistantMessage(''),
    pending: true,
    ...(options.elapsedMs !== undefined ? { elapsedMs: options.elapsedMs } : {}),
    ...(options.observedAtMs !== undefined
      ? { stopwatchStartMs: options.observedAtMs - (options.elapsedMs ?? 0) }
      : {}),
    ...(options.activityEvents?.length ? { activityEvents: options.activityEvents } : {}),
  }
}

describe('MessageBubble answer stopwatch', () => {
  afterEach(() => {
    vi.useRealTimers()
  })

  it('never goes backwards when a working report lands between one-second ticks', () => {
    vi.useFakeTimers({ now: 0 })
    const toolFinished = (elapsedMs: number) => ({
      type: 'tool_call_finished' as const,
      tool_name: 'search',
      elapsed_ms: elapsedMs,
    })

    const { rerender } = renderBubbleWith(stopwatchMessage({ elapsedMs: 40_000 }))
    const shown = [shownSeconds()]

    act(() => {
      vi.advanceTimersByTime(1_000)
    })
    shown.push(shownSeconds())
    rerender(
      <MessageBubble
        message={stopwatchMessage({
          elapsedMs: 40_000,
          activityEvents: [toolFinished(1_000)],
        })}
        sourceCount={0}
        onClarify={vi.fn()}
        onSources={vi.fn()}
      />,
    )
    shown.push(shownSeconds())

    // A later working report is ahead of the local projection. Re-anchoring it
    // onto the last one-second tick would add that whole window again on the
    // next tick.
    act(() => {
      vi.advanceTimersByTime(500)
    })
    rerender(
      <MessageBubble
        message={stopwatchMessage({
          elapsedMs: 43_000,
          observedAtMs: 1_500,
          activityEvents: [toolFinished(1_000), { type: 'working', elapsed_ms: 43_000 }],
        })}
        sourceCount={0}
        onClarify={vi.fn()}
        onSources={vi.fn()}
      />,
    )
    shown.push(shownSeconds())
    act(() => {
      vi.advanceTimersByTime(500)
    })
    shown.push(shownSeconds())

    for (let index = 1; index < shown.length; index += 1) {
      expect(shown[index]).toBeGreaterThanOrEqual(shown[index - 1]!)
    }
    expect(shown).toEqual([40, 41, 41, 43, 43])
  })

  it('anchors a late first report to its arrival and advances on the next tick', () => {
    vi.useFakeTimers({ now: 0 })
    const { rerender } = renderBubbleWith(stopwatchMessage())
    expect(shownSeconds()).toBe(0)

    act(() => {
      vi.advanceTimersByTime(500)
    })
    rerender(
      <MessageBubble
        message={stopwatchMessage({ elapsedMs: 40_000, observedAtMs: 500 })}
        sourceCount={0}
        onClarify={vi.fn()}
        onSources={vi.fn()}
      />,
    )
    expect(shownSeconds()).toBe(40)

    act(() => {
      vi.advanceTimersByTime(1_000)
    })
    expect(shownSeconds()).toBe(41)
  })

  it('starts the next answer at zero and shows the finished server duration', () => {
    vi.useFakeTimers({ now: 0 })
    const finishedAnswer: AssistantMessage = {
      ...assistantMessage('Finished answer'),
      id: 'answer-a',
    }
    const nextPending: AssistantMessage = {
      ...assistantMessage(''),
      id: 'answer-b',
      pending: true,
    }

    const { rerender } = render(
      <AnswerFeed
        messages={[{ ...finishedAnswer, content: '', pending: true, elapsedMs: 45_000 }]}
      />,
    )
    expect(shownSeconds()).toBe(45)
    act(() => {
      vi.advanceTimersByTime(2_000)
    })
    expect(shownSeconds()).toBe(47)

    rerender(<AnswerFeed messages={[{ ...finishedAnswer, durationMs: 52_000 }, nextPending]} />)

    expect(screen.getAllByRole('status')).toHaveLength(1)
    expect(shownSeconds()).toBe(0)
    expect(screen.getByText('Reply: 52 s')).toBeInTheDocument()
    act(() => {
      vi.advanceTimersByTime(1_000)
    })
    expect(shownSeconds()).toBe(1)
  })
})
