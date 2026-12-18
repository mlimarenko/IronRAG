import { expect, test, type Page } from '@playwright/test'
import { readFile } from 'node:fs/promises'

import type {
  AssistantEvidenceBundle,
  AssistantHydratedConversation,
  AssistantSessionListItem,
  SemanticVerificationReport,
} from '../../src/shared/api/generated'
import type { DocumentsMockConfig } from '../../src/shared/api/mocks/e2e'
import {
  completedAssistantReply,
  openMockedApp,
  selectAssistantConversation,
  watchBrowserIssues,
} from './mock-app'

// A saved answer whose evidence projection has a semantic report but no
// reference rows: the case where the report used to be unreachable because the
// sources action was gated on a nonzero row count.
const SESSION_ID = 'session-answer-verification'
const SESSION_TITLE = 'Saved answer with assessment'
const ASSESSMENT_ANSWER = 'The library does not contain a recorded policy for that.'
const ASSESSMENT_SCREENSHOT = 'test-results/e2e/assistant-answer-verification-1440.png'
const ASSESSMENT_PHONE_SCREENSHOT = 'test-results/e2e/assistant-answer-verification-390.png'

// A prepared citation pinned to one revision. The current readable body is
// deliberately different bytes so a fallback to the latest source cannot pass.
const DOCUMENT_ID = 'doc-verification-e2e'
const REVISION_ID = 'rev-verification-e2e'
const PINNED_HREF = `/v1/content/documents/${DOCUMENT_ID}/source?revisionId=${REVISION_ID}`
const CURRENT_BODY = 'CURRENT READABLE REVISION -- never the pinned one\n'
const PINNED_BODY = 'PINNED SYNTHETIC REVISION BYTES -- answer verification\n'
const PREPARED_ANSWER = 'The retention window is recorded in the access handbook.'
const SOURCE_QUOTE = 'Records are retained for one year.'

// The two states below are rendered-answer checks for IRG-454: a turn that is
// genuinely unanswered while its single POST is held, and a long answer body
// whose navigation and actions survive at both widths.
const HELD_SESSION_ID = 'session-held-turn'
const HELD_SESSION_TITLE = 'Held answer turn'
const HELD_QUESTION = 'Which retention policy applies to this workspace?'
const HELD_ANSWER = 'The retention window is recorded in the access handbook.'
const HELD_WARNING = 'The source title needs review.'
const HELD_EXECUTION_ID = '0192f0aa-0000-7000-8000-000000000454'
const HELD_TURN_TIME = '2026-11-20T09:00:00.000Z'

const LONG_ANSWER_SECTIONS = 26
const LONG_ANSWER_MARKER = 'End of the retention guidance.'

function sessionFixture(): AssistantSessionListItem {
  return {
    conversationState: 'active',
    createdAt: '2026-11-20T09:00:00.000Z',
    id: SESSION_ID,
    libraryId: 'library-demo-1',
    title: SESSION_TITLE,
    turnCount: 2,
    updatedAt: '2026-11-20T09:05:00.000Z',
    workspaceId: 'workspace-alpha',
  }
}

function runtimeSummary(): AssistantEvidenceBundle['runtimeSummary'] {
  return {
    acceptedAt: '2026-11-20T09:00:00.000Z',
    completedAt: '2026-11-20T09:00:04.000Z',
    lifecycleState: 'completed',
    parallelActionLimit: 1,
    policySummary: { allowCount: 0, recentDecisions: [], rejectCount: 0, terminateCount: 0 },
    runtimeExecutionId: 'execution-verification-e2e',
    turnBudget: 1,
    turnCount: 1,
  }
}

function emptyEvidence(): Pick<
  AssistantEvidenceBundle,
  | 'chunkReferences'
  | 'clarification'
  | 'documentWindowReferences'
  | 'entityReferences'
  | 'preparedSegmentReferences'
  | 'relationReferences'
  | 'runtimeStageSummaries'
  | 'technicalFactReferences'
  | 'verificationWarnings'
