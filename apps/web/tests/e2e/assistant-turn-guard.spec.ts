import { expect, test } from '@playwright/test'
import { guardAssistantTurn, requireSingleAssistantRun } from '../../visual-qa/scope'

test.use({ serviceWorkers: 'block' })

test('paid runs reject retries and repetitions before the first attempt', () => {
  const info = test.info()
  const project = { ...info.project, retries: 0, repeatEach: 1 }
  const first = { ...info, project, retry: 0, repeatEachIndex: 0 }
  requireSingleAssistantRun(first)
  for (const change of [
    { project: { ...project, retries: 1 } },
    { project: { ...project, repeatEach: 2 } },
    { retry: 1 },
    { repeatEachIndex: 1 },
  ]) {
    expect(() => requireSingleAssistantRun({ ...first, ...change })).toThrow(/live assistant/)
  }
})

for (const scenario of [
  'wrong library',
  'known session',
  'wrong turn',
  'duplicate',
  'single turn',
]) {
  test(`the live turn guard checks the request before forwarding: ${scenario}`, async ({
    page,
  }) => {
    const now = new Date().toISOString()
    const session = {
      id: crypto.randomUUID(),
      workspaceId: 'workspace',
      libraryId: scenario === 'wrong library' ? 'other' : 'library',
      conversationState: 'active',
      title: '',
      turnCount: 0,
      createdAt: now,
      updatedAt: now,
    }
    let forwarded = 0
    await page.route('**/*', (route) => {
      if (route.request().url().endsWith('/sessions')) {
        return route.fulfill({ status: 201, json: session })
      }
      if (route.request().url().endsWith('/turns')) forwarded++
      return route.fulfill({ status: 200, contentType: 'text/html', body: '' })
    })
    await page.goto('/assistant')
    const previous = scenario === 'known session' ? [session] : []
    const guard = await guardAssistantTurn(page, 'workspace', 'library', 'Test', previous)
    const target = scenario === 'wrong turn' ? crypto.randomUUID() : session.id
    const accepted = guard.created.then(
      () => true,
      () => false,
    )
    const single = scenario === 'single turn'
    const response = single ? guard.waitForTurn() : undefined
    const statuses = await page.evaluate(
      async ({ id, single }) => {
        await fetch('/v1/query/libraries/library/sessions', { method: 'POST' })
        const post = () =>
          fetch(`/v1/query/sessions/${id}/turns`, {
            method: 'POST',
            body: JSON.stringify({ contentText: 'Test' }),
          }).then(
            (response) => response.status,
            () => 0,
          )
        return Promise.all(single ? [post()] : [post(), post()])
      },
      { id: target, single },
    )
    if (response) {
      expect((await response).url()).toBe(await guard.created)
      expect(statuses).toEqual([200])
      expect(forwarded).toBe(1)
      guard.assertSingleTurn()
      return
    }
    expect(await accepted).toBe(scenario === 'duplicate' || scenario === 'wrong turn')
    expect(forwarded).toBe(scenario === 'duplicate' ? 1 : 0)
    expect(statuses.sort((a, b) => a - b)).toEqual([0, scenario === 'duplicate' ? 200 : 0])
    expect(guard.assertSingleTurn).toThrow()
  })
}
