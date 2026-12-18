import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import i18n from 'i18next'
import { MemoryRouter, useLocation } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { EvidenceBundle } from '@/shared/types'
import { mapAssistantTurnToEvidence } from './model/assistantAdapter'
import { EvidenceDrawer } from './EvidenceDrawer'
import type {
  AssistantEvidenceBundle,
  AssistantPreparedSegmentReference,
  SemanticVerificationReport,
} from '@/shared/api/generated'

vi.mock('@/shared/contexts/app-context', () => ({
  useApp: () => ({ locale: 'ru' }),
}))

const emptyEvidence: EvidenceBundle = {
  answerDisposition: 'non_terminal',
  chunkRefs: [],
  documentWindowRefs: [],
  clarification: {
    answerCandidates: [],
    question: null,
    required: false,
  },
  entityRefs: [],
  factRefs: [],
  referenceSummary: null,
  relationRefs: [],
  runtimeStageSummaries: [],
  segmentRefs: [],
  verificationState: 'not_run',
  verificationWarnings: [],
}

function CurrentLocation() {
  const location = useLocation()
  return (
    <output aria-label="location">
      {location.pathname}
      {location.search}
    </output>
  )
}

function drawerTree(evidence: EvidenceBundle) {
  return (
    <MemoryRouter>
      <EvidenceDrawer evidence={evidence} open onOpenChange={vi.fn()} />
      <CurrentLocation />
    </MemoryRouter>
  )
}

function renderDrawer(evidence: EvidenceBundle) {
  return render(drawerTree(evidence))
}

function preparedSegment(
  overrides: Partial<AssistantPreparedSegmentReference> = {},
): AssistantPreparedSegmentReference {
  return {
    blockKind: 'paragraph',
    executionId: 'execution-1',
    headingTrail: ['Access', 'Roles'],
    rank: 1,
    revisionId: 'revision-1',
    score: 0.62,
    sectionPath: ['access'],
    segmentId: 'segment-1',
    ...overrides,
  }
}

function evidenceFromSegments(
  preparedSegmentReferences: AssistantPreparedSegmentReference[],
): EvidenceBundle {
  return mapAssistantTurnToEvidence({
    answerDisposition: 'factual_ready',
    clarification: { required: false, question: null, answerCandidates: [] },
    chunkReferences: [],
    preparedSegmentReferences,
    documentWindowReferences: [],
    technicalFactReferences: [],
    entityReferences: [],
    relationReferences: [],
    runtimeStageSummaries: [],
    runtimeSummary: {},
    verificationState: 'verified',
    verificationWarnings: [],
  } as unknown as AssistantEvidenceBundle)
}

function semanticReport(): SemanticVerificationReport {
  return {
    protocolVersion: 1,
    questionSha256: 'c'.repeat(64),
    checkedAnswerSha256: 'a'.repeat(64),
    visibleAnswerSha256: 'a'.repeat(64),
    evidenceManifestSha256: 'b'.repeat(64),
    elapsedMs: 12,
    providerCallId: null,
    answerUnits: [{ unitId: 'unit-1', span: { start: 0, end: 18 }, text: 'Available to all.\n' }],
    sources: [
      {
        sourceId: 'source-1',
        documentId: 'document-1',
        documentRevisionId: 'revision-1',
        locator: { kind: 'chunk', chunk_id: 'chunk-1' },
        scope: 'selected_excerpt',
        textSha256: 'd'.repeat(64),
        text: 'Only administrators can enable it.',
      },
    ],
    outcome: {
      status: 'completed',
      assessment: {
        claimSupport: 'mixed',
        completeness: 'missing_essential_caveats',
        responseClassification: 'factual_answer',
        units: [
          {
            unitId: 'unit-1',
            support: 'contradicted',
            assertsDocumentAbsence: false,
            evidence: [
              {
                sourceId: 'source-1',
                span: { start: 0, end: 33 },
                quote: 'Only administrators can enable it.',
              },
            ],
          },
        ],
        missingCaveats: [
          {
            description: 'Administrator access is required.',
            evidence: [
              {
                sourceId: 'source-1',
                span: { start: 0, end: 33 },
                quote: 'Only administrators can enable it.',
              },
            ],
          },
        ],
      },
    },
  }
}