> {
  return {
    chunkReferences: [],
    clarification: { answerCandidates: [], question: null, required: false },
    entityReferences: [],
    preparedSegmentReferences: [],
    documentWindowReferences: [],
    relationReferences: [],
    runtimeStageSummaries: [],
    technicalFactReferences: [],
    verificationWarnings: [],
  }
}

function completedReport(): SemanticVerificationReport {
  return {
    answerUnits: [
      {
        span: { end: ASSESSMENT_ANSWER.length, start: 0 },
        text: ASSESSMENT_ANSWER,
        unitId: 'unit-1',
      },
    ],
    checkedAnswerSha256: 'a'.repeat(64),
    elapsedMs: 1_200,
    evidenceManifestSha256: 'b'.repeat(64),
    outcome: {
      assessment: {
        claimSupport: 'insufficient_evidence',
        completeness: 'undetermined',
        missingCaveats: [],
        responseClassification: 'correct_source_bounded_abstention',
        units: [
          {
            assertsDocumentAbsence: true,
            evidence: [],
            support: 'insufficient_evidence',
            unitId: 'unit-1',
          },
        ],
      },
      status: 'completed',
    },
    protocolVersion: 1,
    providerCallId: null,
    questionSha256: 'c'.repeat(64),
    sources: [],
    visibleAnswerSha256: 'a'.repeat(64),
  }
}

function reportOnlyEvidence(): AssistantEvidenceBundle {
  return {
    ...emptyEvidence(),
    answerDisposition: 'non_terminal',
    runtimeSummary: runtimeSummary(),
    semanticVerification: completedReport(),
    verificationState: 'insufficient_evidence',
  }
}

function countEvidence(answer: string): AssistantEvidenceBundle {
  return {
    ...reportOnlyEvidence(),
    answerDisposition: 'factual_ready',
    verificationState: 'verified',
    semanticVerification: {
      ...completedReport(),
      answerUnits: [{ unitId: 'count', span: { start: 0, end: answer.length }, text: answer }],
      wordCounts: [
        {
          evidenceId: 'count-1',
          libraryId: 'qa-library',
          library: 'qa/counts',
          word: 'Zevrin',
          total: 0,
          countableDocuments: 2,
          documentGrantsOnly: false,
          snapshotSha256: 'e'.repeat(64),
          sourceTruthVersion: 1,
          documents: [],
          evidenceTruncated: false,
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
                  scope: 'library',
                  documentIndex: null,
                  occurrences: 0,
                  assertion: answer,
                },
              ],
            },
          ],
        },
      },
    },
  }
}

function preparedEvidence(reportRevisionId = REVISION_ID): AssistantEvidenceBundle {
  const report = completedReport()
  return {
    ...emptyEvidence(),
    answerDisposition: 'non_terminal',
    documentWindowReferences: [],
    preparedSegmentReferences: [
      {
        blockKind: 'paragraph',
        documentId: DOCUMENT_ID,
        documentTitle: 'Access handbook',
        executionId: 'execution-verification-e2e',
        headingTrail: ['Access', 'Retention'],
        rank: 1,
        revisionId: REVISION_ID,
        score: 0.82,
        sectionPath: ['access', 'retention'],
        segmentId: 'segment-verification-1',
        sourceAccess: { href: PINNED_HREF, kind: 'stored_document' },
      },
    ],
    runtimeSummary: runtimeSummary(),
    semanticVerification: {
      ...report,
      answerUnits: [
        {
          span: { end: PREPARED_ANSWER.length, start: 0 },
          text: PREPARED_ANSWER,
          unitId: 'unit-1',
        },
      ],
      outcome: {
        status: 'completed',
        assessment: {
          claimSupport: 'supported',
          completeness: 'complete',
          missingCaveats: [],
          responseClassification: 'factual_answer',
          units: [
            {
              assertsDocumentAbsence: false,
              evidence: [
                {
                  quote: SOURCE_QUOTE,
                  sourceId: 'source-1',
                  span: { start: 0, end: SOURCE_QUOTE.length },
                },
              ],
              support: 'supported',
              unitId: 'unit-1',
            },
          ],
        },
      },
      sources: [
        {
          documentId: DOCUMENT_ID,
          documentRevisionId: reportRevisionId,
          locator: { kind: 'segment', segment_id: 'segment-verification-1' },
          scope: 'selected_excerpt',
          sourceId: 'source-1',
          text: SOURCE_QUOTE,
          textSha256: 'e0d29173d6d6645e12ccad245fd43e369fe2773b7a302cf2ce7e70deac407df8',
        },
      ],
    },
    verificationState: 'partially_supported',
  }
}

