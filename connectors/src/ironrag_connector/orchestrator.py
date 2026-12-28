"""Apply one source fetch decision to IronRAG under the resolved policy.

The orchestrator is policy-aware but transport-agnostic: it does not
know about webhooks vs sweeps. Both code paths converge on
:meth:`Orchestrator.push_ref` and receive an outcome or a propagated failure.

Dispatch flow per item
=======================

1. Validate the source identity and resolve its route.
2. Only POLICY sources may skip a fetch when the token, dependent census
   and readable target still match.
3. Fetch a source decision. A new REQUIRED snapshot can be read once more
   before any write. Source-required deletes override ``on_missing=ignore``.
4. For a materialized item, choose action per policy:
   * No existing doc and ``on_new=create`` -> ``create_document`` (201,
     synchronous).
   * No existing doc and ``on_new=skip`` -> ``skipped_new``.
   * Existing doc and ``on_changed=replace`` -> ``create_revision`` (202,
     polled to terminal via ``wait_for_operation``).
   * Existing doc and ``on_changed=skip`` -> ``skipped_changed``.
5. On a 409 ``duplicate_content`` create conflict: apply
   ``on_duplicate_content`` without adopting the conflicting document as
   source-owned; identical bytes can belong to a different external key.
6. Update the source cursor and materialized-copy registry only after the
   requested target state is established.
7. Dependents: claim each one in durable membership, push it, then record
   the parent's census at the enumerated tokens and release the claims the
   complete fetch omitted. Released copies wait for the completeness-gated
   dependent reaper, since legacy owners may still lack claims. A vanished parent
   (fetch delete, webhook delete, required no-route) releases its whole set.

Async mutations (revisions, deletes) submit then poll: submission
(``create_revision``/``delete_document``) hands back an operation id,
:meth:`IronRagClient.wait_for_operation` polls it to a terminal state,
and this module reacts to that terminal state (ready = success,
superseded/canceled = defer to next sweep, failed = propagate).
"""

import asyncio
import hashlib
from collections.abc import Mapping
from dataclasses import dataclass, field, replace
from typing import Literal, assert_never
from uuid import UUID, uuid4
from weakref import WeakValueDictionary

import httpx

from .ironrag import (
    DocumentResource,
    IronRagAdmissionContentionError,
    IronRagClient,
    IronRagConflictError,
    IronRagContentUnsupportedError,
    IronRagContentUnsupportedProblemError,
    IronRagDuplicateContentError,
    IronRagError,
    IronRagMutationTimeoutError,
    IronRagNotFoundError,
    IronRagOperationFailedError,
    IronRagVisibilityConflictError,
    OperationHandle,
    OperationStatus,
    OperationStatusValue,
    ReplacementIdentity,
    RevisionFile,
    RevisionProvenance,
)
from .observability import get_logger
from .policy import (
    DeleteAction,
    DuplicateContentAction,
    PushPolicy,
    UpdateAction,
    UpsertAction,
)
from .routing import PolicyOverrides, ResolvedRoute, Router, RoutingError, UnroutedError
from .source import (
    SourceAdapter,
    SourceDeleteEnforcement,
    SourceExclusion,
    SourceFetchDeferred,
    SourceFetchDelete,
    SourceFetchMaterialized,
    SourceFetchResult,
    SourceItem,
    SourceItemRef,
    SourceMaterializationEnforcement,
    dependent_kinds,
)
from .state import (
    OMITTED_SCOPE,
    CursorRow,
    DocumentLocation,
    MaterializationAttempt,
    MaterializationObservation,
    MemberTarget,
    PayloadIdentity,
    StateStore,
)

log = get_logger(__name__)

OutcomeAction = Literal[
    "created",
    "replaced",
    "deleted",
    "noop_unchanged",
    "skipped_new",
    "skipped_changed",
    "skipped_missing",
    "skipped_duplicate_content",
    "skipped_duplicate_fail",
    "skipped_unsupported",
    "unrouted",
    "source_absent",
    "fetch_deferred",
]

#: One wording for a deferred create: the admission exists, publication is not
#: terminal yet, and the retry must reuse that exact admission.
CREATE_NOT_TERMINAL = "create admission accepted; publication not terminal yet"
REPLACEMENT_SUPERSEDED = "replacement superseded; new source observation required"


@dataclass(frozen=True)
class OrchestrationOutcome:
    ref: SourceItemRef
    action: OutcomeAction
    workspace_id: UUID | None
    library_id: UUID | None
    rule_description: str | None
    ironrag_document_id: str | None
    detail: str
    deferred: bool = False
    dependent_outcomes: tuple[OrchestrationOutcome, ...] = field(default_factory=tuple)
    exclusion: SourceExclusion = SourceExclusion.NONE
    admission: OperationHandle | None = None


class OrchestrationFailedError(IronRagOperationFailedError):
    """Validated POLICY primary failure with independently completed dependents.

    Still an exception for webhooks; neither failure is manufactured into success.
    """

    def __init__(
        self,
        primary_error: IronRagOperationFailedError,
        dependent_outcomes: tuple[OrchestrationOutcome, ...] = (),
        dependent_error: Exception | None = None,
    ) -> None:
        self.primary_error = primary_error
        self.dependent_outcomes = dependent_outcomes
        self.dependent_error = dependent_error
        super().__init__(primary_error.status)


@dataclass(frozen=True)
class _ExactTargetSnapshot:
    """Exact-key documents across every library relevant to one source id."""

    cursor: CursorRow | None
    known_locations: tuple[DocumentLocation, ...]
    relevant_libraries: frozenset[UUID]
    heads: dict[UUID, DocumentResource]

    @property
    def documents(self) -> dict[UUID, str]:
        return {library: str(head.id) for library, head in self.heads.items()}


@dataclass(frozen=True)
class _SweepPushMemo:
    """One successfully handled target snapshot within the active sweep."""

    change_token: str | None
    document_id: str | None


def _replacement_identity(item: SourceItem) -> ReplacementIdentity:
    return ReplacementIdentity(
        checksum=item.payload_checksum,
        byte_size=len(item.payload),
        mime_type=item.mime_type,
        file_name=item.file_name,
        title=item.title,
        document_hint=item.document_hint,
    )


def _primary_deferred(outcome: OrchestrationOutcome) -> bool:
    """Primary write is intentionally retried later, so dependents wait too."""
    return outcome.deferred


def _library_scope_fingerprint(library_ids: set[UUID]) -> str:
    canonical = "\n".join(sorted(str(library_id) for library_id in library_ids))
    return hashlib.sha256(canonical.encode("ascii")).hexdigest()


def _missing_requires_delete(
    policy: PushPolicy,
    enforcement: SourceDeleteEnforcement,
) -> bool:
    """One policy gate for source deletes, reaps, and proven absence."""
    return (
        enforcement is SourceDeleteEnforcement.REQUIRED or policy.on_missing is DeleteAction.DELETE
    )


def _validated_document_id(
    document: DocumentResource,
    *,
    library_id: UUID,
    external_key: str,
) -> str:
    """Return an id only for the exact canonical target that was requested."""
    if document.library_id != library_id or document.external_key != external_key:
        raise IronRagError(
            "IronRAG document library/external-key identity did not match "
            f"requested target {library_id}/{external_key}"
        )
    return str(document.id)


