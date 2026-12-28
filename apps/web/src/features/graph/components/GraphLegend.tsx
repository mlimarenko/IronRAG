import { ChevronDown, ChevronRight, EyeOff, CircleHelp, Focus, RotateCcw } from 'lucide-react'
import {
  memo,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type Dispatch,
  type SetStateAction,
} from 'react'
import { useTranslation } from 'react-i18next'
import { humanizeToken } from '@/shared/lib/enumLabels'
import { Button, DetailPopover, IconButton } from '@/shared/ui'
import { GRAPH_NODE_COLORS } from '../model/config'
import {
  NO_SUBTYPE_KEY,
  isolateLegendSubType,
  isolateLegendType,
  legendIsolation,
  legendSubtypes,
  subtypeFilterKey,
  toggleLegendSubType,
  toggleLegendType,
  type LegendFilter,
  type TypeLegendMap,
} from '../model/typeLegend'

type GraphLegendProps = Readonly<{
  legend: TypeLegendMap
  filter: LegendFilter
  onFilterChange: Dispatch<SetStateAction<LegendFilter>>
  onShowAll: () => void
  neighborhoodFocused?: boolean
}>

function GraphLegendImpl({
  legend,
  filter,
  onFilterChange,
  onShowAll,
  neighborhoodFocused,
}: GraphLegendProps) {
  const { t } = useTranslation()
  const [showAllSubtypes, setShowAllSubtypes] = useState<Set<string>>(new Set())
  const [collapsedTypes, setCollapsedTypes] = useState<Set<string>>(new Set())
  const anchor = useRef<{ type: string; key: string | undefined } | null>(null)
  const list = useRef<HTMLDivElement>(null)
  const isolated = legendIsolation(filter, legend)
  const canReset =
    neighborhoodFocused || filter.hiddenTypes.size > 0 || filter.hiddenSubTypes.size > 0
  const types = useMemo(
    () =>
      Array.from(legend.entries())
        .filter(([, stats]) => stats.count > 0)
        .sort((left, right) => right[1].count - left[1].count)
        .map(([type, stats]) => ({ type, count: stats.count, subTypes: legendSubtypes(stats) })),
    [legend],
  )

  // Restoring siblings above the active row can move it out of the scrollport.
  useLayoutEffect(() => {
    list.current
      ?.querySelector(':focus-visible')
      ?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' })
  }, [filter, collapsedTypes])

  function row(type: string, label: string, count: number, canIsolate: boolean, key?: string) {
    const typeLabel = t(`graph.nodeTypes.${type}`)
    const target = key ? `${typeLabel}, ${label}` : label
    const hidden = key ? filter.hiddenSubTypes.has(key) : filter.hiddenTypes.has(type)
    const only = key ? isolated?.subType === key : isolated?.type === type
    const isolate = () =>
      onFilterChange((current) =>
        key
          ? isolateLegendSubType(current, legend, type, key)
          : isolateLegendType(current, legend, type),
      )

    return (
      <div className="graph-legend__row" key={key ?? type}>
        <Button
          className="graph-legend__toggle"
          variant="ghost"
          aria-pressed={!hidden}
          onClick={(event) => {
            if (event.ctrlKey || event.metaKey) isolate()
            else if (
              event.shiftKey &&
              anchor.current &&
              Boolean(anchor.current.key) === Boolean(key) &&
              (!key || anchor.current.type === type)
            ) {
              const siblings = key
                ? (types.find((item) => item.type === type)?.subTypes ?? []).map(([subType]) =>
                    subtypeFilterKey(type, subType),
                  )
                : types.map((item) => item.type)
              const start = siblings.indexOf(key ? anchor.current.key! : anchor.current.type)
              const end = siblings.indexOf(key ?? type)
              if (start >= 0 && end >= 0) {
                onFilterChange((current) => {
                  const hidden = new Set(key ? current.hiddenSubTypes : current.hiddenTypes)
                  const hide = !hidden.has(key ?? type)
                  for (const sibling of siblings.slice(
                    Math.min(start, end),
                    Math.max(start, end) + 1,
                  )) {
                    if (hide) hidden.add(sibling)
                    else hidden.delete(sibling)
                  }
                  return key
                    ? { ...current, hiddenSubTypes: hidden }
                    : { ...current, hiddenTypes: hidden }
                })
              } else {
                onFilterChange((current) =>
                  key ? toggleLegendSubType(current, key) : toggleLegendType(current, type),
                )
              }
            } else {
              onFilterChange((current) =>
                key ? toggleLegendSubType(current, key) : toggleLegendType(current, type),
              )
            }
            anchor.current = { type, key }
          }}
        >
          {hidden ? (
            <EyeOff aria-hidden="true" />
          ) : (
            !key && (
              <span
                className="node-swatch"
                style={{ backgroundColor: GRAPH_NODE_COLORS[type] ?? GRAPH_NODE_COLORS.entity }}
              />
            )
          )}
          <span className="graph-legend__name">
            {label}
            {key && <span className="sr-only">, {typeLabel}</span>}
          </span>
          <small>{count}</small>
        </Button>
        {canIsolate && (
          <Button
            variant="ghost"
            className="graph-legend__only"
            aria-pressed={only}
            aria-label={`${t('graph.only')}: ${target}`}
            title={t('graph.only')}
            onClick={isolate}
          >
            <Focus aria-hidden />
          </Button>
        )}
      </div>
    )
  }

  return (
    <aside className="graph-legend" aria-label={t('graph.legend')}>
      <div className="graph-legend__heading">
        <strong>{t('graph.legend')}</strong>
        <DetailPopover
          hint={t('graph.legendHelp')}
          aria-label={t('graph.legend')}
          trigger={
            <Button variant="ghost" size="icon-sm" aria-label={t('graph.legendHelp')}>
              <CircleHelp aria-hidden />
            </Button>
          }
        >
          {t('graph.legendHelp')}
        </DetailPopover>
        {canReset && (
          <IconButton
            className="graph-legend__reset"
            size="icon-sm"
            label={t('graph.reset')}
            onClick={() => {
              onShowAll()
              anchor.current = null
              list.current?.querySelector<HTMLButtonElement>('.graph-legend__toggle')?.focus()
            }}
          >
            <RotateCcw aria-hidden />
          </IconButton>
        )}
      </div>
      <div ref={list} className="graph-legend__list">
        {types.map(({ type, count, subTypes }) => {
          const isHidden = filter.hiddenTypes.has(type)
          const isExpanded = !collapsedTypes.has(type)
          const showAll = showAllSubtypes.has(type)
          const limit = 3

          return (
            <div className="graph-legend__group" key={type}>
              <div className="graph-legend__type">
                {!isHidden && subTypes.length > 0 ? (
                  <Button
                    variant="ghost"
                    className="graph-legend__expand"
                    aria-expanded={isExpanded}
                    aria-label={t(isExpanded ? 'graph.collapseSubtypes' : 'graph.expandSubtypes', {
                      type: t(`graph.nodeTypes.${type}`),
                    })}
                    onClick={() =>
                      setCollapsedTypes((current) => {
                        const next = new Set(current)
                        if (next.has(type)) next.delete(type)
                        else next.add(type)
                        return next
                      })
                    }
                  >
                    {isExpanded ? (
                      <ChevronDown aria-hidden="true" />
                    ) : (
                      <ChevronRight aria-hidden="true" />
                    )}
                  </Button>
                ) : (
                  <span />
                )}
                {row(type, t(`graph.nodeTypes.${type}`), count, types.length > 1)}
              </div>
              {!isHidden && isExpanded && subTypes.length > 0 && (
                <div className="graph-legend__subtypes">
                  {(showAll ? subTypes : subTypes.slice(0, limit)).map(([subType, count]) =>
                    row(
                      type,
                      subType === NO_SUBTYPE_KEY ? t('graph.noSubType') : humanizeToken(subType),
                      count,
                      types.length > 1 || subTypes.length > 1,
                      subtypeFilterKey(type, subType),
                    ),
                  )}
                  {subTypes.length > limit && (
                    <Button
                      variant="ghost"
                      aria-expanded={showAll}
                      onClick={() =>
                        setShowAllSubtypes((current) => {
                          const next = new Set(current)
                          if (showAll) next.delete(type)
                          else next.add(type)
                          return next
                        })
                      }
                    >
                      {showAll
                        ? t('graph.showLess')
                        : t('graph.moreSubtypes', { count: subTypes.length - limit })}
                    </Button>
                  )}
                </div>
              )}
            </div>
          )
        })}
      </div>
    </aside>
  )
}

export const GraphLegend = memo(GraphLegendImpl)
