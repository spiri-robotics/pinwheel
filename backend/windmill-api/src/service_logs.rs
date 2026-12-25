/*
 * Author: Ruben Fiszel
 * Copyright: Windmill Labs, Inc 2022
 * This file and its contents are licensed under the AGPLv3 License.
 * Please see the included NOTICE for copyright information and
 * LICENSE-AGPL for a copy of the license.
 */

use crate::utils::{content_plain, require_devops_role};
use axum::{
    body::Body, extract::Query, http::StatusCode, response::Response, routing::get, Extension,
    Json, Router,
};
use serde::Serialize;

use windmill_common::{
    error::{Error, JsonResult},
    utils::Pagination,
};

use crate::db::{ApiAuthed, DB};

pub fn global_service() -> Router {
    Router::new()
        .route("/list_files", get(list_files))
        .route("/get_log_file/{*path}", get(get_log_file))
}
use axum::extract::Path;

#[derive(Debug, serde::Deserialize)]
pub struct LogFileQuery {
    before: Option<chrono::DateTime<chrono::Utc>>,
    after: Option<chrono::DateTime<chrono::Utc>>,
    with_error: Option<bool>,
}

#[derive(Debug, sqlx::FromRow, Serialize)]
pub struct LogFile {
    pub hostname: String,
    pub mode: String,
    pub worker_group: Option<String>,
    pub log_ts: chrono::NaiveDateTime,
    pub file_path: String,
    pub ok_lines: Option<i64>,
    pub err_lines: Option<i64>,
    pub json_fmt: bool,
}
async fn list_files(
    authed: ApiAuthed,
    Extension(db): Extension<DB>,
    Query(pagination): Query<Pagination>,
    Query(lq): Query<LogFileQuery>,
) -> JsonResult<Vec<LogFile>> {
    require_devops_role(&db, &authed).await?;
    let (per_page, offset) = windmill_common::utils::paginate(pagination);

    let mut sqlb = sql_builder::SqlBuilder::select_from("log_file")
        .fields(&[
            "hostname",
            "mode::text",
            "worker_group",
            "log_ts",
            "file_path",
            "ok_lines",
            "err_lines",
            "json_fmt",
        ])
        .order_by("log_ts", true)
        .offset(offset)
        .limit(per_page)
        .clone();

    if let Some(dt) = &lq.before {
        sqlb.and_where_le(
            "log_ts",
            format!("to_timestamp({}  / 1000.0)", dt.timestamp_millis()),
        );
    }
    if let Some(dt) = &lq.after {
        sqlb.and_where_ge(
            "log_ts",
            format!("to_timestamp({}  / 1000.0)", dt.timestamp_millis()),
        );
    }

    if let Some(true) = lq.with_error {
        sqlb.and_where("err_lines > 0");
    }
    let sql = sqlb.sql().map_err(|e| Error::internal_err(e.to_string()))?;
    let rows = sqlx::query_as::<_, LogFile>(&sql).fetch_all(&db).await?;
    Ok(Json(rows))
}


async fn get_log_file(
    authed: ApiAuthed,
    Extension(db): Extension<DB>,
    Path(path): Path<windmill_common::utils::StripPath>,
) -> windmill_common::error::Result<Response> {
    use windmill_common::tracing_init::TMP_WINDMILL_LOGS_SERVICE;

    require_devops_role(&db, &authed).await?;
    let path = path.to_path();
    if path.contains("..") {
        return Err(Error::BadRequest("Invalid path".to_string()));
    }
    #[cfg(feature = "parquet")]
    let s3_client = windmill_object_store::get_object_store().await;
    #[cfg(feature = "parquet")]
    if let Some(s3_client) = s3_client {
        use windmill_object_store::object_store_reexports::ObjectStoreError;

        // The raw file, for as long as it is there. It outlives its ingestion by
        // one indexer pass at most, so this covers the most recent minutes of a
        // host's logs byte for byte; everything older is rebuilt from the store.
        let object_path = format!("{}{}", windmill_common::tracing_init::LOGS_SERVICE, path);
        match s3_client
            .get(&windmill_object_store::object_store_reexports::Path::from(
                object_path,
            ))
            .await
        {
            Ok(file) => match file.bytes().await {
                Ok(bytes) => {
                    return Ok(content_plain(Body::from(bytes::Bytes::from(bytes))));
                }
                Err(e) => {
                    return Err(Error::internal_err(format!(
                        "Error pulling the bytes: {}",
                        e
                    )));
                }
            },
            Err(ObjectStoreError::NotFound { .. }) => {}
            Err(e) => {
                return Err(Error::internal_err(format!(
                    "Error fetching the file: {}",
                    e
                )));
            }
        }

        return Err(Error::NotFound(format!("File {path} not found")));
    }
    let full_path = format!("{}{}", *TMP_WINDMILL_LOGS_SERVICE, path);
    // SECURITY (defense in depth): refuse to read through a symlink so a planted
    // symlink in the logs directory cannot be used to exfiltrate arbitrary files.
    // `symlink_metadata` returns the link's own metadata without following it.
    match tokio::fs::symlink_metadata(&full_path).await {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(Error::BadRequest("Invalid path".to_string()));
        }
        Ok(_) => {}
        // A listed file missing from a host directory this server does see was rotated
        // away; without the directory, that host's logs are not on a volume it shares.
        // The service logs page explains the two differently, from the status alone.
        Err(_) => {
            let host_dir_visible = match std::path::Path::new(&full_path).parent() {
                Some(dir) => tokio::fs::metadata(dir).await.is_ok_and(|m| m.is_dir()),
                None => false,
            };
            return Err(if host_dir_visible {
                Error::Generic(
                    StatusCode::GONE,
                    format!("File {path} is no longer on disk"),
                )
            } else {
                Error::NotFound(format!("File {path} not found"))
            });
        }
    }
    let file = tokio::fs::read(&full_path).await;
    if let Ok(bytes) = file {
        Ok(content_plain(Body::from(bytes::Bytes::from(bytes))))
    } else {
        Err(Error::NotFound(format!("File {path} not found")))
    }
}
