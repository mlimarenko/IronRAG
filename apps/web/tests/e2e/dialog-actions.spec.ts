import { expect, test, type Locator, type Page } from '@playwright/test'

import type {
  AiAccountResponse,
  AiBindingResponse,
  ModelCatalogEntryResponse,
  ProviderCatalogEntryResponse,
} from '../../src/shared/api/generated'
import type { AiMockConfig } from '../../src/shared/api/mocks/e2e'
import { catalogLibrary } from '../../src/shared/api/mocks/fixtures/catalog-library'
import { BINDING_PURPOSES } from '../../src/features/admin/model/aiConfig'
import { chooseOption, contrast, failDeletes, openMockedApp, watchBrowserIssues } from './mock-app'

const PROVIDER_ID = 'provider-mock'
const ACCOUNT_ID = 'account-mock'
const MODEL_ID = 'model-mock'

const provider: ProviderCatalogEntryResponse = {
  apiKeyRequired: true,
  apiStyle: 'chat-completions',
  baseUrlPolicy: {
    allowOverride: false,
    allowPrivateNetwork: false,
    requireHttps: true,
    trimSuffixes: [],
  },
  baseUrlRequired: false,
  capabilities: {
    chat: 'supported',
    embeddings: 'supported',
    modelDiscovery: 'supported',
    streaming: 'supported',
    tools: 'supported',
    vision: 'unsupported',
  },
  credentialPolicy: {
    apiKeyRequired: true,
    baseUrlMode: 'fixed',
    baseUrlRequired: false,
    validationMode: 'model_list',
  },
  defaultBaseUrl: 'https://provider.example/v1',
  displayName: 'Mock Provider',
  id: PROVIDER_ID,
  lifecycleState: 'active',
  modelDiscovery: { mode: 'shared', paths: [] },
  providerKind: 'openai-compatible',
  purposeGaps: [],
  runtime: {
    authScheme: 'bearer',
    chatPath: '/chat/completions',
    embeddingsPath: '/embeddings',
    kind: 'openai_compatible',
    modelsPath: '/models',
    structuredOutput: 'json_object',
    tokenLimitParameter: 'max_tokens',
  },
  uiHints: {},
}

const model: ModelCatalogEntryResponse = {
  allowedBindingPurposes: [
    'extract_text',
    'extract_graph',
    'embed_chunk',
    'query_compile',
    'query_answer',
    'agent',
  ],
  availabilityState: 'available',
  availableAccountIds: [ACCOUNT_ID],
  contextWindow: 8192,
  id: MODEL_ID,
  lifecycleState: 'active',
  maxOutputTokens: 2048,
  metadataJson: {},
  modelName: 'mock/chat',
  pricing: {
    cacheWriteInputPricePer1m: '0',
    cachedInputPricePer1m: '0',
    currencyCode: 'USD',
    inputPricePer1m: '0',
    outputPricePer1m: '0',
  },
  providerCatalogId: PROVIDER_ID,
}

/**
 * The override dialog's body must overflow, or the scroll assertion below
 * proves nothing. The picker renders the catalog rows from `/v1/ai/models`
 * (the `available-models` handler stays empty and is not this list's source),
 * and the model picker has a paginated table. One model leaves the body only
 * marginally taller than its viewport; twelve models exercise the compact
 * page limit, and expanding the parameters makes overflow deterministic.
 */
const models: ModelCatalogEntryResponse[] = [
  model,
  ...Array.from({ length: 11 }, (_, index) => ({
    ...model,
    id: `${MODEL_ID}-${index + 2}`,
    modelName: `mock/chat-${index + 2}`,
  })),
]

const account: AiAccountResponse = {
  apiKeySummary: 'configured',
  createdAt: '2026-01-01T00:00:00Z',
  credentialState: 'active',
  id: ACCOUNT_ID,
  label: 'Mock account',
  providerCatalogId: PROVIDER_ID,
  scopeKind: 'instance',
  updatedAt: '2026-01-01T00:00:00Z',
}

/** The library inherits this instance binding; editing creates a local override. */
const instanceBinding: AiBindingResponse = {
  accountId: ACCOUNT_ID,
  bindingPurpose: 'query_answer',
  bindingState: 'active',
  extraParametersJson: null,
  id: 'binding-instance-1',
  modelCatalogId: MODEL_ID,
  providerCatalogId: PROVIDER_ID,
  scopeKind: 'instance',
}

const ai: AiMockConfig = {
  providers: [provider],
  models,
  accounts: [account],
  bindings: [instanceBinding],
}

for (const [width, theme] of [
  [1440, 'light'],
  [320, 'dark'],
] as const) {
  test(`wizard retains scope, discards cancelled choices and returns focus at ${width}px`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await setView(page, width, 900, theme, 'en')
    await openMockedApp(page, '/admin/ai?scope=library&section=bindings', {
      authenticated: true,
      telemetryConsent: 'denied',
      ai: {
        ...ai,
        providers: [provider, { ...provider, id: 'alternative', displayName: 'Second provider' }],
      },
    })
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    const scope = page.getByRole('combobox', { name: 'Scope' })
    await chooseOption(scope, 'Instance')
    await expect(page).toHaveURL(/scope=instance/)
    await page.goBack()
    await expect(scope).toHaveText('Library: Default library')
    const launch = page.getByRole('button', { name: 'Setup wizard' })
    await expect(launch).toBeEnabled()
    await page.screenshot({ path: testInfo.outputPath('bindings.png') })
    await launch.focus()
    await page.keyboard.press('Enter')
    const dialog = page.getByRole('dialog', { name: 'Set up an AI binding' })
    const step = dialog.getByRole('heading', { level: 3 })
    const next = dialog.getByRole('button', { name: 'Continue' })
    await expect(step).toBeFocused()
    const purpose = dialog.getByRole('combobox', { name: 'Step 1 of 4: Purpose' })
    await expect(purpose).toHaveText('Answer Generation')
    await expect(purpose).toBeInViewport()
    await chooseOption(purpose, 'Document Understanding')
    await expect(purpose).toHaveAccessibleDescription(/OCR/)
    await chooseOption(purpose, 'Answer Generation')
    await expect(purpose).toBeFocused()
    if (width === 320) expect((await next.boundingBox())?.height).toBeGreaterThanOrEqual(44)
    await page.screenshot({ path: testInfo.outputPath('purpose.png') })
    await next.click()
    await expect(step).toHaveText('Step 2 of 4: Scope')
    await expect(step).toBeFocused()
    const inWizard = dialog.getByRole('combobox', { name: 'Scope' })
    await inWizard.click()
    await page.keyboard.press('Escape')
    await expect(inWizard).toBeFocused()
    await chooseOption(inWizard, 'Instance')
    await expect(page).toHaveURL(/scope=instance/)
    await next.click()
    const accountField = dialog.getByRole('combobox', { name: 'Account' })
    await expect(next).toBeDisabled()
    await chooseOption(accountField, 'Mock account · Instance')
    await page.goBack()
    await expect(inWizard).toHaveText('Library: Default library')
    await expect(step).toBeFocused()
    await next.click()
    await expect(accountField).toHaveText('Select account')
    await chooseOption(accountField, 'Mock account · Instance')
    await next.click()
    await expect(step).toHaveText('Step 4 of 4: Model')
    await dialog.getByRole('searchbox').fill('chat-12')
    await dialog.getByRole('button', { name: /mock\/chat-12\b/ }).click()
    await expect(dialog.getByRole('status', { name: 'Model' })).toContainText('mock/chat-12')
    const create = dialog.getByRole('button', { name: 'Create binding' })
    await expect(create).toBeEnabled()
    const colors = await create.evaluate((button) => {
      const { color, backgroundColor } = getComputedStyle(button)
      return { color, backgroundColor }
    })
    expect(contrast(colors.color, colors.backgroundColor)).toBeGreaterThanOrEqual(4.5)
    await page.screenshot({ path: testInfo.outputPath('models.png') })
    await dialog.getByRole('button', { name: 'Back' }).click()
    await expect(step).toBeFocused()
    await dialog.getByRole('button', { name: 'Use existing account' }).click()
    await expect(accountField).toHaveText('Mock account · Instance')
    await dialog.getByRole('button', { name: 'Create new account' }).click()
    const providerField = dialog.getByRole('combobox', { name: 'Provider' })
    await chooseOption(providerField, provider.displayName)
    await expect(next).toBeDisabled()
    const keyField = dialog.getByLabel(/^API Key/)
    await keyField.fill('x')
    await chooseOption(providerField, 'Second provider')
    await expect(keyField).toHaveValue('')
    await expect(next).toBeDisabled()
    if (width === 320) await page.addStyleTag({ content: 'html {font-size:200% !important}' })
    await page.screenshot({ path: testInfo.outputPath('wizard-account.png') })
    const overflow = await dialog
      .locator('.dialog-body, .segmented, .pui-field')
      .evaluateAll((nodes) =>
        nodes
          .filter((node) => node.scrollWidth > node.clientWidth + 1)
          .map((node) => node.className),
      )
    expect(overflow).toEqual([])
    await page.keyboard.press('Escape')
    await expect(launch).toBeFocused()
    await launch.click()
    await next.click()
    await next.click()
    await expect(accountField).toHaveText('Select account')
    await expect(next).toBeDisabled()
    await issues.assertClean()
  })
}

