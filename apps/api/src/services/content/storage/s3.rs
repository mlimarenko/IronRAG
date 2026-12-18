use anyhow::{Context, anyhow};
use aws_sdk_s3::{
    Client,
    config::{Credentials, Region},
    operation::get_object::{GetObjectError, GetObjectOutput},
    primitives::ByteStream,
    types::{Delete, ObjectIdentifier},
};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt},
};
use uuid::Uuid;

use super::{
    BoundedRevisionSource, StashedContentDirectory, read_bounded_bytes,
    types::{ContentStorageProbe, ContentStorageProbeStatus, ContentStorageS3Settings},
};
use crate::services::content::error::ContentServiceError;

#[derive(Clone, Debug)]
pub(super) struct S3ContentStorageProvider {
    client: Client,
    bucket: String,
    object_key_prefix: String,
    endpoint: String,
}

impl S3ContentStorageProvider {
    pub(super) fn new(
        settings: ContentStorageS3Settings,
        object_key_prefix: impl Into<String>,
    ) -> Result<Self, ContentServiceError> {
        if settings.endpoint.trim().is_empty() {
            return Err(ContentServiceError::InvalidRequest {
                message: "content_storage_s3_endpoint must not be empty".to_string(),
            });
        }
        if settings.bucket.trim().is_empty() {
            return Err(ContentServiceError::InvalidRequest {
                message: "content_storage_s3_bucket must not be empty".to_string(),
            });
        }
        let credentials = Credentials::new(
            settings.access_key_id,
            settings.secret_access_key,
            settings.session_token,
            None,
            "ironrag-content-storage",
        );
        let config = aws_sdk_s3::Config::builder()
            .behavior_version_latest()
            .region(Region::new(settings.region))
            .credentials_provider(credentials)
            .endpoint_url(settings.endpoint.trim().trim_end_matches('/').to_string())
            .force_path_style(settings.force_path_style)
            .build();
        Ok(Self {
            client: Client::from_conf(config),
            bucket: settings.bucket.trim().to_string(),
            object_key_prefix: normalize_prefix(object_key_prefix.into()),
            endpoint: settings.endpoint.trim().trim_end_matches('/').to_string(),
        })
    }

    pub(super) async fn prepare_and_validate(
        &self,
    ) -> Result<ContentStorageProbe, ContentServiceError> {
        self.ensure_bucket().await?;
        Ok(ContentStorageProbe { status: ContentStorageProbeStatus::Ok, message: None })
    }

    pub(super) async fn probe(&self) -> ContentStorageProbe {
        match self.head_bucket().await {
            Ok(()) => ContentStorageProbe { status: ContentStorageProbeStatus::Ok, message: None },
            Err(error) => ContentStorageProbe {
                status: ContentStorageProbeStatus::Down,
                message: Some(format!(
                    "failed to access object storage bucket {} at {}: {error}",
                    self.bucket, self.endpoint
                )),
            },
        }
    }

    pub(super) async fn persist(
        &self,
        storage_key: &str,
        file_bytes: &[u8],
    ) -> Result<(), ContentServiceError> {
        if self.has(storage_key).await? {
            return Ok(());
        }
        self.write(storage_key, file_bytes).await
    }

    pub(super) async fn write(
        &self,
        storage_key: &str,
        file_bytes: &[u8],
    ) -> Result<(), ContentServiceError> {
        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(self.absolute_object_key(storage_key))
            .body(ByteStream::from(file_bytes.to_vec()))
            .send()
            .await
            .with_context(|| format!("failed to write object storage key {storage_key}"))?;
        Ok(())
    }

