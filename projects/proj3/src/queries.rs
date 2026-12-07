use crate::executor;
use crate::metastore::Metastore;
use crate::models::{
    Error, MultipleProblemsError, Query, QueryQueryDefinition, QueryResultInner,
    QueryResultInnerColumnsInner, QueryStatus, ShallowQuery,
};
use crate::planner;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

pub type QueryId = String;
pub type QueryResult = Vec<QueryResultInner>;

struct QueryEntry {
    definition: QueryQueryDefinition,
    status: QueryStatus,
    result: Option<QueryResult>,
    error: Option<MultipleProblemsError>,
}

pub enum QueryError {
    NotFound(Error),
    BadRequest(Error),
}

pub struct Queries {
    queries: Mutex<HashMap<QueryId, QueryEntry>>,
}

impl Queries {
    pub fn new() -> Self {
        Self {
            queries: Mutex::new(HashMap::new()),
        }
    }

    pub async fn submit(
        self: &Arc<Self>,
        definition: QueryQueryDefinition,
        metastore: Arc<Metastore>,
    ) -> Result<QueryId, MultipleProblemsError> {
        let query_id = Uuid::new_v4().to_string();
        self.queries.lock().unwrap().insert(
            query_id.clone(),
            QueryEntry {
                definition: definition.clone(),
                status: QueryStatus::Created,
                result: None,
                error: None,
            },
        );

        if let Some(entry) = self.queries.lock().unwrap().get_mut(&query_id) {
            entry.status = QueryStatus::Planning;
        }

        let plan = match planner::plan(&definition, &metastore).await {
            Ok(plan) => plan,
            Err(problems) => {
                self.queries.lock().unwrap().remove(&query_id);
                return Err(problems);
            }
        };

        if let Some(entry) = self.queries.lock().unwrap().get_mut(&query_id) {
            entry.status = QueryStatus::Running;
        }

        let registry = Arc::clone(self);
        let task_query_id = query_id.clone();
        tokio::spawn(async move {
            let outcome = executor::execute(plan, &metastore).await;

            let mut queries = registry.queries.lock().unwrap();
            if let Some(entry) = queries.get_mut(&task_query_id) {
                match outcome {
                    Ok(result) => {
                        entry.status = QueryStatus::Completed;
                        entry.result = result;
                    }
                    Err(error) => {
                        entry.status = QueryStatus::Failed;
                        entry.error = Some(error);
                    }
                }
            }
        });

        Ok(query_id)
    }

    pub fn get_queries(&self) -> Vec<ShallowQuery> {
        let queries = self.queries.lock().unwrap();
        queries
            .iter()
            .map(|(id, entry)| ShallowQuery {
                query_id: id.clone(),
                status: entry.status,
            })
            .collect()
    }

    pub fn get_query(&self, query_id: &QueryId) -> Result<Query, QueryError> {
        let queries = self.queries.lock().unwrap();
        let entry = queries.get(query_id).ok_or_else(|| {
            QueryError::NotFound(Error {
                message: format!("Query with ID: {query_id} not found"),
            })
        })?;

        Ok(Query {
            query_id: query_id.clone(),
            status: entry.status,
            is_result_available: Some(entry.result.is_some()),
            query_definition: Box::new(entry.definition.clone()),
        })
    }

    pub fn get_result(
        &self,
        query_id: &QueryId,
        row_limit: Option<i32>,
        flush: bool,
    ) -> Result<QueryResult, QueryError> {
        let row_limit = match row_limit {
            None => None,
            Some(n) if n < 0 => {
                return Err(QueryError::BadRequest(Error {
                    message: "rowLimit cannot be negative".to_string(),
                }));
            }
            Some(n) => Some(n as usize),
        };

        let mut queries = self.queries.lock().unwrap();
        let entry = queries.get_mut(query_id).ok_or_else(|| {
            QueryError::NotFound(Error {
                message: format!("Query with ID {query_id} not found"),
            })
        })?;

        let result = if flush {
            entry.result.take()
        } else {
            entry.result.clone()
        };
        let Some(mut result) = result else {
            return Err(QueryError::BadRequest(Error {
                message: format!(
                    "Result of query {query_id} is not available (status: {})",
                    entry.status
                ),
            }));
        };

        if let Some(limit) = row_limit {
            for part in &mut result {
                if let Some(columns) = &mut part.columns {
                    for column in columns {
                        match column {
                            QueryResultInnerColumnsInner::Int64Column(values) => values.truncate(limit),
                            QueryResultInnerColumnsInner::VarcharColumn(values) => values.truncate(limit),
                            QueryResultInnerColumnsInner::BooleanColumn(values) => values.truncate(limit),
                        }
                    }
                }
                part.row_count = part.row_count.map(|n| n.min(limit as i32));
            }
        }

        Ok(result)
    }

    pub fn get_error(&self, query_id: &QueryId) -> Result<MultipleProblemsError, QueryError> {
        let queries = self.queries.lock().unwrap();
        let entry = queries.get(query_id).ok_or_else(|| {
            QueryError::NotFound(Error {
                message: format!("Query with ID {query_id} not found"),
            })
        })?;

        entry.error.clone().ok_or_else(|| {
            QueryError::BadRequest(Error {
                message: format!(
                    "Error of query {query_id} is not available (status: {})",
                    entry.status
                ),
            })
        })
    }
}
