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
const documentId = '00000000-0000-7000-8000-00000000000e'
const revisionId = '00000000-0000-7000-8000-00000000000f'
const citedHref = '/v1/content/documents/handbook/source?revisionId=revision-5'
const canonicalExcerpt = 'Retention applies to all profiles.\n  Preserve the policy ID.'
const evidence: AssistantEvidenceBundle = {
  answerDisposition: 'non_terminal',
  verificationState: 'partially_supported',
  clarification: { answerCandidates: [], question: null, required: false },
  entityReferences: [],
  relationReferences: [],
  technicalFactReferences: [],
  runtimeStageSummaries: [],
  verificationWarnings: [],
  documentWindowReferences: [
    {
      executionId,
      documentId,
      revisionId,
      documentTitle: 'Published policy excerpt',
      sliceStartOffset: 24,
      sliceEndOffset: 24 + Array.from(canonicalExcerpt).length,
      excerpt: canonicalExcerpt,
      rank: 1,
      sourceAccess: null,
    },
  ],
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
      sourceAccess: null,
    },
    {
      chunkId: 'handbook-chunk',
      documentId: 'handbook',
      revisionId: 'revision-5',
      documentTitle: 'Device handbook',
      excerpt: 'Exceptions require approval.',
      executionId,
      rank: null,
      score: null,
      sourceAccess: { kind: 'stored_document', href: citedHref },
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

test.describe('citation pagination on touch screens', () => {
  test.use({ hasTouch: true, viewport: { width: 320, height: 800 } })
  test('focuses newly shown references and resets the list between answers', async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    const citations: AssistantEvidenceBundle = {
      ...evidence,
      preparedSegmentReferences: [],
      documentWindowReferences: [],
      chunkReferences: Array.from({ length: 15 }, (_, index) => ({
        ...evidence.chunkReferences[0]!,
        chunkId: `reference-${index}`,
        documentTitle: `Reference ${index + 1}`,
        excerpt: 'Retention period for profiles.',
        rank: index + 1,
      })),
      referenceSummary: { returnedCount: 15, totalCount: 27, truncated: true },
    }
    await openMockedApp(page, '/assistant', {
      authenticated: true,
      querySessions: [session],
      queryConversations: {
        [session.id]: {
          session,
          messages: [citations, evidence].map((bundle, index) => ({
            id: `answer-${index}`,
            role: 'assistant' as const,
            content: `Retention policy ${index + 1}`,
            timestamp,
            executionId: `execution-${index}`,
            evidence: bundle,
          })),
        },
      },
    })
    await selectAssistantConversation(page, session.title)
    await page.addStyleTag({ content: 'html {font-size:200% !important}' })
    const open = page.getByRole('button', { name: 'Show 15 sources' })
    const drawer = page.getByRole('dialog', { name: 'Sources · 27' })
    await open.tap()
    await expect(drawer.getByRole('article')).toHaveCount(12)
    const shown = drawer.getByRole('status')
    await expect(shown).toHaveText('Shown 12 of 27')
    const more = drawer.getByRole('button', { name: 'Show more' })
    expect((await more.boundingBox())?.height).toBeGreaterThanOrEqual(44)
    await more.tap()
    await expect(drawer.getByRole('article').nth(12)).toBeFocused()
    await expect(drawer.getByRole('article').nth(12)).toBeInViewport()
    await expect(shown).toHaveText('Shown 15 of 27')
    await shown.scrollIntoViewIfNeeded()
    await expect(shown).toBeInViewport()
    await expect(more).toHaveCount(0)
    expect(
      await drawer.evaluate((node) => node.scrollWidth - node.clientWidth),
    ).toBeLessThanOrEqual(1)
    await page.screenshot({ path: testInfo.outputPath('citations-expanded.png') })
    await page.keyboard.press('Escape')
    await expect(open).toBeFocused()
    await page.getByRole('button', { name: 'Show 4 sources' }).tap()
    const other = page.getByRole('dialog', { name: 'Sources · 4' })
    await expect(other.getByRole('article')).toHaveCount(4)
    await expect(other.getByRole('link')).toHaveCount(2)
    await other.getByRole('button', { name: 'Close' }).tap()
    await open.tap()
    await expect(drawer.getByRole('article')).toHaveCount(12)
    await expect(drawer.getByRole('button', { name: 'Close' })).toBeFocused()
    await issues.assertClean()
  })
})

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
      querySessions: [session],
      queryConversations: {
        [session.id]: {
          session,
          messages: [
            {
              id: 'retention-answer',
              role: 'assistant',
              content: `The retention period is recorded in the policy. \`${documentId}@${revisionId}\` — «![Policy example](https://wiki.example.test/example.png)»`,
              timestamp,
              executionId,
              evidence,
            },
          ],
        },
      },
    })

    const mobile = width <= 390
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    await selectAssistantConversation(page, session.title)
    const opener = page.getByRole('button', { name: 'Show 4 sources' })
    await opener.focus()
    await page.keyboard.press('Enter')

    const drawer = page.getByRole('dialog', { name: 'Sources · 4' })
    await expect(drawer).toBeVisible()
    await expect(drawer.getByRole('button', { name: 'Close' })).toBeFocused()
    const summary = drawer.locator('dl.evidence-summary')
    await expect(summary.locator('dt')).toHaveText(['Excerpt', 'Segment', 'Chunk'])
    await expect(summary.locator('dd')).toHaveText(['1', '1', '2'])
    const rowCount = await summary
      .locator(':scope > div')
      .evaluateAll((cells) => new Set(cells.map((cell) => cell.getBoundingClientRect().top)).size)
    expect(rowCount).toBe(1)
    await expect(drawer.getByText('Shown 4 of 4')).toHaveCount(0)
    expect(
      await drawer.getByText('Published policy excerpt', { exact: true }).evaluate((title) => {
        return title.getBoundingClientRect().top < window.innerHeight / 3
      }),
    ).toBe(true)
    const windowRow = drawer.getByRole('article').filter({ hasText: 'Published policy excerpt' })
    await expect(windowRow).not.toContainText(documentId)
    const reply = page.locator('.message--assistant .message-text')
    await expect(reply).not.toContainText(documentId)
    await expect(reply).toContainText('Published policy excerpt')
    await expect(reply).toContainText('Policy example')
    await expect(reply.locator('img')).toHaveCount(0)
    await expect(windowRow.getByRole('link')).toHaveCount(0)
    expect(await windowRow.locator('.evidence-exact-text').textContent()).toBe(canonicalExcerpt)
    const ranked = drawer.getByRole('article').filter({ hasText: 'Retention configuration' })
    await expect(ranked.getByText('Chunk 2')).toBeVisible()
    await expect(ranked.getByText(/71\s*%/)).toBeVisible()
    await expect(ranked.getByRole('link')).toHaveCount(0)
    const cited = drawer.getByRole('article').filter({ hasText: 'Device handbook' })
    await expect(cited.locator('.evidence-meta')).toHaveText('Chunk')
    const citedLink = cited.getByRole('link', { name: 'Open source document' })
    await expect(citedLink).toHaveAttribute('href', citedHref)
    const sourceLink = drawer.getByRole('article').filter({ hasText: longTitle }).getByRole('link')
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
    await page.keyboard.press('Tab')
    await expect(citedLink).toBeFocused()

    await page.keyboard.press('Escape')
    await expect(drawer).toBeHidden()
    await expect(opener).toBeFocused()
    await issues.assertClean()
  })
}
