import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  AlertTriangle,
  FileText,
  Inbox,
  ListFilter,
  LoaderCircle,
  Maximize,
  SlidersHorizontal,
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link, useSearchParams } from 'react-router-dom'
import { DocumentsLink, LibraryRequired } from '@/app/LibraryState'
import { SearchBox } from '@/components/ui'
import { useApp } from '@/shared/contexts/app-context'
import { knowledgeApi, queries } from '@/shared/api'
import { GraphPreparationError, type GraphTopologyProgress } from '@/shared/api/knowledge'
import { ApiError } from '@/shared/api/runtime'
import { formatNumber } from '@/shared/format'
import { graphStatusLabel } from '@/shared/lib/enumLabels'
import { Tooltip } from '@/shared/Tooltip'
import type { GraphEdge, GraphNode, GraphStatus } from '@/shared/types'
import { Badge, Button, Drawer, NoticeState, PageHeader, Progress } from '@/shared/ui'
import { GraphCanvas } from './GraphCanvas'
import { GraphInspector } from './components/GraphInspector'
import { GraphLayoutPicker } from './components/GraphLayoutPicker'
import { GraphLegend } from './components/GraphLegend'
import { useGraphAdjacency } from './hooks/useGraphAdjacency'
import { DEFAULT_GRAPH_LAYOUT, GRAPH_EDGE_RENDER_CAP, type GraphLayoutType } from './model/config'
import { mapGraphTopology } from './model/graphAdapter'
import { hasPublishedGraphCounts } from './model/graphStatus'
import {
  EMPTY_LEGEND_FILTER,
  buildTypeLegend,
  isNodeHiddenByLegend,
  type LegendFilter,
} from './model/typeLegend'

type StreamPhase = 'loading' | 'ready' | 'error' | 'denied'
const EMPTY_GRAPH: { nodes: GraphNode[]; edges: GraphEdge[] } = { nodes: [], edges: [] }

function statusTone(status: GraphStatus): string {
  if (status === 'ready') return 'ready'
  if (status === 'partial' || status === 'stale') return 'partial'
  if (status === 'failed') return 'failed'
  if (status === 'building' || status === 'rebuilding') return 'processing'
  return 'neutral'
}

function useGraphSummary(libraryId: string) {
  return useQuery({
    ...queries.getKnowledgeLibrarySummaryOptions({ path: { libraryId } }),
  })
}

