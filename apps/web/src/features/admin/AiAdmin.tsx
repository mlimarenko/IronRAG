import { AlertTriangle, CheckCircle2 } from 'lucide-react'
import { useMemo, useRef, useState } from 'react'
import { useSearchParams } from 'react-router-dom'
import { useTranslation } from 'react-i18next'

import { useApp } from '@/shared/contexts/app-context'
import type { AIScopeKind } from '@/shared/types'
import { Badge, Button, PageHeader, Tabs } from '@/shared/ui'
import { AccountsSection } from './ai/AccountsSection'
import { AiWizard } from './ai/AiWizard'
import { BindingsSection } from './ai/BindingsSection'
import { AiScopeField, DataBoundary } from './ai/common'
import { ModelsSection } from './ai/ModelsSection'
import { ProvidersSection } from './ai/ProvidersSection'
import { useAiAdminData } from './ai/api'
import {
  aiReadinessStage,
  reachableAiScope,
  recommendAiConfigSection,
  resolveBindingForPurpose,
  summarizeAiReadiness,
  type AiConfigSection,
} from './model/aiConfig'
import { useLibraryDeepLink } from '@/shared/hooks/useLibraryDeepLink'
import { useAdminBreadcrumb } from './useAdminBreadcrumb'

const SCOPES = new Set<AIScopeKind>(['instance', 'workspace', 'library'])
const SECTIONS = new Set<AiConfigSection>(['bindings', 'accounts', 'catalog'])
// Every binding purpose is required. Document understanding used to be
// exempt, which read as "you can skip this" while a deployment without it
// silently loses OCR and image content from every ingested document.
const REQUIRED_PURPOSES = [
  'extract_text',
  'extract_graph',
  'embed_chunk',
  'query_compile',
  'query_answer',
  'agent',
] as const

function parsedScope(value: string | null): AIScopeKind {
  return SCOPES.has(value as AIScopeKind) ? (value as AIScopeKind) : 'library'
}

function parsedSection(value: string | null): AiConfigSection {
  return SECTIONS.has(value as AiConfigSection) ? (value as AiConfigSection) : 'bindings'
}