function longAnswerText(): string {
  const sections = Array.from({ length: LONG_ANSWER_SECTIONS }, (_, index) => {
    const section = index + 1
    return [
      `### Section ${section}: retention checkpoint ${section}`,
      `Paragraph ${section}. The access handbook records the retention window for records that belong to workspace ${section}. An operator reviews the retention schedule before an archiving run and confirms that every exception has a recorded approval. When a legal hold applies, the schedule stays unchanged until the hold is released and the reviewer signs the exception log.`,
      `- Verify the retention window for workspace ${section}.`,
      `- Record the approver and the review date in the retention log.`,
    ].join('\n\n')
  }).join('\n\n')
  return `${PREPARED_ANSWER}\n\n${sections}\n\n### Final check\n\n${LONG_ANSWER_MARKER}`
}

function heldSession(): AssistantSessionListItem {
  return {
    conversationState: 'active',
    createdAt: HELD_TURN_TIME,
    id: HELD_SESSION_ID,
    libraryId: 'library-demo-1',
    title: HELD_SESSION_TITLE,
    turnCount: 0,
    updatedAt: HELD_TURN_TIME,
    workspaceId: 'workspace-alpha',
  }
}

// The held POST resolves to this terminal detail, so the same request that was
// observed pending also produces the rendered answer afterwards.
function heldTurnDetail(): Record<string, unknown> {
  return {
    answerDisposition: 'factual_ready',
    chunkReferences: [],
    entityReferences: [],
    execution: {
      conversationId: HELD_SESSION_ID,
      failureCode: null,
      id: HELD_EXECUTION_ID,
      lifecycleState: 'completed',
      requestTurnId: 'held-question',
      responseTurnId: 'held-answer',
    },
    preparedSegmentReferences: [],
    documentWindowReferences: [],
    relationReferences: [],
    requestTurn: {
      contentText: HELD_QUESTION,
      conversationId: HELD_SESSION_ID,
      createdAt: HELD_TURN_TIME,
      executionId: HELD_EXECUTION_ID,
      id: 'held-question',
      turnKind: 'user',
    },
    responseTurn: {
      contentText: HELD_ANSWER,
      conversationId: HELD_SESSION_ID,
      createdAt: HELD_TURN_TIME,
      executionId: HELD_EXECUTION_ID,
      id: 'held-answer',
      turnKind: 'assistant',
    },
    runtimeStageSummaries: [],
    runtimeSummary: { acceptedAt: HELD_TURN_TIME, completedAt: HELD_TURN_TIME },
    technicalFactReferences: [],
    verificationState: 'verified',
    verificationWarnings: [{ code: 'review', message: HELD_WARNING }],
  }
}

function conversation(
  evidence: AssistantEvidenceBundle,
  answer: string,
): AssistantHydratedConversation {
  return {
    messages: [
      {
        content: 'Which retention policy applies?',
        id: 'turn-user-1',
        role: 'user',
        timestamp: '2026-11-20T09:00:00.000Z',
      },
      {
        content: answer,
        evidence,
        executionId: 'execution-verification-e2e',
        id: 'turn-assistant-1',
        role: 'assistant',
        timestamp: '2026-11-20T09:00:04.000Z',
      },
    ],
    session: sessionFixture(),
  }
}

