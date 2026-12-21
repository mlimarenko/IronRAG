use super::*;

impl PgContextStore {
    pub(super) async fn get_bundle_reference_set_impl(
        &self,
        bundle_id: Uuid,
    ) -> anyhow::Result<Option<KnowledgeContextBundleReferenceSetRow>> {
        let sql = concat!(include_str!("reference_sets.sql"), " where b.bundle_id = $1 limit 1");
        let row = sqlx::query_as::<_, PgReferenceSetRow>(sql)
            .bind(bundle_id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(TryInto::try_into).transpose()
    }

    pub(super) async fn get_bundle_reference_set_by_query_execution_impl(
        &self,
        query_execution_id: Uuid,
    ) -> anyhow::Result<Option<KnowledgeContextBundleReferenceSetRow>> {
        let sql = concat!(
            include_str!("reference_sets.sql"),
            "
             join query_execution execution
               on b.bundle_id = execution.context_bundle_id
              and b.query_execution_id = execution.id
              and b.workspace_id = execution.workspace_id
              and b.library_id = execution.library_id
             where execution.id = $1"
        );
        let row = sqlx::query_as::<_, PgReferenceSetRow>(sql)
            .bind(query_execution_id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(TryInto::try_into).transpose()
    }
}
