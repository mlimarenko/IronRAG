use std::collections::{HashSet, VecDeque};

use chrono::Utc;
use futures::stream::{self, StreamExt};
use tracing::error;
use uuid::Uuid;

use super::{
    ApiError, AppState, FetchedWebResource, HostClassification, WebCandidateState,
    WebClassificationReason, WebDiscoveredPageRow, WebIngestRunRow, WebIngestService,
    WebRunFailure, ingest_repository, is_direct_image_web_resource, parse_run_url_filter,
    telemetry,
};
use crate::infra::repositories::ingest_repository::NewWebDiscoveredPage;
use crate::shared::web::ingest::{
    WebIngestUrlFilter, classify_web_crawl_filter_exclusion,
    classify_web_materialization_filter_exclusion, parse_web_boundary_policy,
};

mod discovery;
mod lifecycle;

pub(super) use discovery::*;
pub(super) use lifecycle::*;