function documentsConfig(denied = false): DocumentsMockConfig {
  return {
    document: {
      body: CURRENT_BODY,
      fileName: 'retention.txt',
      fileType: 'txt',
      id: DOCUMENT_ID,
      mimeType: 'text/plain',
    },
    revisions: [
      {
        body: PINNED_BODY,
        createdAt: '2026-11-01T00:00:00.000Z',
        id: REVISION_ID,
        mimeType: 'text/plain',
        revisionNumber: 2,
      },
    ],
    ...(denied ? { unavailableRevisionId: REVISION_ID } : {}),
  }
}

async function openSavedSession(
  page: Page,
  evidence: AssistantEvidenceBundle,
  answer: string,
  {
    documents,
    theme = 'light',
    visibleText,
    width,
  }: {
    documents?: DocumentsMockConfig
    theme?: 'light' | 'dark'
    visibleText?: string
    width: number
  },
) {
  await page.setViewportSize({ height: width === 390 ? 844 : 900, width })
  // The app collapses every animation and transition under this preference, so
  // the captured drawer is final rather than caught mid-slide.
  await page.emulateMedia({ reducedMotion: 'reduce' })
  await page.addInitScript((selectedTheme) => {
    localStorage.setItem('ironrag.v1.locale', 'en')
    localStorage.setItem('ironrag.v1.theme', JSON.stringify(selectedTheme))
  }, theme)
  await openMockedApp(page, '/assistant', {
    authenticated: true,
    ...(documents ? { documents } : {}),
    queryConversations: { [SESSION_ID]: conversation(evidence, answer) },
    querySessions: [sessionFixture()],
    telemetryConsent: 'denied',
  })
  await selectAssistantConversation(page, SESSION_TITLE)
  await expect(page.getByText(visibleText ?? answer, { exact: true })).toBeVisible()
}

