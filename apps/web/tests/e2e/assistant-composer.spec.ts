import { expect, test, type Page } from '@playwright/test'

import type { BrowserMockConfig } from '../../src/shared/api/mocks/e2e'
import { openMockedApp, selectAssistantConversation } from './mock-app'

const MEDIUM_TEXT = Array.from(
  { length: 4 },
  (_, index) => `Medium line ${index + 1}: short sentence that fits without internal scrolling.`,
).join('\n')
const LONG_TEXT = Array.from(
  { length: 18 },
  (_, index) =>
    `Line ${index + 1}: a wrapped sentence that keeps going for a while so the composer has to reflow instead of hiding text.`,
).join('\n')
const REFLOW_TEXT =
  'A single paragraph without hard line breaks that has to wrap differently as the conversation column narrows, which is exactly the case the field must remeasure instead of keeping its old height.'
const ELEVEN_LINE_TEXT = Array.from(
  { length: 11 },
  (_, index) => `Draft line ${index + 1}: a concise sentence that stays on one row.`,
).join('\n')
const OVERSIZED_TEXT = Array.from(
  { length: 40 },
  (_, index) =>
    `Pasted line ${index + 1}: a deliberately oversized block that must scroll inside the capped field.`,
).join('\n')

const transportSession = {
  conversationState: 'active',
  createdAt: '2026-01-01T00:00:00Z',
  id: 'transport-session',
  libraryId: 'library-demo-1',
  title: 'Transport test conversation',
  turnCount: 0,
  updatedAt: '2026-01-01T00:00:00Z',
  workspaceId: 'workspace-alpha',
} as const

async function openAssistant(
  page: Page,
  {
    width,
    height,
    theme = 'light',
    prompt,
    queryTurn,
  }: {
    width: number
    height: number
    theme?: 'light' | 'dark'
    prompt?: string
    queryTurn?: BrowserMockConfig['queryTurn']
  },
) {
  await page.setViewportSize({ width, height })
  await page.addInitScript((selectedTheme) => {
    localStorage.setItem('ironrag.v1.locale', 'en')
    localStorage.setItem('ironrag.v1.theme', JSON.stringify(selectedTheme))
  }, theme)
  const path = prompt ? `/assistant?prompt=${encodeURIComponent(prompt)}` : '/assistant'
  await openMockedApp(page, path, {
    authenticated: true,
    telemetryConsent: 'denied',
    ...(queryTurn
      ? {
          queryTurn,
          querySessions: [transportSession],
          queryConversations: {
            [transportSession.id]: { session: transportSession, messages: [] },
          },
        }
      : {}),
  })
  const textarea = page.locator('.composer textarea')
  await expect(textarea).toBeVisible()
  return textarea
}

async function openTransportTest(
  page: Page,
  width: number,
  queryTurn: BrowserMockConfig['queryTurn'],
) {
  const turnPath = `/v1/query/sessions/${transportSession.id}/turns`
  const posts: unknown[] = []
  const executionReads: string[] = []
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname
    if (/^\/v1\/query\/sessions\/[^/]+\/turns$/.test(pathname) && request.method() === 'POST') {
      posts.push(request.postDataJSON())
    } else if (pathname.startsWith('/v1/query/executions/')) {
      executionReads.push(`${request.method()} ${pathname}`)
    }
  })
  const textarea = await openAssistant(page, { width, height: 844, queryTurn })
  await selectAssistantConversation(page, transportSession.title)
  const expectTurn = () =>
    page.waitForResponse(
      (response) =>
        new URL(response.url()).pathname === turnPath && response.request().method() === 'POST',
    )
  return { textarea, posts, executionReads, expectTurn }
}

