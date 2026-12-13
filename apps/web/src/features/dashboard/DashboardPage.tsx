import { useQuery } from '@tanstack/react-query'
import { Bot, Lock, RefreshCw } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router-dom'

import { DocumentsLink, LibraryRequired } from '@/app/LibraryState'
import { queries } from '@/shared/api'
import { isDeniedQueryError } from '@/shared/api/runtime'
import { useApp } from '@/shared/contexts/app-context'
import { screenPhase } from '@/shared/lib/screenPhase'
import { Button, NoticeState, PageHeader, ScreenState } from '@/shared/ui'

import { DashboardContent } from './components/DashboardContent'
import { DashboardRefreshWarning } from './components/DashboardRefreshWarning'
import { dashboardAdapter } from './model/dashboardAdapter'
import { dashboardPollInterval } from './model/dashboardPolling'

function DashboardLoadingState({ label }: Readonly<{ label: string }>) {
  return (
    <output className="dashboard-skeleton" aria-label={label}>
      <div className="dashboard-metrics" aria-hidden="true">
        {[0, 1, 2].map((item) => (
          <div className="dashboard-skeleton__metric" key={item}>
            <span className="skeleton-line" />
            <span className="skeleton-line short" />
          </div>
        ))}
      </div>
      <div className="dashboard-grid" aria-hidden="true">
        <div className="panel dashboard-skeleton__panel">
          <span className="skeleton-line short" />
          <span className="skeleton-line" />
          <span className="skeleton-line" />
          <span className="skeleton-line short" />
        </div>
        <div className="panel dashboard-skeleton__panel">
          <span className="skeleton-line short" />
          <span className="skeleton-line" />
          <span className="skeleton-line short" />
        </div>
      </div>
    </output>
  )
}

export default function DashboardPage() {
  const { t } = useTranslation()
  const { activeLibrary, locale } = useApp()
  const libraryId = activeLibrary?.id ?? ''
  const query = useQuery({
    ...queries.getLibraryDashboardOptions({
      path: { libraryId },
    }),
    enabled: activeLibrary !== null,
    select: dashboardAdapter,
    refetchInterval: ({ state }) =>
      isDeniedQueryError(state.error) ? false : dashboardPollInterval(state.fetchFailureCount),
    refetchIntervalInBackground: false,
    refetchOnReconnect: ({ state }) => !isDeniedQueryError(state.error),
    refetchOnWindowFocus: true,
  })
  if (!activeLibrary) return <LibraryRequired title={t('nav.dashboard')} />

  const data = query.data
  const denied = isDeniedQueryError(query.error)
  // A poll that fails after the screen is already populated is a background
  // event, not a screen failure: the next poll usually succeeds, and replacing
  // rendered data with an error page loses everything the operator was reading.
  // The error screen is reserved for having nothing to show at all.
  const scenario = screenPhase({
    loading: query.isLoading,
    failed: query.isError && !data,
    empty: data?.metrics.total === 0,
  })

  const refresh = () => {
    void query.refetch()
  }

  return (
    <div>
      <PageHeader
        eyebrow={t('dashboard.eyebrow')}
        title={activeLibrary.name}
        actions={
          <>
            {!denied && (
              <Button onClick={refresh} disabled={query.isFetching}>
                <RefreshCw size={15} />
                {t('common.refresh')}
              </Button>
            )}
            {scenario !== 'empty' && (
              <Button variant="default" asChild>
                <Link to="/assistant">
                  <Bot size={16} aria-hidden="true" />
                  {t('dashboard.ask')}
                </Link>
              </Button>
            )}
          </>
        }
      />
      {!denied && query.isError && data && (
        <DashboardRefreshWarning label={t('dashboard.refreshFailed')} />
      )}
      {denied ? (
        <NoticeState
          title={t('dashboard.noAccess')}
          description={t('dashboard.noAccessDetail')}
          icon={<Lock size={26} aria-hidden="true" />}
        />
      ) : scenario === 'loading' ? (
        <DashboardLoadingState label={t('common.loading')} />
      ) : (
        <ScreenState
          scenario={scenario}
          onRetry={refresh}
          emptyText={t('documents.noDocs')}
          emptyHint={t('dashboard.emptyHint')}
          action={<DocumentsLink />}
        >
          {data && <DashboardContent data={data} locale={locale} />}
        </ScreenState>
      )}
    </div>
  )
}