for (const { width, theme } of [
  { width: 1440, theme: 'light' },
  { width: 1440, theme: 'dark' },
  { width: 390, theme: 'light' },
  { width: 390, theme: 'dark' },
]) {
  test(`shows the active inherited route with a disabled local binding at ${width}px ${theme}`, async ({
    page,
  }, testInfo) => {
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    await setView(page, width, 844, theme, 'en')
    await openMockedApp(page, '/admin/ai?scope=library&section=bindings', {
      authenticated: true,
      ai: {
        ...ai,
        bindings: [
          instanceBinding,
          {
            ...instanceBinding,
            id: 'local-disabled',
            scopeKind: 'library',
            bindingState: 'disabled',
          },
        ],
      },
    })
    const row = page.getByRole('listitem', { name: 'Answer Generation' })
    await expect(row).toContainText('Inherited · Instance')
    await expect(row).toContainText('mock/chat')
    await row.getByRole('button', { name: 'Answer Generation' }).click()
    await expect(row.getByRole('checkbox', { name: 'Enable this binding' })).not.toBeChecked()
    await row.getByRole('button', { name: 'Edit' }).click()
    await expect(page.getByRole('dialog')).toContainText('Inherited from level: Instance')
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    expect(errors).toEqual([])
    await page.screenshot({ path: testInfo.outputPath('binding.png') })
  })
}

async function openOverrideDialog(page: Page, locale = 'en') {
  await page
    .getByRole('listitem', { name: locale === 'ru' ? 'Генерация ответов' : 'Answer Generation' })
    .getByRole('button', { name: locale === 'ru' ? 'Изменить' : 'Edit' })
    .click()
  const dialog = page.getByRole('dialog')
  await expect(dialog).toBeVisible()
  return dialog
}

async function expectReachable(control: Locator) {
  await expect(control).toBeVisible()
  await expect(control).toBeEnabled()
  const hit = await control.evaluate((element) => {
    const rect = element.getBoundingClientRect()
    const target = document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2)
    return element === target || element.contains(target)
  })
  expect(hit).toBe(true)
}

async function setView(page: Page, width: number, height: number, theme: string, locale: string) {
  await page.setViewportSize({ width, height })
  await page.addInitScript(
    ({ theme, locale }) => {
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
      localStorage.setItem('ironrag.v1.locale', locale)
    },
    { theme, locale },
  )
}

for (const width of [320, 1440]) {
  test.describe(`library scope at ${width}px`, () => {
    test.use({ hasTouch: width === 320, reducedMotion: 'reduce' })
    for (const theme of ['light', 'dark']) {
      test(`keeps the library token selection and action reachable in ${theme}`, async ({
        page,
      }, testInfo) => {
        const issues = watchBrowserIssues(page, { readOnly: true })
        const ru = theme === 'dark'
        const library = catalogLibrary()
        const other = catalogLibrary({
          id: 'library-2',
          displayName: 'Second library',
          slug: 'second',
        })
        await setView(page, width, width === 320 ? 600 : 900, theme, ru ? 'ru' : 'en')
        await openMockedApp(page, '/admin/access', {
          authenticated: true,
          telemetryConsent: 'denied',
          tokens: [],
          libraries: [library, other],
          workspaces: [{ id: library.workspaceId, name: 'Research', slug: 'research' }],
        })
        await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
        const create = { name: ru ? 'Создать токен' : 'Create token' }
        const opener = page.getByRole('button', create)
        await opener.press('Enter')
        const dialog = page.getByRole('dialog', create)
        const label = dialog.getByRole('textbox', { name: ru ? 'Название' : 'Label' })
        await expect(label).toBeFocused()
        await label.fill('Reader')
        const workspaceRead = dialog.getByRole('checkbox', {
          name: ru ? 'Чтение пространства' : 'Workspace read',
        })
        await workspaceRead.press('Space')
        await expect(workspaceRead).toBeChecked()
        const scope = dialog.getByRole('combobox', { name: ru ? 'Область' : 'Scope' })
        await chooseOption(scope, ru ? 'Библиотека' : 'Library')
        await expect(workspaceRead).toHaveCount(0)
        const first = dialog.getByRole('checkbox', { name: library.displayName })
        const second = dialog.getByRole('checkbox', { name: other.displayName })
        await first.press('Space')
        if (width === 320) {
          const target = second.locator('..')
          expect((await target.boundingBox())!.height).toBeGreaterThanOrEqual(44)
          await target.tap()
        } else {
          await page.keyboard.press('Tab')
          await expect(second).toBeFocused()
          await page.keyboard.press('Space')
        }
        await expect(first).toBeChecked()
        await expect(second).toBeChecked()
        const submit = dialog.getByRole('button', create)
        await expect(submit).toBeDisabled()
        await expect(submit).toHaveAccessibleDescription(
          ru ? 'Выберите хотя бы одно разрешение.' : 'Select at least one permission.',
        )
        await page.screenshot({ path: testInfo.outputPath('permission-required.png') })
        const read = dialog.getByRole('checkbox', {
          name: ru ? 'Чтение и экспорт библиотеки' : 'Library read + export',
        })
        await read.press('Space')
        await expect(read).toBeChecked()
        await expect(submit).toBeEnabled()
        await expect(submit).toHaveAccessibleDescription('')
        await expectReachable(read)
        await expectReachable(submit)
        await dialog.screenshot({ path: testInfo.outputPath('library-permissions.png') })
        if (width === 320) {
          await page.addStyleTag({ content: 'html { font-size: 200% !important; }' })
          await page.keyboard.press('Tab')
          const write = dialog.getByRole('checkbox', {
            name: ru ? 'Запись и импорт библиотеки' : 'Library write + import',
          })
          await expect(page.locator('html')).toHaveCSS('font-size', '32px')
          await page.screenshot({ path: testInfo.outputPath('library-permissions-large.png') })
          await expect(write).toBeFocused()
          await expectReachable(write)
          await submit.focus()
          await expectReachable(submit)
        }
        expect(
          await dialog
            .locator('.dialog-body')
            .evaluate((node) => node.scrollWidth - node.clientWidth),
        ).toBe(0)
        await page.keyboard.press('Escape')
        await expect(opener).toBeFocused()
        await issues.assertClean()
      })
    }
  })
}