class Orchestrator:
    def __init__(
        self,
        *,
        adapter: SourceAdapter,
        ironrag: IronRagClient,
        router: Router,
        state: StateStore,
        policies: PolicyOverrides,
    ) -> None:
        self._adapter = adapter
        self._ironrag = ironrag
        self._router = router
        self._state = state
        self._policies = policies
        self._dependent_kinds = frozenset(dependent_kinds(adapter))
        # In-sweep dedup: collapses repeated push_item calls for the
        # same external_key down to one IronRAG mutation. Necessary
        # because dependents (images, attachments) can be reached from
        # multiple parents in one sweep -- without this every shared
        # image triggers a "same idempotency key used for a different
        # mutation request" 409 from IronRAG.
        self._sweep_pushed: dict[tuple[UUID, str], _SweepPushMemo] = {}
        self._pre_sweep_libraries_by_kind: dict[str, set[UUID]] = {}
        # Serialize all remote + state mutations for one source identity.
        # Weak values avoid retaining a lock forever for every item ever seen.
        # This is a single-process boundary; deployments run one connector
        # replica, so no distributed lock is required by the runtime contract.
        self._identity_locks: WeakValueDictionary[tuple[str, str], asyncio.Lock] = (
            WeakValueDictionary()
        )

    def reset_sweep_cache(
        self,
        pre_sweep_libraries_by_kind: Mapping[str, set[UUID]] | None = None,
    ) -> None:
        """Start a sweep with the library ownership snapshot it inherited."""
        self._sweep_pushed.clear()
        self._pre_sweep_libraries_by_kind = {
            kind: set(library_ids)
            for kind, library_ids in (pre_sweep_libraries_by_kind or {}).items()
        }

    def _identity_lock(self, ref: SourceItemRef) -> asyncio.Lock:
        key = (ref.kind, ref.item_id)
        lock = self._identity_locks.get(key)
        if lock is None:
            lock = asyncio.Lock()
            self._identity_locks[key] = lock
        return lock

    def _validate_ref_identity(self, ref: SourceItemRef) -> None:
        """Reject adapter identity drift before routing, reads, or mutation."""
        if ref.kind not in self._adapter.kinds:
            raise ValueError(
                f"undeclared source kind {ref.kind!r} for adapter {self._adapter.name}"
            )
        expected = self._adapter.external_key(ref.kind, ref.item_id)
        if ref.external_key != expected:
            raise ValueError(f"non-canonical source ref for {ref.kind}:{ref.item_id}")
        parsed = self._adapter.parse_external_key(ref.external_key)
        if parsed != (ref.kind, ref.item_id):
            raise ValueError(f"source ref does not round-trip for {ref.kind}:{ref.item_id}")

    def _validate_materialized_tree(
        self,
        requested_ref: SourceItemRef,
        item: SourceItem,
    ) -> None:
        """Validate a fetched item graph before its resolved route can mutate.

        ``raw`` is an opaque fetch aid and may legitimately be refreshed by an
        adapter. Identity, token, and routing facts are the captured snapshot
        contract: accepting drift in any of them would apply fresh bytes using
        a route and diff decision made for a different source state.
        """
        self._validate_ref_identity(item.ref)
        if item.ref.identity != requested_ref.identity:
            raise ValueError(
                "materialized source identity does not match requested ref "
                f"{requested_ref.kind}:{requested_ref.item_id}"
            )
        requested_snapshot = (
            requested_ref.change_token,
            requested_ref.dependents_token,
            requested_ref.routing_facts,
            requested_ref.materialization_enforcement,
        )
        materialized_snapshot = (
            item.ref.change_token,
            item.ref.dependents_token,
            item.ref.routing_facts,
            item.ref.materialization_enforcement,
        )
        if materialized_snapshot != requested_snapshot:
            raise ValueError(
                "materialized source snapshot does not match requested ref "
                f"{requested_ref.kind}:{requested_ref.item_id}"
            )

        pending = list(item.dependents)
        while pending:
            dependent = pending.pop()
            self._validate_ref_identity(dependent.ref)
            if dependent.ref.kind not in self._dependent_kinds:
                # A primary kind is proven by the census, not by a parent; a
                # membership claim on it would be meaningless (and this also
                # rejects an item depending on itself).
                raise ValueError(
                    f"dependent {dependent.ref.kind}:{dependent.ref.item_id} has a "
                    f"primary kind of adapter {self._adapter.name}"
                )
            pending.extend(dependent.dependents)

    def _relevant_libraries(
        self,
        ref: SourceItemRef,
        route: ResolvedRoute | None,
        cursor: CursorRow | None,
        locations: list[DocumentLocation],
    ) -> set[UUID]:
        try:
            library_ids = self._router.target_libraries()
        except RoutingError:
            # A delete event remains authoritative when the current routing
            # snapshot itself is unresolved. Durable/cursor/pre-sweep scope is
            # still known and must not become undeletable with the route.
            library_ids = set()
        library_ids.update(self._pre_sweep_libraries_by_kind.get(ref.kind, set()))
        library_ids.update(UUID(location.ironrag_library_id) for location in locations)
        if cursor is not None:
            library_ids.add(UUID(cursor.current_library_id))
        if route is not None:
            library_ids.add(route.library_id)
        return library_ids

    async def _discover_exact_targets(
        self,
        ref: SourceItemRef,
        route: ResolvedRoute | None,
        *,
        include_libraries: frozenset[UUID] = frozenset(),
    ) -> _ExactTargetSnapshot:
        """Read the complete authoritative target scope for one exact key.

        This is the sole discovery path used by source deletion and required
        materialization. Scanning only canonical exact keys prevents a stale
        registry id from deleting another source item's bytes.
        """
        cursor = self._state.get(ref.kind, ref.item_id)
        known_locations = tuple(self._state.locations_for(ref.kind, ref.item_id))
        relevant_libraries = self._relevant_libraries(
            ref,
            route,
            cursor,
            list(known_locations),
        )
        relevant_libraries.update(include_libraries)
        heads: dict[UUID, DocumentResource] = {}
        for library_id in sorted(relevant_libraries, key=str):
            found = await self._ironrag.find_document(library_id, ref.external_key)
            if found is not None:
                _validated_document_id(
                    found,
                    library_id=library_id,
                    external_key=ref.external_key,
                )
                heads[library_id] = found
        return _ExactTargetSnapshot(
            cursor=cursor,
            known_locations=known_locations,
            relevant_libraries=frozenset(relevant_libraries),
            heads=heads,
        )

    def _reconcile_exact_locations(
        self,
        ref: SourceItemRef,
        snapshot: _ExactTargetSnapshot,
    ) -> None:
        """Make the durable registry match a successful exact-key scan.

        A discovered replacement id must be persisted before any later delete
        attempt. If that mutation fails and routing changes before retry, the
        durable location remains the only restart-safe evidence that this
        library still contains source-owned bytes.
        """
        for location in snapshot.known_locations:
            library_id = UUID(location.ironrag_library_id)
            if library_id in snapshot.documents:
                continue
            self._state.remove_location(
                kind=ref.kind,
                item_id=ref.item_id,
                ironrag_library_id=location.ironrag_library_id,
                ironrag_document_id=location.ironrag_document_id,
            )
        for library_id, document_id in snapshot.documents.items():
            self._state.record_document_location(
                kind=ref.kind,
                item_id=ref.item_id,
                external_key=ref.external_key,
                ironrag_document_id=document_id,
                ironrag_library_id=str(library_id),
            )

    async def _delete_exact_targets(
        self,
        ref: SourceItemRef,
        targets: Mapping[UUID, str],
        policy: PushPolicy,
        *,
        enforcement: SourceDeleteEnforcement,
    ) -> str | None:
        """Delete exact-key targets through the canonical orphan mutation."""
        deleted_document_id: str | None = None
        for library_id in sorted(targets, key=str):
            outcome = await self._reap_orphan_locked(
                ref,
                library_id,
                targets[library_id],
                policy,
                enforcement=enforcement,
            )
            deleted_document_id = outcome.ironrag_document_id
        return deleted_document_id

    async def push_ref(
        self, ref: SourceItemRef, *, enrichment_scope: str | None = None
    ) -> OrchestrationOutcome:
        """Resolve route, fetch payload, push under the kind's policy.

        ``enrichment_scope`` is an explicit per-item admission plan. ``None``
        keeps today's default (no field sent, Full on the server); an explicit
        value is validated and must be supported by the request shape.
        """
        self._validate_ref_identity(ref)
        if enrichment_scope is not None and enrichment_scope not in {"full", "text_and_embedding"}:
            raise ValueError(f"unsupported enrichment scope: {enrichment_scope}")
        # Explicit full and the default plan must also have one wire identity.
        if enrichment_scope == "full":
            enrichment_scope = None
        if (
            enrichment_scope is not None
            and ref.materialization_enforcement is SourceMaterializationEnforcement.POLICY
        ):
            raise ValueError("explicit enrichment scope is not supported by the POLICY source path")
        await self._ironrag.ensure_visibility_contract()
        async with self._identity_lock(ref):
            return await self._push_ref_locked(ref, enrichment_scope=enrichment_scope)

    async def _resolve_ref_route(
        self,
        ref: SourceItemRef,
        policy: PushPolicy,
    ) -> ResolvedRoute | OrchestrationOutcome:
        try:
            return self._router.resolve(ref)
        except RoutingError as exc:
            log.warning(
                "orchestrator.unrouted",
                kind=ref.kind,
                item_id=ref.item_id,
                reason=str(exc),
            )
            if (
                isinstance(exc, UnroutedError)
                and ref.materialization_enforcement is SourceMaterializationEnforcement.REQUIRED
            ):
                return await self._apply_fetch_delete(
                    ref,
                    None,
                    policy,
                    SourceFetchDelete(
                        enforcement=SourceDeleteEnforcement.REQUIRED,
                        reason="required source item has no configured route",
                    ),
                )
            return OrchestrationOutcome(
                ref=ref,
                action="unrouted",
                workspace_id=None,
                library_id=None,
                rule_description=None,
                ironrag_document_id=None,
                detail=str(exc),
            )

    async def _unchanged_ref_outcome(
        self,
        ref: SourceItemRef,
        route: ResolvedRoute,
        cursor: CursorRow | None,
        current_location: DocumentLocation | None,
    ) -> tuple[OrchestrationOutcome | None, bool]:
        if ref.materialization_enforcement is SourceMaterializationEnforcement.REQUIRED:
            # An equal source token or an old successful payload receipt cannot
            # prove that this complete projection still owns the public head.
            return None, False
        token_matches = (
            cursor is not None
            and cursor.change_token is not None
            and ref.change_token is not None
            and cursor.change_token == ref.change_token
        )
        if not token_matches:
            return None, False
        assert cursor is not None
        if not self._parent_census_proven(ref):
            # Same primary token, but the dependent set is unproven (never
            # recorded, or the dependents token moved). Fetch so the parent's
            # complete dependent set can be claimed and released; the primary
            # copy itself is confirmed, not rewritten.
            return None, True
        if cursor.current_library_id != str(route.library_id) or current_location is None:
            return None, True
        # The cursor and location prove the source token was applied, not that
        # the current route's public head can still serve reads. An active
        # document with no readable revision is not an unchanged current copy;
        # confirm the head before suppressing materialization so a failed
        # initial publication is retried instead of latched.
        head = await self._ironrag.find_document(route.library_id, ref.external_key)
        if head is None or head.readable_revision_id is None:
            return None, True
        _validated_document_id(
            head,
            library_id=route.library_id,
            external_key=ref.external_key,
        )
        return (
            OrchestrationOutcome(
                ref=ref,
                action="noop_unchanged",
                workspace_id=route.workspace_id,
                library_id=route.library_id,
                rule_description=route.rule_description,
                ironrag_document_id=current_location.ironrag_document_id,
                detail=f"change_token unchanged ({ref.change_token}); cursor knows document id",
            ),
            False,
        )

    async def _cached_absence_outcome(
        self,
        ref: SourceItemRef,
        route: ResolvedRoute,
        cursor: CursorRow | None,
    ) -> OrchestrationOutcome | None:
        if (
            ref.change_token is None
            or ref.materialization_enforcement is not SourceMaterializationEnforcement.POLICY
        ):
            return None
        known_empty = self._state.get_empty_fetch(ref.kind, ref.item_id)
        if known_empty is None or known_empty.change_token != ref.change_token:
            return None
        known_locations = self._state.locations_for(ref.kind, ref.item_id)
        relevant_libraries = self._relevant_libraries(ref, route, cursor, known_locations)
        if known_empty.scope_fingerprint != _library_scope_fingerprint(relevant_libraries):
            return None
        cached_snapshot = await self._discover_exact_targets(ref, route)
        self._reconcile_exact_locations(ref, cached_snapshot)
        if not cached_snapshot.documents:
            return OrchestrationOutcome(
                ref=ref,
                action="source_absent",
                workspace_id=route.workspace_id,
                library_id=route.library_id,
                rule_description=route.rule_description,
                ironrag_document_id=None,
                detail=(
                    f"authoritative absence at change_token {ref.change_token}; "
                    "exact target absence revalidated"
                ),
            )
        # Enforcement is not stored in the negative cache. Ask the adapter to
        # classify the restored target again before reconciling it.
        self._state.clear_empty_fetch(ref.kind, ref.item_id)
        return None

    async def _prepare_materialization_target(
        self,
        ref: SourceItemRef,
        route: ResolvedRoute,
        policy: PushPolicy,
        *,
        enforcement: SourceMaterializationEnforcement,
        confirm_unchanged_after_materialization: bool,
    ) -> tuple[PushPolicy, bool, OrchestrationOutcome | None]:
        if enforcement is SourceMaterializationEnforcement.REQUIRED:
            return (
                replace(policy, on_changed=UpdateAction.REPLACE),
                False,
                None,
            )
        if not confirm_unchanged_after_materialization:
            return policy, False, None
        found = await self._ironrag.find_document(route.library_id, ref.external_key)
        if found is None:
            return policy, True, None
        document_id = _validated_document_id(
            found,
            library_id=route.library_id,
            external_key=ref.external_key,
        )
        self._state.record_document_location(
            kind=ref.kind,
            item_id=ref.item_id,
            external_key=ref.external_key,
            ironrag_document_id=document_id,
            ironrag_library_id=str(route.library_id),
        )
        if found.readable_revision_id is None:
            # An existing head with no readable revision is not an unchanged
            # current copy: materialize through the normal replace path. The
            # push binds the head's pending visibility intent, if any, so the
            # retry does not bypass admission.
            return policy, False, None
        return (
            policy,
            False,
            OrchestrationOutcome(
                ref=ref,
                action="noop_unchanged",
                workspace_id=route.workspace_id,
                library_id=route.library_id,
                rule_description=route.rule_description,
                ironrag_document_id=document_id,
                detail=(
                    f"change_token unchanged ({ref.change_token}); server confirms document present"
                ),
            ),
        )

    async def _push_materialized_primary(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        effective_policy: PushPolicy,
        *,
        enforcement: SourceMaterializationEnforcement,
        target_absence_confirmed: bool,
        enrichment_scope: str | None = None,
    ) -> OrchestrationOutcome:
        if enforcement is SourceMaterializationEnforcement.REQUIRED:
            return await self._push_required(
                item, route, effective_policy, enrichment_scope=enrichment_scope, fetched=True
            )
        return await self._push_item_locked(
            item,
            route,
            effective_policy,
            target_absence_confirmed=target_absence_confirmed,
        )

    async def _accept_required_intent(
        self, attempt: MaterializationAttempt
    ) -> MaterializationAttempt | Exception:
        """Replay an unknown intent send without changing its key or captured floor."""
        if attempt.phase == "intent_prepared":
            attempt = self._state.transition_materialization_attempt(
                attempt, phase="intent_submitting"
            )
        if attempt.phase != "intent_submitting":
            return attempt
        try:
            assert attempt.request is not None
            receipt = await self._ironrag.create_visibility_intent(
                attempt.document_id, request=attempt.request
            )
        except (IronRagError, httpx.HTTPError) as exc:
            return exc
        return self._state.transition_materialization_attempt(
            attempt, phase="intent_accepted", receipt=receipt
        )

    async def _reconcile_required_copy(
        self,
        ref: SourceItemRef,
        route: ResolvedRoute,
        library_id: UUID,
        attempt: MaterializationAttempt,
    ) -> str | None:
        """Prove this copy's current intent and historical-route public denial."""
        head = await self._ironrag.find_document(library_id, ref.external_key)
        if head is None:
            self._state.clear_move_priority(attempt)
            return "target disappeared during intent reconciliation; refetch required"
        if (
            _validated_document_id(head, library_id=library_id, external_key=ref.external_key)
            != attempt.document_id
        ):
            self._state.transition_materialization_attempt(attempt, phase="intent_superseded")
            return "target identity changed during intent reconciliation; refetch required"
        assert attempt.receipt is not None
        if head.visibility_intent_id != attempt.receipt.visibility_intent_id:
            self._state.transition_materialization_attempt(attempt, phase="intent_superseded")
            return "visibility intent is no longer current; refetch required"
        if library_id != route.library_id and head.readable_revision_id is not None:
            self._state.clear_move_priority(attempt)
            raise IronRagError("historical route copy is readable despite its retirement intent")
        return None

    @staticmethod
    def _retirement_current(
        attempt: MaterializationAttempt, snapshot: _ExactTargetSnapshot
    ) -> bool:
        head = snapshot.heads.get(UUID(attempt.library_id))
        return (
            head is not None
            and str(head.id) == attempt.document_id
            and attempt.phase == "intent_accepted"
            and attempt.receipt is not None
            and attempt.receipt.document_id == head.id
            and attempt.receipt.visibility_intent_id == head.visibility_intent_id
            and head.readable_revision_id is None
        )

    @staticmethod
    def _create_identity(
        item: SourceItem,
        document_id: str,
        replacement: ReplacementIdentity,
        enrichment_scope: str | None,
        parent_external_key: str | None,
    ) -> PayloadIdentity:
        return PayloadIdentity(
            document_id=UUID(document_id),
            operation="create",
            replacement=replacement,
            caller_key=item.idempotency_key,
            enrichment_scope=enrichment_scope,
            parent_external_key=parent_external_key,
        )

    @staticmethod
    def _owns_head(handle: OperationHandle, head: DocumentResource | None) -> bool:
        return (
            head is not None
            and handle.document_id == head.id
            and handle.result_revision_id is not None
            and handle.result_revision_id == head.readable_revision_id
            and handle.visibility_intent_id == head.visibility_intent_id
        )

    async def _reuse_created_admission(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        document_id: str,
        descriptor: ReplacementIdentity,
        snapshot: _ExactTargetSnapshot,
        enrichment_scope: str | None,
        parent_external_key: str | None,
    ) -> OrchestrationOutcome | None:
        ref = item.ref
        saved = self._state.created_admission(
            adapter=self._adapter.name,
            kind=ref.kind,
            item_id=ref.item_id,
            external_key=ref.external_key,
            library_id=str(route.library_id),
            document_id=document_id,
            materialization_token=ref.change_token,
            replacement=descriptor,
        )
        if saved is None:
            return None
        observation, attempt = saved
        handle = attempt.payload_receipt
        assert handle is not None
        confirmed = attempt.payload_applied
        if attempt.payload_identity != self._create_identity(
            item, document_id, descriptor, enrichment_scope, parent_external_key
        ):
            if confirmed:
                return None
            raise IronRagError(
                "queued create admission belongs to a different enrichment plan; "
                "refusing to reclassify it"
            )
        if confirmed:
            cursor = snapshot.cursor
            historical = self._state.retirement_attempts(observation)
            if (
                ref.change_token is None
                or cursor is None
                or cursor.change_token != ref.change_token
                or cursor.external_key != ref.external_key
                or cursor.current_library_id != observation.library_id
                or not self._owns_head(handle, snapshot.heads.get(route.library_id))
                or len(historical) + 1 != len(snapshot.heads)
                or not all(self._retirement_current(old, snapshot) for old in historical)
            ):
                return None
        else:
            accepted, unresolved, failures = await self._admit_required_copies(
                item, route, observation, snapshot, historical_only=True
            )
            if failures:
                raise failures[0]
            if unresolved:
                raise IronRagError("; ".join(unresolved))
            historical = tuple(accepted.values())
        return await self._complete_required_create(
            item, route, document_id, observation, handle, attempt, historical
        )

    async def _complete_required_create(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        document_id: str,
        observation: MaterializationObservation,
        handle: OperationHandle,
        attempt: MaterializationAttempt | None,
        historical_attempts: tuple[MaterializationAttempt, ...],
    ) -> OrchestrationOutcome | None:
        """Only a successful cursor commit proves READY. Recheck ownership on every sweep."""
        confirmed = attempt is not None and attempt.payload_applied
        if not confirmed:
            deferred = await self._settle_created_operation(
                item=item, route=route, document_id=document_id, handle=handle, pending=attempt
            )
            if deferred is not None:
                return deferred
        head = await self._ironrag.get_document(document_id)
        if head is not None:
            _validated_document_id(
                head, library_id=route.library_id, external_key=item.ref.external_key
            )
        if (
            head is None
            or not self._owns_head(handle, head)
            or handle.result_checksum != item.payload_checksum
        ):
            if confirmed:
                return None
            return _outcome(
                item.ref,
                route,
                "skipped_new",
                document_id,
                "create admission is not READY at the current public head",
                deferred=True,
                admission=handle,
            )
        if not await self._required_copy_closure(item, route, head, historical_attempts):
            return _outcome(
                item.ref,
                route,
                "skipped_new",
                document_id,
                "target membership changed during creation; reconcile next sweep",
                deferred=True,
                admission=handle,
            )
        self._state.upsert(
            kind=item.ref.kind,
            item_id=item.ref.item_id,
            change_token=item.ref.change_token,
            external_key=item.ref.external_key,
            ironrag_document_id=document_id,
            ironrag_library_id=str(route.library_id),
            expected_visibility_episode=observation.episode_id,
            expected_materialization_attempts=(
                (attempt, *historical_attempts) if attempt is not None else historical_attempts
            ),
            expected_copy_membership=self._required_copy_membership(
                item, route, document_id, historical_attempts
            ),
        )
        self._sweep_pushed[(route.library_id, item.ref.external_key)] = _SweepPushMemo(
            item.ref.change_token, document_id
        )
        return _outcome(
            item.ref,
            route,
            "noop_unchanged" if confirmed else "created",
            document_id,
            "created revision is still current"
            if confirmed
            else "create admission completed at the current public head",
            admission=handle,
        )

    async def _settle_created_operation(
        self,
        *,
        item: SourceItem,
        route: ResolvedRoute,
        document_id: str,
        handle: OperationHandle,
        pending: MaterializationAttempt | None,
    ) -> OrchestrationOutcome | None:
        """Only a matching terminal failure invalidates the pending receipt."""
        try:
            status = await self._ironrag.wait_for_operation(handle.operation_id)
        except IronRagMutationTimeoutError:
            return _outcome(
                item.ref,
                route,
                "skipped_new",
                document_id,
                CREATE_NOT_TERMINAL,
                deferred=True,
                admission=handle,
            )
        except IronRagOperationFailedError as exc:
            if (
                pending is not None
                and exc.status.id == handle.operation_id
                and exc.status.status is OperationStatusValue.FAILED
            ):
                self._state.discard_created_admission(pending)
            raise
        if status.id != handle.operation_id:
            raise IronRagError("create admission returned a mismatched operation identity")
        if status.status in (OperationStatusValue.CANCELED, OperationStatusValue.SUPERSEDED):
            if pending is not None:
                self._state.discard_created_admission(pending)
            raise IronRagError("create admission ended without publication")
        if status.status is not OperationStatusValue.READY:
            return _outcome(
                item.ref,
                route,
                "skipped_new",
                document_id,
                CREATE_NOT_TERMINAL,
                deferred=True,
                admission=handle,
            )
        return None

    async def _push_required(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        policy: PushPolicy,
        parent_external_key: str | None = None,
        *,
        enrichment_scope: str | None = None,
        fetched: bool = False,
    ) -> OrchestrationOutcome:
        """Accept independent denial for every exact copy before payload admission."""
        snapshot = await self._discover_exact_targets(item.ref, route)
        self._reconcile_exact_locations(item.ref, snapshot)
        current_id = snapshot.documents.get(route.library_id)
        descriptor = _replacement_identity(item)
        if current_id is not None:
            result = await self._reuse_created_admission(
                item, route, current_id, descriptor, snapshot, enrichment_scope, parent_external_key
            )
            if result is not None:
                return result
        observation = self._state.observe_materialization(
            adapter=self._adapter.name,
            kind=item.ref.kind,
            item_id=item.ref.item_id,
            external_key=item.ref.external_key,
            library_id=str(route.library_id),
            target_document_id=current_id,
            materialization_token=item.ref.change_token,
            replacement=descriptor,
        )
        attempts, unresolved, failures = await self._admit_required_copies(
            item,
            route,
            observation,
            snapshot,
            recovery_scope=(enrichment_scope or OMITTED_SCOPE) if fetched else None,
        )
        if failures:
            raise failures[0]
        if unresolved:
            return _outcome(
                item.ref, route, "skipped_changed", current_id, "; ".join(unresolved), deferred=True
            )
        cache_key = (route.library_id, item.ref.external_key)
        historical = tuple(
            attempt for library, attempt in attempts.items() if library != route.library_id
        )
        if current_id is None:
            return await self._create(
                item,
                route,
                policy,
                cache_key,
                parent_external_key,
                historical_attempts=historical,
                enrichment_scope=enrichment_scope,
                observation=observation,
            )
        return await self._revise(
            item,
            route,
            current_id,
            cache_key,
            parent_external_key,
            visibility_attempt=attempts[route.library_id],
            historical_attempts=historical,
            enrichment_scope=enrichment_scope,
        )

    async def _confirm_restored_denial(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        attempt: MaterializationAttempt,
        snapshot: _ExactTargetSnapshot,
        recovery_scope: str | None,
    ) -> MaterializationAttempt | None:
        """Only a fresh source read and the same pending intent can resume an attempt."""
        head = snapshot.heads.get(route.library_id)
        if (
            recovery_scope is None
            or len(snapshot.heads) != 1
            or head is None
            or head.workspace_id != route.workspace_id
            or not attempt.owns_restored_denial(head)
        ):
            return None
        receipt = attempt.receipt
        assert receipt is not None
        status = await self._ironrag.get_operation(receipt.async_operation_id)
        if status.status is not OperationStatusValue.READY or not status.matches_content_mutation(
            receipt.async_operation_id, receipt.mutation_id, route.workspace_id, route.library_id
        ):
            return None
        confirmed = await self._discover_exact_targets(
            item.ref, route, include_libraries=snapshot.relevant_libraries
        )
        current = confirmed.heads.get(route.library_id)
        if (
            confirmed.documents != snapshot.documents
            or current is None
            or current.workspace_id != route.workspace_id
            or not attempt.owns_restored_denial(current)
        ):
            return None
        if attempt.phase != "intent_superseded":
            return attempt
        restored, _ = self._prepare_revision_attempt(
            item,
            route,
            attempt.document_id,
            attempt,
            enrichment_scope=recovery_scope,
            restored_head=current,
        )
        return restored

    async def _admit_single_copy(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        observation: MaterializationObservation,
        snapshot: _ExactTargetSnapshot,
        library_id: UUID,
        document_id: str,
        recovery_scope: str | None,
    ) -> tuple[MaterializationAttempt | None, str | None, Exception | None]:
        attempt = self._state.prepare_materialization_attempt(
            observation,
            document_id=document_id,
            library_id=str(library_id),
        )
        if attempt.needs_pending_intent:
            if attempt.payload_receipt is not None:
                return None, REPLACEMENT_SUPERSEDED, None
            restored = await self._confirm_restored_denial(
                item, route, attempt, snapshot, recovery_scope
            )
            if restored is None:
                return (
                    None,
                    "visibility intent superseded; new source observation required",
                    None,
                )
            return restored, None, None
        accepted = await self._accept_required_intent(attempt)
        if isinstance(accepted, Exception):
            return None, None, accepted
        try:
            reason = await self._reconcile_required_copy(item.ref, route, library_id, accepted)
        except (IronRagError, httpx.HTTPError) as exc:
            return accepted, None, exc
        return accepted, reason, None

    async def _admit_required_copies(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        observation: MaterializationObservation,
        snapshot: _ExactTargetSnapshot,
        *,
        historical_only: bool = False,
        recovery_scope: str | None = None,
    ) -> tuple[dict[UUID, MaterializationAttempt], list[str], list[Exception]]:
        """Admit every exact copy independently and collect per-copy evidence.

        Returns the accepted attempts, the unresolved reasons and the failures;
        the caller decides which one wins, so one copy's failure never starves
        independent denial of the later copies.
        """
        attempts: dict[UUID, MaterializationAttempt] = {}
        unresolved: list[str] = []
        failures: list[Exception] = []
        for library_id, document_id in snapshot.documents.items():
            if historical_only and library_id == route.library_id:
                continue
            attempt, reason, failure = await self._admit_single_copy(
                item, route, observation, snapshot, library_id, document_id, recovery_scope
            )
            if attempt is not None:
                attempts[library_id] = attempt
            if reason is not None:
                unresolved.append(reason)
            if failure is not None:
                failures.append(failure)
        return attempts, unresolved, failures

    async def _required_copy_closure(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        head: DocumentResource,
        historical_attempts: tuple[MaterializationAttempt, ...],
    ) -> bool:
        snapshot = await self._discover_exact_targets(item.ref, route)
        expected = {
            UUID(library): document
            for library, document, _ in self._required_copy_membership(
                item, route, str(head.id), historical_attempts
            )
        }
        if snapshot.documents != expected:
            self._reconcile_exact_locations(item.ref, snapshot)
            return False
        changed = [
            old for old in historical_attempts if not self._retirement_current(old, snapshot)
        ]
        if changed:
            for old in changed:
                self._state.clear_move_priority(old)
            raise IronRagError("historical-copy retirement no longer denies public reads")
        current = snapshot.heads.get(route.library_id)
        return (
            current is not None
            and current.workspace_id == head.workspace_id
            and current.readable_revision_id == head.readable_revision_id
            and current.visibility_intent_id == head.visibility_intent_id
        )

    @staticmethod
    def _required_copy_membership(
        item: SourceItem,
        route: ResolvedRoute,
        current_id: str,
        historical_attempts: tuple[MaterializationAttempt, ...],
    ) -> frozenset[tuple[str, str, str]]:
        return frozenset(
            {(str(route.library_id), current_id, item.ref.external_key)}
            | {
                (attempt.library_id, attempt.document_id, item.ref.external_key)
                for attempt in historical_attempts
            }
        )

    def _parent_census_proven(self, ref: SourceItemRef) -> bool:
        """Whether the parent's dependent set is durably proven at these tokens."""
        if not self._dependent_kinds:
            return True
        census = self._state.parent_census(ref.kind, ref.item_id)
        return (
            census is not None
            and census.change_token == ref.change_token
            and ref.dependents_token is not None
            and census.dependents_token == ref.dependents_token
        )

    async def _push_dependents(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        outcomes: list[OrchestrationOutcome],
    ) -> tuple[tuple[OrchestrationOutcome, ...], tuple[MemberTarget, ...]]:
        """Claim and push each dependent, retaining completed outcomes even on failure."""
        members: list[MemberTarget] = []
        for dependent in item.dependents:
            dependent_policy = self._policies.for_kind(dependent.ref.kind)
            try:
                dependent_route = self._router.resolve(dependent.ref)
            except RoutingError:
                dependent_route = route
            member = MemberTarget(
                kind=dependent.ref.kind,
                item_id=dependent.ref.item_id,
                external_key=dependent.ref.external_key,
                ironrag_library_id=str(dependent_route.library_id),
            )
            # The claim precedes the push. A crash between the two leaves a
            # claim without a document, which is harmless; the reverse would
            # leave a live document no parent claims, which the dependent
            # reaper treats as an orphan.
            self._state.claim_member(
                parent_kind=item.ref.kind,
                parent_item_id=item.ref.item_id,
                member=member,
            )
            members.append(member)
            try:
                outcome = await self.push_item(
                    dependent,
                    dependent_route,
                    dependent_policy,
                    parent_external_key=item.ref.external_key,
                )
            except (
                IronRagContentUnsupportedError,
                IronRagContentUnsupportedProblemError,
            ) as exc:
                # The server proved this dependent's content can never be
                # ingested -- whether synchronously (an HTTP 400 admission
                # problem) or as a failed operation; both are the same terminal
                # outcome. It stays an enumerated member -- the claim above
                # keeps any legacy or server copy out of the reaper's reach --
                # but is deliberately not materialized, and it must neither
                # abort the parent nor leave its census unproven. Every other
                # failure still raises: a dependent the server has not proven
                # unsupported must not settle the parent's census.
                outcomes.append(
                    _outcome(
                        dependent.ref,
                        dependent_route,
                        "skipped_unsupported",
                        None,
                        "server-proven content rejection"
                        + (f" ({exc.failure_code})" if exc.failure_code else "")
                        + "; not materialized",
                    )
                )
                continue
            outcomes.append(outcome)
            if outcome.deferred:
                break
        return tuple(outcomes), tuple(members)

    def _cascade_parent_absence(self, ref: SourceItemRef) -> None:
        """Withdraw membership; only a complete dependent sweep proves orphan copies."""
        if not self._dependent_kinds or ref.kind not in self._adapter.primary_kinds:
            return
        released = self._state.release_parent(ref.kind, ref.item_id)
        if released:
            log.info(
                "orchestrator.parent_absent_cascade",
                kind=ref.kind,
                item_id=ref.item_id,
                released=len(released),
            )

    def _routing_unchanged(
        self, ref: SourceItemRef, route: ResolvedRoute, policy: PushPolicy
    ) -> bool:
        # A missing route on a tentative snapshot is not authority to delete.
        try:
            return (
                self._policies.for_kind(ref.kind) == policy and self._router.resolve(ref) == route
            )
        except RoutingError:
            return False

    def _fetch_deferred_outcome(
        self,
        ref: SourceItemRef,
        route: ResolvedRoute,
        current_location: DocumentLocation | None,
        deferred: SourceFetchDeferred,
    ) -> OrchestrationOutcome:
        """A read the source declined to answer: nothing is written and nothing is settled."""
        log.info(
            "orchestrator.fetch_deferred",
            kind=ref.kind,
            item_id=ref.item_id,
            reason=deferred.reason,
        )
        return OrchestrationOutcome(
            ref=ref,
            action="fetch_deferred",
            workspace_id=route.workspace_id,
            library_id=route.library_id,
            rule_description=route.rule_description,
            ironrag_document_id=(
                current_location.ironrag_document_id if current_location is not None else None
            ),
            detail=deferred.reason,
            deferred=True,
        )

    async def _fetch_with_recheck(
        self,
        ref: SourceItemRef,
        route: ResolvedRoute,
        policy: PushPolicy,
    ) -> tuple[SourceItemRef, SourceFetchResult]:
        fetch_result = await self._adapter.fetch(ref)
        if (
            isinstance(fetch_result, SourceFetchDeferred)
            and (fresh := fetch_result.recheck_for(ref)) is not None
            and self._routing_unchanged(fresh, route, policy)
        ):
            log.info("orchestrator.fetch_recheck", kind=ref.kind, item_id=ref.item_id)
            ref = fresh
            fetch_result = await self._adapter.fetch(ref)
        return ref, fetch_result

    async def _materialize_and_push_ref(
        self,
        ref: SourceItemRef,
        fetch_result: SourceFetchMaterialized,
        route: ResolvedRoute,
        policy: PushPolicy,
        current_location: DocumentLocation | None,
        *,
        confirm_unchanged_after_materialization: bool,
        enrichment_scope: str | None,
    ) -> OrchestrationOutcome:
        item = fetch_result.item
        self._validate_materialized_tree(ref, item)
        if fetch_result.enforcement is not ref.materialization_enforcement:
            raise ValueError(
                "materialization enforcement does not match enumerated ref for "
                f"{ref.kind}:{ref.item_id}"
            )
        if (
            fetch_result.enforcement is SourceMaterializationEnforcement.REQUIRED
            and not self._routing_unchanged(ref, route, policy)
        ):
            return self._fetch_deferred_outcome(
                ref, route, current_location, SourceFetchDeferred("routing changed during fetch")
            )

        (
            effective_policy,
            target_absence_confirmed,
            materialization_outcome,
        ) = await self._prepare_materialization_target(
            ref,
            route,
            policy,
            enforcement=fetch_result.enforcement,
            confirm_unchanged_after_materialization=confirm_unchanged_after_materialization,
        )
        parent_cursor_before_push = self._state.get(ref.kind, ref.item_id)
        if materialization_outcome is not None:
            # Same token and the server confirms the current copy: the primary
            # is settled without a write. The fetch happened for the dependent
            # census below, so do not return before it.
            primary = materialization_outcome
        else:
            # It produced something: any previously established absence is no
            # longer true for this source identity.
            self._state.clear_empty_fetch(ref.kind, ref.item_id)
            primary = await self._push_primary_settling_dependents(
                item,
                ref,
                route,
                effective_policy,
                enforcement=fetch_result.enforcement,
                target_absence_confirmed=target_absence_confirmed,
                enrichment_scope=enrichment_scope,
            )
        if _primary_deferred(primary):
            log.info(
                "orchestrator.dependents_deferred",
                kind=ref.kind,
                item_id=ref.item_id,
                action=primary.action,
                detail=primary.detail,
            )
            return primary
        if not self._dependent_kinds:
            return primary
        return await self._apply_dependents(item, ref, route, primary, parent_cursor_before_push)

    async def _push_ref_locked(
        self, ref: SourceItemRef, *, enrichment_scope: str | None = None
    ) -> OrchestrationOutcome:
        """Apply one validated ref while holding its identity mutation lock."""
        policy = self._policies.for_kind(ref.kind)
        route_result = await self._resolve_ref_route(ref, policy)
        if isinstance(route_result, OrchestrationOutcome):
            return route_result
        route = route_result

        cursor = self._state.get(ref.kind, ref.item_id)
        current_location = self._state.get_location(
            ref.kind,
            ref.item_id,
            str(route.library_id),
        )
        (
            unchanged_outcome,
            confirm_unchanged_after_materialization,
        ) = await self._unchanged_ref_outcome(
            ref,
            route,
            cursor,
            current_location,
        )
        if unchanged_outcome is not None:
            return unchanged_outcome

        # Only source-authoritative, successfully applied delete decisions enter
        # this cache. Deferred/failed reads never do: retrying them is the only
        # way to avoid freezing stale content behind an ambiguous negative read.
        cached_absence = await self._cached_absence_outcome(ref, route, cursor)
        if cached_absence is not None:
            return cached_absence

        ref, fetch_result = await self._fetch_with_recheck(ref, route, policy)
        if isinstance(fetch_result, SourceFetchDeferred):
            return self._fetch_deferred_outcome(ref, route, current_location, fetch_result)
        if isinstance(fetch_result, SourceFetchDelete):
            return await self._apply_fetch_delete(ref, route, policy, fetch_result)
        if isinstance(fetch_result, SourceFetchMaterialized):
            return await self._materialize_and_push_ref(
                ref,
                fetch_result,
                route,
                policy,
                current_location,
                confirm_unchanged_after_materialization=confirm_unchanged_after_materialization,
                enrichment_scope=enrichment_scope,
            )
        assert_never(fetch_result)

    async def _push_primary_settling_dependents(
        self,
        item: SourceItem,
        ref: SourceItemRef,
        route: ResolvedRoute,
        effective_policy: PushPolicy,
        *,
        enforcement: SourceMaterializationEnforcement,
        target_absence_confirmed: bool,
        enrichment_scope: str | None,
    ) -> OrchestrationOutcome:
        """Push the primary; a validated failure still settles completed dependents.

        The dependents are settled here rather than by the caller so a failing
        primary never discards the work its siblings already completed.
        """
        try:
            return await self._push_materialized_primary(
                item,
                route,
                effective_policy,
                enforcement=enforcement,
                target_absence_confirmed=target_absence_confirmed,
                enrichment_scope=enrichment_scope,
            )
        except OrchestrationFailedError as failure:
            completed: list[OrchestrationOutcome] = []
            try:
                await self._settle_dependents(item, ref, route, completed)
            except Exception as dependent_error:
                raise OrchestrationFailedError(
                    failure.primary_error, tuple(completed), dependent_error
                ) from failure.primary_error
            raise OrchestrationFailedError(
                failure.primary_error, tuple(completed)
            ) from failure.primary_error

    async def _apply_dependents(
        self,
        item: SourceItem,
        ref: SourceItemRef,
        route: ResolvedRoute,
        primary: OrchestrationOutcome,
        parent_cursor_before_push: CursorRow | None,
    ) -> OrchestrationOutcome:
        """Assemble a successful primary with independently settled dependents.

        Single injection point for parent linkage: every dependent (a page's
        attachments and inline images) is uploaded declaring its source item as
        parent via ``parent_external_key``. The orchestrator already knows the
        parent ref here, so no ``SourceItem.parent`` field is needed -- this is
        the one source of truth for the link. The backend derives
        ``document_role`` (``attached_context`` for image media, ``attachment``
        otherwise) from the declared parent; primary items pass no parent and
        stay ``role=primary``.
        """
        completed: list[OrchestrationOutcome] = []
        has_deferred_dependent = await self._settle_dependents(item, ref, route, completed)
        if has_deferred_dependent:
            self._state.restore(
                parent_cursor_before_push,
                kind=ref.kind,
                item_id=ref.item_id,
            )
            log.info(
                "orchestrator.primary_deferred_by_dependent",
                kind=ref.kind,
                item_id=ref.item_id,
                action=primary.action,
                dependent_count=len(completed),
            )

        return OrchestrationOutcome(
            ref=primary.ref,
            action=primary.action,
            workspace_id=primary.workspace_id,
            library_id=primary.library_id,
            rule_description=primary.rule_description,
            ironrag_document_id=primary.ironrag_document_id,
            detail=(
                f"{primary.detail}; dependent write deferred; retry next sweep"
                if has_deferred_dependent
                else primary.detail
            ),
            deferred=primary.deferred or has_deferred_dependent,
            dependent_outcomes=tuple(completed),
        )

    async def _settle_dependents(
        self,
        item: SourceItem,
        ref: SourceItemRef,
        route: ResolvedRoute,
        completed: list[OrchestrationOutcome],
    ) -> bool:
        """Settle the real fetched set independently of primary success.

        Failure or deferral writes no census. Keep completed outcomes available
        for a failure receipt even when a later dependent raises.
        """
        outcomes, members = await self._push_dependents(item, route, completed)
        if any(dep.deferred for dep in outcomes):
            return True
        # Release membership now, but never infer physical orphanhood from no
        # remaining claims: a legacy owning parent may still be unproven. The
        # completeness-gated dependent reaper owns all released-copy deletion.
        self._state.record_parent_census(
            kind=ref.kind,
            item_id=ref.item_id,
            change_token=ref.change_token,
            dependents_token=ref.dependents_token,
            members=members,
        )
        return False

    @staticmethod
    def _route_context(route: ResolvedRoute | None) -> tuple[UUID | None, UUID | None, str | None]:
        if route is None:
            return None, None, None
        return route.workspace_id, route.library_id, route.rule_description

    def _skipped_fetch_delete_outcome(
        self,
        ref: SourceItemRef,
        route: ResolvedRoute | None,
        decision: SourceFetchDelete,
    ) -> OrchestrationOutcome:
        workspace_id, library_id, rule_description = self._route_context(route)
        current_location = (
            self._state.get_location(ref.kind, ref.item_id, str(route.library_id))
            if route is not None
            else None
        )
        return OrchestrationOutcome(
            ref=ref,
            action="skipped_missing",
            workspace_id=workspace_id,
            library_id=library_id,
            rule_description=rule_description,
            ironrag_document_id=(
                current_location.ironrag_document_id if current_location is not None else None
            ),
            detail=(
                f"source requested policy deletion ({decision.reason}); "
                f"policy on_missing=ignore for kind={ref.kind}"
            ),
            exclusion=decision.exclusion,
        )

    def _record_applied_source_absence(
        self,
        ref: SourceItemRef,
        snapshot: _ExactTargetSnapshot,
        decision: SourceFetchDelete,
    ) -> None:
        for location in snapshot.known_locations:
            self._state.remove_location(
                kind=ref.kind,
                item_id=ref.item_id,
                ironrag_library_id=location.ironrag_library_id,
                ironrag_document_id=location.ironrag_document_id,
            )
        if snapshot.cursor is not None:
            self._state.delete_cursor(ref.kind, ref.item_id)
        if decision.cacheable and ref.change_token is not None:
            self._state.record_empty_fetch(
                kind=ref.kind,
                item_id=ref.item_id,
                change_token=ref.change_token,
                external_key=ref.external_key,
                scope_fingerprint=_library_scope_fingerprint(set(snapshot.relevant_libraries)),
            )

    async def _apply_fetch_delete(
        self,
        ref: SourceItemRef,
        route: ResolvedRoute | None,
        policy: PushPolicy,
        decision: SourceFetchDelete,
    ) -> OrchestrationOutcome:
        """Apply one source-authoritative absence without conflating failures.

        POLICY decisions use the operator's ``on_missing`` setting. REQUIRED
        decisions establish absence even when that setting is ``ignore``. The
        negative-result cache is written only after every known owned document
        has been deleted (or no document existed), so a failed mutation remains
        retryable with the prior cursor intact. A parent that is deleted here
        releases its whole proven dependent set; a parent the policy retains
        keeps its membership, so its dependents stay with it.
        """
        must_delete = _missing_requires_delete(policy, decision.enforcement)
        if not must_delete:
            return self._skipped_fetch_delete_outcome(ref, route, decision)

        snapshot = await self._discover_exact_targets(ref, route)
        self._reconcile_exact_locations(ref, snapshot)
        deleted_document_id = await self._delete_exact_targets(
            ref,
            snapshot.documents,
            policy,
            enforcement=decision.enforcement,
        )

        self._record_applied_source_absence(ref, snapshot, decision)
        self._cascade_parent_absence(ref)

        action: OutcomeAction = "deleted" if snapshot.documents else "source_absent"
        workspace_id, library_id, rule_description = self._route_context(route)
        return OrchestrationOutcome(
            ref=ref,
            action=action,
            workspace_id=workspace_id,
            library_id=library_id,
            rule_description=rule_description,
            ironrag_document_id=deleted_document_id,
            detail=(
                f"source {decision.enforcement.value} deletion applied: {decision.reason}; "
                f"documents={len(snapshot.documents)}"
            ),
            exclusion=decision.exclusion,
        )

    async def push_item(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        policy: PushPolicy,
        parent_external_key: str | None = None,
        *,
        target_absence_confirmed: bool = False,
    ) -> OrchestrationOutcome:
        self._validate_ref_identity(item.ref)
        await self._ironrag.ensure_visibility_contract()
        async with self._identity_lock(item.ref):
            if item.ref.materialization_enforcement is SourceMaterializationEnforcement.REQUIRED:
                return await self._push_required(item, route, policy, parent_external_key)
            return await self._push_item_locked(
                item,
                route,
                policy,
                parent_external_key,
                target_absence_confirmed=target_absence_confirmed,
            )

    async def _push_item_locked(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        policy: PushPolicy,
        parent_external_key: str | None = None,
        *,
        target_absence_confirmed: bool = False,
    ) -> OrchestrationOutcome:
        """Mutate one target while holding its source identity lock."""
        cache_key = (route.library_id, item.ref.external_key)
        cached = self._sweep_pushed.get(cache_key)
        if cached is not None and cached.change_token == item.ref.change_token:
            return _outcome(
                item.ref,
                route,
                "noop_unchanged",
                cached.document_id,
                "already pushed this external_key earlier in the same sweep",
            )

        existing_document_id, head = await self._resolve_existing_document(
            item,
            route,
            target_absence_confirmed=target_absence_confirmed,
        )

        if existing_document_id is None:
            return await self._create(
                item,
                route,
                policy,
                cache_key,
                parent_external_key,
            )

        if self._copy_is_current(item, route):
            # A proving refetch (parent unchanged, dependent set unproven)
            # reaches here with the same token it already applied. Suppress the
            # rewrite only while the public head is readable: a cursor match
            # cannot prove that a failed initial materialization is still a
            # current copy.
            if head is None:
                head = await self._ironrag.find_document(route.library_id, item.ref.external_key)
            if head is not None and head.readable_revision_id is not None:
                self._sweep_pushed[cache_key] = _SweepPushMemo(
                    item.ref.change_token,
                    existing_document_id,
                )
                return _outcome(
                    item.ref,
                    route,
                    "noop_unchanged",
                    existing_document_id,
                    f"change_token unchanged ({item.ref.change_token}); current copy known",
                )
            # The source token was applied but the head cannot serve reads.
            # Resynchronize through the normal replace path, preserving the
            # head's pending visibility intent instead of bypassing admission.
            return await self._revise(
                item,
                route,
                existing_document_id,
                cache_key,
                parent_external_key,
                bound_visibility_intent_id=self._unreadable_head_intent_id(head),
                forced_resync=True,
            )

        if policy.on_changed is UpdateAction.SKIP:
            self._state.upsert(
                kind=item.ref.kind,
                item_id=item.ref.item_id,
                change_token=item.ref.change_token,
                external_key=item.ref.external_key,
                ironrag_document_id=existing_document_id,
                ironrag_library_id=str(route.library_id),
            )
            self._sweep_pushed[cache_key] = _SweepPushMemo(
                item.ref.change_token,
                existing_document_id,
            )
            return _outcome(
                item.ref,
                route,
                "skipped_changed",
                existing_document_id,
                "policy on_changed=skip",
            )

        if head is None and not target_absence_confirmed:
            head = await self._ironrag.find_document(route.library_id, item.ref.external_key)
        return await self._revise(
            item,
            route,
            existing_document_id,
            cache_key,
            parent_external_key,
            bound_visibility_intent_id=self._unreadable_head_intent_id(head),
        )

    async def _resolve_existing_document(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        *,
        target_absence_confirmed: bool,
    ) -> tuple[str | None, DocumentResource | None]:
        """Resolve an existing target document ID from durable locations or server find."""
        # The materialized-copy registry wins over server-side find. It is the
        # durable source of truth for known ownership in this exact library;
        # a cursor only records source/current-route state and cannot represent
        # all copies left by route moves.
        location = self._state.get_location(
            item.ref.kind,
            item.ref.item_id,
            str(route.library_id),
        )
        if location is not None:
            return location.ironrag_document_id, None
        if target_absence_confirmed:
            return None, None
        found = await self._ironrag.find_document(route.library_id, item.ref.external_key)
        if found is None:
            return None, None
        existing_document_id = _validated_document_id(
            found,
            library_id=route.library_id,
            external_key=item.ref.external_key,
        )
        self._state.record_document_location(
            kind=item.ref.kind,
            item_id=item.ref.item_id,
            external_key=item.ref.external_key,
            ironrag_document_id=existing_document_id,
            ironrag_library_id=str(route.library_id),
        )
        return existing_document_id, found

    def _copy_is_current(self, item: SourceItem, route: ResolvedRoute) -> bool:
        """Whether the applied cursor already covers this item at this route."""
        if item.ref.materialization_enforcement is not SourceMaterializationEnforcement.POLICY:
            return False
        if item.ref.change_token is None:
            return False
        cursor = self._state.get(item.ref.kind, item.ref.item_id)
        return (
            cursor is not None
            and cursor.change_token == item.ref.change_token
            and cursor.current_library_id == str(route.library_id)
        )

    @staticmethod
    def _unreadable_head_intent_id(head: DocumentResource | None) -> UUID | None:
        """The pending intent of an existing head that serves no readable revision."""
        if head is None or head.readable_revision_id is not None:
            return None
        return head.visibility_intent_id

    async def _handle_create_duplicate(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        policy: PushPolicy,
        cache_key: tuple[UUID, str],
        exc: IronRagDuplicateContentError,
    ) -> OrchestrationOutcome:
        """Do not adopt another external key's checksum-identical document."""
        existing_id = str(exc.existing_document_id) if exc.existing_document_id else None
        if policy.on_duplicate_content is DuplicateContentAction.FAIL:
            raise IronRagError(
                f"duplicate content for {item.ref.external_key}; existing document {existing_id}"
            ) from exc
        if item.ref.materialization_enforcement is SourceMaterializationEnforcement.REQUIRED:
            found = await self._ironrag.find_document(route.library_id, item.ref.external_key)
            if found is not None:
                owned_id = _validated_document_id(
                    found, library_id=route.library_id, external_key=item.ref.external_key
                )
                self._state.record_document_location(
                    kind=item.ref.kind,
                    item_id=item.ref.item_id,
                    external_key=item.ref.external_key,
                    ironrag_document_id=owned_id,
                    ironrag_library_id=str(route.library_id),
                )
            return _outcome(
                item.ref,
                route,
                "skipped_duplicate_content",
                None,
                "required create conflicted; exact target reconciliation required",
                deferred=True,
            )
        self._state.upsert(
            kind=item.ref.kind,
            item_id=item.ref.item_id,
            change_token=item.ref.change_token,
            external_key=item.ref.external_key,
            ironrag_document_id=None,
            ironrag_library_id=str(route.library_id),
        )
        self._sweep_pushed[cache_key] = _SweepPushMemo(item.ref.change_token, None)
        log.debug(
            "orchestrator.create.duplicate_content",
            external_key=item.ref.external_key,
            existing_document_id=existing_id,
        )
        return _outcome(
            item.ref,
            route,
            "skipped_duplicate_content",
            None,
            (
                f"identical bytes already in library ({len(item.payload)} bytes); "
                "conflicting document ownership not adopted"
            ),
        )

    async def _accept_required_create(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        document: DocumentResource,
        historical_attempts: tuple[MaterializationAttempt, ...],
        observation: MaterializationObservation,
        enrichment_scope: str | None,
        parent_external_key: str | None,
    ) -> OrchestrationOutcome:
        new_id = str(document.id)
        self._state.record_document_location(
            kind=item.ref.kind,
            item_id=item.ref.item_id,
            external_key=item.ref.external_key,
            ironrag_document_id=new_id,
            ironrag_library_id=str(route.library_id),
        )
        handle = document.admission
        if (
            handle is None
            or handle.document_id != UUID(new_id)
            or handle.result_revision_id is None
            or handle.mutation_item_id is None
        ):
            raise IronRagError("new required document returned no complete payload admission")
        pending = None
        if handle.visibility_intent_id is None:
            identity = self._create_identity(
                item, new_id, observation.replacement, enrichment_scope, parent_external_key
            )
            pending = self._state.record_created_admission(
                document_id=new_id,
                library_id=str(route.library_id),
                observation=replace(observation, payload_identity=identity),
                handle=handle,
            )
        result = await self._complete_required_create(
            item, route, new_id, observation, handle, pending, historical_attempts
        )
        assert result is not None
        return result

    async def _create(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        policy: PushPolicy,
        cache_key: tuple[UUID, str],
        parent_external_key: str | None,
        *,
        historical_attempts: tuple[MaterializationAttempt, ...] = (),
        enrichment_scope: str | None = None,
        observation: MaterializationObservation | None = None,
    ) -> OrchestrationOutcome:
        if (
            item.ref.materialization_enforcement is SourceMaterializationEnforcement.REQUIRED
            and observation is None
        ):
            raise IronRagError("required create needs a source observation")
        if policy.on_new is UpsertAction.SKIP:
            return _outcome(item.ref, route, "skipped_new", None, "policy on_new=skip")
        try:
            document = await self._ironrag.create_document(
                route.library_id,
                external_key=item.ref.external_key,
                file_bytes=item.payload,
                file_name=item.file_name,
                mime_type=item.mime_type,
                title=item.title,
                document_hint=item.document_hint,
                parent_external_key=parent_external_key,
                enrichment_scope=enrichment_scope,
            )
        except IronRagDuplicateContentError as exc:
            return await self._handle_create_duplicate(item, route, policy, cache_key, exc)

        new_id = _validated_document_id(
            document,
            library_id=route.library_id,
            external_key=item.ref.external_key,
        )
        if observation is not None:
            return await self._accept_required_create(
                item,
                route,
                document,
                historical_attempts,
                observation,
                enrichment_scope,
                parent_external_key,
            )
        self._state.upsert(
            kind=item.ref.kind,
            item_id=item.ref.item_id,
            change_token=item.ref.change_token,
            external_key=item.ref.external_key,
            ironrag_document_id=new_id,
            ironrag_library_id=str(route.library_id),
        )
        self._sweep_pushed[cache_key] = _SweepPushMemo(item.ref.change_token, new_id)
        return _outcome(
            item.ref,
            route,
            "created",
            new_id,
            f"created {len(item.payload)} bytes ({item.mime_type})",
            admission=document.admission,
        )

    def _prepare_revision_attempt(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        document_id: str,
        visibility_attempt: MaterializationAttempt | None,
        *,
        enrichment_scope: str | None,
        bound_visibility_intent_id: UUID | None = None,
        restored_head: DocumentResource | None = None,
    ) -> tuple[MaterializationAttempt, ReplacementIdentity]:
        """Bind one complete immutable body before any send, including ordinary replay."""
        replacement = (
            visibility_attempt.receipt.replacement
            if visibility_attempt is not None and visibility_attempt.receipt is not None
            else _replacement_identity(item)
        )
        previous = visibility_attempt.payload_identity if visibility_attempt is not None else None
        pending_operation = previous.pending_intent_operation_id if previous else None
        if restored_head is not None:
            assert visibility_attempt is not None and visibility_attempt.receipt is not None
            pending_operation = visibility_attempt.receipt.async_operation_id
        identity = PayloadIdentity(
            document_id=UUID(document_id),
            operation="replace",
            replacement=replacement,
            enrichment_scope=enrichment_scope,
            # An accepted intent owns its payload namespace for its entire
            # lifetime, including unknown sends. A changed caller namespace
            # cannot rebind that immutable attempt or recapture its floor.
            caller_key=previous.caller_key if previous else item.idempotency_key,
            pending_intent_operation_id=pending_operation,
            visibility_intent_id=(
                visibility_attempt.receipt.visibility_intent_id
                if visibility_attempt is not None and visibility_attempt.receipt is not None
                else bound_visibility_intent_id
            ),
        )
        if visibility_attempt is None:
            observation = self._state.observe_materialization(
                adapter=self._adapter.name,
                kind=item.ref.kind,
                item_id=item.ref.item_id,
                external_key=item.ref.external_key,
                library_id=str(route.library_id),
                target_document_id=document_id,
                materialization_token=item.ref.change_token,
                replacement=replacement,
                payload_identity=identity,
            )
            visibility_attempt = self._state.prepare_materialization_attempt(
                observation,
                document_id=document_id,
                library_id=str(route.library_id),
                intent_required=False,
            )
        attempt = self._state.bind_payload_identity(
            visibility_attempt, identity, restored_head=restored_head
        )
        return attempt, replacement

    @staticmethod
    def _revision_intent_id(attempt: MaterializationAttempt) -> UUID | None:
        # A required replacement binds its accepted intent receipt. An ordinary
        # replacement of an existing head that has no readable revision binds
        # that head's pending intent instead, so it does not bypass admission.
        assert attempt.payload_identity is not None
        if attempt.receipt is not None:
            return attempt.receipt.visibility_intent_id
        return attempt.payload_identity.visibility_intent_id

    async def _handle_revision_not_found(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        cache_key: tuple[UUID, str],
        parent_external_key: str | None,
        document_id: str,
        bound: bool,
    ) -> OrchestrationOutcome:
        # The location registry pointed at a doc IronRAG no longer has
        # (manual delete, library reset). Invalidate exactly that location and fall back
        # to create so the next sweep is consistent.
        log.warning(
            "orchestrator.revise_404_invalidates_location",
            external_key=item.ref.external_key,
            stale_document_id=document_id,
        )
        self._state.remove_location(
            kind=item.ref.kind,
            item_id=item.ref.item_id,
            ironrag_library_id=str(route.library_id),
            ironrag_document_id=document_id,
        )
        if bound:
            # The intent belongs to the missing document, not its successor.
            return _outcome(
                item.ref,
                route,
                "skipped_changed",
                document_id,
                "required target disappeared; rediscover copies next sweep",
                deferred=True,
            )
        policy = self._policies.for_kind(item.ref.kind)
        return await self._create(item, route, policy, cache_key, parent_external_key)

    def _handle_revision_contention(
        self,
        exc: IronRagAdmissionContentionError | IronRagConflictError,
        item: SourceItem,
        route: ResolvedRoute,
        cache_key: tuple[UUID, str],
        attempt: MaterializationAttempt,
        *,
        bound: bool,
        first_send: bool,
    ) -> OrchestrationOutcome:
        busy = exc.problem.status == 409 and exc.problem.code == "conflicting_mutation"
        if not busy and not isinstance(exc, IronRagAdmissionContentionError):
            raise exc
        # A rejected replay cannot disprove acceptance of an earlier send.
        if bound and first_send:
            self._state.transition_materialization_attempt(attempt, phase="intent_accepted")
        if not busy:
            raise exc
        # A mutation is already in flight for this document (typed 409,
        # not a regex match on the error message).
        log.info(
            "orchestrator.revise_deferred",
            external_key=item.ref.external_key,
            document_id=attempt.document_id,
            reason="conflicting_mutation",
        )
        self._sweep_pushed[cache_key] = _SweepPushMemo(
            item.ref.change_token,
            attempt.document_id,
        )
        return _outcome(
            item.ref,
            route,
            "skipped_changed",
            attempt.document_id,
            "document has a pending mutation; retry next sweep",
            deferred=True,
        )

    async def _submit_revision(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        cache_key: tuple[UUID, str],
        parent_external_key: str | None,
        attempt: MaterializationAttempt,
        replacement: ReplacementIdentity,
        bound: bool,
    ) -> MaterializationAttempt | OrchestrationOutcome:
        """Submit the durable payload key and persist acceptance before polling."""
        first_send = attempt.phase in {"intent_accepted", "payload_terminal"}
        if first_send:
            attempt = self._state.transition_materialization_attempt(
                attempt, phase="payload_submitting"
            )
        document_id = attempt.document_id
        assert attempt.payload_identity is not None
        visibility_intent_id = self._revision_intent_id(attempt)
        # ``replace`` is canonical: the server reuses checksum-identical chunks,
        # so re-materializing a source rewrites only the bytes that moved. A
        # source that renders a stable prefix (YouTrack) gets append-like cost
        # without ``append``, which cannot express comment edits or deletes.
        try:
            handle = await self._ironrag.create_revision(
                document_id,
                mode="replace",
                file=RevisionFile(
                    name=replacement.file_name,
                    mime_type=replacement.mime_type,
                    data=item.payload,
                ),
                idempotency_key=attempt.payload_key,
                visibility_intent_id=visibility_intent_id,
                pending_intent_operation_id=attempt.payload_identity.pending_intent_operation_id,
                title=replacement.title,
                document_hint=replacement.document_hint,
                provenance=RevisionProvenance(
                    language_code=replacement.language_code,
                    source_uri=replacement.source_uri,
                ),
                enrichment_scope=None
                if attempt.payload_identity.enrichment_scope == OMITTED_SCOPE
                else attempt.payload_identity.enrichment_scope,
            )
            if bound:
                self._validate_bound_payload_receipt(attempt, handle)
            attempt = self._state.record_payload_receipt(attempt, handle)
        except IronRagNotFoundError:
            return await self._handle_revision_not_found(
                item, route, cache_key, parent_external_key, document_id, bound
            )
        except IronRagVisibilityConflictError as exc:
            if not bound or exc.problem.code != "visibility_intent_superseded":
                raise
            self._state.transition_materialization_attempt(attempt, phase="intent_superseded")
            return _outcome(
                item.ref,
                route,
                "skipped_changed",
                document_id,
                "visibility intent superseded; refetch required",
                deferred=True,
            )
        except (IronRagAdmissionContentionError, IronRagConflictError) as exc:
            return self._handle_revision_contention(
                exc, item, route, cache_key, attempt, bound=bound, first_send=first_send
            )
        return attempt

    def _verify_revision_result(
        self, attempt: MaterializationAttempt, status: OperationStatus, route: ResolvedRoute
    ) -> MaterializationAttempt:
        handle = attempt.payload_receipt
        if handle is None or status.id != handle.operation_id:
            raise IronRagError("revision poll returned mismatched operation")
        if not attempt.intent_required:
            return attempt
        try:
            return self._state.verify_revision_admission(attempt, status, route.workspace_id)
        except ValueError as exc:
            raise IronRagError(
                "cannot prove the original enrichment plan for this receipt"
            ) from exc

    async def _published_successor(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        handle: OperationHandle,
        head: DocumentResource,
        historical_attempts: tuple[MaterializationAttempt, ...],
    ) -> bool:
        if (
            head.id != handle.document_id
            or head.workspace_id != route.workspace_id
            or head.status != "active"
            or head.visibility_intent_id != handle.visibility_intent_id
            or head.readable_revision_id is None
            or handle.result_revision_id is None
        ):
            return False
        # Inspection can also return an unpublished revision. Bracket it with
        # matching public reads and never treat the successor as our receipt.
        revision = await self._ironrag.get_inspection_revision(head.id)
        return (
            revision is not None
            and revision.workspace_id == route.workspace_id
            and revision.library_id == route.library_id
            and revision.id == head.readable_revision_id
            and revision.parent_revision_id == handle.result_revision_id
            and await self._required_copy_closure(item, route, head, historical_attempts)
        )

    async def _confirmed_successor_noop(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        attempt: MaterializationAttempt,
        head: DocumentResource,
        historical_attempts: tuple[MaterializationAttempt, ...],
        enrichment_scope: str | None,
    ) -> bool:
        cursor = self._state.get(item.ref.kind, item.ref.item_id)
        handle, identity = attempt.payload_receipt, attempt.payload_identity
        receipt = attempt.receipt
        evidence = head.successor_evidence
        if (
            not attempt.payload_applied
            or attempt.prior_revision is not None
            or handle is None
            or identity is None
            or receipt is None
            or attempt.request is None
            or cursor is None
            or not item.ref.change_token
            or cursor.change_token != item.ref.change_token
            or cursor.external_key != item.ref.external_key
            or cursor.current_library_id != str(route.library_id)
            or receipt.materialization_token != item.ref.change_token
            or identity.enrichment_scope
            != self._resolve_revision_enrichment_scope(attempt, enrichment_scope)
            or identity.replacement != receipt.replacement
            or attempt.request.replacement != receipt.replacement
            or receipt.replacement != _replacement_identity(item)
        ):
            return False
        if (
            head.id != handle.document_id
            or head.workspace_id != route.workspace_id
            or head.library_id != route.library_id
            or head.external_key != item.ref.external_key
            or head.status != "active"
            or head.file_name != receipt.replacement.file_name
            or head.visibility_intent_id != handle.visibility_intent_id
            or evidence is None
        ):
            return False
        if (
            evidence.active_revision_id != head.readable_revision_id
            or evidence.active_revision != head.readable_revision_id
            or evidence.readable_revision_id != head.readable_revision_id
            or evidence.mutation.id != evidence.latest_mutation_id
            or evidence.mutation.workspace_id != route.workspace_id
            or evidence.mutation.library_id != route.library_id
            or evidence.mutation.operation_kind != "replace"
            or evidence.mutation.mutation_state != "applied"
            or evidence.job.workspace_id != route.workspace_id
            or evidence.job.library_id != route.library_id
            or evidence.job.mutation_id != evidence.latest_mutation_id
            or evidence.job.job_kind != "content_mutation"
            or evidence.job.queue_state != "completed"
        ):
            return False
        revision = await self._ironrag.get_inspection_revision(head.id)
        fields = {
            "checksum",
            "byte_size",
            "mime_type",
            "title",
            "language_code",
            "source_uri",
            "document_hint",
        }
        replacement = receipt.replacement
        if (
            revision is None
            or not fields <= revision.model_fields_set
            or revision.id != head.readable_revision_id
            or revision.document_id != head.id
            or revision.workspace_id != route.workspace_id
            or revision.library_id != route.library_id
            or revision.parent_revision_id != handle.result_revision_id
            or any(getattr(revision, field) != getattr(replacement, field) for field in fields)
        ):
            return False
        ingest = await self._ironrag.get_ingest_job(evidence.job.id)
        if (
            ingest is None
            or ingest.latest_attempt is None
            or ingest.job.id != evidence.job.id
            or ingest.job.workspace_id != evidence.job.workspace_id
            or ingest.job.library_id != evidence.job.library_id
            or ingest.job.job_kind != evidence.job.job_kind
            or ingest.job.queue_state != evidence.job.queue_state
            or ingest.job.mutation_id != evidence.job.mutation_id
            or ingest.job.async_operation_id != evidence.job.async_operation_id
            or ingest.job.knowledge_document_id != head.id
            or ingest.job.knowledge_revision_id != revision.id
            or ingest.latest_attempt.id != evidence.latest_successful_attempt_id
            or ingest.latest_attempt.job_id != ingest.job.id
            or ingest.latest_attempt.attempt_state != "succeeded"
        ):
            return False
        status = await self._ironrag.get_operation(evidence.job.async_operation_id)
        if (
            status.status is not OperationStatusValue.READY
            or not status.matches_content_mutation(
                evidence.job.async_operation_id,
                evidence.latest_mutation_id,
                route.workspace_id,
                route.library_id,
            )
            or status.revision_admission is None
            or (status.revision_admission.enrichment_scope or OMITTED_SCOPE)
            != identity.enrichment_scope
            or not await self._required_copy_closure(item, route, head, historical_attempts)
        ):
            return False
        current = await self._ironrag.get_document(head.id)
        return (
            current is not None
            and current.id == head.id
            and current.library_id == head.library_id
            and current.workspace_id == head.workspace_id
            and current.external_key == head.external_key
            and current.status == head.status
            and current.file_name == head.file_name
            and current.visibility_intent_id == head.visibility_intent_id
            and current.readable_revision_id == head.readable_revision_id
            and current.successor_evidence == evidence
            and self._state.confirmed_materialization_matches(
                cursor=cursor,
                attempt=attempt,
                historical_attempts=historical_attempts,
                copy_membership=self._required_copy_membership(
                    item, route, str(head.id), historical_attempts
                ),
            )
        )

    def _raise_failed_revision(
        self,
        exc: IronRagOperationFailedError,
        item: SourceItem,
        route: ResolvedRoute,
        attempt: MaterializationAttempt,
        *,
        was_ready: bool,
    ) -> None:
        if exc.status.status is not OperationStatusValue.FAILED:
            raise IronRagError("revision failure did not carry a terminal failed status") from exc
        attempt = self._verify_revision_result(attempt, exc.status, route)
        if was_ready:
            raise IronRagError("previously READY revision now reports failure") from exc
        self._state.transition_materialization_attempt(attempt, phase="payload_terminal")
        if (
            self._dependent_kinds
            and item.ref.kind in self._adapter.primary_kinds
            and item.ref.materialization_enforcement is SourceMaterializationEnforcement.POLICY
            and not isinstance(exc, IronRagContentUnsupportedError)
        ):
            raise OrchestrationFailedError(exc) from exc
        raise exc

    def _defer_inactive_revision(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        cache_key: tuple[UUID, str],
        attempt: MaterializationAttempt,
        status: OperationStatus,
        *,
        was_ready: bool,
    ) -> OrchestrationOutcome:
        if status.status is OperationStatusValue.CANCELED and not was_ready:
            # Our own submission was withdrawn: roll the payload key so a
            # later sweep can submit the current desired source afresh.
            self._state.transition_materialization_attempt(attempt, phase="payload_terminal")
        # A superseded operation cannot authorize overwriting its successor.
        log.info(
            "orchestrator.revise_deferred",
            external_key=item.ref.external_key,
            document_id=attempt.document_id,
            reason=status.status.value,
        )
        self._sweep_pushed[cache_key] = _SweepPushMemo(
            item.ref.change_token,
            attempt.document_id,
        )
        return _outcome(
            item.ref,
            route,
            "skipped_changed",
            attempt.document_id,
            f"revision operation {status.status.value}; retry next sweep",
            deferred=True,
        )

    async def _verify_settled_revision_head(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        attempt: MaterializationAttempt,
        handle: OperationHandle,
        historical_attempts: tuple[MaterializationAttempt, ...],
        *,
        was_ready: bool,
        enrichment_scope: str | None = None,
        allow_successor_noop: bool = False,
    ) -> OrchestrationOutcome | None:
        head = await self._ironrag.get_document(attempt.document_id)
        if head is not None:
            _validated_document_id(
                head, library_id=route.library_id, external_key=item.ref.external_key
            )
        if head is None or not self._owns_head(handle, head):
            detail = "READY receipt does not own the current public head"
            if (
                allow_successor_noop
                and head is not None
                and await self._confirmed_successor_noop(
                    item, route, attempt, head, historical_attempts, enrichment_scope
                )
            ):
                return _outcome(
                    item.ref,
                    route,
                    "noop_unchanged",
                    attempt.document_id,
                    "confirmed equivalent published successor",
                )
            if (
                not was_ready
                and head is not None
                and await self._published_successor(item, route, handle, head, historical_attempts)
            ):
                self._state.transition_materialization_attempt(attempt, phase="intent_superseded")
                detail = REPLACEMENT_SUPERSEDED
            return _outcome(
                item.ref,
                route,
                "skipped_changed",
                attempt.document_id,
                detail,
                deferred=True,
            )
        if not await self._required_copy_closure(item, route, head, historical_attempts):
            return _outcome(
                item.ref,
                route,
                "skipped_changed",
                attempt.document_id,
                "target membership changed during publication; reconcile next sweep",
                deferred=True,
            )
        return None

    async def _settle_revision(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        cache_key: tuple[UUID, str],
        attempt: MaterializationAttempt,
        historical_attempts: tuple[MaterializationAttempt, ...],
        *,
        was_ready: bool = False,
        enrichment_scope: str | None = None,
        allow_successor_noop: bool = False,
    ) -> MaterializationAttempt | OrchestrationOutcome:
        """Only a proven terminal result can rotate the durable payload key."""
        document_id = attempt.document_id
        handle = attempt.payload_receipt
        assert handle is not None
        try:
            status = await self._ironrag.wait_for_operation(handle.operation_id)
        except IronRagMutationTimeoutError as exc:
            log.info(
                "orchestrator.revise_deferred",
                external_key=item.ref.external_key,
                document_id=document_id,
                reason="operation_poll_timeout",
                error=str(exc),
            )
            self._sweep_pushed[cache_key] = _SweepPushMemo(
                item.ref.change_token,
                document_id,
            )
            return _outcome(
                item.ref,
                route,
                "skipped_changed",
                document_id,
                "revision operation did not reach a terminal state; retry next sweep",
                deferred=True,
                admission=handle,
            )
        except IronRagOperationFailedError as exc:
            self._raise_failed_revision(exc, item, route, attempt, was_ready=was_ready)

        attempt = self._verify_revision_result(attempt, status, route)
        if status.status in (
            OperationStatusValue.SUPERSEDED,
            OperationStatusValue.CANCELED,
        ):
            return self._defer_inactive_revision(
                item, route, cache_key, attempt, status, was_ready=was_ready
            )
        if status.status is not OperationStatusValue.READY:
            raise IronRagError("revision poll returned mismatched or non-READY operation")
        if not attempt.intent_required:
            return attempt
        head_outcome = await self._verify_settled_revision_head(
            item,
            route,
            attempt,
            handle,
            historical_attempts,
            was_ready=was_ready,
            enrichment_scope=enrichment_scope,
            allow_successor_noop=allow_successor_noop,
        )
        return head_outcome if head_outcome is not None else attempt

    async def _reconcile_bound_revision_attempt(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        cache_key: tuple[UUID, str],
        visibility_attempt: MaterializationAttempt,
        historical_attempts: tuple[MaterializationAttempt, ...],
        enrichment_scope: str | None,
    ) -> tuple[MaterializationAttempt, str] | OrchestrationOutcome:
        # Poll the accepted operation even if the caller now wants a different plan.
        # Reposting an unchanged file would wait for the library's writer lock.
        prior = visibility_attempt.prior_to_check()
        check = prior or visibility_attempt
        previous = check.payload_receipt
        if previous is not None:
            self._validate_bound_payload_receipt(check, previous)
            settled = await self._settle_revision(
                item,
                route,
                cache_key,
                check,
                historical_attempts,
                was_ready=check.payload_applied or prior is not None,
                enrichment_scope=enrichment_scope,
                allow_successor_noop=prior is None and check.payload_applied,
            )
            if isinstance(settled, OrchestrationOutcome):
                return settled
            if prior is None:
                visibility_attempt = settled
            check = settled
        identity = visibility_attempt.payload_identity
        if visibility_attempt.phase == "payload_submitting" and (
            identity is None or identity.enrichment_scope is None
        ):
            raise IronRagError(
                "cannot replay an unconfirmed revision without its original enrichment plan"
            )
        resolved_scope = self._resolve_revision_enrichment_scope(check, enrichment_scope)
        if identity is not None and identity.enrichment_scope != resolved_scope:
            if visibility_attempt.phase == "payload_submitting" and previous is None:
                raise IronRagError(
                    "revision acceptance is unknown; retry with the original enrichment plan"
                )
            visibility_attempt = self._state.change_revision_plan(
                visibility_attempt, resolved_scope
            )
        return visibility_attempt, resolved_scope

    @staticmethod
    def _resolve_revision_enrichment_scope(
        check: MaterializationAttempt,
        enrichment_scope: str | None,
    ) -> str:
        if enrichment_scope is not None:
            return enrichment_scope
        # Preserve the exact wire form for keys admitted with explicit full.
        if check.payload_identity is not None and check.payload_identity.enrichment_scope == "full":
            return "full"
        return OMITTED_SCOPE

    async def _submit_and_settle_revision(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        cache_key: tuple[UUID, str],
        parent_external_key: str | None,
        attempt: MaterializationAttempt,
        replacement: ReplacementIdentity,
        historical_attempts: tuple[MaterializationAttempt, ...],
        *,
        bound: bool,
    ) -> MaterializationAttempt | OrchestrationOutcome:
        submission = await self._submit_revision(
            item,
            route,
            cache_key,
            parent_external_key,
            attempt,
            replacement,
            bound,
        )
        if isinstance(submission, OrchestrationOutcome):
            return submission
        return await self._settle_revision(item, route, cache_key, submission, historical_attempts)

    async def _revise(
        self,
        item: SourceItem,
        route: ResolvedRoute,
        document_id: str,
        cache_key: tuple[UUID, str],
        parent_external_key: str | None,
        *,
        visibility_attempt: MaterializationAttempt | None = None,
        historical_attempts: tuple[MaterializationAttempt, ...] = (),
        enrichment_scope: str | None = None,
        bound_visibility_intent_id: UUID | None = None,
        forced_resync: bool = False,
    ) -> OrchestrationOutcome:
        bound = visibility_attempt is not None
        if visibility_attempt is not None:
            reconciled = await self._reconcile_bound_revision_attempt(
                item,
                route,
                cache_key,
                visibility_attempt,
                historical_attempts,
                enrichment_scope,
            )
            if isinstance(reconciled, OrchestrationOutcome):
                return reconciled
            visibility_attempt, enrichment_scope = reconciled
        visibility_attempt, replacement = self._prepare_revision_attempt(
            item,
            route,
            document_id,
            visibility_attempt,
            enrichment_scope=enrichment_scope,
            bound_visibility_intent_id=bound_visibility_intent_id,
        )
        if not bound or visibility_attempt.payload_receipt is None:
            settled = await self._submit_and_settle_revision(
                item,
                route,
                cache_key,
                parent_external_key,
                visibility_attempt,
                replacement,
                historical_attempts,
                bound=bound,
            )
            if isinstance(settled, OrchestrationOutcome):
                return settled
            visibility_attempt = settled
        handle = visibility_attempt.payload_receipt
        assert handle is not None
        previous_cursor = self._state.get(item.ref.kind, item.ref.item_id)
        self._state.upsert(
            kind=item.ref.kind,
            item_id=item.ref.item_id,
            change_token=item.ref.change_token,
            external_key=item.ref.external_key,
            ironrag_document_id=document_id,
            ironrag_library_id=str(route.library_id),
            expected_visibility_episode=visibility_attempt.episode_id,
            expected_materialization_attempts=(visibility_attempt, *historical_attempts),
            expected_copy_membership=self._required_copy_membership(
                item, route, document_id, historical_attempts
            )
            if bound
            else None,
        )
        self._sweep_pushed[cache_key] = _SweepPushMemo(
            item.ref.change_token,
            document_id,
        )
        unchanged = (
            not forced_resync
            and visibility_attempt.payload_applied
            and previous_cursor is not None
            and previous_cursor.change_token == item.ref.change_token
            and previous_cursor.external_key == item.ref.external_key
            and previous_cursor.current_library_id == str(route.library_id)
        )
        return _outcome(
            item.ref,
            route,
            "noop_unchanged" if unchanged else "replaced",
            document_id,
            "accepted revision is still current"
            if unchanged
            else f"replaced {len(item.payload)} bytes ({item.mime_type})",
            admission=handle,
        )

    @staticmethod
    def _validate_bound_payload_receipt(
        attempt: MaterializationAttempt,
        handle: OperationHandle,
    ) -> None:
        assert attempt.receipt is not None
        if (
            handle.visibility_intent_id != attempt.receipt.visibility_intent_id
            or handle.document_id != UUID(attempt.document_id)
            or handle.result_revision_id is None
            or handle.mutation_item_id is None
            or handle.result_checksum != attempt.receipt.replacement.checksum
            or not handle.request_fingerprint
        ):
            raise IronRagError(
                "replacement admission returned incomplete or mismatched visibility binding"
            )

    async def reap_orphan(
        self,
        ref: SourceItemRef,
        library_id: UUID,
        ironrag_document_id: str,
        policy: PushPolicy,
        *,
        enforcement: SourceDeleteEnforcement,
        expected_cursor: CursorRow | None,
        expected_location: DocumentLocation | None,
    ) -> OrchestrationOutcome:
        self._validate_ref_identity(ref)
        async with self._identity_lock(ref):
            if _missing_requires_delete(policy, enforcement):
                if not self._target_evidence_is_canonical(
                    ref,
                    expected_cursor=expected_cursor,
                    expected_location=expected_location,
                ):
                    return self._deferred_reap_outcome(
                        ref,
                        library_id,
                        "persisted reap evidence disagrees with canonical external key",
                    )
                if not self._state.target_state_matches(
                    kind=ref.kind,
                    item_id=ref.item_id,
                    ironrag_library_id=str(library_id),
                    expected_cursor=expected_cursor,
                    expected_location=expected_location,
                ):
                    return self._deferred_reap_outcome(
                        ref,
                        library_id,
                        "state changed after orphan list; retry next sweep",
                    )
            return await self._reap_orphan_locked(
                ref,
                library_id,
                ironrag_document_id,
                policy,
                enforcement=enforcement,
            )

    async def _reap_orphan_locked(
        self,
        ref: SourceItemRef,
        library_id: UUID,
        ironrag_document_id: str,
        policy: PushPolicy,
        *,
        enforcement: SourceDeleteEnforcement,
    ) -> OrchestrationOutcome:
        """Delete one listed target while its source identity lock is held."""
        if not _missing_requires_delete(policy, enforcement):
            return OrchestrationOutcome(
                ref=ref,
                action="skipped_missing",
                workspace_id=None,
                library_id=library_id,
                rule_description=None,
                ironrag_document_id=ironrag_document_id,
                detail=f"policy on_missing=ignore for kind={ref.kind}",
            )
        idempotency_key = f"{self._adapter.name}:reap:{ref.kind}:{ref.item_id}:{uuid4()}"
        handle = await self._ironrag.delete_document(
            ironrag_document_id, idempotency_key=idempotency_key
        )
        if handle is not None:
            # Delete is async like revisions; polled serially per orphan.
            # The reaper runs after item enumeration and is not on the
            # per-item hot path, so N sequential poll-to-terminal calls for
            # N orphans is an accepted cost, not batched (no batch delete
            # endpoint in the SDK's scope -- see plan S7.2).
            status = await self._ironrag.wait_for_operation(handle.operation_id)
            if status.id != handle.operation_id or status.status is not OperationStatusValue.READY:
                raise IronRagError(
                    f"delete operation {handle.operation_id} ended "
                    f"{status.status.value}; target absence is not established"
                )
        self._state.remove_location(
            kind=ref.kind,
            item_id=ref.item_id,
            ironrag_library_id=str(library_id),
            ironrag_document_id=ironrag_document_id,
        )
        cursor = self._state.get(ref.kind, ref.item_id)
        if cursor is not None and cursor.current_library_id == str(library_id):
            self._state.delete_cursor(ref.kind, ref.item_id)
        # A successful exact-key deletion invalidates any same-sweep push
        # memo for that target. Otherwise a retry can report a noop for a
        # document this very path just removed.
        self._sweep_pushed.pop((library_id, ref.external_key), None)
        return OrchestrationOutcome(
            ref=ref,
            action="deleted",
            workspace_id=None,
            library_id=library_id,
            rule_description=None,
            ironrag_document_id=ironrag_document_id,
            detail="reaped orphan",
        )

    @staticmethod
    def _target_evidence_is_canonical(
        ref: SourceItemRef,
        *,
        expected_cursor: CursorRow | None,
        expected_location: DocumentLocation | None,
    ) -> bool:
        return not (
            (expected_cursor is not None and expected_cursor.external_key != ref.external_key)
            or (
                expected_location is not None and expected_location.external_key != ref.external_key
            )
        )

    @staticmethod
    def _deferred_reap_outcome(
        ref: SourceItemRef,
        library_id: UUID,
        detail: str,
    ) -> OrchestrationOutcome:
        return OrchestrationOutcome(
            ref=ref,
            action="fetch_deferred",
            workspace_id=None,
            library_id=library_id,
            rule_description=None,
            ironrag_document_id=None,
            detail=detail,
            deferred=True,
        )

    async def confirm_orphan_absent(
        self,
        ref: SourceItemRef,
        library_id: UUID,
        policy: PushPolicy,
        *,
        enforcement: SourceDeleteEnforcement,
        expected_cursor: CursorRow | None,
        expected_location: DocumentLocation | None,
    ) -> OrchestrationOutcome:
        """Converge registry state after a successful exact scan found no doc.

        The complete-census reaper normally calls :meth:`reap_orphan` for a
        returned document. A migrated cursor can nominate a historical
        library where the exact key is already absent, leaving no document id
        to reap. This sibling boundary applies the same enforcement gate and
        clears only the library whose scan established absence.
        """
        self._validate_ref_identity(ref)
        async with self._identity_lock(ref):
            return self._confirm_orphan_absent_locked(
                ref,
                library_id,
                policy,
                enforcement=enforcement,
                expected_cursor=expected_cursor,
                expected_location=expected_location,
            )

    def _confirm_orphan_absent_locked(
        self,
        ref: SourceItemRef,
        library_id: UUID,
        policy: PushPolicy,
        *,
        enforcement: SourceDeleteEnforcement,
        expected_cursor: CursorRow | None,
        expected_location: DocumentLocation | None,
    ) -> OrchestrationOutcome:
        if not _missing_requires_delete(policy, enforcement):
            return OrchestrationOutcome(
                ref=ref,
                action="skipped_missing",
                workspace_id=None,
                library_id=library_id,
                rule_description=None,
                ironrag_document_id=None,
                detail=f"policy on_missing=ignore for kind={ref.kind}",
            )
        if not self._target_evidence_is_canonical(
            ref,
            expected_cursor=expected_cursor,
            expected_location=expected_location,
        ):
            return self._deferred_reap_outcome(
                ref,
                library_id,
                "persisted absence evidence disagrees with canonical external key",
            )
        applied = self._state.confirm_library_absence(
            kind=ref.kind,
            item_id=ref.item_id,
            ironrag_library_id=str(library_id),
            expected_cursor=expected_cursor,
            expected_location=expected_location,
        )
        if not applied:
            return self._deferred_reap_outcome(
                ref,
                library_id,
                "state changed after exact absence scan; retry next sweep",
            )
        self._sweep_pushed.pop((library_id, ref.external_key), None)
        return OrchestrationOutcome(
            ref=ref,
            action="source_absent",
            workspace_id=None,
            library_id=library_id,
            rule_description=None,
            ironrag_document_id=None,
            detail="exact reaper scan confirmed orphan target absent",
        )

    async def delete_by_ref(self, ref: SourceItemRef) -> OrchestrationOutcome:
        """Apply a webhook's authoritative delete event with or without a route.

        Used by webhook handlers that receive a vendor delete event:
        translate to a SourceItemRef and call this. The normal ``on_missing``
        policy still decides retain vs delete, but deletion uses the same
        all-relevant-library path as a fetch-driven decision.
        """
        self._validate_ref_identity(ref)
        async with self._identity_lock(ref):
            return await self._delete_by_ref_locked(ref)

    async def _delete_by_ref_locked(self, ref: SourceItemRef) -> OrchestrationOutcome:
        """Apply a validated delete event while holding its identity lock."""
        try:
            route = self._router.resolve(ref)
        except RoutingError as exc:
            route = None
            route_detail = f"; current route unavailable: {exc}"
        else:
            route_detail = ""
        policy = self._policies.for_kind(ref.kind)
        return await self._apply_fetch_delete(
            ref,
            route,
            policy,
            SourceFetchDelete(
                SourceDeleteEnforcement.POLICY,
                f"source delete event{route_detail}",
                cacheable=False,
            ),
        )


def _outcome(
    ref: SourceItemRef,
    route: ResolvedRoute,
    action: OutcomeAction,
    document_id: str | None,
    detail: str,
    *,
    deferred: bool = False,
    admission: OperationHandle | None = None,
) -> OrchestrationOutcome:
    return OrchestrationOutcome(
        ref=ref,
        action=action,
        workspace_id=route.workspace_id,
        library_id=route.library_id,
        rule_description=route.rule_description,
        ironrag_document_id=document_id,
        detail=detail,
        deferred=deferred,
        admission=admission,
    )
