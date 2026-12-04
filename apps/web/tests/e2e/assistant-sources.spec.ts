import { expect, test } from '@playwright/test'

import type { AssistantEvidenceBundle } from '../../src/shared/api/generated'
import { openMockedApp, selectAssistantConversation, watchBrowserIssues } from './mock-app'

const timestamp = '2026-11-20T09:00:00.000Z'
const session = {
  id: 'citation-reading',
  title: 'Reading the retention policy',
  libraryId: 'library-demo-1',
  workspaceId: 'workspace-alpha',
  conversationState: 'active',
  createdAt: timestamp,
  updatedAt: timestamp,
  turnCount: 1,
}
const executionId = 'citation-execution'
const sourceHref = '/v1/content/documents/retention-policy/source?revisionId=revision-4'
const longTitle = 'retention-policy-revision-'.repeat(9)
const longExcerpt = 'devicePolicyIdentifier'.repeat(11)
const evidence: AssistantEvidenceBundle = {
  answerDisposition: 'non_terminal',
  verificationState: 'partially_supported',
  clarification: { answerCandidates: [], question: null, required: false },
  entityReferences: [],
  relationReferences: [],
  technicalFactReferences: [],
  runtimeStageSummaries: [],
  verificationWarnings: [],
  preparedSegmentReferences: [
    {
      blockKind: 'paragraph',
      documentId: 'retention-policy',
      documentTitle: longTitle,
      executionId,
      headingTrail: ['Retention policy'],
      rank: 1,
      revisionId: 'revision-4',
      score: 0.82,
      sectionPath: ['Retention policy'],
      segmentId: 'retention-segment',
      sourceAccess: { href: sourceHref, kind: 'stored_document' },
    },
  ],
  chunkReferences: [
    {
      chunkId: 'retention-chunk',
      documentTitle: 'Retention configuration',
      excerpt: longExcerpt,
      executionId,
      rank: 2,
      score: 0.71,
      sectionPath: ['Device settings'],
    },
  ],
  runtimeSummary: {
    acceptedAt: timestamp,
    completedAt: timestamp,
    lifecycleState: 'completed',
    parallelActionLimit: 1,
    policySummary: { allowCount: 0, recentDecisions: [], rejectCount: 0, terminateCount: 0 },
    runtimeExecutionId: executionId,
    turnBudget: 1,
    turnCount: 1,
  },
}

for (const [width, theme] of [
  [1440, 'light'],
  [1440, 'dark'],
  [390, 'light'],
  [390, 'dark'],
  [320, 'light'],
  [320, 'dark'],
] as const) {
  test(`keeps long citations and their keyboard action readable at ${width}px in ${theme}`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ height: 900, width })
    await page.emulateMedia({ reducedMotion: 'reduce' })
    await page.addInitScript((theme) => {
      localStorage.setItem('ironrag.v1.locale', 'en')
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
    }, theme)
    await openMockedApp(page, '/assistant', {
      authenticated: true,
      telemetryConsent: 'denied',
      querySessions: [session],
      queryConversations: {
        [session.id]: {
          session,
          messages: [
            {
              id: 'retention-answer',
              role: 'assistant',
              content: 'The retention period is recorded in the policy.',
              timestamp,
              executionId,
              evidence,
            },
          ],
        },
      },
    })

    const mobile = width <= 390
    await selectAssistantConversation(page, session.title)
    const opener = page.getByRole('button', { name: 'Show 2 sources' })
    await opener.focus()
    await page.keyboard.press('Enter')

    const drawer = page.getByRole('dialog', { name: 'Sources · 2' })
    await expect(drawer).toBeVisible()
    await expect(drawer.getByRole('button', { name: 'Close' })).toBeFocused()
    const summary = drawer.locator('dl.evidence-summary')
    await expect(summary.locator('dt')).toHaveText([
      'Chunk',
      'Segment',
      'Fact',
      'Entity',
      'Relation',
    ])
    await expect(summary.locator('dd')).toHaveText(['1', '1', '0', '0', '0'])
    const rowCount = await summary
      .locator(':scope > div')
      .evaluateAll((cells) => new Set(cells.map((cell) => cell.getBoundingClientRect().top)).size)
    expect(rowCount).toBe(mobile ? 2 : 1)
    expect(
      await drawer.getByText(longTitle, { exact: true }).evaluate((title) => {
        return title.getBoundingClientRect().top < window.innerHeight / 3
      }),
    ).toBe(true)
    const sourceLink = drawer.getByRole('link', { name: 'Open source document' })
    await page.keyboard.press('Tab')
    await expect(sourceLink).toBeFocused()
    await expect(sourceLink).toHaveAttribute('href', sourceHref)
    await page.evaluate(() => document.fonts.ready)

    for (const text of [longTitle, longExcerpt]) {
      const content = drawer.getByText(text, { exact: true })
      const metrics = await content.evaluate((element) => {
        const bounds = element.getBoundingClientRect()
        const range = document.createRange()
        range.selectNodeContents(element)
        const lines = [...range.getClientRects()]
        return {
          fontSize: Number.parseFloat(getComputedStyle(element).fontSize),
          fits: lines.every((line) => line.left >= bounds.left && line.right <= bounds.right + 1),
        }
      })
      expect.soft(metrics.fits).toBe(true)
      expect.soft(metrics.fontSize).toBeGreaterThanOrEqual(14)
    }
    const linkBounds = await sourceLink.boundingBox()
    expect.soft(linkBounds?.height).toBeGreaterThanOrEqual(mobile ? 44 : 36)
    await page.screenshot({ path: testInfo.outputPath(`sources-${width}-${theme}.png`) })

    await page.keyboard.press('Escape')
    await expect(drawer).toBeHidden()
    await expect(opener).toBeFocused()
    await issues.assertClean()
  })
}