    pub(super) async fn write_stream<R>(
        &self,
        storage_key: &str,
        reader: &mut R,
        max_bytes: u64,
    ) -> Result<(), ContentServiceError>
    where
        R: AsyncRead + Unpin,
    {
        let (file, temp_path) = tempfile::NamedTempFile::new()
            .context("failed to create temporary content source for object storage upload")?
            .into_parts();
        let temp_path_buf = temp_path.to_path_buf();
        let write_result = async {
            let mut output = fs::File::from_std(file);
            let copied =
                tokio::io::copy(&mut reader.take(max_bytes.saturating_add(1)), &mut output)
                    .await
                    .context("failed to stage content revision source for object storage upload")?;
            if copied > max_bytes {
                return Err(ContentServiceError::InvalidRequest {
                    message: format!("content revision source exceeds the {max_bytes}-byte limit"),
                });
            }
            output.sync_all().await.context("failed to sync staged content revision source")?;
            drop(output);
            let body = ByteStream::from_path(&temp_path_buf)
                .await
                .context("failed to stream staged content revision source")?;
            self.client
                .put_object()
                .bucket(&self.bucket)
                .key(self.absolute_object_key(storage_key))
                .body(body)
                .send()
                .await
                .with_context(|| format!("failed to write object storage key {storage_key}"))?;
            Ok(())
        }
        .await;
        drop(temp_path);
        write_result
    }

    pub(super) async fn has(&self, storage_key: &str) -> Result<bool, ContentServiceError> {
        let response = self
            .client
            .head_object()
            .bucket(&self.bucket)
            .key(self.absolute_object_key(storage_key))
            .send()
            .await;
        match response {
            Ok(_) => Ok(true),
            Err(error) => {
                if error
                    .as_service_error()
                    .is_some_and(aws_sdk_s3::operation::head_object::HeadObjectError::is_not_found)
                {
                    Ok(false)
                } else {
                    Err(anyhow!(error)
                        .context(format!("failed to inspect object storage key {storage_key}"))
                        .into())
                }
            }
        }
    }

    /// Removes exactly one stored object, reusing [`Self::delete_objects`].
    /// Returns whether the object existed before deletion; a missing object is
    /// not an error, so reclaiming an orphan is idempotent.
    pub(super) async fn delete(&self, storage_key: &str) -> Result<bool, ContentServiceError> {
        let existed = self.has(storage_key).await?;
        let absolute_key = self.absolute_object_key(storage_key);
        self.delete_objects(std::slice::from_ref(&absolute_key)).await?;
        Ok(existed)
    }

    async fn get_object(
        &self,
        storage_key: &str,
        range: Option<String>,
    ) -> Result<GetObjectOutput, ContentServiceError> {
        match self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(self.absolute_object_key(storage_key))
            .set_range(range)
            .send()
            .await
        {
            Ok(response) => Ok(response),
            Err(error) if error.as_service_error().is_some_and(GetObjectError::is_no_such_key) => {
                Err(super::stored_source_not_found())
            }
            Err(error) => Err(anyhow!(error)
                .context(format!("failed to fetch object storage key {storage_key}"))
                .into()),
        }
    }

    pub(super) async fn read_bounded(
        &self,
        storage_key: &str,
        max_bytes: usize,
    ) -> Result<BoundedRevisionSource, ContentServiceError> {
        let max_bytes_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
        let response =
            self.get_object(storage_key, Some(format!("bytes=0-{max_bytes_u64}"))).await?;
        let (range_start, range_end, byte_size) =
            response.content_range().and_then(parse_content_range).ok_or_else(|| {
                anyhow!("object storage returned an invalid ranged response for {storage_key}")
            })?;
        let response_length =
            response.content_length().and_then(|value| u64::try_from(value).ok()).ok_or_else(
                || anyhow!("object storage omitted ranged response length for {storage_key}"),
            )?;
        let expected_length = range_end.saturating_sub(range_start).saturating_add(1);
        if range_start != 0
            || range_end > max_bytes_u64
            || range_end >= byte_size
            || response_length != expected_length
        {
            return Err(anyhow!(
                "object storage returned an inconsistent ranged response for {storage_key}"
            )
            .into());
        }
        if byte_size > max_bytes_u64 {
            return Ok(BoundedRevisionSource::LimitExceeded { byte_size });
        }
        if response_length != byte_size {
            return Err(anyhow!("object storage returned only part of {storage_key}").into());
        }

        let mut body = response.body.into_async_read();
        let bytes = read_bounded_bytes(
            &mut body,
            usize::try_from(byte_size).context("invalid object size")?,
        )
        .await
        .with_context(|| format!("failed to read object storage body for {storage_key}"))?;
        if u64::try_from(bytes.len()).ok() != Some(response_length) {
            return Err(anyhow!(
                "object storage body length did not match ranged response for {storage_key}"
            )
            .into());
        }
        Ok(BoundedRevisionSource::Complete(bytes))
    }

