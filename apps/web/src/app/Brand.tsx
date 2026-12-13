import { Tooltip } from '@/shared/Tooltip'
import { getBranding } from './branding'

export function BrandMark({
  compact = false,
  className = 'brand-mark',
  size = 28,
}: Readonly<{ compact?: boolean; className?: string; size?: number }>) {
  const branding = getBranding()
  return (
    <img
      className={className}
      src={compact ? branding.iconUrl : branding.logoUrl}
      alt=""
      aria-hidden="true"
      width={size}
      height={size}
      style={{ objectFit: 'contain', width: size, height: size }}
    />
  )
}

export function Brand({
  compact = false,
  hint = true,
}: Readonly<{ compact?: boolean; hint?: boolean }>) {
  const branding = getBranding()
  return (
    <span className="brand" aria-label={branding.displayName}>
      <BrandMark compact={compact} />
      {!compact && (
        <Tooltip content={branding.displayName} disabled={!hint}>
          <span
            className="brand-type"
            style={{ minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis' }}
          >
            <strong>{branding.displayName}</strong>
          </span>
        </Tooltip>
      )}
    </span>
  )
}