for (const { width, theme, locale } of [
  { width: 1440, theme: 'light' },
  { width: 1440, theme: 'dark' },
  { width: 390, theme: 'light' },
  { width: 390, theme: 'dark' },
].flatMap((view) => ['en', 'ru'].map((locale) => ({ ...view, locale })))) {
  test(`keeps compact AI settings and model selection readable in ${locale} ${theme} mode at ${width}px`, async ({
    page,
  }) => {
    await setView(page, width, width === 390 ? 844 : 1000, theme, locale)
    await openMockedApp(page, '/admin/ai?scope=library&section=bindings', {
      authenticated: true,
      ai: {
        ...ai,
        models: models.map((entry) => ({
          ...entry,
          allowedBindingPurposes: [...BINDING_PURPOSES],
        })),
        bindings: BINDING_PURPOSES.map((purpose) => ({
          ...instanceBinding,
          id: `binding-${purpose}`,
          bindingPurpose: purpose,
        })),
      },
    })
    const row = page.getByRole('listitem', {
      name: locale === 'ru' ? 'Генерация ответов' : 'Answer Generation',
    })
    await expect(
      row.getByRole('button', { name: locale === 'ru' ? 'Изменить' : 'Edit' }),
    ).toBeVisible()
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    const scope = page.getByRole('combobox', { name: locale === 'ru' ? 'Область' : 'Scope' })
    await expect(scope).toContainText(locale === 'ru' ? 'Библиотека:' : 'Library:')
    await expect(page.locator('.ai-readiness')).toContainText(locale === 'ru' ? '6 из 6' : '6 of 6')
    await expect(page.locator('.settings-row')).toHaveCount(8)
    const heights = await page
      .locator('.settings-row')
      .evaluateAll((rows) => rows.map((element) => element.getBoundingClientRect().height))
    expect(Math.max(...heights)).toBeLessThan(width === 390 ? 150 : 90)
    await expect(row.locator('.settings-row__toggle')).toHaveAttribute('aria-expanded', 'false')
    await expect(row).toContainText(
      locale === 'ru' ? 'Наследуется · Инстанс' : 'Inherited · Instance',
    )
    await page.screenshot({
      path: `test-results/e2e/ai-bindings-${locale}-${theme}-${width}.png`,
      fullPage: true,
    })
    await row.locator('.settings-row__toggle').focus()
    await page.keyboard.press('Enter')
    await expect(row.locator('.settings-row__toggle')).toHaveAttribute('aria-expanded', 'true')
    await expect(row.locator('.settings-row__details p')).toBeVisible()
    await page.keyboard.press('Enter')
    await expect(row.locator('.settings-row__toggle')).toHaveAttribute('aria-expanded', 'false')
    const dialog = await openOverrideDialog(page, locale)
    await expect(dialog.locator('.model-picker-field__selection')).toContainText('mock/chat')
    await expect(dialog.locator('.model-picker-field .segmented')).toHaveCount(0)
    await expect(
      dialog.getByText(locale === 'ru' ? 'В каталоге' : 'In the catalog', { exact: true }),
    ).toHaveCount(0)
    await expectReachable(
      dialog
        .locator('.dialog-footer')
        .getByRole('button', { name: locale === 'ru' ? 'Сохранить' : 'Save' }),
    )
    const bodyWidth = await page.evaluate(() => document.documentElement.scrollWidth)
    expect(bodyWidth).toBe(width)
    await page.screenshot({
      path: `test-results/e2e/ai-model-choice-${locale}-${theme}-${width}.png`,
    })
    await page.keyboard.press('Escape')
    await page
      .getByRole('tab', { name: locale === 'ru' ? 'Аккаунты' : 'Accounts', exact: true })
      .click()
    const accountRow = page.getByRole('listitem', { name: account.label, exact: true })
    await expect(accountRow).toBeVisible()
    await expect(accountRow).toHaveAttribute('data-slot', 'settings-row')
    await expect(accountRow.locator('.settings-row__details')).toBeHidden()
    await expect(accountRow.locator('.settings-row__actions button')).toHaveCount(0)
    await page.screenshot({ path: `test-results/e2e/ai-accounts-${locale}-${theme}-${width}.png` })
    await accountRow.getByRole('button', { name: account.label, exact: true }).click()
    await expect(
      accountRow.getByText(provider.defaultBaseUrl as string, { exact: true }),
    ).toBeVisible()
    await expect(accountRow.locator('.settings-row__details button')).toHaveCount(0)
    await page
      .getByRole('tab', { name: locale === 'ru' ? 'Каталог' : 'Catalog', exact: true })
      .click()
    const modelRow = page.getByRole('listitem', { name: model.modelName, exact: true })
    await expect(modelRow).toBeVisible()
    await expect(modelRow.locator('.ai-record-facts')).toBeHidden()
    const catalogHeights = await page
      .locator('.settings-row')
      .evaluateAll((rows) => rows.map((element) => element.getBoundingClientRect().height))
    expect(Math.max(...catalogHeights)).toBeLessThan(150)
    await page.screenshot({ path: `test-results/e2e/ai-catalog-${locale}-${theme}-${width}.png` })
    await modelRow.locator('.settings-row__toggle').click()
    await expect(modelRow.locator('.ai-record-facts')).toBeVisible()
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await page.screenshot({
      path: `test-results/e2e/ai-catalog-details-${locale}-${theme}-${width}.png`,
    })
    await modelRow.locator('.settings-row__actions button').click()
    await expect(page.getByRole('dialog')).toBeVisible()
    const pricingToggle = page.getByRole('dialog').getByRole('checkbox', {
      name: locale === 'ru' ? 'Тарифы' : 'Pricing',
      exact: true,
    })
    await expect(pricingToggle).toBeChecked()
    await pricingToggle.focus()
    await page.keyboard.press('Space')
    await expect(
      page
        .getByRole('dialog')
        .getByRole('textbox', { name: locale === 'ru' ? 'Валюта' : 'Currency', exact: true }),
    ).toBeHidden()
    await page.keyboard.press('Space')
    await page.screenshot({ path: `test-results/e2e/pricing-${locale}-${theme}-${width}.png` })
    await expectReachable(
      page
        .getByRole('dialog')
        .getByRole('button', { name: locale === 'ru' ? 'Сохранить' : 'Save' }),
    )
    await page.keyboard.press('Escape')
    await page
      .getByRole('tab', { name: locale === 'ru' ? 'Модели' : 'Models', exact: true })
      .focus()
    await page.keyboard.press('ArrowRight')
    await expect(
      page.getByRole('tab', { name: locale === 'ru' ? 'Провайдеры' : 'Providers', exact: true }),
    ).toHaveAttribute('aria-selected', 'true')
    await expect(page).toHaveURL(/catalog=providers/)
    const providerRow = page.getByRole('listitem', { name: provider.displayName, exact: true })
    await expect(providerRow).toBeVisible()
    await expect(providerRow.locator('.ai-provider-profile')).toBeHidden()
    await page.screenshot({ path: `test-results/e2e/ai-providers-${locale}-${theme}-${width}.png` })
    await providerRow.locator('.settings-row__toggle').focus()
    await page.keyboard.press('Enter')
    await expect(providerRow.locator('.ai-provider-profile')).toBeVisible()
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await page.screenshot({
      path: `test-results/e2e/ai-provider-details-${locale}-${theme}-${width}.png`,
    })
  })
}

