import { useMemo, useState } from 'react'
import type { TFunction } from 'i18next'
import { useTranslation } from 'react-i18next'

import { DataGrid, useDataGridState, type GridColumn } from '@/shared/data-grid'
import { Badge, Segmented } from '@/shared/ui'
import type { ModelPickerOption } from '../model/modelPicker'

type ModelPickerFieldProps = Readonly<{
  options: ModelPickerOption[]
  value: string
  onChange: (key: string) => void
}>

type Facet = 'all' | 'serves' | 'vision' | 'in_catalog'

const FACETS: readonly Facet[] = ['serves', 'all', 'vision', 'in_catalog']

function matchesFacet(option: ModelPickerOption, facet: Facet): boolean {
  switch (facet) {
    case 'serves':
      return option.selectable
    case 'vision':
      return option.inputModalities.includes('image')
    case 'in_catalog':
      return Boolean(option.modelCatalogId)
    default:
      return true
  }
}

function formatTokens(value: number | undefined, locale: string): string {
  if (value === undefined) return '—'
  if (value >= 1000) return `${new Intl.NumberFormat(locale).format(Math.round(value / 1000))}K`
  return new Intl.NumberFormat(locale).format(value)
}

const modelOptionKey = (option: ModelPickerOption) => option.key

function modelNameCell(option: ModelPickerOption, t: TFunction, mixedCatalog: boolean) {
  return (
    <span className="model-picker-field__name">
      <strong>{option.modelName}</strong>
      {option.note && option.note !== 'not_in_catalog' && (
        <Badge tone={option.selectable ? 'neutral' : 'warning'}>
          {t(`admin.aiPanel.modelNotes.${option.note}`)}
        </Badge>
      )}
      {mixedCatalog && option.modelCatalogId && (
        <Badge>{t('admin.aiPanel.facets.in_catalog')}</Badge>
      )}
    </span>
  )
}

export function ModelPickerField({ options, value, onChange }: ModelPickerFieldProps) {
  const { t, i18n } = useTranslation()
  const grid = useDataGridState({ pageSize: 10 })
  const [facet, setFacet] = useState<Facet>('serves')
  const selected = options.find((option) => option.key === value)

  const facets = useMemo(
    () =>
      FACETS.filter(
        (entry) =>
          entry === 'all' ||
          (options.some((option) => matchesFacet(option, entry)) &&
            options.some((option) => !matchesFacet(option, entry))),
      ),
    [options],
  )
  const mixedCatalog = facets.includes('in_catalog')
  const activeFacet = facets.includes(facet) ? facet : 'all'
  const rows = useMemo(
    () => options.filter((option) => matchesFacet(option, activeFacet)),
    [options, activeFacet],
  )

  const columns = useMemo((): GridColumn<ModelPickerOption>[] => {
    const rate = new Intl.NumberFormat(i18n.language, { maximumFractionDigits: 8 })
    return [
      {
        id: 'model',
        label: t('admin.model'),
        value: (option) => option.modelName,
        searchText: (option) =>
          [
            option.modelName,
            option.note && option.note !== 'not_in_catalog'
              ? t(`admin.aiPanel.modelNotes.${option.note}`)
              : '',
            mixedCatalog && option.modelCatalogId ? t('admin.aiPanel.facets.in_catalog') : '',
          ].join(' '),
        cell: (option) => modelNameCell(option, t, mixedCatalog),
      },
      {
        id: 'context',
        label: t('admin.aiPanel.columns.context'),
        align: 'end',
        value: (option) => option.contextWindow ?? null,
        displayText: (option) => formatTokens(option.contextWindow, i18n.language),
      },
      {
        id: 'output',
        label: t('admin.aiPanel.columns.output'),
        align: 'end',
        value: (option) => option.maxOutputTokens ?? null,
        displayText: (option) => formatTokens(option.maxOutputTokens, i18n.language),
      },
      {
        id: 'inputPrice',
        label: t('admin.aiPanel.columns.inputPrice'),
        align: 'end',
        value: (option) => (option.price ? Number(option.price.input) : null),
        displayText: (option) =>
          option.price ? rate.format(option.price.input as unknown as number) : '—',
      },
      {
        id: 'outputPrice',
        label: t('admin.aiPanel.columns.outputPrice'),
        align: 'end',
        value: (option) => (option.price ? Number(option.price.output) : null),
        displayText: (option) =>
          option.price ? rate.format(option.price.output as unknown as number) : '—',
      },
      {
        id: 'currency',
        label: t('admin.aiPanel.columns.currency'),
        value: (option) => option.price?.currencyCode ?? null,
        displayText: (option) => option.price?.currencyCode ?? '—',
      },
    ]
  }, [t, i18n.language, mixedCatalog])
  // Entirely absent metadata is not a useful comparison column. Keep every
  // populated column and its shared search/sort/filter behaviour intact.
  const visibleColumns = columns.filter(
    (column) => column.id === 'model' || options.some((option) => column.value(option) !== null),
  )

  const capabilities =
    facets.length > 1 ? (
      <Segmented
        value={activeFacet}
        label={t('admin.aiPanel.facets.label')}
        items={facets.map((entry) => ({ value: entry, label: t(`admin.aiPanel.facets.${entry}`) }))}
        onChange={(entry) => {
          setFacet(entry)
          grid.setState((current) => ({ ...current, page: 1 }))
        }}
      />
    ) : null

  return (
    <div className="model-picker-field">
      {selected && (
        <output className="model-picker-field__selection" aria-label={t('admin.model')}>
          {t('admin.model')}: {modelNameCell(selected, t, mixedCatalog)}
        </output>
      )}
      <DataGrid<ModelPickerOption>
        rows={rows}
        rowId={modelOptionKey}
        columns={visibleColumns}
        selection={{
          activeRowId: value || null,
          onActivate: (option) => {
            if (option.selectable) onChange(option.key)
          },
          isSelectable: (option) => option.selectable,
          headerLabel: t('admin.aiPanel.selectColumn'),
          rowLabel: (option) => option.modelName,
        }}
        state={grid.state}
        onStateChange={grid.setState}
        ariaLabel={t('admin.model')}
        searchPlaceholder={t('admin.modelSearchPlaceholder')}
        emptyText={t('admin.aiPanel.messages.providerHasNoModels')}
        noMatchText={t('admin.aiPanel.messages.noModelMatchesFilter')}
        pageSizeOptions={[10, 25, 50]}
        toolbarExtras={capabilities}
      />
    </div>
  )
}