async function settle(page: Page) {
  await page.evaluate(() => document.fonts.ready)
  await page.evaluate(
    () =>
      new Promise<void>((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
      ),
  )
}

async function expectNoHorizontalOverflow(page: Page) {
  const overflow = await page.evaluate(() => {
    const drawer = document.querySelector('.drawer-content')
    return {
      document: document.documentElement.scrollWidth <= window.innerWidth,
      drawer: drawer ? drawer.scrollWidth <= drawer.clientWidth : false,
    }
  })
  expect(overflow).toEqual({ document: true, drawer: true })
}

async function expectNoPageOverflow(page: Page) {
  const overflow = await page.evaluate(() => {
    const list = document.querySelector('.message-list') as HTMLElement | null
    return {
      document: document.documentElement.scrollWidth <= window.innerWidth,
      list: list ? list.scrollWidth <= list.clientWidth : false,
    }
  })
  expect(overflow).toEqual({ document: true, list: true })
}

async function longAnswerMetrics(page: Page) {
  return page.evaluate(() => {
    const list = document.querySelector('.message-list') as HTMLElement
    const body = document.querySelector('.message--assistant .message-body') as HTMLElement
    const footer = document.querySelector('.message--assistant .message-actions') as HTMLElement
    return {
      bodyHeight: body.getBoundingClientRect().height,
      bodyTextLength: body.textContent?.length ?? 0,
      docWidth: document.documentElement.scrollWidth,
      footerBottom: footer?.getBoundingClientRect().bottom ?? 0,
      innerHeight: window.innerHeight,
      innerWidth: window.innerWidth,
      listClientHeight: list.clientHeight,
      listClientWidth: list.clientWidth,
      listScrollHeight: list.scrollHeight,
      listScrollTop: list.scrollTop,
      listScrollWidth: list.scrollWidth,
      theme: document.documentElement.getAttribute('data-theme'),
    }
  })
}

async function openHeldTurn(
  page: Page,
  { theme, width }: { theme: 'light' | 'dark'; width: number },
) {
  await page.setViewportSize({ height: width === 390 ? 844 : 900, width })
  await page.emulateMedia({ reducedMotion: 'reduce' })
  await page.addInitScript((selectedTheme) => {
    localStorage.setItem('ironrag.v1.locale', 'en')
    localStorage.setItem('ironrag.v1.theme', JSON.stringify(selectedTheme))
  }, theme)
  const session = heldSession()
  await openMockedApp(page, '/assistant', {
    authenticated: true,
    queryConversations: { [HELD_SESSION_ID]: { messages: [], session } },
    querySessions: [session],
    queryTurn: {
      acceptedExecutionId: HELD_EXECUTION_ID,
      frame: `data: ${JSON.stringify({ detail: heldTurnDetail(), type: 'completed' })}\n\n`,
      holdUntilReleased: true,
      kind: 'stream',
    },
    telemetryConsent: 'denied',
  })
  await selectAssistantConversation(page, HELD_SESSION_TITLE)
  await expect(page.locator('.composer textarea')).toBeVisible()
}

const VIEWPORTS = [
  { theme: 'light', width: 1440 },
  { theme: 'dark', width: 1440 },
  { theme: 'light', width: 390 },
  { theme: 'dark', width: 390 },
] as const

for (const { theme, width } of VIEWPORTS) {
  test(`a held answer turn shows its pending state at ${width}px in the ${theme} theme`, async ({
    page,
  }) => {
    // This flow deliberately writes one turn, so only transport and console
    // failures are watched here.
    const issues = watchBrowserIssues(page)
    const posts: unknown[] = []
    const turnResponses: number[] = []
    page.on('request', (request) => {
      const url = new URL(request.url())
      if (
        request.method() === 'POST' &&
        url.pathname === `/v1/query/sessions/${HELD_SESSION_ID}/turns`
      ) {
        posts.push(request.postDataJSON())
      }
    })
    page.on('response', (response) => {
      const url = new URL(response.url())
      if (url.pathname === `/v1/query/sessions/${HELD_SESSION_ID}/turns`) {
        turnResponses.push(response.status())
      }
    })

    await openHeldTurn(page, { theme, width })
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)

    const textarea = page.locator('.composer textarea')
    await textarea.fill(HELD_QUESTION)
    const requestSeen = page.waitForRequest(
      (request) =>
        request.method() === 'POST' &&
        new URL(request.url()).pathname === `/v1/query/sessions/${HELD_SESSION_ID}/turns`,
    )
    await page.getByRole('button', { name: 'Send', exact: true }).click()
    await requestSeen
    await page.waitForFunction(() => typeof window.__IRONRAG_RELEASE_QUERY_TURN__ === 'function')

    // The one POST is in flight and no response has been released yet, so the
    // spinner and the locked transcript are the real pending state.
    const reply = page.locator('.message--assistant')
    await expect(reply).toHaveCount(1)
    await expect(reply).toHaveClass(/is-working/)
    await expect(reply.getByRole('status')).toHaveText('Preparing an answer')
    await expect(reply.locator('.message-actions')).toHaveCount(0)
    await expect(page.getByRole('button', { name: 'Copy message' })).toHaveCount(1)
    await expect(completedAssistantReply(page)).toHaveCount(0)
    await expect(
      page.locator('.message-list').getByText(HELD_QUESTION, { exact: true }),
    ).toBeVisible()
    await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeDisabled()
    await expect(page.getByRole('button', { name: 'New conversation', exact: true })).toBeDisabled()
    expect(posts).toEqual([{ contentText: HELD_QUESTION }])
    expect(turnResponses).toEqual([])
    await expectNoPageOverflow(page)
    await settle(page)
    await page.screenshot({
      animations: 'disabled',
      path: `test-results/e2e/assistant-held-turn-${width}-${theme}.png`,
    })

    await page.evaluate(() => window.__IRONRAG_RELEASE_QUERY_TURN__?.())
    await expect(reply.locator('.verification-warnings')).toHaveText(HELD_WARNING)
    await expect(completedAssistantReply(page)).toHaveText(HELD_ANSWER)
    await expect(completedAssistantReply(page)).toBeVisible()
    await expect(reply).not.toHaveClass(/is-working/)
    await expect(reply.getByRole('status')).toHaveCount(0)
    await expect(page.getByRole('button', { name: 'New conversation', exact: true })).toBeEnabled()
    await expect(textarea).toHaveValue('')
    expect(posts).toEqual([{ contentText: HELD_QUESTION }])
    expect(turnResponses).toEqual([200])
    await expectNoPageOverflow(page)

    await issues.assertClean()
  })

  test(`a long answer body stays navigable with visible citations at ${width}px in the ${theme} theme`, async ({
    page,
  }) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    const answer = longAnswerText()
    await openSavedSession(page, preparedEvidence(), answer, {
      theme,
      visibleText: PREPARED_ANSWER,
      width,
    })
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)

    const list = page.locator('.message-list')
    const metrics = await longAnswerMetrics(page)
    expect(metrics.theme).toBe(theme)
    expect(metrics.bodyTextLength).toBeGreaterThan(10_000)
    expect(metrics.listScrollHeight).toBeGreaterThan(metrics.listClientHeight * 3)
    expect(metrics.bodyHeight).toBeGreaterThan(metrics.listClientHeight * 2)
    expect(metrics.listScrollWidth).toBeLessThanOrEqual(metrics.listClientWidth)
    expect(metrics.docWidth).toBeLessThanOrEqual(metrics.innerWidth)

    // The first section is reachable at the top; the last line is not visible
    // there, so the body genuinely needs its own scrolling.
    await list.evaluate((element) => {
      element.scrollTop = 0
    })
    await expect(
      page.getByRole('heading', { name: 'Section 1: retention checkpoint 1' }),
    ).toBeInViewport()
    await expect(page.getByText(LONG_ANSWER_MARKER, { exact: true })).not.toBeInViewport()
    await settle(page)
    await page.screenshot({
      animations: 'disabled',
      path: `test-results/e2e/assistant-long-answer-top-${width}-${theme}.png`,
    })

    // Keyboard focus reveals the copy action and PageDown keeps scrolling the
    // transcript instead of the page.
    const copy = page.getByRole('button', { name: 'Copy message' }).last()
    await copy.focus()
    await expect(copy).toBeFocused()
    await expect.poll(() => copy.evaluate((element) => getComputedStyle(element).opacity)).toBe('1')
    const beforePageDown = await list.evaluate((element) => element.scrollTop)
    await page.keyboard.press('PageDown')
    await expect
      .poll(() => list.evaluate((element) => element.scrollTop))
      .toBeGreaterThan(beforePageDown)

    // The end of the body, its actions and the citation drawer all remain
    // reachable and fit the viewport.
    await list.evaluate((element) => {
      element.scrollTop = element.scrollHeight
    })
    await settle(page)
    await expect(page.getByRole('heading', { name: 'Final check' })).toBeInViewport()
    await expect(page.getByText(LONG_ANSWER_MARKER, { exact: true })).toBeInViewport()
    const sources = page.getByRole('button', { name: 'Show 1 source' })
    await expect(sources).toBeInViewport()
    await sources.focus()
    await expect(sources).toBeFocused()
    const beforeOpen = await longAnswerMetrics(page)
    expect(beforeOpen.footerBottom).toBeLessThanOrEqual(beforeOpen.innerHeight)

    await page.keyboard.press('Enter')
    const dialog = page.getByRole('dialog', { name: 'Sources · 1' })
    await expect(dialog).toBeVisible()
    const quote = dialog
      .locator('li')
      .filter({ has: page.getByText(SOURCE_QUOTE, { exact: true }) })
    await expect(quote).toHaveCount(1)
    await quote.scrollIntoViewIfNeeded()
    await expect(quote).toBeInViewport()
    const sourceRow = dialog
      .locator('.evidence-list article')
      .filter({ hasText: 'Access handbook' })
    await expect(sourceRow).toHaveCount(1)
    await sourceRow.scrollIntoViewIfNeeded()
    await expect(sourceRow).toBeInViewport()
    await expect(sourceRow.getByRole('link', { name: 'Open source document' })).toBeVisible()
    await expectNoHorizontalOverflow(page)
    await page.screenshot({
      animations: 'disabled',
      path: `test-results/e2e/assistant-long-answer-citations-${width}-${theme}.png`,
    })
    await page.keyboard.press('Escape')
    await expect(dialog).toBeHidden()
    await expect(sources).toBeFocused()

    await issues.assertClean()
  })
}

