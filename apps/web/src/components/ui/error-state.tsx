import type { ReactNode } from 'react'
import { ActionGroup } from './action-group'
import { classes } from './classes'

export interface ErrorStateProps {
  title: ReactNode
  message: ReactNode
  icon?: ReactNode
  actions?: ReactNode
  detail?: ReactNode
  className?: string
}

export function ErrorState({ title, message, icon, actions, detail, className }: ErrorStateProps) {
  return (
    <div className={classes('pui-error-state', className)}>
      <div className="pui-error-state__body">
        {icon && (
          <span className="pui-error-state__icon" aria-hidden="true">
            {icon}
          </span>
        )}
        <div role="alert">
          <h2 className="pui-error-state__title">{title}</h2>
          <div className="pui-error-state__message">{message}</div>
        </div>
      </div>
      {actions && <ActionGroup>{actions}</ActionGroup>}
      {detail && <div className="pui-error-state__detail">{detail}</div>}
    </div>
  )
}
