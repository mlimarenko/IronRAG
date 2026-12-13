import { describe, expect, it } from 'vitest'
import {
  customHeadersBody,
  deliveryTone,
  emptyWebhookForm,
  validateWebhookForm,
  webhookStatus,
  WEBHOOK_STATUS_TONE,
  type WebhookForm,
} from './webhookModel'

describe('webhookModel', () => {
  it('requires an HTTP target, events, and a 32-byte create secret', () => {
    const errors = validateWebhookForm(
      {
        ...emptyWebhookForm(),
        displayName: 'Events',
        targetUrl: 'ftp://example.test',
        secret: 'short',
      },
      { requireSecret: true },
    )
    expect(errors).toMatchObject({
      eventTypes: 'eventTypes',
      secret: 'secret',
      targetUrl: 'targetUrl',
    })
  })

  it('accepts a valid workspace subscription and serializes headers', () => {
    const form: WebhookForm = {
      ...emptyWebhookForm(),
      displayName: 'Lifecycle events',
      targetUrl: 'https://automation.example.test/hooks',
      secret: '12345678901234567890123456789012',
      eventTypes: ['revision.ready'],
      customHeaders: [{ id: 'header-1', name: 'X-Environment', value: 'test' }],
    }
    expect(validateWebhookForm(form, { requireSecret: true })).toEqual({})
    expect(customHeadersBody(form.customHeaders)).toEqual({ 'X-Environment': 'test' })
  })
})

describe('webhookStatus', () => {
  it('distinguishes a server-side deletion from an active retry and an ordinary pause', () => {
    const deleting = { active: false, deletionPending: true }
    expect(webhookStatus(deleting)).toBe('pending')
    expect(webhookStatus(deleting, 'draining')).toBe('draining')
    expect(webhookStatus(deleting, 'interrupted')).toBe('pending')
  })

  it.each([true, false])('keeps a local 202 ahead of stale active=%s', (active) => {
    const row = { active, deletionPending: false }
    expect(webhookStatus(row)).toBe(active ? 'active' : 'paused')
    expect(webhookStatus(row, 'draining')).toBe('draining')
    expect(webhookStatus(row, 'interrupted')).toBe('pending')
  })

  it('has a tone for every status', () => {
    expect(Object.keys(WEBHOOK_STATUS_TONE).sort()).toEqual([
      'active',
      'draining',
      'paused',
      'pending',
    ])
  })
})

describe('deliveryTone', () => {
  it('treats abandoned as a failure and pre-terminal states as in flight', () => {
    expect(deliveryTone('delivered')).toBe('ready')
    expect(deliveryTone('failed')).toBe('failed')
    expect(deliveryTone('abandoned')).toBe('failed')
    expect(deliveryTone('pending')).toBe('processing')
    expect(deliveryTone('delivering')).toBe('processing')
  })
})
