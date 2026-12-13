import { useQuery } from '@tanstack/react-query'
import { BookOpen, Database, ExternalLink, HardDrive, RefreshCw, Server } from 'lucide-react'
import type { TFunction } from 'i18next'
import { useTranslation } from 'react-i18next'
import { queries } from '@/shared/api'
import type { DependencyStatus, StorageStatus } from '@/shared/api/generated'
import { versionApi } from '@/shared/api/version'
import { useApp } from '@/shared/contexts/app-context'
import { Tooltip } from '@/shared/Tooltip'
import { formatDate, formatRelative } from '@/shared/format'
import { healthStatusLabel, systemDetailLabel, tokenKindLabel } from '@/shared/lib/enumLabels'
import { screenPhase } from '@/shared/lib/screenPhase'
import {
  Badge,
  CopyButton,
  ErrorState,
  LoadingState,
  PageHeader,
  Panel,
  SettingsList,
  SettingsListItem,
} from '@/shared/ui'
import { getMcpConfigs } from './model/mcpConfigs'
import { useAdminBreadcrumb } from './useAdminBreadcrumb'

type HealthItem = Readonly<{
  detail: string
  icon: typeof Database
  name: string
  status: string
  message: string | null | undefined
}>

function dependencyItem(
  name: string,
  icon: typeof Database,
  dependency: DependencyStatus,
  t: TFunction,
  defaultMode?: string,
): HealthItem {
  return {
    name,
    icon,
    status: dependency.status,
    detail: dependency.mode === defaultMode ? '' : systemDetailLabel(dependency.mode, t),
    message: dependency.message,
  }
}

function storageItem(storage: StorageStatus, t: TFunction): HealthItem {
  return {
    name: t('admin.systemPage.storage'),
    icon: HardDrive,
    status: storage.status,
    detail: `${systemDetailLabel(storage.provider, t)}, ${systemDetailLabel(storage.topology, t)}`,
    message: storage.message,
  }
}

// A dependency is green only when it reports ok; "down" and "misconfigured"
// are hard failures, and everything else (degraded, unknown) is a warning.
function healthTone(status: string): string {
  if (status === 'ok') return 'ready'
  if (status === 'down' || status === 'misconfigured') return 'failed'
  return 'warning'
}