async function settle(page: Page) {
  await page.evaluate(() => document.fonts.ready)
  await page.evaluate(async () => {
    const transitions = document
      .getAnimations()
      .filter((animation) => animation instanceof CSSTransition)
    await Promise.all(transitions.map((animation) => animation.finished.catch(() => undefined)))
  })
  await page.evaluate(
    () =>
      new Promise<void>((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
      ),
  )
}

async function composerMetrics(page: Page) {
  return page.locator('.composer textarea').evaluate((element) => {
    const textarea = element as HTMLTextAreaElement
    const rect = textarea.getBoundingClientRect()
    const list = document.querySelector('.message-list')!.getBoundingClientRect()
    const send = document.querySelector('.composer button')!.getBoundingClientRect()
    const content = document.querySelector('.page-content') as HTMLElement
    const style = getComputedStyle(textarea)
    return {
      height: rect.height,
      clientHeight: textarea.clientHeight,
      scrollHeight: textarea.scrollHeight,
      scrollTop: textarea.scrollTop,
      lineHeight: Number.parseFloat(style.lineHeight),
      fontSize: Number.parseFloat(style.fontSize),
      listHeight: list.height,
      sendWidth: send.width,
      sendHeight: send.height,
      sendBottom: send.bottom,
      textareaBottom: rect.bottom,
      sendVisible:
        send.width > 0 && send.height > 0 && send.top >= 0 && send.bottom <= window.innerHeight,
      horizontalOverflow: document.documentElement.scrollWidth > window.innerWidth,
      pageScrolls: content.scrollHeight > content.clientHeight,
      theme: document.documentElement.getAttribute('data-theme'),
    }
  })
}

test('the composer follows the draft and shrinks again after clearing', async ({ page }) => {
  const textarea = await openAssistant(page, { width: 1440, height: 900 })
  const send = page.getByRole('button', { name: 'Send', exact: true })

  const empty = await composerMetrics(page)
  expect(empty.height).toBeLessThanOrEqual(48)
  expect(empty.scrollHeight).toBeLessThanOrEqual(empty.clientHeight + 1)
  await expect(send).toBeDisabled()
  await textarea.focus()
  await expect(page.locator('.composer')).toHaveCSS('outline-style', 'solid')
  await page.screenshot({ path: 'test-results/e2e/assistant-composer-focus.png' })

  // Eleven rows fit on a tall desktop: the old 170px ceiling is gone and
  // nothing scrolls while the chat still has room.
  await textarea.fill(ELEVEN_LINE_TEXT)
  const tall = await composerMetrics(page)
  expect(tall.height).toBeGreaterThan(170)
  expect(tall.height).toBeGreaterThanOrEqual(10 * tall.lineHeight)
  expect(tall.height).toBeLessThanOrEqual(14 * tall.lineHeight + 1)
  expect(tall.height).toBeLessThanOrEqual(900 * 0.3 + 1)
  expect(tall.scrollHeight).toBeLessThanOrEqual(tall.clientHeight + 1)
  // The action keeps its square size and tracks the bottom edge instead of
  // stretching into a tall bar beside the draft.
  expect(tall.sendHeight).toBe(empty.sendHeight)
  expect(tall.sendHeight).toBeLessThanOrEqual(44)
  expect(Math.abs(tall.sendBottom - tall.textareaBottom)).toBeLessThanOrEqual(1)
  await expect(send).toBeEnabled()
  await settle(page)
  await page.screenshot({ path: 'test-results/e2e/assistant-composer-tall-draft.png' })

  // An oversized paste is capped by the text-relative and viewport limits.
  await textarea.fill(OVERSIZED_TEXT)
  const capped = await composerMetrics(page)
  expect(capped.height).toBeLessThanOrEqual(14 * capped.lineHeight + 1)
  expect(capped.height).toBeLessThanOrEqual(900 * 0.3 + 1)
  expect(capped.scrollHeight).toBeGreaterThan(capped.clientHeight)
  expect(capped.scrollTop + capped.clientHeight).toBeGreaterThanOrEqual(capped.scrollHeight - 1)
  expect(capped.sendVisible).toBe(true)
  expect(capped.horizontalOverflow).toBe(false)
  await settle(page)
  await page.screenshot({ path: 'test-results/e2e/assistant-composer-oversized.png' })

  // Typing at the cap must keep the caret's line in view instead of resetting
  // the field to the top.
  await textarea.press('Control+End')
  await page.keyboard.type('X')
  await expect
    .poll(async () => {
      const metrics = await composerMetrics(page)
      return metrics.scrollTop + metrics.clientHeight >= metrics.scrollHeight - 1
    })
    .toBe(true)

  await textarea.fill('')
  await expect.poll(async () => (await composerMetrics(page)).height).toBeLessThanOrEqual(48)
  await expect(send).toBeDisabled()
  await settle(page)
  await page.screenshot({ path: 'test-results/e2e/assistant-composer-cleared.png' })
})

test('the cap keeps history and the send button usable on a short screen', async ({ page }) => {
  const textarea = await openAssistant(page, { width: 800, height: 420 })
  await textarea.fill(LONG_TEXT)

  const metrics = await composerMetrics(page)
  expect(metrics.height).toBeLessThanOrEqual(420 * 0.3 + 1)
  expect(metrics.scrollHeight).toBeGreaterThan(metrics.clientHeight)
  expect(metrics.listHeight).toBeGreaterThan(40)
  expect(metrics.sendVisible).toBe(true)
  expect(metrics.pageScrolls).toBe(false)
  expect(metrics.horizontalOverflow).toBe(false)
  await settle(page)
  await page.screenshot({ path: 'test-results/e2e/assistant-composer-short-screen.png' })
})

for (const theme of ['light', 'dark'] as const) {
  test(`the long draft stays capped at phone width in the ${theme} theme`, async ({ page }) => {
    const textarea = await openAssistant(page, { width: 390, height: 844, theme })
    const send = page.getByRole('button', { name: 'Send', exact: true })
    await textarea.fill(LONG_TEXT)
    await expect(send).toBeEnabled()

    const metrics = await composerMetrics(page)
    expect(metrics.theme).toBe(theme)
    expect(metrics.height).toBeLessThanOrEqual(844 * 0.3 + 1)
    expect(metrics.scrollHeight).toBeGreaterThan(metrics.clientHeight)
    expect(metrics.listHeight).toBeGreaterThan(80)
    expect(metrics.sendVisible).toBe(true)
    expect(metrics.sendWidth).toBeGreaterThanOrEqual(44)
    expect(metrics.sendHeight).toBeGreaterThanOrEqual(44)
    expect(metrics.sendHeight).toBeLessThanOrEqual(48)
    expect(metrics.fontSize).toBeGreaterThanOrEqual(16)
    expect(metrics.horizontalOverflow).toBe(false)
    await settle(page)
    await page.screenshot({ path: `test-results/e2e/assistant-composer-phone-${theme}.png` })
  })
}

test('a programmatic prompt grows the field and a width change remeasures it', async ({ page }) => {
  const textarea = await openAssistant(page, { width: 1440, height: 900, prompt: MEDIUM_TEXT })
  const deepLink = await composerMetrics(page)
  expect(deepLink.height).toBeGreaterThan(60)

  await textarea.fill(REFLOW_TEXT)
  const wide = await composerMetrics(page)
  await page.setViewportSize({ width: 900, height: 900 })
  await expect.poll(async () => (await composerMetrics(page)).height).toBeGreaterThan(wide.height)
  const narrow = await composerMetrics(page)
  expect(narrow.scrollHeight).toBeLessThanOrEqual(narrow.clientHeight + 1)
  expect(narrow.height).toBeLessThanOrEqual(14 * narrow.lineHeight + 1)
  expect(narrow.horizontalOverflow).toBe(false)
})

test.describe('coarse pointer', () => {
  test.use({ hasTouch: true, viewport: { width: 1024, height: 900 } })

  test('the send target and field text grow for touch without widening the layout', async ({
    page,
  }) => {
    const textarea = await openAssistant(page, { width: 1024, height: 900 })
    await textarea.fill('Touch target check')

    const metrics = await composerMetrics(page)
    expect(metrics.sendWidth).toBeGreaterThanOrEqual(44)
    expect(metrics.sendHeight).toBeGreaterThanOrEqual(44)
    expect(metrics.sendHeight).toBeLessThanOrEqual(48)
    expect(metrics.fontSize).toBeGreaterThanOrEqual(16)
    expect(metrics.horizontalOverflow).toBe(false)
  })
})

test('Enter sends once and Shift+Enter adds a line', async ({ page }) => {
  const textarea = await openAssistant(page, { width: 1440, height: 900 })
  const turnRequests: string[] = []
  page.on('request', (request) => {
    if (request.method() === 'POST' && request.url().includes('/turns')) {
      turnRequests.push(request.url())
    }
  })
  await page.route('**/v1/query/sessions/*/turns', (route) =>
    route.fulfill({ status: 200, contentType: 'text/event-stream', body: '' }),
  )

  await textarea.fill('First line')
  await page.keyboard.press('Shift+Enter')
  await page.keyboard.type('Second line')
  await expect(textarea).toHaveValue('First line\nSecond line')
  expect(turnRequests).toHaveLength(0)

  await page.keyboard.press('Enter')
  await expect(textarea).toHaveValue('')
  await expect.poll(() => turnRequests.length).toBe(1)
})

const acceptedExecution = '0192f0aa-0000-7000-8000-000000000042'
const queryQuestion = 'Synthetic question about the manual'

const transportExecution = {
  execution: {
    id: acceptedExecution,
    conversationId: transportSession.id,
    requestTurnId: 'question',
  },
  requestTurn: {
    id: 'question',
    conversationId: transportSession.id,
    turnKind: 'user',
    createdAt: transportSession.createdAt,
    contentText: queryQuestion,
  },
  runtimeSummary: {
    acceptedAt: transportSession.createdAt,
    completedAt: transportSession.createdAt,
  },
  runtimeStageSummaries: [],
  verificationWarnings: [],
  chunkReferences: [],
  preparedSegmentReferences: [],
  documentWindowReferences: [],
  technicalFactReferences: [],
  entityReferences: [],
  relationReferences: [],
}

for (const testCase of [
  { title: 'without an execution ID', width: 1440, accepted: false },
  {
    title: 'with a malformed completion and an unavailable execution',
    width: 390,
    accepted: true,
    frame: 'data: {"type":"completed","detail":{"execution":{}}}\n\n',
  },
]) {
  test(`an interrupted turn offers no resubmission ${testCase.title}`, async ({
    page,
  }, testInfo) => {
    const { textarea, posts, executionReads, expectTurn } = await openTransportTest(
      page,
      testCase.width,
      {
        kind: 'stream',
        ...(testCase.accepted ? { acceptedExecutionId: acceptedExecution } : {}),
        ...(testCase.frame ? { frame: testCase.frame } : {}),
      },
    )
    await textarea.fill(queryQuestion)
    const response = expectTurn()
    await textarea.press('Enter')
    expect((await response).headers()['x-ironrag-query-execution-id'] ?? null).toBe(
      testCase.accepted ? acceptedExecution : null,
    )

    const failure = page.locator('.message--assistant').last().getByRole('alert')
    await expect(failure).toBeVisible()
    await expect(page.getByRole('button', { name: 'Retry', exact: true })).toHaveCount(0)
    await expect(failure).toHaveText(
      'The connection was interrupted. The result could not be confirmed.',
    )
    expect(posts).toEqual([{ contentText: queryQuestion }])
    expect(executionReads).toEqual(
      testCase.accepted ? [`GET /v1/query/executions/${acceptedExecution}`] : [],
    )
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(testCase.width)
    await page.screenshot({ path: testInfo.outputPath('interrupted-turn.png') })
  })
}

test('a definite pre-stream rejection still supports explicit retry', async ({ page }) => {
  const { textarea, posts, executionReads, expectTurn } = await openTransportTest(page, 1440, {
    kind: 'temporarily-unavailable',
  })
  await textarea.fill(queryQuestion)
  const firstTurn = expectTurn()
  await textarea.press('Enter')
  expect((await firstTurn).status()).toBe(503)

  const failure = page.locator('.message--assistant').last().getByRole('alert')
  await expect(failure).toContainText(
    'The assistant is temporarily unavailable. Try again shortly.',
  )
  const retry = failure.getByRole('button', { name: 'Retry', exact: true })
  await expect(retry).toBeEnabled()
  expect(posts).toEqual([{ contentText: queryQuestion }])

  const secondTurn = expectTurn()
  await retry.press('Enter')
  expect((await secondTurn).status()).toBe(503)
  expect(posts).toEqual([{ contentText: queryQuestion }, { contentText: queryQuestion }])
  expect(executionReads).toEqual([])
})

test('a refused model call produces one alert and no retry', async ({ page }) => {
  const { textarea, posts, executionReads, expectTurn } = await openTransportTest(page, 390, {
    kind: 'stream',
    acceptedExecutionId: acceptedExecution,
    frame:
      'data: {"type":"failed","code":"query_provider_admission_refused","message":"internal policy detail"}\n\n',
  })
  await textarea.fill(queryQuestion)
  const turn = expectTurn()
  await textarea.press('Enter')
  expect((await turn).ok()).toBe(true)

  const reply = page.locator('.message--assistant').last()
  await expect(reply.getByRole('alert')).toHaveText(
    'The server refused the model call. Contact your administrator.',
  )
  await expect(reply.getByRole('alert')).toHaveCount(1)
  await expect(reply.getByRole('button', { name: 'Retry', exact: true })).toHaveCount(0)
  await expect(reply).not.toContainText(/internal policy detail|query_provider_admission_refused/)
  expect(posts).toEqual([{ contentText: queryQuestion }])
  expect(executionReads).toEqual([])
})

for (const { width, recover } of [
  { width: 1440, recover: false },
  { width: 390, recover: true },
]) {
  test(`an unconfirmed answer is stated once and is not replayed at ${width}px`, async ({
    page,
  }, testInfo) => {
    const { textarea, posts, executionReads, expectTurn } = await openTransportTest(page, width, {
      kind: 'stream',
      acceptedExecutionId: acceptedExecution,
      ...(recover
        ? {
            executionReadback: {
              ...transportExecution,
              execution: {
                ...transportExecution.execution,
                lifecycleState: 'failed',
                failureCode: 'query_answer_unverified',
                responseTurnId: null,
              },
              responseTurn: null,
              verificationState: 'failed',
            },
          }
        : {
            frame:
              'data: {"type":"failed","code":"query_answer_unverified","message":"internal verifier detail"}\n\n',
          }),
    })
    await textarea.fill(queryQuestion)
    const turn = expectTurn()
    await textarea.press('Enter')
    expect((await turn).ok()).toBe(true)

    const reply = page.locator('.message--assistant').last()
    await expect(reply.getByRole('alert')).toHaveText(
      'The answer could not be confirmed against the available sources.',
    )
    await expect(reply.getByRole('alert')).toHaveCount(1)
    await expect(reply.getByRole('button', { name: 'Retry', exact: true })).toHaveCount(0)
    await expect(reply).not.toContainText(/internal verifier detail|query_answer_unverified/)
    await page.getByRole('button', { name: 'User menu', exact: true }).click()
    await page.getByRole('menuitemradio', { name: 'Русский', exact: true }).click()
    await expect(reply.getByRole('alert')).toHaveText(
      'Не удалось подтвердить ответ по доступным источникам.',
    )
    await expect(reply.getByRole('alert')).toHaveCount(1)
    await expect(reply.getByRole('button')).toHaveCount(0)
    expect(posts).toEqual([{ contentText: queryQuestion }])
    expect(executionReads).toEqual(recover ? [`GET /v1/query/executions/${acceptedExecution}`] : [])
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await page.screenshot({ path: testInfo.outputPath(`answer-unverified-${width}.png`) })
  })
}

test('a failed first send restores the draft without trying to submit a turn', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.addInitScript(() => localStorage.setItem('ironrag.v1.locale', 'en'))
  const posts: string[] = []
  page.on('request', (request) => {
    const path = new URL(request.url()).pathname
    if (request.method() === 'POST' && path.startsWith('/v1/query/')) posts.push(path)
  })
  await openMockedApp(page, '/assistant', {
    authenticated: true,
    telemetryConsent: 'denied',
    querySessionCreation: 'unavailable',
  })

  const draft = 'A draft that never reached the model.'
  const textarea = page.locator('.composer textarea')
  const send = page.getByRole('button', { name: 'Send', exact: true })
  await textarea.fill(draft)
  await send.click()

  const alert = page.getByRole('alert')
  await expect(alert).toHaveText('The assistant is temporarily unavailable. Try again shortly.')
  await expect(page.locator('.chat-composer').getByRole('alert')).toBeVisible()
  await expect(textarea).toHaveValue(draft)
  await expect(send).toBeEnabled()
  await expect(page.locator('.message-list').getByText(draft, { exact: true })).toHaveCount(0)
  expect(posts).toEqual([`/v1/query/libraries/${transportSession.libraryId}/sessions`])
})