    pub(super) async fn read(&self, storage_key: &str) -> Result<Vec<u8>, ContentServiceError> {
        let response = self.get_object(storage_key, None).await?;
        let bytes = response
            .body
            .collect()
            .await
            .with_context(|| format!("failed to read object storage body for {storage_key}"))?
            .into_bytes();
        Ok(bytes.to_vec())
    }

    pub(super) async fn read_stream(
        &self,
        storage_key: &str,
    ) -> Result<std::pin::Pin<Box<dyn AsyncRead + Send>>, ContentServiceError> {
        let response = self.get_object(storage_key, None).await?;
        Ok(Box::pin(response.body.into_async_read()))
    }

    pub(super) async fn stash_prefix(
        &self,
        relative_directory: &str,
    ) -> Result<Option<StashedContentDirectory>, ContentServiceError> {
        let listed = self.list_prefixed_objects(relative_directory).await?;
        if listed.is_empty() {
            return Ok(None);
        }

        let stashed_path = format!(".trash/{}/{}", Uuid::now_v7(), trim_prefix(relative_directory));
        let copied = self.copy_prefix(&listed, relative_directory, &stashed_path).await?;
        if let Err(error) = self.delete_objects(&listed).await {
            // DeleteObjects can succeed for a subset of a batch. Restore the
            // whole known set before returning the failure to the SQL caller.
            self.copy_prefix(&copied, &stashed_path, relative_directory)
                .await
                .context("restore original objects after partial stash deletion")?;
            self.delete_objects(&copied).await?;
            return Err(error.into());
        }

        Ok(Some(StashedContentDirectory {
            original_path: relative_directory.into(),
            stashed_path: stashed_path.into(),
        }))
    }

    async fn copy_prefix(
        &self,
        keys: &[String],
        source: &str,
        target: &str,
    ) -> anyhow::Result<Vec<String>> {
        let source = self.absolute_prefix(source);
        let target = self.absolute_prefix(target);
        let mut copied = Vec::with_capacity(keys.len());
        for key in keys {
            let suffix = key.strip_prefix(&source).context("object outside storage prefix")?;
            let destination = format!("{target}{suffix}");
            self.copy_object(key, &destination).await?;
            copied.push(destination);
        }
        Ok(copied)
    }

    pub(super) async fn restore_stashed_directory(
        &self,
        stashed_directory: &StashedContentDirectory,
        replace_current: bool,
    ) -> Result<(), ContentServiceError> {
        let original_prefix = stashed_directory.original_path.to_string_lossy().to_string();
        let stashed_prefix = stashed_directory.stashed_path.to_string_lossy().to_string();
        let objects = self.list_prefixed_objects(&stashed_prefix).await?;
        if objects.is_empty() {
            return Err(anyhow!("storage stash is empty").into());
        }
        let restored = self.copy_prefix(&objects, &stashed_prefix, &original_prefix).await?;
        if replace_current {
            let restored: std::collections::HashSet<_> = restored.into_iter().collect();
            let mut current = self.list_prefixed_objects(&original_prefix).await?;
            current.retain(|key| !restored.contains(key));
            self.delete_objects(&current).await?;
        }
        self.delete_objects(&objects).await.map_err(Into::into)
    }

