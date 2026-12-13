import { Select } from '@/components/ui'
import { useTranslation } from 'react-i18next'
import { Tooltip } from '@/shared/Tooltip'
import { GRAPH_LAYOUT_OPTIONS, type GraphLayoutType } from '../model/config'

export function GraphLayoutPicker({
  value,
  onChange,
}: Readonly<{
  value: GraphLayoutType
  onChange: (layout: GraphLayoutType) => void
}>) {
  const { t } = useTranslation()

  return (
    <label className="graph-layout-picker">
      <span>{t('graph.layout')}</span>
      <Tooltip
        content={t(
          GRAPH_LAYOUT_OPTIONS.find((option) => option.id === value)?.descriptionKey ??
            'graph.layout',
        )}
      >
        <Select
          aria-label={t('graph.layout')}
          value={value}
          options={GRAPH_LAYOUT_OPTIONS.map(({ id, labelKey }) => ({
            value: id,
            label: t(labelKey),
          }))}
          onValueChange={onChange}
        />
      </Tooltip>
    </label>
  )
}