test('focuses the visible required provider before the model name', async ({ page }) => {
  const issues = watchBrowserIssues(page, { readOnly: true })
  await setView(page, 320, 800, 'dark', 'en')
  await openMockedApp(page, '/admin/ai?scope=instance&section=catalog', {
    authenticated: true,
    telemetryConsent: 'denied',
    ai,
  })
  const add = page.getByRole('button', { name: 'Add model' })
  await add.press('Enter')
  const dialog = page.getByRole('dialog', { name: 'Add model' })
  const save = dialog.getByRole('button', { name: 'Save' })
  const providerField = dialog.getByRole('combobox', { name: 'Provider' })
  await save.press('Enter')
  await expect(providerField).toBeFocused()
  await expect(providerField).toHaveAttribute('aria-invalid', 'true')
  await expect(providerField).toBeInViewport({ ratio: 1 })
  await chooseOption(providerField, provider.displayName)
  await expect(providerField).not.toHaveAttribute('aria-invalid', 'true')
  await save.press('Enter')
  await expect(dialog.getByRole('textbox', { name: 'Model', exact: true })).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(add).toBeFocused()
  await issues.assertClean()
})

for (const width of [320, 1440]) {
  for (const theme of ['light', 'dark']) {
    for (const locale of ['en', 'ru']) {
      test(`unpriced model can be assigned zero in ${locale} ${theme} at ${width}px`, async ({
        page,
      }) => {
        await setView(page, width, width === 320 ? 800 : 1000, theme, locale)
        await openMockedApp(page, '/admin/ai?scope=instance&section=catalog', {
          authenticated: true,
          ai: { ...ai, models: [{ ...model, pricing: null }] },
        })
        const decline = page.getByRole('button', {
          name: locale === 'ru' ? 'Отклонить' : 'Decline',
        })
        if (await decline.isVisible()) await decline.click()
        const row = page.getByRole('listitem', { name: model.modelName, exact: true })
        await row.locator('.settings-row__toggle').click()
        await expect(row.locator('.ai-record-facts')).toContainText(
          locale === 'ru' ? 'Тариф не задан' : 'Pricing not set',
        )
        await row
          .getByText(locale === 'ru' ? 'Тариф не задан' : 'Pricing not set')
          .scrollIntoViewIfNeeded()
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
        await page.screenshot({ path: `test-results/e2e/unpriced-${locale}-${theme}-${width}.png` })
        await row.locator('.settings-row__actions button').click()
        const dialog = page.getByRole('dialog')
        const footer = dialog.locator('.dialog-footer')
        const toggle = dialog.getByRole('checkbox', {
          name: locale === 'ru' ? 'Тарифы' : 'Pricing',
          exact: true,
        })
        await expect(toggle).not.toBeChecked()
        const outputTokens = locale === 'ru' ? 'Макс. токенов' : 'Max Output Tokens'
        await dialog.getByRole('spinbutton', { name: outputTokens }).focus()
        for (const step of locale === 'ru'
          ? ['уменьшить', 'увеличить']
          : ['decrease', 'increase']) {
          await page.keyboard.press('Tab')
          await expect(
            dialog.getByRole('button', { name: `${outputTokens}: ${step}` }),
          ).toBeFocused()
        }
        await page.keyboard.press('Tab')
        await expect(toggle).toBeFocused()
        const colors = await toggle.evaluate((input) => {
          const trackStyle = getComputedStyle(input)
          return {
            outlineStyle: trackStyle.outlineStyle,
            outlineWidth: trackStyle.outlineWidth,
            outlineColor: trackStyle.outlineColor,
            boundary: trackStyle.borderTopColor,
            surface: getComputedStyle(input.closest('[role=dialog]')!).backgroundColor,
          }
        })
        expect(colors.outlineStyle).not.toBe('none')
        expect(parseFloat(colors.outlineWidth)).toBeGreaterThanOrEqual(2)
        expect(contrast(colors.outlineColor, colors.surface)).toBeGreaterThanOrEqual(3)
        expect(contrast(colors.boundary, colors.surface)).toBeGreaterThanOrEqual(3)
        await page.screenshot({
          path: `test-results/e2e/unpriced-focus-${locale}-${theme}-${width}.png`,
        })
        await page.keyboard.press('Space')
        await expect(toggle).toBeChecked()
        await expect(toggle.locator('svg')).toBeVisible()
        const footerBefore = await footer.boundingBox()
        const checkedColors = await toggle.evaluate((input) => {
          return {
            fill: getComputedStyle(input).backgroundColor,
            mark: getComputedStyle(input.querySelector('svg')!).color,
          }
        })
        expect(contrast(checkedColors.mark, checkedColors.fill)).toBeGreaterThanOrEqual(3)
        expect(contrast(checkedColors.fill, colors.surface)).toBeGreaterThanOrEqual(3)
        const output = dialog.getByRole('textbox', {
          name: locale === 'ru' ? 'Цена выходных токенов за 1M' : 'Output price per 1M',
          exact: true,
        })
        const focusVisible = () =>
          output.evaluate((element) => {
            const body = element.closest('.dialog-body')!
            const rect = element.getBoundingClientRect()
            const viewport = body.getBoundingClientRect()
            const style = getComputedStyle(element)
            const ring =
              parseFloat(style.outlineWidth) + Math.max(0, parseFloat(style.outlineOffset))
            return (
              style.outlineStyle !== 'none' &&
              rect.top - ring >= viewport.top &&
              rect.bottom + ring <= viewport.bottom &&
              rect.left - ring >= viewport.left &&
              rect.right + ring <= viewport.right
            )
          })
        await output.fill('0')
        await expect.poll(focusVisible).toBe(true)
        await output.fill('')
        await toggle.focus()
        await page.keyboard.press('Tab')
        await page.keyboard.press('Tab')
        const input = dialog.getByRole('textbox', {
          name: locale === 'ru' ? 'Цена входных токенов за 1M' : 'Input price per 1M',
          exact: true,
        })
        await expect(input).toBeFocused()
        await page.keyboard.type('0')
        await page.keyboard.press('Tab')
        await page.keyboard.press('Tab')
        await page.keyboard.press('Tab')
        await expect(output).toBeFocused()
        await page.keyboard.type('0')
        await expect.poll(focusVisible).toBe(true)
        const footerAfter = await footer.boundingBox()
        expect(footerAfter).toEqual(footerBefore)
        await expectReachable(
          footer.getByRole('button', { name: locale === 'ru' ? 'Сохранить' : 'Save' }),
        )
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
        expect(await dialog.evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(
          true,
        )
        expect(
          await dialog
            .locator('.dialog-body')
            .evaluate((element) => element.scrollWidth <= element.clientWidth),
        ).toBe(true)
        await page.screenshot({ path: `test-results/e2e/zero-${locale}-${theme}-${width}.png` })
        const patch = page.waitForRequest(
          (request) =>
            request.method() === 'PATCH' &&
            new URL(request.url()).pathname === `/v1/ai/models/${MODEL_ID}`,
        )
        await dialog.getByRole('button', { name: locale === 'ru' ? 'Сохранить' : 'Save' }).click()
        expect((await patch).postDataJSON().pricing).toMatchObject({
          currencyCode: 'USD',
          inputPricePer1m: '0',
          outputPricePer1m: '0',
        })
        await expect(dialog).toBeHidden()
        await expect(row.locator('.ai-record-facts')).not.toContainText(
          locale === 'ru' ? 'Тариф не задан' : 'Pricing not set',
        )
        await expect(row.locator('.ai-record-facts')).toContainText('0')
        await page.screenshot({
          path: `test-results/e2e/priced-zero-${locale}-${theme}-${width}.png`,
        })
      })
    }
  }
}

test('keeps dialog actions in the footer and reachable on a tall viewport', async ({ page }) => {
  await page.setViewportSize({ width: 1920, height: 1440 })
  await openMockedApp(page, '/admin/ai?scope=library&section=bindings', {
    authenticated: true,
    ai,
  })

  await expect(page.getByRole('listitem', { name: 'Answer Generation' })).toBeVisible()
  await page.screenshot({
    path: 'test-results/e2e/ai-bindings-desktop-1920x1440.png',
    fullPage: true,
  })
  const dialog = await openOverrideDialog(page)
  await page.screenshot({ path: 'test-results/e2e/ai-model-choice-desktop-1920x1440.png' })
  await dialog.getByText('Model and parameters', { exact: true }).click()
  const footer = dialog.locator('.dialog-footer')
  await expect(footer).toHaveCount(1)
  await expect(dialog.locator('.dialog-body .dialog-footer')).toHaveCount(0)

  const save = footer.getByRole('button', { name: 'Save' })
  await expect(dialog.locator('.dialog-body').getByRole('button', { name: 'Save' })).toHaveCount(0)

  const body = dialog.locator('.dialog-body')
  // Precondition: the fixture must overflow the body viewport. If a layout
  // change ever lets the content fit, fail here with a clear reason instead of
  // silently reading `scrollTop === 0` as a missing scroll region.
  const overflow = await body.evaluate((element) => ({
    clientHeight: element.clientHeight,
    scrollHeight: element.scrollHeight,
  }))
  expect(overflow.scrollHeight).toBeGreaterThan(overflow.clientHeight)

  const scrolled = await body.evaluate((element) => {
    element.scrollTop = element.scrollHeight
    return element.scrollTop
  })
  expect(scrolled).toBeGreaterThan(0)

  await expectReachable(save)
  await page.screenshot({ path: 'test-results/e2e/dialog-actions-tall-1920x1440.png' })
})

test('model picker uses the common searchable table and numeric column sort', async ({
  page,
}, testInfo) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await openMockedApp(page, '/admin/ai?scope=library&section=bindings', {
    authenticated: true,
    ai: {
      ...ai,
      models: models.map((item, index) => ({ ...item, contextWindow: 8192 + index * 512 })),
    },
  })
  const dialog = await openOverrideDialog(page)
  const table = dialog.getByRole('table')
  await expect(table).toBeVisible()
  await expect(table.getByRole('row')).toHaveCount(11)
  await expect(dialog.getByRole('group', { name: 'Model capabilities' })).toHaveCount(0)
  const search = dialog.getByRole('searchbox')
  await expect(search).toHaveCount(1)
  await search.fill('8192')
  await expect(table.getByText('mock/chat', { exact: true })).toBeVisible()
  await expect(table.getByText('mock/chat-2', { exact: true })).toHaveCount(0)
  await search.fill('')
  const context = table.getByRole('columnheader', { name: /Context/i })
  await context.getByRole('button', { name: /Sort ascending/ }).click()
  await context.getByRole('button', { name: /Sort descending/ }).click()
  await expect(context).toHaveAttribute('aria-sort', 'descending')
  await expect(table.getByRole('row').nth(1)).toContainText('mock/chat-12')
  await page.screenshot({
    path: testInfo.outputPath('model-picker-grid-mobile.png'),
    fullPage: true,
  })
  await table.getByText('mock/chat-12', { exact: true }).click()
  await expect(dialog.locator('.model-picker-field__selection')).toContainText('mock/chat-12')
  await search.fill('mock/chat-2')
  await expect(dialog.locator('.model-picker-field__selection')).toContainText('mock/chat-12')
  await expect(table.getByText('mock/chat-12', { exact: true })).toHaveCount(0)
  await expect(dialog.getByRole('button', { name: 'Save' })).toBeEnabled()
})

