import { useId, useMemo, useState, type RefObject } from 'react'
import { useTranslation } from 'react-i18next'
import type { GraphNode } from '@/shared/types'
import { Button } from '@/shared/ui'

export function GraphNodeSelector({
  nodes,
  hiddenIds,
  selectedId,
  onSelect,
  buttonRef,
}: Readonly<{
  nodes: GraphNode[]
  hiddenIds: ReadonlySet<string>
  selectedId: string | null
  onSelect: (id: string) => void
  buttonRef: RefObject<HTMLButtonElement | null>
}>) {
  const { t } = useTranslation()
  const helpId = useId()
  const [keyboardNodeId, setKeyboardNodeId] = useState<string | null>(null)
  const visibleNodes = useMemo(
    () => nodes.filter((node) => !hiddenIds.has(node.id)),
    [nodes, hiddenIds],
  )
  const candidate = keyboardNodeId
    ? visibleNodes.findIndex((item) => item.id === keyboardNodeId)
    : -1
  const current =
    candidate >= 0
      ? candidate
      : Math.max(
          0,
          visibleNodes.findIndex((item) => item.id === selectedId),
        )
  const node = visibleNodes[current]

  return (
    <div className="graph-node-selector">
      <Button
        ref={buttonRef}
        variant="outline"
        disabled={!node}
        title={node ? `${node.label} (${node.id})` : undefined}
        aria-describedby={helpId}
        onFocus={() => {
          if (selectedId && visibleNodes.some((item) => item.id === selectedId)) {
            setKeyboardNodeId(selectedId)
          }
        }}
        onKeyDown={(event) => {
          if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || !node) return
          const { key } = event
          if (!['ArrowLeft', 'ArrowUp', 'ArrowRight', 'ArrowDown', 'Home', 'End'].includes(key))
            return
          event.preventDefault()
          const next =
            key === 'Home'
              ? 0
              : key === 'End'
                ? visibleNodes.length - 1
                : Math.max(
                    0,
                    Math.min(
                      visibleNodes.length - 1,
                      current + (key === 'ArrowLeft' || key === 'ArrowUp' ? -1 : 1),
                    ),
                  )
          setKeyboardNodeId(visibleNodes[next]!.id)
        }}
        onClick={() => {
          if (node) onSelect(node.id)
        }}
      >
        <span aria-live="polite" aria-atomic="true">
          {node
            ? t('graph.nodePosition', {
                position: current + 1,
                total: visibleNodes.length,
                label: node.label,
              })
            : t('graph.selectNode')}
        </span>
      </Button>
      <small id={helpId} className="graph-node-selector__help">
        {t('graph.keyboardNodeHelp')}
      </small>
    </div>
  )
}