test('a new conversation outside the selected library never receives the draft', async ({
  page,
}) => {
  const turns: string[] = []
  page.on('request', (request) => {
    if (request.method() === 'POST' && request.url().endsWith('/turns')) turns.push(request.url())
  })
  await page.addInitScript(() => localStorage.setItem('ironrag.v1.locale', 'en'))
  await openMockedApp(page, '/assistant', {
    authenticated: true,
    telemetryConsent: 'denied',
    querySessionCreation: { ...transportSession, id: crypto.randomUUID(), libraryId: 'other' },
  })
  const textarea = page.locator('.composer textarea')
  await textarea.fill(queryQuestion)
  await page.getByRole('button', { name: 'Send', exact: true }).click()
  await expect(page.locator('.chat-composer').getByRole('alert')).toBeVisible()
  await expect(textarea).toHaveValue(queryQuestion)
  expect(turns).toEqual([])
})

test('changing conversations cannot carry a failed question or retry into the next transcript', async ({
  page,
}) => {
  const other = { ...transportSession, id: 'saved-conversation', title: 'Saved conversation' }
  const answer = 'Only conversation B contains this answer.'
  const posts: string[] = []
  page.on('request', (request) => {
    const path = new URL(request.url()).pathname
    if (request.method() === 'POST' && path.endsWith('/turns')) posts.push(path)
  })
  await page.addInitScript(() => localStorage.setItem('ironrag.v1.locale', 'en'))
  await openMockedApp(page, '/assistant', {
    authenticated: true,
    telemetryConsent: 'denied',
    queryTurn: { kind: 'temporarily-unavailable' },
    querySessions: [transportSession, other],
    queryConversations: {
      [transportSession.id]: { session: transportSession, messages: [] },
      [other.id]: {
        session: other,
        messages: [
          { id: 'answer-b', role: 'assistant', content: answer, timestamp: other.updatedAt },
        ],
      },
    },
  })
  await selectAssistantConversation(page, transportSession.title)
  const textarea = page.locator('.composer textarea')
  await textarea.fill('Only conversation A should receive this question.')
  await page.getByRole('button', { name: 'Send', exact: true }).click()
  await expect(page.locator('.message-list').getByRole('button', { name: 'Retry' })).toBeEnabled()

  await selectAssistantConversation(page, other.title)
  await expect(page.getByText(answer, { exact: true })).toBeVisible()
  await expect(page.locator('.message-list').getByRole('alert')).toHaveCount(0)
  await expect(page.getByText('Only conversation A should receive this question.')).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Retry', exact: true })).toHaveCount(0)
  expect(posts).toEqual([`/v1/query/sessions/${transportSession.id}/turns`])
})