test('keeps dialog actions reachable at a narrow viewport', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await openMockedApp(page, '/admin/ai?scope=library&section=bindings', {
    authenticated: true,
    ai,
  })

  await expect(page.getByRole('listitem', { name: 'Answer Generation' })).toBeVisible()
  const readiness = await page.locator('.ai-readiness').boundingBox()
  expect(readiness?.height).toBeLessThan(300)
  await page.screenshot({ path: 'test-results/e2e/ai-bindings-narrow-390x844.png', fullPage: true })
  const dialog = await openOverrideDialog(page)
  const footer = dialog.locator('.dialog-footer')
  await expect(footer).toHaveCount(1)

  const save = footer.getByRole('button', { name: 'Save' })
  await dialog.locator('.dialog-body').evaluate((element) => {
    element.scrollTop = element.scrollHeight
  })

  await expectReachable(save)
  await page.screenshot({ path: 'test-results/e2e/dialog-actions-narrow-390x844.png' })
  await page.keyboard.press('Escape')
  await page.getByRole('tab', { name: 'Accounts', exact: true }).click()
  await expect(page.getByText('Mock account', { exact: true })).toBeVisible()
  await expect(page.getByText('Inherited · Instance · Read-only')).toBeVisible()
  await page.screenshot({ path: 'test-results/e2e/ai-accounts-narrow-390x844.png', fullPage: true })
  await page.getByRole('tab', { name: 'Catalog', exact: true }).click()
  await expect(page.getByRole('listitem', { name: 'mock/chat', exact: true })).toBeVisible()
  await page.screenshot({ path: 'test-results/e2e/ai-catalog-narrow-390x844.png', fullPage: true })
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(390)
})