describe('EvidenceDrawer', () => {
  afterEach(() => vi.restoreAllMocks())

  beforeEach(async () => {
    await i18n.changeLanguage('ru')
    i18n.addResource(
      'ru',
      'translation',
      'assistant.runtimeStageLabels.extract_graph',
      'Извлечение графа',
    )
  })

  it('renders missing evidence as a stacked empty state', async () => {
    renderDrawer(emptyEvidence)

    const dialog = await screen.findByRole('dialog')
    const emptyState = dialog.querySelector('.state-card--stacked')

    expect(emptyState).not.toBeNull()
    expect(emptyState?.querySelector('.lucide-inbox')).not.toBeNull()
    expect(emptyState?.querySelector('.lucide-check')).toBeNull()
    expect(screen.queryByText('Оценка ответа')).not.toBeInTheDocument()
  })

  it('localizes runtime stages and technical fact kinds for the operator', async () => {
    renderDrawer({
      ...emptyEvidence,
      factRefs: [
        {
          confidence: 0.95,
          documentName: 'Reference',
          factKind: 'http_method',
          value: 'GET',
        },
      ],
      runtimeStageSummaries: [
        { durationMs: 125, stageKind: 'extract_graph', stageLabel: 'Extract graph' },
        { durationMs: null, stageKind: 'plan', stageLabel: 'Plan' },
      ],
    })

    await userEvent.setup().click(await screen.findByText('Этапы запроса'))
    expect(screen.getByText('Извлечение графа')).toBeVisible()
    expect(screen.getByText('Нет данных')).toBeVisible()
    expect(screen.getByText('HTTP-метод')).toBeInTheDocument()
    expect(screen.queryByText('Extract graph')).not.toBeInTheDocument()
    expect(screen.queryByText('Http method')).not.toBeInTheDocument()
  })

  it('names a report-only drawer by the assessment instead of a zero source count', async () => {
    renderDrawer({ ...emptyEvidence, semanticVerification: semanticReport() })

    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getAllByRole('heading', { name: 'Оценка ответа' })).toHaveLength(1)
    expect(within(dialog).getByRole('heading', { level: 2 })).toHaveTextContent('Оценка ответа')
    expect(within(dialog).queryByText('Источники · 0')).toBeNull()
  })

  it('shows the scoped exact total separately from the bounded document breakdown', async () => {
    const total = 'Total: 7 occurrences of Zevrin (authorized documents)\n'
    const documentId = '00000000-0000-4000-8000-000000000001'
    const breakdown = `Notes: 3 occurrences of Zevrin (document: ${documentId})`
    const report: SemanticVerificationReport = {
      ...semanticReport(),
      answerUnits: [
        { unitId: 'count', span: { start: 0, end: total.length }, text: total },
        {
          unitId: 'breakdown',
          span: { start: total.length, end: total.length + breakdown.length },
          text: breakdown,
        },
      ],
      sources: [],
      wordCounts: [
        {
          evidenceId: 'count-1',
          libraryId: 'library-1',
          library: 'qa/counts',
          word: 'Zevrin',
          total: 7,
          matchingDocuments: 2,
          countableDocuments: 2,
          documentGrantsOnly: true,
          snapshotSha256: 'a'.repeat(64),
          sourceTruthVersion: 1,
          documents: [
            {
              documentId,
              documentTitle: 'QA notes',
              titleUniqueInScope: true,
              revisionId: 'revision-1',
              count: 3,
            },
          ],
          evidenceTruncated: true,
        },
      ],
      outcome: {
        status: 'completed',
        assessment: {
          claimSupport: 'supported',
          completeness: 'complete',
          responseClassification: 'factual_answer',
          missingCaveats: [],
          units: [
            {
              unitId: 'count',
              support: 'supported',
              assertsDocumentAbsence: false,
              evidence: [],
              wordCountClaims: [
                {
                  evidenceId: 'count-1',
                  scope: 'authorized_documents',
                  occurrences: 7,
                  assertion: total.trimEnd(),
                  documentIndex: null,
                },
              ],
            },
            {
              unitId: 'breakdown',
              support: 'supported',
              assertsDocumentAbsence: false,
              evidence: [],
              wordCountClaims: [
                {
                  evidenceId: 'count-1',
                  scope: 'document',
                  occurrences: 3,
                  assertion: breakdown,
                  documentIndex: 0,
                },
              ],
            },
          ],
        },
      },
    }

    const { rerender } = renderDrawer({ ...emptyEvidence, semanticVerification: report })
    const dialog = within(await screen.findByRole('dialog'))
    expect(dialog.getByRole('heading', { name: 'Подсчёт целого слова' })).toBeVisible()
    expect(dialog.getByText('Вхождений: 7')).toBeVisible()
    expect(dialog.getByText('Документов со словом: 2')).toBeVisible()
    expect(
      dialog.getByText('Только документы с правом чтения в qa/counts. Проверено текстов: 2.'),
    ).toBeVisible()
    expect(dialog.getByText('QA notes: 3')).toBeVisible()
    expect(
      dialog.getByText('Показаны не все документы с вхождениями. Итоговый счёт точный.'),
    ).toBeVisible()
    expect(dialog.queryByLabelText('Точная цитата из источника')).not.toBeInTheDocument()

    if (report.outcome.status !== 'completed') throw new Error('Expected completed fixture')
    report.outcome.assessment.units = [
      {
        unitId: 'count',
        support: 'supported',
        assertsDocumentAbsence: false,
        evidence: [],
        wordDocumentCountClaims: [
          {
            evidenceId: 'count-1',
            scope: 'authorized_documents',
            matchingDocuments: 2,
            assertion: '2 documents contain Zevrin',
          },
        ],
      },
    ]
    rerender(drawerTree({ ...emptyEvidence, semanticVerification: report }))
    expect(dialog.getByText('Вхождений: 7')).toBeVisible()
    expect(dialog.getByText('Документов со словом: 2')).toBeVisible()
    expect(dialog.queryByText('QA notes: 3')).not.toBeInTheDocument()
  })

  it('separates the report outcomes and does not link to an unconfirmed revision', async () => {
    const report = semanticReport()
    renderDrawer({ ...emptyEvidence, semanticVerification: report })

    expect(await screen.findByText('Подтверждено частично')).toBeInTheDocument()
    expect(screen.getByText('Противоречит источникам')).toBeInTheDocument()
    expect(screen.getByText('Пропущены существенные оговорки')).toBeInTheDocument()
    expect(screen.getByText('Фактический ответ')).toBeInTheDocument()
    expect(screen.getByText('Administrator access is required.')).toBeInTheDocument()
    expect(screen.getAllByText('Only administrators can enable it.')).toHaveLength(2)
    expect(screen.getByLabelText('Точный проверенный текст').textContent).toBe(
      report.answerUnits[0]!.text,
    )
    expect(screen.queryByText(report.checkedAnswerSha256)).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Открыть исходный документ' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Скачать ревизию источника' })).toBeNull()
  })

  it.each([
    ['supported', 'Подтверждено источниками'],
    ['contradicted', 'Противоречит источникам'],
    ['insufficient_evidence', 'Недостаточно информации'],
    ['no_factual_claims', 'Нет фактических утверждений'],
  ] as const)(
    'renders the %s block verdict without deriving it from readiness',
    async (support, label) => {
      const report = semanticReport()
      if (report.outcome.status !== 'completed') throw new Error('Expected completed fixture')
      report.outcome.assessment.units[0]!.support = support
      renderDrawer({
        ...emptyEvidence,
        verificationState: 'verified',
        semanticVerification: report,
      })
      expect(await screen.findByText(label)).toBeInTheDocument()
    },
  )

  it.each([
    [
      'correct_source_bounded_abstention',
      'Обоснованное воздержание в пределах источника. Это не подтверждает недоступный факт.',
    ],
    ['false_refusal', 'Необоснованный отказ: на вопрос можно было ответить'],
    ['unresolved_refusal', 'Обоснованность отказа не установлена по доступным источникам'],
  ] as const)('renders %s independently from claimless support', async (classification, label) => {
    const report = semanticReport()
    if (report.outcome.status !== 'completed') throw new Error('Expected completed fixture')
    report.outcome.assessment.claimSupport = 'no_factual_claims'
    report.outcome.assessment.responseClassification = classification
    renderDrawer({ ...emptyEvidence, semanticVerification: report })
    expect(await screen.findByText(label)).toBeInTheDocument()
    expect(screen.getByText('Нет фактических утверждений')).toBeInTheDocument()
  })

  it.each([
    [
      { status: 'failed', code: 'timeout' },
      'Ошибка оценки',
      'Истекло время оценки. Оценка фактов не получена.',
    ],
    [
      { status: 'not_run', reason: 'no_evidence' },
      'Оценка не запускалась',
      'Для оценки нет доступного авторизованного текста источников.',
    ],
  ] as const)(
    'renders operational outcome %j without a factual verdict',
    async (outcome, label, reason) => {
      renderDrawer({ ...emptyEvidence, semanticVerification: { ...semanticReport(), outcome } })
      expect(await screen.findByText(label)).toBeInTheDocument()
      expect(screen.getByText(reason)).toBeInTheDocument()
      expect(screen.queryByText('Подтверждение фактов')).not.toBeInTheDocument()
      expect(screen.queryByText('Противоречит источникам')).not.toBeInTheDocument()
    },
  )

  it('labels findings about a rejected candidate instead of applying them to the visible fallback', async () => {
    renderDrawer({
      ...emptyEvidence,
      semanticVerification: { ...semanticReport(), visibleAnswerSha256: 'f'.repeat(64) },
    })
    expect(
      await screen.findByText(
        'Выводы относятся к проверенному кандидату, а не к заменившему его ответу в чате.',
      ),
    ).toBeInTheDocument()
    expect(screen.getByLabelText('Точный проверенный текст')).toHaveTextContent('Available to all.')
  })

  it('keeps exact evidence readable without adding non-interactive tab stops', async () => {
    const report = semanticReport()
    if (report.outcome.status !== 'completed') throw new Error('Expected completed fixture')
    report.outcome.assessment.missingCaveats.push({
      description: 'A second essential caveat.',
      evidence: report.outcome.assessment.missingCaveats[0]!.evidence,
    })

    const { baseElement } = renderDrawer({ ...emptyEvidence, semanticVerification: report })
    expect(await screen.findByText('Пропущены существенные оговорки')).toBeInTheDocument()

    const exactTexts = Array.from(baseElement.querySelectorAll('.semantic-exact-text'))
    expect(exactTexts).toHaveLength(6)
    for (const element of exactTexts) {
      expect(element.hasAttribute('tabindex')).toBe(false)
    }
    expect(screen.getAllByLabelText('Точная цитата источника').length).toBeGreaterThan(0)
    expect(screen.getByLabelText('Точный проверенный текст')).toBeInTheDocument()
  })

  it('keeps repeated caveat descriptions bound to their own evidence across a reorder', async () => {
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {})
    const report = semanticReport()
    if (report.outcome.status !== 'completed') throw new Error('Expected completed fixture')
    report.sources.push({
      sourceId: 'source-2',
      documentId: 'document-2',
      documentRevisionId: 'revision-2',
      locator: { kind: 'chunk', chunk_id: 'chunk-2' },
      scope: 'selected_excerpt',
      textSha256: 'e'.repeat(64),
      text: 'Billing is disabled for trial accounts.',
    })
    const administratorCaveat = report.outcome.assessment.missingCaveats[0]!
    const billingQuote = 'Billing is disabled for trial accounts.'
    const billingCaveat = {
      description: administratorCaveat.description,
      evidence: [{ sourceId: 'source-2', span: { start: 0, end: 39 }, quote: billingQuote }],
    }
    report.outcome.assessment.missingCaveats = [administratorCaveat, billingCaveat]

    const { baseElement, rerender } = renderDrawer({
      ...emptyEvidence,
      semanticVerification: report,
    })
    expect(await screen.findAllByText(administratorCaveat.description)).toHaveLength(2)

    const caveats = () => Array.from(baseElement.querySelectorAll('.semantic-caveats article'))
    expect(caveats()).toHaveLength(2)
    expect(caveats()[0]).toHaveTextContent('Only administrators can enable it.')
    expect(caveats()[1]).toHaveTextContent(billingQuote)
    const billingArticle = caveats()[1]!

    report.outcome.assessment.missingCaveats = [billingCaveat, administratorCaveat]
    rerender(drawerTree({ ...emptyEvidence, semanticVerification: report }))

    expect(caveats()[0]).toBe(billingArticle)
    expect(caveats()[0]).toHaveTextContent(billingQuote)
    expect(caveats()[0]).not.toHaveTextContent('Only administrators can enable it.')
    expect(caveats()[1]).toHaveTextContent('Only administrators can enable it.')

    expect(consoleError.mock.calls.flat().join(' ')).not.toContain('same key')
  })

  it('renders fully identical caveats as separate entries', async () => {
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {})
    const report = semanticReport()
    if (report.outcome.status !== 'completed') throw new Error('Expected completed fixture')
    const caveat = report.outcome.assessment.missingCaveats[0]!
    report.outcome.assessment.missingCaveats = [caveat, structuredClone(caveat)]

    const { baseElement } = renderDrawer({ ...emptyEvidence, semanticVerification: report })

    expect(await screen.findAllByText(caveat.description)).toHaveLength(2)
    const articles = Array.from(baseElement.querySelectorAll('.semantic-caveats article'))
    expect(articles).toHaveLength(2)
    for (const article of articles) {
      expect(article).toHaveTextContent('Only administrators can enable it.')
    }

    expect(consoleError.mock.calls.flat().join(' ')).not.toContain('same key')
  })

  it('localizes the assessment in English and does not fabricate a link for an unresolved source', async () => {
    await i18n.changeLanguage('en')
    const report = semanticReport()
    report.sources = []
    renderDrawer({ ...emptyEvidence, semanticVerification: report })
    expect(await screen.findByText('Assessment completed')).toBeInTheDocument()
    expect(screen.getByText('Partially supported')).toBeInTheDocument()
    expect(screen.getByText('Contradicted by sources')).toBeInTheDocument()
    expect(screen.getByText('Essential caveats missing')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Open source document' })).not.toBeInTheDocument()
  })

  it('keeps citation pagination and the server total with a semantic report present', async () => {
    const user = userEvent.setup()
    renderDrawer({
      ...emptyEvidence,
      semanticVerification: semanticReport(),
      chunkRefs: Array.from({ length: 15 }, (_, index) => ({
        chunkId: `chunk-${index}`,
        executionId: 'execution-1',
        rank: index + 1,
        score: 0.5,
        sectionPath: [],
        documentTitle: `Citation ${index + 1}`,
        sourceAccess: null,
      })),
      referenceSummary: { returnedCount: 15, totalCount: 27, truncated: true },
    })
    expect(await screen.findByText('Показано 12 из 27')).toBeInTheDocument()
    expect(screen.getByRole('dialog')).toHaveAccessibleName('Источники · 27')
    expect(screen.queryByText('Citation 13')).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: i18n.t('assistant.showMore') }))
    expect(screen.getByText('Citation 13').closest('article')).toHaveFocus()
    expect(screen.getByText('Citation 15')).toBeInTheDocument()
    expect(screen.getByText('Показано 15 из 27')).toBeInTheDocument()
    expect(
      screen.queryByRole('button', { name: i18n.t('assistant.showMore') }),
    ).not.toBeInTheDocument()
  })

  it('shows a prepared segment without a document and offers no document action', async () => {
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {})
    renderDrawer(
      evidenceFromSegments([
        preparedSegment({ segmentId: 'segment-1' }),
        preparedSegment({
          headingTrail: ['Retention', 'Windows'],
          rank: 2,
          segmentId: 'segment-2',
        }),
      ]),
    )

    expect(await screen.findByText('Roles')).toBeInTheDocument()
    expect(screen.getByText('Windows')).toBeInTheDocument()
    expect(
      screen.queryByRole('button', { name: /Открыть исходный документ|Скачать ревизию источника/ }),
    ).toBeNull()
    expect(screen.queryByRole('link', { name: 'Открыть исходный документ' })).toBeNull()
    expect(consoleError.mock.calls.flat().join(' ')).not.toContain('same key')
  })

  it('keeps the selected excerpt but does not infer a source from a stale URI or bare IDs', async () => {
    const [segment] = evidenceFromSegments([
      preparedSegment({ documentId: 'document-1', revisionId: 'revision-1' }),
    ]).segmentRefs
    const documentId = '00000000-0000-0000-0000-0000000000aa'
    const revisionId = 'revision-1'
    renderDrawer({
      ...evidenceFromSegments([]),
      segmentRefs: [
        {
          ...segment!,
          documentId,
          revisionId,
          sourceUri: 'https://old.example.test/original',
          sourceAccess: null,
          excerpt: 'Only administrators can enable it.',
        },
      ],
    })

    expect(await screen.findByText('Only administrators can enable it.')).toBeInTheDocument()
    expect(
      screen.queryByRole('link', { name: /Открыть исходный документ|Открыть исходную ссылку/ }),
    ).toBeNull()
    expect(screen.queryByRole('button', { name: /Скачать ревизию источника/ })).toBeNull()
  })

  it('shows a document window at its own address without offering a missing original', async () => {
    const excerpt = 'Вход\n  Только по сертификату'
    const documentId = '00000000-0000-7000-8000-0000000000aa'
    const revisionId = '00000000-0000-7000-8000-0000000000bb'
    const end = 19 + Array.from(excerpt).length
    renderDrawer({
      ...emptyEvidence,
      documentWindowRefs: [
        {
          executionId: '00000000-0000-7000-8000-0000000000cc',
          documentId,
          revisionId,
          documentTitle: 'Политика доступа',
          sliceStartOffset: 19,
          sliceEndOffset: end,
          excerpt,
          rank: 1,
          sourceAccess: null,
        },
      ],
    })

    const item = within(screen.getByRole('article'))
    expect(await item.findByText('Политика доступа')).toBeInTheDocument()
    expect(item.getByText(`${documentId}@${revisionId}`)).toBeInTheDocument()
    expect(item.getByText(`Символы [19, ${end})`)).toBeInTheDocument()
    expect(item.getByText('Вход Только по сертификату').textContent).toBe(excerpt)
    expect(item.queryByRole('link')).toBeNull()
    expect(item.queryByRole('button')).toBeNull()
  })

  it('offers no source action for bare chunk document and revision IDs', async () => {
    renderDrawer({
      ...emptyEvidence,
      chunkRefs: [
        {
          chunkId: 'a',
          executionId: 'e',
          documentId: 'doc',
          rank: 1,
          score: 1,
          sectionPath: [],
          sourceAccess: null,
        },
        {
          chunkId: 'b',
          executionId: 'e',
          documentId: 'doc',
          revisionId: ' ',
          rank: 2,
          score: 1,
          sectionPath: [],
          sourceAccess: null,
        },
      ],
    })
    expect(await screen.findAllByRole('article')).toHaveLength(2)
    expect(screen.queryByText('Показано 2 из 2')).not.toBeInTheDocument()
    expect(
      screen.queryByRole('button', { name: /Открыть исходный документ|Скачать ревизию источника/ }),
    ).toBeNull()
    expect(
      screen.queryByRole('link', { name: /Открыть исходный документ|Открыть исходную ссылку/ }),
    ).toBeNull()
  })

  it.each([
    ['revision-1', 2],
    ['revision-2', 0],
  ] as const)('matches quote and caveat actions to chunk revision %s', (revisionId, actions) => {
    const href = `/v1/content/documents/document-1/source?revisionId=${revisionId}`
    renderDrawer({
      ...emptyEvidence,
      semanticVerification: semanticReport(),
      chunkRefs: [
        {
          chunkId: 'chunk-1',
          executionId: 'execution-1',
          documentId: 'document-1',
          revisionId,
          rank: null,
          score: null,
          documentTitle: 'Alpha Suite handbook',
          excerpt: 'Only administrators can enable it.',
          sectionPath: [],
          sourceAccess: { kind: 'stored_document', href },
        },
      ],
    })

    const item = within(screen.getByText('Alpha Suite handbook').closest('article')!)
    expect(item.getByText('Фрагмент')).toBeInTheDocument()
    expect(item.queryByText(/%|NaN/)).toBeNull()
    expect(item.getByRole('link', { name: 'Открыть исходный документ' })).toHaveAttribute(
      'href',
      href,
    )
    expect(screen.queryAllByRole('button', { name: 'Скачать ревизию источника' })).toHaveLength(
      actions,
    )
  })

  it('links to the specific graph node without turning its id into navigation parameters', () => {
    renderDrawer({
      ...emptyEvidence,
      entityRefs: [{ entityId: 'node & 3', label: 'Retention', type: 'topic', relevance: 0.8 }],
    })
    expect(screen.getByRole('link', { name: 'Открыть граф' })).toHaveAttribute(
      'href',
      '/graph?nodeId=node+%26+3',
    )
  })

  it('follows the source location the server sent for a prepared segment', async () => {
    const href = '/documents/00000000-0000-0000-0000-0000000000bb'
    renderDrawer(
      evidenceFromSegments([
        preparedSegment({
          segmentId: 'segment-3',
          sourceAccess: { href, kind: 'stored_document' },
        }),
      ]),
    )

    const link = await screen.findByRole('link', { name: 'Открыть исходный документ' })
    expect(link).toHaveAttribute('href', href)
    expect(
      screen.queryByRole('button', { name: /Открыть исходный документ|Скачать ревизию источника/ }),
    ).toBeNull()
  })

  it('opens a trusted external source only from canonical source access', async () => {
    const href = 'https://docs.example.test/guide'
    renderDrawer(
      evidenceFromSegments([preparedSegment({ sourceAccess: { href, kind: 'external_url' } })]),
    )

    const link = await screen.findByRole('link', { name: 'Открыть исходную ссылку' })
    expect(link).toHaveAttribute('href', href)
    expect(link).toHaveAttribute('target', '_blank')
    expect(link).toHaveAttribute('rel', 'noreferrer')
  })
})
