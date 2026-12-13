# Credential encryption and key rotation

IronRAG stores AI account credentials, outbound webhook signing secrets and
webhook custom-header values, and issued service-identity secrets in
authenticated, row-bound `ironrag:enc:v3` envelopes. The master key must be kept
outside PostgreSQL and backed up separately.

The API and workers require `IRONRAG_CREDENTIAL_MASTER_KEY` at startup. They
read v3 records using the active or configured previous keys. An unknown key
ID or another format causes a read error.

`install.sh` generates a master key when it creates a fresh `.env`, and adds one
to an existing `.env` without the key. Docker Compose and Helm require the key to
be supplied (inline or through an external Secret). A key added to an existing
`.env` cannot decrypt values written before it existed: rewrap them with the key
that created them, or set those values again.

## Helm rollout behavior

Chart-rendered ConfigMaps and Secrets carry checksum annotations, so API, worker,
and startup pods restart whenever their runtime environment changes.

Helm cannot checksum a Secret named by `runtimeSecret.existingSecret`, so a
non-empty `runtimeSecret.restartNonce` (up to 128 characters) is required with
it. Change the nonce on every external Secret update. Reusing the nonce leaves
running pods on their old environment even if the external Secret object has
changed.

```yaml
runtimeSecret:
  existingSecret: ironrag-runtime-production
  restartNonce: "rotation-step-1"
```

## Three-phase master-key rotation

Encode 32 random bytes per key in standard Base64 with padding.
Key IDs contain 1-32 lowercase letters, digits, `.`, `_`, or `-` and start with
a lowercase letter or digit. When `IRONRAG_CREDENTIAL_MASTER_KEY_ID` is unset,
the active ID is `default`. `IRONRAG_CREDENTIAL_PREVIOUS_MASTER_KEYS` accepts up
to eight unique `id=padded-standard-base64-key` entries separated by commas without spaces,
strictly ascending by key ID and never equal to the active ID. A previous entry
is decrypt/rewrap-only.

Assume `key-2026-01` is active and `key-2026-07` is the new key.

### Phase 1: distribute the new key without switching

Keep the old key active. Distribute both keys to every API and worker:

```env
IRONRAG_CREDENTIAL_MASTER_KEY_ID=key-2026-01
IRONRAG_CREDENTIAL_MASTER_KEY=<old-key>
IRONRAG_CREDENTIAL_PREVIOUS_MASTER_KEYS=key-2026-07=<new-key>
```

Wait for every replica to restart so it can read data written with the new key.

### Phase 2: switch the active key

Make the new key active and retain the old key as previous:

```env
IRONRAG_CREDENTIAL_MASTER_KEY_ID=key-2026-07
IRONRAG_CREDENTIAL_MASTER_KEY=<new-key>
IRONRAG_CREDENTIAL_PREVIOUS_MASTER_KEYS=key-2026-01=<old-key>
```

Verify that all replicas have restarted with the new active key.

### Phase 3: rewrap, verify, and retire

Run the dry/apply/dry sequence:

```sh
ironrag-maintenance migrate credential-secrets
ironrag-maintenance migrate credential-secrets --apply
ironrag-maintenance migrate credential-secrets
```

Remove the old key only after:

- the final inventory reports no remaining old-key rows;
- every API and worker uses the new active key;
- database backups containing old-key envelopes have aged out according to the
  retention policy; and
- a restore drill confirms the retained backups and retained key material match.

Then remove the old entry, roll the reduced keyring to every replica, and verify
readiness again. Never delete the only copy of a retired key immediately; keep
it under the approved backup-retention and destruction policy.