test('reaches the dialog actions with the keyboard', async ({ page }) => {
  await page.setViewportSize({ width: 1920, height: 1440 })
  await openMockedApp(page, '/admin/ai?scope=library&section=bindings', {
    authenticated: true,
    ai,
  })

  const dialog = await openOverrideDialog(page)
  const save = dialog.locator('.dialog-footer').getByRole('button', { name: 'Save' })

  // The dialog must confine Tab, and the footer must sit in the focus order
  // behind the body: reaching Save cannot depend on scrolling the body by hand.
  let reached = false
  for (let step = 0; step < 80; step += 1) {
    if (await save.evaluate((element) => element === document.activeElement)) {
      reached = true
      break
    }
    await page.keyboard.press('Tab')
  }
  expect(reached).toBe(true)
  await expect(save).toBeFocused()
  await expectReachable(save)

  // Keyboard close, the way a keyboard-only reader leaves the dialog.
  await page.keyboard.press('Escape')
  await expect(dialog).toHaveCount(0)
})

for (const locale of ['en', 'ru'] as const) {
  for (const theme of ['light', 'dark'] as const) {
    test(`shares the header and dialog action layout in ${locale} ${theme}`, async ({
      page,
    }, testInfo) => {
      const width = locale === 'ru' ? 320 : 1280
      await page.setViewportSize({ width, height: 840 })
      await page.addInitScript(
        ({ theme, locale }) => {
          localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
          localStorage.setItem('ironrag.v1.locale', locale)
        },
        { theme, locale },
      )
      await openMockedApp(page, '/admin/ai?scope=library&section=bindings', {
        authenticated: true,
        telemetryConsent: 'denied',
        ai,
      })
      if (width === 320) await page.addStyleTag({ content: 'html { font-size: 200% !important; }' })
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      await expect(page.getByTestId('analytics-consent')).toHaveCount(0)
      const header = page.locator('[data-slot="page-header"] [data-slot="action-group"]')
      await expect(header).toHaveAttribute('data-align', 'start')
      const headerAction = header.getByRole('button')
      await headerAction.scrollIntoViewIfNeeded()
      await expect(headerAction).toBeInViewport({ ratio: 1 })
      await expectReachable(headerAction)
      await page.screenshot({ path: testInfo.outputPath('page-header-actions.png') })

      const dialog = await openOverrideDialog(page, locale)
      const footer = dialog.locator('.dialog-footer[data-slot="action-group"]')
      await expect(footer).toHaveAttribute('data-align', 'end')
      const cancel = footer.getByRole('button', { name: locale === 'ru' ? 'Отмена' : 'Cancel' })
      const save = footer.getByRole('button', { name: locale === 'ru' ? 'Сохранить' : 'Save' })
      await expect(cancel).toBeInViewport({ ratio: 1 })
      await expect(save).toBeInViewport({ ratio: 1 })
      await expectReachable(save)
      await cancel.focus()
      await page.keyboard.press('Tab')
      await expect(save).toBeFocused()
      await page.screenshot({ path: testInfo.outputPath('dialog-footer-actions.png') })
      await page.keyboard.press('Escape')
      await expect(dialog).toBeHidden()
    })
  }
  for (const width of [1440, 390]) {
    test(`requires a fresh reasoning decision in ${locale} at ${width}px`, async ({
      page,
    }, testInfo) => {
      await page.setViewportSize({ width, height: width === 390 ? 844 : 1000 })
      await page.addInitScript(
        (language) => localStorage.setItem('ironrag.v1.locale', language),
        locale,
      )
      await openMockedApp(page, '/admin/ai?scope=library&section=bindings', {
        authenticated: true,
        ai: {
          ...ai,
          models: models.slice(0, 2).map((entry, index) => ({
            ...entry,
            metadataJson: {
              reasoningCapability: {
                confirmed: {
                  mode: 'none',
                  wire: index === 0 ? 'reasoning_effort_none' : 'thinking_disabled',
                  evidence: 'synthetic browser fixture, not vendor acceptance',
                },
              },
            },
          })),
          bindings: [
            {
              ...instanceBinding,
              id: 'local-reasoning-binding',
              scopeKind: 'library',
              workspaceId: 'workspace-alpha',
              libraryId: 'library-demo-1',
              extraParametersJson: { reasoningMode: { version: 2, mode: 'none' } },
            },
          ],
        },
      })
      const dialog = await openOverrideDialog(page, locale)
      const parameters = dialog.locator('.ai-binding-parameters')
      await expect(dialog.locator('.validation-history__heading')).toHaveCSS('display', 'flex')
      await expect(parameters).toHaveAttribute('open', '')
      await expect(dialog.getByRole('alert')).toBeVisible()
      const unset = locale === 'en' ? 'Unset' : 'Сбросить'
      await dialog.getByRole('button', { name: unset, exact: true }).click()
      const selector = dialog.getByLabel(locale === 'en' ? 'Reasoning mode' : 'Режим рассуждения', {
        exact: true,
      })
      // Resolving the error may close the optional tuning disclosure.
      if ((await parameters.getAttribute('open')) === null) {
        await parameters.locator('summary').click()
      }
      const off = locale === 'en' ? 'Off' : 'Отключено'
      await chooseOption(selector, off)
      await dialog.getByRole('button', { name: /mock\/chat-2/ }).click()
      const save = dialog.getByRole('button', {
        name: locale === 'en' ? 'Save' : 'Сохранить',
        exact: true,
      })
      await expect(save).toBeDisabled()
      const confirm = dialog.getByRole('button', {
        name: locale === 'en' ? 'Confirm for this pair' : 'Подтвердить для этой пары',
        exact: true,
      })
      await expect(confirm).toBeVisible()
      await confirm.focus()
      await page.screenshot({
        path: testInfo.outputPath(`reasoning-confirm-${locale}-${width}.png`),
      })
      await page.keyboard.press('Enter')
      await expect(save).toBeEnabled()
      await expect(selector).toHaveText(off)
      if ((await parameters.getAttribute('open')) === null) {
        await parameters.locator('summary').click()
      }
      await expect(selector).toBeVisible()
      await selector.scrollIntoViewIfNeeded()
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
      await page.screenshot({ path: testInfo.outputPath(`reasoning-${locale}-${width}.png`) })
    })
  }
}

for (const width of [1440, 390]) {
  test(`extends a model purpose from the fresh card at ${width}px`, async ({ page }, testInfo) => {
    await page.setViewportSize({ width, height: width === 390 ? 844 : 1000 })
    const listModel: ModelCatalogEntryResponse = {
      ...model,
      allowedBindingPurposes: ['agent'],
      lifecycleState: 'active',
      contextWindow: 8192,
      maxOutputTokens: 2048,
      pricing: {
        cacheWriteInputPricePer1m: null,
        cachedInputPricePer1m: null,
        currencyCode: 'USD',
        inputPricePer1m: '0.10',
        outputPricePer1m: '0.20',
      },
    }
    const cardModel: ModelCatalogEntryResponse = {
      ...listModel,
      lifecycleState: 'preview',
      contextWindow: 131072,
      maxOutputTokens: 8192,
      pricing: {
        cacheWriteInputPricePer1m: null,
        cachedInputPricePer1m: '0.30',
        currencyCode: 'EUR',
        inputPricePer1m: '0',
        outputPricePer1m: '9.00',
        longContext: {
          cachedInputPricePer1m: '0.60',
          inputPricePer1m: '3.00',
          outputPricePer1m: '18.00',
          thresholdTokens: 200000,
        },
      },
    }
    await openMockedApp(page, '/admin/ai?scope=library&section=bindings', {
      authenticated: true,
      ai: {
        ...ai,
        models: [listModel],
        modelDetails: [cardModel],
        bindings: [
          {
            ...instanceBinding,
            id: 'local-purpose-binding',
            scopeKind: 'library',
            workspaceId: 'workspace-alpha',
            libraryId: 'library-demo-1',
          },
        ],
      },
    })
    const dialog = await openOverrideDialog(page)
    const patch = page.waitForRequest(
      (request) =>
        request.method() === 'PATCH' &&
        new URL(request.url()).pathname === `/v1/ai/models/${MODEL_ID}`,
    )
    await dialog.getByRole('button', { name: 'Save', exact: true }).click()
    const body = (await patch).postDataJSON()
    expect(body).toEqual({
      lifecycleState: 'preview',
      allowedBindingPurposes: ['agent', 'query_answer'],
      contextWindow: 131072,
      maxOutputTokens: 8192,
      pricing: cardModel.pricing,
    })
    expect(body.pricing).not.toEqual(listModel.pricing)
    expect(body.pricing.inputPricePer1m).toBe('0')
    await expect(dialog).toBeHidden()
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await page.screenshot({
      path: testInfo.outputPath(`binding-purpose-extension-${width}.png`),
    })
  })
}