for (const width of [1440, 390] as const) {
  test(`keyboard opens the saved answer assessment at ${width}px`, async ({ page }) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await openSavedSession(page, reportOnlyEvidence(), ASSESSMENT_ANSWER, { width })

    // No phantom count: the answer has no reference rows, so no sources action
    // may claim a number.
    await expect(page.getByText(/Show 0 sources/)).toHaveCount(0)
    const control = page.getByRole('button', { name: 'Show answer assessment' })
    await page.getByRole('button', { name: 'Copy message' }).last().focus()
    await page.keyboard.press('Tab')
    await expect(control).toBeFocused()
    await page.keyboard.press('Enter')

    const dialog = page.getByRole('dialog', { name: 'Answer assessment' })
    await expect(dialog).toBeVisible()
    await expect(page.getByRole('dialog')).toHaveCount(1)
    await expect(dialog.getByText('Assessment completed')).toBeVisible()
    await expect(dialog.getByText('Checked answer blocks')).toBeVisible()
    await expect(dialog.getByText('Sources · 0')).toHaveCount(0)
    await expect(dialog.getByText('Nothing here yet', { exact: true })).toHaveCount(0)

    await settle(page)
    await expectNoHorizontalOverflow(page)
    await page.screenshot({
      animations: 'disabled',
      path: width === 1440 ? ASSESSMENT_SCREENSHOT : ASSESSMENT_PHONE_SCREENSHOT,
    })

    await page.keyboard.press('Escape')
    await expect(dialog).toBeHidden()
    await expect(control).toBeFocused()

    await issues.assertClean()
  })
}