export default function SystemAdmin() {
  const { t } = useTranslation()
  const adminBreadcrumb = useAdminBreadcrumb()
  const { locale } = useApp()
  const origin = window.location.origin
  const mcpUrl = `${origin}/v1/mcp`
  const capabilitiesUrl = `${origin}/v1/mcp/capabilities`
  const configs = getMcpConfigs(origin)
  const readinessQuery = useQuery(queries.getReadinessOptions())
  const capabilitiesQuery = useQuery(queries.getMcpCapabilitiesOptions())
  const promptQuery = useQuery(queries.getAssistantSystemPromptOptions())
  const versionQuery = useQuery({
    queryKey: queries.getLatestVersionQueryKey(),
    queryFn: versionApi.getLatestVersion,
  })
  const readiness = readinessQuery.isError ? undefined : readinessQuery.data
  const capabilitiesPhase = screenPhase({
    loading: capabilitiesQuery.isPending,
    failed: capabilitiesQuery.isError,
  })
  const promptPhase = screenPhase({ loading: promptQuery.isPending, failed: promptQuery.isError })
  const healthItems: HealthItem[] = readiness
    ? [
        dependencyItem('PostgreSQL', Database, readiness.dependencies.postgres, t, 'postgres'),
        dependencyItem('Redis', Server, readiness.dependencies.redis, t, 'redis'),
        dependencyItem(
          t('admin.systemPage.knowledgePlane'),
          BookOpen,
          readiness.dependencies.knowledgePlane,
          t,
        ),
        storageItem(readiness.storage, t),
      ]
    : []
  const prompt = promptQuery.data?.rendered ?? promptQuery.data?.template

  return (
    <div className="system-page">
      <PageHeader eyebrow={adminBreadcrumb} title={t('admin.systemTitle')} />
      <Panel className="system-health">
        <div className="panel-heading">
          <h2>{t('admin.dependencies')}</h2>
          {readiness && (
            <Badge
              tone={
                readiness.status === 'ready'
                  ? 'ready'
                  : readiness.status === 'blocked'
                    ? 'failed'
                    : 'warning'
              }
            >
              {t(`admin.systemHealth.${readiness.status}`)}
            </Badge>
          )}
          {readiness?.checkedAt && (
            <Tooltip content={formatDate(readiness.checkedAt, locale)}>
              <time dateTime={readiness.checkedAt}>
                {formatRelative(readiness.checkedAt, locale, t('common.justNow'))}
              </time>
            </Tooltip>
          )}
        </div>
        {readinessQuery.isError && (
          <ErrorState
            title={t('admin.systemHealth.loadFailed')}
            onRetry={() => void readinessQuery.refetch()}
            retrying={readinessQuery.isFetching}
          />
        )}
        {readinessQuery.isPending && <LoadingState />}
        {readiness && (
          <div className="health-list">
            {readiness.message && <p>{readiness.message}</p>}
            {healthItems.map((item) => {
              const Icon = item.icon
              return (
                <div key={item.name}>
                  <Icon size={17} aria-hidden="true" />
                  <div>
                    <strong>{item.name}</strong>
                    {item.detail && <small>{item.detail}</small>}
                    {item.message && item.message !== item.detail && <small>{item.message}</small>}
                  </div>
                  <Badge tone={healthTone(item.status)}>{healthStatusLabel(item.status, t)}</Badge>
                </div>
              )
            })}
          </div>
        )}
        {versionQuery.isError ? (
          <ErrorState
            title={t('admin.systemHealth.versionFailed')}
            onRetry={() => void versionQuery.refetch()}
            retrying={versionQuery.isFetching}
          />
        ) : (
          versionQuery.data?.status === 'update_available' && (
            <div className="update-card">
              <div>
                <RefreshCw size={16} />
                <span>
                  <strong>
                    {t('admin.systemHealth.updateAvailable', {
                      version: versionQuery.data.latestVersion,
                    })}
                  </strong>
                  <small>
                    {t('admin.systemHealth.currentVersion', {
                      version: versionQuery.data.currentVersion,
                    })}
                  </small>
                </span>
              </div>
              {versionQuery.data.releaseUrl && (
                <a href={versionQuery.data.releaseUrl} target="_blank" rel="noreferrer">
                  {t('admin.systemHealth.releaseNotes')}
                  <ExternalLink size={12} />
                </a>
              )}
            </div>
          )
        )}
      </Panel>
      <Panel className="mcp-guide">
        <div className="panel-heading">
          <h2>{t('admin.mcpGuide')}</h2>
          <span>Streamable HTTP</span>
        </div>
        <div className="mcp-endpoints">
          <div>
            <span>{t('admin.mcpServerUrl')}</span>
            <code>{mcpUrl}</code>
            <CopyButton
              value={mcpUrl}
              iconOnly
              label={`${t('common.copy')}: ${t('admin.mcpServerUrl')}`}
            />
          </div>
          <div>
            <span>{t('admin.capabilitiesPolished')}</span>
            <code>{capabilitiesUrl}</code>
            <CopyButton
              value={capabilitiesUrl}
              iconOnly
              label={`${t('common.copy')}: ${t('admin.capabilitiesPolished')}`}
            />
          </div>
        </div>
        <p className="mcp-note">{t('admin.mcpScopeNote')}</p>
        {capabilitiesPhase === 'loading' && <LoadingState />}
        {capabilitiesPhase === 'error' && (
          <ErrorState
            title={t('admin.systemHealth.capabilitiesFailed')}
            onRetry={() => void capabilitiesQuery.refetch()}
            retrying={capabilitiesQuery.isFetching}
          />
        )}
        {capabilitiesPhase === 'ready' && capabilitiesQuery.data && (
          <div className="mcp-capability-summary">
            <Badge tone="active">{tokenKindLabel(capabilitiesQuery.data.tokenKind, t)}</Badge>
            <span>
              {t('admin.systemHealth.visibleWorkspaces', {
                count: capabilitiesQuery.data.visibleWorkspaceCount,
              })}
            </span>
            <span>
              {t('admin.systemHealth.visibleLibraries', {
                count: capabilitiesQuery.data.visibleLibraryCount,
              })}
            </span>
            <span>
              {t('admin.systemHealth.visibleTools', {
                count: capabilitiesQuery.data.tools?.length ?? 0,
              })}
            </span>
          </div>
        )}
        <SettingsList label={t('admin.mcpGuide')}>
          {configs.map(({ name, config }) => (
            <SettingsListItem
              key={name}
              title={name}
              actions={
                <CopyButton value={config} label={`${t('admin.copyConfig')}: ${name}`} iconOnly />
              }
            >
              <pre>{config}</pre>
            </SettingsListItem>
          ))}
          {promptPhase === 'ready' && (
            <SettingsListItem
              title={t('admin.systemPrompt')}
              actions={
                prompt && (
                  <CopyButton
                    value={prompt}
                    label={`${t('common.copy')}: ${t('admin.systemPrompt')}`}
                    iconOnly
                  />
                )
              }
            >
              <p>{t('admin.mcpParityDesc')}</p>
              <pre>{prompt || t('common.notAvailable')}</pre>
            </SettingsListItem>
          )}
        </SettingsList>
        {promptPhase === 'loading' && <LoadingState />}
        {promptPhase === 'error' && (
          <ErrorState
            title={t('admin.systemHealth.promptFailed')}
            onRetry={() => void promptQuery.refetch()}
            retrying={promptQuery.isFetching}
          />
        )}
      </Panel>
    </div>
  )
}