export default function AiAdmin() {
  const { t } = useTranslation()
  const adminBreadcrumb = useAdminBreadcrumb()
  const { activeWorkspace, activeLibrary, selectLibrary } = useApp()
  const [params, setParams] = useSearchParams()
  const [accountCreateRequest, setAccountCreateRequest] = useState(0)
  const [consumedAccountCreateRequest, setConsumedAccountCreateRequest] = useState(0)
  const wizardTrigger = useRef<HTMLButtonElement>(null)
  const requestedScope = parsedScope(params.get('scope'))
  const selectedScope = reachableAiScope(
    requestedScope,
    Boolean(activeWorkspace),
    Boolean(activeLibrary),
  )
  const section = parsedSection(params.get('section'))
  const catalogSection = params.get('catalog') === 'providers' ? 'providers' : 'models'
  const wizardOpen = params.get('wizard') === '1'
  const scopeContext = useMemo(
    () => ({
      workspaceId: activeWorkspace?.id,
      libraryId: activeLibrary?.id,
    }),
    [activeLibrary?.id, activeWorkspace?.id],
  )
  const data = useAiAdminData(selectedScope, scopeContext)
  const readiness = useMemo(() => {
    const base = summarizeAiReadiness({
      selectedScope,
      availableAccounts: data.availableAccounts,
      localAccounts: data.localAccounts,
      bindingsForScope: data.bindingsForScope,
      instanceBindings: data.instanceBindings,
      workspaceBindings: data.workspaceBindings,
      models: data.models,
      providers: data.providers,
      priceRuleCount: data.models.length,
    })
    const missingPurposes = REQUIRED_PURPOSES.filter((purpose) => {
      const binding = resolveBindingForPurpose({
        purpose,
        selectedScope,
        bindingsForScope: data.bindingsForScope,
        instanceBindings: data.instanceBindings,
        workspaceBindings: data.workspaceBindings,
      }).effectiveBinding
      const account = data.availableAccounts.find((entry) => entry.id === binding?.accountId)
      const model = data.models.find((entry) => entry.id === binding?.modelCatalogId)
      return (
        binding?.state !== 'active' ||
        account?.state !== 'active' ||
        !model ||
        model.providerCatalogId !== account.providerId ||
        !model.allowedBindingPurposes.includes(purpose) ||
        !model.availableAccountIds.includes(account.id)
      )
    })
    return {
      ...base,
      totalPurposes: REQUIRED_PURPOSES.length,
      executableEffectiveBindings: REQUIRED_PURPOSES.length - missingPurposes.length,
      missingPurposes,
    }
  }, [
    data.availableAccounts,
    data.bindingsForScope,
    data.instanceBindings,
    data.localAccounts,
    data.models,
    data.providers,
    data.workspaceBindings,
    selectedScope,
  ])

  useLibraryDeepLink({
    params,
    setParams,
    activeLibraryId: activeLibrary?.id,
    selectLibrary,
  })
  const updateParam = (key: string, value: string | null) => {
    const next = new URLSearchParams(params)
    if (value === null) next.delete(key)
    else next.set(key, value)
    setParams(next)
  }
  const changeScope = (scope: AIScopeKind) => {
    if ((scope === 'workspace' && !activeWorkspace) || (scope === 'library' && !activeLibrary))
      return
    updateParam('scope', scope)
  }
  const changeSection = (nextSection: AiConfigSection) => {
    updateParam('section', nextSection)
  }
  const setWizard = (open: boolean) => {
    updateParam('wizard', open ? '1' : null)
  }
  const recommended = recommendAiConfigSection(readiness)
  const openRecommended = () => {
    changeSection(recommended)
    if (recommended === 'accounts') setAccountCreateRequest((value) => value + 1)
  }
  const ready = readiness.activeAccountCount > 0 && readiness.missingPurposes.length === 0
  const stage = aiReadinessStage(readiness.activeAccountCount, ready)
  const dataReady = !data.isLoading && !data.error
  const scopeKey = `${selectedScope}:${scopeContext.workspaceId ?? ''}:${scopeContext.libraryId ?? ''}`

  return (
    <div>
      <PageHeader
        eyebrow={adminBreadcrumb}
        title={t('admin.aiTitle')}
        actions={
          <Button
            ref={wizardTrigger}
            variant="default"
            disabled={!dataReady}
            onClick={() => setWizard(true)}
          >
            {t('admin.aiWizard.launch')}
          </Button>
        }
      />
      <div className="ai-scope-bar">
        <AiScopeField value={selectedScope} onChange={changeScope} />
        {dataReady && ready && (
          <div className="ai-readiness" role="status">
            <CheckCircle2 size={16} aria-hidden="true" />
            {t('admin.aiPanel.readiness.configuredRequired', {
              configured: readiness.executableEffectiveBindings,
              total: readiness.totalPurposes,
            })}
          </div>
        )}
      </div>
      <DataBoundary loading={data.isLoading} error={data.error} onRetry={() => void data.refetch()}>
        {!ready && (
          <div className="ai-readiness ai-readiness--warning">
            <AlertTriangle size={16} aria-hidden="true" />
            <div>
              {stage === 'missingAccounts'
                ? t('admin.aiPanel.readiness.missingAccountsDetail')
                : t('admin.aiPanel.readiness.missingBindingsDetail', {
                    purposes: readiness.missingPurposes
                      .map((purpose) => t(`admin.aiPanel.purposeLabels.${purpose}`))
                      .join(', '),
                  })}
            </div>
            {section !== recommended && (
              <Button size="sm" onClick={openRecommended}>
                {t(`admin.aiPanel.readiness.actions.${recommended}`)}
              </Button>
            )}
          </div>
        )}
        <Tabs
          id="ai-settings"
          label={t('admin.aiTitle')}
          value={section}
          onChange={changeSection}
          items={[
            { value: 'bindings', label: t('admin.bindings') },
            { value: 'accounts', label: t('admin.accounts') },
            { value: 'catalog', label: t('admin.catalog') },
          ]}
        >
          {section === 'bindings' && (
            <BindingsSection
              key={scopeKey}
              selectedScope={selectedScope}
              scopeContext={scopeContext}
              availableAccounts={data.availableAccounts}
              models={data.models}
              bindingsForScope={data.bindingsForScope}
              instanceBindings={data.instanceBindings}
              workspaceBindings={data.workspaceBindings}
            />
          )}
          {section === 'accounts' && (
            <AccountsSection
              key={`${scopeKey}:${accountCreateRequest}`}
              selectedScope={selectedScope}
              scopeContext={scopeContext}
              accounts={data.availableAccounts}
              providers={data.providers}
              requestCreate={
                accountCreateRequest > consumedAccountCreateRequest ? accountCreateRequest : 0
              }
              onCreateRequestConsumed={() => setConsumedAccountCreateRequest(accountCreateRequest)}
            />
          )}
          {section === 'catalog' && (
            <Tabs
              id="ai-catalog"
              label={t('admin.catalog')}
              value={catalogSection}
              onChange={(value) => updateParam('catalog', value === 'models' ? null : value)}
              items={[
                {
                  value: 'models',
                  label: t('admin.aiPanel.metrics.visibleModels'),
                  suffix: <Badge>{data.models.length}</Badge>,
                },
                {
                  value: 'providers',
                  label: t('admin.providers'),
                  suffix: <Badge>{data.providers.length}</Badge>,
                },
              ]}
            >
              {catalogSection === 'providers' ? (
                <ProvidersSection
                  providers={data.providers}
                  models={data.models}
                  accounts={data.availableAccounts}
                />
              ) : (
                <ModelsSection models={data.models} providers={data.providers} />
              )}
            </Tabs>
          )}
        </Tabs>
      </DataBoundary>
      {wizardOpen && (
        <AiWizard
          key={`${scopeContext.workspaceId ?? ''}:${scopeContext.libraryId ?? ''}`}
          data={data}
          onOpenChange={setWizard}
          fallbackFocus={() => wizardTrigger.current}
          selectedScope={selectedScope}
          onScopeChange={changeScope}
          scopeContext={scopeContext}
        />
      )}
    </div>
  )
}