for (const { width, theme } of [
  { width: 1440, theme: 'light' },
  { width: 320, theme: 'dark' },
] as const) {
  test(`shows a complete zero count without a document quote at ${width}px`, async ({ page }) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    const answer = 'Total: 0 occurrences of Zevrin (library)'
    await openSavedSession(page, countEvidence(answer), answer, { width, theme })

    const control = page.getByRole('button', { name: 'Show answer assessment' })
    await control.focus()
    await page.keyboard.press('Enter')
    const dialog = page.getByRole('dialog', { name: 'Answer assessment' })
    await expect(dialog.getByRole('heading', { name: 'Whole-word count' })).toBeVisible()
    await expect(dialog.getByText('Occurrences: 0')).toBeVisible()
    await expect(dialog.getByText('Library: qa/counts. Texts counted: 2.')).toBeVisible()
    await expect(dialog.getByLabel('Exact source quote')).toHaveCount(0)
    await expectNoHorizontalOverflow(page)
    await page.screenshot({
      animations: 'disabled',
      path: `test-results/e2e/assistant-word-count-${width}-${theme}.png`,
    })
    await page.keyboard.press('Escape')
    await expect(dialog).toBeHidden()
    await expect(control).toBeFocused()
    await issues.assertClean()
  })
}

function recordSourceRequests(page: Page): string[] {
  const requests: string[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname === `/v1/content/documents/${DOCUMENT_ID}/source`) {
      requests.push(`${request.method()} ${url.pathname}${url.search}`)
    }
  })
  return requests
}

async function openSemanticQuote(page: Page) {
  await page.getByRole('button', { name: 'Show 1 source' }).click()
  const dialog = page.getByRole('dialog', { name: 'Sources · 1' })
  await expect(dialog).toBeVisible()
  const quote = dialog.locator('li').filter({ has: page.getByText(SOURCE_QUOTE, { exact: true }) })
  await expect(quote).toBeVisible()
  return quote
}