    pub(super) async fn purge_stashed_directory(
        &self,
        stashed_directory: &StashedContentDirectory,
    ) -> Result<(), ContentServiceError> {
        let stashed_prefix = stashed_directory.stashed_path.to_string_lossy().to_string();
        let objects = self.list_prefixed_objects(&stashed_prefix).await?;
        self.delete_objects(&objects).await.map_err(Into::into)
    }

    fn absolute_object_key(&self, storage_key: &str) -> String {
        let trimmed = trim_prefix(storage_key);
        if self.object_key_prefix.is_empty() {
            trimmed.to_string()
        } else if trimmed.is_empty() {
            self.object_key_prefix.clone()
        } else {
            format!("{}/{trimmed}", self.object_key_prefix)
        }
    }

    fn absolute_prefix(&self, storage_key_prefix: &str) -> String {
        let absolute = self.absolute_object_key(storage_key_prefix);
        if absolute.is_empty() || absolute.ends_with('/') {
            absolute
        } else {
            format!("{absolute}/")
        }
    }

    async fn ensure_bucket(&self) -> anyhow::Result<()> {
        if self.head_bucket().await.is_ok() {
            return Ok(());
        }
        self.client
            .create_bucket()
            .bucket(&self.bucket)
            .send()
            .await
            .with_context(|| format!("failed to create object storage bucket {}", self.bucket))?;
        self.head_bucket().await
    }

    async fn head_bucket(&self) -> anyhow::Result<()> {
        self.client.head_bucket().bucket(&self.bucket).send().await.with_context(|| {
            format!("failed to access object storage bucket {} at {}", self.bucket, self.endpoint)
        })?;
        Ok(())
    }

    async fn list_prefixed_objects(&self, prefix: &str) -> anyhow::Result<Vec<String>> {
        let absolute_prefix = self.absolute_prefix(prefix);
        let mut continuation_token = None;
        let mut keys = Vec::new();

        loop {
            let response = self
                .client
                .list_objects_v2()
                .bucket(&self.bucket)
                .prefix(&absolute_prefix)
                .set_continuation_token(continuation_token.clone())
                .send()
                .await
                .with_context(|| {
                    format!(
                        "failed to list object storage prefix {} in bucket {}",
                        absolute_prefix, self.bucket
                    )
                })?;
            for object in response.contents() {
                let key = object.key().context("missing key in storage listing")?;
                anyhow::ensure!(key.starts_with(&absolute_prefix), "object outside storage prefix");
                keys.push(key.to_string());
            }
            if response.is_truncated.unwrap_or(false) {
                let next = response
                    .next_continuation_token
                    .context("truncated storage listing without continuation")?;
                anyhow::ensure!(
                    Some(&next) != continuation_token.as_ref(),
                    "storage listing did not advance"
                );
                continuation_token = Some(next);
            } else {
                break;
            }
        }

        Ok(keys)
    }

    async fn copy_object(&self, source_key: &str, target_key: &str) -> anyhow::Result<()> {
        self.client
            .copy_object()
            .bucket(&self.bucket)
            .key(target_key)
            .copy_source(format!("{}/{}", self.bucket, source_key))
            .send()
            .await
            .with_context(|| {
                format!("failed to copy object storage key {source_key} to {target_key}")
            })?;
        Ok(())
    }

    async fn delete_objects(&self, object_keys: &[String]) -> anyhow::Result<()> {
        for chunk in object_keys.chunks(1000) {
            if chunk.is_empty() {
                continue;
            }
            let objects = chunk
                .iter()
                .map(|key| ObjectIdentifier::builder().key(key).build())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| anyhow!("failed to build object deletion payload: {error}"))?;
            let delete = Delete::builder()
                .set_objects(Some(objects))
                .build()
                .map_err(|error| anyhow!("failed to build delete request: {error}"))?;
            let response = self
                .client
                .delete_objects()
                .bucket(&self.bucket)
                .delete(delete)
                .send()
                .await
                .with_context(|| format!("failed to delete {} object storage keys", chunk.len()))?;
            anyhow::ensure!(
                response.errors().is_empty(),
                "object storage failed to delete {} of {} keys",
                response.errors().len(),
                chunk.len()
            );
        }
        Ok(())
    }
}

fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let value = value.strip_prefix("bytes ")?;
    let (range, total) = value.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((start.parse().ok()?, end.parse().ok()?, total.parse().ok()?))
}

fn normalize_prefix(value: String) -> String {
    trim_prefix(&value).trim_end_matches('/').to_string()
}

fn trim_prefix(value: &str) -> &str {
    value.trim().trim_start_matches('/')
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{
        Router,
        extract::Request,
        http::{Method, StatusCode},
    };

    use super::super::{
        ContentServiceError, ContentStorageBackend, ContentStorageDiagnostics,
        ContentStorageProvider, ContentStorageService, DeploymentTopology,
    };
    use super::{
        BoundedRevisionSource, ContentStorageS3Settings, S3ContentStorageProvider, Uuid,
        parse_content_range,
    };

    #[tokio::test]
    async fn bounded_read_never_returns_a_prefix_as_the_complete_object() -> anyhow::Result<()> {
        let app = Router::new().fallback(|request: Request| async move {
            let range = if request.uri().path().ends_with("/prefix") {
                "bytes 0-2/6"
            } else {
                "bytes 0-2/3"
            };
            (StatusCode::PARTIAL_CONTENT, [("content-range", range)], "abc")
        });
        let (provider, server) = serve_storage(app).await?;
        let short = provider.read_bounded("content/prefix", 6).await;
        let oversized = provider.read_bounded("content/prefix", 2).await;
        let small = provider.read_bounded("content/small", 1 << 20).await;
        server.abort();
        assert!(matches!(short, Err(ContentServiceError::Internal(_))), "{short:?}");
        assert_eq!(oversized?, BoundedRevisionSource::LimitExceeded { byte_size: 6 });
        let BoundedRevisionSource::Complete(bytes) = small? else {
            panic!("small object must fit the limit");
        };
        assert_eq!(bytes, b"abc");
        assert!(bytes.capacity() <= bytes.len() + 1);
        Ok(())
    }

    #[tokio::test]
    async fn verified_read_uses_one_ranged_get_and_distinguishes_missing_from_denied()
    -> anyhow::Result<()> {
        use axum::response::IntoResponse;
        use sha2::{Digest, Sha256};

        let requests = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new().fallback({
            let requests = requests.clone();
            move |request: Request| {
                requests
                    .lock()
                    .unwrap()
                    .push((request.method().clone(), request.headers().get("range").cloned()));
                let response = match request.uri().path() {
                    "/storage-test/content/present" => {
                        (StatusCode::PARTIAL_CONTENT, [("content-range", "bytes 0-2/3")], "abc")
                            .into_response()
                    }
                    "/storage-test/content/missing" => {
                        (StatusCode::NOT_FOUND, "<Error><Code>NoSuchKey</Code></Error>")
                            .into_response()
                    }
                    "/storage-test/content/wrong-bucket" => {
                        (StatusCode::NOT_FOUND, "<Error><Code>NoSuchBucket</Code></Error>")
                            .into_response()
                    }
                    _ => (StatusCode::FORBIDDEN, "<Error><Code>AccessDenied</Code></Error>")
                        .into_response(),
                };
                async move { response }
            }
        });
        let (provider, server) = serve_storage(app).await?;
        let storage = ContentStorageService {
            diagnostics: ContentStorageDiagnostics {
                provider: ContentStorageProvider::S3,
                topology: DeploymentTopology::SingleNode,
                key_prefix: String::new(),
                root_path: None,
                endpoint: Some(provider.endpoint.clone()),
                bucket: Some(provider.bucket.clone()),
            },
            backend: ContentStorageBackend::S3(provider),
        };
        let checksum = format!("sha256:{}", hex::encode(Sha256::digest(b"abc")));
        let read = |key| storage.read_verified_revision_source(key, &checksum, 3);
        let present = read("content/present").await;
        let missing = read("content/missing").await;
        let wrong_bucket = read("content/wrong-bucket").await;
        let denied = read("content/denied").await;
        server.abort();
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 4, "{requests:?}");
        for (method, range) in requests.iter() {
            assert_eq!(method, Method::GET);
            assert_eq!(range.as_ref().unwrap(), "bytes=0-3");
        }
        assert_eq!(present?, b"abc");
        assert!(matches!(missing, Err(ContentServiceError::NotFound { .. })));
        assert!(matches!(wrong_bucket, Err(ContentServiceError::Internal(_))));
        assert!(matches!(denied, Err(ContentServiceError::Internal(_))));
        Ok(())
    }

    #[tokio::test]
    async fn partial_delete_restores_every_original_before_discarding_the_stash()
    -> anyhow::Result<()> {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new().fallback({
            let requests = requests.clone();
            move |request: Request| {
                let mut trace = requests.lock().unwrap();
                let method = request.method().clone();
                let path = request.uri().path().to_owned();
                let copy_from = request.headers().get("x-amz-copy-source")
                    .and_then(|value| value.to_str().ok()).unwrap_or_default().to_owned();
                trace.push((method.clone(), path, copy_from));
                let response = match method {
                    Method::GET => (StatusCode::OK, "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>content/lib/a</Key></Contents><Contents><Key>content/lib/b</Key></Contents></ListBucketResult>"),
                    Method::PUT => (StatusCode::OK, "<CopyObjectResult><ETag>copy</ETag></CopyObjectResult>"),
                    Method::POST if trace.len() == 4 => (StatusCode::OK, "<DeleteResult><Deleted><Key>content/lib/a</Key></Deleted><Error><Key>content/lib/b</Key><Code>InternalError</Code></Error></DeleteResult>"),
                    Method::POST => (StatusCode::OK, "<DeleteResult/>"),
                    _ => (StatusCode::BAD_REQUEST, ""),
                };
                async move { response }
            }
        });
        let (provider, server) = serve_storage(app).await?;
        let result = provider.stash_prefix("content/lib").await;
        server.abort();
        assert!(result.is_err());
        let trace = requests.lock().unwrap();
        assert_eq!(trace.len(), 7, "{trace:?}");
        for (index, name) in ["a", "b"].iter().enumerate() {
            let (method, restored, from) = &trace[index + 4];
            assert_eq!(method, Method::PUT);
            assert_eq!(restored, &format!("/storage-test/content/lib/{name}"));
            assert_eq!(from, trace[index + 1].1.trim_start_matches('/'));
        }
        assert_eq!(trace[6].0, Method::POST);
        Ok(())
    }

    async fn serve_storage(
        app: Router,
    ) -> anyhow::Result<(S3ContentStorageProvider, tokio::task::JoinHandle<std::io::Result<()>>)>
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let provider = S3ContentStorageProvider::new(
            ContentStorageS3Settings {
                endpoint: format!("http://{}", listener.local_addr()?),
                bucket: "storage-test".to_string(),
                region: "us-east-1".to_string(),
                access_key_id: Uuid::now_v7().simple().to_string(),
                secret_access_key: Uuid::now_v7().simple().to_string(),
                session_token: None,
                force_path_style: true,
            },
            "",
        )?;
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        Ok((provider, server))
    }

    #[test]
    fn parses_valid_s3_content_range() {
        assert_eq!(parse_content_range("bytes 0-5/24"), Some((0, 5, 24)));
    }

    #[test]
    fn rejects_missing_or_unknown_content_range() {
        assert_eq!(parse_content_range("bytes 0-5/*"), None);
        assert_eq!(parse_content_range("0-5/24"), None);
        assert_eq!(parse_content_range("bytes */24"), None);
    }
}
