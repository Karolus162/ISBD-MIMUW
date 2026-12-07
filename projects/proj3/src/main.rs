mod executor;
mod metastore;
mod models;
mod planner;
mod queries;

use crate::metastore::{Metastore, TableId};
use crate::models::{
    Error, ExecuteQueryRequest, GetQueryResultRequest, MultipleProblemsError, Query,
    ShallowQuery, ShallowTable, SystemInformation, TableSchema,
};
use crate::queries::{QueryError, QueryId, Queries, QueryResult};

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use tokio::net::TcpListener;

#[derive(Clone)]
struct DatabaseState {
    metastore: Arc<Metastore>,
    queries: Arc<Queries>,
    started_at: Instant,
}

enum ApiError {
    BadRequest(MultipleProblemsError),
    BadRequestError(Error),
    NotFound(Error),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            ApiError::BadRequest(err) => (StatusCode::BAD_REQUEST, Json(err)).into_response(),
            ApiError::BadRequestError(err) => (StatusCode::BAD_REQUEST, Json(err)).into_response(),
            ApiError::NotFound(err) => (StatusCode::NOT_FOUND, Json(err)).into_response(),
        }
    }
}

#[tokio::main]
async fn main() {
    let data_dir = PathBuf::from(std::env::var("DB_DATA_DIR").unwrap_or_else(|_| "../data".to_string()));

    let metastore = Metastore::load_or_new(&data_dir)
        .await
        .unwrap_or_else(|e| {
            eprintln!("Failed to load or create metastore: {e}");
            std::process::exit(1);
        });

    let state = DatabaseState {
        metastore: Arc::new(metastore),
        queries: Arc::new(Queries::new()),
        started_at: Instant::now(),
    };

    let app = Router::new()
        .route("/tables", get(get_tables))
        .route("/table", put(create_table))
        .route("/table/:table_id", get(get_table).delete(delete_table))
        .route("/query", post(submit_query))
        .route("/queries", get(get_queries))
        .route("/query/:query_id", get(get_query))
        .route("/result/:query_id", get(get_query_result))
        .route("/error/:query_id", get(get_query_error))
        .route("/system/info", get(get_system_info))
        .with_state(state);

    let listener = TcpListener::bind("0.0.0.0:1620")
        .await
        .expect("Failed to bind TCP listener");

    axum::serve(listener, app)
        .await
        .expect("Server error");
}

async fn get_tables(State(state): State<DatabaseState>) -> Json<Vec<ShallowTable>> {
    Json(state.metastore.get_tables().await)
}

async fn create_table(
    State(state): State<DatabaseState>,
    Json(schema): Json<TableSchema>,
) -> Result<Json<TableId>, ApiError> {
    let table_id = state
        .metastore
        .create_table(schema)
        .await
        .map_err(ApiError::BadRequest)?;

    Ok(Json(table_id))
}

async fn get_table(
    State(state): State<DatabaseState>,
    Path(table_id): Path<TableId>,
) -> Result<Json<TableSchema>, ApiError> {
    let schema = state
        .metastore
        .get_table(&table_id)
        .await
        .map_err(ApiError::NotFound)?;

    Ok(Json(schema))
}

async fn delete_table(
    State(state): State<DatabaseState>,
    Path(table_id): Path<TableId>,
) -> Result<StatusCode, ApiError> {
    state
        .metastore
        .delete_table(&table_id)
        .await
        .map_err(ApiError::NotFound)?;

    Ok(StatusCode::OK)
}

async fn submit_query(
    State(state): State<DatabaseState>,
    Json(request): Json<ExecuteQueryRequest>,
) -> Result<Json<QueryId>, ApiError> {
    let query_id = state
        .queries
        .submit(*request.query_definition, state.metastore.clone())
        .await
        .map_err(ApiError::BadRequest)?;

    Ok(Json(query_id))
}

async fn get_queries(State(state): State<DatabaseState>) -> Json<Vec<ShallowQuery>> {
    Json(state.queries.get_queries())
}

async fn get_query(
    State(state): State<DatabaseState>,
    Path(query_id): Path<QueryId>,
) -> Result<Json<Query>, ApiError> {
    let query = state.queries.get_query(&query_id).map_err(|e| match e {
        QueryError::NotFound(e) => ApiError::NotFound(e),
        QueryError::BadRequest(e) => ApiError::BadRequestError(e),
    })?;

    Ok(Json(query))
}
async fn get_query_result(
    State(state): State<DatabaseState>,
    Path(query_id): Path<QueryId>,
    request: Option<Json<GetQueryResultRequest>>,
) -> Result<Json<QueryResult>, ApiError> {
    let (row_limit, flush) = match request {
        Some(Json(r)) => (r.row_limit, r.flush_result.unwrap_or(false)),
        None => (None, false),
    };

    let result = state
        .queries
        .get_result(&query_id, row_limit, flush)
        .map_err(|e| match e {
            QueryError::NotFound(e) => ApiError::NotFound(e),
            QueryError::BadRequest(e) => ApiError::BadRequestError(e),
        })?;

    Ok(Json(result))
}

async fn get_query_error(
    State(state): State<DatabaseState>,
    Path(query_id): Path<QueryId>,
) -> Result<Json<MultipleProblemsError>, ApiError> {
    let error = state.queries.get_error(&query_id).map_err(|e| match e {
        QueryError::NotFound(e) => ApiError::NotFound(e),
        QueryError::BadRequest(e) => ApiError::BadRequestError(e),
    })?;

    Ok(Json(error))
}

async fn get_system_info(State(state): State<DatabaseState>) -> Json<SystemInformation> {
    Json(SystemInformation {
        interface_version: Some("2.1.0".to_string()),
        version: "2.1.0".to_string(),
        author: "kb448449".to_string(),
        uptime: Some(state.started_at.elapsed().as_secs() as i64),
    })
}