test('a completed turn renders a useful answer after exactly one POST', async ({
  page,
}, testInfo) => {
  const answer = 'The manual says to test restoration before changing the retention period.'
  const time = transportSession.createdAt
  const conversationId = transportSession.id
  const detail = {
    ...transportExecution,
    execution: {
      ...transportExecution.execution,
      lifecycleState: 'completed',
      responseTurnId: 'answer',
    },
    responseTurn: {
      id: 'answer',
      conversationId,
      turnKind: 'assistant',
      createdAt: time,
      executionId: acceptedExecution,
      contentText: answer,
    },
    verificationState: 'verified',
    answerDisposition: 'factual_ready',
  }
  const { textarea, posts, executionReads, expectTurn } = await openTransportTest(page, 1440, {
    kind: 'stream',
    acceptedExecutionId: acceptedExecution,
    frame: `data: ${JSON.stringify({ type: 'completed', detail })}\n\n`,
  })
  await textarea.fill(queryQuestion)
  const turn = expectTurn()
  await textarea.press('Enter')
  expect((await turn).ok()).toBe(true)
  await expect(page.locator('.message-body').getByText(answer, { exact: true })).toBeVisible()
  await expect(page.locator('.message-list').getByRole('alert')).toHaveCount(0)
  await expect(textarea).toHaveValue('')
  expect(posts).toEqual([{ contentText: queryQuestion }])
  expect(executionReads).toEqual([])
  await page.screenshot({ path: testInfo.outputPath('completed-assistant-turn.png') })
})

test('an IME composition Enter does not send the half-typed question', async ({ page }) => {
  const textarea = await openAssistant(page, { width: 1440, height: 900 })
  const turnRequests: string[] = []
  page.on('request', (request) => {
    if (request.method() === 'POST' && request.url().includes('/turns')) {
      turnRequests.push(request.url())
    }
  })
  await page.route('**/v1/query/sessions/*/turns', (route) =>
    route.fulfill({ status: 200, contentType: 'text/event-stream', body: '' }),
  )

  await textarea.fill('Half-typed question')
  await textarea.dispatchEvent('keydown', { key: 'Enter', code: 'Enter', isComposing: true })
  await expect(textarea).toHaveValue('Half-typed question')
  expect(turnRequests).toHaveLength(0)

  // The same synthetic path without a composition must send, so the guard
  // above is proven to be the reason nothing was submitted.
  await textarea.dispatchEvent('keydown', { key: 'Enter', code: 'Enter', isComposing: false })
  await expect(textarea).toHaveValue('')
  await expect.poll(() => turnRequests.length).toBe(1)
})