const notifier = {
  active: true,
  deletionPending: false,
  id: 'webhook-notifier',
  displayName: 'Ready notifier',
  workspaceId: 'workspace-alpha',
  createdAt: '2026-08-01T00:00:00Z',
  updatedAt: '2026-08-01T00:00:00Z',
  eventTypes: ['revision.ready'],
  targetUrl: 'https://example.test/ready',
}

for (const width of [320, 1440]) {
  test.describe(`webhook registry at ${width}px`, () => {
    test.use({ hasTouch: width === 320, reducedMotion: 'reduce' })
    for (const theme of ['light', 'dark']) {
      test(`restores a pending deletion without resending it in ${theme}`, async ({
        page,
      }, testInfo) => {
        const issues = watchBrowserIssues(page, { readOnly: true })
        const ru = theme === 'dark'
        await setView(page, width, width === 320 ? 640 : 900, theme, ru ? 'ru' : 'en')
        await openMockedApp(page, '/admin/webhooks', {
          authenticated: true,
          telemetryConsent: 'denied',
          webhooks: [
            { ...notifier, active: false, deletionPending: true },
            { ...notifier, id: 'paused', displayName: 'Archive', active: false },
          ],
        })
        const retry = page.getByRole('button', {
          name: `${ru ? 'Повторить удаление' : 'Retry deletion'} · ${notifier.displayName}`,
        })
        await expect(retry).toBeVisible()
        await page.reload()
        await expect(page.getByText(ru ? 'Ожидает удаления' : 'Deletion pending')).toBeVisible()
        await expect(page.getByText(ru ? 'На паузе' : 'Paused', { exact: true })).toHaveCount(1)
        const edit = ru ? 'Изменить' : 'Edit'
        await expect(
          page.getByRole('button', { name: `${edit} · ${notifier.displayName}` }),
        ).toHaveCount(0)
        await expect(page.getByRole('button', { name: `${edit} · Archive` })).toBeEnabled()
        await retry.focus()
        await expect(retry).toBeInViewport({ ratio: 1 })
        await expectReachable(retry)
        const labelLines = () =>
          retry.evaluate((button) => {
            const text = document.createRange()
            text.selectNodeContents(button)
            return text.getClientRects().length
          })
        expect(await labelLines()).toBe(1)
        await page.screenshot({ path: testInfo.outputPath('pending-deletion.png') })
        await retry.press('Enter')
        const dialog = page.getByRole('dialog', {
          name: ru ? 'Удалить вебхук?' : 'Delete webhook?',
        })
        await expect(dialog).toHaveAccessibleDescription(/Ready notifier/)
        await expect(dialog.getByRole('button', { name: ru ? 'Отменить' : 'Cancel' })).toBeFocused()
        await page.keyboard.press('Escape')
        await expect(retry).toBeFocused()
        await expectReachable(retry)
        if (width === 320) {
          await page.addStyleTag({ content: 'html { font-size: 200% !important; }' })
          const clearance = () =>
            retry.evaluate((button) => {
              const rect = button.getBoundingClientRect()
              const header = button.closest('table')!.tHead!.getBoundingClientRect()
              const region = button.closest('[role="region"]')!.getBoundingClientRect()
              const page = button.closest('main')!.getBoundingClientRect()
              return Math.min(
                rect.top - Math.max(header.bottom, page.top),
                Math.min(region.bottom, page.bottom) - rect.bottom,
              )
            })
          await expect.poll(clearance).toBeGreaterThanOrEqual(3)
          await expect(retry).toBeFocused()
          await expect(retry).toBeInViewport({ ratio: 1 })
          await expectReachable(retry)
          expect(await labelLines()).toBeLessThanOrEqual(2)
          await page.screenshot({ path: testInfo.outputPath('pending-deletion-200.png') })
        }
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
        await issues.assertClean()
      })

      test(`filters subscriptions and restores the active control in ${theme}`, async ({
        page,
      }, testInfo) => {
        const issues = watchBrowserIssues(page, { readOnly: true })
        const ru = theme === 'dark'
        await setView(page, width, width === 320 ? 640 : 900, theme, ru ? 'ru' : 'en')
        await openMockedApp(page, '/admin/webhooks', {
          authenticated: true,
          telemetryConsent: 'denied',
          webhookAttempts: Array.from({ length: 26 }, (_, index) => ({
            id: `attempt-${index}`,
            subscriptionId: 'webhook-archive',
            targetUrl: 'https://example.test/archive/notifications',
            eventId: `event-${index}`,
            eventType: index === 25 ? 'document.deleted' : 'revision.ready',
            attemptNumber: 1,
            createdAt: notifier.createdAt,
            deliveryState: index === 0 ? 'failed' : 'delivered',
            responseStatus: index === 0 ? 503 : 204,
          })),
          webhooks: [
            notifier,
            {
              ...notifier,
              id: 'webhook-archive',
              displayName: 'Archive',
              active: false,
              eventTypes: ['revision.ready', 'document.deleted'],
              targetUrl: 'https://example.test/archive/notifications',
            },
          ],
        })
        const grid = page.getByRole('table', { name: ru ? 'Вебхуки' : 'Webhooks' })
        await expect(grid.getByText('Archive', { exact: true })).toBeVisible()
        await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
        const search = page.getByRole('searchbox', {
          name: ru ? 'Поиск вебхуков' : 'Search webhooks',
        })
        await expect(search).toHaveCount(1)
        const address = grid.getByRole('link', { name: notifier.targetUrl })
        await expect(address).toHaveAttribute('href', notifier.targetUrl)
        const ratios = await grid.locator('.badge, .webhook-url').evaluateAll((elements) =>
          elements.map((element) => {
            const style = getComputedStyle(element)
            const background = element.matches('a')
              ? style.getPropertyValue('--surface').trim()
              : style.backgroundColor
            return [style.color, background] as const
          }),
        )
        expect(ratios).toHaveLength(4)
        const measured = ratios.map(([fg, bg]) => contrast(fg, bg))
        expect(Math.min(...measured)).toBeGreaterThanOrEqual(4.5)
        await testInfo.attach('Contrast: address and status per row', {
          body: JSON.stringify(measured),
          contentType: 'application/json',
        })
        await page.screenshot({ path: testInfo.outputPath('subscriptions.png') })
        const sort = grid.getByRole('button', { name: ru ? /^Название:/ : /^Name:/ })
        if (width === 320) await sort.tap()
        else await sort.press('Enter')
        await expect(grid.getByRole('row').nth(1)).toContainText('Archive')
        await search.fill('/ready')
        await expect(grid.getByRole('row')).toHaveCount(2)
        await search.press('Escape')
        await expect(search).toHaveValue('')
        await expect(grid.getByRole('row')).toHaveCount(3)
        const filter = grid.getByRole('button', {
          name: ru ? /Значения в «Статус»/ : /Values in Status/,
        })
        await filter.press('Enter')
        const menu = page.getByRole('dialog', { name: ru ? 'Статус' : 'Status' })
        await menu.getByRole('checkbox', { name: ru ? /^На паузе/ : /^Paused/ }).click()
        await page.keyboard.press('Escape')
        await expect(filter).toBeFocused()
        await expect(grid.getByText(notifier.displayName)).toHaveCount(0)
        await search.fill('/ready')
        await expect(
          grid.getByText(ru ? 'Подходящие вебхуки не найдены' : 'No matching webhooks'),
        ).toBeInViewport({ ratio: 1 })
        await search.fill('/notifications')
        const history = grid.getByRole('button', {
          name: ru ? 'Попытки доставки · Archive' : 'Delivery attempts · Archive',
        })
        await history.press('Enter')
        const drawer = page.getByRole('dialog', { name: /Archive/ })
        const status = drawer.getByRole('combobox', { name: ru ? 'Статус' : 'Status' })
        await expect(drawer.getByRole('article')).toHaveCount(25)
        await expect(drawer.getByText('1–25', { exact: true })).toBeVisible()
        await page.screenshot({ path: testInfo.outputPath('delivery-history.png') })
        const next = drawer.getByRole('button', { name: ru ? 'Вперёд' : 'Next' })
        await expectReachable(next)
        await next.press('Enter')
        await expect(drawer.getByRole('article')).toHaveCount(1)
        await expect(drawer.getByRole('article')).toContainText(
          ru ? 'Документ удалён' : 'Document deleted',
        )
        await expect(next).toBeFocused()
        const previous = drawer.getByRole('button', { name: ru ? 'Назад' : 'Previous' })
        await previous.press('Enter')
        await expect(drawer.getByRole('article')).toHaveCount(25)
        await expect(previous).toBeFocused()
        const size = drawer.getByRole('navigation').getByRole('combobox')
        await chooseOption(size, '50')
        await expect(drawer.getByRole('article')).toHaveCount(26)
        await expect(size).toBeFocused()
        await expect(next).toHaveCount(0)
        await chooseOption(size, '25')
        await next.press('Enter')
        await expect(drawer.getByRole('article')).toHaveCount(1)
        await chooseOption(status, ru ? 'Доставлено' : 'Delivered')
        await expect(drawer.getByRole('article')).toHaveCount(25)
        await expect(next).toHaveCount(0)
        await chooseOption(status, ru ? 'Ожидает' : 'Pending')
        await expect(
          drawer.getByText(ru ? 'Нет доставок с таким статусом' : 'No deliveries with this status'),
        ).toBeVisible()
        await drawer.getByRole('button', { name: ru ? 'Обновить' : 'Refresh' }).click()
        await page.keyboard.press('Escape')
        await expect(history).toBeFocused()
        const edit = grid.getByRole('button', {
          name: ru ? 'Изменить · Archive' : 'Edit · Archive',
        })
        await edit.press('Enter')
        const dialog = page.getByRole('dialog', { name: ru ? 'Изменить вебхук' : 'Edit webhook' })
        await expect(dialog.getByRole('textbox', { name: ru ? 'Название' : 'Name' })).toHaveValue(
          'Archive',
        )
        const save = dialog.getByRole('button', { name: ru ? 'Сохранить' : 'Save' })
        await expect(save).toBeDisabled()
        await dialog.getByRole('textbox', { name: ru ? 'Название' : 'Name' }).fill('Archive 2')
        await expect(save).toBeEnabled()
        await page.screenshot({ path: testInfo.outputPath('webhook-editor.png') })
        await page.keyboard.press('Escape')
        await expect(edit).toBeFocused()
        await expect(search).toHaveValue('/notifications')
        if (width === 320) {
          await page.addStyleTag({ content: 'html { font-size: 200% }' })
          await expect(page.locator('html')).toHaveCSS('font-size', '32px')
          await expect(edit).toBeFocused()
          await expect(edit).toBeInViewport({ ratio: 1 })
          await expectReachable(edit)
          await page.screenshot({ path: testInfo.outputPath('actions-200.png') })
        }
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
        await issues.assertClean()
      })
    }
  })
}