function GraphWorkbench({ libraryId }: Readonly<{ libraryId: string }>) {
  const searchRef = useRef<HTMLInputElement>(null)
  const selectionFromKeyboard = useRef(false)
  const { t } = useTranslation()
  const { locale } = useApp()
  const [searchParams] = useSearchParams()
  const requestedNodeId = searchParams.get('nodeId')
  const summaryQuery = useGraphSummary(libraryId)
  const [retryToken, setRetryToken] = useState(0)
  const [snapshot, setSnapshot] = useState<{ nodes: GraphNode[]; edges: GraphEdge[] } | null>(null)
  const [streamPhase, setStreamPhase] = useState<StreamPhase>('loading')
  const [preparationError, setPreparationError] = useState<GraphPreparationError['status'] | null>(
    null,
  )
  const [progress, setProgress] = useState<GraphTopologyProgress | null>(null)
  const [selectedId, setSelectedId] = useState<string | null>(requestedNodeId)
  const [search, setSearch] = useState('')
  const [debouncedSearch, setDebouncedSearch] = useState('')
  const [legendFilter, setLegendFilter] = useState<LegendFilter>(EMPTY_LEGEND_FILTER)
  const [focusedNeighborhoodId, setFocusedNeighborhoodId] = useState<string | null>(null)
  const [layout, setLayout] = useState<GraphLayoutType>(DEFAULT_GRAPH_LAYOUT)
  const [showDenseEdges, setShowDenseEdges] = useState(false)
  const [filtersOpen, setFiltersOpen] = useState(false)
  const fitViewRef = useRef<(() => void) | null>(null)
  const updating = preparationError === 'superseded'
  const graphStatus = summaryQuery.data?.graphStatus
  const processing =
    graphStatus === 'stale' || graphStatus === 'rebuilding' || graphStatus === 'building'
  const queryClient = useQueryClient()
  const previewOptions = queries.getKnowledgeGraphPreviewOptions({ path: { libraryId } })
  const previewQuery = useQuery({
    ...previewOptions,
    enabled: (streamPhase === 'loading' || streamPhase === 'error') && (updating || processing),
    gcTime: 0,
    retry: false,
    refetchInterval: 30000,
  })
  const preview = useMemo(() => {
    const data = previewQuery.data
    if (
      !data?.nodes.length ||
      previewQuery.isError ||
      streamPhase === 'ready' ||
      streamPhase === 'denied'
    )
      return null
    return mapGraphTopology({
      documents: [],
      documentLinks: [],
      entities: data.nodes.map(({ id, label, nodeType }) => ({
        entityId: id,
        canonicalLabel: label,
        entityType: nodeType,
      })),
      relations: data.edges.map(({ fromNodeId, toNodeId, relationType, supportCount }) => ({
        subjectEntityId: fromNodeId,
        objectEntityId: toNodeId,
        predicate: relationType,
        supportCount,
      })),
    })
  }, [previewQuery.data, previewQuery.isError, streamPhase])
  const { nodes, edges } = snapshot ?? preview ?? EMPTY_GRAPH

  useEffect(() => {
    const handle = window.setTimeout(() => setDebouncedSearch(search), 250)
    return () => window.clearTimeout(handle)
  }, [search])

  useEffect(() => {
    let cancelled = false
    const controller = new AbortController()
    let timer: number | undefined

    // eslint-disable-next-line no-restricted-syntax -- NDJSON topology progress is not representable by a generated query option.
    void knowledgeApi
      .getGraphTopology(libraryId, {
        signal: controller.signal,
        onProgress: (nextProgress) => {
          if (!cancelled) setProgress(nextProgress)
        },
      })
      .then((topology) => {
        if (cancelled) return
        setSnapshot(mapGraphTopology(topology))
        setPreparationError(null)
        setStreamPhase('ready')
      })
      .catch((error: unknown) => {
        if (cancelled) return
        if (
          (error instanceof GraphPreparationError && error.status === 'superseded') ||
          (error instanceof ApiError &&
            (error.status === 409 || error.code === 'graph_preparation_capacity'))
        ) {
          setPreparationError('superseded')
          setProgress(null)
          timer = window.setTimeout(() => setRetryToken((current) => current + 1), 15000)
          return
        }
        setPreparationError(error instanceof GraphPreparationError ? error.status : null)
        setStreamPhase(
          error instanceof ApiError && [401, 403, 404].includes(error.status) ? 'denied' : 'error',
        )
      })

    return () => {
      cancelled = true
      window.clearTimeout(timer)
      controller.abort()
    }
  }, [libraryId, retryToken])

  const adjacency = useGraphAdjacency(nodes, edges)

  const handleSelect = useCallback((nodeId: string | null) => {
    setSelectedId(nodeId)
    if (typeof window === 'undefined') return
    const next = new URLSearchParams(window.location.search)
    if (nodeId) next.set('nodeId', nodeId)
    else next.delete('nodeId')
    const query = next.toString()
    const search = query ? `?${query}` : ''
    window.history.replaceState(
      window.history.state,
      '',
      `${window.location.pathname}${search}${window.location.hash}`,
    )
  }, [])

  const handleFitViewReady = useCallback((fit: () => void) => {
    fitViewRef.current = fit
  }, [])

  const closeInspector = useCallback(() => {
    handleSelect(null)
    if (selectionFromKeyboard.current) searchRef.current?.focus()
    selectionFromKeyboard.current = false
  }, [handleSelect])

  useEffect(() => {
    if (!selectedId || filtersOpen) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return
      event.preventDefault()
      closeInspector()
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [closeInspector, filtersOpen, selectedId])

  const focusedIds = useMemo(() => {
    if (!focusedNeighborhoodId || !adjacency.nodeById.has(focusedNeighborhoodId)) return null
    return new Set([
      focusedNeighborhoodId,
      ...(adjacency.neighborIds.get(focusedNeighborhoodId) ?? []),
    ])
  }, [adjacency.neighborIds, adjacency.nodeById, focusedNeighborhoodId])

  const hiddenIds = useMemo(() => {
    const result = new Set<string>()
    const normalizedSearch = debouncedSearch.trim().toLocaleLowerCase(locale)
    for (const node of nodes) {
      if (
        isNodeHiddenByLegend(legendFilter, node) ||
        (normalizedSearch.length > 0 &&
          !node.label.toLocaleLowerCase(locale).includes(normalizedSearch)) ||
        (focusedIds && !focusedIds.has(node.id))
      ) {
        result.add(node.id)
      }
    }
    return result
  }, [debouncedSearch, focusedIds, legendFilter, locale, nodes])

  const typeLegend = useMemo(() => buildTypeLegend(nodes), [nodes])
  const showAll = useCallback(() => {
    setLegendFilter(EMPTY_LEGEND_FILTER)
    setFocusedNeighborhoodId(null)
  }, [])
  const legend = (
    <GraphLegend
      legend={typeLegend}
      filter={legendFilter}
      neighborhoodFocused={!!focusedIds}
      onFilterChange={setLegendFilter}
      onShowAll={showAll}
    />
  )
  const selectedBasic = selectedId ? (adjacency.nodeById.get(selectedId) ?? null) : null
  const ready = summaryQuery.data?.documentCountsByStatus?.ready ?? 0
  const covered = summaryQuery.data?.graphReadyDocumentCount ?? 0
  const showGap = graphStatus === 'partial' && ready > covered
  const nodeCount = summaryQuery.data?.nodeCount ?? nodes.length
  const edgeCount = summaryQuery.data?.edgeCount ?? edges.length
  const visibleNodeCount = nodes.length - hiddenIds.size
  const received = progress ? progress.nodesLoaded + progress.edgesLoaded : 0
  const expected = progress ? progress.expectedNodes + progress.expectedEdges : 0
  const verifying = expected > 0 && received === expected

  const retry = () => {
    if (streamPhase === 'denied') {
      void queryClient.resetQueries({ queryKey: previewOptions.queryKey, exact: true })
    }
    setSnapshot(null)
    setStreamPhase('loading')
    setPreparationError(null)
    setProgress(null)
    void summaryQuery.refetch()
    setRetryToken((current) => current + 1)
  }

  const coverage = showGap
    ? t('graph.coverage', {
        covered: formatNumber(covered, locale),
        total: formatNumber(ready, locale),
      })
    : undefined

  return (
    <div className="graph-page">
      <div className="graph-heading">
        <PageHeader title={t('graph.title')} />
        <div className="graph-counts" aria-live="polite">
          {preview ? (
            <>
              <span>{t(streamPhase === 'error' ? 'graph.previewOnly' : 'graph.preview')}</span>
              {streamPhase === 'error' && (
                <Button size="sm" onClick={retry}>
                  {t('common.tryAgain')}
                </Button>
              )}
              <span>
                {t('graph.previewCounts', {
                  nodes: formatNumber(nodes.length, locale),
                  edges: formatNumber(edges.length, locale),
                })}
              </span>
            </>
          ) : showGap ? (
            <Tooltip content={`${coverage} ${t('graph.coverageHint')}`}>
              <Link className="graph-coverage-link" to="/documents?status=graphgap">
                <FileText size={15} aria-hidden="true" />
                <span>
                  {t('graph.reviewGap', { value: formatNumber(ready - covered, locale) })}
                </span>
              </Link>
            </Tooltip>
          ) : (
            graphStatus && (
              <Badge tone={statusTone(graphStatus)}>{graphStatusLabel(graphStatus, t)}</Badge>
            )
          )}
          {!preview && graphStatus && hasPublishedGraphCounts(graphStatus) && (
            <>
              <span>
                {formatNumber(nodeCount, locale)} {t('graph.nodes')}
              </span>
              <span>
                {formatNumber(edgeCount, locale)} {t('graph.edges')}
              </span>
            </>
          )}
          {hiddenIds.size > 0 && (
            <span>
              {formatNumber(hiddenIds.size, locale)} {t('graph.hidden')}
            </span>
          )}
        </div>
      </div>

      {streamPhase === 'loading' && !preview && (
        <div className="graph-loading">
          <LoaderCircle className="spin" size={24} aria-hidden="true" />
          <div>
            <strong role="status">
              {updating
                ? t('graph.preparation.superseded')
                : t(verifying ? 'graph.verifying' : 'graph.loading')}
            </strong>
            {progress && !verifying && (
              <>
                <span>
                  {formatNumber(progress.nodesLoaded, locale)} /{' '}
                  {formatNumber(progress.expectedNodes, locale)} {t('graph.nodes')}
                </span>
                {progress.expectedEdges > 0 && (
                  <span>
                    {formatNumber(progress.edgesLoaded, locale)} /{' '}
                    {formatNumber(progress.expectedEdges, locale)} {t('graph.edges')}
                  </span>
                )}
              </>
            )}
          </div>
          {expected > 0 && !verifying && (
            <Progress value={(received / expected) * 100} label={t('graph.loading')} />
          )}
        </div>
      )}

      {(streamPhase === 'denied' || (streamPhase === 'error' && !preview)) && (
        <div className="state-card state-card--error" role="alert">
          <AlertTriangle size={22} />
          <div>
            <strong>{t('graph.failedToLoad')}</strong>
            {preparationError && <p>{t(`graph.preparation.${preparationError}`)}</p>}
            <Button size="sm" onClick={retry}>
              {t('common.tryAgain')}
            </Button>
          </div>
        </div>
      )}

      {streamPhase === 'ready' && nodes.length === 0 && (
        <NoticeState
          icon={<Inbox size={26} aria-hidden="true" />}
          title={t('graph.noGraph')}
          description={t('graph.noGraphDesc')}
          action={!showGap && <DocumentsLink />}
        />
      )}

      {nodes.length > 0 && (
        <div className={`graph-workbench${selectedBasic ? ' is-inspecting' : ''}`}>
          <div className="graph-toolbar" role="group" aria-label={t('graph.toolbar')}>
            <SearchBox
              ref={searchRef}
              title={t('graph.subtitle')}
              aria-description={t('graph.subtitle')}
              onKeyDown={(event) => {
                if (event.key !== 'Enter' || event.nativeEvent.isComposing) return
                const query = search.trim().toLocaleLowerCase(locale)
                if (!query) return
                let match: GraphNode | undefined
                for (const node of nodes) {
                  if (
                    isNodeHiddenByLegend(legendFilter, node) ||
                    (focusedIds && !focusedIds.has(node.id))
                  )
                    continue
                  const label = node.label.toLocaleLowerCase(locale)
                  if (label === query) {
                    match = node
                    break
                  }
                  if (!match && label.includes(query)) match = node
                }
                if (match) {
                  selectionFromKeyboard.current = true
                  handleSelect(match.id)
                }
              }}
              value={search}
              onChange={setSearch}
              placeholder={t('graph.searchPlaceholder')}
            />
            <GraphLayoutPicker value={layout} onChange={setLayout} />
            {edges.length > GRAPH_EDGE_RENDER_CAP && (
              <Tooltip
                content={t(
                  showDenseEdges ? 'graph.showSampledEdgesHint' : 'graph.showDenseEdgesHint',
                )}
              >
                <Button
                  variant={showDenseEdges ? 'default' : 'secondary'}
                  aria-pressed={showDenseEdges}
                  aria-label={t('graph.density')}
                  onClick={() => setShowDenseEdges((current) => !current)}
                >
                  <SlidersHorizontal size={14} />
                  <span>{t('graph.density')}</span>
                </Button>
              </Tooltip>
            )}
            <Tooltip content={t('graph.filters')}>
              <Button
                variant="secondary"
                className="graph-filter-trigger"
                aria-label={t('graph.filters')}
                onClick={() => setFiltersOpen(true)}
              >
                <ListFilter size={14} />
                <span>{t('graph.filters')}</span>
              </Button>
            </Tooltip>
            <Tooltip content={t('graph.fit')}>
              <Button
                variant="secondary"
                aria-label={t('graph.fit')}
                onClick={() => fitViewRef.current?.()}
              >
                <Maximize size={14} />
                <span>{t('graph.fit')}</span>
              </Button>
            </Tooltip>
          </div>

          {legend}
          <GraphCanvas
            nodes={nodes}
            edges={edges}
            hiddenIds={hiddenIds}
            selectedId={selectedId}
            layout={layout}
            showDenseEdges={showDenseEdges}
            showNoMatch={visibleNodeCount === 0}
            onSelect={(id) => {
              selectionFromKeyboard.current = false
              handleSelect(id)
            }}
            onFitViewReady={handleFitViewReady}
          />
          <GraphInspector
            libraryId={libraryId}
            selectedBasic={selectedBasic}
            adjacency={adjacency}
            neighborhoodFocused={focusedNeighborhoodId === selectedId}
            onClose={closeInspector}
            onSelectNode={(id) => handleSelect(id)}
            onFocusNeighborhood={(id) => {
              setFocusedNeighborhoodId((current) => (current === id ? null : id))
              setSearch('')
              setDebouncedSearch('')
              setLegendFilter(EMPTY_LEGEND_FILTER)
            }}
          />
        </div>
      )}

      <Drawer open={filtersOpen} onOpenChange={setFiltersOpen} title={t('graph.filters')}>
        {legend}
      </Drawer>
    </div>
  )
}

export default function GraphPage() {
  const { t } = useTranslation()
  const { activeLibrary } = useApp()
  const [searchParams, setSearchParams] = useSearchParams()
  const previousLibraryId = useRef<string | null>(null)
  const libraryId = activeLibrary?.id ?? null

  useEffect(() => {
    if (previousLibraryId.current && previousLibraryId.current !== libraryId) {
      const next = new URLSearchParams(searchParams)
      next.delete('nodeId')
      setSearchParams(next, { replace: true })
    }
    previousLibraryId.current = libraryId
  }, [libraryId, searchParams, setSearchParams])

  if (!libraryId) return <LibraryRequired title={t('graph.title')} />

  return <GraphWorkbench key={libraryId} libraryId={libraryId} />
}
