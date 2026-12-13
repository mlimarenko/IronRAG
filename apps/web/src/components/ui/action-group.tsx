import { forwardRef, type ComponentPropsWithoutRef } from 'react'
import { classes } from './classes'

export interface ActionGroupProps extends ComponentPropsWithoutRef<'div'> {
  align?: 'start' | 'end'
}

export const ActionGroup = forwardRef<HTMLDivElement, ActionGroupProps>(function ActionGroup(
  { align = 'start', className, ...props },
  ref,
) {
  return (
    <div
      {...props}
      ref={ref}
      data-slot="action-group"
      data-align={align}
      className={classes('pui-action-group', className)}
    />
  )
})