test('keeps focus in the webhook list through failure and deferred removal', async ({
  page,
}, testInfo) => {
  const issues = watchBrowserIssues(page)
  await page.setViewportSize({ width: 320, height: 640 })
  await failDeletes(page, '/v1/webhooks/subscriptions/webhook-notifier', [1, 3])
  await openMockedApp(page, '/admin/webhooks', {
    authenticated: true,
    telemetryConsent: 'denied',
    webhooks: [notifier],
  })
  const remove = page.getByRole('button', { name: 'Delete · Ready notifier', exact: true })
  const action = page.getByRole('button', { name: 'Create webhook' })
  await remove.press('Enter')
  const confirm = page.getByRole('dialog', { name: 'Delete webhook?' })
  await expect(confirm.getByRole('button', { name: 'Cancel' })).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(remove).toBeFocused()
  await remove.press('Enter')
  const submit = confirm.getByRole('button', { name: 'Delete', exact: true })
  await page.evaluate(() => window.dispatchEvent(new Event('offline')))
  await submit.press('Enter')
  await expect(confirm.getByRole('alert')).toHaveText('Could not delete the webhook.')
  await expect(submit).toBeFocused()
  await page.screenshot({ path: testInfo.outputPath('webhook-confirm.png') })
  await page.keyboard.press('Escape')
  await expect(remove).toBeFocused()
  await page.evaluate(() => window.dispatchEvent(new Event('online')))
  await remove.press('Enter')
  await submit.press('Enter')
  await expect(confirm).toHaveCount(0)
  await expect(action).toBeFocused()
  const retry = page.getByRole('button', { name: 'Retry deletion · Ready notifier' })
  await expect(retry).toBeEnabled()
  await expect(page.getByText('Deletion pending', { exact: true })).toBeVisible()
  await expect(
    page.getByRole('button', { name: 'Delivery attempts · Ready notifier' }),
  ).toBeInViewport({ ratio: 1 })
  await expect(page.getByRole('button', { name: 'Edit · Ready notifier' })).toHaveCount(0)
  await expectReachable(retry)
  await page.screenshot({ path: testInfo.outputPath('webhook-interrupted.png') })
  await retry.click()
  await expect(confirm.getByRole('button', { name: 'Cancel' })).toBeFocused()
  await confirm.getByRole('button', { name: 'Retry deletion' }).press('Enter')
  await expect(page.getByText('No webhooks yet')).toBeVisible()
  await expect(action).toBeFocused()
  await issues.assertClean()
})
