import { EyeOff } from 'lucide-react'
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
import { Button } from '@/shared/ui'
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

const DEFAULT_VISIBLE_SUBTYPES = 6

function GraphLegendImpl({
  legend,
  filter,
  onFilterChange,
  onShowAll,
  neighborhoodFocused,
}: GraphLegendProps) {
  const { t } = useTranslation()
  const [expandedTypes, setExpandedTypes] = useState<Set<string>>(new Set())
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
  }, [filter, expandedTypes])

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
            else
              onFilterChange((current) =>
                key ? toggleLegendSubType(current, key) : toggleLegendType(current, type),
              )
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
            onClick={isolate}
          >
            {t('graph.only')}
          </Button>
        )}
      </div>
    )
  }

  return (
    <aside className="graph-legend" aria-label={t('graph.legend')}>
      <div className="graph-legend__heading">
        <strong>{t('graph.legend')}</strong>
        {canReset && (
          <Button
            variant="ghost"
            onClick={() => {
              onShowAll()
              list.current?.querySelector('button')?.focus()
            }}
          >
            {t('graph.reset')}
          </Button>
        )}
      </div>
      <div ref={list} className="graph-legend__list">
        {types.map(({ type, count, subTypes }) => {
          const isHidden = filter.hiddenTypes.has(type)
          const isExpanded = expandedTypes.has(type)
          const visibleSubTypes = isExpanded
            ? subTypes
            : subTypes.slice(0, DEFAULT_VISIBLE_SUBTYPES)
          const hiddenSubtypeCount = subTypes.length - visibleSubTypes.length

          return (
            <div className="graph-legend__group" key={type}>
              {row(type, t(`graph.nodeTypes.${type}`), count, types.length > 1)}
              {!isHidden && subTypes.length > 0 && (
                <div className="graph-legend__subtypes">
                  {visibleSubTypes.map(([subType, count]) =>
                    row(
                      type,
                      subType === NO_SUBTYPE_KEY ? t('graph.noSubType') : humanizeToken(subType),
                      count,
                      types.length > 1 || subTypes.length > 1,
                      subtypeFilterKey(type, subType),
                    ),
                  )}
                  {subTypes.length > DEFAULT_VISIBLE_SUBTYPES && (
                    <Button
                      variant="ghost"
                      aria-expanded={isExpanded}
                      onClick={() =>
                        setExpandedTypes((current) => {
                          const next = new Set(current)
                          if (next.has(type)) next.delete(type)
                          else next.add(type)
                          return next
                        })
                      }
                    >
                      {isExpanded
                        ? t('graph.showLess')
                        : t('graph.moreSubtypes', { count: hiddenSubtypeCount })}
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