test('shows the prepared citation without an original source action when access is unavailable', async ({
  page,
}) => {
  const sourceRequests = recordSourceRequests(page)
  const evidence = preparedEvidence()
  evidence.preparedSegmentReferences = evidence.preparedSegmentReferences.map((segment) => ({
    ...segment,
    sourceAccess: null,
  }))
  await openSavedSession(page, evidence, PREPARED_ANSWER, {
    documents: documentsConfig(),
    width: 1440,
  })
  await page.getByRole('button', { name: 'Show 1 source' }).click()
  const dialog = page.getByRole('dialog', { name: 'Sources · 1' })
  await expect(dialog).toBeVisible()
  const url = page.url()

  await expect(dialog.getByText(SOURCE_QUOTE, { exact: true })).toBeVisible()
  await expect(dialog.getByText('Access > Retention', { exact: true })).toBeVisible()
  await expect(dialog.getByRole('button', { name: 'Download source revision' })).toHaveCount(0)
  await expect(dialog.getByRole('link', { name: 'Open source document' })).toHaveCount(0)
  await expect(dialog.getByRole('link', { name: 'Open source link' })).toHaveCount(0)
  await settle(page)
  expect(sourceRequests).toEqual([])
  expect(page.url()).toBe(url)
})

test('downloads the pinned revision from the semantic quote at 1440px', async ({ page }) => {
  const issues = watchBrowserIssues(page, { readOnly: true })
  const sourceRequests = recordSourceRequests(page)
  await openSavedSession(page, preparedEvidence(), PREPARED_ANSWER, {
    documents: documentsConfig(),
    width: 1440,
  })

  const quote = await openSemanticQuote(page)
  const url = page.url()
  const button = quote.getByRole('button', { name: 'Download source revision' })
  await button.focus()
  await expect(button).toBeFocused()
  const downloadPromise = page.waitForEvent('download')
  await page.keyboard.press('Enter')
  const download = await downloadPromise
  expect(await readFile(await download.path())).toEqual(Buffer.from(PINNED_BODY))
  expect(sourceRequests).toEqual([`GET ${PINNED_HREF}`])
  expect(page.url()).toBe(url)
  await expectNoHorizontalOverflow(page)
  await page.screenshot({
    animations: 'disabled',
    path: 'test-results/e2e/semantic-quote-1440.png',
  })

  await issues.assertClean()
})

test('a denied semantic quote revision shows an error without a fallback at 390px', async ({
  page,
}) => {
  // The mocked 404 is intentional, so the issue watcher (which treats a
  // /v1/ error response as a failure) is not asserted clean here.
  const sourceRequests = recordSourceRequests(page)
  const downloads: string[] = []
  page.on('download', (download) => downloads.push(download.suggestedFilename()))
  await openSavedSession(page, preparedEvidence(), PREPARED_ANSWER, {
    documents: documentsConfig(true),
    width: 390,
  })

  const quote = await openSemanticQuote(page)
  const url = page.url()
  const button = quote.getByRole('button', { name: 'Download source revision' })
  expect((await button.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(44)
  await button.click()
  await expect(page.getByText('Failed to download this revision')).toBeVisible()
  expect(sourceRequests).toEqual([`GET ${PINNED_HREF}`])
  expect(downloads).toEqual([])
  expect(page.url()).toBe(url)
  await expectNoHorizontalOverflow(page)
  await page.screenshot({ animations: 'disabled', path: 'test-results/e2e/semantic-quote-390.png' })
})

for (const source of ['another revision', 'an external URL'] as const) {
  test(`a quote for ${source} has no saved revision action`, async ({ page }) => {
    const sourceRequests = recordSourceRequests(page)
    const evidence = preparedEvidence(
      source === 'another revision' ? 'rev-other-synthetic' : REVISION_ID,
    )
    if (source === 'an external URL') {
      evidence.preparedSegmentReferences = evidence.preparedSegmentReferences.map((segment) => ({
        ...segment,
        sourceAccess: { href: 'https://example.invalid/handbook', kind: 'external_url' },
      }))
    }
    await openSavedSession(page, evidence, PREPARED_ANSWER, {
      documents: documentsConfig(),
      width: 1440,
    })

    const quote = await openSemanticQuote(page)
    await expect(quote.getByRole('button', { name: 'Download source revision' })).toHaveCount(0)
    await expect(quote.getByRole('button', { name: 'Open source document' })).toHaveCount(0)
    await expect(quote.getByRole('link')).toHaveCount(0)
    expect(sourceRequests).toEqual([])
  })
}
