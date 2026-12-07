use crate::metastore::{Metastore, TableFile, TableId};
use crate::models::{
    ColumnExpression, CopyQuery, MultipleProblemsError, MultipleProblemsErrorProblemsInner,
    QueryQueryDefinition, SelectQuery, TableSchema,
};

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug)]
pub enum Plan {
    Copy(CopyPlan),
    Select(SelectPlan),
}

#[derive(Debug)]
pub struct CopyPlan {
    pub table_id: TableId,
    pub schema: TableSchema,
    pub csv_path: PathBuf,
    pub has_header: bool,
    pub column_mapping: Vec<usize>,
}

#[derive(Debug)]
pub struct SelectPlan {
    pub schema: TableSchema,
    pub files: Vec<Arc<TableFile>>,
    pub limit: Option<usize>,
}

pub async fn plan(
    query: &QueryQueryDefinition,
    metastore: &Metastore,
) -> Result<Plan, MultipleProblemsError> {
    match query {
        QueryQueryDefinition::CopyQuery(copy) => plan_copy(copy, metastore).await.map(Plan::Copy),
        QueryQueryDefinition::SelectQuery(select) => {
            plan_select(select, metastore).await.map(Plan::Select)
        }
    }
}

async fn plan_copy(
    query: &CopyQuery,
    metastore: &Metastore,
) -> Result<CopyPlan, MultipleProblemsError> {
    let mut problems = Vec::new();

    let Some((table_id, info)) = metastore.get_table_handle(&query.destination_table_name).await
    else {
        return Err(MultipleProblemsError {
            problems: vec![MultipleProblemsErrorProblemsInner {
                error: format!("Table {} does not exist", query.destination_table_name),
                context: Some(query.destination_table_name.clone()),
            }],
        });
    };

    let csv_path = PathBuf::from(&query.source_filepath);
    match tokio::fs::metadata(&csv_path).await {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => problems.push(MultipleProblemsErrorProblemsInner {
            error: "Source path is not a file".to_string(),
            context: Some(query.source_filepath.clone()),
        }),
        Err(e) => problems.push(MultipleProblemsErrorProblemsInner {
            error: format!("Cannot access source file: {e}"),
            context: Some(query.source_filepath.clone()),
        }),
    }

    let column_mapping = match &query.destination_columns {
        None => (0..info.schema.columns.len()).collect(),
        Some(names) => map_columns(names, &info.schema, &mut problems),
    };

    if !problems.is_empty() {
        return Err(MultipleProblemsError { problems });
    }

    Ok(CopyPlan {
        table_id,
        schema: info.schema,
        csv_path,
        has_header: query.does_csv_contain_header.unwrap_or(false),
        column_mapping,
    })
}

fn map_columns(
    names: &[String],
    schema: &TableSchema,
    problems: &mut Vec<MultipleProblemsErrorProblemsInner>,
) -> Vec<usize> {
    let mut mapping = Vec::with_capacity(names.len());
    let mut used = HashSet::new();

    for name in names {
        match schema.columns.iter().position(|c| &c.name == name) {
            None => problems.push(MultipleProblemsErrorProblemsInner {
                error: format!("Column {name} does not exist in table {}", schema.name),
                context: Some(name.clone()),
            }),
            Some(idx) if !used.insert(idx) => problems.push(MultipleProblemsErrorProblemsInner {
                error: format!("Column {name} appears more than once in destinationColumns"),
                context: Some(name.clone()),
            }),
            Some(idx) => mapping.push(idx),
        }
    }

    for (idx, column) in schema.columns.iter().enumerate() {
        if !used.contains(&idx) {
            problems.push(MultipleProblemsErrorProblemsInner {
                error: format!(
                    "Column {} is missing in destinationColumns",
                    column.name
                ),
                context: Some(column.name.clone()),
            });
        }
    }

    mapping
}

fn select_all_table_name(clauses: &[ColumnExpression]) -> Option<&String> {
    if clauses.len() != 1 {
        return None;
    }

    let ColumnExpression::ColumnReferenceExpression(reference) = &clauses[0] else {
        return None;
    };

    let Some(table_name) = &reference.table_name else {
        return None;
    };
    if table_name.is_empty() {
        return None;
    }

    if reference.column_name.is_some() {
        return None;
    }

    Some(table_name)
}

async fn plan_select(
    query: &SelectQuery,
    metastore: &Metastore,
) -> Result<SelectPlan, MultipleProblemsError> {
    let mut problems = Vec::new();

    if query.where_clause.is_some() {
        problems.push(MultipleProblemsErrorProblemsInner {
            error: "WHERE clause is not supported".to_string(),
            context: None,
        });
    }
    if query.order_by_clause.is_some() {
        problems.push(MultipleProblemsErrorProblemsInner {
            error: "ORDER BY clause is not supported".to_string(),
            context: None,
        });
    }

    let table_name = match select_all_table_name(&query.column_clauses) {
        Some(name) => name,
        None => {
            problems.push(MultipleProblemsErrorProblemsInner {
                error: "Only SELECT * is supported: columnClauses must contain exactly one \
                        element with tableName and without columnName"
                    .to_string(),
                context: None,
            });
            ""
        }
    };

    let limit = match query.limit_clause.as_ref().and_then(|l| l.limit) {
        None => None,
        Some(n) if n < 0 => {
            problems.push(MultipleProblemsErrorProblemsInner {
                error: "LIMIT cannot be negative".to_string(),
                context: Some(n.to_string()),
            });
            None
        }
        Some(n) => Some(n as usize),
    };

    if !problems.is_empty() {
        return Err(MultipleProblemsError { problems });
    }

    let Some((_, info)) = metastore.get_table_handle(table_name).await else {
        return Err(MultipleProblemsError {
            problems: vec![MultipleProblemsErrorProblemsInner {
                error: format!("Table {table_name} does not exist"),
                context: Some(table_name.to_string()),
            }],
        });
    };

    Ok(SelectPlan {
        schema: info.schema,
        files: info.files,
        limit,
    })
}