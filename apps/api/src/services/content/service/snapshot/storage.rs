use super::*;

pub(super) async fn export_library_blobs<W>(
    state: &AppState,
    builder: &mut Builder<W>,
    has_blobs: bool,
    storage_keys: &HashSet<String>,
    summary: &mut SnapshotSummary,
) -> anyhow::Result<()>
where
    W: AsyncWrite + Unpin + Send + Sync,
{
    if !has_blobs {
        return Ok(());
    }
    for storage_key in storage_keys {
        validate_archive_path(storage_key)?;
        let bytes = state
            .content_storage
            .read_revision_source(storage_key)
            .await
            .with_context(|| format!("read required blob {storage_key}"))?;
        let path = format!("blobs/{storage_key}");
        let digest = append_raw_entry(builder, &path, &bytes)
            .await
            .with_context(|| format!("append blob {storage_key}"))?;
        summary.inventory.blobs.push(digest);
    }
    Ok(())
}

pub(super) async fn restore_snapshot_blob_entry<R>(
    entry: &mut SnapshotArchiveEntry<R>,
    blob_suffix: &str,
    restore: &mut LibrarySnapshotRestoreState<'_, '_>,
) -> anyhow::Result<()>
where
    R: AsyncRead + Unpin + Send,
{
    if !restore.ctx.manifest.has_blobs {
        bail!("snapshot entry references undeclared blob payload");
    }
    let storage_key = restore.row_scope.normalize_blob_key(blob_suffix)?;
    let size = entry.header().size().context("read blob entry size")?;
    anyhow::ensure!(size > 0, "snapshot blob `{storage_key}` is empty");
    let workspace_id = restore.row_scope.target_workspace_id();
    // Register before the stream: a failed filesystem/S3 write may leave a
    // partial object, which must be compensated just like a completed write.
    restore.written_blobs.push((workspace_id, storage_key.clone()));
    restore
        .ctx
        .state
        .content_storage
        .write_revision_source_raw_stream(&storage_key, entry, size)
        .await
        .with_context(|| format!("stream blob {storage_key}"))?;
    restore.report.blobs_restored += 1;
    Ok(())
}

pub(super) async fn remove_uncommitted_snapshot_blobs(
    state: &AppState,
    session: &mut sqlx::PgConnection,
    library_id: Uuid,
    written_blobs: &[(Uuid, String)],
) -> anyhow::Result<()> {
    let mut guard = sqlx::Connection::begin_with(session, "begin isolation level read committed")
        .await
        .context("begin failed snapshot blob compensation")?;
    for (workspace_id, storage_key) in written_blobs {
        // A pre-existing revision or discovered page may share this key.
        if !crate::infra::repositories::content_revision_repository::storage_key_is_referenced(
            &mut guard,
            storage_key,
        )
        .await?
        {
            state
                .content_storage
                .delete_revision_source(*workspace_id, library_id, storage_key)
                .await
                .context("remove uncommitted snapshot source object")?;
        }
    }
    guard.commit().await.context("finish failed snapshot blob compensation")
}

pub(super) async fn purge_stashed_storage_after_success(
    state: &AppState,
    library_id: Uuid,
    stashed: &StashedContentDirectory,
) {
    if state.content_storage.purge_stashed_directory(stashed).await.is_err() {
        tracing::warn!(
            %library_id,
            "snapshot restore succeeded but failed to purge stashed blob directory",
        );
    }
}
