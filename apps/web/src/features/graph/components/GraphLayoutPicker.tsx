import {
  Atom,
  ChartPie,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  CircleDot,
  Blend,
  Combine,
  FileStack,
  Orbit,
  Network,
  Rows3,
  ScatterChart,
  Workflow,
} from 'lucide-react'
import { useTranslation } from 'react-i18next'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from '@/components/ui'
import { Button } from '@/shared/ui'
import { Tooltip } from '@/shared/Tooltip'
import { GRAPH_LAYOUT_OPTIONS, type GraphLayoutType } from '../model/config'

const icons = {
  force: Atom,
  hubs: Network,
  sources: FileStack,
  flow: Workflow,
  radial: CircleDot,
  circlepack: Blend,
  sectors: ChartPie,
  bands: Rows3,
  components: Combine,
  rings: Orbit,
  clusters: ScatterChart,
}

export function GraphLayoutPicker({
  value,
  onChange,
}: Readonly<{
  value: GraphLayoutType
  onChange: (layout: GraphLayoutType) => void
}>) {
  const { t } = useTranslation()
  const index = GRAPH_LAYOUT_OPTIONS.findIndex((option) => option.id === value)
  const active = GRAPH_LAYOUT_OPTIONS[index]!
  const Icon = icons[active.iconKey]
  const step = (direction: number) => {
    const count = GRAPH_LAYOUT_OPTIONS.length
    onChange(GRAPH_LAYOUT_OPTIONS[(index + direction + count) % count]!.id)
  }
  return (
    <div
      className="graph-layout-picker"
      role="group"
      aria-label={t('graph.layout')}
      onKeyDown={(event) => {
        if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return
        if (!event.currentTarget.contains(event.target as Node)) return
        event.preventDefault()
        step(event.key === 'ArrowLeft' ? -1 : 1)
      }}
    >
      <Button
        variant="ghost"
        size="icon"
        aria-label={t('graph.previousLayout')}
        onClick={() => step(-1)}
      >
        <ChevronLeft aria-hidden />
      </Button>
      <DropdownMenu>
        <Tooltip content={t(active.descriptionKey)}>
          <DropdownMenuTrigger asChild>
            <Button
              className="graph-layout-current"
              variant="ghost"
              aria-label={`${t('graph.layout')}: ${t(active.labelKey)}`}
            >
              <span key={value} aria-live="polite">
                <Icon aria-hidden />
                {t(active.labelKey)}
              </span>
              <ChevronDown aria-hidden />
            </Button>
          </DropdownMenuTrigger>
        </Tooltip>
        <DropdownMenuContent
          className="graph-layout-menu"
          align="center"
          collisionPadding={10}
          aria-label={t('graph.layout')}
        >
          <DropdownMenuRadioGroup
            value={value}
            onValueChange={(next) => {
              const option = GRAPH_LAYOUT_OPTIONS.find((item) => item.id === next)
              if (option) onChange(option.id)
            }}
          >
            {GRAPH_LAYOUT_OPTIONS.map((option) => {
              const LayoutIcon = icons[option.iconKey]
              return (
                <DropdownMenuRadioItem
                  key={option.id}
                  value={option.id}
                  aria-label={t(option.labelKey)}
                >
                  <LayoutIcon aria-hidden />
                  <span>
                    {t(option.labelKey)}
                    <small>{t(option.descriptionKey)}</small>
                  </span>
                </DropdownMenuRadioItem>
              )
            })}
          </DropdownMenuRadioGroup>
        </DropdownMenuContent>
      </DropdownMenu>
      <Button
        variant="ghost"
        size="icon"
        aria-label={t('graph.nextLayout')}
        onClick={() => step(1)}
      >
        <ChevronRight aria-hidden />
      </Button>
    </div>
  )
}
