import { SearchBox, Select } from '@/components/ui'
import { ExternalLink } from 'lucide-react'
import { useEffect, useId, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useQuery } from '@tanstack/react-query'

import { queries, type WebIngestRunListItem, type WebIngestRunPageItem } from '@/shared/api'
import { Button, CopyButton, ErrorState, LoadingState } from '@/shared/ui'
import { webCandidateStateLabel, webClassificationReasonLabel } from '@/shared/lib/enumLabels'
import { isHttpUrl } from '@/shared/lib/httpUrl'

const WINDOW = 100

export function WebRunDetails({ run }: Readonly<{ run: WebIngestRunListItem }>) {
  const { t, i18n } = useTranslation()
  const headingId = useId()
  const [search, setSearch] = useState('')
  const [state, setState] = useState('all')
  const [offset, setOffset] = useState(0)
  const pages = useQuery(
    queries.listContentWebIngestRunPagesOptions({ path: { runId: run.runId } }),
  )
  const { refetch } = pages
  // Query structural sharing keeps the same summary until this run changes.
  const previous = useRef(run)
  useEffect(() => {
    if (previous.current !== run && previous.current.runId === run.runId) void refetch()
    previous.current = run
  }, [run, refetch])
  const allPages = useMemo(() => pages.data ?? [], [pages.data])
  const states = useMemo(() => {
    const values = new Set(allPages.map((page) => page.candidateState))
    if (state !== 'all') values.add(state)
    return [...values]
      .map((value) => ({ value, label: webCandidateStateLabel(value, t) }))
      .sort((a, b) => a.label.localeCompare(b.label))
  }, [allPages, state, t])
  const filtered = useMemo(() => {
    const needle = search.trim().toLowerCase()
    return allPages.filter(
      (page) =>
        (state === 'all' || page.candidateState === state) &&
        (!needle ||
          [
            pageUrl(page),
            page.contentType,
            page.classificationReason,
            page.classificationReason && webClassificationReasonLabel(page.classificationReason, t),
          ].some((value) => value?.toLowerCase().includes(needle))),
    )
  }, [allPages, search, state, t])
  const start = Math.min(offset, Math.max(0, Math.ceil(filtered.length / WINDOW) - 1) * WINDOW)
  const visible = filtered.slice(start, start + WINDOW)

  return (
    <section className="candidate-panel" aria-labelledby={headingId}>
      <h2 className="sr-only" id={headingId}>
        {t('documents.webRunDetailsTitle')}
      </h2>
      <div className="funnel">
        {(['discovered', 'eligible', 'processed', 'failed'] as const).map((key) => (
          <div key={key}>
            <span>{t(`documents.pageStateLabels.${key}`)}</span>
            <strong>{run.counts[key].toLocaleString(i18n.language)}</strong>
          </div>
        ))}
      </div>
      {pages.isLoading && <LoadingState label={t('documents.loadingPages')} />}
      {pages.isError && (
        <ErrorState
          title={t('documents.pagesLoadFailed')}
          onRetry={() => void refetch()}
          retrying={pages.isFetching}
        />
      )}
      {allPages.length > 0 && (
        <div className="toolbar">
          <SearchBox
            value={search}
            onChange={(value) => {
              setSearch(value)
              setOffset(0)
            }}
            placeholder={t('documents.pageSearchPlaceholder')}
          />
          <Select
            aria-label={t('documents.pageStatus')}
            value={state}
            options={[{ value: 'all', label: t('documents.allPageStatuses') }, ...states]}
            onValueChange={(value) => {
              setState(value)
              setOffset(0)
            }}
          />
        </div>
      )}
      <ul className="candidate-list">
        {visible.map((page) => {
          const url = pageUrl(page)
          const status = webCandidateStateLabel(page.candidateState, t)
          const reason =
            page.classificationReason && webClassificationReasonLabel(page.classificationReason, t)
          return (
            <li key={page.candidateId}>
              {isHttpUrl(url) ? (
                <a href={url} target="_blank" rel="noopener noreferrer">
                  <span>{url}</span>
                  <ExternalLink size={14} aria-hidden="true" />
                </a>
              ) : (
                <strong>{url || t('documents.pageUrlUnavailable')}</strong>
              )}
              <small>
                {!reason?.startsWith(`${status} `) && (
                  <span>
                    {status}
                    {reason && ' · '}
                  </span>
                )}
                {reason && <span>{reason}</span>}
                {run.mode === 'recursive_crawl' && ` · ${t('documents.maxDepth')} ${page.depth}`}
                {page.httpStatus ? ` · HTTP ${page.httpStatus}` : ''}
                {page.contentType ? ` · ${page.contentType}` : ''}
              </small>
            </li>
          )
        })}
      </ul>
      {pages.isSuccess && filtered.length === 0 && (
        <output className="inspector-section-state">
          {t(allPages.length ? 'documents.noMatchingPages' : 'documents.noPages')}
        </output>
      )}
      {filtered.length > WINDOW && (
        <div className="inspector-pager">
          <Button
            size="sm"
            disabled={start === 0}
            onClick={() => setOffset(Math.max(0, start - WINDOW))}
          >
            {t('documents.previous')}
          </Button>
          <span>
            {t('documents.pageWindowSummary', {
              from: start + 1,
              to: start + visible.length,
              total: filtered.length,
            })}
          </span>
          <Button
            size="sm"
            disabled={start + WINDOW >= filtered.length}
            onClick={() => setOffset(start + WINDOW)}
          >
            {t('documents.next')}
          </Button>
        </div>
      )}
      <div className="run-id-row">
        <span>{t('documents.runId')}</span>
        <code>{run.runId}</code>
        <CopyButton value={run.runId} iconOnly />
      </div>
    </section>
  )
}

function pageUrl(page: WebIngestRunPageItem) {
  return page.finalUrl ?? page.canonicalUrl ?? page.normalizedUrl ?? page.discoveredUrl ?? ''
}
