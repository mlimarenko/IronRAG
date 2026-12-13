import { useTranslation } from 'react-i18next'

import type { AssistantRuntimeStageSummary } from '@/shared/api/generated'
import { humanizeToken } from '@/shared/lib/enumLabels'

export function ExecutionTimeline({
  stages,
}: Readonly<{ stages: AssistantRuntimeStageSummary[] }>) {
  const { t, i18n } = useTranslation()
  const milliseconds = new Intl.NumberFormat(i18n.language, {
    style: 'unit',
    unit: 'millisecond',
    maximumFractionDigits: 0,
  })
  const seconds = new Intl.NumberFormat(i18n.language, {
    style: 'unit',
    unit: 'second',
    maximumFractionDigits: 1,
  })

  return (
    <dl className="debug-timeline">
      {stages.map(({ stageKind, stageLabel, durationMs }, index) => (
        <div key={`${stageKind}-${index}`}>
          <dt>
            {t(`assistant.runtimeStageLabels.${stageKind}`, {
              defaultValue: stageLabel || humanizeToken(stageKind),
            })}
          </dt>
          <dd>
            {durationMs == null
              ? t('common.notAvailable')
              : durationMs < 1000
                ? milliseconds.format(durationMs)
                : seconds.format(durationMs / 1000)}
          </dd>
        </div>
      ))}
    </dl>
  )
}
